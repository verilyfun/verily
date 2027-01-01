//! Funding, index, and review invariants against an in-memory database.

use chrono::{Duration, Utc};
use leptoskit_db::{Db, Id};
use solana_kit_associated_token_account::{
	AssociatedTokenSeeds, PROGRAM as ASSOCIATED_TOKEN_PROGRAM, SYSTEM_PROGRAM, TOKEN_PROGRAM,
};
use solana_kit_core::Address;
use solana_kit_core::crypto::Keypair;
use solana_kit_core::transaction::{Transaction, Version};
use uuid::Uuid;
use verily_rewards::config::{DEVNET_USDC_MINT, MAINNET_USDC_MINT};
use verily_rewards::decide::{DecodedEscrow, decode_escrow, encode_escrow, escrow_address};
use verily_rewards::gateway::{PlantedGateway, RawAccount};
use verily_rewards::schema::{ActionRow, RewardPayoutRow, RewardPoolRow};
use verily_rewards::store::{
	CreatorEscrow, EscrowStage, MismatchedEscrow, RewardsError, confirm_close, confirm_funding,
	create_action, create_action_with_id, create_wallet_challenge, creator_escrow_status,
	end_early, end_mismatched, link_payout_wallet, opportunity, prepare_close, prepare_funding,
	publish_action, release_payout, reserve_payout, reward_pool, save_action, watch_escrows,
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
	// This one read a version that others have replaced since.
	assert!(matches!(
		publish_action(&db, &rewards, creator, created.id, created.revision).await,
		Err(RewardsError::Conflict("revisionConflict"))
	));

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

/// A caller that chose the id reads this as "it's there by now", so it must
/// not look like any other failure.
#[tokio::test]
async fn an_action_is_created_under_a_chosen_id_once() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let id = Id::from_uuid(Uuid::new_v4());
	let create = async |key: &str| {
		create_action_with_id(&db, &rewards, id, creator, "Ada", &request(key)).await
	};
	assert_eq!(create("plant").await.unwrap().id, id.uuid());
	let before = stored(&db).await;
	assert!(matches!(
		create("plant-again").await,
		Err(RewardsError::Conflict(_))
	));
	assert_eq!(stored(&db).await, before);
	assert_eq!(RewardPoolRow::query().one(&db).await.unwrap().action_id, id);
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

/// The planted chain, for what a test does to it.
fn chain(rewards: &Rewards) -> &PlantedGateway {
	let Gateway::Planted(planted) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	planted
}

/// When the program stops opening an escrow with what `plan` gives a wallet.
fn deadline(plan: &verily_shared::RewardFundingPlan) -> i64 {
	let (_, instructions) = decode_creator_transaction(&plan.unsigned_transaction);
	let [open] = instructions.as_slice() else {
		panic!("one instruction");
	};
	i64::from_le_bytes(*open.data.last_chunk().unwrap())
}

/// The pool's escrow and its vault.
fn accounts(rewards: &Rewards, pool: &verily_shared::RewardPoolView) -> (Address, Address) {
	let escrow: Address = pool.escrow_address.clone().unwrap().parse().unwrap();
	(escrow, token_account(escrow, rewards.mint_address()))
}

fn token_account(owner: Address, mint: Address) -> Address {
	AssociatedTokenSeeds {
		owner,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.unwrap()
	.address()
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
	for (address, account) in open_escrow(rewards, pool, creator, bits) {
		chain(rewards).insert(address, account);
	}
}

/// The accounts `OpenEscrow` leaves for `pool`, with `bits` released since.
fn open_escrow(
	rewards: &Rewards,
	pool: &verily_shared::RewardPoolView,
	creator: Address,
	bits: u8,
) -> [(Address, RawAccount); 2] {
	let program = rewards.program_id();
	let mint = rewards.mint_address();
	let arbiter = rewards.arbiter_address().unwrap();
	let (escrow, vault) = accounts(rewards, pool);
	let pool_id = *pool.pool_id.as_bytes();
	let (derived, bump) = escrow_address(&program, &creator, &pool_id).unwrap();
	assert_eq!(derived, escrow);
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
	let unpaid = u64::from(decoded.max_payouts - decoded.released_count);
	vault_data[64..72].copy_from_slice(&(decoded.amount_per_payout * unpaid).to_le_bytes());
	vault_data[108] = 1;
	[
		(
			escrow,
			RawAccount {
				owner: program,
				data: encode_escrow(&decoded).to_vec(),
				executable: false,
			},
		),
		(
			vault,
			RawAccount {
				owner: TOKEN_PROGRAM,
				data: vault_data,
				executable: false,
			},
		),
	]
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

#[tokio::test]
async fn a_draft_holds_as_many_characters_in_every_script() {
	let db = leptoskit_db::testing::sqlite().await;
	let creator = Uuid::new_v4();
	let rewards = rewards();
	let written = |letter: &str, title: usize, description: usize| CreateActionDefinitionRequest {
		title: letter.repeat(title),
		description: letter.repeat(description),
		..request("long")
	};
	let created = create_action(&db, &rewards, creator, "Ada", &request("long"))
		.await
		.unwrap();
	let mut revision = created.revision;
	// One, three, and four bytes each.
	for letter in ["a", "水", "𠮷"] {
		for title in [128, 160] {
			let sent = written(letter, title, 4000);
			let saved = save_action(&db, &rewards, creator, created.id, revision, &sent)
				.await
				.unwrap();
			revision = saved.revision;
			let stored = ActionRow::query().one(&db).await.unwrap();
			assert_eq!(stored.title, sent.title);
			assert_eq!(stored.description, sent.description);
		}
		for (title, description) in [(161, 1), (1, 4001)] {
			let sent = written(letter, title, description);
			let refused = save_action(&db, &rewards, creator, created.id, revision, &sent).await;
			assert!(
				matches!(
					refused,
					Err(RewardsError::Authoring(
						ActionAuthoringProblem::InvalidRequest
					))
				),
				"{letter}: {title} and {description}"
			);
		}
	}
}

/// One instruction of a base64 creator transaction, with its account positions
/// resolved to addresses.
struct CreatorInstruction {
	program: Address,
	accounts: Vec<Address>,
	data: Vec<u8>,
}

fn decode_creator_transaction(wire: &str) -> (Transaction, Vec<CreatorInstruction>) {
	use base64::Engine;

	let bytes = base64::engine::general_purpose::STANDARD
		.decode(wire)
		.expect("base64 wire transaction");
	let tx = Transaction::decode(&bytes).expect("v0 transaction packet");
	let decoded = tx
		.message()
		.instructions()
		.iter()
		.map(|instruction| CreatorInstruction {
			program: tx.message().static_accounts()[usize::from(instruction.program_index())],
			accounts: instruction
				.accounts()
				.iter()
				.map(|index| tx.message().static_accounts()[usize::from(*index)])
				.collect(),
			data: instruction.data().to_vec(),
		})
		.collect();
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

	chain(&rewards).set_time(1_800_000_000);
	let plan = prepare_funding(&db, &rewards, creator, created.id, &wallet.to_string())
		.await
		.unwrap();
	let (tx, instructions) = decode_creator_transaction(&plan.unsigned_transaction);
	let [instruction] = instructions.as_slice() else {
		panic!("one instruction");
	};
	assert_eq!(tx.message().version(), Version::V0);
	assert_eq!(tx.message().signers(), core::slice::from_ref(&wallet));
	assert_eq!(tx.signatures().len(), 1);
	assert!(tx.signatures().iter().all(Option::is_none));
	assert_eq!(instruction.program, rewards.program_id());

	let escrow: Address = plan.escrow_address.parse().unwrap();
	let mint = rewards.mint_address();
	let vault = token_account(escrow, mint);
	let creator_token = token_account(wallet, mint);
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
	let data = &instruction.data;
	assert_eq!(data.len(), 79);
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
	assert_eq!(deadline(&plan), 1_800_000_300);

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
	let (tx, instructions) = decode_creator_transaction(&ended.unsigned_transaction);
	let [instruction] = instructions.as_slice() else {
		panic!("one instruction");
	};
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
		RewardsError::Reward(RewardProblem::PoolEnded)
	));
	let draft = reward_pool(&db, creator, created.id).await.unwrap();
	assert_eq!(draft.status, RewardPoolStatus::Draft);
	assert!(draft.escrow_address.is_none());
}

fn no_time_to_earn<T: std::fmt::Debug>(result: Result<T, RewardsError>) {
	assert!(
		matches!(
			result,
			Err(RewardsError::Authoring(
				ActionAuthoringProblem::RewardEndsBeforeOpening
			))
		),
		"{result:?}"
	);
}

fn already_closed<T: std::fmt::Debug>(result: Result<T, RewardsError>) {
	assert!(
		matches!(
			result,
			Err(RewardsError::Authoring(
				ActionAuthoringProblem::RewardAfterClosing
			))
		),
		"{result:?}"
	);
}

fn terms_locked<T: std::fmt::Debug>(result: Result<T, RewardsError>) {
	assert!(
		matches!(
			result,
			Err(RewardsError::Authoring(
				ActionAuthoringProblem::RewardTermsLocked
			))
		),
		"{result:?}"
	);
}

/// The reward of [`request`] ends on a whole second, as an app sends it.
fn end_of(request: &mut CreateActionDefinitionRequest) -> Timestamp {
	let terms = request.reward.as_mut().unwrap();
	terms.expires_at = Timestamp::from_timestamp(terms.expires_at.timestamp(), 0).unwrap();
	terms.expires_at
}

#[tokio::test]
async fn a_reward_is_saved_only_with_an_hour_to_earn_it_once_its_action_opens() {
	let hour = Duration::hours(1);
	let tick = Duration::microseconds(1);
	for recurrence in [ActionRecurrence::Once, ActionRecurrence::Daily] {
		for (opens_before_end, saves) in [
			(None, true),
			(Some(Duration::days(400)), true),
			(Some(hour), true),
			(Some(hour - tick), false),
			(Some(Duration::zero()), false),
			(Some(-Duration::days(30)), false),
		] {
			let db = leptoskit_db::testing::sqlite().await;
			let (rewards, creator) = (rewards(), Uuid::new_v4());
			let mut wanted = request("opens");
			wanted.recurrence = recurrence;
			let end = end_of(&mut wanted);
			let draft = create_action(&db, &rewards, creator, "Ada", &wanted)
				.await
				.unwrap();
			let before = stored_rows(&db).await;

			wanted.opens_at = opens_before_end.map(|before| end - before);
			let edited =
				save_action(&db, &rewards, creator, draft.id, draft.revision, &wanted).await;
			let mut new = wanted.clone();
			"another".clone_into(&mut new.action_key);
			let created = create_action(&db, &rewards, creator, "Ada", &new).await;
			if saves {
				edited.unwrap();
				created.unwrap();
				continue;
			}
			no_time_to_earn(edited);
			no_time_to_earn(created);
			assert_eq!(stored_rows(&db).await, before, "{opens_before_end:?}");

			// The dates are fine for an action that pays nothing.
			new.reward = None;
			create_action(&db, &rewards, creator, "Ada", &new)
				.await
				.unwrap();
		}
	}
}

/// Moves the opening of the only action, as a save under the earlier rule did.
async fn open_at(db: &Db, opens_at: Timestamp) {
	let mut action = ActionRow::query().one(db).await.unwrap();
	action.opens_at = Some(opens_at);
	action.save(db).await.unwrap();
}

#[tokio::test]
async fn no_money_is_asked_for_a_reward_that_is_over_when_its_action_opens() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	for (opens_before_end, earnable) in [
		(Duration::microseconds(1), true),
		(Duration::zero(), false),
		(-Duration::days(30), false),
	] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, creator) = (rewards(), Uuid::new_v4());
		let mut wanted = request("late");
		let end = end_of(&mut wanted);
		let action = create_action(&db, &rewards, creator, "Ada", &wanted)
			.await
			.unwrap()
			.id;
		let payer = wallet.to_string();
		let prepare = || prepare_funding(&db, &rewards, creator, action, &payer);
		if earnable {
			open_at(&db, end - opens_before_end).await;
			prepare().await.unwrap();
			continue;
		}
		open_at(&db, end - opens_before_end).await;
		let before = stored_rows(&db).await;
		no_time_to_earn(prepare().await);
		assert_eq!(stored_rows(&db).await, before);

		// A transaction from before that may have opened the escrow, and money
		// that is there is never overlooked.
		let mut row = ActionRow::query().one(&db).await.unwrap();
		row.opens_at = None;
		row.save(&db).await.unwrap();
		prepare().await.unwrap();
		open_at(&db, end - opens_before_end).await;
		let pool = reward_pool(&db, creator, action).await.unwrap();
		plant(&rewards, &pool, wallet);
		assert_eq!(refusal(prepare().await), RewardProblem::EscrowExists);
		let funded = confirm_funding(&db, &rewards, creator, action, "funding")
			.await
			.unwrap();
		assert_eq!(funded.status, RewardPoolStatus::Funded);
	}
}

#[tokio::test]
async fn a_funded_reward_that_is_over_when_its_action_opens_never_goes_live_but_comes_back() {
	for (opens_before_end, earnable) in [
		(Duration::microseconds(1), true),
		(Duration::zero(), false),
		(-Duration::days(30), false),
	] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let end = pool.funded.expires_at;
		open_at(&db, end - opens_before_end).await;
		let revision = ActionRow::query().one(&db).await.unwrap().revision;
		let publish = || publish_action(&db, &rewards, pool.creator, pool.action, revision);
		if earnable {
			publish().await.unwrap();
			continue;
		}
		let before = stored_rows(&db).await;
		no_time_to_earn(publish().await);
		assert_eq!(stored_rows(&db).await, before);

		let refund_after = end_reward(&db, &rewards, &pool).await;
		let live = publish().await.unwrap();
		assert_eq!(live.status, ActionDefinitionStatus::Active);
		take_back(&db, &rewards, &pool, refund_after).await;
	}
}

