//! Partner HTTP API (`/api/v1/*`), Ed25519 receipt JWKS (`/.well-known/jwks.json`),
//! database health probe (`/healthz`), local development evidence upload route
//! (`/_verily/local-evidence/*`), and SSRF-safe HMAC-SHA256 webhook delivery.

mod actions;
mod address;
pub(crate) mod confirmation;
mod openapi;
mod refusal;
mod turns;
mod verification;

pub use address::validate_outbound_url;
pub(crate) use confirmation::ConfirmationBody;
use confirmation::fresh_timestamp;
use refusal::Refusal;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use turns::Turns;

use crate::schema::VerilyAppLinkRow;
use crate::webhook::WebhookKeys;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use chrono::TimeDelta;
use chrono::Utc;
use ed25519_dalek::Signer;
use ed25519_dalek::SigningKey;
use ed25519_dalek::VerifyingKey;
use hmac::Hmac;
use hmac::Mac;
use leptoskit_auth::Auth;
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Path;
use leptoskit_axum::axum::extract::Query;
use leptoskit_axum::axum::extract::State;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::HeaderValue;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::middleware;
use leptoskit_axum::axum::response::IntoResponse;
use leptoskit_axum::axum::response::Response;
use leptoskit_axum::axum::routing::any;
use leptoskit_axum::axum::routing::get;
use leptoskit_axum::axum::routing::post;
use leptoskit_db::Connection as _;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Tx;
use leptoskit_db::Value as DbValue;
use leptoskit_rpc as rpc;
use rand::Rng as _;
use serde::Deserialize;
use sha2::Digest;
use sha2::Sha256;
use tokio::time::Instant;
use tokio::time::error::Elapsed;
use url::Url;
use verily_rewards::schema::ActionRow;
use verily_verification::asn1::hex_lower;
use verily_verification::storage::EvidenceStore;
use verily_verification::storage::LocalEvidenceQuery;

use crate::schema::EvidenceUploadReservationRow;
use crate::schema::NewVerilyAppLinkRow;
use crate::schema::VerilyAppKeyRow;
use crate::schema::VerilyAppLinkCodeRow;
use crate::schema::VerilyAppRow;
use crate::serve::Backend;
use crate::serve::BackendHandle;
use crate::serve::external;

type HmacSha256 = Hmac<Sha256>;

/// How long an App has to answer one call, resolving its host included.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// How often a request that loses to another transaction runs from the start.
/// Losing is ordinary when several overlap: Postgres keeps track of whole index
/// pages, and rows stored at the same time share one.
const ATTEMPTS: u32 = 8;

/// How long a request may take once its App's budget is charged and its body is
/// read, with the wait for its turn, before the App is told to send it again.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// How much longer than its request a transaction may last, so that the App hears
/// 503 and never that Postgres ended it.
const LINGER: Duration = Duration::from_millis(250);

/// How much longer than its request the work for it may last. Postgres has ended
/// its transaction by then, unless the database doesn't answer at all.
const LAST_CALL: Duration = LINGER.saturating_mul(2);

/// How long a key's recorded use stands for the ones after it, so that a busy
/// App's requests don't all write.
const USE_STANDS_FOR: TimeDelta = TimeDelta::minutes(1);

/// How long recording a key's use may take. It's lost after that.
const RECORD_WAIT: Duration = Duration::from_secs(1);

/// Signs receipts with one Ed25519 key, and publishes it with every retired
/// key at `/.well-known/jwks.json`, so older receipts keep verifying.
#[derive(Clone)]
pub struct ReceiptSigner {
	signing_key: SigningKey,
	retired: Vec<VerifyingKey>,
}

impl ReceiptSigner {
	const DEVELOPMENT_SEED: [u8; 32] = [0x56; 32];
	// Decoded public default from [profiles.test] in monosecret.toml.
	const TEST_SEED: [u8; 32] = *b"public-test-only-receipt-seed-00";

	/// Deterministic development signer for debug/test hosts without secrets.
	#[must_use]
	pub fn development() -> Self {
		Self::from_seed(Self::DEVELOPMENT_SEED, Vec::new())
	}

	/// Builds a signer from a 32-byte Ed25519 seed and the public keys that
	/// signed before it.
	#[must_use]
	pub fn from_seed(seed: [u8; 32], retired: Vec<VerifyingKey>) -> Self {
		Self {
			signing_key: SigningKey::from_bytes(&seed),
			retired,
		}
	}

	/// The signer `VERILY_RECEIPT_SIGNING_PRIVATE_KEY` names: a 32-byte seed in
	/// any base64 form, since secret managers write the padded one. The keys it
	/// replaced are in `VERILY_RECEIPT_RETIRED_PUBLIC_KEYS`, split by commas.
	///
	/// Unset is `None`, and no receipts are signed. A value that is set but
	/// cannot be used is an error, so a server never drops receipts silently.
	pub(crate) fn configured(
		env_map: &std::collections::HashMap<String, String>,
		production: bool,
	) -> Result<Option<Self>, &'static str> {
		let value = |name: &str| env_map.get(name).map_or("", |value| value.trim());
		let raw = value("VERILY_RECEIPT_SIGNING_PRIVATE_KEY");
		if raw.is_empty() {
			return Ok(None);
		}
		let seed = key_bytes(raw)
			.ok_or("VERILY_RECEIPT_SIGNING_PRIVATE_KEY must encode exactly 32 bytes in base64")?;
		if production && (seed == Self::DEVELOPMENT_SEED || seed == Self::TEST_SEED) {
			return Err("VERILY_RECEIPT_SIGNING_PRIVATE_KEY must not use a public default");
		}
		let retired = value("VERILY_RECEIPT_RETIRED_PUBLIC_KEYS")
			.split(',')
			.map(str::trim)
			.filter(|key| !key.is_empty())
			.map(|key| VerifyingKey::from_bytes(&key_bytes(key)?).ok())
			.collect::<Option<Vec<_>>>()
			.ok_or("VERILY_RECEIPT_RETIRED_PUBLIC_KEYS must hold Ed25519 public keys in base64")?;
		Ok(Some(Self::from_seed(seed, retired)))
	}

	/// Signs a compact `EdDSA` (Ed25519) JWS over `claims`.
	#[must_use]
	pub fn sign_jws(&self, claims: &serde_json::Value) -> String {
		let header = serde_json::json!({
			"alg": "EdDSA",
			"typ": "JWT",
			"kid": key_id(&self.signing_key.verifying_key()),
		});
		let h = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
		let p = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
		let signing_input = format!("{h}.{p}");
		let sig = self.signing_key.sign(signing_input.as_bytes());
		let s = URL_SAFE_NO_PAD.encode(sig.to_bytes());
		format!("{signing_input}.{s}")
	}

	/// The public keys that verify receipts: the active one, then the retired.
	#[must_use]
	pub fn jwks(&self) -> serde_json::Value {
		let active = self.signing_key.verifying_key();
		let mut keys = vec![jwk(&active)];
		for retired in &self.retired {
			let entry = jwk(retired);
			if !keys.contains(&entry) {
				keys.push(entry);
			}
		}
		serde_json::json!({ "keys": keys })
	}
}

