//! What a release reports for each way a node can answer it.

use std::future::Ready;
use std::sync::Mutex;

use serde_json::{Value, json};
use solana_kit_client::{Reply, Request, TransportError};
use solana_kit_core::crypto::Keypair;

use super::*;
use crate::custody::{CustodySigner, LocalKeypairSigner};

const BLOCKHASH: &str = "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG";
/// The height after which the scripted blockhash is dead.
const LAST_HEIGHT: u64 = 500;
/// The slot that is final when the node tells its height.
const EXPIRED_SLOT: u64 = 900;

fn program() -> Address {
	Address::from_bytes([9; 32])
}

/// How the node answers `sendTransaction`.
enum Send {
	Accepted,
	/// The simulation failed with this error and these logs.
	Refused(Value, Vec<String>),
	/// A JSON-RPC error that is no failed simulation.
	Broken,
}

/// A node that answers one release.
struct Node {
	send: Send,
	/// Answers to `getSignatureStatuses` in order. The last one repeats.
	statuses: Mutex<Vec<Value>>,
	/// The answer when the whole history is searched.
	history: Value,
	/// The slot that the node with the history has reached.
	history_slot: u64,
	height: u64,
	/// Logs of the landed transaction.
	logs: Option<Vec<String>>,
	sent: Mutex<usize>,
}

impl Default for Node {
	fn default() -> Self {
		Self {
			send: Send::Accepted,
			statuses: Mutex::new(vec![Value::Null]),
			history: Value::Null,
			history_slot: EXPIRED_SLOT,
			height: LAST_HEIGHT,
			logs: None,
			sent: Mutex::new(0),
		}
	}
}

impl Node {
	fn answer(&self, method: &str, params: &Value) -> Result<Value, Value> {
		let context = |value: Value| json!({ "context": { "slot": 11 }, "value": value });
		Ok(match method {
			"getLatestBlockhash" => context(json!({
				"blockhash": BLOCKHASH,
				"lastValidBlockHeight": LAST_HEIGHT,
			})),
			"sendTransaction" => {
				*self.sent.lock().unwrap() += 1;
				match &self.send {
					Send::Accepted => {
						let wire = STANDARD.decode(params[0].as_str().unwrap()).unwrap();
						let sent = Transaction::decode(&wire).unwrap();
						json!(sent.signatures()[0].unwrap().to_string())
					}
					Send::Refused(err, logs) => {
						return Err(json!({
							"code": -32002,
							"message": "Transaction simulation failed",
							"data": {
								"accounts": null,
								"err": err,
								"logs": logs,
								"unitsConsumed": 3_000,
							},
						}));
					}
					Send::Broken => return Err(json!({ "code": -32005, "message": "behind" })),
				}
			}
			"getSignatureStatuses" if params[1]["searchTransactionHistory"] == json!(true) => {
				json!({ "context": { "slot": self.history_slot }, "value": [self.history] })
			}
			"getSignatureStatuses" => {
				let mut statuses = self.statuses.lock().unwrap();
				let next = if statuses.len() > 1 {
					statuses.remove(0)
				} else {
					statuses[0].clone()
				};
				context(json!([next]))
			}
			"getEpochInfo" => {
				assert_eq!(params[0]["commitment"], "finalized");
				json!({
					"absoluteSlot": EXPIRED_SLOT,
					"blockHeight": self.height,
					"epoch": 1,
					"slotIndex": 0,
					"slotsInEpoch": 432_000,
					"transactionCount": null,
				})
			}
			"getTransaction" => self.logs.as_ref().map_or(Value::Null, |logs| {
				json!({
					"slot": 11,
					"blockTime": null,
					"transaction": ["AA==", "base64"],
					"version": 0,
					"meta": {
						"err": "AccountInUse",
						"status": { "Err": "AccountInUse" },
						"fee": 10_000,
						"preBalances": [],
						"postBalances": [],
						"logMessages": logs,
					},
				})
			}),
			other => panic!("unexpected call to {other}"),
		})
	}
}