/// Its creator ends the reward, and gets everything back at the date returned.
async fn end_reward(db: &Db, rewards: &Rewards, pool: &Payable) -> Timestamp {
	let plan = end_early(db, rewards, pool.creator, pool.action)
		.await
		.unwrap();
	plant(
		rewards,
		&pool.ended_on_chain(plan.expires_at),
		Address::from_bytes(CREATOR_WALLET),
	);
	plan.refund_after
}

async fn take_back(db: &Db, rewards: &Rewards, pool: &Payable, refund_after: Timestamp) {
	chain(rewards).set_time(refund_after.timestamp());
	prepare_close(db, rewards, pool.creator, pool.action)
		.await
		.unwrap();
	pool.close_on_chain(rewards);
	confirm_close(db, rewards, pool.creator, pool.action)
		.await
		.unwrap();
	let closed = reward_pool(db, pool.creator, pool.action).await.unwrap();
	assert_eq!(closed.status, RewardPoolStatus::Closed);
}

/// The rule is for a draft that would promise the reward. What is live already
/// stays as it is, and a reward whose date has passed promises nothing.
#[tokio::test]
async fn an_action_that_went_live_before_is_not_held_to_its_opening() {
	for status in ["active", "paused"] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		open_at(&db, pool.funded.expires_at + Duration::days(30)).await;
		force_status(&db, status).await;
		let revision = ActionRow::query().one(&db).await.unwrap().revision;
		let live = publish_action(&db, &rewards, pool.creator, pool.action, revision)
			.await
			.unwrap();
		assert_eq!(live.status, ActionDefinitionStatus::Active, "{status}");
		end_early(&db, &rewards, pool.creator, pool.action)
			.await
			.unwrap();
	}

	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	pool.change(&db, |row| row.expires_at = Utc::now()).await;
	open_at(&db, Utc::now() + Duration::days(30)).await;
	let revision = ActionRow::query().one(&db).await.unwrap().revision;
	publish_action(&db, &rewards, pool.creator, pool.action, revision)
		.await
		.unwrap();
}

#[tokio::test]
async fn a_reward_is_saved_only_for_an_action_that_has_not_closed() {
	let now = Utc::now();
	for (closes_at, saves) in [
		(None, true),
		(Some(now + Duration::minutes(20)), true),
		(Some(now), false),
		(Some(now - Duration::days(1)), false),
	] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, creator) = (rewards(), Uuid::new_v4());
		let mut wanted = request("closes");
		let draft = create_action(&db, &rewards, creator, "Ada", &wanted)
			.await
			.unwrap();
		let before = stored_rows(&db).await;

		wanted.closes_at = closes_at;
		let edit = |wanted: CreateActionDefinitionRequest| {
			let (db, rewards) = (&db, &rewards);
			async move { save_action(db, rewards, creator, draft.id, draft.revision, &wanted).await }
		};
		let mut new = wanted.clone();
		"another".clone_into(&mut new.action_key);
		if saves {
			edit(wanted).await.unwrap();
			create_action(&db, &rewards, creator, "Ada", &new)
				.await
				.unwrap();
			continue;
		}
		already_closed(edit(wanted.clone()).await);
		already_closed(create_action(&db, &rewards, creator, "Ada", &new).await);
		// Payouts that end with the action have ended too, and only the closing
		// date can put both right.
		wanted.reward.as_mut().unwrap().expires_at = closes_at.unwrap();
		already_closed(edit(wanted).await);
		assert_eq!(stored_rows(&db).await, before, "{closes_at:?}");

		// An action that pays nothing can have closed.
		new.reward = None;
		create_action(&db, &rewards, creator, "Ada", &new)
			.await
			.unwrap();
	}
}

/// Moves the closing date of the only action, as if time had passed instead.
async fn close_at(db: &Db, closes_at: Timestamp) {
	let mut action = ActionRow::query().one(db).await.unwrap();
	action.closes_at = Some(closes_at);
	action.save(db).await.unwrap();
}

#[tokio::test]
async fn no_money_is_asked_for_an_action_that_has_closed_since_it_was_saved() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, creator) = (rewards(), Uuid::new_v4());
	let mut wanted = request("in-time");
	end_of(&mut wanted);
	wanted.closes_at = Some(Utc::now() + Duration::minutes(20));
	let action = create_action(&db, &rewards, creator, "Ada", &wanted)
		.await
		.unwrap()
		.id;
	let payer = wallet.to_string();
	let prepare = || prepare_funding(&db, &rewards, creator, action, &payer);

	close_at(&db, Utc::now()).await;
	let before = stored_rows(&db).await;
	already_closed(prepare().await);
	assert_eq!(stored_rows(&db).await, before);
	let draft = reward_pool(&db, creator, action).await.unwrap();
	assert_eq!(draft.status, RewardPoolStatus::Draft);
	assert!(draft.escrow_address.is_none());
	// Payouts that end with the action have ended too, and get their date from
	// there.
	let mut pool = RewardPoolRow::query().one(&db).await.unwrap();
	let end = pool.expires_at;
	pool.expires_at = Utc::now();
	pool.save(&db).await.unwrap();
	already_closed(prepare().await);
	pool.expires_at = end;
	pool.save(&db).await.unwrap();

	// A wallet that was asked in time can still answer, and what it locked is
	// never overlooked.
	close_at(&db, Utc::now() + Duration::minutes(20)).await;
	prepare().await.unwrap();
	close_at(&db, Utc::now()).await;
	already_closed(prepare().await);
	let pool = reward_pool(&db, creator, action).await.unwrap();
	plant(&rewards, &pool, wallet);
	assert_eq!(refusal(prepare().await), RewardProblem::EscrowExists);
	let funded = confirm_funding(&db, &rewards, creator, action, "funding")
		.await
		.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);
}

#[tokio::test]
async fn a_funded_reward_whose_action_has_closed_never_goes_live_but_comes_back() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	close_at(&db, Utc::now()).await;
	let action = ActionRow::query().one(&db).await.unwrap();
	let publish = || publish_action(&db, &rewards, pool.creator, pool.action, action.revision);
	let mut later = request(&action.action_key);
	later.closes_at = Some(Utc::now() + Duration::days(7));
	let move_it = || {
		save_action(
			&db,
			&rewards,
			pool.creator,
			pool.action,
			action.revision,
			&later,
		)
	};
	let before = stored_rows(&db).await;
	already_closed(publish().await);
	terms_locked(move_it().await);
	assert_eq!(stored_rows(&db).await, before);

	// Ending the reward returns the money. It doesn't free the closing date, so
	// only another action can open again.
	let draft = stored(&db).await;
	let refund_after = end_reward(&db, &rewards, &pool).await;
	terms_locked(move_it().await);
	assert_eq!(refusal(publish().await), RewardProblem::PoolEnded);
	take_back(&db, &rewards, &pool, refund_after).await;
	terms_locked(move_it().await);
	let before = stored_rows(&db).await;
	assert_eq!(refusal(publish().await), RewardProblem::PoolEnded);
	assert_eq!(stored_rows(&db).await, before);
	assert_eq!(stored(&db).await, draft);
	"another".clone_into(&mut later.action_key);
	create_action(&db, &rewards, pool.creator, "Ada", &later)
		.await
		.unwrap();
}

/// Without a reward its creator can still choose a later date, and what went live
/// before it closed stays as it is.
#[tokio::test]
async fn a_draft_without_a_reward_goes_live_only_until_it_closes() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, creator) = (rewards(), Uuid::new_v4());
	let mut wanted = request("walk");
	wanted.reward = None;
	wanted.closes_at = Some(Utc::now() - Duration::days(1));
	let draft = create_action(&db, &rewards, creator, "Ada", &wanted)
		.await
		.unwrap();
	let publish = |revision| publish_action(&db, &rewards, creator, draft.id, revision);
	for closes_at in [Utc::now() - Duration::days(1), Utc::now()] {
		close_at(&db, closes_at).await;
		let before = stored(&db).await;
		let refused = publish(draft.revision).await;
		assert!(
			matches!(
				refused,
				Err(RewardsError::Authoring(ActionAuthoringProblem::DraftClosed))
			),
			"{refused:?}"
		);
		assert_eq!(stored(&db).await, before);
	}

	wanted.closes_at = Some(Utc::now() + Duration::minutes(20));
	let later = save_action(&db, &rewards, creator, draft.id, draft.revision, &wanted)
		.await
		.unwrap();
	publish(later.revision).await.unwrap();
	close_at(&db, Utc::now()).await;
	let live = stored(&db).await;
	assert_eq!(live.status, "active");
	for revision in [later.revision, live.revision] {
		publish(revision).await.unwrap();
		assert_eq!(stored(&db).await, live);
	}
	force_status(&db, "paused").await;
	publish(live.revision).await.unwrap();
	assert_eq!(stored(&db).await.status, "active");
}

/// The rule is for a draft. What went live stays as it is.
#[tokio::test]
async fn an_action_that_went_live_before_is_not_held_to_its_closing() {
	for status in ["active", "paused"] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		close_at(&db, Utc::now() - Duration::days(1)).await;
		force_status(&db, status).await;
		let revision = ActionRow::query().one(&db).await.unwrap().revision;
		let live = publish_action(&db, &rewards, pool.creator, pool.action, revision)
			.await
			.unwrap();
		assert_eq!(live.status, ActionDefinitionStatus::Active, "{status}");
		let refund_after = end_reward(&db, &rewards, &pool).await;
		take_back(&db, &rewards, &pool, refund_after).await;
	}

	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let now = Utc::now();
	pool.change(&db, |row| row.expires_at = now).await;
	close_at(&db, now).await;
	let draft = stored(&db).await;
	let refused = publish_action(&db, &rewards, pool.creator, pool.action, draft.revision).await;
	assert_eq!(refusal(refused), RewardProblem::PoolEnded);
	assert_eq!(stored(&db).await, draft);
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

impl Payable {
	/// The stored pool and its payouts, whole, to show what a call changed.
	async fn rows(&self, db: &Db) -> String {
		let pool = RewardPoolRow::query().all(db).await.unwrap();
		let payouts = RewardPayoutRow::query().all(db).await.unwrap();
		format!("{pool:?} {payouts:?}")
	}

	async fn payout_status(&self, db: &Db, payout: Uuid) -> String {
		RewardPayoutRow::get(db, leptoskit_db::Id::from_uuid(payout))
			.await
			.unwrap()
			.status
	}

	async fn set_payout(&self, db: &Db, payout: Uuid, status: RewardPayoutStatus) {
		let mut row = RewardPayoutRow::get(db, leptoskit_db::Id::from_uuid(payout))
			.await
			.unwrap();
		row.status = serde_json::to_value(status)
			.unwrap()
			.as_str()
			.unwrap()
			.to_owned();
		row.save(db).await.unwrap();
	}

	/// The creator's `CloseEscrow` is finalized.
	fn close_on_chain(&self, rewards: &Rewards) {
		let (escrow, vault) = accounts(rewards, &self.funded);
		chain(rewards).remove(&escrow);
		chain(rewards).remove(&vault);
	}

	/// The finalized read finds no escrow, and the next one does.
	fn missed_by_one_read(&self, rewards: &Rewards) {
		let wallet = Address::from_bytes(CREATOR_WALLET);
		let [(address, account), _] = open_escrow(rewards, &self.funded, wallet, 0);
		self.close_on_chain(rewards);
		chain(rewards).insert_unfinalized(address, account);
	}

	async fn escrow(&self, db: &Db, rewards: &Rewards) -> CreatorEscrow {
		creator_escrow_status(db, rewards, self.creator, self.action)
			.await
			.unwrap()
	}
}

/// The refusal a reward operation gave.
fn refusal<T: std::fmt::Debug>(result: Result<T, RewardsError>) -> RewardProblem {
	match result {
		Err(RewardsError::Reward(problem)) => problem,
		other => panic!("expected a refusal, got {other:?}"),
	}
}

fn is_unavailable<T>(result: &Result<T, RewardsError>) -> bool {
	matches!(result, Err(RewardsError::Unavailable))
}

#[tokio::test]
async fn a_close_waits_for_the_escrows_own_date_on_the_clusters_clock() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let refund = pool.funded.refund_after.timestamp();

	// The stored date has passed, and the escrow's own has not.
	pool.change(&db, |row| row.refund_after = Utc::now() - Duration::days(1))
		.await;
	chain(&rewards).set_time(refund - 1);
	let before = pool.rows(&db).await;
	assert_eq!(
		refusal(prepare_close(&db, &rewards, pool.creator, pool.action).await),
		RewardProblem::EscrowStillOpen
	);
	assert_eq!(pool.rows(&db).await, before);

	// One second later the program allows it, and so does the server.
	chain(&rewards).set_time(refund);
	let plan = prepare_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!((plan.pool_id, plan.amount), (pool.funded.pool_id, 2_000));

	let (tx, instructions) = decode_creator_transaction(&plan.unsigned_transaction);
	assert_eq!(tx.message().signers(), core::slice::from_ref(&wallet));
	assert_eq!(tx.message().static_accounts()[0], wallet);
	assert!(tx.signatures().iter().all(Option::is_none));
	let [create, close] = instructions.as_slice() else {
		panic!("the creator's token account, then the close");
	};
	let mint = rewards.mint_address();
	let (escrow, vault) = accounts(&rewards, &pool.funded);
	let creator_token = token_account(wallet, mint);
	assert_eq!(create.program, ASSOCIATED_TOKEN_PROGRAM);
	assert_eq!(create.accounts[..3], [wallet, creator_token, wallet]);
	assert_eq!(close.program, rewards.program_id());
	assert_eq!(
		close.accounts,
		[wallet, escrow, vault, creator_token, mint, TOKEN_PROGRAM]
	);

	// Asking for the transaction closes nothing, and it can be asked for again.
	let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
	assert_eq!(stored.status, RewardPoolStatus::Funded);
	let again = prepare_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!(again.unsigned_transaction, plan.unsigned_transaction);
}

