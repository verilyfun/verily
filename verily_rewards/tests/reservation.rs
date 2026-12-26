//! Payout reservations: one index per attempt, assigned under the pool lock.
//!
//! The production path hands [`reserve_payout`] the transaction that accepts
//! the attempt. These tests call it the way that path and the payout jobs do,
//! and hold a reservation open while a second one starts, to prove the index,
//! the caps, and a retry's stored index all survive contention. Ending and
//! closing a pool change the same rows, so their races are here too.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::PoolOptions;
use leptoskit_db::Tx;
use leptoskit_db::testing;
use solana_kit_associated_token_account::TOKEN_PROGRAM;
use solana_kit_core::Address;
use solana_kit_core::crypto::Keypair;
use tokio::sync::oneshot;
use uuid::Uuid;
use verily_rewards::chain::associated_token_address;
use verily_rewards::config::DEVNET_USDC_MINT;
use verily_rewards::decide::{DecodedEscrow, encode_escrow, escrow_address};
use verily_rewards::gateway::RawAccount;
use verily_rewards::schema::{
	NewActionRow, NewRewardPayoutRow, NewRewardPoolRow, RewardPayoutRow, RewardPoolRow,
};
use verily_rewards::store::{
	ReservedPayout, RewardsError, confirm_close, confirm_funding, create_wallet_challenge,
	end_early, link_payout_wallet, prepare_funding, reserve_payout, watch_escrows,
};
use verily_rewards::{Gateway, PlantedGateway, Rewards, RunMode};
use verily_shared::{RewardPayoutStatus, RewardPoolStatus, RewardProblem};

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
	creator: Uuid,
	action: Uuid,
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
	let wallet = Address::from_bytes([3; 32]);
	let (escrow, _bump) =
		escrow_address(&rewards().program_id(), &wallet, chain_pool_id.as_bytes())
			.expect("the escrow address");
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
		creator_wallet: Some(wallet.to_string()),
		escrow_address: Some(escrow.to_string()),
		funding_open_before: None,
		funding_signature: None,
		funded_at: Some(now),
		arbiter_address: Address::from_bytes([4; 32]).to_string(),
		chain_looked_at: None,
		created_at: now,
		updated_at: now,
	}
	.insert(db)
	.await
	.expect("the pool row");
	Funded {
		chain_pool_id,
		pool_id: pool.id,
		creator,
		action: action.id.uuid(),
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

#[tokio::test]
async fn a_verified_link_binds_only_unbound_payouts_and_consumes_the_challenge_atomically() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 3, 2).await;
	let account = Uuid::new_v4();
	let other = Uuid::new_v4();
	reserve(&db, &rewards, &pool, Uuid::new_v4(), other)
		.await
		.unwrap();
	let attempt = Uuid::new_v4();
	let first = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.unwrap();
	assert_eq!(first.view.status, RewardPayoutStatus::AwaitingWallet);
	let key = Keypair::from_seed(&[8; 32]);
	let address = key.address().to_string();
	let challenge = create_wallet_challenge(&db, account, &address)
		.await
		.unwrap();
	let signature = key.sign(challenge.message.as_bytes()).to_string();
	assert!(
		link_payout_wallet(&db, account, &address, &key.sign(b"wrong").to_string())
			.await
			.is_err()
	);
	assert!(
		link_payout_wallet(&db, other, &address, &signature)
			.await
			.is_err()
	);
	let tx = db.begin().await.unwrap();
	link_payout_wallet(&tx, account, &address, &signature)
		.await
		.unwrap();
	tx.rollback().await.unwrap();
	assert!(
		payouts(&db, pool.pool_id)
			.await
			.iter()
			.all(|p| p.recipient_wallet.is_none())
	);
	link_payout_wallet(&db, account, &address, &signature)
		.await
		.unwrap();
	let next = Keypair::from_seed(&[9; 32]);
	let next_address = next.address().to_string();
	let replacement = create_wallet_challenge(&db, account, &next_address)
		.await
		.unwrap();
	link_payout_wallet(
		&db,
		account,
		&next_address,
		&next.sign(replacement.message.as_bytes()).to_string(),
	)
	.await
	.unwrap();
	assert!(
		link_payout_wallet(&db, account, &address, &signature)
			.await
			.is_err()
	);
	let again = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.unwrap();
	assert_eq!(again.view.id, first.view.id);
	assert_eq!(again.payout_index, 1);
	assert_eq!(again.view.status, RewardPayoutStatus::Reserved);
	assert_eq!(again.view.recipient_wallet, Some(address));
	let second = reserve(&db, &rewards, &pool, Uuid::new_v4(), account)
		.await
		.unwrap();
	assert_eq!(second.view.recipient_wallet, Some(next_address));
	let rows = payouts(&db, pool.pool_id).await;
	assert_eq!(rows.len(), 3);
	assert!(
		rows.iter()
			.any(|p| p.account_id == other && p.recipient_wallet.is_none())
	);
}

/// One reservation, in a transaction of its own, for proof that just arrived.
async fn reserve(
	db: &Db,
	rewards: &Rewards,
	pool: &Funded,
	attempt: Uuid,
	account: Uuid,
) -> Result<ReservedPayout, RewardsError> {
	reserve_at(db, rewards, pool, attempt, account, Utc::now()).await
}

/// One reservation for proof the server received at `received_at`.
async fn reserve_at(
	db: &Db,
	rewards: &Rewards,
	pool: &Funded,
	attempt: Uuid,
	account: Uuid,
	received_at: DateTime<Utc>,
) -> Result<ReservedPayout, RewardsError> {
	db.transaction(async |tx| {
		reserve_payout(
			tx,
			rewards,
			pool.chain_pool_id,
			attempt,
			account,
			received_at,
		)
		.await
	})
	.await
}

