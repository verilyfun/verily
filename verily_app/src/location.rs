//! One fresh position, as accurate as the device can make it.
//!
//! The first answer is usually a rough one from Wi-Fi or a mobile mast, and a
//! satellite fix follows a few seconds later. Each read therefore keeps
//! listening until a position is good enough, or until waiting longer stops
//! paying off, and returns the most accurate one it heard. Where the exact
//! place matters, it asks for a new position rather than a remembered one.
//!
//! Android and Apple devices use their own location services, and a browser
//! uses its Geolocation API. Windows and Linux have no location source, so
//! they report [`LocationFault::Unavailable`].

#![cfg_attr(
	not(all(target_arch = "wasm32", any(feature = "native", feature = "web"))),
	allow(dead_code, reason = "only a running app reads a position")
)]

use crate::l10n::L10n;

/// A measured position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
	pub latitude: f64,
	pub longitude: f64,
	/// The radius the platform is 68% sure of, not a promise.
	pub accuracy_meters: f64,
	pub captured_at_ms: i64,
	/// Whether software supplied the position. A browser can't tell.
	pub simulated: Option<bool>,
}

/// Why there is no position to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationFault {
	/// This device has no location source.
	Unavailable,
	/// Location is off for the whole phone.
	#[cfg_attr(
		not(feature = "native"),
		allow(dead_code, reason = "a browser can't tell")
	)]
	Off,
	/// The person, or the device's settings, said no.
	Denied,
	/// Only an approximate position was shared where an exact one is needed.
	#[cfg_attr(
		not(feature = "native"),
		allow(dead_code, reason = "a browser can't tell")
	)]
	Approximate,
	/// Nothing usable arrived in time.
	NotFound,
	/// An app on the device supplied the position.
	Simulated,
}

impl LocationFault {
	/// What to tell someone who asked to use their location.
	pub fn message(self, l10n: &L10n) -> &'static str {
		match self {
			Self::Unavailable => l10n.location_unavailable(),
			Self::Off => l10n.do_nearby_services_off_body(),
			Self::Denied => l10n.location_denied(),
			Self::Approximate => l10n.location_approximate(),
			Self::NotFound => l10n.location_not_found(),
			Self::Simulated => l10n.location_simulated(),
		}
	}

	/// Whether the settings hold the way on. A phone stops asking after a no,
	/// so trying again changes nothing.
	pub const fn needs_settings(self) -> bool {
		matches!(self, Self::Denied | Self::Approximate)
	}
}

/// How accurate a position has to be, and how long to wait for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Goal {
	/// Take a position this accurate at once.
	good_meters: u32,
	/// Settle for a position this accurate once `settle_ms` has passed.
	usable_meters: u32,
	settle_ms: u32,
	timeout_ms: u32,
	/// The oldest position to accept. Zero takes only new ones.
	maximum_age_ms: u32,
	/// Ask for an exact position rather than an approximate one.
	precise: bool,
}

impl Goal {
	/// Nearby search rounds to a cell of about 560 m, so a recent, rough
	/// position is enough and approximate access is all it asks for.
	const AREA: Self = Self {
		good_meters: 300,
		usable_meters: 2_000,
		settle_ms: 3_000,
		timeout_ms: 20_000,
		maximum_age_ms: 60_000,
		precise: false,
	};
	/// A place check or a creator's pin.
	const PLACE: Self = Self {
		good_meters: 10,
		usable_meters: 65,
		settle_ms: 8_000,
		timeout_ms: 30_000,
		maximum_age_ms: 0,
		precise: true,
	};
}

