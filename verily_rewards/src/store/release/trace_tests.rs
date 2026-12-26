//! What a try does with the release that the one before it may have sent.

use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use leptoskit_db::{Statement, Value as DbValue};
use serde_json::{Value, json};
use solana_kit_core::crypto::Keypair;
use solana_kit_core::transaction::Transaction;

use super::super::{Settlement, settle_pool, watch_escrows};
use super::tests::{claimed, owed_by, stored};
use super::*;
use crate::config::{
	DEVNET_GENESIS, DEVNET_USDC_MINT, ESCROW_PROGRAM_ID, RunMode, secrets_from_pairs,
};

const TOKEN_PROGRAM: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
/// The height after which every blockhash of this chain is dead.
const LAST_HEIGHT: u64 = 500;
/// The slot that is final.
const SLOT: u64 = 900;

/// How the endpoint answers a transaction.
#[derive(Clone, Copy, Default)]
enum Send {
	/// It says that it failed, and doesn't say whether it sent it.
	#[default]
	Unclear,
	/// Its simulation failed, so it sent nothing.
	Refused,
	Accepted,
}

#[derive(Default)]
struct Chain {
	/// The escrow, which shows no release, and its vault.
	accounts: Vec<(String, Value)>,
	send: Send,
	/// Whether what was sent is in a confirmed block.
	landed: bool,
	height: u64,
	/// How far the node that has the signatures lags behind the one that
	/// knows the height.
	lag: u64,
	/// The clock beside the accounts, or the host's.
	unix_time: Option<i64>,
	down: bool,
	/// Signatures of what the endpoint was asked to send.
	sent: Vec<String>,
	calls: Vec<String>,
}

fn account(owner: &str, executable: bool, data: &[u8]) -> Value {
	json!({
		"executable": executable,
		"lamports": 1,
		"owner": owner,
		"rentEpoch": 0,
		"space": data.len(),
		"data": [STANDARD.encode(data), "base64"],
	})
}

impl Chain {
	fn answer(&mut self, request: &Value) -> Result<Value, Value> {
		let method = request["method"].as_str().unwrap();
		let params = &request["params"];
		self.calls.push(method.to_owned());
		let slot = SLOT - self.lag;
		let context = |value: Value| json!({ "context": { "slot": slot }, "value": value });
		let found = |address: &Value| {
			self.accounts
				.iter()
				.find(|(known, _)| address == known)
				.map_or(Value::Null, |(_, account)| account.clone())
		};
		Ok(match method {
			"getGenesisHash" => json!(DEVNET_GENESIS),
			"getAccountInfo" => context(found(&params[0])),
			"getMultipleAccounts" => {
				let [escrow, vault, clock] = params[0].as_array().unwrap().as_slice() else {
					panic!("an escrow is read with its vault and the clock");
				};
				assert_eq!(clock, "SysvarC1ock11111111111111111111111111111111");
				let mut time = [0; 40];
				let now = self.unix_time.unwrap_or_else(|| Utc::now().timestamp());
				time[32..].copy_from_slice(&now.to_le_bytes());
				let clock = account("Sysvar1111111111111111111111111111111111111", false, &time);
				context(json!([found(escrow), found(vault), clock]))
			}
			"getLatestBlockhash" => {
				// A new one each time, so no two transactions are the same.
				let byte = u8::try_from(self.sent.len()).unwrap() + 1;
				context(json!({
					"blockhash": Address::from_bytes([byte; 32]).to_string(),
					"lastValidBlockHeight": LAST_HEIGHT,
				}))
			}
			"sendTransaction" => {
				let wire = STANDARD.decode(params[0].as_str().unwrap()).unwrap();
				let sent = Transaction::decode(&wire).unwrap();
				let signature = sent.signatures()[0].unwrap().to_string();
				self.sent.push(signature.clone());
				match self.send {
					Send::Accepted => json!(signature),
					Send::Unclear => return Err(json!({ "code": -32005, "message": "behind" })),
					Send::Refused => {
						return Err(json!({
							"code": -32002,
							"message": "Transaction simulation failed",
							"data": { "err": "InsufficientFundsForFee", "logs": [] },
						}));
					}
				}
			}
			"getSignatureStatuses" => context(json!([self.landed.then(|| {
				json!({
					"slot": 11,
					"confirmations": 1,
					"err": null,
					"status": { "Ok": null },
					"confirmationStatus": "confirmed",
				})
			})])),
			"getEpochInfo" => json!({
				"absoluteSlot": SLOT,
				"blockHeight": self.height,
				"epoch": 1,
				"slotIndex": 0,
				"slotsInEpoch": 432_000,
				"transactionCount": null,
			}),
			other => panic!("unexpected call to {other}"),
		})
	}
}

