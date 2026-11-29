//! Payout reservations: one index per attempt, assigned under the pool lock.
//!
//! The production path hands [`reserve_payout`] the transaction that accepts
//! the attempt. These tests call it the way that path and the payout jobs do,
//! and hold a reservation open while a second one starts, to prove the index,
//! the caps, and a retry's stored index all survive contention.

use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::PoolOptions;
use leptoskit_db::testing;
use solana_kit_core::Address;
use uuid::Uuid;
use verily_rewards::config::DEVNET_USDC_MINT;
use verily_rewards::schema::{
	NewActionRow, NewRewardPayoutRow, NewRewardPoolRow, RewardPayoutRow, RewardPoolRow,
};
use verily_rewards::store::{ReservedPayout, RewardsError, reserve_payout};
use verily_rewards::{PlantedGateway, Rewards, RunMode};
use verily_shared::RewardProblem;

/// Rewards on the planted test gateway, which never reaches a chain.
fn rewards() -> Rewards {
	let secrets = verily_rewards::config::secrets_from_pairs(std::iter::empty::<(&str, &str)>());
	Rewards::from_secrets(&secrets, RunMode::Test)
		.unwrap()
		.with_arbiter(Address::from_bytes([4; 32]))
		.with_planted(PlantedGateway::new())
		.unwrap()
}

/// A funded pool, and the rows that prove what a reservation stored.
struct Funded {
	/// The on-chain id callers pass to [`reserve_payout`].
	chain_pool_id: Uuid,
	/// The pool row's own key.
	pool_id: Id<RewardPoolRow>,
}

/// Stores an action and a funded pool that pays `max_payouts` completions.
async fn funded(db: &Db, max_payouts: i64, max_wins_per_account: i64) -> Funded {
	let now = Utc::now();
	let creator = Uuid::new_v4();
	let action = NewActionRow {
		creator_id: creator,
		action_key: format!("reserve-{}", Uuid::new_v4()),
		revision: 1,
		status: "active".to_owned(),
		title: "Plant a tree".to_owned(),
		description: "Plant it.".to_owned(),
		recurrence: "once".to_owned(),
		time_zone: "UTC".to_owned(),
		max_verified_completions: None,
		verified_completions: 0,
		opens_at: None,
		closes_at: None,
		published_at: Some(now),
		creator_display_name: "Ada".to_owned(),
		requirements_json: "[]".to_owned(),
		created_at: now,
		updated_at: now,
	}
	.insert(db)
	.await
	.expect("the action row");
	let chain_pool_id = Uuid::new_v4();
	let pool = NewRewardPoolRow {
		action_id: action.id,
		creator_id: creator,
		chain_pool_id,
		status: "funded".to_owned(),
		cluster: "devnet".to_owned(),
		mint: DEVNET_USDC_MINT.to_owned(),
		token_symbol: "USDC".to_owned(),
		decimals: 6,
		amount_per_payout: 1_000,
		max_payouts,
		max_wins_per_account,
		payouts_reserved: 0,
		payouts_released: 0,
		expires_at: now + Duration::days(2),
		refund_after: now + Duration::days(5),
		refund_delay_days: 3,
		creator_wallet: Some(Address::from_bytes([3; 32]).to_string()),
		escrow_address: Some(Address::from_bytes([5; 32]).to_string()),
		funding_signature: None,
		funded_at: Some(now),
		arbiter_address: Address::from_bytes([4; 32]).to_string(),
		created_at: now,
		updated_at: now,
	}
	.insert(db)
	.await
	.expect("the pool row");
	Funded {
		chain_pool_id,
		pool_id: pool.id,
	}
}

async fn pool_row(db: &Db, pool: Id<RewardPoolRow>) -> RewardPoolRow {
	RewardPoolRow::get(db, pool).await.expect("the pool row")
}