/// The most accurate position heard before `goal` is met or time runs out.
///
/// `next` waits up to the given milliseconds for a position newer than the
/// last one, which it receives as that position's timestamp.
async fn best<N, F>(goal: Goal, now: impl Fn() -> u64, mut next: N) -> Result<Fix, LocationFault>
where
	N: FnMut(u32, Option<i64>) -> F,
	F: Future<Output = Result<Fix, LocationFault>>,
{
	let mut deadline = now().saturating_add(goal.timeout_ms.into());
	let mut best: Option<Fix> = None;
	let mut last = None;
	while let Ok(wait) = u32::try_from(deadline.saturating_sub(now()))
		&& wait > 0
	{
		let fix = match next(wait, last).await {
			Ok(fix) => fix,
			Err(LocationFault::NotFound) => break,
			Err(fault) => return Err(fault),
		};
		if fix.simulated == Some(true) {
			return Err(LocationFault::Simulated);
		}
		last = Some(fix.captured_at_ms);
		if best.is_none_or(|best| fix.accuracy_meters < best.accuracy_meters) {
			best = Some(fix);
		}
		if fix.accuracy_meters <= f64::from(goal.good_meters) {
			break;
		}
		if fix.accuracy_meters <= f64::from(goal.usable_meters) {
			deadline = deadline.min(now().saturating_add(goal.settle_ms.into()));
		}
	}
	best.ok_or(LocationFault::NotFound)
}

/// How long someone has to answer a question about their location.
const ANSWER_MS: u32 = 60_000;

/// When a screen may stop waiting for [`place`]. Later than any answer that
/// comes in time, so it only ends a read that got stuck.
pub const PLACE_LIMIT_MS: u64 = (ANSWER_MS + Goal::PLACE.timeout_ms + 15_000) as u64;

/// How long a browser may take over its first position. `allowed` is whether it
/// says that it won't ask: only a yes means that nobody has to answer first.
#[cfg(any(test, not(feature = "native")))]
const fn first_wait_ms(goal: Goal, allowed: Option<bool>) -> u32 {
	match allowed {
		Some(true) => goal.timeout_ms,
		Some(false) | None => ANSWER_MS,
	}
}

/// As [`best`], from a source that asks for permission before its first
/// position, which may take `answer_ms`. The clock starts once that has
/// arrived.
#[cfg(any(test, not(feature = "native")))]
async fn best_once_asked<N, F>(
	goal: Goal,
	answer_ms: u32,
	now: impl Fn() -> u64,
	mut next: N,
) -> Result<Fix, LocationFault>
where
	N: FnMut(u32) -> F,
	F: Future<Output = Result<Fix, LocationFault>>,
{
	let mut first = Some(next(answer_ms).await?);
	best(goal, now, |wait, _| {
		let heard = first.take().ok_or_else(|| next(wait));
		async {
			match heard {
				Ok(fix) => Ok(fix),
				Err(next) => next.await,
			}
		}
	})
	.await
}

#[cfg(all(feature = "native", any(test, target_arch = "wasm32")))]
mod access {
	use leptoskit_bridge::Error;
	use leptoskit_plugin_location::{AccuracyPermission, Permission, Status};

	use super::LocationFault;

	pub(super) fn fault(error: Error) -> LocationFault {
		match error {
			// Every phone has a location source, so someone turned it off.
			Error::Unavailable if crate::host::HAS_SETTINGS => LocationFault::Off,
			Error::Unavailable => LocationFault::Unavailable,
			Error::PermissionDenied => LocationFault::Denied,
			_ => LocationFault::NotFound,
		}
	}

	/// Asks at most once. A yes or a no that settles the matter is never asked
	/// about again, but approximate access doesn't settle it for an exact
	/// place: Nearby asks for nothing more, so the person may never have been
	/// asked. Android then offers to change to precise location, and an iPhone
	/// answers with what it already has.
	pub(super) async fn allow<F>(
		current: Result<Permission, Error>,
		precise: bool,
		request: impl FnOnce(bool) -> F,
	) -> Result<(), LocationFault>
	where
		F: Future<Output = Result<Permission, Error>>,
	{
		let permission = match current {
			Ok(known) if answered(known, precise) => known,
			Err(error @ Error::Unavailable) => return Err(fault(error)),
			_ => request(precise).await.map_err(fault)?,
		};
		match (permission.status, permission.accuracy) {
			(Status::Granted, AccuracyPermission::Reduced) if precise => {
				Err(LocationFault::Approximate)
			}
			(Status::Granted, _) => Ok(()),
			_ => Err(LocationFault::Denied),
		}
	}

