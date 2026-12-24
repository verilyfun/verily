//! Sending the payouts a pool owes.
//!
//! A try has three steps: it claims the payout, sends it, and stores how that
//! went. No transaction is open while Solana answers, so a slow endpoint holds
//! neither a lock nor a database connection. The claim counts the try, and an
//! outcome is stored only while the payout is still in that try, so a late
//! answer never overwrites what a later try or the pool's end has settled.
//!
//! Every try sends the index the payout was reserved with. The escrow pays an
//! index once, so a try that follows an unclear answer is safe.

use std::str::FromStr;

use chrono::{Duration, Utc};
use leptoskit_db::{Connection, Db, Tx};
use solana_kit_client::methods::Commitment;
use solana_kit_core::Address;
use uuid::Uuid;
use verily_shared::{RewardPayoutStatus, RewardPayoutView, RewardPoolStatus, Timestamp};

use super::{
	RewardsError, expected_address, expected_from_pool, has_review, lock_pool, locked_payout, name,
	parse_cluster, parse_payout, parse_status, payout_view,
};
use crate::config::Rewards;
use crate::decide::{
	self, ReleaseCode, ReleaseInput, ReleaseOutcome, StoredExpiry, review_blocks_release,
};
use crate::gateway::{Gateway, read_escrow_parts};
use crate::schema::{PayoutWalletRow, RewardPayoutRow, RewardPoolRow};

/// How long one try may talk to Solana.
const SEND_LIMIT: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// When a claimed try counts as lost, for example because its server stopped.
const LEASE: Duration = Duration::minutes(10);
const _: () = assert!(SEND_LIMIT.as_secs() < LEASE.num_seconds().unsigned_abs());

/// The wait after a first failure that can pass by itself. It doubles with
/// each further one.
const FIRST_WAIT: Duration = Duration::minutes(1);
/// The longest of those waits.
const LONGEST_WAIT: Duration = Duration::hours(1);
/// The wait after a failure that someone has to repair, such as a frozen token
/// account.
const REPAIR_WAIT: Duration = Duration::days(1);

/// Releases older than this must show in finalized state. Finality takes about
/// 13 seconds, and a payout counts as released once it is confirmed.
const FINAL_AFTER: Duration = Duration::minutes(1);

/// Result of a release attempt. The index on the payout does not change.
#[derive(Clone, Debug)]
pub struct ReleaseReport {
	/// Payout after the attempt.
	pub payout: RewardPayoutView,
	/// Why it paid or did not.
	pub outcome: ReleaseOutcome,
	/// How often this payout has been tried, this one included.
	pub tries: i64,
}

/// A payout this try may send.
struct Claim {
	payout: RewardPayoutRow,
	pool: RewardPoolRow,
	recipient: Address,
	stored_expiry: StoredExpiry,
	releases: Releases,
}

/// Payouts of the pool that are released already.
#[derive(Clone, Copy)]
struct Releases {
	/// All of them, which confirmed state has to show.
	confirmed: u16,
	/// The ones that finalized state has to show by now.
	finalized: u16,
}

enum Claimed {
	/// Nothing to send. The report says why.
	Answered(Box<ReleaseReport>),
	Send(Box<Claim>),
}

/// Tries to pay `payout_id` now, even when its next try is due later.
///
/// A missing signer, a review hold, or a chain mismatch does not mark the
/// payout released. A failure stores its code and when to try again.
///
/// # Errors
///
/// `payoutClosed` when the pool can't pay any more, `payoutInFlight` while
/// another try is under way, and [`RewardsError::Unavailable`] while rewards
/// are off. None of them counts as a try.
pub async fn release_payout(
	db: &Db,
	rewards: &Rewards,
	payout_id: Uuid,
) -> Result<ReleaseReport, RewardsError> {
	try_payout(db, rewards, payout_id, Timing::Now).await
}

