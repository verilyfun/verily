//! Asks a wallet in this browser: an extension on a computer, or the wallet app
//! whose own browser this is.
//!
//! To link, the wallet signs the server's text, which moves nothing. To fund a
//! reward, it gets the server's transaction, signs it and sends it. Nothing here
//! sends one, and no wallet's word is taken for it: only the chain says what became
//! of it.

use std::cell::Cell;
use std::cell::RefCell;
use std::future::poll_fn;
use std::pin::pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::query::try_sleep;
use leptoskit::reactive::ArcRwSignal;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use solana_kit_core::Address;
use solana_kit_core::Signature;
use solana_kit_core::crypto::verify;
use solana_kit_core::transaction::Transaction;
use verily_shared::text::unsafe_display_char;

use super::BrowserWallet;
use super::LinkFault;
use super::PAYOUT_CHAIN;
use super::PayoutLinkProof;
use super::Purpose;
use super::StepFault;
use super::StepWallet;
use super::only_in;
use super::take_step;

#[cfg(not(test))]
mod page;
#[cfg(test)]
pub(crate) mod test_page;
#[cfg(test)]
use test_page as page;

use self::page::PageAccount;
use self::page::PageWallet;

/// How long a wallet gets for each question. Some never say that somebody closed
/// their window, and the button would wait with them.
const PATIENCE: Duration = Duration::from_secs(120);

/// The longest name that still fits a button on a phone.
const NAME_LENGTH: usize = 32;

/// What has a wallet sign text, by the name that wallets and accounts give it.
const SIGN_MESSAGE: &str = "solana:signMessage";

/// The same for what has it sign a transaction and send it.
const SIGN_AND_SEND: &str = "solana:signAndSendTransaction";

/// The version of every transaction that the server prepares.
const TRANSACTION_VERSION: f64 = 0.0;

/// The code of a request that somebody declined, which wallets share with those
/// of other chains.
const DECLINED: f64 = 4001.0;

/// What a wallet says about itself, as far as it matters here.
#[derive(Clone)]
pub(crate) struct WalletSays {
	pub name: String,
	pub chains: Vec<String>,
	/// The version of what connects, if it has that.
	pub connects: Option<String>,
	/// The version of what signs text, if it has that.
	pub signs: Option<String>,
	/// The version of what signs and sends a transaction, if it has that.
	pub sends: Option<String>,
	/// The versions of transactions that this takes, as far as they are numbers.
	pub transactions: Vec<f64>,
}

/// What a wallet says about one of its accounts.
#[derive(Clone)]
pub(crate) struct AccountSays {
	pub address: String,
	pub chains: Vec<String>,
	pub features: Vec<String>,
}

/// What a wallet says it signed, and its signature.
struct Signed {
	text: Vec<u8>,
	signature: Vec<u8>,
}

/// The wallets of this page and what each is good for, from the first time
/// somebody needs one until the page closes.
struct Wallets {
	shown: ArcRwSignal<Vec<(Purpose, BrowserWallet)>>,
	/// The same ones, to ask.
	usable: Rc<RefCell<Vec<(Purpose, BrowserWallet, PageWallet)>>>,
}

thread_local! {
	static WALLETS: Wallets = Wallets::discover();
	/// Whether a transaction is on its way through a wallet, on whatever page that
	/// began. A second one has to wait.
	static BUSY: Cell<bool> = const { Cell::new(false) };
}

impl Wallets {
	fn discover() -> Self {
		let shown = ArcRwSignal::new(Vec::new());
		let usable = Rc::new(RefCell::new(Vec::new()));
		let (show, keep) = (shown.clone(), usable.clone());
		page::hear_wallets(move |all| {
			let usable = usable_in(all);
			let wallets = usable
				.iter()
				.map(|(purpose, wallet, _)| (*purpose, wallet.clone()))
				.collect();
			keep.replace(usable);
			show.set(wallets);
		});
		Self { shown, usable }
	}

	fn find(&self, purpose: Purpose, chosen: &BrowserWallet) -> Option<PageWallet> {
		let usable = self.usable.borrow();
		let found = usable
			.iter()
			.find(|(other, wallet, _)| *other == purpose && wallet.id == chosen.id);
		found.map(|(_, _, wallet)| wallet.clone())
	}
}

/// See [`super::browser_wallets`].
pub(super) fn wallets(purpose: Purpose) -> Vec<BrowserWallet> {
	let shown = WALLETS.with(|wallets| wallets.shown.clone()).get();
	let shown = shown.into_iter().filter(|(other, _)| *other == purpose);
	shown.map(|(_, wallet)| wallet).collect()
}

/// The wallets that can do something, in the order they came. For each purpose,
/// the first one of a name that can do it counts. Some wallets register once for
/// each chain, all with the same name.
fn usable_in(all: Vec<PageWallet>) -> Vec<(Purpose, BrowserWallet, PageWallet)> {
	let mut usable: Vec<(Purpose, BrowserWallet, PageWallet)> = Vec::new();
	for wallet in all {
		let Some(says) = wallet.says() else {
			continue;
		};
		for purpose in [Purpose::Link, Purpose::Pay] {
			let is_first = usable
				.iter()
				.all(|(other, it, _)| *other != purpose || it.id != says.name);
			if is_first && can(purpose, &says) {
				let shown = BrowserWallet {
					id: says.name.clone(),
					name: shown_name(&says.name),
				};
				usable.push((purpose, shown, wallet.clone()));
			}
		}
	}
	usable
}

