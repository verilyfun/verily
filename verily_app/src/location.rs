//! One fresh position, as accurate as the device can make it.
//!
//! The first answer is usually a rough one from Wi-Fi or a mobile mast, and a
//! satellite fix follows a few seconds later. Each read therefore keeps
//! listening until a position is good enough, or until waiting longer stops
//! paying off, and returns the most accurate one it heard. A place check never
//! takes a position from before it asked.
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
	/// The person, or the device's settings, said no.
	Denied,
	/// Only an approximate position was shared where an exact one is needed.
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
			Self::Denied => l10n.location_denied(),
			Self::Approximate => l10n.location_approximate(),
			Self::NotFound => l10n.location_not_found(),
			Self::Simulated => l10n.location_simulated(),
		}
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
	/// A place check, which has to show where the phone is now.
	const PLACE: Self = Self {
		good_meters: 10,
		usable_meters: 65,
		settle_ms: 8_000,
		timeout_ms: 30_000,
		maximum_age_ms: 0,
		precise: true,
	};
	/// A creator's pin. A computer that isn't moving often repeats the position
	/// it took for the permission question and has no newer one to give, so
	/// this accepts one from a few seconds before.
	const PIN: Self = Self {
		maximum_age_ms: 10_000,
		..Self::PLACE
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

#[cfg(any(
	all(test, any(feature = "native", feature = "web")),
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
))]
mod access {
	use leptoskit_bridge::Error;
	use leptoskit_plugin_location::{AccuracyPermission, Permission, Status};

	use super::LocationFault;

	pub(super) fn fault(error: Error) -> LocationFault {
		match error {
			Error::Unavailable => LocationFault::Unavailable,
			Error::PermissionDenied => LocationFault::Denied,
			_ => LocationFault::NotFound,
		}
	}

