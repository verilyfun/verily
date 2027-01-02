//! Creator rewards: ending a funded pool early, taking back what is left, and
//! what a reward's end means for the people doing the action, called the way
//! the app calls them.
//!
//! Ending must return the same wallet-ready plan the rewards store builds; a
//! rejected call must leave the pool as it was. Proof the server received by
//! the end is paid until refunds open; later proof never is. A close is
//! recorded only from the chain.

#![allow(
	clippy::too_many_lines,
	reason = "each test reads best as one story from draft to end plan"
)]

mod support;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::Duration;
use chrono::Utc;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_db::Db;
use leptoskit_db::Read as _;
use leptoskit_db::Statement;
use solana_kit_core::Address;
use solana_kit_core::crypto::Keypair;
use solana_kit_core::transaction::Transaction;
use support::*;
use tower::ServiceExt as _;
use uuid::Uuid;
use verily_api::ActionAvailability;
use verily_api::ActionCard;
use verily_api::ActionDetail;
use verily_api::ActionFilter;
use verily_api::ActionUptake;
use verily_api::AttemptStatus;
use verily_api::ConfirmationMode;
use verily_api::DraftBlock;
use verily_api::DraftFunding;
use verily_api::DraftInput;
use verily_api::DraftRecurrence;
use verily_api::DraftRow;
use verily_api::DraftSchedule;
use verily_api::DraftStatus;
use verily_api::FundingPlanView;
use verily_api::NoReward;
use verily_api::PayoutsTaken;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofNeed;
use verily_api::ProofRule;
use verily_api::PublishOutcome;
use verily_api::RewardAmount;
use verily_api::RewardEscrowMismatch;
use verily_api::RewardEscrowStage;
use verily_api::RewardEscrowView;
use verily_api::RewardSupport;
use verily_api::VerilyAppCreated;
use verily_api::VerilyAppRow;
use verily_api::WinLimit;
use verily_app::ops::AppLinkCode;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CloseAccount;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::ConfirmRewardClose;
use verily_app::ops::ConfirmRewardFunding;
use verily_app::ops::CreateApp;
use verily_app::ops::CreateWalletLinkChallenge;
use verily_app::ops::EndMismatchedEscrow;
use verily_app::ops::EndRewardEarly;
use verily_app::ops::GetAction;
use verily_app::ops::GetDraft;
use verily_app::ops::GetRewardEscrow;
use verily_app::ops::GetRewardPool;
use verily_app::ops::GetRewardSupport;
use verily_app::ops::LinkPayoutWallet;
use verily_app::ops::ListActionMap;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::ListMyActions;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::ListMyPayouts;
use verily_app::ops::ListReviewAppeals;
use verily_app::ops::ListReviewQueue;
use verily_app::ops::PauseAction;
use verily_app::ops::PrepareRewardClose;
use verily_app::ops::PrepareRewardFunding;
use verily_app::ops::PublishAction;
use verily_app::ops::RequestAppVerification;
use verily_app::ops::ResolveAppeal;
use verily_app::ops::ReviewAttempt;
use verily_app::ops::SaveAction;
use verily_app::ops::SubmitAppeal;
use verily_app::ops::SubmitLiveProof;
use verily_app::ops::SubmitLocationProof;
use verily_app::ops::UpdateApp;
use verily_backend::jobs::run_escrow_watch_sweep;
use verily_backend::jobs::run_payout_recovery_sweep;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::Evidence;
use verily_backend::schema::NewModerationCaseRow;
use verily_backend::schema::RewardPayoutRow;
use verily_backend::schema::RewardPoolRow;
use verily_backend::schema::VerilyAppPullCheckRow;
use verily_backend::schema::VerilyAppRow as StoredApp;
use verily_rewards::Rewards;
use verily_rewards::RunMode;
use verily_shared::RewardCluster;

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
		proof_rules: Vec::new(),
		schedule: None,
		motion: None,
		latitude: None,
		longitude: None,
		..DraftInput::blank()
	}
}

/// Saves a rewarded draft, prepares its escrow, plants the chain state, and
/// confirms the funding through the app's own operations.
async fn funded_action(world: &World, who: &Person, title: &str) -> (String, Address, Address) {
	funded_draft(world, who, rewarded_draft(title)).await
}

async fn funded_draft(
	world: &World,
	who: &Person,
	draft: DraftInput,
) -> (String, Address, Address) {
	let saved = world.call(&who.identity, save_draft(draft)).await.unwrap();
	let wallet = Address::from_bytes(WALLET);
	let plan = world
		.call(
			&who.identity,
			PrepareRewardFunding {
				action_id: saved.id.clone(),
				creator_wallet: wallet.to_string(),
				revision: saved.revision,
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

/// The app decides what to say, and whether to ask again, from these codes.
#[tokio::test]
async fn funding_answers_the_app_from_the_chain_alone() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let draft = rewarded_draft("Sent and waiting");
	let action_id = world
		.call(&ada.identity, save_draft(draft))
		.await
		.unwrap()
		.id;
	let prepare = async |wallet: [u8; 32]| {
		let request = PrepareRewardFunding {
			action_id: action_id.clone(),
			creator_wallet: Address::from_bytes(wallet).to_string(),
			revision: 1,
		};
		world.call(&ada.identity, request).await
	};
	// Whatever the app says about a signature changes nothing.
	let confirm = async |signature: &str| {
		let request = ConfirmRewardFunding {
			action_id: action_id.clone(),
			funding_signature: signature.to_owned(),
		};
		world.call(&ada.identity, request).await
	};
	let chain = planted(&world);
	chain.set_time(1_800_000_000);
	let plan = prepare(WALLET).await.unwrap();
	let escrow: Address = plan.escrow_address.parse().unwrap();
	let vault: Address = plan.vault_address.parse().unwrap();
	assert_invalid(confirm("sent").await, "escrowNotFound");
	assert_invalid(confirm("").await, "escrowNotFound");
	assert_invalid(prepare([0x55; 32]).await, "fundingPending");

	// The wallet had five minutes to open it.
	chain.set_time(1_800_000_300);
	let free = confirm("").await.unwrap();
	assert_eq!((free.status.as_str(), free.funded), ("draft", false));
	assert_eq!(free.escrow_address, None);
	prepare(WALLET).await.unwrap();

	let action = Uuid::parse_str(&action_id).unwrap();
	let pool = verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action)
		.await
		.unwrap();
	verily_backend::plant_funded_escrow(&world.rewards, &pool, Address::from_bytes(WALLET));
	let opened = world
		.rewards
		.gateway
		.escrow_snapshot(escrow, vault)
		.await
		.unwrap()
		.escrow
		.unwrap();
	chain.remove(&escrow);
	chain.insert_unfinalized(escrow, opened.clone());
	assert_invalid(confirm("sent").await, "escrowNotFinal");
	assert_invalid(prepare(WALLET).await, "escrowExists");
	assert_invalid(prepare([0x55; 32]).await, "escrowExists");
	assert!(
		!world
			.call(
				&ada.identity,
				GetRewardPool {
					action_id: action_id.clone(),
				},
			)
			.await
			.unwrap()
			.funded
	);

	chain.insert(escrow, opened);
	for _ in 0..2 {
		assert!(confirm("").await.unwrap().funded);
	}
	assert_invalid(prepare([0x55; 32]).await, "rewardTermsLocked");
}

/// Nothing signed for it can lock money any more, so the draft is its creator's
/// again. The version anyone read before is still the one that is stored.
#[tokio::test]
async fn a_draft_whose_funding_lapsed_is_edited_and_funded_like_any_other() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let draft = rewarded_draft("Declined, then changed");
	let id = world
		.call(&ada.identity, save_draft(draft))
		.await
		.unwrap()
		.id;
	let original = reload(&world, &ada, &id).await;
	let prepare = async |revision, wallet: [u8; 32]| {
		let request = PrepareRewardFunding {
			action_id: id.clone(),
			creator_wallet: Address::from_bytes(wallet).to_string(),
			revision,
		};
		world.call(&ada.identity, request).await
	};
	let check = async || {
		let request = ConfirmRewardFunding {
			action_id: id.clone(),
			funding_signature: String::new(),
		};
		world.call(&ada.identity, request).await
	};
	planted(&world).set_time(1_800_000_000);
	prepare(1, WALLET).await.unwrap();
	planted(&world).set_time(1_800_000_300);
	let free = check().await.unwrap();
	assert_eq!(free.status, "draft");
	assert_eq!(reload(&world, &ada, &id).await, original);

	let mut draft = original.clone();
	draft.reward_amount = "3".to_owned();
	let saved = world.call(&ada.identity, save_draft(draft)).await.unwrap();
	assert_eq!(saved.revision, 2);

	// A second device still waits for the escrow, on the first version. It hears
	// the same, and can neither fund nor save over what it hasn't seen.
	let told = check().await.unwrap();
	assert_eq!((told.status.as_str(), told.funded), ("draft", false));
	assert_conflict(prepare(1, WALLET).await, "revisionConflict");
	let mut stale = original;
	stale.reward_amount = "9".to_owned();
	assert_conflict(
		world.call(&ada.identity, save_draft(stale)).await,
		"revisionConflict",
	);

	let plan = prepare(2, [0x55; 32]).await.unwrap();
	let pool = pool_row(&world, &id).await;
	assert_eq!(pool.escrow_address, Some(plan.escrow_address));
	let waiting = reload(&world, &ada, &id).await;
	assert_eq!(waiting.reward_amount, "3");
	assert_eq!(
		waiting.schedule.unwrap().funding,
		DraftFunding::AwaitingFunding
	);
}

/// Once a wallet has sent, the money may be in escrow. No later change to the
/// draft may keep the server from finding it, or open another escrow.
#[tokio::test]
async fn a_draft_that_moved_on_still_confirms_its_escrow() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let draft = rewarded_draft("Sent, then changed");
	let id = world
		.call(&ada.identity, save_draft(draft))
		.await
		.unwrap()
		.id;
	let prepare = async |revision| {
		let request = PrepareRewardFunding {
			action_id: id.clone(),
			creator_wallet: Address::from_bytes(WALLET).to_string(),
			revision,
		};
		world.call(&ada.identity, request).await
	};
	let confirm = async || {
		let request = ConfirmRewardFunding {
			action_id: id.clone(),
			funding_signature: String::new(),
		};
		world.call(&ada.identity, request).await
	};
	prepare(1).await.unwrap();
	let mut action = ActionRow::query().first(&world.db).await.unwrap().unwrap();
	action.revision += 1;
	action.save(&world.db).await.unwrap();

	let asked = pool_row(&world, &id).await;
	assert_conflict(prepare(1).await, "revisionConflict");
	assert_eq!(pool_row(&world, &id).await, asked);
	assert_invalid(confirm().await, "escrowNotFound");

	let action = Uuid::parse_str(&id).unwrap();
	let pool = verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action)
		.await
		.unwrap();
	verily_backend::plant_funded_escrow(&world.rewards, &pool, Address::from_bytes(WALLET));
	assert!(confirm().await.unwrap().funded);

	// Publishing moves it on too, and an app that was closed asks after that.
	let request = PublishAction {
		action_id: id.clone(),
		revision: 2,
		with_reward: true,
	};
	assert!(world.call(&ada.identity, request).await.unwrap().is_live());
	assert!(confirm().await.unwrap().funded);
}

/// Rewards on Solana, before anything has checked the network.
fn unverified_rewards(run_mode: RunMode, network: &[(&str, &str)]) -> Rewards {
	let arbiter = Address::from_bytes([4; 32]).to_string();
	let mut settings = vec![
		("VERILY_REWARD_ESCROW_MODE", "solana"),
		("VERILY_REWARD_SOLANA_RPC_URL", "https://rpc.example.com"),
		("VERILY_REWARD_ARBITER_ADDRESS", &arbiter),
	];
	settings.extend_from_slice(network);
	let secrets = verily_rewards::config::secrets_from_pairs(settings);
	Rewards::from_secrets(&secrets, run_mode).unwrap()
}

#[tokio::test]
async fn a_creator_can_ask_what_rewards_are_like_before_writing_one() {
	let devnet = [("VERILY_REWARD_CLUSTER", "devnet")];
	let mainnet = [
		("VERILY_REWARD_CLUSTER", "mainnet"),
		("VERILY_REWARD_MAINNET_ENABLED", "true"),
	];
	// Only a test can put the pretend chain on mainnet.
	let mut real = planted_rewards();
	real.cluster = RewardCluster::Mainnet;

	let before = world().await;
	let author = before.person("ada@example.com").await;
	for (rewards, support, answer) in [
		(Rewards::closed().unwrap(), RewardSupport::Off, "off"),
		(
			unverified_rewards(RunMode::Production, &devnet),
			RewardSupport::Off,
			"off",
		),
		(
			unverified_rewards(RunMode::Production, &mainnet),
			RewardSupport::Off,
			"off",
		),
		(planted_rewards(), RewardSupport::TestMoney, "test_money"),
		(real, RewardSupport::RealMoney, "real_money"),
	] {
		let world = build_world(before.db.clone(), rewards);
		let ada = world.person("ada@example.com").await;
		let said = world
			.call(&ada.identity, GetRewardSupport {})
			.await
			.unwrap();
		assert_eq!(said, support);
		// The whole answer is one word, so nothing technical is in it.
		assert_eq!(serde_json::to_value(said).unwrap(), answer);
		assert_unauthorized(world.call(&world.anonymous(), GetRewardSupport {}).await);

		// What it says is what somebody finds who funds a reward here. A server
		// without them saves none, so there it's from when rewards worked.
		let (server, author) = match support {
			RewardSupport::Off => (&before, &author),
			_ => (&world, &ada),
		};
		let draft = save_draft(rewarded_draft("Find the oak"));
		let draft = server.call(&author.identity, draft).await.unwrap();
		let fund = PrepareRewardFunding {
			action_id: draft.id.clone(),
			creator_wallet: Address::from_bytes(WALLET).to_string(),
			revision: draft.revision,
		};
		match (support, world.call(&ada.identity, fund).await) {
			(RewardSupport::Off, Err(leptoskit_rpc::Error::Retry(code))) => {
				assert_eq!(code, "rewardsUnavailable");
			}
			(RewardSupport::TestMoney | RewardSupport::RealMoney, Ok(_)) => {}
			(_, other) => panic!("{support:?}: {other:?}"),
		}
	}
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
		.call(&ada.identity, save_draft(rewarded_draft("Still a draft")))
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
	close_account(&world, &ada, "DELETE ANYWAY").await.unwrap();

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
async fn ending_again_returns_the_transaction_again_and_keeps_the_first_window() {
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

	// The answer was lost, or the wallet's transaction expired unsigned. The
	// escrow still runs, so the creator gets the transaction again, and the
	// window the first call stored stays where it is.
	let again = end_reward(&world, &ada, &action_id).await;
	assert_eq!(again.unsigned_transaction, first.unsigned_transaction);
	assert_eq!(again.expires_at, first.expires_at);
	let stored = pool_row(&world, &action_id).await;
	assert_eq!(stored.expires_at, first.expires_at);
	assert_eq!(stored.refund_after, first.refund_after);

	// Once the escrow has reached its end there is nothing to sign.
	planted(&world).set_time((Utc::now() + Duration::days(365)).timestamp());
	assert_invalid(
		world
			.call(&ada.identity, EndRewardEarly { action_id })
			.await,
		"poolEnded",
	);
}

/// The chain behind the test gateway.
fn planted(world: &World) -> &verily_rewards::PlantedGateway {
	match &world.rewards.gateway {
		verily_rewards::Gateway::Planted(planted) => planted,
		_ => panic!("the test gateway is planted"),
	}
}

/// The three operations a creator takes their money back with, as `who` calls
/// them.
async fn escrow_view(
	world: &World,
	who: &leptoskit_rpc::Identity,
	action: &str,
) -> leptoskit_rpc::Result<RewardEscrowView> {
	let action_id = action.to_owned();
	world.call(who, GetRewardEscrow { action_id }).await
}

async fn prepare_close(
	world: &World,
	who: &leptoskit_rpc::Identity,
	action: &str,
) -> leptoskit_rpc::Result<verily_shared::RewardClosePlan> {
	let action_id = action.to_owned();
	world.call(who, PrepareRewardClose { action_id }).await
}

async fn confirm_close(
	world: &World,
	who: &leptoskit_rpc::Identity,
	action: &str,
) -> leptoskit_rpc::Result<verily_api::RewardPoolStatusView> {
	let action_id = action.to_owned();
	world.call(who, ConfirmRewardClose { action_id }).await
}

#[tokio::test]
async fn only_an_active_creator_reaches_their_escrow() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let (action, _, _) = funded_action(&world, &ada, "Mine to take back").await;
	planted(&world).set_time((Utc::now() + Duration::days(365)).timestamp());

	let nobody = world.anonymous();
	assert_unauthorized(escrow_view(&world, &nobody, &action).await);
	assert_unauthorized(prepare_close(&world, &nobody, &action).await);
	assert_unauthorized(confirm_close(&world, &nobody, &action).await);
	for hers in [action.as_str(), &Uuid::new_v4().to_string()] {
		assert_not_found(escrow_view(&world, &bea.identity, hers).await);
		assert_not_found(prepare_close(&world, &bea.identity, hers).await);
		assert_not_found(confirm_close(&world, &bea.identity, hers).await);
	}
	assert_eq!(pool_row(&world, &action).await.status, "funded");

	close_account(&world, &ada, "DELETE ANYWAY").await.unwrap();
	assert_forbidden(
		escrow_view(&world, &ada.identity, &action).await,
		"accountClosed",
	);
	assert_forbidden(
		prepare_close(&world, &ada.identity, &action).await,
		"accountClosed",
	);
	assert_forbidden(
		confirm_close(&world, &ada.identity, &action).await,
		"accountClosed",
	);
}

