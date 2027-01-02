//! Action, funding, and payout writes.
//!
//! Payout indexes are assigned under the reward pool row lock, in the same
//! transaction that accepts the attempt. The same attempt returns the row it
//! already has.

use chrono::{DateTime, Duration, Utc};
use leptoskit_db::Connection;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Table;
use leptoskit_db::Tx;
use leptoskit_db::Value;
use serde::{Deserialize, Serialize};
use solana_kit_client::methods::Commitment;
use solana_kit_core::crypto::verify;
use solana_kit_core::{Address, Instruction, Signature};
use uuid::Uuid;
use verily_shared::{
	ActionAuthoringProblem, ActionDefinitionStatus, ActionOpportunity, ActionRecurrence,
	ActionRequirementDraft, ActionRequirementView, CreateActionDefinitionRequest,
	PayoutWalletLinkChallengeView, PayoutWalletView, RewardClosePlan, RewardCluster, RewardEndPlan,
	RewardFundingPlan, RewardPayoutStatus, RewardPayoutView, RewardPoolStatus, RewardPoolView,
	RewardProblem, RewardSummary, RewardTermsDraft, Timestamp,
};

use crate::chain::{self, OpenEscrowTerms, RecentBlockhash};
use crate::config::Rewards;
use crate::decide::{
	self, EscrowInput, EscrowState, EscrowUnknown, ExpectedEscrow, OpenEscrow, StoredExpiry,
	confirmed_release_signature, inspect_funding, publish_block, review_blocks_release,
};
use crate::gateway::EscrowSnapshot;
use crate::schema::{
	ActionRow, NewActionRow, NewPayoutWalletRow, NewRewardPayoutRow, NewRewardPoolRow,
	NewWalletLinkChallengeRow, PayoutWalletRow, RewardPayoutRow, RewardPoolRow,
	WalletLinkChallengeRow,
};

mod release;
mod watch;

pub use release::{
	PayoutGate, ReleaseReport, postpone_payout, release_due_payout, release_payout,
	waits_for_review,
};
pub use watch::watch_escrows;

/// How long a wallet has to open the escrow after the transaction is built, by
/// the chain's clock.
///
/// The same wallet can ask again at once, so this keeps only another wallet
/// waiting.
const OPEN_WINDOW_SECONDS: i64 = 300;

/// A payout index that will not be replaced on retry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservedPayout {
	/// What the caller sees.
	pub view: RewardPayoutView,
	/// Index stored for this attempt.
	pub payout_index: u16,
	/// On-chain pool id.
	pub chain_pool_id: Uuid,
}

/// Why a rewards operation stopped.
#[derive(Debug)]
pub enum RewardsError {
	/// The caller is not signed in.
	Unauthorized,
	/// The row is not theirs, or it is not there.
	NotFound,
	/// The draft was refused.
	Authoring(ActionAuthoringProblem),
	/// The reward was refused.
	Reward(RewardProblem),
	/// A stale revision or a taken key.
	Conflict(&'static str),
	/// Another transaction was in the way. Running the whole operation again
	/// can succeed.
	Contended,
	/// Rewards are not configured, or the chain is not ready.
	Unavailable,
	/// The database rejected the write. The details stay off the wire.
	Store,
}

impl From<DbError> for RewardsError {
	fn from(error: DbError) -> Self {
		// A lock or a serializable transaction another operation holds is not a
		// failure: the caller runs the whole operation again.
		if error.is_contended() {
			return Self::Contended;
		}
		match error {
			DbError::NotFound { .. } => Self::NotFound,
			DbError::Conflict { .. } => Self::Conflict("conflict"),
			_ => Self::Store,
		}
	}
}

/// Where a creator's escrow stands. Each stage allows at most one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscrowStage {
	/// The server has not seen it funded.
	NotFunded,
	/// It runs until its own end. The creator can end it early.
	Running,
	/// The server ended the reward, and the escrow still runs because the
	/// creator has not signed `EndEarly`. They can ask for it again.
	EndUnsigned,
	/// It has ended, and waits for the refund date.
	Ended,
	/// The creator can take back what is left.
	Returnable,
	/// The creator took it back, and the server has not recorded it yet.
	ClosedOnChain,
	/// The creator took it back.
	Closed,
}

/// A pool's escrow as its creator sees it, read from chain state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatorEscrow {
	/// Where it stands.
	pub stage: EscrowStage,
	/// The wallet that funded it, and the only one that can end or close it.
	pub creator_wallet: Option<String>,
	/// Atoms in the vault.
	pub in_escrow: i64,
	/// Atoms of [`Self::in_escrow`] reserved for people and not paid yet.
	pub owed: i64,
	/// Atoms of [`Self::in_escrow`] that come back if nobody else earns one.
	pub returning: i64,
	/// Reward token symbol.
	pub token_symbol: String,
	/// Decimal places of the reward token.
	pub decimals: i64,
	/// The escrow's refund date, while there is one to wait for.
	pub returnable_from: Option<Timestamp>,
	/// Set when this escrow can't fund the reward, and only then: nobody earns
	/// anything from it, and its creator can still take the money back.
	pub mismatch: Option<MismatchedEscrow>,
}

/// What the stored reward can't say about an escrow that doesn't match it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MismatchedEscrow {
	/// It holds another token than the reward's. Nothing here knows that token,
	/// so its amounts have no symbol and no decimal places.
	pub other_token: bool,
	/// Days from its end to its refund date, rounded up.
	pub refund_delay_days: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredRequirement {
	id: Uuid,
	draft: ActionRequirementDraft,
}

/// Creates a draft. Reward terms do not choose the mint, cluster, or arbiter.
pub async fn create_action(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	display_name: &str,
	request: &CreateActionDefinitionRequest,
) -> Result<ActionOpportunity, RewardsError> {
	create_action_with_id(
		connection,
		rewards,
		leptoskit_db::Id::new(),
		creator_id,
		display_name,
		request,
	)
	.await
}

/// Creates a draft like [`create_action`], under an id the caller chose.
///
/// An id that is taken is a [`RewardsError::Conflict`], and on Postgres that
/// also ends the caller's transaction.
pub async fn create_action_with_id(
	connection: &impl Connection,
	rewards: &Rewards,
	id: leptoskit_db::Id<ActionRow>,
	creator_id: Uuid,
	display_name: &str,
	request: &CreateActionDefinitionRequest,
) -> Result<ActionOpportunity, RewardsError> {
	validate_request(request)?;
	if request.reward.is_some() && rewards.gateway.is_disabled() {
		return Err(RewardsError::Reward(RewardProblem::RewardsUnavailable));
	}
	if ActionRow::query()
		.filter(|row| row.creator_id.eq(creator_id) & row.action_key.eq(request.action_key.clone()))
		.first(connection)
		.await?
		.is_some()
	{
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::ActionKeyTaken,
		));
	}
	let action = insert_action(
		connection,
		id,
		creator_id,
		display_name,
		request,
		ActionDefinitionStatus::Draft,
	)
	.await?;
	if let Some(terms) = &request.reward {
		insert_pool(connection, rewards, &action, terms, action.created_at).await?;
	}
	opportunity(connection, rewards, &action, creator_id).await
}

/// Creates the private action behind one App's verification request.
///
/// It pays nothing and is never published. The server writes its text and its
/// rules, so the ones a creator's draft must follow do not apply.
pub async fn create_private_action(
	connection: &impl Connection,
	creator_id: Uuid,
	display_name: &str,
	request: &CreateActionDefinitionRequest,
) -> Result<ActionRow, RewardsError> {
	if request.reward.is_some() {
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::InvalidRequest,
		));
	}
	insert_action(
		connection,
		leptoskit_db::Id::new(),
		creator_id,
		display_name,
		request,
		ActionDefinitionStatus::Private,
	)
	.await
}

async fn insert_action(
	connection: &impl Connection,
	id: leptoskit_db::Id<ActionRow>,
	creator_id: Uuid,
	display_name: &str,
	request: &CreateActionDefinitionRequest,
	status: ActionDefinitionStatus,
) -> Result<ActionRow, RewardsError> {
	let now = Utc::now();
	let mut action = NewActionRow {
		creator_id,
		action_key: request.action_key.clone(),
		revision: 1,
		status: name(&status),
		title: request.title.clone(),
		description: request.description.clone(),
		recurrence: name(&request.recurrence),
		time_zone: request.time_zone.clone(),
		max_verified_completions: request.max_verified_completions,
		verified_completions: 0,
		opens_at: request.opens_at,
		closes_at: request.closes_at,
		published_at: None,
		creator_display_name: display_name.chars().take(80).collect(),
		requirements_json: store_requirements(&request.requirements, &[])?,
		created_at: now,
		updated_at: now,
	}
	.into_row();
	action.id = id;
	// `NewActionRow::insert` does the same, but always picks the id itself.
	leptoskit_db::insert_many(connection, vec![action])
		.await?
		.pop()
		.ok_or(RewardsError::Store)
}

/// Replaces a draft. Reward terms lock once funding has been prepared.
pub async fn save_action(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
	expected_revision: i64,
	request: &CreateActionDefinitionRequest,
) -> Result<ActionOpportunity, RewardsError> {
	validate_request(request)?;
	let mut action = owned_action(connection, creator_id, action_id).await?;
	if action.revision != expected_revision {
		return Err(RewardsError::Conflict("revisionConflict"));
	}
	if action.status != name(&ActionDefinitionStatus::Draft) {
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardTermsLocked,
		));
	}
	let existing = pool_for_action(connection, action.id).await?;
	if existing
		.as_ref()
		.is_some_and(|pool| pool.status != name(&RewardPoolStatus::Draft))
	{
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardTermsLocked,
		));
	}
	let previous = load_requirements(&action)?;
	action.action_key = request.action_key.clone();
	action.title = request.title.clone();
	action.description = request.description.clone();
	action.recurrence = name(&request.recurrence);
	action.time_zone = request.time_zone.clone();
	action.max_verified_completions = request.max_verified_completions;
	action.opens_at = request.opens_at;
	action.closes_at = request.closes_at;
	action.requirements_json = store_requirements(&request.requirements, &previous)?;
	action.revision += 1;
	action.updated_at = Utc::now();
	action.save(connection).await?;
	match (&request.reward, existing) {
		(Some(terms), Some(mut pool)) if pool.status == name(&RewardPoolStatus::Draft) => {
			apply_terms(&mut pool, rewards, terms)?;
			pool.updated_at = Utc::now();
			pool.save(connection).await?;
		}
		(Some(terms), None) => {
			if rewards.gateway.is_disabled() {
				return Err(RewardsError::Reward(RewardProblem::RewardsUnavailable));
			}
			insert_pool(connection, rewards, &action, terms, Utc::now()).await?;
		}
		(None, Some(pool)) => {
			pool.destroy(connection).await?;
		}
		_ => {}
	}
	opportunity(connection, rewards, &action, creator_id).await
}

/// Refuses to let an action go live while its reward waits for its escrow.
///
/// Every path that makes an action active asks here first: a publish and a
/// resume. An action without a pool has no reward to fund.
pub async fn ensure_can_go_live(
	connection: &impl Read,
	action_id: leptoskit_db::Id<ActionRow>,
) -> Result<(), RewardsError> {
	let pool = pool_for_action(connection, action_id).await?;
	// A pool whose status cannot be read is unfunded, not missing.
	let status = pool.map(|pool| parse_status(&pool.status).unwrap_or(RewardPoolStatus::Draft));
	match publish_block(status) {
		Some(problem) => Err(RewardsError::Authoring(problem)),
		None => Ok(()),
	}
}