/// Stores the pool's status and dates, standing in for time that has passed.
async fn set_dates(
	db: &Db,
	pool: &Funded,
	status: &str,
	expires_at: DateTime<Utc>,
	refund_after: DateTime<Utc>,
) {
	let mut row = pool_row(db, pool.pool_id).await;
	status.clone_into(&mut row.status);
	row.expires_at = expires_at;
	row.refund_after = refund_after;
	row.save(db).await.expect("the pool's dates");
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
async fn a_retry_must_match_the_original_account_and_pool() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 2, 2).await;
	let other = funded(&db, 2, 2).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();
	reserve(&db, &rewards, &pool, attempt, account)
		.await
		.unwrap();
	for (requested, owner) in [(&pool, Uuid::new_v4()), (&other, account)] {
		assert!(matches!(
			reserve(&db, &rewards, requested, attempt, owner).await,
			Err(RewardsError::NotFound)
		));
	}
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 1);
	assert_eq!(pool_row(&db, other.pool_id).await.payouts_reserved, 0);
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
			let first = reserve_payout(
				tx,
				&rewards,
				pool.chain_pool_id,
				attempt,
				account,
				Utc::now(),
			)
			.await?;
			let again = reserve_payout(
				tx,
				&rewards,
				pool.chain_pool_id,
				attempt,
				account,
				Utc::now(),
			)
			.await?;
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

	// What `end_early` stores: the end is that moment, before any later proof.
	let end = Utc::now() - Duration::milliseconds(1);
	set_dates(&db, &pool, "ended", end, end + Duration::days(3)).await;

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
async fn proof_earns_a_payout_only_if_it_arrived_by_the_end() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let tick = Duration::milliseconds(1);
	for status in ["funded", "ended"] {
		let pool = funded(&db, 4, 4).await;
		let now = Utc::now();
		set_dates(
			&db,
			&pool,
			status,
			now - Duration::hours(1),
			now + Duration::days(3),
		)
		.await;
		let end = pool_row(&db, pool.pool_id).await.expires_at;
		for (index, received_at) in [(0, end - tick), (1, end)] {
			let reserved = reserve_at(
				&db,
				&rewards,
				&pool,
				Uuid::new_v4(),
				Uuid::new_v4(),
				received_at,
			)
			.await
			.expect("proof that arrived in time");
			assert_eq!(reserved.payout_index, index);
		}
		assert!(matches!(
			reserve_at(
				&db,
				&rewards,
				&pool,
				Uuid::new_v4(),
				Uuid::new_v4(),
				end + tick
			)
			.await,
			Err(RewardsError::Reward(RewardProblem::PoolEnded))
		));
		assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 2);
		assert_eq!(payouts(&db, pool.pool_id).await.len(), 2);
	}
}

#[tokio::test]
async fn nothing_is_reserved_once_refunds_open_or_from_a_pool_that_cannot_pay() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let now = Utc::now();
	let received_at = now - Duration::hours(2);
	let end = now - Duration::hours(1);
	let later = now + Duration::days(3);
	for (status, refund_after) in [
		("funded", now),
		("ended", now),
		("draft", later),
		("awaitingFunding", later),
		("closed", later),
		("unheard-of", later),
	] {
		let pool = funded(&db, 4, 4).await;
		set_dates(&db, &pool, status, end, refund_after).await;
		assert!(
			matches!(
				reserve_at(
					&db,
					&rewards,
					&pool,
					Uuid::new_v4(),
					Uuid::new_v4(),
					received_at
				)
				.await,
				Err(RewardsError::Reward(RewardProblem::PoolEnded))
			),
			"{status}"
		);
		assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 0);
		assert!(payouts(&db, pool.pool_id).await.is_empty());
	}
}

