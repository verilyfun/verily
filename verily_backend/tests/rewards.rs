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
use verily_api::DraftFunding;
use verily_api::DraftInput;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_api::DraftStatus;
use verily_api::ProofKind;
use verily_app::ops::CloseAccount;
use verily_app::ops::ConfirmRewardFunding;
use verily_app::ops::EndRewardEarly;
use verily_app::ops::GetDraft;
use verily_app::ops::GetRewardPool;
use verily_app::ops::PauseAction;
use verily_app::ops::PrepareRewardFunding;
use verily_app::ops::PublishAction;
use verily_app::ops::SaveAction;
use verily_backend::schema::ActionRow;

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
	let saved = world
		.call(&ada.identity, SaveAction { draft })
		.await
		.unwrap();
	let mut older = reload(&world, &ada, &saved.id).await;
	assert_eq!(older.schedule.as_ref(), Some(&initial));
	older.title = "A shorter walk".to_owned();
	older.schedule = None;
	world
		.call(&ada.identity, SaveAction { draft: older })
		.await
		.unwrap();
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
	world
		.call(&ada.identity, SaveAction { draft: edited })
		.await
		.unwrap();
	let mut draft = reload(&world, &ada, &saved.id).await;
	assert_eq!(draft.schedule.as_ref(), Some(&terms));
	let plan = world
		.call(
			&ada.identity,
			PrepareRewardFunding {
				action_id: draft.id.clone().unwrap(),
				creator_wallet: Address::from_bytes(WALLET).to_string(),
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
		world.call(&ada.identity, SaveAction { draft }).await,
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
	let saved = world
		.call(&ada.identity, SaveAction { draft })
		.await
		.unwrap();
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
		assert_invalid(world.call(&ada.identity, SaveAction { draft }).await, code);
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
		world.call(&ada.identity, SaveAction { draft }).await,
		"rewardTermsLocked",
	);
	assert_eq!(reload(&world, &ada, &id).await, original);
}

#[tokio::test]
async fn a_draft_reports_where_the_action_stands_at_every_step() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let mut draft = rewarded_draft("Find the oak");
	draft.reward_amount.clear();
	let id = world
		.call(&ada.identity, SaveAction { draft })
		.await
		.unwrap()
		.id;
	assert_eq!(reload(&world, &ada, &id).await.status, DraftStatus::Draft);
	world
		.call(
			&ada.identity,
			PublishAction {
				action_id: id.clone(),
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
		.call(&ada.identity, SaveAction { draft })
		.await
		.unwrap()
		.id;
	let mut saved = reload(&world, &ada, &id).await;
	assert_eq!(saved.status, DraftStatus::Draft);

	saved.status = DraftStatus::Completed;
	world
		.call(&ada.identity, SaveAction { draft: saved })
		.await
		.unwrap();
	assert_eq!(reload(&world, &ada, &id).await.status, DraftStatus::Draft);

	world
		.call(
			&ada.identity,
			PublishAction {
				action_id: id.clone(),
			},
		)
		.await
		.unwrap();
	let live = reload(&world, &ada, &id).await;
	let mut forged = live.clone();
	forged.status = DraftStatus::Draft;
	"Changed after publishing".clone_into(&mut forged.title);
	assert_invalid(
		world
			.call(&ada.identity, SaveAction { draft: forged })
			.await,
		"rewardTermsLocked",
	);
	assert_eq!(reload(&world, &ada, &id).await, live);
}