/// Publishes a draft, or resumes a paused action as a new revision that keeps
/// its first publish time. A reward pool must already be funded from chain
/// state. Publishing a live action again changes nothing.
///
/// A draft that has closed never goes live, because a published action can't get
/// a later date. A paused one resumes as it was published.
pub async fn publish_action(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
	expected_revision: i64,
) -> Result<ActionOpportunity, RewardsError> {
	let mut action = owned_action(connection, creator_id, action_id).await?;
	let status = parse_action(&action.status);
	match status {
		Some(ActionDefinitionStatus::Draft | ActionDefinitionStatus::Paused) => {}
		// A retried request still carries the revision it read before the
		// publish that succeeded. An older one saw other contents.
		Some(ActionDefinitionStatus::Active)
			if [expected_revision, expected_revision.saturating_add(1)]
				.contains(&action.revision) =>
		{
			return opportunity(connection, rewards, &action, creator_id).await;
		}
		Some(ActionDefinitionStatus::Active) => {
			return Err(RewardsError::Conflict("revisionConflict"));
		}
		Some(ActionDefinitionStatus::Completed) => {
			return Err(RewardsError::Conflict("revisionCompleted"));
		}
		Some(ActionDefinitionStatus::Private) => return Err(RewardsError::NotFound),
		None => return Err(RewardsError::Store),
	}
	if action.revision != expected_revision {
		return Err(RewardsError::Conflict("revisionConflict"));
	}
	ensure_can_go_live(connection, action.id).await?;
	let now = Utc::now();
	if status == Some(ActionDefinitionStatus::Draft) {
		match pool_for_action(connection, action.id).await? {
			Some(pool)
				if parse_status(&pool.status) == Some(RewardPoolStatus::Funded)
					&& now < pool.expires_at =>
			{
				ensure_not_closed(action.closes_at, now)?;
				ensure_earnable(&action, &pool)?;
			}
			// A reward that is over promises nothing, so until its draft closes it
			// can go live without it.
			Some(_) if has_closed(action.closes_at, now) => {
				return Err(RewardsError::Reward(RewardProblem::PoolEnded));
			}
			None if has_closed(action.closes_at, now) => {
				return Err(RewardsError::Authoring(ActionAuthoringProblem::DraftClosed));
			}
			_ => {}
		}
	}
	action.status = name(&ActionDefinitionStatus::Active);
	action.published_at.get_or_insert(now);
	action.revision += 1;
	action.updated_at = now;
	action.save(connection).await?;
	opportunity(connection, rewards, &action, creator_id).await
}

/// Derives the escrow and returns the unsigned `OpenEscrow` transaction the
/// creator's wallet signs.
///
/// The returned value is a base64 v0 wire transaction with the creator as the
/// only signer and fee payer, carrying the exact terms stored on the pool. It
/// is not a funding result: the pool stays `awaitingFunding` until
/// [`confirm_funding`] reads the escrow from chain state. A missing gateway or
/// endpoint fails closed and leaves the row untouched, so a retry is safe.
///
/// A pool is given one escrow. Asking again while the recorded one is on chain
/// is refused as `escrowExists`, and with another wallet, whose escrow would
/// have another address, as `fundingPending` until the first can no longer
/// open. See [`funding_lapsed`]. A server on another network than the one the
/// pool was prepared for can't tell, so it is `rewardsUnavailable` there.
pub async fn prepare_funding(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
	creator_wallet: &str,
) -> Result<RewardFundingPlan, RewardsError> {
	let action = owned_action(connection, creator_id, action_id).await?;
	let pool = pool_for_action(connection, action.id)
		.await?
		.ok_or(RewardsError::Authoring(
			ActionAuthoringProblem::RewardNeedsDraft,
		))?;
	if !matches!(
		parse_status(&pool.status),
		Some(RewardPoolStatus::Draft | RewardPoolStatus::AwaitingFunding)
	) {
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardTermsLocked,
		));
	}
	if !rewards.chain_ready() {
		return Err(RewardsError::Unavailable);
	}
	let creator = parse_address(creator_wallet)?;
	let (escrow, _bump) = derived_escrow(rewards, &creator, pool.chain_pool_id)?;
	let clock = match pool.escrow_address {
		Some(_) => ensure_one_escrow(rewards, &pool, escrow).await?,
		None => escrow_snapshot(rewards, escrow).await?.unix_time,
	};
	let open_before = clock.saturating_add(OPEN_WINDOW_SECONDS);
	// Payouts can end when the action closes, and then this is what's wrong.
	ensure_not_closed(action.closes_at, Utc::now())?;
	let terms = fundable_terms(rewards, &pool, creator, open_before)?;
	ensure_earnable(&action, &pool)?;
	let mint = rewards.mint_address();
	let (Some(vault), Some(creator_token)) = (
		chain::associated_token_address(escrow, mint),
		chain::associated_token_address(creator, mint),
	) else {
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	};
	let instruction = chain::build_open_escrow_instruction(
		rewards.program_id(),
		creator,
		escrow,
		vault,
		creator_token,
		mint,
		terms,
	);
	let recent = recent_blockhash(rewards).await?;
	let unsigned_transaction = chain::build_creator_transaction(creator, recent, &[instruction])
		.map_err(|_| RewardsError::Unavailable)?;
	let mut asked = pool.clone();
	asked.status = name(&RewardPoolStatus::AwaitingFunding);
	asked.creator_wallet = Some(creator.to_string());
	asked.escrow_address = Some(escrow.to_string());
	// An earlier transaction for the same escrow may have a later deadline.
	asked.funding_open_before = pool.funding_open_before.max(Some(open_before));
	asked.funding_signature = None;
	asked.funded_at = None;
	asked.updated_at = Utc::now();
	replace_pool(connection, &pool, &mut asked).await?;
	Ok(RewardFundingPlan {
		pool_id: pool.chain_pool_id,
		cluster: rewards.cluster,
		escrow_address: escrow.to_string(),
		creator_wallet: creator.to_string(),
		arbiter_address: terms.arbiter.to_string(),
		mint: pool.mint.clone(),
		token_symbol: pool.token_symbol.clone(),
		decimals: pool.decimals,
		total_atoms: pool.amount_per_payout.saturating_mul(pool.max_payouts),
		expires_at: pool.expires_at,
		refund_after: pool.refund_after,
		unsigned_transaction,
	})
}

/// Refuses a transaction that opens `wanted` while the escrow recorded on
/// `pool` is on chain, or could still appear there and is another one.
///
/// The same escrow can be asked for again: the program opens an address once.
///
/// Returns the chain's clock from the same read.
async fn ensure_one_escrow(
	rewards: &Rewards,
	pool: &RewardPoolRow,
	wanted: Address,
) -> Result<i64, RewardsError> {
	let recorded = recorded_escrow(rewards, pool)?;
	let snapshot = escrow_snapshot(rewards, recorded).await?;
	if decide::opened(snapshot.escrow.as_ref()).is_some()
		|| seen_at_confirmed(rewards, recorded).await?
	{
		return Err(RewardsError::Reward(RewardProblem::EscrowExists));
	}
	if recorded != wanted && !funding_lapsed(pool, &snapshot) {
		return Err(RewardsError::Reward(RewardProblem::FundingPending));
	}
	Ok(snapshot.unix_time)
}

/// The address of the escrow recorded on `pool`, to look for on chain.
///
/// An escrow has the same address on every network, so it can be missing only
/// because this server is on another one than the pool was prepared for. What
/// such a server sees says nothing about the pool.
fn recorded_escrow(rewards: &Rewards, pool: &RewardPoolRow) -> Result<Address, RewardsError> {
	if !same_network(rewards, pool) {
		return Err(RewardsError::Unavailable);
	}
	expected_address(pool)
}

/// Whether the pool's escrow is on the network this server reads, in the token
/// it pays now.
///
/// An escrow has the same address on every network. After a move to another
/// one, an empty account there says nothing about this pool.
fn same_network(rewards: &Rewards, pool: &RewardPoolRow) -> bool {
	pool.mint == rewards.mint && parse_cluster(&pool.cluster) == Some(rewards.cluster)
}

/// The escrow at `escrow`, its vault and the clock, in one finalized slot.
async fn escrow_snapshot(
	rewards: &Rewards,
	escrow: Address,
) -> Result<EscrowSnapshot, RewardsError> {
	let vault = chain::associated_token_address(escrow, rewards.mint_address())
		.ok_or(RewardsError::Reward(RewardProblem::EscrowMismatch))?;
	rewards
		.gateway
		.escrow_snapshot(escrow, vault)
		.await
		.map_err(|_| RewardsError::Unavailable)
}

async fn seen_at_confirmed(rewards: &Rewards, escrow: Address) -> Result<bool, RewardsError> {
	let account = rewards
		.gateway
		.account(&escrow, Commitment::Confirmed)
		.await
		.map_err(|_| RewardsError::Unavailable)?;
	Ok(decide::opened(account.as_ref()).is_some())
}

/// Whether nothing the recorded escrow's wallet was given to sign can open it
/// any more, as `snapshot` shows, which looked for that escrow.
///
/// The program refuses every one of those transactions from the pool's stored
/// deadline on, and the chain's clock never goes back. So a finalized slot at or
/// past the deadline, with no escrow in it, is followed by none that has one,
/// whatever blockhash the wallet puts in and however late it is approved. Without
/// a stored deadline the reward's own end takes its place, from which the program
/// opens nothing either.
///
/// Only a transaction that the creator built, with another deadline, could
/// still open it.
fn funding_lapsed(pool: &RewardPoolRow, snapshot: &EscrowSnapshot) -> bool {
	let deadline = pool
		.funding_open_before
		.unwrap_or_else(|| pool.expires_at.timestamp());
	decide::opened(snapshot.escrow.as_ref()).is_none() && snapshot.unix_time >= deadline
}

/// Whether the escrow in `snapshot`, read at `escrow`, is the one `pool` asked
/// for, with its whole budget. Only such an escrow funds the pool, and only
/// another one is given back by [`mismatched_escrow`].
fn can_fund(
	rewards: &Rewards,
	pool: &RewardPoolRow,
	escrow: Address,
	snapshot: &EscrowSnapshot,
) -> bool {
	expected_from_pool(rewards, pool).is_ok_and(|expected| {
		inspect_funding(
			&expected,
			escrow,
			snapshot.escrow.as_ref(),
			snapshot.vault.as_ref(),
		)
		.is_ok()
	})
}

/// Funds the pool only when the finalized escrow matches the row.
///
/// It can be asked as often as the caller likes, and a pool that an earlier
/// check settled is returned as it is. Until the escrow is there it says what is
/// known, and changes nothing: `escrowNotFinal` once it is on chain but could
/// still be dropped, and `escrowNotFound` while it could still appear. An
/// unusable answer, and a server on another network than the pool's, is
/// `rewardsUnavailable`.
///
/// When the escrow no longer can appear, the pool is a draft again. It keeps its
/// id and its terms, which its creator can now change, and forgets the wallet,
/// the escrow's address and the deadline: nothing signed for them opens
/// anything. No payout exists, because only a pool that was funded gives them
/// out. That is an answer and not a refusal, which would undo it.
///
/// `signature` is stored for audit after the match, and an empty one or a
/// `local-dev-` prefix is not stored. Nothing is decided from it.
pub async fn confirm_funding(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
	signature: &str,
) -> Result<RewardPoolView, RewardsError> {
	let action = owned_action(connection, creator_id, action_id).await?;
	let pool = pool_for_action(connection, action.id)
		.await?
		.ok_or(RewardsError::Reward(RewardProblem::PoolNotFound))?;
	match parse_status(&pool.status) {
		Some(RewardPoolStatus::AwaitingFunding) => {
			settle_funding(connection, rewards, &pool, signature).await
		}
		Some(RewardPoolStatus::Draft | RewardPoolStatus::Funded) => Ok(pool_view(&pool)),
		_ => Err(RewardsError::Reward(RewardProblem::PoolNotAwaitingFunding)),
	}
}

