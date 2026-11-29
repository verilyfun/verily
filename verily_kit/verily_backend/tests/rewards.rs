//! Creator rewards: ending a funded pool early, called the way the app calls
//! it.
//!
//! The operation must return the same wallet-ready plan the rewards store
//! builds; a rejected call must leave the pool as it was.

#![allow(
	clippy::too_many_lines,
	reason = "each test reads best as one story from draft to end plan"
)]

mod support;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::Duration;
use chrono::Utc;
use solana_kit_core::Address;
use solana_kit_core::transaction::Transaction;
use support::*;
use uuid::Uuid;
use verily_api::DraftInput;
use verily_api::ProofKind;
use verily_app::ops::CloseAccount;
use verily_app::ops::ConfirmRewardFunding;
use verily_app::ops::EndRewardEarly;
use verily_app::ops::GetRewardPool;
use verily_app::ops::PrepareRewardFunding;
use verily_app::ops::SaveAction;

/// The wallet a creator funds and ends an escrow with.
const WALLET: [u8; 32] = [0x44; 32];

fn rewarded_draft(title: &str) -> DraftInput {
	DraftInput {
		id: None,
		title: title.to_owned(),
		summary: "Take a photo of the oak by the gate.".to_owned(),
		place_name: "The old oak".to_owned(),
		radius_meters: 80,
		reward_amount: "2.5".to_owned(),
		proofs: vec![ProofKind::Photo],
		latitude: None,
		longitude: None,
	}
}

/// Saves a rewarded draft, prepares its escrow, plants the chain state, and
/// confirms the funding through the app's own operations.
async fn funded_action(world: &World, who: &Person, title: &str) -> (String, Address, Address) {
	let saved = world
		.call(
			&who.identity,
			SaveAction {
				draft: rewarded_draft(title),
			},
		)
		.await
		.unwrap();
	let wallet = Address::from_bytes(WALLET);
	let plan = world
		.call(
			&who.identity,
			PrepareRewardFunding {
				action_id: saved.id.clone(),
				creator_wallet: wallet.to_string(),
			},
		)
		.await
		.unwrap();
	let escrow: Address = plan.escrow_address.parse().unwrap();
	let action = Uuid::parse_str(&saved.id).unwrap();
	let pool = verily_rewards::store::reward_pool(&world.db, who.account().uuid(), action)
		.await
		.unwrap();
	verily_backend::plant_funded_escrow(&world.rewards, &pool, wallet);
	let confirmed = world
		.call(
			&who.identity,
			ConfirmRewardFunding {
				action_id: saved.id.clone(),
				funding_signature: "test-funding".to_owned(),
			},
		)
		.await
		.unwrap();
	assert!(confirmed.funded, "the planted escrow reads back as funded");
	(saved.id, wallet, escrow)
}

#[tokio::test]
async fn nobody_signed_out_ends_a_reward() {
	let world = world().await;
	let nobody = world.anonymous();
	assert_unauthorized(
		world
			.call(
				&nobody,
				EndRewardEarly {
					action_id: Uuid::new_v4().to_string(),
				},
			)
			.await,
	);
}

#[tokio::test]
async fn a_creator_ends_a_funded_reward_and_gets_the_end_early_transaction() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let (action_id, wallet, escrow) = funded_action(&world, &ada, "End the reward").await;
	let before = Utc::now();

	let plan = world
		.call(
			&ada.identity,
			EndRewardEarly {
				action_id: action_id.clone(),
			},
		)
		.await
		.unwrap();

	// The stored window is never later than the chain's, and keeps the full
	// refund delay the program recomputes.
	assert!(plan.expires_at <= before + Duration::seconds(2));
	assert_eq!(plan.refund_after - plan.expires_at, Duration::days(3));

	// The wallet receives an unsigned v0 transaction it alone signs and sends.
	let bytes = STANDARD
		.decode(&plan.unsigned_transaction)
		.expect("base64 transaction");
	let tx = Transaction::decode(&bytes).expect("v0 transaction packet");
	assert_eq!(tx.message().signers(), core::slice::from_ref(&wallet));
	assert!(tx.signatures().iter().all(Option::is_none));
	let instruction = tx
		.message()
		.instructions()
		.first()
		.expect("one EndEarly instruction");
	assert_eq!(
		tx.message().static_accounts()[usize::from(instruction.program_index())],
		world.rewards.program_id()
	);
	let accounts: Vec<Address> = instruction
		.accounts()
		.iter()
		.map(|index| tx.message().static_accounts()[usize::from(*index)])
		.collect();
	assert_eq!(accounts, vec![wallet, escrow]);
	assert_eq!(
		instruction.data(),
		&[verily_rewards::chain::END_EARLY_DISCRIMINATOR]
	);

	// The pool response carries the chain pool id the plan names.
	let pool = world
		.call(
			&ada.identity,
			GetRewardPool {
				action_id: action_id.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(pool.status, "ended");
	assert!(!pool.funded);
	assert_eq!(Uuid::parse_str(&pool.pool_id).unwrap(), plan.pool_id);

	let stored = verily_rewards::store::reward_pool(
		&world.db,
		ada.account().uuid(),
		Uuid::parse_str(&action_id).unwrap(),
	)
	.await
	.unwrap();
	assert_eq!(stored.expires_at, plan.expires_at);
	assert_eq!(stored.refund_after, plan.refund_after);
}

#[tokio::test]
async fn an_unfunded_reward_cannot_end_early() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let saved = world
		.call(
			&ada.identity,
			SaveAction {
				draft: rewarded_draft("Still a draft"),
			},
		)
		.await
		.unwrap();

	assert_invalid(
		world
			.call(
				&ada.identity,
				EndRewardEarly {
					action_id: saved.id,
				},
			)
			.await,
		"poolEnded",
	);
}