/// Whether the wallet does what `purpose` needs, for an account on the chain that
/// rewards are on. What else it has doesn't matter.
fn can(purpose: Purpose, says: &WalletSays) -> bool {
	let speaks = |version: &Option<String>| version.as_ref().is_some_and(|it| it.starts_with("1."));
	on_payout_chain(&says.chains)
		&& speaks(&says.connects)
		&& match purpose {
			Purpose::Link => speaks(&says.signs),
			Purpose::Pay => speaks(&says.sends) && says.transactions.contains(&TRANSACTION_VERSION),
		}
}

fn on_payout_chain(chains: &[String]) -> bool {
	chains.iter().any(|chain| chain == PAYOUT_CHAIN)
}

/// Those of a wallet's `accounts` that do what `purpose` needs. A wallet for
/// several chains has others, too.
fn usable_for(
	purpose: Purpose,
	accounts: Vec<PageAccount>,
) -> impl Iterator<Item = (Address, PageAccount)> {
	let needed = match purpose {
		Purpose::Link => SIGN_MESSAGE,
		Purpose::Pay => SIGN_AND_SEND,
	};
	accounts.into_iter().filter_map(move |account| {
		let says = account.says()?;
		let has_it = says.features.iter().any(|feature| feature == needed);
		let address = says.address.parse().ok()?;
		(has_it && on_payout_chain(&says.chains)).then_some((address, account))
	})
}

/// A wallet's name as people may see it. The wallet wrote it, so it must not
/// break a line, turn the text around it, or push everything else away.
fn shown_name(name: &str) -> Option<String> {
	let hidden =
		|c: char| unsafe_display_char(c) || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}');
	let words = name
		.split_whitespace()
		.map(|word| word.replace(hidden, ""))
		.filter(|word| !word.is_empty())
		.collect::<Vec<_>>()
		.join(" ");
	let name: String = words.chars().take(NAME_LENGTH).collect();
	name.contains(char::is_alphanumeric)
		.then(|| name.trim_end().to_owned())
}

/// See [`super::begin_link`]. It goes on when somebody leaves the page.
pub(super) fn start_link(
	chosen: BrowserWallet,
	same_session: impl Fn() -> bool + 'static,
	done: impl FnOnce(Result<(), LinkFault>) + 'static,
) {
	Executor::spawn_local(async move { done(link(&chosen, &same_session).await) });
}

async fn link(chosen: &BrowserWallet, same_session: &impl Fn() -> bool) -> Result<(), LinkFault> {
	let wallet = WALLETS.with(|wallets| wallets.find(Purpose::Link, chosen));
	let wallet = wallet.ok_or(LinkFault::Unavailable)?;
	let accounts = in_time(wallet.connect()).await?;
	if accounts.is_empty() {
		return Err(LinkFault::Invalid);
	}
	let (address, _) = usable_for(Purpose::Link, accounts)
		.next()
		.ok_or(LinkFault::Unavailable)?;
	only_in(same_session)?;
	let text = page::challenge(address.to_string())
		.await
		.map_err(|_| LinkFault::Failed)?;
	// The text names this account, and the wallet may have moved to another since.
	// Some only sign for the very account that they have right now.
	let (_, account) = usable_for(Purpose::Link, wallet.accounts())
		.find(|(now, _)| *now == address)
		.ok_or(LinkFault::WrongAccount)?;
	only_in(same_session)?;
	let signed = in_time(wallet.sign(&account, &text)).await?;
	let proof = proof(&address, &text, &signed)?;
	only_in(same_session)?;
	page::store(proof).await.map_err(|_| LinkFault::Failed)
}

/// What the server gets, if the wallet signed this `text` and nothing else.
fn proof(address: &Address, text: &str, signed: &Signed) -> Result<PayoutLinkProof, LinkFault> {
	// A wallet may put something around the text before it signs.
	if signed.text != text.as_bytes() {
		return Err(LinkFault::Invalid);
	}
	let signature =
		Signature::try_from(signed.signature.as_slice()).map_err(|_| LinkFault::Invalid)?;
	PayoutLinkProof::checked(address, text.as_bytes(), &signature)
}

/// See [`super::begin_fund_escrow`]. It goes on when somebody leaves the page.
pub(super) fn start_fund(
	chosen: BrowserWallet,
	action_id: String,
	revision: i64,
	same_session: impl Fn() -> bool + 'static,
	done: impl FnOnce(Result<Option<String>, StepFault>) + 'static,
) {
	Executor::spawn_local(async move {
		let prepare = async |account| page::prepare_funding(action_id, revision, account).await;
		done(pay(&chosen, &same_session, prepare).await);
	});
}

