//! A try's claim, what it may store, and when the next one is due.

use chrono::SubsecRound;
use verily_shared::{
	ActionRecurrence, ActionRequirementDraft, ActionRequirementKind, CreateActionDefinitionRequest,
	RewardTermsDraft,
};

use super::*;
use crate::config::{RunMode, secrets_from_pairs};
use crate::gateway::{PlantedGateway, RawAccount};
use crate::schema::NewPayoutWalletRow;
use crate::store::{create_action, list_payouts, reserve_payout};

fn address(byte: u8) -> String {
	Address::from_bytes([byte; 32]).to_string()
}

/// A payout owed on a chain without any accounts.
async fn owed(db: &Db) -> (Rewards, RewardPayoutRow) {
	let secrets = secrets_from_pairs([("VERILY_REWARD_REVIEW_THRESHOLD_ATOMS", "1000")]);
	let rewards = Rewards::from_secrets(&secrets, RunMode::Test)
		.unwrap()
		.with_planted(PlantedGateway::new())
		.unwrap();
	let payout = owed_by(db, &rewards).await;
	(rewards, payout)
}

/// A funded pool of two payouts, and one it owes to an account with a wallet.
pub(super) async fn owed_by(db: &Db, rewards: &Rewards) -> RewardPayoutRow {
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
	create_action(db, rewards, creator, "Ada", &request)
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
		rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		account,
		Utc::now(),
	)
	.await
	.unwrap();
	RewardPayoutRow::query().one(db).await.unwrap()
}

pub(super) async fn stored(db: &Db, payout: &RewardPayoutRow) -> RewardPayoutRow {
	RewardPayoutRow::get(db, payout.id).await.unwrap()
}

pub(super) async fn claimed(db: &Db, rewards: &Rewards, payout: &RewardPayoutRow) -> Claim {
	let claimed = db
		.transaction(async |tx| claim(tx, rewards, &OpenGate, payout.id.uuid(), Timing::Now).await)
		.await
		.unwrap();
	match claimed {
		Claimed::Send(claim) => *claim,
		Claimed::Answered(report) => panic!("nothing to send: {report:?}"),
		Claimed::Kept => panic!("an open gate keeps nothing back"),
		Claimed::Look(_) => panic!("nothing was sent before"),
	}
}

/// What its winner sees.
async fn shown(db: &Db, payout: &RewardPayoutRow) -> RewardPayoutStatus {
	let payouts = list_payouts(db, payout.account_id).await.unwrap();
	assert_eq!(payouts.len(), 1);
	payouts[0].status
}

async fn settled(db: &Db, claim: &Claim, outcome: &ReleaseOutcome) -> ReleaseReport {
	db.transaction(async |tx| settle(tx, &claim.owed, outcome).await)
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
	assert_eq!(first.owed.payout.release_tries, 1);
	assert_eq!(first.owed.payout.status, "releasing");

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
	assert_eq!(next.owed.payout.release_tries, 2);
	assert_eq!(next.owed.payout.payout_index, payout.payout_index);
	assert_eq!(next.owed.payout.recipient_wallet, Some(address(7)));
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
		assert_eq!(claim.owed.payout.last_error_code, None);
		let before = Utc::now().trunc_subsecs(3);
		let report = settled(&db, &claim, &failed(code, retryable)).await;
		assert_eq!(report.tries, claim.owed.payout.release_tries);
		let row = stored(&db, &payout).await;
		assert_eq!(row.status, status);
		assert_eq!(row.last_error_code, Some(name(&code)));
		let due = row.release_due_at.unwrap();
		assert!(due >= before + wait && due <= Utc::now() + wait, "{code:?}");
	}

	let early = release_due_payout(&db, &rewards, &OpenGate, payout.id.uuid()).await;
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