/// Like [`release_payout`], but leaves a payout alone until its next try is
/// due. Servers that work on the same list share it this way.
///
/// # Errors
///
/// Also `payoutNotDue`, which doesn't count as a try either.
pub async fn release_due_payout(
	db: &Db,
	rewards: &Rewards,
	payout_id: Uuid,
) -> Result<ReleaseReport, RewardsError> {
	try_payout(db, rewards, payout_id, Timing::WhenDue).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timing {
	Now,
	WhenDue,
}

async fn try_payout(
	db: &Db,
	rewards: &Rewards,
	payout_id: Uuid,
	timing: Timing,
) -> Result<ReleaseReport, RewardsError> {
	let claimed = db
		.transaction(async |tx| claim(tx, rewards, payout_id, timing).await)
		.await?;
	let claim = match claimed {
		Claimed::Answered(report) => return Ok(*report),
		Claimed::Send(claim) => claim,
	};
	let outcome = tokio::time::timeout(SEND_LIMIT, send(rewards, &claim))
		.await
		// It may have been sent. The next try reads the escrow first.
		.unwrap_or_else(|_| failed(ReleaseCode::ReleaseUnconfirmed, true));
	// Money may have moved, so a busy database gets more than one chance to
	// store that. If all fail, the lease ends and the next try finds out.
	let mut tries = 0;
	loop {
		tries += 1;
		let stored = db
			.transaction(async |tx| settle(tx, &claim, &outcome).await)
			.await;
		if tries == 3 || !matches!(stored, Err(RewardsError::Contended)) {
			return stored;
		}
		tokio::time::sleep(std::time::Duration::from_millis(200)).await;
	}
}

/// Puts a payout whose try broke off behind the others that are due.
///
/// # Errors
///
/// When the database fails.
pub async fn postpone_payout(
	connection: &impl Connection,
	payout_id: Uuid,
) -> Result<(), RewardsError> {
	let now = Utc::now();
	RewardPayoutRow::update()
		.filter(|row| {
			row.id.eq(leptoskit_db::Id::from_uuid(payout_id))
				& row.status.ne(name(&RewardPayoutStatus::Released))
				& row.status.ne(name(&RewardPayoutStatus::Expired))
				// A try that got as far as its claim has a due time already.
				& (row.release_due_at.is_null() | row.release_due_at.lte(now))
		})
		.set(|row| row.release_due_at, Some(now + LEASE))
		.run(connection)
		.await?;
	Ok(())
}

async fn claim(
	tx: &Tx,
	rewards: &Rewards,
	payout_id: Uuid,
	timing: Timing,
) -> Result<Claimed, RewardsError> {
	let mut payout = locked_payout(tx, payout_id).await?;
	let pool = RewardPoolRow::get(tx, payout.pool_id).await?;
	let now = Utc::now();
	let status = parse_payout(&payout.status);
	if status == Some(RewardPayoutStatus::Released) {
		return Ok(answered(&payout, &pool, ReleaseOutcome::AlreadyReleased));
	}
	let stored_expiry = match parse_status(&pool.status) {
		Some(RewardPoolStatus::Funded) => StoredExpiry::MatchedAtFunding,
		Some(RewardPoolStatus::Ended) => StoredExpiry::SetByServer,
		_ => return Err(RewardsError::Conflict("payoutClosed")),
	};
	if matches!(status, None | Some(RewardPayoutStatus::Expired))
		|| payout.payable_until <= now
		|| pool.refund_after <= now
	{
		return Err(RewardsError::Conflict("payoutClosed"));
	}
	if in_flight(&payout, now) {
		return Err(RewardsError::Conflict("payoutInFlight"));
	}
	if timing == Timing::WhenDue && payout.release_due_at.is_some_and(|due| due > now) {
		return Err(RewardsError::Conflict("payoutNotDue"));
	}
	let accepted = has_review(tx, &payout).await?;
	if (status == Some(RewardPayoutStatus::HeldForReview) && !accepted)
		|| review_blocks_release(
			pool.amount_per_payout,
			Some(rewards.review_threshold_atoms),
			accepted,
		) {
		return hold(tx, payout, &pool, Hold::Review).await;
	}
	// Also repair reservations made before linking updated waiting payouts.
	if payout.recipient_wallet.is_none() {
		payout.recipient_wallet = PayoutWalletRow::query()
			.filter(|row| row.account_id.eq(payout.account_id))
			.first(tx)
			.await?
			.map(|wallet| wallet.wallet_address);
	}
	let Some(recipient) = payout.recipient_wallet.clone() else {
		return hold(tx, payout, &pool, Hold::Wallet).await;
	};
	if !rewards.chain_ready() {
		return Err(RewardsError::Unavailable);
	}
	payout.status = name(&RewardPayoutStatus::Releasing);
	payout.release_tries += 1;
	payout.updated_at = now;
	let Ok(recipient) = Address::from_str(&recipient) else {
		let outcome = failed(ReleaseCode::InvalidRecipient, false);
		record(&mut payout, &outcome, now);
		payout.save(tx).await?;
		return Ok(answered(&payout, &pool, outcome));
	};
	payout.last_error_code = None;
	payout.release_due_at = Some(now + LEASE);
	payout.save(tx).await?;
	let releases = releases(tx, &pool, now).await?;
	Ok(Claimed::Send(Box::new(Claim {
		payout,
		pool,
		recipient,
		stored_expiry,
		releases,
	})))
}

/// Whether another try has this payout. A failed one leaves its code behind.
fn in_flight(payout: &RewardPayoutRow, now: Timestamp) -> bool {
	parse_payout(&payout.status) == Some(RewardPayoutStatus::Releasing)
		&& payout.last_error_code.is_none()
		&& payout.release_due_at.is_some_and(|until| until > now)
}

/// Counts the payouts of `pool` that are released.
///
/// The ones from the last minute count only for confirmed state. Finalized
/// state may not show them yet, and expecting them there would refuse every
/// payout that follows another within seconds.
async fn releases(
	connection: &impl Connection,
	pool: &RewardPoolRow,
	now: Timestamp,
) -> Result<Releases, RewardsError> {
	let released = RewardPayoutRow::query()
		.filter(|row| row.pool_id.eq(pool.id) & row.status.eq(name(&RewardPayoutStatus::Released)));
	let older = released
		.clone()
		.filter(|row| row.updated_at.lte(now - FINAL_AFTER));
	let most = |count| u16::try_from(count).unwrap_or(u16::MAX);
	Ok(Releases {
		confirmed: most(released.count(connection).await?),
		finalized: most(older.count(connection).await?),
	})
}

/// Reads the escrow and, when it can pay this index, sends the payout.
async fn send(rewards: &Rewards, claim: &Claim) -> ReleaseOutcome {
	// An escrow has the same address on every network. After a move to another
	// one, what is there says nothing about this pool.
	if claim.pool.mint != rewards.mint
		|| parse_cluster(&claim.pool.cluster) != Some(rewards.cluster)
	{
		return failed(ReleaseCode::EscrowMismatch, false);
	}
	let (Ok(expected), Ok(escrow_address)) = (
		expected_from_pool(rewards, &claim.pool),
		expected_address(&claim.pool),
	) else {
		return failed(ReleaseCode::EscrowMismatch, false);
	};
	let read =
		|commitment| read_escrow_parts(&rewards.gateway, &expected, escrow_address, commitment);
	let (finalized, vault) = match read(Commitment::Finalized).await {
		Ok(parts) => parts,
		Err(failure) => return failed(failure.release_code(), true),
	};
	let confirmed = match read(Commitment::Confirmed).await {
		Ok((confirmed, _)) => confirmed,
		Err(failure) => return failed(failure.release_code(), true),
	};
	let vault_address = finalized
		.as_ref()
		.and_then(|account| decide::decode_escrow(&account.data))
		.map(|decoded| decoded.vault);
	let index = u16::try_from(claim.payout.payout_index).unwrap_or(u16::MAX);
	let outcome = decide_on_both(
		&ReleaseInput {
			expected,
			stored_expiry: claim.stored_expiry,
			finalized,
			confirmed,
			vault,
			escrow_address,
			index,
			recorded_released: claim.releases.finalized,
			now_unix: Utc::now().timestamp(),
			signer_available: rewards.has_signers(),
		},
		claim.releases.confirmed,
	);
	if outcome != PAYABLE {
		return outcome;
	}
	// The escrow can pay. Only a configured signer makes that a payout.
	if let (Gateway::Solana(solana), Some(signers), Some(vault_address)) =
		(&rewards.gateway, rewards.signers(), vault_address)
	{
		return solana
			.submit_release(
				escrow_address,
				vault_address,
				claim.recipient,
				index,
				signers,
			)
			.await;
	}
	outcome
}

/// What the escrow says when it can pay. Only a configured signer makes that a
/// payout.
const PAYABLE: ReleaseOutcome = ReleaseOutcome::Failed {
	code: ReleaseCode::SignerUnavailable,
	retryable: true,
};

/// Decides on the finalized escrow, and then on the confirmed one, which is
/// what a release would act on.
///
/// The creator may have closed this pool's escrow and opened another at the
/// same address, which would pay an index a second time. That one doesn't show
/// every release so far, `recorded_confirmed`.
fn decide_on_both(input: &ReleaseInput, recorded_confirmed: u16) -> ReleaseOutcome {
	let settled = decide::decide_release(input);
	if settled != PAYABLE {
		return settled;
	}
	match decide::decide_release(&ReleaseInput {
		finalized: input.confirmed.clone(),
		recorded_released: recorded_confirmed,
		..input.clone()
	}) {
		PAYABLE => PAYABLE,
		// Not final yet, so the next try looks again.
		ReleaseOutcome::Failed { code, .. } => failed(code, true),
		ReleaseOutcome::Released { .. } | ReleaseOutcome::AlreadyReleased => {
			failed(ReleaseCode::ReleasePendingFinality, true)
		}
	}
}

async fn settle(
	tx: &Tx,
	claim: &Claim,
	outcome: &ReleaseOutcome,
) -> Result<ReleaseReport, RewardsError> {
	// The pool first, as when an index is reserved.
	lock_pool(tx, claim.pool.chain_pool_id).await?;
	let mut pool = RewardPoolRow::get(tx, claim.pool.id).await?;
	let mut payout = locked_payout(tx, claim.payout.id.uuid()).await?;
	let ours = parse_payout(&payout.status) == Some(RewardPayoutStatus::Releasing)
		&& payout.release_tries == claim.payout.release_tries;
	if ours {
		let now = Utc::now();
		record(&mut payout, outcome, now);
		payout.updated_at = now;
		payout.save(tx).await?;
		if parse_payout(&payout.status) == Some(RewardPayoutStatus::Released) {
			pool.payouts_released += 1;
			pool.updated_at = now;
			pool.save(tx).await?;
		}
	}
	Ok(ReleaseReport {
		payout: payout_view(&payout, &pool),
		outcome: outcome.clone(),
		tries: claim.payout.release_tries,
	})
}

/// Writes how a try went to its payout: the new status, and after a failure
/// why, and when to try again.
fn record(payout: &mut RewardPayoutRow, outcome: &ReleaseOutcome, now: Timestamp) {
	let (status, signature, failure) = match outcome {
		ReleaseOutcome::Released { signature } => {
			(RewardPayoutStatus::Released, Some(signature.clone()), None)
		}
		ReleaseOutcome::AlreadyReleased => (RewardPayoutStatus::Released, None, None),
		ReleaseOutcome::Failed {
			code,
			retryable: true,
		} => (
			RewardPayoutStatus::Releasing,
			None,
			Some((code, wait_after(payout.release_tries))),
		),
		ReleaseOutcome::Failed {
			code,
			retryable: false,
		} => (RewardPayoutStatus::Failed, None, Some((code, REPAIR_WAIT))),
	};
	payout.status = name(&status);
	payout.release_signature = signature;
	payout.last_error_code = failure.map(|(code, _)| name(code));
	payout.release_due_at = failure.map(|(_, wait)| now + wait);
}

/// The wait after failed try number `tries`: 1, 2, 4 and so on up to 60
/// minutes.
fn wait_after(tries: i64) -> Duration {
	let doublings = u32::try_from(tries.clamp(1, 7) - 1).unwrap_or(0);
	(FIRST_WAIT * 2_i32.pow(doublings)).min(LONGEST_WAIT)
}

enum Hold {
	Review,
	Wallet,
}

async fn hold(
	tx: &Tx,
	mut payout: RewardPayoutRow,
	pool: &RewardPoolRow,
	hold: Hold,
) -> Result<Claimed, RewardsError> {
	let (status, code) = match hold {
		Hold::Review => (
			RewardPayoutStatus::HeldForReview,
			ReleaseCode::ReleaseRejected,
		),
		Hold::Wallet => (
			RewardPayoutStatus::AwaitingWallet,
			ReleaseCode::InvalidRecipient,
		),
	};
	payout.status = name(&status);
	// Due as soon as the person or the wallet is there.
	payout.release_due_at = None;
	payout.updated_at = Utc::now();
	payout.save(tx).await?;
	Ok(answered(&payout, pool, failed(code, false)))
}

fn answered(payout: &RewardPayoutRow, pool: &RewardPoolRow, outcome: ReleaseOutcome) -> Claimed {
	Claimed::Answered(Box::new(ReleaseReport {
		payout: payout_view(payout, pool),
		outcome,
		tries: payout.release_tries,
	}))
}

fn failed(code: ReleaseCode, retryable: bool) -> ReleaseOutcome {
	ReleaseOutcome::Failed { code, retryable }
}

#[cfg(test)]
mod tests;
