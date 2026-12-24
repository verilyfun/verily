//! Funding, index, and review invariants against an in-memory database.

use chrono::{Duration, Utc};
use leptoskit_db::Db;
use solana_kit_associated_token_account::{
	AssociatedTokenSeeds, PROGRAM as ASSOCIATED_TOKEN_PROGRAM, SYSTEM_PROGRAM, TOKEN_PROGRAM,
};
use solana_kit_core::Address;
use solana_kit_core::crypto::Keypair;
use solana_kit_core::transaction::{Transaction, Version};
use uuid::Uuid;
use verily_rewards::config::{DEVNET_USDC_MINT, MAINNET_USDC_MINT};
use verily_rewards::decide::{DecodedEscrow, encode_escrow, escrow_address};
use verily_rewards::gateway::{PlantedGateway, RawAccount};
use verily_rewards::schema::{ActionRow, RewardPayoutRow, RewardPoolRow};
use verily_rewards::store::{
	RewardsError, confirm_funding, create_action, create_wallet_challenge, end_early,
	link_payout_wallet, prepare_funding, publish_action, release_payout, reserve_payout,
	reward_pool,
};
use verily_rewards::{Gateway, ReleaseCode, ReleaseOutcome, Rewards, RunMode};
use verily_shared::{
	ActionAuthoringProblem, ActionDefinitionStatus, ActionRecurrence, ActionRequirementDraft,
	ActionRequirementKind, CreateActionDefinitionRequest, RewardPayoutStatus, RewardPoolStatus,
	RewardProblem, RewardTermsDraft, Timestamp,
};

fn request(key: &str) -> CreateActionDefinitionRequest {
	CreateActionDefinitionRequest {
		action_key: key.to_owned(),
		title: "Plant a tree".to_owned(),
		description: "Plant it.".to_owned(),
		recurrence: ActionRecurrence::Once,
		time_zone: "UTC".to_owned(),
		max_verified_completions: None,
		opens_at: None,
		closes_at: None,
		requirements: vec![ActionRequirementDraft::new(
			"photo",
			ActionRequirementKind::Photo,
			"Photo",
			"Take the photo in the app.",
			true,
		)],
		reward: Some(RewardTermsDraft {
			amount_per_payout: 1_000,
			max_payouts: 2,
			max_wins_per_account: 2,
			expires_at: Utc::now() + Duration::days(2),
			refund_delay_days: 3,
		}),
	}
}

fn rewards() -> Rewards {
	let secrets = verily_rewards::config::secrets_from_pairs([(
		"VERILY_REWARD_REVIEW_THRESHOLD_ATOMS",
		"25",
	)]);
	Rewards::from_secrets(&secrets, RunMode::Test)
		.unwrap()
		.with_arbiter(Address::from_bytes([4; 32]))
		.with_planted(PlantedGateway::new())
		.unwrap()
}

#[tokio::test]
async fn publish_waits_for_chain_state_and_an_index_is_assigned_once() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let created = create_action(&db, &rewards, creator, "Ada", &request("plant"))
		.await
		.unwrap();
	let summary = created.reward.unwrap();
	assert_eq!(summary.mint, DEVNET_USDC_MINT);
	assert!(
		publish_action(&db, &rewards, creator, created.id, created.revision)
			.await
			.is_err()
	);

	let creator_wallet = Address::from_bytes([3; 32]);
	let plan = prepare_funding(
		&db,
		&rewards,
		creator,
		created.id,
		&creator_wallet.to_string(),
	)
	.await
	.unwrap();
	assert!(
		confirm_funding(&db, &rewards, creator, created.id, "local-dev-1")
			.await
			.is_err()
	);
	let waiting = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(waiting.status, RewardPoolStatus::AwaitingFunding);
	assert!(waiting.funding_signature.is_none());

	plant(&rewards, &waiting, creator_wallet);
	let funded = confirm_funding(&db, &rewards, creator, created.id, "local-dev-1")
		.await
		.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);
	assert!(funded.funding_signature.is_none());
	assert!(funded.escrow_verified());

	let published = publish_action(&db, &rewards, creator, created.id, created.revision)
		.await
		.unwrap();
	assert_eq!(published.status, ActionDefinitionStatus::Active);

	let attempt = Uuid::new_v4();
	let first = reserve_payout(&db, &rewards, plan.pool_id, attempt, creator, Utc::now())
		.await
		.unwrap();
	let again = reserve_payout(&db, &rewards, plan.pool_id, attempt, creator, Utc::now())
		.await
		.unwrap();
	assert_eq!(first.payout_index, 0);
	assert_eq!(again.payout_index, first.payout_index);
	assert_eq!(again.view.id, first.view.id);
	let second = reserve_payout(
		&db,
		&rewards,
		plan.pool_id,
		Uuid::new_v4(),
		creator,
		Utc::now(),
	)
	.await
	.unwrap();
	assert_eq!(second.payout_index, 1);

	let release = release_payout(&db, &rewards, first.view.id).await.unwrap();
	assert_ne!(release.payout.status, RewardPayoutStatus::Released);
	assert!(matches!(
		release.outcome,
		ReleaseOutcome::Failed {
			code: ReleaseCode::ReleaseRejected,
			retryable: false,
		}
	));
}

