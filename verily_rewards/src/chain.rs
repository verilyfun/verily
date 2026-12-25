//! Solana reads through `solana_kit_client`.
//!
//! There is no second RPC stack. Account, genesis, and token reads use the
//! kit's typed methods. Failures become stable codes and drop provider text.

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use solana_kit_associated_token_account::{
	AssociatedTokenInstruction, AssociatedTokenSeeds, CreateAccounts,
	PROGRAM as ASSOCIATED_TOKEN_PROGRAM, SYSTEM_PROGRAM, TOKEN_PROGRAM,
};
use solana_kit_client::methods::accounts::{
	AccountConfig, AccountData, AccountEncoding, MultipleAccounts,
};
use solana_kit_client::methods::history::{ConfirmationStatus, HistoricalCommitment};
use solana_kit_client::methods::node::{GenesisHash, GetEpochInfo};
use solana_kit_client::methods::submission::{
	InstructionFailure, KnownTransactionFailure, SendConfig, SendTransaction, SignatureStatuses,
	SignedWire, StatusesConfig, TransactionFailure, WireEncoding,
};
use solana_kit_client::methods::transaction_results::{
	Transaction as FindTransaction, TransactionEncoding, TransactionReadConfig,
};
use solana_kit_client::methods::{AccountInfo, Commitment, LatestBlockhash, ReadConfig};
use solana_kit_client::{Client, Presence, Transport};
use solana_kit_core::accounts::MaybeAccount;
use solana_kit_core::codecs::{Decoder, Limits};
use solana_kit_core::sysvars::{CLOCK_ADDRESS, CLOCK_SIZE, Clock, OWNER_ADDRESS, SysvarCodec};
use solana_kit_core::transaction::{Lifetime, Message, Transaction, Version};
use solana_kit_core::{AccountMeta, AccountRole, Address, Hash, Instruction, Signature};

use crate::custody::PayoutSigners;
use crate::decide::{
	self, ReleaseCode, ReleaseOutcome, confirmed_release_signature, mint_is_classic_usdc,
};
use crate::gateway::{EscrowSnapshot, RawAccount};

/// Instruction discriminator for `EscrowInstruction::OpenEscrow` in `programs/verily_escrow`.
pub const OPEN_ESCROW_DISCRIMINATOR: u8 = 0;

/// Instruction discriminator for `EscrowInstruction::ReleasePayout` in `programs/verily_escrow`.
pub const RELEASE_PAYOUT_DISCRIMINATOR: u8 = 1;

/// Instruction discriminator for `EscrowInstruction::EndEarly` in `programs/verily_escrow`.
pub const END_EARLY_DISCRIMINATOR: u8 = 2;

/// Instruction discriminator for `EscrowInstruction::CloseEscrow` in `programs/verily_escrow`.
pub const CLOSE_ESCROW_DISCRIMINATOR: u8 = 3;

/// How many blocks a blockhash is accepted for after its own.
pub const BLOCKHASH_LIFETIME: u64 = 150;

/// A recent blockhash and the height after which a transaction using it can no
/// longer land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecentBlockhash {
	/// The blockhash placed in the signed message.
	pub blockhash: Hash,
	/// The local expiry height. It is not part of the signed wire.
	pub last_valid_block_height: u64,
}

/// The terms `OpenEscrow` publishes, packed after its discriminator.
///
/// The program decodes exactly these bytes; the server never lets a client
/// choose them, they come from the reward pool row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenEscrowTerms {
	/// The server's reward pool id; the escrow's second PDA seed.
	pub pool_id: [u8; 16],
	/// The only key that can release payouts.
	pub arbiter: Address,
	/// Token atoms per verified completion.
	pub amount_per_payout: u64,
	/// Payout indexes to fund.
	pub max_payouts: u16,
	/// Unix seconds after which no new completions are paid.
	pub expires_at: i64,
	/// Seconds from the expiry until the refund window opens.
	pub refund_delay: u32,
}

impl OpenEscrowTerms {
	/// The instruction data: discriminator, pool id, arbiter, then the packed
	/// little-endian terms.
	#[must_use]
	pub fn encode(self) -> Vec<u8> {
		let mut data = Vec::with_capacity(71);
		data.push(OPEN_ESCROW_DISCRIMINATOR);
		data.extend_from_slice(&self.pool_id);
		data.extend_from_slice(self.arbiter.as_bytes());
		data.extend_from_slice(&self.amount_per_payout.to_le_bytes());
		data.extend_from_slice(&self.max_payouts.to_le_bytes());
		data.extend_from_slice(&self.expires_at.to_le_bytes());
		data.extend_from_slice(&self.refund_delay.to_le_bytes());
		data
	}
}

/// Why a creator transaction was not built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreatorTransactionFailure {
	/// The compiled message needs a signature the creator's wallet cannot give.
	UnexpectedSigner,
	/// The instructions did not compile into a v0 packet.
	Uncompilable,
}

/// The associated token account for `owner` and `mint` under the classic SPL
/// Token program. `None` when the address does not exist off the ed25519
/// curve.
#[must_use]
pub fn associated_token_address(owner: Address, mint: Address) -> Option<Address> {
	AssociatedTokenSeeds {
		owner,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.ok()
	.map(|derived| derived.address())
}

/// Builds the exact `OpenEscrow` instruction for `programs/verily_escrow`.
///
/// The account list is the program's declaration order: creator, escrow,
/// vault, creator token account, mint, SPL Token, associated token account
/// program, and the system program.
#[must_use]
pub fn build_open_escrow_instruction(
	program: Address,
	creator: Address,
	escrow: Address,
	vault: Address,
	creator_token: Address,
	mint: Address,
	terms: OpenEscrowTerms,
) -> Instruction {
	Instruction {
		program_address: program,
		accounts: vec![
			AccountMeta {
				address: creator,
				role: AccountRole::WritableSigner,
			},
			AccountMeta {
				address: escrow,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: vault,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: creator_token,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: mint,
				role: AccountRole::Readonly,
			},
			AccountMeta {
				address: TOKEN_PROGRAM,
				role: AccountRole::Readonly,
			},
			AccountMeta {
				address: ASSOCIATED_TOKEN_PROGRAM,
				role: AccountRole::Readonly,
			},
			AccountMeta {
				address: SYSTEM_PROGRAM,
				role: AccountRole::Readonly,
			},
		],
		data: terms.encode(),
	}
}

/// Builds the exact `EndEarly` instruction for `programs/verily_escrow`.
#[must_use]
pub fn build_end_early_instruction(
	program: Address,
	creator: Address,
	escrow: Address,
) -> Instruction {
	Instruction {
		program_address: program,
		accounts: vec![
			AccountMeta {
				address: creator,
				role: AccountRole::ReadonlySigner,
			},
			AccountMeta {
				address: escrow,
				role: AccountRole::Writable,
			},
		],
		data: vec![END_EARLY_DISCRIMINATOR],
	}
}

/// Builds `CloseEscrow` for `programs/verily_escrow`, and before it the
/// creation of the token account it pays into.
///
/// The creator may have closed the account they paid from, and the program
/// needs one. It also checks only that account's mint, and pays it the whole
/// vault, so the address is derived here from the creator's own wallet, and
/// the creation fails if the account there is no longer theirs.
///
/// The account list is the program's declaration order. `None` when an address
/// does not derive or an instruction does not fit the kit's limits.
#[must_use]
pub fn build_close_escrow_instructions(
	program: Address,
	creator: Address,
	escrow: Address,
	vault: Address,
	mint: Address,
) -> Option<[Instruction; 2]> {
	let creator_token = associated_token_address(creator, mint)?;
	let create = build_create_token_account_instruction(creator, creator, creator_token, mint)?;
	let close = Instruction {
		program_address: program,
		accounts: vec![
			AccountMeta {
				address: creator,
				role: AccountRole::WritableSigner,
			},
			AccountMeta {
				address: escrow,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: vault,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: creator_token,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: mint,
				role: AccountRole::Readonly,
			},
			AccountMeta {
				address: TOKEN_PROGRAM,
				role: AccountRole::Readonly,
			},
		],
		data: vec![CLOSE_ESCROW_DISCRIMINATOR],
	};
	Some([create, close])
}

/// Creates `associated_token` for `owner` at `payer`'s cost, or does nothing
/// when it is already there. `None` when it does not fit the kit's limits.
fn build_create_token_account_instruction(
	payer: Address,
	owner: Address,
	associated_token: Address,
	mint: Address,
) -> Option<Instruction> {
	AssociatedTokenInstruction::CreateIdempotent(CreateAccounts {
		payer,
		associated_token,
		owner,
		mint,
		system_program: SYSTEM_PROGRAM,
		token_program: TOKEN_PROGRAM,
	})
	.instruction(Limits::new(128, 16))
	.ok()
}

/// Fetches a recent blockhash at `confirmed`.
pub async fn fetch_recent_blockhash<T: Transport>(
	client: &Client<T>,
) -> Result<RecentBlockhash, ChainFailure> {
	client
		.call(LatestBlockhash(Some(ReadConfig {
			commitment: Some(Commitment::Confirmed),
			..ReadConfig::default()
		})))
		.await
		.map(|response| RecentBlockhash {
			blockhash: response.value.blockhash,
			last_valid_block_height: response.value.last_valid_block_height,
		})
		.map_err(classify)
}

/// Compiles a v0 transaction only `creator` signs, and returns its base64 wire
/// form with every signature slot left empty for the wallet to fill.
///
/// This is the payload Mobile Wallet Adapter's `sign_and_send_transactions`
/// takes. Verily's arbiter and fee payer never appear in a creator's
/// transaction.
pub fn build_creator_transaction(
	creator: Address,
	recent: RecentBlockhash,
	instructions: &[Instruction],
) -> Result<String, CreatorTransactionFailure> {
	let message = Message::compile(
		Version::V0,
		creator,
		Lifetime::Blockhash {
			blockhash: recent.blockhash,
			last_valid_block_height: recent.last_valid_block_height,
		},
		instructions,
		&[],
	)
	.map_err(|_| CreatorTransactionFailure::Uncompilable)?;
	// Only the creator's wallet signs; Verily's keys never appear here.
	if message.signers() != [creator] {
		return Err(CreatorTransactionFailure::UnexpectedSigner);
	}
	let wire = Transaction::new(message)
		.encode(false)
		.map_err(|_| CreatorTransactionFailure::Uncompilable)?;
	Ok(STANDARD.encode(wire))
}

/// A chain read failed closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainFailure {
	/// Rewards are not configured.
	Unavailable,
	/// The endpoint did not answer.
	RpcUnavailable,
	/// The answer was not a usable account or hash.
	RpcInvalid,
	/// Genesis, the program, or the mint did not match.
	Identity,
}