/// Has the `chosen` wallet sign and send what `prepare` gives, unless another one
/// is at that right now.
async fn pay(
	chosen: &BrowserWallet,
	same_session: &impl Fn() -> bool,
	prepare: impl AsyncFnOnce(String) -> Result<String, FnError>,
) -> Result<Option<String>, StepFault> {
	let wallet = WALLETS.with(|wallets| wallets.find(Purpose::Pay, chosen));
	let wallet = wallet.ok_or(StepFault::Unsent(LinkFault::Unavailable))?;
	if BUSY.replace(true) {
		return Err(StepFault::Unsent(LinkFault::Failed));
	}
	let mut payer = Payer {
		wallet,
		account: None,
	};
	let result = take_step(&mut payer, None, same_session, prepare).await;
	BUSY.set(false);
	result
}

/// A wallet of this page that signs and sends one transaction.
struct Payer {
	wallet: PageWallet,
	/// The account that the transaction is for, once the wallet has shared it.
	account: Option<Address>,
}

impl StepWallet for Payer {
	async fn account(&mut self) -> Result<String, LinkFault> {
		let accounts = in_time(self.wallet.connect()).await?;
		if accounts.is_empty() {
			return Err(LinkFault::Invalid);
		}
		let (address, _) = usable_for(Purpose::Pay, accounts)
			.next()
			.ok_or(LinkFault::Unavailable)?;
		self.account = Some(address);
		Ok(address.to_string())
	}

	async fn sign_and_send(&mut self, transaction: String) -> Result<Option<String>, LinkFault> {
		let wire = STANDARD
			.decode(transaction)
			.map_err(|_| LinkFault::Invalid)?;
		let transaction = Transaction::decode(&wire).map_err(|_| LinkFault::Invalid)?;
		// That account pays the fee, and nobody else signs.
		let message = transaction.message();
		let signer = self
			.account
			.filter(|account| message.signers() == [*account])
			.ok_or(LinkFault::Invalid)?;
		// See `link` for why it's looked for again.
		let (_, account) = usable_for(Purpose::Pay, self.wallet.accounts())
			.find(|(now, _)| *now == signer)
			.ok_or(LinkFault::WrongAccount)?;
		match in_time(self.wallet.send(&account, &wire)).await {
			// Some wallets add instructions of their own, and then they sign and send
			// something else. So this one may not be on the chain at all, and the
			// server compares what is there with the reward before it calls that funded.
			Ok(signature) => Ok(signature
				.and_then(|signature| Signature::try_from(signature.as_slice()).ok())
				.filter(|signature| verify(&signer, message.bytes(), signature).is_ok())
				.map(|signature| signature.to_string())),
			// It never got the transaction, or its person said no to it.
			Err(fault @ (LinkFault::Unavailable | LinkFault::Cancelled)) => Err(fault),
			// It has the transaction, so it may have sent it all the same.
			Err(_) => Ok(None),
		}
	}
}

/// The wallet's `answer`, unless it takes longer than [`PATIENCE`].
async fn in_time<T>(answer: impl Future<Output = Result<T, LinkFault>>) -> Result<T, LinkFault> {
	let mut answer = pin!(answer);
	let mut late = pin!(try_sleep(PATIENCE));
	poll_fn(|context| {
		if let Poll::Ready(answer) = answer.as_mut().poll(context) {
			return Poll::Ready(answer);
		}
		late.as_mut()
			.poll(context)
			.map(|_| Err(LinkFault::TimedOut))
	})
	.await
}

/// What it means that a wallet threw something. There's no agreed way to say that
/// somebody declined: most wallets give [`DECLINED`], and others only say so in
/// words.
fn fault(code: Option<f64>, said: &str) -> LinkFault {
	let said = said.to_lowercase();
	let words = ["reject", "declin", "denied", "deny", "cancel"];
	judged(code, words.iter().any(|word| said.contains(word)))
}

/// The same for a wallet that had a transaction to send. A network can reject
/// that too, and somebody can cancel the wait for it. By then it was sent, so
/// words only count if all they say is that the person said no.
fn send_fault(code: Option<f64>, said: &str) -> LinkFault {
	let said = said.trim().trim_end_matches('.').to_lowercase();
	let declined = ["rejected", "declined", "denied"].iter().any(|verb| {
		said.strip_prefix("user ")
			.and_then(|rest| rest.strip_prefix(verb))
			.is_some_and(|what| matches!(what, "" | " the request" | " the transaction"))
	});
	judged(code, declined)
}

fn judged(code: Option<f64>, declined: bool) -> LinkFault {
	if code == Some(DECLINED) || declined {
		LinkFault::Cancelled
	} else {
		LinkFault::Failed
	}
}

#[cfg(test)]
mod tests {
	use super::test_page::Sends;
	use super::test_page::TestWallet;
	use super::test_page::account;
	use super::test_page::arrive;
	use super::test_page::asked;
	use super::test_page::discoveries;
	use super::test_page::key;
	use super::test_page::leave;
	use super::test_page::server_refuses;
	use super::test_page::signature;
	use super::test_page::signed_by;
	use super::test_page::text_for;
	use super::test_page::transaction_for;
	use super::test_page::was_asked;
	use super::*;
	use crate::test_runtime::advance;
	use crate::test_runtime::set_clock;

	const PHANTOM: &str = "Phantom";

