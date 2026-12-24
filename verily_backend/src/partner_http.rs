//! Partner HTTP API (`/api/v1/*`), Ed25519 receipt JWKS (`/.well-known/jwks.json`),
//! database health probe (`/healthz`), local development evidence upload route
//! (`/_verily/local-evidence/*`), and SSRF-safe HMAC-SHA256 webhook delivery.

pub(crate) mod confirmation;

pub(crate) use confirmation::ConfirmationBody;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use crate::schema::VerilyAppLinkRow;
use crate::webhook::WebhookKeys;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use chrono::Utc;
use ed25519_dalek::Signer;
use ed25519_dalek::SigningKey;
use ed25519_dalek::VerifyingKey;
use hmac::Hmac;
use hmac::Mac;
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Path;
use leptoskit_axum::axum::extract::Query;
use leptoskit_axum::axum::extract::State;
use leptoskit_axum::axum::extract::rejection::JsonRejection;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::HeaderValue;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::middleware;
use leptoskit_axum::axum::response::IntoResponse;
use leptoskit_axum::axum::response::Response;
use leptoskit_axum::axum::routing::get;
use leptoskit_axum::axum::routing::post;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_rpc as rpc;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionDefinitionStatus;
use verily_verification::asn1::hex_lower;
use verily_verification::storage::EvidenceStore;
use verily_verification::storage::LocalEvidenceQuery;

use crate::schema::EvidenceUploadReservationRow;
use crate::schema::NewVerificationRequestRow;
use crate::schema::NewVerilyAppLinkRow;
use crate::schema::VerificationRequestRow;
use crate::schema::VerilyAppKeyRow;
use crate::schema::VerilyAppLinkCodeRow;
use crate::schema::VerilyAppRow;
use crate::serve::BackendHandle;
use crate::serve::external;

type HmacSha256 = Hmac<Sha256>;

/// Ed25519 JWS receipt signer supporting active key + retired verification keys
/// published at `/.well-known/jwks.json`.
#[derive(Clone)]
pub struct ReceiptSigner {
	kid: String,
	signing_key: SigningKey,
	retired_public_keys: Vec<(String, VerifyingKey)>,
}

impl ReceiptSigner {
	const DEVELOPMENT_SEED: [u8; 32] = [0x56; 32];
	// Decoded public default from [profiles.test] in monosecret.toml.
	const TEST_SEED: [u8; 32] = *b"public-test-only-receipt-seed-00";

	/// Deterministic development signer for debug/test hosts without secrets.
	#[must_use]
	pub fn development() -> Self {
		Self::from_seed(
			"verily-dev-ed25519-1".to_owned(),
			Self::DEVELOPMENT_SEED,
			Vec::new(),
		)
	}

	/// Builds a signer from a 32-byte Ed25519 seed (e.g. decoded from
	/// `VERILY_RECEIPT_SIGNING_PRIVATE_KEY`).
	#[must_use]
	pub fn from_seed(
		kid: String,
		seed: [u8; 32],
		retired_public_keys: Vec<(String, VerifyingKey)>,
	) -> Self {
		Self {
			kid,
			signing_key: SigningKey::from_bytes(&seed),
			retired_public_keys,
		}
	}

