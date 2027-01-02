//! A page whose wallets and server answer as a test says. It takes the place of
//! `page`, which needs a real browser.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use leptoskit::query::sleep;
use leptoskit::rpc::FnError;
use solana_kit_core::Address;
use solana_kit_core::crypto::Keypair;
use solana_kit_core::crypto::hash;
use solana_kit_core::transaction::Lifetime;
use solana_kit_core::transaction::Message;
use solana_kit_core::transaction::Transaction;
use solana_kit_core::transaction::Version;

use super::AccountSays;
use super::SIGN_AND_SEND;
use super::SIGN_MESSAGE;
use super::Signed;
use super::WalletSays;
use crate::wallet::LinkFault;
use crate::wallet::PAYOUT_CHAIN;
use crate::wallet::PayoutLinkProof;

/// What a wallet calls the signature of what it sent, if anything, from its key and
/// the bytes that had to be signed. Or the code and the words that it throws.
pub(crate) type Sends = Result<fn(&Keypair, &[u8]) -> Option<Vec<u8>>, (Option<f64>, &'static str)>;

/// The signature by `key` of these `bytes`.
#[expect(clippy::unnecessary_wraps, reason = "a wallet can leave it out")]
pub(crate) fn signature(key: &Keypair, bytes: &[u8]) -> Option<Vec<u8>> {
	Some(key.sign(bytes).as_bytes().to_vec())
}

/// A wallet that somebody has in their browser.
#[derive(Clone)]
pub(crate) struct TestWallet {
	/// What a test calls it.
	pub name: &'static str,
	/// Nothing, if it throws while it's read.
	pub says: Option<WalletSays>,
	/// How long each answer takes.
	pub takes: Duration,
	/// What comes of the question whether Verily may see its accounts.
	pub connects: Result<(), LinkFault>,
	/// Those accounts, and the ones it has once the server has answered.
	pub accounts: [Vec<AccountSays>; 2],
	/// The seed of the key that it signs with.
	pub signs: Result<u8, LinkFault>,
	/// What it puts before the text that it signs.
	pub adds: &'static str,
	pub sends: Sends,
	/// How long that takes.
	pub sends_in: Duration,
}

impl TestWallet {
	/// One that links and sends, a second after each question.
	pub fn named(name: &'static str) -> Self {
		Self {
			name,
			says: Some(WalletSays {
				name: name.to_owned(),
				chains: vec![PAYOUT_CHAIN.to_owned()],
				connects: Some("1.0.0".to_owned()),
				signs: Some("1.0.0".to_owned()),
				sends: Some("1.0.0".to_owned()),
				transactions: vec![0.0],
			}),
			takes: Duration::from_secs(1),
			connects: Ok(()),
			accounts: [vec![account(9)], vec![account(9)]],
			signs: Ok(9),
			adds: "",
			sends: Ok(signature),
			sends_in: Duration::from_secs(1),
		}
	}
}

/// An account that can be paid, and can sign text and transactions.
pub(crate) fn account(seed: u8) -> AccountSays {
	AccountSays {
		address: key(seed).address().to_string(),
		chains: vec![PAYOUT_CHAIN.to_owned()],
		features: vec![SIGN_MESSAGE.to_owned(), SIGN_AND_SEND.to_owned()],
	}
}

#[derive(Default)]
struct Page {
	changed: Option<Rc<dyn Fn(Vec<PageWallet>)>>,
	wallets: Vec<PageWallet>,
	discoveries: usize,
	/// What the wallets and the server were asked, in order.
	asked: Vec<String>,
	/// The question that the server refuses.
	refuses: Option<&'static str>,
	/// The transaction that the server prepared last.
	prepared: String,
}

thread_local! {
	static PAGE: RefCell<Page> = RefCell::default();
}

/// The `wallet` comes into this thread's page, or is there before the page asks.
pub(crate) fn arrive(wallet: TestWallet) {
	PAGE.with_borrow_mut(|page| page.wallets.push(PageWallet(wallet)));
	tell();
}

/// The wallet called `name` leaves the page.
pub(crate) fn leave(name: &str) {
	PAGE.with_borrow_mut(|page| {
		let at = page.wallets.iter().position(|it| it.0.name == name);
		page.wallets.remove(at.unwrap())
	});
	tell();
}

/// Tells whoever listens which wallets there are.
fn tell() {
	let (changed, wallets) = PAGE.with_borrow(|page| (page.changed.clone(), page.wallets.clone()));
	if let Some(changed) = changed {
		changed(wallets);
	}
}

/// How often this thread's page was asked for its wallets.
pub(crate) fn discoveries() -> usize {
	PAGE.with_borrow(|page| page.discoveries)
}

/// What the wallets and the server were asked since the last call, in order.
pub(crate) fn asked() -> Vec<String> {
	PAGE.with_borrow_mut(|page| std::mem::take(&mut page.asked))
}

/// Whether a wallet or the server was asked something that starts like this.
pub(crate) fn was_asked(question: &str) -> bool {
	PAGE.with_borrow(|page| page.asked.iter().any(|it| it.starts_with(question)))
}

/// The server refuses `question`, the first word of it in [`asked`].
pub(crate) fn server_refuses(question: &'static str) {
	PAGE.with_borrow_mut(|page| page.refuses = Some(question));
}

/// The signature that the key of `seed` gives for what the server prepared last.
pub(crate) fn signed_by(seed: u8) -> String {
	let wire = STANDARD.decode(PAGE.with_borrow(|page| page.prepared.clone()));
	let prepared = Transaction::decode(&wire.unwrap()).unwrap();
	key(seed).sign(prepared.message().bytes()).to_string()
}

pub(crate) fn key(seed: u8) -> Keypair {
	Keypair::from_seed(&[seed; 32])
}

/// What the server has the account with this `address` sign.
pub(crate) fn text_for(address: &str) -> String {
	format!("Verily payout wallet\nAddress: {address}\nNonce: abc\n")
}

pub(super) fn hear_wallets(changed: impl Fn(Vec<PageWallet>) + 'static) {
	PAGE.with_borrow_mut(|page| {
		page.discoveries += 1;
		page.changed = Some(Rc::new(changed));
	});
	tell();
}

#[derive(Clone)]
pub(super) struct PageWallet(pub(super) TestWallet);

pub(super) struct PageAccount(AccountSays);

impl PageWallet {
	pub(super) fn says(&self) -> Option<WalletSays> {
		self.0.says.clone()
	}

	pub(super) async fn connect(&self) -> Result<Vec<PageAccount>, LinkFault> {
		note(format!("connect {}", self.0.name));
		sleep(self.0.takes).await;
		self.0.connects?;
		Ok(self.0.accounts[0]
			.iter()
			.cloned()
			.map(PageAccount)
			.collect())
	}

	pub(super) fn accounts(&self) -> Vec<PageAccount> {
		self.0.accounts[1]
			.iter()
			.cloned()
			.map(PageAccount)
			.collect()
	}

	pub(super) async fn sign(
		&self,
		account: &PageAccount,
		text: &str,
	) -> Result<Signed, LinkFault> {
		let AccountSays {
			address, chains, ..
		} = &account.0;
		note(format!("sign {address} on {}: {text}", chains.join(", ")));
		sleep(self.0.takes).await;
		let text = format!("{}{text}", self.0.adds).into_bytes();
		let signature = key(self.0.signs?).sign(&text);
		Ok(Signed {
			signature: signature.as_bytes().to_vec(),
			text,
		})
	}

	pub(super) async fn send(
		&self,
		account: &PageAccount,
		transaction: &[u8],
	) -> Result<Option<Vec<u8>>, LinkFault> {
		if self.0.says.as_ref().is_none_or(|says| says.sends.is_none()) {
			return Err(LinkFault::Unavailable);
		}
		let prepared = PAGE.with_borrow(|page| page.prepared == STANDARD.encode(transaction));
		let what = if prepared {
			"the transaction"
		} else {
			"something else"
		};
		let AccountSays {
			address, chains, ..
		} = &account.0;
		let chains = chains.join(", ");
		note(format!("send {what} as {address} on {chains}"));
		sleep(self.0.sends_in).await;
		let sign = self.0.sends;
		let sign = sign.map_err(|(code, said)| super::send_fault(code, said))?;
		let transaction = Transaction::decode(transaction).unwrap();
		Ok(sign(&key(self.0.signs?), transaction.message().bytes()))
	}
}

impl PageAccount {
	#[expect(clippy::unnecessary_wraps, reason = "a real one can throw")]
	pub(super) fn says(&self) -> Option<AccountSays> {
		Some(self.0.clone())
	}
}

fn note(question: String) {
	PAGE.with_borrow_mut(|page| page.asked.push(question));
}

fn ask_server(question: &str, what: &str) -> Result<(), FnError> {
	note(format!("{question} {what}"));
	if PAGE.with_borrow(|page| page.refuses == Some(question)) {
		return Err(FnError::Network("offline".into()));
	}
	Ok(())
}

pub(super) async fn challenge(account: String) -> Result<String, FnError> {
	sleep(Duration::from_secs(1)).await;
	ask_server("challenge", &account)?;
	Ok(text_for(&account))
}

pub(super) async fn store(proof: PayoutLinkProof) -> Result<(), FnError> {
	sleep(Duration::from_secs(1)).await;
	ask_server("store", &format!("{} {}", proof.address, proof.signature))
}

pub(super) async fn prepare_funding(
	action_id: String,
	revision: i64,
	creator_wallet: String,
) -> Result<String, FnError> {
	let what = format!("funding {action_id} {revision} {creator_wallet}");
	prepare(&what, creator_wallet.parse().unwrap()).await
}

async fn prepare(what: &str, signer: Address) -> Result<String, FnError> {
	sleep(Duration::from_secs(1)).await;
	ask_server("prepare", what)?;
	let prepared = transaction_for(signer);
	PAGE.with_borrow_mut(|page| page.prepared.clone_from(&prepared));
	Ok(prepared)
}

/// A transaction that only `signer` signs, and that nobody has signed yet.
pub(crate) fn transaction_for(signer: Address) -> String {
	let lifetime = Lifetime::Blockhash {
		blockhash: hash(&[b"recent"]),
		last_valid_block_height: 1,
	};
	let message = Message::compile(Version::V0, signer, lifetime, &[], &[]).unwrap();
	STANDARD.encode(Transaction::new(message).encode(false).unwrap())
}
