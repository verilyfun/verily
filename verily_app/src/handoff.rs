//! The way to the Verily app on a phone, for what no other build can do:
//! capture proof live and confirm what an agent prepared. A browser without a
//! wallet also leads there to fund a reward.

#[cfg(not(test))]
use leptoskit::auth::client::go_to;
use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::View;
use leptoskit_router::Routable as _;

use crate::chrome;
use crate::editor::qr_drawing;
use crate::l10n::use_l10n;
use crate::model::ActionDetail;
use crate::model::AttemptOutcome;
use crate::model::AttemptRow;
use crate::model::AttemptStatus;
use crate::ops::ListMyAttempts;
#[cfg(test)]
use crate::partner_test::go_to;
use crate::routes::Action;
use crate::routes::EditAction;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::routes::approve::request::page_origin;
use crate::routes::tabs::me::AttemptTile;
use crate::state::use_visit_query;

/// A phone build captures and confirms. Every other build hands over to one.
pub(crate) const PHONE: bool = cfg!(any(feature = "android", feature = "ios"));

/// What the person has this build open on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Device {
	/// The Android or iPhone app, the only one that captures.
	Phone,
	/// Any browser, a phone's own included.
	Browser,
	/// An app on a computer.
	Desktop,
}

const BUILT_FOR: Device = if PHONE {
	Device::Phone
} else if cfg!(feature = "native") {
	Device::Desktop
} else {
	Device::Browser
};

pub(crate) fn device() -> Device {
	#[cfg(test)]
	{
		tests::DEVICE.get()
	}
	#[cfg(not(test))]
	{
		BUILT_FOR
	}
}

/// Whether proof can be captured here.
pub(crate) fn captures() -> bool {
	device() == Device::Phone
}

/// Whether Verily can open a wallet app here. Only the Android app can. A browser
/// has its own: see `wallet_choice`.
pub(crate) fn opens_wallet() -> bool {
	#[cfg(test)]
	{
		captures() && phone() != Some(Phone::Iphone)
	}
	#[cfg(not(test))]
	{
		crate::wallet::mobile_link_supported()
	}
}

/// A kind of phone. Verily's app opens a wallet app on only one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phone {
	Android,
	Iphone,
}

/// The phone that this browser runs on, if it's on one. The width of the page
/// doesn't tell: a phone can be held sideways, and a window can be narrow.
fn phone() -> Option<Phone> {
	#[cfg(test)]
	{
		tests::BROWSER_OF.get()
	}
	#[cfg(not(test))]
	{
		user_agent().as_deref().and_then(phone_of)
	}
}

/// What this browser calls itself. The apps have nothing to say here.
#[cfg(not(test))]
fn user_agent() -> Option<String> {
	#[cfg(all(target_arch = "wasm32", feature = "web"))]
	{
		use wasm_bindgen::prelude::wasm_bindgen;

		#[wasm_bindgen]
		extern "C" {
			#[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = userAgent)]
			static USER_AGENT: String;
		}
		Some(USER_AGENT.with(Clone::clone))
	}
	#[cfg(not(all(target_arch = "wasm32", feature = "web")))]
	{
		None
	}
}

/// The phone that a browser names in its user agent.
fn phone_of(user_agent: &str) -> Option<Phone> {
	if user_agent.contains("iPhone") {
		Some(Phone::Iphone)
	} else if user_agent.contains("Android") {
		Some(Phone::Android)
	} else {
		None
	}
}

/// Whether this is a phone's own browser. The app is on that phone too, and it
/// can't scan its own screen, so it gets a button wherever a computer gets a code.
pub(crate) fn in_a_phones_browser() -> bool {
	device() == Device::Browser && phone().is_some()
}

/// What takes the place of Start where the proof can't be captured. An App
/// confirms from anywhere, so its actions keep Start.
pub(crate) fn instead_of_start(item: &ActionDetail) -> Option<Element> {
	let live = item
		.proofs
		.iter()
		.any(|proof| proof.kind.needs_live_capture());
	(live && !captures()).then(|| {
		LiveProof(Route::Action(Action {
			action: item.id.clone(),
		}))
	})
}

