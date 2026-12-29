//! Chain gateways the backend installs.
//!
//! The Solana gateway reads through `solana_kit_client` on
//! `solana_kit_native`. The planted gateway is a test double and
//! [`crate::Rewards::with_planted`] refuses it outside development and test.
//! Neither gateway reports a payout released because a signer was present.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};

use solana_kit_client::Client;
use solana_kit_client::methods::{AccountInfo, Commitment, ReadConfig};
use solana_kit_core::Address;
use solana_kit_core::Hash;
use solana_kit_native::{HttpConfig, NativeHttp};

use crate::chain::{
	self, ChainFailure, EarlierRelease, RecentBlockhash, ReleaseTrace, SignedRelease, Submission,
};
use crate::decide::ExpectedEscrow;

/// One account body returned by a gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawAccount {
	/// Program that owns the account.
	pub owner: Address,
	/// Exact account data.
	pub data: Vec<u8>,
	/// Whether the account is executable.
	pub executable: bool,
}

/// An escrow, its vault and the cluster's clock, all from one finalized slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EscrowSnapshot {
	/// Whatever is at the escrow's address.
	pub escrow: Option<RawAccount>,
	/// Whatever is at the vault's address.
	pub vault: Option<RawAccount>,
	/// The clock the program would have read at that slot, unix seconds.
	pub unix_time: i64,
}

/// Where escrow reads come from.
pub enum Gateway {
	/// Rewards are off. Reads fail closed.
	Disabled,
	/// Finalized reads through solana_kit.
	Solana(Box<SolanaGateway>),
	/// Accounts a test planted. Not a production payout.
	Planted(PlantedGateway),
}

impl Gateway {
	/// Whether this gateway is the test double.
	#[must_use]
	pub fn is_test_double(&self) -> bool {
		matches!(self, Self::Planted(_))
	}

	/// Whether rewards are configured off.
	#[must_use]
	pub fn is_disabled(&self) -> bool {
		matches!(self, Self::Disabled)
	}

	/// Reads one account at `commitment`.
	pub async fn account(
		&self,
		address: &Address,
		commitment: Commitment,
	) -> Result<Option<RawAccount>, ChainFailure> {
		match self {
			Self::Disabled => Err(ChainFailure::Unavailable),
			Self::Solana(gateway) => gateway.account(address, commitment).await,
			Self::Planted(planted) => planted.account(address, commitment),
		}
	}

	/// Reads the escrow, its vault and the clock together at `finalized`.
	///
	/// One request, so they describe the same slot of the same node: the clock
	/// says when "there is no escrow" was true, and separate reads could come
	/// from nodes that are minutes apart.
	pub async fn escrow_snapshot(
		&self,
		escrow: Address,
		vault: Address,
	) -> Result<EscrowSnapshot, ChainFailure> {
		match self {
			Self::Disabled => Err(ChainFailure::Unavailable),
			Self::Solana(gateway) => {
				chain::fetch_escrow_snapshot(&gateway.client, escrow, vault).await
			}
			Self::Planted(planted) => planted.escrow_snapshot(&escrow, &vault).await,
		}
	}

	/// The blockhash a creator transaction is built against.
	///
	/// A disabled gateway and an unavailable endpoint fail closed. A planted
	/// chain has no cluster, so its plan carries an all-zero blockhash and is
	/// structurally valid but unsendable — the test double never funds
	/// anything.
	pub async fn recent_blockhash(&self) -> Result<RecentBlockhash, ChainFailure> {
		match self {
			Self::Disabled => Err(ChainFailure::Unavailable),
			Self::Solana(gateway) => chain::fetch_recent_blockhash(&gateway.client).await,
			Self::Planted(planted) => {
				drop(planted.chain()?);
				Ok(RecentBlockhash {
					blockhash: Hash::from_bytes([0; 32]),
					last_valid_block_height: u64::MAX,
				})
			}
		}
	}
}

/// Solana RPC via `solana_kit_client::Client<NativeHttp>`.
pub struct SolanaGateway {
	client: Client<NativeHttp>,
	/// Program that must own the escrow.
	pub program: Address,
	/// Mint the cluster pays in.
	pub mint: Address,
	/// Arbiter the escrow must name.
	pub arbiter: Address,
	/// Genesis hash this cluster must report.
	pub genesis: solana_kit_core::Hash,
	verified: std::sync::atomic::AtomicBool,
}

