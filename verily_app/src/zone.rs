//! The person's own time zone, which every date they read or type is in.
//!
//! A browser knows how far it is from UTC at any instant, so it has the zone
//! before the first page is drawn. A phone knows only the zone's name and asks
//! the server for the rest. Until then, and when that fails, dates are in UTC
//! and say so. They never show another time without saying which.

use std::sync::Arc;

use leptoskit::prelude::Get;
#[cfg(any(
	test,
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
))]
use leptoskit::prelude::{GetUntracked, Set};
use leptoskit::reactive::ArcRwSignal;
use verily_shared::{LocalTime, Timestamp, Zone};

thread_local! {
	// A device has one screen thread. On the server, and in a test that doesn't
	// set it, this stays empty.
	static CURRENT: ArcRwSignal<Option<Arc<Zone>>> = ArcRwSignal::new(None);
}

/// The zone this device is in, once that's known. A screen that reads it is
/// drawn again when it changes. Nothing for someone in UTC, who reads "UTC"
/// beside the time.
pub(crate) fn current() -> Option<Arc<Zone>> {
	let zone = CURRENT.with(Clone::clone).get();
	zone.filter(|zone| !zone.is_utc())
}

/// What a clock shows at an instant, here or in UTC.
pub(crate) fn local(at: Timestamp) -> LocalTime {
	current().map_or_else(|| at.naive_utc(), |zone| zone.local(at))
}

/// When a clock shows `local`, here or in UTC. Nothing when that is out of
/// range.
pub(crate) fn instant(local: LocalTime) -> Option<Timestamp> {
	current().map_or_else(|| Some(local.and_utc()), |zone| zone.instant(local))
}

/// Takes in where the device is now, or that it can't tell.
#[cfg(any(
	test,
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
))]
pub(crate) fn know(zone: Option<Zone>) {
	let zone = zone.map(Arc::new);
	let shown = CURRENT.with(Clone::clone);
	if shown.get_untracked() != zone {
		shown.set(zone);
	}
}

/// Whether the zone that's known is already the one called `name`.
#[cfg(any(
	test,
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
))]
fn is_known(name: &str) -> bool {
	let zone = CURRENT.with(Clone::clone).get_untracked();
	zone.is_some_and(|zone| zone.name() == name)
}

/// Learns the zone before the first page is drawn, and again whenever the
/// person comes back to the page.
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
pub(crate) fn watch() {
	fn learn() {
		let name = leptoskit_plugin_localization::web::snapshot()
			.ok()
			.and_then(|here| here.time_zone);
		if !name.as_deref().is_some_and(is_known) {
			know(name.and_then(|name| Zone::known(&name, crate::availability::now(), offset)));
		}
	}

	/// How far the browser is from UTC then, in seconds. It counts minutes, and
	/// the other way around.
	#[allow(
		clippy::cast_possible_truncation,
		clippy::cast_precision_loss,
		reason = "both are far smaller than what a number holds exactly"
	)]
	fn offset(at: Timestamp) -> i32 {
		let at = js_sys::Date::new(&(at.timestamp_millis() as f64).into());
		(at.get_timezone_offset() * -60.0).round() as i32
	}

	learn();
	wasm_bindgen_futures::spawn_local(async {
		while came_back(leptoskit_bridge::web::app_state_change).await {
			learn();
		}
	});
}

/// Learns the zone once the app is running, and again whenever the person comes
/// back to it.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
pub(crate) fn watch() {
	use leptoskit_plugin_localization::guest::Localization;

	leptoskit::guest::spawn(async {
		// An app from before the plugin has none.
		let Ok(plugin) = Localization::new() else {
			return;
		};
		loop {
			learn(
				async || plugin.snapshot().await.ok()?.time_zone,
				async |name| leptoskit::rpc::client::call(crate::ops::TimeZone { name }).await,
			)
			.await;
			if !came_back(leptoskit_bridge::guest::app_state_change).await {
				return;
			}
		}
	});
}