/// What publishing writes to an action.
#[derive(Debug, PartialEq)]
struct Published {
	status: String,
	revision: i64,
	published_at: Option<Timestamp>,
	updated_at: Timestamp,
}

async fn stored(db: &leptoskit_db::Db) -> Published {
	let action = ActionRow::query().one(db).await.unwrap();
	Published {
		status: action.status,
		revision: action.revision,
		published_at: action.published_at,
		updated_at: action.updated_at,
	}
}

async fn force_status(db: &leptoskit_db::Db, status: &str) -> Published {
	let mut action = ActionRow::query().one(db).await.unwrap();
	action.status = status.to_owned();
	action.save(db).await.unwrap();
	stored(db).await
}

#[tokio::test]
async fn a_publish_happens_once_and_only_from_a_draft_or_a_pause() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let mut unrewarded = request("walk");
	unrewarded.reward = None;
	let created = create_action(&db, &rewards, creator, "Ada", &unrewarded)
		.await
		.unwrap();
	publish_action(&db, &rewards, creator, created.id, created.revision)
		.await
		.unwrap();
	let live = stored(&db).await;
	assert_eq!((live.status.as_str(), live.revision), ("active", 2));
	assert!(live.published_at.is_some());

	// A retried request still carries the revision it read before publishing.
	for revision in [created.revision, live.revision] {
		let again = publish_action(&db, &rewards, creator, created.id, revision)
			.await
			.unwrap();
		assert_eq!(again.status, ActionDefinitionStatus::Active);
		assert_eq!(again.revision, live.revision);
		assert_eq!(stored(&db).await, live);
	}

	// Resuming is a new revision of an action that was published before.
	force_status(&db, "paused").await;
	publish_action(&db, &rewards, creator, created.id, live.revision)
		.await
		.unwrap();
	let resumed = stored(&db).await;
	assert_eq!((resumed.status.as_str(), resumed.revision), ("active", 3));
	assert_eq!(resumed.published_at, live.published_at);

	let completed = force_status(&db, "completed").await;
	assert!(matches!(
		publish_action(&db, &rewards, creator, created.id, completed.revision).await,
		Err(RewardsError::Conflict("revisionCompleted"))
	));
	assert_eq!(stored(&db).await, completed);

	let unknown = force_status(&db, "archived").await;
	assert!(matches!(
		publish_action(&db, &rewards, creator, created.id, unknown.revision).await,
		Err(RewardsError::Store)
	));
	assert_eq!(stored(&db).await, unknown);
}

#[tokio::test]
async fn a_paused_action_without_a_funded_escrow_does_not_publish() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let created = create_action(&db, &rewards, creator, "Ada", &request("plant"))
		.await
		.unwrap();
	let paused = force_status(&db, "paused").await;
	// A pool status this server cannot read is not a funded one.
	for pool_status in ["draft", "awaitingFunding", "unknown"] {
		let mut pool = RewardPoolRow::query().one(&db).await.unwrap();
		pool.status = pool_status.to_owned();
		pool.save(&db).await.unwrap();
		assert!(
			matches!(
				publish_action(&db, &rewards, creator, created.id, paused.revision).await,
				Err(RewardsError::Authoring(
					ActionAuthoringProblem::RewardNotFunded
				))
			),
			"{pool_status}"
		);
		assert_eq!(stored(&db).await, paused);
	}
}