#[tokio::test]
async fn an_escrow_ended_on_chain_closes_by_its_earlier_date() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let ended = pool.ended_on_chain(Utc::now());
	plant(&rewards, &ended, wallet);
	let refund = ended.refund_after.timestamp();
	assert!(refund < pool.funded.refund_after.timestamp());

	chain(&rewards).set_time(refund - 1);
	assert_eq!(
		refusal(prepare_close(&db, &rewards, pool.creator, pool.action).await),
		RewardProblem::EscrowStillOpen
	);
	chain(&rewards).set_time(refund);
	prepare_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();

	// The server takes the escrow's dates, so it stops offering the reward.
	let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
	assert_eq!(stored.expires_at.timestamp(), ended.expires_at.timestamp());
	assert_eq!(stored.refund_after.timestamp(), refund);
	assert_eq!(
		refusal(
			reserve_payout(
				&db,
				&rewards,
				pool.funded.pool_id,
				Uuid::new_v4(),
				pool.account,
				Utc::now() + Duration::hours(1),
			)
			.await
		),
		RewardProblem::PoolEnded
	);
}

#[tokio::test]
async fn a_fully_paid_escrow_closes_before_any_date() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let first = pool.reserve(&db, &rewards).await;
	let second = pool.reserve(&db, &rewards).await;
	plant_with_releases(&rewards, &pool.funded, wallet, 0b01);
	assert_eq!(
		refusal(prepare_close(&db, &rewards, pool.creator, pool.action).await),
		RewardProblem::EscrowStillOpen
	);

	plant_with_releases(&rewards, &pool.funded, wallet, 0b11);
	let plan = prepare_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!(plan.amount, 0, "only the accounts' rent comes back");
	for payout in [first, second] {
		assert_eq!(pool.payout_status(&db, payout).await, "released");
	}
	let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
	assert_eq!((stored.payouts_reserved, stored.payouts_released), (2, 2));

	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(Utc::now().timestamp() + 60);
	let closed = confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!(closed.status, RewardPoolStatus::Closed);
}

#[tokio::test]
async fn a_close_is_recorded_only_once_the_finalized_chain_shows_it() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let refund = pool.funded.refund_after.timestamp();
	let confirm = || confirm_close(&db, &rewards, pool.creator, pool.action);

	// The creator says they closed it, before and after they could have.
	let before = pool.rows(&db).await;
	for time in [refund - 1, refund] {
		chain(&rewards).set_time(time);
		assert_eq!(refusal(confirm().await), RewardProblem::EscrowNotClosed);
	}
	assert_eq!(pool.rows(&db).await, before);

	// They signed, and the transaction is only confirmed.
	prepare_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	let before = pool.rows(&db).await;
	let (escrow, vault) = accounts(&rewards, &pool.funded);
	chain(&rewards).remove_unfinalized(escrow);
	chain(&rewards).remove_unfinalized(vault);
	assert_eq!(refusal(confirm().await), RewardProblem::EscrowNotClosed);
	assert_eq!(pool.rows(&db).await, before);

	// A close can't be undone, so one read that misses the escrow isn't enough.
	pool.missed_by_one_read(&rewards);
	assert!(is_unavailable(&confirm().await));
	assert_eq!(pool.rows(&db).await, before);

	// Finalized, and the endpoint is down for the first read or the second.
	pool.close_on_chain(&rewards);
	for reads in [0, 1] {
		chain(&rewards).answer_only(Some(reads));
		assert!(is_unavailable(&confirm().await));
		assert_eq!(pool.rows(&db).await, before);
	}
	chain(&rewards).answer_only(None);

	let closed = confirm().await.unwrap();
	assert_eq!(closed.status, RewardPoolStatus::Closed);

	// The answer was lost and the creator asks again. The stored close is
	// enough, so this needs no chain.
	let after = pool.rows(&db).await;
	chain(&rewards).answer_only(Some(0));
	assert_eq!(confirm().await.unwrap(), closed);
	assert_eq!(pool.rows(&db).await, after);
	assert_eq!(
		refusal(prepare_close(&db, &rewards, pool.creator, pool.action).await),
		RewardProblem::EscrowClosed
	);
}

#[tokio::test]
async fn a_missing_escrow_is_not_a_closed_one_before_the_program_allows_a_close() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	pool.close_on_chain(&rewards);
	let before = pool.rows(&db).await;
	// A node that lost the account, or has not caught up with the funding.
	for time in [
		Utc::now() - Duration::days(1),
		Utc::now(),
		Utc::now() + Duration::days(2),
	] {
		chain(&rewards).set_time(time.timestamp());
		assert!(is_unavailable(
			&confirm_close(&db, &rewards, pool.creator, pool.action).await
		));
		assert!(is_unavailable(
			&prepare_close(&db, &rewards, pool.creator, pool.action).await
		));
		assert!(is_unavailable(
			&creator_escrow_status(&db, &rewards, pool.creator, pool.action).await
		));
	}
	assert_eq!(pool.rows(&db).await, before);
}

#[tokio::test]
async fn an_escrow_on_another_network_is_never_taken_for_a_closed_one() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	pool.reserve(&db, &rewards).await;
	// On this network the address is empty, late enough for a close. That is
	// what a server sees after a move away from the escrow's own network.
	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	// Two reads are all a wrong answer would need.
	chain(&rewards).answer_only(Some(2));
	let home = ("devnet", DEVNET_USDC_MINT);
	for status in ["funded", "ended"] {
		for (cluster, mint) in [
			("mainnet", MAINNET_USDC_MINT),
			("mainnet", DEVNET_USDC_MINT),
			("devnet", MAINNET_USDC_MINT),
			("elsewhere", DEVNET_USDC_MINT),
		] {
			pool.change(&db, |row| {
				assert_eq!((row.cluster.as_str(), row.mint.as_str()), home);
				status.clone_into(&mut row.status);
				cluster.clone_into(&mut row.cluster);
				mint.clone_into(&mut row.mint);
			})
			.await;
			let before = pool.rows(&db).await;
			let what = format!("{status} on {cluster}, paying {mint}");
			assert!(
				is_unavailable(&confirm_close(&db, &rewards, pool.creator, pool.action).await),
				"{what}"
			);
			assert!(
				is_unavailable(&prepare_close(&db, &rewards, pool.creator, pool.action).await),
				"{what}"
			);
			assert!(
				is_unavailable(
					&creator_escrow_status(&db, &rewards, pool.creator, pool.action).await
				),
				"{what}"
			);
			assert!(
				is_unavailable(&end_early(&db, &rewards, pool.creator, pool.action).await),
				"{what}"
			);
			assert_eq!(pool.rows(&db).await, before, "{what}");
			pool.change(&db, |row| {
				home.0.clone_into(&mut row.cluster);
				home.1.clone_into(&mut row.mint);
			})
			.await;
		}
	}

	// Both reads are still there, and on the pool's own network they count.
	let closed = confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!(closed.status, RewardPoolStatus::Closed);
}

#[tokio::test]
async fn a_failed_read_changes_nothing_at_any_step() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	pool.reserve(&db, &rewards).await;
	let chain = chain(&rewards);
	let closed = Rewards::closed().unwrap();

	// Ending reads the escrow and then a blockhash, the first time and again.
	let before = pool.rows(&db).await;
	for reads in [0, 1] {
		chain.answer_only(Some(reads));
		assert!(is_unavailable(
			&end_early(&db, &rewards, pool.creator, pool.action).await
		));
	}
	assert_eq!(pool.rows(&db).await, before);
	chain.answer_only(None);
	end_early(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();

	let before = pool.rows(&db).await;
	for reads in [0, 1] {
		chain.answer_only(Some(reads));
		assert!(is_unavailable(
			&end_early(&db, &rewards, pool.creator, pool.action).await
		));
	}

	// So does the close.
	chain.set_time(pool.funded.refund_after.timestamp());
	for reads in [0, 1] {
		chain.answer_only(Some(reads));
		assert!(is_unavailable(
			&prepare_close(&db, &rewards, pool.creator, pool.action).await
		));
	}
	chain.answer_only(Some(0));
	assert!(is_unavailable(
		&confirm_close(&db, &rewards, pool.creator, pool.action).await
	));
	assert!(is_unavailable(
		&creator_escrow_status(&db, &rewards, pool.creator, pool.action).await
	));

	// A server with no chain at all.
	chain.answer_only(None);
	assert!(is_unavailable(
		&prepare_close(&db, &closed, pool.creator, pool.action).await
	));
	assert!(is_unavailable(
		&confirm_close(&db, &closed, pool.creator, pool.action).await
	));
	assert_eq!(pool.rows(&db).await, before);
}

#[tokio::test]
async fn a_close_settles_every_payout_from_the_final_bitmap() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	// The last release of a payout landed on chain, and the server never heard;
	// or it did not land, and the refund date closed it.
	for status in [
		RewardPayoutStatus::Reserved,
		RewardPayoutStatus::AwaitingWallet,
		RewardPayoutStatus::HeldForReview,
		RewardPayoutStatus::Releasing,
		RewardPayoutStatus::Failed,
	] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let paid = pool.reserve(&db, &rewards).await;
		let unpaid = pool.reserve(&db, &rewards).await;
		pool.set_payout(&db, paid, status).await;
		pool.set_payout(&db, unpaid, status).await;
		plant_with_releases(&rewards, &pool.funded, wallet, 0b01);
		chain(&rewards).set_time(pool.funded.refund_after.timestamp());

		let plan = prepare_close(&db, &rewards, pool.creator, pool.action)
			.await
			.unwrap();
		assert_eq!(plan.amount, 1_000, "{status:?}");
		// Asking twice settles once.
		prepare_close(&db, &rewards, pool.creator, pool.action)
			.await
			.unwrap();
		assert_eq!(
			pool.payout_status(&db, paid).await,
			"released",
			"{status:?}"
		);
		assert_eq!(
			pool.payout_status(&db, unpaid).await,
			"expired",
			"{status:?}"
		);
		let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
		assert_eq!((stored.payouts_reserved, stored.payouts_released), (2, 1));

		// The sweep and the participant's own retry find nothing left to send.
		assert!(matches!(
			release_payout(&db, &rewards, unpaid).await,
			Err(RewardsError::Conflict("payoutClosed"))
		));

		pool.close_on_chain(&rewards);
		confirm_close(&db, &rewards, pool.creator, pool.action)
			.await
			.unwrap();
		assert_eq!(pool.payout_status(&db, paid).await, "released");
		assert_eq!(pool.payout_status(&db, unpaid).await, "expired");
	}
}

#[tokio::test]
async fn an_escrow_closed_without_the_server_expires_what_it_never_settled() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let paid = pool.reserve(&db, &rewards).await;
	let waiting = pool.reserve(&db, &rewards).await;
	pool.set_payout(&db, paid, RewardPayoutStatus::Released)
		.await;
	pool.change(&db, |row| row.payouts_released = 1).await;

	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	let closed = confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!(closed.status, RewardPoolStatus::Closed);
	assert_eq!(closed.payouts_released, 1);
	assert_eq!(pool.payout_status(&db, paid).await, "released");
	assert_eq!(pool.payout_status(&db, waiting).await, "expired");
}

#[tokio::test]
async fn a_closed_pool_reserves_releases_and_advertises_nothing() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let attempt = Uuid::new_v4();
	let reserve = |attempt| {
		reserve_payout(
			&db,
			&rewards,
			pool.funded.pool_id,
			attempt,
			pool.account,
			Utc::now() - Duration::hours(1),
		)
	};
	let payout = reserve(attempt).await.unwrap();
	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();

	// The stored window is still open by the host's clock: the status alone
	// has to stop all of it.
	assert_eq!(
		refusal(reserve(Uuid::new_v4()).await),
		RewardProblem::PoolEnded
	);
	let retried = reserve(attempt).await.unwrap();
	assert_eq!(retried.payout_index, payout.payout_index);
	assert_eq!(retried.view.status, RewardPayoutStatus::Expired);
	pool.set_payout(&db, payout.view.id, RewardPayoutStatus::Releasing)
		.await;
	assert!(matches!(
		release_payout(&db, &rewards, payout.view.id).await,
		Err(RewardsError::Conflict("payoutClosed"))
	));
	assert_eq!(
		refusal(end_early(&db, &rewards, pool.creator, pool.action).await),
		RewardProblem::PoolEnded
	);
	assert_eq!(
		refusal(confirm_funding(&db, &rewards, pool.creator, pool.action, "again").await),
		RewardProblem::PoolNotAwaitingFunding
	);
	assert!(matches!(
		prepare_funding(
			&db,
			&rewards,
			pool.creator,
			pool.action,
			&Address::from_bytes(CREATOR_WALLET).to_string()
		)
		.await,
		Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardTermsLocked
		))
	));

	// The action itself can still go live, with nothing left to win.
	let action = ActionRow::query().one(&db).await.unwrap();
	publish_action(&db, &rewards, pool.creator, pool.action, action.revision)
		.await
		.unwrap();
	let seen = opportunity(&db, &rewards, &action, pool.account)
		.await
		.unwrap()
		.reward
		.unwrap();
	assert_eq!(seen.status, RewardPoolStatus::Closed);
	// One of the two was reserved. Closing gives out no more and hides none.
	assert_eq!(seen.payouts_remaining, 1);
}

