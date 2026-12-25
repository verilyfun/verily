//! Looking at the chain without being asked.
//!
//! A creator can end, close or fund their escrow with their own wallet and never
//! come back to the app. [`watch_escrows`] finds that out, a bounded number of
//! pools at a time, and records only what is certain. The decisions are those
//! the creator's own requests make, from the same reads and under the same
//! locks, so it can run next to them and more than once at a time.

use chrono::{DateTime, Duration, Utc};
use leptoskit_db::{Column, Connection, Db, DbError, Id, Read, Statement, Value};
use verily_shared::RewardPoolStatus;

use super::{RewardsError, end_pool, name, parse_status, refund_delay, settle_funding, try_escrow};
use crate::config::Rewards;
use crate::decide::EscrowState;
use crate::schema::RewardPoolRow;

/// Pools one run looks at. Each costs one request, and a second one while its
/// funding can't be seen.
const POOLS_A_RUN: i64 = 50;
/// How long a pool is left alone after a look.
const LOOK_AGAIN_AFTER: Duration = Duration::minutes(5);
/// How long the creator's app has to confirm a funding by itself after it asked
/// for the transaction.
const FUNDING_HEAD_START: Duration = Duration::minutes(2);

/// Looks at the escrows of the pools that have waited longest, and records what
/// their creators did on their own. Returns how many pools the chain answered
/// about.
///
/// - A funded pool whose escrow ends earlier than the row says ends with the
///   escrow's dates. Its payouts stay as they are, and the program still pays
///   them until the refund date.
/// - A funded pool whose escrow is gone ends too, with nothing left to reserve.
///   What became of its payouts is for [`super::confirm_close`] to settle.
/// - A pool that waits for its funding goes the way [`super::confirm_funding`]
///   sends it.
///
/// Any other answer changes nothing, and the pool waits for its next turn like
/// the rest. It takes a [`Db`] and never a transaction, so no lock is held while
/// the chain is read.
///
/// # Errors
///
/// Returns [`RewardsError::Unavailable`] when the chain doesn't answer. The run
/// stops there, and the pools it didn't get to are first in the next one. The
/// one it stopped at has had its turn, so a pool that can never be read doesn't
/// hold up the others. A server that has no chain has nothing to ask, which is
/// no error.
pub async fn watch_escrows(db: &Db, rewards: &Rewards) -> Result<usize, RewardsError> {
	if !rewards.chain_ready() {
		return Ok(0);
	}
	let mut looked_at = 0;
	for id in due(db, rewards).await? {
		// Before the chain is read, so a read that fails uses up the turn too. And
		// before the row is, because `settle_funding` stores nothing if any of it
		// has changed since.
		mark_looked_at(db, id).await?;
		// Read now, because the pools before this one took their time.
		let Some(pool) = RewardPoolRow::find(db, id).await? else {
			continue;
		};
		match look(db, rewards, &pool).await {
			// A refusal is an answer that isn't certain. In the other two cases
			// someone changed the pool meanwhile, and knew more.
			Ok(())
			| Err(RewardsError::Reward(_) | RewardsError::Contended | RewardsError::NotFound) => {}
			Err(error) => return Err(error),
		}
		looked_at += 1;
	}
	Ok(looked_at)
}

/// The pools whose turn it is, the ones that have waited longest first.
///
/// Only pools of the network and token this server reads: it can't see the
/// others' escrows. From the refund date on, a funded pool gives nothing out, so
/// an earlier end changes nothing for anybody.
async fn due(db: &Db, rewards: &Rewards) -> Result<Vec<Id<RewardPoolRow>>, RewardsError> {
	let now = Utc::now();
	let rows = db
		.fetch(Statement {
			// The two databases don't agree on where a missing time sorts.
			sql: "SELECT id FROM reward_pools
			 WHERE cluster = $1 AND mint = $2
			   AND ((status = $3 AND refund_after > $4)
			        OR (status = $5 AND updated_at <= $6))
			   AND (chain_looked_at IS NULL OR chain_looked_at <= $7)
			 ORDER BY chain_looked_at NULLS FIRST, id LIMIT $8"
				.into(),
			args: vec![
				Value::Text(name(&rewards.cluster)),
				Value::Text(rewards.mint.clone()),
				Value::Text(name(&RewardPoolStatus::Funded)),
				Value::Timestamp(now),
				Value::Text(name(&RewardPoolStatus::AwaitingFunding)),
				Value::Timestamp(now - FUNDING_HEAD_START),
				Value::Timestamp(now - LOOK_AGAIN_AFTER),
				Value::Int(POOLS_A_RUN),
			],
		})
		.await?;
	rows.into_iter()
		.flatten()
		.map(|id| Id::from_value(id).map_err(|error| DbError::from(error).into()))
		.collect()
}

/// Reads `pool`'s escrow and records what is certain about it.
async fn look(db: &Db, rewards: &Rewards, pool: &RewardPoolRow) -> Result<(), RewardsError> {
	match parse_status(&pool.status) {
		Some(RewardPoolStatus::AwaitingFunding) => {
			settle_funding(db, rewards, pool, "").await?;
		}
		Some(RewardPoolStatus::Funded) => {
			// A node that is behind has answered, so the other pools go on.
			let Ok(escrow) = try_escrow(rewards, pool).await? else {
				return Ok(());
			};
			let over = match escrow {
				// An escrow stores whole seconds, and the row may not.
				EscrowState::Open(open) if open.escrow.expires_at < pool.expires_at.timestamp() => {
					DateTime::from_timestamp(open.escrow.expires_at, 0)
						.map(|end| (end, refund_delay(pool)))
				}
				EscrowState::Open(_) => None,
				// No proof earns anything from it, whenever it came.
				EscrowState::Closed => Some((Utc::now(), Duration::zero())),
			};
			if let Some((end, delay)) = over {
				end_pool(db, pool, end, delay).await?;
			}
		}
		_ => {}
	}
	Ok(())
}

/// Gives `pool` its turn, which sends it to the back of the line.
///
/// It writes this column alone, so it can't undo what someone else stores. It
/// also keeps the audit log for changes that mean something.
async fn mark_looked_at(db: &Db, pool: Id<RewardPoolRow>) -> Result<(), DbError> {
	db.execute(Statement {
		sql: "UPDATE reward_pools SET chain_looked_at = $1 WHERE id = $2".into(),
		args: vec![Value::Timestamp(Utc::now()), Value::Uuid(pool.uuid())],
	})
	.await?;
	Ok(())
}