/// Waits until the person has left the app and come back. Not when the device
/// can't tell.
#[cfg(all(target_arch = "wasm32", any(feature = "native", feature = "web")))]
async fn came_back(
	change: impl AsyncFn(
		leptoskit_bridge::lifecycle::AppState,
	) -> Result<leptoskit_bridge::lifecycle::AppState, leptoskit_bridge::Error>,
) -> bool {
	use leptoskit_bridge::lifecycle::AppState;

	let mut state = AppState::Active;
	loop {
		let Ok(next) = change(state).await else {
			return false;
		};
		state = next;
		if state == AppState::Active {
			return true;
		}
	}
}

/// Asks the server for the zone that the phone is in `here`, when that's another
/// one than before. The old one goes at once, because its times would be wrong
/// here. All of this can take a while, and somebody who travels meanwhile must
/// not get the zone they left.
#[cfg(any(test, all(target_arch = "wasm32", feature = "native")))]
async fn learn(
	here: impl AsyncFn() -> Option<String>,
	ask: impl AsyncFn(String) -> Result<Zone, leptoskit::rpc::FnError>,
) {
	use std::time::Duration;

	/// How long to wait before asking again. After the last one, the next try is
	/// when the person comes back.
	const WAITS: [Duration; 3] = [
		Duration::from_secs(1),
		Duration::from_secs(5),
		Duration::from_secs(25),
	];

	'zone: loop {
		let Some(name) = here().await else {
			return know(None);
		};
		if is_known(&name) {
			return;
		}
		know(None);
		let mut waits = WAITS.into_iter();
		loop {
			let answer = ask(name.clone()).await;
			if here().await.as_ref() != Some(&name) {
				continue 'zone;
			}
			match answer {
				Ok(zone) if zone.name() == name => return know(Some(zone)),
				Ok(_) => return,
				Err(error) if crate::state::is_final(&error) => return,
				Err(_) => {}
			}
			let Some(wait) = waits.next() else {
				return;
			};
			leptoskit::query::sleep(wait).await;
		}
	}
}

/// Puts a test somewhere. Without it, a test is in UTC.
#[cfg(test)]
pub(crate) mod somewhere {
	/// Puts this thread's phone in the time zone `name`, until the guard is dropped.
	#[must_use]
	pub(crate) fn set_zone(name: &str) -> InZone {
		super::know(Some(real_zone(name)));
		InZone
	}

	/// The time zone `name` as the server would send it.
	pub(crate) fn real_zone(name: &str) -> verily_shared::Zone {
		use chrono_tz::OffsetComponents;

		let zone: chrono_tz::Tz = name.parse().unwrap();
		verily_shared::Zone::known(name, crate::availability::now(), |at| {
			let offset = *at.with_timezone(&zone).offset();
			let offset = offset.base_utc_offset() + offset.dst_offset();
			offset.num_seconds().try_into().unwrap()
		})
		.unwrap()
	}

	pub(crate) struct InZone;

	impl Drop for InZone {
		fn drop(&mut self) {
			super::know(None);
		}
	}
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::rc::Rc;
	use std::time::Duration;

	use leptoskit::reactive::Executor;
	use leptoskit::rpc::FnError;

	use super::*;
	use crate::test_runtime::{advance, install, set_clock};
	use crate::zone::somewhere::{real_zone, set_zone};

	const LAGOS: &str = "Africa/Lagos";
	const LONDON: &str = "Europe/London";

	fn name() -> Option<String> {
		current().map(|zone| zone.name().to_owned())
	}

	/// A phone that says it's in `name`, on a server that answers with `answers`
	/// in turn. Counts how often it was asked.
	fn phone(name: &str, answers: Vec<Result<Zone, FnError>>) -> Rc<Cell<usize>> {
		let asked = Rc::new(Cell::new(0));
		let (count, name) = (Rc::clone(&asked), name.to_owned());
		Executor::spawn_local(async move {
			let ask = async |sent| {
				assert_eq!(sent, name);
				count.set(count.get() + 1);
				answers[count.get() - 1].clone()
			};
			learn(async || Some(name.clone()), ask).await;
		});
		advance(Duration::ZERO);
		asked
	}

