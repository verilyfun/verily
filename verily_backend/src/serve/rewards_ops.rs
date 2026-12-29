//! Creator reward pool funding & lifecycle operations on the app's RPC server.
//!
//! All escrow verification stays in `verily_rewards::store` — never trusting
//! client claims of funding and never faking chain confirmation.

use leptoskit_rpc as rpc;
use solana_kit_associated_token_account::AssociatedTokenSeeds;
use solana_kit_associated_token_account::TOKEN_PROGRAM;
use verily_api::FundingPlanView;
use verily_api::RewardAmount;
use verily_api::RewardEscrowMismatch;
use verily_api::RewardEscrowStage;
use verily_api::RewardEscrowView;
use verily_api::RewardPoolStatusView;
use verily_api::RewardSupport;
use verily_rewards::ops::into_rpc;
use verily_rewards::store;
use verily_rewards::store::EscrowStage;
use verily_shared::RewardClosePlan;
use verily_shared::RewardCluster;
use verily_shared::RewardEndPlan;
use verily_shared::RewardPoolStatus;
use verily_shared::RewardPoolView;

use super::amount_label;
use super::backend;
use super::catalogue::owned_action;
use super::catalogue::proof_rules;
use super::me;
use super::moderation::require_not_held;
use super::name;
use super::parse_id;
use super::require_active;

/// Says whether a reward can be funded on this server, and whether its money is
/// real, so that a creator knows before they write one.
///
/// Rewards are off until the network and the keys have been checked, exactly as
/// long as `prepare_reward_funding` is `rewardsUnavailable` for every draft. The
/// pretend chain of a debug build is always on devnet.
pub async fn get_reward_support(cx: &rpc::QueryCx) -> rpc::Result<RewardSupport> {
	me(cx.context())?;
	let rewards = &backend(cx.context())?.rewards;
	Ok(match rewards.cluster {
		_ if !rewards.chain_ready() => RewardSupport::Off,
		RewardCluster::Devnet => RewardSupport::TestMoney,
		RewardCluster::Mainnet => RewardSupport::RealMoney,
	})
}

/// Reads the creator's reward pool summary for an action.
pub async fn get_reward_pool(
	cx: &rpc::QueryCx,
	action_id: String,
) -> rpc::Result<RewardPoolStatusView> {
	let creator = me(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	let pool = store::reward_pool(cx.db(), creator.uuid(), action_uuid)
		.await
		.map_err(into_rpc)?;
	Ok(pool_status(pool))
}

/// Derives the escrow and vault addresses a creator wallet signs `OpenEscrow` for,
/// if the draft is still at the `revision` whose terms they read, and no escrow
/// for this reward exists or could still appear.
///
/// `safetyHold` while the draft is held for safety, and `appUnavailable` when its
/// App can't confirm it. Publishing refuses it then, so its creator would lock
/// money for something that can't go live.
pub async fn prepare_reward_funding(
	cx: &rpc::MutationCx,
	action_id: String,
	creator_wallet: String,
	revision: i64,
) -> rpc::Result<FundingPlanView> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	let action = owned_action(cx.tx(), creator, action_uuid).await?;
	if action.revision != revision {
		return Err(rpc::Error::conflict("revisionConflict"));
	}
	require_not_held(cx.tx(), action.id).await?;
	proof_rules::authorize_stored(cx.tx(), creator, &action).await?;
	let plan = store::prepare_funding(
		cx.tx(),
		&backend.rewards,
		creator.uuid(),
		action_uuid,
		&creator_wallet,
	)
	.await
	.map_err(into_rpc)?;

	let escrow_addr: solana_kit_core::Address = plan
		.escrow_address
		.parse()
		.map_err(|_| rpc::Error::invalid("invalidRequest"))?;
	let vault_addr = AssociatedTokenSeeds {
		owner: escrow_addr,
		token_program: TOKEN_PROGRAM,
		mint: backend.rewards.mint_address(),
	}
	.find()
	.map_err(|_| rpc::Error::invalid("invalidRequest"))?
	.address();

	let pool = store::reward_pool(cx.tx(), creator.uuid(), action_uuid)
		.await
		.map_err(into_rpc)?;

	Ok(FundingPlanView {
		pool_id: plan.pool_id.to_string(),
		escrow_address: plan.escrow_address,
		vault_address: vault_addr.to_string(),
		mint: plan.mint,
		arbiter: plan.arbiter_address,
		amount_per_payout: pool.amount_per_payout,
		max_payouts: pool.max_payouts,
		expires_at_unix: plan.expires_at.timestamp(),
		refund_delay_seconds: (plan.refund_after - plan.expires_at).num_seconds(),
		unsigned_transaction: plan.unsigned_transaction,
	})
}

/// Verifies on-chain finalized escrow + vault state before marking the pool funded.
/// Until then it says how far the escrow got, and the app asks again. Once the
/// escrow can't open any more, the pool comes back as the draft it was.
///
/// It needs no revision: it changes no terms, and once a wallet has sent, the
/// money may be in the escrow whatever happened to the draft since.
pub async fn confirm_reward_funding(
	cx: &rpc::MutationCx,
	action_id: String,
	funding_signature: String,
) -> rpc::Result<RewardPoolStatusView> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	let pool = store::confirm_funding(
		cx.tx(),
		&backend.rewards,
		creator.uuid(),
		action_uuid,
		&funding_signature,
	)
	.await
	.map_err(into_rpc)?;
	Ok(pool_status(pool))
}