/// The capture screen where nothing can be captured, or how the attempt went
/// once the phone has sent all of its proof.
pub(crate) fn capture_page(
	attempt_id: &str,
	navigation: &Navigation,
) -> Result<Element, AttemptOutcome> {
	let l10n = use_l10n();
	let attempts = use_visit_query(ListMyAttempts {});
	if attempts.is_pending() {
		return Ok(chrome::Page(
			Fragment::new().with(chrome::Loading(l10n.action_loading())),
		));
	}
	let attempt = attempts
		.data()
		.and_then(|rows| rows.into_iter().find(|row| row.id == attempt_id));
	let words = || chrome::Body(l10n.live_proof_in_app());
	let parts = match attempt {
		Some(row) if row.status != AttemptStatus::CollectingEvidence => {
			return Err(AttemptOutcome {
				status: row.status,
				next_requirement_id: None,
				reason: row.reason,
				no_reward: row.no_reward,
			});
		}
		Some(AttemptRow {
			action_id: Some(action),
			action_title,
			can_continue: true,
			..
		}) => Fragment::new()
			.with(chrome::Title(action_title))
			.with(LiveProof(Route::Action(Action { action }))),
		// As in Me, where the title opens the page that says why it can't go on.
		Some(row) => {
			// What an App asked for has no page, even while it can go on.
			let goes_on = row.can_continue;
			Fragment::new()
				.with(AttemptTile(navigation.clone(), row))
				.with(goes_on.then(words))
		}
		None => Fragment::new().with(words()),
	};
	Ok(chrome::Page(
		Fragment::new()
			.with(chrome::Heading(l10n.action_your_proof(), None))
			.with(parts),
	))
}

/// Says where proof is taken, and leads to `route` there.
#[component]
pub(crate) fn LiveProof(route: Route) -> Element {
	live_proof(&route, page_origin().as_deref())
}

fn live_proof(route: &Route, origin: Option<&str>) -> Element {
	let l10n = use_l10n();
	let words = chrome::Body(l10n.live_proof_in_app());
	if in_a_phones_browser() {
		return View()
			.class("w-full gap-2")
			.child(words)
			.child(open_app(app_link(route)));
	}
	let page = route.href();
	let address = origin.map(|origin| format!("{origin}{page}"));
	match scan(address, l10n.live_proof_code()) {
		Some(code) => chrome::Card(941, Fragment::new().with(words).with(code)),
		None => words,
	}
}

/// The way from a browser without a wallet to the draft `action_id` on an Android
/// phone: a button in that phone's own browser, and a code on a computer. An
/// iPhone's app can't open a wallet either, so its browser leads nowhere.
pub(crate) fn way_to_wallet(action_id: &str) -> Option<Element> {
	if device() != Device::Browser {
		return None;
	}
	let l10n = use_l10n();
	let draft = Route::EditAction(EditAction {
		action: action_id.to_owned(),
	});
	match phone() {
		Some(Phone::Iphone) => None,
		Some(Phone::Android) => Some(chrome::Quiet(
			l10n.approve_open_app(),
			follow(app_link(&draft)),
			false,
			935,
		)),
		None => {
			let address = page_origin().map(|origin| format!("{origin}{}", draft.href()));
			scan(address, l10n.funding_code())
		}
	}
}

/// Opens `route` in the installed app. Both phone apps take these links.
fn app_link(route: &Route) -> String {
	// The href starts with the second slash.
	format!("verily:/{}", route.href())
}

/// Opens `link` in the app, from the browser of the same phone.
pub(crate) fn open_app(link: String) -> Element {
	chrome::Primary(use_l10n().approve_open_app(), follow(link), false, 931)
}

/// Offers `route` in the installed app above a form that works in the browser
/// too. Most people who follow a link don't have the app, so the offer stays
/// quieter than the form.
pub(crate) fn offer_app(route: &Route) -> Option<Element> {
	let l10n = use_l10n();
	in_a_phones_browser().then(|| {
		View()
			.class("w-full gap-2")
			.child(chrome::Muted(l10n.sign_in_have_app()))
			.child(chrome::Quiet(
				l10n.approve_open_app(),
				follow(app_link(route)),
				false,
				933,
			))
	})
}

fn follow(link: String) -> impl Fn() + Send + Sync + 'static {
	move || {
		// Without the app the browser says so itself, or does nothing.
		let _ = go_to(&link);
	}
}

/// A code that opens `address` on the phone that scans it, and what to do with
/// it. A build that isn't served from anywhere has no address.
pub(crate) fn scan(address: Option<String>, label: &str) -> Option<Element> {
	let code = qr_drawing(&address?, label.to_owned())?;
	Some(
		View()
			.class("gap-3")
			.child(chrome::Body(use_l10n().approve_scan()))
			.child(View().class("items-center").child(code)),
	)
}