/// Funds a pool that waits for it, or makes it a draft again, as
/// [`confirm_funding`] describes. [`watch_escrows`] does the same for a creator
/// who never asks.
async fn settle_funding(
	connection: &impl Connection,
	rewards: &Rewards,
	pool: &RewardPoolRow,
	signature: &str,
) -> Result<RewardPoolView, RewardsError> {
	if !rewards.chain_ready() {
		return Err(RewardsError::Unavailable);
	}
	let escrow = recorded_escrow(rewards, pool)?;
	let snapshot = escrow_snapshot(rewards, escrow).await?;
	if decide::opened(snapshot.escrow.as_ref()).is_none() {
		if seen_at_confirmed(rewards, escrow).await? {
			return Err(RewardsError::Reward(RewardProblem::EscrowNotFinal));
		}
		if !funding_lapsed(pool, &snapshot) {
			return Err(RewardsError::Reward(RewardProblem::EscrowNotFound));
		}
		let mut draft = pool.clone();
		draft.status = name(&RewardPoolStatus::Draft);
		draft.creator_wallet = None;
		draft.escrow_address = None;
		draft.funding_open_before = None;
		draft.updated_at = Utc::now();
		replace_pool(connection, pool, &mut draft).await?;
		return Ok(pool_view(&draft));
	}
	if !can_fund(rewards, pool, escrow, &snapshot) {
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	}
	let now = Utc::now();
	let mut funded = pool.clone();
	funded.status = name(&RewardPoolStatus::Funded);
	funded.funded_at = Some(now);
	funded.funding_signature = confirmed_release_signature(signature, true).map(str::to_owned);
	funded.updated_at = now;
	replace_pool(connection, pool, &mut funded).await?;
	Ok(pool_view(&funded))
}

/// Whether verifying this attempt would win a payout too large to go out
/// without a person.
///
/// The caller asks before it reserves anything, so the proof can still wait for
/// a reviewer. [`reserve_payout`] checks everything again under the pool lock,
/// by the same `proof_received_at`: proof sent in time can win from a reward
/// that has ended since, and later proof wins nothing.
///
/// # Errors
///
/// Returns [`RewardsError::Store`] or [`RewardsError::Contended`] when the
/// database cannot be read.
pub async fn wins_reviewed_payout(
	connection: &impl Read,
	rewards: &Rewards,
	action_id: leptoskit_db::Id<ActionRow>,
	attempt_id: Uuid,
	account_id: Uuid,
	proof_received_at: Timestamp,
) -> Result<bool, RewardsError> {
	let Some((pool, own)) = reward_within_reach(
		connection,
		action_id,
		attempt_id,
		account_id,
		proof_received_at,
	)
	.await?
	else {
		return Ok(false);
	};
	Ok(own.is_none_or(|payout| payout.person_accepted_by.is_none())
		&& review_blocks_release(
			pool.amount_per_payout,
			Some(rewards.review_threshold_atoms),
			false,
		))
}

/// The pool that this attempt has a payout from, or would win one from when it
/// verifies now. Nothing is locked or reserved, as in [`wins_reviewed_payout`].
///
/// # Errors
///
/// Returns [`RewardsError::Store`] or [`RewardsError::Contended`] when the
/// database cannot be read.
pub async fn winnable_pool(
	connection: &impl Read,
	action_id: leptoskit_db::Id<ActionRow>,
	attempt_id: Uuid,
	account_id: Uuid,
	proof_received_at: Timestamp,
) -> Result<Option<RewardPoolRow>, RewardsError> {
	let reward = reward_within_reach(
		connection,
		action_id,
		attempt_id,
		account_id,
		proof_received_at,
	)
	.await?;
	Ok(reward.map(|(pool, _)| pool))
}

/// An attempt that may win a payout, and from when the last of its proof counts,
/// as for [`reserve_payout`].
#[derive(Clone, Copy, Debug)]
pub struct Contender {
	pub action_id: leptoskit_db::Id<ActionRow>,
	pub attempt_id: Uuid,
	pub account_id: Uuid,
	pub proof_received_at: Timestamp,
}

/// [`winnable_pool`] for each of these attempts as if it were the only one, in
/// the same order. It takes two reads, however many attempts there are.
///
/// # Errors
///
/// Returns [`RewardsError::Store`] or [`RewardsError::Contended`] when the
/// database cannot be read.
pub async fn winnable_pools(
	connection: &impl Read,
	contenders: &[Contender],
) -> Result<Vec<Option<RewardPoolRow>>, RewardsError> {
	let rewards = rewards_within_reach(connection, contenders).await?;
	Ok(rewards
		.into_iter()
		.map(|reward| reward.map(|(pool, _)| pool))
		.collect())
}

type RewardWithinReach = Option<(RewardPoolRow, Option<RewardPayoutRow>)>;

/// A pool that still pays for proof that counts from then, with the payout this
/// attempt already has. Nothing when it has none and couldn't win one.
async fn reward_within_reach(
	connection: &impl Read,
	action_id: leptoskit_db::Id<ActionRow>,
	attempt_id: Uuid,
	account_id: Uuid,
	proof_received_at: Timestamp,
) -> Result<RewardWithinReach, RewardsError> {
	let contender = Contender {
		action_id,
		attempt_id,
		account_id,
		proof_received_at,
	};
	let mut rewards = rewards_within_reach(connection, &[contender]).await?;
	Ok(rewards.pop().flatten())
}

async fn rewards_within_reach(
	connection: &impl Read,
	contenders: &[Contender],
) -> Result<Vec<RewardWithinReach>, RewardsError> {
	if contenders.is_empty() {
		return Ok(Vec::new());
	}
	let actions = contenders.iter().map(|contender| contender.action_id);
	let pools = RewardPoolRow::query()
		.filter(|row| row.action_id.in_list(actions))
		.all(connection)
		.await?;
	let now = Utc::now();
	let payable = contenders
		.iter()
		.map(|contender| {
			pools.iter().find(|pool| {
				pool.action_id == contender.action_id
					&& is_payable(pool, contender.proof_received_at, now)
			})
		})
		.collect::<Vec<_>>();
	let ids = payable.iter().flatten().map(|pool| pool.id);
	let payouts = if ids.clone().next().is_none() {
		Vec::new()
	} else {
		let accounts = contenders.iter().map(|contender| contender.account_id);
		RewardPayoutRow::query()
			.filter(|row| row.pool_id.in_list(ids) & row.account_id.in_list(accounts))
			.all(connection)
			.await?
	};
	let within_reach = contenders.iter().zip(payable).map(|(contender, pool)| {
		let pool = pool?;
		let won = || {
			payouts
				.iter()
				.filter(|row| row.pool_id == pool.id && row.account_id == contender.account_id)
		};
		if let Some(own) = won().find(|row| row.attempt_id == contender.attempt_id) {
			return Some((pool.clone(), Some(own.clone())));
		}
		let wins = i64::try_from(won().count()).unwrap_or(i64::MAX);
		let wins = wins < pool.max_wins_per_account && pool.payouts_reserved < pool.max_payouts;
		wins.then(|| (pool.clone(), None))
	});
	Ok(within_reach.collect())
}

// RPC mutations already own a transaction. Jobs and direct callers can also
// pass a pool, in which case the locks and all writes must share a transaction.
macro_rules! atomic {
	($connection:expr, $work:ident($($arg:expr),*)) => {{
		let Some(tx) = $connection.begin_unless_in_transaction().await? else {
			return $work($connection, $($arg),*).await;
		};
		let result = $work(&tx, $($arg),*).await;
		if result.is_ok() {
			tx.commit().await?;
		} else {
			tx.rollback().await?;
		}
		result
	}};
}

/// Stores `next` in place of `read`, the row the chain was compared with. If
/// the pool changed since, nothing is stored and the whole operation has to run
/// again.
async fn replace_pool(
	connection: &impl Connection,
	read: &RewardPoolRow,
	next: &mut RewardPoolRow,
) -> Result<(), RewardsError> {
	atomic!(connection, replace_locked(read, next))
}

async fn replace_locked(
	connection: &impl Connection,
	read: &RewardPoolRow,
	next: &mut RewardPoolRow,
) -> Result<(), RewardsError> {
	lock_pool(connection, read.chain_pool_id).await?;
	if RewardPoolRow::get(connection, read.id).await? != *read {
		return Err(RewardsError::Contended);
	}
	next.save(connection).await?;
	Ok(())
}

