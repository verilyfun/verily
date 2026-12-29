//! Pure funding, publish, review, and release decisions.
//!
//! Chain bytes are decoded here. Nothing in this module opens a socket or
//! treats a signature as proof that an escrow is funded.

use solana_kit_associated_token_account::{AssociatedTokenSeeds, SYSTEM_PROGRAM, TOKEN_PROGRAM};
use solana_kit_core::Address;
use solana_kit_core::crypto::find_program_address;
use verily_shared::{ActionAuthoringProblem, RewardPoolStatus, RewardTermsDraft};

use crate::gateway::{EscrowSnapshot, RawAccount};

/// Account discriminator for `RewardEscrow`.
pub const ESCROW_DISCRIMINATOR: u8 = 1;
/// Schema version of the 435-byte layout. The program counts them from 0.
pub const ESCROW_SCHEMA_VERSION: u8 = 0;
/// Packed size of a reward escrow account.
pub const ESCROW_ACCOUNT_LEN: usize = 435;
/// SPL token account size.
pub const TOKEN_ACCOUNT_LEN: usize = 165;
/// SPL mint account size.
pub const MINT_ACCOUNT_LEN: usize = 82;
/// The most payouts one escrow can hold.
pub const MAX_PAYOUTS: u16 = RewardTermsDraft::MAX_PAYOUTS;
/// One payout is at most 1,000,000 USDC.
pub const MAX_AMOUNT_PER_PAYOUT_ATOMS: i64 = RewardTermsDraft::MAX_AMOUNT_PER_PAYOUT_ATOMS;
/// Wins one account can take from one pool.
pub const MAX_WINS_PER_ACCOUNT: i64 = RewardTermsDraft::MAX_WINS_PER_ACCOUNT;
/// Shortest refund delay, in days.
pub const MIN_REFUND_DELAY_DAYS: i64 = RewardTermsDraft::MIN_REFUND_DELAY_DAYS;
/// Longest refund delay, in days.
pub const MAX_REFUND_DELAY_DAYS: i64 = RewardTermsDraft::MAX_REFUND_DELAY_DAYS;
pub(crate) const MIN_REFUND_DELAY_SECONDS: u32 = MIN_REFUND_DELAY_DAYS as u32 * 24 * 60 * 60;
pub(crate) const MAX_REFUND_DELAY_SECONDS: u32 = MAX_REFUND_DELAY_DAYS as u32 * 24 * 60 * 60;
const RELEASED_BITMAP_LEN: usize = 256;

const CREATOR: usize = 2;
const ARBITER: usize = 34;
const MINT: usize = 66;
const VAULT: usize = 98;
const POOL: usize = 130;
const AMOUNT: usize = 146;
const MAX_PAYOUTS_AT: usize = 154;
const RELEASED_COUNT_AT: usize = 156;
const EXPIRES: usize = 158;
const REFUND_AFTER: usize = 166;
const REFUND_DELAY: usize = 174;
const BUMP: usize = 178;
const BITMAP: usize = 179;

/// What the server expects the finalized escrow to say.
#[derive(Clone, Copy, Debug)]
pub struct ExpectedEscrow {
	/// Escrow program.
	pub program: Address,
	/// Creator wallet that funded the escrow.
	pub creator: Address,
	/// Verily's arbiter.
	pub arbiter: Address,
	/// Reward mint.
	pub mint: Address,
	/// Pool id bytes, the same UUID the row stores.
	pub pool_id: [u8; 16],
	/// Atoms paid for one index.
	pub amount_per_payout: u64,
	/// How many indexes the escrow funds.
	pub max_payouts: u16,
	/// Unix seconds after which new completions stop.
	pub expires_at: i64,
	/// Unix seconds when the refund window opens.
	pub refund_after: i64,
	/// Seconds between expiry and the refund window.
	pub refund_delay: u32,
}

/// A decoded escrow account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedEscrow {
	/// Creator wallet.
	pub creator: Address,
	/// Arbiter.
	pub arbiter: Address,
	/// Mint.
	pub mint: Address,
	/// Vault token account.
	pub vault: Address,
	/// Pool id.
	pub pool_id: [u8; 16],
	/// Atoms per index.
	pub amount_per_payout: u64,
	/// Funded indexes.
	pub max_payouts: u16,
	/// Indexes already released.
	pub released_count: u16,
	/// Expiry, unix seconds.
	pub expires_at: i64,
	/// Refund window, unix seconds.
	pub refund_after: i64,
	/// Refund delay, seconds.
	pub refund_delay: u32,
	/// Canonical bump stored on the account.
	pub bump: u8,
	/// Released bitmap.
	pub released: [u8; 256],
}

/// Why a chain read is not this pool's funded escrow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FundingMismatch {
	/// Stable field names. Empty means the read matched.
	pub fields: Vec<&'static str>,
}

impl FundingMismatch {
	/// Whether the read failed.
	#[must_use]
	pub fn failed(&self) -> bool {
		!self.fields.is_empty()
	}
}

/// Why a release did not pay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseCode {
	/// The bit is set at confirmed and not yet at finalized.
	ReleasePendingFinality,
	/// Sent, and not confirmed within the wait.
	ReleaseUnconfirmed,
	/// The blockhash can no longer land.
	BlockhashExpired,
	/// The fee payer cannot pay fees or rent.
	FeePayerUnderfunded,
	/// The recipient token account could not be created.
	RecipientAccountFailed,
	/// The RPC endpoint did not answer.
	RpcUnavailable,
	/// The RPC answer was not a usable account.
	RpcInvalidResponse,
	/// No signer is configured, or it could not sign.
	SignerUnavailable,
	/// Fewer releases on chain than the server recorded.
	EscrowReplaced,
	/// The refund window has opened.
	RefundWindowReached,
	/// The escrow account is gone.
	EscrowClosed,
	/// The account is not this pool.
	EscrowMismatch,
	/// The arbiter is not Verily's.
	ArbiterMismatch,
	/// The recipient wallet is not a usable address.
	InvalidRecipient,
	/// The index is outside the escrow.
	PayoutIndexOutOfRange,
	/// The vault or recipient token account is frozen.
	TokenAccountFrozen,
	/// The vault cannot cover the payout.
	VaultUnderfunded,
	/// The token program refused the transfer.
	TokenTransferFailed,
	/// Any other rejection.
	ReleaseRejected,
}