#[tokio::test]
async fn production_refuses_the_planted_gateway() {
	let secrets = verily_rewards::config::secrets_from_pairs(std::iter::empty::<(&str, &str)>());
	let rewards = Rewards::from_secrets(&secrets, RunMode::Production).unwrap();
	assert!(rewards.with_planted(PlantedGateway::new()).is_err());
	let mode = verily_rewards::config::secrets_from_pairs([(
		"VERILY_REWARD_ESCROW_MODE",
		"local-development",
	)]);
	assert!(Rewards::from_secrets(&mode, RunMode::Production).is_err());
}

#[tokio::test]
async fn linking_a_wallet_checks_the_signature_and_does_not_fund_anything() {
	let db = leptoskit_db::testing::sqlite().await;
	let account = Uuid::new_v4();
	let key = Keypair::from_seed(&[9; 32]);
	let challenge = create_wallet_challenge(&db, account, &key.address().to_string())
		.await
		.unwrap();
	let signature = key.sign(challenge.message.as_bytes());
	let linked = link_payout_wallet(
		&db,
		account,
		&key.address().to_string(),
		&signature.to_string(),
	)
	.await
	.unwrap();
	assert_eq!(linked.wallet_address, key.address().to_string());
	assert!(
		link_payout_wallet(
			&db,
			account,
			&key.address().to_string(),
			&key.sign(b"other").to_string()
		)
		.await
		.is_err()
	);
}

fn plant(rewards: &Rewards, pool: &verily_shared::RewardPoolView, creator: Address) {
	plant_with_releases(rewards, pool, creator, 0);
}

