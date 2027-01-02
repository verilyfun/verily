//! Google Play Integrity verification and unified capture integrity evaluation.
//!
//! Signs RS256 OAuth2 JWT assertions with the configured Google service account
//! JSON, exchanges for an access token, calls Google's `decodeIntegrityToken`
//! endpoint, and evaluates the decrypted payload against Verily's policy.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::DateTime;
use chrono::Utc;
use rsa::RsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::SignatureEncoding;
use rsa::signature::Signer;
use serde::Deserialize;
use serde_json::Value;
use sha2::Sha256;

use crate::ProviderFuture;
use crate::asn1::hex_lower;
use crate::config::Secret;
use crate::key_attestation::VERILY_ANDROID_PACKAGE_NAME;

const PLAY_INTEGRITY_SCOPE: &str = "https://www.googleapis.com/auth/playintegrity";
const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const PLAY_INTEGRITY_API_ROOT: &str = "https://playintegrity.googleapis.com/v1/";
/// A kept access token is left alone this long before it ends, so that Google
/// never reads one that ran out on the way.
const ACCESS_TOKEN_MARGIN: Duration = Duration::from_secs(5 * 60);
/// The assertion asks for an hour, so a longer life is not believed.
const MAX_ACCESS_TOKEN_LIFE: Duration = Duration::from_secs(60 * 60);
const MAX_VERDICT_AGE_SECONDS: i64 = 120;

pub const DEVICE_CAPTURE_RISK_REVIEW_CODE: &str = "device_capture_risk";
pub const DEVICE_ACTIVITY_RISK_REVIEW_CODE: &str = "device_activity_risk";
pub const APPLE_DEVICE_RISK_UNAVAILABLE_REVIEW_CODE: &str = "apple_device_risk_unavailable";
pub const APPLE_DEVICE_REVIEW_CODE: &str = "apple_device_review";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIntegrityVerdict {
	pub trusted: bool,
	pub reason_code: &'static str,
	pub provider: &'static str,
	pub review_reason_code: Option<&'static str>,
}

impl DeviceIntegrityVerdict {
	const fn untrusted(reason_code: &'static str) -> Self {
		Self {
			trusted: false,
			reason_code,
			provider: "google-play-integrity",
			review_reason_code: None,
		}
	}

	pub const fn unavailable() -> Self {
		Self::untrusted("device_integrity_unavailable")
	}

	pub const fn invalid() -> Self {
		Self::untrusted("device_integrity_invalid")
	}

	/// Google gave no judgment of this app and phone, which another token may
	/// bring.
	pub fn is_undecided(&self) -> bool {
		matches!(
			self.reason_code,
			"device_integrity_unavailable" | "app_integrity_not_evaluated"
		)
	}

	/// Google judged this app and phone, and they fall short. An unavailable
	/// or unusable token says nothing about the phone, so it is not a refusal.
	pub fn refuses_device(&self) -> bool {
		matches!(
			self.reason_code,
			"app_integrity_not_recognised"
				| "device_integrity_not_met"
				| "device_integrity_not_strong"
		)
	}
}