#[tokio::test]
async fn an_ended_pool_keeps_its_caps_and_every_index_it_gave_out() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let pool = funded(&db, 2, 1).await;
	let attempt = Uuid::new_v4();
	let account = Uuid::new_v4();
	let first = reserve(&db, &rewards, &pool, attempt, account)
		.await
		.expect("the reservation");
	let now = Utc::now();
	let received_at = now - Duration::hours(2);
	let end = now - Duration::hours(1);
	set_dates(&db, &pool, "ended", end, now + Duration::days(3)).await;

	assert!(matches!(
		reserve_at(&db, &rewards, &pool, Uuid::new_v4(), account, received_at).await,
		Err(RewardsError::Conflict("accountLimitReached"))
	));
	let second = reserve_at(
		&db,
		&rewards,
		&pool,
		Uuid::new_v4(),
		Uuid::new_v4(),
		received_at,
	)
	.await
	.expect("the last index");
	assert_eq!(second.payout_index, 1);
	assert!(matches!(
		reserve_at(
			&db,
			&rewards,
			&pool,
			Uuid::new_v4(),
			Uuid::new_v4(),
			received_at
		)
		.await,
		Err(RewardsError::Conflict("poolEmpty"))
	));

	// A stored index comes back whatever the dates now say, even the refund
	// date: whether it can still be released is the release's own check.
	for refund_after in [now + Duration::days(3), now] {
		set_dates(&db, &pool, "ended", end, refund_after).await;
		let again = reserve_at(&db, &rewards, &pool, attempt, account, now)
			.await
			.expect("the retry of a stored attempt");
		assert_eq!(again.payout_index, first.payout_index);
		assert_eq!(again.view.id, first.view.id);
	}
	assert_eq!(pool_row(&db, pool.pool_id).await.payouts_reserved, 2);
	assert_eq!(payouts(&db, pool.pool_id).await.len(), 2);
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
			let reserved = reserve_payout(
				tx,
				&rewards,
				pool.chain_pool_id,
				attempt,
				account,
				Utc::now(),
			)
			.await?;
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
		release_tries: 0,
		release_due_at: None,
		last_error_code: None,
		sent_signature: None,
		sent_last_valid_height: None,
		reported_at: None,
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
		Utc::now(),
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
			Uuid::new_v4(),
			Utc::now(),
		),
		reserve_payout(
			&db,
			&rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			Uuid::new_v4(),
			Utc::now(),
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
		reserve_payout(
			&db,
			&rewards,
			pool.chain_pool_id,
			attempt,
			account,
			Utc::now()
		),
		reserve_payout(
			&db,
			&rewards,
			pool.chain_pool_id,
			attempt,
			account,
			Utc::now()
		),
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
		Utc::now(),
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
	let reserved = reserve_payout(
		&transaction,
		&rewards,
		pool.chain_pool_id,
		attempt,
		account,
		Utc::now(),
	)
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
		Utc::now(),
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

/// A first link can race a reservation before either row is visible.
async fn linking_waits_for_the_uncommitted_reservation(db: &Db) {
	let rewards = rewards();
	let pool = funded(db, 1, 1).await;
	let account = Uuid::new_v4();
	let key = Keypair::from_seed(&[12; 32]);
	let address = key.address().to_string();
	let challenge = create_wallet_challenge(db, account, &address)
		.await
		.unwrap();
	let signature = key.sign(challenge.message.as_bytes()).to_string();
	let tx = db.begin().await.unwrap();
	let reserved = reserve_payout(
		&tx,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		account,
		Utc::now(),
	)
	.await
	.unwrap();
	let linking = link_payout_wallet(db, account, &address, &signature);
	tokio::pin!(linking);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut linking)
			.await
			.is_err()
	);
	tx.commit().await.unwrap();
	linking.await.unwrap();
	let rows = payouts(db, pool.pool_id).await;
	assert_eq!(rows.len(), 1);
	assert_eq!(rows[0].id.uuid(), reserved.view.id);
	assert_eq!(rows[0].status, "reserved");
	assert_eq!(rows[0].recipient_wallet.as_ref(), Some(&address));
}

/// Ending a pool waits for a reservation, and keeps the index it assigned.
async fn ending_waits_for_the_reservation(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let transaction = db.begin().await.expect("the reservation's transaction");
	reserve_payout(
		&transaction,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		Uuid::new_v4(),
		Utc::now(),
	)
	.await
	.expect("the reservation");
	let ending = end_early(&db, &rewards, pool.creator, pool.action);
	tokio::pin!(ending);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut ending)
			.await
			.is_err(),
		"the end waits while the reservation holds the pool"
	);
	transaction.commit().await.expect("the reservation commits");
	ending.await.expect("the end");
	let row = pool_row(&db, pool.pool_id).await;
	assert_eq!((row.status.as_str(), row.payouts_reserved), ("ended", 1));
}

/// Two ends at once store one window.
async fn two_ends_store_one_window(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let (first, second) = tokio::join!(
		end_early(&db, &rewards, pool.creator, pool.action),
		end_early(&db, &rewards, pool.creator, pool.action),
	);
	// The one that saw the pool already ended asks the chain whether anything
	// is left to end, and this chain is empty.
	let ends: Vec<_> = [first, second].into_iter().filter_map(Result::ok).collect();
	let row = pool_row(&db, pool.pool_id).await;
	assert!(!ends.is_empty());
	for end in ends {
		assert_eq!(
			end.expires_at.timestamp_micros(),
			row.expires_at.timestamp_micros()
		);
	}
	assert_eq!(row.refund_after - row.expires_at, Duration::days(3));
}

/// The chain has no escrow, late enough for its creator to have closed it.
fn closed_on_chain(rewards: &Rewards) {
	let Gateway::Planted(planted) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	planted.set_time((Utc::now() + Duration::days(30)).timestamp());
}

/// A close waits for a reservation, and then expires what it reserved.
async fn closing_waits_for_the_reservation(db: Db) {
	let rewards = rewards();
	closed_on_chain(&rewards);
	let pool = funded(&db, 4, 4).await;
	let transaction = db.begin().await.expect("the reservation's transaction");
	reserve_payout(
		&transaction,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		Uuid::new_v4(),
		Utc::now(),
	)
	.await
	.expect("the reservation");
	let closing = confirm_close(&db, &rewards, pool.creator, pool.action);
	tokio::pin!(closing);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut closing)
			.await
			.is_err(),
		"the close waits while the reservation holds the pool"
	);
	transaction.commit().await.expect("the reservation commits");
	let closed = closing.await.expect("the close");
	assert_eq!(closed.status, RewardPoolStatus::Closed);
	assert_eq!(closed.payouts_reserved, 1);
	let rows = payouts(&db, pool.pool_id).await;
	assert_eq!(rows.len(), 1);
	assert_eq!(rows[0].status, "expired");
	assert!(matches!(
		reserve(&db, &rewards, &pool, Uuid::new_v4(), Uuid::new_v4()).await,
		Err(RewardsError::Reward(RewardProblem::PoolEnded))
	));
}