/// Rewards on a devnet that `chain` answers for, and a payout that its escrow
/// can pay.
async fn on(db: &Db, chain: &Arc<Mutex<Chain>>) -> (Rewards, RewardPayoutRow) {
	let mut mint = [0; 82];
	mint[44] = 6;
	mint[45] = 1;
	chain.lock().unwrap().accounts = vec![
		(
			ESCROW_PROGRAM_ID.to_owned(),
			account("BPFLoaderUpgradeab1e11111111111111111111111", true, &[0]),
		),
		(
			DEVNET_USDC_MINT.to_owned(),
			account(TOKEN_PROGRAM, false, &mint),
		),
	];
	let shared = chain.clone();
	let endpoint = crate::stub::serve(move |_, body| {
		let request: Value = serde_json::from_str(body).unwrap();
		let mut chain = shared.lock().unwrap();
		if chain.down {
			return (503, "{}".to_owned());
		}
		let mut answer = json!({ "jsonrpc": "2.0", "id": request["id"] });
		match chain.answer(&request) {
			Ok(result) => answer["result"] = result,
			Err(error) => answer["error"] = error,
		}
		(200, answer.to_string())
	});
	let key = Keypair::from_seed(&[7; 32]);
	let mut bytes = vec![7_u8; 32];
	bytes.extend_from_slice(key.address().as_bytes());
	let secrets = secrets_from_pairs([
		("VERILY_REWARD_ESCROW_MODE", "solana"),
		("VERILY_REWARD_CLUSTER", "devnet"),
		("VERILY_REWARD_SOLANA_RPC_URL", &*endpoint),
		("VERILY_REWARD_ARBITER_ADDRESS", &key.address().to_string()),
		(
			"VERILY_REWARD_ARBITER_KEYPAIR",
			&serde_json::to_string(&bytes).unwrap(),
		),
		("VERILY_REWARD_REVIEW_THRESHOLD_ATOMS", "1000"),
	]);
	let rewards = Rewards::from_secrets(&secrets, RunMode::Test).unwrap();
	let Gateway::Solana(solana) = &rewards.gateway else {
		panic!("rewards are on Solana");
	};
	solana.verify_identity().await.unwrap();
	let payout = owed_by(db, &rewards).await;
	let accounts = open_escrow(db, &rewards).await;
	let mut chain = chain.lock().unwrap();
	chain.accounts.extend(accounts);
	chain.calls.clear();
	(rewards, payout)
}

/// The accounts of the pool's escrow as they are right after it was opened.
async fn open_escrow(db: &Db, rewards: &Rewards) -> [(String, Value); 2] {
	let mut pool = RewardPoolRow::query().one(db).await.unwrap();
	let creator = Address::from_bytes([3; 32]);
	let program = rewards.program_id();
	let (escrow, bump) =
		decide::escrow_address(&program, &creator, pool.chain_pool_id.as_bytes()).unwrap();
	pool.creator_wallet = Some(creator.to_string());
	pool.escrow_address = Some(escrow.to_string());
	pool.save(db).await.unwrap();
	let expected = expected_from_pool(rewards, &pool).unwrap();
	let vault = crate::chain::associated_token_address(escrow, expected.mint).unwrap();
	let data = decide::encode_escrow(&decide::DecodedEscrow {
		creator,
		arbiter: expected.arbiter,
		mint: expected.mint,
		vault,
		pool_id: expected.pool_id,
		amount_per_payout: expected.amount_per_payout,
		max_payouts: expected.max_payouts,
		released_count: 0,
		expires_at: expected.expires_at,
		refund_delay: expected.refund_delay,
		refund_after: expected.refund_after,
		bump,
		released: [0; 256],
	});
	let mut tokens = vec![0; decide::TOKEN_ACCOUNT_LEN];
	tokens[..32].copy_from_slice(expected.mint.as_bytes());
	tokens[32..64].copy_from_slice(escrow.as_bytes());
	tokens[64..72].copy_from_slice(&2_000_u64.to_le_bytes());
	tokens[108] = 1;
	[
		(
			escrow.to_string(),
			account(&program.to_string(), false, &data),
		),
		(vault.to_string(), account(TOKEN_PROGRAM, false, &tokens)),
	]
}

