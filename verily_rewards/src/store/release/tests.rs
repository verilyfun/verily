//! A try's claim, what it may store, and when the next one is due.

use chrono::SubsecRound;
use verily_shared::{
	ActionRecurrence, ActionRequirementDraft, ActionRequirementKind, CreateActionDefinitionRequest,
	RewardTermsDraft,
};

use super::*;
use crate::config::{RunMode, secrets_from_pairs};
use crate::gateway::PlantedGateway;
use crate::schema::NewPayoutWalletRow;
use crate::store::{create_action, reserve_payout};

fn address(byte: u8) -> String {
	Address::from_bytes([byte; 32]).to_string()
}

/// A funded pool of two payouts, and one it owes to an account with a wallet.
async fn owed(db: &Db) -> (Rewards, RewardPayoutRow) {
	let secrets = secrets_from_pairs([("VERILY_REWARD_REVIEW_THRESHOLD_ATOMS", "1000")]);
	let rewards = Rewards::from_secrets(&secrets, RunMode::Test)
		.unwrap()
		.with_planted(PlantedGateway::new())
		.unwrap();
	let creator = Uuid::new_v4();
	let request = CreateActionDefinitionRequest {
		action_key: "release".to_owned(),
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
	};
	create_action(db, &rewards, creator, "Ada", &request)
		.await
		.unwrap();
	let mut pool = RewardPoolRow::query().one(db).await.unwrap();
	pool.status = name(&RewardPoolStatus::Funded);
	pool.save(db).await.unwrap();
	let account = Uuid::new_v4();
	NewPayoutWalletRow {
		account_id: account,
		wallet_address: address(7),
		label: "Payout wallet".to_owned(),
		linked_at: Utc::now(),
	}
	.insert(db)
	.await
	.unwrap();
	reserve_payout(
		db,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		account,
		Utc::now(),
	)
	.await
	.unwrap();
	let payout = RewardPayoutRow::query().one(db).await.unwrap();
	(rewards, payout)
}

async fn stored(db: &Db, payout: &RewardPayoutRow) -> RewardPayoutRow {
	RewardPayoutRow::get(db, payout.id).await.unwrap()
}

async fn claimed(db: &Db, rewards: &Rewards, payout: &RewardPayoutRow) -> Claim {
	let claimed = db
		.transaction(async |tx| claim(tx, rewards, payout.id.uuid(), Timing::Now).await)
		.await
		.unwrap();
	match claimed {
		Claimed::Send(claim) => *claim,
		Claimed::Answered(report) => panic!("nothing to send: {report:?}"),
	}
}

async fn settled(db: &Db, claim: &Claim, outcome: &ReleaseOutcome) -> ReleaseReport {
	db.transaction(async |tx| settle(tx, claim, outcome).await)
		.await
		.unwrap()
}

fn paid() -> ReleaseOutcome {
	ReleaseOutcome::Released {
		signature: "paid".to_owned(),
	}
}

#[tokio::test]
async fn only_one_try_at_a_time_and_always_with_the_same_index() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, payout) = owed(&db).await;
	let first = claimed(&db, &rewards, &payout).await;
	assert_eq!(first.payout.release_tries, 1);
	assert_eq!(first.payout.status, "releasing");

	let second = release_payout(&db, &rewards, payout.id.uuid()).await;
	assert!(matches!(
		second,
		Err(RewardsError::Conflict("payoutInFlight"))
	));
	assert_eq!(stored(&db, &payout).await.release_tries, 1);

	// Its server stopped, so it never stored an answer.
	let mut lost = stored(&db, &payout).await;
	lost.release_due_at = Some(Utc::now() - Duration::seconds(1));
	lost.save(&db).await.unwrap();
	let next = claimed(&db, &rewards, &payout).await;
	assert_eq!(next.payout.release_tries, 2);
	assert_eq!(next.payout.payout_index, payout.payout_index);
	assert_eq!(next.payout.recipient_wallet, Some(address(7)));
}

