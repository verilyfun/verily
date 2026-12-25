//! What a person is told about their own attempts: where each one stands, why
//! proof wasn't accepted, and when they can do the action again.

use std::collections::HashMap;
use std::slice;

use chrono::DateTime;
use chrono::TimeZone as _;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_rpc as rpc;
use verily_api::AppealStatus;
use verily_api::AttemptRow;
use verily_api::AttemptStatus;
use verily_api::NoReward;
use verily_api::ProofReason;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionDefinitionStatus;
use verily_shared::ActionRecurrence;
use verily_shared::ActionRequirementView;
use verily_shared::EvidenceDecisionStatus;
use verily_verification::reasons;

use super::attempts::ACCOUNT_LIMIT;
use super::attempts::POOL_CLOSED;
use super::attempts::POOL_EMPTY;
use super::attempts::decision_status;
use super::attempts::newest_first;
use super::attempts::status_of;
use super::db;
use super::name;
use super::requirements;
use crate::schema::Appeal;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;

/// One attempt as the person who made it sees it.
pub(super) async fn attempt_row(
	connection: &impl Read,
	attempt: &Attempt,
	action: Option<&ActionRow>,
) -> rpc::Result<AttemptRow> {
	Records::of(connection, slice::from_ref(attempt))
		.await?
		.row(attempt, action)
}

/// What is stored about some attempts, read for all of them at once so that a
/// long list takes as many queries as a short one.
pub(super) struct Records {
	/// The status of each attempt's appeal.
	appeals: HashMap<Id<Attempt>, String>,
	decisions: Decisions,
}

/// The newest decision on each proof, by its attempt and requirement.
type Decisions = HashMap<(Id<Attempt>, String), EvidenceDecision>;

impl Records {
	pub(super) async fn of(connection: &impl Read, attempts: &[Attempt]) -> rpc::Result<Self> {
		let ids = attempts.iter().map(|attempt| attempt.id);
		let appeals = Appeal::query()
			.filter(|row| row.attempt_id.in_list(ids))
			.all(connection)
			.await
			.map_err(db)?;
		Ok(Self {
			appeals: appeals
				.into_iter()
				.map(|appeal| (appeal.attempt_id, appeal.status))
				.collect(),
			decisions: newest_decisions(connection, attempts).await?,
		})
	}

	/// The row of one of these attempts.
	pub(super) fn row(
		&self,
		attempt: &Attempt,
		action: Option<&ActionRow>,
	) -> rpc::Result<AttemptRow> {
		let status = status_of(&attempt.status);
		let appeal = match self.appeals.get(&attempt.id).map(String::as_str) {
			Some("open") => AppealStatus::Pending,
			Some("overturned") => AppealStatus::Accepted,
			Some("upheld") => AppealStatus::Rejected,
			None if status == AttemptStatus::Rejected => AppealStatus::Available,
			_ => AppealStatus::Unavailable,
		};
		Ok(AttemptRow {
			id: attempt.id.to_string(),
			action_id: action
				.filter(|action| action.status != name(&ActionDefinitionStatus::Private))
				.map(|action| action.id.to_string()),
			action_title: action
				.map(|action| action.title.clone())
				.unwrap_or_default(),
			status,
			appeal,
			started_at: Some(attempt.started_at.to_rfc3339()),
			reason: match action {
				Some(action) => reason_in(&self.decisions, attempt, &requirements(action)?),
				None => None,
			},
			no_reward: no_reward(attempt),
		})
	}
}

/// The person's attempt at the action in this period, if they started one.
pub(super) async fn current_attempt(
	connection: &impl Read,
	participant: Id<AuthAccount>,
	action: &ActionRow,
	now: DateTime<Utc>,
) -> rpc::Result<Option<Attempt>> {
	let period = period_key(action, now);
	Attempt::query()
		.filter(|row| {
			row.action_id.eq(action.id)
				& row.participant_id.eq(participant)
				& row.period_key.eq(period)
		})
		.first(connection)
		.await
		.map_err(db)
}