/// Evaluates an already decrypted Google Play Integrity `tokenPayloadExternal`.
pub fn evaluate_google_play_integrity_payload(
	payload: &Value,
	request_hash: &str,
	now: DateTime<Utc>,
	require_strong_integrity: bool,
	signing_certificate_digests: &HashSet<String>,
) -> DeviceIntegrityVerdict {
	let Some(request) = payload.get("requestDetails").and_then(Value::as_object) else {
		return DeviceIntegrityVerdict::invalid();
	};
	let package_name = request.get("requestPackageName").and_then(Value::as_str);
	let returned_hash = request.get("requestHash").and_then(Value::as_str);
	let timestamp_millis = request
		.get("timestampMillis")
		.and_then(Value::as_str)
		.and_then(|s| s.parse::<i64>().ok());
	let Some(ts) = timestamp_millis else {
		return DeviceIntegrityVerdict::invalid();
	};
	if package_name != Some(VERILY_ANDROID_PACKAGE_NAME) || returned_hash != Some(request_hash) {
		return DeviceIntegrityVerdict::invalid();
	}
	let Some(requested_at) = DateTime::from_timestamp_millis(ts) else {
		return DeviceIntegrityVerdict::invalid();
	};
	let age = now.signed_duration_since(requested_at);
	if age.num_milliseconds() < 0 || age.num_seconds() > MAX_VERDICT_AGE_SECONDS {
		return DeviceIntegrityVerdict::invalid();
	}

	let app_integrity = payload.get("appIntegrity").and_then(Value::as_object);
	let app = app_integrity
		.and_then(|a| a.get("appRecognitionVerdict"))
		.and_then(Value::as_str);
	let cert_ok = signing_certificate_digests.is_empty()
		|| signed_with_release_certificate(
			app_integrity.and_then(|a| a.get("certificateSha256Digest")),
			signing_certificate_digests,
		);
	// Google leaves the certificate out when it did not evaluate the app.
	let not_evaluated = app == Some("UNEVALUATED");
	if !not_evaluated && (app != Some("PLAY_RECOGNIZED") || !cert_ok) {
		return DeviceIntegrityVerdict::untrusted("app_integrity_not_recognised");
	}

	let device_integrity = payload.get("deviceIntegrity").and_then(Value::as_object);
	let labels: HashSet<&str> = device_integrity
		.and_then(|d| d.get("deviceRecognitionVerdict"))
		.and_then(Value::as_array)
		.map(|arr| arr.iter().filter_map(Value::as_str).collect())
		.unwrap_or_default();
	if !labels.contains("MEETS_DEVICE_INTEGRITY") {
		return DeviceIntegrityVerdict::untrusted("device_integrity_not_met");
	}
	// Google trusts the phone and says nothing against the app. The labels a
	// recognised app would add, strong integrity included, may be missing too.
	if not_evaluated {
		return DeviceIntegrityVerdict::untrusted("app_integrity_not_evaluated");
	}
	let strong = labels.contains("MEETS_STRONG_INTEGRITY");
	if require_strong_integrity && !strong {
		return DeviceIntegrityVerdict::untrusted("device_integrity_not_strong");
	}

	let risky_app = payload
		.get("environmentDetails")
		.and_then(|e| e.get("appAccessRiskVerdict"))
		.and_then(|a| a.get("appsDetected"))
		.and_then(Value::as_array)
		.is_some_and(|arr| {
			arr.iter().filter_map(Value::as_str).any(|label| {
				matches!(
					label,
					"UNKNOWN_CAPTURING" | "UNKNOWN_CONTROLLING" | "UNKNOWN_OVERLAYS"
				)
			})
		});
	let farming = device_integrity
		.and_then(|d| d.get("recentDeviceActivity"))
		.and_then(|a| a.get("deviceActivityLevel"))
		.and_then(Value::as_str)
		.is_some_and(|level| matches!(level, "LEVEL_3" | "LEVEL_4"));

	let review_reason_code = if risky_app {
		Some(DEVICE_CAPTURE_RISK_REVIEW_CODE)
	} else if farming {
		Some(DEVICE_ACTIVITY_RISK_REVIEW_CODE)
	} else {
		None
	};

	DeviceIntegrityVerdict {
		trusted: true,
		reason_code: if strong {
			"device_integrity_strong"
		} else {
			"device_integrity_met"
		},
		provider: "google-play-integrity",
		review_reason_code,
	}
}

fn signed_with_release_certificate(
	reported: Option<&Value>,
	signing_certificate_digests: &HashSet<String>,
) -> bool {
	let Some(arr) = reported.and_then(Value::as_array) else {
		return false;
	};
	for entry in arr.iter().filter_map(Value::as_str) {
		let trimmed = entry.trim().trim_end_matches('=');
		let Ok(bytes) = URL_SAFE_NO_PAD.decode(trimmed.as_bytes()) else {
			return false;
		};
		if signing_certificate_digests.contains(&hex_lower(&bytes)) {
			return true;
		}
	}
	false
}

#[derive(Debug, Deserialize)]
pub struct GoogleServiceAccount {
	pub client_email: String,
	pub private_key: String,
	#[serde(default)]
	pub token_uri: Option<String>,
}