/// 32 bytes in any base64 form.
fn key_bytes(value: &str) -> Option<[u8; 32]> {
	[STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
		.iter()
		.find_map(|engine| engine.decode(value).ok())?
		.try_into()
		.ok()
}

/// The RFC 7638 thumbprint, so a key's id follows from the key itself.
fn key_id(key: &VerifyingKey) -> String {
	let x = URL_SAFE_NO_PAD.encode(key.to_bytes());
	let canonical = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
	URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
}

fn jwk(key: &VerifyingKey) -> serde_json::Value {
	serde_json::json!({
		"kty": "OKP",
		"crv": "Ed25519",
		"alg": "EdDSA",
		"use": "sig",
		"kid": key_id(key),
		"x": URL_SAFE_NO_PAD.encode(key.to_bytes()),
	})
}

/// Computes `sha256=<hex>` HMAC-SHA256 webhook signature over `timestamp.payload`.
///
/// # Panics
///
/// Never panics because HMAC-SHA256 accepts keys of any length.
#[must_use]
pub fn sign_webhook_payload(secret: &str, timestamp: i64, payload: &[u8]) -> String {
	format!("sha256={}", webhook_digest(secret, timestamp, payload))
}

fn webhook_digest(secret: &str, timestamp: i64, payload: &[u8]) -> String {
	let mut mac =
		HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any secret size");
	mac.update(timestamp.to_string().as_bytes());
	mac.update(b".");
	mac.update(payload);
	hex_lower(&mac.finalize().into_bytes())
}

/// Durable event metadata comes from the job, never from the untrusted body.
pub(crate) struct WebhookEvent<'a> {
	pub kind: &'a str,
	pub id: Option<uuid::Uuid>,
	pub attempt: Option<i64>,
}

pub(crate) fn webhook_event_id(id: uuid::Uuid) -> String {
	format!("vev_{}", URL_SAFE_NO_PAD.encode(id.as_bytes()))
}

impl WebhookEvent<'_> {
	fn signed_request(
		&self,
		request: reqwest::RequestBuilder,
		keys: &WebhookKeys,
		now: chrono::DateTime<Utc>,
		payload: &[u8],
	) -> reqwest::RequestBuilder {
		let ts = now.timestamp();
		let current = webhook_digest(&keys.current, ts, payload);
		let mut signature = format!("t={ts},v1={current}");
		if let Some(previous) = keys.previous_at(now) {
			signature.push_str(",v1=");
			signature.push_str(&webhook_digest(previous, ts, payload));
		}
		let mut request = request
			.header("content-type", "application/json")
			.header("verily-event", self.kind)
			.header("verily-signature", signature)
			.header("x-verily-event", self.kind)
			.header("x-verily-timestamp", ts.to_string())
			.header("x-verily-signature-256", format!("sha256={current}"));
		if let Some(id) = self.id {
			request = request.header("verily-event-id", webhook_event_id(id));
		}
		if let Some(attempt) = self.attempt {
			request = request.header("verily-delivery-attempt", attempt.to_string());
		}
		request.body(payload.to_vec())
	}
}

/// Delivers one signed partner webhook with DNS resolution SSRF verification
/// and zero redirect following.
///
/// # Errors
///
/// Returns a static error code when URL validation, DNS resolution, SSRF IP
/// checks, or HTTP delivery fail.
pub async fn send_signed_webhook(
	url_str: &str,
	secret: &str,
	event_type: &str,
	payload: &[u8],
) -> Result<u16, &'static str> {
	let event = WebhookEvent {
		kind: event_type,
		id: None,
		attempt: None,
	};
	let response = post_signed(url_str, &WebhookKeys::single(secret), event, payload).await?;
	Ok(response.status().as_u16())
}

pub(crate) async fn post_signed(
	url_str: &str,
	keys: &WebhookKeys,
	event: WebhookEvent<'_>,
	payload: &[u8],
) -> Result<reqwest::Response, &'static str> {
	if keys.current.is_empty() {
		return Err("webhook_secret_missing");
	}
	let parsed = validate_outbound_url(url_str)?;
	let started = Instant::now();
	let address = tokio::time::timeout(CALL_TIMEOUT, address::resolve(&parsed))
		.await
		.map_err(|_| "timeout")??;
	let left = CALL_TIMEOUT.saturating_sub(started.elapsed());
	post_to(address, parsed, left, keys, event, payload).await
}

/// Makes the call to an address that has already passed the checks.
async fn post_to(
	address: SocketAddr,
	url: Url,
	timeout: Duration,
	keys: &WebhookKeys,
	event: WebhookEvent<'_>,
	payload: &[u8],
) -> Result<reqwest::Response, &'static str> {
	let mut client = reqwest::Client::builder()
		.timeout(timeout)
		.user_agent("Verily-Webhooks/1")
		.no_proxy()
		.redirect(reqwest::redirect::Policy::none());
	if let Some(name) = url.domain() {
		client = client.resolve(name, address);
	}
	let client = client.build().map_err(|_| "http_client_failed")?;

	event
		.signed_request(client.post(url), keys, Utc::now(), payload)
		.send()
		.await
		.map_err(|error| {
			if error.is_timeout() {
				"timeout"
			} else if is_tls_failure(&error) {
				"tls_failed"
			} else if error.is_connect() {
				"connection_failed"
			} else {
				"delivery_failed"
			}
		})
}

/// Whether TLS failed, as with an expired certificate. reqwest itself calls
/// that a failure to connect.
fn is_tls_failure(error: &(dyn std::error::Error + 'static)) -> bool {
	// An I/O error names the source of the error it wraps, and never that error.
	let wrapped = error
		.downcast_ref::<std::io::Error>()
		.and_then(std::io::Error::get_ref);
	error.is::<rustls::Error>()
		|| wrapped.is_some_and(|error| is_tls_failure(error))
		|| error.source().is_some_and(is_tls_failure)
}

/// Strict verdict returned by a partner pull-check endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullCheckVerdict {
	Accepted,
	Rejected,
	Pending,
}

const MAX_PULL_CHECK_RESPONSE_BYTES: usize = 4096;

/// Parses a partner pull-check response under a strict schema (`{"verdict": ...}`).
/// Rejects oversized bodies, non-JSON prose, or unknown verdicts.
#[must_use]
pub fn parse_pull_check_verdict(body: &[u8]) -> Option<PullCheckVerdict> {
	#[derive(Deserialize)]
	#[serde(deny_unknown_fields)]
	struct Answer {
		verdict: String,
		#[serde(default, deserialize_with = "reason_code")]
		reason: Option<String>,
	}
	fn reason_code<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
		String::deserialize(de).map(Some)
	}
	if body.len() > MAX_PULL_CHECK_RESPONSE_BYTES || !body.trim_ascii_start().starts_with(b"{") {
		return None;
	}
	let answer: Answer = serde_json::from_slice(body).ok()?;
	if let Some(reason) = answer.reason
		&& (!(1..=64).contains(&reason.len())
			|| !reason
				.bytes()
				.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
	{
		return None;
	}
	match answer.verdict.as_str() {
		"accepted" => Some(PullCheckVerdict::Accepted),
		"rejected" => Some(PullCheckVerdict::Rejected),
		"pending" => Some(PullCheckVerdict::Pending),
		_ => None,
	}
}

/// Sends one signed partner pull-check request (`x-verily-event: attempt.verify`)
/// with DNS-pinned SSRF protection, zero redirects, and a 4 KiB response cap.
///
/// # Errors
///
/// Returns a static error code when URL validation, DNS resolution, SSRF IP
/// checks, HTTP delivery, or response size checks fail.
pub async fn send_signed_pull_check(
	url_str: &str,
	secret: &str,
	payload: &[u8],
) -> Result<(u16, Vec<u8>), &'static str> {
	post_pull_check(url_str, &WebhookKeys::single(secret), None, payload).await
}

pub(crate) async fn post_pull_check(
	url_str: &str,
	keys: &WebhookKeys,
	id: Option<uuid::Uuid>,
	payload: &[u8],
) -> Result<(u16, Vec<u8>), &'static str> {
	let event = WebhookEvent {
		kind: "attempt.verify",
		id,
		attempt: None,
	};
	pull_answer(post_signed(url_str, keys, event, payload).await?).await
}