	/// Whether the permission so far already answers this request.
	fn answered(known: Permission, precise: bool) -> bool {
		match known.status {
			Status::Unknown | Status::Prompt => false,
			Status::Granted => !precise || known.accuracy != AccuracyPermission::Reduced,
			_ => true,
		}
	}
}

#[cfg(all(target_arch = "wasm32", feature = "native"))]
mod device {
	use leptoskit::query::now_ms;
	use leptoskit_plugin_location::guest::Location;
	use leptoskit_plugin_location::{LocationError, Options};

	use super::access::{allow, fault};
	use super::{Fix, Goal, LocationFault};

	pub(super) async fn allowed(goal: Goal) -> Result<(), LocationFault> {
		let location = Location::new().map_err(fault)?;
		allow(location.permission().await, goal.precise, |precise| {
			location.request_permission(precise)
		})
		.await
	}

	pub(super) async fn read(goal: Goal) -> Result<Fix, LocationFault> {
		let location = Location::new().map_err(fault)?;
		super::best(goal, now_ms, |wait, after| {
			listen(&location, goal, wait, after)
		})
		.await
	}

	async fn listen(
		location: &Location,
		goal: Goal,
		wait: u32,
		after: Option<i64>,
	) -> Result<Fix, LocationFault> {
		let options = Options::new(goal.precise, wait, goal.maximum_age_ms).map_err(fault)?;
		let fix = match after {
			None => location.current(options).await,
			#[expect(
				clippy::cast_precision_loss,
				reason = "a Unix time in milliseconds is far below 2^52"
			)]
			Some(after) => location.next(options, after as f64).await,
		}
		.map_err(|error| match error {
			LocationError::TimedOut => LocationFault::NotFound,
			LocationError::Bridge(error) => fault(error),
		})?;
		// Round up, so waiting for a newer position never repeats this one.
		#[expect(
			clippy::cast_possible_truncation,
			reason = "the plugin checked the Unix time in milliseconds"
		)]
		let captured_at_ms = fix.timestamp_ms.ceil() as i64;
		Ok(Fix {
			latitude: fix.latitude,
			longitude: fix.longitude,
			accuracy_meters: fix.accuracy_m,
			captured_at_ms,
			simulated: fix.simulated,
		})
	}
}

