//! Sending the payouts a pool owes.
//!
//! A try has three steps: it claims the payout, sends it, and stores how that
//! went. No transaction is open while Solana answers, so a slow endpoint holds
//! neither a lock nor a database connection. The claim counts the try, and an
//! outcome is stored only while the payout is still in that try, so a late
//! answer never overwrites what a later try or the pool's end has settled.
//!
//! Every try sends the index the payout was reserved with, and the escrow pays
//! an index once. The signature of a release is stored before it is sent, so a
//! try that follows an unclear answer first finds out what became of the last
//! one, before it asks whether anything holds the payout. That also works if
//! the creator has replaced the escrow meanwhile.

use std::str::FromStr;

use chrono::{Duration, Utc};
use leptoskit_db::{Connection, Db, DbError, Read, Tx};
use solana_kit_client::methods::Commitment;
use solana_kit_core::{Address, Signature};
use uuid::Uuid;
use verily_shared::{RewardPayoutStatus, RewardPayoutView, RewardPoolStatus, Timestamp};

use super::{
	RewardsError, expected_address, expected_from_pool, has_review, lock_pool, locked_payout, name,
	parse_payout, parse_status, payout_view, same_network,
};
use crate::chain::{EarlierRelease, ReleaseTrace, Submission, associated_token_address};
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
/// How long a try may look for the release of an earlier one.
const LOOK_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
const _: () =
	assert!(LOOK_LIMIT.as_secs() + SEND_LIMIT.as_secs() < LEASE.num_seconds().unsigned_abs());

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

/// A payout as this try claimed it. The try may store its outcome only while
/// the payout still has this status and count.
struct Owed {
	payout: RewardPayoutRow,
	pool: RewardPoolRow,
}

/// A payout this try may send.
struct Claim {
	owed: Owed,
	stored_expiry: StoredExpiry,
	recipient: Address,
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
	/// The gate keeps it back. It is looked at again after a while.
	Kept,
	/// An earlier try stored a release. What became of it comes first,
	/// whatever holds the payout now, because no hold undoes a payment.
	Look(Box<Owed>),
	Send(Box<Claim>),
}

/// Says whether a payout has to wait for something that rewards don't know
/// about, such as staff who look into its winner. Both are asked in the
/// transaction that claims the payout, and again in the one that stores its
/// signature, right before it is sent.
pub trait PayoutGate: Sync {
	/// Whether anything keeps the payout back.
	fn keeps(
		&self,
		tx: &Tx,
		payout: &RewardPayoutRow,
	) -> impl Future<Output = Result<bool, DbError>> + Send;

	/// Whether a reviewer whose word still counts accepted each required proof
	/// behind a large payout. It may not be the one who accepted the payout.
	fn proof_accepted(
		&self,
		tx: &Tx,
		payout: &RewardPayoutRow,
	) -> impl Future<Output = Result<bool, RewardsError>> + Send;
}

/// Keeps nothing back.
struct OpenGate;

