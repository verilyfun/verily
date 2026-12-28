//! A creator's private pin. Keep partial edits as text until save, and only
//! replace both coordinates together when the creator asks the phone for a fix.

use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use leptoskit::native::Live;
use leptoskit::prelude::{Element, Get, GetUntracked, RwSignal, Set, View, remember_keyed};
use leptoskit::query::{now_ms, try_sleep};
use leptoskit::reactive::Executor;
use leptoskit_skribble::maps::Camera;

use super::pin_map::pin_map;
use super::problems::{Issue, Problem, Problems, Spot};
use crate::chrome;
use crate::l10n::use_l10n;
use crate::location::{Fix, LocationFault, PLACE_LIMIT_MS};
use crate::state::remember;
use crate::theme;

// The original picker steps plus the 250 m choice used by existing templates.
const RADII: [i64; 16] = [
	10, 25, 50, 75, 100, 150, 200, 250, 300, 500, 750, 1000, 1500, 2000, 3000, 5000,
];

/// Keep the saved distance available even after trying a different preset.
fn radius_options(saved: Option<i64>, selected: i64) -> Vec<i64> {
	let mut meters = RADII.to_vec();
	meters.push(selected);
	meters.extend(saved);
	meters.sort_unstable();
	meters.dedup();
	meters
}

pub(super) type Point = (f64, f64);