/// Ends the reward now and returns the unsigned `EndEarly` transaction the
/// creator's wallet signs.
///
/// Proof the server already has can still earn a payout until the refund
/// window opens; proof that arrives later cannot. The stored expiry only ever
/// moves earlier, and the refund window keeps the full refund delay after it,
/// matching what the program does on chain. A missing gateway or endpoint fails
/// closed and leaves the row untouched, so a retry rebuilds the plan.
///
/// If the creator has ended the escrow on chain already, the reward ends when
/// the escrow did. [`watch_escrows`] looks only at funded pools, so it would never
/// correct a later end. An answer that isn't certain doesn't keep the reward
/// running: it ends now. An escrow that is gone is `escrowClosed`, and nothing is
/// stored, because [`confirm_close`] records that and settles the payouts too.
///
/// The pool ends here, before the creator signs, so a creator who never signs
/// leaves the escrow running to its original end, and the money comes back only
/// after that. Asking again returns the transaction again for as long as it
/// would still end the escrow, and leaves the stored window where the first
/// call put it. The program keeps the earlier end whatever it is sent, so
/// signing twice extends nothing.
///
/// A pool that was never funded is `poolEnded`, also while its escrow doesn't
/// match: [`end_mismatched`] ends that one.
pub async fn end_early(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<RewardEndPlan, RewardsError> {
	let pool = owned_pool(connection, creator_id, action_id).await?;
	let (again, own_end) = match parse_status(&pool.status) {
		Some(RewardPoolStatus::Funded) => match try_escrow(rewards, &pool).await? {
			Ok(EscrowState::Open(open)) => {
				(false, DateTime::from_timestamp(open.escrow.expires_at, 0))
			}
			Ok(EscrowState::Closed) => {
				return Err(RewardsError::Reward(RewardProblem::EscrowClosed));
			}
			Err(_) => (false, None),
		},
		// An escrow that can still end was never ended before, so its end isn't
		// earlier than the stored one.
		Some(RewardPoolStatus::Ended)
			if matches!(
				read_escrow(rewards, &pool).await?,
				EscrowState::Open(open) if open.can_end_early()
			) =>
		{
			(true, None)
		}
		_ => return Err(RewardsError::Reward(RewardProblem::PoolEnded)),
	};
	let (creator, escrow) = creator_escrow(rewards, &pool)?;
	let instruction = chain::build_end_early_instruction(rewards.program_id(), creator, escrow);
	let unsigned_transaction = creator_transaction(rewards, creator, &[instruction]).await?;
	let now = Utc::now();
	let end = own_end.unwrap_or(now).min(now);
	let pool = end_pool(connection, &pool, end, refund_delay(&pool)).await?;
	Ok(RewardEndPlan {
		pool_id: pool.chain_pool_id,
		expires_at: pool.expires_at,
		// The escrow counts its refund delay from when it really ends.
		refund_after: if again {
			now + refund_delay(&pool)
		} else {
			pool.refund_after
		},
		unsigned_transaction,
	})
}

/// Returns the unsigned `EndEarly` transaction for an escrow that can't fund
/// the reward its creator opened it for.
///
/// It is not a part of [`end_early`], because that ends a funded reward at once,
/// whatever the wallet says afterwards. A creator who was shown an escrow that
/// doesn't match agreed to something else, and by the time their wallet opens,
/// somebody can have funded the reward with it. That pool is `poolEnded` here,
/// like every other one without such an escrow.
///
/// The plan has the escrow's own dates. Nothing is stored, because the row never
/// described it.
pub async fn end_mismatched(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<RewardEndPlan, RewardsError> {
	let pool = &owned_pool(connection, creator_id, action_id).await?;
	let open = mismatched_escrow(rewards, pool)
		.await?
		.filter(OpenEscrow::can_end_early)
		.ok_or(RewardsError::Reward(RewardProblem::PoolEnded))?;
	let (creator, escrow) = creator_escrow(rewards, pool)?;
	let instruction = chain::build_end_early_instruction(rewards.program_id(), creator, escrow);
	let unsigned_transaction = creator_transaction(rewards, creator, &[instruction]).await?;
	let ends = DateTime::from_timestamp(open.unix_time, 0).ok_or(RewardsError::Unavailable)?;
	Ok(RewardEndPlan {
		pool_id: pool.chain_pool_id,
		expires_at: ends,
		refund_after: ends + Duration::seconds(i64::from(open.escrow.refund_delay)),
		unsigned_transaction,
	})
}

/// The escrow at `pool`'s recorded address, when it can't fund the pool and is
/// still its creator's to end and close.
///
/// [`confirm_funding`] refuses it, so nobody ever earns anything from it, and
/// without this its money would stay there. It has nothing to do with the row's
/// terms: only what the chain says about it counts. Once it is gone,
/// [`confirm_funding`] makes the pool a draft again, as after a funding that
/// lapsed.
///
/// `None` is every other pool and account, an escrow that matches and only
/// isn't recorded yet among them. So is a pool of another network, which this
/// server says nothing about. A failed read is `rewardsUnavailable`, and a vault
/// that can't pay `escrowMismatch`.
async fn mismatched_escrow(
	rewards: &Rewards,
	pool: &RewardPoolRow,
) -> Result<Option<OpenEscrow>, RewardsError> {
	if parse_status(&pool.status) != Some(RewardPoolStatus::AwaitingFunding)
		|| !same_network(rewards, pool)
		|| !rewards.chain_ready()
	{
		return Ok(None);
	}
	let Ok((creator, escrow)) = creator_escrow(rewards, pool) else {
		return Ok(None);
	};
	let mut snapshot = escrow_snapshot(rewards, escrow).await?;
	// It may hold another token, in a vault the pool doesn't lead to. Then only
	// the escrow itself says which one to read with it.
	let named = snapshot
		.escrow
		.as_ref()
		.and_then(|account| decide::decode_escrow(&account.data))
		.filter(|found| found.mint != rewards.mint_address());
	if let Some(named) = named {
		snapshot = rewards
			.gateway
			.escrow_snapshot(escrow, named.vault)
			.await
			.map_err(|_| RewardsError::Unavailable)?;
	}
	if can_fund(rewards, pool, escrow, &snapshot) {
		return Ok(None);
	}
	decide::inspect_creators_escrow(&rewards.program_id(), &creator, escrow, &snapshot)
		.map_err(|_| RewardsError::Reward(RewardProblem::EscrowMismatch))
}

async fn end_pool(
	connection: &impl Connection,
	pool: &RewardPoolRow,
	end: Timestamp,
	refund_delay: Duration,
) -> Result<RewardPoolRow, RewardsError> {
	atomic!(connection, end_locked(pool, end, refund_delay))
}

/// Moves the stored window to `end`, once and never later, with the refund date
/// `refund_delay` after it. The pool is read again under its lock, so a
/// reservation or another end that got there first is kept.
async fn end_locked(
	connection: &impl Connection,
	pool: &RewardPoolRow,
	end: Timestamp,
	refund_delay: Duration,
) -> Result<RewardPoolRow, RewardsError> {
	lock_pool(connection, pool.chain_pool_id).await?;
	let mut pool = RewardPoolRow::get(connection, pool.id).await?;
	match parse_status(&pool.status) {
		Some(RewardPoolStatus::Funded) => {
			pool.status = name(&RewardPoolStatus::Ended);
			pool.expires_at = pool.expires_at.min(end);
			pool.refund_after = pool.expires_at + refund_delay;
			pool.updated_at = Utc::now();
			pool.save(connection).await?;
			Ok(pool)
		}
		Some(RewardPoolStatus::Ended) => Ok(pool),
		_ => Err(RewardsError::Reward(RewardProblem::PoolEnded)),
	}
}

/// Returns the unsigned `CloseEscrow` transaction that gives the creator back
/// everything left in their escrow.
///
/// It is offered exactly when the program would allow it, by the escrow's own
/// dates and the cluster's own clock at `finalized`: the creator can end the
/// escrow on chain without the server, so the stored dates do not decide. A
/// payout still reserved when the refund date passes does not hold the money
/// back, because the program no longer pays it to anyone.
///
/// From that slot on the released bitmap is final, and it is gone once the
/// escrow is. So this is also where every payout is settled from it: a set
/// index was paid, whatever the server last heard, and the others never will
/// be. The pool itself stays as it is until [`confirm_close`]: a creator who
/// never signs can ask again.
///
/// A [`mismatched_escrow`] is given back by the same rule. It has no payouts to
/// settle, and the row keeps its terms and dates, which are not that escrow's.
pub async fn prepare_close(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<RewardClosePlan, RewardsError> {
	let pool = owned_pool(connection, creator_id, action_id).await?;
	let mismatched = mismatched_escrow(rewards, &pool).await?;
	let open = match mismatched {
		Some(open) => open,
		None => match read_escrow(rewards, &pool).await? {
			EscrowState::Open(open) => *open,
			EscrowState::Closed => return Err(RewardsError::Reward(RewardProblem::EscrowClosed)),
		},
	};
	if !open.can_close() {
		return Err(RewardsError::Reward(RewardProblem::EscrowStillOpen));
	}
	let (creator, escrow) = creator_escrow(rewards, &pool)?;
	let instructions = chain::build_close_escrow_instructions(
		rewards.program_id(),
		creator,
		escrow,
		open.escrow.vault,
		open.escrow.mint,
	)
	.ok_or(RewardsError::Unavailable)?;
	let unsigned_transaction = creator_transaction(rewards, creator, &instructions).await?;
	if mismatched.is_none() {
		settle_pool(connection, &pool, Settlement::Final(&open.escrow)).await?;
	}
	Ok(RewardClosePlan {
		pool_id: pool.chain_pool_id,
		amount: atoms(open.balance),
		unsigned_transaction,
	})
}

/// Marks the pool closed once the finalized chain no longer has its escrow.
///
/// Nothing the caller says counts: [`decide::inspect_escrow`] says what does.
/// An escrow that is still there, or whose close is not finalized, is refused
/// as `escrowNotClosed`, and an unusable answer as `rewardsUnavailable`; both
/// leave every row as it was. Confirming a closed pool again returns it, so a
/// retry after a lost answer is safe.
pub async fn confirm_close(
	connection: &impl Connection,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<RewardPoolView, RewardsError> {
	let pool = owned_pool(connection, creator_id, action_id).await?;
	if parse_status(&pool.status) == Some(RewardPoolStatus::Closed) {
		return Ok(pool_view(&pool));
	}
	match read_escrow(rewards, &pool).await? {
		EscrowState::Open(_) => Err(RewardsError::Reward(RewardProblem::EscrowNotClosed)),
		EscrowState::Closed => settle_pool(connection, &pool, Settlement::Closed)
			.await
			.map(|pool| pool_view(&pool)),
	}
}

/// What the chain said about a pool that can pay nobody any more.
#[derive(Clone, Copy)]
enum Settlement<'a> {
	/// The escrow is still there, and its bitmap is final.
	Final(&'a decide::DecodedEscrow),
	/// The escrow is gone, and its bitmap with it.
	Closed,
}

async fn settle_pool(
	connection: &impl Connection,
	pool: &RewardPoolRow,
	settlement: Settlement<'_>,
) -> Result<RewardPoolRow, RewardsError> {
	atomic!(connection, settle_locked(pool, settlement))
}

/// Gives every payout of the pool its last status, and records a close.
///
/// When a close is recorded, the final bitmap is gone. A payout that is not
/// settled by then belongs to a creator who closed without asking here first.
/// It expires, unless a release was signed for it: that one may have paid, so
/// the payout stays as it is until the payout job has looked for it.
async fn settle_locked(
	connection: &impl Connection,
	pool: &RewardPoolRow,
	settlement: Settlement<'_>,
) -> Result<RewardPoolRow, RewardsError> {
	lock_pool(connection, pool.chain_pool_id).await?;
	lock_payouts(connection, pool.id).await?;
	let mut pool = RewardPoolRow::get(connection, pool.id).await?;
	if parse_status(&pool.status) == Some(RewardPoolStatus::Closed) {
		return match settlement {
			Settlement::Final(_) => Err(RewardsError::Reward(RewardProblem::EscrowClosed)),
			Settlement::Closed => Ok(pool),
		};
	}
	let now = Utc::now();
	let payouts = RewardPayoutRow::query()
		.filter(|row| row.pool_id.eq(pool.id))
		.all(connection)
		.await?;
	for mut payout in payouts {
		let paid = match settlement {
			Settlement::Final(escrow) => is_released(escrow, &payout),
			Settlement::Closed => false,
		};
		let status = match parse_payout(&payout.status) {
			Some(RewardPayoutStatus::Released) => continue,
			_ if paid => RewardPayoutStatus::Released,
			Some(RewardPayoutStatus::Expired) => continue,
			_ if matches!(settlement, Settlement::Closed) && payout.sent_signature.is_some() => {
				release::look_soon(&mut payout, now);
				payout.save(connection).await?;
				continue;
			}
			_ => RewardPayoutStatus::Expired,
		};
		payout.status = name(&status);
		payout.release_due_at = None;
		if paid {
			payout.last_error_code = None;
		}
		payout.updated_at = now;
		payout.save(connection).await?;
		pool.payouts_released += i64::from(paid);
	}
	match settlement {
		// The creator can end the escrow without the server. Take its earlier
		// dates, so nothing more is reserved from an escrow that will not pay.
		Settlement::Final(escrow) => {
			if let Some(expires_at) = DateTime::from_timestamp(escrow.expires_at, 0)
				&& expires_at < pool.expires_at
			{
				pool.expires_at = expires_at;
				pool.refund_after = expires_at + refund_delay(&pool);
			}
		}
		Settlement::Closed => pool.status = name(&RewardPoolStatus::Closed),
	}
	pool.updated_at = now;
	pool.save(connection).await?;
	Ok(pool)
}

/// What the creator's escrow holds and what they can do about it now.
///
/// It reads the chain, because the escrow's dates and balance decide, and
/// changes nothing. A read that fails is `rewardsUnavailable` and never a
/// guess from the stored row. An action without a reward has nothing to read,
/// and is [`EscrowStage::NotFunded`] like one that still waits for its money.
/// Money that came in an escrow that can't fund the reward is the exception:
/// that escrow has its own stage, and says so in [`CreatorEscrow::mismatch`].
pub async fn creator_escrow_status(
	connection: &impl Read,
	rewards: &Rewards,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<CreatorEscrow, RewardsError> {
	let action = owned_action(connection, creator_id, action_id).await?;
	let nothing = CreatorEscrow {
		stage: EscrowStage::NotFunded,
		creator_wallet: None,
		in_escrow: 0,
		owed: 0,
		returning: 0,
		token_symbol: rewards.token_symbol.to_owned(),
		decimals: rewards.decimals,
		returnable_from: None,
		mismatch: None,
	};
	let Some(pool) = pool_for_action(connection, action.id).await? else {
		return Ok(nothing);
	};
	let status = parse_status(&pool.status);
	let empty = |stage| CreatorEscrow {
		stage,
		creator_wallet: pool.creator_wallet.clone(),
		token_symbol: pool.token_symbol.clone(),
		decimals: pool.decimals,
		..nothing.clone()
	};
	let open = match status {
		Some(RewardPoolStatus::Closed) => return Ok(empty(EscrowStage::Closed)),
		Some(RewardPoolStatus::Funded | RewardPoolStatus::Ended) => {
			match read_escrow(rewards, &pool).await? {
				EscrowState::Open(open) => *open,
				EscrowState::Closed => return Ok(empty(EscrowStage::ClosedOnChain)),
			}
		}
		_ => match mismatched_escrow(rewards, &pool).await? {
			Some(open) => open,
			None => return Ok(empty(EscrowStage::NotFunded)),
		},
	};
	let mismatch = (status == Some(RewardPoolStatus::AwaitingFunding)).then(|| MismatchedEscrow {
		other_token: open.escrow.mint != rewards.mint_address(),
		refund_delay_days: i64::from(open.escrow.refund_delay.div_ceil(86_400)),
	});
	let stage = if open.can_close() {
		EscrowStage::Returnable
	} else if !open.can_end_early() {
		EscrowStage::Ended
	} else if status == Some(RewardPoolStatus::Ended) {
		EscrowStage::EndUnsigned
	} else {
		EscrowStage::Running
	};
	let waiting = stage != EscrowStage::Returnable;
	let owed = if waiting {
		owed_atoms(connection, &pool, &open).await?
	} else {
		0
	};
	Ok(CreatorEscrow {
		in_escrow: atoms(open.balance),
		owed: atoms(owed),
		returning: atoms(open.balance - owed),
		returnable_from: DateTime::from_timestamp(open.escrow.refund_after, 0).filter(|_| waiting),
		mismatch,
		..empty(stage)
	})
}

/// Atoms still in the vault that belong to people who earned them.
///
/// A release is recorded at `confirmed`, so a released payout counts until its
/// index is set at `finalized` too: until then the vault still holds it. Any
/// other one counts while it can still be sent, a failed one included. Only the
/// server's arbiter can release, and the server stops at its own dates. Those
/// come before the escrow's when the server ended the pool and the creator
/// never signed: the program would still pay then, and nobody asks it to.
async fn owed_atoms(
	connection: &impl Read,
	pool: &RewardPoolRow,
	open: &OpenEscrow,
) -> Result<u64, RewardsError> {
	let now = Utc::now();
	let owed = RewardPayoutRow::query()
		.filter(|row| row.pool_id.eq(pool.id))
		.all(connection)
		.await?
		.iter()
		.filter(|payout| {
			!is_released(&open.escrow, payout)
				&& match parse_payout(&payout.status) {
					Some(RewardPayoutStatus::Released) => true,
					None | Some(RewardPayoutStatus::Expired) => false,
					Some(_) => now < payout.payable_until && now < pool.refund_after,
				}
		})
		.count();
	Ok(u64::try_from(owed)
		.unwrap_or(u64::MAX)
		.saturating_mul(open.escrow.amount_per_payout)
		.min(open.balance))
}

fn is_released(escrow: &decide::DecodedEscrow, payout: &RewardPayoutRow) -> bool {
	u16::try_from(payout.payout_index)
		.is_ok_and(|index| decide::payout_bit_set(&escrow.released, index))
}

/// Reads what became of a pool's escrow, at `finalized`.
///
/// Only a pool the server once saw funded has one to read. The arbiter is
/// compared with the one the row stored, not with today's: a creator gets
/// their money back whoever releases payouts now. A failed or implausible read
/// is `rewardsUnavailable`, so nobody mistakes it for an answer. So is a pool
/// of another network, whose escrow this server cannot see.
async fn read_escrow(rewards: &Rewards, pool: &RewardPoolRow) -> Result<EscrowState, RewardsError> {
	try_escrow(rewards, pool)
		.await?
		.map_err(|unknown| match unknown {
			EscrowUnknown::Mismatch => RewardsError::Reward(RewardProblem::EscrowMismatch),
			EscrowUnknown::Implausible => RewardsError::Unavailable,
		})
}

/// [`read_escrow`], which keeps a chain that didn't answer apart from an answer
/// that says nothing.
async fn try_escrow(
	rewards: &Rewards,
	pool: &RewardPoolRow,
) -> Result<Result<EscrowState, EscrowUnknown>, RewardsError> {
	let stored_expiry = match parse_status(&pool.status) {
		Some(RewardPoolStatus::Funded) => StoredExpiry::MatchedAtFunding,
		Some(RewardPoolStatus::Ended) => StoredExpiry::SetByServer,
		Some(RewardPoolStatus::Closed) => {
			return Err(RewardsError::Reward(RewardProblem::EscrowClosed));
		}
		_ => return Err(RewardsError::Reward(RewardProblem::PoolNotFunded)),
	};
	let funded_at = pool
		.funded_at
		.ok_or(RewardsError::Reward(RewardProblem::PoolNotFunded))?;
	if !same_network(rewards, pool) || !rewards.chain_ready() {
		return Err(RewardsError::Unavailable);
	}
	let mismatch = || RewardsError::Reward(RewardProblem::EscrowMismatch);
	let (_, escrow_address) = creator_escrow(rewards, pool)?;
	let arbiter = pool.arbiter_address.parse().map_err(|_| mismatch())?;
	let expected = expected_escrow(rewards, pool, arbiter)?;
	let vault =
		chain::associated_token_address(escrow_address, expected.mint).ok_or_else(mismatch)?;
	let snapshot = rewards
		.gateway
		.escrow_snapshot(escrow_address, vault)
		.await
		.map_err(|_| RewardsError::Unavailable)?;
	let state = decide::inspect_escrow(&EscrowInput {
		expected,
		stored_expiry,
		escrow_address,
		snapshot,
		funded_at: funded_at.timestamp(),
		reserved: u16::try_from(pool.payouts_reserved).unwrap_or(0),
		recorded_released: u16::try_from(pool.payouts_released).unwrap_or(u16::MAX),
	});
	// What follows from a close can't be undone, and a node can miss an account
	// that is there. So a second read has to miss it too.
	if state == Ok(EscrowState::Closed) && seen_at_confirmed(rewards, escrow_address).await? {
		return Ok(Err(EscrowUnknown::Implausible));
	}
	Ok(state)
}

/// The wallet that funded the pool, and the escrow address the server derives
/// from it. A stored address that differs is refused.
fn creator_escrow(
	rewards: &Rewards,
	pool: &RewardPoolRow,
) -> Result<(Address, Address), RewardsError> {
	let creator = pool
		.creator_wallet
		.as_deref()
		.and_then(|wallet| wallet.parse().ok())
		.ok_or(RewardsError::Reward(RewardProblem::EscrowMismatch))?;
	let escrow = expected_address(pool)?;
	let (derived, _bump) = derived_escrow(rewards, &creator, pool.chain_pool_id)?;
	if derived != escrow {
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	}
	Ok((creator, escrow))
}

/// `instructions` as an unsigned transaction only `creator` signs and pays for.
async fn creator_transaction(
	rewards: &Rewards,
	creator: Address,
	instructions: &[Instruction],
) -> Result<String, RewardsError> {
	let recent = recent_blockhash(rewards).await?;
	chain::build_creator_transaction(creator, recent, instructions)
		.map_err(|_| RewardsError::Unavailable)
}

async fn recent_blockhash(rewards: &Rewards) -> Result<RecentBlockhash, RewardsError> {
	rewards
		.gateway
		.recent_blockhash()
		.await
		.map_err(|_| RewardsError::Unavailable)
}

fn refund_delay(pool: &RewardPoolRow) -> Duration {
	Duration::seconds(pool.refund_delay_days.saturating_mul(86_400))
}

fn atoms(amount: u64) -> i64 {
	i64::try_from(amount).unwrap_or(i64::MAX)
}

/// Assigns the next payout index, or returns the index this attempt already
/// has.
///
/// The pool row is locked before anything is read, in the caller's transaction
/// or in one opened here, so two completions in one pool can never take the
/// same index, the per-account cap is counted under the same lock, and a
/// retried attempt waits for the first reservation and then returns the index
/// it already has. A refused or failed reservation stores neither an index nor
/// a payout.
///
/// `proof_received_at` is when the server received the last proof the decision
/// rests on, by the server's own clock. What a partner app answers counts from
/// when the person last asked it, and what it confirms unasked from when that
/// arrived. A new index is refused as `poolEnded` when that is after the pool's
/// end, or once refunds have opened.
pub async fn reserve_payout(
	connection: &impl Connection,
	rewards: &Rewards,
	chain_pool_id: Uuid,
	attempt_id: Uuid,
	account_id: Uuid,
	proof_received_at: Timestamp,
) -> Result<ReservedPayout, RewardsError> {
	atomic!(
		connection,
		reserve_locked(
			rewards,
			chain_pool_id,
			attempt_id,
			account_id,
			proof_received_at
		)
	)
}

/// Whether proof that counts from `proof_received_at` can take a payout at
/// `now`.
///
/// Ending early moves `expires_at` to that moment, so proof already waiting
/// for review, for appeal or for a partner app's answer keeps the refund delay
/// it was promised. The program releases nothing from `refund_after` on.
fn is_payable(pool: &RewardPoolRow, proof_received_at: Timestamp, now: Timestamp) -> bool {
	matches!(
		parse_status(&pool.status),
		Some(RewardPoolStatus::Funded | RewardPoolStatus::Ended)
	) && proof_received_at <= pool.expires_at
		&& now < pool.refund_after
}

/// [`reserve_payout`]'s work, run while the pool row is locked for the rest of
/// `connection`'s transaction.
async fn reserve_locked(
	connection: &impl Connection,
	rewards: &Rewards,
	chain_pool_id: Uuid,
	attempt_id: Uuid,
	account_id: Uuid,
	proof_received_at: Timestamp,
) -> Result<ReservedPayout, RewardsError> {
	lock_wallet(connection, account_id).await?;
	lock_pool(connection, chain_pool_id).await?;
	let mut pool = RewardPoolRow::query()
		.filter(|row| row.chain_pool_id.eq(chain_pool_id))
		.first(connection)
		.await?
		.ok_or(RewardsError::Reward(RewardProblem::PoolNotFound))?;
	// Read after the lock: a reservation that waited for a concurrent one sees
	// the row it stored, and a retry of the same attempt returns that index.
	if let Some(existing) = RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(attempt_id))
		.first(connection)
		.await?
	{
		if existing.account_id != account_id || existing.pool_id != pool.id {
			return Err(RewardsError::NotFound);
		}
		return Ok(reserved(&existing, pool.chain_pool_id));
	}
	let now = Utc::now();
	if !is_payable(&pool, proof_received_at, now) {
		return Err(RewardsError::Reward(RewardProblem::PoolEnded));
	}
	let wins = RewardPayoutRow::query()
		.filter(|row| row.pool_id.eq(pool.id) & row.account_id.eq(account_id))
		.all(connection)
		.await?
		.len();
	if i64::try_from(wins).unwrap_or(i64::MAX) >= pool.max_wins_per_account {
		return Err(RewardsError::Conflict("accountLimitReached"));
	}
	let index = u16::try_from(pool.payouts_reserved).unwrap_or(u16::MAX);
	if i64::from(index) >= pool.max_payouts {
		return Err(RewardsError::Conflict("poolEmpty"));
	}
	let wallet = PayoutWalletRow::query()
		.filter(|row| row.account_id.eq(account_id))
		.first(connection)
		.await?;
	let accepted = false;
	let status = if review_blocks_release(
		pool.amount_per_payout,
		Some(rewards.review_threshold_atoms),
		accepted,
	) {
		RewardPayoutStatus::HeldForReview
	} else if wallet.is_none() {
		RewardPayoutStatus::AwaitingWallet
	} else {
		RewardPayoutStatus::Reserved
	};
	let action = ActionRow::get(connection, pool.action_id).await?;
	pool.payouts_reserved = i64::from(index) + 1;
	pool.updated_at = now;
	pool.save(connection).await?;
	let payout = NewRewardPayoutRow {
		pool_id: pool.id,
		attempt_id,
		account_id,
		payout_index: i64::from(index),
		amount: pool.amount_per_payout,
		status: name(&status),
		action_title: action.title,
		recipient_wallet: wallet.map(|wallet| wallet.wallet_address),
		release_signature: None,
		person_accepted_at: None,
		person_accepted_by: None,
		payable_until: pool.refund_after,
		release_tries: 0,
		release_due_at: None,
		last_error_code: None,
		sent_signature: None,
		sent_last_valid_height: None,
		reported_at: None,
		created_at: now,
		updated_at: now,
	}
	.insert(connection)
	.await?;
	Ok(reserved(&payout, pool.chain_pool_id))
}

/// Locks the pool row for the rest of `connection`'s transaction.
///
/// The pool comes before its payouts: a transaction that locks both takes this
/// lock first. Two that took them in different orders could each hold what the
/// other waits for.
///
/// Postgres locks the row itself. SQLite takes the database's write lock when
/// a transaction begins and has no `FOR UPDATE`, so selecting the row is
/// enough there.
async fn lock_pool(connection: &impl Connection, chain_pool_id: Uuid) -> Result<(), DbError> {
	let (placeholder, lock) = match connection.dialect() {
		Dialect::Postgres => ("$1", " FOR UPDATE"),
		Dialect::Sqlite => ("?1", ""),
	};
	connection
		.fetch(Statement {
			sql: format!(
				"SELECT \"id\" FROM \"{}\" WHERE \"chain_pool_id\" = {placeholder}{lock}",
				RewardPoolRow::NAME
			),
			args: vec![Value::Uuid(chain_pool_id)],
		})
		.await?;
	Ok(())
}

/// Locks every payout of the pool for the rest of `connection`'s transaction,
/// in one order, after [`lock_pool`]. A release, a review and a new wallet each
/// change a payout without the pool's lock, so that one alone is not enough.
async fn lock_payouts(
	connection: &impl Connection,
	pool: leptoskit_db::Id<RewardPoolRow>,
) -> Result<(), DbError> {
	if connection.dialect() == Dialect::Postgres {
		connection
			.fetch(Statement {
				sql: "SELECT id FROM reward_payouts WHERE pool_id = $1 ORDER BY id FOR UPDATE"
					.into(),
				args: vec![Value::Uuid(pool.uuid())],
			})
			.await?;
	}
	Ok(())
}

// On a first link there is no wallet row to lock. Serialize the wallet lookup
// and reservation with linking so neither can miss the other's insert.
async fn lock_wallet(connection: &impl Connection, account: Uuid) -> Result<(), DbError> {
	if connection.dialect() == Dialect::Postgres {
		connection.execute(Statement {
			sql: "SELECT pg_advisory_xact_lock(hashtextextended('payout-wallet:' || $1::uuid::text, 0))".into(),
			args: vec![Value::Uuid(account)],
		}).await?;
	}
	Ok(())
}

async fn locked_payout(connection: &impl Connection, id: Uuid) -> Result<RewardPayoutRow, DbError> {
	if connection.dialect() == Dialect::Postgres {
		connection
			.fetch(Statement {
				sql: "SELECT id FROM reward_payouts WHERE id = $1 FOR UPDATE".into(),
				args: vec![Value::Uuid(id)],
			})
			.await?;
	}
	RewardPayoutRow::get(connection, leptoskit_db::Id::from_uuid(id)).await
}

// These RPCs are mounted independently of the backend's account operations.
// Closure takes effect before the after-commit task disables sign-in.
pub(crate) async fn active_account(tx: &Tx, account: Uuid) -> Result<bool, RewardsError> {
	let (accounts, bind, lock) = match tx.dialect() {
		Dialect::Postgres => ("auth.accounts", "$", " FOR UPDATE OF a"),
		Dialect::Sqlite => ("auth_accounts", "?", ""),
	};
	Ok(!tx
		.fetch(Statement {
			sql: format!(
				"SELECT a.id FROM {accounts} a WHERE a.id = {bind}1
				 AND a.disabled_at IS NULL
				 AND NOT EXISTS (SELECT 1 FROM account_closures c WHERE c.account_id = a.id){lock}"
			),
			args: vec![Value::Uuid(account)],
		})
		.await?
		.is_empty())
}

// The backend owns the reviewer grants. Check them here too: the standalone
// rewards RPC and older acceptance records cannot vouch for their own authority.
async fn authorized_review(
	connection: &impl Connection,
	reviewer: Uuid,
	at: Timestamp,
) -> Result<bool, DbError> {
	if at > Utc::now() {
		return Ok(false);
	}
	let mut statement = reviewer_statement(connection.dialect(), reviewer, at);
	if connection.dialect() == Dialect::Postgres {
		statement.sql.push_str(" FOR SHARE OF r, a");
	}
	Ok(!connection.fetch(statement).await?.is_empty())
}

/// Finds a row if what `reviewer` decided at `at` still counts: they were a
/// Verily reviewer by then and are one now, and their account is neither
/// disabled nor closed.
///
/// It reads `reviewers`, the accounts of sign-in and `account_closures`. It is
/// raw SQL because the policy on accounts shows everyone only their own, and
/// the one who asks is hardly ever the reviewer.
#[must_use]
pub fn reviewer_statement(dialect: Dialect, reviewer: Uuid, at: Timestamp) -> Statement {
	let (accounts, bind) = match dialect {
		Dialect::Postgres => ("auth.accounts", "$"),
		Dialect::Sqlite => ("auth_accounts", "?"),
	};
	Statement::new(
		format!(
			"SELECT r.id FROM reviewers r JOIN {accounts} a ON a.id = r.account_id
			 WHERE r.account_id = {bind}1 AND r.granted_at <= {bind}2
			 AND a.disabled_at IS NULL
			 AND NOT EXISTS (SELECT 1 FROM account_closures c WHERE c.account_id = a.id)"
		),
		vec![Value::Uuid(reviewer), Value::Timestamp(at)],
	)
}

/// Records a granted reviewer's acceptance without sending a release.
pub async fn accept_review(
	connection: &impl Connection,
	reviewer_id: Uuid,
	payout_id: Uuid,
) -> Result<RewardPayoutView, RewardsError> {
	atomic!(connection, accept_locked(reviewer_id, payout_id))
}

async fn accept_locked(
	connection: &impl Connection,
	reviewer_id: Uuid,
	payout_id: Uuid,
) -> Result<RewardPayoutView, RewardsError> {
	let mut payout = locked_payout(connection, payout_id).await?;
	let now = Utc::now();
	if payout.account_id == reviewer_id || !authorized_review(connection, reviewer_id, now).await? {
		return Err(RewardsError::Unauthorized);
	}
	let pool = RewardPoolRow::get(connection, payout.pool_id).await?;
	if parse_payout(&payout.status) != Some(RewardPayoutStatus::HeldForReview) {
		return Err(RewardsError::Conflict("reviewClosed"));
	}
	if !has_review(connection, &payout).await? {
		payout.person_accepted_at = Some(now);
		payout.person_accepted_by = Some(reviewer_id);
	}
	payout.release_due_at = None;
	payout.status = if payout.recipient_wallet.is_some() {
		name(&RewardPayoutStatus::Reserved)
	} else {
		name(&RewardPayoutStatus::AwaitingWallet)
	};
	payout.updated_at = now;
	payout.save(connection).await?;
	Ok(payout_view(&payout, &pool))
}

async fn has_review(
	connection: &impl Connection,
	payout: &RewardPayoutRow,
) -> Result<bool, DbError> {
	match (payout.person_accepted_by, payout.person_accepted_at) {
		(Some(by), Some(at)) if by != payout.account_id => {
			authorized_review(connection, by, at).await
		}
		_ => Ok(false),
	}
}

/// Issues the text a wallet signs to link a payout address.
///
/// The signature does not fund an escrow and does not move tokens.
pub async fn create_wallet_challenge(
	connection: &impl Connection,
	account_id: Uuid,
	wallet_address: &str,
) -> Result<PayoutWalletLinkChallengeView, RewardsError> {
	let address = parse_address(wallet_address)?;
	let nonce = Uuid::new_v4().to_string();
	let message = wallet_message(&address.to_string(), &nonce);
	let now = Utc::now();
	NewWalletLinkChallengeRow {
		account_id,
		wallet_address: address.to_string(),
		nonce: nonce.clone(),
		message: message.clone(),
		expires_at: now + Duration::minutes(10),
		created_at: now,
	}
	.insert(connection)
	.await?;
	Ok(PayoutWalletLinkChallengeView {
		wallet_address: address.to_string(),
		message,
		nonce,
		expires_at: now + Duration::minutes(10),
	})
}

/// Links the wallet when the signature matches the stored challenge.
pub async fn link_payout_wallet(
	connection: &impl Connection,
	account_id: Uuid,
	wallet_address: &str,
	signature: &str,
) -> Result<PayoutWalletView, RewardsError> {
	let address = parse_address(wallet_address)?;
	let signature = signature
		.parse::<Signature>()
		.map_err(|_| RewardsError::Conflict("invalidRequest"))?;
	atomic!(connection, link_locked(account_id, address, signature))
}

async fn link_locked(
	connection: &impl Connection,
	account_id: Uuid,
	address: Address,
	signature: Signature,
) -> Result<PayoutWalletView, RewardsError> {
	lock_wallet(connection, account_id).await?;
	let challenge = WalletLinkChallengeRow::query()
		.filter(|row| row.account_id.eq(account_id) & row.wallet_address.eq(address.to_string()))
		.order_by(|row| row.created_at.desc())
		.first(connection)
		.await?
		.ok_or(RewardsError::NotFound)?;
	if challenge.expires_at <= Utc::now() {
		return Err(RewardsError::Conflict("invalidRequest"));
	}
	verify(&address, challenge.message.as_bytes(), &signature)
		.map_err(|_| RewardsError::Conflict("invalidRequest"))?;
	let now = Utc::now();
	// Consume the signed challenge and supersede older challenges for this
	// address, so deleting the newest one cannot make an old signature valid.
	if WalletLinkChallengeRow::query()
		.filter(|row| row.id.eq(challenge.id) & row.expires_at.gt(now))
		.delete(connection)
		.await?
		!= 1
	{
		return Err(RewardsError::Conflict("invalidRequest"));
	}
	WalletLinkChallengeRow::query()
		.filter(|row| {
			row.account_id.eq(account_id)
				& row.wallet_address.eq(address.to_string())
				& row.created_at.lte(challenge.created_at)
		})
		.delete(connection)
		.await?;
	let row = if let Some(mut existing) = PayoutWalletRow::query()
		.filter(|row| row.account_id.eq(account_id))
		.first(connection)
		.await?
	{
		existing.wallet_address = address.to_string();
		existing.linked_at = now;
		existing.save(connection).await?;
		existing
	} else {
		NewPayoutWalletRow {
			account_id,
			wallet_address: address.to_string(),
			label: "Payout wallet".to_owned(),
			linked_at: now,
		}
		.insert(connection)
		.await?
	};

	// Bind first, including unreviewed holds. A later link cannot change a
	// bound recipient. Only wallet waits can leave their current state here.
	RewardPayoutRow::update()
		.filter(|p| {
			p.account_id.eq(account_id)
				& p.recipient_wallet.is_null()
				& p.payable_until.gt(now)
				& (p.status.eq(name(&RewardPayoutStatus::AwaitingWallet))
					| p.status.eq(name(&RewardPayoutStatus::HeldForReview)))
		})
		.set(|p| p.recipient_wallet, Some(row.wallet_address.clone()))
		.set(|p| p.updated_at, now)
		.run(connection)
		.await?;
	RewardPayoutRow::update()
		.filter(|p| {
			p.account_id.eq(account_id)
				& p.recipient_wallet.is_not_null()
				& p.payable_until.gt(now)
				& p.status.eq(name(&RewardPayoutStatus::AwaitingWallet))
		})
		.set(|p| p.status, name(&RewardPayoutStatus::Reserved))
		.set(|p| p.updated_at, now)
		.run(connection)
		.await?;
	Ok(wallet_view(&row))
}

/// The creator's pool view.
pub async fn reward_pool(
	connection: &impl Read,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<RewardPoolView, RewardsError> {
	let pool = owned_pool(connection, creator_id, action_id).await?;
	Ok(pool_view(&pool))
}

/// Payouts reserved for `account_id`.
pub async fn list_payouts(
	connection: &impl Read,
	account_id: Uuid,
) -> Result<Vec<RewardPayoutView>, RewardsError> {
	let payouts = RewardPayoutRow::query()
		.filter(|row| row.account_id.eq(account_id))
		.order_by(|row| row.created_at.desc())
		.all(connection)
		.await?;
	let now = Utc::now();
	let mut views = Vec::with_capacity(payouts.len());
	for payout in payouts {
		let pool = RewardPoolRow::get(connection, payout.pool_id).await?;
		let mut view = payout_view(&payout, &pool);
		// A creator who ends the reward early brings its refund date forward.
		view.payable_until = view.payable_until.min(pool.refund_after);
		// The row says why it wasn't paid. Its winner needs to know that nobody
		// is trying any more.
		if release::is_over(&payout, &pool, now) {
			view.status = RewardPayoutStatus::Expired;
		}
		views.push(view);
	}
	Ok(views)
}

fn wallet_message(address: &str, nonce: &str) -> String {
	format!("Verily payout wallet\nAddress: {address}\nNonce: {nonce}\n")
}

fn wallet_view(row: &PayoutWalletRow) -> PayoutWalletView {
	PayoutWalletView {
		wallet_address: row.wallet_address.clone(),
		label: row.label.clone(),
		linked_at: row.linked_at,
	}
}

impl From<crate::chain::ChainFailure> for RewardsError {
	fn from(failure: crate::chain::ChainFailure) -> Self {
		match failure {
			crate::chain::ChainFailure::Unavailable => Self::Unavailable,
			_ => Self::Reward(RewardProblem::EscrowNotFound),
		}
	}
}

fn reserved(payout: &RewardPayoutRow, chain_pool_id: Uuid) -> ReservedPayout {
	ReservedPayout {
		payout_index: u16::try_from(payout.payout_index).unwrap_or(u16::MAX),
		chain_pool_id,
		view: RewardPayoutView {
			id: payout.id.uuid(),
			attempt_id: payout.attempt_id,
			action_title: payout.action_title.clone(),
			cluster: RewardCluster::Devnet,
			token_symbol: "USDC".to_owned(),
			decimals: 6,
			amount: payout.amount,
			status: parse_payout(&payout.status).unwrap_or(RewardPayoutStatus::Failed),
			recipient_wallet: payout.recipient_wallet.clone(),
			release_signature: payout.release_signature.clone(),
			created_at: payout.created_at,
			updated_at: payout.updated_at,
			payable_until: payout.payable_until,
		},
	}
}

fn payout_view(payout: &RewardPayoutRow, pool: &RewardPoolRow) -> RewardPayoutView {
	let mut view = reserved(payout, pool.chain_pool_id).view;
	view.cluster = parse_cluster(&pool.cluster).unwrap_or(RewardCluster::Devnet);
	view.token_symbol = pool.token_symbol.clone();
	view.decimals = pool.decimals;
	view
}

fn pool_view(pool: &RewardPoolRow) -> RewardPoolView {
	RewardPoolView {
		pool_id: pool.chain_pool_id,
		status: parse_status(&pool.status).unwrap_or(RewardPoolStatus::Draft),
		cluster: parse_cluster(&pool.cluster).unwrap_or(RewardCluster::Devnet),
		mint: pool.mint.clone(),
		token_symbol: pool.token_symbol.clone(),
		decimals: pool.decimals,
		amount_per_payout: pool.amount_per_payout,
		max_payouts: pool.max_payouts,
		max_wins_per_account: pool.max_wins_per_account,
		payouts_reserved: pool.payouts_reserved,
		payouts_released: pool.payouts_released,
		expires_at: pool.expires_at,
		refund_after: pool.refund_after,
		creator_wallet: pool.creator_wallet.clone(),
		escrow_address: pool.escrow_address.clone(),
		funding_signature: pool.funding_signature.clone(),
		funded_at: pool.funded_at,
	}
}

/// `action` as `viewer` sees it. The reward is shown to the creator, and to
/// everyone else only once its escrow was funded from chain state.
pub async fn opportunity(
	connection: &impl Read,
	rewards: &Rewards,
	action: &ActionRow,
	viewer: Uuid,
) -> Result<ActionOpportunity, RewardsError> {
	let pool = pool_for_action(connection, action.id).await?;
	let creator = viewer == action.creator_id;
	let reward = match &pool {
		Some(pool) if creator || pool_is_public(pool) => {
			Some(summary(connection, rewards, pool, viewer).await?)
		}
		_ => None,
	};
	Ok(ActionOpportunity {
		id: action.id.uuid(),
		creator_display_name: action.creator_display_name.clone(),
		viewer_is_creator: creator,
		action_key: action.action_key.clone(),
		revision: action.revision,
		status: parse_action(&action.status).unwrap_or(ActionDefinitionStatus::Draft),
		title: action.title.clone(),
		description: action.description.clone(),
		recurrence: parse_recurrence(&action.recurrence).unwrap_or(ActionRecurrence::Once),
		time_zone: action.time_zone.clone(),
		max_verified_completions: action.max_verified_completions,
		verified_completions: action.verified_completions,
		opens_at: action.opens_at,
		closes_at: action.closes_at,
		published_at: action.published_at,
		updated_at: action.updated_at,
		requirements: requirement_views(&load_requirements(action)?),
		my_attempt: None,
		reward,
	})
}

async fn summary(
	connection: &impl Read,
	_rewards: &Rewards,
	pool: &RewardPoolRow,
	viewer: Uuid,
) -> Result<RewardSummary, RewardsError> {
	let mine = RewardPayoutRow::query()
		.filter(|row| row.pool_id.eq(pool.id) & row.account_id.eq(viewer))
		.all(connection)
		.await?
		.len();
	Ok(RewardSummary {
		cluster: parse_cluster(&pool.cluster).unwrap_or(RewardCluster::Devnet),
		mint: pool.mint.clone(),
		token_symbol: pool.token_symbol.clone(),
		decimals: pool.decimals,
		amount_per_payout: pool.amount_per_payout,
		max_payouts: pool.max_payouts,
		payouts_remaining: pool.max_payouts.saturating_sub(pool.payouts_reserved),
		max_wins_per_account: pool.max_wins_per_account,
		my_wins: i64::try_from(mine).unwrap_or(i64::MAX),
		status: parse_status(&pool.status).unwrap_or(RewardPoolStatus::Draft),
		expires_at: pool.expires_at,
		refund_delay_days: pool.refund_delay_days,
		escrow_address: pool.escrow_address.clone(),
	})
}

fn pool_is_public(pool: &RewardPoolRow) -> bool {
	matches!(
		parse_status(&pool.status),
		Some(RewardPoolStatus::Funded | RewardPoolStatus::Ended | RewardPoolStatus::Closed)
	)
}

/// The requirements `action` stores, in order, with their stable ids.
pub fn requirements(action: &ActionRow) -> Result<Vec<ActionRequirementView>, RewardsError> {
	Ok(requirement_views(&load_requirements(action)?))
}

fn requirement_views(stored: &[StoredRequirement]) -> Vec<ActionRequirementView> {
	stored
		.iter()
		.enumerate()
		.map(|(position, stored)| requirement_view(stored, i64::try_from(position).unwrap_or(0)))
		.collect()
}

fn requirement_view(stored: &StoredRequirement, position: i64) -> ActionRequirementView {
	let draft = &stored.draft;
	ActionRequirementView {
		id: stored.id,
		requirement_key: draft.requirement_key.clone(),
		kind: draft.kind,
		title: draft.title.clone(),
		instructions: draft.instructions.clone(),
		position,
		is_required: draft.is_required,
		latitude: draft.latitude,
		longitude: draft.longitude,
		radius_meters: draft.radius_meters,
		max_accuracy_meters: draft.max_accuracy_meters,
		min_duration_seconds: draft.min_duration_seconds,
		max_duration_seconds: draft.max_duration_seconds,
		verification_policy: draft.verification_policy,
		verification_prompt: draft.verification_prompt.clone(),
		min_confidence: draft.min_confidence,
		venue_code_configured: draft.qr_code.as_ref().map(|code| !code.is_empty()),
		spoken_challenge_required: draft.spoken_challenge_required.unwrap_or(false),
		accepted_content_types: None,
		max_byte_length: None,
		movement_kind: draft.movement_kind,
		motion_type: draft.motion_type,
		motion_axis: draft.motion_axis,
		target_repetitions: draft.target_repetitions,
		min_angular_speed_radians_per_second: draft.min_angular_speed_radians_per_second,
		max_angular_speed_radians_per_second: draft.max_angular_speed_radians_per_second,
		min_axis_dominance: draft.min_axis_dominance,
		min_free_fall_milliseconds: draft.min_free_fall_milliseconds,
		max_free_fall_milliseconds: draft.max_free_fall_milliseconds,
		min_peak_acceleration_meters_per_second_squared: draft
			.min_peak_acceleration_meters_per_second_squared,
		max_peak_acceleration_meters_per_second_squared: draft
			.max_peak_acceleration_meters_per_second_squared,
		app_id: draft.app_id,
		app_name: None,
		app_available: None,
		app_verification_mode: draft.app_verification_mode,
		local_check: draft.local_check.clone(),
		local_check_model: None,
	}
}

async fn insert_pool(
	connection: &impl Connection,
	rewards: &Rewards,
	action: &ActionRow,
	terms: &RewardTermsDraft,
	now: DateTime<Utc>,
) -> Result<RewardPoolRow, RewardsError> {
	let mut pool = blank_pool(rewards, action, terms, now)?;
	pool.chain_pool_id = Uuid::new_v4();
	Ok(pool.insert(connection).await?)
}

fn blank_pool(
	rewards: &Rewards,
	action: &ActionRow,
	terms: &RewardTermsDraft,
	now: DateTime<Utc>,
) -> Result<NewRewardPoolRow, RewardsError> {
	let refund_after = terms
		.expires_at
		.checked_add_signed(Duration::days(terms.refund_delay_days))
		.ok_or(RewardsError::Authoring(
			ActionAuthoringProblem::InvalidRequest,
		))?;
	Ok(NewRewardPoolRow {
		action_id: action.id,
		creator_id: action.creator_id,
		chain_pool_id: Uuid::nil(),
		status: name(&RewardPoolStatus::Draft),
		cluster: name(&rewards.cluster),
		mint: rewards.mint.clone(),
		token_symbol: rewards.token_symbol.to_owned(),
		decimals: rewards.decimals,
		amount_per_payout: terms.amount_per_payout,
		max_payouts: terms.max_payouts,
		max_wins_per_account: terms.max_wins_per_account,
		payouts_reserved: 0,
		payouts_released: 0,
		expires_at: terms.expires_at,
		refund_after,
		refund_delay_days: terms.refund_delay_days,
		creator_wallet: None,
		escrow_address: None,
		funding_open_before: None,
		funding_signature: None,
		funded_at: None,
		arbiter_address: rewards.arbiter.clone(),
		chain_looked_at: None,
		created_at: now,
		updated_at: now,
	})
}

fn apply_terms(
	pool: &mut RewardPoolRow,
	rewards: &Rewards,
	terms: &RewardTermsDraft,
) -> Result<(), RewardsError> {
	let refund_after = terms
		.expires_at
		.checked_add_signed(Duration::days(terms.refund_delay_days))
		.ok_or(RewardsError::Authoring(
			ActionAuthoringProblem::InvalidRequest,
		))?;
	pool.amount_per_payout = terms.amount_per_payout;
	pool.max_payouts = terms.max_payouts;
	pool.max_wins_per_account = terms.max_wins_per_account;
	pool.expires_at = terms.expires_at;
	pool.refund_after = refund_after;
	pool.refund_delay_days = terms.refund_delay_days;
	pool.mint = rewards.mint.clone();
	pool.cluster = name(&rewards.cluster);
	pool.arbiter_address = rewards.arbiter.clone();
	Ok(())
}

fn validate_request(request: &CreateActionDefinitionRequest) -> Result<(), RewardsError> {
	if request.action_key.is_empty()
		|| request.action_key.len() > 80
		|| request.title.is_empty()
		|| request.title.chars().count() > 160
		|| request.description.chars().count() > 4000
		|| request.requirements.is_empty()
	{
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::InvalidRequest,
		));
	}
	if let Some(terms) = &request.reward {
		let now = Utc::now();
		// Before the reward's own end, which can be the closing date.
		ensure_not_closed(request.closes_at, now)?;
		validate_terms(terms, now)?;
		let least = Duration::hours(RewardTermsDraft::MIN_HOURS_TO_EARN);
		if request
			.opens_at
			.is_some_and(|opens_at| terms.expires_at.signed_duration_since(opens_at) < least)
		{
			return Err(RewardsError::Authoring(
				ActionAuthoringProblem::RewardEndsBeforeOpening,
			));
		}
	}
	Ok(())
}

/// Refuses a reward that is over by the time its action opens, so that no money
/// is locked for it and nobody is promised it.
///
/// Saving asks for more time than this. A reward that was saved under an earlier
/// rule, and that somebody can still earn, is funded and published as it is.
fn ensure_earnable(action: &ActionRow, pool: &RewardPoolRow) -> Result<(), RewardsError> {
	if action
		.opens_at
		.is_some_and(|opens_at| pool.expires_at <= opens_at)
	{
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardEndsBeforeOpening,
		));
	}
	Ok(())
}

fn has_closed(closes_at: Option<Timestamp>, now: Timestamp) -> bool {
	closes_at.is_some_and(|closes_at| closes_at <= now)
}

/// Refuses a reward for an action that has closed by `now`, so that no money is
/// locked for it and nobody is promised it. Any time before that is enough: an
/// action can be open for a few minutes at an event.
fn ensure_not_closed(closes_at: Option<Timestamp>, now: Timestamp) -> Result<(), RewardsError> {
	if has_closed(closes_at, now) {
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardAfterClosing,
		));
	}
	Ok(())
}