async fn close_account(
	world: &World,
	who: &Person,
	confirmation: &str,
) -> leptoskit_rpc::Result<()> {
	let confirmation = confirmation.to_owned();
	world
		.call(&who.identity, CloseAccount { confirmation })
		.await
}

/// Saves a rewarded draft and asks for the transaction that pays for it.
async fn awaiting_action(world: &World, who: &Person, title: &str) -> String {
	let saved = world
		.call(&who.identity, save_draft(rewarded_draft(title)))
		.await
		.unwrap();
	world
		.call(
			&who.identity,
			PrepareRewardFunding {
				action_id: saved.id.clone(),
				creator_wallet: Address::from_bytes(WALLET).to_string(),
				revision: saved.revision,
			},
		)
		.await
		.unwrap();
	assert_eq!(pool_row(world, &saved.id).await.status, "awaitingFunding");
	saved.id
}

#[tokio::test]
async fn an_account_stays_open_until_its_reward_is_out_of_escrow() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let (action, _, escrow) = funded_action(&world, &ada, "Still in escrow").await;
	world
		.call(
			&ada.identity,
			PublishAction {
				action_id: action.clone(),
				revision: 1,
				with_reward: true,
			},
		)
		.await
		.unwrap();

	for status in ["funded", "ended", "unheard-of"] {
		change_pool(&world, &action, |pool| status.clone_into(&mut pool.status)).await;
		assert_conflict(
			close_account(&world, &ada, "DELETE").await,
			"rewardInEscrow",
		);
	}
	// It refused before it changed anything.
	assert!(!detail(&world, &ada, &action).await.paused);

	// Someone else's reward is no reason to stay.
	close_account(&world, &bea, "DELETE").await.unwrap();

	// She takes the money back, and then the account closes.
	change_pool(&world, &action, |pool| "ended".clone_into(&mut pool.status)).await;
	planted(&world).set_time((Utc::now() + Duration::days(365)).timestamp());
	prepare_close(&world, &ada.identity, &action).await.unwrap();
	planted(&world).remove(&escrow);
	assert_conflict(
		close_account(&world, &ada, "DELETE").await,
		"rewardInEscrow",
	);
	confirm_close(&world, &ada.identity, &action).await.unwrap();
	close_account(&world, &ada, "DELETE").await.unwrap();
	assert_forbidden(
		escrow_view(&world, &ada.identity, &action).await,
		"accountClosed",
	);
}

#[tokio::test]
async fn a_reward_never_holds_an_account_for_good() {
	let world = world().await;
	// Nobody was ever asked to pay for a draft.
	let bea = world.person("bea@example.com").await;
	world
		.call(&bea.identity, save_draft(rewarded_draft("Only a draft")))
		.await
		.unwrap();
	close_account(&world, &bea, "DELETE").await.unwrap();

	// The wallet got a transaction, and only its owner knows what became of it.
	let ada = world.person("ada@example.com").await;
	awaiting_action(&world, &ada, "Paid, or not").await;
	assert_conflict(
		close_account(&world, &ada, " DELETE ").await,
		"rewardMayBeInEscrow",
	);
	assert_invalid(
		close_account(&world, &ada, "delete anyway").await,
		"confirmationMismatch",
	);
	close_account(&world, &ada, " DELETE ANYWAY ")
		.await
		.unwrap();

	// Someone who lost the wallet they paid with can still leave.
	let dan = world.person("dan@example.com").await;
	for status in ["funded", "ended", "unheard-of"] {
		let cleo = world.person(&format!("{status}@example.com")).await;
		let action = live_action(&world, &cleo, vec![ProofKind::Photo]).await;
		change_pool(&world, &action, |pool| status.clone_into(&mut pool.status)).await;
		assert_conflict(
			close_account(&world, &cleo, "DELETE").await,
			"rewardInEscrow",
		);
		close_account(&world, &cleo, "DELETE ANYWAY").await.unwrap();
		assert_forbidden(
			escrow_view(&world, &cleo.identity, &action).await,
			"accountClosed",
		);
		// The escrow is still there, and nobody new starts on the action.
		assert_eq!(pool_row(&world, &action).await.status, status);
		assert!(detail(&world, &dan, &action).await.paused);
	}
}

/// The words a creator reads before they give up the money promise this.
#[tokio::test]
async fn people_still_get_what_they_earned_after_the_creator_has_left() {
	for held in [false, true] {
		let mut rewards = planted_rewards();
		if held {
			// Every payout waits for a person.
			rewards.review_threshold_atoms = 1;
		}
		let world = world_with(rewards).await;
		let ada = world.person("ada@example.com").await;
		let bea = world.person("bea@example.com").await;
		let rex = world.person("rex@example.com").await;
		world.grant_reviewer(&rex).await;
		let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
		let (attempt, proofs) = start(&world, &bea, &action).await;
		send(&world, &bea, &attempt, &proofs[0]).await;
		complete(&world, &bea, &attempt).await;
		decide_all(&world, &rex, true).await;
		assert_outcome(&world, &attempt, "won").await;
		if held {
			// As it is when no person had to decide the proof itself.
			let mut payout = payouts(&world, &attempt).await.remove(0);
			"heldForReview".clone_into(&mut payout.status);
			payout.person_accepted_by = None;
			payout.person_accepted_at = None;
			payout
				.save(&world.db.system("hold a payout in a test"))
				.await
				.unwrap();
		}

		close_account(&world, &ada, "DELETE ANYWAY").await.unwrap();

		if held {
			decide_all(&world, &rex, true).await;
		}
		link_wallet(&world, &bea).await;
		assert_ne!(payouts(&world, &attempt).await[0].status, "releasing");
		run_payout_recovery_sweep(&world.db, &world.backend)
			.await
			.unwrap();
		// As far as a chain without a signer can take it.
		assert_eq!(payouts(&world, &attempt).await[0].status, "releasing");
	}
}

#[tokio::test]
async fn an_unfunded_reward_has_no_escrow_to_take_back() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let nothing = RewardAmount {
		atoms: 0,
		label: "0 USDC".to_owned(),
	};
	// Most actions have no reward at all. That is an answer, not a failure.
	for (reward_amount, refusal) in [("2.5", "poolNotFunded"), ("", "poolNotFound")] {
		let saved = world
			.call(
				&ada.identity,
				SaveAction {
					draft: DraftInput {
						reward_amount: reward_amount.to_owned(),
						..rewarded_draft("Still a draft")
					},
					new_id: None,
				},
			)
			.await
			.unwrap();
		assert_eq!(
			escrow_view(&world, &ada.identity, &saved.id).await.unwrap(),
			RewardEscrowView {
				stage: RewardEscrowStage::NotFunded,
				in_escrow: nothing.clone(),
				owed: nothing.clone(),
				returning: nothing.clone(),
				returnable_from_unix: None,
				creator_wallet: None,
				mismatch: None,
			}
		);
		assert_not_found(escrow_view(&world, &bea.identity, &saved.id).await);
		assert_invalid(
			prepare_close(&world, &ada.identity, &saved.id).await,
			refusal,
		);
		assert_invalid(
			confirm_close(&world, &ada.identity, &saved.id).await,
			refusal,
		);
	}
}

/// The wallet opened an escrow that isn't the one the reward needs. Its creator
/// sees what's in it and gets it back, and the draft is theirs again.
#[tokio::test]
async fn an_escrow_that_does_not_match_is_ended_and_taken_back_from_the_draft() {
	const DAY: i64 = 86_400;
	for other_token in [false, true] {
		let world = world().await;
		let ada = world.person("ada@example.com").await;
		let bea = world.person("bea@example.com").await;
		let saved = world
			.call(
				&ada.identity,
				save_draft(rewarded_draft("Funded by mistake")),
			)
			.await
			.unwrap();
		let id = saved.id;
		let prepare = async |revision| {
			let request = PrepareRewardFunding {
				action_id: id.clone(),
				creator_wallet: Address::from_bytes(WALLET).to_string(),
				revision,
			};
			world.call(&ada.identity, request).await
		};
		let check = async || {
			let request = ConfirmRewardFunding {
				action_id: id.clone(),
				funding_signature: String::new(),
			};
			world.call(&ada.identity, request).await
		};
		let end = async |who: &Person| {
			let action_id = id.clone();
			world
				.call(&who.identity, EndMismatchedEscrow { action_id })
				.await
		};
		let now = Utc::now().timestamp();
		planted(&world).set_time(now);
		prepare(1).await.unwrap();

		// 2 USDC for each instead of 2.5, and refunds after another delay.
		let action = Uuid::parse_str(&id).unwrap();
		let mut wrong = verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action)
			.await
			.unwrap();
		wrong.amount_per_payout = 2_000_000;
		wrong.expires_at += Duration::days(100);
		wrong.refund_after = wrong.expires_at + Duration::days(4);
		let escrow: Address = wrong.escrow_address.clone().unwrap().parse().unwrap();
		let wallet = Address::from_bytes(WALLET);
		verily_backend::plant_funded_escrow(&world.rewards, &wrong, wallet);
		if other_token {
			hold_another_token(&world, escrow).await;
		}
		let stored = format!("{:?}", pool_row(&world, &id).await);
		assert_invalid(check().await, "escrowMismatch");

		let atoms = 2_000_000 * wrong.max_payouts;
		let label = |atoms: i64| {
			if other_token {
				String::new()
			} else {
				format!("{} USDC", atoms / 1_000_000)
			}
		};
		let amount = |atoms| RewardAmount {
			atoms,
			label: label(atoms),
		};
		let running = RewardEscrowView {
			stage: RewardEscrowStage::Running,
			in_escrow: amount(atoms),
			owed: amount(0),
			returning: amount(atoms),
			returnable_from_unix: Some(wrong.refund_after.timestamp()),
			creator_wallet: Some(wallet.to_string()),
			mismatch: Some(RewardEscrowMismatch {
				other_token,
				refund_delay_days: 4,
			}),
		};
		let view = async || escrow_view(&world, &ada.identity, &id).await.unwrap();
		assert_eq!(view().await, running);
		assert_not_found(escrow_view(&world, &bea.identity, &id).await);
		assert_not_found(end(&bea).await);
		assert_not_found(prepare_close(&world, &bea.identity, &id).await);

		// Apps from before the draft had these steps ask for this. It means a
		// reward that was funded, so it still ends nothing here.
		let as_a_reward = EndRewardEarly {
			action_id: id.clone(),
		};
		assert_invalid(world.call(&ada.identity, as_a_reward).await, "poolEnded");
		assert_eq!(view().await, running);

		let plan = end(&ada).await.unwrap();
		assert_eq!(plan.expires_at.timestamp(), now);
		assert_eq!(plan.refund_after.timestamp(), now + 4 * DAY);
		assert_invalid(
			prepare_close(&world, &ada.identity, &id).await,
			"escrowStillOpen",
		);
		// The program ended it. The planted chain is told so by hand.
		wrong.expires_at = plan.expires_at;
		wrong.refund_after = plan.refund_after;
		verily_backend::plant_funded_escrow(&world.rewards, &wrong, wallet);
		if other_token {
			hold_another_token(&world, escrow).await;
		}
		assert_eq!(
			view().await,
			RewardEscrowView {
				stage: RewardEscrowStage::Ended,
				returnable_from_unix: Some(now + 4 * DAY),
				..running.clone()
			}
		);
		assert_invalid(end(&ada).await, "poolEnded");

		planted(&world).set_time(now + 4 * DAY);
		assert_eq!(
			view().await,
			RewardEscrowView {
				stage: RewardEscrowStage::Returnable,
				returnable_from_unix: None,
				..running
			}
		);
		let plan = prepare_close(&world, &ada.identity, &id).await.unwrap();
		assert_eq!(plan.amount, atoms);
		assert_eq!(format!("{:?}", pool_row(&world, &id).await), stored);
		assert_invalid(check().await, "escrowMismatch");
		let waiting = reload(&world, &ada, &id).await.schedule.unwrap();
		assert_eq!(waiting.funding, DraftFunding::AwaitingFunding);

		// The chain shows the close, whoever asks first.
		planted(&world).remove(&escrow);
		assert_eq!(check().await.unwrap().status, "draft");
		assert_eq!(check().await.unwrap().status, "draft");
		assert_eq!(view().await.stage, RewardEscrowStage::NotFunded);
		let mut draft = reload(&world, &ada, &id).await;
		draft.reward_amount = "3".to_owned();
		let saved = world.call(&ada.identity, save_draft(draft)).await.unwrap();
		prepare(saved.revision).await.unwrap();
		let pool = verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action)
			.await
			.unwrap();
		verily_backend::plant_funded_escrow(&world.rewards, &pool, wallet);
		assert!(check().await.unwrap().funded);
		assert_eq!(view().await.mismatch, None);
	}
}

/// The creator's page showed an escrow that didn't match. Before their wallet
/// signs, the server finds that it matches after all.
#[tokio::test]
async fn a_reward_that_was_funded_meanwhile_is_not_ended_from_the_draft() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let saved = world
		.call(
			&ada.identity,
			save_draft(rewarded_draft("Funded in the end")),
		)
		.await
		.unwrap();
	let action_id = saved.id;
	let request = PrepareRewardFunding {
		action_id: action_id.clone(),
		creator_wallet: Address::from_bytes(WALLET).to_string(),
		revision: 1,
	};
	world.call(&ada.identity, request).await.unwrap();
	let action = Uuid::parse_str(&action_id).unwrap();
	let pool = verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action)
		.await
		.unwrap();
	let mut wrong = pool.clone();
	wrong.amount_per_payout = 2_000_000;
	let wallet = Address::from_bytes(WALLET);
	verily_backend::plant_funded_escrow(&world.rewards, &wrong, wallet);
	let view = async || {
		escrow_view(&world, &ada.identity, &action_id)
			.await
			.unwrap()
	};
	assert!(view().await.mismatch.is_some());

	verily_backend::plant_funded_escrow(&world.rewards, &pool, wallet);
	let request = ConfirmRewardFunding {
		action_id: action_id.clone(),
		funding_signature: String::new(),
	};
	assert!(world.call(&ada.identity, request).await.unwrap().funded);
	let funded = format!("{:?}", pool_row(&world, &action_id).await);
	let from_the_draft = EndMismatchedEscrow {
		action_id: action_id.clone(),
	};
	assert_invalid(world.call(&ada.identity, from_the_draft).await, "poolEnded");
	assert_eq!(format!("{:?}", pool_row(&world, &action_id).await), funded);
	let now = view().await;
	assert_eq!(
		(now.stage, now.mismatch),
		(RewardEscrowStage::Running, None)
	);
}

/// Makes the escrow planted at `escrow` hold the same atoms of another token.
async fn hold_another_token(world: &World, escrow: Address) {
	let mint = Address::from_bytes([9; 32]);
	let vault = |mint| {
		solana_kit_associated_token_account::AssociatedTokenSeeds {
			owner: escrow,
			token_program: solana_kit_associated_token_account::TOKEN_PROGRAM,
			mint,
		}
		.find()
		.unwrap()
		.address()
	};
	let snapshot = world
		.rewards
		.gateway
		.escrow_snapshot(escrow, vault(world.rewards.mint_address()))
		.await
		.unwrap();
	let mut account = snapshot.escrow.unwrap();
	let mut decoded = verily_rewards::decide::decode_escrow(&account.data).unwrap();
	decoded.mint = mint;
	decoded.vault = vault(mint);
	account.data = verily_rewards::decide::encode_escrow(&decoded).to_vec();
	planted(world).insert(escrow, account);
	let mut tokens = snapshot.vault.unwrap();
	tokens.data[..32].copy_from_slice(mint.as_bytes());
	planted(world).insert(decoded.vault, tokens);
}