impl ChainFailure {
	/// Stable release code for this failure.
	#[must_use]
	pub fn release_code(self) -> crate::ReleaseCode {
		match self {
			Self::Unavailable => crate::ReleaseCode::SignerUnavailable,
			Self::RpcUnavailable => crate::ReleaseCode::RpcUnavailable,
			Self::RpcInvalid | Self::Identity => crate::ReleaseCode::RpcInvalidResponse,
		}
	}
}

/// Reads one account. `None` means the account is absent.
pub async fn fetch_account<T: Transport>(
	client: &Client<T>,
	request: AccountInfo,
) -> Result<Option<RawAccount>, ChainFailure> {
	let response = client.call(request).await.map_err(classify)?;
	Ok(raw_account(response.value))
}

fn raw_account(account: MaybeAccount<Vec<u8>>) -> Option<RawAccount> {
	match account {
		MaybeAccount::Missing(_) => None,
		MaybeAccount::Present(account) => Some(RawAccount {
			owner: account.owner,
			data: account.data,
			executable: account.executable,
		}),
	}
}

/// Whether the finalized chain is past block `height`, and there was still no
/// escrow at `escrow` in a slot after that.
///
/// The height and its slot come from one bank. Another node may answer the
/// second read, so it is held to that slot: one that is behind has not seen
/// everything that could land up to `height`.
pub async fn fetch_unopened_after<T: Transport>(
	client: &Client<T>,
	escrow: Address,
	height: u64,
) -> Result<bool, ChainFailure> {
	let finalized = ReadConfig {
		commitment: Some(Commitment::Finalized),
		..ReadConfig::default()
	};
	let newest = client
		.call(GetEpochInfo(Some(finalized)))
		.await
		.map_err(classify)?;
	if newest.block_height <= height {
		return Ok(false);
	}
	let response = client
		.call(AccountInfo(
			escrow,
			ReadConfig {
				min_context_slot: Some(newest.absolute_slot),
				..finalized
			},
		))
		.await
		.map_err(classify)?;
	if response.context.slot < newest.absolute_slot {
		return Err(ChainFailure::RpcInvalid);
	}
	Ok(decide::opened(raw_account(response.value).as_ref()).is_none())
}

/// Reads an escrow, its vault and the clock in one request at `finalized`.
///
/// An answer without a readable clock is not usable: it could not say when it
/// was true.
pub async fn fetch_escrow_snapshot<T: Transport>(
	client: &Client<T>,
	escrow: Address,
	vault: Address,
) -> Result<EscrowSnapshot, ChainFailure> {
	let response = client
		.call(MultipleAccounts(
			vec![escrow, vault, CLOCK_ADDRESS],
			Some(AccountConfig {
				read: ReadConfig {
					commitment: Some(Commitment::Finalized),
					..ReadConfig::default()
				},
				encoding: Some(AccountEncoding::Base64),
				data_slice: None,
			}),
		))
		.await
		.map_err(classify)?;
	let accounts = response
		.value
		.into_iter()
		.map(|account| match account {
			MaybeAccount::Missing(_) => Ok(None),
			MaybeAccount::Present(account) => match account.data {
				AccountData::Bytes { bytes, slice: None } => Ok(Some(RawAccount {
					owner: account.owner,
					data: bytes,
					executable: account.executable,
				})),
				_ => Err(ChainFailure::RpcInvalid),
			},
		})
		.collect::<Result<Vec<_>, _>>()?;
	let [escrow, vault, Some(clock)] =
		<[_; 3]>::try_from(accounts).map_err(|_| ChainFailure::RpcInvalid)?
	else {
		return Err(ChainFailure::RpcInvalid);
	};
	if clock.owner != OWNER_ADDRESS {
		return Err(ChainFailure::RpcInvalid);
	}
	let clock = SysvarCodec::<Clock>::NEW
		.decode(&clock.data, Limits::new(CLOCK_SIZE, 1))
		.map_err(|_| ChainFailure::RpcInvalid)?;
	Ok(EscrowSnapshot {
		escrow,
		vault,
		unix_time: clock.unix_timestamp,
	})
}

/// Checks the cluster genesis hash, that the program account is executable,
/// and that the mint is the classic SPL USDC mint.
pub async fn verify_identity<T: Transport>(
	client: &Client<T>,
	expected_genesis: &Hash,
	program: &Address,
	mint: &Address,
) -> Result<(), ChainFailure> {
	let genesis = client.call(GenesisHash).await.map_err(classify)?;
	if &genesis != expected_genesis {
		return Err(ChainFailure::Identity);
	}
	let config = solana_kit_client::methods::ReadConfig {
		commitment: Some(Commitment::Finalized),
		..solana_kit_client::methods::ReadConfig::default()
	};
	let program_account = fetch_account(client, AccountInfo(*program, config))
		.await?
		.ok_or(ChainFailure::Identity)?;
	if !program_account.executable {
		return Err(ChainFailure::Identity);
	}
	let mint_account = fetch_account(client, AccountInfo(*mint, config))
		.await?
		.ok_or(ChainFailure::Identity)?;
	if !mint_is_classic_usdc(mint, &mint_account, mint) {
		return Err(ChainFailure::Identity);
	}
	let _ = decide::ESCROW_ACCOUNT_LEN;
	Ok(())
}

/// Builds the exact `ReleasePayout` instruction for `programs/verily_escrow`.
#[must_use]
pub fn build_release_payout_instruction(
	program: Address,
	arbiter: Address,
	escrow: Address,
	vault: Address,
	recipient_token: Address,
	mint: Address,
	payout_index: u16,
) -> Instruction {
	let idx = payout_index.to_le_bytes();
	Instruction {
		program_address: program,
		accounts: vec![
			AccountMeta {
				address: arbiter,
				role: AccountRole::ReadonlySigner,
			},
			AccountMeta {
				address: escrow,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: vault,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: recipient_token,
				role: AccountRole::Writable,
			},
			AccountMeta {
				address: mint,
				role: AccountRole::Readonly,
			},
			AccountMeta {
				address: TOKEN_PROGRAM,
				role: AccountRole::Readonly,
			},
		],
		data: vec![RELEASE_PAYOUT_DISCRIMINATOR, idx[0], idx[1]],
	}
}