async fn payouts(db: &Db, pool: Id<RewardPoolRow>) -> Vec<RewardPayoutRow> {
	RewardPayoutRow::query()
		.filter(|row| row.pool_id.eq(pool))
		.all(db)
		.await
		.expect("the payout rows")
}

/// One reservation, in a transaction of its own.
async fn reserve(
	db: &Db,
	rewards: &Rewards,
	pool: &Funded,
	attempt: Uuid,
	account: Uuid,
) -> Result<ReservedPayout, RewardsError> {
	db.transaction(async |tx| {
		reserve_payout(tx, rewards, pool.chain_pool_id, attempt, account).await
	})
	.await
}

/// A file database with two connections, so two reservations can be in flight
/// at once. The in-memory database has one connection and would serialize
/// them behind the connection itself.
async fn shared_file_database() -> Db {
	let path = std::env::temp_dir().join(format!("verily-reserve-{}.sqlite3", Uuid::new_v4()));
	let db = Db::connect_with(
		&format!("sqlite://{}", path.display()),
		PoolOptions { max_connections: 2 },
	)
	.await
	.expect("the file database opens");
	testing::create_tables(&db)
		.await
		.expect("the tables create cleanly");
	db
}

/// A throwaway Postgres database named by `VERILY_TEST_POSTGRES_URL`.
///
/// Postgres is the production dialect and the only one with real row locks.
/// The SQLite tests serialize on the database's single write lock, so they
/// cannot show that a reservation waits for the pool row itself. The URL must
/// name a database whose name contains `test`: the test replaces its `public`,
/// `live`, and `rpc` schemas. Without the variable the Postgres tests are
/// skipped.
async fn postgres() -> Option<Db> {
	let Ok(url) = std::env::var("VERILY_TEST_POSTGRES_URL") else {
		eprintln!("VERILY_TEST_POSTGRES_URL is unset: skipping the Postgres reservation tests");
		return None;
	};
	let database = url
		.rsplit('/')
		.next()
		.and_then(|name| name.split(['?', '#']).next());
	assert!(
		database.is_some_and(|name| name.contains("test")),
		"VERILY_TEST_POSTGRES_URL must name a throwaway test database"
	);
	let db = Db::connect(&url).await.expect("the test database connects");
	db.run_script("DROP SCHEMA IF EXISTS public, live, rpc CASCADE; CREATE SCHEMA public")
		.await
		.expect("the test database resets");
	testing::create_tables(&db)
		.await
		.expect("the tables create cleanly");
	Some(db)
}

#[tokio::test]
async fn a_retried_attempt_keeps_the_index_it_stored() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 4, 2).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();

	let first = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.expect("the first reservation");
	assert_eq!(first.payout_index, 0);

	let again = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.expect("the retry");
	assert_eq!(again.payout_index, 0, "the retry keeps the stored index");
	assert_eq!(again.view.id, first.view.id);
	assert_eq!(again.chain_pool_id, pool.chain_pool_id);
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

#[tokio::test]
async fn a_retry_inside_the_callers_transaction_returns_the_stored_index() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 4, 2).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();

	let (first, again) = db
		.transaction(async |tx| {
			let first = reserve_payout(tx, &rewards, pool.chain_pool_id, attempt, account).await?;
			let again = reserve_payout(tx, &rewards, pool.chain_pool_id, attempt, account).await?;
			Ok::<_, RewardsError>((first, again))
		})
		.await
		.expect("the transaction commits");
	assert_eq!(first.payout_index, 0);
	assert_eq!(again.payout_index, first.payout_index);
	assert_eq!(again.view.id, first.view.id);
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

#[tokio::test]
async fn an_ended_pool_still_returns_the_index_an_attempt_already_has() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 4, 2).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();
	let first = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.expect("the reservation");

	let mut row = pool_row(&db, pool.pool_id).await;
	row.status = "ended".to_owned();
	row.save(&db).await.expect("the pool is ended");

	let again = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.expect("the retry of a stored attempt");
	assert_eq!(again.payout_index, first.payout_index);
	assert!(matches!(
		reserve(&db, &rewards, &pool, Uuid::new_v4(), account).await,
		Err(RewardsError::Reward(RewardProblem::PoolEnded))
	));
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