/// The status of an answer to a pull check, with its body when that can carry a
/// verdict. An error page can be long or slow, and nobody reads it.
async fn pull_answer(mut response: reqwest::Response) -> Result<(u16, Vec<u8>), &'static str> {
	let status = response.status();
	if status != StatusCode::OK {
		return Ok((status.as_u16(), Vec::new()));
	}
	if response
		.content_length()
		.is_some_and(|len| len > MAX_PULL_CHECK_RESPONSE_BYTES as u64)
	{
		return Err("response_too_large");
	}
	// Content-Length may be absent. Never collect an unbounded response or
	// grow the buffer to fit a chunk before checking the remaining budget.
	let mut bytes = Vec::with_capacity(MAX_PULL_CHECK_RESPONSE_BYTES);
	while let Some(chunk) = response.chunk().await.map_err(|error| {
		if error.is_timeout() {
			"timeout"
		} else {
			"delivery_failed"
		}
	})? {
		append_pull_chunk(&mut bytes, &chunk)?;
	}
	Ok((status.as_u16(), bytes))
}

fn append_pull_chunk(bytes: &mut Vec<u8>, chunk: &[u8]) -> Result<(), &'static str> {
	if chunk.len() > MAX_PULL_CHECK_RESPONSE_BYTES - bytes.len() {
		return Err("response_too_large");
	}
	bytes.extend_from_slice(chunk);
	Ok(())
}

struct HttpState {
	db: Db,
	backend: BackendHandle,
	/// For charging an App's budget.
	charging: Arc<Turns>,
	/// For what it asked for, which takes longer.
	answering: Turns,
}

/// Mounts `/api/v1/health`, `/.well-known/jwks.json`, `/api/v1/*`, and dev local evidence routes.
///
/// Liveness (`/healthz`) and readiness (`/readyz`) are owned by `leptoskit::server::Readiness`
/// on the binary host so graceful shutdown can drain probes cleanly.
pub fn router(db: Db, backend: BackendHandle) -> Router {
	let state = Arc::new(HttpState {
		db,
		backend,
		charging: Arc::new(Turns::new()),
		answering: Turns::new(),
	});
	Router::new()
		.route("/api/v1/confirmations", post(post_confirmation))
		.route("/api/v1/actions", get(actions::find).post(actions::create))
		.route("/api/v1/actions/{action_id}", get(actions::read))
		.route(
			"/api/v1/actions/{action_id}/publish",
			post(actions::publish),
		)
		.route("/api/v1/actions/{action_id}/pause", post(actions::pause))
		.route("/api/v1/links/exchange", post(post_link_exchange))
		.route("/api/v1/verification-requests", post(verification::create))
		.route(
			"/api/v1/verification-requests/{request_id}/receipt",
			post(verification::receipt),
		)
		.route("/api/v1/openapi.json", get(openapi::document))
		// Only for the routes above. The rest aren't an App's to call.
		.method_not_allowed_fallback(wrong_method)
		// Without these an App that mistypes a path gets the web app's page.
		.route("/api/v1", any(unknown_path))
		.route("/api/v1/", any(unknown_path))
		.route("/api/v1/{*path}", any(unknown_path))
		.route("/api/v1/health", get(healthz))
		.route("/.well-known/jwks.json", get(jwks))
		.route(
			"/_verily/local-evidence/{*path}",
			get(get_local_evidence)
				.head(|| async { StatusCode::METHOD_NOT_ALLOWED })
				.put(put_local_evidence)
				.layer(middleware::map_response(private_evidence_response)),
		)
		.with_state(state)
}

/// Where this server's app is, for an address in an answer.
fn origin(backend: &Backend) -> &str {
	let origin = backend.auth.as_ref().and_then(Auth::origin);
	origin.unwrap_or("https://verily.fun")
}

/// The router adds the `Allow` header.
async fn wrong_method() -> Refusal {
	Refusal::new(
		StatusCode::METHOD_NOT_ALLOWED,
		"method_not_allowed",
		"This path takes the methods in the Allow header.",
	)
}

async fn unknown_path() -> Refusal {
	Refusal::new(
		StatusCode::NOT_FOUND,
		"unknown_path",
		"The API has no such path.",
	)
}

/// What an App hears whose request stopped halfway.
pub(crate) fn half_sent() -> Response {
	Refusal::new(
		StatusCode::REQUEST_TIMEOUT,
		"timed_out",
		"The rest of the body didn't arrive. Send the whole request again.",
	)
	.into_response()
}

async fn healthz(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
	match ActionRow::query().limit(1).all(&state.db).await {
		Ok(_) => (StatusCode::OK, "ok"),
		Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "database unavailable"),
	}
}

async fn jwks(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
	let doc = state
		.backend
		.0
		.receipt_signer
		.as_ref()
		.map_or_else(|| serde_json::json!({ "keys": [] }), |s| s.jwks());
	Json(doc)
}

/// An unreachable database, or a transaction that lost a race, is over soon,
/// so the App is told to try again. Anything else is Verily's fault.
fn database_status(error: &DbError) -> StatusCode {
	if error.is_contended() || matches!(error, DbError::Connection(_)) {
		StatusCode::SERVICE_UNAVAILABLE
	} else {
		tracing::error!(%error, "a partner request failed to read the database");
		StatusCode::INTERNAL_SERVER_ERROR
	}
}

/// Waits before a transaction that lost to another one runs again, and not at
/// all before the first `attempt`, zero.
///
/// Postgres refuses the loser for as long as the winner takes to commit, so
/// tries without a pause are all spent inside one slow commit. The wait doubles
/// from 25-50 ms to 50-100 ms, and is random so that two losers part. Call it
/// first in the loop, where the last try's transaction is already dropped.
async fn wait_for_winner(attempt: u32) {
	if attempt > 0 {
		let longest = 25 << attempt.min(2);
		let wait = rand::thread_rng().gen_range(longest / 2..=longest);
		tokio::time::sleep(Duration::from_millis(wait)).await;
	}
}

/// What `work` comes to, or an error when it takes longer than `wait`. `work` is
/// given the moment that this ends, for its transactions and its turn.
///
/// It runs in a task, which goes on when its request is given up, at the end or
/// because the App hung up. So its turn lasts until Postgres is done with it, and
/// the App's next request doesn't start to wait there beside one that nobody
/// needs any more. A database that doesn't answer can't say when it's done, so
/// after [`LAST_CALL`] the work is dropped, its transaction closes its connection,
/// and the turn is free again.
///
/// Its transaction may still commit then. The App can send the same request
/// again either way, because an event id and an action's key are each stored
/// once, and nobody answers a verification request whose link the App never got.
/// A pause that did commit is refused then, because the action isn't live any
/// more. So is a code that was used up, which [`commit`] makes rare.
async fn in_time<F>(wait: Duration, work: impl FnOnce(Instant) -> F) -> Result<F::Output, Elapsed>
where
	F: Future<Output: Send> + Send + 'static,
{
	let end = Instant::now() + wait;
	let work = tokio::time::timeout_at(end + LAST_CALL, work(end));
	let done = tokio::time::timeout_at(end, tokio::spawn(work)).await?;
	done.expect("a partner request doesn't panic")
}

/// [`in_time`] for the answer to an App, which hears that it can send the request
/// again when `wait` is over.
async fn answer_in_time<T, F>(wait: Duration, work: impl FnOnce(Instant) -> F) -> Result<T, Refusal>
where
	T: Send + 'static,
	F: Future<Output = Result<T, Refusal>> + Send + 'static,
{
	in_time(wait, work).await.unwrap_or_else(|_| {
		tracing::warn!("a partner request was not answered in time");
		Err(Refusal::unavailable())
	})
}

/// Begins a serializable transaction that Postgres ends soon after `end`, or none
/// if that has passed.
async fn begin_until(db: &Db, end: Instant) -> Result<Option<Tx>, DbError> {
	ending(db.begin_serializable().await?, end).await
}

