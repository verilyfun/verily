//! The two wire formats share one app-wide receipt namespace, one App-wide
//! delivery budget, and one settlement path.

pub(crate) mod receipt;

use chrono::{DateTime, Duration, Utc};
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use leptoskit_axum::axum::response::{IntoResponse, Response};
use leptoskit_db::Db;
use leptoskit_db::Tx;
use leptoskit_rpc as rpc;
use serde::{Deserialize, Deserializer, de};
use serde_json::json;
use uuid::Uuid;
use verily_verification::binding::sha256_hex;

use crate::schema::VerilyAppRow;
use crate::serve::external::ConfirmationReceipt;
use receipt::StoredRejection;

/// The largest body accepted, read by hand after the App is charged so a
/// body the App gets wrong still spends its slot.
pub(super) const MAX_BODY_BYTES: usize = 16 * 1024;

/// Confirmations and action writes one App may make in [`RATE_WINDOW`],
/// together, shared by every key it holds.
const RATE_LIMIT: i64 = 120;

/// The fixed window an App's budget is measured over.
const RATE_WINDOW: Duration = Duration::minutes(1);

/// How often a budget transaction that loses its race is restarted before
/// the delivery is refused rather than counted.
const RATE_ATTEMPTS: u32 = 8;

/// What one authenticated request may do with its App's budget.
pub(super) enum Budget {
	/// A slot was taken, so the request may proceed.
	Charged,
	/// The App has used its window, and may try again in this many seconds.
	Limited(u32),
}

#[derive(Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum ConfirmationBody {
	Verdict {
		action_id: Uuid,
		external_user_id: String,
		idempotency_key: String,
		verified: bool,
		#[serde(alias = "attemptId")]
		attempt: Option<Uuid>,
	},
	Event {
		event_id: String,
		action: String,
		subject: String,
		#[serde(deserialize_with = "event_time")]
		occurred_at: DateTime<Utc>,
		#[serde(default, deserialize_with = "attempt_id")]
		attempt: Option<Uuid>,
	},
}

fn attempt_id<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Uuid>, D::Error> {
	let value = String::deserialize(de)?;
	let id = Uuid::parse_str(&value).map_err(de::Error::custom)?;
	if id.to_string() != value {
		return Err(de::Error::custom("expected a lowercase hyphenated UUID"));
	}
	Ok(Some(id))
}

pub(super) fn event_time<'de, D: Deserializer<'de>>(de: D) -> Result<DateTime<Utc>, D::Error> {
	let value = String::deserialize(de)?;
	// Chrono also accepts a space, lowercase separators, leap seconds and
	// arbitrary fractions. Reject those before normalizing to UTC microseconds.
	let parsed = DateTime::parse_from_rfc3339(&value).map_err(de::Error::custom)?;
	let zone_len = if value.ends_with('Z') { 1 } else { 6 };
	if !value.is_ascii()
		|| value.as_bytes().get(10) != Some(&b'T')
		|| parsed.timestamp_subsec_nanos() >= 1_000_000_000
		|| !matches!(value.len() - zone_len, 19 | 21..=26)
		|| (zone_len == 6 && !matches!(value.as_bytes()[value.len() - 6], b'+' | b'-'))
	{
		return Err(de::Error::custom("invalid occurredAt"));
	}
	Ok(parsed.to_utc())
}

pub(super) fn fresh_timestamp(headers: &HeaderMap) -> bool {
	let mut values = headers.get_all("verily-timestamp").iter();
	let Some(raw) = values.next().and_then(|v| v.to_str().ok()).map(str::trim) else {
		return false;
	};
	values.next().is_none()
		&& (1..=12).contains(&raw.len())
		&& raw.bytes().all(|b| b.is_ascii_digit())
		&& raw
			.parse::<i64>()
			.ok()
			.and_then(|s| DateTime::from_timestamp(s, 0))
			.is_some_and(|sent| (Utc::now() - sent).abs() <= Duration::minutes(5))
}

/// The refusal for a request without one current `Verily-Timestamp`.
pub(super) fn invalid_timestamp() -> Response {
	problem(
		StatusCode::UNAUTHORIZED,
		"invalid_timestamp",
		"Send a current Verily-Timestamp in Unix seconds.",
	)
}

/// The key an App names its action by, both to create it and to confirm it.
pub(super) fn valid_action_key(key: &str) -> bool {
	(3..=64).contains(&key.len())
		&& !key.starts_with('-')
		&& !key.ends_with('-')
		&& key
			.bytes()
			.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) fn problem(status: StatusCode, code: &str, message: &str) -> Response {
	(status, Json(json!({"error": code, "message": message}))).into_response()
}

