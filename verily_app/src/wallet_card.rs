//! The card in Me that says whether rewards have a wallet to go to, and links
//! one.
//!
//! It does not show an address, a key, or a signature.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryHandle;
use leptoskit::query::use_query_client;
use leptoskit::reactive::batch;
use leptoskit::rpc::FnError;
use verily_ink::sketches;

use crate::chrome;
use crate::follow::At;
use crate::follow::Follow;
use crate::handoff::Device;
use crate::handoff::device;
use crate::handoff::in_a_phones_browser;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::WalletLink;
use crate::ops::ListMyPayouts;
use crate::ops::WalletStatus;
use crate::state::query_scope;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;
use crate::wallet::BrowserWallet;
use crate::wallet::LinkFault;
use crate::wallet::begin_link;
use crate::wallet::browser_wallets;
use crate::wallet::mobile_link_supported;

/// Where rewards go: linked or not, in plain words, with the way to link a
/// wallet where Verily can reach one.
#[component]
pub(crate) fn WalletCard(wallet: QueryHandle<WalletLink, FnError>) -> Element {
	let l10n = use_l10n();
	let linking = Linking::new();
	let wallets = match device() {
		Device::Browser => browser_wallets(),
		Device::Phone | Device::Desktop => Vec::new(),
	};
	let can_link = mobile_link_supported() || !wallets.is_empty();
	let linked = wallet.data().is_some_and(|link| link.linked) || linking.linked_here.get();
	let title = if linked {
		l10n.me_wallet_linked()
	} else {
		l10n.me_wallet_unlinked_title()
	};
	let says = match (linked, can_link) {
		(true, _) => None,
		(false, true) => Some(l10n.me_wallet_unlinked_body()),
		(false, false) => Some(no_wallet(&l10n)),
	};
	let several = wallets.len() > 1;
	let choices = (several && linking.choosing.get()).then(|| linking.choices(&wallets));
	let button = can_link.then(|| linking.button(linked, &wallets));
	let fault = linking.fault.get().map(|fault| wallet_fault(&l10n, fault));
	chrome::RoleCard(
		Role::Reward,
		405,
		Fragment::new()
			.with(
				View()
					.class("flex flex-row items-center gap-3")
					.child(sketches::coin(32.0, 407))
					.child(
						View()
							.class("flex flex-col flex-1 gap-1")
							.child(chrome::Title(l10n.me_wallet_title()))
							.child(linking.follow.at(At::Answer, chrome::Label(title))),
					),
			)
			.with(says.map(chrome::Body))
			.with(button)
			.with(choices)
			.with(fault.map(|fault| chrome::Body(fault).role(AriaRole::Alert))),
	)
}

/// One link at a time. It goes on while somebody is on another page, and the card
/// knows how it went when they come back.
#[derive(Clone)]
struct Linking {
	client: QueryClient,
	busy: RwSignal<bool>,
	fault: RwSignal<Option<LinkFault>>,
	/// The server may not have said so yet.
	linked_here: RwSignal<bool>,
	/// Whether the wallets to choose from are open.
	choosing: RwSignal<bool>,
	follow: Follow,
}

impl Linking {
	fn new() -> Self {
		Self {
			client: use_query_client(),
			busy: remember("me.wallet.linking", || false),
			fault: remember("me.wallet.fault", || None),
			linked_here: remember("me.wallet.linked_here", || false),
			choosing: remember("me.wallet.choosing", || false),
			follow: Follow::of("me.wallet"),
		}
	}