	/// The signer `VERILY_RECEIPT_SIGNING_PRIVATE_KEY` names: a 32-byte seed in
	/// any base64 form, since secret managers write the padded one.
	///
	/// Unset is `None`, and no receipts are signed. A value that is set but
	/// cannot be used is an error, so a server never drops receipts silently.
	pub(crate) fn configured(
		env_map: &std::collections::HashMap<String, String>,
		production: bool,
	) -> Result<Option<Self>, &'static str> {
		let value = |name: &str| {
			env_map
				.get(name)
				.map(|value| value.trim())
				.filter(|value| !value.is_empty())
		};
		let Some(raw) = value("VERILY_RECEIPT_SIGNING_PRIVATE_KEY") else {
			return Ok(None);
		};
		let seed: [u8; 32] = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
			.iter()
			.find_map(|engine| engine.decode(raw).ok())
			.and_then(|bytes| bytes.try_into().ok())
			.ok_or("VERILY_RECEIPT_SIGNING_PRIVATE_KEY must encode exactly 32 bytes in base64")?;
		if production && (seed == Self::DEVELOPMENT_SEED || seed == Self::TEST_SEED) {
			return Err("VERILY_RECEIPT_SIGNING_PRIVATE_KEY must not use a public default");
		}
		let kid = value("VERILY_RECEIPT_SIGNING_KEY_ID").unwrap_or("verily-ed25519-1");
		Ok(Some(Self::from_seed(kid.to_owned(), seed, Vec::new())))
	}

	/// Signs a compact `EdDSA` (Ed25519) JWS over `claims`.
	#[must_use]
	pub fn sign_jws(&self, claims: &serde_json::Value) -> String {
		let header = serde_json::json!({
			"alg": "EdDSA",
			"typ": "JWT",
			"kid": self.kid,
		});
		let h = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
		let p = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
		let signing_input = format!("{h}.{p}");
		let sig = self.signing_key.sign(signing_input.as_bytes());
		let s = URL_SAFE_NO_PAD.encode(sig.to_bytes());
		format!("{signing_input}.{s}")
	}

	/// Public JWKS document advertising the active key plus any retired keys.
	#[must_use]
	pub fn jwks(&self) -> serde_json::Value {
		let mut keys = Vec::with_capacity(1 + self.retired_public_keys.len());
		keys.push(jwk_entry(&self.kid, &self.signing_key.verifying_key()));
		for (kid, vk) in &self.retired_public_keys {
			keys.push(jwk_entry(kid, vk));
		}
		serde_json::json!({ "keys": keys })
	}
}

fn jwk_entry(kid: &str, vk: &VerifyingKey) -> serde_json::Value {
	serde_json::json!({
		"kty": "OKP",
		"crv": "Ed25519",
		"alg": "EdDSA",
		"use": "sig",
		"kid": kid,
		"x": URL_SAFE_NO_PAD.encode(vk.to_bytes()),
	})
}

/// Validates an outbound partner webhook / pull-check URL against SSRF:
/// must be `https://`, no userinfo, and cannot literal-target loopback/private/link-local IPs.
///
/// # Errors
///
/// Returns a static error code when the URL is malformed, non-HTTPS, contains
/// userinfo, or targets a private/loopback host or IP literal.
pub fn validate_outbound_url(raw: &str) -> Result<url::Url, &'static str> {
	let parsed = url::Url::parse(raw.trim()).map_err(|_| "invalid_url")?;
	if parsed.scheme() != "https" {
		return Err("https_required");
	}
	if !parsed.username().is_empty() || parsed.password().is_some() {
		return Err("userinfo_forbidden");
	}
	let host = parsed.host_str().ok_or("missing_host")?;
	let host_lower = host.to_ascii_lowercase();
	let private_tld = host_lower
		.rsplit('.')
		.next()
		.is_some_and(|tld| matches!(tld, "local" | "internal"));
	if host_lower == "localhost" || private_tld {
		return Err("private_host_forbidden");
	}
	if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
		&& is_forbidden_ip(ip)
	{
		return Err("private_ip_forbidden");
	}
	Ok(parsed)
}