/// Spends one slot of the App's budget for confirmations and action writes.
///
/// The budget belongs to the App, never the key: every key it holds shares
/// one window, so rotating keys cannot buy more requests. The slot commits
/// on its own, before the body is read, so a request the App gets wrong still
/// counts and the caller's own retry loop cannot charge it twice. A transaction
/// that loses its compare-and-set is rolled back and reread, so an abandoned
/// attempt is never counted.
///
/// # Errors
///
/// Returns the status to answer with when the key cannot be authenticated or
/// the budget cannot be read and written. Contention is retried, and then
/// answered as a temporary failure rather than let an uncounted request in.
pub(super) async fn consume(db: &Db, headers: &HeaderMap) -> Result<Budget, StatusCode> {
	for attempt in 0..RATE_ATTEMPTS {
		super::wait_for_winner(attempt).await;
		let tx = db
			.begin_serializable()
			.await
			.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
		let app = super::authenticate_app(&tx, headers).await?;
		let budget = match spend(&tx, &app).await {
			Ok(Some(budget)) => budget,
			Ok(None) => continue,
			// Postgres refuses the update itself when another request got there
			// first, instead of letting it match no row.
			Err(error) if error.is_contended() => continue,
			Err(error) => return Err(status_of(&error)),
		};
		return match tx.commit().await {
			Ok(()) => Ok(budget),
			Err(error) if error.is_contended() => continue,
			Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
		};
	}
	Err(StatusCode::SERVICE_UNAVAILABLE)
}

/// Takes one slot, or says the App row changed under this transaction so the
/// caller can start again.
async fn spend(tx: &Tx, app: &VerilyAppRow) -> rpc::Result<Option<Budget>> {
	// A concurrent delivery may have advanced the window since the key was
	// authenticated, so the counter is read again here and written only while
	// it still holds what was read.
	let stored = VerilyAppRow::query()
		.filter(|row| row.id.eq(app.id))
		.first(tx)
		.await?
		.ok_or_else(|| rpc::Error::unauthorized("invalid_credentials"))?;
	let now = Utc::now();
	// A clock that reads before the stored start, from another server or a
	// step back, stays in the window that is already open.
	let open = stored
		.rate_window_started_at
		.filter(|started| now - *started < RATE_WINDOW);
	let count = open.map_or(0, |_| stored.rate_window_count);
	if let Some(started) = open
		&& count >= RATE_LIMIT
	{
		return Ok(Some(Budget::Limited(wait_seconds(started, now))));
	}
	let changed = VerilyAppRow::update()
		.filter(|row| {
			row.id.eq(stored.id)
				& row.rate_window_started_at.eq(stored.rate_window_started_at)
				& row.rate_window_count.eq(stored.rate_window_count)
		})
		.set(|row| row.rate_window_started_at, Some(open.unwrap_or(now)))
		.set(|row| row.rate_window_count, count + 1)
		.run(tx)
		.await?;
	Ok((changed == 1).then_some(Budget::Charged))
}

/// Whole seconds until the open window closes, never zero: a `Retry-After` of
/// zero invites a retry the window still refuses.
fn wait_seconds(started: DateTime<Utc>, now: DateTime<Utc>) -> u32 {
	let remaining = (started + RATE_WINDOW - now).num_seconds();
	let whole = u32::try_from(remaining).unwrap_or_default();
	if whole < 1 {
		1
	} else {
		whole.saturating_add(1)
	}
}

/// The typed refusal for an App that has used its window.
pub(super) fn rate_limited(retry_after: u32) -> Response {
	let mut response = problem(
		StatusCode::TOO_MANY_REQUESTS,
		"rate_limited",
		"Too many requests for this app. Retry later.",
	);
	response
		.headers_mut()
		.insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
	response
}

/// The typed refusal for a body over [`MAX_BODY_BYTES`].
pub(super) fn payload_too_large() -> Response {
	problem(
		StatusCode::PAYLOAD_TOO_LARGE,
		"payload_too_large",
		"The body exceeds 16 KiB.",
	)
}

/// Why a confirmation body was refused before it could be typed.
pub(super) enum Refusal {
	/// The request does not carry a JSON media type.
	UnsupportedMediaType,
	/// The body is not JSON.
	InvalidJson,
	/// The body is JSON, but a field is invalid.
	InvalidField,
}

impl Refusal {
	/// The response the App receives for this refusal.
	pub(super) fn response(self) -> Response {
		match self {
			Self::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
			Self::InvalidJson => invalid_json(),
			Self::InvalidField => invalid_field(),
		}
	}
}

/// Parses the body under the media type and JSON contract the old extractor
/// enforced, now that the body is read by hand.
pub(super) fn parse(headers: &HeaderMap, body: &[u8]) -> Result<ConfirmationBody, Refusal> {
	if !json_content_type(headers) {
		return Err(Refusal::UnsupportedMediaType);
	}
	serde_json::from_slice(body).map_err(|error| match error.classify() {
		serde_json::error::Category::Data => Refusal::InvalidField,
		_ => Refusal::InvalidJson,
	})
}