/// A release settles the pool and then its payout. A close that starts in
/// between waits for the pool before it takes a payout, so neither blocks the
/// other for good, and the paid payout stays paid.
async fn closing_waits_for_the_release(db: Db) {
	let rewards = rewards();
	closed_on_chain(&rewards);
	let pool = funded(&db, 4, 4).await;
	reserve(&db, &rewards, &pool, Uuid::new_v4(), Uuid::new_v4())
		.await
		.expect("the reservation");
	let mut payout = payouts(&db, pool.pool_id).await.remove(0);
	let transaction = db.begin().await.expect("the release's transaction");
	let mut row = RewardPoolRow::get(&transaction, pool.pool_id)
		.await
		.expect("the pool row");
	row.payouts_released += 1;
	row.save(&transaction).await.expect("the released count");
	let closing = async {
		tokio::join!(
			confirm_close(&db, &rewards, pool.creator, pool.action),
			confirm_close(&db, &rewards, pool.creator, pool.action),
		)
	};
	tokio::pin!(closing);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut closing)
			.await
			.is_err(),
		"the close waits while the release holds the pool"
	);
	payout.status = "released".to_owned();
	tokio::time::timeout(StdDuration::from_secs(5), payout.save(&transaction))
		.await
		.expect("the close holds no payout while it waits")
		.expect("the released payout");
	transaction.commit().await.expect("the release commits");
	let (first, second) = closing.await;
	let first = first.expect("the first close");
	assert_eq!(first.status, RewardPoolStatus::Closed);
	assert_eq!(first.payouts_released, 1);
	assert_eq!(second.expect("the second close"), first);
	assert_eq!(payouts(&db, pool.pool_id).await[0].status, "released");
}

/// Plants the finalized escrow `OpenEscrow` leaves for `pool`.
fn open_on_chain(rewards: &Rewards, pool: &RewardPoolRow) {
	let Gateway::Planted(planted) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let creator: Address = pool.creator_wallet.as_ref().unwrap().parse().unwrap();
	let pool_id = *pool.chain_pool_id.as_bytes();
	let mint = rewards.mint_address();
	let (escrow, bump) = escrow_address(&rewards.program_id(), &creator, &pool_id).unwrap();
	let vault = associated_token_address(escrow, mint).unwrap();
	let decoded = DecodedEscrow {
		creator,
		arbiter: rewards.arbiter_address().unwrap(),
		mint,
		vault,
		pool_id,
		amount_per_payout: u64::try_from(pool.amount_per_payout).unwrap(),
		max_payouts: u16::try_from(pool.max_payouts).unwrap(),
		released_count: 0,
		expires_at: pool.expires_at.timestamp(),
		refund_delay: u32::try_from(pool.refund_delay_days * 86_400).unwrap(),
		refund_after: pool.refund_after.timestamp(),
		bump,
		released: [0; 256],
	};
	let mut tokens = vec![0; 165];
	tokens[0..32].copy_from_slice(mint.as_bytes());
	tokens[32..64].copy_from_slice(escrow.as_bytes());
	let budget = decoded.amount_per_payout * u64::from(decoded.max_payouts);
	tokens[64..72].copy_from_slice(&budget.to_le_bytes());
	tokens[108] = 1;
	for (address, owner, data) in [
		(
			escrow,
			rewards.program_id(),
			encode_escrow(&decoded).to_vec(),
		),
		(vault, TOKEN_PROGRAM, tokens),
	] {
		planted.insert(
			address,
			RawAccount {
				owner,
				data,
				executable: false,
			},
		);
	}
}

/// Stores a pool of an unpublished draft: `awaitingFunding`, or `draft` with
/// no wallet asked yet.
async fn unfunded(db: &Db, status: &str) -> Funded {
	let pool = funded(db, 4, 4).await;
	let mut row = pool_row(db, pool.pool_id).await;
	status.clone_into(&mut row.status);
	row.funded_at = None;
	if status == "draft" {
		row.creator_wallet = None;
		row.escrow_address = None;
	}
	row.expires_at = DateTime::from_timestamp(row.expires_at.timestamp(), 0).unwrap();
	row.refund_after = row.expires_at + Duration::days(row.refund_delay_days);
	row.save(db).await.expect("the unfunded pool");
	pool
}

/// Two checks see the same finalized escrow. The later one finds the pool
/// funded and paying, and keeps what was reserved since.
async fn a_second_check_keeps_the_reservation(db: Db) {
	let rewards = rewards();
	let pool = unfunded(&db, "awaitingFunding").await;
	open_on_chain(&rewards, &pool_row(&db, pool.pool_id).await);
	let transaction = db.begin().await.expect("the first check's transaction");
	confirm_funding(&transaction, &rewards, pool.creator, pool.action, "first")
		.await
		.expect("the first check");
	reserve_payout(
		&transaction,
		&rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		Uuid::new_v4(),
		Utc::now(),
	)
	.await
	.expect("the reservation");
	let second = confirm_funding(&db, &rewards, pool.creator, pool.action, "second");
	tokio::pin!(second);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut second)
			.await
			.is_err(),
		"the second check waits while the first holds the pool"
	);
	transaction.commit().await.expect("the first check commits");
	let second = match second.await {
		// The caller runs the whole check again.
		Err(RewardsError::Contended) => {
			confirm_funding(&db, &rewards, pool.creator, pool.action, "second").await
		}
		done => done,
	};
	assert_eq!(
		second.expect("the second check").status,
		RewardPoolStatus::Funded
	);
	let row = pool_row(&db, pool.pool_id).await;
	assert_eq!(row.payouts_reserved, 1, "the reservation is kept");
	assert_eq!(row.funding_signature.as_deref(), Some("first"));
}