#[tokio::test]
async fn an_escrow_that_is_closed_for_good_ends_the_tries() {
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, payout) = owed(&db).await;
	// Not final yet, so it is looked at again.
	let claim = claimed(&db, &rewards, &payout).await;
	settled(&db, &claim, &failed(ReleaseCode::EscrowClosed, true)).await;
	assert_eq!(shown(&db, &payout).await, RewardPayoutStatus::Releasing);
	let claim = claimed(&db, &rewards, &payout).await;
	settled(&db, &claim, &failed(ReleaseCode::EscrowClosed, false)).await;
	// Its winner isn't told that the server keeps trying.
	assert_eq!(shown(&db, &payout).await, RewardPayoutStatus::Expired);
	let row = stored(&db, &payout).await;
	assert_eq!((row.status.as_str(), row.release_due_at), ("failed", None));
	assert_eq!(row.last_error_code.as_deref(), Some("escrow_closed"));

	for answer in [
		release_payout(&db, &rewards, payout.id.uuid()).await,
		release_due_payout(&db, &rewards, &OpenGate, payout.id.uuid()).await,
	] {
		assert!(matches!(
			answer,
			Err(RewardsError::Conflict("payoutClosed"))
		));
	}
	assert_eq!(stored(&db, &payout).await.release_tries, 2);
}

#[tokio::test]
async fn a_payout_nobody_can_send_any_more_is_shown_as_expired() {
	let db = leptoskit_db::testing::sqlite().await;
	let (_, payout) = owed(&db).await;
	assert_eq!(shown(&db, &payout).await, RewardPayoutStatus::Reserved);
	let mut pool = RewardPoolRow::get(&db, payout.pool_id).await.unwrap();
	pool.refund_after = Utc::now() - Duration::minutes(1);
	pool.save(&db).await.unwrap();
	assert_eq!(shown(&db, &payout).await, RewardPayoutStatus::Expired);

	// A release that was signed may have paid it.
	let mut row = stored(&db, &payout).await;
	row.sent_signature = Some("signed".to_owned());
	row.save(&db).await.unwrap();
	assert_eq!(shown(&db, &payout).await, RewardPayoutStatus::Reserved);
	row.sent_signature = None;
	row.status = name(&RewardPayoutStatus::Released);
	row.save(&db).await.unwrap();
	assert_eq!(shown(&db, &payout).await, RewardPayoutStatus::Released);
}