/// The creator's list offers the way to a reward by this, and closing an
/// account sends people there.
#[tokio::test]
async fn the_creators_list_marks_a_reward_until_its_money_is_back() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let marked = async |action: &str| {
		world
			.call(&ada.identity, ListMyActions {})
			.await
			.unwrap()
			.into_iter()
			.find(|row| row.id == action)
			.unwrap()
			.has_escrow
	};
	for reward_amount in ["2.5", ""] {
		let draft = DraftInput {
			reward_amount: reward_amount.to_owned(),
			..rewarded_draft("Never funded")
		};
		let saved = world.call(&ada.identity, save_draft(draft)).await.unwrap();
		assert!(!marked(&saved.id).await);
	}
	// Its page has nothing to show before the server has seen the money.
	let waiting = awaiting_action(&world, &ada, "Maybe paid").await;
	assert!(!marked(&waiting).await);

	let (never_live, _, _) = funded_action(&world, &ada, "Never published").await;
	let live = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	for action in [&never_live, &live] {
		assert!(marked(action).await);
		// Its dates pass, and nobody has ended it.
		change_pool(&world, action, |pool| {
			pool.expires_at = Utc::now() - Duration::days(2);
			pool.refund_after = Utc::now() - Duration::days(1);
		})
		.await;
		assert_eq!(
			reward_state(&world, &ada, action).await,
			(false, false),
			"no longer on offer"
		);
		assert!(marked(action).await);
		change_pool(&world, action, |pool| "ended".clone_into(&mut pool.status)).await;
		assert!(marked(action).await);
	}
	for (status, has_escrow) in [("ended", true), ("closed", false)] {
		change_pool(&world, &live, |pool| status.clone_into(&mut pool.status)).await;
		assert_eq!(marked(&live).await, has_escrow);
		let paused = world
			.call(
				&ada.identity,
				PauseAction {
					action_id: live.clone(),
					paused: true,
				},
			)
			.await
			.unwrap();
		assert_eq!(paused.has_escrow, has_escrow);
	}
	change_pool(&world, &never_live, |pool| {
		"closed".clone_into(&mut pool.status);
	})
	.await;
	assert!(!marked(&never_live).await);
}

#[tokio::test]
async fn a_creator_takes_back_what_nobody_earned() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let cal = world.person("cal@example.com").await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	let pool = pool_row(&world, &action).await;
	let refund = pool.refund_after.timestamp();
	// Bea won one and never linked a wallet.
	let attempt = Uuid::new_v4();
	verily_rewards::store::reserve_payout(
		&world.db.system("plant a reservation"),
		&world.rewards,
		pool.chain_pool_id,
		attempt,
		bea.account().uuid(),
		Utc::now(),
	)
	.await
	.unwrap();

	// Until she takes the rest back, people are offered one of the other nine.
	let listed = async || {
		let cards = world
			.call(
				&cal.identity,
				ListAvailableActions {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				},
			)
			.await
			.unwrap();
		assert_eq!(cards.len(), 1);
		cards[0].reward_label.clone()
	};
	let one_of_ten = Some(PayoutsTaken {
		taken: 1,
		total: 10,
	});
	assert_eq!(listed().await, "2.5 USDC");
	let offered = detail(&world, &bea, &action).await;
	assert!(offered.rewarded && offered.funded);
	assert_eq!(offered.payouts_remaining, Some(9));
	let hers = detail(&world, &ada, &action).await.uptake.unwrap();
	assert_eq!(hers.payouts, one_of_ten);

	let running = escrow_view(&world, &ada.identity, &action).await.unwrap();
	assert_eq!(running.stage, RewardEscrowStage::Running);
	assert_eq!(
		(running.in_escrow.atoms, running.in_escrow.label.as_str()),
		(25_000_000, "25 USDC")
	);
	assert_eq!(
		(running.owed.atoms, running.owed.label.as_str()),
		(2_500_000, "2.5 USDC")
	);
	assert_eq!(
		(running.returning.atoms, running.returning.label.as_str()),
		(22_500_000, "22.5 USDC")
	);
	assert_eq!(running.returnable_from_unix, Some(refund));
	assert_eq!(
		running.creator_wallet,
		Some(Address::from_bytes(WALLET).to_string())
	);
	planted(&world).set_time(refund - 1);
	assert_invalid(
		prepare_close(&world, &ada.identity, &action).await,
		"escrowStillOpen",
	);

	planted(&world).set_time(refund);
	let returnable = escrow_view(&world, &ada.identity, &action).await.unwrap();
	assert_eq!(returnable.stage, RewardEscrowStage::Returnable);
	assert_eq!(returnable.returning.atoms, 25_000_000);
	assert_eq!(returnable.owed.atoms, 0);
	assert_eq!(returnable.returnable_from_unix, None);
	let plan = prepare_close(&world, &ada.identity, &action).await.unwrap();
	assert_eq!(plan.pool_id, pool.chain_pool_id);
	assert_eq!(plan.amount, 25_000_000);
	let tx = Transaction::decode(&STANDARD.decode(&plan.unsigned_transaction).unwrap()).unwrap();
	assert_eq!(
		tx.message().signers(),
		core::slice::from_ref(&Address::from_bytes(WALLET))
	);
	assert!(tx.signatures().iter().all(Option::is_none));

	// She says she signed. The chain does not.
	assert_invalid(
		confirm_close(&world, &ada.identity, &action).await,
		"escrowNotClosed",
	);
	let escrow: Address = pool.escrow_address.unwrap().parse().unwrap();
	planted(&world).remove_unfinalized(escrow);
	assert_invalid(
		confirm_close(&world, &ada.identity, &action).await,
		"escrowNotClosed",
	);
	planted(&world).remove(&escrow);
	planted(&world).answer_only(Some(0));
	match confirm_close(&world, &ada.identity, &action).await {
		Err(leptoskit_rpc::Error::Retry(code)) => assert_eq!(code, "rewardsUnavailable"),
		other => panic!("expected Retry(rewardsUnavailable), got {other:?}"),
	}
	assert_eq!(pool_row(&world, &action).await.status, "funded");
	planted(&world).answer_only(None);
	assert_eq!(
		escrow_view(&world, &ada.identity, &action)
			.await
			.unwrap()
			.stage,
		RewardEscrowStage::ClosedOnChain
	);
	// A page from before the close still has the button that ends the reward.
	let end = EndRewardEarly {
		action_id: action.clone(),
	};
	assert_invalid(world.call(&ada.identity, end).await, "escrowClosed");
	assert_eq!(pool_row(&world, &action).await.status, "funded");
	let closed = confirm_close(&world, &ada.identity, &action).await.unwrap();
	assert_eq!(closed.status, "closed");
	assert!(!closed.funded);
	assert_eq!(
		confirm_close(&world, &ada.identity, &action).await.unwrap(),
		closed
	);
	assert_invalid(
		prepare_close(&world, &ada.identity, &action).await,
		"escrowClosed",
	);
	assert_invalid(
		world
			.call(
				&ada.identity,
				EndRewardEarly {
					action_id: action.clone(),
				},
			)
			.await,
		"poolEnded",
	);

	// The sweep leaves the payout alone, and Bea is told it will not come.
	run_payout_recovery_sweep(&world.db, &world.backend)
		.await
		.unwrap();
	assert_eq!(
		payouts(&world, &attempt.to_string()).await[0].status,
		"expired"
	);
	let told = world.call(&bea.identity, ListMyPayouts {}).await.unwrap();
	assert_eq!(told.len(), 1);
	assert_eq!(told[0].status, verily_api::PayoutStatus::Expired);

	// The action is still there to do and to pause, and offers no reward.
	for paused in [true, false] {
		world
			.call(
				&ada.identity,
				PauseAction {
					action_id: action.clone(),
					paused,
				},
			)
			.await
			.unwrap();
	}
	for viewer in [&ada, &bea] {
		let seen = detail(&world, viewer, &action).await;
		assert_eq!(seen.reward_label, "");
		assert!(!seen.rewarded && !seen.funded);
		assert_eq!(seen.payouts_remaining, None);
	}
	assert_eq!(listed().await, "");
	// She still reads how many were taken, which is not all of them.
	let hers = detail(&world, &ada, &action).await.uptake.unwrap();
	assert_eq!(hers.payouts, one_of_ten);
}

fn scheduled_reward() -> DraftSchedule {
	let today = Utc::now()
		.date_naive()
		.and_hms_opt(12, 30, 0)
		.unwrap()
		.and_utc();
	DraftSchedule {
		recurrence: DraftRecurrence::Daily,
		time_zone: "Asia/Kathmandu".to_owned(),
		opens_at: Some((today + Duration::days(1)).to_rfc3339()),
		closes_at: Some((today + Duration::days(7)).to_rfc3339()),
		max_verified_completions: Some(42),
		max_payouts: 20,
		max_wins_per_account: 4,
		expires_at: Some((today + Duration::days(8)).to_rfc3339()),
		refund_delay_days: 9,
		funding: DraftFunding::Editable,
	}
}

async fn reload(world: &World, who: &Person, id: &str) -> DraftInput {
	world
		.call(
			&who.identity,
			GetDraft {
				action_id: id.to_owned(),
			},
		)
		.await
		.unwrap()
}

#[tokio::test]
async fn schedules_round_trip_on_create_edit_and_legacy_saves() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let mut draft = rewarded_draft("Daily oak walk");
	let initial = scheduled_reward();
	draft.schedule = Some(initial.clone());
	let saved = world.call(&ada.identity, save_draft(draft)).await.unwrap();
	let mut older = reload(&world, &ada, &saved.id).await;
	assert_eq!(older.schedule.as_ref(), Some(&initial));
	older.title = "A shorter walk".to_owned();
	older.schedule = None;
	world.call(&ada.identity, save_draft(older)).await.unwrap();
	let mut edited = reload(&world, &ada, &saved.id).await;
	assert_eq!(edited.schedule.as_ref(), Some(&initial));
	assert_eq!(edited.reward_amount, "2.5");

	let terms = DraftSchedule {
		max_payouts: 5,
		refund_delay_days: 30,
		expires_at: Some(
			(Utc::now() + Duration::days(20))
				.date_naive()
				.and_hms_opt(23, 59, 0)
				.unwrap()
				.and_utc()
				.to_rfc3339(),
		),
		..DraftSchedule::default()
	};
	edited.schedule = Some(terms.clone());
	world.call(&ada.identity, save_draft(edited)).await.unwrap();
	let mut draft = reload(&world, &ada, &saved.id).await;
	assert_eq!(draft.schedule.as_ref(), Some(&terms));
	let plan = world
		.call(
			&ada.identity,
			PrepareRewardFunding {
				action_id: draft.id.clone().unwrap(),
				creator_wallet: Address::from_bytes(WALLET).to_string(),
				revision: draft.revision.unwrap(),
			},
		)
		.await
		.unwrap();
	assert_eq!(plan.max_payouts, terms.max_payouts);
	assert_eq!(plan.refund_delay_seconds, terms.refund_delay_days * 86_400);
	assert_eq!(
		plan.expires_at_unix,
		terms
			.expires_at
			.unwrap()
			.parse::<verily_shared::Timestamp>()
			.unwrap()
			.timestamp()
	);
	let id = draft.id.clone().unwrap();
	draft.reward_amount.clear();
	assert_invalid(
		world.call(&ada.identity, save_draft(draft)).await,
		"rewardTermsLocked",
	);
	let pending = reload(&world, &ada, &id).await;
	assert_eq!(
		pending.schedule.unwrap().funding,
		DraftFunding::AwaitingFunding
	);
	assert_eq!(pending.reward_amount, "2.5");
}

#[tokio::test]
async fn invalid_schedule_edits_leave_the_draft_intact() {
	type Edit = fn(&mut DraftSchedule);
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let mut draft = rewarded_draft("An oak a day");
	draft.schedule = Some(scheduled_reward());
	let saved = world.call(&ada.identity, save_draft(draft)).await.unwrap();
	let original = reload(&world, &ada, &saved.id).await;
	let invalid: &[(&str, Edit)] = &[
		("invalidTimeZone", |s| {
			s.time_zone = "Mars/Olympus".to_owned();
		}),
		("invalidCapacity", |s| s.max_verified_completions = Some(0)),
		("invalidScheduleDate", |s| {
			s.opens_at = Some("2030-02-30".to_owned());
		}),
		("invalidActionWindow", |s| {
			s.closes_at.clone_from(&s.opens_at);
		}),
		("invalidScheduleDate", |s| s.expires_at = None),
		("rewardEndsBeforeOpening", |s| {
			s.closes_at = None;
			s.opens_at.clone_from(&s.expires_at);
		}),
		("rewardAfterClosing", |s| {
			s.opens_at = None;
			s.closes_at = Some(Utc::now().to_rfc3339());
		}),
		("invalidRequest", |s| {
			s.expires_at = Some(Utc::now().to_rfc3339());
		}),
		("invalidRequest", |s| {
			s.expires_at = Some((Utc::now() + Duration::days(366)).to_rfc3339());
		}),
		("invalidRequest", |s| s.max_payouts = 2049),
		("invalidRequest", |s| s.max_wins_per_account = 21),
		("invalidRequest", |s| s.max_wins_per_account = 0),
		("invalidRequest", |s| s.refund_delay_days = 2),
		("invalidRequest", |s| s.refund_delay_days = 31),
	];
	for &(code, edit) in invalid {
		let mut draft = original.clone();
		edit(draft.schedule.as_mut().unwrap());
		assert_invalid(world.call(&ada.identity, save_draft(draft)).await, code);
	}
	assert_eq!(reload(&world, &ada, &saved.id).await, original);
}

#[tokio::test]
async fn a_forged_editable_state_cannot_change_a_funded_pool() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let (id, _, _) = funded_action(&world, &ada, "A funded walk").await;
	let original = reload(&world, &ada, &id).await;
	assert_eq!(
		original.schedule.as_ref().unwrap().funding,
		DraftFunding::Locked
	);
	let mut draft = original.clone();
	draft.schedule = Some(scheduled_reward());
	assert_invalid(
		world.call(&ada.identity, save_draft(draft)).await,
		"rewardTermsLocked",
	);
	assert_eq!(reload(&world, &ada, &id).await, original);
}

#[tokio::test]
async fn a_draft_confirmed_with_a_reward_never_goes_live_without_it() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	for early in [true, false] {
		let (id, ..) = funded_action(&world, &ada, "Find the oak").await;
		let publish = async |with_reward| {
			let request = PublishAction {
				action_id: id.clone(),
				revision: 1,
				with_reward,
			};
			world.call(&ada.identity, request).await
		};
		let shown = reload(&world, &ada, &id).await;
		assert_eq!(shown.schedule.unwrap().funding, DraftFunding::Locked);
		// She confirmed an action that pays nothing, and this one would pay.
		assert_conflict(publish(false).await, "revisionConflict");

		if early {
			end_reward(&world, &ada, &id).await;
		} else {
			change_pool(&world, &id, |pool| {
				pool.expires_at = Utc::now() - Duration::seconds(1);
			})
			.await;
		}
		assert_invalid(publish(true).await, "poolEnded");
		let refused = reload(&world, &ada, &id).await;
		assert_eq!(refused.status, DraftStatus::Draft);
		assert_eq!(refused.revision, Some(1));
		assert_eq!(refused.schedule.unwrap().funding, DraftFunding::Ended);
		assert_eq!(listed(&world, &ada, &id).await.blocked_by, None);

		// She knows now, and may still want the action. Once it's live, its
		// reward is no news to a repeated request.
		for with_reward in [false, true] {
			let live = publish(with_reward).await.unwrap();
			assert!(live.is_live());
			assert!(!live.rewarded && !live.funded);
		}
		// Pausing and resuming asks nothing about a reward that has ended.
		for (paused, status) in [(true, DraftStatus::Paused), (false, DraftStatus::Live)] {
			let action_id = id.clone();
			let request = PauseAction { action_id, paused };
			world.call(&ada.identity, request).await.unwrap();
			assert_eq!(reload(&world, &ada, &id).await.status, status);
		}
	}
}

/// Moves when `action` opens, as a save did before Verily refused such dates.
async fn open_at(world: &World, action: &str, opens_at: chrono::DateTime<Utc>) {
	let action = leptoskit_db::Id::<ActionRow>::from_uuid(Uuid::parse_str(action).unwrap());
	ActionRow::update()
		.filter(|row| row.id.eq(action))
		.set(|row| row.opens_at, Some(opens_at))
		.run(&world.db.system("move an opening in a test"))
		.await
		.unwrap();
}