pub(super) fn json_content_type(headers: &HeaderMap) -> bool {
	let Some(value) = headers
		.get(header::CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
	else {
		return false;
	};
	let media = value.split(';').next().unwrap_or_default().trim();
	let Some((kind, subtype)) = media.split_once('/') else {
		return false;
	};
	kind.eq_ignore_ascii_case("application")
		&& (subtype.eq_ignore_ascii_case("json")
			|| subtype
				.rsplit_once('+')
				.is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json")))
}

pub(super) fn invalid_json() -> Response {
	problem(
		StatusCode::UNPROCESSABLE_ENTITY,
		"invalid_json",
		"Expected a JSON object.",
	)
}

fn invalid_field() -> Response {
	problem(
		StatusCode::UNPROCESSABLE_ENTITY,
		"invalid_field",
		"Invalid confirmation fields.",
	)
}

fn status_of(error: &rpc::Error) -> StatusCode {
	StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

impl ConfirmationBody {
	/// Preserve existing verdict digests. For a push, bind every normalized
	/// field as well. The binding already includes the resolved attempt id,
	/// so distinguish naming that attempt from omitting it. Only the final
	/// event id may itself contain colons.
	pub(crate) fn evidence_digest(&self, binding: &str) -> String {
		match self {
			Self::Verdict { .. } => sha256_hex(binding.as_bytes()),
			Self::Event {
				action,
				subject,
				occurred_at,
				attempt,
				event_id,
			} => sha256_hex(
				format!(
					"{binding}:event:{action}:{subject}:{}:{}:{event_id}",
					occurred_at.timestamp_micros(),
					attempt.is_some()
				)
				.as_bytes(),
			),
		}
	}

	pub(super) fn validation_error(&self, headers: &HeaderMap) -> Option<Response> {
		match self {
			Self::Verdict {
				idempotency_key: key,
				..
			} => {
				if !(1..=128).contains(&key.chars().count())
					|| key.trim() != key
					|| key.chars().any(char::is_control)
				{
					return Some(StatusCode::BAD_REQUEST.into_response());
				}
			}
			Self::Event {
				event_id,
				action,
				subject,
				..
			} => {
				if !fresh_timestamp(headers) {
					return Some(invalid_timestamp());
				}
				if !(1..=128).contains(&event_id.len())
					|| !event_id
						.bytes()
						.all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
					|| !valid_action_key(action)
					|| !subject.strip_prefix("vls_").is_some_and(|s| {
						s.len() == 22
							&& s.bytes()
								.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
					}) {
					return Some(invalid_field());
				}
			}
		}
		None
	}

	pub(super) fn accepted(&self, receipt: &ConfirmationReceipt) -> Response {
		match self {
			Self::Verdict { .. } => {
				Json(json!({"id": receipt.id.to_string(), "recorded": true})).into_response()
			}
			Self::Event { event_id, .. } => (
				StatusCode::ACCEPTED,
				Json(json!({
					"status": if receipt.duplicate { "duplicate" } else { "accepted" },
					"eventId": event_id,
					"attemptStatus": match receipt.status.as_str() {
						"collecting_evidence" => "collectingEvidence",
						"pending_review" => "pendingReview",
						"capacity_reached" => "capacityReached",
						status => status,
					},
				})),
			)
				.into_response(),
		}
	}

	/// A decided business rejection, freshly recorded or replayed from its
	/// receipt. The answer is identical either way but for `duplicate`.
	pub(super) fn rejected(&self, rejected: &StoredRejection) -> Response {
		let rejection = rejected.rejection;
		let status =
			StatusCode::from_u16(rejection.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
		let Self::Event { event_id, .. } = self else {
			return status.into_response();
		};
		(
			status,
			Json(json!({
				"status": "rejected",
				"eventId": event_id,
				"error": rejection.code(),
				"message": rejection.message(),
				"duplicate": rejected.duplicate,
			})),
		)
			.into_response()
	}

	/// A delivery that reached no decision. An event id already bound to
	/// different fields is the one conflict the push contract names; every
	/// other failure keeps its bare status and rolls back for a retry.
	pub(super) fn failed(&self, error: &leptoskit_rpc::Error) -> Response {
		let status =
			StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
		let Self::Event { event_id, .. } = self else {
			return status.into_response();
		};
		if error.message() != "confirmationConflict" {
			return status.into_response();
		}
		(
			StatusCode::CONFLICT,
			Json(json!({
				"status": "rejected",
				"eventId": event_id,
				"error": "event_conflict",
				"message": "This eventId was already used with different fields.",
			})),
		)
			.into_response()
	}
}