async fn tried(db: &Db, rewards: &Rewards, payout: &RewardPayoutRow) -> ReleaseOutcome {
	release_payout(db, rewards, payout.id.uuid())
		.await
		.unwrap()
		.outcome
}

#[tokio::test]
async fn a_payment_whose_answer_was_lost_is_found_and_never_made_again() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain {
		height: LAST_HEIGHT + 1,
		..Chain::default()
	}));
	let (rewards, payout) = on(&db, &chain).await;
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		failed(ReleaseCode::BlockhashExpired, true)
	);
	let sent = chain.lock().unwrap().sent.clone();
	assert_eq!(sent.len(), 1);
	let row = stored(&db, &payout).await;
	assert_eq!(row.sent_signature.as_ref(), Some(&sent[0]));
	assert_eq!(row.sent_last_valid_height, Some(500));
	assert_eq!(row.release_signature, None);

	// It paid after all. The creator then closed the escrow and opened the same
	// one again, so nothing in it shows that this index was paid.
	{
		let mut chain = chain.lock().unwrap();
		chain.landed = true;
		chain.send = Send::Accepted;
		chain.calls.clear();
	}
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		ReleaseOutcome::Released {
			signature: sent[0].clone()
		}
	);
	assert_eq!(chain.lock().unwrap().calls, ["getSignatureStatuses"]);
	let row = stored(&db, &payout).await;
	assert_eq!(row.status, "released");
	assert_eq!(row.release_signature.as_ref(), Some(&sent[0]));
	let pool = RewardPoolRow::query().one(&db).await.unwrap();
	assert_eq!(pool.payouts_released, 1);
}

#[tokio::test]
async fn nothing_else_is_sent_while_the_last_release_may_still_land() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain {
		height: LAST_HEIGHT + 1,
		..Chain::default()
	}));
	let (rewards, payout) = on(&db, &chain).await;
	tried(&db, &rewards, &payout).await;
	let first = stored(&db, &payout).await.sent_signature;

	chain.lock().unwrap().height = LAST_HEIGHT;
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		failed(ReleaseCode::ReleaseUnconfirmed, true)
	);
	// Without an answer, it may have paid too.
	chain.lock().unwrap().down = true;
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		failed(ReleaseCode::RpcUnavailable, true)
	);
	assert_eq!(stored(&db, &payout).await.sent_signature, first);
	assert_eq!(chain.lock().unwrap().sent.len(), 1);

	// It never landed, and now it can't any more.
	{
		let mut chain = chain.lock().unwrap();
		chain.down = false;
		chain.height = LAST_HEIGHT + 1;
	}
	tried(&db, &rewards, &payout).await;
	let sent = chain.lock().unwrap().sent.clone();
	assert_eq!(sent.len(), 2);
	assert_ne!(sent[0], sent[1]);
	assert_eq!(
		stored(&db, &payout).await.sent_signature.as_ref(),
		Some(&sent[1])
	);
}

#[tokio::test]
async fn a_release_that_was_refused_leaves_nothing_to_wait_for() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain {
		send: Send::Refused,
		..Chain::default()
	}));
	let (rewards, payout) = on(&db, &chain).await;
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		failed(ReleaseCode::FeePayerUnderfunded, true)
	);
	let row = stored(&db, &payout).await;
	assert_eq!(
		(row.sent_signature, row.sent_last_valid_height),
		(None, None)
	);

	{
		let mut chain = chain.lock().unwrap();
		chain.send = Send::Accepted;
		chain.landed = true;
	}
	assert!(matches!(
		tried(&db, &rewards, &payout).await,
		ReleaseOutcome::Released { .. }
	));
	assert_eq!(chain.lock().unwrap().sent.len(), 2);
}