/// Signs a Google OAuth2 RS256 service-account JWT assertion.
pub fn google_service_account_jwt(
	account: &GoogleServiceAccount,
	scope: &str,
	now: DateTime<Utc>,
) -> Result<String, String> {
	let private_key = RsaPrivateKey::from_pkcs8_pem(&account.private_key)
		.map_err(|e| format!("Invalid Google service account private key: {e}"))?;
	let signing_key = SigningKey::<Sha256>::new(private_key);
	let aud = account
		.token_uri
		.as_deref()
		.filter(|s| !s.trim().is_empty())
		.unwrap_or(GOOGLE_TOKEN_URI);
	let iat = now.timestamp();
	let exp = iat + 3600;
	let header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
	let claims = serde_json::json!({
		"iss": account.client_email,
		"scope": scope,
		"aud": aud,
		"iat": iat,
		"exp": exp,
	});
	let input = format!(
		"{}.{}",
		URL_SAFE_NO_PAD.encode(header.to_string().as_bytes()),
		URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
	);
	let sig = signing_key.sign(input.as_bytes());
	Ok(format!(
		"{input}.{}",
		URL_SAFE_NO_PAD.encode(sig.to_bytes())
	))
}

/// Why Google returned no payload for a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrityDecodeError {
	/// Not configured, unreachable, or Google refused the request.
	Unavailable,
	/// Google answered with something that is not a decoded token.
	Invalid,
}

/// Decrypts an integrity token through Google. Only [`HttpIntegrityDecoder`]
/// reaches Google; tests answer for it. The payload is not judged here:
/// [`evaluate_google_play_integrity_payload`] does that.
pub trait IntegrityDecoder: Send + Sync {
	fn decode<'a>(
		&'a self,
		token: &'a str,
		now: DateTime<Utc>,
	) -> ProviderFuture<'a, Result<Value, IntegrityDecodeError>>;
}

/// Live Google Play Integrity client calling `decodeIntegrityToken`.
pub struct HttpIntegrityDecoder {
	service_account_json: Option<String>,
	api_root: String,
	client: reqwest::Client,
	/// Locked only to read or replace the token, never while Google is asked: a
	/// proof waits here with a database transaction open.
	access_token: Mutex<Option<AccessToken>>,
}

/// Google's leave to call Play Integrity, good for any number of proofs until
/// it ends.
#[derive(Debug, Clone)]
struct AccessToken {
	value: Secret,
	/// On the monotonic clock, which nobody can set.
	use_until: Instant,
}

/// How long a token that Google says lasts `expires_in` seconds may be used, or
/// `None` when it is not worth keeping.
fn usable_life(expires_in: Option<&Value>) -> Option<Duration> {
	let life = Duration::from_secs(expires_in?.as_u64()?);
	if life > MAX_ACCESS_TOKEN_LIFE {
		return None;
	}
	life.checked_sub(ACCESS_TOKEN_MARGIN)
		.filter(|usable| !usable.is_zero())
}

impl HttpIntegrityDecoder {
	pub fn new(service_account_json: Option<String>) -> Self {
		Self::with_api_root(service_account_json, PLAY_INTEGRITY_API_ROOT)
	}

	/// Tests answer for Google here. The service account names the address that
	/// grants its access tokens.
	fn with_api_root(service_account_json: Option<String>, api_root: &str) -> Self {
		let client = reqwest::Client::builder()
			.timeout(Duration::from_secs(10))
			.redirect(reqwest::redirect::Policy::none())
			.build()
			.expect("reqwest client builds");
		Self {
			service_account_json,
			api_root: api_root.to_owned(),
			client,
			access_token: Mutex::new(None),
		}
	}

	/// The kept token while it lasts, or else a new one. Proofs that miss it at
	/// the same moment each fetch their own.
	async fn access_token(&self, now: DateTime<Utc>) -> Option<Secret> {
		let kept = self.access_token.lock().unwrap().clone();
		if let Some(kept) = kept
			&& Instant::now() < kept.use_until
		{
			return Some(kept.value);
		}
		self.fetch_access_token(now).await
	}