#[tokio::test]
async fn a_creator_who_did_not_sign_the_end_gets_it_again_and_nothing_moves() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let end = || end_early(&db, &rewards, pool.creator, pool.action);
	let first = end().await.unwrap();
	assert_eq!(first.refund_after - first.expires_at, Duration::days(3));
	let stored = pool.rows(&db).await;

	let again = end().await.unwrap();
	assert_eq!(again.unsigned_transaction, first.unsigned_transaction);
	assert_eq!(
		again.expires_at.timestamp_micros(),
		first.expires_at.timestamp_micros()
	);
	assert!(again.refund_after >= first.refund_after);
	assert_eq!(pool.rows(&db).await, stored);

	// They signed it. There is nothing left to end.
	plant(&rewards, &pool.ended_on_chain(Utc::now()), wallet);
	assert_eq!(refusal(end().await), RewardProblem::PoolEnded);

	// They never signed it, and the escrow ran to its own end.
	plant(&rewards, &pool.funded, wallet);
	chain(&rewards).set_time(pool.funded.expires_at.timestamp());
	assert_eq!(refusal(end().await), RewardProblem::PoolEnded);
	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	assert_eq!(refusal(end().await), RewardProblem::PoolEnded);
	assert_eq!(pool.rows(&db).await, stored);
}

#[tokio::test]
async fn only_the_creator_reads_ends_or_closes_an_escrow() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	let before = pool.rows(&db).await;
	let not_found = |refused| assert!(matches!(refused, Some(RewardsError::NotFound)));
	for stranger in [pool.account, Uuid::new_v4()] {
		not_found(
			creator_escrow_status(&db, &rewards, stranger, pool.action)
				.await
				.err(),
		);
		not_found(
			prepare_close(&db, &rewards, stranger, pool.action)
				.await
				.err(),
		);
		not_found(
			confirm_close(&db, &rewards, stranger, pool.action)
				.await
				.err(),
		);
		not_found(end_early(&db, &rewards, stranger, pool.action).await.err());
	}
	assert_eq!(pool.rows(&db).await, before);
}

#[tokio::test]
async fn an_escrow_the_server_never_saw_funded_is_neither_open_nor_closed() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	for (status, funded_at) in [
		("draft", None),
		("awaitingFunding", None),
		("unknown", Some(Utc::now())),
		("ended", None),
	] {
		pool.change(&db, |row| {
			row.status = status.to_owned();
			row.funded_at = funded_at;
		})
		.await;
		let before = pool.rows(&db).await;
		for refused in [
			refusal(prepare_close(&db, &rewards, pool.creator, pool.action).await),
			refusal(confirm_close(&db, &rewards, pool.creator, pool.action).await),
		] {
			assert_eq!(refused, RewardProblem::PoolNotFunded, "{status}");
		}
		assert_eq!(pool.rows(&db).await, before);
	}
}

#[tokio::test]
async fn a_new_arbiter_does_not_strand_the_creators_money() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	let rewards = rewards.with_arbiter(Address::from_bytes([6; 32]));
	prepare_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	pool.close_on_chain(&rewards);
	confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
}

#[tokio::test]
async fn a_stored_wallet_or_address_that_does_not_derive_is_refused() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	pool.close_on_chain(&rewards);
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	let other = Address::from_bytes([8; 32]).to_string();
	for wrong_wallet in [true, false] {
		pool.change(&db, |row| {
			row.creator_wallet = Some(Address::from_bytes(CREATOR_WALLET).to_string());
			row.escrow_address.clone_from(&pool.funded.escrow_address);
			if wrong_wallet {
				row.creator_wallet = Some(other.clone());
			} else {
				row.escrow_address = Some(other.clone());
			}
		})
		.await;
		let before = pool.rows(&db).await;
		assert_eq!(
			refusal(confirm_close(&db, &rewards, pool.creator, pool.action).await),
			RewardProblem::EscrowMismatch
		);
		assert_eq!(pool.rows(&db).await, before);
	}
}

#[tokio::test]
async fn the_creator_sees_where_their_escrow_stands() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let seen = |escrow: CreatorEscrow| {
		(
			escrow.stage,
			(escrow.in_escrow, escrow.owed, escrow.returning),
			escrow.returnable_from.map(|from| from.timestamp()),
		)
	};
	let refund = pool.funded.refund_after.timestamp();
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::Running, (2_000, 0, 2_000), Some(refund))
	);

	let payout = pool.reserve(&db, &rewards).await;
	for (status, owed) in [
		(RewardPayoutStatus::Reserved, 1_000),
		(RewardPayoutStatus::AwaitingWallet, 1_000),
		(RewardPayoutStatus::HeldForReview, 1_000),
		(RewardPayoutStatus::Releasing, 1_000),
		// Recorded at `confirmed`, and still in the vault at `finalized`.
		(RewardPayoutStatus::Released, 1_000),
		// Someone can repair what stopped it, and it is tried again.
		(RewardPayoutStatus::Failed, 1_000),
		(RewardPayoutStatus::Expired, 0),
	] {
		pool.set_payout(&db, payout, status).await;
		assert_eq!(
			seen(pool.escrow(&db, &rewards).await),
			(
				EscrowStage::Running,
				(2_000, owed, 2_000 - owed),
				Some(refund)
			),
			"{status:?}"
		);
	}
	pool.set_payout(&db, payout, RewardPayoutStatus::Released)
		.await;
	plant_with_releases(&rewards, &pool.funded, wallet, 0b01);
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::Running, (1_000, 0, 1_000), Some(refund))
	);

	// Ended here, and not signed: the money still waits for the first date.
	end_early(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::EndUnsigned, (1_000, 0, 1_000), Some(refund))
	);

	let ended = pool.ended_on_chain(Utc::now());
	let refund = ended.refund_after.timestamp();
	plant_with_releases(&rewards, &ended, wallet, 0b01);
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::Ended, (1_000, 0, 1_000), Some(refund))
	);

	// From the refund date on, a payout still reserved is owed nothing.
	pool.set_payout(&db, payout, RewardPayoutStatus::Reserved)
		.await;
	pool.reserve(&db, &rewards).await;
	chain(&rewards).set_time(refund);
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::Returnable, (1_000, 0, 1_000), None)
	);

	pool.close_on_chain(&rewards);
	let gone = pool.escrow(&db, &rewards).await;
	assert_eq!(gone.creator_wallet, Some(wallet.to_string()));
	assert_eq!(seen(gone), (EscrowStage::ClosedOnChain, (0, 0, 0), None));
	confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	chain(&rewards).answer_only(Some(0));
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::Closed, (0, 0, 0), None)
	);
	pool.change(&db, |row| row.status = "draft".to_owned())
		.await;
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::NotFunded, (0, 0, 0), None)
	);

	// Its wallet may have opened one that doesn't match, so this is read.
	pool.change(&db, |row| row.status = "awaitingFunding".to_owned())
		.await;
	assert!(is_unavailable(
		&creator_escrow_status(&db, &rewards, pool.creator, pool.action).await
	));
	chain(&rewards).answer_only(None);
	assert_eq!(
		seen(pool.escrow(&db, &rewards).await),
		(EscrowStage::NotFunded, (0, 0, 0), None)
	);
}

#[tokio::test]
async fn a_payout_is_owed_only_while_the_server_would_still_send_it() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let payout = pool.reserve(&db, &rewards).await;
	// The server ends the reward and the creator never signs, so the escrow
	// keeps its first dates while the server's own window closes sooner.
	end_early(&db, &rewards, pool.creator, pool.action)
		.await
		.unwrap();
	let server = reward_pool(&db, pool.creator, pool.action)
		.await
		.unwrap()
		.refund_after;
	assert!(server < pool.funded.refund_after);
	for (time, stage) in [
		(Utc::now(), EscrowStage::EndUnsigned),
		(pool.funded.expires_at, EscrowStage::Ended),
	] {
		chain(&rewards).set_time(time.timestamp());
		for (status, owed_after) in [
			(RewardPayoutStatus::Reserved, 0),
			(RewardPayoutStatus::AwaitingWallet, 0),
			(RewardPayoutStatus::HeldForReview, 0),
			(RewardPayoutStatus::Releasing, 0),
			(RewardPayoutStatus::Failed, 0),
			// It was sent in time, and `finalized` still has to show it.
			(RewardPayoutStatus::Released, 1_000),
		] {
			pool.set_payout(&db, payout, status).await;
			for (refund_after, owed) in [(server, 1_000), (Utc::now(), owed_after)] {
				pool.change(&db, |row| row.refund_after = refund_after)
					.await;
				let escrow = pool.escrow(&db, &rewards).await;
				assert_eq!(escrow.stage, stage);
				assert_eq!(
					(escrow.in_escrow, escrow.owed, escrow.returning),
					(2_000, owed, 2_000 - owed),
					"{stage:?} {status:?}"
				);
				// The money itself still waits for the escrow's own date.
				assert_eq!(
					escrow.returnable_from.map(|from| from.timestamp()),
					Some(pool.funded.refund_after.timestamp())
				);
			}
			if status != RewardPayoutStatus::Released {
				assert!(matches!(
					release_payout(&db, &rewards, payout).await,
					Err(RewardsError::Conflict("payoutClosed"))
				));
			}
		}
	}

	// From the escrow's own date on, nobody is paid from it.
	chain(&rewards).set_time(pool.funded.refund_after.timestamp());
	for refund_after in [server, Utc::now()] {
		pool.change(&db, |row| row.refund_after = refund_after)
			.await;
		pool.set_payout(&db, payout, RewardPayoutStatus::Failed)
			.await;
		let escrow = pool.escrow(&db, &rewards).await;
		assert_eq!(escrow.stage, EscrowStage::Returnable);
		assert_eq!((escrow.owed, escrow.returning), (0, 2_000));
	}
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

/// Another wallet of the same creator.
const OTHER_WALLET: [u8; 32] = [6; 32];

/// The chain's clock when a draft's funding is first prepared.
const ASKED_AT: i64 = 1_800_000_000;

/// The first second at which the program opens nothing with what the wallet was
/// given then. The Mollusk suite shows it with the server's own transaction, at
/// these same times.
const LAPSED_AT: i64 = ASKED_AT + 300;

/// A draft whose creator was given an `OpenEscrow` to sign.
struct Asked {
	creator: Uuid,
	action: Uuid,
}

async fn asked(db: &Db, rewards: &Rewards) -> Asked {
	let creator = Uuid::new_v4();
	let action = create_action(db, rewards, creator, "Ada", &request("asked"))
		.await
		.unwrap()
		.id;
	chain(rewards).set_time(ASKED_AT);
	let asked = Asked { creator, action };
	asked.prepare(db, rewards, CREATOR_WALLET).await.unwrap();
	asked
}

impl Asked {
	async fn prepare(
		&self,
		db: &Db,
		rewards: &Rewards,
		wallet: [u8; 32],
	) -> Result<verily_shared::RewardFundingPlan, RewardsError> {
		let wallet = Address::from_bytes(wallet).to_string();
		prepare_funding(db, rewards, self.creator, self.action, &wallet).await
	}

	async fn confirm(
		&self,
		db: &Db,
		rewards: &Rewards,
	) -> Result<verily_shared::RewardPoolView, RewardsError> {
		confirm_funding(db, rewards, self.creator, self.action, "").await
	}

	async fn pool(&self, db: &Db) -> verily_shared::RewardPoolView {
		reward_pool(db, self.creator, self.action).await.unwrap()
	}

	/// Saves other words and `terms` over the version that is stored.
	async fn save(
		&self,
		db: &Db,
		rewards: &Rewards,
		terms: Option<RewardTermsDraft>,
	) -> Result<verily_shared::ActionOpportunity, RewardsError> {
		let revision = ActionRow::query().one(db).await.unwrap().revision;
		let mut saved = request("asked");
		saved.title = "Plant two trees".to_owned();
		saved.reward = terms;
		save_action(db, rewards, self.creator, self.action, revision, &saved).await
	}
}

/// The chain's clock decides, because the program reads no other. The server's
/// can be wrong by any amount.
#[tokio::test]
async fn a_wallet_has_five_minutes_by_the_chains_clock_to_open_the_escrow() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	for now in [1_000, 4_000_000_000] {
		chain(&rewards).set_time(now);
		let plan = asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
		assert_eq!(deadline(&plan), now + 300);
	}
}

/// The wallet can still send either transaction, so another one waits for the
/// later deadline, whichever answer had it.
#[tokio::test]
async fn a_wallet_that_asks_twice_keeps_the_later_deadline() {
	for (first, second) in [(ASKED_AT, ASKED_AT + 60), (ASKED_AT + 60, ASKED_AT)] {
		let db = leptoskit_db::testing::sqlite().await;
		let rewards = rewards();
		let asked = asked(&db, &rewards).await;
		let mut row = RewardPoolRow::query().one(&db).await.unwrap();
		row.funding_open_before = None;
		row.save(&db).await.unwrap();
		for now in [first, second] {
			chain(&rewards).set_time(now);
			let plan = asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
			assert_eq!(deadline(&plan), now + 300, "each one has its own");
		}

		let later = ASKED_AT + 60 + 300;
		let row = RewardPoolRow::query().one(&db).await.unwrap();
		assert_eq!(row.funding_open_before, Some(later));
		chain(&rewards).set_time(later - 1);
		assert_eq!(
			refusal(asked.prepare(&db, &rewards, OTHER_WALLET).await),
			RewardProblem::FundingPending
		);
		chain(&rewards).set_time(later);
		asked.prepare(&db, &rewards, OTHER_WALLET).await.unwrap();
	}
}

/// The pool row, whole, to show what a call changed.
async fn pool_row(db: &Db) -> String {
	format!("{:?}", RewardPoolRow::query().one(db).await.unwrap())
}

/// `OpenEscrow` landed, and its slot is not finalized yet.
fn plant_unfinalized(rewards: &Rewards, pool: &verily_shared::RewardPoolView, creator: [u8; 32]) {
	for (address, account) in open_escrow(rewards, pool, Address::from_bytes(creator), 0) {
		chain(rewards).insert_unfinalized(address, account);
	}
}