	/// Links the wallet called `name`. The answer is there once it's known.
	fn start(name: &str) -> Rc<RefCell<Option<Result<(), LinkFault>>>> {
		set_clock(1_800_000_000_000);
		let wallets = wallets(Purpose::Link);
		let chosen = wallets.into_iter().find(|wallet| wallet.id == name);
		let answer = Rc::new(RefCell::new(None));
		let heard = answer.clone();
		start_link(
			chosen.unwrap(),
			|| true,
			move |result| {
				assert_eq!(heard.replace(Some(result)), None, "it answers once");
			},
		);
		answer
	}

	fn cannot_sign(seed: u8) -> AccountSays {
		AccountSays {
			features: vec!["solana:signTransaction".to_owned()],
			..account(seed)
		}
	}

	/// What comes of linking `wallet`, and how many of the questions were asked.
	fn link(wallet: TestWallet) -> (Result<(), LinkFault>, usize) {
		let name = wallet.name;
		arrive(wallet);
		let answer = start(name);
		advance(Duration::from_secs(10));
		let answer = answer.take();
		(answer.expect("it has answered"), asked().len())
	}

	#[test]
	fn the_connected_account_signs_the_servers_text_and_gets_the_link() {
		arrive(TestWallet::named("Solflare"));
		arrive(TestWallet::named(PHANTOM));
		let answer = start(PHANTOM);
		advance(Duration::from_secs(10));
		assert_eq!(answer.take(), Some(Ok(())));
		let address = key(9).address().to_string();
		let text = text_for(&address);
		let signature = key(9).sign(text.as_bytes());
		assert_eq!(
			asked(),
			[
				"connect Phantom".to_owned(),
				format!("challenge {address}"),
				format!("sign {address} on solana:devnet: {text}"),
				format!("store {address} {signature}"),
			]
		);
	}

	#[test]
	fn a_link_stops_at_the_first_thing_that_is_wrong() {
		let phantom = || TestWallet::named(PHANTOM);
		for (wallet, fault, questions) in [
			(
				TestWallet {
					connects: Err(LinkFault::Cancelled),
					..phantom()
				},
				LinkFault::Cancelled,
				1,
			),
			// It let Verily see nothing.
			(
				TestWallet {
					accounts: [vec![], vec![account(9)]],
					..phantom()
				},
				LinkFault::Invalid,
				1,
			),
			// Its one account is on a hardware key, which can't sign text.
			(
				TestWallet {
					accounts: [vec![cannot_sign(9)], vec![cannot_sign(9)]],
					..phantom()
				},
				LinkFault::Unavailable,
				1,
			),
			// They went to another account while the server answered. The text is
			// for the first one, so nobody is asked to sign it.
			(
				TestWallet {
					accounts: [vec![account(9)], vec![account(4)]],
					signs: Ok(4),
					..phantom()
				},
				LinkFault::WrongAccount,
				2,
			),
			(
				TestWallet {
					signs: Err(LinkFault::Cancelled),
					..phantom()
				},
				LinkFault::Cancelled,
				3,
			),
			// The server wouldn't know this text.
			(
				TestWallet {
					adds: "Signed with Phantom: ",
					..phantom()
				},
				LinkFault::Invalid,
				3,
			),
			// Another key's signature never gets to the server.
			(
				TestWallet {
					signs: Ok(4),
					..phantom()
				},
				LinkFault::WrongAccount,
				3,
			),
		] {
			// Each on a page of its own.
			let got = std::thread::scope(|scope| scope.spawn(|| link(wallet)).join());
			assert_eq!(got.unwrap(), (Err(fault), questions));
		}
	}

	#[test]
	fn the_first_account_that_can_be_paid_and_can_sign_gets_the_link() {
		let bitcoin = AccountSays {
			address: "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq".to_owned(),
			chains: vec!["bitcoin:mainnet".to_owned()],
			..account(1)
		};
		let unreadable = AccountSays {
			address: "0x52908400098527886E0F7030069857D2E4169EE7".to_owned(),
			..account(2)
		};
		// The same key, once for each cluster.
		let on_mainnet = AccountSays {
			chains: vec!["solana:mainnet".to_owned()],
			..account(9)
		};
		let accounts = vec![
			bitcoin,
			unreadable,
			cannot_sign(3),
			on_mainnet,
			account(9),
			account(4),
		];
		arrive(TestWallet {
			accounts: [accounts.clone(), accounts],
			..TestWallet::named(PHANTOM)
		});
		let answer = start(PHANTOM);
		advance(Duration::from_secs(10));
		assert_eq!(answer.take(), Some(Ok(())));
		let address = key(9).address().to_string();
		let asked = asked();
		assert_eq!(asked[1], format!("challenge {address}"));
		// Some wallets refuse any other object than the one they have for this.
		let signs = format!("sign {address} on {PAYOUT_CHAIN}: ");
		assert!(asked[2].starts_with(&signs), "{}", asked[2]);
	}