	async fn fetch_access_token(&self, now: DateTime<Utc>) -> Option<Secret> {
		let raw = self
			.service_account_json
			.as_deref()
			.map(str::trim)
			.filter(|s| !s.is_empty())?;
		let account = serde_json::from_str::<GoogleServiceAccount>(raw).ok()?;
		let assertion = google_service_account_jwt(&account, PLAY_INTEGRITY_SCOPE, now).ok()?;
		let token_uri = account
			.token_uri
			.as_deref()
			.filter(|s| !s.trim().is_empty())
			.unwrap_or(GOOGLE_TOKEN_URI);
		let asked_at = Instant::now();
		let response = self
			.client
			.post(token_uri)
			.form(&[
				("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
				("assertion", assertion.as_str()),
			])
			.send()
			.await
			.ok()
			.filter(|response| response.status().is_success())?;
		let body = response.json::<Value>().await.ok()?;
		let value = body
			.get("access_token")
			.and_then(Value::as_str)
			.map(|token| Secret::new(token.to_owned()))?;
		if let Some(life) = usable_life(body.get("expires_in")) {
			*self.access_token.lock().unwrap() = Some(AccessToken {
				value: value.clone(),
				use_until: asked_at + life,
			});
		}
		Some(value)
	}

	/// Drops the kept token if it is the one Google `refused`, and not a newer
	/// one that another proof fetched since.
	fn forget_access_token(&self, refused: &Secret) {
		self.access_token
			.lock()
			.unwrap()
			.take_if(|kept| kept.value == *refused);
	}
}

impl IntegrityDecoder for HttpIntegrityDecoder {
	fn decode<'a>(
		&'a self,
		token: &'a str,
		now: DateTime<Utc>,
	) -> ProviderFuture<'a, Result<Value, IntegrityDecodeError>> {
		Box::pin(async move {
			let url = format!(
				"{}{VERILY_ANDROID_PACKAGE_NAME}:decodeIntegrityToken",
				self.api_root
			);
			// Google may end an access token early, and says so with a 401. That
			// alone is worth one more try with a new one.
			for _ in 0..2 {
				let access_token = self
					.access_token(now)
					.await
					.ok_or(IntegrityDecodeError::Unavailable)?;
				let response = self
					.client
					.post(&url)
					.bearer_auth(access_token.expose())
					.json(&serde_json::json!({ "integrity_token": token }))
					.send()
					.await
					.map_err(|_| IntegrityDecodeError::Unavailable)?;
				if response.status() == reqwest::StatusCode::UNAUTHORIZED {
					self.forget_access_token(&access_token);
					continue;
				}
				if !response.status().is_success() {
					return Err(IntegrityDecodeError::Unavailable);
				}
				let mut body = response
					.json::<Value>()
					.await
					.map_err(|_| IntegrityDecodeError::Invalid)?;
				return body
					.get_mut("tokenPayloadExternal")
					.map(Value::take)
					.ok_or(IntegrityDecodeError::Invalid);
			}
			Err(IntegrityDecodeError::Unavailable)
		})
	}
}

/// Asks Google to decode a token, then holds the payload to Verily's policy.
#[derive(Clone)]
pub struct GooglePlayIntegrityVerifier {
	decoder: Arc<dyn IntegrityDecoder>,
	signing_certificate_digests: HashSet<String>,
}

impl GooglePlayIntegrityVerifier {
	pub fn new(
		service_account_json: Option<String>,
		signing_certificate_digests: HashSet<String>,
	) -> Self {
		Self::with_decoder(
			Arc::new(HttpIntegrityDecoder::new(service_account_json)),
			signing_certificate_digests,
		)
	}

	pub fn with_decoder(
		decoder: Arc<dyn IntegrityDecoder>,
		signing_certificate_digests: HashSet<String>,
	) -> Self {
		Self {
			decoder,
			signing_certificate_digests,
		}
	}

