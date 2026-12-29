//! `CloseEscrow`: the creator gets back what is left, and both rents, once
//! nothing can still be paid.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use mollusk_svm::result::types::TransactionProgramResult;
use solana_account::Account;
use solana_instruction::AccountMeta;
use solana_instruction::Instruction;
use solana_program_error::ProgramError;
use solana_pubkey::Pubkey;
use verily_escrow::EscrowClosed;
use verily_escrow::EscrowError;
use verily_escrow::RELEASED_BITMAP_BYTES;

use crate::harness::CREATOR_FUNDS;
use crate::harness::CloseEscrow;
use crate::harness::DAY;
use crate::harness::DECIMALS;
use crate::harness::Harness;
use crate::harness::OPEN_WINDOW;
use crate::harness::START;
use crate::harness::TOKEN_2022_PROGRAM;
use crate::harness::ata;
use crate::harness::mint_account;
use crate::harness::token_account;

/// An opened escrow.
fn opened() -> Harness {
	let mut harness = Harness::new();
	harness.open();
	harness
}

/// Run `close` and require it to fail with `error`, leaving the escrow and
/// its vault in place.
#[track_caller]
fn assert_rejected(harness: &mut Harness, close: &CloseEscrow, error: impl Into<ProgramError>) {
	let vault = harness.token_amount(&harness.vault);
	let outcome = harness.process(&close.instruction());
	outcome.assert_err(error);
	assert_eq!(harness.token_amount(&harness.vault), vault);
	assert!(!harness.is_closed(&harness.escrow));
}

#[test]
fn closing_before_the_refund_time_with_payouts_owed_is_rejected() {
	let mut harness = opened();
	let recipient = harness.participant();
	harness.release(0, recipient);
	let refund_after = harness.terms.refund_after();
	for now in [START, harness.terms.expires_at, refund_after - 1] {
		harness.set_time(now);
		let close = harness.close_escrow();
		assert_rejected(&mut harness, &close, EscrowError::EscrowStillOpen);
	}
}

#[test]
fn closing_from_the_refund_time_returns_the_tokens_and_both_rents() {
	let mut harness = opened();
	let recipient = harness.participant();
	harness.release(0, recipient);
	harness.release(9, recipient);
	let terms = harness.terms;
	let remaining = terms.budget() - 2 * terms.amount_per_payout;
	let rent = harness.lamports(&harness.escrow) + harness.lamports(&harness.vault);
	let creator_lamports = harness.lamports(&harness.creator);

	harness.set_time(terms.refund_after());
	let outcome = harness.process(&harness.close_escrow().instruction());
	outcome.assert_ok();
	eprintln!("CloseEscrow: {} CU", outcome.result.compute_units_consumed);

	assert_eq!(
		harness.token_amount(&harness.creator_token),
		CREATOR_FUNDS - 2 * terms.amount_per_payout
	);
	assert_eq!(harness.lamports(&harness.creator), creator_lamports + rent);
	assert!(
		harness.is_closed(&harness.escrow),
		"the escrow is closed and zeroed"
	);
	assert!(harness.is_closed(&harness.vault), "the vault is closed");

	let record = outcome.event();
	let event = EscrowClosed::try_from_bytes(&record).expect("an EscrowClosed record");
	assert_eq!(event.escrow, harness.escrow);
	assert_eq!(event.pool_id, terms.pool_id);
	assert_eq!(event.refunded(), remaining);
	assert_eq!(event.released_count(), 2);
	let mut released = [0u8; RELEASED_BITMAP_BYTES];
	released[0] = 0b0000_0001;
	released[1] = 0b0000_0010;
	assert_eq!(event.released, released);
}

#[test]
fn closing_after_every_payout_is_released_needs_no_wait() {
	let mut harness = opened();
	let recipient = harness.participant();
	for index in 0..harness.terms.max_payouts {
		harness.release(index, recipient);
	}
	let rent = harness.lamports(&harness.escrow) + harness.lamports(&harness.vault);
	let creator_lamports = harness.lamports(&harness.creator);
	let outcome = harness.process(&harness.close_escrow().instruction());
	outcome.assert_ok();
	assert_eq!(harness.lamports(&harness.creator), creator_lamports + rent);
	assert!(harness.is_closed(&harness.escrow));
	assert!(harness.is_closed(&harness.vault));
	let record = outcome.event();
	let event = EscrowClosed::try_from_bytes(&record).expect("an EscrowClosed record");
	assert_eq!(event.refunded(), 0);
	assert_eq!(event.released_count(), harness.terms.max_payouts);
}