impl Transport for &Node {
	type Exchange<'a>
		= Ready<Result<Reply, TransportError>>
	where
		Self: 'a;

	fn exchange(&self, request: Request) -> Self::Exchange<'_> {
		let call: Value = serde_json::from_slice(&request.body).unwrap();
		let answer = match self.answer(call["method"].as_str().unwrap(), &call["params"]) {
			Ok(result) => json!({ "jsonrpc": "2.0", "id": call["id"], "result": result }),
			Err(error) => json!({ "jsonrpc": "2.0", "id": call["id"], "error": error }),
		};
		std::future::ready(Ok(Reply {
			status: 200,
			body: answer.to_string().into_bytes(),
		}))
	}
}

async fn submission(node: &Node) -> Submission {
	let signer = |seed| {
		CustodySigner::Local(LocalKeypairSigner::from_keypair(Keypair::from_seed(
			&[seed; 32],
		)))
	};
	let client = Client::new(node, solana_kit_client::Limits::default());
	let signed = sign_release(
		&client,
		program(),
		Address::from_bytes([5; 32]),
		Address::from_bytes([6; 32]),
		Address::from_bytes([7; 32]),
		Keypair::from_seed(&[33; 32]).address(),
		0,
		&PayoutSigners::new(signer(11), signer(22)),
	)
	.await
	.unwrap_or_else(|outcome| panic!("not signed: {outcome:?}"));
	assert_eq!(*node.sent.lock().unwrap(), 0, "signing sends nothing");
	submit_and_confirm_release(
		&client,
		program(),
		&signed,
		Duration::from_millis(40),
		Duration::from_millis(5),
	)
	.await
}

/// How a release that was sent went.
async fn release(node: &Node) -> ReleaseOutcome {
	match submission(node).await {
		Submission::Sent(outcome) => outcome,
		Submission::Refused(outcome) => panic!("it was sent: {outcome:?}"),
	}
}

fn landed(err: &Value) -> Value {
	json!({
		"slot": 11,
		"confirmations": 1,
		"err": err,
		"status": if err.is_null() { json!({ "Ok": null }) } else { json!({ "Err": err }) },
		"confirmationStatus": "confirmed",
	})
}

/// Logs in which each of `programs` failed, the innermost first.
fn failing(programs: &[Address]) -> Vec<String> {
	let mut logs = vec![
		format!("Program {} invoke [1]", program()),
		// A program can print whatever it likes, but only behind this prefix.
		format!("Program log: Program {SYSTEM_PROGRAM} failed: custom program error: 0x1"),
	];
	logs.extend(
		programs
			.iter()
			.map(|id| format!("Program {id} failed: custom program error: 0x1")),
	);
	logs
}

fn custom(instruction: u8, code: u32) -> Value {
	json!({ "InstructionError": [instruction, { "Custom": code }] })
}