	pub async fn verify(
		&self,
		token: &str,
		request_hash: &str,
		now: DateTime<Utc>,
		require_strong_integrity: bool,
	) -> DeviceIntegrityVerdict {
		match self.decoder.decode(token, now).await {
			Ok(payload) => evaluate_google_play_integrity_payload(
				&payload,
				request_hash,
				now,
				require_strong_integrity,
				&self.signing_certificate_digests,
			),
			Err(IntegrityDecodeError::Unavailable) => DeviceIntegrityVerdict::unavailable(),
			Err(IntegrityDecodeError::Invalid) => DeviceIntegrityVerdict::invalid(),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::LazyLock;

	use rsa::pkcs8::EncodePrivateKey as _;
	use rsa::pkcs8::LineEnding;
	use tokio::io::AsyncReadExt as _;
	use tokio::io::AsyncWriteExt as _;

	use super::*;

	#[test]
	fn evaluates_strong_play_integrity_and_flags_capture_risk() {
		let now = Utc::now();
		let digest_bytes = [0xab_u8; 32];
		let digest_hex = hex_lower(&digest_bytes);
		let digest_b64 = URL_SAFE_NO_PAD.encode(digest_bytes);
		let payload = serde_json::json!({
			"requestDetails": {
				"requestPackageName": VERILY_ANDROID_PACKAGE_NAME,
				"requestHash": "req-hash-1",
				"timestampMillis": (now - chrono::Duration::seconds(10)).timestamp_millis().to_string(),
			},
			"appIntegrity": {
				"appRecognitionVerdict": "PLAY_RECOGNIZED",
				"certificateSha256Digest": [digest_b64],
			},
			"deviceIntegrity": {
				"deviceRecognitionVerdict": ["MEETS_DEVICE_INTEGRITY", "MEETS_STRONG_INTEGRITY"],
			},
			"environmentDetails": {
				"appAccessRiskVerdict": {
					"appsDetected": ["UNKNOWN_CAPTURING"],
				}
			}
		});
		let verdict = evaluate_google_play_integrity_payload(
			&payload,
			"req-hash-1",
			now,
			true,
			&HashSet::from([digest_hex]),
		);
		assert!(verdict.trusted);
		assert_eq!(verdict.reason_code, "device_integrity_strong");
		assert_eq!(
			verdict.review_reason_code,
			Some(DEVICE_CAPTURE_RISK_REVIEW_CODE)
		);
	}

	#[test]
	fn refuses_mismatched_hash_or_missing_strong_integrity() {
		let now = Utc::now();
		let payload = serde_json::json!({
			"requestDetails": {
				"requestPackageName": VERILY_ANDROID_PACKAGE_NAME,
				"requestHash": "other",
				"timestampMillis": now.timestamp_millis().to_string(),
			},
			"appIntegrity": { "appRecognitionVerdict": "PLAY_RECOGNIZED" },
			"deviceIntegrity": { "deviceRecognitionVerdict": ["MEETS_DEVICE_INTEGRITY"] },
		});
		let bad_hash = evaluate_google_play_integrity_payload(
			&payload,
			"expected",
			now,
			false,
			&HashSet::new(),
		);
		assert!(!bad_hash.trusted);
		assert_eq!(bad_hash.reason_code, "device_integrity_invalid");

		let not_strong =
			evaluate_google_play_integrity_payload(&payload, "other", now, true, &HashSet::new());
		assert!(!not_strong.trusted);
		assert_eq!(not_strong.reason_code, "device_integrity_not_strong");
	}

	#[test]
	fn an_app_google_did_not_evaluate_is_neither_trusted_nor_refused() {
		let now = Utc::now();
		let certificates = HashSet::from([hex_lower(&[0xab_u8; 32])]);
		let judge = |app: &str, labels: &[&str], strong| {
			let payload = serde_json::json!({
				"requestDetails": {
					"requestPackageName": VERILY_ANDROID_PACKAGE_NAME,
					"requestHash": "hash",
					"timestampMillis": now.timestamp_millis().to_string(),
				},
				"appIntegrity": { "appRecognitionVerdict": app },
				"deviceIntegrity": { "deviceRecognitionVerdict": labels },
			});
			evaluate_google_play_integrity_payload(&payload, "hash", now, strong, &certificates)
		};
		let device = ["MEETS_DEVICE_INTEGRITY"];
		for strong in [false, true] {
			let verdict = judge("UNEVALUATED", &device, strong);
			assert_eq!(verdict.reason_code, "app_integrity_not_evaluated");
			assert!(verdict.is_undecided() && !verdict.trusted && !verdict.refuses_device());
		}
		// What Google does say still counts: against the phone, or the app.
		for (app, labels, reason) in [
			("UNEVALUATED", &[][..], "device_integrity_not_met"),
			(
				"UNRECOGNIZED_VERSION",
				&device[..],
				"app_integrity_not_recognised",
			),
			(
				"PLAY_RECOGNIZED",
				&device[..],
				"app_integrity_not_recognised",
			),
		] {
			let verdict = judge(app, labels, false);
			assert_eq!(verdict.reason_code, reason);
			assert!(verdict.refuses_device() && !verdict.is_undecided());
		}
	}

	#[derive(Default)]
	struct GoogleCalls {
		/// How many access tokens were granted.
		tokens: usize,
		/// The access token that each decode came with.
		decodes: Vec<String>,
	}

	/// Stands in for Google's two addresses on this machine and counts what is
	/// asked of each. It grants `access-token-1`, then `access-token-2`, and
	/// so on.
	struct LocalGoogle {
		address: String,
		calls: Arc<Mutex<GoogleCalls>>,
	}

	impl LocalGoogle {
		/// Adds `expires_in` to every token it grants, and answers decodes with
		/// `statuses` in turn, then with 200. It hangs up on a 0.
		async fn start(expires_in: Option<Value>, statuses: &'static [u16]) -> Self {
			let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
			let address = format!("http://{}", listener.local_addr().unwrap());
			let calls = Arc::new(Mutex::new(GoogleCalls::default()));
			let seen = calls.clone();
			tokio::spawn(async move {
				loop {
					let (mut socket, _) = listener.accept().await.unwrap();
					let request = read_request(&mut socket).await;
					let (status, body) = {
						let mut calls = seen.lock().unwrap();
						if request.starts_with("POST /token ") {
							calls.tokens += 1;
							let mut grant = serde_json::json!({
								"access_token": format!("access-token-{}", calls.tokens),
								"token_type": "Bearer",
							});
							if let Some(expires_in) = &expires_in {
								grant["expires_in"] = expires_in.clone();
							}
							(200, grant)
						} else {
							assert!(
								request
									.starts_with("POST /v1/fun.verily.app:decodeIntegrityToken "),
								"{request}"
							);
							let bearer = request
								.lines()
								.find_map(|line| line.strip_prefix("authorization: Bearer "))
								.unwrap();
							calls.decodes.push(bearer.to_owned());
							let status = statuses.get(calls.decodes.len() - 1).unwrap_or(&200);
							(
								*status,
								serde_json::json!({ "tokenPayloadExternal": { "ok": true } }),
							)
						}
					};
					if status == 0 {
						continue;
					}
					let body = body.to_string();
					let answer = format!(
						"HTTP/1.1 {status} Answer\r\ncontent-type: application/json\r\n\
						 content-length: {}\r\nconnection: close\r\n\r\n{body}",
						body.len()
					);
					let _ = socket.write_all(answer.as_bytes()).await;
				}
			});
			Self { address, calls }
		}

		fn decoder(&self) -> HttpIntegrityDecoder {
			let account = serde_json::json!({
				"client_email": "play@verily.test",
				"private_key": &*SERVICE_ACCOUNT_KEY,
				"token_uri": format!("{}/token", self.address),
			});
			HttpIntegrityDecoder::with_api_root(
				Some(account.to_string()),
				&format!("{}/v1/", self.address),
			)
		}

		/// How many access tokens it granted, and which one each decode used.
		fn calls(&self) -> (usize, Vec<String>) {
			let calls = self.calls.lock().unwrap();
			(calls.tokens, calls.decodes.clone())
		}
	}

	/// Small, and made for this run only, because nothing checks what it signs.
	static SERVICE_ACCOUNT_KEY: LazyLock<String> = LazyLock::new(|| {
		RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 1024)
			.unwrap()
			.to_pkcs8_pem(LineEnding::LF)
			.unwrap()
			.to_string()
	});

	async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
		let mut request = Vec::new();
		loop {
			let mut chunk = [0; 4096];
			let read = socket.read(&mut chunk).await.unwrap();
			request.extend_from_slice(&chunk[..read]);
			let text = String::from_utf8_lossy(&request);
			if let Some((head, body)) = text.split_once("\r\n\r\n") {
				let length = head
					.lines()
					.find_map(|line| line.strip_prefix("content-length: "))
					.map_or(0, |length| length.parse::<usize>().unwrap());
				if body.len() >= length {
					return text.into_owned();
				}
			}
			assert!(read > 0, "the request was cut short");
		}
	}