fn plant_with_releases(
	rewards: &Rewards,
	pool: &verily_shared::RewardPoolView,
	creator: Address,
	bits: u8,
) {
	let Gateway::Planted(planted) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let program = rewards.program_id();
	let mint = rewards.mint_address();
	let arbiter = rewards.arbiter_address().unwrap();
	let escrow: Address = pool.escrow_address.clone().unwrap().parse().unwrap();
	let pool_id = *pool.pool_id.as_bytes();
	let (derived, bump) = escrow_address(&program, &creator, &pool_id).unwrap();
	assert_eq!(derived, escrow);
	let vault = AssociatedTokenSeeds {
		owner: escrow,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.unwrap()
	.address();
	let delay = u32::try_from((pool.refund_after - pool.expires_at).num_seconds()).unwrap();
	let mut released = [0; 256];
	released[0] = bits;
	let decoded = DecodedEscrow {
		creator,
		arbiter,
		mint,
		vault,
		pool_id,
		amount_per_payout: u64::try_from(pool.amount_per_payout).unwrap(),
		max_payouts: u16::try_from(pool.max_payouts).unwrap(),
		released_count: u16::try_from(bits.count_ones()).unwrap(),
		expires_at: pool.expires_at.timestamp(),
		refund_delay: delay,
		refund_after: pool.refund_after.timestamp(),
		bump,
		released,
	};
	let mut vault_data = vec![0u8; 165];
	vault_data[0..32].copy_from_slice(mint.as_bytes());
	vault_data[32..64].copy_from_slice(escrow.as_bytes());
	vault_data[64..72].copy_from_slice(
		&(decoded.amount_per_payout * u64::from(decoded.max_payouts)).to_le_bytes(),
	);
	vault_data[108] = 1;
	planted.insert(
		escrow,
		RawAccount {
			owner: program,
			data: encode_escrow(&decoded).to_vec(),
			executable: false,
		},
	);
	planted.insert(
		vault,
		RawAccount {
			owner: TOKEN_PROGRAM,
			data: vault_data,
			executable: false,
		},
	);
}

#[tokio::test]
async fn retries_reconcile_only_the_reserved_bit_and_count_it_once() {
	let db = leptoskit_db::testing::sqlite().await;
	let mut rewards = rewards();
	rewards.review_threshold_atoms = 1_000;
	let creator = Uuid::new_v4();
	let wallet = Address::from_bytes([3; 32]);
	let action = create_action(&db, &rewards, creator, "Ada", &request("retry"))
		.await
		.unwrap();
	prepare_funding(&db, &rewards, creator, action.id, &wallet.to_string())
		.await
		.unwrap();
	let pool = reward_pool(&db, creator, action.id).await.unwrap();
	plant(&rewards, &pool, wallet);
	confirm_funding(&db, &rewards, creator, action.id, "funding")
		.await
		.unwrap();
	let account = Uuid::new_v4();
	reserve_payout(
		&db,
		&rewards,
		pool.pool_id,
		Uuid::new_v4(),
		account,
		Utc::now(),
	)
	.await
	.unwrap();
	let attempt = Uuid::new_v4();
	let second = reserve_payout(&db, &rewards, pool.pool_id, attempt, account, Utc::now())
		.await
		.unwrap();
	assert_eq!(second.payout_index, 1);
	let key = Keypair::from_seed(&[7; 32]);
	let address = key.address().to_string();
	let challenge = create_wallet_challenge(&db, account, &address)
		.await
		.unwrap();
	let signature = key.sign(challenge.message.as_bytes()).to_string();
	link_payout_wallet(&db, account, &address, &signature)
		.await
		.unwrap();

	let id = second.view.id;
	plant_with_releases(&rewards, &pool, wallet, 0b01);
	let retry = release_payout(&db, &rewards, id).await.unwrap();
	assert_eq!(retry.payout.status, RewardPayoutStatus::Releasing);
	assert_eq!(
		retry.outcome,
		ReleaseOutcome::Failed {
			code: ReleaseCode::SignerUnavailable,
			retryable: true
		}
	);
	assert_eq!(
		reward_pool(&db, creator, action.id)
			.await
			.unwrap()
			.payouts_released,
		0
	);
	plant_with_releases(&rewards, &pool, wallet, 0b11);
	let (left, right) = tokio::join!(
		release_payout(&db, &rewards, id),
		release_payout(&db, &rewards, id)
	);
	let mut settled = 0;
	for result in [left, right] {
		match result {
			Ok(report) => {
				assert_eq!(report.outcome, ReleaseOutcome::AlreadyReleased);
				assert_eq!(report.payout.status, RewardPayoutStatus::Released);
				assert_eq!(report.payout.recipient_wallet.as_ref(), Some(&address));
				settled += 1;
			}
			Err(error) => assert!(matches!(error, RewardsError::Conflict("payoutInFlight"))),
		}
	}
	assert_ne!(settled, 0);
	let stored = reward_pool(&db, creator, action.id).await.unwrap();
	assert_eq!((stored.payouts_reserved, stored.payouts_released), (2, 1));
	let again = reserve_payout(&db, &rewards, pool.pool_id, attempt, account, Utc::now())
		.await
		.unwrap();
	assert_eq!(again.payout_index, 1);
	assert_eq!(again.view.id, id);
}

#[tokio::test]
async fn requirement_ids_survive_a_save_and_an_unfunded_reward_is_the_creators_alone() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let created = create_action(&db, &rewards, creator, "Ada", &request("ids"))
		.await
		.unwrap();
	let action = verily_rewards::schema::ActionRow::query()
		.one(&db)
		.await
		.unwrap();
	let before = verily_rewards::store::requirements(&action).unwrap();
	assert_eq!(before.len(), 1);
	assert_eq!(before[0].id, created.requirements[0].id);

	let saved = verily_rewards::save_action(
		&db,
		&rewards,
		creator,
		created.id,
		created.revision,
		&request("ids"),
	)
	.await
	.unwrap();
	assert_eq!(saved.requirements[0].id, before[0].id);

	let action = verily_rewards::schema::ActionRow::query()
		.one(&db)
		.await
		.unwrap();
	let mine = verily_rewards::store::opportunity(&db, &rewards, &action, creator)
		.await
		.unwrap();
	assert!(mine.viewer_is_creator && mine.reward.is_some());
	let theirs = verily_rewards::store::opportunity(&db, &rewards, &action, Uuid::new_v4())
		.await
		.unwrap();
	assert!(!theirs.viewer_is_creator);
	assert!(
		theirs.reward.is_none(),
		"a pool nobody funded is not advertised"
	);
}

