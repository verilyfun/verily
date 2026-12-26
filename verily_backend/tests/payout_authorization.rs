//! Who may act on a payout, and who still gets paid.

mod support;

use leptoskit_db::Db;
use solana_kit_core::crypto::Keypair;
use support::*;
use uuid::Uuid;
use verily_backend::jobs::run_payout_recovery_sweep;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::NewModerationCaseRow;
use verily_backend::schema::Reviewer;
use verily_rewards::RewardsError;
use verily_rewards::ops::{CreateWalletLinkChallenge, LinkPayoutWallet};
use verily_rewards::schema::{
	PayoutWalletRow, RewardPayoutRow, RewardPoolRow, WalletLinkChallengeRow,
};
use verily_rewards::store::{accept_review, release_payout, reserve_payout};
use verily_shared::RewardPayoutStatus;

async fn reserve(world: &World, owner: &Person) -> RewardPayoutRow {
	world.seed().await;
	let pool = RewardPoolRow::query()
		.first(&world.db)
		.await
		.unwrap()
		.unwrap();
	reserve_payout(
		&world.db,
		&world.rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		owner.account().uuid(),
		chrono::Utc::now(),
	)
	.await
	.unwrap();
	RewardPayoutRow::query().one(&world.db).await.unwrap()
}

async fn close(world: &World, person: &Person) {
	NewAccountClosureRow {
		account_id: person.account(),
	}
	.insert(
		&world
			.db
			.system("simulate closure before sign-in is disabled"),
	)
	.await
	.unwrap();
}

async fn signed_link(world: &World, owner: &Person) -> LinkPayoutWallet {
	let key = Keypair::from_seed(&[7; 32]);
	let wallet_address = key.address().to_string();
	let challenge = world
		.call(
			&owner.identity,
			CreateWalletLinkChallenge {
				wallet_address: wallet_address.clone(),
			},
		)
		.await
		.unwrap();
	LinkPayoutWallet {
		wallet_address,
		signature: key.sign(challenge.message.as_bytes()).to_string(),
	}
}

#[tokio::test]
async fn an_account_that_can_no_longer_sign_in_is_still_paid_what_it_won() {
	for closed in [false, true] {
		let world = world().await;
		let owner = world.person("owner@example.com").await;
		let link = signed_link(&world, &owner).await;
		world.call(&owner.identity, link).await.unwrap();
		let payout = reserve(&world, &owner).await;
		if closed {
			close(&world, &owner).await;
		}
		world
			.auth
			.disable(owner.account(), &leptoskit_auth::RequestInfo::default())
			.await
			.unwrap();
		assert_eq!(
			run_payout_recovery_sweep(&world.db, &world.backend)
				.await
				.unwrap(),
			1
		);
		let tried = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
		assert_eq!(tried.payout_index, payout.payout_index);
		assert_eq!(tried.status, "releasing");
		assert_eq!(tried.release_tries, 1);
		assert_eq!(tried.last_error_code.as_deref(), Some("signer_unavailable"));
		assert!(tried.release_signature.is_none());
	}
}

#[tokio::test]
async fn a_payout_waits_while_staff_hold_its_winner_or_their_attempt() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let creator = world.person("creator@example.com").await;
	let link = signed_link(&world, &owner).await;
	world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	let db = world.db.system("hold a payout in a test");
	let sweep = async || {
		// As if ten minutes had passed.
		RewardPayoutRow::update()
			.set(|row| row.release_due_at, None)
			.run(&db)
			.await
			.unwrap();
		run_payout_recovery_sweep(&world.db, &world.backend)
			.await
			.unwrap();
		RewardPayoutRow::get(&db, payout.id).await.unwrap()
	};
	let account = owner.account().to_string();
	let attempt = payout.attempt_id.to_string();
	for (kind, target) in [("account", &account), ("attempt", &attempt)] {
		let mut case = NewModerationCaseRow {
			reporter_id: creator.account(),
			owner_id: Some(owner.account()),
			target_kind: kind.to_owned(),
			target_id: target.clone(),
			reason: "fraud".to_owned(),
			holds_on_report: true,
			status: "open".to_owned(),
			notes: None,
			assigned_moderator_id: None,
		}
		.insert(&db)
		.await
		.unwrap();
		for status in ["held", "appealed", "removed"] {
			case.status = status.to_owned();
			case.save(&db).await.unwrap();
			let before = RewardPayoutRow::get(&db, payout.id).await.unwrap();
			let waiting = sweep().await;
			assert_eq!(waiting.status, before.status, "{kind} {status}");
			assert_eq!(waiting.release_tries, before.release_tries);
			assert!(waiting.release_due_at.unwrap() > chrono::Utc::now());
		}
		// The creator gets back what isn't paid in time, so their report alone
		// must not stop a payout.
		for status in ["open", "under_review", "cleared"] {
			case.status = status.to_owned();
			case.save(&db).await.unwrap();
			let before = RewardPayoutRow::get(&db, payout.id).await.unwrap();
			let tried = sweep().await;
			assert_eq!(tried.release_tries, before.release_tries + 1, "{status}");
		}
	}
}