	async fn decode(decoder: &HttpIntegrityDecoder) -> Result<Value, IntegrityDecodeError> {
		decoder.decode("integrity-token", Utc::now()).await
	}

	fn decoded() -> Result<Value, IntegrityDecodeError> {
		Ok(serde_json::json!({ "ok": true }))
	}

	#[tokio::test]
	async fn proofs_share_one_access_token() {
		let google = LocalGoogle::start(Some(3600.into()), &[]).await;
		let decoder = google.decoder();
		for _ in 0..5 {
			assert_eq!(decode(&decoder).await, decoded());
		}
		assert_eq!(google.calls(), (1, vec!["access-token-1".to_owned(); 5]));

		let kept = format!("{:?}", decoder.access_token);
		assert!(kept.contains("redacted"), "{kept}");
		assert!(!kept.contains("access-token"), "{kept}");
	}

	#[tokio::test]
	async fn an_access_token_is_replaced_five_minutes_before_it_ends() {
		// One second of use, then five minutes that are never touched.
		let google = LocalGoogle::start(Some(301.into()), &[]).await;
		let decoder = google.decoder();
		assert_eq!(decode(&decoder).await, decoded());
		tokio::time::sleep(Duration::from_millis(1100)).await;
		assert_eq!(decode(&decoder).await, decoded());
		assert_eq!(
			google.calls(),
			(
				2,
				["access-token-1", "access-token-2"]
					.map(String::from)
					.to_vec()
			)
		);
	}