/// The only release result this crate produces.
///
/// [`ReleaseOutcome::AlreadyReleased`] is the finalized bitmap. A signature
/// becomes a release only through [`confirmed_release_signature`], which
/// refuses a `local-dev-` prefix and an unconfirmed signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseOutcome {
	/// ReleasePayout transaction confirmed on chain with this signature.
	Released {
		/// Base58 confirmed transaction signature.
		signature: String,
	},
	/// Finalized chain state already has this index set.
	AlreadyReleased,
	/// The payout was not released.
	Failed {
		/// Stable code. No RPC text.
		code: ReleaseCode,
		/// Whether the same index may be tried again.
		retryable: bool,
	},
}

/// Where the pool row's `expires_at` came from, which decides what a release
/// can ask of the escrow's.
///
/// Only the creator's `EndEarly` changes an escrow's expiry. It can only move
/// it earlier, and the creator can sign it without the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoredExpiry {
	/// The pool is funded: the stored time matched the escrow's when funding
	/// was confirmed. The escrow's may be earlier by now. A later one belongs
	/// to an escrow that replaced it.
	MatchedAtFunding,
	/// The pool was ended here: the stored time is the server's clock, and the
	/// escrow's is whatever `EndEarly` made it, or unchanged if the creator
	/// never signed. The two are not comparable.
	SetByServer,
}

impl StoredExpiry {
	/// Whether the escrow this pool funded can now end at `on_chain`.
	const fn allows(self, stored: i64, on_chain: i64) -> bool {
		match self {
			Self::MatchedAtFunding => on_chain <= stored,
			Self::SetByServer => true,
		}
	}
}

/// Inputs for one release decision.
#[derive(Clone, Debug)]
pub struct ReleaseInput {
	/// Terms stored for the pool.
	pub expected: ExpectedEscrow,
	/// How `expected.expires_at` relates to the escrow's.
	pub stored_expiry: StoredExpiry,
	/// Finalized escrow account, when the RPC returned one.
	pub finalized: Option<RawAccount>,
	/// Confirmed escrow account, when a finality check needs it.
	pub confirmed: Option<RawAccount>,
	/// Finalized vault account.
	pub vault: Option<RawAccount>,
	/// Address the server derived and read.
	pub escrow_address: Address,
	/// Index already stored for this attempt.
	pub index: u16,
	/// Releases the server has already settled for the pool.
	pub recorded_released: u16,
	/// Unix seconds used for the refund window.
	pub now_unix: i64,
	/// Whether a signer is configured. A signer alone is not a release.
	pub signer_available: bool,
}

/// A signature is a release only when chain confirmation says so.
///
/// A `local-dev-` prefix is never accepted.
#[must_use]
pub fn confirmed_release_signature(signature: &str, confirmed_by_chain: bool) -> Option<&str> {
	if !confirmed_by_chain || signature.is_empty() || signature.starts_with("local-dev-") {
		return None;
	}
	Some(signature)
}

/// Whether a payout must wait for a person.
///
/// A missing or negative threshold blocks release. Zero means every positive
/// payout waits. Acceptance is ignored when the amount is within the threshold.
#[must_use]
pub fn review_blocks_release(
	amount_atoms: i64,
	threshold_atoms: Option<i64>,
	accepted: bool,
) -> bool {
	match verily_shared::payout_needs_person(amount_atoms, threshold_atoms) {
		Some(true) => !accepted,
		Some(false) => false,
		None => true,
	}
}

/// Publish is refused while the pool is still a draft or waiting for funding.
///
/// Ended and closed pools do not block publish. An action with no pool is
/// not a rewarded action.
#[must_use]
pub fn publish_block(status: Option<RewardPoolStatus>) -> Option<ActionAuthoringProblem> {
	match status {
		Some(RewardPoolStatus::Draft | RewardPoolStatus::AwaitingFunding) => {
			Some(ActionAuthoringProblem::RewardNotFunded)
		}
		_ => None,
	}
}

/// Derives the escrow address the server will read.
pub fn escrow_address(
	program: &Address,
	creator: &Address,
	pool_id: &[u8; 16],
) -> Option<(Address, u8)> {
	let derived =
		find_program_address(&[b"reward-escrow", creator.as_bytes(), pool_id], program).ok()?;
	Some((derived.address(), derived.bump()))
}

/// Decodes a 435-byte escrow account.
pub fn decode_escrow(data: &[u8]) -> Option<DecodedEscrow> {
	if data.len() != ESCROW_ACCOUNT_LEN
		|| data[0] != ESCROW_DISCRIMINATOR
		|| data[1] != ESCROW_SCHEMA_VERSION
	{
		return None;
	}
	let decoded = DecodedEscrow {
		creator: address_at(data, CREATOR)?,
		arbiter: address_at(data, ARBITER)?,
		mint: address_at(data, MINT)?,
		vault: address_at(data, VAULT)?,
		pool_id: data[POOL..POOL + 16].try_into().ok()?,
		amount_per_payout: u64_at(data, AMOUNT)?,
		max_payouts: u16_at(data, MAX_PAYOUTS_AT)?,
		released_count: u16_at(data, RELEASED_COUNT_AT)?,
		expires_at: i64_at(data, EXPIRES)?,
		refund_after: i64_at(data, REFUND_AFTER)?,
		refund_delay: u32_at(data, REFUND_DELAY)?,
		bump: data[BUMP],
		released: data[BITMAP..BITMAP + RELEASED_BITMAP_LEN].try_into().ok()?,
	};
	if decoded.amount_per_payout < 1
		|| decoded.max_payouts < 1
		|| decoded.max_payouts > MAX_PAYOUTS
		|| decoded.released_count > decoded.max_payouts
		|| decoded.refund_delay < MIN_REFUND_DELAY_SECONDS
		|| decoded.refund_delay > MAX_REFUND_DELAY_SECONDS
	{
		return None;
	}
	let refund_after = decoded
		.expires_at
		.checked_add(i64::from(decoded.refund_delay))?;
	if refund_after != decoded.refund_after {
		return None;
	}
	Some(decoded)
}