/// Ends a creator's funded reward early and returns the unsigned `EndEarly`
/// transaction their wallet signs.
///
/// The store ends the reward for later proof, moves the stored expiry and refund
/// window, and builds the transaction from the escrow it derives itself. Asking
/// again returns the transaction again while the escrow still runs, for a
/// creator who did not sign the first one, and never moves the stored window.
/// Once the escrow has ended there is nothing left to sign: `poolEnded`. A draft
/// gets that too, whatever its escrow is. A funded reward whose escrow is gone is
/// `escrowClosed`, and `confirm_reward_close` records it.
pub async fn end_reward_early(
	cx: &rpc::MutationCx,
	action_id: String,
) -> rpc::Result<RewardEndPlan> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	store::end_early(cx.tx(), &backend.rewards, creator.uuid(), action_uuid)
		.await
		.map_err(into_rpc)
}

/// Returns the unsigned `EndEarly` transaction for a draft's escrow that doesn't
/// match its reward. It stores nothing: the plan has the escrow's own dates.
///
/// Every other action is `poolEnded`, and stays as it is. A reward that was
/// funded while its creator's page still showed a mismatch is one of them.
pub async fn end_mismatched_escrow(
	cx: &rpc::MutationCx,
	action_id: String,
) -> rpc::Result<RewardEndPlan> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	store::end_mismatched(cx.tx(), &backend.rewards, creator.uuid(), action_uuid)
		.await
		.map_err(into_rpc)
}

/// Reads what the creator's escrow holds and what they can do about it now.
///
/// The chain decides, not the stored dates, so this reads it. An action without
/// a reward is `NotFunded`, because most have none and that is no failure. So is
/// one that waits for its escrow, unless the one that came doesn't match it:
/// `mismatch` is set then, and `end_mismatched_escrow` and
/// `prepare_reward_close` give the money back.
/// Anyone but the creator gets `notFound`.
pub async fn get_reward_escrow(
	cx: &rpc::QueryCx,
	action_id: String,
) -> rpc::Result<RewardEscrowView> {
	let creator = me(cx.context())?;
	require_active(cx.db(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	let escrow =
		store::creator_escrow_status(cx.db(), &backend.rewards, creator.uuid(), action_uuid)
			.await
			.map_err(into_rpc)?;
	// Atoms of another token would read as an amount of the reward's.
	let other_token = escrow.mismatch.is_some_and(|mismatch| mismatch.other_token);
	let amount = |atoms| RewardAmount {
		atoms,
		label: if other_token {
			String::new()
		} else {
			amount_label(atoms, escrow.decimals, &escrow.token_symbol)
		},
	};
	Ok(RewardEscrowView {
		stage: match escrow.stage {
			EscrowStage::NotFunded => RewardEscrowStage::NotFunded,
			EscrowStage::Running => RewardEscrowStage::Running,
			EscrowStage::EndUnsigned => RewardEscrowStage::EndUnsigned,
			EscrowStage::Ended => RewardEscrowStage::Ended,
			EscrowStage::Returnable => RewardEscrowStage::Returnable,
			EscrowStage::ClosedOnChain => RewardEscrowStage::ClosedOnChain,
			EscrowStage::Closed => RewardEscrowStage::Closed,
		},
		in_escrow: amount(escrow.in_escrow),
		owed: amount(escrow.owed),
		returning: amount(escrow.returning),
		returnable_from_unix: escrow.returnable_from.map(|from| from.timestamp()),
		creator_wallet: escrow.creator_wallet,
		mismatch: escrow.mismatch.map(|mismatch| RewardEscrowMismatch {
			other_token: mismatch.other_token,
			refund_delay_days: mismatch.refund_delay_days,
		}),
	})
}

/// Returns the unsigned `CloseEscrow` transaction that gives the creator back
/// what is left, once the program would allow it.
///
/// The pool stays as it is until [`confirm_reward_close`] reads the closed
/// escrow from the chain, so a creator who never signs can ask again. For an
/// escrow that didn't match its draft, [`confirm_reward_funding`] does that.
pub async fn prepare_reward_close(
	cx: &rpc::MutationCx,
	action_id: String,
) -> rpc::Result<RewardClosePlan> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	store::prepare_close(cx.tx(), &backend.rewards, creator.uuid(), action_uuid)
		.await
		.map_err(into_rpc)
}

/// Marks the pool closed once the finalized chain no longer has its escrow.
///
/// It takes no signature: the caller's word is not evidence, and the chain is
/// read whatever they say.
pub async fn confirm_reward_close(
	cx: &rpc::MutationCx,
	action_id: String,
) -> rpc::Result<RewardPoolStatusView> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;
	let action_uuid = parse_id(&action_id)?;
	let pool = store::confirm_close(cx.tx(), &backend.rewards, creator.uuid(), action_uuid)
		.await
		.map_err(into_rpc)?;
	Ok(pool_status(pool))
}

fn pool_status(pool: RewardPoolView) -> RewardPoolStatusView {
	RewardPoolStatusView {
		pool_id: pool.pool_id.to_string(),
		status: name(&pool.status),
		amount_label: amount_label(pool.amount_per_payout, pool.decimals, &pool.token_symbol),
		max_payouts: pool.max_payouts,
		payouts_released: pool.payouts_released,
		escrow_address: pool.escrow_address,
		funding_signature: pool.funding_signature,
		funded: pool.status == RewardPoolStatus::Funded,
	}
}
