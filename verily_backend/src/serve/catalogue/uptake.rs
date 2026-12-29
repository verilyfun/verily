//! How a creator's actions are going: counts, and never who or why.

use std::collections::HashMap;

use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Column;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::ActionUptake;
use verily_api::PayoutsTaken;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionDefinitionStatus;
use verily_shared::ActionOpportunity;
use verily_shared::RewardPoolStatus;

use crate::schema::Attempt;
use crate::serve::db;

/// Attempts at these of `creator`'s actions, counted by action. An action
/// nobody else has started has no entry.
///
/// Policies give creators no access to attempts, and raw SQL skips policies.
/// So the query itself keeps to `creator`'s own actions, and no attempt leaves
/// it. The creator trying their own action says nothing about uptake, so that
/// isn't counted either.
pub(super) async fn counts(
	connection: &impl Read,
	creator: Id<AuthAccount>,
	actions: impl IntoIterator<Item = Id<ActionRow>>,
) -> rpc::Result<HashMap<Uuid, ActionUptake>> {
	let mut args = vec![Value::Uuid(creator.uuid())];
	args.extend(actions.into_iter().map(|action| Value::Uuid(action.uuid())));
	if args.len() == 1 {
		return Ok(HashMap::new());
	}
	let listed = (2..=args.len())
		.map(|n| format!("${n}"))
		.collect::<Vec<_>>()
		.join(", ");
	// Counted first and joined last, so Postgres reads the attempts in one go.
	// Joined first, it expects a few rows, and once it keeps one plan for every
	// creator, it fetches a big creator's attempts action by action.
	let rows = Statement::new(
		format!(
			"SELECT counted.* FROM (
			 SELECT action_id, COUNT(DISTINCT participant_id),
			 COUNT(*) FILTER (WHERE status IN ('verifying', 'pending_review')),
			 COUNT(*) FILTER (WHERE status = 'verified'),
			 COUNT(*) FILTER (WHERE status = 'rejected')
			 FROM attempts WHERE participant_id <> $1 AND action_id IN ({listed})
			 GROUP BY action_id
			 ) counted JOIN actions a ON a.id = counted.action_id
			 WHERE a.creator_id = $1"
		),
		args,
	)
	.reads::<ActionRow>()
	.reads::<Attempt>()
	.fetch(connection)
	.await
	.map_err(db)?;
	rows.into_iter()
		.map(|row| {
			let [
				action,
				Value::Int(people_started),
				Value::Int(being_checked),
				Value::Int(verified),
				Value::Int(not_accepted),
			] = row.as_slice()
			else {
				return Err(rpc::Error::retry("backendUnavailable"));
			};
			let action =
				Id::<ActionRow>::from_value(action.clone()).map_err(|error| db(error.into()))?;
			Ok((
				action.uuid(),
				ActionUptake {
					people_started: *people_started,
					being_checked: *being_checked,
					verified: *verified,
					not_accepted: *not_accepted,
					payouts: None,
				},
			))
		})
		.collect()
}

/// One action's counts with what its reward has given out, or nothing for a
/// draft. The reward was read for its creator, so it can still be unfunded.
pub(super) fn of(
	action: &ActionOpportunity,
	counts: &HashMap<Uuid, ActionUptake>,
) -> Option<ActionUptake> {
	if action.status == ActionDefinitionStatus::Draft {
		return None;
	}
	let payouts = action
		.reward
		.as_ref()
		.filter(|reward| {
			!matches!(
				reward.status,
				RewardPoolStatus::Draft | RewardPoolStatus::AwaitingFunding
			)
		})
		.map(|reward| PayoutsTaken {
			taken: reward.max_payouts.saturating_sub(reward.payouts_remaining),
			total: reward.max_payouts,
		});
	Some(ActionUptake {
		payouts,
		..counts.get(&action.id).copied().unwrap_or_default()
	})
}