fn valid((lat, lon): Point) -> bool {
	(-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
}

/// Both coordinates in one field, as other map apps copy them, such as
/// "51.507400, -0.127800". Three decimal places tell that from a decimal comma.
fn pair(text: &str) -> Option<(String, String)> {
	let (latitude, longitude) = text.split_once(',')?;
	let exact = |part: &str| {
		let part = part.trim();
		let (_, decimals) = part.split_once('.')?;
		(decimals.len() >= 3).then(|| part.parse().ok()).flatten()
	};
	let point = exact(latitude).zip(exact(longitude))?;
	valid(point).then(|| (latitude.trim().to_owned(), longitude.trim().to_owned()))
}

/// Six decimal places is about ten centimetres, finer than any phone knows.
fn typed(degrees: f64) -> String {
	((degrees * 1e6).round() / 1e6).to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
	Idle,
	Locating,
	/// The pin is set, to within this many metres.
	Found(i64),
	Failed(LocationFault),
}

#[derive(Clone, Copy)]
pub(super) struct Pin {
	/// What each field shows. Someone who types both coordinates into one field
	/// keeps them there, so that every digit lands where it was typed.
	text: RwSignal<(String, String)>,
	/// The last request for where the phone is. An AI draft fills the form as the
	/// first visit knew it, and has to cancel one from a later visit too.
	request: RwSignal<(u64, Status)>,
	// Screen-scoped so leaving the editor also invalidates a pending request.
	visit: RwSignal<()>,
	/// What the creator chose to look at on the map.
	view: RwSignal<Option<Camera>>,
}

impl Pin {
	pub(super) fn new(key: &str) -> Self {
		let request = remember(&format!("{key}.location"), || (0, Status::Idle));
		Self {
			text: remember(&format!("{key}.coordinates"), Default::default),
			request,
			// How the last visit's request went is over with that visit.
			visit: remember_keyed(key, || {
				request.set((request.get_untracked().0, Status::Idle));
			}),
			view: remember(&format!("{key}.view"), || None),
		}
	}

	pub(super) fn load(self, latitude: Option<f64>, longitude: Option<f64>) {
		self.cancel();
		self.view.set(None);
		self.text.set((
			latitude.map(|v| v.to_string()).unwrap_or_default(),
			longitude.map(|v| v.to_string()).unwrap_or_default(),
		));
	}

	/// What the two fields say, finished or not.
	pub(super) fn written(self) -> (String, String) {
		self.text.get()
	}

	pub(super) fn for_save(
		self,
		required: bool,
		radius: i64,
	) -> Result<Option<Point>, Vec<Problem>> {
		let (lat, lon) = self.coordinates();
		let (lat, lon) = (lat.trim(), lon.trim());
		let mut found = Vec::new();
		let mut read = |spot, text: &str, in_range: fn(f64) -> bool| {
			let value = text.parse().ok().filter(|value| in_range(*value));
			if value.is_none() {
				found.push(Problem::new(
					spot,
					if text.is_empty() {
						Issue::HalfAPin
					} else {
						Issue::Coordinates
					},
				));
			}
			value
		};
		let point = if !required && lat.is_empty() && lon.is_empty() {
			None
		} else {
			let lat = read(Spot::Latitude, lat, |lat| valid((lat, 0.0)));
			let lon = read(Spot::Longitude, lon, |lon| valid((0.0, lon)));
			lat.zip(lon)
		};
		// Zero is valid on a template without a location check. Preserve
		// other server-supported distances even if they aren't presets.
		if !(0..=50_000).contains(&radius) || (required && radius == 0) {
			found.push(Problem::new(Spot::Radius, Issue::Radius));
		}
		if found.is_empty() {
			Ok(point)
		} else {
			Err(found)
		}
	}

	/// Each coordinate on its own, also when one field holds both.
	fn coordinates(self) -> (String, String) {
		let (latitude, longitude) = self.text.get();
		pair(&latitude)
			.or_else(|| pair(&longitude))
			.unwrap_or((latitude, longitude))
	}

	/// One field now says `next`, and the other keeps its own coordinate.
	fn edit(self, field: Spot, next: &str) {
		self.cancel();
		let shown = self.text.get_untracked();
		let (latitude, longitude) = self.coordinates();
		let (last, latitude_field) = match field {
			Spot::Latitude => (shown.0, true),
			_ => (shown.1, false),
		};
		let both = pair(next);
		// Someone who types gets to the comma first, so this was pasted.
		let pasted = both.is_some() && !last.contains(',');
		let (latitude, longitude) = both.unwrap_or((latitude, longitude));
		self.text.set(match latitude_field {
			_ if pasted => (latitude, longitude),
			true => (next.to_owned(), longitude),
			false => (latitude, next.to_owned()),
		});
		// The pin is somewhere else now, so show its whole area.
		if self.point().is_some() {
			self.view.set(None);
		}
	}

	/// Where the pin is, once both coordinates make sense.
	fn point(self) -> Option<Point> {
		let (latitude, longitude) = self.coordinates();
		let point = latitude
			.trim()
			.parse()
			.ok()
			.zip(longitude.trim().parse().ok())?;
		valid(point).then_some(point)
	}

	pub(super) fn locating(self) -> bool {
		self.request.get().1 == Status::Locating
	}

	fn cancel(self) {
		if let Some((id, status)) = self.request.try_get_untracked()
			&& status != Status::Idle
		{
			self.request.set((id, Status::Idle));
		}
	}

	fn locate(
		self,
		fix: impl Future<Output = Result<Fix, LocationFault>> + 'static,
		timeout: impl Future + 'static,
	) {
		let (last, status) = self.request.get_untracked();
		if status == Status::Locating {
			return;
		}
		let id = last + 1;
		self.request.set((id, Status::Locating));
		let deadline = now_ms().saturating_add(PLACE_LIMIT_MS);
		Executor::spawn_local(async move {
			let mut fix = pin!(fix);
			let mut timeout = pin!(timeout);
			poll_fn(|cx| {
				// A newer request, manual edit, template, or navigation wins even
				// if the permission dialog or location provider replies later.
				if self.visit.try_get_untracked().is_none()
					|| self.request.try_get_untracked() != Some((id, Status::Locating))
				{
					return Poll::Ready(());
				}
				let result = if now_ms() >= deadline || timeout.as_mut().poll(cx).is_ready() {
					Err(LocationFault::NotFound)
				} else {
					std::task::ready!(fix.as_mut().poll(cx))
				};
				let status = match result {
					Ok(fix) if valid((fix.latitude, fix.longitude)) && now_ms() < deadline => {
						self.view.set(None);
						self.text.set((typed(fix.latitude), typed(fix.longitude)));
						#[expect(
							clippy::cast_possible_truncation,
							reason = "the accuracy is a distance on Earth"
						)]
						Status::Found(fix.accuracy_meters.ceil().max(1.0) as i64)
					}
					Ok(_) => Status::Failed(LocationFault::NotFound),
					Err(fault) => Status::Failed(fault),
				};
				self.request.set((id, status));
				Poll::Ready(())
			})
			.await;
		});
	}

	/// `located` is whether proof has to come from the place.
	pub(super) fn fields(
		self,
		located: bool,
		radius: RwSignal<i64>,
		saved: Option<i64>,
		problems: Problems,
	) -> Element {
		let l = use_l10n();
		let (lat, lon) = self.text.get();
		let mut fields = View().class(theme::STACK).child(pin_map(
			self.point(),
			radius.get(),
			located,
			self.view,
			move |(latitude, longitude)| {
				self.cancel();
				self.text.set((typed(latitude), typed(longitude)));
			},
		));
		if cfg!(target_arch = "wasm32") {
			let status = self.request.get().1;
			let button = chrome::Quiet::builder().seed(209);
			let action = if status == Status::Locating {
				button
					.label(l.dialog_cancel())
					.on_press(move || self.cancel())
					.build()
			} else {
				button
					.label(l.editor_use_my_location())
					.on_press(move || {
						self.locate(
							crate::location::place(),
							try_sleep(Duration::from_millis(PLACE_LIMIT_MS)),
						);
					})
					.build()
			};
			fields = fields.child(action);
			let message = match status {
				Status::Idle => None,
				Status::Locating => Some(l.do_nearby_locating().to_owned()),
				Status::Found(meters) => Some(l.editor_location_found(meters)),
				Status::Failed(fault) => Some(fault.message(&l).to_owned()),
			};
			if let Some(message) = message {
				fields = fields.child(chrome::Body(message).aria_live(Live::Polite));
			}
			if let Status::Failed(fault) = status
				&& crate::host::HAS_SETTINGS
				&& fault.needs_settings()
			{
				fields = fields.child(chrome::OpenSettings(210));
			}
		}
		let radii = radius_options(saved, radius.get());
		let labels = radii.iter().map(|&meters| l.editor_radius_choice(meters));
		let choices = chrome::Radios::builder()
			.label(l.editor_radius_semantic())
			.options(labels.collect::<Vec<_>>())
			.chosen(radii.iter().position(|&meters| meters == radius.get()))
			.on_choose(move |index| {
				radius.set(radii[index]);
				// Show the whole area again.
				if self.point().is_some() {
					self.view.set(None);
				}
			})
			.seed(260)
			.class("grow shrink basis-28 min-w-0 font-[var(--mono)] font-semibold")
			.build()
			.class(theme::ROW);
		fields
			.child(problems.field(Spot::Latitude, lat, false, move |next| {
				self.edit(Spot::Latitude, next);
			}))
			.child(problems.field(Spot::Longitude, lon, false, move |next| {
				self.edit(Spot::Longitude, next);
			}))
			.child(chrome::Label(l.editor_radius(radius.get())))
			.child(problems.choices(Spot::Radius, choices))
	}
}

