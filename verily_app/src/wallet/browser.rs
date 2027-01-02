//! Links the payout wallet through a wallet in this browser: an extension on a
//! computer, or the wallet app whose own browser this is.
//!
//! The wallet signs the server's text, and that is all. Nothing here moves money.

use std::cell::RefCell;
use std::future::poll_fn;
use std::pin::pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::query::try_sleep;
use leptoskit::reactive::ArcRwSignal;
use leptoskit::reactive::Executor;
use solana_kit_core::Address;
use solana_kit_core::Signature;
use verily_shared::text::unsafe_display_char;

use super::BrowserWallet;
use super::LinkFault;
use super::PAYOUT_CHAIN;
use super::PayoutLinkProof;
use super::only_in;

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

/// The code of a request that somebody declined, which wallets share with those
/// of other chains.
const DECLINED: f64 = 4001.0;

/// What a wallet says about itself, as far as a link depends on it.
#[derive(Clone)]
pub(crate) struct WalletSays {
	pub name: String,
	pub chains: Vec<String>,
	/// The version of what connects, if it has that.
	pub connects: Option<String>,
	/// The version of what signs text, if it has that.
	pub signs: Option<String>,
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

/// The wallets of this page that can link, from the first time somebody needs one
/// until the page closes.
struct Wallets {
	shown: ArcRwSignal<Vec<BrowserWallet>>,
	/// The same ones, to ask.
	usable: Rc<RefCell<Vec<(BrowserWallet, PageWallet)>>>,
}

thread_local! {
	static WALLETS: Wallets = Wallets::discover();
}

impl Wallets {
	fn discover() -> Self {
		let shown = ArcRwSignal::new(Vec::new());
		let usable = Rc::new(RefCell::new(Vec::new()));
		let (show, keep) = (shown.clone(), usable.clone());
		page::hear_wallets(move |all| {
			let usable = usable_in(all);
			let wallets = usable.iter().map(|(wallet, _)| wallet.clone()).collect();
			keep.replace(usable);
			show.set(wallets);
		});
		Self { shown, usable }
	}

	fn find(&self, chosen: &BrowserWallet) -> Option<PageWallet> {
		let usable = self.usable.borrow();
		let found = usable.iter().find(|(wallet, _)| wallet.id == chosen.id);
		found.map(|(_, wallet)| wallet.clone())
	}
}

/// See [`super::browser_wallets`].
pub(super) fn wallets() -> Vec<BrowserWallet> {
	WALLETS.with(|wallets| wallets.shown.clone()).get()
}

/// The wallets that can link, in the order they came. The first one of a name
/// counts. Some wallets register once for each chain, all with the same name.
fn usable_in(all: Vec<PageWallet>) -> Vec<(BrowserWallet, PageWallet)> {
	let mut usable: Vec<(BrowserWallet, PageWallet)> = Vec::new();
	for wallet in all {
		let Some(says) = wallet.says().filter(can_link) else {
			continue;
		};
		if usable.iter().all(|(other, _)| other.id != says.name) {
			let name = shown_name(&says.name);
			usable.push((
				BrowserWallet {
					id: says.name,
					name,
				},
				wallet,
			));
		}
	}
	usable
}

/// Whether the wallet signs text for an account that can be paid. What else it
/// has doesn't matter.
fn can_link(says: &WalletSays) -> bool {
	let speaks = |version: &Option<String>| version.as_ref().is_some_and(|it| it.starts_with("1."));
	on_payout_chain(&says.chains) && speaks(&says.connects) && speaks(&says.signs)
}

fn on_payout_chain(chains: &[String]) -> bool {
	chains.iter().any(|chain| chain == PAYOUT_CHAIN)
}

/// Those of a wallet's `accounts` that can be paid and can sign text. A wallet
/// for several chains has others, too.
fn payable(accounts: Vec<PageAccount>) -> impl Iterator<Item = (Address, PageAccount)> {
	accounts.into_iter().filter_map(|account| {
		let says = account.says()?;
		let signs = says.features.iter().any(|feature| feature == SIGN_MESSAGE);
		let address = says.address.parse().ok()?;
		(signs && on_payout_chain(&says.chains)).then_some((address, account))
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
	let wallet = WALLETS.with(|wallets| wallets.find(chosen));
	let wallet = wallet.ok_or(LinkFault::Unavailable)?;
	let accounts = in_time(wallet.connect()).await?;
	if accounts.is_empty() {
		return Err(LinkFault::Invalid);
	}
	let (address, _) = payable(accounts).next().ok_or(LinkFault::Unavailable)?;
	only_in(same_session)?;
	let text = page::challenge(address.to_string())
		.await
		.map_err(|_| LinkFault::Failed)?;
	// The text names this account, and the wallet may have moved to another since.
	// Some only sign for the very account that they have right now.
	let (_, account) = payable(wallet.accounts())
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
	let declined = code == Some(DECLINED)
		|| ["reject", "declin", "denied", "deny", "cancel"]
			.iter()
			.any(|word| said.contains(word));
	if declined {
		LinkFault::Cancelled
	} else {
		LinkFault::Failed
	}
}

#[cfg(test)]
mod tests {
	use super::test_page::TestWallet;
	use super::test_page::account;
	use super::test_page::arrive;
	use super::test_page::asked;
	use super::test_page::discoveries;
	use super::test_page::key;
	use super::test_page::leave;
	use super::test_page::server_refuses;
	use super::test_page::text_for;
	use super::*;
	use crate::test_runtime::advance;
	use crate::test_runtime::set_clock;

	const PHANTOM: &str = "Phantom";

	/// Links the wallet called `name`. The answer is there once it's known.
	fn start(name: &str) -> Rc<RefCell<Option<Result<(), LinkFault>>>> {
		set_clock(1_800_000_000_000);
		let wallets = wallets();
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
		let chosen = wallets().remove(0);
		leave(PHANTOM);
		assert_eq!(wallets(), []);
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
		wallets().into_iter().map(|wallet| wallet.id).collect()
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
}
