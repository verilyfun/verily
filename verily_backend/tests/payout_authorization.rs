//! Call the standalone rewards mutations directly, without the app's guards.

mod support;

use solana_kit_core::crypto::Keypair;
use support::*;
use uuid::Uuid;
use verily_backend::jobs::run_payout_recovery_sweep;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::Reviewer;
use verily_rewards::ops::{
	AcceptPayoutReview, CreateWalletLinkChallenge, LinkPayoutWallet, ReleasePayout,
};
use verily_rewards::schema::{
	PayoutWalletRow, RewardPayoutRow, RewardPoolRow, WalletLinkChallengeRow,
};
use verily_rewards::store::reserve_payout;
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
async fn only_the_active_owner_can_retry_a_payout() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let other = world.person("other@example.com").await;
	world.grant_reviewer(&other).await;
	let link = signed_link(&world, &owner).await;
	let wallet = world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	let retry = || ReleasePayout {
		payout_id: payout.id.uuid().to_string(),
	};

	assert_unauthorized(world.call(&world.anonymous(), retry()).await);
	assert_not_found(world.call(&other.identity, retry()).await);
	assert_not_found(
		world
			.call(
				&other.identity,
				ReleasePayout {
					payout_id: Uuid::new_v4().to_string(),
				},
			)
			.await,
	);
	let untouched = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(untouched.status, "reserved");
	assert_eq!(untouched.updated_at, payout.updated_at);

	let report = world.call(&owner.identity, retry()).await.unwrap();
	assert_eq!(report.payout.id, payout.id.uuid());
	assert_eq!(report.payout.recipient_wallet, Some(wallet.wallet_address));
	assert_eq!(report.payout.status, RewardPayoutStatus::Releasing);
	assert_eq!(report.code, "signer_unavailable");
	assert!(report.retryable);
	assert!(report.payout.release_signature.is_none());

	close(&world, &owner).await;
	assert_forbidden(world.call(&owner.identity, retry()).await, "accountClosed");
}

#[tokio::test]
async fn disabling_sign_in_stops_a_stale_session_but_preserves_system_recovery() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let link = signed_link(&world, &owner).await;
	world.call(&owner.identity, link).await.unwrap();
	let payout = reserve(&world, &owner).await;
	world
		.auth
		.disable(owner.account(), &leptoskit_auth::RequestInfo::default())
		.await
		.unwrap();
	assert_forbidden(
		world
			.call(
				&owner.identity,
				ReleasePayout {
					payout_id: payout.id.uuid().to_string(),
				},
			)
			.await,
		"accountClosed",
	);
	let untouched = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(untouched.status, "reserved");
	assert_eq!(
		run_payout_recovery_sweep(&world.db, &world.backend)
			.await
			.unwrap(),
		1
	);
	let recovered = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(recovered.payout_index, payout.payout_index);
	assert_eq!(recovered.status, "releasing");
	assert!(recovered.release_signature.is_none());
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
	let accept = || AcceptPayoutReview {
		payout_id: payout.id.uuid().to_string(),
	};
	world.grant_reviewer(&owner).await;
	world.grant_reviewer(&former).await;
	close(&world, &former).await;

	assert_unauthorized(world.call(&world.anonymous(), accept()).await);
	assert_unauthorized(world.call(&owner.identity, accept()).await);
	assert_unauthorized(world.call(&reviewer.identity, accept()).await);
	assert_forbidden(
		world.call(&former.identity, accept()).await,
		"accountClosed",
	);
	let held = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
	assert_eq!(held.status, "heldForReview");
	assert!(held.person_accepted_at.is_none());
	assert!(held.person_accepted_by.is_none());

	world.grant_reviewer(&reviewer).await;
	let accepted = world.call(&reviewer.identity, accept()).await.unwrap();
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
	let accept = || AcceptPayoutReview {
		payout_id: payout.id.uuid().to_string(),
	};
	for reason in ["revoked", "closed", "disabled"] {
		let reviewer = world.person(&format!("{reason}@example.com")).await;
		world.grant_reviewer(&reviewer).await;
		let accepted = world.call(&reviewer.identity, accept()).await.unwrap();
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
		assert_eq!(
			run_payout_recovery_sweep(&world.db, &world.backend)
				.await
				.unwrap(),
			0
		);
		let report = world
			.call(
				&owner.identity,
				ReleasePayout {
					payout_id: payout.id.uuid().to_string(),
				},
			)
			.await
			.unwrap();
		assert_eq!(report.payout.status, RewardPayoutStatus::HeldForReview);
		let held = RewardPayoutRow::get(&world.db, payout.id).await.unwrap();
		assert_eq!(held.payout_index, payout.payout_index);
		assert_eq!(held.recipient_wallet, payout.recipient_wallet);
		assert!(held.release_signature.is_none());
	}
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