fn validate_terms(terms: &RewardTermsDraft, now: Timestamp) -> Result<(), RewardsError> {
	let amount = u64::try_from(terms.amount_per_payout).ok();
	let count = u16::try_from(terms.max_payouts).ok();
	let budget_ok = amount
		.zip(count)
		.and_then(|(amount, count)| amount.checked_mul(u64::from(count)))
		.is_some();
	let lifetime_ok = terms.expires_at
		>= now + Duration::hours(RewardTermsDraft::MIN_HOURS_TO_EARN)
		&& terms.expires_at <= now + Duration::days(365);
	if !budget_ok
		|| terms.amount_per_payout < 1
		|| terms.amount_per_payout > decide::MAX_AMOUNT_PER_PAYOUT_ATOMS
		|| terms.max_payouts < 1
		|| terms.max_payouts > i64::from(decide::MAX_PAYOUTS)
		|| terms.max_wins_per_account < 1
		|| terms.max_wins_per_account > decide::MAX_WINS_PER_ACCOUNT
		|| terms.refund_delay_days < decide::MIN_REFUND_DELAY_DAYS
		|| terms.refund_delay_days > decide::MAX_REFUND_DELAY_DAYS
		|| !lifetime_ok
	{
		return Err(RewardsError::Authoring(
			ActionAuthoringProblem::InvalidRequest,
		));
	}
	Ok(())
}