#[tokio::test]
async fn a_payout_for_review_is_picked_up_while_an_earlier_release_may_have_paid_it() {
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	let world = world_with(rewards).await;
	let owner = world.person("owner@example.com").await;
	let link = signed_link(&world, &owner).await;
	world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	assert_eq!(payout.status, "heldForReview");
	let db = world.db.system("lose an answer in a test");
	for (signature, picked_up) in [(None, 0), (Some("lost".to_owned()), 1)] {
		RewardPayoutRow::update()
			.set(|row| row.sent_signature, signature)
			.run(&db)
			.await
			.unwrap();
		assert_eq!(
			run_payout_recovery_sweep(&world.db, &world.backend)
				.await
				.unwrap(),
			picked_up
		);
	}
	let row = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(row.status, "heldForReview");
	assert_eq!(row.sent_signature.as_deref(), Some("lost"));

	// The refund date doesn't end the search either.
	RewardPoolRow::update()
		.set(|row| row.refund_after, chrono::Utc::now())
		.set(|row| row.status, "closed")
		.run(&db)
		.await
		.unwrap();
	for (signature, picked_up) in [(None, 0), (Some("lost".to_owned()), 1)] {
		RewardPayoutRow::update()
			.set(|row| row.sent_signature, signature)
			.set(|row| row.release_due_at, None)
			.run(&db)
			.await
			.unwrap();
		assert_eq!(
			run_payout_recovery_sweep(&world.db, &world.backend)
				.await
				.unwrap(),
			picked_up
		);
	}
}

#[tokio::test]
async fn a_payout_is_no_longer_tried_once_its_escrow_is_closed_for_good() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let link = signed_link(&world, &owner).await;
	world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	let db = world.db.system("fail a payout in a test");
	for (code, picked_up) in [("escrow_mismatch", 1), ("escrow_closed", 0)] {
		RewardPayoutRow::update()
			.set(|row| row.status, "failed")
			.set(|row| row.last_error_code, Some(code.to_owned()))
			.set(|row| row.release_due_at, None)
			.run(&db)
			.await
			.unwrap();
		assert_eq!(
			run_payout_recovery_sweep(&world.db, &world.backend)
				.await
				.unwrap(),
			picked_up,
			"{code}"
		);
	}
	let row = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(row.release_tries, 1);
}

#[tokio::test]
async fn acceptance_requires_an_active_granted_reviewer_other_than_the_owner() {
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	let world = world_with(rewards).await;
	let owner = world.person("owner@example.com").await;
	let reviewer = world.person("reviewer@example.com").await;
	let former = world.person("former@example.com").await;
	let payout = reserve(&world, &owner).await;
	let accept = async |person: &Person| {
		accept_review(&world.db, person.account().uuid(), payout.id.uuid()).await
	};
	world.grant_reviewer(&owner).await;
	world.grant_reviewer(&former).await;
	close(&world, &former).await;

	for person in [&owner, &reviewer, &former] {
		assert!(matches!(
			accept(person).await,
			Err(RewardsError::Unauthorized)
		));
	}
	let held = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(held.status, "heldForReview");
	assert!(held.person_accepted_at.is_none());
	assert!(held.person_accepted_by.is_none());

	world.grant_reviewer(&reviewer).await;
	let accepted = accept(&reviewer).await.unwrap();
	assert_eq!(accepted.status, RewardPayoutStatus::AwaitingWallet);
	let stored = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(stored.person_accepted_by, Some(reviewer.account().uuid()));
	assert!(stored.person_accepted_at.is_some());
}