	#[test]
	fn only_the_servers_own_text_and_a_whole_signature_make_a_proof() {
		let (address, text) = (key(9).address(), "Verily payout wallet\n");
		let signed = |text: &str| Signed {
			text: text.as_bytes().to_vec(),
			signature: key(9).sign(text.as_bytes()).as_bytes().to_vec(),
		};
		let fault = |signed| proof(&address, text, &signed).err();
		assert_eq!(fault(signed(text)), None);
		for other in ["", "Verily payout wallet", "Verily payout wallet\n\n"] {
			assert_eq!(fault(signed(other)), Some(LinkFault::Invalid), "{other:?}");
		}
		for length in [0, 63, 65] {
			let mut signed = signed(text);
			signed.signature.resize(length, 0);
			assert_eq!(fault(signed), Some(LinkFault::Invalid), "{length}");
		}
		let mut changed = signed(text);
		changed.signature[0] ^= 1;
		assert_eq!(fault(changed), Some(LinkFault::WrongAccount));
	}

	#[test]
	fn a_server_that_refuses_ends_the_link() {
		for (question, questions) in [("challenge", 2), ("store", 4)] {
			let got = std::thread::spawn(move || {
				server_refuses(question);
				link(TestWallet::named(PHANTOM))
			});
			assert_eq!(got.join().unwrap(), (Err(LinkFault::Failed), questions));
		}
	}

	#[test]
	fn a_wallet_that_never_answers_gets_two_minutes_for_each_question() {
		let slow = |takes| TestWallet {
			takes: Duration::from_secs(takes),
			..TestWallet::named(PHANTOM)
		};
		arrive(slow(600));
		let answer = start(PHANTOM);
		advance(PATIENCE - Duration::from_secs(1));
		assert_eq!(answer.take(), None);
		advance(Duration::from_secs(1));
		assert_eq!(answer.take(), Some(Err(LinkFault::TimedOut)));
		// What it says then comes too late to be used.
		advance(Duration::from_secs(600));
		assert_eq!(asked(), ["connect Phantom"]);

		leave(PHANTOM);
		arrive(slow(119));
		let answer = start(PHANTOM);
		advance(Duration::from_secs(300));
		assert_eq!(answer.take(), Some(Ok(())));
	}

	#[test]
	fn a_wallet_that_left_can_not_be_asked() {
		arrive(TestWallet::named(PHANTOM));
		let chosen = wallets(Purpose::Link).remove(0);
		leave(PHANTOM);
		assert_eq!(wallets(Purpose::Link), []);
		set_clock(1_800_000_000_000);
		let answer = Rc::new(RefCell::new(None));
		let heard = answer.clone();
		start_link(
			chosen,
			|| true,
			move |result| *heard.borrow_mut() = Some(result),
		);
		advance(Duration::ZERO);
		assert_eq!(answer.take(), Some(Err(LinkFault::Unavailable)));
		assert!(asked().is_empty());
	}

	/// The names of the wallets that are offered.
	fn names() -> Vec<String> {
		let wallets = wallets(Purpose::Link).into_iter();
		wallets.map(|wallet| wallet.id).collect()
	}

	/// A wallet called `name` that says something else than most.
	fn odd(name: &'static str, change: impl FnOnce(&mut WalletSays)) -> TestWallet {
		let mut wallet = TestWallet::named(name);
		wallet.says.as_mut().map(change);
		wallet
	}

	#[test]
	fn only_a_wallet_that_can_sign_for_the_payout_chain_is_offered() {
		assert_eq!(discoveries(), 0);
		let version = |version: &str| Some(version.to_owned());
		for wallet in [
			odd("Another cluster", |it| {
				it.chains = vec!["solana:mainnet".to_owned()];
			}),
			odd("No chain", |it| it.chains.clear()),
			odd("Nobody can connect", |it| it.connects = None),
			odd("Signs no text", |it| it.signs = None),
			odd("From the future", |it| it.signs = version("2.0.0")),
			odd("From the far future", |it| it.connects = version("10.0.0")),
			TestWallet {
				says: None,
				..TestWallet::named("Throws")
			},
			TestWallet::named("First"),
		] {
			arrive(wallet);
		}
		assert_eq!(names(), ["First"]);
		arrive(odd("Second", |it| {
			it.chains.insert(0, "bitcoin:mainnet".to_owned());
			it.signs = version("1.1.0");
		}));
		assert_eq!(names(), ["First", "Second"]);
		leave("First");
		assert_eq!(names(), ["Second"]);
		assert_eq!(discoveries(), 1, "the page is asked once");
	}

	#[test]
	fn of_two_wallets_with_one_name_the_first_that_can_link_counts() {
		let with = |seed| TestWallet {
			accounts: [vec![account(seed)], vec![account(seed)]],
			signs: Ok(seed),
			..TestWallet::named(PHANTOM)
		};
		// The same wallet, for another chain.
		arrive(odd(PHANTOM, |it| it.chains = vec!["sui:devnet".to_owned()]));
		assert_eq!(names(), <[&str; 0]>::default());
		arrive(with(5));
		arrive(with(6));
		assert_eq!(names(), [PHANTOM]);
		let answer = start(PHANTOM);
		advance(Duration::from_secs(10));
		assert_eq!(answer.take(), Some(Ok(())));
		assert_eq!(asked()[1], format!("challenge {}", key(5).address()));
	}