/// One wallet asks twice at once, and the slower request was answered by a node
/// that is behind. It can't take the later deadline back.
async fn a_slower_answer_keeps_the_later_deadline(db: Db) {
	let rewards = rewards();
	let Gateway::Planted(chain) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let pool = unfunded(&db, "draft").await;
	let wallet = Address::from_bytes([21; 32]).to_string();
	let transaction = db.begin().await.expect("the first request's transaction");
	chain.set_time(2_000);
	prepare_funding(&transaction, &rewards, pool.creator, pool.action, &wallet)
		.await
		.expect("the first request");
	chain.set_time(1_000);
	let slower = prepare_funding(&db, &rewards, pool.creator, pool.action, &wallet);
	tokio::pin!(slower);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut slower)
			.await
			.is_err(),
		"the slower request waits while the first holds the pool"
	);
	transaction
		.commit()
		.await
		.expect("the first request commits");
	match slower.await {
		// The caller runs the whole request again.
		Err(RewardsError::Contended) => {
			prepare_funding(&db, &rewards, pool.creator, pool.action, &wallet).await
		}
		done => done,
	}
	.expect("the slower request");
	let row = pool_row(&db, pool.pool_id).await;
	assert_eq!(row.funding_open_before, Some(2_300));
}

/// One device finds that the funding lapsed while another asks the wallet again.
/// The new transaction can open the escrow, so the pool goes on waiting for it.
async fn a_check_that_saw_nothing_leaves_a_new_transaction(db: Db) {
	let rewards = rewards();
	let Gateway::Planted(chain) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let pool = unfunded(&db, "draft").await;
	let wallet = Address::from_bytes([23; 32]).to_string();
	chain.set_time(1_000);
	prepare_funding(&db, &rewards, pool.creator, pool.action, &wallet)
		.await
		.expect("the first transaction");
	chain.set_time(1_300);
	let transaction = db.begin().await.expect("the second one's transaction");
	prepare_funding(&transaction, &rewards, pool.creator, pool.action, &wallet)
		.await
		.expect("the second transaction");
	let check = confirm_funding(&db, &rewards, pool.creator, pool.action, "");
	tokio::pin!(check);
	assert!(
		tokio::time::timeout(StdDuration::from_millis(200), &mut check)
			.await
			.is_err(),
		"the check waits while the other request holds the pool"
	);
	transaction.commit().await.expect("the second one commits");
	assert!(matches!(check.await, Err(RewardsError::Contended)));
	let row = pool_row(&db, pool.pool_id).await;
	assert_eq!(row.status, "awaitingFunding");
	assert_eq!(row.creator_wallet, Some(wallet));
	assert_eq!(row.funding_open_before, Some(1_600));
}

/// Two wallets ask for one draft at once. One is given a transaction.
async fn two_wallets_are_not_both_asked(db: Db) {
	let rewards = rewards();
	let pool = unfunded(&db, "draft").await;
	let wallets = [[21; 32], [22; 32]].map(|bytes| Address::from_bytes(bytes).to_string());
	let (first, second) = tokio::join!(
		prepare_funding(&db, &rewards, pool.creator, pool.action, &wallets[0]),
		prepare_funding(&db, &rewards, pool.creator, pool.action, &wallets[1]),
	);
	let asked: Vec<_> = [first, second].into_iter().filter_map(Result::ok).collect();
	let [asked] = asked.as_slice() else {
		panic!("{} wallets were given a transaction", asked.len());
	};
	let row = pool_row(&db, pool.pool_id).await;
	assert_eq!(row.escrow_address.as_ref(), Some(&asked.escrow_address));
	assert_eq!(row.creator_wallet.as_ref(), Some(&asked.creator_wallet));
}

/// Makes it `pool`'s turn to be looked at, and no other's: the tests before
/// this one left theirs in the same database.
async fn only_due(db: &Db, pool: &Funded) {
	let now = Utc::now();
	RewardPoolRow::update()
		.set(|row| row.chain_looked_at, Some(now))
		.run(db)
		.await
		.expect("every other pool waits");
	let mut row = pool_row(db, pool.pool_id).await;
	row.chain_looked_at = None;
	row.updated_at = now - Duration::minutes(3);
	row.save(db).await.expect("the pool is due");
}

/// The creator ended the pool's escrow on chain an hour ago.
async fn ended_on_chain(db: &Db, rewards: &Rewards, pool: &Funded) -> DateTime<Utc> {
	let end = DateTime::from_timestamp(Utc::now().timestamp() - 3_600, 0).unwrap();
	let mut row = pool_row(db, pool.pool_id).await;
	row.expires_at = end;
	row.refund_after = end + Duration::days(3);
	open_on_chain(rewards, &row);
	end
}

/// When another operation commits, seen from a look at the same pool.
#[derive(Clone, Copy, Debug)]
enum Commits {
	/// The look waits for the pool, and reads the chain and the row afterwards.
	BeforeTheRead,
	/// The look has the chain's answer, and has stored nothing yet.
	AfterTheRead,
}

const COMMITS: [Commits; 2] = [Commits::BeforeTheRead, Commits::AfterTheRead];

/// Looks at the chain, and runs `operation` in a transaction of its own that
/// commits when `commits` says.
async fn look_around<T>(
	db: &Db,
	rewards: &Rewards,
	commits: Commits,
	operation: impl AsyncFnOnce(&Tx) -> T,
) -> T {
	let look = watch_escrows(db, rewards);
	tokio::pin!(look);
	let (answer, answered) = oneshot::channel();
	if matches!(commits, Commits::AfterTheRead) {
		let Gateway::Planted(chain) = &rewards.gateway else {
			panic!("the test gateway is planted");
		};
		let (read, has_read) = oneshot::channel();
		chain.before_next_answer(async move {
			read.send(()).expect("the test waits for the read");
			answered.await.expect("the operation commits");
		});
		tokio::select! {
			_ = &mut look => panic!("the look is over before anything else happened"),
			read = has_read => read.expect("the look reads the chain"),
		}
	}
	let transaction = db.begin().await.expect("the operation's transaction");
	let done = operation(&transaction).await;
	if matches!(commits, Commits::BeforeTheRead) {
		assert!(
			tokio::time::timeout(StdDuration::from_millis(200), &mut look)
				.await
				.is_err(),
			"the look waits while another operation holds the pool"
		);
	}
	transaction.commit().await.expect("the operation commits");
	// Nobody waits for this if the look hasn't read the chain.
	let _ = answer.send(());
	assert_eq!(look.await.expect("the look"), 1);
	done
}