#[test]
fn an_unpaid_escrow_refunds_its_whole_budget_and_extra_deposits() {
	let mut harness = opened();
	// Tokens anyone sent to the vault go back to the creator too.
	let mut vault = harness.account(&harness.vault).expect("vault exists");
	let donated = 5;
	let budget = harness.terms.budget();
	vault.data[64..72].copy_from_slice(&(budget + donated).to_le_bytes());
	harness.set_account(harness.vault, vault);
	harness.set_time(harness.terms.refund_after() + 30 * DAY);
	let outcome = harness.process(&harness.close_escrow().instruction());
	outcome.assert_ok();
	assert_eq!(
		harness.token_amount(&harness.creator_token),
		CREATOR_FUNDS + donated
	);
	let record = outcome.event();
	let event = EscrowClosed::try_from_bytes(&record).expect("an EscrowClosed record");
	assert_eq!(event.refunded(), budget + donated);
	assert_eq!(event.released_count(), 0);
}

#[test]
fn a_closed_escrow_pays_nothing_more_and_can_be_opened_again() {
	let mut harness = opened();
	let recipient = harness.participant();
	harness.set_time(harness.terms.refund_after());
	harness
		.process(&harness.close_escrow().instruction())
		.assert_ok();
	harness
		.process(&harness.release_payout(0, recipient).instruction())
		.assert_err(ProgramError::InvalidAccountOwner);
	// The same creator and pool can fund a fresh escrow later; its bitmap
	// starts empty, so the server never reuses a pool id across escrows.
	let mut open = harness.open_escrow();
	open.terms.expires_at = harness.terms.refund_after() + 7 * DAY;
	open.terms.open_before = harness.terms.refund_after() + OPEN_WINDOW;
	harness.process(&open.instruction()).assert_ok();
	assert_eq!(harness.escrow_state().released_count, 0);
}

#[test]
fn the_creator_must_sign() {
	let mut harness = opened();
	harness.set_time(harness.terms.refund_after());
	let mut close = harness.close_escrow();
	close.creator_signs = false;
	assert_rejected(&mut harness, &close, ProgramError::MissingRequiredSignature);
}

#[test]
fn only_the_creator_can_close() {
	let mut harness = opened();
	harness.set_time(harness.terms.refund_after());
	let stranger = Pubkey::new_unique();
	for signer in [harness.arbiter, stranger] {
		let mut close = harness.close_escrow();
		close.creator = signer;
		close.creator_token = ata(&signer, &harness.mint);
		harness.set_account(
			close.creator_token,
			token_account(&harness.mint, &signer, 0),
		);
		assert_rejected(&mut harness, &close, EscrowError::NotCreator);
	}
}

#[test]
fn the_refund_account_must_hold_the_escrows_mint() {
	let mut harness = opened();
	harness.set_time(harness.terms.refund_after());
	let other_mint = Pubkey::new_unique();
	harness.set_account(other_mint, mint_account(DECIMALS, 1_000));
	let mut close = harness.close_escrow();
	close.creator_token = ata(&harness.creator, &other_mint);
	harness.set_account(
		close.creator_token,
		token_account(&other_mint, &harness.creator, 0),
	);
	assert_rejected(&mut harness, &close, EscrowError::MintMismatch);
}

#[test]
fn the_mint_must_be_the_escrows() {
	let mut harness = opened();
	harness.set_time(harness.terms.refund_after());
	let other_mint = Pubkey::new_unique();
	harness.set_account(other_mint, mint_account(DECIMALS, 1_000));
	let mut close = harness.close_escrow();
	close.mint = other_mint;
	assert_rejected(&mut harness, &close, EscrowError::MintMismatch);
}

#[test]
fn the_vault_must_be_the_escrows() {
	let mut harness = opened();
	harness.set_time(harness.terms.refund_after());
	let decoy = Pubkey::new_unique();
	harness.set_account(decoy, token_account(&harness.mint, &harness.escrow, 0));
	let mut close = harness.close_escrow();
	close.vault = decoy;
	assert_rejected(&mut harness, &close, EscrowError::VaultMismatch);
}