	#[tokio::test]
	async fn an_access_token_with_no_believable_life_is_used_once() {
		for expires_in in [
			None,
			Some(Value::Null),
			Some(0.into()),
			Some(300.into()),
			Some((-3600).into()),
			Some("3600".into()),
			Some(3601.into()),
			Some(u64::MAX.into()),
		] {
			let google = LocalGoogle::start(expires_in.clone(), &[]).await;
			let decoder = google.decoder();
			for _ in 0..2 {
				assert_eq!(decode(&decoder).await, decoded());
			}
			assert_eq!(google.calls().0, 2, "{expires_in:?}");
		}
	}

	#[tokio::test]
	async fn a_refused_access_token_is_replaced_once() {
		let google = LocalGoogle::start(Some(3600.into()), &[200, 401]).await;
		let decoder = google.decoder();
		for _ in 0..3 {
			assert_eq!(decode(&decoder).await, decoded());
		}
		let used = [1, 1, 2, 2].map(|number| format!("access-token-{number}"));
		assert_eq!(google.calls(), (2, used.to_vec()));

		// Refused twice, the proof waits, and the next one starts afresh.
		let google = LocalGoogle::start(Some(3600.into()), &[200, 401, 401]).await;
		let decoder = google.decoder();
		assert_eq!(decode(&decoder).await, decoded());
		assert_eq!(
			decode(&decoder).await,
			Err(IntegrityDecodeError::Unavailable)
		);
		let used = [1, 1, 2].map(|number| format!("access-token-{number}"));
		assert_eq!(google.calls(), (2, used.to_vec()));
		assert_eq!(decode(&decoder).await, decoded());
		assert_eq!(google.calls().0, 3);
	}

	#[tokio::test]
	async fn no_other_failure_is_tried_again() {
		for statuses in [
			&[200, 403][..],
			&[200, 429],
			&[200, 500],
			&[200, 503],
			&[200, 0],
		] {
			let google = LocalGoogle::start(Some(3600.into()), statuses).await;
			let decoder = google.decoder();
			assert_eq!(decode(&decoder).await, decoded());
			assert_eq!(
				decode(&decoder).await,
				Err(IntegrityDecodeError::Unavailable),
				"{statuses:?}"
			);
			assert_eq!(
				google.calls(),
				(1, vec!["access-token-1".to_owned(); 2]),
				"{statuses:?}"
			);
		}
	}

	#[tokio::test]
	async fn a_refusal_never_drops_a_newer_access_token() {
		let google = LocalGoogle::start(Some(3600.into()), &[]).await;
		let decoder = google.decoder();
		assert_eq!(decode(&decoder).await, decoded());
		decoder.forget_access_token(&Secret::new("access-token-0".to_owned()));
		assert_eq!(decode(&decoder).await, decoded());
		assert_eq!(google.calls().0, 1);
	}
}