/// The terms a fundable pool publishes, or why the program would reject them.
///
/// The server refuses to ask a creator to sign a transaction that cannot
/// succeed: the pool must pay this gateway's mint on this gateway's cluster,
/// name its arbiter, and still satisfy every `OpenEscrow` bound.
fn fundable_terms(
	rewards: &Rewards,
	pool: &RewardPoolRow,
	creator: Address,
	open_before: i64,
) -> Result<OpenEscrowTerms, RewardsError> {
	if !same_network(rewards, pool) {
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	}
	let arbiter = pool_arbiter(rewards, pool)?;
	if arbiter == creator {
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	}
	let amount_per_payout = u64::try_from(pool.amount_per_payout).unwrap_or(0);
	let max_payouts = u16::try_from(pool.max_payouts).unwrap_or(0);
	let refund_delay = u32::try_from(pool.refund_delay_days.saturating_mul(86_400)).unwrap_or(0);
	let max_amount = u64::try_from(decide::MAX_AMOUNT_PER_PAYOUT_ATOMS).unwrap_or(u64::MAX);
	let expires_at = pool.expires_at.timestamp();
	let refund_after = pool.refund_after.timestamp();
	if expires_at <= Utc::now().timestamp() {
		return Err(RewardsError::Reward(RewardProblem::PoolEnded));
	}
	if !(1..=max_amount).contains(&amount_per_payout)
		|| !(1..=decide::MAX_PAYOUTS).contains(&max_payouts)
		|| !(decide::MIN_REFUND_DELAY_SECONDS..=decide::MAX_REFUND_DELAY_SECONDS)
			.contains(&refund_delay)
		|| refund_after != expires_at.saturating_add(i64::from(refund_delay))
	{
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	}
	Ok(OpenEscrowTerms {
		pool_id: *pool.chain_pool_id.as_bytes(),
		arbiter,
		amount_per_payout,
		max_payouts,
		expires_at,
		refund_delay,
		open_before,
	})
}