/// Each failure a node can report, and what the payout stores for it.
fn failures() -> Vec<(Value, Vec<String>, ReleaseCode, bool)> {
	let escrow = || failing(&[program()]);
	let token = || failing(&[TOKEN_PROGRAM, program()]);
	vec![
		(custom(1, 1), escrow(), ReleaseCode::ArbiterMismatch, false),
		(custom(1, 2), escrow(), ReleaseCode::EscrowMismatch, false),
		(custom(1, 3), escrow(), ReleaseCode::EscrowMismatch, false),
		(
			custom(1, 10),
			escrow(),
			ReleaseCode::PayoutIndexOutOfRange,
			false,
		),
		(
			custom(1, 11),
			escrow(),
			ReleaseCode::ReleasePendingFinality,
			true,
		),
		(
			custom(1, 12),
			escrow(),
			ReleaseCode::RefundWindowReached,
			false,
		),
		(
			custom(1, 14),
			escrow(),
			ReleaseCode::InvalidRecipient,
			false,
		),
		(custom(1, 0), escrow(), ReleaseCode::ReleaseRejected, false),
		// The same codes mean something else when the token program raised them.
		(custom(1, 1), token(), ReleaseCode::VaultUnderfunded, false),
		(
			custom(1, 17),
			token(),
			ReleaseCode::TokenAccountFrozen,
			false,
		),
		(
			custom(1, 3),
			token(),
			ReleaseCode::TokenTransferFailed,
			false,
		),
		// And nothing at all when the logs don't say who did.
		(custom(1, 1), Vec::new(), ReleaseCode::ReleaseRejected, true),
		(
			json!({ "InstructionError": [1, "InvalidAccountData"] }),
			escrow(),
			ReleaseCode::ReleaseRejected,
			false,
		),
		// The instruction that makes the recipient's token account.
		(
			custom(0, 1),
			failing(&[SYSTEM_PROGRAM, ASSOCIATED_TOKEN_PROGRAM]),
			ReleaseCode::FeePayerUnderfunded,
			true,
		),
		(
			custom(0, 17),
			failing(&[TOKEN_PROGRAM, ASSOCIATED_TOKEN_PROGRAM]),
			ReleaseCode::RecipientAccountFailed,
			true,
		),
		(
			json!({ "InstructionError": [0, "InvalidAccountOwner"] }),
			failing(&[ASSOCIATED_TOKEN_PROGRAM]),
			ReleaseCode::RecipientAccountFailed,
			true,
		),
		// The transaction as a whole.
		(
			json!("BlockhashNotFound"),
			Vec::new(),
			ReleaseCode::BlockhashExpired,
			true,
		),
		(
			json!("AccountNotFound"),
			Vec::new(),
			ReleaseCode::FeePayerUnderfunded,
			true,
		),
		(
			json!("InsufficientFundsForFee"),
			Vec::new(),
			ReleaseCode::FeePayerUnderfunded,
			true,
		),
		(
			json!({ "InsufficientFundsForRent": { "account_index": 0 } }),
			Vec::new(),
			ReleaseCode::FeePayerUnderfunded,
			true,
		),
		(
			json!("ClusterMaintenance"),
			Vec::new(),
			ReleaseCode::ReleaseRejected,
			true,
		),
		// A failure newer than this client.
		(
			json!({ "InstructionError": [1, "SomethingNew"] }),
			escrow(),
			ReleaseCode::ReleaseRejected,
			true,
		),
	]
}

#[tokio::test]
async fn a_failed_simulation_names_its_reason_and_sends_nothing_more() {
	for (err, logs, code, retryable) in failures() {
		let node = Node {
			send: Send::Refused(err.clone(), logs),
			// Asking for the signature would only wait for a transaction that
			// was never sent.
			statuses: Mutex::new(vec![landed(&Value::Null)]),
			..Node::default()
		};
		assert_eq!(
			submission(&node).await,
			Submission::Refused(failed(code, retryable)),
			"{err}"
		);
		assert_eq!(*node.sent.lock().unwrap(), 1);
	}
}

#[tokio::test]
async fn a_failure_that_landed_names_the_same_reason_from_its_logs() {
	for (err, logs, code, retryable) in failures() {
		let node = Node {
			statuses: Mutex::new(vec![Value::Null, landed(&err)]),
			logs: Some(logs),
			..Node::default()
		};
		assert_eq!(release(&node).await, failed(code, retryable), "{err}");
	}
	let without_logs = Node {
		statuses: Mutex::new(vec![landed(&custom(1, 17))]),
		..Node::default()
	};
	assert_eq!(
		release(&without_logs).await,
		failed(ReleaseCode::ReleaseRejected, true)
	);
}