/// The single instruction a base64 creator transaction carries, with its
/// account positions resolved to addresses.
struct CreatorInstruction {
	program: Address,
	accounts: Vec<Address>,
	data: Vec<u8>,
}

fn decode_creator_transaction(wire: &str) -> (Transaction, CreatorInstruction) {
	use base64::Engine;

	let bytes = base64::engine::general_purpose::STANDARD
		.decode(wire)
		.expect("base64 wire transaction");
	let tx = Transaction::decode(&bytes).expect("v0 transaction packet");
	let decoded = {
		let instruction = tx
			.message()
			.instructions()
			.first()
			.expect("one instruction");
		CreatorInstruction {
			program: tx.message().static_accounts()[usize::from(instruction.program_index())],
			accounts: instruction
				.accounts()
				.iter()
				.map(|index| tx.message().static_accounts()[usize::from(*index)])
				.collect(),
			data: instruction.data().to_vec(),
		}
	};
	(tx, decoded)
}

#[tokio::test]
async fn funding_and_ending_carry_the_creator_signer_and_the_program_accounts() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let wallet = Address::from_bytes([3; 32]);
	let created = create_action(&db, &rewards, creator, "Ada", &request("wire"))
		.await
		.unwrap();

	let plan = prepare_funding(&db, &rewards, creator, created.id, &wallet.to_string())
		.await
		.unwrap();
	let (tx, instruction) = decode_creator_transaction(&plan.unsigned_transaction);
	assert_eq!(tx.message().version(), Version::V0);
	assert_eq!(tx.message().signers(), core::slice::from_ref(&wallet));
	assert_eq!(tx.signatures().len(), 1);
	assert!(tx.signatures().iter().all(Option::is_none));
	assert_eq!(instruction.program, rewards.program_id());

	let escrow: Address = plan.escrow_address.parse().unwrap();
	let mint = rewards.mint_address();
	let vault = AssociatedTokenSeeds {
		owner: escrow,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.unwrap()
	.address();
	let creator_token = AssociatedTokenSeeds {
		owner: wallet,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.unwrap()
	.address();
	assert_eq!(
		instruction.accounts,
		vec![
			wallet,
			escrow,
			vault,
			creator_token,
			mint,
			TOKEN_PROGRAM,
			ASSOCIATED_TOKEN_PROGRAM,
			SYSTEM_PROGRAM,
		]
	);
	let data = instruction.data;
	assert_eq!(data.len(), 71);
	assert_eq!(data[0], verily_rewards::chain::OPEN_ESCROW_DISCRIMINATOR);
	assert_eq!(&data[1..17], &plan.pool_id.as_bytes()[..]);
	assert_eq!(
		&data[17..49],
		&rewards.arbiter_address().unwrap().as_bytes()[..]
	);
	assert_eq!(u64::from_le_bytes(data[49..57].try_into().unwrap()), 1_000);
	assert_eq!(u16::from_le_bytes(data[57..59].try_into().unwrap()), 2);
	assert_eq!(
		i64::from_le_bytes(data[59..67].try_into().unwrap()),
		plan.expires_at.timestamp()
	);
	assert_eq!(
		u32::from_le_bytes(data[67..71].try_into().unwrap()),
		259_200
	);

	// Re-preparing with the same wallet is the same plan, and the pool is
	// still waiting for chain state.
	let again = prepare_funding(&db, &rewards, creator, created.id, &wallet.to_string())
		.await
		.unwrap();
	assert_eq!(again.unsigned_transaction, plan.unsigned_transaction);
	assert_eq!(again.escrow_address, plan.escrow_address);
	let waiting = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(waiting.status, RewardPoolStatus::AwaitingFunding);
	assert!(waiting.funding_signature.is_none());

	plant(&rewards, &waiting, wallet);
	confirm_funding(&db, &rewards, creator, created.id, "signature")
		.await
		.unwrap();

	let ended = end_early(&db, &rewards, creator, created.id).await.unwrap();
	let (tx, instruction) = decode_creator_transaction(&ended.unsigned_transaction);
	assert_eq!(tx.message().signers(), core::slice::from_ref(&wallet));
	assert!(tx.signatures().iter().all(Option::is_none));
	assert_eq!(instruction.program, rewards.program_id());
	assert_eq!(instruction.accounts, vec![wallet, escrow]);
	assert_eq!(
		instruction.data,
		vec![verily_rewards::chain::END_EARLY_DISCRIMINATOR]
	);
	assert_eq!(ended.refund_after - ended.expires_at, Duration::days(3));

	let pool = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(pool.status, RewardPoolStatus::Ended);
	assert_eq!(pool.expires_at.timestamp(), ended.expires_at.timestamp());
	assert!(end_early(&db, &rewards, creator, created.id).await.is_err());
	assert_eq!(
		reward_pool(&db, creator, created.id)
			.await
			.unwrap()
			.expires_at
			.timestamp(),
		ended.expires_at.timestamp()
	);
}

#[tokio::test]
async fn an_expired_pool_is_not_offered_a_funding_transaction() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let wallet = Address::from_bytes([3; 32]);
	let created = create_action(&db, &rewards, creator, "Ada", &request("expired"))
		.await
		.unwrap();
	let now = Utc::now();
	let mut pool = verily_rewards::schema::RewardPoolRow::query()
		.one(&db)
		.await
		.unwrap();
	pool.expires_at = now;
	pool.refund_after = now + Duration::days(3);
	pool.save(&db).await.unwrap();

	let error = prepare_funding(&db, &rewards, creator, created.id, &wallet.to_string())
		.await
		.unwrap_err();
	assert!(matches!(
		error,
		RewardsError::Reward(RewardProblem::EscrowMismatch)
	));
	let draft = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(draft.status, RewardPoolStatus::Draft);
	assert!(draft.escrow_address.is_none());
}