/// Closes `action` now, as if that was the date it was saved with.
async fn close_now(world: &World, action: &str) {
	let action = leptoskit_db::Id::<ActionRow>::from_uuid(Uuid::parse_str(action).unwrap());
	ActionRow::update()
		.filter(|row| row.id.eq(action))
		.set(|row| row.closes_at, Some(Utc::now()))
		.run(&world.db.system("close an action in a test"))
		.await
		.unwrap();
}

/// Nobody could be paid, so no money may be locked for it or promised. What was
/// locked before is still its creator's to take back.
#[tokio::test]
async fn a_reward_that_is_over_when_its_action_opens_is_neither_funded_nor_published() {
	const REFUSED: &str = "rewardEndsBeforeOpening";
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let unfunded = world
		.call(&ada.identity, save_draft(rewarded_draft("Not funded")))
		.await
		.unwrap()
		.id;
	let (funded, ..) = funded_action(&world, &ada, "Funded").await;
	let live = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	for action in [&unfunded, &funded, &live] {
		let end = pool_row(&world, action).await.expires_at;
		open_at(&world, action, end).await;
	}

	let prepare = PrepareRewardFunding {
		action_id: unfunded.clone(),
		creator_wallet: Address::from_bytes(WALLET).to_string(),
		revision: 1,
	};
	assert_invalid(world.call(&ada.identity, prepare).await, REFUSED);
	assert_eq!(pool_row(&world, &unfunded).await.escrow_address, None);

	let publish = async |with_reward| {
		let request = PublishAction {
			action_id: funded.clone(),
			revision: 1,
			with_reward,
		};
		world.call(&ada.identity, request).await
	};
	for with_reward in [true, false] {
		assert_invalid(publish(with_reward).await, REFUSED);
	}
	let refused = reload(&world, &ada, &funded).await;
	assert_eq!(refused.status, DraftStatus::Draft);
	assert_eq!(refused.schedule.unwrap().funding, DraftFunding::Locked);
	end_reward(&world, &ada, &funded).await;
	let outcome = publish(false).await.unwrap();
	assert!(outcome.is_live() && !outcome.rewarded);

	for (paused, status) in [(true, DraftStatus::Paused), (false, DraftStatus::Live)] {
		let action_id = live.clone();
		let request = PauseAction { action_id, paused };
		world.call(&ada.identity, request).await.unwrap();
		assert_eq!(reload(&world, &ada, &live).await.status, status);
	}
	end_reward(&world, &ada, &live).await;
}

/// It was saved in time and has closed since. A funded draft can't get another
/// closing date, so what's left is to take the money back and start over.
#[tokio::test]
async fn a_reward_for_an_action_that_has_closed_is_neither_funded_nor_published() {
	const REFUSED: &str = "rewardAfterClosing";
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let unfunded = world
		.call(&ada.identity, save_draft(rewarded_draft("Not funded")))
		.await
		.unwrap()
		.id;
	let (funded, ..) = funded_action(&world, &ada, "Funded").await;
	let live = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	for action in [&unfunded, &funded, &live] {
		close_now(&world, action).await;
	}

	let prepare = PrepareRewardFunding {
		action_id: unfunded.clone(),
		creator_wallet: Address::from_bytes(WALLET).to_string(),
		revision: 1,
	};
	assert_invalid(world.call(&ada.identity, prepare).await, REFUSED);
	let pool = pool_row(&world, &unfunded).await;
	assert_eq!((pool.status.as_str(), pool.escrow_address), ("draft", None));

	let publish = async |with_reward| {
		let request = PublishAction {
			action_id: funded.clone(),
			revision: 1,
			with_reward,
		};
		world.call(&ada.identity, request).await
	};
	let refuse = async |code: &str| {
		let before = stored(&world, &funded).await;
		for with_reward in [true, false] {
			assert_invalid(publish(with_reward).await, code);
		}
		assert_eq!(stored(&world, &funded).await, before);
	};
	refuse(REFUSED).await;
	let reopen = async || {
		let mut later = reload(&world, &ada, &funded).await;
		let week = Some((Utc::now() + Duration::days(7)).to_rfc3339());
		let schedule = later.schedule.as_mut().unwrap();
		(schedule.closes_at, schedule.expires_at) = (week.clone(), week);
		assert_invalid(
			world.call(&ada.identity, save_draft(later)).await,
			"rewardTermsLocked",
		);
	};
	let refused = reload(&world, &ada, &funded).await;
	assert_eq!(refused.status, DraftStatus::Draft);
	assert_eq!(refused.schedule.unwrap().funding, DraftFunding::Locked);
	reopen().await;
	end_reward(&world, &ada, &funded).await;
	reopen().await;

	// It would only go live as something that's over, also without its reward.
	refuse("poolEnded").await;
	change_pool(&world, &funded, |pool| {
		"closed".clone_into(&mut pool.status);
	})
	.await;
	refuse("poolEnded").await;
	let mut again = rewarded_draft("Once more");
	let closes = |at: chrono::DateTime<Utc>| {
		Some(DraftSchedule {
			opens_at: None,
			closes_at: Some(at.to_rfc3339()),
			..scheduled_reward()
		})
	};
	again.schedule = closes(Utc::now() - Duration::days(1));
	assert_invalid(
		world.call(&ada.identity, save_draft(again.clone())).await,
		REFUSED,
	);
	again.schedule = closes(Utc::now() + Duration::minutes(20));
	world.call(&ada.identity, save_draft(again)).await.unwrap();

	for (paused, status) in [(true, DraftStatus::Paused), (false, DraftStatus::Live)] {
		let action_id = live.clone();
		let request = PauseAction { action_id, paused };
		world.call(&ada.identity, request).await.unwrap();
		assert_eq!(reload(&world, &ada, &live).await.status, status);
	}
	end_reward(&world, &ada, &live).await;
}

/// Every other draft can still get a later date or go live, and what was
/// published says itself that it's over.
#[tokio::test]
async fn a_creators_list_marks_only_a_funded_draft_that_has_closed() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let row = async |action: &str| {
		let rows = world.call(&ada.identity, ListMyActions {}).await.unwrap();
		rows.into_iter().find(|row| row.id == action).unwrap()
	};
	let unpaid = DraftInput {
		reward_amount: String::new(),
		..rewarded_draft("Not paid")
	};
	let unpaid = world.call(&ada.identity, save_draft(unpaid)).await.unwrap();
	let unfunded = world
		.call(&ada.identity, save_draft(rewarded_draft("Not funded")))
		.await
		.unwrap();
	let waiting = awaiting_action(&world, &ada, "Maybe funded").await;
	let live = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	for (action, block) in [
		(&unpaid.id, Some(DraftBlock::Closed)),
		(&unfunded.id, Some(DraftBlock::Closed)),
		(&waiting, Some(DraftBlock::FundingUnsettled)),
		(&live, None),
	] {
		assert_eq!(row(action).await.blocked_by, None);
		close_now(&world, action).await;
		let row = row(action).await;
		assert!(!row.closed_for_good);
		assert_eq!(row.blocked_by, block, "{}", row.title);
	}
	// Without its reward this one can still go live.
	let (late, ..) = funded_action(&world, &ada, "Opens too late").await;
	open_at(&world, &late, pool_row(&world, &late).await.expires_at).await;
	assert!(!row(&late).await.closed_for_good);

	let (funded, ..) = funded_action(&world, &ada, "Funded").await;
	let marks = async || {
		let row = row(&funded).await;
		(row.closed_for_good, row.blocked_by)
	};
	assert_eq!(marks().await, (false, None));
	close_now(&world, &funded).await;
	assert_eq!(marks().await, (true, Some(DraftBlock::Closed)));
	let refused = publish_draft(&world, &ada, &funded, true).await;
	assert_invalid(refused, "rewardAfterClosing");
	// Its dates stay fixed, whatever became of the reward since.
	end_reward(&world, &ada, &funded).await;
	assert_eq!(marks().await, (true, Some(DraftBlock::Closed)));
	change_pool(&world, &funded, |pool| {
		"closed".clone_into(&mut pool.status);
	})
	.await;
	let back = row(&funded).await;
	assert_eq!((back.closed_for_good, back.has_escrow), (true, false));
	assert_eq!(back.blocked_by, Some(DraftBlock::Closed));
	assert_eq!(back.availability, Some(ActionAvailability::Draft));
}

/// The action `id` as its creator's list has it.
async fn listed(world: &World, creator: &Person, id: &str) -> DraftRow {
	let rows = world.call(&creator.identity, ListMyActions {}).await;
	rows.unwrap().into_iter().find(|row| row.id == id).unwrap()
}

/// Asks for the plan of a draft that was saved once.
async fn prepare_funding(
	world: &World,
	creator: &Person,
	id: &str,
) -> leptoskit_rpc::Result<FundingPlanView> {
	let request = PrepareRewardFunding {
		action_id: id.to_owned(),
		creator_wallet: Address::from_bytes(WALLET).to_string(),
		revision: 1,
	};
	world.call(&creator.identity, request).await
}

/// `id` as it is stored, going live with a reward or without one.
async fn publish_draft(
	world: &World,
	creator: &Person,
	id: &str,
	with_reward: bool,
) -> leptoskit_rpc::Result<PublishOutcome> {
	let revision = reload(world, creator, id).await.revision.unwrap();
	let request = PublishAction {
		action_id: id.to_owned(),
		revision,
		with_reward,
	};
	world.call(&creator.identity, request).await
}

/// Its creator can still put these right, and then funds it.
#[tokio::test]
async fn a_creators_list_says_which_date_an_unfunded_draft_needs() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let prepare = async |id: &str| {
		let request = PrepareRewardFunding {
			action_id: id.to_owned(),
			creator_wallet: Address::from_bytes(WALLET).to_string(),
			revision: reload(&world, &ada, id).await.revision.unwrap(),
		};
		world.call(&ada.identity, request).await
	};
	let draft = rewarded_draft("Not funded");
	let id = world.call(&ada.identity, save_draft(draft)).await.unwrap();
	let id = id.id;
	let row = listed(&world, &ada, &id).await;
	assert_eq!((row.blocked_by, row.rewarded), (None, true));

	change_pool(&world, &id, |pool| {
		pool.expires_at = Utc::now() - Duration::seconds(1);
	})
	.await;
	let block = listed(&world, &ada, &id).await.blocked_by;
	assert_eq!(block, Some(DraftBlock::RewardEnded));
	assert_eq!(detail(&world, &ada, &id).await.blocked_by, block);
	assert_invalid(prepare(&id).await, "poolEnded");
	assert!(
		!publish_draft(&world, &ada, &id, true)
			.await
			.unwrap()
			.is_live()
	);

	// The reward can't get a later end than the action.
	close_now(&world, &id).await;
	let row = listed(&world, &ada, &id).await;
	assert_eq!(row.blocked_by, Some(DraftBlock::Closed));
	assert_eq!(detail(&world, &ada, &id).await.blocked_by, row.blocked_by);
	assert!(!row.closed_for_good);
	assert_invalid(prepare(&id).await, "rewardAfterClosing");
	assert!(
		!publish_draft(&world, &ada, &id, true)
			.await
			.unwrap()
			.is_live()
	);

	let mut later = reload(&world, &ada, &id).await;
	let week = Some((Utc::now() + Duration::days(7)).to_rfc3339());
	let schedule = later.schedule.as_mut().unwrap();
	(schedule.closes_at, schedule.expires_at) = (week.clone(), week);
	world.call(&ada.identity, save_draft(later)).await.unwrap();
	assert_eq!(listed(&world, &ada, &id).await.blocked_by, None);
	assert_eq!(detail(&world, &ada, &id).await.blocked_by, None);
	prepare(&id).await.unwrap();
}

/// Saves the draft `id` without a closing date or an App, and with a reward that
/// ends in a week: what its creator does about each of the reasons it's stuck.
async fn put_right(
	world: &World,
	creator: &Person,
	id: &str,
) -> leptoskit_rpc::Result<verily_api::DraftSaved> {
	let mut rule = ProofRule::new(ProofKind::Photo, "The oak", "Take a photo of it.");
	rule.check = ProofCheck::Media {
		prompt: "Show the oak by the gate.".to_owned(),
		local_check: None,
	};
	let changed = DraftInput {
		id: Some(id.to_owned()),
		revision: reload(world, creator, id).await.revision,
		proof_rules: vec![rule],
		schedule: Some(DraftSchedule {
			expires_at: Some((Utc::now() + Duration::days(7)).to_rfc3339()),
			..DraftSchedule::default()
		}),
		..rewarded_draft("With a photo")
	};
	world.call(&creator.identity, save_draft(changed)).await
}

/// Nothing in a draft can change while a wallet may still pay for it, so the list
/// doesn't ask for a later date or another App before that is settled.
#[tokio::test]
async fn a_creators_list_asks_for_no_change_while_an_escrow_may_still_open() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let app = club(&world, &ada, None).await;
	let push = |title| confirmed_by(&app, ConfirmationMode::Push, title);
	let mut drafts = Vec::new();
	for draft in [
		rewarded_draft("Closes"),
		rewarded_draft("Its reward ends"),
		push("Its App is turned off"),
		rewarded_draft("Nothing in the way"),
	] {
		let saved = world.call(&ada.identity, save_draft(draft)).await;
		let id = saved.unwrap().id;
		prepare_funding(&world, &ada, &id).await.unwrap();
		assert_eq!(listed(&world, &ada, &id).await.blocked_by, None);
		drafts.push(id);
	}
	let [closes, ends, off, fine] = drafts.try_into().unwrap();
	close_now(&world, &closes).await;
	change_pool(&world, &ends, |pool| {
		pool.expires_at = Utc::now() - Duration::seconds(1);
	})
	.await;
	let revoke = UpdateApp {
		app_id: app.id.clone(),
		name: app.name.clone(),
		webhook_url: None,
		active: false,
	};
	world.call(&ada.identity, revoke).await.unwrap();

	for (id, block) in [
		(&closes, DraftBlock::Closed),
		(&ends, DraftBlock::RewardEnded),
		(&off, DraftBlock::AppUnavailable),
	] {
		let row = listed(&world, &ada, id).await;
		assert_eq!(
			row.blocked_by,
			Some(DraftBlock::FundingUnsettled),
			"{block:?}"
		);
		let refused = put_right(&world, &ada, id).await;
		assert_invalid(refused, "rewardTermsLocked");

		// No escrow opened, so it's a draft like any other again.
		change_pool(&world, id, |pool| {
			"draft".clone_into(&mut pool.status);
			pool.escrow_address = None;
		})
		.await;
		assert_eq!(listed(&world, &ada, id).await.blocked_by, Some(block));
		put_right(&world, &ada, id).await.unwrap();
		assert_eq!(listed(&world, &ada, id).await.blocked_by, None);
	}
	assert_eq!(listed(&world, &ada, &fine).await.blocked_by, None);
}

/// The App that confirms who came along.
async fn club(world: &World, creator: &Person, webhook: Option<&str>) -> VerilyAppRow {
	let app = CreateApp {
		name: "club".into(),
		slug: "club".into(),
		webhook_url: webhook.map(Into::into),
	};
	world.call(&creator.identity, app).await.unwrap().app
}

fn confirmed_by(app: &VerilyAppRow, mode: ConfirmationMode, title: &str) -> DraftInput {
	let mut rule = ProofRule::new(ProofKind::App, "Come along", "Tell the walk leader.");
	rule.check = ProofCheck::Partner {
		app_id: app.id.clone(),
		mode,
	};
	DraftInput {
		proofs: vec![ProofKind::App],
		proof_rules: vec![rule],
		..rewarded_draft(title)
	}
}