#[tokio::test]
async fn a_pool_is_funded_only_once_its_escrow_is_finalized() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	let before = pool_row(&db).await;

	// The wallet has sent, and no node has it yet.
	assert_eq!(
		refusal(asked.confirm(&db, &rewards).await),
		RewardProblem::EscrowNotFound
	);
	// It landed, and could still be dropped.
	plant_unfinalized(&rewards, &waiting, CREATOR_WALLET);
	assert_eq!(
		refusal(asked.confirm(&db, &rewards).await),
		RewardProblem::EscrowNotFinal
	);
	assert_eq!(pool_row(&db).await, before);

	plant(&rewards, &waiting, Address::from_bytes(CREATOR_WALLET));
	let funded = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);
	assert!(funded.funding_signature.is_none());

	// A second check says the same, and changes nothing.
	let recorded = pool_row(&db).await;
	assert_eq!(asked.confirm(&db, &rewards).await.unwrap(), funded);
	assert_eq!(pool_row(&db).await, recorded);
}

#[tokio::test]
async fn an_escrow_that_never_appears_leaves_an_ordinary_draft() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = RewardPoolRow::query().one(&db).await.unwrap();
	let action = ActionRow::query().one(&db).await.unwrap();
	let before = pool_row(&db).await;

	for now in [ASKED_AT, LAPSED_AT - 1] {
		chain(&rewards).set_time(now);
		assert_eq!(
			refusal(asked.confirm(&db, &rewards).await),
			RewardProblem::EscrowNotFound,
			"at {now}"
		);
	}
	// Only a look at the chain can tell, and saving doesn't take one.
	chain(&rewards).set_time(LAPSED_AT);
	assert!(matches!(
		asked.save(&db, &rewards, request("").reward).await,
		Err(RewardsError::Authoring(
			ActionAuthoringProblem::RewardTermsLocked
		))
	));
	assert_eq!(pool_row(&db).await, before);

	let free = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(free.status, RewardPoolStatus::Draft);
	let mut expected = waiting.clone();
	"draft".clone_into(&mut expected.status);
	expected.creator_wallet = None;
	expected.escrow_address = None;
	expected.funding_open_before = None;
	let row = RewardPoolRow::query().one(&db).await.unwrap();
	expected.updated_at = row.updated_at;
	assert_eq!(row, expected, "its id and its terms stay");
	// What anyone read of the draft is still what it says.
	let read = ActionRow::query().one(&db).await.unwrap();
	assert_eq!(format!("{read:?}"), format!("{action:?}"));

	// Another device still waits. It's told the same, whatever its node knows.
	let settled = pool_row(&db).await;
	chain(&rewards).answer_only(Some(0));
	assert_eq!(asked.confirm(&db, &rewards).await.unwrap(), free);
	assert_eq!(pool_row(&db).await, settled);

	// It can be changed while nobody can reach the chain.
	let terms = RewardTermsDraft {
		amount_per_payout: 7_000,
		..request("").reward.unwrap()
	};
	asked.save(&db, &rewards, Some(terms)).await.unwrap();
	chain(&rewards).answer_only(None);
	// And funded from another wallet, with a deadline of its own.
	let again = asked.prepare(&db, &rewards, OTHER_WALLET).await.unwrap();
	assert_eq!(again.total_atoms, 14_000);
	let row = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!(row.chain_pool_id, waiting.chain_pool_id);
	assert_eq!(row.funding_open_before, Some(deadline(&again)));
	assert_eq!(
		refusal(asked.confirm(&db, &rewards).await),
		RewardProblem::EscrowNotFound
	);
}

/// The reward's end can pass before anything opens its escrow. Nobody can fund
/// it like that, so its creator has to be able to move the date.
#[tokio::test]
async fn a_reward_that_ended_before_its_escrow_opened_gets_a_new_date() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let mut row = RewardPoolRow::query().one(&db).await.unwrap();
	row.expires_at = Utc::now() - Duration::hours(1);
	row.refund_after = row.expires_at + Duration::days(row.refund_delay_days);
	row.save(&db).await.unwrap();
	assert_eq!(
		refusal(asked.prepare(&db, &rewards, CREATOR_WALLET).await),
		RewardProblem::PoolEnded
	);

	chain(&rewards).set_time(LAPSED_AT);
	let free = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(free.status, RewardPoolStatus::Draft);
	assert_eq!(
		refusal(asked.prepare(&db, &rewards, CREATOR_WALLET).await),
		RewardProblem::PoolEnded
	);
	asked.save(&db, &rewards, request("").reward).await.unwrap();
	asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
}

#[tokio::test]
async fn a_reward_whose_funding_lapsed_can_be_taken_off_the_draft() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	chain(&rewards).set_time(LAPSED_AT);
	asked.confirm(&db, &rewards).await.unwrap();
	let saved = asked.save(&db, &rewards, None).await.unwrap();
	assert!(saved.reward.is_none());
	assert_eq!(RewardPoolRow::query().count(&db).await.unwrap(), 0);
	publish_action(&db, &rewards, asked.creator, asked.action, saved.revision)
		.await
		.unwrap();
}

/// Only a pool whose escrow the server saw gives out payouts, and such a pool
/// never waits for an escrow again. So one that goes back to a draft has none.
#[tokio::test]
async fn a_pool_gives_out_no_payout_before_its_escrow_is_seen() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let pool = asked.pool(&db).await.pool_id;
	let attempt = Uuid::new_v4();
	let reserve =
		async || reserve_payout(&db, &rewards, pool, attempt, Uuid::new_v4(), Utc::now()).await;

	assert_eq!(refusal(reserve().await), RewardProblem::PoolEnded);
	chain(&rewards).set_time(LAPSED_AT);
	let free = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(free.status, RewardPoolStatus::Draft);
	assert_eq!(refusal(reserve().await), RewardProblem::PoolEnded);
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 0);
	let row = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!((row.payouts_reserved, row.payouts_released), (0, 0));

	// Once it has given one out, nothing takes the pool back.
	asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
	let waiting = asked.pool(&db).await;
	plant(&rewards, &waiting, Address::from_bytes(CREATOR_WALLET));
	asked.confirm(&db, &rewards).await.unwrap();
	reserve().await.unwrap();
	let (escrow, _) = accounts(&rewards, &waiting);
	chain(&rewards).remove(&escrow);
	chain(&rewards).set_time(LAPSED_AT + 86_400);
	let funded = pool_row(&db).await;
	let checked = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(checked.status, RewardPoolStatus::Funded);
	assert!(asked.prepare(&db, &rewards, CREATOR_WALLET).await.is_err());
	assert_eq!(pool_row(&db).await, funded);
}

#[tokio::test]
async fn an_escrow_with_other_terms_never_funds_the_pool() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let mut other = asked.pool(&db).await;
	other.amount_per_payout -= 1;
	plant(&rewards, &other, Address::from_bytes(CREATOR_WALLET));
	let before = pool_row(&db).await;

	for now in [ASKED_AT, LAPSED_AT] {
		chain(&rewards).set_time(now);
		assert_eq!(
			refusal(asked.confirm(&db, &rewards).await),
			RewardProblem::EscrowMismatch
		);
		// Money is in it all the same, so nothing else is signed.
		for wallet in [CREATOR_WALLET, OTHER_WALLET] {
			assert_eq!(
				refusal(asked.prepare(&db, &rewards, wallet).await),
				RewardProblem::EscrowExists
			);
		}
	}
	assert_eq!(pool_row(&db).await, before);
}

/// Plants the escrow the wallet was asked to open, but with `change` made to
/// it, as the program would have written it. Returns what it says and what its
/// vault holds.
fn plant_changed(
	rewards: &Rewards,
	pool: &verily_shared::RewardPoolView,
	change: impl FnOnce(&mut DecodedEscrow),
) -> (DecodedEscrow, i64) {
	let creator = Address::from_bytes(CREATOR_WALLET);
	let [(address, mut account), (_, mut vault)] = open_escrow(rewards, pool, creator, 0);
	let mut escrow = decode_escrow(&account.data).unwrap();
	change(&mut escrow);
	escrow.refund_after = escrow.expires_at + i64::from(escrow.refund_delay);
	escrow.vault = token_account(address, escrow.mint);
	let unpaid = u64::from(escrow.max_payouts - escrow.released_count);
	let balance = escrow.amount_per_payout * unpaid;
	account.data = encode_escrow(&escrow).to_vec();
	vault.data[..32].copy_from_slice(escrow.mint.as_bytes());
	vault.data[64..72].copy_from_slice(&balance.to_le_bytes());
	chain(rewards).insert(address, account);
	chain(rewards).insert(escrow.vault, vault);
	(escrow, i64::try_from(balance).unwrap())
}

impl Asked {
	async fn escrow(&self, db: &Db, rewards: &Rewards) -> Result<CreatorEscrow, RewardsError> {
		creator_escrow_status(db, rewards, self.creator, self.action).await
	}

	/// Ends an escrow that doesn't match, as the draft asks for it.
	async fn end(
		&self,
		db: &Db,
		rewards: &Rewards,
	) -> Result<verily_shared::RewardEndPlan, RewardsError> {
		end_mismatched(db, rewards, self.creator, self.action).await
	}

	/// Ends a funded reward, as its own page asks for it.
	async fn end_reward(
		&self,
		db: &Db,
		rewards: &Rewards,
	) -> Result<verily_shared::RewardEndPlan, RewardsError> {
		end_early(db, rewards, self.creator, self.action).await
	}

	async fn close(
		&self,
		db: &Db,
		rewards: &Rewards,
	) -> Result<verily_shared::RewardClosePlan, RewardsError> {
		prepare_close(db, rewards, self.creator, self.action).await
	}

	/// The answers for a draft with no escrow to end or close.
	async fn has_nothing_to_take_back(&self, db: &Db, rewards: &Rewards, what: &str) {
		let before = pool_row(db).await;
		let escrow = self.escrow(db, rewards).await.unwrap();
		assert_eq!(escrow.stage, EscrowStage::NotFunded, "{what}");
		assert_eq!((escrow.in_escrow, escrow.mismatch), (0, None), "{what}");
		for refused in [
			refusal(self.end(db, rewards).await),
			refusal(self.end_reward(db, rewards).await),
		] {
			assert_eq!(refused, RewardProblem::PoolEnded, "{what}");
		}
		for refused in [
			refusal(self.close(db, rewards).await),
			refusal(confirm_close(db, rewards, self.creator, self.action).await),
		] {
			assert_eq!(refused, RewardProblem::PoolNotFunded, "{what}");
		}
		assert_eq!(pool_row(db).await, before, "{what}");
	}
}

/// The creator's wallet opened an escrow that can't fund the reward. Its own
/// dates, vault and mint say when and how the money comes back, and then the
/// draft is an ordinary one again.
#[tokio::test]
async fn a_creator_takes_the_money_back_from_an_escrow_that_does_not_match() {
	type Change = fn(&mut DecodedEscrow);
	const DAY: i64 = 86_400;
	let other_mint = Address::from_bytes([9; 32]);
	let changes: [(&str, Change); 6] = [
		("amount", |escrow| escrow.amount_per_payout = 700),
		("payouts", |escrow| escrow.max_payouts = 5),
		("end", |escrow| escrow.expires_at += 90 * DAY),
		("delay", |escrow| escrow.refund_delay = 5 * 86_400 + 1),
		("arbiter", |escrow| {
			escrow.arbiter = Address::from_bytes([5; 32]);
		}),
		("mint", |escrow| escrow.mint = Address::from_bytes([9; 32])),
	];
	for (what, change) in changes {
		let db = leptoskit_db::testing::sqlite().await;
		let rewards = rewards();
		let asked = asked(&db, &rewards).await;
		let waiting = asked.pool(&db).await;
		let (escrow, balance) = plant_changed(&rewards, &waiting, change);
		let before = pool_row(&db).await;
		let delay = i64::from(escrow.refund_delay);
		let mismatch = MismatchedEscrow {
			other_token: what == "mint",
			refund_delay_days: if what == "delay" { 6 } else { 3 },
		};

		for (now, stage) in [
			(escrow.expires_at - DAY, EscrowStage::Running),
			(escrow.expires_at - 1, EscrowStage::Running),
			(escrow.expires_at, EscrowStage::Ended),
			(escrow.refund_after - 1, EscrowStage::Ended),
			(escrow.refund_after, EscrowStage::Returnable),
		] {
			let what = format!("{what} at {now}");
			chain(&rewards).set_time(now);
			assert_eq!(
				refusal(asked.confirm(&db, &rewards).await),
				RewardProblem::EscrowMismatch,
				"{what}"
			);
			let seen = asked.escrow(&db, &rewards).await.unwrap();
			assert_eq!(seen.stage, stage, "{what}");
			assert_eq!(seen.creator_wallet, waiting.creator_wallet);
			assert_eq!(
				(seen.in_escrow, seen.owed, seen.returning),
				(balance, 0, balance),
				"{what}"
			);
			assert_eq!(
				seen.returnable_from.map(|from| from.timestamp()),
				(stage != EscrowStage::Returnable).then_some(escrow.refund_after),
				"{what}"
			);
			assert_eq!(seen.mismatch, Some(mismatch), "{what}");

			let ended = asked.end(&db, &rewards).await;
			if stage == EscrowStage::Running {
				let ended = ended.unwrap();
				assert_eq!(ended.expires_at.timestamp(), now);
				assert_eq!(ended.refund_after.timestamp(), now + delay);
				let (tx, instructions) = decode_creator_transaction(&ended.unsigned_transaction);
				assert_eq!(
					tx.message().signers(),
					core::slice::from_ref(&escrow.creator)
				);
				let [end] = instructions.as_slice() else {
					panic!("one instruction");
				};
				assert_eq!(end.program, rewards.program_id());
				let (address, _) = accounts(&rewards, &waiting);
				assert_eq!(end.accounts, [escrow.creator, address]);
				assert_eq!(end.data, [verily_rewards::chain::END_EARLY_DISCRIMINATOR]);
			} else {
				assert_eq!(refusal(ended), RewardProblem::PoolEnded, "{what}");
			}

			let closed = asked.close(&db, &rewards).await;
			if stage == EscrowStage::Returnable {
				let closed = closed.unwrap();
				assert_eq!((closed.pool_id, closed.amount), (waiting.pool_id, balance));
				let (tx, instructions) = decode_creator_transaction(&closed.unsigned_transaction);
				assert_eq!(
					tx.message().signers(),
					core::slice::from_ref(&escrow.creator)
				);
				let [create, close] = instructions.as_slice() else {
					panic!("the creator's token account, then the close");
				};
				let (address, usual_vault) = accounts(&rewards, &waiting);
				assert_eq!(escrow.vault != usual_vault, escrow.mint == other_mint);
				let own = token_account(escrow.creator, escrow.mint);
				assert_eq!(
					create.accounts[..4],
					[escrow.creator, own, escrow.creator, escrow.mint]
				);
				assert_eq!(
					close.accounts,
					[
						escrow.creator,
						address,
						escrow.vault,
						own,
						escrow.mint,
						TOKEN_PROGRAM
					]
				);
			} else {
				assert_eq!(refusal(closed), RewardProblem::EscrowStillOpen, "{what}");
			}
			assert_eq!(
				refusal(confirm_close(&db, &rewards, asked.creator, asked.action).await),
				RewardProblem::PoolNotFunded
			);
			// The row never described this escrow, and nothing here writes to it.
			assert_eq!(pool_row(&db).await, before, "{what}");
		}

		// Only the chain says that the money is back.
		let (address, _) = accounts(&rewards, &waiting);
		chain(&rewards).remove(&address);
		chain(&rewards).remove(&escrow.vault);
		asked
			.has_nothing_to_take_back(&db, &rewards, "after the close")
			.await;
		// A close comes days after the deadline of what the wallet was given.
		chain(&rewards).set_time(escrow.refund_after.max(LAPSED_AT));
		let free = asked.confirm(&db, &rewards).await.unwrap();
		assert_eq!(free.status, RewardPoolStatus::Draft);
		assert_eq!((&free.creator_wallet, &free.escrow_address), (&None, &None));

		// The draft can be changed, and funded again at the same address.
		let terms = RewardTermsDraft {
			amount_per_payout: 7_000,
			..request("").reward.unwrap()
		};
		asked.save(&db, &rewards, Some(terms)).await.unwrap();
		let again = asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
		assert_eq!(again.escrow_address, address.to_string());
		plant(&rewards, &asked.pool(&db).await, escrow.creator);
		let funded = asked.confirm(&db, &rewards).await.unwrap();
		assert_eq!(funded.status, RewardPoolStatus::Funded);
		let running = asked.escrow(&db, &rewards).await.unwrap();
		assert_eq!((running.in_escrow, running.mismatch), (14_000, None));
	}
}