/// Which decision an attempt's reason comes from. Only an attempt that was
/// refused, or waits for a person, has one.
fn explained_by(attempt: &Attempt) -> Option<EvidenceDecisionStatus> {
	match status_of(&attempt.status) {
		AttemptStatus::Rejected => Some(EvidenceDecisionStatus::Rejected),
		AttemptStatus::PendingReview => Some(EvidenceDecisionStatus::ManualReview),
		_ => None,
	}
}

async fn newest_decisions(connection: &impl Read, attempts: &[Attempt]) -> rpc::Result<Decisions> {
	let explained: Vec<_> = attempts
		.iter()
		.filter(|attempt| explained_by(attempt).is_some())
		.map(|attempt| attempt.id)
		.collect();
	if explained.is_empty() {
		return Ok(Decisions::new());
	}
	let mut proofs: HashMap<_, _> = Evidence::query()
		.filter(|row| row.attempt_id.in_list(explained))
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|proof| (proof.id, (proof.attempt_id, proof.requirement_key)))
		.collect();
	if proofs.is_empty() {
		return Ok(Decisions::new());
	}
	let ids: Vec<_> = proofs.keys().copied().collect();
	let decisions = EvidenceDecision::query().filter(|row| row.evidence_id.in_list(ids));
	Ok(newest_first(decisions)
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		// Each proof is taken once, by its newest decision.
		.filter_map(|decision| Some((proofs.remove(&decision.evidence_id)?, decision)))
		.collect())
}

/// Why the first required proof that wasn't accepted wasn't.
pub(super) async fn reason(
	connection: &impl Read,
	attempt: &Attempt,
	requirements: &[ActionRequirementView],
) -> rpc::Result<Option<ProofReason>> {
	let decisions = newest_decisions(connection, slice::from_ref(attempt)).await?;
	Ok(reason_in(&decisions, attempt, requirements))
}

/// Proof that waits for a person has a reason only when it is the size of the
/// reward, because the others would say what the server looks out for.
fn reason_in(
	decisions: &Decisions,
	attempt: &Attempt,
	requirements: &[ActionRequirementView],
) -> Option<ProofReason> {
	let decided = explained_by(attempt)?;
	let decision = requirements
		.iter()
		.filter(|rule| rule.is_required)
		.filter_map(|rule| decisions.get(&(attempt.id, rule.id.to_string())))
		.find(|decision| decision_status(&decision.status) == Some(decided))?;
	let public = reasons::public_decision_reason(Some(&decision.reason_code), Some(decided));
	let reason = proof_reason(public);
	match decided {
		EvidenceDecisionStatus::Rejected => Some(reason),
		_ => Some(reason).filter(|reason| *reason == ProofReason::PayoutReview),
	}
}

fn proof_reason(public: &str) -> ProofReason {
	match public {
		reasons::OUTSIDE_AREA => ProofReason::OutsideArea,
		reasons::LOCATION_NOT_PRECISE | reasons::LOCATION_TOO_OLD => ProofReason::LocationUnclear,
		reasons::PHONE_CLOCK => ProofReason::PhoneClock,
		reasons::RECORDING_LENGTH => ProofReason::RecordingLength,
		reasons::CHALLENGE_WORD_MISSING
		| reasons::CHALLENGE_WORD_TOO_EARLY
		| reasons::CHALLENGE_WORD_NOT_HEARD => ProofReason::WordNotHeard,
		reasons::CODE_NOT_MATCHED => ProofReason::WrongCode,
		reasons::MOTION_NOT_MATCHED => ProofReason::MovementNotMatched,
		reasons::CAPTURE_NOT_VERIFIED => ProofReason::CaptureNotVerified,
		reasons::APP_NOT_CONFIRMED => ProofReason::AppNotConfirmed,
		reasons::APP_NO_ANSWER => ProofReason::AppNoAnswer,
		reasons::PAYOUT_REVIEW => ProofReason::PayoutReview,
		_ => ProofReason::NotShown,
	}
}

/// Why a verified attempt won nothing.
pub(super) fn no_reward(attempt: &Attempt) -> Option<NoReward> {
	if status_of(&attempt.status) != AttemptStatus::Verified {
		return None;
	}
	match attempt.reward_outcome.as_deref()? {
		POOL_EMPTY => Some(NoReward::AllTaken),
		ACCOUNT_LIMIT => Some(NoReward::AccountLimit),
		POOL_CLOSED => Some(NoReward::Ended),
		_ => None,
	}
}