/// It couldn't go live, so no money may be locked for it. What a wallet sent
/// before that is still found, and still its creator's to take back.
#[tokio::test]
async fn a_draft_that_its_app_cannot_confirm_gets_no_funding_plan() {
	const WEBHOOK: Option<&str> = Some("https://partner.example/verify");

	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let app = club(&world, &ada, WEBHOOK).await;
	let ask_at = async |webhook: Option<&str>| {
		let change = UpdateApp {
			app_id: app.id.clone(),
			name: app.name.clone(),
			webhook_url: webhook.map(Into::into),
			active: true,
		};
		world.call(&ada.identity, change).await.unwrap();
	};
	let prepare = async |id: &str| prepare_funding(&world, &ada, id).await;
	let mut drafts = Vec::new();
	for title in ["Not asked yet", "Asked already"] {
		let draft = save_draft(confirmed_by(&app, ConfirmationMode::Pull, title));
		drafts.push(world.call(&ada.identity, draft).await.unwrap().id);
	}
	let [fresh, asked] = drafts.try_into().unwrap();
	prepare(&asked).await.unwrap();

	ask_at(None).await;
	for (id, status) in [(&fresh, "draft"), (&asked, "awaitingFunding")] {
		let pool = pool_row(&world, id).await;
		assert_eq!(pool.status, status);
		assert_eq!(pool.escrow_address.is_none(), id == &fresh);
		let before = stored(&world, id).await;
		assert_invalid(prepare(id).await, "appUnavailable");
		assert_eq!(stored(&world, id).await, before);
	}

	let action = Uuid::parse_str(&asked).unwrap();
	let pool = verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action)
		.await
		.unwrap();
	let escrow = pool.escrow_address.clone().unwrap().parse().unwrap();
	verily_backend::plant_funded_escrow(&world.rewards, &pool, Address::from_bytes(WALLET));
	assert_invalid(prepare(&asked).await, "appUnavailable");
	let request = ConfirmRewardFunding {
		action_id: asked.clone(),
		funding_signature: String::new(),
	};
	assert!(world.call(&ada.identity, request).await.unwrap().funded);
	end_reward(&world, &ada, &asked).await;
	planted(&world).set_time((Utc::now() + Duration::days(365)).timestamp());
	prepare_close(&world, &ada.identity, &asked).await.unwrap();
	planted(&world).remove(&escrow);
	confirm_close(&world, &ada.identity, &asked).await.unwrap();
	assert_eq!(pool_row(&world, &asked).await.status, "closed");
	planted(&world).set_time(Utc::now().timestamp());

	ask_at(WEBHOOK).await;
	prepare(&fresh).await.unwrap();
	assert_eq!(pool_row(&world, &fresh).await.status, "awaitingFunding");
}

/// The list, saving, funding and publishing go by one rule, also for an App that
/// is older than today's rules for names and signing keys.
#[tokio::test]
async fn everything_agrees_on_whether_an_app_can_confirm_a_draft() {
	type Change = fn(&mut StoredApp);
	const PULL: ConfirmationMode = ConfirmationMode::Pull;

	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let app = club(&world, &ada, Some("https://partner.example/verify")).await;
	let asks = save_draft(confirmed_by(&app, PULL, "Verily asks the App"));
	let asks = world.call(&ada.identity, asks).await.unwrap().id;
	let tells = confirmed_by(&app, ConfirmationMode::Push, "The App tells Verily");
	let tells = world.call(&ada.identity, save_draft(tells)).await.unwrap();
	let app_id = leptoskit_db::Id::<StoredApp>::from_uuid(app.id.parse().unwrap());
	let read = async || StoredApp::get(&world.db, app_id).await.unwrap();

	let cases: [(&str, bool, Change); 3] = [
		("no address", true, |app| app.webhook_url = None),
		("no signing key", true, |app| app.webhook_key_id = None),
		("a hidden character in its name", false, |app| {
			app.name.push('\u{202e}');
		}),
	];
	for (damage, can_still_tell, change) in cases {
		let (mut intact, mut broken) = (read().await, read().await);
		change(&mut broken);
		broken.save(&world.db).await.unwrap();

		let block = listed(&world, &ada, &asks).await.blocked_by;
		assert_eq!(block, Some(DraftBlock::AppUnavailable), "{damage}");
		let before = stored(&world, &asks).await;
		assert_invalid(prepare_funding(&world, &ada, &asks).await, "appUnavailable");
		assert_invalid(
			publish_draft(&world, &ada, &asks, true).await,
			"appUnavailable",
		);
		assert_eq!(stored(&world, &asks).await, before, "{damage}");
		let another = save_draft(confirmed_by(&app, PULL, damage));
		assert_invalid(world.call(&ada.identity, another).await, "appUnavailable");

		let block = listed(&world, &ada, &tells.id).await.blocked_by;
		assert_eq!(block.is_none(), can_still_tell, "{damage}");
		intact.save(&world.db).await.unwrap();
		assert_eq!(listed(&world, &ada, &asks).await.blocked_by, None);
	}
	for id in [&asks, &tells.id] {
		prepare_funding(&world, &ada, id).await.unwrap();
	}
}

/// It can't go live for as long as the hold lasts.
#[tokio::test]
async fn a_draft_that_is_held_for_safety_gets_no_funding_plan() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let draft = save_draft(rewarded_draft("Photograph the oak"));
	let id = world.call(&ada.identity, draft).await.unwrap().id;
	let mut hold = NewModerationCaseRow {
		reporter_id: ada.account(),
		owner_id: None,
		target_kind: "action".to_owned(),
		target_id: id.clone(),
		reason: "unsafe_location".to_owned(),
		status: "held".to_owned(),
		holds_on_report: false,
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&world.db)
	.await
	.unwrap();

	let before = stored(&world, &id).await;
	assert_conflict(prepare_funding(&world, &ada, &id).await, "safetyHold");
	assert_conflict(publish_draft(&world, &ada, &id, true).await, "safetyHold");
	assert_eq!(stored(&world, &id).await, before);

	// Its page says what else is in the way, too.
	assert_eq!(detail(&world, &ada, &id).await.blocked_by, None);
	let ends = pool_row(&world, &id).await.expires_at;
	let past = Utc::now() - Duration::seconds(1);
	change_pool(&world, &id, |pool| pool.expires_at = past).await;
	let block = detail(&world, &ada, &id).await.blocked_by;
	assert_eq!(block, Some(DraftBlock::RewardEnded));
	change_pool(&world, &id, |pool| pool.expires_at = ends).await;

	"cleared".clone_into(&mut hold.status);
	hold.save(&world.db).await.unwrap();
	prepare_funding(&world, &ada, &id).await.unwrap();
}

/// A funded draft can't name another App, also once its creator has the money
/// back.
#[tokio::test]
async fn a_creators_list_says_when_a_draft_is_stuck_with_its_app() {
	const LOCKED: Option<DraftBlock> = Some(DraftBlock::AppUnavailableLocked);

	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let app = club(&world, &ada, None).await;
	let confirmed = |title| confirmed_by(&app, ConfirmationMode::Push, title);
	let draft = confirmed("Not funded");
	let open = world.call(&ada.identity, save_draft(draft)).await.unwrap();
	let open = open.id;
	let (funded, ..) = funded_draft(&world, &ada, confirmed("Funded")).await;
	for id in [&open, &funded] {
		assert_eq!(listed(&world, &ada, id).await.blocked_by, None);
	}

	let revoke = UpdateApp {
		app_id: app.id.clone(),
		name: app.name.clone(),
		webhook_url: None,
		active: false,
	};
	world.call(&ada.identity, revoke).await.unwrap();
	let block = listed(&world, &ada, &open).await.blocked_by;
	assert_eq!(block, Some(DraftBlock::AppUnavailable));
	assert_eq!(listed(&world, &ada, &funded).await.blocked_by, LOCKED);
	assert_eq!(detail(&world, &ada, &open).await.blocked_by, block);
	assert_eq!(detail(&world, &ada, &funded).await.blocked_by, LOCKED);
	for id in [&open, &funded] {
		let refused = publish_draft(&world, &ada, id, true).await;
		assert_invalid(refused, "appUnavailable");
	}

	// Only a draft whose reward was never funded can name something else.
	let photo = async |id: &str| put_right(&world, &ada, id).await;
	change_pool(&world, &open, |pool| {
		pool.expires_at = Utc::now() - Duration::seconds(1);
	})
	.await;
	let block = listed(&world, &ada, &open).await.blocked_by;
	assert_eq!(block, Some(DraftBlock::RewardEnded), "its date comes first");
	photo(&open).await.unwrap();
	assert_eq!(listed(&world, &ada, &open).await.blocked_by, None);

	assert_invalid(photo(&funded).await, "rewardTermsLocked");
	end_reward(&world, &ada, &funded).await;
	let row = listed(&world, &ada, &funded).await;
	assert_eq!((row.blocked_by, row.has_escrow), (LOCKED, true));
	change_pool(&world, &funded, |pool| {
		"closed".clone_into(&mut pool.status);
	})
	.await;
	let row = listed(&world, &ada, &funded).await;
	assert_eq!((row.blocked_by, row.has_escrow), (LOCKED, false));
	assert_invalid(photo(&funded).await, "rewardTermsLocked");
	let refused = publish_draft(&world, &ada, &funded, false).await;
	assert_invalid(refused, "appUnavailable");
	close_now(&world, &funded).await;
	let row = listed(&world, &ada, &funded).await;
	assert_eq!(row.blocked_by, Some(DraftBlock::Closed));
	assert!(row.closed_for_good);
}

#[tokio::test]
async fn funding_never_starts_for_terms_the_creator_did_not_see() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let draft = rewarded_draft("Find the oak");
	let saved = world.call(&ada.identity, save_draft(draft)).await.unwrap();
	let mut elsewhere = reload(&world, &ada, &saved.id).await;
	"9".clone_into(&mut elsewhere.reward_amount);
	let newer = world
		.call(&ada.identity, save_draft(elsewhere))
		.await
		.unwrap();
	let before = pool_row(&world, &saved.id).await;
	let prepare = async |revision| {
		let request = PrepareRewardFunding {
			action_id: saved.id.clone(),
			creator_wallet: Address::from_bytes(WALLET).to_string(),
			revision,
		};
		world.call(&ada.identity, request).await
	};
	assert_conflict(prepare(saved.revision).await, "revisionConflict");
	let after = pool_row(&world, &saved.id).await;
	assert_eq!(after.status, "draft");
	assert_eq!(after.escrow_address, None);
	assert_eq!(after.updated_at, before.updated_at);
	let plan = prepare(newer.revision).await.unwrap();
	assert_eq!(plan.amount_per_payout, 9_000_000);
}

/// Publishes a funded action by `creator` that asks for `proofs`.
async fn live_action(world: &World, creator: &Person, proofs: Vec<ProofKind>) -> String {
	let mut draft = rewarded_draft("Find the old oak");
	draft.proofs = proofs;
	draft.latitude = Some(51.5074);
	draft.longitude = Some(-0.1278);
	let (id, _, _) = funded_draft(world, creator, draft).await;
	let outcome = world
		.call(
			&creator.identity,
			PublishAction {
				action_id: id.clone(),
				revision: 1,
				with_reward: true,
			},
		)
		.await
		.unwrap();
	assert!(outcome.is_live());
	id
}

async fn detail(world: &World, who: &Person, action: &str) -> ActionDetail {
	world
		.call(
			&who.identity,
			GetAction {
				action_id: action.to_owned(),
			},
		)
		.await
		.unwrap()
}

/// `who` starts the action. Returns the attempt and the proofs it needs.
async fn start(world: &World, who: &Person, action: &str) -> (String, Vec<ProofNeed>) {
	let opened = world
		.call(
			&who.identity,
			BeginAttempt {
				action_id: action.to_owned(),
			},
		)
		.await
		.unwrap();
	(opened.attempt_id, detail(world, who, action).await.proofs)
}

/// Captures and sends one proof, which then waits for a person.
async fn send(world: &World, who: &Person, attempt: &str, proof: &ProofNeed) {
	world
		.call(
			&who.identity,
			BeginCapture {
				attempt_id: attempt.to_owned(),
				requirement_id: proof.id.clone(),
			},
		)
		.await
		.unwrap();
	if proof.kind == ProofKind::Photo {
		world
			.submit_review_media(who, attempt, &proof.id, "image/jpeg")
			.await;
		return;
	}
	world
		.call(
			&who.identity,
			SubmitLiveProof {
				attempt_id: attempt.to_owned(),
				requirement_id: proof.id.clone(),
				digest_hex: digest(1),
			},
		)
		.await
		.unwrap();
}

async fn complete(world: &World, who: &Person, attempt: &str) -> AttemptStatus {
	world
		.call(
			&who.identity,
			CompleteAttempt {
				attempt_id: attempt.to_owned(),
			},
		)
		.await
		.unwrap()
		.status
}

/// `who` proves that a wallet is theirs, and gets paid there from now on.
async fn link_wallet(world: &World, who: &Person) {
	let key = Keypair::from_seed(&[8; 32]);
	let wallet_address = key.address().to_string();
	let challenge = world
		.call(
			&who.identity,
			CreateWalletLinkChallenge {
				wallet_address: wallet_address.clone(),
			},
		)
		.await
		.unwrap();
	world
		.call(
			&who.identity,
			LinkPayoutWallet {
				wallet_address,
				signature: key.sign(challenge.message.as_bytes()).to_string(),
			},
		)
		.await
		.unwrap();
}

async fn end_reward(world: &World, creator: &Person, action: &str) -> verily_shared::RewardEndPlan {
	world
		.call(
			&creator.identity,
			EndRewardEarly {
				action_id: action.to_owned(),
			},
		)
		.await
		.unwrap()
}

/// Decides every proof waiting for a person the same way, oldest first.
async fn decide_all(world: &World, reviewer: &Person, accept: bool) {
	let queue = world
		.call(&reviewer.identity, ListReviewQueue {})
		.await
		.unwrap();
	assert!(!queue.is_empty(), "there is proof to decide");
	for row in queue {
		world
			.call(
				&reviewer.identity,
				ReviewAttempt {
					review_id: row.id,
					accept,
					note: "Checked the original.".to_owned(),
				},
			)
			.await
			.unwrap();
	}
}

async fn attempt_row(world: &World, attempt: &str) -> Attempt {
	let sys = world.db.system("read a settled attempt");
	Attempt::get(
		&sys,
		leptoskit_db::Id::from_uuid(Uuid::parse_str(attempt).unwrap()),
	)
	.await
	.unwrap()
}

/// The payouts stored for one attempt.
async fn payouts(world: &World, attempt: &str) -> Vec<RewardPayoutRow> {
	let sys = world.db.system("read stored payouts");
	let attempt = Uuid::parse_str(attempt).unwrap();
	RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(attempt))
		.all(&sys)
		.await
		.unwrap()
}

/// The attempt is verified, and its reward went the way `outcome` says.
async fn assert_outcome(world: &World, attempt: &str, outcome: &str) {
	let row = attempt_row(world, attempt).await;
	assert_eq!(row.status, "verified");
	assert_eq!(row.reward_outcome.as_deref(), Some(outcome));
	assert_eq!(
		payouts(world, attempt).await.len(),
		usize::from(outcome == "won")
	);
}

/// What the person's only attempt tells them about a reward they didn't win.
async fn no_reward(world: &World, who: &Person) -> Option<NoReward> {
	let mine = world.call(&who.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(mine.len(), 1);
	mine[0].no_reward
}

async fn pool_row(world: &World, action: &str) -> RewardPoolRow {
	let sys = world.db.system("read the pool row");
	let action = leptoskit_db::Id::from_uuid(Uuid::parse_str(action).unwrap());
	RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action))
		.one(&sys)
		.await
		.unwrap()
}

/// Everything that is stored about a rewarded action, to compare.
async fn stored(world: &World, action: &str) -> String {
	let pool = pool_row(world, action).await;
	let row = ActionRow::get(&world.db, pool.action_id).await.unwrap();
	format!("{row:?} {pool:?}")
}

/// Changes the stored pool, standing in for time that has passed.
async fn change_pool(world: &World, action: &str, change: impl FnOnce(&mut RewardPoolRow)) {
	let mut pool = pool_row(world, action).await;
	change(&mut pool);
	pool.save(&world.db.system("move a reward's dates in a test"))
		.await
		.unwrap();
}

/// When the server stored the attempt's only proof.
async fn received_at(world: &World, attempt: &str) -> chrono::DateTime<Utc> {
	let sys = world.db.system("read when proof arrived");
	let attempt = leptoskit_db::Id::from_uuid(Uuid::parse_str(attempt).unwrap());
	Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt))
		.one(&sys)
		.await
		.unwrap()
		.submitted_at
}