#[tokio::test]
async fn nothing_is_sent_before_its_signature_is_stored() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain::default()));
	let (rewards, payout) = on(&db, &chain).await;
	let claim = claimed(&db, &rewards, &payout).await;
	// The pool ended meanwhile, so this try may no longer write to the payout.
	let mut row = stored(&db, &payout).await;
	row.status = "expired".to_owned();
	row.save(&db).await.unwrap();
	assert!(matches!(
		send(&db, &rewards, &OpenGate, &claim).await,
		Err(RewardsError::Conflict("payoutClosed"))
	));
	let chain = chain.lock().unwrap();
	assert!(chain.calls.contains(&"getLatestBlockhash".to_owned()));
	assert!(chain.sent.is_empty());
}

/// Keeps every payout back, as staff may.
struct Shut;

impl PayoutGate for Shut {
	async fn keeps(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, DbError> {
		Ok(true)
	}

	async fn proof_accepted(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, RewardsError> {
		unreachable!("it is kept back before")
	}
}

/// Lets a payout be claimed, and answers what `later` says right before it is
/// sent: whether staff keep it back, and whether its review still counts.
struct Changes {
	asked: std::sync::atomic::AtomicUsize,
	later: (bool, bool),
}

impl PayoutGate for Changes {
	async fn keeps(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, DbError> {
		let first = self
			.asked
			.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
			== 0;
		Ok(!first && self.later.0)
	}

	async fn proof_accepted(&self, _: &Tx, _: &RewardPayoutRow) -> Result<bool, RewardsError> {
		let claiming = self.asked.load(std::sync::atomic::Ordering::Relaxed) == 1;
		Ok(claiming || self.later.1)
	}
}

/// Stores that a reviewer accepted the payout, with what the backend knows
/// about reviewers.
async fn accepted_by_a_reviewer(db: &Db, payout: &RewardPayoutRow) {
	let reviewer = Uuid::new_v4();
	let at = Utc::now();
	for sql in [
		"CREATE TABLE auth_accounts (id BLOB, disabled_at INTEGER)",
		"CREATE TABLE account_closures (account_id BLOB)",
		"CREATE TABLE reviewers (id BLOB, account_id BLOB, granted_at INTEGER)",
	] {
		db.execute(Statement::new(sql, Vec::new())).await.unwrap();
	}
	for (sql, args) in [
		(
			"INSERT INTO auth_accounts (id) VALUES (?1)",
			vec![DbValue::Uuid(reviewer)],
		),
		(
			"INSERT INTO reviewers (id, account_id, granted_at) VALUES (?1, ?1, ?2)",
			vec![DbValue::Uuid(reviewer), DbValue::Timestamp(at)],
		),
	] {
		db.execute(Statement::new(sql, args)).await.unwrap();
	}
	let mut row = stored(db, payout).await;
	row.person_accepted_by = Some(reviewer);
	row.person_accepted_at = Some(at);
	row.save(db).await.unwrap();
}

/// Solana may take minutes to answer, which is long enough for a decision.
#[tokio::test]
async fn a_payout_that_is_held_after_its_claim_is_not_sent() {
	for (later, sent) in [((true, true), 0), ((false, false), 0), ((false, true), 1)] {
		let db = leptoskit_db::testing::sqlite().await;
		let chain = Arc::new(Mutex::new(Chain::default()));
		let (mut rewards, payout) = on(&db, &chain).await;
		// So that every payout counts as a large one.
		rewards.review_threshold_atoms = 1;
		accepted_by_a_reviewer(&db, &payout).await;
		let gate = Changes {
			asked: 0.into(),
			later,
		};
		let tried = release_due_payout(&db, &rewards, &gate, payout.id.uuid()).await;
		assert_eq!(chain.lock().unwrap().sent.len(), sent, "{later:?}");
		let row = stored(&db, &payout).await;
		assert_eq!(row.sent_signature.is_some(), sent == 1);
		if sent == 0 {
			assert!(matches!(tried, Err(RewardsError::Conflict("payoutKept"))));
			assert_eq!(row.status, "releasing");
			assert!(row.release_due_at.unwrap() > Utc::now());
		}
	}
}

/// Loses the answer to a first release, then holds the payout as `status` and
/// makes it due.
async fn lost_and_held(
	db: &Db,
	chain: &Arc<Mutex<Chain>>,
	status: &str,
) -> (Rewards, RewardPayoutRow) {
	chain.lock().unwrap().height = LAST_HEIGHT + 1;
	let (rewards, payout) = on(db, chain).await;
	tried(db, &rewards, &payout).await;
	let mut row = stored(db, &payout).await;
	row.status = status.to_owned();
	row.release_due_at = None;
	row.save(db).await.unwrap();
	(rewards, row)
}

#[tokio::test]
async fn a_payment_is_found_whatever_holds_the_payout_by_then() {
	// For a reviewer or by staff.
	for status in ["heldForReview", "releasing"] {
		let db = leptoskit_db::testing::sqlite().await;
		let chain = Arc::new(Mutex::new(Chain::default()));
		let (rewards, payout) = lost_and_held(&db, &chain, status).await;
		chain.lock().unwrap().landed = true;
		let report = release_due_payout(&db, &rewards, &Shut, payout.id.uuid())
			.await
			.unwrap();
		let signature = payout.sent_signature.unwrap();
		assert_eq!(report.outcome, ReleaseOutcome::Released { signature });
		assert_eq!(report.payout.status, RewardPayoutStatus::Released);
	}
}

#[tokio::test]
async fn a_held_payout_stays_held_and_is_not_sent_while_its_last_release_is_looked_for() {
	for status in ["heldForReview", "releasing"] {
		let db = leptoskit_db::testing::sqlite().await;
		let chain = Arc::new(Mutex::new(Chain::default()));
		let (rewards, payout) = lost_and_held(&db, &chain, status).await;
		chain.lock().unwrap().height = LAST_HEIGHT;
		let report = release_due_payout(&db, &rewards, &Shut, payout.id.uuid())
			.await
			.unwrap();
		assert_eq!(
			report.outcome,
			failed(ReleaseCode::ReleaseUnconfirmed, true)
		);
		let mut row = stored(&db, &payout).await;
		assert_eq!(row.status, status);
		assert_eq!(row.sent_signature, payout.sent_signature);
		assert!(row.release_due_at.unwrap() > Utc::now());

		// Once it can't land any more, the payout only waits for the people.
		row.release_due_at = None;
		row.save(&db).await.unwrap();
		chain.lock().unwrap().height = LAST_HEIGHT + 1;
		let kept = release_due_payout(&db, &rewards, &Shut, payout.id.uuid()).await;
		assert!(matches!(kept, Err(RewardsError::Conflict("payoutKept"))));
		let kept = stored(&db, &payout).await;
		assert_eq!(kept.status, status);
		assert_eq!(
			(kept.sent_signature, kept.sent_last_valid_height),
			(None, None)
		);
		// Counts never go back, so a late answer can't pass for a newer one.
		assert_eq!(kept.release_tries, row.release_tries + 1);
		assert_eq!(chain.lock().unwrap().sent.len(), 1);
	}
}

#[tokio::test]
async fn nobody_else_gets_a_payout_that_is_sent_again_after_a_failure() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain::default()));
	let (rewards, payout) = lost_and_held(&db, &chain, "failed").await;
	assert!(payout.last_error_code.is_some());
	let looked = db
		.transaction(async |tx| claim(tx, &rewards, &OpenGate, payout.id.uuid(), Timing::Now).await)
		.await
		.unwrap();
	let Claimed::Look(owed) = looked else {
		panic!("the earlier release comes first");
	};
	let next = db
		.transaction(async |tx| claim_after(tx, &rewards, &OpenGate, &owed).await)
		.await
		.unwrap();
	assert!(matches!(next, Claimed::Send(_)));
	let row = stored(&db, &payout).await;
	assert_eq!(row.release_tries, payout.release_tries + 1);
	assert_eq!(row.last_error_code, None);
	let other = release_payout(&db, &rewards, payout.id.uuid()).await;
	assert!(matches!(
		other,
		Err(RewardsError::Conflict("payoutInFlight"))
	));
}