/// `tx`, which Postgres now ends soon after `end`, or none if that has passed.
///
/// Nobody hears its answer then, and it keeps what it has locked. The limits for
/// one statement or one lock start again with the next.
async fn ending(tx: Tx, end: Instant) -> Result<Option<Tx>, DbError> {
	let Some(tx) = unless_over(tx, end).await? else {
		return Ok(None);
	};
	if tx.dialect() == Dialect::Postgres {
		tx.execute(Statement::new(
			"SELECT set_config('transaction_timeout', $1, true)",
			vec![time_left(end)],
		))
		.await?;
	}
	Ok(Some(tx))
}

/// `tx`, or none if `end` has passed. It can take any time until a connection is
/// free for it, and its App has heard by then that nothing happened.
async fn unless_over(tx: Tx, end: Instant) -> Result<Option<Tx>, DbError> {
	if Instant::now() < end {
		return Ok(Some(tx));
	}
	// Dropped, it would close its connection.
	tx.rollback().await?;
	Ok(None)
}

/// The `transaction_timeout` that is over [`LINGER`] after `end`. It counts from
/// when it's set, and then Postgres closes the connection.
fn time_left(end: Instant) -> DbValue {
	let left = end.saturating_duration_since(Instant::now()) + LINGER;
	DbValue::Text(format!("{}ms", left.as_millis()))
}

/// Authenticates a request the first time that Verily looks at it, and records
/// that its key was used. What becomes of the request doesn't matter for that.
async fn use_key(
	db: &Db,
	reader: &impl Read,
	headers: &HeaderMap,
) -> Result<VerilyAppRow, StatusCode> {
	let (app, key) = authenticate(reader, headers).await?;
	record_use(db, &key);
	Ok(app)
}

/// Records that a key authenticated a request.
///
/// The request doesn't wait for the record, and a failed one is only logged. It
/// has a short transaction of its own, at Postgres's default level, so it can't
/// make a serializable transaction that read the key lose.
fn record_use(db: &Db, key: &VerilyAppKeyRow) {
	let now = Utc::now();
	let before = now - USE_STANDS_FOR;
	if key.last_used_at.is_some_and(|used| used > before) {
		return;
	}
	let (db, id) = (db.clone(), key.id);
	let end = Instant::now() + RECORD_WAIT;
	tokio::spawn(async move {
		let recorded = async {
			let Some(tx) = ending(db.begin().await?, end).await? else {
				return Ok(false);
			};
			// Requests that came together all get here. The first one writes.
			VerilyAppKeyRow::update()
				.filter(|row| {
					row.id.eq(id) & (row.last_used_at.is_null() | row.last_used_at.lte(before))
				})
				.set(|row| row.last_used_at, Some(now))
				.run(&tx)
				.await?;
			tx.commit().await?;
			Ok::<_, DbError>(true)
		};
		match tokio::time::timeout_at(end + LAST_CALL, recorded).await {
			Ok(Ok(true)) => {}
			Ok(Err(error)) => tracing::warn!(%error, "the use of an app key was not recorded"),
			Ok(Ok(false)) | Err(_) => {
				tracing::warn!("the use of an app key was not recorded in time");
			}
		}
	});
}

/// Authenticates a request again, in the transaction that answers it, because
/// its key could have been revoked since [`use_key`].
async fn authenticate_app(db: &impl Read, headers: &HeaderMap) -> Result<VerilyAppRow, StatusCode> {
	let (app, _) = authenticate(db, headers).await?;
	Ok(app)
}

async fn authenticate(
	db: &impl Read,
	headers: &HeaderMap,
) -> Result<(VerilyAppRow, VerilyAppKeyRow), StatusCode> {
	let key = working_key(db, headers).await?;
	let app = VerilyAppRow::query()
		.filter(|a| a.id.eq(key.app_id))
		.first(db)
		.await
		.map_err(|error| database_status(&error))?;
	Ok((working_app(db, app).await?, key))
}

/// The key that a request carries, unless it's wrong or revoked.
async fn working_key(db: &impl Read, headers: &HeaderMap) -> Result<VerilyAppKeyRow, StatusCode> {
	let auth = headers
		.get("authorization")
		.and_then(|v| v.to_str().ok())
		.and_then(|v| v.strip_prefix("Bearer "))
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.ok_or(StatusCode::UNAUTHORIZED)?;
	let key_hash = hex_lower(&Sha256::digest(auth.as_bytes()));
	VerilyAppKeyRow::query()
		.filter(|k| k.key_hash.eq(key_hash))
		.first(db)
		.await
		.map_err(|error| database_status(&error))?
		.filter(|key| key.revoked_at.is_none())
		.ok_or(StatusCode::UNAUTHORIZED)
}

/// The App of a working key, unless its keys don't work any more.
async fn working_app(
	db: &impl Read,
	app: Option<VerilyAppRow>,
) -> Result<VerilyAppRow, StatusCode> {
	let app = app.ok_or(StatusCode::UNAUTHORIZED)?;
	if !crate::serve::keys_work(db, &app)
		.await
		.map_err(|error| database_status(&error))?
	{
		return Err(StatusCode::UNAUTHORIZED);
	}
	Ok(app)
}

async fn post_confirmation(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	body: Body,
) -> Result<Response, Refusal> {
	let db = state.db.system("settle authenticated partner confirmation");
	// The slot is spent before the body is read: a delivery the App gets wrong
	// still counts, and the settlement loop below can never charge a second.
	let app = match confirmation::consume(&db, &state.charging, &headers).await? {
		confirmation::Budget::Charged(app) => app,
		confirmation::Budget::Limited(retry_after) => {
			return Err(confirmation::rate_limited(retry_after));
		}
	};
	let body = refusal::read_body(body).await?;
	refusal::check_content_type(&headers)?;
	let body = confirmation::parse(&body)?;
	body.validate(&headers)?;
	in_time(ANSWER_WAIT, |end| {
		settle_confirmation(state, db, headers, app, body, end)
	})
	.await
	.map_err(|_| {
		tracing::warn!("a confirmation was not settled in time");
		Refusal::unavailable()
	})
}

/// Settles a well-formed confirmation when it's its turn among the App's others,
/// and gives up at `end`.
async fn settle_confirmation(
	state: Arc<HttpState>,
	db: Db,
	headers: HeaderMap,
	app: Id<VerilyAppRow>,
	body: confirmation::ConfirmationBody,
	end: Instant,
) -> Response {
	for attempt in 0..ATTEMPTS {
		wait_for_winner(attempt).await;
		let Some(_turn) = state.answering.next(app, end).await else {
			break;
		};
		let Ok(Some(tx)) = begin_until(&db, end).await else {
			break;
		};
		// Recheck the key in the transaction that settles, because the key
		// could have been revoked since the budget was spent.
		let app = match authenticate_app(&tx, &headers).await {
			Ok(app) => app,
			Err(StatusCode::SERVICE_UNAVAILABLE) => continue,
			Err(status) => return Refusal::from(status).into_response(),
		};
		// Only a decided outcome commits: a confirmation with everything it
		// settled, or the rejection receipt that answers this event id from
		// now on. Every other failure drops the transaction, so no partial
		// write survives and the App can retry the same event.
		let result = async {
			let outcome = external::confirm(&tx, &state.backend.0, &app, &body).await?;
			tx.commit().await?;
			Ok::<_, rpc::Error>(outcome)
		}
		.await;
		match result {
			Ok(external::ConfirmationOutcome::Accepted(receipt)) => {
				return body.accepted(&receipt);
			}
			Ok(external::ConfirmationOutcome::Rejected(rejected)) => {
				return body.rejected(&rejected);
			}
			Err(error) if error.is_contended() => {}
			Err(error) => return body.failed(&error),
		}
	}
	Refusal::unavailable().into_response()
}