	/// The button that links. With several `wallets` in this browser, it opens and
	/// closes the choice between them instead.
	fn button(&self, linked: bool, wallets: &[BrowserWallet]) -> Element {
		let l10n = use_l10n();
		let several = wallets.len() > 1;
		let button = if self.busy.get() {
			chrome::Waiting(l10n.me_wallet_linking(), !linked)
		} else {
			let only = wallets.first().cloned();
			let linking = self.clone();
			let press = move || {
				if several {
					linking.choose();
				} else {
					linking.start(only.clone());
				}
			};
			if linked {
				chrome::Quiet(l10n.me_wallet_change(), press, false, 407)
			} else {
				chrome::Primary(l10n.me_wallet_link(), press, false, 407)
			}
		};
		let button = self.follow.at(At::Button, button);
		if several {
			button.aria_expanded(self.choosing.get())
		} else {
			button
		}
	}

	/// A button for each of the `wallets`, with the wallet's own name.
	fn choices(&self, wallets: &[BrowserWallet]) -> Element {
		let l10n = use_l10n();
		let busy = self.busy.get();
		let buttons = wallets.iter().enumerate().map(|(index, wallet)| {
			let name = wallet.name.as_deref().unwrap_or(l10n.me_wallet_unnamed());
			let button = if busy {
				chrome::Waiting(name, false)
			} else {
				let (linking, wallet) = (self.clone(), wallet.clone());
				let press = move || linking.start(Some(wallet.clone()));
				chrome::Quiet::builder().label(name).on_press(press).build()
			};
			let button = button.key(&wallet.id);
			// The choice starts here, so this is where it takes the focus.
			if index == 0 {
				self.follow.at(At::Form, button)
			} else {
				button
			}
		});
		View()
			.class(theme::STACK)
			.child(chrome::Label(l10n.me_wallet_choose()))
			.child(
				View()
					.class(theme::ROW)
					.role(AriaRole::Group)
					.aria_label(l10n.me_wallet_choose())
					.children(buttons),
			)
	}

	/// Opens the choice at its first wallet, or closes it again.
	fn choose(&self) {
		let opens = !self.choosing.get_untracked();
		self.choosing.set(opens);
		self.follow.to(if opens { At::Form } else { At::Button });
	}

	fn start(&self, chosen: Option<BrowserWallet>) {
		// A second tap can arrive before the next frame shows that it waits.
		if self.busy.get_untracked() {
			return;
		}
		self.follow.here();
		batch(|| {
			self.busy.set(true);
			self.fault.set(None);
		});
		let (busy, linking) = (self.busy, self.clone());
		// What a page remembers goes when its session ends. Whoever signs in next has
		// a card of their own.
		let same_session = move || busy.try_get_untracked().is_some();
		begin_link(chosen, same_session, move |result| linking.finish(result));
	}

	fn finish(&self, result: Result<(), LinkFault>) {
		let linked = result.is_ok();
		batch(|| {
			self.busy.set(false);
			self.fault.set(result.err());
			if linked {
				self.linked_here.set(true);
				self.choosing.set(false);
			}
		});
		// After a failure the pressed button still has the focus.
		if linked {
			let client = &self.client;
			drop(client.invalidate_scope(&query_scope::<WalletStatus>()));
			// A reward that waited for a wallet is on its way now.
			drop(client.invalidate_scope(&query_scope::<ListMyPayouts>()));
			self.follow.answered(At::Answer);
		}
	}
}

/// What somebody can do about it where Verily reaches no wallet.
fn no_wallet(l10n: &L10n) -> &'static str {
	if in_a_phones_browser() {
		l10n.me_wallet_none_on_phone()
	} else if device() == Device::Browser {
		l10n.me_wallet_none_on_computer()
	} else {
		l10n.me_wallet_unsupported()
	}
}