/// Compiles, dual-signs (`fee_payer` + `arbiter`), cryptographically verifies,
/// and encodes a `CreateAssociatedTokenIdempotent + ReleasePayout` v0 transaction.
#[allow(
	clippy::too_many_arguments,
	reason = "explicit Solana release accounts, payout index, blockhash lifetime, and dual signers"
)]
pub async fn build_and_sign_release_transaction(
	program: Address,
	mint: Address,
	escrow: Address,
	vault: Address,
	recipient_wallet: Address,
	payout_index: u16,
	blockhash: Hash,
	last_valid_block_height: u64,
	signers: &PayoutSigners,
) -> Result<(Vec<u8>, solana_kit_core::Signature), ReleaseOutcome> {
	if recipient_wallet == escrow {
		return Err(ReleaseOutcome::Failed {
			code: ReleaseCode::InvalidRecipient,
			retryable: false,
		});
	}
	let recipient_token = AssociatedTokenSeeds {
		owner: recipient_wallet,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.map_err(|_| ReleaseOutcome::Failed {
		code: ReleaseCode::InvalidRecipient,
		retryable: false,
	})?
	.address();

	let fee_payer = signers.fee_payer.address();
	let arbiter = signers.arbiter.address();

	let create_ata =
		build_create_token_account_instruction(fee_payer, recipient_wallet, recipient_token, mint)
			.ok_or(ReleaseOutcome::Failed {
				code: ReleaseCode::ReleaseRejected,
				retryable: false,
			})?;

	let release = build_release_payout_instruction(
		program,
		arbiter,
		escrow,
		vault,
		recipient_token,
		mint,
		payout_index,
	);

	let message = Message::compile(
		Version::V0,
		fee_payer,
		Lifetime::Blockhash {
			blockhash,
			last_valid_block_height,
		},
		&[create_ata, release],
		&[],
	)
	.map_err(|_| ReleaseOutcome::Failed {
		code: ReleaseCode::ReleaseRejected,
		retryable: false,
	})?;

	// Refuse any message whose signer set diverges from {fee_payer, arbiter}.
	if message
		.signers()
		.iter()
		.any(|s| *s != fee_payer && *s != arbiter)
	{
		return Err(ReleaseOutcome::Failed {
			code: ReleaseCode::ReleaseRejected,
			retryable: false,
		});
	}

	let msg_bytes = message.bytes().to_vec();
	let fee_sig = signers
		.fee_payer
		.sign_message(&msg_bytes)
		.await
		.map_err(|_| ReleaseOutcome::Failed {
			code: ReleaseCode::SignerUnavailable,
			retryable: true,
		})?;
	let arbiter_sig = if arbiter == fee_payer {
		fee_sig
	} else {
		signers
			.arbiter
			.sign_message(&msg_bytes)
			.await
			.map_err(|_| ReleaseOutcome::Failed {
				code: ReleaseCode::SignerUnavailable,
				retryable: true,
			})?
	};

	let mut tx = Transaction::new(message)
		.with_signature(fee_payer, &msg_bytes, fee_sig)
		.map_err(|_| ReleaseOutcome::Failed {
			code: ReleaseCode::SignerUnavailable,
			retryable: true,
		})?;
	if arbiter != fee_payer {
		tx = tx
			.with_signature(arbiter, &msg_bytes, arbiter_sig)
			.map_err(|_| ReleaseOutcome::Failed {
				code: ReleaseCode::SignerUnavailable,
				retryable: true,
			})?;
	}
	tx.verify().map_err(|_| ReleaseOutcome::Failed {
		code: ReleaseCode::SignerUnavailable,
		retryable: true,
	})?;
	let wire = tx.encode(true).map_err(|_| ReleaseOutcome::Failed {
		code: ReleaseCode::ReleaseRejected,
		retryable: false,
	})?;
	Ok((wire, fee_sig))
}

/// What finds a release on Solana again after it was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseTrace {
	/// The transaction's signature.
	pub signature: Signature,
	/// The block height after which it can no longer land.
	pub last_valid_block_height: u64,
}

/// A signed `ReleasePayout` transaction that has not been sent.
pub struct SignedRelease {
	wire: Vec<u8>,
	trace: ReleaseTrace,
}

impl SignedRelease {
	/// What to store before it is sent.
	#[must_use]
	pub const fn trace(&self) -> ReleaseTrace {
		self.trace
	}
}

/// How sending a release went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submission {
	/// The node proved that it was not sent, so it can't land any more.
	Refused(ReleaseOutcome),
	/// It was sent, or may have been.
	Sent(ReleaseOutcome),
}

/// What became of a release that an earlier try sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EarlierRelease {
	/// It paid.
	Paid,
	/// It may still land.
	Pending,
	/// It paid nothing, and it never will.
	Dead,
}

/// Signs `ReleasePayout` for a fresh blockhash. Nothing is sent.
#[allow(
	clippy::too_many_arguments,
	reason = "explicit Solana release accounts, payout index, and dual signers"
)]
pub async fn sign_release<T: Transport>(
	client: &Client<T>,
	program: Address,
	mint: Address,
	escrow: Address,
	vault: Address,
	recipient_wallet: Address,
	payout_index: u16,
	signers: &PayoutSigners,
) -> Result<SignedRelease, ReleaseOutcome> {
	let recent = fetch_recent_blockhash(client)
		.await
		.map_err(|failure| failed(failure.release_code(), true))?;
	let (wire, signature) = build_and_sign_release_transaction(
		program,
		mint,
		escrow,
		vault,
		recipient_wallet,
		payout_index,
		recent.blockhash,
		recent.last_valid_block_height,
		signers,
	)
	.await?;
	Ok(SignedRelease {
		wire,
		trace: ReleaseTrace {
			signature,
			last_valid_block_height: recent.last_valid_block_height,
		},
	})
}

/// Sends a signed release and polls until it is confirmed or finalized on
/// chain. Never fakes a signature.
pub async fn submit_and_confirm_release<T: Transport>(
	client: &Client<T>,
	program: Address,
	release: &SignedRelease,
	confirmation_timeout: Duration,
	poll_interval: Duration,
) -> Submission {
	let Ok(wire) = SignedWire::new(&release.wire) else {
		return Submission::Refused(failed(ReleaseCode::ReleaseRejected, false));
	};
	if let Some(refused) = send_release(client, wire, program).await {
		return Submission::Refused(refused);
	}
	Submission::Sent(
		await_release(
			client,
			release.trace,
			program,
			confirmation_timeout,
			poll_interval,
		)
		.await,
	)
}

/// Finds out what became of a release that an earlier try sent.
pub async fn find_release<T: Transport>(
	client: &Client<T>,
	trace: ReleaseTrace,
) -> Result<EarlierRelease, ChainFailure> {
	Ok(match look_up(client, trace).await.map_err(classify)? {
		Some(Landing::Confirmed) => EarlierRelease::Paid,
		Some(Landing::Waiting) => EarlierRelease::Pending,
		Some(Landing::Failed(_)) | None => EarlierRelease::Dead,
	})
}

/// Sends the signed release. `Some` means the node proved that it was not
/// sent. After any other answer it may have been, so its signature decides.
async fn send_release<T: Transport>(
	client: &Client<T>,
	wire: SignedWire<'_>,
	program: Address,
) -> Option<ReleaseOutcome> {
	let sent = client
		.call(SendTransaction {
			wire,
			encoding: WireEncoding::Base64,
			config: SendConfig {
				preflight_commitment: Some(Commitment::Confirmed),
				..SendConfig::default()
			},
		})
		.await;
	match sent {
		Err(solana_kit_client::Error::Remote(error)) if error.code == PREFLIGHT_FAILED => {
			let simulated = match &error.data {
				Presence::Present(data) => serde_json::from_str(data.get()).unwrap_or_default(),
				Presence::Missing => Simulated::default(),
			};
			let logs = simulated.logs.unwrap_or_default();
			match simulated.err {
				Some(failure) => release_failure(&failure, &logs, program),
				None => Some(failed(ReleaseCode::ReleaseRejected, true)),
			}
		}
		_ => None,
	}
}