/// Encodes an escrow account. Tests and the funding reader share this layout.
#[must_use]
pub fn encode_escrow(escrow: &DecodedEscrow) -> [u8; ESCROW_ACCOUNT_LEN] {
	let mut data = [0u8; ESCROW_ACCOUNT_LEN];
	data[0] = ESCROW_DISCRIMINATOR;
	data[1] = ESCROW_SCHEMA_VERSION;
	data[CREATOR..CREATOR + 32].copy_from_slice(escrow.creator.as_bytes());
	data[ARBITER..ARBITER + 32].copy_from_slice(escrow.arbiter.as_bytes());
	data[MINT..MINT + 32].copy_from_slice(escrow.mint.as_bytes());
	data[VAULT..VAULT + 32].copy_from_slice(escrow.vault.as_bytes());
	data[POOL..POOL + 16].copy_from_slice(&escrow.pool_id);
	data[AMOUNT..AMOUNT + 8].copy_from_slice(&escrow.amount_per_payout.to_le_bytes());
	data[MAX_PAYOUTS_AT..MAX_PAYOUTS_AT + 2].copy_from_slice(&escrow.max_payouts.to_le_bytes());
	data[RELEASED_COUNT_AT..RELEASED_COUNT_AT + 2]
		.copy_from_slice(&escrow.released_count.to_le_bytes());
	data[EXPIRES..EXPIRES + 8].copy_from_slice(&escrow.expires_at.to_le_bytes());
	data[REFUND_AFTER..REFUND_AFTER + 8].copy_from_slice(&escrow.refund_after.to_le_bytes());
	data[REFUND_DELAY..REFUND_DELAY + 4].copy_from_slice(&escrow.refund_delay.to_le_bytes());
	data[BUMP] = escrow.bump;
	data[BITMAP..BITMAP + RELEASED_BITMAP_LEN].copy_from_slice(&escrow.released);
	data
}

/// Whether bit `index` is set.
#[must_use]
pub fn payout_bit_set(bitmap: &[u8; 256], index: u16) -> bool {
	let index = usize::from(index);
	if index >= MAX_PAYOUTS as usize {
		return false;
	}
	bitmap[index / 8] & (1 << (index % 8)) != 0
}

/// Sets bit `index` and returns the bitmap.
#[must_use]
pub fn with_payout_bit(mut bitmap: [u8; 256], index: u16) -> [u8; 256] {
	let index = usize::from(index);
	if index < MAX_PAYOUTS as usize {
		bitmap[index / 8] |= 1 << (index % 8);
	}
	bitmap
}

/// What the vault can pay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultState {
	/// Initialized, owned by the escrow, and the canonical token account.
	Payable(u64),
	/// The token account is frozen.
	Frozen,
	/// Missing, or not this escrow's token account for the mint.
	Unusable,
}

/// Classifies the vault account the escrow names.
#[must_use]
pub fn vault_state(
	escrow: Address,
	mint: Address,
	vault: Address,
	account: Option<&RawAccount>,
) -> VaultState {
	let Some(account) = account else {
		return VaultState::Unusable;
	};
	if account.owner != TOKEN_PROGRAM || account.data.len() != TOKEN_ACCOUNT_LEN {
		return VaultState::Unusable;
	}
	let Some(account_mint) = address_at(&account.data, 0) else {
		return VaultState::Unusable;
	};
	let Some(account_owner) = address_at(&account.data, 32) else {
		return VaultState::Unusable;
	};
	let Some(expected) = associated_token_address(escrow, mint) else {
		return VaultState::Unusable;
	};
	if account_mint != mint || account_owner != escrow || expected != vault {
		return VaultState::Unusable;
	}
	match account.data[108] {
		1 => VaultState::Payable(u64_at(&account.data, 64).unwrap_or(0)),
		2 => VaultState::Frozen,
		_ => VaultState::Unusable,
	}
}

/// The account an escrow left at its address.
///
/// Anyone can send lamports there, which leaves an empty account that the
/// system program owns. That is not an escrow.
#[must_use]
pub fn opened(account: Option<&RawAccount>) -> Option<&RawAccount> {
	account.filter(|account| account.owner != SYSTEM_PROGRAM || !account.data.is_empty())
}

/// Compares a finalized account with the pool row.
pub fn inspect_funding(
	expected: &ExpectedEscrow,
	read_address: Address,
	account: Option<&RawAccount>,
	vault: Option<&RawAccount>,
) -> Result<DecodedEscrow, FundingMismatch> {
	let Some(account) = account else {
		return Err(mismatch(&["account"]));
	};
	let mut fields = Vec::new();
	if account.owner != expected.program {
		fields.push("owner");
	}
	let Some(decoded) = decode_escrow(&account.data) else {
		fields.push("layout");
		return Err(FundingMismatch { fields });
	};
	let Some((derived, bump)) =
		escrow_address(&expected.program, &decoded.creator, &decoded.pool_id)
	else {
		fields.push("address");
		return Err(FundingMismatch { fields });
	};
	if derived != read_address {
		fields.push("address");
	}
	if decoded.bump != bump {
		fields.push("bump");
	}
	if decoded.creator != expected.creator {
		fields.push("creator");
	}
	if decoded.arbiter != expected.arbiter {
		fields.push("arbiter");
	}
	if decoded.mint != expected.mint {
		fields.push("mint");
	}
	if decoded.pool_id != expected.pool_id {
		fields.push("poolId");
	}
	if decoded.amount_per_payout != expected.amount_per_payout {
		fields.push("amountPerPayout");
	}
	if decoded.max_payouts != expected.max_payouts {
		fields.push("maxPayouts");
	}
	if decoded.expires_at != expected.expires_at {
		fields.push("expiresAt");
	}
	if decoded.refund_after != expected.refund_after {
		fields.push("refundAfter");
	}
	if decoded.refund_delay != expected.refund_delay {
		fields.push("refundDelay");
	}
	if decoded.released_count != 0 {
		fields.push("releasedCount");
	}
	let budget = expected
		.amount_per_payout
		.checked_mul(u64::from(expected.max_payouts));
	match vault_state(read_address, expected.mint, decoded.vault, vault) {
		VaultState::Payable(balance) if budget.is_some_and(|budget| balance >= budget) => {}
		_ => fields.push("vaultBalance"),
	}
	if fields.is_empty() {
		Ok(decoded)
	} else {
		Err(FundingMismatch { fields })
	}
}

/// Whether `decoded`, read at `escrow_address`, is the escrow `expected`
/// describes. The arbiter is the caller's to check: only a release needs it to
/// be the gateway's.
fn is_this_pool(
	expected: &ExpectedEscrow,
	stored_expiry: StoredExpiry,
	escrow_address: Address,
	decoded: &DecodedEscrow,
) -> bool {
	decoded.creator == expected.creator
		&& decoded.mint == expected.mint
		&& decoded.pool_id == expected.pool_id
		&& decoded.amount_per_payout == expected.amount_per_payout
		&& decoded.max_payouts == expected.max_payouts
		&& stored_expiry.allows(expected.expires_at, decoded.expires_at)
		&& decoded.refund_delay == expected.refund_delay
		&& self::escrow_address(&expected.program, &decoded.creator, &decoded.pool_id)
			== Some((escrow_address, decoded.bump))
}