#[tokio::test]
async fn an_expired_reward_is_not_offered_and_stays_locked_for_its_creator() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	let cards = async || -> Vec<ActionCard> {
		world
			.call(
				&bea.identity,
				ListAvailableActions {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				},
			)
			.await
			.unwrap()
	};
	assert_eq!(cards().await[0].reward_label, "2.5 USDC");
	let offered = detail(&world, &bea, &action).await;
	assert!(offered.rewarded && offered.funded);
	assert_eq!(offered.reward_label, "2.5 USDC");
	assert_eq!(offered.payouts_remaining, Some(10));

	change_pool(&world, &action, |pool| {
		pool.expires_at = Utc::now() - Duration::seconds(1);
	})
	.await;

	// The action is still there to do, on the list and on the map. Only the
	// reward is gone, and nothing says it is waiting for funding.
	let listed = cards().await;
	assert_eq!(listed.len(), 1);
	assert_eq!(listed[0].reward_label, "");
	let pins = world
		.call(
			&bea.identity,
			ListActionMap {
				filter: ActionFilter::All,
				latitude: None,
				longitude: None,
			},
		)
		.await
		.unwrap();
	assert_eq!(pins.len(), 1);
	assert_eq!(pins[0].action_id, listed[0].id);
	for viewer in [&bea, &ada] {
		let expired = detail(&world, viewer, &action).await;
		assert_eq!(expired.reward_label, "");
		assert!(!expired.rewarded && !expired.funded);
		assert_eq!(expired.payouts_remaining, None);
	}

	// The escrow is still the creator's and still locked: nothing they see may
	// suggest funding it again.
	let mine = world.call(&ada.identity, ListMyActions {}).await.unwrap();
	assert!(mine[0].live && !mine[0].rewarded && !mine[0].funded);
	let draft = reload(&world, &ada, &action).await;
	assert_eq!(draft.reward_amount, "2.5");
	assert_eq!(draft.schedule.unwrap().funding, DraftFunding::Ended);
	let pool = world
		.call(
			&ada.identity,
			GetRewardPool {
				action_id: action.clone(),
			},
		)
		.await
		.unwrap();
	assert!(pool.funded);
	for paused in [true, false] {
		let row = world
			.call(
				&ada.identity,
				PauseAction {
					action_id: action.clone(),
					paused,
				},
			)
			.await
			.unwrap();
		assert!(!row.rewarded && !row.funded);
	}
}

#[tokio::test]
async fn a_used_up_reward_leaves_the_card_and_stays_on_the_actions_page() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let cal = world.person("cal@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	change_pool(&world, &action, |pool| {
		pool.payouts_reserved = pool.max_payouts - 1;
	})
	.await;
	// What the card says it pays, and how many the page says are left, to someone
	// who hasn't earned any.
	let seen = async || {
		let cards = world
			.call(
				&cal.identity,
				ListAvailableActions {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				},
			)
			.await
			.unwrap();
		assert_eq!(cards.len(), 1);
		let page = detail(&world, &cal, &action).await;
		assert!(page.rewarded && page.funded);
		assert_eq!(page.reward_label, "2.5 USDC");
		(cards[0].reward_label.clone(), page.payouts_remaining)
	};
	assert_eq!(seen().await, ("2.5 USDC".to_owned(), Some(1)));

	let (attempt, proofs) = start(&world, &bea, &action).await;
	send(&world, &bea, &attempt, &proofs[0]).await;
	complete(&world, &bea, &attempt).await;
	decide_all(&world, &rex, true).await;
	assert_outcome(&world, &attempt, "won").await;
	assert_eq!(seen().await, (String::new(), Some(0)));

	// Used up isn't ended: its creator still has a reward that runs.
	let mine = world.call(&ada.identity, ListMyActions {}).await.unwrap();
	assert!(mine[0].live && mine[0].rewarded && mine[0].funded);
	let draft = reload(&world, &ada, &action).await;
	assert_eq!(draft.schedule.unwrap().funding, DraftFunding::Locked);

	// A payout that goes back to the pool can be earned again.
	change_pool(&world, &action, |pool| pool.payouts_reserved -= 1).await;
	assert_eq!(seen().await, ("2.5 USDC".to_owned(), Some(1)));
}

#[tokio::test]
async fn a_card_names_no_amount_to_someone_who_has_won_the_most_they_can() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let cal = world.person("cal@example.com").await;
	let mut draft = rewarded_draft("Find the old oak");
	draft.schedule = Some(DraftSchedule {
		opens_at: None,
		max_wins_per_account: 2,
		..scheduled_reward()
	});
	let (action, ..) = funded_draft(&world, &ada, draft).await;
	let publish = PublishAction {
		action_id: action.clone(),
		revision: 1,
		with_reward: true,
	};
	assert!(world.call(&ada.identity, publish).await.unwrap().is_live());
	let pool = pool_row(&world, &action).await.chain_pool_id;
	let win = async |who: &Person| {
		let sys = world.db.system("plant a win");
		let account = who.account().uuid();
		let attempt = Uuid::new_v4();
		verily_rewards::store::reserve_payout(
			&sys,
			&world.rewards,
			pool,
			attempt,
			account,
			Utc::now(),
		)
		.await
		.unwrap();
	};
	let list = || ListAvailableActions {
		filter: ActionFilter::All,
		latitude: None,
		longitude: None,
	};
	// The amount on the card. The page has room to say why there is none.
	let seen = async |who: &Person, won| {
		let cards = world.call(&who.identity, list()).await.unwrap();
		assert_eq!(cards.len(), 1, "it can still be done");
		let page = detail(&world, who, &action).await;
		assert_eq!(page.reward_label, "2.5 USDC");
		assert_eq!(page.win_limit, Some(WinLimit { won, most: 2 }));
		cards[0].reward_label.clone()
	};

	for (won, amount) in [(0, "2.5 USDC"), (1, "2.5 USDC"), (2, "")] {
		assert_eq!(seen(&bea, won).await, amount, "{won}");
		assert_eq!(seen(&cal, 0).await, "2.5 USDC");
		assert_eq!(seen(&ada, 0).await, "2.5 USDC");
		if won < 2 {
			win(&bea).await;
		}
	}
	assert_unauthorized(world.call(&world.anonymous(), list()).await);

	// A win counts from when it was accepted, whatever became of its payout.
	for status in [
		"reserved",
		"awaitingWallet",
		"heldForReview",
		"releasing",
		"released",
		"failed",
		"expired",
	] {
		RewardPayoutRow::update()
			.set(|row| row.status, status.to_owned())
			.run(&world.db.system("move payouts on"))
			.await
			.unwrap();
		assert_eq!(seen(&bea, 2).await, "", "{status}");
	}

	// Creators win from their own reward like anyone else. Their own list is
	// about the reward itself.
	for _ in 0..2 {
		win(&ada).await;
	}
	assert_eq!(seen(&ada, 2).await, "");
	assert_eq!(reward_state(&world, &ada, &action).await, (true, true));
}

/// `(rewarded, funded)` as the creator's list and the action's own screen say
/// it, which is always the same.
async fn reward_state(world: &World, creator: &Person, action: &str) -> (bool, bool) {
	let listed = world
		.call(&creator.identity, ListMyActions {})
		.await
		.unwrap()
		.into_iter()
		.find(|row| row.id == action)
		.unwrap();
	let shown = detail(world, creator, action).await;
	assert_eq!(
		(listed.rewarded, listed.funded),
		(shown.rewarded, shown.funded)
	);
	(listed.rewarded, listed.funded)
}

#[tokio::test]
async fn a_creator_is_asked_to_fund_a_reward_only_while_it_waits_for_its_escrow() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let publish = async |action: &str, revision| {
		let request = PublishAction {
			action_id: action.to_owned(),
			revision,
			with_reward: false,
		};
		world.call(&ada.identity, request).await.unwrap()
	};
	let pause = async |action: &str, paused| {
		let action_id = action.to_owned();
		let row = world
			.call(&ada.identity, PauseAction { action_id, paused })
			.await
			.unwrap();
		(row.rewarded, row.funded)
	};

	let needs_funding = (true, false);
	let draft = world
		.call(&ada.identity, save_draft(rewarded_draft("Fund me first")))
		.await
		.unwrap()
		.id;
	assert_eq!(reward_state(&world, &ada, &draft).await, needs_funding);
	// Its page shows the reward the way people will see it.
	let planned = async |action: &str| {
		let page = detail(&world, &ada, action).await;
		(page.reward_label, page.payouts_remaining, page.win_limit)
	};
	let before = planned(&draft).await;
	let once = WinLimit { won: 0, most: 1 };
	assert_eq!(before, ("2.5 USDC".into(), Some(10), Some(once)));
	world
		.call(
			&ada.identity,
			PrepareRewardFunding {
				action_id: draft.clone(),
				creator_wallet: Address::from_bytes(WALLET).to_string(),
				revision: 1,
			},
		)
		.await
		.unwrap();
	assert_eq!(reward_state(&world, &ada, &draft).await, needs_funding);
	assert_eq!(planned(&draft).await, before);
	let refused = publish(&draft, 1).await;
	assert!(!refused.published && !refused.is_live());
	assert_eq!((refused.rewarded, refused.funded), needs_funding);

	// Ended early, or past its end: either way there is nothing left to fund.
	for early in [true, false] {
		let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
		let offered = (true, true);
		assert_eq!(reward_state(&world, &ada, &action).await, offered);
		assert_eq!(pause(&action, true).await, offered);
		let live = publish(&action, 2).await;
		assert!(live.is_live());
		assert_eq!((live.rewarded, live.funded), offered);

		if early {
			end_reward(&world, &ada, &action).await;
		} else {
			change_pool(&world, &action, |pool| {
				pool.expires_at = Utc::now() - Duration::seconds(1);
			})
			.await;
		}
		let over = (false, false);
		assert_eq!(reward_state(&world, &ada, &action).await, over, "{early}");
		assert_eq!(planned(&action).await, (String::new(), None, None));
		assert_eq!(pause(&action, true).await, over);
		// The action goes live again without a reward, and says that it did.
		let live = publish(&action, 3).await;
		assert!(live.is_live());
		assert_eq!((live.rewarded, live.funded), over);
	}
}

#[tokio::test]
async fn proof_received_before_an_early_end_is_paid_when_it_is_accepted() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	let (attempt, proofs) = start(&world, &bea, &action).await;
	send(&world, &bea, &attempt, &proofs[0]).await;

	let plan = end_reward(&world, &ada, &action).await;

	// The attempt itself is settled only after the end. What counts is when
	// the server got the proof.
	assert_eq!(
		complete(&world, &bea, &attempt).await,
		AttemptStatus::PendingReview
	);
	assert!(attempt_row(&world, &attempt).await.submitted_at.unwrap() >= plan.expires_at);
	decide_all(&world, &rex, true).await;
	assert_outcome(&world, &attempt, "won").await;
	let payout = &payouts(&world, &attempt).await[0];
	assert_eq!(payout.payout_index, 0);
	assert_eq!(payout.payable_until, plan.refund_after);
	let told = world.call(&bea.identity, ListMyPayouts {}).await.unwrap();
	assert_eq!(told[0].link_wallet_by, Some(plan.refund_after.to_rfc3339()));
	assert_eq!(no_reward(&world, &bea).await, None);

	// The creator never signs `EndEarly`, so the escrow keeps its first dates.
	// The sweep still takes the payout as far as a chain without a signer can.
	link_wallet(&world, &bea).await;
	run_payout_recovery_sweep(&world.db, &world.backend)
		.await
		.unwrap();
	assert_eq!(payouts(&world, &attempt).await[0].status, "releasing");
	let told = world.call(&bea.identity, ListMyPayouts {}).await.unwrap();
	assert_eq!(told[0].link_wallet_by, None);
}

/// How a reward came to its end before its date.
#[derive(Clone, Copy, Debug, PartialEq)]
enum EndedBy {
	/// The creator ended it in the app, and signed.
	App,
	/// The creator signed `EndEarly` without Verily.
	Chain,
	/// The creator has ended and closed the escrow without Verily.
	Close,
}

/// What people are shown and refused doesn't depend on who told the server that
/// the reward is over.
#[tokio::test]
async fn a_reward_that_ended_on_chain_is_over_for_everyone_like_one_ended_in_the_app() {
	let mut shown = Vec::new();
	for ended in [EndedBy::App, EndedBy::Chain, EndedBy::Close] {
		let world = world().await;
		let ada = world.person("ada@example.com").await;
		let bea = world.person("bea@example.com").await;
		let cal = world.person("cal@example.com").await;
		let rex = world.person("rex@example.com").await;
		world.grant_reviewer(&rex).await;
		let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
		let action_id = Uuid::parse_str(&action).unwrap();
		let (early, proofs) = start(&world, &bea, &action).await;
		send(&world, &bea, &early, &proofs[0]).await;
		Evidence::update()
			.set(|row| row.submitted_at, Utc::now() - Duration::hours(1))
			.run(&world.db.system("let an hour pass"))
			.await
			.unwrap();
		assert_eq!(reward_state(&world, &ada, &action).await, (true, true));

		if ended == EndedBy::App {
			end_reward(&world, &ada, &action).await;
		}
		let mut pool =
			verily_rewards::store::reward_pool(&world.db, ada.account().uuid(), action_id)
				.await
				.unwrap();
		if ended == EndedBy::Close {
			let escrow: Address = pool.escrow_address.unwrap().parse().unwrap();
			planted(&world).remove(&escrow);
			planted(&world).set_time(pool.refund_after.timestamp());
		} else {
			let delay = pool.refund_after - pool.expires_at;
			pool.expires_at = Utc::now() - Duration::minutes(30);
			pool.refund_after = pool.expires_at + delay;
			verily_backend::plant_funded_escrow(&world.rewards, &pool, Address::from_bytes(WALLET));
		}
		run_escrow_watch_sweep(&world.db, &world.backend)
			.await
			.unwrap();

		let mut seen = Vec::new();
		for viewer in [&ada, &bea, &cal] {
			let detail = detail(&world, viewer, &action).await;
			seen.push(format!(
				"{} {} {:?} {:?}",
				detail.rewarded, detail.funded, detail.reward_label, detail.payouts_remaining
			));
		}
		let request = ListAvailableActions {
			filter: ActionFilter::All,
			latitude: None,
			longitude: None,
		};
		let listed = world.call(&cal.identity, request).await.unwrap();
		seen.push(format!("{} {:?}", listed.len(), listed[0].reward_label));
		seen.push(format!("{:?}", reward_state(&world, &ada, &action).await));
		let draft = reload(&world, &ada, &action).await;
		seen.push(format!("{:?}", draft.schedule.unwrap().funding));
		let request = GetRewardPool {
			action_id: action.clone(),
		};
		let status = world.call(&ada.identity, request).await.unwrap();
		seen.push(format!("{} {}", status.status, status.funded));
		shown.push(seen);

		// The creator did end it, so nothing says that the wallet has to sign.
		let escrow = escrow_view(&world, &ada.identity, &action).await.unwrap();
		let stage = match ended {
			EndedBy::App | EndedBy::Chain => RewardEscrowStage::Ended,
			EndedBy::Close => RewardEscrowStage::ClosedOnChain,
		};
		assert_eq!(escrow.stage, stage, "{ended:?}");
		let request = EndRewardEarly {
			action_id: action.clone(),
		};
		assert_invalid(world.call(&ada.identity, request).await, "poolEnded");

		// Bea's proof is from before the end, and Cal's comes after it.
		let (late, proofs) = start(&world, &cal, &action).await;
		send(&world, &cal, &late, &proofs[0]).await;
		complete(&world, &bea, &early).await;
		complete(&world, &cal, &late).await;
		decide_all(&world, &rex, true).await;
		let in_time = match ended {
			EndedBy::App | EndedBy::Chain => "won",
			EndedBy::Close => "pool_closed",
		};
		assert_outcome(&world, &early, in_time).await;
		assert_outcome(&world, &late, "pool_closed").await;
	}
	assert_eq!(shown[0][0], "false false \"\" None");
	assert_eq!(shown[1], shown[0], "ended on chain");
	assert_eq!(shown[2], shown[0], "closed on chain");
}

/// The endpoint is down. That is no news about anybody's reward, and no failure
/// of the job.
#[tokio::test]
async fn a_look_without_an_answer_leaves_the_reward_as_it_was() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	let mut before = pool_row(&world, &action).await;
	planted(&world).answer_only(Some(0));
	run_escrow_watch_sweep(&world.db, &world.backend)
		.await
		.unwrap();
	let after = pool_row(&world, &action).await;
	assert!(after.chain_looked_at.is_some(), "it had its turn");
	before.chain_looked_at = after.chain_looked_at;
	assert_eq!(after, before);
}

async fn empty_postgres(name: &str) -> Db {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path().trim_start_matches('/'), name);
	assert!(parsed.query().is_none());
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	db
}