/// Asks for a sent release until it confirms, fails, can no longer land, or the
/// wait ends. An unknown outcome can be tried again: the escrow pays an index
/// once.
async fn await_release<T: Transport>(
	client: &Client<T>,
	trace: ReleaseTrace,
	program: Address,
	confirmation_timeout: Duration,
	poll_interval: Duration,
) -> ReleaseOutcome {
	let signature = trace.signature;
	let start = Instant::now();
	loop {
		// An endpoint that fails to answer says nothing about the transaction.
		if let Ok(found) = look_up(client, trace).await {
			let Some(status) = found else {
				return failed(ReleaseCode::BlockhashExpired, true);
			};
			if let Landing::Failed(failure) = &status {
				let logs = landed_logs(client, signature).await;
				return release_failure(failure, &logs, program)
					.unwrap_or(failed(ReleaseCode::ReleaseUnconfirmed, true));
			}
			if matches!(status, Landing::Confirmed)
				&& let Some(confirmed) = confirmed_release_signature(&signature.to_string(), true)
			{
				return ReleaseOutcome::Released {
					signature: confirmed.to_owned(),
				};
			}
		}
		if start.elapsed() >= confirmation_timeout {
			return failed(ReleaseCode::ReleaseUnconfirmed, true);
		}
		tokio::time::sleep(poll_interval).await;
	}
}

/// What a node knows about a sent transaction.
enum Landing {
	/// Not in a confirmed block yet. What it did in a block that may still be
	/// dropped says nothing.
	Waiting,
	Confirmed,
	Failed(TransactionFailure),
}

/// Looks for a sent release. `None` means that it never landed and no longer
/// can.
///
/// Two nodes may answer, and one of them may lag behind. So "not found" counts
/// only from a node that has reached the slot at which the blockhash had
/// expired in finalized state. Every block that could hold the release is
/// final by then.
async fn look_up<T: Transport>(
	client: &Client<T>,
	trace: ReleaseTrace,
) -> Result<Option<Landing>, solana_kit_client::Error> {
	let ReleaseTrace {
		signature,
		last_valid_block_height,
	} = trace;
	if let (_, Some(found)) = signature_status(client, signature, false).await? {
		return Ok(Some(found));
	}
	let epoch = client
		.call(GetEpochInfo(Some(ReadConfig {
			commitment: Some(Commitment::Finalized),
			..ReadConfig::default()
		})))
		.await?;
	if epoch.block_height <= last_valid_block_height {
		return Ok(Some(Landing::Waiting));
	}
	// A last look, with history, finds one that landed just before.
	let (slot, found) = signature_status(client, signature, true).await?;
	Ok(match found {
		None if slot < epoch.absolute_slot => Some(Landing::Waiting),
		found => found,
	})
}

/// What a node knows about `signature`, and the slot it has reached.
async fn signature_status<T: Transport>(
	client: &Client<T>,
	signature: Signature,
	history: bool,
) -> Result<(u64, Option<Landing>), solana_kit_client::Error> {
	let statuses = client
		.call(SignatureStatuses(
			&[signature],
			Some(StatusesConfig {
				search_transaction_history: Some(history),
			}),
		))
		.await?;
	let slot = statuses.context.slot;
	let landing = statuses.value.into_iter().next().flatten().map(|status| {
		let confirmed = matches!(
			status.confirmation_status,
			Some(ConfirmationStatus::Confirmed | ConfirmationStatus::Finalized)
		);
		match status.err {
			_ if !confirmed => Landing::Waiting,
			Some(failure) => Landing::Failed(failure),
			None => Landing::Confirmed,
		}
	});
	Ok((slot, landing))
}

/// The logs of a transaction that landed, or none when they can't be read.
async fn landed_logs<T: Transport>(client: &Client<T>, signature: Signature) -> Vec<String> {
	let found = client
		.call(FindTransaction(
			signature,
			Some(TransactionReadConfig {
				encoding: Some(TransactionEncoding::Base64),
				commitment: Some(HistoricalCommitment::Confirmed),
				max_supported_transaction_version: Some(0),
			}),
		))
		.await;
	match found {
		Ok(Some(transaction)) => match transaction.details.meta {
			Some(meta) => match meta.log_messages {
				Presence::Present(Some(logs)) => logs,
				_ => Vec::new(),
			},
			None => Vec::new(),
		},
		_ => Vec::new(),
	}
}

/// The code of a send that failed its simulation, so nothing was sent.
const PREFLIGHT_FAILED: i64 = -32002;

/// What a node reports about a simulation that failed.
#[derive(Default, Deserialize)]
struct Simulated {
	#[serde(default)]
	err: Option<TransactionFailure>,
	#[serde(default)]
	logs: Option<Vec<String>>,
}

/// Where the release stands in the transaction. The recipient's token account
/// is made before it.
const RELEASE_INSTRUCTION: u8 = 1;

/// Names a failed release, or `None` when the transaction was processed
/// before, so that its own status decides.
fn release_failure(
	failure: &TransactionFailure,
	logs: &[String],
	program: Address,
) -> Option<ReleaseOutcome> {
	use KnownTransactionFailure as Failure;
	let (TransactionFailure::Known(reason) | TransactionFailure::WithContext(reason, _)) = failure
	else {
		return Some(failed(ReleaseCode::ReleaseRejected, true));
	};
	Some(match reason {
		Failure::AlreadyProcessed => return None,
		Failure::BlockhashNotFound => failed(ReleaseCode::BlockhashExpired, true),
		Failure::AccountNotFound
		| Failure::InsufficientFundsForFee
		| Failure::InsufficientFundsForRent { .. } => failed(ReleaseCode::FeePayerUnderfunded, true),
		Failure::InstructionError(index, cause) => {
			instruction_failure(*index, cause, logs, program)
		}
		_ => failed(ReleaseCode::ReleaseRejected, true),
	})
}

/// Names what one instruction failed with. A custom code means something only
/// beside the program that raised it: the escrow's codes overlap the token
/// program's. When the logs don't name it, the cause is unknown, so it is tried
/// again soon: the index may be paid already.
fn instruction_failure(
	index: u8,
	cause: &InstructionFailure,
	logs: &[String],
	program: Address,
) -> ReleaseOutcome {
	let raised = match cause {
		InstructionFailure::Custom(code) => failing_program(logs).map(|by| (by, *code)),
		_ => None,
	};
	if index != RELEASE_INSTRUCTION {
		return match raised {
			Some((SYSTEM_PROGRAM, NOT_ENOUGH_LAMPORTS)) => {
				failed(ReleaseCode::FeePayerUnderfunded, true)
			}
			_ => failed(ReleaseCode::RecipientAccountFailed, true),
		};
	}
	match raised {
		Some((by, code)) if by == program => escrow_failure(code),
		Some((TOKEN_PROGRAM, TOKEN_ACCOUNT_FROZEN)) => {
			failed(ReleaseCode::TokenAccountFrozen, false)
		}
		Some((TOKEN_PROGRAM, TOKEN_INSUFFICIENT_FUNDS)) => {
			failed(ReleaseCode::VaultUnderfunded, false)
		}
		Some((TOKEN_PROGRAM, _)) => failed(ReleaseCode::TokenTransferFailed, false),
		_ => failed(
			ReleaseCode::ReleaseRejected,
			raised.is_none() && matches!(cause, InstructionFailure::Custom(_)),
		),
	}
}

/// The system program's code for an account that can't pay.
const NOT_ENOUGH_LAMPORTS: u32 = 1;
/// SPL Token's `InsufficientFunds`.
const TOKEN_INSUFFICIENT_FUNDS: u32 = 1;
/// SPL Token's `AccountFrozen`.
const TOKEN_ACCOUNT_FROZEN: u32 = 17;

/// Names an `EscrowError` of `programs/verily_escrow` that `ReleasePayout` can
/// raise.
fn escrow_failure(code: u32) -> ReleaseOutcome {
	match code {
		// NotArbiter
		1 => failed(ReleaseCode::ArbiterMismatch, false),
		// MintMismatch, VaultMismatch
		2 | 3 => failed(ReleaseCode::EscrowMismatch, false),
		10 => failed(ReleaseCode::PayoutIndexOutOfRange, false),
		// PayoutAlreadyReleased. Only finalized state may settle it, and the
		// next try reads that.
		11 => failed(ReleaseCode::ReleasePendingFinality, true),
		// ReleaseWindowClosed
		12 => failed(ReleaseCode::RefundWindowReached, false),
		14 => failed(ReleaseCode::InvalidRecipient, false),
		_ => failed(ReleaseCode::ReleaseRejected, false),
	}
}