/// An end found on chain keeps the index a reservation takes meanwhile.
async fn an_end_on_chain_waits_for_the_reservation(db: Db) {
	for commits in COMMITS {
		let rewards = rewards();
		let pool = funded(&db, 4, 4).await;
		let end = ended_on_chain(&db, &rewards, &pool).await;
		only_due(&db, &pool).await;
		look_around(&db, &rewards, commits, async |tx| {
			reserve_payout(
				tx,
				&rewards,
				pool.chain_pool_id,
				Uuid::new_v4(),
				Uuid::new_v4(),
				Utc::now(),
			)
			.await
			.expect("the reservation");
		})
		.await;
		let row = pool_row(&db, pool.pool_id).await;
		assert_eq!(
			(row.status.as_str(), row.payouts_reserved),
			("ended", 1),
			"{commits:?}"
		);
		assert_eq!(row.expires_at, end);
		assert_eq!(payouts(&db, pool.pool_id).await[0].status, "awaitingWallet");
	}
}

/// The creator ends or closes the reward in the app while the server looks.
/// What the app stored stays.
async fn a_look_leaves_what_the_creator_did_meanwhile(db: Db) {
	for commits in COMMITS {
		let rewards = rewards();
		let pool = funded(&db, 4, 4).await;
		let running = pool_row(&db, pool.pool_id).await;
		let end = ended_on_chain(&db, &rewards, &pool).await;
		only_due(&db, &pool).await;
		let plan = look_around(&db, &rewards, commits, async |tx| {
			// A node that is behind answers the app, so it stores another end than
			// the one the look has found.
			open_on_chain(&rewards, &running);
			let plan = end_early(tx, &rewards, pool.creator, pool.action)
				.await
				.expect("the end");
			ended_on_chain(&db, &rewards, &pool).await;
			plan
		})
		.await;
		assert!(plan.expires_at > end);
		let row = pool_row(&db, pool.pool_id).await;
		assert_eq!(row.status, "ended");
		assert_eq!(
			row.expires_at.timestamp_micros(),
			plan.expires_at.timestamp_micros(),
			"{commits:?}"
		);

		let rewards = self::rewards();
		closed_on_chain(&rewards);
		let pool = funded(&db, 4, 4).await;
		reserve(&db, &rewards, &pool, Uuid::new_v4(), Uuid::new_v4())
			.await
			.expect("the reservation");
		only_due(&db, &pool).await;
		let mut closed = look_around(&db, &rewards, commits, async |tx| {
			confirm_close(tx, &rewards, pool.creator, pool.action)
				.await
				.expect("the close");
			RewardPoolRow::get(tx, pool.pool_id)
				.await
				.expect("the closed pool")
		})
		.await;
		let mut row = pool_row(&db, pool.pool_id).await;
		assert_eq!(row.status, "closed", "{commits:?}");
		row.chain_looked_at = None;
		closed.chain_looked_at = None;
		assert!(row == closed, "the close is kept whole");
		assert_eq!(payouts(&db, pool.pool_id).await[0].status, "expired");
	}
}

/// The creator's app and the server find the same funding. The app's answer and
/// what was reserved since stay.
async fn a_look_keeps_the_funding_the_app_confirmed(db: Db) {
	for commits in COMMITS {
		let rewards = rewards();
		let pool = unfunded(&db, "awaitingFunding").await;
		open_on_chain(&rewards, &pool_row(&db, pool.pool_id).await);
		only_due(&db, &pool).await;
		look_around(&db, &rewards, commits, async |tx| {
			confirm_funding(tx, &rewards, pool.creator, pool.action, "app")
				.await
				.expect("the app's check");
			reserve_payout(
				tx,
				&rewards,
				pool.chain_pool_id,
				Uuid::new_v4(),
				Uuid::new_v4(),
				Utc::now(),
			)
			.await
			.expect("the reservation");
		})
		.await;
		let row = pool_row(&db, pool.pool_id).await;
		assert_eq!(
			(row.status.as_str(), row.payouts_reserved),
			("funded", 1),
			"{commits:?}"
		);
		assert_eq!(row.funding_signature.as_deref(), Some("app"));
	}
}

/// Two servers look at once.
async fn two_looks_store_one_answer(db: Db) {
	let rewards = rewards();
	let pool = funded(&db, 4, 4).await;
	let end = ended_on_chain(&db, &rewards, &pool).await;
	only_due(&db, &pool).await;
	let (first, second) = tokio::join!(watch_escrows(&db, &rewards), watch_escrows(&db, &rewards));
	first.expect("the first look");
	second.expect("the second look");
	let row = pool_row(&db, pool.pool_id).await;
	assert_eq!((row.status.as_str(), row.expires_at), ("ended", end));

	let pool = unfunded(&db, "awaitingFunding").await;
	open_on_chain(&rewards, &pool_row(&db, pool.pool_id).await);
	only_due(&db, &pool).await;
	let (first, second) = tokio::join!(watch_escrows(&db, &rewards), watch_escrows(&db, &rewards));
	first.expect("the first look");
	second.expect("the second look");
	assert_eq!(pool_row(&db, pool.pool_id).await.status, "funded");
}