#[tokio::test]
async fn a_failure_says_why_and_when_and_a_payment_clears_both() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, payout) = owed(&db).await;
	for (code, retryable, status, wait) in [
		(
			ReleaseCode::FeePayerUnderfunded,
			true,
			"releasing",
			Duration::minutes(1),
		),
		(
			ReleaseCode::RpcUnavailable,
			true,
			"releasing",
			Duration::minutes(2),
		),
		(
			ReleaseCode::TokenAccountFrozen,
			false,
			"failed",
			Duration::days(1),
		),
	] {
		// A person may ask for a try before the next one is due.
		let claim = claimed(&db, &rewards, &payout).await;
		assert_eq!(claim.payout.last_error_code, None);
		let before = Utc::now().trunc_subsecs(3);
		let report = settled(&db, &claim, &failed(code, retryable)).await;
		assert_eq!(report.tries, claim.payout.release_tries);
		let row = stored(&db, &payout).await;
		assert_eq!(row.status, status);
		assert_eq!(row.last_error_code, Some(name(&code)));
		let due = row.release_due_at.unwrap();
		assert!(due >= before + wait && due <= Utc::now() + wait, "{code:?}");
	}

	let early = release_due_payout(&db, &rewards, payout.id.uuid()).await;
	assert!(matches!(early, Err(RewardsError::Conflict("payoutNotDue"))));
	let claim = claimed(&db, &rewards, &payout).await;
	settled(&db, &claim, &paid()).await;
	let row = stored(&db, &payout).await;
	assert_eq!(row.status, "released");
	assert_eq!(row.release_signature.as_deref(), Some("paid"));
	assert_eq!((row.last_error_code, row.release_due_at), (None, None));
	assert_eq!(row.release_tries, 4);
	let pool = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!(pool.payouts_released, 1);
}

#[tokio::test]
async fn a_late_answer_never_changes_what_settled_the_payout_meanwhile() {
	for (status, signature) in [("expired", None), ("released", Some("earlier"))] {
		for outcome in [
			paid(),
			ReleaseOutcome::AlreadyReleased,
			failed(ReleaseCode::ReleaseRejected, true),
			failed(ReleaseCode::EscrowClosed, false),
		] {
			let db = leptoskit_db::testing::sqlite().await;
			let (rewards, payout) = owed(&db).await;
			let claim = claimed(&db, &rewards, &payout).await;
			let mut row = stored(&db, &payout).await;
			row.status = status.to_owned();
			row.release_signature = signature.map(str::to_owned);
			row.save(&db).await.unwrap();

			let report = settled(&db, &claim, &outcome).await;
			assert_eq!(name(&report.payout.status), status);
			let after = stored(&db, &payout).await;
			assert_eq!(after.status, status, "{outcome:?}");
			assert_eq!(after.release_signature.as_deref(), signature);
			assert_eq!(after.updated_at, row.updated_at);
			let pool = RewardPoolRow::query().one(&db).await.unwrap();
			assert_eq!(pool.payouts_released, 0);
		}
	}
}

#[tokio::test]
async fn a_try_that_outlived_its_lease_leaves_the_payout_to_the_next_one() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, payout) = owed(&db).await;
	let slow = claimed(&db, &rewards, &payout).await;
	let mut row = stored(&db, &payout).await;
	row.release_due_at = Some(Utc::now() - Duration::seconds(1));
	row.save(&db).await.unwrap();
	let next = claimed(&db, &rewards, &payout).await;

	settled(&db, &slow, &failed(ReleaseCode::VaultUnderfunded, false)).await;
	assert_eq!(stored(&db, &payout).await.status, "releasing");
	settled(&db, &next, &paid()).await;
	settled(&db, &slow, &paid()).await;
	assert_eq!(stored(&db, &payout).await.status, "released");
	let pool = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!(pool.payouts_released, 1, "one payout counts once");
}

#[tokio::test]
async fn a_try_that_broke_off_waits_behind_the_others() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, payout) = owed(&db).await;
	postpone_payout(&db, payout.id.uuid()).await.unwrap();
	let row = stored(&db, &payout).await;
	assert!(row.release_due_at.unwrap() > Utc::now() + Duration::minutes(9));
	assert_eq!((row.status.as_str(), row.release_tries), ("reserved", 0));
	assert_eq!(row.updated_at, payout.updated_at);

	// It doesn't move a try that is under way, nor touch a paid payout.
	let claim = claimed(&db, &rewards, &payout).await;
	let due = stored(&db, &payout).await.release_due_at;
	postpone_payout(&db, payout.id.uuid()).await.unwrap();
	assert_eq!(stored(&db, &payout).await.release_due_at, due);
	settled(&db, &claim, &paid()).await;
	postpone_payout(&db, payout.id.uuid()).await.unwrap();
	assert_eq!(stored(&db, &payout).await.release_due_at, None);
}

#[test]
fn the_waits_double_up_to_an_hour() {
	let minutes: Vec<i64> = (1..=9)
		.map(|tries| wait_after(tries).num_minutes())
		.collect();
	assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
	assert_eq!(wait_after(i64::MAX), LONGEST_WAIT);
	assert_eq!(wait_after(0), FIRST_WAIT);
}