	#[test]
	fn a_wallets_name_can_not_break_or_turn_the_text_around_it() {
		for (name, shown) in [
			("Phantom", Some("Phantom")),
			("  Trust\n\tWallet ", Some("Trust Wallet")),
			("Кошелёк 2", Some("Кошелёк 2")),
			("\u{202e}motnahP\u{202c}", Some("motnahP")),
			("Pay\u{2066}Pal\u{200f}\u{61c}", Some("PayPal")),
			("A\u{0}B\u{7f}C", Some("ABC")),
			("", None),
			(" \n ", None),
			("\u{202e}\u{2069}", None),
			("\u{200b}\u{2003}…", None),
			(
				"The wallet with by far the longest name",
				Some("The wallet with by far the longe"),
			),
			(
				"Thirty-one letters and a blank. And more",
				Some("Thirty-one letters and a blank."),
			),
		] {
			assert_eq!(shown_name(name).as_deref(), shown, "{name:?}");
		}
	}

	#[test]
	fn a_wallet_can_say_no_in_its_own_words() {
		for (code, said, fault_is) in [
			(Some(4001.0), "", LinkFault::Cancelled),
			(Some(4001.0), "Internal error", LinkFault::Cancelled),
			(None, "User rejected the request.", LinkFault::Cancelled),
			(None, "Approval Denied", LinkFault::Cancelled),
			(None, "The user canceled", LinkFault::Cancelled),
			(
				Some(-32603.0),
				"Declined by the person",
				LinkFault::Cancelled,
			),
			(Some(-32603.0), "Internal error", LinkFault::Failed),
			(None, "", LinkFault::Failed),
		] {
			assert_eq!(fault(code, said), fault_is, "{code:?} {said:?}");
		}
	}

	/// What comes of a payment. The server's own refusal has no fault.
	type Paid = Result<Option<String>, Option<LinkFault>>;

	fn told(result: Result<Option<String>, StepFault>) -> Paid {
		result.map_err(|fault| match fault {
			StepFault::Unsent(fault) => Some(fault),
			StepFault::Refused(_) => None,
		})
	}

	/// Funds a reward with the wallet called `name`, for as long as `signed_in`.
	/// The answer is there once it's known.
	fn fund(name: &str, signed_in: impl Fn() -> bool + 'static) -> Rc<RefCell<Option<Paid>>> {
		let wallets = wallets(Purpose::Pay);
		let chosen = wallets.into_iter().find(|wallet| wallet.id == name);
		let answer = Rc::new(RefCell::new(None));
		let heard = answer.clone();
		let done = move |result| {
			assert_eq!(heard.replace(Some(told(result))), None, "it answers once");
		};
		start_fund(chosen.unwrap(), "river".to_owned(), 3, signed_in, done);
		answer
	}

	/// What comes of funding a reward with `wallet`, and what was asked for it.
	fn funded(wallet: TestWallet) -> (Paid, Vec<String>) {
		set_clock(1_800_000_000_000);
		let name = wallet.name;
		arrive(wallet);
		let answer = fund(name, || true);
		advance(Duration::from_mins(5));
		(answer.take().expect("it has answered"), asked())
	}