/// The program that failed first in `logs`. The runtime names the innermost
/// one before each program that called it.
fn failing_program(logs: &[String]) -> Option<Address> {
	logs.iter().find_map(|line| {
		let (id, _) = line.strip_prefix("Program ")?.split_once(" failed")?;
		id.parse().ok()
	})
}

fn failed(code: ReleaseCode, retryable: bool) -> ReleaseOutcome {
	ReleaseOutcome::Failed { code, retryable }
}

fn classify(error: solana_kit_client::Error) -> ChainFailure {
	use solana_kit_client::Error::{AccountData, Envelope, Json, Schema, Status, Transport};
	match error {
		Transport(_) | Status(_) => ChainFailure::RpcUnavailable,
		Json(_) | Schema(_) | AccountData | Envelope => ChainFailure::RpcInvalid,
		_ => ChainFailure::RpcUnavailable,
	}
}

#[cfg(test)]
mod release_tests;

#[cfg(test)]
mod tests {
	use std::collections::BTreeMap;
	use std::future::Ready;

	use base64::Engine;
	use solana_kit_client::{Reply, Request, Transport, TransportError};
	use solana_kit_core::Address;
	use solana_kit_core::crypto::Keypair;

	use super::*;
	use crate::custody::{CustodySigner, LocalKeypairSigner};
	use crate::decide::{
		DecodedEscrow, ExpectedEscrow, MAX_PAYOUTS, MIN_REFUND_DELAY_SECONDS, decode_escrow,
		encode_escrow, inspect_funding, payout_bit_set,
	};
	use crate::gateway::RawAccount;

	struct Scripted {
		accounts: BTreeMap<String, RawAccount>,
		genesis: String,
		blockhash: String,
		unavailable: bool,
	}

	impl Transport for Scripted {
		type Exchange<'a>
			= Ready<Result<Reply, TransportError>>
		where
			Self: 'a;