/// The end reads the pool before a reservation commits, and locks and saves it
/// after that. The mutation is serializable, so Postgres refuses the lock and
/// the operation runs again, instead of giving the same index out twice.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_early_end_test with PostGIS"]
async fn postgres_an_end_keeps_the_index_a_reservation_takes_meanwhile() {
	let world = world_on(empty_postgres("verily_early_end_test").await);
	let ada = world.person("ada@example.com").await;
	let (action, _, _) = funded_action(&world, &ada, "End the reward").await;
	let pool = pool_row(&world, &action).await.chain_pool_id;
	let in_time = Utc::now();
	let (attempt, account) = (Uuid::new_v4(), Uuid::new_v4());

	let tx = world.db.begin().await.unwrap();
	verily_rewards::store::reserve_payout(&tx, &world.rewards, pool, attempt, account, in_time)
		.await
		.unwrap();
	// Commit only once Postgres has the end waiting for the pool.
	let commit = async {
		tokio::time::timeout(std::time::Duration::from_secs(30), async {
			while tx
				.fetch(Statement::new(
					"SELECT 1 FROM pg_locks WHERE NOT granted
					 AND pg_backend_pid() = ANY(pg_blocking_pids(pid)) LIMIT 1",
					vec![],
				))
				.await
				.unwrap()
				.is_empty()
			{
				tokio::task::yield_now().await;
			}
		})
		.await
		.expect("the end must wait for the reservation");
		tx.commit().await.unwrap();
	};
	let (plan, ()) = tokio::join!(end_reward(&world, &ada, &action), commit);
	let stored = pool_row(&world, &action).await;
	assert_eq!(
		(stored.status.as_str(), stored.payouts_reserved),
		("ended", 1)
	);

	// Proof from before the end, settled after it, takes the next index.
	let next = verily_rewards::store::reserve_payout(
		&world.db,
		&world.rewards,
		pool,
		Uuid::new_v4(),
		Uuid::new_v4(),
		in_time,
	)
	.await
	.unwrap();
	assert_eq!(next.payout_index, 1);
	// The escrow still runs, so she gets the transaction again. That keeps the
	// new index too, and the window the first end stored.
	let again = end_reward(&world, &ada, &action).await;
	assert_eq!(again.unsigned_transaction, plan.unsigned_transaction);
	let stored = pool_row(&world, &action).await;
	assert_eq!(stored.payouts_reserved, 2);
	assert_eq!(stored.expires_at, plan.expires_at);
	assert_eq!(stored.refund_after, plan.refund_after);
}

#[tokio::test]
async fn proof_received_after_an_early_end_is_verified_but_not_paid() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let cal = world.person("cal@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo, ProofKind::Movement]).await;
	let (late, proofs) = start(&world, &bea, &action).await;
	let (partly, _) = start(&world, &cal, &action).await;
	// One of the two proofs in time does not carry the other over the end.
	send(&world, &cal, &partly, &proofs[0]).await;

	end_reward(&world, &ada, &action).await;
	tokio::time::sleep(std::time::Duration::from_millis(5)).await;
	send(&world, &cal, &partly, &proofs[1]).await;
	for proof in &proofs {
		send(&world, &bea, &late, proof).await;
	}
	for (who, attempt) in [(&bea, &late), (&cal, &partly)] {
		assert_eq!(
			complete(&world, who, attempt).await,
			AttemptStatus::PendingReview
		);
	}
	decide_all(&world, &rex, true).await;
	for (who, attempt) in [(&bea, &late), (&cal, &partly)] {
		assert_outcome(&world, attempt, "pool_closed").await;
		assert_eq!(no_reward(&world, who).await, Some(NoReward::Ended));
	}
	assert_eq!(pool_row(&world, &action).await.payouts_reserved, 0);
}

#[tokio::test]
async fn junk_sent_before_the_end_cannot_be_swapped_for_real_proof_after_it() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let action = live_action(&world, &ada, vec![ProofKind::Movement]).await;
	let (attempt, proofs) = start(&world, &bea, &action).await;
	send(&world, &bea, &attempt, &proofs[0]).await;
	let junk = received_at(&world, &attempt).await;

	end_reward(&world, &ada, &action).await;
	assert_conflict(
		world
			.call(
				&bea.identity,
				SubmitLiveProof {
					attempt_id: attempt.clone(),
					requirement_id: proofs[0].id.clone(),
					digest_hex: digest(2),
				},
			)
			.await,
		"proofAlreadySubmitted",
	);
	// The time a payout rests on belongs to the bytes a reviewer will see.
	assert_eq!(received_at(&world, &attempt).await, junk);
	let sys = world.db.system("read the pinned proof");
	let pinned = Evidence::query().one(&sys).await.unwrap();
	assert_eq!(pinned.sha256_digest, Some(digest(1)));
}

#[tokio::test]
async fn the_end_and_the_refund_date_bound_what_an_accepted_proof_earns() {
	let tick = Duration::milliseconds(1);
	let days = Duration::days(3);
	for status in ["funded", "ended"] {
		for (end, refund, outcome) in [
			(tick, days, "won"),
			(Duration::zero(), days, "won"),
			(-tick, days, "pool_closed"),
			// Accepted once the creator may already take the rest back.
			(tick, tick, "pool_closed"),
		] {
			let world = world().await;
			let ada = world.person("ada@example.com").await;
			let bea = world.person("bea@example.com").await;
			let rex = world.person("rex@example.com").await;
			world.grant_reviewer(&rex).await;
			let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
			let (attempt, proofs) = start(&world, &bea, &action).await;
			send(&world, &bea, &attempt, &proofs[0]).await;
			complete(&world, &bea, &attempt).await;
			let received = received_at(&world, &attempt).await;
			change_pool(&world, &action, |pool| {
				status.clone_into(&mut pool.status);
				pool.expires_at = received + end;
				pool.refund_after = received + refund;
			})
			.await;
			decide_all(&world, &rex, true).await;
			assert_outcome(&world, &attempt, outcome).await;
		}
	}
}

#[tokio::test]
async fn a_check_in_is_timed_by_the_server_and_not_by_the_phone() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let action = live_action(&world, &ada, vec![ProofKind::Presence]).await;
	let (attempt, proofs) = start(&world, &bea, &action).await;
	world
		.call(
			&bea.identity,
			BeginCapture {
				attempt_id: attempt.clone(),
				requirement_id: proofs[0].id.clone(),
			},
		)
		.await
		.unwrap();
	let claimed = Utc::now();
	tokio::time::sleep(std::time::Duration::from_millis(20)).await;
	world
		.call(
			&bea.identity,
			SubmitLocationProof {
				attempt_id: attempt.clone(),
				requirement_id: proofs[0].id.clone(),
				latitude: 51.5074,
				longitude: -0.1278,
				accuracy_meters: 5.0,
				captured_at_ms: claimed.timestamp_millis(),
				is_mock: false,
			},
		)
		.await
		.unwrap();
	assert!(received_at(&world, &attempt).await > claimed + Duration::milliseconds(10));
	change_pool(&world, &action, |pool| {
		pool.expires_at = claimed + Duration::milliseconds(10);
	})
	.await;
	assert_eq!(
		complete(&world, &bea, &attempt).await,
		AttemptStatus::Verified
	);
	assert_outcome(&world, &attempt, "pool_closed").await;
}

#[tokio::test]
async fn an_appeal_won_before_refunds_open_is_paid_after_an_early_end() {
	for (refunds_open, outcome) in [(false, "won"), (true, "pool_closed")] {
		let world = world().await;
		let ada = world.person("ada@example.com").await;
		let bea = world.person("bea@example.com").await;
		let rex = world.person("rex@example.com").await;
		world.grant_reviewer(&rex).await;
		let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
		let (attempt, proofs) = start(&world, &bea, &action).await;
		send(&world, &bea, &attempt, &proofs[0]).await;
		complete(&world, &bea, &attempt).await;
		decide_all(&world, &rex, false).await;
		end_reward(&world, &ada, &action).await;
		let appeal = world
			.call(
				&bea.identity,
				SubmitAppeal {
					attempt_id: attempt.clone(),
					reason: "The oak is on the left.".to_owned(),
				},
			)
			.await
			.unwrap();
		if refunds_open {
			change_pool(&world, &action, |pool| {
				pool.refund_after = Utc::now() - Duration::milliseconds(1);
			})
			.await;
		}
		// The creator answers it, without general access to the proof.
		world
			.call(
				&ada.identity,
				ResolveAppeal {
					appeal_id: appeal.id,
					overturn: true,
					note: "It is there after all.".to_owned(),
				},
			)
			.await
			.unwrap();
		assert_outcome(&world, &attempt, outcome).await;
	}
}

#[tokio::test]
async fn an_ended_reward_keeps_its_limits_and_the_indexes_it_gave_out() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let cal = world.person("cal@example.com").await;
	let dot = world.person("dot@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	let mut attempts = Vec::new();
	for who in [&bea, &cal, &dot] {
		let (attempt, proofs) = start(&world, who, &action).await;
		send(&world, who, &attempt, &proofs[0]).await;
		complete(&world, who, &attempt).await;
		attempts.push(attempt);
	}
	let pool = pool_row(&world, &action).await;
	assert_eq!(pool.max_wins_per_account, 1);
	let sys = world.db.system("plant earlier reservations");
	// Bea's own attempt was reserved before, and Cal already won another.
	let mut planted = Vec::new();
	for (attempt, who) in [
		(Uuid::parse_str(&attempts[0]).unwrap(), &bea),
		(Uuid::new_v4(), &cal),
	] {
		planted.push(
			verily_rewards::store::reserve_payout(
				&sys,
				&world.rewards,
				pool.chain_pool_id,
				attempt,
				who.account().uuid(),
				Utc::now(),
			)
			.await
			.unwrap(),
		);
	}
	change_pool(&world, &action, |pool| pool.max_payouts = 2).await;
	end_reward(&world, &ada, &action).await;
	// Even an end before her proof does not take back an index she holds.
	let received = received_at(&world, &attempts[0]).await;
	change_pool(&world, &action, |pool| {
		pool.expires_at = received - Duration::milliseconds(1);
	})
	.await;
	let decide = async |attempt: &str| {
		let evidence = {
			let attempt = leptoskit_db::Id::from_uuid(Uuid::parse_str(attempt).unwrap());
			Evidence::query()
				.filter(|row| row.attempt_id.eq(attempt))
				.one(&sys)
				.await
				.unwrap()
		};
		world
			.call(
				&rex.identity,
				ReviewAttempt {
					review_id: evidence.id.to_string(),
					accept: true,
					note: "Checked the original.".to_owned(),
				},
			)
			.await
			.unwrap();
	};
	decide(&attempts[0]).await;
	assert_outcome(&world, &attempts[0], "won").await;
	let kept = &payouts(&world, &attempts[0]).await[0];
	assert_eq!(kept.id.uuid(), planted[0].view.id);
	assert_eq!(kept.payout_index, 0);

	change_pool(&world, &action, |pool| pool.expires_at = Utc::now()).await;
	decide(&attempts[1]).await;
	assert_outcome(&world, &attempts[1], "account_limit").await;
	assert_eq!(no_reward(&world, &cal).await, Some(NoReward::AccountLimit));
	assert_eq!(no_reward(&world, &dot).await, None, "not decided yet");
	decide(&attempts[2]).await;
	assert_outcome(&world, &attempts[2], "pool_empty").await;
	assert_eq!(no_reward(&world, &dot).await, Some(NoReward::AllTaken));
	assert_eq!(pool_row(&world, &action).await.payouts_reserved, 2);
}

/// A live action that pays, and that an App confirms.
struct Walk {
	world: World,
	ada: Person,
	app: VerilyAppCreated,
	action: String,
}

/// Somebody who started it, and whom its App knows.
struct Walker {
	person: Person,
	attempt: String,
	proof: String,
	subject: String,
}

/// How an App says yes to what it was asked.
#[derive(Clone, Copy, Debug)]
enum Answer {
	ToTheCall,
	ByConfirming,
}

const ANSWERS: [Answer; 2] = [Answer::ToTheCall, Answer::ByConfirming];

impl Walk {
	async fn new(rewards: Rewards, mode: ConfirmationMode) -> Self {
		Self::on(world_with(rewards).await, mode).await
	}

	async fn on(world: World, mode: ConfirmationMode) -> Self {
		let ada = world.person("ada@example.com").await;
		let app = CreateApp {
			name: "club".into(),
			slug: "club".into(),
			webhook_url: Some("https://partner.example/verify".into()),
		};
		let app = world.call(&ada.identity, app).await.unwrap();
		let draft = confirmed_by(&app.app, mode, "Walk with us");
		let (action, _, _) = funded_draft(&world, &ada, draft).await;
		let published = publish_draft(&world, &ada, &action, true).await;
		assert!(published.unwrap().is_live());
		Self {
			world,
			ada,
			app,
			action,
		}
	}

	async fn walker(&self, name: &str) -> Walker {
		let person = self.world.person(&format!("{name}@example.com")).await;
		let (attempt, proofs) = start(&self.world, &person, &self.action).await;
		let proof = proofs[0].id.clone();
		let code = AppLinkCode {
			attempt_id: attempt.clone(),
			requirement_id: proof.clone(),
		};
		let subject = self.world.call(&person.identity, code).await.unwrap();
		Walker {
			person,
			attempt,
			proof,
			subject,
		}
	}

	/// `who` asks the App. Returns when that was.
	async fn asks(&self, who: &Walker) -> chrono::DateTime<Utc> {
		let request = RequestAppVerification {
			attempt_id: who.attempt.clone(),
			requirement_id: who.proof.clone(),
			reference: None,
		};
		let asked = self.world.call(&who.person.identity, request).await;
		asked.unwrap();
		self.waiting(who).await.created_at
	}

	/// What `who` asked and nobody has answered yet.
	async fn waiting(&self, who: &Walker) -> VerilyAppPullCheckRow {
		let attempt = leptoskit_db::Id::from_uuid(who.attempt.parse().unwrap());
		VerilyAppPullCheckRow::query()
			.filter(|row| row.attempt_id.eq(attempt) & row.status.eq("pending"))
			.one(&self.world.db.system("find what an App was asked"))
			.await
			.unwrap()
	}

	/// Call number `calls` to the App about `who`, which says `body`.
	async fn call(&self, who: &Walker, calls: i64, code: u16, body: &str) {
		let check = self.waiting(who).await.id;
		self.call_about(check, calls, code, body).await.unwrap();
	}

	async fn call_about(
		&self,
		check: leptoskit_db::Id<VerilyAppPullCheckRow>,
		calls: i64,
		code: u16,
		body: &str,
	) -> leptoskit_rpc::Result<()> {
		let post = async |_: &str, (): &(), _: Uuid, question: &[u8]| {
			openapi::check_call("attempt.verify", question);
			Ok((code, body.as_bytes().to_vec()))
		};
		verily_backend::jobs::ask_app(
			&self.world.db.system("ask the App"),
			&self.world.backend,
			check,
			None,
			calls,
			|_| Ok(()),
			&post,
		)
		.await
	}