#[cfg(test)]
mod tests {
	use std::future::{pending, ready};

	use leptoskit::native::{KeyPress, Role};
	use leptoskit::reactive::{Owner, provide_context};
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::{Finder, WidgetTester};

	use super::*;
	use crate::chrome::tests::{press_key, radios};
	use crate::editor::status::tests::Screen;
	use crate::state::Store;
	use crate::test_runtime;

	fn found(latitude: f64, longitude: f64) -> Result<Fix, LocationFault> {
		Ok(Fix {
			latitude,
			longitude,
			accuracy_meters: 7.2,
			captured_at_ms: 1,
			simulated: Some(false),
		})
	}

	#[test]
	fn radius_presets_include_saved_and_selected_values_once() {
		assert_eq!(radius_options(Some(100), 100), RADII);
		assert_eq!(radius_options(Some(150), 250), RADII);
		for (saved, selected) in [(Some(120), 250), (None, 80), (Some(0), 50_000)] {
			let options = radius_options(saved, selected);
			assert!(options.windows(2).all(|pair| pair[0] < pair[1]));
			for radius in RADII.into_iter().chain(saved).chain([selected]) {
				assert!(options.contains(&radius));
			}
		}
	}

	#[test]
	fn the_keyboard_goes_through_the_radius_and_past_it() {
		let mut screen = Screen::open(crate::Route::NewAction);
		let l = crate::l10n::L10n::new(&[]);
		let names = RADII.map(|meters| l.editor_radius_choice(meters));
		assert_eq!(radios(&screen.ui, &names), (vec![4], Some(4)));
		press_key(&mut screen.ui, &names[4], KeyPress::new("ArrowRight"));
		assert_eq!(radios(&screen.ui, &names), (vec![5], Some(5)));
		assert_eq!(screen.shows(&l.editor_radius(150)), 1);
	}

