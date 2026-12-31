//! A creator's private pin. Keep partial edits as text until save, and only
//! replace both coordinates together when the creator asks the phone for a fix.

use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use leptoskit::native::{Live, Role};
use leptoskit::prelude::{Element, Get, GetUntracked, RwSignal, Set, View, remember_keyed};
use leptoskit::query::{now_ms, try_sleep};
use leptoskit::reactive::Executor;
use leptoskit_skribble::maps::Camera;

use super::pin_map::{can_show, pin_map};
use super::problems::{Issue, Problem, Problems, Spot};
use crate::chrome;
use crate::l10n::{L10n, use_l10n};
use crate::location::{Fix, LocationFault, PLACE_LIMIT_MS};
use crate::state::remember;
use crate::theme;

// The original picker steps plus the 250 m choice used by existing templates.
const RADII: [i64; 16] = [
	10, 25, 50, 75, 100, 150, 200, 250, 300, 500, 750, 1000, 1500, 2000, 3000, 5000,
];

/// Phones are often further out than this.
const SMALL_RADIUS: i64 = 50;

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
	/// What the creator chose to look at on the map. Until then it shows where
	/// they are, also when that becomes known only later.
	view: RwSignal<Option<Camera>>,
	/// Whether the creator opened the two fields.
	open: RwSignal<bool>,
	/// Whether the radius was changed before there was a pin. It's in sight then
	/// only for what's wrong with it, and has to stay once that is right. A pin
	/// takes that over.
	radius_first: RwSignal<bool>,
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
			open: remember(&format!("{key}.coordinates_open"), || false),
			radius_first: remember(&format!("{key}.radius_first"), || false),
		}
	}

	pub(super) fn load(self, latitude: Option<f64>, longitude: Option<f64>) {
		self.cancel();
		self.view.set(None);
		self.open.set(false);
		self.radius_first.set(false);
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
		let is_blank = lat.is_empty() && lon.is_empty();
		if required && is_blank {
			found.push(Problem::new(Spot::Pin, Issue::NoPin));
		}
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
		let point = if is_blank {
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
		// They can be open only for what's wrong, which this may put right.
		self.open.set(true);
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
		if self.point().is_some() {
			self.radius_first.set(false);
			// The pin is somewhere else now, so show its whole area.
			self.view.set(None);
		}
	}

	/// Puts the pin there, from anything but the two fields.
	fn put(self, (latitude, longitude): Point) {
		self.radius_first.set(false);
		self.text.set((typed(latitude), typed(longitude)));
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
						self.put((fix.latitude, fix.longitude));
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

	fn is_blank(self) -> bool {
		let (latitude, longitude) = self.text.get();
		latitude.trim().is_empty() && longitude.trim().is_empty()
	}

	/// `located` is whether proof has to come from the place. Nothing in a form
	/// that is `fixed` can be pressed, so the coordinates are in sight there.
	pub(super) fn fields(
		self,
		located: bool,
		radius: RwSignal<i64>,
		saved: Option<i64>,
		problems: Problems,
		fixed: bool,
	) -> Element {
		let l = use_l10n();
		let map = pin_map(
			self.point(),
			radius.get(),
			located,
			self.view,
			problems,
			move |point| {
				self.cancel();
				self.put(point);
			},
		);
		let (here, news) = cfg!(target_arch = "wasm32")
			.then(|| self.use_my_location(&l))
			.unzip();
		let is_wrong = |spot| problems.at(spot).is_some();
		// Nothing wrong is ever hidden, nor coordinates that the map doesn't show.
		let is_on_map = self.point().is_some_and(can_show);
		let stays_open = !self.is_blank() && (fixed || !is_on_map)
			|| is_wrong(Spot::Latitude)
			|| is_wrong(Spot::Longitude);
		let is_open = stays_open || self.open.get();
		let coordinates = chrome::Quiet::builder()
			.label(l.editor_coordinates())
			.on_press(move || {
				let closes = is_open && !stays_open;
				self.open.set(!closes);
				if !closes {
					problems.lead_to(Spot::Latitude);
				}
			})
			.seed(211)
			.build()
			.aria_expanded(is_open);
		let has_radius =
			self.point().is_some() || is_wrong(Spot::Radius) || self.radius_first.get();
		// The ways to find the place come first, and the radius is right under the
		// circle it changes. What comes and goes above the others must not take the
		// focus from them, so they have keys.
		View()
			.class(theme::STACK)
			.child(
				View()
					// Tight enough to be side by side on a phone 360 points wide, and in
					// the narrow column of a wide window.
					.class("flex flex-row flex-wrap items-center gap-2")
					.children(
						here.into_iter()
							.chain([coordinates])
							.map(|way| way.class("sm:px-4")),
					),
			)
			.children(news.into_iter().flatten())
			.children(is_open.then(|| self.coordinate_fields(problems).key("coordinates")))
			.child(map.key("map"))
			.children(has_radius.then(|| self.radius(radius, saved, problems).key("radius")))
	}

	/// The button that puts the pin where the phone is, and how that went.
	fn use_my_location(self, l: &L10n) -> (Element, Vec<Element>) {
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
		let message = match status {
			Status::Idle => None,
			Status::Locating => Some(l.do_nearby_locating().to_owned()),
			Status::Found(meters) => Some(l.editor_location_found(meters)),
			Status::Failed(fault) => Some(fault.message(l).to_owned()),
		};
		let mut news =
			Vec::from_iter(message.map(|text| chrome::Body(text).aria_live(Live::Polite)));
		if let Status::Failed(fault) = status
			&& crate::host::HAS_SETTINGS
			&& fault.needs_settings()
		{
			news.push(chrome::OpenSettings(210));
		}
		(action, news)
	}

	fn coordinate_fields(self, problems: Problems) -> Element {
		let (latitude, longitude) = self.text.get();
		let field = |spot, value: String| {
			problems.field(spot, value, false, move |next| self.edit(spot, next))
		};
		View()
			.class(theme::STACK)
			.child(field(Spot::Latitude, latitude))
			.child(field(Spot::Longitude, longitude))
	}

	/// How far from the pin still counts, with a button for less and one for more.
	fn radius(self, radius: RwSignal<i64>, saved: Option<i64>, problems: Problems) -> Element {
		let l = use_l10n();
		let meters = radius.get();
		let options = radius_options(saved, meters);
		let smaller = options.iter().rev().find(|&&option| option < meters);
		let larger = options.iter().find(|&&option| option > meters);
		let go_to = |next: Option<&i64>| {
			next.map(|&next| {
				move || {
					radius.set(next);
					if self.point().is_some() {
						// Show the whole area again.
						self.view.set(None);
					} else {
						self.radius_first.set(true);
					}
				}
			})
		};
		let distance = chrome::Label(l.editor_radius(meters)).class("text-center");
		let stepper = View()
			// The buttons stay where they are, however long the distance is.
			.class("w-full max-w-xs flex-row items-center gap-3")
			.child(chrome::sign_button(
				l.editor_radius_smaller(),
				"−",
				go_to(smaller),
				260,
			))
			.child(
				View()
					.class("flex-1 min-w-0 items-center")
					.aria_live(Live::Polite)
					.child(distance),
			)
			.child(chrome::sign_button(
				l.editor_radius_larger(),
				"+",
				go_to(larger),
				261,
			));
		let warning = (meters < SMALL_RADIUS).then(|| chrome::Muted(l.editor_radius_small()));
		let group = View()
			.class("w-full min-w-0 gap-1")
			.role(Role::Group)
			.aria_label(l.editor_radius_semantic())
			.child(stepper)
			.child(View().aria_live(Live::Polite).children(warning));
		problems.choices(Spot::Radius, group)
	}
}

#[cfg(test)]
pub(super) mod tests {
	use std::future::{pending, ready};

	use leptoskit::reactive::{Owner, provide_context};
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::{Finder, WidgetTester};

	use super::*;
	use crate::editor::problems::tests::ready as draft;
	use crate::editor::status::tests::{SAVE, Screen, action};
	use crate::model::{DraftInput, DraftStatus};
	use crate::partner_test::{ButtonState, button};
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

	/// What a press on "Use my location" does to the form `key`, until the phone
	/// answers. Only the app has that button, and not its tests.
	pub fn locates(store: &Store, key: &str) {
		let request: RwSignal<(u64, Status)> =
			store.signal(&format!("{key}.location"), || (0, Status::Idle));
		request.set((1, Status::Locating));
	}

	/// The phone says that `pin` belongs at `latitude` and `longitude`.
	pub fn find(pin: Pin, latitude: f64, longitude: f64) {
		pin.locate(ready(found(latitude, longitude)), pending::<()>());
	}

	fn shows_radius(screen: &Screen) -> bool {
		let l = L10n::new(&[]);
		let buttons = [l.editor_radius_smaller(), l.editor_radius_larger()];
		let shown = screen.buttons(&buttons);
		assert_eq!(shown[0], shown[1]);
		shown[0] == 1
	}

	/// A browser and a phone keep the focus on a button for as long as it's the
	/// same one, and a browser only while it isn't disabled.
	#[test]
	fn two_buttons_reach_every_distance_and_keep_the_keyboards_place() {
		let l = L10n::new(&[]);
		let (smaller, larger) = (l.editor_radius_smaller(), l.editor_radius_larger());
		let mut screen = Screen::editing(DraftInput {
			latitude: Some(51.5),
			longitude: Some(-0.12),
			radius_meters: 120,
			..draft()
		});
		let parts = |screen: &Screen| [smaller, larger].map(|name| screen.part(name));
		let before = parts(&screen);
		let check = |screen: &Screen, meters: i64| {
			let distance = l.editor_radius(meters);
			assert_eq!(screen.shows(&distance), 1, "{meters}");
			let page = screen.ui.semantics();
			let said = |text: &str| {
				let mut lines = page.lines().filter(|line| line.contains("live=polite"));
				lines.any(|line| line.contains(text))
			};
			assert!(said(&distance), "{meters}: {page}");
			assert_eq!(said(l.editor_radius_small()), meters < 50, "{meters}");
			let at_end = |end| {
				if end {
					ButtonState::BUSY
				} else {
					ButtonState::Ready
				}
			};
			for (name, end) in [(smaller, meters == 10), (larger, meters == 5000)] {
				let found = screen.ui.find(&button(name)).unwrap();
				assert_eq!(ButtonState::of(&found), at_end(end), "{name} {meters}");
				assert!(found.frame.width >= 44.0 && found.frame.height >= 44.0);
			}
			assert_eq!(parts(screen), before, "{meters}");
		};
		// The saved distance is one of them, also on the way back.
		let steps = radius_options(Some(120), 120);
		let saved = steps.iter().position(|&meters| meters == 120).unwrap();
		check(&screen, 120);
		for &meters in steps[..saved].iter().rev() {
			screen.press(smaller);
			check(&screen, meters);
		}
		// A phone doesn't deliver a press to a disabled button at all.
		if cfg!(not(feature = "native")) {
			screen.press(smaller);
			check(&screen, 10);
		}
		for &meters in &steps[1..] {
			screen.press(larger);
			check(&screen, meters);
		}
		if cfg!(not(feature = "native")) {
			screen.press(larger);
			check(&screen, 5000);
		}
	}

	#[test]
	fn coordinates_open_for_the_creator_and_for_whatever_is_no_pin() {
		let l = L10n::new(&[]);
		let (latitude, longitude) = (l.editor_latitude_label(), l.editor_longitude_label());
		let field = |label| Finder::aria_role(Role::TextBox, label);
		let is_open = |screen: &Screen| {
			let toggle = screen.ui.find(&button(l.editor_coordinates())).unwrap();
			let fields = [latitude, longitude].map(|label| screen.ui.find_all(&field(label)).len());
			let is_open = fields == [1, 1];
			assert!(is_open || fields == [0, 0]);
			assert_eq!(toggle.props.aria().expanded, Some(is_open));
			is_open
		};
		let mut screen = Screen::open(crate::Route::NewAction);
		assert!(!is_open(&screen) && !shows_radius(&screen));
		screen.press(l.editor_coordinates());
		assert!(is_open(&screen) && !shows_radius(&screen));
		let opened = screen.focuses(&field(latitude), None);
		screen.press(l.editor_coordinates());
		assert!(!is_open(&screen));
		screen.press(l.editor_coordinates());
		let opened = screen.focuses(&field(latitude), opened);

		// Half a pin can't be put away. A press leads to it instead.
		let enter = |screen: &mut Screen, label, text| {
			screen.ui.enter_text(&field(label), text).unwrap();
			screen.ui.pump();
		};
		enter(&mut screen, latitude, "51.5");
		screen.press(l.editor_coordinates());
		assert!(is_open(&screen) && !shows_radius(&screen));
		screen.focuses(&field(latitude), opened);
		enter(&mut screen, longitude, "-0.12");
		assert!(is_open(&screen) && shows_radius(&screen));
		screen.press(l.editor_coordinates());
		assert!(!is_open(&screen) && shows_radius(&screen));

		// Emptying the fields leaves them where they are.
		screen.press(l.editor_coordinates());
		for label in [latitude, longitude] {
			enter(&mut screen, label, "");
			assert!(is_open(&screen), "{label}");
		}
		assert!(!shows_radius(&screen));

		// A pin that was saved needs no fields, unless the map ends before it. What
		// can't be a pin does, and stays open while it's put right.
		let mut far = Screen::editing(DraftInput {
			latitude: Some(89.5),
			longitude: Some(-0.12),
			..draft()
		});
		assert!(is_open(&far) && shows_radius(&far));
		enter(&mut far, latitude, "8");
		assert!(is_open(&far) && shows_radius(&far));
		for (saved, opens) in [(Some(51.5), false), (Some(91.0), true), (None, true)] {
			let mut screen = Screen::editing(DraftInput {
				latitude: saved,
				longitude: Some(-0.12),
				..draft()
			});
			assert_eq!(is_open(&screen), opens, "{saved:?}");
			assert_eq!(shows_radius(&screen), !opens, "{saved:?}");
			if opens {
				screen.press(SAVE);
				assert!(is_open(&screen), "{saved:?}");
				let wrong = screen.ui.find(&field(latitude)).unwrap();
				assert!(wrong.props.aria().description.is_some(), "{saved:?}");
				enter(&mut screen, latitude, "5");
				assert!(is_open(&screen) && shows_radius(&screen), "{saved:?}");
				// The next digit goes to the same field.
				enter(&mut screen, latitude, "51");
			}
		}
	}

	/// Nobody can open them there, so they're in sight like everything else.
	#[test]
	fn an_action_that_cant_change_shows_its_coordinates() {
		let l = L10n::new(&[]);
		for pin in [Some((51.5, -0.12)), None] {
			let mut action = action(DraftStatus::Live);
			(action.latitude, action.longitude) = pin.unzip();
			let screen = Screen::editing(action);
			let toggle = screen.ui.find(&button(l.editor_coordinates())).unwrap();
			assert_eq!(toggle.props.aria().expanded, Some(pin.is_some()));
			let labels = [l.editor_latitude_label(), l.editor_longitude_label()];
			let shown = labels.map(|label| {
				let field = Finder::aria_role(Role::TextBox, label);
				let found = screen.ui.find_all(&field);
				found.first().and_then(|field| field.props.value.clone())
			});
			let expected = pin.map(|(lat, lon)| [lat, lon].map(|v: f64| v.to_string()));
			assert_eq!(shown, expected.map_or([None, None], |pin| pin.map(Some)));
		}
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
			assert_eq!(pin.for_save(true, 100), wrong(&[(Spot::Pin, Issue::NoPin)]));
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
					pin.fields(true, radius, Some(120), problems, false)
				},
				320.0,
				2400.0,
			)
			.unwrap();
			ui.find(&Finder::test_id("editor-pin-map")).unwrap();
			let (smaller, larger) = (l.editor_radius_smaller(), l.editor_radius_larger());
			assert!(ui.find_all(&button(larger)).is_empty(), "no pin yet");
			ui.tap(&button(l.editor_coordinates())).unwrap();
			let field = |label| Finder::aria_role(Role::TextBox, label);
			pin.locate(ready(found(1.0, 2.0)), pending::<()>());
			ui.enter_text(&field(l.editor_latitude_label()), "-12.3456789")
				.unwrap();
			test_runtime::settle();
			assert_eq!(pin.request.get().1, Status::Idle);
			ui.enter_text(&field(l.editor_longitude_label()), "123.4")
				.unwrap();
			ui.find(&Finder::text(l.editor_radius(120))).unwrap();
			while radius.get() > 10 {
				ui.tap(&button(smaller)).unwrap();
			}
			for meters in [
				10, 25, 50, 75, 100, 120, 150, 200, 250, 300, 500, 750, 1000, 1500, 2000, 3000,
				5000,
			] {
				assert_eq!(radius.get(), meters);
				ui.find(&Finder::text(l.editor_radius(meters))).unwrap();
				for name in [smaller, larger] {
					let frame = ui.find(&button(name)).unwrap().frame;
					assert!(frame.x >= 0.0 && frame.x + frame.width <= 320.0, "{meters}");
				}
				if meters < 5000 {
					ui.tap(&button(larger)).unwrap();
				}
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
						pin.fields(located.get(), radius, None, problems, false)
					})
				},
				360.0,
				2400.0,
			)
			.unwrap();
			let frame = ui.find(&Finder::test_id("editor-pin-map")).unwrap().frame;
			room.set((frame.width, frame.height));
			ui.pump();

			let place = button(l.editor_pin_map_place());
			let map = ui.find(&Finder::test_id("editor-pin-map")).unwrap().frame;
			let area = Finder::test_id("map-area");
			// The whole world is no place for a pin.
			assert!(ui.find_all(&place).is_empty());
			// Only proof that can come from anywhere can do without one.
			let hints = [l.editor_pin_map_find(), l.editor_pin_map_find_checked()];
			for (checked, hint) in [(false, 0), (true, 1)] {
				located.set(checked);
				ui.pump();
				let shown = hints.map(|hint| ui.find_all(&Finder::text(hint)).len());
				assert_eq!((shown[hint], shown[1 - hint]), (1, 0));
			}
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
			while radius.get() < 5000 {
				ui.tap(&button(l.editor_radius_larger())).unwrap();
				assert_eq!(pin.view.get(), None);
			}

			// So does another place, typed while the map looks far around.
			for _ in 0..4 {
				ui.tap(&button(l.map_zoom_out())).unwrap();
			}
			assert!(ui.find_all(&area).is_empty());
			ui.find(&Finder::text(l.editor_pin_map_hint())).unwrap();
			ui.tap(&button(l.editor_coordinates())).unwrap();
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

	/// Opens a new action and does `before`. Then the phone turns out to be in
	/// `zone`. Returns how many presses on "Zoom in" it takes until a pin can be
	/// placed, and where that is without moving the map.
	fn zoom_in_and_place(zone: &str, before: fn(&mut Screen, &L10n)) -> (usize, Point) {
		let l = L10n::new(&[]);
		let mut screen = Screen::open(crate::Route::NewAction);
		screen
			.owner
			.with(|| crate::street_map::Room::new("editor.pin").set((358.0, 286.0)));
		screen.ui.pump();
		before(&mut screen, &l);
		let _here = crate::zone::somewhere::set_zone(zone);
		screen.ui.pump();
		let mut presses = 0;
		while screen.buttons(&[l.editor_pin_map_place()]) == [0] {
			assert_eq!(screen.shows(l.editor_pin_map_find()), 1);
			assert!(!shows_radius(&screen), "no pin is set");
			screen.press(l.map_zoom_in());
			presses += 1;
		}
		screen.press(l.editor_pin_map_place());
		let key = crate::editor::copy::blank_key;
		let pin = screen.owner.with(|| Pin::new(&key()));
		(presses, pin.point().unwrap())
	}

	#[test]
	fn the_map_moves_to_the_creators_city_until_they_move_it_themselves() {
		let near = |(latitude, longitude): Point, city: Point| {
			(latitude - city.0).abs() < 1e-3 && (longitude - city.1).abs() < 1e-3
		};
		let (presses, pin) = zoom_in_and_place("Africa/Lagos", |_, _| {});
		assert_eq!(presses, 4);
		assert!(near(pin, (6.45, 3.4)), "{pin:?}");

		// Zooming is already looking somewhere.
		let (presses, pin) = zoom_in_and_place("Africa/Lagos", |screen, l| {
			screen.press(l.map_zoom_in());
		});
		assert_eq!(presses, 5);
		assert!(near(pin, (25.0, 10.0)), "{pin:?}");

		// Nobody's city: the whole world, as without a zone.
		let (presses, pin) = zoom_in_and_place("Etc/GMT+5", |_, _| {});
		assert_eq!(presses, 6);
		assert!(near(pin, (25.0, 10.0)), "{pin:?}");
	}
}