#[tokio::test]
async fn a_gateway_with_no_chain_leaves_the_pool_untouched() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let live = rewards();
	let wallet = Address::from_bytes([3; 32]);
	let created = create_action(&db, &live, creator, "Ada", &request("no-chain"))
		.await
		.unwrap();
	let closed = Rewards::closed().unwrap();

	let error = prepare_funding(&db, &closed, creator, created.id, &wallet.to_string())
		.await
		.unwrap_err();
	assert!(matches!(error, RewardsError::Unavailable));
	let draft = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(draft.status, RewardPoolStatus::Draft);
	assert!(draft.creator_wallet.is_none());
	assert!(draft.escrow_address.is_none());

	// Fund the pool through the working gateway, then refuse to end it on a
	// server that has no chain to build the creator's transaction against.
	let plan = prepare_funding(&db, &live, creator, created.id, &wallet.to_string())
		.await
		.unwrap();
	let waiting = reward_pool(&db, creator, created.id).await.unwrap();
	plant(&live, &waiting, wallet);
	confirm_funding(&db, &live, creator, created.id, "signature")
		.await
		.unwrap();
	assert!(matches!(
		end_early(&db, &closed, creator, created.id).await,
		Err(RewardsError::Unavailable)
	));
	let funded = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);
	assert_eq!(funded.expires_at.timestamp(), plan.expires_at.timestamp());
	assert!(funded.funding_signature.is_some());
}

/// A funded pool of two payouts, and an account with a wallet to pay.
struct Payable {
	creator: Uuid,
	action: Uuid,
	/// The pool as funding matched it with the escrow.
	funded: verily_shared::RewardPoolView,
	account: Uuid,
}

const CREATOR_WALLET: [u8; 32] = [3; 32];

async fn payable(db: &Db) -> (Rewards, Payable) {
	let mut rewards = rewards();
	rewards.review_threshold_atoms = 1_000;
	let creator = Uuid::new_v4();
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let action = create_action(db, &rewards, creator, "Ada", &request("release"))
		.await
		.unwrap()
		.id;
	prepare_funding(db, &rewards, creator, action, &wallet.to_string())
		.await
		.unwrap();
	let pool = reward_pool(db, creator, action).await.unwrap();
	plant(&rewards, &pool, wallet);
	confirm_funding(db, &rewards, creator, action, "funding")
		.await
		.unwrap();
	let account = Uuid::new_v4();
	let key = Keypair::from_seed(&[7; 32]);
	let address = key.address().to_string();
	let challenge = create_wallet_challenge(db, account, &address)
		.await
		.unwrap();
	let signature = key.sign(challenge.message.as_bytes()).to_string();
	link_payout_wallet(db, account, &address, &signature)
		.await
		.unwrap();
	let funded = reward_pool(db, creator, action).await.unwrap();
	(
		rewards,
		Payable {
			creator,
			action,
			funded,
			account,
		},
	)
}