	#[test]
	fn without_a_zone_the_clock_is_in_utc() {
		install();
		let at: Timestamp = "2027-06-30T23:30:00Z".parse().unwrap();
		assert_eq!(local(at), at.naive_utc());
		assert_eq!(instant(local(at)), Some(at));
		let _here = set_zone(LAGOS);
		assert_eq!(local(at), "2027-07-01T00:30:00".parse().unwrap());
		assert_eq!(instant(local(at)), Some(at));
	}

	#[test]
	fn a_zone_that_is_utc_keeps_the_word() {
		install();
		for name in ["UTC", "Etc/UTC", "GMT"] {
			let _here = set_zone(name);
			assert_eq!(current(), None, "{name}");
		}
	}

	#[test]
	fn a_phone_asks_only_about_a_zone_it_does_not_know() {
		set_clock(1_798_000_000_000);
		let _here = set_zone(LONDON);
		assert_eq!(phone(LONDON, vec![]).get(), 0);
		assert_eq!(phone(LAGOS, vec![Ok(real_zone(LAGOS))]).get(), 1);
		assert_eq!(name().as_deref(), Some(LAGOS));
		assert_eq!(phone(LAGOS, vec![]).get(), 0);
		// UTC is one too, although nobody sees it.
		assert_eq!(phone("UTC", vec![Ok(real_zone("UTC"))]).get(), 1);
		assert_eq!(name(), None);
		assert_eq!(phone("UTC", vec![]).get(), 0);
	}

	#[test]
	fn a_phone_that_travels_while_it_asks_gets_the_zone_it_is_in_then() {
		set_clock(1_798_000_000_000);
		let _here = set_zone("Asia/Kolkata");
		// It leaves London while the answer is on its way, or before another try.
		for first in [
			Ok(real_zone(LONDON)),
			Err(FnError::Network("offline".into())),
			Err(FnError::Invalid("invalidTimeZone".into())),
		] {
			let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
			let sent = Rc::clone(&asked);
			Executor::spawn_local(async move {
				let here = async || {
					let left = !sent.borrow().is_empty();
					Some(if left { LAGOS } else { LONDON }.to_owned())
				};
				let ask = async |name: String| {
					sent.borrow_mut().push(name.clone());
					if name == LONDON {
						first.clone()
					} else {
						Ok(real_zone(&name))
					}
				};
				learn(here, ask).await;
			});
			advance(Duration::ZERO);
			assert_eq!(*asked.borrow(), [LONDON, LAGOS]);
			assert_eq!(name().as_deref(), Some(LAGOS));
			know(None);
		}
	}

	#[test]
	fn a_phone_that_moved_shows_utc_until_the_server_answers() {
		set_clock(1_798_000_000_000);
		let _here = set_zone(LONDON);
		let offline = || Err(FnError::Network("offline".into()));
		let asked = phone(LAGOS, vec![offline(), offline(), Ok(real_zone(LAGOS))]);
		assert_eq!((asked.get(), name()), (1, None));
		advance(Duration::from_secs(1));
		assert_eq!((asked.get(), name()), (2, None));
		advance(Duration::from_secs(5));
		assert_eq!((asked.get(), name().as_deref()), (3, Some(LAGOS)));
	}

	#[test]
	fn without_a_usable_answer_it_stays_utc() {
		set_clock(1_798_000_000_000);
		let offline = || Err(FnError::Network("offline".into()));
		for (answers, asks) in [
			(vec![Err(FnError::Invalid("invalidTimeZone".into()))], 1),
			// Another zone than the one it asked for.
			(vec![Ok(real_zone(LONDON))], 1),
			(vec![offline(), offline(), offline(), offline()], 4),
		] {
			let _here = set_zone(LONDON);
			let asked = phone(LAGOS, answers);
			advance(Duration::from_mins(5));
			assert_eq!((asked.get(), name()), (asks, None));
		}
		let _here = set_zone(LONDON);
		Executor::spawn_local(learn(async || None, async |_| unreachable!()));
		advance(Duration::ZERO);
		assert_eq!(name(), None, "the phone doesn't say where it is");
	}
}