/// The arbiter the pool row and the gateway agree on. A pool that names
/// another key is not this gateway's.
fn pool_arbiter(rewards: &Rewards, pool: &RewardPoolRow) -> Result<Address, RewardsError> {
	let stored: Address = pool
		.arbiter_address
		.parse()
		.map_err(|_| RewardsError::Reward(RewardProblem::EscrowMismatch))?;
	if rewards
		.arbiter_address()
		.is_some_and(|arbiter| arbiter != stored)
	{
		return Err(RewardsError::Reward(RewardProblem::EscrowMismatch));
	}
	Ok(stored)
}

fn expected_from_pool(
	rewards: &Rewards,
	pool: &RewardPoolRow,
) -> Result<ExpectedEscrow, RewardsError> {
	expected_escrow(rewards, pool, pool_arbiter(rewards, pool)?)
}

fn expected_escrow(
	rewards: &Rewards,
	pool: &RewardPoolRow,
	arbiter: Address,
) -> Result<ExpectedEscrow, RewardsError> {
	let creator = pool
		.creator_wallet
		.as_deref()
		.and_then(|wallet| wallet.parse().ok())
		.ok_or(RewardsError::Reward(RewardProblem::EscrowMismatch))?;
	Ok(ExpectedEscrow {
		program: rewards.program_id(),
		creator,
		arbiter,
		mint: rewards.mint_address(),
		pool_id: *pool.chain_pool_id.as_bytes(),
		amount_per_payout: u64::try_from(pool.amount_per_payout).unwrap_or(0),
		max_payouts: u16::try_from(pool.max_payouts).unwrap_or(0),
		expires_at: pool.expires_at.timestamp(),
		refund_after: pool.refund_after.timestamp(),
		refund_delay: u32::try_from(pool.refund_delay_days.saturating_mul(86_400)).unwrap_or(0),
	})
}