/// One watch for the whole read, which also asks for permission. LeptosKit's
/// browser module asks `navigator.permissions` first and starts a watch for
/// each position, and neither is reliable. Firefox [never reports a yes that it
/// won't remember][firefox], and Safari [didn't for years][safari]. A computer
/// that isn't moving can answer a second watch with the position it gave the
/// first, or with nothing at all.
///
/// [firefox]: https://bugzilla.mozilla.org/show_bug.cgi?id=1719651
/// [safari]: https://bugs.webkit.org/show_bug.cgi?id=258726
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod browser {
	use std::cell::RefCell;
	use std::collections::VecDeque;
	use std::future::poll_fn;
	use std::pin::pin;
	use std::rc::Rc;
	use std::task::{Poll, Waker};
	use std::time::Duration;

	use leptoskit::query::{now_ms, try_sleep};
	use wasm_bindgen::JsCast as _;
	use wasm_bindgen::closure::Closure;
	use wasm_bindgen_futures::JsFuture;
	use web_sys::{Geolocation, PermissionDescriptor, PermissionName, PermissionState};
	use web_sys::{PermissionStatus, Position, PositionError, PositionOptions};

	use super::{Fix, Goal, LocationFault};

	/// What the browser said and nobody has listened to yet.
	#[derive(Default)]
	struct Heard {
		answers: VecDeque<Result<Fix, LocationFault>>,
		listener: Option<Waker>,
	}

	type Ear = Rc<RefCell<Heard>>;

	fn tell(ear: &Ear, answer: Result<Fix, LocationFault>) {
		let mut heard = ear.borrow_mut();
		heard.answers.push_back(answer);
		let listener = heard.listener.take();
		drop(heard);
		if let Some(listener) = listener {
			listener.wake();
		}
	}

	struct Watch {
		geolocation: Geolocation,
		id: i32,
		ear: Ear,
		_found: Closure<dyn FnMut(Position)>,
		_failed: Closure<dyn FnMut(PositionError)>,
	}

	impl Drop for Watch {
		fn drop(&mut self) {
			self.geolocation.clear_watch(self.id);
		}
	}

	impl Watch {
		fn start(goal: Goal) -> Result<Self, LocationFault> {
			let geolocation = web_sys::window()
				.and_then(|window| window.navigator().geolocation().ok())
				.ok_or(LocationFault::Unavailable)?;
			let options = PositionOptions::new();
			options.set_enable_high_accuracy(goal.precise);
			options.set_maximum_age(goal.maximum_age_ms);
			// Without a timeout: Chromium counts the time that someone takes to
			// answer its question.

			let ear = Ear::default();
			let found = Closure::<dyn FnMut(Position)>::new({
				let ear = Rc::clone(&ear);
				move |position| tell(&ear, Ok(fix(&position)))
			});
			let failed = Closure::<dyn FnMut(PositionError)>::new({
				let ear = Rc::clone(&ear);
				move |error: PositionError| {
					tell(
						&ear,
						Err(if error.code() == PositionError::PERMISSION_DENIED {
							LocationFault::Denied
						} else {
							LocationFault::NotFound
						}),
					);
				}
			});
			let id = geolocation
				.watch_position_with_error_callback_and_options(
					found.as_ref().unchecked_ref(),
					Some(failed.as_ref().unchecked_ref()),
					&options,
				)
				.map_err(|_| LocationFault::Denied)?;
			Ok(Self {
				geolocation,
				id,
				ear,
				_found: found,
				_failed: failed,
			})
		}

		async fn next(&self, wait: u32) -> Result<Fix, LocationFault> {
			let mut late = pin!(try_sleep(Duration::from_millis(wait.into())));
			poll_fn(|cx| {
				let mut heard = self.ear.borrow_mut();
				if let Some(answer) = heard.answers.pop_front() {
					return Poll::Ready(answer);
				}
				heard.listener = Some(cx.waker().clone());
				late.as_mut().poll(cx).map(|_| Err(LocationFault::NotFound))
			})
			.await
		}
	}

	fn fix(position: &Position) -> Fix {
		let coordinates = position.coords();
		#[expect(
			clippy::cast_possible_truncation,
			reason = "a Unix time in milliseconds is far below 2^63"
		)]
		let captured_at_ms = position.timestamp() as i64;
		Fix {
			latitude: coordinates.latitude(),
			longitude: coordinates.longitude(),
			accuracy_meters: coordinates.accuracy(),
			captured_at_ms,
			simulated: None,
		}
	}

	/// Whether the browser says it won't ask. Only a yes is worth anything.
	async fn allowed() -> Option<bool> {
		let permissions = web_sys::window()?.navigator().permissions().ok()?;
		let location = PermissionDescriptor::new(PermissionName::Geolocation);
		let status = JsFuture::from(permissions.query(&location).ok()?).await;
		let status: PermissionStatus = status.ok()?.dyn_into().ok()?;
		Some(status.state() == PermissionState::Granted)
	}

	pub(super) async fn read(goal: Goal) -> Result<Fix, LocationFault> {
		let answer_ms = super::first_wait_ms(goal, allowed().await);
		let watch = Watch::start(goal)?;
		super::best_once_asked(goal, answer_ms, now_ms, |wait| watch.next(wait)).await
	}
}