#[test]
fn only_the_spl_token_program_is_accepted() {
	let mut harness = opened();
	harness.set_time(harness.terms.refund_after());
	for token_program in [TOKEN_2022_PROGRAM, Pubkey::new_unique()] {
		let mut close = harness.close_escrow();
		close.token_program = token_program;
		assert_rejected(&mut harness, &close, ProgramError::InvalidAccountData);
	}
}

/// The transaction `verily_rewards` builds for a creator's wallet, whole. Its
/// own tests pin that it still builds exactly this, for these addresses.
const SERVER_TRANSACTION: &str = include_str!("close_transaction.b64");
pub const SERVER_CREATOR: Pubkey = Pubkey::new_from_array([3; 32]);
pub const SERVER_MINT: Pubkey =
	Pubkey::from_str_const("4zMMC9srt5Ri5X14GAgXhaHii3GnPAEERYPJgZJDncDU");
pub const SERVER_POOL_ID: [u8; 16] = [7; 16];

/// Reads the front of a serialized transaction.
struct Wire<'a>(&'a [u8]);

impl<'a> Wire<'a> {
	fn take(&mut self, count: usize) -> &'a [u8] {
		let (taken, rest) = self.0.split_at(count);
		self.0 = rest;
		taken
	}

	fn byte(&mut self) -> usize {
		usize::from(self.take(1)[0])
	}

	/// A compact length. Everything in this transaction is short enough for
	/// one byte.
	fn length(&mut self) -> usize {
		let length = self.byte();
		assert!(length < 0x80, "a one-byte length");
		length
	}
}

/// The instructions of a v0 transaction, and the accounts that have to sign
/// it. Mollusk checks no signature, so the server's tests say which are there.
pub fn decode_transaction(base64: &str) -> (Vec<Pubkey>, Vec<Instruction>) {
	let bytes = BASE64.decode(base64.trim_end()).expect("base64");
	let mut wire = Wire(&bytes);
	let signatures = wire.length();
	wire.take(64 * signatures);
	assert_eq!(wire.byte(), 0x80, "a v0 message");
	let signers = wire.byte();
	let readonly_signers = wire.byte();
	let readonly_others = wire.byte();
	assert_eq!(signatures, signers);
	let count = wire.length();
	let accounts: Vec<Pubkey> = (0..count)
		.map(|_| Pubkey::try_from(wire.take(32)).expect("32 bytes"))
		.collect();
	wire.take(32); // the blockhash
	let instructions = (0..wire.length())
		.map(|_| {
			let program = accounts[wire.byte()];
			let metas = (0..wire.length())
				.map(|_| {
					let index = wire.byte();
					let writable = if index < signers {
						index < signers - readonly_signers
					} else {
						index < count - readonly_others
					};
					AccountMeta {
						pubkey: accounts[index],
						is_signer: index < signers,
						is_writable: writable,
					}
				})
				.collect();
			let length = wire.length();
			Instruction::new_with_bytes(program, wire.take(length), metas)
		})
		.collect();
	assert_eq!(wire.length(), 0, "no lookup tables");
	assert!(wire.0.is_empty(), "nothing follows the message");
	(accounts[..signers].to_vec(), instructions)
}

/// The escrow the server's transaction closes, with three payouts sent.
fn opened_for_the_server() -> (Harness, u64) {
	let mut harness = Harness::with_addresses(SERVER_CREATOR, SERVER_MINT, SERVER_POOL_ID);
	harness.open();
	let recipient = harness.participant();
	for index in [0, 1, 4] {
		harness.release(index, recipient);
	}
	let left = harness.terms.budget() - 3 * harness.terms.amount_per_payout;
	assert_eq!(harness.token_amount(&harness.vault), left);
	(harness, left)
}

#[test]
fn the_servers_transaction_returns_the_whole_remainder_to_the_creator() {
	let (signers, instructions) = decode_transaction(SERVER_TRANSACTION);
	assert_eq!(signers, [SERVER_CREATOR], "only the creator signs");
	for token_account_closed in [false, true] {
		let (mut harness, left) = opened_for_the_server();
		if token_account_closed {
			harness.set_account(harness.creator_token, Account::default());
		}
		let had = if token_account_closed {
			0
		} else {
			harness.token_amount(&harness.creator_token)
		};

		// One second early the program refuses all of it.
		harness.set_time(harness.terms.refund_after() - 1);
		let (result, logs) = harness.process_transaction(&instructions);
		assert_eq!(
			result.program_result,
			TransactionProgramResult::Failure(1, EscrowError::EscrowStillOpen.into()),
			"{}",
			logs.join("\n")
		);
		assert_eq!(harness.token_amount(&harness.vault), left);

		harness.set_time(harness.terms.refund_after());
		let (result, logs) = harness.process_transaction(&instructions);
		assert_eq!(
			result.program_result,
			TransactionProgramResult::Success,
			"{}",
			logs.join("\n")
		);
		assert_eq!(harness.token_amount(&harness.creator_token), had + left);
		assert!(harness.is_closed(&harness.escrow));
		assert!(harness.is_closed(&harness.vault));
	}
}

