//! The two wire formats share one app-wide receipt namespace and settlement path.

use chrono::{DateTime, Duration, Utc};
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::http::{HeaderMap, StatusCode};
use leptoskit_axum::axum::response::{IntoResponse, Response};
use serde::{Deserialize, Deserializer, de};
use serde_json::json;
use uuid::Uuid;
use verily_verification::binding::sha256_hex;

use crate::serve::external::ConfirmationReceipt;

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

fn event_time<'de, D: Deserializer<'de>>(de: D) -> Result<DateTime<Utc>, D::Error> {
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

fn fresh_timestamp(headers: &HeaderMap) -> bool {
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

fn problem(status: StatusCode, code: &str, message: &str) -> Response {
	(status, Json(json!({"error": code, "message": message}))).into_response()
}

pub(super) fn invalid_body(status: StatusCode) -> Response {
	match status {
		StatusCode::PAYLOAD_TOO_LARGE => {
			problem(status, "payload_too_large", "The body exceeds 16 KiB.")
		}
		StatusCode::UNSUPPORTED_MEDIA_TYPE => status.into_response(),
		StatusCode::BAD_REQUEST => problem(
			StatusCode::UNPROCESSABLE_ENTITY,
			"invalid_json",
			"Expected a JSON object.",
		),
		_ => problem(status, "invalid_field", "Invalid confirmation fields."),
	}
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
					return Some(problem(
						StatusCode::UNAUTHORIZED,
						"invalid_timestamp",
						"Send a current Verily-Timestamp in Unix seconds.",
					));
				}
				if !(1..=128).contains(&event_id.len())
					|| !event_id
						.bytes()
						.all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
					|| !(3..=64).contains(&action.len())
					|| action.starts_with('-')
					|| action.ends_with('-')
					|| !action
						.bytes()
						.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
					|| !subject.strip_prefix("vls_").is_some_and(|s| {
						s.len() == 22
							&& s.bytes()
								.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
					}) {
					return Some(invalid_body(StatusCode::UNPROCESSABLE_ENTITY));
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

	pub(super) fn rejected(&self, error: &leptoskit_rpc::Error) -> Response {
		let status =
			StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
		let Self::Event { event_id, .. } = self else {
			return status.into_response();
		};
		let (status, code, message) = match error.message() {
			"confirmationConflict" => (
				status,
				"event_conflict",
				"This eventId was already used with different fields.",
			),
			"unknownSubject" => (status, "unknown_subject", "No matching linked subject."),
			"unknownAttempt" => (status, "unknown_attempt", "No matching attempt."),
			"appProofUnavailable" => (status, "unknown_action", "No matching app action."),
			"pullRequiresAttempt" => (
				StatusCode::UNPROCESSABLE_ENTITY,
				"pull_requires_attempt",
				"Name the attempt you are answering.",
			),
			"noOpenPullCheck" => (
				status,
				"no_open_pull_check",
				"No pending check for that attempt.",
			),
			"eventAge" => (
				StatusCode::UNPROCESSABLE_ENTITY,
				"occurred_at_out_of_range",
				"The event time is out of range.",
			),
			"eventPeriod" => (
				StatusCode::UNPROCESSABLE_ENTITY,
				"occurred_outside_period",
				"The event is outside the current period.",
			),
			"eventWindow" => (
				StatusCode::UNPROCESSABLE_ENTITY,
				"occurred_outside_window",
				"The event is outside the eligible window.",
			),
			"attemptClosed" => (status, "action_unavailable", "The attempt is closed."),
			_ => return status.into_response(),
		};
		(
			status,
			Json(json!({"status":"rejected","eventId":event_id,"error":code,"message":message})),
		)
			.into_response()
	}
}
