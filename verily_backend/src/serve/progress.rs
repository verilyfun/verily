//! What a person is told about their own attempts: where each one stands, why
//! proof wasn't accepted, and when they can do the action again.

use std::collections::HashMap;

use chrono::DateTime;
use chrono::TimeZone as _;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Column;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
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
use super::attempts::decision_history;
use super::attempts::decision_status;
use super::attempts::evidence_for;
use super::attempts::latest_decision;
use super::attempts::status_of;
use super::catalogue::accepts_proof;
use super::db;
use super::external::asked_app;
use super::external::unconfirmable;
use super::moderation::is_action_safety_held;
use super::name;
use super::requirements;
use super::review::appeal_ends;
use crate::schema::Appeal;
use crate::schema::AppealResolutionRow;
use crate::schema::Attempt;
use crate::schema::Evidence;

/// What was answered to the appeals about these attempts. There's an answer once
/// an appeal is decided, and it's only for the attempt's own participant. It
/// takes one read, however many attempts there are.
pub(super) async fn appeal_answers(
	connection: &impl Read,
	attempts: &[Attempt],
) -> rpc::Result<HashMap<Id<Attempt>, String>> {
	if attempts.is_empty() {
		return Ok(HashMap::new());
	}
	let listed = (1..=attempts.len())
		.map(|n| format!("${n}"))
		.collect::<Vec<_>>()
		.join(", ");
	let rows = Statement::new(
		format!(
			"SELECT p.attempt_id, r.note FROM appeals p
			 JOIN appeal_resolutions r ON r.appeal_id = p.id
			 WHERE p.attempt_id IN ({listed})"
		),
		attempts
			.iter()
			.map(|attempt| Value::Uuid(attempt.id.uuid()))
			.collect(),
	)
	.reads::<Appeal>()
	.reads::<AppealResolutionRow>()
	.fetch(connection)
	.await
	.map_err(db)?;
	rows.into_iter()
		.map(|row| {
			let [attempt, Value::Text(note)] = row.as_slice() else {
				return Err(rpc::Error::retry("backendUnavailable"));
			};
			let attempt =
				Id::<Attempt>::from_value(attempt.clone()).map_err(|error| db(error.into()))?;
			Ok((attempt, note.clone()))
		})
		.collect()
}

/// One attempt as the person who made it sees it, with the `answer` to its
/// appeal from [`appeal_answers`].
pub(super) async fn attempt_row(
	cx: &rpc::QueryCx,
	attempt: &Attempt,
	action: Option<&ActionRow>,
	answer: Option<String>,
) -> rpc::Result<AttemptRow> {
	let connection = cx.db();
	let status = status_of(&attempt.status);
	let appeal = Appeal::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.first(connection)
		.await
		.map_err(db)?;
	let ends = if appeal.is_none() && status == AttemptStatus::Rejected {
		Some(appeal_ends(connection, attempt).await.map_err(db)?)
	} else {
		None
	};
	let appeal = match appeal.as_ref().map(|row| row.status.as_str()) {
		Some("open") => AppealStatus::Pending,
		Some("overturned") => AppealStatus::Accepted,
		Some("upheld") => AppealStatus::Rejected,
		None if ends.is_some_and(|ends| Utc::now() < ends) => AppealStatus::Available,
		_ => AppealStatus::Unavailable,
	};
	let (reason, can_continue) = match action {
		Some(action) => {
			let requirements = requirements(action)?;
			(
				reason(connection, attempt, &requirements).await?,
				can_continue(connection, attempt, action, Utc::now()).await?,
			)
		}
		None => (None, false),
	};
	let waiting_for = if status == AttemptStatus::CollectingEvidence {
		// Whether it can answer also depends on its creator's account.
		let system = connection
			.connection()
			.system("see whether an App can still answer");
		asked_app(&system, attempt).await?
	} else {
		None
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
		appeal_until: ends.map(|ends| ends.to_rfc3339()),
		appeal_proof_gone: appeal == AppealStatus::Pending
			&& refused_recording_is_gone(connection, attempt).await?,
		appeal_answer: answer,
		started_at: Some(attempt.started_at.to_rfc3339()),
		reason,
		no_reward: no_reward(attempt),
		can_continue,
		waiting_for,
	})
}

/// Whether the file of a refused photo, video or sound recording is deleted.
async fn refused_recording_is_gone(connection: &impl Read, attempt: &Attempt) -> rpc::Result<bool> {
	let without_file = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id) & row.storage_path.is_null())
		.all(connection)
		.await
		.map_err(db)?;
	for evidence in without_file {
		if matches!(evidence.kind.as_str(), "photo" | "video" | "audio")
			&& !evidence.is_set_aside()
			&& latest_decision(connection, evidence.id).await?
				== Some(EvidenceDecisionStatus::Rejected)
		{
			return Ok(true);
		}
	}
	Ok(false)
}

/// Whether the attempt can still go on: `begin_attempt` would return it again,
/// or it's for an App's request that hasn't ended.
async fn can_continue(
	connection: &impl Read,
	attempt: &Attempt,
	action: &ActionRow,
	now: DateTime<Utc>,
) -> rpc::Result<bool> {
	if status_of(&attempt.status) != AttemptStatus::CollectingEvidence
		|| attempt.period_key != period_key(action, now)
		|| !accepts_proof(action, now)
		|| is_action_safety_held(connection, &action.id.to_string()).await?
	{
		return Ok(false);
	}
	Ok(unconfirmable(connection, [action]).await?.is_empty())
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

/// Why the first required proof that wasn't accepted wasn't. Proof that waits
/// for a person has a reason only when it is the size of the reward, because
/// the others would say what the server looks out for.
pub(super) async fn reason(
	connection: &impl Read,
	attempt: &Attempt,
	requirements: &[ActionRequirementView],
) -> rpc::Result<Option<ProofReason>> {
	let decided = match status_of(&attempt.status) {
		AttemptStatus::Rejected => EvidenceDecisionStatus::Rejected,
		AttemptStatus::PendingReview => EvidenceDecisionStatus::ManualReview,
		_ => return Ok(None),
	};
	for requirement in requirements.iter().filter(|rule| rule.is_required) {
		let Some(evidence) = evidence_for(connection, attempt, requirement).await? else {
			continue;
		};
		let decision = decision_history(evidence.id)
			.first(connection)
			.await
			.map_err(db)?;
		if let Some(decision) = decision
			&& decision_status(&decision.status) == Some(decided)
		{
			let public =
				reasons::public_decision_reason(Some(&decision.reason_code), Some(decided));
			let reason = proof_reason(public);
			return Ok(match decided {
				EvidenceDecisionStatus::Rejected => Some(reason),
				_ => Some(reason).filter(|reason| *reason == ProofReason::PayoutReview),
			});
		}
	}
	Ok(None)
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
	fn a_reason_without_words_of_its_own_only_says_that_the_proof_was_not_shown() {
		assert_eq!(proof_reason("something_new"), ProofReason::NotShown);
		assert_eq!(
			proof_reason(reasons::OUTSIDE_AREA),
			ProofReason::OutsideArea
		);
	}
}