impl Payable {
	/// Reserves the next index for proof the server got an hour ago.
	async fn reserve(&self, db: &Db, rewards: &Rewards) -> Uuid {
		reserve_payout(
			db,
			rewards,
			self.funded.pool_id,
			Uuid::new_v4(),
			self.account,
			Utc::now() - Duration::hours(1),
		)
		.await
		.unwrap()
		.view
		.id
	}

	/// The escrow after `EndEarly` ran on chain at `at`.
	fn ended_on_chain(&self, at: Timestamp) -> verily_shared::RewardPoolView {
		let mut pool = self.funded.clone();
		pool.refund_after = at + (pool.refund_after - pool.expires_at);
		pool.expires_at = at;
		pool
	}

	/// Changes the stored pool, standing in for time that has passed.
	async fn change(&self, db: &Db, change: impl FnOnce(&mut RewardPoolRow)) {
		let id = self.funded.pool_id;
		let mut row = RewardPoolRow::query()
			.filter(|row| row.chain_pool_id.eq(id))
			.one(db)
			.await
			.unwrap();
		change(&mut row);
		row.save(db).await.unwrap();
	}
}

#[tokio::test]
async fn an_early_end_leaves_reserved_payouts_releasable() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	// `None` is a creator who never signs `EndEarly`. The others land it that
	// many seconds from the server's own clock.
	for lands in [None, Some(5), Some(0), Some(-5)] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let before = pool.reserve(&db, &rewards).await;
		let plan = end_early(&db, &rewards, pool.creator, pool.action)
			.await
			.unwrap();
		let chain = lands.map_or_else(
			|| pool.funded.clone(),
			|seconds| pool.ended_on_chain(plan.expires_at + Duration::seconds(seconds)),
		);
		plant(&rewards, &chain, wallet);
		// Accepted after the end, on proof from before it.
		let after = pool.reserve(&db, &rewards).await;

		for payout in [before, after] {
			// The planted chain has no signer: this is as far as a release
			// gets, and the next sweep tries the same index again.
			for _ in 0..2 {
				let report = release_payout(&db, &rewards, payout).await.unwrap();
				assert_eq!(
					report.outcome,
					ReleaseOutcome::Failed {
						code: ReleaseCode::SignerUnavailable,
						retryable: true
					},
					"{lands:?}"
				);
				assert_eq!(report.payout.status, RewardPayoutStatus::Releasing);
			}
		}

		// Once the chain has paid an index, the ended pool settles it.
		plant_with_releases(&rewards, &chain, wallet, 0b01);
		let paid = release_payout(&db, &rewards, before).await.unwrap();
		assert_eq!(paid.outcome, ReleaseOutcome::AlreadyReleased);
		assert_eq!(paid.payout.status, RewardPayoutStatus::Released);
		let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
		assert_eq!(stored.status, RewardPoolStatus::Ended);
		assert_eq!((stored.payouts_reserved, stored.payouts_released), (2, 1));
	}
}

#[tokio::test]
async fn a_funded_pool_releases_from_its_own_escrow_ended_on_chain_and_no_later_one() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let first = pool.reserve(&db, &rewards).await;
	let second = pool.reserve(&db, &rewards).await;

	// The creator signs `EndEarly` themselves, and the server never hears.
	plant(&rewards, &pool.ended_on_chain(Utc::now()), wallet);
	let report = release_payout(&db, &rewards, first).await.unwrap();
	assert_eq!(
		report.outcome,
		ReleaseOutcome::Failed {
			code: ReleaseCode::SignerUnavailable,
			retryable: true
		}
	);
	assert_eq!(report.payout.status, RewardPayoutStatus::Releasing);

	// No instruction moves an escrow's end later, so this is another escrow.
	let later = pool.funded.expires_at + Duration::seconds(1);
	plant(&rewards, &pool.ended_on_chain(later), wallet);
	let report = release_payout(&db, &rewards, second).await.unwrap();
	assert_eq!(
		report.outcome,
		ReleaseOutcome::Failed {
			code: ReleaseCode::EscrowMismatch,
			retryable: false
		}
	);
	assert_eq!(report.payout.status, RewardPayoutStatus::Failed);
	let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
	assert_eq!(stored.status, RewardPoolStatus::Funded);
	assert_eq!(stored.payouts_released, 0);
}

