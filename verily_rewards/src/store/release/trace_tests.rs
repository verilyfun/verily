//! What a try does with the release that the one before it may have sent.

use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use solana_kit_core::crypto::Keypair;
use solana_kit_core::transaction::Transaction;

use super::tests::{claimed, owed_by, stored};
use super::*;
use crate::config::{
	DEVNET_GENESIS, DEVNET_USDC_MINT, ESCROW_PROGRAM_ID, RunMode, secrets_from_pairs,
};

const TOKEN_PROGRAM: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
/// The height after which every blockhash of this chain is dead.
const LAST_HEIGHT: u64 = 500;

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
		let context = |value: Value| json!({ "context": { "slot": 11 }, "value": value });
		Ok(match method {
			"getGenesisHash" => json!(DEVNET_GENESIS),
			"getAccountInfo" => context(
				self.accounts
					.iter()
					.find(|(address, _)| params[0] == json!(address))
					.map_or(Value::Null, |(_, account)| account.clone()),
			),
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
			"getBlockHeight" => json!(self.height),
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
		send(&db, &rewards, &claim).await,
		Err(RewardsError::Conflict("payoutClosed"))
	));
	let chain = chain.lock().unwrap();
	assert!(chain.calls.contains(&"getLatestBlockhash".to_owned()));
	assert!(chain.sent.is_empty());
}