/// How many pools of `ids` have had a turn since they were stored.
async fn looked_at(db: &Db, ids: &[Id<RewardPoolRow>]) -> usize {
	let mut looked_at = 0;
	for id in ids {
		looked_at += usize::from(pool_row(db, *id).await.chain_looked_at.is_some());
	}
	looked_at
}

/// A look costs a read for each pool, so one run has a limit. The pools that
/// have waited longest come first, and one that never gives a usable answer
/// waits its turn like the others.
#[tokio::test]
async fn every_pool_is_looked_at_in_turn() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let Gateway::Planted(chain) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let mut ids = Vec::new();
	for index in 0..60 {
		let pool = funded(&db, 4, 4).await;
		// The first five aren't there, too early for a close.
		if index >= 5 {
			open_on_chain(&rewards, &pool_row(&db, pool.pool_id).await);
		}
		ids.push(pool.pool_id);
	}
	chain.answer_only(Some(50));
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 50);
	assert_eq!(looked_at(&db, &ids).await, 50);
	chain.answer_only(Some(10));
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 10);
	assert_eq!(looked_at(&db, &ids).await, 60);
	// All of them had their turn a moment ago.
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 0);

	// The first is new, and the ten after it were looked at last.
	let now = Utc::now();
	for (index, id) in (0..).zip(&ids) {
		let mut row = pool_row(&db, *id).await;
		row.chain_looked_at = (index > 0).then(|| now - Duration::minutes(6 + index));
		row.save(&db).await.unwrap();
	}
	chain.answer_only(None);
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 50);
	for (index, id) in ids.iter().enumerate() {
		let looked = pool_row(&db, *id).await.chain_looked_at.unwrap();
		assert_eq!(looked >= now, !(1..=10).contains(&index), "{index}");
	}
	for id in &ids {
		assert_eq!(pool_row(&db, *id).await.status, "funded");
	}
}

/// One escrow can never be read. It stops the run each time its turn comes, and
/// the pools behind it still get theirs.
#[tokio::test]
async fn a_pool_that_cannot_be_read_does_not_hold_up_the_others() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let Gateway::Planted(chain) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let [unreadable, other] = [funded(&db, 4, 4).await, funded(&db, 4, 4).await];
	for (pool, minutes) in [(&unreadable, 20), (&other, 10)] {
		ended_on_chain(&db, &rewards, pool).await;
		let mut row = pool_row(&db, pool.pool_id).await;
		row.chain_looked_at = Some(Utc::now() - Duration::minutes(minutes));
		row.save(&db).await.unwrap();
	}
	let mut before = pool_row(&db, unreadable.pool_id).await;
	chain.never_answer(before.escrow_address.as_ref().unwrap().parse().unwrap());

	assert!(matches!(
		watch_escrows(&db, &rewards).await,
		Err(RewardsError::Unavailable)
	));
	assert_eq!(pool_row(&db, other.pool_id).await.status, "funded");
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	assert_eq!(pool_row(&db, other.pool_id).await.status, "ended");

	// Nothing else about the one that failed has changed.
	let after = pool_row(&db, unreadable.pool_id).await;
	assert!(after.chain_looked_at > before.chain_looked_at);
	before.chain_looked_at = after.chain_looked_at;
	assert!(after == before);
}

/// The endpoint goes down during a run. The rest is left for the next one,
/// which starts where this one stopped.
#[tokio::test]
async fn a_run_stops_when_the_chain_stops_answering() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	let Gateway::Planted(chain) = &rewards.gateway else {
		panic!("the test gateway is planted");
	};
	let mut ids = Vec::new();
	for _ in 0..5 {
		let pool = funded(&db, 4, 4).await;
		ended_on_chain(&db, &rewards, &pool).await;
		ids.push(pool.pool_id);
	}
	chain.answer_only(Some(3));
	assert!(matches!(
		watch_escrows(&db, &rewards).await,
		Err(RewardsError::Unavailable)
	));
	let ended = async || {
		let mut ended = 0;
		for id in &ids {
			ended += usize::from(pool_row(&db, *id).await.status == "ended");
		}
		ended
	};
	// The fourth had its turn, and nothing came of it.
	assert_eq!((looked_at(&db, &ids).await, ended().await), (4, 3));
	chain.answer_only(Some(1));
	assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
	assert_eq!((looked_at(&db, &ids).await, ended().await), (5, 4));
}

/// The creator ended the escrow with their own wallet, and then ends the reward
/// in the app before the server has looked. The escrow's end counts, also when
/// the stored one is later by less than the second the chain leaves out.
#[tokio::test]
async fn an_end_in_the_app_is_never_later_than_the_escrows_own() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	for later in [Duration::days(2), Duration::milliseconds(999)] {
		let pool = funded(&db, 4, 4).await;
		let end = ended_on_chain(&db, &rewards, &pool).await;
		let refund = end + Duration::days(3);
		set_dates(&db, &pool, "funded", end + later, refund + later).await;

		let plan = end_early(&db, &rewards, pool.creator, pool.action)
			.await
			.expect("the end");
		let row = pool_row(&db, pool.pool_id).await;
		assert_eq!(row.status, "ended");
		assert_eq!((row.expires_at, row.refund_after), (end, refund));
		assert_eq!((plan.expires_at, plan.refund_after), (end, refund));

		// It has ended there, so there is nothing to ask for again.
		assert!(matches!(
			end_early(&db, &rewards, pool.creator, pool.action).await,
			Err(RewardsError::Reward(RewardProblem::PoolEnded))
		));
		assert!(pool_row(&db, pool.pool_id).await == row);

		// Proof from between the two ends earns nothing.
		let proof = async |received_at| {
			let (attempt, account) = (Uuid::new_v4(), Uuid::new_v4());
			reserve_at(&db, &rewards, &pool, attempt, account, received_at).await
		};
		proof(end).await.expect("proof that arrived in time");
		assert!(matches!(
			proof(end + Duration::milliseconds(1)).await,
			Err(RewardsError::Reward(RewardProblem::PoolEnded))
		));
	}
}

