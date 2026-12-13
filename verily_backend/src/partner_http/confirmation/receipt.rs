//! The durable outcome of one App event id.
//!
//! A confirmation that fails a business rule is a decision, not a fault: the
//! partner retries its delivery until it hears back, so the same event id must
//! hear the same answer every time. This module records that answer next to
//! the successful confirmations, in the App's one event namespace, and replays
//! it. Only the decision and a digest of the normalized fields are kept — no
//! subject, action, occurrence time, attempt, or body — because a receipt is a
//! replay record, not a copy of the partner's data.

use leptoskit_db::DbError;
use leptoskit_db::Read;
use leptoskit_db::Tx;
use leptoskit_rpc as rpc;
use verily_verification::binding::sha256_hex;

use super::ConfirmationBody;
use crate::schema::NewVerilyAppConfirmationReceiptRow;
use crate::schema::VerilyAppConfirmationReceiptRow;
use crate::schema::VerilyAppRow;

/// A business-rule answer that a retried event id must hear again.
///
/// These are the rejections documented for the push contract: each depends on
/// committed state that later requests can change, so the first answer is
/// final for its event id. Anything else — a safety hold, a settlement
/// failure, a database fault — rolls the delivery back and leaves the event id
/// unused for the App to retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
	UnknownAction,
	UnknownSubject,
	UnknownAttempt,
	PullRequiresAttempt,
	NoOpenPullCheck,
	EventAge,
	EventPeriod,
	EventWindow,
	AttemptClosed,
}

impl Rejection {
	/// The stable wire code, also the receipt's stored discriminator.
	pub(crate) fn code(self) -> &'static str {
		match self {
			Self::UnknownAction => "unknown_action",
			Self::UnknownSubject => "unknown_subject",
			Self::UnknownAttempt => "unknown_attempt",
			Self::PullRequiresAttempt => "pull_requires_attempt",
			Self::NoOpenPullCheck => "no_open_pull_check",
			Self::EventAge => "occurred_at_out_of_range",
			Self::EventPeriod => "occurred_outside_period",
			Self::EventWindow => "occurred_outside_window",
			Self::AttemptClosed => "action_unavailable",
		}
	}

	pub(crate) fn from_code(code: &str) -> Option<Self> {
		Some(match code {
			"unknown_action" => Self::UnknownAction,
			"unknown_subject" => Self::UnknownSubject,
			"unknown_attempt" => Self::UnknownAttempt,
			"pull_requires_attempt" => Self::PullRequiresAttempt,
			"no_open_pull_check" => Self::NoOpenPullCheck,
			"occurred_at_out_of_range" => Self::EventAge,
			"occurred_outside_period" => Self::EventPeriod,
			"occurred_outside_window" => Self::EventWindow,
			"action_unavailable" => Self::AttemptClosed,
			_ => return None,
		})
	}

	/// The status of the documented push contract, which is not always the
	/// status of the internal error that carries the same decision.
	pub(crate) fn status(self) -> u16 {
		match self {
			Self::UnknownAction | Self::UnknownSubject | Self::UnknownAttempt => 404,
			Self::PullRequiresAttempt | Self::EventAge | Self::EventPeriod | Self::EventWindow => {
				422
			}
			Self::NoOpenPullCheck | Self::AttemptClosed => 409,
		}
	}

	pub(crate) fn message(self) -> &'static str {
		match self {
			Self::UnknownAction => "No matching app action.",
			Self::UnknownSubject => "No matching linked subject.",
			Self::UnknownAttempt => "No matching attempt.",
			Self::PullRequiresAttempt => "Name the attempt you are answering.",
			Self::NoOpenPullCheck => "No pending check for that attempt.",
			Self::EventAge => "The event time is out of range.",
			Self::EventPeriod => "The event is outside the current period and its two-hour grace.",
			Self::EventWindow => "The event is outside the eligible window.",
			Self::AttemptClosed => "The attempt is closed.",
		}
	}

	/// The same decision as an RPC failure, for the legacy verdict wire format
	/// that has no receipt namespace of its own.
	pub(crate) fn into_error(self) -> rpc::Error {
		rpc::Error::Refused {
			code: self.code().to_owned(),
			message: self.message().to_owned(),
			status: self.status(),
		}
	}

	/// The stored answer for one event id, ready to be rendered or replayed.
	fn stored(self, duplicate: bool) -> StoredRejection {
		StoredRejection {
			rejection: self,
			duplicate,
		}
	}
}

/// A rejection as the confirmation route answers it.
pub(crate) struct StoredRejection {
	pub rejection: Rejection,
	/// True when this answer replays a receipt rather than recording one.
	pub duplicate: bool,
}

impl StoredRejection {
	pub(crate) fn recorded(rejection: Rejection) -> Self {
		rejection.stored(false)
	}

	pub(crate) fn replayed(rejection: Rejection) -> Self {
		rejection.stored(true)
	}
}