	/// Asks at most once, and only where the person hasn't answered before.
	/// An earlier choice to share an approximate position stands.
	pub(super) async fn allow<F>(
		current: Result<Permission, Error>,
		precise: bool,
		request: impl FnOnce(bool) -> F,
	) -> Result<(), LocationFault>
	where
		F: Future<Output = Result<Permission, Error>>,
	{
		let permission = match current {
			Ok(known) if !matches!(known.status, Status::Unknown | Status::Prompt) => known,
			// Some browsers can't say whether they have asked yet.
			Err(Error::Unavailable) if cfg!(not(feature = "web")) => {
				return Err(LocationFault::Unavailable);
			}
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
}

#[cfg(all(target_arch = "wasm32", any(feature = "native", feature = "web")))]
mod device {
	use leptoskit::query::now_ms;
	use leptoskit_plugin_location::{LocationError, Options};

	#[cfg(not(feature = "native"))]
	use leptoskit_plugin_location::web as source;

	use super::access::{allow, fault};
	use super::{Fix, Goal, LocationFault};

	/// The native plugin, called the way the browser module is.
	#[cfg(feature = "native")]
	mod source {
		use leptoskit_bridge::Error;
		use leptoskit_plugin_location::guest::Location;
		use leptoskit_plugin_location::{Fix, LocationError, Options, Permission};

		pub async fn permission() -> Result<Permission, Error> {
			Location::new()?.permission().await
		}

		pub async fn request_permission(precise: bool) -> Result<Permission, Error> {
			Location::new()?.request_permission(precise).await
		}

		pub async fn current(options: Options) -> Result<Fix, LocationError> {
			Location::new()?.current(options).await
		}

		pub async fn next(options: Options, after: f64) -> Result<Fix, LocationError> {
			Location::new()?.next(options, after).await
		}
	}

	pub(super) async fn allowed(goal: Goal) -> Result<(), LocationFault> {
		allow(
			source::permission().await,
			goal.precise,
			source::request_permission,
		)
		.await
	}

	pub(super) async fn read(goal: Goal) -> Result<Fix, LocationFault> {
		super::best(goal, now_ms, |wait, after| listen(goal, wait, after)).await
	}

	async fn listen(goal: Goal, wait: u32, after: Option<i64>) -> Result<Fix, LocationFault> {
		let options = Options::new(goal.precise, wait, goal.maximum_age_ms).map_err(fault)?;
		let fix = match after {
			None => source::current(options).await,
			#[expect(
				clippy::cast_precision_loss,
				reason = "a Unix time in milliseconds is far below 2^52"
			)]
			Some(after) => source::next(options, after as f64).await,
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

/// Roughly where someone is, for Nearby. Round it before keeping or sending it.
pub async fn area() -> Result<Fix, LocationFault> {
	locate(Goal::AREA).await
}

/// Exactly where someone is now, for a place check. Only an installed app
/// submits one.
#[cfg(feature = "native")]
pub async fn place() -> Result<Fix, LocationFault> {
	exact(Goal::PLACE).await
}

/// Exactly where a creator is, for the action's pin.
pub async fn pin() -> Result<Fix, LocationFault> {
	exact(Goal::PIN).await
}

async fn exact(goal: Goal) -> Result<Fix, LocationFault> {
	#[cfg(all(feature = "android", target_arch = "wasm32"))]
	{
		// The location plugin asks Android 12 and later for a balanced
		// position, which can leave satellites off. The capture plugin asks for
		// the most accurate one and holds the session open while it settles.
		device::allowed(goal).await?;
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
		locate(goal).await
	}
}

async fn locate(goal: Goal) -> Result<Fix, LocationFault> {
	#[cfg(all(target_arch = "wasm32", any(feature = "native", feature = "web")))]
	{
		device::allowed(goal).await?;
		device::read(goal).await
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

	/// A computer that isn't moving: every new listener hears the same position,
	/// and the location plugin drops it when the goal finds it too old.
	fn still(goal: Goal, taken_before_ms: u64) -> (Result<Fix, LocationFault>, u64) {
		const ASKED: u64 = 1_000_000;
		let clock = Cell::new(ASKED);
		let taken = ASKED - taken_before_ms;
		let result = run(best(
			goal,
			|| clock.get(),
			|wait, after| {
				let captured_at_ms = i64::try_from(taken).unwrap();
				let oldest = clock.get() - u64::from(goal.maximum_age_ms);
				if taken >= oldest && after.is_none_or(|after| captured_at_ms > after) {
					return ready(Ok(Fix {
						latitude: 51.5,
						longitude: -0.12,
						accuracy_meters: 30.0,
						captured_at_ms,
						simulated: None,
					}));
				}
				clock.set(clock.get() + u64::from(wait));
				ready(Err(LocationFault::NotFound))
			},
		));
		(result, clock.get() - ASKED)
	}

	#[test]
	fn a_pin_takes_the_position_a_still_computer_took_for_the_permission_question() {
		let (fix, took) = still(Goal::PIN, 1_400);
		assert!((accuracy(fix) - 30.0).abs() < f64::EPSILON);
		assert_eq!(took, u64::from(Goal::PIN.settle_ms));
		assert_eq!(still(Goal::PIN, 60_000).0, Err(LocationFault::NotFound));
	}

	#[test]
	fn a_place_check_never_takes_a_position_from_before_it_asked() {
		assert_eq!(still(Goal::PLACE, 1_400).0, Err(LocationFault::NotFound));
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

	#[cfg(any(feature = "native", feature = "web"))]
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
				(COARSE, true, Err(LocationFault::Approximate)),
				(COARSE, false, Ok(())),
				(DENIED, false, Err(LocationFault::Denied)),
			] {
				let result = run(allow(Ok(current), precise, |_| -> std::future::Ready<_> {
					panic!("unexpected prompt")
				}));
				assert_eq!(result, expected, "{current:?}, precise: {precise}");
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

		#[cfg(feature = "web")]
		#[test]
		fn a_browser_that_cannot_say_whether_it_asked_is_asked() {
			// Browsers don't report accuracy, so an exact read goes ahead.
			let granted = Permission {
				status: Status::Granted,
				accuracy: Unknown,
			};
			let result = run(allow(Err(Error::Unavailable), true, |_| ready(Ok(granted))));
			assert_eq!(result, Ok(()));
		}
	}
}