#[tokio::test]
async fn a_refused_reservation_stores_neither_an_index_nor_a_payout() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let account = Uuid::new_v4();

	let full = funded(&db, 1, 2).await;
	let first = reserve(&db, &rewards, &full, Uuid::new_v4(), account)
		.await
		.expect("the only index");
	assert_eq!(first.payout_index, 0);
	assert!(matches!(
		reserve(&db, &rewards, &full, Uuid::new_v4(), Uuid::new_v4()).await,
		Err(RewardsError::Conflict("poolEmpty"))
	));
	assert_eq!(pool_row(&db, full.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, full.pool_id).await.len(), 1);

	let capped = funded(&db, 4, 1).await;
	let first = reserve(&db, &rewards, &capped, Uuid::new_v4(), account)
		.await
		.expect("the account's only win");
	assert_eq!(first.payout_index, 0);
	assert!(matches!(
		reserve(&db, &rewards, &capped, Uuid::new_v4(), account).await,
		Err(RewardsError::Conflict("accountLimitReached"))
	));
	assert_eq!(pool_row(&db, capped.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, capped.pool_id).await.len(), 1);
}

#[tokio::test]
async fn a_failed_transaction_rolls_the_index_back() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 4, 2).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();

	let failed = db
		.transaction(async |tx| {
			let reserved =
				reserve_payout(tx, &rewards, pool.chain_pool_id, attempt, account).await?;
			assert_eq!(reserved.payout_index, 0);
			Err::<(), RewardsError>(RewardsError::Unavailable)
		})
		.await;
	assert!(failed.is_err(), "the caller's failure rolls back");
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 0);
	assert!(payouts(&db, pool.pool_id).await.is_empty());

	let first = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.expect("the index is free again");
	assert_eq!(first.payout_index, 0);
}

#[tokio::test]
async fn a_failed_insert_rolls_the_index_back() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 4, 2).await;
	// A payout that already holds index 0, so the next insert is refused.
	let stored = pool_row(&db, pool.pool_id).await;
	let now = Utc::now();
	NewRewardPayoutRow {
		pool_id: pool.pool_id,
		attempt_id: Uuid::new_v4(),
		account_id: Uuid::new_v4(),
		payout_index: 0,
		amount: 1_000,
		status: "reserved".to_owned(),
		action_title: "Plant a tree".to_owned(),
		recipient_wallet: None,
		release_signature: None,
		person_accepted_at: None,
		person_accepted_by: None,
		payable_until: stored.refund_after,
		created_at: now,
		updated_at: now,
	}
	.insert(&db)
	.await
	.expect("the taken index");

	let refused = reserve_payout(
		&db,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		Uuid::new_v4(),
	)
	.await;
	assert!(refused.is_err(), "the taken index is not stored twice");
	assert_eq!(
		pool_row(&db, pool.pool_id).await.payouts_reserved,
		0,
		"the failed insert rolls its reservation back"
	);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

/// Two direct calls, with no caller transaction: each takes its own, so one
/// pool can never hand the same index out twice.
async fn direct_calls_take_one_index_each(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let (first, second) = tokio::join!(
		reserve_payout(
			&db,
			&rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			Uuid::new_v4()
		),
		reserve_payout(
			&db,
			&rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			Uuid::new_v4()
		),
	);
	let first = first.expect("the first direct reservation");
	let second = second.expect("the second direct reservation");
	let mut indexes = [first.payout_index, second.payout_index];
	indexes.sort_unstable();
	assert_eq!(indexes, [0, 1], "each direct call takes its own index");
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 2);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 2);
}