#[tokio::test]
async fn a_node_that_lags_behind_cannot_say_that_a_release_never_landed() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain::default()));
	let (rewards, payout) = lost_and_held(&db, &chain, "releasing").await;
	chain.lock().unwrap().lag = 1;
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		failed(ReleaseCode::ReleaseUnconfirmed, true)
	);
	let row = stored(&db, &payout).await;
	assert_eq!(row.sent_signature, payout.sent_signature);
	assert_eq!(chain.lock().unwrap().sent.len(), 1);
}

/// Moves the pool past its refund date.
async fn past_the_refund_date(db: &Db) {
	let mut pool = RewardPoolRow::query().one(db).await.unwrap();
	pool.refund_after = Utc::now() - Duration::seconds(1);
	pool.save(db).await.unwrap();
}

#[tokio::test]
async fn a_payment_is_found_after_the_refund_date_and_none_is_made() {
	// `expired` is what the pool's end leaves when it can't know better.
	for (status, pool_status) in [
		("releasing", "funded"),
		("heldForReview", "ended"),
		("releasing", "closed"),
		("expired", "closed"),
	] {
		for landed in [true, false] {
			let db = leptoskit_db::testing::sqlite().await;
			let chain = Arc::new(Mutex::new(Chain::default()));
			let (rewards, payout) = lost_and_held(&db, &chain, status).await;
			past_the_refund_date(&db).await;
			let mut pool = RewardPoolRow::query().one(&db).await.unwrap();
			pool.status = pool_status.to_owned();
			pool.save(&db).await.unwrap();

			// It may still land, so nothing changes yet.
			chain.lock().unwrap().height = LAST_HEIGHT;
			let report = release_due_payout(&db, &rewards, &Shut, payout.id.uuid())
				.await
				.unwrap();
			assert_eq!(
				report.outcome,
				failed(ReleaseCode::ReleaseUnconfirmed, true)
			);
			assert_eq!(name(&report.payout.status), status);

			{
				let mut chain = chain.lock().unwrap();
				chain.height = LAST_HEIGHT + 1;
				chain.landed = landed;
			}
			let outcome = tried(&db, &rewards, &payout).await;
			let row = stored(&db, &payout).await;
			let pool = RewardPoolRow::query().one(&db).await.unwrap();
			if landed {
				assert_eq!(row.status, "released");
				assert_eq!(row.release_signature, payout.sent_signature);
				assert_eq!(pool.payouts_released, 1);
			} else {
				assert_eq!(outcome, failed(ReleaseCode::RefundWindowReached, false));
				assert_eq!(row.status, "expired");
				assert_eq!((row.sent_signature, row.release_due_at), (None, None));
				assert_eq!(pool.payouts_released, 0);
				// Nothing is left to look for.
				let again = release_payout(&db, &rewards, payout.id.uuid()).await;
				assert!(matches!(again, Err(RewardsError::Conflict("payoutClosed"))));
			}
			assert_eq!(chain.lock().unwrap().sent.len(), 1);
		}
	}
}