/// Roughly where someone is, for Nearby. Round it before keeping or sending it.
pub async fn area() -> Result<Fix, LocationFault> {
	locate(Goal::AREA).await
}

/// Exactly where someone is, for a place check or a creator's pin.
pub async fn place() -> Result<Fix, LocationFault> {
	#[cfg(all(feature = "android", target_arch = "wasm32"))]
	{
		// The location plugin asks Android 12 and later for a balanced
		// position, which can leave satellites off. The capture plugin asks for
		// the most accurate one and holds the session open while it settles.
		device::allowed(Goal::PLACE).await?;
		let goal = Goal::PLACE;
		let fix = verily_capture::guest::VerilyCapture::new()
			.map_err(access::fault)?
			.capture_location(&verily_capture::LocationGoal {
				good_meters: goal.good_meters,
				usable_meters: goal.usable_meters,
				settle_ms: goal.settle_ms,
				timeout_ms: goal.timeout_ms,
			})
			.await
			.map_err(access::fault)?
			.ok_or(LocationFault::NotFound)?;
		if fix.is_mock {
			return Err(LocationFault::Simulated);
		}
		Ok(Fix {
			latitude: fix.latitude,
			longitude: fix.longitude,
			accuracy_meters: fix.accuracy_meters,
			captured_at_ms: fix.captured_at_ms,
			simulated: Some(false),
		})
	}
	#[cfg(not(all(feature = "android", target_arch = "wasm32")))]
	{
		locate(Goal::PLACE).await
	}
}

async fn locate(goal: Goal) -> Result<Fix, LocationFault> {
	#[cfg(all(target_arch = "wasm32", feature = "native"))]
	{
		device::allowed(goal).await?;
		device::read(goal).await
	}
	#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
	{
		browser::read(goal).await
	}
	#[cfg(not(all(target_arch = "wasm32", any(feature = "native", feature = "web"))))]
	{
		let _ = goal;
		Err(LocationFault::Unavailable)
	}
}

#[cfg(test)]
mod tests {
	use std::cell::{Cell, RefCell};
	use std::collections::VecDeque;
	use std::future::ready;
	use std::pin::pin;
	use std::task::{Context, Poll, Waker};

	use super::*;