/// An escrow that paid everyone closes before any date, for its SOL deposit.
#[tokio::test]
async fn an_escrow_that_does_not_match_closes_once_it_has_paid_everyone() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	let paid = |count: u16| {
		plant_changed(&rewards, &waiting, |escrow| {
			escrow.arbiter = Address::from_bytes([5; 32]);
			escrow.expires_at = ASKED_AT + 86_400;
			escrow.released_count = count;
			escrow.released[0] = u8::try_from((1 << count) - 1).unwrap();
		})
	};
	let before = pool_row(&db).await;

	paid(1);
	let seen = asked.escrow(&db, &rewards).await.unwrap();
	assert_eq!((seen.stage, seen.in_escrow), (EscrowStage::Running, 1_000));
	assert_eq!(
		refusal(asked.close(&db, &rewards).await),
		RewardProblem::EscrowStillOpen
	);

	paid(2);
	let seen = asked.escrow(&db, &rewards).await.unwrap();
	assert_eq!((seen.stage, seen.in_escrow), (EscrowStage::Returnable, 0));
	assert_eq!(asked.close(&db, &rewards).await.unwrap().amount, 0);
	assert_eq!(
		refusal(asked.end(&db, &rewards).await),
		RewardProblem::PoolEnded
	);
	assert_eq!(pool_row(&db).await, before);
}

/// Only the request that names such an escrow ends it. The other one means a
/// reward that people can earn, and says so before anyone agrees to it.
#[tokio::test]
async fn an_escrow_that_does_not_match_is_not_ended_as_a_reward() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	let (escrow, _) = plant_changed(&rewards, &waiting, |escrow| escrow.max_payouts = 5);
	chain(&rewards).set_time(escrow.expires_at - 1);
	let before = pool_row(&db).await;
	assert_eq!(
		refusal(asked.end_reward(&db, &rewards).await),
		RewardProblem::PoolEnded
	);
	assert_eq!(pool_row(&db).await, before);
	asked.end(&db, &rewards).await.unwrap();
}

/// A wrong setting on our side made a good escrow a mismatch. While its creator
/// decides in their wallet, the setting is fixed and another device checks.
#[tokio::test]
async fn a_reward_that_was_funded_meanwhile_is_not_ended_as_a_mismatch() {
	let db = leptoskit_db::testing::sqlite().await;
	let arbiter = rewards().arbiter_address().unwrap();
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	plant(&rewards, &waiting, Address::from_bytes(CREATOR_WALLET));
	let running = waiting.expires_at.timestamp() - 1;
	chain(&rewards).set_time(running);

	let rewards = rewards.with_arbiter(Address::from_bytes([5; 32]));
	let seen = asked.escrow(&db, &rewards).await.unwrap();
	assert_eq!(seen.stage, EscrowStage::Running);
	assert!(seen.mismatch.is_some());

	let rewards = rewards.with_arbiter(arbiter);
	let funded = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);
	let before = pool_row(&db).await;
	assert_eq!(
		refusal(asked.end(&db, &rewards).await),
		RewardProblem::PoolEnded
	);
	// The program allows no close either while people can still earn it.
	for now in [running, waiting.refund_after.timestamp() - 1] {
		chain(&rewards).set_time(now);
		assert_eq!(
			refusal(asked.close(&db, &rewards).await),
			RewardProblem::EscrowStillOpen
		);
	}
	assert_eq!(pool_row(&db).await, before);

	// From the refund date on it pays nobody, so what is left is the creator's.
	chain(&rewards).set_time(waiting.refund_after.timestamp());
	assert_eq!(asked.close(&db, &rewards).await.unwrap().amount, 2_000);
	assert_eq!(asked.pool(&db).await.status, RewardPoolStatus::Funded);

	// Its own page can still end it.
	chain(&rewards).set_time(running);
	asked.end_reward(&db, &rewards).await.unwrap();
	assert_eq!(asked.pool(&db).await.status, RewardPoolStatus::Ended);
}

/// It funds the reward as soon as somebody checks. Until then nothing here may
/// end or close it, however long ago it was opened.
#[tokio::test]
async fn an_escrow_that_matches_is_never_ended_or_closed_before_it_counts() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	plant_unfinalized(&rewards, &waiting, CREATOR_WALLET);
	asked
		.has_nothing_to_take_back(&db, &rewards, "not final yet")
		.await;
	plant(&rewards, &waiting, Address::from_bytes(CREATOR_WALLET));
	for now in [
		waiting.expires_at.timestamp() - 1,
		waiting.expires_at.timestamp(),
		waiting.refund_after.timestamp(),
	] {
		chain(&rewards).set_time(now);
		asked
			.has_nothing_to_take_back(&db, &rewards, &format!("at {now}"))
			.await;
	}
	let funded = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);
}

/// Only an escrow the program wrote for the recorded wallet, at the recorded
/// address, is that wallet's to end or close.
#[tokio::test]
async fn what_is_not_the_creators_own_escrow_is_neither_ended_nor_closed() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	let (address, _) = accounts(&rewards, &waiting);
	let changed = |change: fn(&mut DecodedEscrow)| {
		plant_changed(&rewards, &waiting, |escrow| {
			escrow.amount_per_payout = 700;
			change(escrow);
		})
	};
	let account = |change: fn(&mut RawAccount)| {
		let (escrow, _) = changed(|_| {});
		let mut account = RawAccount {
			owner: rewards.program_id(),
			data: encode_escrow(&escrow).to_vec(),
			executable: false,
		};
		change(&mut account);
		chain(&rewards).insert(address, account);
	};

	let (escrow, _) = changed(|_| {});
	let past_every_date = escrow.refund_after;
	for now in [escrow.expires_at - 1, past_every_date] {
		chain(&rewards).set_time(now);
		let nothing = async |what: &str| {
			assert_eq!(
				refusal(asked.confirm(&db, &rewards).await),
				RewardProblem::EscrowMismatch,
				"{what}"
			);
			asked.has_nothing_to_take_back(&db, &rewards, what).await;
		};
		account(|account| account.owner = Address::from_bytes([1; 32]));
		nothing("another program's account").await;
		account(|account| account.data.truncate(434));
		nothing("another layout").await;
		account(|account| account.data[1] += 1);
		nothing("another version").await;
		changed(|escrow| escrow.creator = Address::from_bytes(OTHER_WALLET));
		nothing("another creator").await;
		changed(|escrow| escrow.pool_id = [8; 16]);
		nothing("another pool").await;
		changed(|escrow| escrow.bump ^= 1);
		nothing("another bump").await;
		changed(|escrow| escrow.released_count = 1);
		nothing("a count without its bit").await;
		changed(|escrow| escrow.released[1] = 1);
		nothing("a bit past the last payout").await;
	}

	// The row names another wallet or address than the escrow's, or none.
	let (escrow, _) = changed(|_| {});
	let stored = RewardPoolRow::query().one(&db).await.unwrap();
	let other = Address::from_bytes(OTHER_WALLET).to_string();
	for (wallet, recorded) in [
		(Some(other.clone()), stored.escrow_address.clone()),
		(None, stored.escrow_address.clone()),
		(stored.creator_wallet.clone(), Some(other)),
		(stored.creator_wallet.clone(), None),
	] {
		let mut row = RewardPoolRow::query().one(&db).await.unwrap();
		row.creator_wallet = wallet;
		row.escrow_address = recorded;
		row.save(&db).await.unwrap();
		asked
			.has_nothing_to_take_back(&db, &rewards, "a row that doesn't derive")
			.await;
	}
	let mut row = RewardPoolRow::query().one(&db).await.unwrap();
	row.creator_wallet = stored.creator_wallet;
	row.escrow_address = stored.escrow_address;
	row.save(&db).await.unwrap();

	// Back to what it was, and still nobody else's.
	assert_eq!(escrow.refund_after, past_every_date);
	let stranger = Asked {
		creator: Uuid::new_v4(),
		action: asked.action,
	};
	assert!(matches!(
		stranger.escrow(&db, &rewards).await,
		Err(RewardsError::NotFound)
	));
	assert!(matches!(
		stranger.end(&db, &rewards).await,
		Err(RewardsError::NotFound)
	));
	assert!(matches!(
		stranger.close(&db, &rewards).await,
		Err(RewardsError::NotFound)
	));
	asked.close(&db, &rewards).await.unwrap();
}

/// An escrow has the same address on every network. A server elsewhere, or one
/// without a chain, doesn't even look for it.
#[tokio::test]
async fn an_escrow_that_does_not_match_is_only_read_on_its_own_network() {
	let db = leptoskit_db::testing::sqlite().await;
	let home = rewards();
	let asked = asked(&db, &home).await;
	let waiting = asked.pool(&db).await;
	let mut other_cluster = rewards();
	other_cluster.cluster = verily_shared::RewardCluster::Mainnet;
	let mut other_mint = rewards();
	other_mint.mint = Address::from_bytes([7; 32]).to_string();
	for elsewhere in [&other_cluster, &other_mint] {
		let (escrow, _) = plant_changed(elsewhere, &waiting, |escrow| escrow.max_payouts = 5);
		chain(elsewhere).set_time(escrow.refund_after);
		chain(elsewhere).answer_only(Some(0));
		asked
			.has_nothing_to_take_back(&db, elsewhere, "elsewhere")
			.await;
	}
	asked
		.has_nothing_to_take_back(&db, &Rewards::closed().unwrap(), "no chain")
		.await;
}

/// "Nothing is there" is only ever said of a chain that was read.
#[tokio::test]
async fn an_escrow_that_does_not_match_and_cannot_be_read_is_not_called_gone() {
	for other_token in [false, true] {
		let db = leptoskit_db::testing::sqlite().await;
		let rewards = rewards();
		let asked = asked(&db, &rewards).await;
		let waiting = asked.pool(&db).await;
		let (address, _) = accounts(&rewards, &waiting);
		let (escrow, _) = plant_changed(&rewards, &waiting, |escrow| {
			escrow.max_payouts = 5;
			if other_token {
				escrow.mint = Address::from_bytes([9; 32]);
			}
		});
		let before = pool_row(&db).await;
		let chain = chain(&rewards);

		// The endpoint stops at each read a step needs.
		for (now, step) in [
			(escrow.expires_at - 1, "read"),
			(escrow.expires_at - 1, "end"),
			(escrow.refund_after, "close"),
		] {
			chain.set_time(now);
			let mut answered = 0;
			loop {
				chain.answer_only(Some(answered));
				let failed = match step {
					"read" => asked.escrow(&db, &rewards).await.err(),
					"end" => asked.end(&db, &rewards).await.err(),
					_ => asked.close(&db, &rewards).await.err(),
				};
				let Some(failed) = failed else {
					break;
				};
				assert!(
					matches!(failed, RewardsError::Unavailable),
					"{step} after {answered}: {failed:?}"
				);
				answered += 1;
			}
			assert!(answered > 0, "{step} reads the chain");
			chain.answer_only(None);
		}

		// The vault is frozen, or isn't there.
		for frozen in [true, false] {
			if frozen {
				let mut data = vec![0u8; 165];
				data[..32].copy_from_slice(escrow.mint.as_bytes());
				data[32..64].copy_from_slice(address.as_bytes());
				data[64] = 1;
				data[108] = 2;
				chain.insert(
					escrow.vault,
					RawAccount {
						owner: TOKEN_PROGRAM,
						data,
						executable: false,
					},
				);
			} else {
				chain.remove(&escrow.vault);
			}
			for refused in [
				refusal(asked.escrow(&db, &rewards).await),
				refusal(asked.end(&db, &rewards).await),
				refusal(asked.close(&db, &rewards).await),
			] {
				assert_eq!(refused, RewardProblem::EscrowMismatch);
			}
		}
		assert_eq!(pool_row(&db).await, before);
	}
}