#[tokio::test]
async fn a_close_leaves_a_signed_release_to_be_looked_for() {
	for landed in [true, false] {
		let db = leptoskit_db::testing::sqlite().await;
		let chain = Arc::new(Mutex::new(Chain::default()));
		let (rewards, payout) = lost_and_held(&db, &chain, "failed").await;
		let mut row = stored(&db, &payout).await;
		row.release_due_at = Some(Utc::now() + REPAIR_WAIT);
		row.save(&db).await.unwrap();

		// The creator closed the escrow without asking the server first.
		let pool = RewardPoolRow::query().one(&db).await.unwrap();
		settle_pool(&db, &pool, Settlement::Closed).await.unwrap();
		let row = stored(&db, &payout).await;
		assert_eq!((&*row.status, row.release_due_at), ("failed", None));
		assert_eq!(row.sent_signature, payout.sent_signature);

		chain.lock().unwrap().landed = landed;
		let report = release_due_payout(&db, &rewards, &Shut, payout.id.uuid())
			.await
			.unwrap();
		let pool = RewardPoolRow::query().one(&db).await.unwrap();
		assert_eq!(pool.status, "closed");
		assert_eq!(pool.payouts_released, i64::from(landed));
		assert_eq!(
			report.payout.status,
			if landed {
				RewardPayoutStatus::Released
			} else {
				RewardPayoutStatus::Expired
			}
		);
		assert_eq!(chain.lock().unwrap().sent.len(), 1);
	}
}