/// Inputs for reading the state of an escrow the server once saw funded.
#[derive(Clone, Debug)]
pub struct EscrowInput {
	/// Terms stored for the pool.
	pub expected: ExpectedEscrow,
	/// How `expected.expires_at` relates to the escrow's.
	pub stored_expiry: StoredExpiry,
	/// Address the server derived and read.
	pub escrow_address: Address,
	/// The escrow, its vault and the clock, from one finalized slot.
	pub snapshot: EscrowSnapshot,
	/// Unix seconds when the server saw the escrow finalized and funded.
	pub funded_at: i64,
	/// Indexes the server has assigned, the most the arbiter can have released.
	pub reserved: u16,
	/// Releases the server has already settled for the pool.
	pub recorded_released: u16,
}

/// What became of an escrow the server once saw funded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EscrowState {
	/// It is still there.
	Open(Box<OpenEscrow>),
	/// Its creator closed it and took back what was left.
	Closed,
}

/// A pool's escrow at one finalized slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenEscrow {
	/// The account, already found to be the pool's or its creator's.
	pub escrow: DecodedEscrow,
	/// Atoms in the vault, which is what a close returns.
	pub balance: u64,
	/// The cluster's clock at that slot, unix seconds.
	pub unix_time: i64,
}

impl OpenEscrow {
	/// The program's own rule for `CloseEscrow`, on the program's own clock.
	///
	/// From here the finalized bitmap is final too: every index is set, or the
	/// program refuses each release that is left. That clock never runs
	/// backwards, so a release still in flight cannot land any more.
	#[must_use]
	pub const fn can_close(&self) -> bool {
		self.escrow.released_count == self.escrow.max_payouts
			|| self.unix_time >= self.escrow.refund_after
	}

	/// Whether `EndEarly` would still change anything.
	#[must_use]
	pub const fn can_end_early(&self) -> bool {
		!self.can_close() && self.unix_time < self.escrow.expires_at
	}
}

/// Why a read cannot say what became of an escrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscrowUnknown {
	/// Something is there, and it is not this pool's escrow, cannot pay, or
	/// contradicts itself.
	Mismatch,
	/// Nothing is there, at a slot when the program could not have closed it.
	/// The node is behind, or wrong.
	Implausible,
}

/// Reads what became of the pool's escrow from one finalized snapshot.
///
/// A missing account does not say why it is missing, so "closed" needs all of
/// this: the server once read this escrow, at this address, at `finalized`
/// (the caller asks only for a pool it funded that way); only `CloseEscrow`
/// removes such an account, and only its creator can sign that; nothing is
/// there at a finalized slot; and by that slot's own clock the program could
/// have allowed the close. The last one is what catches a node that has not
/// caught up with the funding, or that lost the account.
pub fn inspect_escrow(input: &EscrowInput) -> Result<EscrowState, EscrowUnknown> {
	let snapshot = &input.snapshot;
	let account = match opened(snapshot.escrow.as_ref()) {
		Some(account) => account,
		None if close_was_possible(input) => return Ok(EscrowState::Closed),
		None => return Err(EscrowUnknown::Implausible),
	};
	let escrow = decode_escrow(&account.data).ok_or(EscrowUnknown::Mismatch)?;
	if account.owner != input.expected.program
		|| escrow.arbiter != input.expected.arbiter
		|| !is_this_pool(
			&input.expected,
			input.stored_expiry,
			input.escrow_address,
			&escrow,
		)
		|| !count_matches_bitmap(&escrow)
	{
		return Err(EscrowUnknown::Mismatch);
	}
	let open = Box::new(open_escrow(input.escrow_address, escrow, snapshot)?);
	// A release is recorded at `confirmed`, so a finalized count may trail it.
	// Once the bitmap is final it cannot: this is another escrow, opened at the
	// same address after the pool's own was closed.
	if open.can_close() && escrow.released_count < input.recorded_released {
		return Err(EscrowUnknown::Mismatch);
	}
	Ok(EscrowState::Open(open))
}

/// Reads the escrow that `creator` has at `escrow_address`, whatever its terms.
///
/// `None` is an account the program didn't write for them there, or none at
/// all. The program lets `creator` end and close any other, by its own dates
/// and from the vault it names.
///
/// # Errors
///
/// Returns [`EscrowUnknown::Mismatch`] when its vault can't pay.
pub fn inspect_creators_escrow(
	program: &Address,
	creator: &Address,
	escrow_address: Address,
	snapshot: &EscrowSnapshot,
) -> Result<Option<OpenEscrow>, EscrowUnknown> {
	let own = opened(snapshot.escrow.as_ref())
		.filter(|account| account.owner == *program)
		.and_then(|account| decode_escrow(&account.data))
		.filter(|escrow| {
			escrow.creator == *creator
				&& self::escrow_address(program, creator, &escrow.pool_id)
					== Some((escrow_address, escrow.bump))
				&& count_matches_bitmap(escrow)
		});
	own.map(|escrow| open_escrow(escrow_address, escrow, snapshot))
		.transpose()
}

/// `escrow` with what its vault holds, at the slot `snapshot` was read.
fn open_escrow(
	escrow_address: Address,
	escrow: DecodedEscrow,
	snapshot: &EscrowSnapshot,
) -> Result<OpenEscrow, EscrowUnknown> {
	match vault_state(
		escrow_address,
		escrow.mint,
		escrow.vault,
		snapshot.vault.as_ref(),
	) {
		VaultState::Payable(balance) => Ok(OpenEscrow {
			escrow,
			balance,
			unix_time: snapshot.unix_time,
		}),
		VaultState::Frozen | VaultState::Unusable => Err(EscrowUnknown::Mismatch),
	}
}

/// Whether the escrow counts exactly the payouts its bitmap has set.
///
/// The count decides whether a close is allowed, and the bitmap which payouts
/// were paid. `ReleasePayout` is the only instruction that changes either. It
/// changes both, once for each index below `max_payouts`, so an escrow where
/// they differ is not one the program wrote.
fn count_matches_bitmap(escrow: &DecodedEscrow) -> bool {
	let paid = || (0..MAX_PAYOUTS).filter(|index| payout_bit_set(&escrow.released, *index));
	paid().count() == usize::from(escrow.released_count)
		&& paid().all(|index| index < escrow.max_payouts)
}