impl PayoutGate for OpenGate {
	async fn keeps(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, DbError> {
		Ok(false)
	}

	async fn proof_accepted(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, RewardsError> {
		Ok(true)
	}
}

/// Tries to pay `payout_id` now, even when its next try is due later. It asks
/// no [`PayoutGate`], so it is for tests and tools.
///
/// A missing signer, a review hold, or a chain mismatch does not mark the
/// payout released. A failure stores its code and when to try again.
///
/// # Errors
///
/// `payoutClosed` when the pool can't pay any more and nothing is left to look
/// for, `payoutInFlight` while another try is under way, and [`RewardsError::Unavailable`] while rewards
/// are off. None of them counts as a try.
pub async fn release_payout(
	db: &Db,
	rewards: &Rewards,
	payout_id: Uuid,
) -> Result<ReleaseReport, RewardsError> {
	try_payout(db, rewards, &OpenGate, payout_id, Timing::Now).await
}

/// Like [`release_payout`], but leaves a payout alone until its next try is
/// due, and while `gate` keeps it back. Servers that work on the same list
/// share it this way.
///
/// # Errors
///
/// Also `payoutNotDue` and `payoutKept`. They don't count as a try either,
/// unless the payout was held between its claim and its sending.
pub async fn release_due_payout(
	db: &Db,
	rewards: &Rewards,
	gate: &impl PayoutGate,
	payout_id: Uuid,
) -> Result<ReleaseReport, RewardsError> {
	try_payout(db, rewards, gate, payout_id, Timing::WhenDue).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timing {
	Now,
	WhenDue,
}

async fn try_payout(
	db: &Db,
	rewards: &Rewards,
	gate: &impl PayoutGate,
	payout_id: Uuid,
	timing: Timing,
) -> Result<ReleaseReport, RewardsError> {
	let mut claimed = db
		.transaction(async |tx| claim(tx, rewards, gate, payout_id, timing).await)
		.await?;
	if let Claimed::Look(owed) = claimed {
		let earlier = tokio::time::timeout(LOOK_LIMIT, settle_earlier(rewards, &owed))
			.await
			.unwrap_or_else(|_| Some(failed(ReleaseCode::RpcUnavailable, true)));
		if let Some(outcome) = earlier {
			return store_outcome(db, &owed, &outcome).await;
		}
		claimed = db
			.transaction(async |tx| claim_after(tx, rewards, gate, &owed).await)
			.await?;
	}
	let claim = match claimed {
		Claimed::Answered(report) => return Ok(*report),
		Claimed::Send(claim) => claim,
		Claimed::Kept | Claimed::Look(_) => return Err(RewardsError::Conflict("payoutKept")),
	};
	let outcome = tokio::time::timeout(SEND_LIMIT, send(db, rewards, gate, &claim))
		.await
		// It may have been sent. The next try looks for it first.
		.unwrap_or_else(|_| Ok(failed(ReleaseCode::ReleaseUnconfirmed, true)))?;
	store_outcome(db, &claim.owed, &outcome).await
}

/// Money may have moved, so a busy database gets more than one chance to store
/// that. If all fail, the claim ends and the next try finds out.
async fn store_outcome(
	db: &Db,
	owed: &Owed,
	outcome: &ReleaseOutcome,
) -> Result<ReleaseReport, RewardsError> {
	let mut tries = 0;
	loop {
		tries += 1;
		let stored = db
			.transaction(async |tx| settle(tx, owed, outcome).await)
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
	gate: &impl PayoutGate,
	payout_id: Uuid,
	timing: Timing,
) -> Result<Claimed, RewardsError> {
	let payout = locked_payout(tx, payout_id).await?;
	let pool = RewardPoolRow::get(tx, payout.pool_id).await?;
	let now = Utc::now();
	if parse_payout(&payout.status) == Some(RewardPayoutStatus::Released) {
		return Ok(answered(&payout, &pool, ReleaseOutcome::AlreadyReleased));
	}
	let looks = payout.sent_signature.is_some();
	let payable = payable(&payout, &pool, now);
	if !looks && payable.is_none() {
		return Err(RewardsError::Conflict("payoutClosed"));
	}
	if in_flight(&payout, now) {
		return Err(RewardsError::Conflict("payoutInFlight"));
	}
	if timing == Timing::WhenDue && payout.release_due_at.is_some_and(|due| due > now) {
		return Err(RewardsError::Conflict("payoutNotDue"));
	}
	let mut owed = Owed { payout, pool };
	if let (false, Some(stored_expiry)) = (looks, payable) {
		return prepare(tx, rewards, gate, owed, stored_expiry, Counted(false)).await;
	}
	if !rewards.chain_ready() {
		return Err(RewardsError::Unavailable);
	}
	owed.payout.release_tries += 1;
	keep_from_others(&mut owed.payout, now);
	owed.payout.save(tx).await?;
	Ok(Claimed::Look(Box::new(owed)))
}

/// Goes on with a try once it is known that the earlier release paid nothing
/// and never will. Past the time to pay it, the payout expires.
async fn claim_after(
	tx: &Tx,
	rewards: &Rewards,
	gate: &impl PayoutGate,
	looked: &Owed,
) -> Result<Claimed, RewardsError> {
	let mut payout = locked_payout(tx, looked.payout.id.uuid()).await?;
	if !in_try(&payout, &looked.payout) {
		return Err(RewardsError::Conflict("payoutInFlight"));
	}
	let pool = RewardPoolRow::get(tx, payout.pool_id).await?;
	let now = Utc::now();
	payout.sent_signature = None;
	payout.sent_last_valid_height = None;
	if let Some(stored_expiry) = payable(&payout, &pool, now) {
		let owed = Owed { payout, pool };
		return prepare(tx, rewards, gate, owed, stored_expiry, Counted(true)).await;
	}
	let code = ReleaseCode::RefundWindowReached;
	payout.status = name(&RewardPayoutStatus::Expired);
	payout.last_error_code = Some(name(&code));
	payout.release_due_at = None;
	payout.updated_at = now;
	payout.save(tx).await?;
	Ok(answered(&payout, &pool, failed(code, false)))
}

/// Whether `payout` is still in the try that claimed it as `claimed`.
fn in_try(payout: &RewardPayoutRow, claimed: &RewardPayoutRow) -> bool {
	payout.status == claimed.status && payout.release_tries == claimed.release_tries
}

/// Whether a release may still be sent for the payout, and then what the
/// stored expiry says about the escrow's.
fn payable(payout: &RewardPayoutRow, pool: &RewardPoolRow, now: Timestamp) -> Option<StoredExpiry> {
	let stored_expiry = match parse_status(&pool.status) {
		Some(RewardPoolStatus::Funded) => StoredExpiry::MatchedAtFunding,
		Some(RewardPoolStatus::Ended) => StoredExpiry::SetByServer,
		_ => return None,
	};
	let over = matches!(
		parse_payout(&payout.status),
		None | Some(RewardPayoutStatus::Expired)
	) || gave_up(payout)
		|| payout.payable_until <= now
		|| pool.refund_after <= now;
	(!over).then_some(stored_expiry)
}

/// Whether nobody will pay the payout any more. While it isn't known what
/// became of a release, it may still turn out to be paid.
pub(super) fn is_over(payout: &RewardPayoutRow, pool: &RewardPoolRow, now: Timestamp) -> bool {
	parse_payout(&payout.status) != Some(RewardPayoutStatus::Released)
		&& payout.sent_signature.is_none()
		&& payable(payout, pool, now).is_none()
}

/// Whether the payout waits for a reviewer at `now` and can still be sent once
/// one accepts its proof.
///
/// # Errors
///
/// When the database fails.
pub async fn waits_for_review(
	connection: &impl Read,
	payout: &RewardPayoutRow,
	now: Timestamp,
) -> Result<bool, DbError> {
	if parse_payout(&payout.status) != Some(RewardPayoutStatus::HeldForReview) {
		return Ok(false);
	}
	let pool = RewardPoolRow::get(connection, payout.pool_id).await?;
	Ok(payable(payout, &pool, now).is_some())
}

/// Whether a try is in the payout's count already.
struct Counted(bool);

/// Claims the payout for sending, unless something holds it.
async fn prepare(
	tx: &Tx,
	rewards: &Rewards,
	gate: &impl PayoutGate,
	mut owed: Owed,
	stored_expiry: StoredExpiry,
	Counted(counted): Counted,
) -> Result<Claimed, RewardsError> {
	let now = Utc::now();
	let obstacle = obstacle(tx, rewards, gate, &owed).await?;
	let payout = &mut owed.payout;
	match obstacle {
		Some(Obstacle::Kept) => {
			payout.release_due_at = Some(now + LEASE);
			payout.save(tx).await?;
			return Ok(Claimed::Kept);
		}
		Some(Obstacle::Review) => return hold(tx, owed, Hold::Review).await,
		None => {}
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
		return hold(tx, owed, Hold::Wallet).await;
	};
	if !rewards.chain_ready() {
		return Err(RewardsError::Unavailable);
	}
	payout.status = name(&RewardPayoutStatus::Releasing);
	if !counted {
		payout.release_tries += 1;
	}
	keep_from_others(payout, now);
	let Ok(recipient) = Address::from_str(&recipient) else {
		let outcome = failed(ReleaseCode::InvalidRecipient, false);
		record(payout, &outcome, now);
		payout.save(tx).await?;
		return Ok(answered(payout, &owed.pool, outcome));
	};
	payout.save(tx).await?;
	let releases = releases(tx, &owed.pool, now).await?;
	Ok(Claimed::Send(Box::new(Claim {
		owed,
		stored_expiry,
		recipient,
		releases,
	})))
}

/// Gives this try the payout until it is done, or for ten minutes.
fn keep_from_others(payout: &mut RewardPayoutRow, now: Timestamp) {
	payout.release_due_at = Some(now + LEASE);
	payout.updated_at = now;
	if parse_payout(&payout.status) == Some(RewardPayoutStatus::Releasing) {
		payout.last_error_code = None;
	}
}

/// Whether another try has this payout. A failed one leaves its code behind.
fn in_flight(payout: &RewardPayoutRow, now: Timestamp) -> bool {
	parse_payout(&payout.status) == Some(RewardPayoutStatus::Releasing)
		&& payout.last_error_code.is_none()
		&& payout.release_due_at.is_some_and(|until| until > now)
}

/// Makes the payout due now, unless a try has it.
pub(super) fn look_soon(payout: &mut RewardPayoutRow, now: Timestamp) {
	if !in_flight(payout, now) {
		payout.release_due_at = None;
	}
}

/// Whether the last try found that the escrow is closed for good. Whatever is
/// at its address later is another one, which owes this payout nothing.
fn gave_up(payout: &RewardPayoutRow) -> bool {
	parse_payout(&payout.status) == Some(RewardPayoutStatus::Failed)
		&& payout.last_error_code.as_deref() == Some(&*name(&ReleaseCode::EscrowClosed))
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

/// Why a payout can't be sent now.
enum Obstacle {
	/// The gate keeps it back.
	Kept,
	/// It needs a reviewer.
	Review,
}

/// What people have decided, or still have to, that stops this payout now.
async fn obstacle(
	tx: &Tx,
	rewards: &Rewards,
	gate: &impl PayoutGate,
	Owed { payout, pool }: &Owed,
) -> Result<Option<Obstacle>, RewardsError> {
	if gate.keeps(tx, payout).await? {
		return Ok(Some(Obstacle::Kept));
	}
	let threshold = Some(rewards.review_threshold_atoms);
	let blocks = |accepted| review_blocks_release(pool.amount_per_payout, threshold, accepted);
	if parse_payout(&payout.status) != Some(RewardPayoutStatus::HeldForReview) && !blocks(false) {
		return Ok(None);
	}
	let accepted = has_review(tx, payout).await? && gate.proof_accepted(tx, payout).await?;
	// A broken threshold blocks even what a reviewer accepted.
	Ok((!accepted || blocks(true)).then_some(Obstacle::Review))
}

/// Reads the escrow and, when it can pay this index, sends the payout.
///
/// An error means that nothing was sent. The payout then waits for the end of
/// its claim.
async fn send(
	db: &Db,
	rewards: &Rewards,
	gate: &impl PayoutGate,
	claim: &Claim,
) -> Result<ReleaseOutcome, RewardsError> {
	let Owed { payout, pool } = &claim.owed;
	if !same_network(rewards, pool) {
		return Ok(failed(ReleaseCode::EscrowMismatch, false));
	}
	let (Ok(expected), Ok(escrow_address)) =
		(expected_from_pool(rewards, pool), expected_address(pool))
	else {
		return Ok(failed(ReleaseCode::EscrowMismatch, false));
	};
	let read =
		|commitment| read_escrow_parts(&rewards.gateway, &expected, escrow_address, commitment);
	let (finalized, vault) = match read(Commitment::Finalized).await {
		Ok(parts) => parts,
		Err(failure) => return Ok(failed(failure.release_code(), true)),
	};
	let confirmed = match read(Commitment::Confirmed).await {
		Ok((confirmed, _)) => confirmed,
		Err(failure) => return Ok(failed(failure.release_code(), true)),
	};
	let vault_address = finalized
		.as_ref()
		.and_then(|account| decide::decode_escrow(&account.data))
		.map(|decoded| decoded.vault);
	let index = u16::try_from(payout.payout_index).unwrap_or(u16::MAX);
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
	if outcome == failed(ReleaseCode::EscrowClosed, false) {
		let for_good = closed_for_good(rewards, pool, escrow_address).await;
		return Ok(failed(ReleaseCode::EscrowClosed, !for_good));
	}
	if outcome != PAYABLE {
		return Ok(outcome);
	}
	// The escrow can pay. Only a configured signer makes that a payout.
	let (Gateway::Solana(solana), Some(signers), Some(vault_address)) =
		(&rewards.gateway, rewards.signers(), vault_address)
	else {
		return Ok(outcome);
	};
	let release = match solana
		.sign_release(
			escrow_address,
			vault_address,
			claim.recipient,
			index,
			signers,
		)
		.await
	{
		Ok(release) => release,
		Err(outcome) => return Ok(outcome),
	};
	// Solana may have taken minutes to answer. Somebody may have held the
	// payout since it was claimed, and once it is sent nobody can.
	db.transaction(async |tx| {
		if obstacle(tx, rewards, gate, &claim.owed).await?.is_some() {
			return Err(RewardsError::Conflict("payoutKept"));
		}
		store_trace(tx, payout, Some(release.trace())).await
	})
	.await?;
	Ok(match solana.submit_release(&release).await {
		Submission::Sent(outcome) => outcome,
		Submission::Refused(outcome) => {
			// If this fails, the next try only waits until the release can no
			// longer land.
			store_trace(db, payout, None).await.ok();
			outcome
		}
	})
}

/// Finds out what became of the release that an earlier try stored. `None`
/// means that it paid nothing and never will, so another one may be sent.
async fn settle_earlier(rewards: &Rewards, owed: &Owed) -> Option<ReleaseOutcome> {
	let payout = &owed.payout;
	let signature = payout.sent_signature.as_deref()?;
	if !same_network(rewards, &owed.pool) {
		return Some(failed(ReleaseCode::EscrowMismatch, false));
	}
	let trace = signature
		.parse::<Signature>()
		.ok()
		.zip(payout.sent_last_valid_height)
		.and_then(|(signature, height)| {
			Some(ReleaseTrace {
				signature,
				last_valid_block_height: u64::try_from(height).ok()?,
			})
		});
	let (Some(trace), Gateway::Solana(solana)) = (trace, &rewards.gateway) else {
		return Some(failed(ReleaseCode::ReleaseUnconfirmed, false));
	};
	match solana.find_release(trace).await {
		Ok(EarlierRelease::Paid) => Some(ReleaseOutcome::Released {
			signature: signature.to_owned(),
		}),
		Ok(EarlierRelease::Pending) => Some(failed(ReleaseCode::ReleaseUnconfirmed, true)),
		Ok(EarlierRelease::Dead) => None,
		Err(failure) => Some(failed(failure.release_code(), true)),
	}
}

/// Stores what this try is about to send, or that nothing was sent after all.
/// It must not send anything when this fails or the payout is no longer in
/// this try.
async fn store_trace(
	connection: &impl Connection,
	claimed: &RewardPayoutRow,
	trace: Option<ReleaseTrace>,
) -> Result<(), RewardsError> {
	let height = trace
		.map(|trace| i64::try_from(trace.last_valid_block_height))
		.transpose()
		.map_err(|_| RewardsError::Store)?;
	let stored = RewardPayoutRow::update()
		.filter(|row| {
			row.id.eq(claimed.id)
				& row.status.eq(claimed.status.clone())
				& row.release_tries.eq(claimed.release_tries)
		})
		.set(
			|row| row.sent_signature,
			trace.map(|trace| trace.signature.to_string()),
		)
		.set(|row| row.sent_last_valid_height, height)
		.run(connection)
		.await?;
	if stored == 1 {
		Ok(())
	} else {
		Err(RewardsError::Conflict("payoutClosed"))
	}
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
	if input.finalized.is_none() && input.confirmed.is_some() {
		// The node that answered first may lag behind. An escrow counts as
		// closed for good only when neither state has it.
		return failed(ReleaseCode::EscrowClosed, true);
	}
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

/// Whether the creator can have closed the escrow by the time that a node says
/// it is gone.
///
/// A node that lags behind may not know the escrow yet. The program closes one
/// once it has paid every index, which can't be while this payout is unpaid, or
/// from its refund date on. The creator may have ended it early without the
/// server, so the earliest such date counts from the funding.
async fn closed_for_good(rewards: &Rewards, pool: &RewardPoolRow, escrow: Address) -> bool {
	let (Some(funded_at), Ok(mint)) = (pool.funded_at, Address::from_str(&pool.mint)) else {
		return false;
	};
	let Some(vault) = associated_token_address(escrow, mint) else {
		return false;
	};
	let Ok(snapshot) = rewards.gateway.escrow_snapshot(escrow, vault).await else {
		return false;
	};
	let earliest_refund = funded_at.min(pool.expires_at) + Duration::days(pool.refund_delay_days);
	snapshot.escrow.is_none() && snapshot.unix_time >= earliest_refund.timestamp()
}

async fn settle(
	tx: &Tx,
	owed: &Owed,
	outcome: &ReleaseOutcome,
) -> Result<ReleaseReport, RewardsError> {
	// The pool first, as when an index is reserved.
	lock_pool(tx, owed.pool.chain_pool_id).await?;
	let mut pool = RewardPoolRow::get(tx, owed.pool.id).await?;
	let mut payout = locked_payout(tx, owed.payout.id.uuid()).await?;
	if in_try(&payout, &owed.payout) {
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
		tries: owed.payout.release_tries,
	})
}

/// Writes how a try went to its payout: the new status, and after a failure
/// why, and when to try again.
fn record(payout: &mut RewardPayoutRow, outcome: &ReleaseOutcome, now: Timestamp) {
	if matches!(
		parse_payout(&payout.status),
		Some(RewardPayoutStatus::HeldForReview | RewardPayoutStatus::Expired)
	) && matches!(outcome, ReleaseOutcome::Failed { .. })
	{
		// It only looked for an earlier release, and knows no more. The payout
		// stays as it is, and the end of the claim is when it looks again.
		return;
	}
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
	payout.release_due_at = if gave_up(payout) {
		None
	} else {
		failure.map(|(_, wait)| now + wait)
	};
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

async fn hold(tx: &Tx, mut owed: Owed, hold: Hold) -> Result<Claimed, RewardsError> {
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
	let now = Utc::now();
	owed.payout.status = name(&status);
	owed.payout.release_due_at = match hold {
		// Accepting it makes it due at once. A reviewer whose account was only
		// disabled may also be back.
		Hold::Review => Some(now + LEASE),
		// Due as soon as the wallet is there.
		Hold::Wallet => None,
	};
	owed.payout.updated_at = now;
	owed.payout.save(tx).await?;
	Ok(answered(&owed.payout, &owed.pool, failed(code, false)))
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
#[cfg(test)]
mod trace_tests;