/// The creator closes the escrow after a release was signed, and never comes
/// back. The server ends the reward by itself, and still finds the payment.
#[tokio::test]
async fn a_reward_that_ended_without_its_escrow_leaves_a_signed_release_to_be_looked_for() {
	for landed in [true, false] {
		let db = leptoskit_db::testing::sqlite().await;
		let chain = Arc::new(Mutex::new(Chain::default()));
		let (rewards, payout) = lost_and_held(&db, &chain, "failed").await;
		let mut pool = RewardPoolRow::query().one(&db).await.unwrap();
		pool.funded_at = Some(Utc::now());
		pool.save(&db).await.unwrap();
		{
			let mut chain = chain.lock().unwrap();
			chain.accounts.clear();
			chain.unix_time = Some((Utc::now() + Duration::days(400)).timestamp());
			chain.landed = landed;
		}
		assert_eq!(watch_escrows(&db, &rewards).await.unwrap(), 1);
		let pool = RewardPoolRow::query().one(&db).await.unwrap();
		assert_eq!((&*pool.status, pool.payouts_released), ("ended", 0));
		let row = stored(&db, &payout).await;
		assert_eq!(format!("{row:?}"), format!("{payout:?}"));

		let report = release_due_payout(&db, &rewards, &OpenGate, payout.id.uuid())
			.await
			.unwrap();
		let paid = if landed {
			RewardPayoutStatus::Released
		} else {
			RewardPayoutStatus::Expired
		};
		assert_eq!(report.payout.status, paid);
		let pool = RewardPoolRow::query().one(&db).await.unwrap();
		assert_eq!(pool.payouts_released, i64::from(landed));
		assert_eq!(
			chain.lock().unwrap().sent.len(),
			1,
			"nothing was sent again"
		);
	}
}

#[tokio::test]
async fn a_close_leaves_a_try_that_is_under_way_alone() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain::default()));
	let (rewards, payout) = lost_and_held(&db, &chain, "releasing").await;
	let looked = db
		.transaction(async |tx| claim(tx, &rewards, &OpenGate, payout.id.uuid(), Timing::Now).await)
		.await
		.unwrap();
	assert!(matches!(looked, Claimed::Look(_)));
	let claimed = stored(&db, &payout).await;
	let pool = RewardPoolRow::query().one(&db).await.unwrap();
	settle_pool(&db, &pool, Settlement::Closed).await.unwrap();
	let row = stored(&db, &payout).await;
	assert!(in_try(&row, &claimed));
	assert_eq!(row.release_due_at, claimed.release_due_at);
}

#[tokio::test]
async fn an_escrow_counts_as_closed_only_when_it_can_have_been() {
	let funded_at = Utc::now() - Duration::days(1);
	let before = Utc::now().timestamp();
	let refund = (funded_at + Duration::days(400)).timestamp();
	// Until the refund date the program closes only an escrow that has paid
	// every index. It still owes this one, even if every index is reserved.
	for (all_reserved, unix_time, for_good) in [
		(true, before, false),
		(false, before, false),
		(true, refund, true),
		(false, refund, true),
	] {
		let db = leptoskit_db::testing::sqlite().await;
		let chain = Arc::new(Mutex::new(Chain::default()));
		let (rewards, payout) = on(&db, &chain).await;
		let mut pool = RewardPoolRow::query().one(&db).await.unwrap();
		pool.funded_at = Some(funded_at);
		pool.payouts_reserved = if all_reserved { pool.max_payouts } else { 1 };
		assert!(all_reserved || pool.max_payouts > 1);
		pool.save(&db).await.unwrap();
		{
			let mut chain = chain.lock().unwrap();
			chain.accounts.clear();
			chain.unix_time = Some(unix_time);
		}
		assert_eq!(
			tried(&db, &rewards, &payout).await,
			failed(ReleaseCode::EscrowClosed, !for_good),
			"{all_reserved} {unix_time}"
		);
		assert!(chain.lock().unwrap().sent.is_empty());
	}
}

#[tokio::test]
async fn a_release_is_not_looked_for_on_another_network() {
	let db = leptoskit_db::testing::sqlite().await;
	let chain = Arc::new(Mutex::new(Chain::default()));
	let (rewards, payout) = lost_and_held(&db, &chain, "releasing").await;
	let mut pool = RewardPoolRow::query().one(&db).await.unwrap();
	pool.cluster = "mainnet".to_owned();
	pool.save(&db).await.unwrap();
	chain.lock().unwrap().calls.clear();
	assert_eq!(
		tried(&db, &rewards, &payout).await,
		failed(ReleaseCode::EscrowMismatch, false)
	);
	assert!(chain.lock().unwrap().calls.is_empty());
	assert_eq!(
		stored(&db, &payout).await.sent_signature,
		payout.sent_signature
	);
}