fn wallet_fault(l10n: &L10n, fault: LinkFault) -> &'static str {
	match fault {
		LinkFault::Unsupported => l10n.me_wallet_unsupported(),
		LinkFault::Unavailable if device() == Device::Browser => {
			l10n.me_wallet_failure_in_browser()
		}
		LinkFault::Unavailable => l10n.me_wallet_failure_unavailable(),
		LinkFault::Cancelled => l10n.me_wallet_failure_cancelled(),
		LinkFault::TimedOut => l10n.me_wallet_failure_timed_out(),
		LinkFault::Invalid => l10n.me_wallet_failure_invalid_response(),
		LinkFault::WrongAccount => l10n.me_wallet_failure_wrong_account(),
		LinkFault::Failed => l10n.me_wallet_failure_failed(),
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::Ordering;
	use std::time::Duration;

	use leptoskit::native::NativeEvent;
	use leptoskit::yoga::NodeId;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::follow::tests::Led;
	use crate::handoff::Phone;
	use crate::handoff::on;
	use crate::handoff::on_phone;
	use crate::model::PayoutRow;
	use crate::model::PayoutStatus;
	use crate::partner_test::ButtonState;
	use crate::partner_test::Visit;
	use crate::partner_test::button;
	use crate::partner_test::serving;
	use crate::routes::Route;
	use crate::test_runtime::advance;
	use crate::test_runtime::set_clock;
	use crate::wallet::browser::test_page::TestWallet;
	use crate::wallet::browser::test_page::arrive;
	use crate::wallet::browser::test_page::asked;
	use crate::wallet::browser::test_page::discoveries;
	use crate::wallet::browser::test_page::leave;

	const LINK: &str = "Link a wallet";
	const CHANGE: &str = "Use a different wallet";
	const WAITING: &str = "Waiting for your wallet…";
	const LINKED: &str = "Wallet linked. Payouts go there now.";
	const UNLINKED: &str = "Link a wallet to get paid";
	const ON_COMPUTER: &str = "We found no Solana wallet in this browser. Add one and reload this page, or link one in Verily on Android.";
	const ON_PHONE: &str =
		"Open this page in your Solana wallet app's own browser, or link one in Verily on Android.";
	const IN_APP: &str = "Link one in a browser that has a Solana wallet, or in Verily on Android.";
	const CANCELLED: &str = "Linking was cancelled in your wallet.";

	fn knows(client: &QueryClient, linked: bool) {
		let scope = query_scope::<WalletStatus>();
		client.set_query_data(&scope, WalletStatus {}.into(), WalletLink { linked });
	}

	/// Me, for somebody without a wallet.
	fn me() -> Visit {
		set_clock(1_800_000_000_000);
		Visit::open(Route::Me, |client| knows(client, false))
	}

	/// Lets everything happen that takes less than this.
	fn pass(page: &mut Visit, seconds: u64) {
		advance(Duration::from_secs(seconds));
		page.ui.pump();
	}

	fn alerts(ui: &WidgetTester, words: &str) -> usize {
		ui.find_all(&Finder::aria_role(AriaRole::Alert, words))
			.len()
	}

	/// Where the focus goes from here on. A page that opens asks for it, too.
	fn led(page: &Visit) -> Led {
		let mut led = Led::default();
		assert_eq!(led.to(&page.ui), "Your proof and payouts");
		led
	}

	/// The element that a press on the button called `name` reaches.
	fn element(page: &Visit, name: &str) -> NodeId {
		let frame = page.ui.find(&button(name)).unwrap().frame;
		let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
		page.ui.surface().hit_test(x, y).unwrap()
	}

	#[test]
	fn a_browser_with_one_wallet_links_it_with_one_press() {
		let _browser = on(Device::Browser);
		arrive(TestWallet::named("Phantom"));
		let mut page = me();
		assert_eq!(page.state(LINK), [ButtonState::Ready]);
		assert_eq!((page.shows(UNLINKED), page.shows(ON_COMPUTER)), (1, 0));
		let mut led = led(&page);
		page.press(LINK, 0);
		assert_eq!(page.state(WAITING), [ButtonState::BUSY]);
		assert!(page.ui.find_all(&button("Phantom")).is_empty());
		assert!(led.stays(&page.ui));
		pass(&mut page, 10);
		assert_eq!((page.shows(LINKED), page.shows(UNLINKED)), (1, 0));
		assert_eq!(page.state(CHANGE), [ButtonState::Ready]);
		assert_eq!(led.to(&page.ui), LINKED);
		assert_eq!(asked().len(), 4);

		// The same press links another one.
		page.press(CHANGE, 0);
		assert_eq!(page.state(WAITING), [ButtonState::BUSY]);
		pass(&mut page, 10);
		assert_eq!(led.to(&page.ui), LINKED);
		assert_eq!(asked().len(), 4);
	}

	#[test]
	fn with_several_wallets_a_press_opens_a_button_for_each() {
		let _browser = on(Device::Browser);
		for name in ["Phantom", "Solflare", "\u{202e}\n"] {
			arrive(TestWallet::named(name));
		}
		let mut page = me();
		let offered = |page: &Visit| {
			["Phantom", "Solflare", "A wallet"]
				.iter()
				.flat_map(|name| page.state(name))
				.collect::<Vec<_>>()
		};
		let expanded =
			|page: &Visit, name| page.ui.find(&button(name)).unwrap().props.aria().expanded;
		assert_eq!(
			(offered(&page), expanded(&page, LINK)),
			(vec![], Some(false))
		);
		let mut led = led(&page);
		page.press(LINK, 0);
		assert_eq!(led.to(&page.ui), "Phantom");
		assert_eq!(offered(&page), [ButtonState::Ready; 3]);
		assert_eq!(expanded(&page, LINK), Some(true));
		// The same button closes them again.
		page.press(LINK, 0);
		assert_eq!(
			(offered(&page), led.to(&page.ui)),
			(vec![], LINK.to_owned())
		);
		assert!(asked().is_empty());

		page.press(LINK, 0);
		assert_eq!(led.to(&page.ui), "Phantom");
		let pressed = element(&page, "Solflare");
		page.press("Solflare", 0);
		// They all wait, and the pressed one keeps the focus.
		assert_eq!(page.state(WAITING), [ButtonState::BUSY]);
		assert_eq!(offered(&page), [ButtonState::BUSY; 3]);
		assert_eq!(element(&page, "Solflare"), pressed);
		assert!(led.stays(&page.ui));
		pass(&mut page, 10);
		assert_eq!(asked()[0], "connect Solflare");
		assert_eq!((page.shows(LINKED), offered(&page)), (1, vec![]));
		assert_eq!(led.to(&page.ui), LINKED);
		assert_eq!(expanded(&page, CHANGE), Some(false));
	}

	#[test]
	fn without_a_wallet_it_says_where_one_can_be_linked() {
		for (device, phone, says) in [
			(Device::Browser, None, ON_COMPUTER),
			(Device::Browser, Some(Phone::Iphone), ON_PHONE),
			(Device::Browser, Some(Phone::Android), ON_PHONE),
			(Device::Phone, Some(Phone::Iphone), IN_APP),
			(Device::Desktop, None, IN_APP),
		] {
			let _device = match phone {
				Some(phone) => on_phone(phone, device),
				None => on(device),
			};
			let mut page = me();
			let case = format!("{device:?} {phone:?}");
			assert_eq!(page.shows(UNLINKED), 1, "{case}");
			for line in [ON_COMPUTER, ON_PHONE, IN_APP] {
				let shown = usize::from(line == says);
				assert_eq!(page.shows(line), shown, "{case}: {line}");
			}
			assert!(page.ui.find_all(&button(LINK)).is_empty(), "{case}");

			// Whoever has a wallet needs no advice.
			knows(&page.client, true);
			page.ui.pump();
			assert_eq!((page.shows(LINKED), page.shows(says)), (1, 0), "{case}");
			assert!(page.ui.find_all(&button(CHANGE)).is_empty(), "{case}");
		}
	}

	#[test]
	fn an_app_never_asks_for_a_browsers_wallets() {
		arrive(TestWallet::named("Phantom"));
		for device in [Device::Phone, Device::Desktop] {
			let _app = on(device);
			let page = me();
			assert_eq!((page.shows(IN_APP), discoveries()), (1, 0), "{device:?}");
		}
	}

	#[test]
	fn a_wallet_that_comes_later_gets_its_button() {
		let _browser = on(Device::Browser);
		let mut page = me();
		assert_eq!(page.shows(ON_COMPUTER), 1);
		arrive(TestWallet::named("Phantom"));
		page.ui.pump();
		assert_eq!(page.shows(ON_COMPUTER), 0);
		assert_eq!(page.state(LINK), [ButtonState::Ready]);
		// A second one makes it a choice, which is open until it's gone again.
		arrive(TestWallet::named("Solflare"));
		page.ui.pump();
		page.press(LINK, 0);
		assert_eq!(page.state("Solflare"), [ButtonState::Ready]);
		leave("Phantom");
		page.ui.pump();
		assert!(page.state("Solflare").is_empty());
		page.press(LINK, 0);
		pass(&mut page, 10);
		assert_eq!(asked()[0], "connect Solflare");

		// Nobody listens twice, however often they come back.
		for _ in 0..3 {
			page.leave();
			page.enter();
		}
		assert_eq!(discoveries(), 1);
	}

	#[test]
	fn each_thing_that_can_go_wrong_is_read_out_beside_the_button_that_had_the_focus() {
		let phantom = || TestWallet::named("Phantom");
		let connects = |fault| TestWallet {
			connects: Err(fault),
			..phantom()
		};
		let _browser = on(Device::Browser);
		let mut page = me();
		for (wallet, says) in [
			(connects(LinkFault::Cancelled), CANCELLED),
			(
				connects(LinkFault::Unavailable),
				"That wallet didn't work here. Try another wallet or account.",
			),
			(
				connects(LinkFault::Invalid),
				"Your wallet sent back something we couldn't use. Try again.",
			),
			(
				connects(LinkFault::Failed),
				"We couldn't link your wallet. Try again.",
			),
			(
				TestWallet {
					signs: Ok(4),
					..phantom()
				},
				"Your wallet offered a different account. Choose the one you want paid, then try again.",
			),
			(
				TestWallet {
					takes: Duration::from_secs(900),
					..phantom()
				},
				"Your wallet didn't answer in time. Try again.",
			),
		] {
			arrive(wallet);
			page.ui.pump();
			let pressed = element(&page, LINK);
			let led = led(&page);
			page.press(LINK, 0);
			assert_eq!(page.state(WAITING), [ButtonState::BUSY], "{says}");
			assert_eq!(element(&page, WAITING), pressed, "{says}");
			pass(&mut page, 130);
			assert_eq!(
				(alerts(&page.ui, says), page.shows(LINKED)),
				(1, 0),
				"{says}"
			);
			// The focus stays on the button, which is ready again.
			assert_eq!(page.state(LINK), [ButtonState::Ready], "{says}");
			assert_eq!(element(&page, LINK), pressed, "{says}");
			assert!(led.stays(&page.ui), "{says}");
			// Another try takes the words away.
			page.press(LINK, 0);
			assert_eq!(alerts(&page.ui, says), 0, "{says}");
			pass(&mut page, 130);
			leave("Phantom");
		}
	}

	#[test]
	fn a_fault_leaves_the_choice_open_for_another_wallet() {
		let _browser = on(Device::Browser);
		arrive(TestWallet {
			connects: Err(LinkFault::Cancelled),
			..TestWallet::named("Phantom")
		});
		arrive(TestWallet::named("Solflare"));
		let mut page = me();
		page.press(LINK, 0);
		page.press("Phantom", 0);
		pass(&mut page, 10);
		assert_eq!(alerts(&page.ui, CANCELLED), 1);
		page.press("Solflare", 0);
		pass(&mut page, 10);
		assert_eq!((alerts(&page.ui, CANCELLED), page.shows(LINKED)), (0, 1));
	}

	#[test]
	fn two_presses_at_once_start_one_link() {
		let twice = |page: &mut Visit, names: [&str; 2]| {
			let targets = names.map(|name| element(page, name));
			for target in targets {
				page.ui
					.surface()
					.dispatch_event(target, &NativeEvent::Press);
			}
			pass(page, 10);
			let connects = asked().into_iter();
			connects.filter(|it| it.starts_with("connect")).count()
		};
		let _browser = on(Device::Browser);
		arrive(TestWallet::named("Phantom"));
		let mut page = me();
		assert_eq!(twice(&mut page, [LINK, LINK]), 1);
		// Nor do two wallets get asked.
		arrive(TestWallet::named("Solflare"));
		page.ui.pump();
		page.press(CHANGE, 0);
		assert_eq!(twice(&mut page, ["Phantom", "Solflare"]), 1);
	}

	#[test]
	fn a_reward_that_waited_for_the_wallet_says_that_it_is_on_its_way() {
		let reward = |status| PayoutRow {
			id: "won".into(),
			action_title: "Walk the ridge".into(),
			amount_label: "2.5 USDC".into(),
			status,
			attempt_id: None,
			link_wallet_by: None,
		};
		let (waits, comes) = ("Add a wallet to receive 2.5 USDC", "2.5 USDC on its way");
		let _browser = on(Device::Browser);
		arrive(TestWallet::named("Phantom"));
		for away in [false, true] {
			set_clock(1_800_000_000_000);
			let mut page = Visit::open(Route::Do, |_| {});
			let (payouts, _) =
				serving::<ListMyPayouts>(move || Ok(vec![reward(PayoutStatus::OnItsWay)]));
			let known = vec![reward(PayoutStatus::AwaitingWallet)];
			let client = &page.client;
			client.set_query_data(&payouts, ListMyPayouts {}.into(), known);
			let (wallet, read) = serving::<WalletStatus>(|| Ok(WalletLink { linked: true }));
			let known = WalletLink { linked: false };
			client.set_query_data(&wallet, WalletStatus {}.into(), known);
			page.go(Route::Me);
			page.press(LINK, 0);
			if away {
				page.leave();
			} else {
				assert_eq!((page.shows(waits), page.shows(comes)), (1, 0));
			}
			pass(&mut page, 10);
			if away {
				page.enter();
				pass(&mut page, 0);
			}
			assert_eq!((page.shows(waits), page.shows(comes)), (0, 1), "{away}");
			assert_eq!((page.shows(LINKED), read.load(Ordering::SeqCst)), (1, 1));
		}
	}

	#[test]
	fn a_link_goes_on_while_somebody_is_on_another_page() {
		for declines in [false, true] {
			// Each in a browser of its own.
			let visit = move || {
				let _browser = on(Device::Browser);
				arrive(TestWallet {
					takes: Duration::from_secs(20),
					connects: if declines {
						Err(LinkFault::Cancelled)
					} else {
						Ok(())
					},
					..TestWallet::named("Phantom")
				});
				let mut page = me();
				page.press(LINK, 0);
				page.leave();
				pass(&mut page, 10);
				page.enter();
				// The wallet's window is still open.
				assert_eq!(page.state(WAITING), [ButtonState::BUSY]);
				page.leave();
				pass(&mut page, 60);
				page.enter();
				assert!(page.state(WAITING).is_empty());
				// Nothing leads them back to an answer that they weren't there for.
				led(&page);
				let (button, says) = if declines {
					(LINK, CANCELLED)
				} else {
					(CHANGE, LINKED)
				};
				assert_eq!(page.shows(says), 1);
				page.press(button, 0);
				assert_eq!(page.state(WAITING), [ButtonState::BUSY]);
			};
			std::thread::spawn(visit).join().unwrap();
		}
	}
}