impl SolanaGateway {
	/// Builds a client for `endpoint`. The endpoint is not logged.
	pub fn connect(
		endpoint: &str,
		program: Address,
		mint: Address,
		arbiter: Address,
		genesis: solana_kit_core::Hash,
	) -> Result<Self, crate::ConfigError> {
		let transport = NativeHttp::new(endpoint, HttpConfig::default()).map_err(|_| {
			crate::ConfigError::new("VERILY_REWARD_SOLANA_RPC_URL", "is not a usable endpoint")
		})?;
		Ok(Self {
			client: Client::new(
				transport,
				solana_kit_client::Limits {
					bytes: 1024 * 1024,
					depth: 32,
				},
			),
			program,
			mint,
			arbiter,
			genesis,
			verified: std::sync::atomic::AtomicBool::new(false),
		})
	}

	/// Checks genesis, the program account, and the USDC mint.
	pub async fn verify_identity(&self) -> Result<(), ChainFailure> {
		chain::verify_identity(&self.client, &self.genesis, &self.program, &self.mint).await?;
		self.verified
			.store(true, std::sync::atomic::Ordering::SeqCst);
		Ok(())
	}

	/// Whether [`Self::verify_identity`] has succeeded in this process.
	#[must_use]
	pub fn identity_verified(&self) -> bool {
		self.verified.load(std::sync::atomic::Ordering::SeqCst)
	}

	async fn account(
		&self,
		address: &Address,
		commitment: Commitment,
	) -> Result<Option<RawAccount>, ChainFailure> {
		let config = ReadConfig {
			commitment: Some(commitment),
			..ReadConfig::default()
		};
		chain::fetch_account(&self.client, AccountInfo(*address, config)).await
	}

	/// Signs a `ReleasePayout` transaction. Its trace has to be stored before
	/// [`Self::submit_release`] sends it.
	pub async fn sign_release(
		&self,
		escrow: Address,
		vault: Address,
		recipient_wallet: Address,
		payout_index: u16,
		signers: &crate::custody::PayoutSigners,
	) -> Result<SignedRelease, crate::decide::ReleaseOutcome> {
		chain::sign_release(
			&self.client,
			self.program,
			self.mint,
			escrow,
			vault,
			recipient_wallet,
			payout_index,
			signers,
		)
		.await
	}

	/// Sends a signed release and waits a while for its confirmation.
	pub async fn submit_release(&self, release: &SignedRelease) -> Submission {
		chain::submit_and_confirm_release(
			&self.client,
			self.program,
			release,
			std::time::Duration::from_secs(45),
			std::time::Duration::from_millis(750),
		)
		.await
	}

	/// Finds out what became of a release that an earlier try sent.
	pub async fn find_release(&self, trace: ReleaseTrace) -> Result<EarlierRelease, ChainFailure> {
		chain::find_release(&self.client, trace).await
	}
}

/// In-memory accounts for tests. `release` still cannot succeed from here:
/// the release decision has no signer and does not invent a signature.
#[derive(Default)]
pub struct PlantedGateway(Mutex<PlantedChain>);