/// Checks whether a resolved IP address is private, loopback, link-local, or unspecified.
#[must_use]
pub const fn is_forbidden_ip(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(v4) => {
			v4.is_loopback()
				|| v4.is_private()
				|| v4.is_link_local()
				|| v4.is_unspecified()
				|| v4.is_broadcast()
				|| v4.is_multicast()
				|| (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64) // CGNAT 100.64.0.0/10
		}
		IpAddr::V6(v6) => {
			if let Some(v4) = v6.to_ipv4_mapped() {
				return is_forbidden_ip(IpAddr::V4(v4));
			}
			v6.is_loopback()
				|| v6.is_unspecified()
				|| v6.is_multicast()
				|| (v6.segments()[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
				|| (v6.segments()[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
		}
	}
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
	let host = parsed.host_str().ok_or("missing_host")?;
	let port = parsed.port_or_known_default().unwrap_or(443);

	let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
		.await
		.map_err(|_| "dns_failed")?
		.collect();
	if addrs.is_empty() || addrs.iter().any(|addr| is_forbidden_ip(addr.ip())) {
		return Err("private_ip_forbidden");
	}
	let pinned_addr = addrs[0];

	let client = reqwest::Client::builder()
		.timeout(Duration::from_secs(10))
		.no_proxy()
		.redirect(reqwest::redirect::Policy::none())
		.resolve(host, pinned_addr)
		.build()
		.map_err(|_| "http_client_failed")?;

	event
		.signed_request(client.post(parsed), keys, Utc::now(), payload)
		.send()
		.await
		.map_err(|_| "delivery_failed")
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
	let mut response = post_signed(url_str, keys, event, payload).await?;
	let status = response.status().as_u16();
	if response
		.content_length()
		.is_some_and(|len| len > MAX_PULL_CHECK_RESPONSE_BYTES as u64)
	{
		return Err("response_too_large");
	}
	// Content-Length may be absent. Never collect an unbounded response or
	// grow the buffer to fit a chunk before checking the remaining budget.
	let mut bytes = Vec::with_capacity(MAX_PULL_CHECK_RESPONSE_BYTES);
	while let Some(chunk) = response.chunk().await.map_err(|_| "delivery_failed")? {
		append_pull_chunk(&mut bytes, &chunk)?;
	}
	Ok((status, bytes))
}

fn append_pull_chunk(bytes: &mut Vec<u8>, chunk: &[u8]) -> Result<(), &'static str> {
	if chunk.len() > MAX_PULL_CHECK_RESPONSE_BYTES - bytes.len() {
		return Err("response_too_large");
	}
	bytes.extend_from_slice(chunk);
	Ok(())
}

#[derive(Clone)]
struct HttpState {
	db: Db,
	backend: BackendHandle,
}

/// Mounts `/api/v1/health`, `/.well-known/jwks.json`, `/api/v1/*`, and dev local evidence routes.
///
/// Liveness (`/healthz`) and readiness (`/readyz`) are owned by `leptoskit::server::Readiness`
/// on the binary host so graceful shutdown can drain probes cleanly.
pub fn router(db: Db, backend: BackendHandle) -> Router {
	let state = Arc::new(HttpState { db, backend });
	Router::new()
		.route("/api/v1/health", get(healthz))
		.route("/.well-known/jwks.json", get(jwks))
		.route("/api/v1/confirmations", post(post_confirmation))
		.route("/api/v1/actions", post(post_partner_action))
		.route(
			"/api/v1/actions/{action_id}/publish",
			post(post_partner_publish),
		)
		.route(
			"/api/v1/actions/{action_id}/pause",
			post(post_partner_pause),
		)
		.route("/api/v1/links/exchange", post(post_link_exchange))
		.route(
			"/api/v1/verification-requests",
			post(post_verification_request),
		)
		.route(
			"/api/v1/verification-requests/{request_id}/receipt",
			get(get_verification_receipt),
		)
		.route(
			"/_verily/local-evidence/{*path}",
			get(get_local_evidence)
				.head(|| async { StatusCode::METHOD_NOT_ALLOWED })
				.put(put_local_evidence)
				.layer(middleware::map_response(private_evidence_response)),
		)
		.with_state(state)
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

async fn authenticate_app(db: &impl Read, headers: &HeaderMap) -> Result<VerilyAppRow, StatusCode> {
	let auth = headers
		.get("authorization")
		.and_then(|v| v.to_str().ok())
		.and_then(|v| v.strip_prefix("Bearer "))
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.ok_or(StatusCode::UNAUTHORIZED)?;
	let key_hash = hex_lower(&Sha256::digest(auth.as_bytes()));
	let key = VerilyAppKeyRow::query()
		.filter(|k| k.key_hash.eq(key_hash))
		.first(db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
		.ok_or(StatusCode::UNAUTHORIZED)?;
	if key.revoked_at.is_some() {
		return Err(StatusCode::UNAUTHORIZED);
	}
	let app = VerilyAppRow::query()
		.filter(|a| a.id.eq(key.app_id))
		.first(db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
		.ok_or(StatusCode::UNAUTHORIZED)?;
	if !app.active {
		return Err(StatusCode::FORBIDDEN);
	}
	Ok(app)
}

async fn post_confirmation(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	body: Body,
) -> Response {
	let db = state.db.system("settle authenticated partner confirmation");
	// The slot is spent before the body is read: a delivery the App gets wrong
	// still counts, and the settlement loop below can never charge a second.
	match confirmation::consume(&db, &headers).await {
		Ok(confirmation::Budget::Charged) => {}
		Ok(confirmation::Budget::Limited(retry_after)) => {
			return confirmation::rate_limited(retry_after);
		}
		Err(status) => return status.into_response(),
	}
	let Ok(bytes) = to_bytes(body, confirmation::MAX_BODY_BYTES).await else {
		return confirmation::payload_too_large();
	};
	let body = match confirmation::parse(&headers, &bytes) {
		Ok(body) => body,
		Err(refusal) => return refusal.response(),
	};
	if let Some(error) = body.validation_error(&headers) {
		return error;
	}
	for _ in 0..3 {
		let Ok(tx) = db.begin_serializable().await else {
			return StatusCode::SERVICE_UNAVAILABLE.into_response();
		};
		// Recheck the key in the transaction that settles, because the key
		// could have been revoked since the budget was spent.
		let app = match authenticate_app(&tx, &headers).await {
			Ok(app) => app,
			Err(status) => return status.into_response(),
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
	StatusCode::SERVICE_UNAVAILABLE.into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerActionBody {
	action_key: String,
	title: String,
	description: String,
}

async fn post_partner_action(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	Json(body): Json<PartnerActionBody>,
) -> Result<Json<serde_json::Value>, StatusCode> {
	let app = authenticate_app(&state.db, &headers).await?;
	if body.title.trim().is_empty() || body.action_key.trim().is_empty() {
		return Err(StatusCode::BAD_REQUEST);
	}
	let mut proof = verily_shared::ActionRequirementDraft::new(
		"app-proof",
		verily_shared::ActionRequirementKind::ExternalApp,
		"Partner verification",
		"Complete in partner app",
		true,
	);
	proof.app_id = Some(app.id.uuid());
	proof.app_verification_mode = Some(verily_shared::AppVerificationMode::Push);
	let req = verily_shared::CreateActionDefinitionRequest {
		action_key: body.action_key.trim().to_owned(),
		title: body.title.trim().to_owned(),
		description: body.description.trim().to_owned(),
		recurrence: verily_shared::ActionRecurrence::Once,
		time_zone: "UTC".to_owned(),
		max_verified_completions: None,
		opens_at: None,
		closes_at: None,
		requirements: vec![proof],
		reward: None,
	};
	let created = verily_rewards::store::create_action(
		&state.db,
		&state.backend.0.rewards,
		app.owner_id.uuid(),
		&app.name,
		&req,
	)
	.await
	.map_err(|_| StatusCode::BAD_REQUEST)?;
	Ok(Json(serde_json::json!({
		"id": created.id.to_string(),
		"status": "draft",
	})))
}

async fn post_partner_publish(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	Path(action_id): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
	let app = authenticate_app(&state.db, &headers).await?;
	let action_uuid: uuid::Uuid = action_id.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
	let action = ActionRow::query()
		.filter(|r| {
			r.id.eq(Id::<ActionRow>::from_uuid(action_uuid)) & r.creator_id.eq(app.owner_id.uuid())
		})
		.first(&state.db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
		.ok_or(StatusCode::NOT_FOUND)?;
	external::bound_rule(&action, &app).map_err(|_| StatusCode::NOT_FOUND)?;
	let published = verily_rewards::store::publish_action(
		&state.db,
		&state.backend.0.rewards,
		app.owner_id.uuid(),
		action.id.uuid(),
		action.revision,
	)
	.await
	.map_err(|_| StatusCode::CONFLICT)?;
	Ok(Json(serde_json::json!({
		"id": published.id.to_string(),
		"status": "active",
	})))
}

async fn post_partner_pause(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	Path(action_id): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
	let app = authenticate_app(&state.db, &headers).await?;
	let action_uuid: uuid::Uuid = action_id.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
	let mut action = ActionRow::query()
		.filter(|r| {
			r.id.eq(Id::<ActionRow>::from_uuid(action_uuid)) & r.creator_id.eq(app.owner_id.uuid())
		})
		.first(&state.db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
		.ok_or(StatusCode::NOT_FOUND)?;
	external::bound_rule(&action, &app).map_err(|_| StatusCode::NOT_FOUND)?;
	// A paused draft could be resumed, which would skip publishing.
	if serde_json::json!(ActionDefinitionStatus::Active) != action.status {
		return Err(StatusCode::CONFLICT);
	}
	action.status = serde_json::to_value(ActionDefinitionStatus::Paused)
		.ok()
		.and_then(|v| v.as_str().map(str::to_owned))
		.unwrap_or_else(|| "paused".to_owned());
	action.updated_at = Utc::now();
	action
		.save(&state.db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
	Ok(Json(serde_json::json!({
		"id": action.id.to_string(),
		"status": "paused",
	})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkExchangeBody {
	code: String,
	redirect_uri: String,
	#[serde(default, deserialize_with = "external_id")]
	external_user_id: Option<String>,
}

fn external_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
	let value = String::deserialize(de)?;
	let id = value.trim();
	if !(1..=128).contains(&id.chars().count()) || value.chars().any(char::is_control) {
		return Err(serde::de::Error::custom("invalid externalUserId"));
	}
	Ok(Some(id.to_owned()))
}

fn invalid_grant() -> Response {
	(
		StatusCode::BAD_REQUEST,
		Json(serde_json::json!({"error": "invalid_grant"})),
	)
		.into_response()
}

async fn post_link_exchange(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	body: Result<Json<LinkExchangeBody>, JsonRejection>,
) -> Response {
	let app = match authenticate_app(&state.db, &headers).await {
		Ok(app) => app,
		Err(status) => return status.into_response(),
	};
	let Ok(Json(body)) = body else {
		return invalid_grant();
	};
	// Concurrent grants for the same pair must agree even on the first link.
	for _ in 0..3 {
		match exchange_grant(&state.db, app.id, &headers, &body).await {
			Ok(response) => return Json(response).into_response(),
			Err(error) if error.is_contended() => {}
			Err(error) if error.status() < 500 => return invalid_grant(),
			Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
		}
	}
	StatusCode::SERVICE_UNAVAILABLE.into_response()
}

async fn exchange_grant(
	db: &Db,
	app_id: Id<VerilyAppRow>,
	headers: &HeaderMap,
	body: &LinkExchangeBody,
) -> rpc::Result<serde_json::Value> {
	let tx = db.begin_serializable().await?;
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
		Err(StatusCode::INTERNAL_SERVER_ERROR) => return Err(rpc::Error::retry("authUnavailable")),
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
	let subject = existing
		.as_ref()
		.and_then(|link| link.subject.clone())
		.unwrap_or_else(|| format!("vls_{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>())));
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
	tx.commit().await?;
	let mut response = serde_json::json!({"subject": subject});
	if let Some(id) = &body.external_user_id {
		response["linkId"] = link.id.to_string().into();
		response["externalUserId"] = id.clone().into();
	}
	Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateVerificationRequestBody {
	action_id: String,
	external_subject: Option<String>,
	callback_url: Option<String>,
	ttl_seconds: Option<i64>,
}

async fn post_verification_request(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	Json(body): Json<CreateVerificationRequestBody>,
) -> Result<Json<serde_json::Value>, StatusCode> {
	let app = authenticate_app(&state.db, &headers).await?;
	let action_uuid: uuid::Uuid = body
		.action_id
		.parse()
		.map_err(|_| StatusCode::BAD_REQUEST)?;
	if let Some(cb) = &body.callback_url
		&& !crate::serve::request_callback_registered(&state.db, app.id, cb)
			.await
			.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
	{
		return Err(StatusCode::BAD_REQUEST);
	}
	let ttl = body.ttl_seconds.unwrap_or(3600).clamp(60, 86_400);
	let expires_at = Utc::now() + chrono::Duration::seconds(ttl);
	let row = NewVerificationRequestRow {
		app_id: app.id,
		action_id: Id::<ActionRow>::from_uuid(action_uuid),
		participant_id: None,
		attempt_id: None,
		external_subject: body.external_subject,
		callback_url: body.callback_url,
		status: "open".to_owned(),
		receipt_jws: None,
		expires_at,
	}
	.insert(&state.db)
	.await
	.map_err(|_| StatusCode::BAD_REQUEST)?;

	Ok(Json(serde_json::json!({
		"id": row.id.to_string(),
		"url": format!("/r/{}", row.id),
		"expiresAt": expires_at.to_rfc3339(),
	})))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptResponse {
	request_id: String,
	status: String,
	receipt: String,
}

/// A verification alone never creates an account link. Both signing paths
/// omit the claim when the App provided no subject and has no pairwise ID.
pub(crate) async fn set_receipt_subject(
	connection: &impl Read,
	request: &VerificationRequestRow,
	claims: &mut serde_json::Value,
) -> Result<(), leptoskit_db::DbError> {
	let subject = if let Some(external) = &request.external_subject {
		Some(external.clone())
	} else if let Some(account) = request.participant_id {
		VerilyAppLinkRow::query()
			.filter(|r| {
				r.app_id.eq(request.app_id) & r.account_id.eq(account) & r.subject.is_not_null()
			})
			.first(connection)
			.await?
			.and_then(|link| link.subject)
	} else {
		None
	};
	if let Some(subject) = subject {
		claims["sub"] = subject.into();
	}
	Ok(())
}

/// Disclosure check only, never authentication. Keep already signed bytes
/// intact, but withhold historical fallback receipts containing account IDs.
pub(crate) fn shareable_receipt(jws: &str, external: Option<&str>) -> bool {
	let Some(claims) = jws
		.split('.')
		.nth(1)
		.and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
		.and_then(|bytes| {
			serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes).ok()
		})
	else {
		return false;
	};
	match claims.get("sub") {
		None => true,
		Some(serde_json::Value::String(sub)) => {
			external == Some(sub.as_str())
				|| sub.strip_prefix("vls_").is_some_and(|value| {
					URL_SAFE_NO_PAD
						.decode(value)
						.is_ok_and(|bytes| bytes.len() == 16)
				})
		}
		Some(_) => false,
	}
}

async fn get_verification_receipt(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	Path(request_id): Path<String>,
) -> Result<Json<ReceiptResponse>, StatusCode> {
	let app = authenticate_app(&state.db, &headers).await?;
	let req_uuid: uuid::Uuid = request_id.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
	let row = VerificationRequestRow::query()
		.filter(|r| {
			r.id.eq(Id::<VerificationRequestRow>::from_uuid(req_uuid)) & r.app_id.eq(app.id)
		})
		.first(&state.db)
		.await
		.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
		.ok_or(StatusCode::NOT_FOUND)?;
	if row.status != "verified" {
		return Err(StatusCode::CONFLICT);
	}
	let receipt = if let Some(existing) = &row.receipt_jws {
		if !shareable_receipt(existing, row.external_subject.as_deref()) {
			return Err(StatusCode::CONFLICT);
		}
		existing.clone()
	} else {
		let Some(signer) = &state.backend.0.receipt_signer else {
			return Err(StatusCode::SERVICE_UNAVAILABLE);
		};
		let mut claims = serde_json::json!({
			"iss": "https://verily.fun",
			"aud": app.slug,
			"jti": row.id.to_string(),
			"actionId": row.action_id.to_string(),
			"status": "verified",
			"iat": Utc::now().timestamp(),
		});
		set_receipt_subject(&state.db, &row, &mut claims)
			.await
			.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
		let jws = signer.sign_jws(&claims);
		let stored = VerificationRequestRow::update()
			.filter(|r| r.id.eq(row.id) & r.status.eq("verified") & r.receipt_jws.is_null())
			.set(|r| r.receipt_jws, Some(jws.clone()))
			.run(&state.db)
			.await
			.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
		if stored != 1 {
			return Err(StatusCode::CONFLICT);
		}
		jws
	};
	Ok(Json(ReceiptResponse {
		request_id: row.id.to_string(),
		status: row.status,
		receipt,
	}))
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
	use super::*;

	#[test]
	fn ssrf_validator_rejects_loopback_private_and_http_urls() {
		assert!(validate_outbound_url("http://example.com/hook").is_err());
		assert!(validate_outbound_url("https://localhost/hook").is_err());
		assert!(validate_outbound_url("https://127.0.0.1/hook").is_err());
		assert!(validate_outbound_url("https://169.254.169.254/latest").is_err());
		assert!(validate_outbound_url("https://10.0.0.1/hook").is_err());
		assert!(validate_outbound_url("https://[::1]/hook").is_err());
		assert!(validate_outbound_url("https://[::ffff:127.0.0.1]/hook").is_err());
		assert!(validate_outbound_url("https://user:pass@partner.example/hook").is_err());
		assert!(validate_outbound_url("https://partner.example/webhooks/verily").is_ok());
	}

	#[test]
	fn receipt_signer_produces_verifiable_eddsa_jws_and_jwks() {
		let signer = ReceiptSigner::development();
		let jwks = signer.jwks();
		let keys = jwks["keys"].as_array().unwrap();
		assert_eq!(keys.len(), 1);
		assert_eq!(keys[0]["crv"], "Ed25519");
		let token = signer.sign_jws(&serde_json::json!({ "status": "verified" }));
		let parts: Vec<&str> = token.split('.').collect();
		assert_eq!(parts.len(), 3);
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
		for (kind, attempt) in [("attempt.verified", Some(3)), ("attempt.verify", None)] {
			let event = WebhookEvent {
				kind,
				id: Some(app.id.uuid()),
				attempt,
			};
			check_webhook_headers(&event, &rotated, now);
		}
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
}
