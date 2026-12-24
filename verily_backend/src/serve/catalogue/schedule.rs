//! Maps creator schedules to the action and pool records the store enforces.

use chrono::Duration;
use chrono::Utc;
use leptoskit_rpc as rpc;
use verily_api::DraftFunding;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_shared::ActionOpportunity;
use verily_shared::ActionRecurrence;
use verily_shared::RewardPoolStatus;
use verily_shared::RewardTermsDraft;
use verily_shared::Timestamp;

pub(super) fn read(action: &ActionOpportunity) -> DraftSchedule {
	let mut schedule = DraftSchedule {
		recurrence: match action.recurrence {
			ActionRecurrence::Once => DraftRecurrence::Once,
			ActionRecurrence::Daily => DraftRecurrence::Daily,
		},
		time_zone: action.time_zone.clone(),
		opens_at: action.opens_at.map(|date| date.to_rfc3339()),
		closes_at: action.closes_at.map(|date| date.to_rfc3339()),
		max_verified_completions: action.max_verified_completions,
		..DraftSchedule::default()
	};
	if let Some(pool) = &action.reward {
		schedule.max_payouts = pool.max_payouts;
		schedule.max_wins_per_account = pool.max_wins_per_account;
		schedule.expires_at = Some(pool.expires_at.to_rfc3339());
		schedule.refund_delay_days = pool.refund_delay_days;
		schedule.funding = match pool.status {
			RewardPoolStatus::Draft => DraftFunding::Editable,
			RewardPoolStatus::AwaitingFunding => DraftFunding::AwaitingFunding,
			_ if super::offered_reward(action, Utc::now()).is_some() => DraftFunding::Locked,
			RewardPoolStatus::Funded | RewardPoolStatus::Ended | RewardPoolStatus::Closed => {
				DraftFunding::Ended
			}
		};
	}
	schedule
}

/// Only clients without a schedule can add a reward without specifying its expiry.
pub(super) fn legacy(mut schedule: DraftSchedule) -> DraftSchedule {
	schedule
		.expires_at
		.get_or_insert_with(|| (Utc::now() + Duration::days(30)).to_rfc3339());
	schedule
}

fn instant(text: &str) -> rpc::Result<Timestamp> {
	chrono::DateTime::parse_from_rfc3339(text)
		.map(|value| value.to_utc())
		.map_err(|_| rpc::Error::invalid("invalidScheduleDate"))
}

pub(crate) fn window(
	schedule: &DraftSchedule,
) -> rpc::Result<(Option<Timestamp>, Option<Timestamp>)> {
	if schedule.time_zone.len() > 64 || schedule.time_zone.parse::<chrono_tz::Tz>().is_err() {
		return Err(rpc::Error::invalid("invalidTimeZone"));
	}
	if schedule
		.max_verified_completions
		.is_some_and(|limit| limit < 1)
	{
		return Err(rpc::Error::invalid("invalidCapacity"));
	}
	let opens = schedule.opens_at.as_deref().map(instant).transpose()?;
	let closes = schedule.closes_at.as_deref().map(instant).transpose()?;
	if opens.zip(closes).is_some_and(|(start, end)| end <= start) {
		return Err(rpc::Error::invalid("invalidActionWindow"));
	}
	Ok((opens, closes))
}

pub(super) fn terms(
	schedule: &DraftSchedule,
	amount_per_payout: i64,
) -> rpc::Result<RewardTermsDraft> {
	// The store also enforces budget, lifetime, payout and refund bounds and
	// refuses edits after funding starts, regardless of the client's hint.
	if schedule.max_wins_per_account > schedule.max_payouts {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let expiry = schedule
		.expires_at
		.as_deref()
		.ok_or_else(|| rpc::Error::invalid("invalidScheduleDate"))?;
	Ok(RewardTermsDraft {
		amount_per_payout,
		max_payouts: schedule.max_payouts,
		max_wins_per_account: schedule.max_wins_per_account,
		expires_at: instant(expiry)?,
		refund_delay_days: schedule.refund_delay_days,
	})
}