	#[test]
	fn save_requires_a_complete_finite_pair_and_a_radius_for_presence() {
		Owner::new().with(|| {
			use Issue::{Coordinates, HalfAPin};
			use Spot::{Latitude, Longitude};
			let pin = Pin::new("test");
			let wrong = |found: &[(Spot, Issue)]| {
				Err(found
					.iter()
					.map(|(spot, issue)| Problem::new(*spot, *issue))
					.collect::<Vec<_>>())
			};
			assert_eq!(pin.for_save(false, 0), Ok(None));
			assert_eq!(
				pin.for_save(true, 100),
				wrong(&[(Latitude, HalfAPin), (Longitude, HalfAPin)])
			);
			for (lat, lon, found) in [
				(" ", "0", &[(Latitude, HalfAPin)][..]),
				("0", "", &[(Longitude, HalfAPin)]),
				(
					"bad",
					"bad",
					&[(Latitude, Coordinates), (Longitude, Coordinates)],
				),
				("NaN", "0", &[(Latitude, Coordinates)]),
				("0", "inf", &[(Longitude, Coordinates)]),
				("-90.001", "0", &[(Latitude, Coordinates)]),
				("0", "180.001", &[(Longitude, Coordinates)]),
			] {
				pin.text.set((lat.into(), lon.into()));
				assert_eq!(pin.for_save(false, 100), wrong(found), "{lat}, {lon}");
			}
			pin.text.set((" -90 ".into(), "+180".into()));
			for radius in RADII.into_iter().chain([80, 120, 50_000]) {
				assert_eq!(pin.for_save(true, radius), Ok(Some((-90.0, 180.0))));
			}
			for radius in [-1, 0, 50_001] {
				assert_eq!(
					pin.for_save(true, radius),
					wrong(&[(Spot::Radius, Issue::Radius)])
				);
			}
			pin.load(Some(90.0), Some(-180.0));
			assert_eq!(pin.for_save(false, 100), Ok(Some((90.0, -180.0))));
		});
	}