#[tokio::test]
async fn a_failure_counts_only_once_its_block_is_confirmed() {
	let processed = |err: &Value| {
		let mut status = landed(err);
		status["confirmationStatus"] = json!("processed");
		status["confirmations"] = json!(0);
		status
	};
	// The block was dropped, and the transaction went through in another one.
	let dropped = Node {
		statuses: Mutex::new(vec![processed(&custom(1, 12)), landed(&Value::Null)]),
		..Node::default()
	};
	assert!(matches!(
		release(&dropped).await,
		ReleaseOutcome::Released { .. }
	));
	let undecided = Node {
		statuses: Mutex::new(vec![processed(&custom(1, 12))]),
		logs: Some(failing(&[program()])),
		..Node::default()
	};
	assert_eq!(
		release(&undecided).await,
		failed(ReleaseCode::ReleaseUnconfirmed, true)
	);
}

#[tokio::test]
async fn an_unclear_answer_to_the_send_leaves_the_signature_to_decide() {
	for send in [
		Send::Broken,
		Send::Refused(json!("AlreadyProcessed"), Vec::new()),
	] {
		let node = Node {
			send,
			statuses: Mutex::new(vec![Value::Null, landed(&Value::Null)]),
			..Node::default()
		};
		assert!(matches!(
			release(&node).await,
			ReleaseOutcome::Released { .. }
		));
	}
}

#[tokio::test]
async fn a_release_that_is_not_seen_is_unconfirmed_until_it_can_no_longer_land() {
	assert_eq!(
		release(&Node::default()).await,
		failed(ReleaseCode::ReleaseUnconfirmed, true)
	);
	let expired = Node {
		height: LAST_HEIGHT + 1,
		..Node::default()
	};
	assert_eq!(
		release(&expired).await,
		failed(ReleaseCode::BlockhashExpired, true)
	);
	let landed_late = Node {
		height: LAST_HEIGHT + 1,
		history: landed(&Value::Null),
		..Node::default()
	};
	assert!(matches!(
		release(&landed_late).await,
		ReleaseOutcome::Released { .. }
	));
	let failed_late = Node {
		height: LAST_HEIGHT + 1,
		history: landed(&custom(1, 12)),
		logs: Some(failing(&[program()])),
		..Node::default()
	};
	assert_eq!(
		release(&failed_late).await,
		failed(ReleaseCode::RefundWindowReached, false)
	);
}

#[tokio::test]
async fn a_later_try_finds_out_what_became_of_a_release() {
	let trace = ReleaseTrace {
		signature: Signature::from_bytes([8; 64]),
		last_valid_block_height: LAST_HEIGHT,
	};
	let find = async |node: Node| {
		find_release(
			&Client::new(&node, solana_kit_client::Limits::default()),
			trace,
		)
		.await
	};
	let mut processed = landed(&Value::Null);
	processed["confirmationStatus"] = json!("processed");
	for (status, found) in [
		(landed(&Value::Null), EarlierRelease::Paid),
		(processed, EarlierRelease::Pending),
		(landed(&custom(1, 12)), EarlierRelease::Dead),
		// Not seen, and it may still be on its way.
		(Value::Null, EarlierRelease::Pending),
	] {
		let node = Node {
			statuses: Mutex::new(vec![status.clone()]),
			..Node::default()
		};
		assert_eq!(find(node).await, Ok(found), "{status}");
	}
	// The recent statuses no longer have it, but the history does.
	for (history, found) in [
		(landed(&Value::Null), EarlierRelease::Paid),
		(landed(&custom(1, 12)), EarlierRelease::Dead),
		(Value::Null, EarlierRelease::Dead),
	] {
		let node = Node {
			height: LAST_HEIGHT + 1,
			history: history.clone(),
			..Node::default()
		};
		assert_eq!(find(node).await, Ok(found), "{history}");
	}
	// A node that hasn't reached the slot of the expiry may only be behind.
	let behind = Node {
		height: LAST_HEIGHT + 1,
		history_slot: EXPIRED_SLOT - 1,
		..Node::default()
	};
	assert_eq!(find(behind).await, Ok(EarlierRelease::Pending));
}