	/// The fakes answer at once, so a pending future is a test failure.
	fn run<T>(future: impl Future<Output = T>) -> T {
		match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
			Poll::Ready(result) => result,
			Poll::Pending => panic!("the read did not finish"),
		}
	}

	/// Plays positions as `(milliseconds after the last, metres)`. Returns the
	/// result and how long the read took.
	fn play(goal: Goal, heard: &[(u64, f64)]) -> (Result<Fix, LocationFault>, u64) {
		let clock = Cell::new(1_000_000);
		let heard = RefCell::new(heard.iter().copied().collect::<VecDeque<_>>());
		let last = Cell::new(None);
		let result = run(best(
			goal,
			|| clock.get(),
			|wait, after| {
				assert_eq!(after, last.get(), "the read lost its place");
				let next = heard.borrow_mut().pop_front();
				ready(match next {
					Some((delay, accuracy_meters)) if delay <= u64::from(wait) => {
						clock.set(clock.get() + delay);
						let captured_at_ms = i64::try_from(clock.get()).unwrap();
						last.set(Some(captured_at_ms));
						Ok(Fix {
							latitude: 51.5,
							longitude: -0.12,
							accuracy_meters,
							captured_at_ms,
							simulated: Some(false),
						})
					}
					_ => {
						clock.set(clock.get() + u64::from(wait));
						Err(LocationFault::NotFound)
					}
				})
			},
		));
		(result, clock.get() - 1_000_000)
	}

	fn accuracy(result: Result<Fix, LocationFault>) -> f64 {
		result.unwrap().accuracy_meters
	}

	#[test]
	fn a_rough_first_answer_waits_for_the_satellite_fix() {
		let (fix, took) = play(Goal::PLACE, &[(200, 900.0), (3_000, 40.0), (2_000, 6.0)]);
		assert!((accuracy(fix) - 6.0).abs() < f64::EPSILON);
		assert_eq!(took, 5_200, "a good position ends the wait");
	}

	#[test]
	fn a_usable_answer_only_waits_for_the_settling_time() {
		let (fix, took) = play(Goal::PLACE, &[(1_000, 30.0), (3_000, 20.0), (3_000, 45.0)]);
		assert!(
			(accuracy(fix) - 20.0).abs() < f64::EPSILON,
			"the best is kept"
		);
		assert_eq!(took, 1_000 + u64::from(Goal::PLACE.settle_ms));
	}

	#[test]
	fn an_unusable_answer_waits_the_whole_time_and_is_still_reported() {
		// The server decides whether a place check may use it.
		let (fix, took) = play(Goal::PLACE, &[(1_000, 800.0), (1_000, 400.0)]);
		assert!((accuracy(fix) - 400.0).abs() < f64::EPSILON);
		assert_eq!(took, u64::from(Goal::PLACE.timeout_ms));
	}

	#[test]
	fn silence_is_not_a_position() {
		let (fix, took) = play(Goal::PLACE, &[]);
		assert_eq!(fix, Err(LocationFault::NotFound));
		assert_eq!(took, u64::from(Goal::PLACE.timeout_ms));
	}

	#[test]
	fn only_a_browser_that_will_not_ask_gets_the_shorter_wait() {
		for goal in [Goal::AREA, Goal::PLACE] {
			assert_eq!(first_wait_ms(goal, Some(true)), goal.timeout_ms);
			// It will ask, or it refused, or it can't tell.
			assert_eq!(first_wait_ms(goal, Some(false)), ANSWER_MS);
			assert_eq!(first_wait_ms(goal, None), ANSWER_MS);
		}
	}

	/// As [`play`], in a browser that has to ask first.
	fn ask(goal: Goal, heard: &[(u64, f64)]) -> (Result<Fix, LocationFault>, u64) {
		let clock = Cell::new(1_000_000);
		let first = Cell::new(true);
		let mut heard = VecDeque::from(heard.to_vec());
		let result = run(best_once_asked(
			goal,
			first_wait_ms(goal, None),
			|| clock.get(),
			|wait| {
				if first.replace(false) {
					assert_eq!(wait, ANSWER_MS);
				}
				let (delay, answer) = match heard.pop_front() {
					Some((delay, accuracy_meters)) => {
						let fix = Fix {
							latitude: 51.5,
							longitude: -0.12,
							accuracy_meters,
							// Browsers may repeat what they knew before.
							captured_at_ms: 1,
							simulated: None,
						};
						(delay, Ok(fix))
					}
					None => (u64::from(wait), Err(LocationFault::NotFound)),
				};
				clock.set(clock.get() + delay);
				ready(answer)
			},
		));
		(result, clock.get() - 1_000_000)
	}

	#[test]
	fn a_screen_waits_for_the_slowest_answer_that_still_counts() {
		// The question is answered at the last moment, and nothing better than
		// a rough position follows.
		let (result, took) = ask(Goal::PLACE, &[(u64::from(ANSWER_MS) - 1, 900.0)]);
		assert!((accuracy(result) - 900.0).abs() < f64::EPSILON);
		assert!(took < PLACE_LIMIT_MS, "{took}");
	}

	#[test]
	fn a_browser_asks_first_and_its_one_position_is_enough() {
		// Someone thinks about the question for 40 seconds, and a computer that
		// isn't moving never says anything again.
		let (result, took) = ask(Goal::PLACE, &[(40_000, 30.0)]);
		assert!((accuracy(result) - 30.0).abs() < f64::EPSILON);
		assert_eq!(took, 40_000 + u64::from(Goal::PLACE.settle_ms));

		let refused = run(best_once_asked(
			Goal::PLACE,
			ANSWER_MS,
			|| 0,
			|_| ready(Err(LocationFault::Denied)),
		));
		assert_eq!(refused, Err(LocationFault::Denied));
	}

	#[test]
	fn nearby_takes_the_first_position_that_fits_its_grid() {
		let (fix, took) = play(Goal::AREA, &[(100, 250.0), (100, 5.0)]);
		assert!((accuracy(fix) - 250.0).abs() < f64::EPSILON);
		assert_eq!(took, 100);
	}

	#[test]
	fn a_supplied_position_or_a_withdrawn_permission_ends_the_read() {
		let fix = Fix {
			latitude: 0.0,
			longitude: 0.0,
			accuracy_meters: 30.0,
			captured_at_ms: 1,
			simulated: Some(false),
		};
		for (second, expected) in [
			(
				Ok(Fix {
					simulated: Some(true),
					..fix
				}),
				LocationFault::Simulated,
			),
			(Err(LocationFault::Denied), LocationFault::Denied),
		] {
			let mut heard = VecDeque::from([Ok(fix), second]);
			let result = run(best(
				Goal::PLACE,
				|| 0,
				|_, _| ready(heard.pop_front().unwrap()),
			));
			assert_eq!(result, Err(expected));
		}
	}

	#[cfg(feature = "native")]
	mod access {
		use leptoskit_bridge::Error;
		use leptoskit_plugin_location::AccuracyPermission::{Full, Reduced, Unknown};
		use leptoskit_plugin_location::{Permission, Status};

		use super::super::access::allow;
		use super::*;

		const PRECISE: Permission = Permission {
			status: Status::Granted,
			accuracy: Full,
		};
		const COARSE: Permission = Permission {
			status: Status::Granted,
			accuracy: Reduced,
		};
		const DENIED: Permission = Permission {
			status: Status::Denied,
			accuracy: Unknown,
		};

		#[test]
		fn a_known_answer_is_never_asked_again() {
			for (current, precise, expected) in [
				(PRECISE, true, Ok(())),
				(COARSE, false, Ok(())),
				(DENIED, true, Err(LocationFault::Denied)),
				(DENIED, false, Err(LocationFault::Denied)),
			] {
				let result = run(allow(Ok(current), precise, |_| -> std::future::Ready<_> {
					panic!("unexpected prompt")
				}));
				assert_eq!(result, expected, "{current:?}, precise: {precise}");
			}
		}

		#[test]
		fn an_exact_place_asks_someone_who_only_shared_an_area() {
			for (answer, expected) in [
				(Ok(PRECISE), Ok(())),
				(Ok(COARSE), Err(LocationFault::Approximate)),
				(Err(Error::Cancelled), Err(LocationFault::NotFound)),
			] {
				let result = run(allow(Ok(COARSE), true, |precise| {
					assert!(precise);
					ready(answer)
				}));
				assert_eq!(result, expected);
			}
		}

		#[test]
		fn a_new_question_asks_once_for_what_it_needs() {
			for status in [Status::Unknown, Status::Prompt] {
				for (precise, answer, expected) in [
					(true, Ok(PRECISE), Ok(())),
					(true, Ok(COARSE), Err(LocationFault::Approximate)),
					(false, Ok(COARSE), Ok(())),
					(true, Ok(DENIED), Err(LocationFault::Denied)),
					(true, Err(Error::Cancelled), Err(LocationFault::NotFound)),
				] {
					let current = Permission {
						status,
						accuracy: Unknown,
					};
					let result = run(allow(Ok(current), precise, |asked| {
						assert_eq!(asked, precise);
						ready(answer)
					}));
					assert_eq!(result, expected);
				}
			}
		}
	}
}
