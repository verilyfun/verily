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

/// Where the city is that the person's zone is named after, in degrees north and
/// east. Nothing while the zone isn't known, or for one without a city.
pub(crate) fn city() -> Option<(f64, f64)> {
	find(current()?.name())
}

/// A line for each zone: its name, and where its city is.
const CITIES: &str = include_str!("zone/cities.txt");

fn find(zone: &str) -> Option<(f64, f64)> {
	CITIES.lines().find_map(|line| {
		let at = line.strip_prefix(zone)?.strip_prefix(' ')?;
		let (north, east) = at.split_once(' ')?;
		north.parse().ok().zip(east.parse().ok())
	})
}

/// The names that browsers still give some zones, and what those are called
/// today.
#[cfg(any(
	test,
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
))]
const RENAMED: [(&str, &str); 19] = [
	("Africa/Asmera", "Africa/Asmara"),
	("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
	("America/Catamarca", "America/Argentina/Catamarca"),
	("America/Coral_Harbour", "America/Atikokan"),
	("America/Cordoba", "America/Argentina/Cordoba"),
	("America/Godthab", "America/Nuuk"),
	("America/Indianapolis", "America/Indiana/Indianapolis"),
	("America/Jujuy", "America/Argentina/Jujuy"),
	("America/Louisville", "America/Kentucky/Louisville"),
	("America/Mendoza", "America/Argentina/Mendoza"),
	("Asia/Calcutta", "Asia/Kolkata"),
	("Asia/Katmandu", "Asia/Kathmandu"),
	("Asia/Rangoon", "Asia/Yangon"),
	("Asia/Saigon", "Asia/Ho_Chi_Minh"),
	("Atlantic/Faeroe", "Atlantic/Faroe"),
	("Europe/Kiev", "Europe/Kyiv"),
	("Pacific/Enderbury", "Pacific/Kanton"),
	("Pacific/Ponape", "Pacific/Pohnpei"),
	("Pacific/Truk", "Pacific/Chuuk"),
];

/// What the zone `name` is called today. People read that name, and it's stored
/// with an action that happens daily.
#[cfg(any(
	test,
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
))]
fn todays_name(name: String) -> String {
	RENAMED
		.iter()
		.find(|(old, _)| *old == name)
		.map_or(name, |(_, today)| (*today).to_owned())
}

/// The name of the zone that the device is in. Everything here goes by this one,
/// so that a zone is never known, asked for or compared by an old name.
#[cfg(all(target_arch = "wasm32", any(feature = "native", feature = "web")))]
fn name_of(here: leptoskit_plugin_localization::Snapshot) -> Option<String> {
	here.time_zone.map(todays_name)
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
		let here = leptoskit_plugin_localization::web::snapshot();
		let name = here.ok().and_then(name_of);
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
				async || plugin.snapshot().await.ok().and_then(name_of),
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

	/// A name that isn't known there can't be stored, and one that means another
	/// zone would move everybody's day.
	#[test]
	fn an_old_name_becomes_the_one_the_zone_has_today() {
		set_clock(1_798_000_000_000);
		for (old, today) in RENAMED {
			assert_eq!(todays_name(old.to_owned()), today);
			assert_eq!(todays_name(today.to_owned()), today);
			assert_eq!(find(old), None, "{old}");
			assert!(find(today).is_some(), "{today}");
			let [old, today] = [old, today].map(|name| {
				let zone = real_zone(name);
				["2026-01-15T12:00:00Z", "2026-07-15T12:00:00Z"]
					.map(|at| zone.offset(at.parse().unwrap()))
			});
			assert_eq!(old, today);
		}
		assert_eq!(todays_name(LAGOS.to_owned()), LAGOS);
	}

	#[test]
	fn every_zone_in_the_table_exists_and_has_a_city_on_the_map() {
		let zones = CITIES.lines().filter(|line| !line.starts_with('#'));
		let zones = zones
			.map(|line| line.split_once(' ').expect(line).0)
			.collect::<Vec<_>>();
		assert_eq!(zones.len(), 418);
		assert!(zones.is_sorted_by(|before, after| before < after));
		for zone in zones {
			assert!(zone.parse::<chrono_tz::Tz>().is_ok(), "{zone}");
			let (north, east) = find(zone).expect(zone);
			assert!(
				north.abs() < leptoskit_skribble::maps::MAX_LATITUDE,
				"{zone}"
			);
			assert!(east.abs() <= 180.0, "{zone}");
		}
	}

	#[test]
	fn the_city_is_the_one_of_the_zone_the_person_is_in() {
		install();
		assert_eq!(city(), None);
		for (zone, at) in [
			(LAGOS, Some((6.45, 3.4))),
			(LONDON, Some((51.51, -0.13))),
			("America/Argentina/Buenos_Aires", Some((-34.6, -58.45))),
			// Neither names a city.
			("Etc/GMT+5", None),
			("America", None),
		] {
			assert_eq!(find(zone), at, "{zone}");
		}
		let _here = set_zone(LAGOS);
		assert_eq!(city(), find(LAGOS));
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