/// Whether the program could have closed the escrow by the snapshot's clock.
///
/// The earliest refund date is the refund delay after the escrow could first
/// have ended: when the server saw it funded, or its own end if that was
/// sooner. Before that date the program closes only an escrow that paid every
/// index, and the arbiter releases only the indexes the server assigned.
fn close_was_possible(input: &EscrowInput) -> bool {
	let earliest_refund = input
		.funded_at
		.min(input.expected.expires_at)
		.saturating_add(i64::from(input.expected.refund_delay));
	let now = input.snapshot.unix_time;
	now >= earliest_refund
		|| (now > input.funded_at && input.reserved >= input.expected.max_payouts)
}

/// Decides a release from chain bytes. This does not send a transaction.
#[must_use]
pub fn decide_release(input: &ReleaseInput) -> ReleaseOutcome {
	let Some(account) = input.finalized.as_ref() else {
		return failed(ReleaseCode::EscrowClosed, false);
	};
	if account.owner != input.expected.program {
		return failed(ReleaseCode::EscrowMismatch, false);
	}
	let Some(decoded) = decode_escrow(&account.data) else {
		return failed(ReleaseCode::EscrowMismatch, false);
	};
	if decoded.arbiter != input.expected.arbiter {
		return failed(ReleaseCode::ArbiterMismatch, false);
	}
	if !is_this_pool(
		&input.expected,
		input.stored_expiry,
		input.escrow_address,
		&decoded,
	) {
		return failed(ReleaseCode::EscrowMismatch, false);
	}
	if decoded.released_count < input.recorded_released {
		return failed(ReleaseCode::EscrowReplaced, true);
	}
	if input.index >= decoded.max_payouts {
		return failed(ReleaseCode::PayoutIndexOutOfRange, false);
	}
	if input.now_unix >= decoded.refund_after {
		return failed(ReleaseCode::RefundWindowReached, false);
	}
	if payout_bit_set(&decoded.released, input.index) {
		return ReleaseOutcome::AlreadyReleased;
	}
	if input.confirmed.as_ref().is_some_and(|confirmed| {
		confirmed.owner == input.expected.program
			&& decode_escrow(&confirmed.data)
				.is_some_and(|confirmed| payout_bit_set(&confirmed.released, input.index))
	}) {
		return failed(ReleaseCode::ReleasePendingFinality, true);
	}
	match vault_state(
		input.escrow_address,
		input.expected.mint,
		decoded.vault,
		input.vault.as_ref(),
	) {
		VaultState::Frozen => return failed(ReleaseCode::TokenAccountFrozen, false),
		VaultState::Payable(balance) if balance < decoded.amount_per_payout => {
			return failed(ReleaseCode::VaultUnderfunded, false);
		}
		VaultState::Unusable => return failed(ReleaseCode::VaultUnderfunded, false),
		VaultState::Payable(_) => {}
	}
	// A configured signer is not a release. The transaction is not sent here,
	// and a missing signer stays retryable on the same index.
	let _ = input.signer_available;
	failed(ReleaseCode::SignerUnavailable, true)
}

/// Whether a mint account is the classic SPL mint this cluster pays in.
#[must_use]
pub fn mint_is_classic_usdc(mint: &Address, account: &RawAccount, expected: &Address) -> bool {
	account.owner == TOKEN_PROGRAM
		&& account.data.len() == MINT_ACCOUNT_LEN
		&& account.data.get(44) == Some(&6)
		&& account.data.get(45) == Some(&1)
		&& mint == expected
}

fn associated_token_address(owner: Address, mint: Address) -> Option<Address> {
	AssociatedTokenSeeds {
		owner,
		token_program: TOKEN_PROGRAM,
		mint,
	}
	.find()
	.ok()
	.map(|derived| derived.address())
}

fn failed(code: ReleaseCode, retryable: bool) -> ReleaseOutcome {
	ReleaseOutcome::Failed { code, retryable }
}