#[tokio::test]
async fn nothing_is_released_once_either_refund_date_has_passed() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	for ended in [false, true] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let first = pool.reserve(&db, &rewards).await;
		let second = pool.reserve(&db, &rewards).await;
		if ended {
			end_early(&db, &rewards, pool.creator, pool.action)
				.await
				.unwrap();
		}

		// The server's date has passed, and the escrow would still pay.
		let refund_after = reward_pool(&db, pool.creator, pool.action)
			.await
			.unwrap()
			.refund_after;
		pool.change(&db, |row| row.refund_after = Utc::now()).await;
		assert!(matches!(
			release_payout(&db, &rewards, first).await,
			Err(RewardsError::Conflict("payoutClosed"))
		));
		pool.change(&db, |row| row.refund_after = refund_after)
			.await;

		// The escrow's date has passed, and the server's has not.
		let delay = pool.funded.refund_after - pool.funded.expires_at;
		let chain = pool.ended_on_chain(Utc::now() - delay - Duration::seconds(1));
		plant(&rewards, &chain, wallet);
		let report = release_payout(&db, &rewards, second).await.unwrap();
		assert_eq!(
			report.outcome,
			ReleaseOutcome::Failed {
				code: ReleaseCode::RefundWindowReached,
				retryable: false
			},
			"ended: {ended}"
		);
		let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
		assert_eq!(stored.payouts_released, 0);
	}
}

#[tokio::test]
async fn a_payout_right_after_another_is_not_taken_for_a_replaced_escrow() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let first = pool.reserve(&db, &rewards).await;
	let second = pool.reserve(&db, &rewards).await;
	plant_with_releases(&rewards, &pool.funded, wallet, 0b01);
	release_payout(&db, &rewards, first).await.unwrap();

	// Finalized state is some seconds behind, and shows no release yet.
	plant(&rewards, &pool.funded, wallet);
	let report = release_payout(&db, &rewards, second).await.unwrap();
	assert_eq!(
		report.outcome,
		ReleaseOutcome::Failed {
			code: ReleaseCode::SignerUnavailable,
			retryable: true
		}
	);

	// A minute later it must. An escrow that still shows none is another one.
	RewardPayoutRow::update()
		.filter(|row| row.id.eq(leptoskit_db::Id::from_uuid(first)))
		.set(|row| row.updated_at, Utc::now() - Duration::minutes(1))
		.run(&db)
		.await
		.unwrap();
	let report = release_payout(&db, &rewards, second).await.unwrap();
	assert_eq!(
		report.outcome,
		ReleaseOutcome::Failed {
			code: ReleaseCode::EscrowReplaced,
			retryable: true
		}
	);
}

#[tokio::test]
async fn a_pool_of_another_network_is_never_paid_from_what_this_one_shows() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	for (mint, cluster) in [(None, Some("mainnet")), (Some(MAINNET_USDC_MINT), None)] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let paid = pool.reserve(&db, &rewards).await;
		let owed = pool.reserve(&db, &rewards).await;
		// This network has an escrow at the same address, with the same terms.
		plant_with_releases(&rewards, &pool.funded, wallet, 0b01);
		let mut row = RewardPoolRow::query().one(&db).await.unwrap();
		if let Some(mint) = mint {
			row.mint = mint.to_owned();
		}
		if let Some(cluster) = cluster {
			row.cluster = cluster.to_owned();
		}
		row.save(&db).await.unwrap();

		for payout in [paid, owed] {
			let report = release_payout(&db, &rewards, payout).await.unwrap();
			assert_eq!(
				report.outcome,
				ReleaseOutcome::Failed {
					code: ReleaseCode::EscrowMismatch,
					retryable: false
				}
			);
			assert_eq!(report.payout.status, RewardPayoutStatus::Failed);
		}
		let row = RewardPoolRow::query().one(&db).await.unwrap();
		assert_eq!(row.payouts_released, 0);
	}
}