#[derive(Default)]
struct PlantedChain {
	finalized: BTreeMap<Address, RawAccount>,
	/// Accounts `confirmed` already has and `finalized` does not yet.
	opening: BTreeMap<Address, RawAccount>,
	/// Accounts `finalized` still has and `confirmed` no longer does.
	closing: BTreeSet<Address>,
	/// The cluster's clock, or the host's until a test moves it.
	unix_time: Option<i64>,
	/// How many more reads are answered. `None` answers all of them.
	reads_left: Option<usize>,
	/// The one address whose reads all fail.
	unreadable: Option<Address>,
	/// What still has to happen before the next escrow's reader gets its answer.
	meanwhile: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl PlantedGateway {
	/// An empty chain.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Plants `account` at `address`, finalized.
	pub fn insert(&self, address: Address, account: RawAccount) {
		let mut chain = self.lock();
		chain.opening.remove(&address);
		chain.closing.remove(&address);
		chain.finalized.insert(address, account);
	}

	/// Plants `account` at `address` at `confirmed` only: the transaction that
	/// opened it landed, and its slot is not finalized yet.
	pub fn insert_unfinalized(&self, address: Address, account: RawAccount) {
		self.lock().opening.insert(address, account);
	}

	/// Removes the account at `address`, finalized.
	pub fn remove(&self, address: &Address) {
		let mut chain = self.lock();
		chain.opening.remove(address);
		chain.closing.remove(address);
		chain.finalized.remove(address);
	}

	/// Removes the account at `address` at `confirmed` only: the transaction
	/// that closed it landed, and its slot is not finalized yet.
	pub fn remove_unfinalized(&self, address: Address) {
		self.lock().closing.insert(address);
	}

	/// Sets the cluster's clock to `unix_time`.
	pub fn set_time(&self, unix_time: i64) {
		self.lock().unix_time = Some(unix_time);
	}

	/// Answers `reads` more reads and then none, as an endpoint going down
	/// would. `None` brings it back.
	pub fn answer_only(&self, reads: Option<usize>) {
		self.lock().reads_left = reads;
	}

	/// Fails every read of `address`, and answers the others.
	pub fn never_answer(&self, address: Address) {
		self.lock().unreadable = Some(address);
	}

	/// Holds back the answer to the next read of an escrow until `work` is done.
	/// The chain has been read by then, so nothing `work` does changes the answer.
	pub fn before_next_answer(&self, work: impl Future<Output = ()> + Send + 'static) {
		self.lock().meanwhile = Some(Box::pin(work));
	}

	fn lock(&self) -> MutexGuard<'_, PlantedChain> {
		self.0.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// The chain, for one read.
	fn chain(&self) -> Result<MutexGuard<'_, PlantedChain>, ChainFailure> {
		let mut chain = self.lock();
		if let Some(left) = &mut chain.reads_left {
			*left = left.checked_sub(1).ok_or(ChainFailure::RpcUnavailable)?;
		}
		Ok(chain)
	}

	/// The chain, for one read of the account at `address`.
	fn chain_at(&self, address: &Address) -> Result<MutexGuard<'_, PlantedChain>, ChainFailure> {
		let chain = self.chain()?;
		if chain.unreadable.as_ref() == Some(address) {
			return Err(ChainFailure::RpcUnavailable);
		}
		Ok(chain)
	}

	fn account(
		&self,
		address: &Address,
		commitment: Commitment,
	) -> Result<Option<RawAccount>, ChainFailure> {
		let chain = self.chain_at(address)?;
		if commitment != Commitment::Finalized {
			if chain.closing.contains(address) {
				return Ok(None);
			}
			if let Some(opening) = chain.opening.get(address) {
				return Ok(Some(opening.clone()));
			}
		}
		Ok(chain.finalized.get(address).cloned())
	}

	async fn escrow_snapshot(
		&self,
		escrow: &Address,
		vault: &Address,
	) -> Result<EscrowSnapshot, ChainFailure> {
		let (snapshot, meanwhile) = {
			let mut chain = self.chain_at(escrow)?;
			let snapshot = EscrowSnapshot {
				escrow: chain.finalized.get(escrow).cloned(),
				vault: chain.finalized.get(vault).cloned(),
				unix_time: chain
					.unix_time
					.unwrap_or_else(|| chrono::Utc::now().timestamp()),
			};
			(snapshot, chain.meanwhile.take())
		};
		if let Some(work) = meanwhile {
			work.await;
		}
		Ok(snapshot)
	}
}

/// Reads the escrow and its vault for `expected` at `escrow_address`.
pub async fn read_escrow_parts(
	gateway: &Gateway,
	expected: &ExpectedEscrow,
	escrow_address: Address,
	commitment: Commitment,
) -> Result<(Option<RawAccount>, Option<RawAccount>), ChainFailure> {
	let account = gateway.account(&escrow_address, commitment).await?;
	let vault_address = account
		.as_ref()
		.and_then(|account| crate::decide::decode_escrow(&account.data))
		.map(|decoded| decoded.vault);
	let vault = match vault_address {
		Some(vault) => gateway.account(&vault, commitment).await?,
		None => None,
	};
	let _ = expected;
	Ok((account, vault))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn a_disabled_gateway_has_no_blockhash() {
		assert_eq!(
			Gateway::Disabled.recent_blockhash().await,
			Err(ChainFailure::Unavailable)
		);
	}

	#[tokio::test]
	async fn a_planted_gateway_has_a_fixed_unsendable_blockhash() {
		let recent = Gateway::Planted(PlantedGateway::new())
			.recent_blockhash()
			.await
			.unwrap();
		assert_eq!(recent.blockhash, Hash::from_bytes([0; 32]));
		assert_eq!(recent.last_valid_block_height, u64::MAX);
	}
}