fn mismatch(fields: &[&'static str]) -> FundingMismatch {
	FundingMismatch {
		fields: fields.to_vec(),
	}
}

fn address_at(data: &[u8], at: usize) -> Option<Address> {
	let bytes: [u8; 32] = data.get(at..at + 32)?.try_into().ok()?;
	Some(Address::from_bytes(bytes))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
	Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
	Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
	Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn i64_at(data: &[u8], at: usize) -> Option<i64> {
	Some(i64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn address(byte: u8) -> Address {
		Address::from_bytes([byte; 32])
	}

	fn sample() -> (ExpectedEscrow, DecodedEscrow, Address) {
		let program = address(9);
		let creator = address(3);
		let pool_id = [7u8; 16];
		let (escrow, bump) = escrow_address(&program, &creator, &pool_id).unwrap();
		let mint = address(5);
		let vault = associated_token_address(escrow, mint).unwrap();
		let decoded = DecodedEscrow {
			creator,
			arbiter: address(4),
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
		let expected = ExpectedEscrow {
			program,
			creator,
			arbiter: decoded.arbiter,
			mint,
			pool_id,
			amount_per_payout: decoded.amount_per_payout,
			max_payouts: decoded.max_payouts,
			expires_at: decoded.expires_at,
			refund_after: decoded.refund_after,
			refund_delay: decoded.refund_delay,
		};
		(expected, decoded, escrow)
	}

	fn vault_account(decoded: &DecodedEscrow, balance: u64) -> RawAccount {
		let mut data = vec![0u8; TOKEN_ACCOUNT_LEN];
		data[0..32].copy_from_slice(decoded.mint.as_bytes());
		data[32..64].copy_from_slice(
			escrow_address(&address(9), &decoded.creator, &decoded.pool_id)
				.unwrap()
				.0
				.as_bytes(),
		);
		data[64..72].copy_from_slice(&balance.to_le_bytes());
		data[108] = 1;
		RawAccount {
			owner: TOKEN_PROGRAM,
			data,
			executable: false,
		}
	}

	#[test]
	fn the_layout_is_435_bytes_and_round_trips() {
		let (_expected, decoded, _escrow) = sample();
		let bytes = encode_escrow(&decoded);
		assert_eq!(bytes.len(), 435);
		assert_eq!(decode_escrow(&bytes), Some(decoded));
	}

	#[test]
	fn a_matching_vault_funds_and_a_creator_mismatch_does_not() {
		let (expected, decoded, escrow) = sample();
		let account = RawAccount {
			owner: expected.program,
			data: encode_escrow(&decoded).to_vec(),
			executable: false,
		};
		let vault = vault_account(&decoded, 2_000);
		assert!(inspect_funding(&expected, escrow, Some(&account), Some(&vault)).is_ok());

		let mut wrong = expected;
		wrong.creator = address(8);
		let mismatch = inspect_funding(&wrong, escrow, Some(&account), Some(&vault)).unwrap_err();
		assert!(mismatch.fields.contains(&"creator"));
	}

	#[test]
	fn publish_waits_for_funding_and_review_fails_closed() {
		assert_eq!(
			publish_block(Some(RewardPoolStatus::Draft)),
			Some(ActionAuthoringProblem::RewardNotFunded)
		);
		assert_eq!(
			publish_block(Some(RewardPoolStatus::AwaitingFunding)),
			Some(ActionAuthoringProblem::RewardNotFunded)
		);
		assert_eq!(publish_block(Some(RewardPoolStatus::Funded)), None);
		assert_eq!(publish_block(Some(RewardPoolStatus::Ended)), None);
		assert_eq!(publish_block(Some(RewardPoolStatus::Closed)), None);
		assert_eq!(publish_block(None), None);

		assert!(review_blocks_release(25_000_001, Some(25_000_000), false));
		assert!(!review_blocks_release(25_000_001, Some(25_000_000), true));
		assert!(!review_blocks_release(25_000_000, Some(25_000_000), false));
		assert!(review_blocks_release(1, Some(0), false));
		assert!(review_blocks_release(1, None, true));
		assert!(review_blocks_release(-1, Some(1), true));
	}

	#[test]
	fn a_local_development_signature_is_not_a_release() {
		assert_eq!(confirmed_release_signature("local-dev-1", true), None);
		assert_eq!(
			confirmed_release_signature("5".repeat(64).as_str(), false),
			None
		);
		assert!(confirmed_release_signature("5".repeat(64).as_str(), true).is_some());
	}

	#[test]
	fn the_bitmap_settles_a_release_and_a_missing_signer_does_not() {
		let (expected, mut decoded, escrow) = sample();
		decoded.released = with_payout_bit(decoded.released, 0);
		decoded.released_count = 1;
		let account = RawAccount {
			owner: expected.program,
			data: encode_escrow(&decoded).to_vec(),
			executable: false,
		};
		let vault = vault_account(&decoded, 2_000);
		let input = ReleaseInput {
			expected,
			stored_expiry: StoredExpiry::MatchedAtFunding,
			finalized: Some(account.clone()),
			confirmed: Some(account),
			vault: Some(vault.clone()),
			escrow_address: escrow,
			index: 0,
			recorded_released: 0,
			now_unix: decoded.expires_at,
			signer_available: false,
		};
		assert_eq!(decide_release(&input), ReleaseOutcome::AlreadyReleased);

		let (expected, decoded, escrow) = sample();
		let account = RawAccount {
			owner: expected.program,
			data: encode_escrow(&decoded).to_vec(),
			executable: false,
		};
		let outcome = decide_release(&ReleaseInput {
			expected,
			stored_expiry: StoredExpiry::MatchedAtFunding,
			finalized: Some(account),
			confirmed: None,
			vault: Some(vault),
			escrow_address: escrow,
			index: 0,
			recorded_released: 0,
			now_unix: decoded.expires_at,
			signer_available: true,
		});
		assert_eq!(
			outcome,
			ReleaseOutcome::Failed {
				code: ReleaseCode::SignerUnavailable,
				retryable: true,
			}
		);
	}

	#[test]
	fn a_confirmed_bit_waits_for_finality() {
		let (expected, decoded, escrow) = sample();
		let mut confirmed = decoded;
		confirmed.released = with_payout_bit(confirmed.released, 1);
		let outcome = decide_release(&ReleaseInput {
			expected,
			stored_expiry: StoredExpiry::MatchedAtFunding,
			finalized: Some(RawAccount {
				owner: expected.program,
				data: encode_escrow(&decoded).to_vec(),
				executable: false,
			}),
			confirmed: Some(RawAccount {
				owner: expected.program,
				data: encode_escrow(&confirmed).to_vec(),
				executable: false,
			}),
			vault: Some(vault_account(&decoded, 2_000)),
			escrow_address: escrow,
			index: 1,
			recorded_released: 0,
			now_unix: decoded.expires_at,
			signer_available: true,
		});
		assert_eq!(
			outcome,
			ReleaseOutcome::Failed {
				code: ReleaseCode::ReleasePendingFinality,
				retryable: true,
			}
		);
	}

	/// A release of index 0 that only waits for a signer.
	fn releasable(stored_expiry: StoredExpiry) -> (ReleaseInput, DecodedEscrow) {
		let (expected, decoded, escrow) = sample();
		let input = ReleaseInput {
			expected,
			stored_expiry,
			finalized: Some(escrow_account(&decoded)),
			confirmed: Some(escrow_account(&decoded)),
			vault: Some(vault_account(&decoded, 2_000)),
			escrow_address: escrow,
			index: 0,
			recorded_released: 0,
			now_unix: decoded.expires_at,
			signer_available: true,
		};
		(input, decoded)
	}

	fn escrow_account(decoded: &DecodedEscrow) -> RawAccount {
		RawAccount {
			owner: address(9),
			data: encode_escrow(decoded).to_vec(),
			executable: false,
		}
	}

	/// The same escrow with its end moved, the way `EndEarly` moves it.
	fn moved(decoded: &DecodedEscrow, seconds: i64) -> DecodedEscrow {
		DecodedEscrow {
			expires_at: decoded.expires_at + seconds,
			refund_after: decoded.refund_after + seconds,
			..*decoded
		}
	}

	const WAITS_FOR_SIGNER: ReleaseOutcome = ReleaseOutcome::Failed {
		code: ReleaseCode::SignerUnavailable,
		retryable: true,
	};

	#[test]
	fn a_release_takes_every_expiry_this_escrow_can_have_and_no_other() {
		let mismatch = failed(ReleaseCode::EscrowMismatch, false);
		for (stored_expiry, seconds, outcome) in [
			(StoredExpiry::MatchedAtFunding, 0, WAITS_FOR_SIGNER),
			(StoredExpiry::MatchedAtFunding, -1, WAITS_FOR_SIGNER),
			(StoredExpiry::MatchedAtFunding, -86_400, WAITS_FOR_SIGNER),
			(StoredExpiry::MatchedAtFunding, 1, mismatch),
			(StoredExpiry::SetByServer, 0, WAITS_FOR_SIGNER),
			(StoredExpiry::SetByServer, -5, WAITS_FOR_SIGNER),
			(StoredExpiry::SetByServer, 5, WAITS_FOR_SIGNER),
			(StoredExpiry::SetByServer, 86_400, WAITS_FOR_SIGNER),
		] {
			let (mut input, decoded) = releasable(stored_expiry);
			input.finalized = Some(escrow_account(&moved(&decoded, seconds)));
			assert_eq!(
				decide_release(&input),
				outcome,
				"{stored_expiry:?} {seconds}"
			);
		}
	}

	#[test]
	fn funding_still_needs_the_exact_expiry() {
		let (expected, decoded, escrow) = sample();
		let vault = vault_account(&decoded, 2_000);
		for seconds in [-1, 1] {
			let account = escrow_account(&moved(&decoded, seconds));
			let mismatch =
				inspect_funding(&expected, escrow, Some(&account), Some(&vault)).unwrap_err();
			assert_eq!(mismatch.fields, ["expiresAt", "refundAfter"]);
		}
	}

	#[test]
	fn ending_early_relaxes_no_other_term_of_a_release() {
		type Change = fn(&mut ReleaseInput, &mut DecodedEscrow);
		let changes: [(&str, Change, ReleaseCode, bool); 16] = [
			(
				"arbiter",
				|_, escrow| escrow.arbiter = address(8),
				ReleaseCode::ArbiterMismatch,
				false,
			),
			(
				"creator",
				|_, escrow| escrow.creator = address(8),
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"mint",
				|_, escrow| escrow.mint = address(8),
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"pool id",
				|_, escrow| escrow.pool_id = [8; 16],
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"amount",
				|_, escrow| escrow.amount_per_payout -= 1,
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"payout count",
				|_, escrow| escrow.max_payouts += 1,
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"refund delay",
				|_, escrow| {
					escrow.refund_delay += 1;
					escrow.refund_after += 1;
				},
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"refund date that is not the end plus the delay",
				|_, escrow| escrow.refund_after += 1,
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"bump",
				|_, escrow| escrow.bump = escrow.bump.wrapping_sub(1),
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"address",
				|input, _| input.escrow_address = address(8),
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"program",
				|input, _| input.expected.program = address(8),
				ReleaseCode::EscrowMismatch,
				false,
			),
			(
				"recorded releases",
				|input, _| input.recorded_released = 1,
				ReleaseCode::EscrowReplaced,
				true,
			),
			(
				"index",
				|input, _| input.index = 2,
				ReleaseCode::PayoutIndexOutOfRange,
				false,
			),
			(
				"refund date",
				|input, escrow| input.now_unix = escrow.refund_after,
				ReleaseCode::RefundWindowReached,
				false,
			),
			(
				"vault balance",
				|input, escrow| input.vault = Some(vault_account(escrow, 999)),
				ReleaseCode::VaultUnderfunded,
				false,
			),
			(
				"vault address",
				|_, escrow| escrow.vault = address(8),
				ReleaseCode::VaultUnderfunded,
				false,
			),
		];
		for stored_expiry in [StoredExpiry::MatchedAtFunding, StoredExpiry::SetByServer] {
			for (term, change, code, retryable) in changes {
				let (mut input, mut decoded) = releasable(stored_expiry);
				change(&mut input, &mut decoded);
				input.finalized = Some(escrow_account(&decoded));
				assert_eq!(
					decide_release(&input),
					failed(code, retryable),
					"{stored_expiry:?} {term}"
				);
			}

			let (mut input, decoded) = releasable(stored_expiry);
			input.finalized = None;
			assert_eq!(
				decide_release(&input),
				failed(ReleaseCode::EscrowClosed, false)
			);
			let mut paid = decoded;
			paid.released = with_payout_bit(paid.released, 0);
			paid.released_count = 1;
			input.finalized = Some(escrow_account(&decoded));
			input.confirmed = Some(escrow_account(&paid));
			assert_eq!(
				decide_release(&input),
				failed(ReleaseCode::ReleasePendingFinality, true)
			);
			input.finalized = Some(escrow_account(&paid));
			assert_eq!(decide_release(&input), ReleaseOutcome::AlreadyReleased);
		}
	}

	/// The sample escrow, funded a day before its end, read at `unix_time`.
	fn read_at(unix_time: i64, escrow: Option<RawAccount>) -> EscrowInput {
		let (expected, decoded, escrow_address) = sample();
		EscrowInput {
			expected,
			stored_expiry: StoredExpiry::MatchedAtFunding,
			escrow_address,
			snapshot: EscrowSnapshot {
				escrow,
				vault: Some(vault_account(&decoded, 2_000)),
				unix_time,
			},
			funded_at: expected.expires_at - 86_400,
			reserved: 0,
			recorded_released: 0,
		}
	}

	fn open_at(unix_time: i64, decoded: &DecodedEscrow) -> OpenEscrow {
		match inspect_escrow(&read_at(unix_time, Some(escrow_account(decoded)))) {
			Ok(EscrowState::Open(open)) => *open,
			other => panic!("expected an open escrow, got {other:?}"),
		}
	}

	/// The escrow after the program released `indexes`.
	fn paid(escrow: &DecodedEscrow, indexes: &[u16]) -> DecodedEscrow {
		DecodedEscrow {
			released: indexes
				.iter()
				.fold(escrow.released, |bits, index| with_payout_bit(bits, *index)),
			released_count: u16::try_from(indexes.len()).unwrap(),
			..*escrow
		}
	}

	#[test]
	fn a_close_is_allowed_exactly_when_the_program_allows_it() {
		let (_, decoded, _) = sample();
		let refund = decoded.refund_after;
		assert!(!open_at(refund - 1, &decoded).can_close());
		assert!(open_at(refund, &decoded).can_close());
		assert_eq!(open_at(refund, &decoded).balance, 2_000);

		// The creator ended the escrow on chain a day sooner, and the escrow's
		// own date is the one that counts.
		let sooner = moved(&decoded, -86_400);
		assert!(!open_at(refund - 86_401, &sooner).can_close());
		assert!(open_at(refund - 86_400, &sooner).can_close());

		// Once every index is paid there is nothing to wait for.
		let first = paid(&decoded, &[0]);
		assert!(!open_at(decoded.expires_at - 1, &first).can_close());
		let all = paid(&decoded, &[0, 1]);
		assert!(open_at(decoded.expires_at - 1, &all).can_close());
	}

	/// The Mollusk suite runs the server's close against the built program for
	/// each of these cases.
	#[test]
	fn a_close_is_expected_exactly_when_the_program_makes_one() {
		let (_, decoded, _) = sample();
		// It ended the moment `read_at` says that it was funded.
		let ended = moved(&decoded, -86_400);
		for (released, seconds, closes) in
			include!("../../programs/verily_escrow/tests/mollusk/src/close_rule.rs")
		{
			let now = ended.expires_at + seconds;
			let indexes: Vec<u16> = (0..released).collect();
			let open = open_at(now, &paid(&ended, &indexes));
			assert_eq!(open.can_close(), closes, "{released} {seconds}");

			let gone = inspect_escrow(&EscrowInput {
				reserved: released,
				..read_at(now, None)
			});
			let expected = if closes {
				Ok(EscrowState::Closed)
			} else {
				Err(EscrowUnknown::Implausible)
			};
			assert_eq!(gone, expected, "{released} {seconds}");
		}
	}

	#[test]
	fn the_limits_are_the_ones_the_program_was_tested_with() {
		assert_eq!(
			(
				MAX_PAYOUTS,
				MAX_AMOUNT_PER_PAYOUT_ATOMS,
				MIN_REFUND_DELAY_SECONDS,
				MAX_REFUND_DELAY_SECONDS,
			),
			include!("../../programs/verily_escrow/tests/mollusk/src/server_limits.rs"),
			"the Mollusk suite compares this file with the program"
		);
	}

	#[test]
	fn an_escrow_whose_count_is_not_its_bitmap_is_not_read() {
		let (_, decoded, _) = sample();
		let counted = |count, indexes: &[u16]| DecodedEscrow {
			released_count: count,
			..paid(&decoded, indexes)
		};
		for (what, escrow) in [
			("every index counted and none set", counted(2, &[])),
			("one more counted than set", counted(2, &[1])),
			("one more set than counted", counted(1, &[0, 1])),
			("every index set and none counted", counted(0, &[0, 1])),
			("an index the escrow does not have", counted(2, &[0, 5])),
			("the last bit of the bitmap", counted(1, &[MAX_PAYOUTS - 1])),
		] {
			for unix_time in [decoded.expires_at - 1, decoded.refund_after] {
				assert_eq!(
					inspect_escrow(&read_at(unix_time, Some(escrow_account(&escrow)))),
					Err(EscrowUnknown::Mismatch),
					"{what}"
				);
			}
		}
	}

	#[test]
	fn ending_early_stops_at_the_escrows_own_end() {
		let (_, decoded, _) = sample();
		let end = decoded.expires_at;
		assert!(open_at(end - 1, &decoded).can_end_early());
		assert!(!open_at(end, &decoded).can_end_early());
		assert!(!open_at(end - 1, &moved(&decoded, -1)).can_end_early());
		assert!(!open_at(end - 1, &paid(&decoded, &[0, 1])).can_end_early());
	}

	#[test]
	fn a_missing_escrow_is_closed_only_when_the_program_could_have_closed_it() {
		let (expected, decoded, _) = sample();
		let delay = i64::from(expected.refund_delay);
		let funded_at = expected.expires_at - 86_400;
		let gone = |unix_time, reserved| {
			inspect_escrow(&EscrowInput {
				reserved,
				..read_at(unix_time, None)
			})
		};
		let behind = Err(EscrowUnknown::Implausible);

		// The creator could have ended it the moment it was funded.
		assert_eq!(gone(funded_at + delay - 1, 0), behind);
		assert_eq!(gone(funded_at + delay, 0), Ok(EscrowState::Closed));

		// Before that only a pool that gave out every index could be paid out,
		// and never at a slot from before the funding.
		assert_eq!(gone(funded_at + 1, 1), behind);
		assert_eq!(gone(funded_at + 1, 2), Ok(EscrowState::Closed));
		assert_eq!(gone(funded_at, 2), behind);

		// It was already over when the server saw it funded.
		let late = |unix_time| {
			inspect_escrow(&EscrowInput {
				funded_at: decoded.refund_after,
				..read_at(unix_time, None)
			})
		};
		assert_eq!(late(decoded.refund_after - 1), behind);
		assert_eq!(late(decoded.refund_after), Ok(EscrowState::Closed));
	}

	#[test]
	fn lamports_sent_to_a_closed_escrow_do_not_hide_the_close() {
		let (_, decoded, _) = sample();
		let account = |owner, data| {
			inspect_escrow(&read_at(
				decoded.refund_after,
				Some(RawAccount {
					owner,
					data,
					executable: false,
				}),
			))
		};
		assert_eq!(account(SYSTEM_PROGRAM, vec![]), Ok(EscrowState::Closed));
		let mismatch = Err(EscrowUnknown::Mismatch);
		assert_eq!(account(SYSTEM_PROGRAM, vec![0]), mismatch);
		assert_eq!(account(address(9), vec![]), mismatch);
		assert_eq!(
			account(SYSTEM_PROGRAM, encode_escrow(&decoded).to_vec()),
			mismatch
		);
	}

	#[test]
	fn another_escrow_or_vault_is_never_this_pools() {
		let (_, decoded, _) = sample();
		let refund = decoded.refund_after;
		let mismatch = Err(EscrowUnknown::Mismatch);
		for wrong in [
			DecodedEscrow {
				creator: address(8),
				..decoded
			},
			DecodedEscrow {
				arbiter: address(8),
				..decoded
			},
			DecodedEscrow {
				mint: address(8),
				..decoded
			},
			DecodedEscrow {
				vault: address(8),
				..decoded
			},
			DecodedEscrow {
				amount_per_payout: 999,
				..decoded
			},
			DecodedEscrow {
				max_payouts: 3,
				..decoded
			},
			// No instruction moves an end later: this one was opened again.
			moved(&decoded, 1),
		] {
			let input = read_at(refund + 1, Some(escrow_account(&wrong)));
			assert_eq!(inspect_escrow(&input), mismatch, "{wrong:?}");
		}

		let mut input = read_at(refund, Some(escrow_account(&decoded)));
		input.snapshot.vault = None;
		assert_eq!(inspect_escrow(&input), mismatch);
	}

	#[test]
	fn a_final_bitmap_with_fewer_releases_than_recorded_is_another_escrow() {
		let (_, decoded, _) = sample();
		let read = |unix_time| {
			inspect_escrow(&EscrowInput {
				recorded_released: 1,
				..read_at(unix_time, Some(escrow_account(&decoded)))
			})
		};
		// Before the refund date the finalized count may only trail the
		// release that was recorded at `confirmed`.
		assert!(matches!(
			read(decoded.refund_after - 1),
			Ok(EscrowState::Open(_))
		));
		assert_eq!(read(decoded.refund_after), Err(EscrowUnknown::Mismatch));
	}
}