	#[test]
	fn failed_invalid_or_timed_out_fixes_leave_both_fields_alone() {
		test_runtime::install();
		Owner::new().with(|| {
			let pin = Pin::new("test");
			let original = ("-0.1000".to_owned(), "51.5".to_owned());
			pin.text.set(original.clone());
			for (fix, fault) in [
				(Err(LocationFault::Denied), LocationFault::Denied),
				(found(f64::NAN, 0.0), LocationFault::NotFound),
				(found(90.0, -181.0), LocationFault::NotFound),
			] {
				pin.locate(ready(fix), pending::<()>());
				test_runtime::settle();
				assert_eq!(pin.request.get().1, Status::Failed(fault));
				assert_eq!(pin.text.get(), original);
			}
			// Even if both futures become ready together, the timeout wins.
			pin.locate(ready(found(0.0, 0.0)), ready(()));
			test_runtime::settle();
			assert_eq!(pin.request.get().1, Status::Failed(LocationFault::NotFound));
			assert_eq!(pin.text.get(), original);
		});
	}

	/// What takes an AI draft keeps the pin of the first visit.
	#[test]
	fn a_pin_from_an_earlier_visit_cancels_the_request_of_this_one() {
		test_runtime::install();
		Owner::new().with(|| {
			provide_context(Store::default());
			let screen = ScreenState::new();
			screen.provide();
			let open = || screen.build(|| Pin::new("test"));
			let leave = || screen.build(|| ());
			let first = open();
			first.locate(ready(Err(LocationFault::Denied)), pending::<()>());
			test_runtime::settle();
			let denied = Status::Failed(LocationFault::Denied);
			assert_eq!(first.request.get().1, denied);
			leave();

			let second = open();
			assert_eq!(second.request.get().1, Status::Idle);
			second.locate(ready(found(1.0, 2.0)), pending::<()>());
			first.load(Some(5.0), Some(6.0));
			test_runtime::settle();
			assert_eq!(second.request.get().1, Status::Idle);
			assert_eq!(second.text.get(), ("5".into(), "6".into()));

			second.locate(ready(found(7.0, 8.0)), pending::<()>());
			leave();
			test_runtime::settle();
			let third = open();
			assert_eq!(third.request.get().1, Status::Idle);
			assert_eq!(third.text.get(), ("5".into(), "6".into()));
		});
	}

	#[test]
	fn only_the_current_request_can_set_the_pin() {
		test_runtime::install();
		Owner::new().with(|| {
			let screen = ScreenState::new();
			screen.provide();
			let pin = screen.build(|| Pin::new("test"));
			let start = |lat, lon| pin.locate(ready(found(lat, lon)), pending::<()>());
			start(1.0, 2.0);
			pin.cancel();
			start(51.50012345, -0.00123456);
			test_runtime::settle();
			// Rounded up, and to the ten centimetres a phone can never beat.
			assert_eq!(pin.request.get().1, Status::Found(8));
			assert_eq!(pin.text.get(), ("51.500123".into(), "-0.001235".into()));

			start(3.0, 4.0);
			pin.load(Some(5.0), Some(6.0));
			test_runtime::settle();
			assert_eq!(pin.text.get(), ("5".into(), "6".into()));
			start(7.0, 8.0);
			screen.build(|| ());
			test_runtime::settle();
			assert_eq!(pin.text.get(), ("5".into(), "6".into()));
		});
	}

	#[test]
	fn phone_width_fallback_offers_every_distance_and_keeps_the_typed_pair() {
		test_runtime::install();
		Owner::new().with(|| {
			let l = crate::l10n::L10n::new(&[]);
			let pin = Pin::new("test");
			let problems = Problems::new("test");
			let radius = RwSignal::new(120);
			let mut ui = WidgetTester::new(
				move || {
					l.provide();
					pin.fields(true, radius, Some(120), problems)
				},
				320.0,
				2400.0,
			)
			.unwrap();
			ui.find(&Finder::test_id("editor-pin-map")).unwrap();
			ui.find(&Finder::text(l.editor_radius(120))).unwrap();
			let field = |label| Finder::aria_role(Role::TextBox, label);
			pin.locate(ready(found(1.0, 2.0)), pending::<()>());
			ui.enter_text(&field(l.editor_latitude_label()), "-12.3456789")
				.unwrap();
			test_runtime::settle();
			assert_eq!(pin.request.get().1, Status::Idle);
			ui.enter_text(&field(l.editor_longitude_label()), "123.4")
				.unwrap();
			for meters in [
				10, 25, 50, 75, 100, 150, 200, 250, 300, 500, 750, 1000, 1500, 2000, 3000, 5000,
			] {
				let button = Finder::aria_role(Role::Radio, l.editor_radius_choice(meters));
				let frame = ui.find(&button).unwrap().frame;
				assert!(frame.x >= 0.0 && frame.x + frame.width <= 320.0, "{meters}");
				ui.tap(&button).unwrap();
				assert_eq!(radius.get(), meters);
				ui.find(&Finder::text(l.editor_radius(meters))).unwrap();
			}
			assert_eq!(
				pin.for_save(true, radius.get()),
				Ok(Some((-12.3456789, 123.4)))
			);
		});
	}