#[cfg(test)]
pub(crate) use tests::{on, on_phone};

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::time::Duration;

	use leptoskit_router::OpenMode;

	use super::*;
	use crate::VerifyRequest;
	use crate::partner_test::{button, tester};

	thread_local! {
		pub(super) static DEVICE: Cell<Device> = const { Cell::new(Device::Phone) };
		pub(super) static BROWSER_OF: Cell<Option<Phone>> = const { Cell::new(None) };
	}

	/// Puts this thread's screens on `device` until the guard goes. The rest of
	/// the app's tests are on an Android phone, where every screen does all it
	/// can.
	#[must_use]
	pub(crate) fn on(device: Device) -> On {
		DEVICE.set(device);
		On
	}

	/// Like [`on`], for the app or the browser of `phone`.
	#[must_use]
	pub(crate) fn on_phone(phone: Phone, device: Device) -> On {
		BROWSER_OF.set(Some(phone));
		on(device)
	}

	pub(crate) struct On;

	impl Drop for On {
		fn drop(&mut self) {
			DEVICE.set(Device::Phone);
			BROWSER_OF.set(None);
		}
	}

	const CODE: &str = "Code that opens this on your phone";

	fn action() -> Route {
		Route::Action(Action {
			action: "river-0123".into(),
		})
	}

	#[test]
	fn only_the_phone_apps_are_phones() {
		assert_eq!(BUILT_FOR == Device::Phone, PHONE);
		assert_eq!(BUILT_FOR == Device::Browser, !cfg!(feature = "native"));
	}

	#[test]
	fn a_browser_says_which_phone_it_runs_on() {
		for (user_agent, phone) in [
			(
				"Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) \
				 Chrome/140.0.0.0 Mobile Safari/537.36",
				Some(Phone::Android),
			),
			(
				"Mozilla/5.0 (Android 16; Mobile; rv:140.0) Gecko/140.0 Firefox/140.0",
				Some(Phone::Android),
			),
			(
				"Mozilla/5.0 (iPhone; CPU iPhone OS 18_6 like Mac OS X) AppleWebKit/605.1.15 \
				 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1",
				Some(Phone::Iphone),
			),
			(
				"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like \
				 Gecko) Chrome/140.0.0.0 Safari/537.36",
				None,
			),
			(
				"Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
				None,
			),
		] {
			assert_eq!(phone_of(user_agent), phone, "{user_agent}");
		}
	}

	#[test]
	fn a_phones_browser_gets_a_button_and_a_computers_a_code() {
		for phone in [Some(Phone::Android), Some(Phone::Iphone), None] {
			let _browser = match phone {
				Some(phone) => on_phone(phone, Device::Browser),
				None => on(Device::Browser),
			};
			let mut ui = tester(|| live_proof(&action(), Some("https://app.example.com")));
			// A phone can be held sideways, and a window on a computer can be narrow.
			for width in [320.0, 390.0, 844.0, 1200.0] {
				ui.resize(width, 900.0).unwrap();
				ui.pump();
				let way = ui.find(&button("Open the Verily app"));
				assert_eq!(way.is_ok(), phone.is_some(), "{phone:?}, {width}");
				let code = ui.find(&leptoskit_testing::Finder::label(CODE));
				assert_eq!(code.is_ok(), phone.is_none(), "{phone:?}, {width}");
			}
		}
	}

	#[test]
	fn an_app_on_a_computer_offers_the_code_at_every_width() {
		let _desktop = on(Device::Desktop);
		assert!(!captures());
		let mut ui = tester(|| live_proof(&action(), Some("https://app.example.com")));
		for width in [390.0, 1200.0] {
			ui.resize(width, 900.0).unwrap();
			ui.pump();
			assert!(ui.find(&button("Open the Verily app")).is_err());
			assert!(ui.find(&leptoskit_testing::Finder::label(CODE)).is_ok());
		}
		// A build without a server has no address to open.
		let ui = tester(|| live_proof(&action(), None));
		assert!(ui.tree().contains("in the Verily app on your phone"));
		assert!(!ui.tree().contains("Scan this code"));
	}

	#[test]
	fn the_phone_app_opens_every_link_on_the_same_page() {
		let request = Route::VerifyRequest(VerifyRequest {
			request: "req_99".into(),
		});
		let draft = Route::EditAction(EditAction {
			action: "river-0123".into(),
		});
		for (route, link) in [
			(action(), "verily://actions/river-0123"),
			(draft, "verily://actions/river-0123/edit"),
			(request, "verily://r/req_99"),
		] {
			assert_eq!(app_link(&route), link);
			let phone = Navigation::new(Route::Do);
			crate::phone_links::deliver(&phone, link, OpenMode::Navigate);
			assert_eq!(phone.current(), route);
		}
	}

	#[test]
	fn an_attempt_nobody_can_ask_about_still_says_where_proof_is_taken() {
		let _browser = on(Device::Browser);
		crate::test_runtime::set_clock(1_798_243_200_000);
		let mut ui = tester(|| {
			let navigation = Navigation::new(Route::Me);
			capture_page("attempt", &navigation).expect("it has no outcome")
		});
		assert!(ui.tree().contains("Opening the action"));
		// Every try fails, because calls can't leave a unit test.
		crate::test_runtime::advance(Duration::from_secs(60));
		ui.pump();
		assert!(ui.tree().contains("in the Verily app on your phone"));
		assert!(ui.find(&button("Open the Verily app")).is_err());
	}
}