#[tokio::test]
async fn a_payout_that_is_kept_back_waits_and_is_not_tried() {
	struct Shut;
	impl PayoutGate for Shut {
		async fn keeps(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, DbError> {
			Ok(true)
		}

		async fn proof_accepted(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, RewardsError> {
			unreachable!("it is kept back before")
		}
	}
	let db = leptoskit_db::testing::sqlite().await;
	let (rewards, payout) = owed(&db).await;
	let kept = release_due_payout(&db, &rewards, &Shut, payout.id.uuid()).await;
	assert!(matches!(kept, Err(RewardsError::Conflict("payoutKept"))));
	let row = stored(&db, &payout).await;
	assert_eq!((row.status.as_str(), row.release_tries), ("reserved", 0));
	assert!(row.release_due_at.unwrap() > Utc::now() + Duration::minutes(9));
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

/// One view of an escrow for two payouts of 1,000 atoms, with `released` set.
fn view(released: &[u16]) -> RawAccount {
	let (program, creator, pool_id) = (key(9), key(3), [7; 16]);
	let (escrow, bump) = decide::escrow_address(&program, &creator, &pool_id).unwrap();
	let mut bitmap = [0; 256];
	for index in released {
		bitmap[usize::from(index / 8)] |= 1 << (index % 8);
	}
	let expires_at = 1_700_000_000;
	let decoded = decide::DecodedEscrow {
		creator,
		arbiter: key(4),
		mint: key(5),
		vault: crate::chain::associated_token_address(escrow, key(5)).unwrap(),
		pool_id,
		amount_per_payout: 1_000,
		max_payouts: 4,
		released_count: u16::try_from(released.len()).unwrap(),
		expires_at,
		refund_delay: decide::MIN_REFUND_DELAY_SECONDS,
		refund_after: expires_at + i64::from(decide::MIN_REFUND_DELAY_SECONDS),
		bump,
		released: bitmap,
	};
	RawAccount {
		owner: program,
		data: decide::encode_escrow(&decoded).to_vec(),
		executable: false,
	}
}

fn key(byte: u8) -> Address {
	Address::from_bytes([byte; 32])
}

/// Decides on payout 3 with these two views of its escrow.
fn decided(
	finalized: Option<RawAccount>,
	confirmed: Option<RawAccount>,
	recorded_finalized: u16,
	recorded_confirmed: u16,
) -> ReleaseOutcome {
	let decoded = decide::decode_escrow(&view(&[]).data).unwrap();
	let (escrow_address, _) =
		decide::escrow_address(&key(9), &decoded.creator, &decoded.pool_id).unwrap();
	let mut vault = vec![0; decide::TOKEN_ACCOUNT_LEN];
	vault[..32].copy_from_slice(decoded.mint.as_bytes());
	vault[32..64].copy_from_slice(escrow_address.as_bytes());
	vault[64..72].copy_from_slice(&4_000_u64.to_le_bytes());
	vault[108] = 1;
	decide_on_both(
		&ReleaseInput {
			expected: decide::ExpectedEscrow {
				program: key(9),
				creator: decoded.creator,
				arbiter: decoded.arbiter,
				mint: decoded.mint,
				pool_id: decoded.pool_id,
				amount_per_payout: decoded.amount_per_payout,
				max_payouts: decoded.max_payouts,
				expires_at: decoded.expires_at,
				refund_after: decoded.refund_after,
				refund_delay: decoded.refund_delay,
			},
			stored_expiry: StoredExpiry::MatchedAtFunding,
			finalized,
			confirmed,
			vault: Some(RawAccount {
				owner: solana_kit_associated_token_account::TOKEN_PROGRAM,
				data: vault,
				executable: false,
			}),
			escrow_address,
			index: 3,
			recorded_released: recorded_finalized,
			now_unix: decoded.expires_at,
			signer_available: true,
		},
		recorded_confirmed,
	)
}

#[test]
fn a_payout_right_after_another_does_not_wait_for_that_one_to_be_final() {
	let (behind, latest) = (view(&[0]), view(&[0, 1]));
	assert_eq!(decided(Some(behind), Some(latest), 1, 2), PAYABLE);
}

#[test]
fn an_escrow_that_was_closed_and_opened_again_never_pays() {
	let replaced = failed(ReleaseCode::EscrowReplaced, true);
	// Payouts 0 to 2 were released within the last minute. Payout 3 was too,
	// but its answer was lost.
	let (old, new) = (view(&[0, 1, 2]), view(&[]));
	assert_eq!(decided(Some(old), Some(new.clone()), 0, 3), replaced);
	assert_eq!(
		decided(Some(new.clone()), Some(new.clone()), 0, 3),
		replaced
	);
	assert_eq!(decided(Some(new.clone()), Some(new), 3, 3), replaced);
}

#[test]
fn an_escrow_that_is_being_closed_is_looked_at_again() {
	let open = || Some(view(&[0]));
	assert_eq!(
		decided(open(), None, 1, 1),
		failed(ReleaseCode::EscrowClosed, true)
	);
	assert_eq!(
		decided(None, None, 1, 1),
		failed(ReleaseCode::EscrowClosed, false)
	);
}

#[test]
fn a_node_that_lags_behind_does_not_close_an_escrow() {
	assert_eq!(
		decided(None, Some(view(&[0])), 1, 1),
		failed(ReleaseCode::EscrowClosed, true)
	);
}

#[test]
fn only_a_final_release_settles_a_payout() {
	let (before, paid) = (|| Some(view(&[0])), || Some(view(&[0, 3])));
	assert_eq!(
		decided(before(), paid(), 1, 1),
		failed(ReleaseCode::ReleasePendingFinality, true)
	);
	assert_eq!(
		decided(paid(), paid(), 1, 1),
		ReleaseOutcome::AlreadyReleased
	);
	// It was paid before the creator opened another escrow.
	assert_eq!(
		decided(paid(), Some(view(&[])), 1, 1),
		ReleaseOutcome::AlreadyReleased
	);
}