#[tokio::test]
async fn someone_else_cannot_end_a_reward() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let (action_id, _, _) = funded_action(&world, &ada, "Ada's reward").await;

	assert_not_found(
		world
			.call(
				&bea.identity,
				EndRewardEarly {
					action_id: action_id.clone(),
				},
			)
			.await,
	);

	// The owner's pool is untouched.
	let pool = world
		.call(&ada.identity, GetRewardPool { action_id })
		.await
		.unwrap();
	assert_eq!(pool.status, "funded");
}

#[tokio::test]
async fn a_closed_account_cannot_end_its_reward() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let (action_id, _, _) = funded_action(&world, &ada, "Close then end").await;
	world
		.call(
			&ada.identity,
			CloseAccount {
				confirmation: "DELETE".to_owned(),
			},
		)
		.await
		.unwrap();

	assert_forbidden(
		world
			.call(&ada.identity, EndRewardEarly { action_id })
			.await,
		"accountClosed",
	);
}

#[tokio::test]
async fn an_unavailable_chain_leaves_the_pool_funded_and_a_retry_builds_the_plan() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let (action_id, _, _) = funded_action(&world, &ada, "End after a chain failure").await;

	// The same database and accounts, but rewards that cannot reach a chain.
	let offline_rewards = std::sync::Arc::new(verily_rewards::Rewards::closed().unwrap());
	let offline_backend = verily_backend::BackendHandle::new(verily_backend::Backend::for_test(
		offline_rewards.clone(),
		std::sync::Arc::new(verily_verification::Verification::closed().unwrap()),
		Some(world.auth.clone()),
		Some(world.db.clone()),
	));
	let offline = World {
		db: world.db.clone(),
		auth: world.auth.clone(),
		rewards: offline_rewards,
		backend: offline_backend,
	};
	let ada_offline = offline.person("ada@example.com").await;

	match offline
		.call(
			&ada_offline.identity,
			EndRewardEarly {
				action_id: action_id.clone(),
			},
		)
		.await
	{
		Err(leptoskit_rpc::Error::Retry(code)) => assert_eq!(code, "rewardsUnavailable"),
		other => panic!("expected Retry(rewardsUnavailable), got {other:?}"),
	}

	// Failing closed left the row funded, so the creator can ask again.
	let pool = world
		.call(
			&ada.identity,
			GetRewardPool {
				action_id: action_id.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(pool.status, "funded");
	world
		.call(&ada.identity, EndRewardEarly { action_id })
		.await
		.unwrap();
}

#[tokio::test]
async fn ending_again_keeps_the_legacy_rejection_and_the_first_window() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let (action_id, _, _) = funded_action(&world, &ada, "End once").await;

	let first = world
		.call(
			&ada.identity,
			EndRewardEarly {
				action_id: action_id.clone(),
			},
		)
		.await
		.unwrap();

	// `Serverpod`'s endpoint ended only a funded pool, so a retry after a lost
	// response or an expired wallet transaction is refused. It never extends
	// the window the first call stored.
	assert_invalid(
		world
			.call(
				&ada.identity,
				EndRewardEarly {
					action_id: action_id.clone(),
				},
			)
			.await,
		"poolEnded",
	);

	let stored = verily_rewards::store::reward_pool(
		&world.db,
		ada.account().uuid(),
		Uuid::parse_str(&action_id).unwrap(),
	)
	.await
	.unwrap();
	assert_eq!(stored.expires_at, first.expires_at);
	assert_eq!(stored.refund_after, first.refund_after);
}