	/// Runs a test on a page of its own.
	fn alone<T: Send + 'static>(test: impl FnOnce() -> T + Send + 'static) -> T {
		std::thread::spawn(test).join().unwrap()
	}

	fn address(seed: u8) -> String {
		key(seed).address().to_string()
	}

	/// What makes the only `accounts` of a wallet.
	fn sharing(accounts: Vec<AccountSays>) -> TestWallet {
		TestWallet {
			accounts: [accounts.clone(), accounts],
			..TestWallet::named(PHANTOM)
		}
	}

	fn only_links(seed: u8) -> AccountSays {
		AccountSays {
			features: vec![SIGN_MESSAGE.to_owned(), "solana:signTransaction".to_owned()],
			..account(seed)
		}
	}

	fn on_mainnet(seed: u8) -> AccountSays {
		AccountSays {
			chains: vec!["solana:mainnet".to_owned()],
			..account(seed)
		}
	}

	#[test]
	fn the_first_account_that_can_pay_signs_and_sends_the_servers_transaction() {
		let accounts = vec![only_links(3), on_mainnet(9), account(9), account(4)];
		let (answer, asked) = funded(sharing(accounts));
		assert_eq!(answer, Ok(Some(signed_by(9))));
		let account = address(9);
		assert_eq!(
			asked,
			[
				"connect Phantom".to_owned(),
				format!("prepare funding river 3 {account}"),
				format!("send the transaction as {account} on solana:devnet"),
			]
		);
	}

	/// Each of these is certain, so the page says that nothing was sent.
	#[test]
	fn a_payment_that_no_wallet_sent_says_why() {
		let phantom = || TestWallet::named(PHANTOM);
		let moved = [vec![account(9)], vec![account(4)]];
		for (wallet, fault, questions) in [
			(
				TestWallet {
					connects: Err(LinkFault::Cancelled),
					..phantom()
				},
				LinkFault::Cancelled,
				1,
			),
			(
				TestWallet {
					connects: Err(LinkFault::Failed),
					..phantom()
				},
				LinkFault::Failed,
				1,
			),
			(sharing(vec![]), LinkFault::Invalid, 1),
			(sharing(vec![only_links(9)]), LinkFault::Unavailable, 1),
			(sharing(vec![on_mainnet(9)]), LinkFault::Unavailable, 1),
			// They went to another account while the server answered, and the
			// transaction is for the first one.
			(
				TestWallet {
					accounts: moved,
					..phantom()
				},
				LinkFault::WrongAccount,
				2,
			),
			(
				TestWallet {
					sends: Err((Some(4001.0), "")),
					..phantom()
				},
				LinkFault::Cancelled,
				3,
			),
			(
				TestWallet {
					sends: Err((None, "User rejected the request.")),
					..phantom()
				},
				LinkFault::Cancelled,
				3,
			),
		] {
			let (answer, asked) = alone(|| funded(wallet));
			assert_eq!((answer, asked.len()), (Err(Some(fault)), questions));
		}
		let (answer, asked) = alone(|| {
			server_refuses("prepare");
			funded(TestWallet::named(PHANTOM))
		});
		assert_eq!((answer, asked.len()), (Err(None), 2));
	}

	#[test]
	fn whatever_else_a_wallet_says_may_have_been_sent() {
		let answers: [(&str, Sends); 12] = [
			("nothing", Ok(|_, _| None)),
			("no bytes", Ok(|_, _| Some(vec![]))),
			("too few bytes", Ok(|_, _| Some(vec![7; 63]))),
			("too many bytes", Ok(|_, _| Some(vec![7; 65]))),
			("no signature", Ok(|_, _| Some(vec![7; 64]))),
			("another key", Ok(|_, bytes| signature(&key(4), bytes))),
			// It put something of its own into the transaction.
			(
				"other bytes",
				Ok(|key, bytes| signature(key, &[bytes, b"fee"].concat())),
			),
			("no words", Err((None, ""))),
			("an error", Err((Some(-32603.0), "Internal error"))),
			("the network", Err((Some(-32003.0), "Transaction rejected"))),
			(
				"its words",
				Err((None, "The network denied this transaction")),
			),
			(
				"too late",
				Err((None, "Request was cancelled after 30 seconds")),
			),
		];
		for (case, sends) in answers {
			let (answer, asked) = alone(move || {
				funded(TestWallet {
					sends,
					..TestWallet::named(PHANTOM)
				})
			});
			assert_eq!((answer, asked.len()), (Ok(None), 3), "{case}");
		}
	}

	#[test]
	fn a_wallet_that_never_says_what_it_did_may_have_sent_it() {
		set_clock(1_800_000_000_000);
		let slow = |sends_in| TestWallet {
			sends_in: Duration::from_secs(sends_in),
			..TestWallet::named(PHANTOM)
		};
		arrive(slow(600));
		let answer = fund(PHANTOM, || true);
		// It connects in a second, and the server takes another.
		advance(Duration::from_secs(1) + PATIENCE);
		assert_eq!(answer.take(), None);
		advance(Duration::from_secs(1));
		assert_eq!(answer.take(), Some(Ok(None)));
		// What it says then comes too late to be used.
		advance(Duration::from_secs(600));
		leave(PHANTOM);

		let (answer, _) = funded(slow(119));
		assert!(matches!(answer, Ok(Some(_))));
		leave(PHANTOM);

		// Without an account, it never got anything to send.
		let (answer, asked) = funded(TestWallet {
			takes: Duration::from_secs(600),
			..TestWallet::named(PHANTOM)
		});
		assert_eq!(answer, Err(Some(LinkFault::TimedOut)));
		assert_eq!(asked, ["connect Phantom"]);
	}

	/// Whoever signs in next has nothing to do with it.
	#[test]
	fn a_payment_ends_with_the_session_it_was_asked_in() {
		for (signs_out_after, asked_by_then) in [
			(Duration::from_millis(500), &["connect "][..]),
			(Duration::from_millis(1_500), &["connect ", "prepare "][..]),
		] {
			alone(move || {
				set_clock(1_800_000_000_000);
				arrive(TestWallet::named(PHANTOM));
				let signed_in = Rc::new(Cell::new(true));
				let session = signed_in.clone();
				let answer = fund(PHANTOM, move || session.get());
				advance(signs_out_after);
				signed_in.set(false);
				advance(Duration::from_mins(5));
				assert_eq!(answer.take(), Some(Err(Some(LinkFault::Failed))));
				let asked = asked();
				assert_eq!(asked.len(), asked_by_then.len(), "{asked:?}");
				assert!(
					asked
						.iter()
						.zip(asked_by_then)
						.all(|(it, by)| it.starts_with(by))
				);
			});
		}
	}

	#[test]
	fn a_second_payment_waits_for_the_first_to_end() {
		set_clock(1_800_000_000_000);
		arrive(TestWallet::named(PHANTOM));
		arrive(TestWallet::named("Solflare"));
		let first = fund(PHANTOM, || true);
		let second = fund("Solflare", || true);
		// It moves nothing, so a link can go on beside it.
		let link = start(PHANTOM);
		advance(Duration::ZERO);
		assert_eq!(second.take(), Some(Err(Some(LinkFault::Failed))));
		advance(Duration::from_secs(10));
		assert!(matches!(first.take(), Some(Ok(Some(_)))));
		assert_eq!(link.take(), Some(Ok(())));
		assert!(!was_asked("connect Solflare"));

		// However the last one ended.
		for connects in [Err(LinkFault::Cancelled), Ok(())] {
			leave("Solflare");
			arrive(TestWallet {
				connects,
				..TestWallet::named("Solflare")
			});
			let next = fund("Solflare", || true);
			advance(Duration::from_secs(10));
			assert_eq!(next.take().unwrap().is_ok(), connects.is_ok());
		}
	}

	/// A wallet can lose what it had between two questions, and a server can send
	/// what nobody can read.
	#[test]
	fn what_no_wallet_was_given_is_certain() {
		set_clock(1_800_000_000_000);
		let ours = transaction_for(key(9).address());
		let others = transaction_for(key(4).address());
		for (sends, transaction, fault) in [
			(None, ours.as_str(), LinkFault::Unavailable),
			(Some("1.0.0"), "not base64!", LinkFault::Invalid),
			(Some("1.0.0"), "dGhlIHRyYW5zYWN0aW9u", LinkFault::Invalid),
			// Another account would have to sign this one, and pay for it.
			(Some("1.0.0"), others.as_str(), LinkFault::Invalid),
		] {
			let transaction = transaction.to_owned();
			let wallet = odd(PHANTOM, |it| it.sends = sends.map(ToOwned::to_owned));
			let mut payer = Payer {
				wallet: PageWallet(wallet),
				account: Some(key(9).address()),
			};
			let answer = Rc::new(RefCell::new(None));
			let heard = answer.clone();
			Executor::spawn_local(async move {
				let sent = payer.sign_and_send(transaction).await;
				*heard.borrow_mut() = Some(sent);
			});
			advance(Duration::from_secs(10));
			assert_eq!(answer.take(), Some(Err(fault)));
			assert!(asked().is_empty());
		}
	}

	#[test]
	fn a_wallet_is_offered_only_for_what_it_can_do() {
		let version = |version: &str| Some(version.to_owned());
		for (wallet, offered) in [
			(TestWallet::named("Both"), [true, true]),
			(odd("Never pays", |it| it.sends = None), [true, false]),
			(odd("Never links", |it| it.signs = None), [false, true]),
			(
				odd("Pays later", |it| it.sends = version("2.0.0")),
				[true, false],
			),
			(odd("Old", |it| it.transactions = vec![]), [true, false]),
			(odd("New", |it| it.transactions = vec![1.0]), [true, false]),
			(
				odd("All", |it| it.transactions = vec![1.0, 0.0]),
				[true, true],
			),
			(odd("Alone", |it| it.connects = None), [false, false]),
			(
				odd("Mainnet", |it| {
					it.chains = vec!["solana:mainnet".to_owned()]
				}),
				[false, false],
			),
		] {
			let name = wallet.name;
			arrive(wallet);
			let has = |purpose| wallets(purpose).iter().any(|wallet| wallet.id == name);
			assert_eq!([has(Purpose::Link), has(Purpose::Pay)], offered, "{name}");
		}
		assert_eq!(discoveries(), 1, "the page is asked once");
	}

	/// Each of these has a part of what the other one lacks.
	#[test]
	fn of_two_wallets_with_one_name_the_first_that_can_do_it_counts() {
		set_clock(1_800_000_000_000);
		let of = |seed, change: fn(&mut WalletSays)| {
			let mut wallet = odd(PHANTOM, change);
			wallet.accounts = [vec![account(seed)], vec![account(seed)]];
			wallet.signs = Ok(seed);
			wallet
		};
		arrive(of(5, |it| it.sends = None));
		arrive(of(6, |it| it.signs = None));
		arrive(of(7, |_| {}));
		for purpose in [Purpose::Link, Purpose::Pay] {
			let names = wallets(purpose).into_iter().map(|wallet| wallet.id);
			assert_eq!(names.collect::<Vec<_>>(), [PHANTOM]);
		}
		let link = start(PHANTOM);
		advance(Duration::from_secs(10));
		assert_eq!(link.take(), Some(Ok(())));
		assert_eq!(asked()[1], format!("challenge {}", address(5)));
		let paid = fund(PHANTOM, || true);
		advance(Duration::from_secs(10));
		assert!(matches!(paid.take(), Some(Ok(Some(_)))));
		assert_eq!(
			asked()[1],
			format!("prepare funding river 3 {}", address(6))
		);
	}

	#[test]
	fn only_words_that_say_nothing_else_say_no_to_a_transaction() {
		for (code, said, fault) in [
			(Some(4001.0), "", LinkFault::Cancelled),
			(None, "User rejected the request.", LinkFault::Cancelled),
			(Some(-32603.0), "user declined", LinkFault::Cancelled),
			(None, "User denied the transaction", LinkFault::Cancelled),
			// It was sent before the person had enough of waiting.
			(
				None,
				"User cancelled waiting for confirmation",
				LinkFault::Failed,
			),
			(
				None,
				"User rejected the request to wait for confirmation",
				LinkFault::Failed,
			),
			(None, "The user canceled", LinkFault::Failed),
			(None, "Transaction rejected", LinkFault::Failed),
			(
				None,
				"Rejected: the user has too little SOL",
				LinkFault::Failed,
			),
			(Some(-32603.0), "Internal error", LinkFault::Failed),
			(None, "", LinkFault::Failed),
		] {
			assert_eq!(send_fault(code, said), fault, "{code:?} {said:?}");
		}
	}
}