	async fn answer(&self, who: &Walker, how: Answer) {
		match how {
			Answer::ToTheCall => self.call(who, 1, 200, r#"{"verdict":"accepted"}"#).await,
			Answer::ByConfirming => {
				self.call(who, 1, 200, r#"{"verdict":"pending"}"#).await;
				self.confirm(who, Some(&who.attempt), Utc::now()).await;
			}
		}
	}

	/// The App confirms `who`, for `attempt` if that is what it was asked.
	async fn confirm(&self, who: &Walker, attempt: Option<&str>, at: chrono::DateTime<Utc>) {
		let (status, said) = self.send(who, attempt, at).await;
		assert_eq!(status, StatusCode::ACCEPTED, "{said}");
	}

	async fn send(
		&self,
		who: &Walker,
		attempt: Option<&str>,
		at: chrono::DateTime<Utc>,
	) -> (StatusCode, String) {
		let action = leptoskit_db::Id::from_uuid(self.action.parse().unwrap());
		let action = ActionRow::get(&self.world.db, action).await.unwrap();
		let mut body = serde_json::json!({
			"eventId": format!("evt:{}", who.attempt),
			"action": action.action_key,
			"subject": who.subject,
			"occurredAt": at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
		});
		if let Some(attempt) = attempt {
			body["attempt"] = attempt.into();
		}
		let request = Request::post("/api/v1/confirmations")
			.header("authorization", format!("Bearer {}", self.app.api_key_once))
			.header("content-type", "application/json")
			.header("verily-timestamp", Utc::now().timestamp())
			.body(Body::from(body.to_string()))
			.unwrap();
		let (db, backend) = (self.world.db.clone(), self.world.backend.clone());
		let answer = router(db, backend).oneshot(request).await.unwrap();
		let status = answer.status();
		let said = to_bytes(answer.into_body(), 4096).await.unwrap();
		(status, String::from_utf8(said.to_vec()).unwrap())
	}
}

#[tokio::test]
async fn what_an_app_was_asked_by_the_end_is_paid_when_it_answers_after_it() {
	let tick = Duration::milliseconds(1);
	for how in ANSWERS {
		for status in ["funded", "ended"] {
			for (end, outcome) in [
				(tick, "won"),
				(Duration::zero(), "won"),
				(-tick, "pool_closed"),
			] {
				let walk = Walk::new(planted_rewards(), ConfirmationMode::Pull).await;
				let bea = walk.walker("bea").await;
				let asked = walk.asks(&bea).await;
				change_pool(&walk.world, &walk.action, |pool| {
					status.clone_into(&mut pool.status);
					pool.expires_at = asked + end;
					pool.refund_after = asked + Duration::days(3);
				})
				.await;
				walk.answer(&bea, how).await;
				assert!(received_at(&walk.world, &bea.attempt).await > asked);
				assert_outcome(&walk.world, &bea.attempt, outcome).await;
			}
		}
	}
}

/// Asking early and letting that fail doesn't keep a place in the reward.
#[tokio::test]
async fn whoever_asks_their_app_again_after_the_end_is_not_paid() {
	for how in ANSWERS {
		for (again_after_the_end, outcome) in [(false, "won"), (true, "pool_closed")] {
			let walk = Walk::new(planted_rewards(), ConfirmationMode::Pull).await;
			let bea = walk.walker("bea").await;
			walk.asks(&bea).await;
			// The last call there is.
			walk.call(&bea, 12, 500, "").await;
			if !again_after_the_end {
				walk.asks(&bea).await;
			}
			end_reward(&walk.world, &walk.ada, &walk.action).await;
			if again_after_the_end {
				walk.asks(&bea).await;
			}
			walk.answer(&bea, how).await;
			assert_outcome(&walk.world, &bea.attempt, outcome).await;
		}
	}
}

#[tokio::test]
async fn nobody_is_paid_once_refunds_open_however_early_they_asked_their_app() {
	for how in ANSWERS {
		for (refunds_open, outcome) in [(false, "won"), (true, "pool_closed")] {
			let walk = Walk::new(planted_rewards(), ConfirmationMode::Pull).await;
			let bea = walk.walker("bea").await;
			walk.asks(&bea).await;
			end_reward(&walk.world, &walk.ada, &walk.action).await;
			if refunds_open {
				change_pool(&walk.world, &walk.action, |pool| {
					pool.refund_after = Utc::now();
				})
				.await;
			}
			walk.answer(&bea, how).await;
			assert_outcome(&walk.world, &bea.attempt, outcome).await;
		}
	}
}

#[tokio::test]
async fn an_answer_after_the_end_keeps_to_the_limits_of_the_reward() {
	for how in ANSWERS {
		let walk = Walk::new(planted_rewards(), ConfirmationMode::Pull).await;
		let world = &walk.world;
		let [bea, cal, dot] = [
			walk.walker("bea").await,
			walk.walker("cal").await,
			walk.walker("dot").await,
		];
		for who in [&bea, &cal, &dot] {
			walk.asks(who).await;
		}
		// Cal already won the most that one person can.
		let pool = pool_row(world, &walk.action).await;
		assert_eq!(pool.max_wins_per_account, 1);
		verily_rewards::store::reserve_payout(
			&world.db.system("plant an earlier reservation"),
			&world.rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			cal.person.account().uuid(),
			Utc::now(),
		)
		.await
		.unwrap();
		change_pool(world, &walk.action, |pool| pool.max_payouts = 2).await;
		end_reward(world, &walk.ada, &walk.action).await;
		for (who, outcome) in [(&cal, "account_limit"), (&bea, "won"), (&dot, "pool_empty")] {
			walk.answer(who, how).await;
			assert_outcome(world, &who.attempt, outcome).await;
		}
		assert_eq!(pool_row(world, &walk.action).await.payouts_reserved, 2);
	}
}

/// Half of them are answered by the call to the App and half by a confirmation, all
/// in the same moment.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_late_answers_test with PostGIS"]
async fn postgres_answers_that_arrive_at_once_keep_to_the_limits_of_the_reward() {
	const PEOPLE: usize = 8;
	// More than one half of them, so each way has to pay somebody.
	const PAYOUTS: i64 = 5;
	const TRIES: usize = 100;
	let world = world_on(empty_postgres("verily_late_answers_test").await);
	let walk = Walk::on(world, ConfirmationMode::Pull).await;
	let mut walkers = Vec::new();
	for (n, how) in ANSWERS.into_iter().cycle().take(PEOPLE).enumerate() {
		let who = walk.walker(&format!("walker-{n}")).await;
		walk.asks(&who).await;
		let check = walk.waiting(&who).await.id;
		if matches!(how, Answer::ByConfirming) {
			walk.call(&who, 1, 200, r#"{"verdict":"pending"}"#).await;
		}
		walkers.push((who, how, check));
	}
	change_pool(&walk.world, &walk.action, |pool| pool.max_payouts = PAYOUTS).await;
	end_reward(&walk.world, &walk.ada, &walk.action).await;

	futures_util::future::join_all(walkers.iter().map(async |(who, how, check)| {
		let happened = Utc::now();
		// Whoever was in another's way tries again, like Verily's job and an App.
		for _ in 0..TRIES {
			match how {
				Answer::ToTheCall => {
					let accepted = r#"{"verdict":"accepted"}"#;
					match walk.call_about(*check, 1, 200, accepted).await {
						Ok(()) => return,
						Err(error) => assert!(error.is_contended(), "{error:?}"),
					}
				}
				Answer::ByConfirming => {
					let (status, said) = walk.send(who, Some(&who.attempt), happened).await;
					if status == StatusCode::ACCEPTED {
						return;
					}
					assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{said}");
				}
			}
		}
		panic!("{how:?} didn't get through in {TRIES} tries");
	}))
	.await;

	let mut won = 0;
	for (who, how, _) in &walkers {
		let outcome = attempt_row(&walk.world, &who.attempt).await.reward_outcome;
		let outcome = outcome.unwrap_or_else(|| panic!("{how:?} settled nothing"));
		assert!(
			["won", "pool_empty"].contains(&outcome.as_str()),
			"{how:?}: {outcome}"
		);
		assert_outcome(&walk.world, &who.attempt, &outcome).await;
		won += i64::from(outcome == "won");
	}
	assert_eq!(won, PAYOUTS);
	let pool = pool_row(&walk.world, &walk.action).await;
	assert_eq!(pool.payouts_reserved, PAYOUTS);
}

/// Nobody asked it, so nobody but the App says when that was.
#[tokio::test]
async fn what_an_app_confirms_by_itself_is_paid_only_if_it_arrives_by_the_end() {
	for (end, outcome) in [
		(None, "won"),
		(Some("funded"), "pool_closed"),
		(Some("ended"), "pool_closed"),
	] {
		let walk = Walk::new(planted_rewards(), ConfirmationMode::Push).await;
		let bea = walk.walker("bea").await;
		let happened = Utc::now();
		if let Some(status) = end {
			change_pool(&walk.world, &walk.action, |pool| {
				status.clone_into(&mut pool.status);
				pool.expires_at = happened + Duration::milliseconds(1);
				pool.refund_after = happened + Duration::days(3);
			})
			.await;
			tokio::time::sleep(std::time::Duration::from_millis(5)).await;
		}
		walk.confirm(&bea, None, happened).await;
		assert_outcome(&walk.world, &bea.attempt, outcome).await;
	}
}

#[tokio::test]
async fn a_large_reward_waits_for_a_reviewer_only_if_the_app_was_asked_in_time() {
	for how in ANSWERS {
		for in_time in [true, false] {
			let mut rewards = planted_rewards();
			rewards.review_threshold_atoms = 1;
			let walk = Walk::new(rewards, ConfirmationMode::Pull).await;
			let rex = walk.world.person("rex@example.com").await;
			walk.world.grant_reviewer(&rex).await;
			let bea = walk.walker("bea").await;
			if in_time {
				walk.asks(&bea).await;
			}
			end_reward(&walk.world, &walk.ada, &walk.action).await;
			if !in_time {
				walk.asks(&bea).await;
			}
			walk.answer(&bea, how).await;
			if !in_time {
				assert_outcome(&walk.world, &bea.attempt, "pool_closed").await;
				continue;
			}
			let waits = attempt_row(&walk.world, &bea.attempt).await;
			assert_eq!(waits.status, "pending_review", "{how:?}");
			let queue = walk.world.call(&rex.identity, ListReviewQueue {}).await;
			let pays: Vec<_> = queue.unwrap().into_iter().map(|row| row.pays).collect();
			assert_eq!(pays, [Some("2.5 USDC".to_owned())], "{how:?}");
			decide_all(&walk.world, &rex, true).await;
			assert_outcome(&walk.world, &bea.attempt, "won").await;
		}
	}
}

/// Nobody can overrule an App, but a reviewer who turned down a large reward can
/// be wrong about it.
#[tokio::test]
async fn an_appeal_about_what_an_app_confirmed_after_the_end_pays_what_it_names() {
	for how in ANSWERS {
		for (refunds_open, label, outcome) in [
			(false, Some("2.5 USDC"), "won"),
			(true, None, "pool_closed"),
		] {
			let mut rewards = planted_rewards();
			rewards.review_threshold_atoms = 1;
			let walk = Walk::new(rewards, ConfirmationMode::Pull).await;
			let world = &walk.world;
			let rex = world.person("rex@example.com").await;
			world.grant_reviewer(&rex).await;
			let bea = walk.walker("bea").await;
			walk.asks(&bea).await;
			end_reward(world, &walk.ada, &walk.action).await;
			walk.answer(&bea, how).await;
			decide_all(world, &rex, false).await;
			assert_eq!(attempt_row(world, &bea.attempt).await.status, "rejected");
			let appeal = SubmitAppeal {
				attempt_id: bea.attempt.clone(),
				reason: "I was there.".to_owned(),
			};
			let appeal = world.call(&bea.person.identity, appeal).await.unwrap();
			if refunds_open {
				change_pool(world, &walk.action, |pool| pool.refund_after = Utc::now()).await;
			}
			let listed = world
				.call(&rex.identity, ListReviewAppeals { after: None })
				.await;
			assert_eq!(listed.unwrap()[0].reward_label.as_deref(), label);
			let accept = ResolveAppeal {
				appeal_id: appeal.id,
				overturn: true,
				note: "We saw you.".to_owned(),
			};
			world.call(&rex.identity, accept).await.unwrap();
			assert_outcome(world, &bea.attempt, outcome).await;
		}
	}
}

/// People who are partway through stop there, but asking was all they had to do.
#[tokio::test]
async fn what_an_app_was_asked_before_a_pause_is_still_paid() {
	for how in ANSWERS {
		let walk = Walk::new(planted_rewards(), ConfirmationMode::Pull).await;
		let bea = walk.walker("bea").await;
		walk.asks(&bea).await;
		let pause = PauseAction {
			action_id: walk.action.clone(),
			paused: true,
		};
		walk.world.call(&walk.ada.identity, pause).await.unwrap();
		walk.answer(&bea, how).await;
		assert_outcome(&walk.world, &bea.attempt, "won").await;
	}
}

#[tokio::test]
async fn a_creator_sees_how_many_rewards_were_taken_even_after_taking_the_rest_back() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let cal = world.person("cal@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let action = live_action(&world, &ada, vec![ProofKind::Photo]).await;
	let total = pool_row(&world, &action).await.max_payouts;
	let uptake = async || {
		let page = detail(&world, &ada, &action).await.uptake;
		let rows = world.call(&ada.identity, ListMyActions {}).await.unwrap();
		assert_eq!(rows[0].uptake, page, "the list and the page agree");
		page.unwrap()
	};
	let expected = |started, checked, verified, refused, taken| ActionUptake {
		people_started: started,
		being_checked: checked,
		verified,
		not_accepted: refused,
		payouts: Some(PayoutsTaken { taken, total }),
	};
	assert_eq!(uptake().await, expected(0, 0, 0, 0, 0));
	let limit = |won| Some(WinLimit { won, most: 1 });

	let (accepted, proofs) = start(&world, &bea, &action).await;
	assert_eq!(uptake().await, expected(1, 0, 0, 0, 0));
	send(&world, &bea, &accepted, &proofs[0]).await;
	complete(&world, &bea, &accepted).await;
	assert_eq!(uptake().await, expected(1, 1, 0, 0, 0));
	assert_eq!(detail(&world, &bea, &action).await.win_limit, limit(0));
	decide_all(&world, &rex, true).await;
	assert_eq!(uptake().await, expected(1, 0, 1, 0, 1));
	// She has had hers, and that is nothing to do with anyone else.
	assert_eq!(detail(&world, &bea, &action).await.win_limit, limit(1));
	assert_eq!(detail(&world, &cal, &action).await.win_limit, limit(0));

	let (refused, _) = start(&world, &cal, &action).await;
	send(&world, &cal, &refused, &proofs[0]).await;
	complete(&world, &cal, &refused).await;
	decide_all(&world, &rex, false).await;
	assert_eq!(uptake().await, expected(2, 0, 1, 1, 1));

	end_reward(&world, &ada, &action).await;
	assert_eq!(uptake().await, expected(2, 0, 1, 1, 1));

	// An appeal changes the count once it is answered, not when it is asked.
	let appeal = world
		.call(
			&cal.identity,
			SubmitAppeal {
				attempt_id: refused.clone(),
				reason: "The oak is on the left.".to_owned(),
			},
		)
		.await
		.unwrap();
	assert_eq!(uptake().await, expected(2, 0, 1, 1, 1));
	world
		.call(
			&ada.identity,
			ResolveAppeal {
				appeal_id: appeal.id,
				overturn: true,
				note: "It is there after all.".to_owned(),
			},
		)
		.await
		.unwrap();
	assert_eq!(uptake().await, expected(2, 0, 2, 0, 2));

	// Taking back the rest gives out no more of them, and takes none back.
	planted(&world).set_time((Utc::now() + Duration::days(365)).timestamp());
	prepare_close(&world, &ada.identity, &action).await.unwrap();
	assert_eq!(uptake().await, expected(2, 0, 2, 0, 2));
	let escrow = pool_row(&world, &action).await.escrow_address.unwrap();
	planted(&world).remove(&escrow.parse().unwrap());
	let closed = confirm_close(&world, &ada.identity, &action).await.unwrap();
	assert_eq!(closed.status, "closed");
	assert_eq!(uptake().await, expected(2, 0, 2, 0, 2));

	// The people who took them are told nothing about the others.
	assert_eq!(detail(&world, &bea, &action).await.uptake, None);
}

#[tokio::test]
async fn a_draft_reports_where_the_action_stands_at_every_step() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let mut draft = rewarded_draft("Find the oak");
	draft.reward_amount.clear();
	let id = world
		.call(&ada.identity, save_draft(draft))
		.await
		.unwrap()
		.id;
	assert_eq!(reload(&world, &ada, &id).await.status, DraftStatus::Draft);
	world
		.call(
			&ada.identity,
			PublishAction {
				action_id: id.clone(),
				revision: 1,
				with_reward: false,
			},
		)
		.await
		.unwrap();
	assert_eq!(reload(&world, &ada, &id).await.status, DraftStatus::Live);
	for (paused, status) in [(true, DraftStatus::Paused), (false, DraftStatus::Live)] {
		world
			.call(
				&ada.identity,
				PauseAction {
					action_id: id.clone(),
					paused,
				},
			)
			.await
			.unwrap();
		assert_eq!(reload(&world, &ada, &id).await.status, status);
	}
	// Nothing in the app completes an action yet, so set the row itself.
	let sys = world.db.system("complete an action");
	let mut row = ActionRow::query().first(&sys).await.unwrap().unwrap();
	"completed".clone_into(&mut row.status);
	row.save(&sys).await.unwrap();
	assert_eq!(
		reload(&world, &ada, &id).await.status,
		DraftStatus::Completed
	);
}

#[tokio::test]
async fn a_forged_status_neither_publishes_a_draft_nor_reopens_a_live_action() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let mut draft = rewarded_draft("Find the oak");
	draft.reward_amount.clear();
	draft.status = DraftStatus::Live;
	let id = world
		.call(&ada.identity, save_draft(draft))
		.await
		.unwrap()
		.id;
	let mut saved = reload(&world, &ada, &id).await;
	assert_eq!(saved.status, DraftStatus::Draft);

	saved.status = DraftStatus::Completed;
	world.call(&ada.identity, save_draft(saved)).await.unwrap();
	assert_eq!(reload(&world, &ada, &id).await.status, DraftStatus::Draft);

	world
		.call(
			&ada.identity,
			PublishAction {
				action_id: id.clone(),
				revision: 2,
				with_reward: false,
			},
		)
		.await
		.unwrap();
	let live = reload(&world, &ada, &id).await;
	let mut forged = live.clone();
	forged.status = DraftStatus::Draft;
	"Changed after publishing".clone_into(&mut forged.title);
	assert_invalid(
		world.call(&ada.identity, save_draft(forged)).await,
		"rewardTermsLocked",
	);
	assert_eq!(reload(&world, &ada, &id).await, live);
}