/// A pool that was funded has its own answers, whatever its escrow says now.
#[tokio::test]
async fn a_funded_pool_never_takes_the_way_of_an_escrow_that_does_not_match() {
	for status in ["funded", "ended", "closed"] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let (escrow, _) = plant_changed(&rewards, &pool.funded, |escrow| {
			escrow.amount_per_payout = 700;
		});
		chain(&rewards).set_time(escrow.refund_after);
		pool.change(&db, |row| status.clone_into(&mut row.status))
			.await;
		let before = pool.rows(&db).await;
		let seen = creator_escrow_status(&db, &rewards, pool.creator, pool.action).await;
		let closed = prepare_close(&db, &rewards, pool.creator, pool.action).await;
		assert_eq!(
			refusal(end_mismatched(&db, &rewards, pool.creator, pool.action).await),
			RewardProblem::PoolEnded
		);
		if status == "closed" {
			let seen = seen.unwrap();
			assert_eq!((seen.stage, seen.mismatch), (EscrowStage::Closed, None));
			assert_eq!(refusal(closed), RewardProblem::EscrowClosed);
			assert_eq!(
				refusal(end_early(&db, &rewards, pool.creator, pool.action).await),
				RewardProblem::PoolEnded
			);
		} else {
			assert_eq!(refusal(seen), RewardProblem::EscrowMismatch);
			assert_eq!(refusal(closed), RewardProblem::EscrowMismatch);
		}
		assert_eq!(pool.rows(&db).await, before);
	}
}

#[tokio::test]
async fn nothing_is_signed_again_while_the_recorded_escrow_is_on_chain() {
	// The node that answers the newer read may be behind, so either one counts.
	for (finalized, confirmed) in [(false, true), (true, true), (true, false)] {
		let db = leptoskit_db::testing::sqlite().await;
		let rewards = rewards();
		let asked = asked(&db, &rewards).await;
		let waiting = asked.pool(&db).await;
		if finalized {
			plant(&rewards, &waiting, Address::from_bytes(CREATOR_WALLET));
		} else {
			plant_unfinalized(&rewards, &waiting, CREATOR_WALLET);
		}
		if !confirmed {
			let (escrow, _) = accounts(&rewards, &waiting);
			chain(&rewards).remove_unfinalized(escrow);
		}
		let before = pool_row(&db).await;

		// However long ago it was sent.
		for now in [ASKED_AT, LAPSED_AT] {
			chain(&rewards).set_time(now);
			for wallet in [CREATOR_WALLET, OTHER_WALLET] {
				assert_eq!(
					refusal(asked.prepare(&db, &rewards, wallet).await),
					RewardProblem::EscrowExists,
					"finalized: {finalized}, confirmed: {confirmed}, at {now}"
				);
			}
		}
		assert_eq!(pool_row(&db).await, before);
	}
}

#[tokio::test]
async fn another_wallet_waits_until_the_first_escrow_can_no_longer_open() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let first = asked.pool(&db).await;
	let before = pool_row(&db).await;

	for now in [ASKED_AT, LAPSED_AT - 1] {
		chain(&rewards).set_time(now);
		assert_eq!(
			refusal(asked.prepare(&db, &rewards, OTHER_WALLET).await),
			RewardProblem::FundingPending,
			"at {now}"
		);
	}
	assert_eq!(pool_row(&db).await, before);

	// The first wallet asks again, so its new transaction counts from here.
	let again = asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
	chain(&rewards).set_time(deadline(&again) - 1);
	assert_eq!(
		refusal(asked.prepare(&db, &rewards, OTHER_WALLET).await),
		RewardProblem::FundingPending
	);

	// From the second the program opens nothing with either of them.
	chain(&rewards).set_time(deadline(&again));
	let plan = asked.prepare(&db, &rewards, OTHER_WALLET).await.unwrap();
	assert_ne!(Some(&plan.escrow_address), first.escrow_address.as_ref());
	assert_eq!(deadline(&plan), deadline(&again) + 300);
	let second = asked.pool(&db).await;
	assert_eq!(second.escrow_address, Some(plan.escrow_address));
	assert_eq!(
		second.creator_wallet,
		Some(Address::from_bytes(OTHER_WALLET).to_string())
	);

	// Now the first wallet is the other one.
	assert_eq!(
		refusal(asked.prepare(&db, &rewards, CREATOR_WALLET).await),
		RewardProblem::FundingPending
	);
}

#[tokio::test]
async fn a_pool_without_a_stored_deadline_stays_with_its_wallet_until_it_ends() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let mut row = RewardPoolRow::query().one(&db).await.unwrap();
	row.funding_open_before = None;
	row.save(&db).await.unwrap();
	let end = row.expires_at.timestamp();

	chain(&rewards).set_time(end - 1);
	assert_eq!(
		refusal(asked.prepare(&db, &rewards, OTHER_WALLET).await),
		RewardProblem::FundingPending
	);
	let before = pool_row(&db).await;
	assert_eq!(
		refusal(asked.confirm(&db, &rewards).await),
		RewardProblem::EscrowNotFound
	);
	assert_eq!(pool_row(&db).await, before);

	// Its own wallet can ask again, and that stores one. What it was given
	// before has no deadline, so the program doesn't take it at all.
	chain(&rewards).set_time(ASKED_AT);
	let again = asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
	chain(&rewards).set_time(deadline(&again));
	asked.prepare(&db, &rewards, OTHER_WALLET).await.unwrap();

	// The program opens nothing from the reward's end on, so that one is proof too.
	let mut row = RewardPoolRow::query().one(&db).await.unwrap();
	row.funding_open_before = None;
	row.save(&db).await.unwrap();
	chain(&rewards).set_time(end);
	let free = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(free.status, RewardPoolStatus::Draft);
}

#[tokio::test]
async fn a_chain_that_cannot_be_read_allows_no_second_escrow() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	chain(&rewards).set_time(LAPSED_AT);
	let before = pool_row(&db).await;

	// The endpoint stops at each read a switch needs.
	let mut answered = 0;
	loop {
		chain(&rewards).answer_only(Some(answered));
		let prepared = asked.prepare(&db, &rewards, OTHER_WALLET).await;
		if prepared.is_ok() {
			break;
		}
		assert!(is_unavailable(&prepared), "after {answered}: {prepared:?}");
		assert_eq!(pool_row(&db).await, before);
		answered += 1;
	}
	assert_eq!(answered, 3, "the snapshot, the newer escrow, the blockhash");
}

/// An escrow's address is the same on every network, so its absence means
/// something only on the network the pool was prepared for.
#[tokio::test]
async fn another_network_says_nothing_about_a_pool() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	let before = pool_row(&db).await;

	let mut other_cluster = self::rewards();
	other_cluster.cluster = verily_shared::RewardCluster::Mainnet;
	let mut other_mint = self::rewards();
	other_mint.mint = Address::from_bytes([7; 32]).to_string();
	for elsewhere in [other_cluster, other_mint] {
		// The escrow is absent there, and its deadline has passed.
		chain(&elsewhere).set_time(LAPSED_AT);
		assert!(is_unavailable(&asked.confirm(&db, &elsewhere).await));
		for wallet in [CREATOR_WALLET, OTHER_WALLET] {
			assert!(is_unavailable(
				&asked.prepare(&db, &elsewhere, wallet).await
			));
		}
		// One that is there isn't this pool's either.
		plant(&elsewhere, &waiting, Address::from_bytes(CREATOR_WALLET));
		assert!(is_unavailable(&asked.confirm(&db, &elsewhere).await));
		assert_eq!(pool_row(&db).await, before);
	}

	// Back on its own network, the first transaction can still land.
	assert_eq!(
		refusal(asked.prepare(&db, &rewards, OTHER_WALLET).await),
		RewardProblem::FundingPending
	);
	plant(&rewards, &waiting, Address::from_bytes(CREATOR_WALLET));
	assert!(asked.confirm(&db, &rewards).await.is_ok());
}

#[tokio::test]
async fn a_new_arbiter_is_a_mismatch_only_once_there_is_an_escrow() {
	let db = leptoskit_db::testing::sqlite().await;
	let asked = asked(&db, &rewards()).await;
	let rotated = rewards().with_arbiter(Address::from_bytes([5; 32]));
	// Its chain has a clock of its own, which would show the real time.
	chain(&rotated).set_time(ASKED_AT);
	assert_eq!(
		refusal(asked.confirm(&db, &rotated).await),
		RewardProblem::EscrowNotFound
	);
	plant(
		&rotated,
		&asked.pool(&db).await,
		Address::from_bytes(CREATOR_WALLET),
	);
	assert_eq!(
		refusal(asked.confirm(&db, &rotated).await),
		RewardProblem::EscrowMismatch
	);
	// Nobody can pay from it any more, so the money doesn't stay there.
	chain(&rotated).set_time(asked.pool(&db).await.refund_after.timestamp());
	asked.close(&db, &rotated).await.unwrap();
}

/// Rewards are switched off, or the server hasn't checked its network yet.
#[tokio::test]
async fn a_server_that_is_not_ready_has_not_seen_funding_fail() {
	let db = leptoskit_db::testing::sqlite().await;
	let asked = asked(&db, &rewards()).await;
	let before = pool_row(&db).await;
	let closed = Rewards::closed().unwrap();
	assert!(!closed.chain_ready());
	assert!(is_unavailable(&asked.confirm(&db, &closed).await));
	assert!(is_unavailable(
		&asked.prepare(&db, &closed, OTHER_WALLET).await
	));
	assert_eq!(pool_row(&db).await, before);
}

#[tokio::test]
async fn a_check_that_cannot_read_the_chain_says_so() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	chain(&rewards).set_time(LAPSED_AT);
	let before = pool_row(&db).await;

	let mut answered = 0;
	loop {
		chain(&rewards).answer_only(Some(answered));
		let checked = asked.confirm(&db, &rewards).await;
		if !is_unavailable(&checked) {
			assert_eq!(checked.unwrap().status, RewardPoolStatus::Draft);
			break;
		}
		assert_eq!(pool_row(&db).await, before, "after {answered}");
		answered += 1;
	}
	assert_eq!(answered, 2, "the snapshot, and the newer escrow");

	// With the escrow there, one unread chain is still not a refusal.
	chain(&rewards).answer_only(None);
	asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
	plant(
		&rewards,
		&asked.pool(&db).await,
		Address::from_bytes(CREATOR_WALLET),
	);
	chain(&rewards).answer_only(Some(0));
	assert!(is_unavailable(&asked.confirm(&db, &rewards).await));
	chain(&rewards).answer_only(None);
	assert!(asked.confirm(&db, &rewards).await.is_ok());
}

#[tokio::test]
async fn lamports_sent_to_the_escrows_address_are_not_an_escrow() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let (escrow, _) = accounts(&rewards, &asked.pool(&db).await);
	chain(&rewards).insert(
		escrow,
		RawAccount {
			owner: SYSTEM_PROGRAM,
			data: Vec::new(),
			executable: false,
		},
	);
	assert_eq!(
		refusal(asked.confirm(&db, &rewards).await),
		RewardProblem::EscrowNotFound
	);
	asked.prepare(&db, &rewards, CREATOR_WALLET).await.unwrap();
	chain(&rewards).set_time(LAPSED_AT);
	let free = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(free.status, RewardPoolStatus::Draft);
}

/// Every stored pool and payout, except for when the chain was last looked at.
async fn stored_rows(db: &Db) -> String {
	let mut pools = RewardPoolRow::query().all(db).await.unwrap();
	for pool in &mut pools {
		pool.chain_looked_at = None;
	}
	let payouts = RewardPayoutRow::query().all(db).await.unwrap();
	format!("{pools:?} {payouts:?}")
}

async fn looked_at(db: &Db) -> Option<Timestamp> {
	RewardPoolRow::query()
		.one(db)
		.await
		.unwrap()
		.chain_looked_at
}

/// Moves the last funding request back by `seconds`, and makes it the pool's
/// turn again.
async fn asked_earlier(db: &Db, seconds: i64) {
	let mut row = RewardPoolRow::query().one(db).await.unwrap();
	row.updated_at = Utc::now() - Duration::seconds(seconds);
	row.chain_looked_at = None;
	row.save(db).await.unwrap();
}

/// The creator signs `EndEarly` without Verily. Nobody goes on working for the
/// reward, and whoever has earned one still gets it.
#[tokio::test]
async fn a_reward_its_creator_ended_on_chain_ends_here_too() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let before = pool.reserve(&db, &rewards).await;
	let ended = pool.ended_on_chain(Utc::now() - Duration::minutes(30));
	plant(&rewards, &ended, wallet);
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);

	let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
	assert_eq!(stored.status, RewardPoolStatus::Ended);
	assert_eq!(stored.payouts_reserved, 1);
	assert_eq!(
		(
			stored.expires_at.timestamp(),
			stored.refund_after.timestamp()
		),
		(ended.expires_at.timestamp(), ended.refund_after.timestamp()),
		"the chain's own dates"
	);
	let late = reserve_payout(
		&db,
		&rewards,
		pool.funded.pool_id,
		Uuid::new_v4(),
		pool.account,
		Utc::now(),
	);
	assert_eq!(refusal(late.await), RewardProblem::PoolEnded);
	assert_eq!(
		pool.escrow(&db, &rewards).await.stage,
		EscrowStage::Ended,
		"the creator did sign"
	);
	assert_eq!(
		refusal(end_early(&db, &rewards, pool.creator, pool.action).await),
		RewardProblem::PoolEnded
	);

	// Proof from before the end still earns one, and the program pays both.
	let after = pool.reserve(&db, &rewards).await;
	for payout in [before, after] {
		let report = release_payout(&db, &rewards, payout).await.unwrap();
		assert_eq!(report.payout.status, RewardPayoutStatus::Releasing);
	}
	plant_with_releases(&rewards, &ended, wallet, 0b11);
	for payout in [before, after] {
		let report = release_payout(&db, &rewards, payout).await.unwrap();
		assert_eq!(report.outcome, ReleaseOutcome::AlreadyReleased);
		assert_eq!(report.payout.status, RewardPayoutStatus::Released);
	}

	// There is nothing left to watch for.
	pool.change(&db, |row| row.chain_looked_at = None).await;
	chain(&rewards).answer_only(Some(0));
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 0);
}

