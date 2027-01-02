//! Which wallet of a browser is asked. With one, the button that needs a wallet
//! asks it. With several, the same button opens a choice between them.

use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;

use crate::chrome;
use crate::follow::At;
use crate::follow::Follow;
use crate::handoff::Device;
use crate::handoff::device;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::theme;
use crate::wallet::BrowserWallet;
use crate::wallet::Purpose;
use crate::wallet::browser_wallets;

/// The wallets to choose from for this `purpose`. Only a browser has any. On
/// Android, the phone itself asks which wallet app.
pub(crate) fn wallets(purpose: Purpose) -> Vec<BrowserWallet> {
	match device() {
		Device::Browser => browser_wallets(purpose),
		Device::Phone | Device::Desktop => Vec::new(),
	}
}

/// What to do when a wallet couldn't be asked.
pub(crate) fn not_asked(l10n: &L10n) -> &'static str {
	match device() {
		Device::Browser => l10n.me_wallet_failure_in_browser(),
		Device::Phone | Device::Desktop => l10n.me_wallet_failure_unavailable(),
	}
}

/// The choice under one button, and the focus between the two.
#[derive(Clone, Copy)]
pub(crate) struct WalletChoice {
	pub open: RwSignal<bool>,
	/// It leads to the button at [`At::Button`], and to the first wallet at
	/// [`At::Form`].
	pub follow: Follow,
}

impl WalletChoice {
	/// Takes the wallets away, because none can be asked now. Only a press brings
	/// them back.
	pub(crate) fn close(self) {
		if self.open.get_untracked() {
			self.open.set(false);
		}
	}

	/// The `button` that needs a wallet. It says whether the choice is open, if
	/// there is one.
	pub(crate) fn opener(self, wallets: &[BrowserWallet], button: Element) -> Element {
		let button = self.follow.at(At::Button, button);
		if wallets.len() > 1 {
			button.aria_expanded(self.open.get())
		} else {
			button
		}
	}

	/// What a press on that button does. With several `wallets` it opens the choice
	/// at the first one, or closes it again. Otherwise it calls `start` with the
	/// only one, or with none where the phone asks.
	pub(crate) fn press(
		self,
		wallets: &[BrowserWallet],
		start: impl Fn(Option<BrowserWallet>) + Send + Sync + 'static,
	) -> impl Fn() + Send + Sync + 'static {
		let several = wallets.len() > 1;
		let only = wallets.first().cloned();
		move || {
			if several {
				let opens = !self.open.get_untracked();
				self.open.set(opens);
				self.follow.to(if opens { At::Form } else { At::Button });
			} else {
				start(only.clone());
			}
		}
	}

	/// A button for each of the `wallets`, with the wallet's own name, while the
	/// choice is open. All of them wait while one is `busy`.
	pub(crate) fn buttons(
		self,
		wallets: &[BrowserWallet],
		busy: bool,
		pick: impl Fn(BrowserWallet) + Clone + Send + Sync + 'static,
	) -> Option<Element> {
		if wallets.len() < 2 || !self.open.get() {
			return None;
		}
		let l10n = use_l10n();
		let buttons = wallets.iter().enumerate().map(|(index, wallet)| {
			let name = wallet.name.as_deref().unwrap_or(l10n.me_wallet_unnamed());
			let button = if busy {
				chrome::Waiting(name, false)
			} else {
				let (pick, wallet) = (pick.clone(), wallet.clone());
				let press = move || pick(wallet.clone());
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
		Some(
			View()
				.class(theme::STACK)
				.child(chrome::Label(l10n.me_wallet_choose()))
				.child(
					View()
						.class(theme::ROW)
						.role(AriaRole::Group)
						.aria_label(l10n.me_wallet_choose())
						.children(buttons),
				),
		)
	}
}