	#[test]
	fn a_pair_has_three_decimals_each_and_a_decimal_comma_is_none() {
		let both = |lat: &str, lon: &str| Some((lat.to_owned(), lon.to_owned()));
		assert_eq!(pair("51.507400, -0.127800"), both("51.507400", "-0.127800"));
		assert_eq!(pair(" -33.8568,151.2153 "), both("-33.8568", "151.2153"));
		for text in [
			"51.5074",
			"51,5074",
			"51,5",
			"51.5, -0.1",
			"91.5074, 0.1278",
			"51.5074, 0.1278, 3.0001",
			"51.5074N, 0.1278W",
			"",
		] {
			assert_eq!(pair(text), None, "{text}");
		}
	}

	#[test]
	fn a_pair_typed_by_hand_keeps_every_digit_where_it_was_typed() {
		test_runtime::install();
		Owner::new().with(|| {
			let pin = Pin::new("test");
			let texts = |lat: &str, lon: &str| (lat.to_owned(), lon.to_owned());
			let type_in = |field, text: &str| {
				for end in 1..=text.len() {
					pin.edit(field, &text[..end]);
				}
			};
			let london = "51.507400, -0.127800";
			type_in(Spot::Latitude, london);
			assert_eq!(pin.text.get(), texts(london, "-0.127800"));
			assert_eq!(pin.for_save(true, 100), Ok(Some((51.5074, -0.1278))));

			// Changing one coordinate leaves the other as it is.
			pin.edit(Spot::Longitude, "-0.1279");
			assert_eq!(pin.text.get(), texts("51.507400", "-0.1279"));
			type_in(Spot::Longitude, "-33.8568,151.2153");
			assert_eq!(pin.text.get(), texts("-33.8568", "-33.8568,151.2153"));
			pin.edit(Spot::Latitude, "-33.9");
			assert_eq!(pin.text.get(), texts("-33.9", "151.2153"));

			// Pasted into either field, also over a coordinate, it fills both.
			for field in [Spot::Latitude, Spot::Longitude] {
				pin.edit(field, "1.5");
				pin.edit(field, london);
				assert_eq!(pin.text.get(), texts("51.507400", "-0.127800"));
			}
		});
	}