/// The server gave the transaction for an escrow that didn't match, another
/// device then funded the reward with it, and only after that did the creator
/// sign. Nothing here refused the end, so the chain has to tell.
#[tokio::test]
async fn an_end_that_was_signed_for_a_mismatch_ends_the_reward_funded_meanwhile() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let db = leptoskit_db::testing::sqlite().await;
	let arbiter = rewards().arbiter_address().unwrap();
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	let waiting = asked.pool(&db).await;
	plant(&rewards, &waiting, wallet);
	let now = Utc::now();
	chain(&rewards).set_time(now.timestamp());

	let rewards = rewards.with_arbiter(Address::from_bytes([5; 32]));
	asked.end(&db, &rewards).await.unwrap();
	let rewards = rewards.with_arbiter(arbiter);
	let funded = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(funded.status, RewardPoolStatus::Funded);

	let mut ended = waiting.clone();
	ended.refund_after = now + (waiting.refund_after - waiting.expires_at);
	ended.expires_at = now;
	plant(&rewards, &ended, wallet);
	asked_earlier(&db, 0).await;
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	let stored = asked.pool(&db).await;
	assert_eq!(stored.status, RewardPoolStatus::Ended);
	assert_eq!(
		(
			stored.expires_at.timestamp(),
			stored.refund_after.timestamp()
		),
		(ended.expires_at.timestamp(), ended.refund_after.timestamp())
	);
}

/// Only what became of each payout is unknown once the escrow is gone, and that
/// isn't decided here.
#[tokio::test]
async fn a_reward_without_its_escrow_ends_and_settles_no_payout() {
	for status in [
		RewardPayoutStatus::Reserved,
		RewardPayoutStatus::AwaitingWallet,
		RewardPayoutStatus::HeldForReview,
		RewardPayoutStatus::Releasing,
		RewardPayoutStatus::Failed,
	] {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		let payout = pool.reserve(&db, &rewards).await;
		pool.set_payout(&db, payout, status).await;
		let payouts = async || format!("{:?}", RewardPayoutRow::query().all(&db).await.unwrap());
		let before = payouts().await;

		pool.close_on_chain(&rewards);
		chain(&rewards).set_time((Utc::now() + Duration::days(3)).timestamp());
		assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);

		let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
		assert_eq!(stored.status, RewardPoolStatus::Ended, "{status:?}");
		assert_eq!((stored.payouts_reserved, stored.payouts_released), (1, 0));
		assert_eq!(payouts().await, before);
		// There is no money, whenever the proof came.
		for received in [Utc::now(), Utc::now() - Duration::hours(1)] {
			let reserving = reserve_payout(
				&db,
				&rewards,
				pool.funded.pool_id,
				Uuid::new_v4(),
				pool.account,
				received,
			);
			assert_eq!(refusal(reserving.await), RewardProblem::PoolEnded);
		}
		assert_eq!(
			pool.escrow(&db, &rewards).await.stage,
			EscrowStage::ClosedOnChain
		);

		// The creator's own confirmation still settles them.
		let closed = confirm_close(&db, &rewards, pool.creator, pool.action)
			.await
			.unwrap();
		assert_eq!(closed.status, RewardPoolStatus::Closed);
		assert_eq!(pool.payout_status(&db, payout).await, "expired");
	}
}

/// What the chain has when the server looks, and how to get there.
type OnChain<'a, Pool> = (&'a str, &'a dyn Fn(&Rewards, &Pool));

#[tokio::test]
async fn a_look_that_is_not_certain_leaves_a_funded_reward_as_it_was() {
	let wallet = Address::from_bytes(CREATOR_WALLET);
	let days = |days| (Utc::now() + Duration::days(days)).timestamp();
	let half_an_hour_ago = || Utc::now() - Duration::minutes(30);
	let cases: [OnChain<Payable>; 10] = [
		("it still runs", &|_, _| {}),
		("other terms", &|rewards, pool| {
			let mut other = pool.ended_on_chain(half_an_hour_ago());
			other.amount_per_payout -= 1;
			plant(rewards, &other, wallet);
		}),
		("a later end", &|rewards, pool| {
			let later = pool.funded.expires_at + Duration::seconds(1);
			plant(rewards, &pool.ended_on_chain(later), wallet);
		}),
		("a vault that is not there", &|rewards, pool| {
			plant(rewards, &pool.ended_on_chain(half_an_hour_ago()), wallet);
			chain(rewards).remove(&accounts(rewards, &pool.funded).1);
		}),
		("an end that is not finalized", &|rewards, pool| {
			let ended = pool.ended_on_chain(half_an_hour_ago());
			for (address, account) in open_escrow(rewards, &ended, wallet, 0) {
				chain(rewards).insert_unfinalized(address, account);
			}
		}),
		("a close that is not finalized", &|rewards, pool| {
			chain(rewards).remove_unfinalized(accounts(rewards, &pool.funded).0);
			chain(rewards).set_time(days(4));
		}),
		("only one of two reads misses it", &|rewards, pool| {
			pool.missed_by_one_read(rewards);
			chain(rewards).set_time(days(4));
		}),
		("a node from before the funding", &|rewards, pool| {
			pool.close_on_chain(rewards);
			chain(rewards).set_time(days(-1));
		}),
		("a node that has not caught up", &|rewards, pool| {
			pool.close_on_chain(rewards);
			chain(rewards).set_time(days(0));
		}),
		("gone before a close was possible", &|rewards, pool| {
			pool.close_on_chain(rewards);
			chain(rewards).set_time(days(2));
		}),
	];
	for (what, on_chain) in cases {
		let db = leptoskit_db::testing::sqlite().await;
		let (rewards, pool) = payable(&db).await;
		pool.reserve(&db, &rewards).await;
		on_chain(&rewards, &pool);
		let before = stored_rows(&db).await;
		assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1, "{what}");
		assert_eq!(stored_rows(&db).await, before, "{what}");
		assert!(looked_at(&db).await.is_some(), "{what}: others are next");
	}
}

/// An escrow stores whole seconds, and the row can have a fraction of one.
#[tokio::test]
async fn a_fraction_of_a_second_is_not_an_earlier_end() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	let whole = pool.funded.expires_at.timestamp();
	pool.change(&db, |row| {
		row.expires_at = Timestamp::from_timestamp(whole, 999_000_000).unwrap();
		row.refund_after = row.expires_at + Duration::days(row.refund_delay_days);
	})
	.await;
	let before = stored_rows(&db).await;
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	assert_eq!(stored_rows(&db).await, before);

	let second = Timestamp::from_timestamp(whole - 1, 0).unwrap();
	plant(
		&rewards,
		&pool.ended_on_chain(second),
		Address::from_bytes(CREATOR_WALLET),
	);
	pool.change(&db, |row| row.chain_looked_at = None).await;
	watch_escrows(&db, &rewards).await.unwrap();
	let stored = reward_pool(&db, pool.creator, pool.action).await.unwrap();
	assert_eq!(
		(stored.status, stored.expires_at),
		(RewardPoolStatus::Ended, second)
	);
}

/// The creator signed and closed the app.
#[tokio::test]
async fn a_funding_is_found_without_its_creators_app() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	plant(
		&rewards,
		&asked.pool(&db).await,
		Address::from_bytes(CREATOR_WALLET),
	);
	asked_earlier(&db, 180).await;
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);

	let row = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!(row.status, "funded");
	assert!(row.funded_at.is_some());
	assert_eq!(row.funding_signature, None, "nobody named one");
	// The app hears of it when it comes back.
	let found = stored_rows(&db).await;
	let told = asked.confirm(&db, &rewards).await.unwrap();
	assert_eq!(told.status, RewardPoolStatus::Funded);
	assert_eq!(stored_rows(&db).await, found);
}

/// The creator declined and never came back.
#[tokio::test]
async fn a_funding_that_lapsed_gives_the_draft_back_without_its_creators_app() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	asked_earlier(&db, 360).await;
	let waiting = stored_rows(&db).await;
	chain(&rewards).set_time(LAPSED_AT - 1);
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	assert_eq!(stored_rows(&db).await, waiting);

	asked_earlier(&db, 360).await;
	chain(&rewards).set_time(LAPSED_AT);
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	let row = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!(row.status, "draft");
	assert_eq!((row.creator_wallet, row.escrow_address), (None, None));
	assert_eq!(row.funding_open_before, None);
	asked
		.save(&db, &rewards, request("asked").reward)
		.await
		.unwrap();
}

#[tokio::test]
async fn a_look_that_is_not_certain_leaves_a_draft_waiting() {
	let cases: [OnChain<verily_shared::RewardPoolView>; 3] = [
		("nothing there yet", &|rewards, _| {
			chain(rewards).set_time(LAPSED_AT - 1);
		}),
		("not finalized", &|rewards, pool| {
			plant_unfinalized(rewards, pool, CREATOR_WALLET);
		}),
		("other terms", &|rewards, pool| {
			plant_changed(rewards, pool, |escrow| escrow.max_payouts = 5);
		}),
	];
	for (what, on_chain) in cases {
		let db = leptoskit_db::testing::sqlite().await;
		let rewards = rewards();
		let asked = asked(&db, &rewards).await;
		asked_earlier(&db, 360).await;
		chain(&rewards).set_time(LAPSED_AT);
		on_chain(&rewards, &asked.pool(&db).await);
		let before = stored_rows(&db).await;
		assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1, "{what}");
		assert_eq!(stored_rows(&db).await, before, "{what}");
		assert!(looked_at(&db).await.is_some(), "{what}: others are next");
	}
}

/// The creator's app is asking itself.
#[tokio::test]
async fn a_funding_request_has_two_minutes_before_the_server_looks() {
	let db = leptoskit_db::testing::sqlite().await;
	let rewards = rewards();
	let asked = asked(&db, &rewards).await;
	plant(
		&rewards,
		&asked.pool(&db).await,
		Address::from_bytes(CREATOR_WALLET),
	);
	asked_earlier(&db, 110).await;
	let before = pool_row(&db).await;
	chain(&rewards).answer_only(Some(0));
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 0);
	assert_eq!(pool_row(&db).await, before);

	asked_earlier(&db, 121).await;
	chain(&rewards).answer_only(Some(1));
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	assert_eq!(
		asked.pool(&db).await.status,
		RewardPoolStatus::Funded,
		"one read is enough"
	);
}

/// An endpoint that is down says nothing about anybody's escrow.
#[tokio::test]
async fn a_look_that_fails_only_uses_up_a_turn() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, pool) = payable(&db).await;
	plant(
		&rewards,
		&pool.ended_on_chain(Utc::now() - Duration::minutes(30)),
		Address::from_bytes(CREATOR_WALLET),
	);
	let before = stored_rows(&db).await;
	chain(&rewards).answer_only(Some(0));
	assert!(is_unavailable(&watch_escrows(&db, &rewards).await));
	assert_eq!(stored_rows(&db).await, before);
	assert!(looked_at(&db).await.is_some(), "others are next");

	let db = leptoskit_db::testing::sqlite().await;
	let rewards = self::rewards();
	let asked = asked(&db, &rewards).await;
	asked_earlier(&db, 360).await;
	chain(&rewards).set_time(LAPSED_AT);
	for reads in [0, 1] {
		let before = stored_rows(&db).await;
		chain(&rewards).answer_only(Some(reads));
		assert!(is_unavailable(&watch_escrows(&db, &rewards).await));
		assert_eq!(stored_rows(&db).await, before, "after {reads}");
		assert!(looked_at(&db).await.is_some(), "others are next");
		asked_earlier(&db, 360).await;
	}
	chain(&rewards).answer_only(None);
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	assert_eq!(asked.pool(&db).await.status, RewardPoolStatus::Draft);
}

/// The escrow is missing on every other network, and that means nothing.
#[tokio::test]
async fn only_a_server_on_the_pools_own_network_looks_at_all() {
	// Past every deadline and refund date.
	let late = 4_000_000_000;
	for waiting in [false, true] {
		let db = leptoskit_db::testing::sqlite().await;
		let home = if waiting {
			let rewards = rewards();
			asked(&db, &rewards).await;
			asked_earlier(&db, 360).await;
			rewards
		} else {
			let (rewards, pool) = payable(&db).await;
			pool.close_on_chain(&rewards);
			rewards
		};
		let mut other_cluster = rewards();
		other_cluster.cluster = verily_shared::RewardCluster::Mainnet;
		let mut other_mint = rewards();
		other_mint.mint = MAINNET_USDC_MINT.to_owned();
		let before = pool_row(&db).await;
		for elsewhere in [&other_cluster, &other_mint] {
			chain(elsewhere).set_time(late);
			chain(elsewhere).answer_only(Some(0));
			assert_eq!(watch_escrows(&db, elsewhere).await.unwrap(), 0);
		}
		// Rewards are off, or the server hasn't checked its network yet.
		let closed = Rewards::closed().unwrap();
		assert_eq!(watch_escrows(&db, &closed).await.unwrap(), 0);
		assert_eq!(pool_row(&db).await, before);

		chain(&home).set_time(late);
		assert_eq!(watch_escrows(&db, &home).await.unwrap(), 1);
		let row = RewardPoolRow::query().one(&db).await.unwrap();
		assert_eq!(row.status, if waiting { "draft" } else { "ended" });
	}
}