/// What a test plants for a stored pool.
type OnChain = fn(&Rewards, RewardPoolRow);

/// Only the creator decides that their reward ends. An answer that doesn't say
/// when the escrow ended, or that it hasn't, ends it now.
#[tokio::test]
async fn an_answer_that_is_not_certain_does_not_stop_an_end() {
	let cases: [(&str, OnChain); 4] = [
		("it still runs", |rewards, row| open_on_chain(rewards, &row)),
		("it is missing, too early for a close", |_, _| {}),
		("it ended, with other terms", |rewards, mut row| {
			row.expires_at -= Duration::days(3);
			row.amount_per_payout += 1;
			open_on_chain(rewards, &row);
		}),
		("it ends later than it can", |rewards, mut row| {
			row.expires_at += Duration::seconds(1);
			open_on_chain(rewards, &row);
		}),
	];
	let db = testing::sqlite().await;
	for (what, on_chain) in cases {
		let rewards = rewards();
		let pool = funded(&db, 4, 4).await;
		on_chain(&rewards, pool_row(&db, pool.pool_id).await);
		let asked = Utc::now().timestamp_millis();
		let plan = end_early(&db, &rewards, pool.creator, pool.action)
			.await
			.expect(what);
		let answered = Utc::now().timestamp_millis();
		let row = pool_row(&db, pool.pool_id).await;
		assert_eq!(row.status, "ended", "{what}");
		let end = row.expires_at.timestamp_millis();
		assert!((asked..=answered).contains(&end), "{what}");
		assert_eq!(row.refund_after - row.expires_at, Duration::days(3));
		assert_eq!(plan.expires_at.timestamp_millis(), end, "{what}");
	}
}

/// The creator closed the escrow, so there is nothing to sign. The refusal
/// stores nothing, and the close can still be confirmed.
#[tokio::test]
async fn an_escrow_that_is_gone_is_closed_and_not_ended() {
	let db = testing::sqlite().await;
	let rewards = rewards();
	closed_on_chain(&rewards);
	let pool = funded(&db, 4, 4).await;
	let before = pool_row(&db, pool.pool_id).await;
	assert!(matches!(
		end_early(&db, &rewards, pool.creator, pool.action).await,
		Err(RewardsError::Reward(RewardProblem::EscrowClosed))
	));
	assert!(pool_row(&db, pool.pool_id).await == before);
	let closed = confirm_close(&db, &rewards, pool.creator, pool.action)
		.await
		.expect("the close");
	assert_eq!(closed.status, RewardPoolStatus::Closed);
}

#[tokio::test]
async fn separate_sqlite_connections_take_one_index_each() {
	let db = shared_file_database().await;
	linking_waits_for_the_uncommitted_reservation(&db).await;
	direct_calls_take_one_index_each(db.clone()).await;
	direct_retries_share_one_index(db.clone()).await;
	two_attempts_wait_for_each_other(db.clone()).await;
	a_retry_waits_for_the_stored_index(db.clone()).await;
	ending_waits_for_the_reservation(db.clone()).await;
	two_ends_store_one_window(db.clone()).await;
	closing_waits_for_the_reservation(db.clone()).await;
	closing_waits_for_the_release(db.clone()).await;
	a_second_check_keeps_the_reservation(db.clone()).await;
	a_slower_answer_keeps_the_later_deadline(db.clone()).await;
	a_check_that_saw_nothing_leaves_a_new_transaction(db.clone()).await;
	two_wallets_are_not_both_asked(db.clone()).await;
	an_end_on_chain_waits_for_the_reservation(db.clone()).await;
	a_look_leaves_what_the_creator_did_meanwhile(db.clone()).await;
	a_look_keeps_the_funding_the_app_confirmed(db.clone()).await;
	two_looks_store_one_answer(db.clone()).await;
	the_account_cap_holds_under_contention(db).await;
}

#[tokio::test]
async fn separate_postgres_connections_lock_the_pool_row() {
	let Some(db) = postgres().await else {
		return;
	};
	linking_waits_for_the_uncommitted_reservation(&db).await;
	direct_calls_take_one_index_each(db.clone()).await;
	direct_retries_share_one_index(db.clone()).await;
	two_attempts_wait_for_each_other(db.clone()).await;
	a_retry_waits_for_the_stored_index(db.clone()).await;
	ending_waits_for_the_reservation(db.clone()).await;
	two_ends_store_one_window(db.clone()).await;
	closing_waits_for_the_reservation(db.clone()).await;
	closing_waits_for_the_release(db.clone()).await;
	a_second_check_keeps_the_reservation(db.clone()).await;
	a_slower_answer_keeps_the_later_deadline(db.clone()).await;
	a_check_that_saw_nothing_leaves_a_new_transaction(db.clone()).await;
	two_wallets_are_not_both_asked(db.clone()).await;
	an_end_on_chain_waits_for_the_reservation(db.clone()).await;
	a_look_leaves_what_the_creator_did_meanwhile(db.clone()).await;
	a_look_keeps_the_funding_the_app_confirmed(db.clone()).await;
	two_looks_store_one_answer(db.clone()).await;
	the_account_cap_holds_under_contention(db).await;
}