	#[test]
	fn the_map_places_the_pin_and_moves_it_without_a_drag() {
		test_runtime::install();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		owner.clone().with(|| {
			shared.provide();
			let l = crate::l10n::L10n::new(&[]);
			let pin = Pin::new("test");
			let problems = Problems::new("test");
			let room = crate::street_map::Room::new("editor.pin");
			let located = RwSignal::new(true);
			let radius = RwSignal::new(100);
			let mut ui = WidgetTester::new(
				move || {
					owner.with(|| {
						l.provide();
						pin.fields(located.get(), radius, None, problems)
					})
				},
				360.0,
				2400.0,
			)
			.unwrap();
			let frame = ui.find(&Finder::test_id("editor-pin-map")).unwrap().frame;
			room.set((frame.width, frame.height));
			ui.pump();

			let button = |name: &str| Finder::aria_role(Role::Button, name);
			let place = button(l.editor_pin_map_place());
			let map = ui.find(&Finder::test_id("editor-pin-map")).unwrap().frame;
			let area = Finder::test_id("map-area");
			// The whole world is no place for a pin.
			ui.find(&Finder::text(l.editor_pin_map_find())).unwrap();
			assert!(ui.find_all(&place).is_empty());
			for _ in 0..6 {
				ui.tap(&button(l.map_zoom_in())).unwrap();
			}
			ui.find(&Finder::text(l.editor_pin_map_ready())).unwrap();
			assert_eq!(pin.point(), None, "looking around places nothing");
			ui.tap(&place).unwrap();
			assert!(ui.find_all(&place).is_empty());
			let first = pin.point().unwrap();

			// Its whole area shows at once, unless proof can come from anywhere.
			ui.find(&Finder::text(l.editor_pin_map_area_hint()))
				.unwrap();
			let around = ui.find(&area).unwrap().frame;
			assert!((around.width - map.height / 2.0).abs() < 6.0, "{around:?}");
			located.set(false);
			ui.pump();
			ui.find(&Finder::text(l.editor_pin_map_hint())).unwrap();
			assert!(ui.find_all(&area).is_empty());
			located.set(true);
			ui.pump();

			ui.tap(&button(l.map_move_east())).unwrap();
			let east = pin.point().unwrap();
			assert!(east.1 > first.1 && (east.0 - first.0).abs() < 1e-5);
			ui.tap(&button(l.map_move_north())).unwrap();
			assert!(pin.point().unwrap().0 > east.0);

			// Zooming never moves it, not even to round it.
			pin.load(Some(51.123_456_789), Some(-0.987_654_321));
			ui.pump();
			for _ in 0..4 {
				ui.tap(&button(l.map_zoom_in())).unwrap();
			}
			ui.tap(&button(l.map_zoom_out())).unwrap();
			assert_eq!(pin.point(), Some((51.123_456_789, -0.987_654_321)));

			// Another radius shows its whole area again.
			assert!(pin.view.get().is_some());
			ui.tap(&Finder::aria_role(
				Role::Radio,
				l.editor_radius_choice(5000),
			))
			.unwrap();
			assert_eq!(pin.view.get(), None);

			// So does another place, typed while the map looks far around.
			for _ in 0..4 {
				ui.tap(&button(l.map_zoom_out())).unwrap();
			}
			assert!(ui.find_all(&area).is_empty());
			ui.find(&Finder::text(l.editor_pin_map_hint())).unwrap();
			let field = |label| Finder::aria_role(Role::TextBox, label);
			ui.enter_text(&field(l.editor_latitude_label()), "48.85837")
				.unwrap();
			ui.find(&area).unwrap();
			ui.find(&Finder::text(l.editor_pin_map_area_hint()))
				.unwrap();

			// The map ends before the poles, and leaves a pin there alone.
			ui.enter_text(&field(l.editor_latitude_label()), "89.5")
				.unwrap();
			assert!(ui.find_all(&area).is_empty());
			ui.tap(&button(l.map_move_east())).unwrap();
			ui.tap(&button(l.map_zoom_in())).unwrap();
			assert_eq!(pin.point(), Some((89.5, -0.987_654_321)));

			// One moved as far as the map goes stays on it.
			pin.load(Some(85.0511), Some(10.0));
			ui.pump();
			for _ in 0..3 {
				ui.tap(&button(l.map_move_north())).unwrap();
			}
			assert_eq!(pin.point(), Some((85.051_129, 10.0)));
			ui.find(&area).unwrap();

			// The phone's own answer still arrives while the map is open.
			pin.locate(ready(found(1.0, 2.0)), pending::<()>());
			test_runtime::settle();
			assert_eq!(pin.point(), Some((1.0, 2.0)));
		});
	}
}