#[test]
fn the_server_knows_when_the_program_closes() {
	let (_, instructions) = decode_transaction(SERVER_TRANSACTION);
	for (released, seconds, closes) in include!("close_rule.rs") {
		let mut harness = Harness::with_addresses(SERVER_CREATOR, SERVER_MINT, SERVER_POOL_ID);
		harness.terms.max_payouts = 2;
		harness.open();
		harness
			.process(&harness.end_early().instruction())
			.assert_ok();
		let recipient = harness.participant();
		for index in 0..released {
			harness.release(index, recipient);
		}
		harness.set_time(START + seconds);
		let (result, logs) = harness.process_transaction(&instructions);
		assert_eq!(
			result.program_result,
			if closes {
				TransactionProgramResult::Success
			} else {
				TransactionProgramResult::Failure(1, EscrowError::EscrowStillOpen.into())
			},
			"{released} released, {seconds} seconds after the end; logs:\n{}",
			logs.join("\n")
		);
	}
}

#[test]
fn the_servers_transaction_pays_nobody_else() {
	let (_, instructions) = decode_transaction(SERVER_TRANSACTION);
	let (mut harness, left) = opened_for_the_server();
	harness.set_time(harness.terms.refund_after());
	// The creator gave their token account away. The program alone would pay
	// into it: it checks only the mint.
	let stranger = Pubkey::new_unique();
	harness.set_account(
		harness.creator_token,
		token_account(&harness.mint, &stranger, 0),
	);
	let (result, _) = harness.process_transaction(&instructions);
	assert!(matches!(
		result.program_result,
		TransactionProgramResult::Failure(0, _)
	));
	assert_eq!(harness.token_amount(&harness.vault), left);
	assert_eq!(harness.token_amount(&harness.creator_token), 0);

	harness.process(&instructions[1]).assert_ok();
	assert_eq!(harness.token_amount(&harness.creator_token), left);
}

/// The same for an escrow that holds another token, which the server ends and
/// closes when it doesn't match its reward.
const SERVER_OTHER_MINT_TRANSACTION: &str = include_str!("close_other_mint_transaction.b64");
const OTHER_MINT: Pubkey = Pubkey::new_from_array([9; 32]);

#[test]
fn the_servers_transactions_return_another_token_too() {
	let (_, end) = decode_transaction(include_str!("end_early_transaction.b64"));
	let (signers, close) = decode_transaction(SERVER_OTHER_MINT_TRANSACTION);
	assert_eq!(signers, [SERVER_CREATOR], "only the creator signs");
	let mut harness = Harness::with_addresses(SERVER_CREATOR, OTHER_MINT, SERVER_POOL_ID);
	harness.set_account(OTHER_MINT, mint_account(9, CREATOR_FUNDS));
	harness.open();
	// The wallet gave up its token account since.
	harness.set_account(harness.creator_token, Account::default());

	harness.set_time(START + DAY);
	let (result, logs) = harness.process_transaction(&end);
	assert_eq!(
		result.program_result,
		TransactionProgramResult::Success,
		"{}",
		logs.join("\n")
	);
	let refund_after = harness.escrow_state().refund_after;
	assert!(refund_after < harness.terms.refund_after());

	harness.set_time(refund_after - 1);
	let (result, _) = harness.process_transaction(&close);
	assert_eq!(
		result.program_result,
		TransactionProgramResult::Failure(1, EscrowError::EscrowStillOpen.into())
	);
	harness.set_time(refund_after);
	let (result, logs) = harness.process_transaction(&close);
	assert_eq!(
		result.program_result,
		TransactionProgramResult::Success,
		"{}",
		logs.join("\n")
	);
	assert_eq!(
		harness.token_amount(&harness.creator_token),
		harness.terms.budget()
	);
	assert!(harness.is_closed(&harness.escrow));
	assert!(harness.is_closed(&harness.vault));
}