#[tokio::test]
async fn release_rechecks_the_grant_and_reviewer_account_after_acceptance() {
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	let world = world_with(rewards).await;
	let owner = world.person("owner@example.com").await;
	let link = signed_link(&world, &owner).await;
	world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	let accept = async |person: &Person| {
		accept_review(&world.db, person.account().uuid(), payout.id.uuid()).await
	};
	for reason in ["revoked", "closed", "disabled"] {
		let reviewer = world.person(&format!("{reason}@example.com")).await;
		world.grant_reviewer(&reviewer).await;
		let accepted = accept(&reviewer).await.unwrap();
		assert_eq!(accepted.status, RewardPayoutStatus::Reserved);
		match reason {
			"revoked" => {
				let removed = Reviewer::query()
					.filter(|row| row.account_id.eq(reviewer.account()))
					.delete(&world.db.system("revoke review in a test"))
					.await
					.unwrap();
				assert_eq!(removed, 1);
			}
			"closed" => close(&world, &reviewer).await,
			"disabled" => world
				.auth
				.disable(reviewer.account(), &leptoskit_auth::RequestInfo::default())
				.await
				.unwrap(),
			_ => unreachable!(),
		}
		// The job puts it back in front of the reviewers, so another one can
		// accept it.
		for picked_up in [1, 0] {
			assert_eq!(
				run_payout_recovery_sweep(&world.db, &world.backend)
					.await
					.unwrap(),
				picked_up,
				"{reason}"
			);
		}
		let report = release_payout(&world.db, &world.rewards, payout.id.uuid())
			.await
			.unwrap();
		assert_eq!(report.payout.status, RewardPayoutStatus::HeldForReview);
		assert_eq!(report.tries, 0);
		let held = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
		assert_eq!(held.payout_index, payout.payout_index);
		assert_eq!(held.recipient_wallet, payout.recipient_wallet);
		assert!(held.release_signature.is_none());
	}
}

#[tokio::test]
async fn a_broken_threshold_holds_even_a_payout_that_a_reviewer_accepted() {
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	let world = world_with(rewards).await;
	let owner = world.person("owner@example.com").await;
	let link = signed_link(&world, &owner).await;
	world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	let reviewer = world.person("reviewer@example.com").await;
	world.grant_reviewer(&reviewer).await;
	let accepted = accept_review(&world.db, reviewer.account().uuid(), payout.id.uuid())
		.await
		.unwrap();
	assert_eq!(accepted.status, RewardPayoutStatus::Reserved);

	// The settings refuse this value, and the last check doesn't rely on that.
	let mut broken = planted_rewards();
	broken.review_threshold_atoms = -1;
	let report = release_payout(&world.db, &broken, payout.id.uuid())
		.await
		.unwrap();
	assert_eq!(report.payout.status, RewardPayoutStatus::HeldForReview);
	assert_eq!(report.tries, 0);
}

#[tokio::test]
async fn closure_blocks_both_a_new_challenge_and_a_valid_outstanding_signature() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let payout = reserve(&world, &owner).await;
	let link = signed_link(&world, &owner).await;
	close(&world, &owner).await;

	assert_forbidden(
		world
			.call(
				&owner.identity,
				CreateWalletLinkChallenge {
					wallet_address: link.wallet_address.clone(),
				},
			)
			.await,
		"accountClosed",
	);
	assert_forbidden(world.call(&owner.identity, link).await, "accountClosed");
	assert_eq!(
		WalletLinkChallengeRow::query()
			.count(&world.db)
			.await
			.unwrap(),
		1
	);
	assert!(!PayoutWalletRow::query().exists(&world.db).await.unwrap());
	let pending = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(pending.status, "awaitingWallet");
	assert!(pending.recipient_wallet.is_none());
}

/// Every pass reads the due payouts before it claims one, so all of them see
/// the same list. The claim decides who sends, and whoever comes later has to
/// leave a payout alone that was just tried.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_payout_passes_test with PostGIS"]
async fn postgres_passes_on_several_servers_try_each_due_payout_once() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), "/verily_payout_passes_test");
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
	let world = world_on(db);
	world.seed().await;
	let mut pool = RewardPoolRow::query()
		.first(&world.db)
		.await
		.unwrap()
		.unwrap();
	pool.max_payouts = 60;
	pool.save(&world.db).await.unwrap();
	for _ in 0..60 {
		reserve_payout(
			&world.db,
			&world.rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			Uuid::new_v4(),
			chrono::Utc::now(),
		)
		.await
		.unwrap();
	}
	let wallet = Keypair::from_seed(&[7; 32]).address().to_string();
	RewardPayoutRow::update()
		.set(|row| row.recipient_wallet, Some(wallet))
		.set(|row| row.status, "reserved".to_owned())
		.run(&world.db)
		.await
		.unwrap();

	// A pass gives up a claim that another one made at the same moment, and
	// the next minute's pass takes it.
	for _ in 0..3 {
		let pass = || run_payout_recovery_sweep(&world.db, &world.backend);
		let (a, b, c) = tokio::join!(pass(), pass(), pass());
		a.unwrap();
		b.unwrap();
		c.unwrap();
	}

	let mut rows = RewardPayoutRow::query().all(&world.db).await.unwrap();
	rows.sort_by_key(|row| row.payout_index);
	assert_eq!(rows.len(), 60);
	for (index, row) in rows.iter().enumerate() {
		assert_eq!(usize::try_from(row.payout_index).unwrap(), index);
		assert_eq!(row.release_tries, 1, "payout {index}");
		assert!(row.last_error_code.is_some(), "payout {index}");
	}
}