/// The fields of `POST /api/v1/links/exchange`, as they came.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkExchangeFields {
	code: Option<serde_json::Value>,
	redirect_uri: Option<serde_json::Value>,
	#[serde(default, deserialize_with = "refusal::sent")]
	external_user_id: Option<serde_json::Value>,
}

struct LinkExchangeBody {
	code: String,
	redirect_uri: String,
	external_user_id: Option<String>,
}

impl LinkExchangeBody {
	/// Reads the form of a request. Whether its code is any good is for
	/// [`exchange_grant`], and never said here.
	fn parse(body: &[u8]) -> Result<Self, Refusal> {
		let fields: LinkExchangeFields =
			refusal::fields(body, "code, redirectUri, externalUserId")?;
		Ok(Self {
			code: refusal::string("code", fields.code, "must be text")?,
			redirect_uri: refusal::string("redirectUri", fields.redirect_uri, "must be text")?,
			external_user_id: fields
				.external_user_id
				.map(|id| external_id(&id))
				.transpose()?,
		})
	}
}

fn external_id(value: &serde_json::Value) -> Result<String, Refusal> {
	value
		.as_str()
		.filter(|value| !value.chars().any(char::is_control))
		.map(str::trim)
		.filter(|id| (1..=128).contains(&id.chars().count()))
		.map(str::to_owned)
		.ok_or_else(|| {
			Refusal::wrong(
				"externalUserId",
				"must be 1 to 128 characters of text, without control characters",
			)
		})
}

/// One answer for every code that can't be redeemed, so that nobody learns
/// anything about a code that isn't theirs.
fn invalid_grant() -> Refusal {
	Refusal::new(
		StatusCode::BAD_REQUEST,
		"invalid_grant",
		"The code is wrong, used or expired.",
	)
}

/// The App whose live key and current clock a request carries, or the answer
/// that refuses it.
fn calling_app(
	authenticated: Result<VerilyAppRow, StatusCode>,
	headers: &HeaderMap,
) -> Result<VerilyAppRow, Refusal> {
	let app = authenticated?;
	if !fresh_timestamp(headers) {
		return Err(Refusal::invalid_timestamp());
	}
	Ok(app)
}

async fn post_link_exchange(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	body: Body,
) -> Result<Response, Refusal> {
	// Read before the App is looked at, so a key that is revoked while the body
	// arrives is refused as one.
	let body = refusal::read_body(body).await;
	answer_in_time(ANSWER_WAIT, |end| async move {
		let app = calling_app(use_key(&state.db, &state.db, &headers).await, &headers)?;
		refusal::check_content_type(&headers)?;
		let body = LinkExchangeBody::parse(&body?)?;
		// Concurrent grants for the same pair must agree even on the first link.
		for attempt in 0..ATTEMPTS {
			wait_for_winner(attempt).await;
			let Some(_turn) = state.answering.next(app.id, end).await else {
				break;
			};
			match exchange_grant(&state.db, app.id, &headers, &body, end).await {
				Ok(response) => return Ok(Json(response).into_response()),
				Err(error) if error.is_contended() => {}
				Err(error) if error.status() < 500 => return Err(invalid_grant()),
				Err(error) => return Err(Refusal::failed(&error)),
			}
		}
		Err(Refusal::unavailable())
	})
	.await
}

/// Begins the transaction that answers an App, unless `end` has passed.
async fn begin(db: &Db, end: Instant) -> rpc::Result<Tx> {
	let tx = begin_until(db, end).await.map_err(database_error)?;
	tx.ok_or_else(out_of_time)
}

/// Commits what an App is about to hear, unless less than [`LINGER`] is left for
/// that before `end`.
///
/// Nothing stops a commit that has begun. One that is still on its way at `end`
/// uses up a code, although the App hears that it can send it again. That leaves
/// the ones that take longer than [`LINGER`].
async fn commit(tx: Tx, end: Instant) -> rpc::Result<()> {
	let last_moment = end.checked_sub(LINGER).unwrap_or(end);
	let tx = unless_over(tx, last_moment).await?;
	Ok(tx.ok_or_else(out_of_time)?.commit().await?)
}

/// The App may try again, because nothing has happened.
fn out_of_time() -> rpc::Error {
	rpc::Error::retry("outOfTime")
}

/// An App may try again when the database can't be reached.
fn database_error(error: DbError) -> rpc::Error {
	match error {
		DbError::Connection(_) if !error.is_contended() => rpc::Error::retry("databaseUnavailable"),
		error => error.into(),
	}
}

async fn exchange_grant(
	db: &Db,
	app_id: Id<VerilyAppRow>,
	headers: &HeaderMap,
	body: &LinkExchangeBody,
	end: Instant,
) -> rpc::Result<serde_json::Value> {
	let tx = begin(db, end).await?;
	let code_hash = hex_lower(&Sha256::digest(body.code.as_bytes()));
	let invalid = || rpc::Error::invalid("invalid_grant");
	let code = VerilyAppLinkCodeRow::query()
		.filter(|r| r.code_hash.eq(code_hash) & r.app_id.eq(app_id) & r.exchanged_at.is_null())
		.first(&tx)
		.await?
		.ok_or_else(invalid)?;
	if code.redirect_uri != body.redirect_uri || code.expires_at <= Utc::now() {
		return Err(invalid());
	}
	// Include key revocations in the same serializable snapshot as the grant.
	match authenticate_app(&tx, headers).await {
		Ok(app) if app.id == app_id => {}
		Err(status) if status.is_server_error() => {
			return Err(rpc::Error::retry("authUnavailable"));
		}
		_ => return Err(invalid()),
	}
	crate::serve::validate_link_grant(&tx, &code).await?;

	// Old clients could create several mappings. Don't guess which identity
	// to bind or silently replace a partner's existing user.
	let mut links = VerilyAppLinkRow::query()
		.filter(|r| r.app_id.eq(app_id) & r.account_id.eq(code.account_id))
		.limit(2)
		.all(&tx)
		.await?;
	if links.len() > 1 {
		return Err(invalid());
	}
	let existing = links.pop();
	// The same id the App already knows from this person's receipts.
	let subject =
		crate::serve::verification_requests::pairwise_subject(&tx, app_id, code.account_id).await?;
	let now = Utc::now();
	let claimed = VerilyAppLinkCodeRow::update()
		.filter(|r| r.id.eq(code.id) & r.exchanged_at.is_null() & r.expires_at.gt(now))
		.set(|r| r.exchanged_at, Some(now))
		.run(&tx)
		.await?;
	if claimed != 1 {
		return Err(invalid());
	}
	let link = if let Some(mut link) = existing {
		if let Some(id) = &body.external_user_id {
			if link.external_user_id != *id && link.subject.as_ref() != Some(&link.external_user_id)
			{
				return Err(invalid());
			}
			link.external_user_id.clone_from(id);
		}
		link.subject = Some(subject.clone());
		link.save(&tx).await?;
		link
	} else {
		NewVerilyAppLinkRow {
			app_id,
			account_id: code.account_id,
			external_user_id: body
				.external_user_id
				.clone()
				.unwrap_or_else(|| subject.clone()),
			subject: Some(subject.clone()),
		}
		.insert(&tx)
		.await?
	};
	commit(tx, end).await?;
	let mut response = serde_json::json!({"subject": subject});
	if let Some(id) = &body.external_user_id {
		response["linkId"] = link.id.to_string().into();
		response["externalUserId"] = id.clone().into();
	}
	Ok(response)
}

async fn private_evidence_response(mut response: Response) -> Response {
	let headers = response.headers_mut();
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	headers.insert(
		header::X_CONTENT_TYPE_OPTIONS,
		HeaderValue::from_static("nosniff"),
	);
	response
}