fn is_daily(action: &ActionRow) -> bool {
	action.recurrence == name(&ActionRecurrence::Daily)
}

/// The action's own time zone, or UTC when it has none that is known.
fn time_zone(action: &ActionRow) -> chrono_tz::Tz {
	action.time_zone.parse().unwrap_or(chrono_tz::Tz::UTC)
}

/// `once`, or the day in the action's time zone for a daily action.
pub(super) fn period_key(action: &ActionRow, now: DateTime<Utc>) -> String {
	if is_daily(action) {
		let local = now.with_timezone(&time_zone(action));
		local.format("%Y-%m-%d").to_string()
	} else {
		"once".to_owned()
	}
}

/// When the next period of a daily action begins, unless it is over by then.
pub(super) fn next_period(action: &ActionRow, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
	let begins = is_daily(action).then(|| next_day(time_zone(action), now))??;
	action
		.closes_at
		.is_none_or(|closes| begins < closes)
		.then_some(begins)
}

/// The first moment of the next day in `zone`.
fn next_day(zone: chrono_tz::Tz, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
	let tomorrow = now.with_timezone(&zone).date_naive().succ_opt()?;
	// Where the clocks go forward at midnight, the day begins an hour later.
	let begins = (0..24).find_map(|hour| {
		zone.from_local_datetime(&tomorrow.and_hms_opt(hour, 0, 0)?)
			.earliest()
	})?;
	Some(begins.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_next_day_begins_at_its_first_moment_in_the_time_zone() {
		for (zone, now, begins) in [
			("UTC", "2026-12-24T16:30:00Z", "2026-12-25T00:00:00Z"),
			("UTC", "2026-12-24T00:00:00Z", "2026-12-25T00:00:00Z"),
			// Already Christmas Day in Tokyo, and still the 23rd in Honolulu.
			("Asia/Tokyo", "2026-12-24T16:30:00Z", "2026-12-25T15:00:00Z"),
			(
				"Pacific/Honolulu",
				"2026-12-24T09:30:00Z",
				"2026-12-24T10:00:00Z",
			),
			// The clocks went from midnight straight to one in the morning.
			(
				"Asia/Beirut",
				"2022-03-26T12:00:00Z",
				"2022-03-26T22:00:00Z",
			),
			// They went back from midnight to eleven in the evening.
			(
				"Asia/Beirut",
				"2022-10-29T12:00:00Z",
				"2022-10-29T22:00:00Z",
			),
		] {
			let now: DateTime<Utc> = now.parse().unwrap();
			let begins: DateTime<Utc> = begins.parse().unwrap();
			assert_eq!(next_day(zone.parse().unwrap(), now), Some(begins), "{zone}");
		}
	}

	#[test]
	fn an_attempt_without_its_action_has_an_empty_title() {
		let attempt = Attempt {
			id: Id::from_uuid(uuid::Uuid::from_u128(1)),
			action_id: Id::from_uuid(uuid::Uuid::from_u128(2)),
			participant_id: Id::from_uuid(uuid::Uuid::from_u128(3)),
			period_key: "once".into(),
			idempotency_key: "gone".into(),
			status: "rejected".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			started_at: Utc::now(),
			submitted_at: None,
			verified_at: None,
			updated_at: Utc::now(),
		};
		let records = Records {
			appeals: HashMap::new(),
			decisions: Decisions::new(),
		};
		let row = records.row(&attempt, None).unwrap();
		assert_eq!((row.action_id, row.action_title), (None, String::new()));
		assert_eq!((row.appeal, row.reason), (AppealStatus::Available, None));
	}

	#[test]
	fn a_reason_without_words_of_its_own_only_says_that_the_proof_was_not_shown() {
		assert_eq!(proof_reason("something_new"), ProofReason::NotShown);
		assert_eq!(
			proof_reason(reasons::OUTSIDE_AREA),
			ProofReason::OutsideArea
		);
	}
}