/// Two direct calls for one attempt both return the index the first stored.
async fn direct_retries_share_one_index(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();
	let (first, retry) = tokio::join!(
		reserve_payout(&db, &rewards, pool.chain_pool_id, attempt, account),
		reserve_payout(&db, &rewards, pool.chain_pool_id, attempt, account),
	);
	let first = first.expect("the first direct reservation");
	let retry = retry.expect("the direct retry");
	assert_eq!(retry.payout_index, first.payout_index);
	assert_eq!(retry.view.id, first.view.id);
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

/// One reservation holds the pool while another asks for the next index.
async fn two_attempts_wait_for_each_other(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let transaction = db.begin().await.expect("the first transaction");
	let reserved = reserve_payout(
		&transaction,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		Uuid::new_v4(),
	)
	.await
	.expect("the first reservation");
	assert_eq!(reserved.payout_index, 0);
	let second = {
		let db = db.clone();
		let rewards = &rewards;
		let pool = &pool;
		async move { reserve(&db, rewards, pool, Uuid::new_v4(), Uuid::new_v4()).await }
	};
	tokio::pin!(second);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut second)
			.await
			.is_err(),
		"the second reservation waits while the first holds the pool"
	);
	transaction.commit().await.expect("the first transaction");
	let second = second.await.expect("the second reservation");
	assert_eq!(second.payout_index, 1);
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 2);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 2);
}

/// A retry of an attempt waits for the reservation that stored its index.
async fn a_retry_waits_for_the_stored_index(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();
	let transaction = db.begin().await.expect("the first transaction");
	let reserved = reserve_payout(&transaction, &rewards, pool.chain_pool_id, attempt, account)
		.await
		.expect("the first reservation");
	let retry = {
		let db = db.clone();
		let rewards = &rewards;
		let pool = &pool;
		async move { reserve(&db, rewards, pool, attempt, account).await }
	};
	tokio::pin!(retry);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut retry)
			.await
			.is_err(),
		"the retry waits while the first reservation holds the pool"
	);
	transaction.commit().await.expect("the first transaction");
	let retry = retry.await.expect("the retry");
	assert_eq!(retry.payout_index, reserved.payout_index);
	assert_eq!(retry.view.id, reserved.view.id);
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

/// The per-account cap is counted under the lock the second reservation waits
/// for, so a concurrent win cannot slip past it.
async fn the_account_cap_holds_under_contention(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 1).await;
	let account = Uuid::new_v4();
	let transaction = db.begin().await.expect("the first transaction");
	let reserved = reserve_payout(
		&transaction,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		account,
	)
	.await
	.expect("the account's only win");
	assert_eq!(reserved.payout_index, 0);
	let second = {
		let db = db.clone();
		let rewards = &rewards;
		let pool = &pool;
		async move { reserve(&db, rewards, pool, Uuid::new_v4(), account).await }
	};
	tokio::pin!(second);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut second)
			.await
			.is_err(),
		"the second reservation waits while the first holds the pool"
	);
	transaction.commit().await.expect("the first transaction");
	assert!(matches!(
		second.await,
		Err(RewardsError::Conflict("accountLimitReached"))
	));
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 1);
}

#[tokio::test]
async fn separate_sqlite_connections_take_one_index_each() {
	let db = shared_file_database().await;
	direct_calls_take_one_index_each(db.clone()).await;
	direct_retries_share_one_index(db.clone()).await;
	two_attempts_wait_for_each_other(db.clone()).await;
	a_retry_waits_for_the_stored_index(db.clone()).await;
	the_account_cap_holds_under_contention(db).await;
}

#[tokio::test]
async fn separate_postgres_connections_lock_the_pool_row() {
	let Some(db) = postgres().await else {
		return;
	};
	direct_calls_take_one_index_each(db.clone()).await;
	direct_retries_share_one_index(db.clone()).await;
	two_attempts_wait_for_each_other(db.clone()).await;
	a_retry_waits_for_the_stored_index(db.clone()).await;
	the_account_cap_holds_under_contention(db).await;
}