async fn put_local_evidence(
	State(state): State<Arc<HttpState>>,
	Path(path): Path<String>,
	Query(query): Query<LocalEvidenceQuery>,
	headers: HeaderMap,
	body: Body,
) -> Result<impl IntoResponse, StatusCode> {
	let EvidenceStore::Local(local) = &*state.backend.0.evidence_store else {
		return Err(StatusCode::NOT_FOUND);
	};
	let mut types = headers.get_all(header::CONTENT_TYPE).iter();
	let mime = types
		.next()
		.and_then(|v| v.to_str().ok())
		.ok_or(StatusCode::FORBIDDEN)?;
	if types.next().is_some() || !local.authorizes_put(&path, mime, &query, Utc::now()) {
		return Err(StatusCode::FORBIDDEN);
	}

	// Only a signed, open reservation can raise the body limit for a video.
	let reservation = EvidenceUploadReservationRow::query()
		.filter(|r| {
			r.object_key.eq(path.clone()) & r.confirmed_at.is_null() & r.expires_at.gt(Utc::now())
		})
		.first(&state.db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
		.ok_or(StatusCode::FORBIDDEN)?;
	if reservation.mime_type != mime {
		return Err(StatusCode::FORBIDDEN);
	}
	let length =
		usize::try_from(reservation.max_byte_length).map_err(|_| StatusCode::BAD_REQUEST)?;
	let bytes = to_bytes(body, length)
		.await
		.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
	if bytes.is_empty() || bytes.len() != length {
		return Err(StatusCode::BAD_REQUEST);
	}
	if reservation.expires_at <= Utc::now() {
		return Err(StatusCode::FORBIDDEN);
	}
	let (version_id, inspection) = local
		.put_bytes(&path, mime, &bytes)
		.map_err(|_| StatusCode::BAD_REQUEST)?;
	Ok((
		StatusCode::OK,
		[("x-amz-version-id", version_id)],
		Json(serde_json::json!({
			"versionId": inspection.version_id,
			"sha256": inspection.sha256_digest,
			"byteLength": inspection.byte_length,
		})),
	))
}

async fn get_local_evidence(
	State(state): State<Arc<HttpState>>,
	Path(path): Path<String>,
	Query(query): Query<LocalEvidenceQuery>,
) -> Result<impl IntoResponse, StatusCode> {
	let EvidenceStore::Local(local) = &*state.backend.0.evidence_store else {
		return Err(StatusCode::NOT_FOUND);
	};
	let version_id = local
		.authorized_version(&path, &query, Utc::now())
		.ok_or(StatusCode::FORBIDDEN)?;
	let (bytes, mime) = local
		.read_bytes(&path, version_id)
		.map_err(|_| StatusCode::NOT_FOUND)?;
	Ok((StatusCode::OK, [("content-type", mime)], bytes))
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	/// What an App does: find the key by `kid`, then check the signature.
	fn verifies(token: &str, jwks: &serde_json::Value) -> bool {
		let (signed, signature) = token.rsplit_once('.').unwrap();
		let header = URL_SAFE_NO_PAD
			.decode(signed.split('.').next().unwrap())
			.unwrap();
		let header: serde_json::Value = serde_json::from_slice(&header).unwrap();
		assert_eq!(
			(&header["alg"], &header["typ"]),
			(&"EdDSA".into(), &"JWT".into())
		);
		let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
		let signature = ed25519_dalek::Signature::from_slice(&signature).unwrap();
		jwks["keys"].as_array().unwrap().iter().any(|key| {
			let x = key_bytes(key["x"].as_str().unwrap()).unwrap();
			key["kid"] == header["kid"]
				&& VerifyingKey::from_bytes(&x)
					.unwrap()
					.verify_strict(signed.as_bytes(), &signature)
					.is_ok()
		})
	}

	#[test]
	fn receipts_signed_before_a_rotation_keep_verifying() {
		let claims = serde_json::json!({ "status": "verified" });
		let old = ReceiptSigner::from_seed([7; 32], Vec::new());
		let token = old.sign_jws(&claims);
		assert!(verifies(&token, &old.jwks()));

		let retired = old.signing_key.verifying_key();
		let settings = std::collections::HashMap::from([
			(
				"VERILY_RECEIPT_SIGNING_PRIVATE_KEY".to_owned(),
				STANDARD.encode([8; 32]),
			),
			(
				"VERILY_RECEIPT_RETIRED_PUBLIC_KEYS".to_owned(),
				format!(
					"{0}, {1},",
					STANDARD.encode(retired.to_bytes()),
					URL_SAFE_NO_PAD.encode(retired.to_bytes())
				),
			),
		]);
		let new = ReceiptSigner::configured(&settings, true).unwrap().unwrap();
		let jwks = new.jwks();
		assert_eq!(jwks["keys"].as_array().unwrap().len(), 2);
		assert!(verifies(&token, &jwks));
		assert!(verifies(&new.sign_jws(&claims), &jwks));
		assert!(!verifies(&new.sign_jws(&claims), &old.jwks()));
	}

	/// The receipt that `docs/platform.md` gives an App's developer to try their
	/// own check with says what the document shows, and only its own key fits.
	#[test]
	fn the_receipt_in_the_docs_is_signed_like_a_real_one() {
		let docs = include_str!("../../docs/platform.md");
		let (_, section) = docs.split_once("### Receipt\n").unwrap();
		let (shown, section) = section
			.split_once("### Check a receipt's signature\n")
			.unwrap();
		let (_, shown) = shown.split_once("```json\n").unwrap();
		let (shown, _) = shown.split_once("\n```").unwrap();
		let shown: serde_json::Value = serde_json::from_str(shown).unwrap();
		let app = shown["aud"].as_str().unwrap();
		assert!(section.contains(&format!("`{app}`")));
		// An App may check that an id looks like one.
		let person = shown["sub"].as_str().unwrap().strip_prefix("vls_");
		assert_eq!(person.unwrap().len(), 22);

		let (_, example) = section.split_once("const receipt = [\n").unwrap();
		let (parts, example) = example.split_once("].join(\".\");\n").unwrap();
		let parts: Vec<_> = parts
			.lines()
			.map(|line| line.trim().trim_end_matches(',').trim_matches('"'))
			.collect();
		let token = parts.join(".");
		let (_, key) = example.split_once("const keys = [\n").unwrap();
		let (key, _) = key.split_once(",\n];").unwrap();
		let key: serde_json::Value = serde_json::from_str(key.trim()).unwrap();
		let claims = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
		assert_eq!(
			serde_json::from_slice::<serde_json::Value>(&claims).unwrap(),
			shown
		);
		assert!(verifies(&token, &serde_json::json!({ "keys": [key] })));
		let real = ReceiptSigner::from_seed([7; 32], Vec::new());
		assert!(!verifies(&token, &real.jwks()));
	}

	#[test]
	fn a_key_id_is_the_rfc_7638_thumbprint() {
		// The key and thumbprint printed in RFC 8037, appendix A.3.
		let key = key_bytes("11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo").unwrap();
		let key = VerifyingKey::from_bytes(&key).unwrap();
		assert_eq!(key_id(&key), "kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k");
	}

	#[test]
	fn an_unusable_retired_key_stops_the_server() {
		let settings = std::collections::HashMap::from([
			(
				"VERILY_RECEIPT_SIGNING_PRIVATE_KEY".to_owned(),
				STANDARD.encode([8; 32]),
			),
			(
				"VERILY_RECEIPT_RETIRED_PUBLIC_KEYS".to_owned(),
				"short".to_owned(),
			),
		]);
		let error = ReceiptSigner::configured(&settings, true).err().unwrap();
		assert!(error.contains("VERILY_RECEIPT_RETIRED_PUBLIC_KEYS"));
	}

	#[test]
	fn hmac_webhook_signature_is_deterministic_hex() {
		let sig = sign_webhook_payload("whsec_test", 1_700_000_000, br#"{"ok":true}"#);
		assert!(sig.starts_with("sha256="));
		assert_eq!(sig.len(), 7 + 64);
	}

	#[tokio::test]
	async fn upgraded_webhook_keeps_its_secret_until_rotation_and_overlap_expiry() {
		use crate::MIGRATIONS;
		use crate::webhook::WebhookMaster;

		let upgrade = MIGRATIONS
			.iter()
			.position(|migration| migration.name == "20261212T220000_webhook_signing")
			.unwrap();
		let db = leptoskit_db::testing::sqlite_migrated(&MIGRATIONS[..upgrade]).await;
		db.run_script("INSERT INTO auth_accounts (id, created_at) VALUES (zeroblob(16), '2026-01-01T00:00:00.000Z');
			INSERT INTO verily_apps (id, owner_id, name, slug, webhook_secret, active, created_at, updated_at)
			SELECT x'0198bc264be57ca094d2000000000a01', id, 'App', 'app', 'whsec_old', 1, created_at, created_at FROM auth_accounts;")
			.await.unwrap();
		db.migrate(MIGRATIONS).await.unwrap();
		let mut app = VerilyAppRow::query().first(&db).await.unwrap().unwrap();
		let raw: Vec<u8> = (0..32).collect();
		let master = WebhookMaster::configured(Some(&URL_SAFE_NO_PAD.encode(raw)), true).unwrap();
		let now = chrono::DateTime::from_timestamp(1_791_820_800, 0).unwrap();
		let old = master.keys(&app).unwrap();
		assert_eq!(old.current, "whsec_old");
		assert_eq!(old.previous_at(now), None);

		app.webhook_secret_version = 1;
		app.webhook_secret_rotated_at = Some(now);
		app.webhook_key_id = Some(master.id.clone());
		let keys = master.keys(&app).unwrap();
		assert_eq!(
			keys.current,
			"whsec_zKAtA40WdYM4EOdSbfS10Q3tAdpsktgbf-oPo7Nffuw"
		);
		assert_eq!(keys.previous_at(now), Some("whsec_old"));
		assert_eq!(keys.previous_at(now + chrono::Duration::hours(24)), None);
		assert!(WebhookMaster::development().keys(&app).is_err());

		app.webhook_secret_version = 2;
		app.legacy_webhook_secret = None;
		let rotated = master.keys(&app).unwrap();
		assert_eq!(
			rotated.current,
			"whsec_BG7-VwWysXJGB1zGdFoYvx2UHavfK-k7eCM9lrUtIHk"
		);
		let deadline = now + chrono::Duration::hours(24);
		assert_eq!(
			rotated.previous_at(deadline - chrono::Duration::milliseconds(1)),
			Some(keys.current.as_str())
		);
		assert_eq!(rotated.previous_at(deadline), None);
		for (kind, attempt) in [
			("attempt.verified", Some(3)),
			("webhook.test", Some(3)),
			("attempt.verify", None),
		] {
			let event = WebhookEvent {
				kind,
				id: Some(app.id.uuid()),
				attempt,
			};
			check_webhook_headers(&event, &rotated, now);
		}
	}

	/// The call that `docs/platform.md` gives an App's developer to try their own
	/// check with.
	#[test]
	fn the_call_in_the_docs_is_signed_like_a_real_one() {
		const SECRET: &str = "whsec_example";
		const TIME: i64 = 1_791_820_900;
		let docs = include_str!("../../docs/platform.md");
		let (_, section) = docs.split_once("### Check a webhook's signature").unwrap();
		let (words, example) = section.split_once("```http\n").unwrap();
		assert!(words.contains(&format!("Its secret is `{SECRET}`")));
		assert!(words.contains(&format!("has to stand at {TIME}:")));
		let (example, _) = example.split_once("\n```").unwrap();
		let (header, body) = example.split_once("\n\n").unwrap();
		let event = WebhookEvent {
			kind: "webhook.test",
			id: None,
			attempt: None,
		};
		let request = event
			.signed_request(
				reqwest::Client::new().post("https://example.invalid/"),
				&WebhookKeys::single(SECRET),
				chrono::DateTime::from_timestamp(TIME, 0).unwrap(),
				body.as_bytes(),
			)
			.build()
			.unwrap();
		let signature = request.headers()["verily-signature"].to_str().unwrap();
		assert_eq!(header, format!("Verily-Signature: {signature}"));
	}

	fn check_webhook_headers(
		event: &WebhookEvent<'_>,
		keys: &WebhookKeys,
		now: chrono::DateTime<Utc>,
	) {
		// Fixed legacy HMAC vectors computed independently with OpenSSL.
		const BODY: &[u8] = br#"{"id":"vev_x","type":"attempt.verified"}"#;
		const CURRENT: &str = "a437511388a337185af2fa2e125ee0d5b16c8cb344fcd6b09dd39e7a31fbb5e1";
		const PREVIOUS: &str = "6933db379a2750792242a12b68e32121d2c914722d508a2525cc52f97a4c2b35";
		let request = |time| {
			event
				.signed_request(
					reqwest::Client::new().post("https://example.invalid/"),
					keys,
					time,
					BODY,
				)
				.build()
				.unwrap()
		};
		let signed = request(now);
		assert_eq!(signed.body().unwrap().as_bytes().unwrap(), BODY);
		let headers = signed.headers();
		crate::openapi::check_call_headers(event.kind, headers);
		assert_eq!(
			headers["verily-signature"],
			format!("t=1791820800,v1={CURRENT},v1={PREVIOUS}")
		);
		assert_eq!(headers["verily-event-id"], "vev_AZi8JkvlfKCU0gAAAAAKAQ");
		assert_eq!(headers["verily-event"], event.kind);
		assert_eq!(
			headers
				.get("verily-delivery-attempt")
				.map(|v| v.to_str().unwrap()),
			event.attempt.map(|_| "3")
		);
		assert_eq!(headers["x-verily-event"], event.kind);
		assert_eq!(headers["x-verily-timestamp"], "1791820800");
		assert_eq!(
			headers["x-verily-signature-256"],
			format!("sha256={CURRENT}")
		);
		assert_eq!(
			sign_webhook_payload(&keys.current, now.timestamp(), BODY),
			format!("sha256={CURRENT}")
		);
		let expired = request(now + chrono::Duration::hours(24));
		assert_eq!(
			expired.headers()["verily-signature"]
				.to_str()
				.unwrap()
				.matches("v1=")
				.count(),
			1
		);
	}

	/// What comes of a call to a server that sends `answer`, or that never
	/// says a word. It has passed the address checks, which refuse this one.
	async fn call(scheme: &str, answer: Option<&'static [u8]>) -> Result<u16, &'static str> {
		use tokio::io::AsyncReadExt as _;
		use tokio::io::AsyncWriteExt as _;

		let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = server.local_addr().unwrap();
		let url = format!("{scheme}://partner.example:{}/hook", address.port());
		let url = Url::parse(&url).unwrap();
		let keys = WebhookKeys::single("whsec_test");
		let event = WebhookEvent {
			kind: "webhook.test",
			id: None,
			attempt: Some(1),
		};
		let patience = Duration::from_millis(if answer.is_some() { 5_000 } else { 50 });
		let answers = async {
			let (mut call, _) = server.accept().await.unwrap();
			let _ = call.read(&mut [0; 4096]).await.unwrap();
			let Some(answer) = answer else {
				return std::future::pending().await;
			};
			call.write_all(answer).await.unwrap();
		};
		let response = post_to(address, url, patience, &keys, event, b"{}");
		tokio::pin!(answers, response);
		let response = tokio::select! {
			response = &mut response => response,
			() = &mut answers => response.await,
		};
		response.map(|response| response.status().as_u16())
	}

	/// A database that doesn't answer can't end a transaction either, and the
	/// App's next request waits for this one's turn.
	#[tokio::test]
	async fn work_that_never_ends_gives_its_turn_back() {
		let turn = Arc::new(tokio::sync::Mutex::new(()));
		let held = turn.clone().lock_owned().await;
		let asked = in_time(Duration::from_millis(20), |_| async move {
			let _held = held;
			std::future::pending::<()>().await;
		});
		assert!(asked.await.is_err());
		assert!(turn.try_lock().is_err(), "Postgres gets to end it first");
		let next = tokio::time::timeout(Duration::from_secs(5), turn.lock());
		assert!(next.await.is_ok());
	}

	#[tokio::test]
	async fn a_call_without_an_answer_says_why() {
		let ok = b"HTTP/1.1 204 No Content\r\n\r\n";
		assert_eq!(call("http", Some(ok)).await, Ok(204));
		assert_eq!(call("http", None).await, Err("timeout"));
		assert_eq!(call("https", None).await, Err("timeout"));
		// It hangs up, or says something that isn't HTTP.
		assert_eq!(call("http", Some(b"")).await, Err("delivery_failed"));
		assert_eq!(
			call("http", Some(b"hi\r\n\r\n")).await,
			Err("delivery_failed")
		);
		// It has no certificate, or refuses the handshake.
		assert_eq!(call("https", Some(ok)).await, Err("tls_failed"));
		let refusal = b"\x15\x03\x03\x00\x02\x02\x28";
		assert_eq!(call("https", Some(refusal)).await, Err("tls_failed"));

		let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = closed.local_addr().unwrap();
		drop(closed);
		let keys = WebhookKeys::single("whsec_test");
		let event = WebhookEvent {
			kind: "webhook.test",
			id: None,
			attempt: None,
		};
		let url = Url::parse(&format!("https://partner.example:{}/", address.port())).unwrap();
		let refused = post_to(address, url, CALL_TIMEOUT, &keys, event, b"{}").await;
		assert_eq!(refused.err(), Some("connection_failed"));
	}

	/// Somebody whose server fails has to read that, however it says so.
	#[tokio::test]
	async fn only_an_answer_that_can_carry_a_verdict_is_read() {
		use tokio::io::AsyncReadExt as _;
		use tokio::io::AsyncWriteExt as _;

		const VERDICT: &[u8] = br#"{"verdict":"accepted"}"#;
		let long = vec![b' '; MAX_PULL_CHECK_RESPONSE_BYTES + 1];
		for (status, length, body, heard) in [
			(200, VERDICT.len(), VERDICT, Ok((200, VERDICT.to_vec()))),
			(200, long.len(), &long, Err("response_too_large")),
			// The rest of these never comes.
			(200, VERDICT.len(), &VERDICT[..9], Err("timeout")),
			(500, VERDICT.len(), &VERDICT[..9], Ok((500, Vec::new()))),
			(500, long.len(), &long, Ok((500, Vec::new()))),
			(201, VERDICT.len(), VERDICT, Ok((201, Vec::new()))),
		] {
			let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
			let address = server.local_addr().unwrap();
			let mut answer =
				format!("HTTP/1.1 {status} So\r\ncontent-length: {length}\r\n\r\n").into_bytes();
			answer.extend_from_slice(body);
			tokio::spawn(async move {
				let (mut call, _) = server.accept().await.unwrap();
				let _ = call.read(&mut [0; 4096]).await.unwrap();
				let _ = call.write_all(&answer).await;
				std::future::pending::<()>().await;
			});
			let client = reqwest::Client::builder()
				.no_proxy()
				.timeout(Duration::from_secs(1))
				.build()
				.unwrap();
			let response = client.get(format!("http://{address}/")).send().await;
			assert_eq!(
				pull_answer(response.unwrap()).await,
				heard,
				"{status} {length}"
			);
		}
	}

	#[test]
	fn pull_body_limit_rejects_overflow_before_copying_the_chunk() {
		let mut body = Vec::with_capacity(MAX_PULL_CHECK_RESPONSE_BYTES);
		let capacity = body.capacity();
		append_pull_chunk(&mut body, &[0; MAX_PULL_CHECK_RESPONSE_BYTES - 1]).unwrap();
		assert_eq!(
			append_pull_chunk(&mut body, b"ab"),
			Err("response_too_large")
		);
		assert_eq!(body.len(), MAX_PULL_CHECK_RESPONSE_BYTES - 1);
		append_pull_chunk(&mut body, b"a").unwrap();
		assert_eq!(body.len(), MAX_PULL_CHECK_RESPONSE_BYTES);
		assert_eq!(
			append_pull_chunk(&mut body, b"b"),
			Err("response_too_large")
		);
		assert_eq!(body.capacity(), capacity);
	}

	#[test]
	fn pull_check_verdict_parser_enforces_strict_schema() {
		assert_eq!(
			parse_pull_check_verdict(br#"{"verdict":"accepted"}"#),
			Some(PullCheckVerdict::Accepted)
		);
		assert_eq!(
			parse_pull_check_verdict(br#"{"verdict":"rejected"}"#),
			Some(PullCheckVerdict::Rejected)
		);
		assert_eq!(
			parse_pull_check_verdict(br#"{"verdict":"pending"}"#),
			Some(PullCheckVerdict::Pending)
		);
		assert_eq!(parse_pull_check_verdict(br#"{"verdict":"approved"}"#), None);
		assert_eq!(
			parse_pull_check_verdict(br#"{"verdict":"accepted","reason":"walk_1"}"#),
			Some(PullCheckVerdict::Accepted)
		);
		for invalid in [
			r#"["accepted"]"#,
			r#"{"verdict":"accepted ","reason":"ok"}"#,
			r#"{"verdict":"accepted","verdict":"rejected"}"#,
			r#"{"verdict":"accepted","extra":true}"#,
			r#"{"verdict":"accepted","reason":null}"#,
			r#"{"verdict":"accepted","reason":"not a code"}"#,
			r#"{"verdict":{"accepted":null}}"#,
		] {
			assert_eq!(parse_pull_check_verdict(invalid.as_bytes()), None);
		}
		assert_eq!(parse_pull_check_verdict(b"accepted"), None);
		assert_eq!(parse_pull_check_verdict(b""), None);
		let oversized = vec![b' '; MAX_PULL_CHECK_RESPONSE_BYTES + 1];
		assert_eq!(parse_pull_check_verdict(&oversized), None);
	}

	#[test]
	fn the_document_takes_the_verdicts_that_the_server_takes() {
		let document = &crate::openapi::DOCUMENT;
		let verdict = document.part("/components/schemas/Verdict");
		let [longest, too_long] = [64, 65].map(|length| "a".repeat(length));
		for (answer, taken) in [
			(json!({"verdict": "accepted"}), true),
			(json!({"verdict": "rejected"}), true),
			(json!({"verdict": "pending"}), true),
			(json!({"verdict": "approved"}), false),
			(json!({"verdict": null}), false),
			(json!({"verdict": "accepted", "reason": longest}), true),
			(json!({"verdict": "accepted", "reason": too_long}), false),
			(json!({"verdict": "accepted", "reason": "walk_1"}), true),
			(json!({"verdict": "accepted", "reason": "Walk"}), false),
			(json!({"verdict": "accepted", "reason": ""}), false),
			(json!({"verdict": "accepted", "reason": null}), false),
			(json!({"verdict": "accepted", "extra": true}), false),
			(json!({"reason": "walk_1"}), false),
			(json!(["accepted"]), false),
		] {
			let parsed = parse_pull_check_verdict(answer.to_string().as_bytes());
			assert_eq!(parsed.is_some(), taken, "{answer}");
			assert_eq!(document.fits(&verdict, &answer).is_ok(), taken, "{answer}");
		}
	}
}