		fn exchange(&self, request: Request) -> Self::Exchange<'_> {
			let body = String::from_utf8_lossy(&request.body);
			let parsed: serde_json::Value =
				serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
			let id = parsed
				.get("id")
				.and_then(|value| value.as_u64())
				.unwrap_or(1);
			let method = parsed
				.get("method")
				.and_then(|value| value.as_str())
				.unwrap_or("");
			if self.unavailable {
				let envelope = format!(
					r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32005,"message":"down"}}}}"#
				);
				return std::future::ready(Ok(Reply {
					status: 200,
					body: envelope.into_bytes(),
				}));
			}
			let result = match method {
				"getGenesisHash" => {
					serde_json::to_string(&self.genesis).unwrap_or_else(|_| "null".to_owned())
				}
				"getAccountInfo" => account_json(&self.accounts, &parsed),
				"getMultipleAccounts" => accounts_json(&self.accounts, &parsed),
				"getLatestBlockhash" => format!(
					r#"{{"context":{{"slot":1}},"value":{{"blockhash":"{}","lastValidBlockHeight":500}}}}"#,
					self.blockhash
				),
				_ => "null".to_owned(),
			};
			let envelope = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
			std::future::ready(Ok(Reply {
				status: 200,
				body: envelope.into_bytes(),
			}))
		}
	}

	fn account_json(
		accounts: &BTreeMap<String, RawAccount>,
		request: &serde_json::Value,
	) -> String {
		let address = request
			.pointer("/params/0")
			.and_then(|value| value.as_str())
			.unwrap_or("");
		format!(
			r#"{{"context":{{"slot":1}},"value":{}}}"#,
			value_json(accounts.get(address))
		)
	}

	/// Answers only a `finalized` read: anything else finds nothing.
	fn accounts_json(
		accounts: &BTreeMap<String, RawAccount>,
		request: &serde_json::Value,
	) -> String {
		let finalized =
			request.pointer("/params/1/commitment") == Some(&serde_json::Value::from("finalized"));
		let values: Vec<String> = request
			.pointer("/params/0")
			.and_then(|addresses| addresses.as_array())
			.into_iter()
			.flatten()
			.filter_map(|address| address.as_str())
			.map(|address| value_json(accounts.get(address).filter(|_| finalized)))
			.collect();
		format!(
			r#"{{"context":{{"slot":1}},"value":[{}]}}"#,
			values.join(",")
		)
	}

	fn value_json(account: Option<&RawAccount>) -> String {
		let Some(account) = account else {
			return "null".to_owned();
		};
		let data = base64::engine::general_purpose::STANDARD.encode(&account.data);
		format!(
			r#"{{"executable":{},"lamports":1,"owner":"{}","rentEpoch":0,"space":{},"data":["{data}","base64"]}}"#,
			if account.executable { "true" } else { "false" },
			account.owner,
			account.data.len(),
		)
	}

	fn client(scripted: Scripted) -> Client<Scripted> {
		Client::new(scripted, solana_kit_client::Limits::default())
	}

	#[tokio::test]
	async fn a_scripted_solana_kit_client_funds_only_a_matching_account() {
		let program = Address::from_bytes([9; 32]);
		let creator = Address::from_bytes([3; 32]);
		let mint = Address::from_bytes([5; 32]);
		let pool_id = [7u8; 16];
		let (escrow, bump) = crate::decide::escrow_address(&program, &creator, &pool_id).unwrap();
		let vault = solana_kit_associated_token_account::AssociatedTokenSeeds {
			owner: escrow,
			token_program: solana_kit_associated_token_account::TOKEN_PROGRAM,
			mint,
		}
		.find()
		.unwrap()
		.address();
		let decoded = DecodedEscrow {
			creator,
			arbiter: Address::from_bytes([4; 32]),
			mint,
			vault,
			pool_id,
			amount_per_payout: 1_000,
			max_payouts: 2,
			released_count: 0,
			expires_at: 1_700_000_000,
			refund_delay: MIN_REFUND_DELAY_SECONDS,
			refund_after: 1_700_000_000 + i64::from(MIN_REFUND_DELAY_SECONDS),
			bump,
			released: [0; 256],
		};
		let mut vault_data = vec![0u8; 165];
		vault_data[0..32].copy_from_slice(mint.as_bytes());
		vault_data[32..64].copy_from_slice(escrow.as_bytes());
		vault_data[64..72].copy_from_slice(&2_000u64.to_le_bytes());
		vault_data[108] = 1;
		let mut accounts = BTreeMap::new();
		accounts.insert(
			escrow.to_string(),
			RawAccount {
				owner: program,
				data: encode_escrow(&decoded).to_vec(),
				executable: false,
			},
		);
		accounts.insert(
			vault.to_string(),
			RawAccount {
				owner: solana_kit_associated_token_account::TOKEN_PROGRAM,
				data: vault_data,
				executable: false,
			},
		);
		let rpc = client(Scripted {
			accounts,
			genesis: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG".to_owned(),
			blockhash: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG".to_owned(),
			unavailable: false,
		});
		let config = solana_kit_client::methods::ReadConfig {
			commitment: Some(Commitment::Finalized),
			..solana_kit_client::methods::ReadConfig::default()
		};
		let account = fetch_account(&rpc, AccountInfo(escrow, config))
			.await
			.unwrap()
			.unwrap();
		let vault_account = fetch_account(&rpc, AccountInfo(vault, config))
			.await
			.unwrap();
		let expected = ExpectedEscrow {
			program,
			creator,
			arbiter: decoded.arbiter,
			mint,
			pool_id,
			amount_per_payout: 1_000,
			max_payouts: 2,
			expires_at: decoded.expires_at,
			refund_after: decoded.refund_after,
			refund_delay: decoded.refund_delay,
		};
		assert!(inspect_funding(&expected, escrow, Some(&account), vault_account.as_ref()).is_ok());

		let missing = fetch_account(&rpc, AccountInfo(Address::from_bytes([8; 32]), config))
			.await
			.unwrap();
		assert!(missing.is_none());
		assert!(inspect_funding(&expected, escrow, None, None).is_err());
	}

	#[tokio::test]
	async fn genesis_identity_uses_solana_kit() {
		let program = Address::from_bytes([9; 32]);
		let mint = "4zMMC9srt5Ri5X14GAgXhaHii3GnPAEERYPJgZJDncDU"
			.parse::<Address>()
			.unwrap();
		let mut mint_data = vec![0u8; 82];
		mint_data[44] = 6;
		mint_data[45] = 1;
		let mut accounts = BTreeMap::new();
		accounts.insert(
			program.to_string(),
			RawAccount {
				owner: Address::from_bytes([1; 32]),
				data: vec![0],
				executable: true,
			},
		);
		accounts.insert(
			mint.to_string(),
			RawAccount {
				owner: solana_kit_associated_token_account::TOKEN_PROGRAM,
				data: mint_data,
				executable: false,
			},
		);
		let genesis = "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG";
		let rpc = client(Scripted {
			accounts,
			genesis: genesis.to_owned(),
			blockhash: genesis.to_owned(),
			unavailable: false,
		});
		let expected: Hash = genesis.parse().unwrap();
		verify_identity(&rpc, &expected, &program, &mint)
			.await
			.unwrap();
		let wrong: Hash = "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d"
			.parse()
			.unwrap();
		assert_eq!(
			verify_identity(&rpc, &wrong, &program, &mint).await,
			Err(ChainFailure::Identity)
		);
	}

	#[tokio::test]
	async fn release_payout_compiles_dual_signs_submits_and_confirms() {
		use std::sync::Mutex;

		struct ReleaseRpc {
			blockhash: String,
			submitted: Mutex<Option<String>>,
		}

		impl Transport for ReleaseRpc {
			type Exchange<'a>
				= Ready<Result<Reply, TransportError>>
			where
				Self: 'a;

			fn exchange(&self, request: Request) -> Self::Exchange<'_> {
				let body = String::from_utf8_lossy(&request.body);
				let parsed: serde_json::Value =
					serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
				let id = parsed.get("id").and_then(|v| v.as_u64()).unwrap_or(1);
				let method = parsed.get("method").and_then(|v| v.as_str()).unwrap_or("");
				let result = match method {
					"getLatestBlockhash" => format!(
						r#"{{"context":{{"slot":10}},"value":{{"blockhash":"{}","lastValidBlockHeight":500}}}}"#,
						self.blockhash
					),
					"sendTransaction" => {
						let b64 = parsed.pointer("/params/0").and_then(|v| v.as_str()).unwrap();
						let wire = base64::engine::general_purpose::STANDARD
							.decode(b64)
							.unwrap();
						let tx = Transaction::decode(&wire).unwrap();
						tx.verify().expect("both Ed25519 signatures verify");
						let sig = tx.signatures()[0].unwrap().to_string();
						*self.submitted.lock().unwrap() = Some(sig.clone());
						serde_json::to_string(&sig).unwrap()
					}
					"getSignatureStatuses" => r#"{"context":{"slot":11},"value":[{"slot":11,"confirmations":5,"err":null,"status":{"Ok":null},"confirmationStatus":"confirmed"}]}"#.to_owned(),
					_ => "null".to_owned(),
				};
				let envelope = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
				std::future::ready(Ok(Reply {
					status: 200,
					body: envelope.into_bytes(),
				}))
			}
		}

		let arbiter_kp = Keypair::from_seed(&[11_u8; 32]);
		let fee_payer_kp = Keypair::from_seed(&[22_u8; 32]);
		let recipient_kp = Keypair::from_seed(&[33_u8; 32]);
		let program = Address::from_bytes([9; 32]);
		let mint: Address = "4zMMC9srt5Ri5X14GAgXhaHii3GnPAEERYPJgZJDncDU"
			.parse()
			.unwrap();
		let creator = Address::from_bytes([3; 32]);
		let (escrow, _) = crate::decide::escrow_address(&program, &creator, &[7u8; 16]).unwrap();
		let vault = AssociatedTokenSeeds {
			owner: escrow,
			token_program: TOKEN_PROGRAM,
			mint,
		}
		.find()
		.unwrap()
		.address();

		let signers = PayoutSigners::new(
			CustodySigner::Local(LocalKeypairSigner::from_keypair(arbiter_kp)),
			CustodySigner::Local(LocalKeypairSigner::from_keypair(fee_payer_kp)),
		);
		let rpc = Client::new(
			ReleaseRpc {
				blockhash: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG".to_owned(),
				submitted: Mutex::new(None),
			},
			solana_kit_client::Limits::default(),
		);
		let signed = sign_release(
			&rpc,
			program,
			mint,
			escrow,
			vault,
			recipient_kp.address(),
			0,
			&signers,
		)
		.await
		.unwrap_or_else(|outcome| panic!("not signed: {outcome:?}"));
		assert_eq!(signed.trace().last_valid_block_height, 500);
		let sent = submit_and_confirm_release(
			&rpc,
			program,
			&signed,
			Duration::from_secs(5),
			Duration::from_millis(10),
		)
		.await;
		match sent {
			Submission::Sent(ReleaseOutcome::Released { signature }) => {
				assert_eq!(signature, signed.trace().signature.to_string());
				assert!(!signature.starts_with("local-dev-"));
			}
			other => panic!("expected Released, got {other:?}"),
		}
	}

	fn devnet_mint() -> Address {
		"4zMMC9srt5Ri5X14GAgXhaHii3GnPAEERYPJgZJDncDU"
			.parse()
			.unwrap()
	}

	fn recent_blockhash() -> RecentBlockhash {
		RecentBlockhash {
			blockhash: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG"
				.parse()
				.unwrap(),
			last_valid_block_height: 500,
		}
	}

	/// Decodes a base64 wire transaction and resolves one instruction's
	/// account addresses.
	fn decode(wire: &str) -> (Transaction, Vec<InstructionAccountView>) {
		let bytes = STANDARD.decode(wire).expect("base64 wire transaction");
		let tx = Transaction::decode(&bytes).expect("v0 transaction packet");
		let accounts = tx
			.message()
			.instructions()
			.iter()
			.map(|instruction| InstructionAccountView {
				program: tx.message().static_accounts()[usize::from(instruction.program_index())],
				accounts: instruction
					.accounts()
					.iter()
					.map(|index| tx.message().static_accounts()[usize::from(*index)])
					.collect(),
				data: instruction.data().to_vec(),
			})
			.collect();
		(tx, accounts)
	}

	struct InstructionAccountView {
		program: Address,
		accounts: Vec<Address>,
		data: Vec<u8>,
	}

	fn arbiter() -> Keypair {
		Keypair::from_seed(&[4; 32])
	}

	/// The escrow the Mollusk suite opens with the server's own transaction, and
	/// its address. Its files hold what the program then writes.
	fn opened_by_the_program() -> (ExpectedEscrow, Address) {
		let expected = ExpectedEscrow {
			program: crate::config::ESCROW_PROGRAM_ID.parse().unwrap(),
			creator: Address::from_bytes([3; 32]),
			arbiter: arbiter().address(),
			mint: devnet_mint(),
			pool_id: [7; 16],
			amount_per_payout: 2_500_000,
			max_payouts: 300,
			expires_at: 1_800_604_800,
			refund_after: 1_800_604_800 + 864_000,
			refund_delay: 864_000,
		};
		let (escrow, _bump) =
			crate::decide::escrow_address(&expected.program, &expected.creator, &expected.pool_id)
				.unwrap();
		(expected, escrow)
	}

	#[test]
	fn open_escrow_carries_every_account_and_the_exact_terms() {
		let (expected, escrow) = opened_by_the_program();
		let (program, creator, mint) = (expected.program, expected.creator, expected.mint);
		let vault = associated_token_address(escrow, mint).unwrap();
		let creator_token = associated_token_address(creator, mint).unwrap();
		let terms = OpenEscrowTerms {
			pool_id: expected.pool_id,
			arbiter: expected.arbiter,
			amount_per_payout: expected.amount_per_payout,
			max_payouts: expected.max_payouts,
			expires_at: expected.expires_at,
			refund_delay: expected.refund_delay,
		};
		let instruction = build_open_escrow_instruction(
			program,
			creator,
			escrow,
			vault,
			creator_token,
			mint,
			terms,
		);
		let wire = build_creator_transaction(creator, recent_blockhash(), &[instruction]).unwrap();
		assert_eq!(
			wire,
			include_str!("../../programs/verily_escrow/tests/mollusk/src/open_transaction.b64")
				.trim_end(),
			"the Mollusk suite runs this file against the program"
		);
		let (tx, decoded) = decode(&wire);

		assert_eq!(tx.message().version(), Version::V0);
		assert_eq!(tx.message().static_accounts()[0], creator);
		assert_eq!(tx.message().signers(), core::slice::from_ref(&creator));
		assert_eq!(tx.signatures().len(), 1);
		assert!(tx.signatures().iter().all(Option::is_none));
		assert_eq!(
			tx.message().lifetime().token(),
			recent_blockhash().blockhash
		);

		let only = decoded.first().expect("one instruction");
		assert_eq!(only.program, program);
		assert_eq!(
			only.accounts,
			vec![
				creator,
				escrow,
				vault,
				creator_token,
				mint,
				TOKEN_PROGRAM,
				ASSOCIATED_TOKEN_PROGRAM,
				SYSTEM_PROGRAM,
			]
		);
		let mut expected_data = vec![OPEN_ESCROW_DISCRIMINATOR];
		expected_data.extend_from_slice(&[7u8; 16]);
		expected_data.extend_from_slice(terms.arbiter.as_bytes());
		expected_data.extend_from_slice(&2_500_000u64.to_le_bytes());
		expected_data.extend_from_slice(&300u16.to_le_bytes());
		expected_data.extend_from_slice(&1_800_604_800i64.to_le_bytes());
		expected_data.extend_from_slice(&864_000u32.to_le_bytes());
		assert_eq!(only.data, expected_data);
		assert_eq!(only.data.len(), 71);
	}

	/// An account's data as the built program left it, from a file that the
	/// Mollusk suite asserts the program still writes.
	fn written(file: &str) -> Vec<u8> {
		STANDARD.decode(file.trim_end()).unwrap()
	}

	#[test]
	fn the_escrow_the_program_opens_funds_its_pool() {
		let (expected, escrow) = opened_by_the_program();
		let account = RawAccount {
			owner: expected.program,
			data: written(include_str!(
				"../../programs/verily_escrow/tests/mollusk/src/opened_escrow.b64"
			)),
			executable: false,
		};
		let vault = RawAccount {
			owner: TOKEN_PROGRAM,
			data: written(include_str!(
				"../../programs/verily_escrow/tests/mollusk/src/opened_vault.b64"
			)),
			executable: false,
		};
		let decoded = inspect_funding(&expected, escrow, Some(&account), Some(&vault)).unwrap();
		assert_eq!(
			Some(decoded.vault),
			associated_token_address(escrow, expected.mint)
		);
		assert_eq!(decoded.released, [0; 256]);
		// What the other tests plant is what the program writes.
		assert_eq!(encode_escrow(&decoded).as_slice(), account.data);
	}

	#[test]
	fn a_release_and_an_early_end_read_back_as_the_program_wrote_them() {
		let opened = decode_escrow(&written(include_str!(
			"../../programs/verily_escrow/tests/mollusk/src/opened_escrow.b64"
		)))
		.unwrap();
		let data = written(include_str!(
			"../../programs/verily_escrow/tests/mollusk/src/used_escrow.b64"
		));
		let used = decode_escrow(&data).unwrap();
		assert_eq!(used.released_count, 1);
		let released: Vec<u16> = (0..MAX_PAYOUTS)
			.filter(|index| payout_bit_set(&used.released, *index))
			.collect();
		assert_eq!(released, [258]);
		// It ended two days after the suite's clock starts, and the refund
		// window moved with it.
		assert_eq!(used.expires_at, 1_800_172_800);
		assert_eq!(used.refund_after, 1_800_172_800 + 864_000);
		assert_eq!(encode_escrow(&used).as_slice(), data);
		assert_eq!(
			DecodedEscrow {
				released_count: 0,
				released: [0; 256],
				expires_at: opened.expires_at,
				refund_after: opened.refund_after,
				..used
			},
			opened,
			"nothing else changed"
		);
	}

	#[tokio::test]
	async fn a_release_creates_the_winners_account_and_then_pays_it() {
		let (expected, escrow) = opened_by_the_program();
		let (program, mint) = (expected.program, expected.mint);
		let vault = associated_token_address(escrow, mint).unwrap();
		let winner = Address::from_bytes([6; 32]);
		let winner_token = associated_token_address(winner, mint).unwrap();
		let fee_payer = Keypair::from_seed(&[5; 32]);
		let (arbiter, fee_payer_address) = (expected.arbiter, fee_payer.address());
		let signer = |keypair| CustodySigner::Local(LocalKeypairSigner::from_keypair(keypair));
		let recent = recent_blockhash();
		let (wire, _signature) = build_and_sign_release_transaction(
			program,
			mint,
			escrow,
			vault,
			winner,
			258,
			recent.blockhash,
			recent.last_valid_block_height,
			&PayoutSigners::new(signer(self::arbiter()), signer(fee_payer)),
		)
		.await
		.unwrap();
		let wire = STANDARD.encode(wire);
		assert_eq!(
			wire,
			include_str!("../../programs/verily_escrow/tests/mollusk/src/release_transaction.b64")
				.trim_end(),
			"the Mollusk suite runs this file against the program"
		);
		let (tx, decoded) = decode(&wire);

		assert_eq!(tx.message().signers(), [fee_payer_address, arbiter]);
		tx.verify().expect("both have signed");
		let [create, release] = decoded.as_slice() else {
			panic!("two instructions");
		};
		assert_eq!(create.program, ASSOCIATED_TOKEN_PROGRAM);
		assert_eq!(
			create.accounts,
			vec![
				fee_payer_address,
				winner_token,
				winner,
				mint,
				SYSTEM_PROGRAM,
				TOKEN_PROGRAM
			]
		);
		assert_eq!(create.data, vec![1], "the idempotent creation");
		assert_eq!(release.program, program);
		assert_eq!(
			release.accounts,
			vec![arbiter, escrow, vault, winner_token, mint, TOKEN_PROGRAM]
		);
		// The index is 258, least significant byte first.
		assert_eq!(release.data, vec![RELEASE_PAYOUT_DISCRIMINATOR, 2, 1]);
	}

	#[test]
	fn end_early_carries_the_creator_and_the_escrow_only() {
		let (expected, escrow) = opened_by_the_program();
		let (program, creator) = (expected.program, expected.creator);
		let instruction = build_end_early_instruction(program, creator, escrow);
		let wire = build_creator_transaction(creator, recent_blockhash(), &[instruction]).unwrap();
		assert_eq!(
			wire,
			include_str!(
				"../../programs/verily_escrow/tests/mollusk/src/end_early_transaction.b64"
			)
			.trim_end(),
			"the Mollusk suite runs this file against the program"
		);
		let (tx, decoded) = decode(&wire);

		assert_eq!(tx.message().signers(), core::slice::from_ref(&creator));
		assert!(tx.signatures().iter().all(Option::is_none));
		let only = decoded.first().expect("one instruction");
		assert_eq!(only.program, program);
		assert_eq!(only.accounts, vec![creator, escrow]);
		assert_eq!(only.data, vec![END_EARLY_DISCRIMINATOR]);
	}

	#[test]
	fn a_close_pays_the_creators_own_token_account_and_only_they_sign() {
		let program = crate::config::ESCROW_PROGRAM_ID.parse().unwrap();
		let creator = Address::from_bytes([3; 32]);
		let mint = devnet_mint();
		let (escrow, _bump) =
			crate::decide::escrow_address(&program, &creator, &[7u8; 16]).unwrap();
		let vault = associated_token_address(escrow, mint).unwrap();
		let creator_token = associated_token_address(creator, mint).unwrap();
		let instructions =
			build_close_escrow_instructions(program, creator, escrow, vault, mint).unwrap();
		let wire = build_creator_transaction(creator, recent_blockhash(), &instructions).unwrap();
		assert_eq!(
			wire,
			include_str!("../../programs/verily_escrow/tests/mollusk/src/close_transaction.b64")
				.trim_end(),
			"the Mollusk suite runs this file against the program"
		);
		let (tx, decoded) = decode(&wire);

		assert_eq!(tx.message().static_accounts()[0], creator);
		assert_eq!(tx.message().signers(), core::slice::from_ref(&creator));
		assert!(tx.signatures().iter().all(Option::is_none));
		let [create, close] = decoded.as_slice() else {
			panic!("two instructions");
		};
		assert_eq!(create.program, ASSOCIATED_TOKEN_PROGRAM);
		assert_eq!(
			create.accounts,
			vec![
				creator,
				creator_token,
				creator,
				mint,
				SYSTEM_PROGRAM,
				TOKEN_PROGRAM
			]
		);
		assert_eq!(create.data, vec![1], "the idempotent creation");
		assert_eq!(close.program, program);
		assert_eq!(
			close.accounts,
			vec![creator, escrow, vault, creator_token, mint, TOKEN_PROGRAM]
		);
		assert_eq!(close.data, vec![CLOSE_ESCROW_DISCRIMINATOR]);
	}

	/// An endpoint that has `accounts` and `clock`.
	fn chain_at(
		accounts: impl IntoIterator<Item = (Address, RawAccount)>,
		clock: Option<RawAccount>,
	) -> Client<Scripted> {
		let genesis = "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG";
		client(Scripted {
			accounts: accounts
				.into_iter()
				.chain(clock.map(|clock| (CLOCK_ADDRESS, clock)))
				.map(|(address, account)| (address.to_string(), account))
				.collect(),
			genesis: genesis.to_owned(),
			blockhash: genesis.to_owned(),
			unavailable: false,
		})
	}

	fn clock_at(unix_time: i64) -> RawAccount {
		let mut data = vec![0; CLOCK_SIZE];
		data[32..].copy_from_slice(&unix_time.to_le_bytes());
		RawAccount {
			owner: OWNER_ADDRESS,
			data,
			executable: false,
		}
	}

	#[tokio::test]
	async fn an_escrow_its_vault_and_the_clock_are_read_together_at_finalized() {
		let escrow = Address::from_bytes([1; 32]);
		let vault = Address::from_bytes([2; 32]);
		let account = |byte: u8| RawAccount {
			owner: Address::from_bytes([9; 32]),
			data: vec![byte],
			executable: false,
		};
		let rpc = chain_at(
			[(escrow, account(1)), (vault, account(2))],
			Some(clock_at(1_700_000_000)),
		);
		assert_eq!(
			fetch_escrow_snapshot(&rpc, escrow, vault).await,
			Ok(EscrowSnapshot {
				escrow: Some(account(1)),
				vault: Some(account(2)),
				unix_time: 1_700_000_000,
			})
		);
		let gone = chain_at([], Some(clock_at(-5)));
		assert_eq!(
			fetch_escrow_snapshot(&gone, escrow, vault).await,
			Ok(EscrowSnapshot {
				escrow: None,
				vault: None,
				unix_time: -5,
			})
		);
	}

	#[tokio::test]
	async fn an_answer_without_a_clock_does_not_say_the_escrow_is_gone() {
		let escrow = Address::from_bytes([1; 32]);
		let vault = Address::from_bytes([2; 32]);
		let mut foreign = clock_at(1_700_000_000);
		foreign.owner = Address::from_bytes([9; 32]);
		let mut short = clock_at(1_700_000_000);
		short.data.pop();
		for clock in [None, Some(foreign), Some(short)] {
			assert_eq!(
				fetch_escrow_snapshot(&chain_at([], clock), escrow, vault).await,
				Err(ChainFailure::RpcInvalid)
			);
		}
		let down = client(Scripted {
			accounts: BTreeMap::new(),
			genesis: String::new(),
			blockhash: String::new(),
			unavailable: true,
		});
		assert_eq!(
			fetch_escrow_snapshot(&down, escrow, vault).await,
			Err(ChainFailure::RpcUnavailable)
		);
	}

	/// An endpoint of two nodes: one says which finalized block is the newest,
	/// and the other, at `reads_at`, has `escrow`.
	struct TwoNodes {
		newest: (u64, u64),
		reads_at: u64,
		/// Whether the second node refuses a slot it has not reached, as the
		/// protocol says, or answers from where it is.
		refuses: bool,
		escrow: Option<RawAccount>,
	}

	impl Transport for TwoNodes {
		type Exchange<'a>
			= Ready<Result<Reply, TransportError>>
		where
			Self: 'a;

		fn exchange(&self, request: Request) -> Self::Exchange<'_> {
			let request: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
			let id = &request["id"];
			let finalized = |config: usize| {
				assert_eq!(request["params"][config]["commitment"], "finalized");
			};
			let answer = if request["method"] == "getEpochInfo" {
				finalized(0);
				let (slot, height) = self.newest;
				format!(
					r#""result":{{"absoluteSlot":{slot},"blockHeight":{height},"epoch":1,"slotIndex":1,"slotsInEpoch":432000,"transactionCount":null}}"#
				)
			} else {
				assert_eq!(request["method"], "getAccountInfo");
				finalized(1);
				let asked = request["params"][1]["minContextSlot"].as_u64().unwrap();
				if self.refuses && self.reads_at < asked {
					format!(
						r#""error":{{"code":-32016,"message":"Minimum context slot has not been reached","data":{{"contextSlot":{}}}}}"#,
						self.reads_at
					)
				} else {
					format!(
						r#""result":{{"context":{{"slot":{}}},"value":{}}}"#,
						self.reads_at,
						value_json(self.escrow.as_ref())
					)
				}
			};
			std::future::ready(Ok(Reply {
				status: 200,
				body: format!(r#"{{"jsonrpc":"2.0","id":{id},{answer}}}"#).into_bytes(),
			}))
		}
	}

	#[tokio::test]
	async fn an_escrow_is_unopened_only_in_a_slot_after_the_height() {
		let escrow = Address::from_bytes([1; 32]);
		let node = |height, reads_at, refuses, escrow| {
			Client::new(
				TwoNodes {
					newest: (9_000, height),
					reads_at,
					refuses,
					escrow,
				},
				solana_kit_client::Limits::default(),
			)
		};
		let open = RawAccount {
			owner: Address::from_bytes([9; 32]),
			data: vec![1],
			executable: false,
		};
		let lamports = RawAccount {
			owner: SYSTEM_PROGRAM,
			data: Vec::new(),
			executable: false,
		};
		for (rpc, unopened) in [
			(node(500, 9_000, true, None), Ok(false)),
			(node(501, 9_000, true, None), Ok(true)),
			(node(501, 9_001, true, None), Ok(true)),
			(node(501, 9_000, true, Some(lamports)), Ok(true)),
			(node(501, 9_000, true, Some(open)), Ok(false)),
		] {
			assert_eq!(fetch_unopened_after(&rpc, escrow, 500).await, unopened);
		}
		// A node that is behind may not have the block that opened it.
		for refuses in [true, false] {
			let behind = node(501, 8_999, refuses, None);
			assert!(fetch_unopened_after(&behind, escrow, 500).await.is_err());
		}
		let down = client(Scripted {
			accounts: BTreeMap::new(),
			genesis: String::new(),
			blockhash: String::new(),
			unavailable: true,
		});
		assert_eq!(
			fetch_unopened_after(&down, escrow, 500).await,
			Err(ChainFailure::RpcUnavailable)
		);
	}

	#[test]
	fn a_second_signer_is_refused() {
		let program = Address::from_bytes([9; 32]);
		let creator = Address::from_bytes([3; 32]);
		let arbiter = Address::from_bytes([4; 32]);
		let instruction = Instruction {
			program_address: program,
			accounts: vec![
				AccountMeta {
					address: creator,
					role: AccountRole::ReadonlySigner,
				},
				AccountMeta {
					address: arbiter,
					role: AccountRole::ReadonlySigner,
				},
			],
			data: vec![],
		};
		assert_eq!(
			build_creator_transaction(creator, recent_blockhash(), &[instruction]),
			Err(CreatorTransactionFailure::UnexpectedSigner)
		);
	}

	#[tokio::test]
	async fn a_recent_blockhash_is_read_at_confirmed() {
		let blockhash = "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d";
		let rpc = client(Scripted {
			accounts: BTreeMap::new(),
			genesis: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG".to_owned(),
			blockhash: blockhash.to_owned(),
			unavailable: false,
		});
		let recent = fetch_recent_blockhash(&rpc).await.unwrap();
		assert_eq!(recent.blockhash, blockhash.parse::<Hash>().unwrap());
		assert_eq!(recent.last_valid_block_height, 500);
	}

	#[tokio::test]
	async fn a_failed_blockhash_read_is_not_a_plan() {
		let rpc = client(Scripted {
			accounts: BTreeMap::new(),
			genesis: "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG".to_owned(),
			blockhash: String::new(),
			unavailable: true,
		});
		assert_eq!(
			fetch_recent_blockhash(&rpc).await,
			Err(ChainFailure::RpcUnavailable)
		);
	}
}