fn expected_address(pool: &RewardPoolRow) -> Result<Address, RewardsError> {
	pool.escrow_address
		.as_deref()
		.and_then(|address| address.parse().ok())
		.ok_or(RewardsError::Reward(RewardProblem::EscrowNotFound))
}

fn derived_escrow(
	rewards: &Rewards,
	creator: &Address,
	pool_id: Uuid,
) -> Result<(Address, u8), RewardsError> {
	decide::escrow_address(&rewards.program_id(), creator, pool_id.as_bytes())
		.ok_or(RewardsError::Unavailable)
}

fn parse_address(value: &str) -> Result<Address, RewardsError> {
	value
		.parse()
		.map_err(|_| RewardsError::Authoring(ActionAuthoringProblem::InvalidRequest))
}

async fn owned_action(
	connection: &impl Read,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<ActionRow, RewardsError> {
	let action = ActionRow::get(connection, leptoskit_db::Id::from_uuid(action_id)).await?;
	// The action behind a verification request is Verily's to run, not the
	// App owner's to edit or publish.
	if action.creator_id != creator_id || action.status == name(&ActionDefinitionStatus::Private) {
		return Err(RewardsError::NotFound);
	}
	Ok(action)
}

/// The reward pool of an action `creator_id` owns.
async fn owned_pool(
	connection: &impl Read,
	creator_id: Uuid,
	action_id: Uuid,
) -> Result<RewardPoolRow, RewardsError> {
	let action = owned_action(connection, creator_id, action_id).await?;
	pool_for_action(connection, action.id)
		.await?
		.ok_or(RewardsError::Reward(RewardProblem::PoolNotFound))
}

async fn pool_for_action(
	connection: &impl Read,
	action_id: leptoskit_db::Id<ActionRow>,
) -> Result<Option<RewardPoolRow>, RewardsError> {
	Ok(RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action_id))
		.first(connection)
		.await?)
}

fn store_requirements(
	drafts: &[ActionRequirementDraft],
	previous: &[StoredRequirement],
) -> Result<String, RewardsError> {
	let stored: Vec<StoredRequirement> = drafts
		.iter()
		.map(|draft| StoredRequirement {
			id: previous
				.iter()
				.find(|stored| stored.draft.requirement_key == draft.requirement_key)
				.map(|stored| stored.id)
				.unwrap_or_else(Uuid::new_v4),
			draft: draft.clone(),
		})
		.collect();
	serde_json::to_string(&stored)
		.map_err(|_| RewardsError::Authoring(ActionAuthoringProblem::InvalidRequest))
}

fn load_requirements(action: &ActionRow) -> Result<Vec<StoredRequirement>, RewardsError> {
	serde_json::from_str(&action.requirements_json).map_err(|_| RewardsError::Store)
}

fn name<T: Serialize>(value: &T) -> String {
	serde_json::to_value(value)
		.ok()
		.and_then(|value| value.as_str().map(str::to_owned))
		.unwrap_or_default()
}

fn parse_status(value: &str) -> Option<RewardPoolStatus> {
	serde_json::from_value(serde_json::Value::String(value.to_owned())).ok()
}

fn parse_payout(value: &str) -> Option<RewardPayoutStatus> {
	serde_json::from_value(serde_json::Value::String(value.to_owned())).ok()
}

fn parse_action(value: &str) -> Option<ActionDefinitionStatus> {
	serde_json::from_value(serde_json::Value::String(value.to_owned())).ok()
}

fn parse_cluster(value: &str) -> Option<RewardCluster> {
	serde_json::from_value(serde_json::Value::String(value.to_owned())).ok()
}

fn parse_recurrence(value: &str) -> Option<ActionRecurrence> {
	serde_json::from_value(serde_json::Value::String(value.to_owned())).ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn pool(status: &str, expires_at: Timestamp, refund_after: Timestamp) -> RewardPoolRow {
		RewardPoolRow {
			id: leptoskit_db::Id::from_uuid(Uuid::nil()),
			action_id: leptoskit_db::Id::from_uuid(Uuid::nil()),
			creator_id: Uuid::nil(),
			chain_pool_id: Uuid::nil(),
			status: status.to_owned(),
			cluster: "devnet".to_owned(),
			mint: String::new(),
			token_symbol: "USDC".to_owned(),
			decimals: 6,
			amount_per_payout: 1,
			max_payouts: 1,
			max_wins_per_account: 1,
			payouts_reserved: 0,
			payouts_released: 0,
			expires_at,
			refund_after,
			refund_delay_days: 3,
			creator_wallet: None,
			escrow_address: None,
			funding_open_before: None,
			funding_signature: None,
			funded_at: None,
			arbiter_address: String::new(),
			chain_looked_at: None,
			created_at: expires_at,
			updated_at: expires_at,
		}
	}

	#[test]
	fn an_action_has_closed_at_its_closing_moment_and_not_before() {
		let now = Utc::now();
		let tick = Duration::microseconds(1);
		assert!(ensure_not_closed(None, now).is_ok());
		assert!(ensure_not_closed(Some(now + tick), now).is_ok());
		for closes_at in [now, now - tick] {
			assert!(matches!(
				ensure_not_closed(Some(closes_at), now),
				Err(RewardsError::Authoring(
					ActionAuthoringProblem::RewardAfterClosing
				))
			));
		}
	}

	#[test]
	fn the_end_includes_its_own_moment_and_the_refund_date_does_not() {
		let tick = Duration::milliseconds(1);
		let end = Utc::now();
		let refund = end + Duration::days(3);
		for status in ["funded", "ended"] {
			let pool = pool(status, end, refund);
			assert!(is_payable(&pool, end - tick, end));
			assert!(is_payable(&pool, end, refund - tick));
			assert!(!is_payable(&pool, end + tick, end + tick));
			assert!(!is_payable(&pool, end, refund));
			assert!(!is_payable(&pool, end, refund + tick));
		}
		for status in ["draft", "awaitingFunding", "closed", "", "Funded"] {
			assert!(!is_payable(&pool(status, end, refund), end - tick, end));
		}
	}
}