/// A fingerprint of the normalized event fields an event id is bound to, with
/// the event id itself.
///
/// Field validation has already restricted every value but the final event id,
/// which may contain colons, so the separators cannot be confused. Occurrence
/// time is compared at the precision the wire accepts, in UTC.
pub(crate) fn event_payload(body: &ConfirmationBody) -> Option<(&str, String)> {
	let ConfirmationBody::Event {
		event_id,
		action,
		subject,
		occurred_at,
		attempt,
	} = body
	else {
		return None;
	};
	let digest = sha256_hex(
		format!(
			"verily:confirmation-event:v1:{action}:{subject}:{}:{}:{event_id}",
			occurred_at.timestamp_micros(),
			attempt.map_or_else(String::new, |id| id.to_string()),
		)
		.as_bytes(),
	);
	Some((event_id.as_str(), digest))
}

/// The receipt already recorded for this App's event id, if any.
pub(crate) async fn find(
	db: &impl Read,
	app: &VerilyAppRow,
	event_id: &str,
) -> rpc::Result<Option<VerilyAppConfirmationReceiptRow>> {
	Ok(VerilyAppConfirmationReceiptRow::query()
		.filter(|r| r.app_id.eq(app.id) & r.event_id.eq(event_id.to_owned()))
		.first(db)
		.await?)
}

/// Record a decided rejection for an event id that has no outcome yet.
///
/// The unique `(app_id, event_id)` index decides a race between two servers.
/// The loser reports contention so its delivery runs again and replays the
/// receipt the winner wrote, instead of reporting a database failure.
pub(crate) async fn record(
	tx: &Tx,
	app: &VerilyAppRow,
	event_id: &str,
	payload_digest: &str,
	rejection: Rejection,
) -> rpc::Result<()> {
	let inserted = NewVerilyAppConfirmationReceiptRow {
		app_id: app.id,
		event_id: event_id.to_owned(),
		payload_digest: payload_digest.to_owned(),
		rejection_code: rejection.code().to_owned(),
	}
	.insert(tx)
	.await;
	match inserted {
		Ok(_) => Ok(()),
		Err(DbError::Conflict { .. }) => Err(rpc::Error::Contended),
		Err(error) => Err(error.into()),
	}
}

impl VerilyAppConfirmationReceiptRow {
	/// The decision this receipt stands for. A code outside the closed set is
	/// a corrupt row, which fails the delivery instead of answering wrongly.
	pub(crate) fn rejection(&self) -> rpc::Result<Rejection> {
		Rejection::from_code(&self.rejection_code)
			.ok_or_else(|| rpc::Error::server("unknown confirmation rejection code"))
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn event(occurred_at: &str) -> ConfirmationBody {
		event_with(occurred_at, "walk", "vls_ABCDEFGHIJKLMNOPQRSTUV", None)
	}

	fn event_with(
		occurred_at: &str,
		action: &str,
		subject: &str,
		attempt: Option<&str>,
	) -> ConfirmationBody {
		let mut body = json!({
			"eventId": "evt:walk-1",
			"action": action,
			"subject": subject,
			"occurredAt": occurred_at,
		});
		if let Some(attempt) = attempt {
			body["attempt"] = json!(attempt);
		}
		serde_json::from_value(body).unwrap()
	}

	#[test]
	fn every_rejection_round_trips_through_its_stored_code() {
		for rejection in [
			Rejection::UnknownAction,
			Rejection::UnknownSubject,
			Rejection::UnknownAttempt,
			Rejection::PullRequiresAttempt,
			Rejection::NoOpenPullCheck,
			Rejection::EventAge,
			Rejection::EventPeriod,
			Rejection::EventWindow,
			Rejection::AttemptClosed,
		] {
			assert_eq!(Rejection::from_code(rejection.code()), Some(rejection));
			assert_ne!(rejection.message(), "");
		}
		assert_eq!(Rejection::from_code("confirmation_conflict"), None);
		assert_eq!(Rejection::from_code(""), None);
	}

	#[test]
	fn the_payload_digest_binds_the_normalized_fields_and_nothing_else() {
		let body = event("2026-12-13T08:30:00.000Z");
		let (event_id, digest) = event_payload(&body).unwrap();
		assert_eq!(event_id, "evt:walk-1");
		assert_eq!(digest.len(), 64);
		assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
		// The same instant, written without a fraction or in another zone.
		for same in [
			event("2026-12-13T08:30:00Z"),
			event("2026-12-13T09:30:00.000+01:00"),
		] {
			assert_eq!(event_payload(&same).unwrap().1, digest);
		}
		// A different microsecond, action, subject, or named attempt is not.
		for changed in [
			event("2026-12-13T08:30:00.000001Z"),
			event_with(
				"2026-12-13T08:30:00.000Z",
				"jog",
				"vls_ABCDEFGHIJKLMNOPQRSTUV",
				None,
			),
			event_with(
				"2026-12-13T08:30:00.000Z",
				"walk",
				"vls_ZYXWVUTSRQPONMLKJIHGFE",
				None,
			),
			event_with(
				"2026-12-13T08:30:00.000Z",
				"walk",
				"vls_ABCDEFGHIJKLMNOPQRSTUV",
				Some("0198bc26-4be5-7ca0-94d2-000000000a01"),
			),
		] {
			assert_ne!(event_payload(&changed).unwrap().1, digest);
		}
	}
}
