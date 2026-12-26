//! How long a video or sound recording may run, and the clock that keeps to it.

use std::time::Duration;

use leptoskit::prelude::{GetUntracked, RwSignal, Set};
use leptoskit::query::{now_ms, try_sleep};
use leptoskit::reactive::Executor;

use crate::model::{CaptureWindow, RecordingLimits};

/// How early a recording stops before its limit, so that its file never runs
/// past it.
const MARGIN_MS: u64 = 700;

/// How long people see that they reached their target before the recording
/// stops by itself.
const TARGET_HOLD: Duration = Duration::from_millis(1_500);

/// How soon a recording ends once its screen isn't open any more.
const SCREEN_CHECK: Duration = Duration::from_millis(250);

/// The lengths this window takes. A server that doesn't say still gets a
/// recording of up to a minute.
pub(crate) fn limits(window: &CaptureWindow) -> RecordingLimits {
	window.recording.unwrap_or(RecordingLimits {
		min_seconds: 1,
		max_seconds: 60,
	})
}

/// Seconds as a clock shows them, such as `1:05`.
pub(crate) fn clock_label(seconds: u32) -> String {
	format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The length of a finished recording in whole seconds. Never zero, which
/// would read as nothing recorded.
pub(crate) fn whole_seconds(duration_ms: u32) -> u32 {
	(duration_ms.saturating_add(500) / 1000).max(1)
}

/// How far a recording has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Length {
	TooShort,
	LongEnough,
	/// It stopped by itself.
	AtLimit,
}

/// The clock of one recording. It belongs to the session, because a recording
/// goes on while its screen is drawn again.
#[derive(Clone, Copy)]
pub(crate) struct Clock {
	/// Changes every second, so only the text that shows it should read it.
	pub seconds: RwSignal<u32>,
	pub length: RwSignal<Length>,
}

impl Clock {
	/// Counts until `current` says that this recording is over, or calls `stop`
	/// at its limit.
	pub(crate) fn start(
		self,
		limits: RecordingLimits,
		current: impl Fn() -> bool + 'static,
		stop: impl FnOnce() + 'static,
	) {
		let shortest = u64::from(limits.min_seconds) * 1000;
		let longest = u64::from(limits.max_seconds) * 1000;
		// Stopping early must not make the recording too short instead.
		let end = longest - MARGIN_MS.min(longest.saturating_sub(shortest) / 2);
		self.seconds.set(0);
		self.length.set(Length::TooShort);
		Executor::spawn_local(async move {
			let started = now_ms();
			while current() {
				let ran = now_ms().saturating_sub(started);
				self.seconds
					.set(u32::try_from(ran / 1000).unwrap_or(u32::MAX));
				if ran >= end {
					self.length.set(Length::AtLimit);
					stop();
					return;
				}
				if ran >= shortest && self.length.get_untracked() == Length::TooShort {
					self.length.set(Length::LongEnough);
				}
				let next = ((ran / 1000 + 1) * 1000).min(end);
				if try_sleep(Duration::from_millis(next - ran)).await.is_err() {
					// The phone still ends the recording at the limit.
					return;
				}
			}
		});
	}

	/// Calls `stop` soon after the target was reached, so that nobody has to
	/// walk back to the phone. A recording that is still too short goes on
	/// until it's long enough.
	pub(crate) fn finish(
		self,
		current: impl Fn() -> bool + 'static,
		stop: impl FnOnce() + 'static,
	) {
		Executor::spawn_local(async move {
			let mut wait = TARGET_HOLD;
			while try_sleep(wait).await.is_ok() && current() {
				if self.length.get_untracked() != Length::TooShort {
					stop();
					return;
				}
				wait = Duration::from_millis(200);
			}
		});
	}
}

/// Calls `left` once the recording's screen isn't `open` any more, so that the
/// camera and the microphone never run where nobody sees that they do. Does
/// nothing when `current` says that the recording was over before.
pub(crate) fn watch_screen(
	current: impl Fn() -> bool + 'static,
	open: impl Fn() -> bool + 'static,
	left: impl FnOnce() + 'static,
) {
	Executor::spawn_local(async move {
		while current() {
			if !open() {
				left();
				return;
			}
			if try_sleep(SCREEN_CHECK).await.is_err() {
				// The phone still ends the recording at the limit.
				return;
			}
		}
	});
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::rc::Rc;

	use leptoskit::reactive::Owner;

	use super::*;
	use crate::model::ProofKind;
	use crate::test_runtime::{advance, set_clock};

	fn after(ms: u64) {
		advance(Duration::from_millis(ms));
	}

	/// A running clock, whether its recording still runs, and how often it was
	/// stopped.
	fn started(min_seconds: u32, max_seconds: u32) -> (Clock, Rc<Cell<bool>>, Rc<Cell<u32>>) {
		set_clock(1_000);
		let clock = Clock {
			seconds: RwSignal::new(40),
			length: RwSignal::new(Length::AtLimit),
		};
		let (running, stops) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(0)));
		let (current, stopped) = (Rc::clone(&running), Rc::clone(&stops));
		let limits = RecordingLimits {
			min_seconds,
			max_seconds,
		};
		clock.start(
			limits,
			move || current.get(),
			move || stopped.set(stopped.get() + 1),
		);
		after(0);
		(clock, running, stops)
	}

	#[test]
	fn the_clock_counts_and_stops_just_before_the_limit() {
		Owner::new().with(|| {
			let (clock, _, stops) = started(3, 10);
			let shows = |seconds, length| {
				assert_eq!(clock.seconds.get_untracked(), seconds);
				assert_eq!(clock.length.get_untracked(), length);
			};
			shows(0, Length::TooShort);
			after(2_999);
			shows(2, Length::TooShort);
			after(1);
			shows(3, Length::LongEnough);
			after(6_299);
			shows(9, Length::LongEnough);
			assert_eq!(stops.get(), 0);
			after(1);
			shows(9, Length::AtLimit);
			after(60_000);
			shows(9, Length::AtLimit);
			assert_eq!(stops.get(), 1);
		});
	}

	#[test]
	fn stopping_early_never_makes_a_recording_too_short() {
		Owner::new().with(|| {
			for (min, max, end) in [(30, 30, 30_000), (29, 30, 29_500), (28, 30, 29_300)] {
				let (_, _, stops) = started(min, max);
				after(end - 1);
				assert_eq!(stops.get(), 0, "{min} to {max}");
				after(1);
				assert_eq!(stops.get(), 1, "{min} to {max}");
			}
		});
	}

	struct Watched {
		running: Cell<bool>,
		open: Cell<bool>,
		/// How often leaving the screen ended the recording.
		lefts: Cell<u32>,
	}

	fn watched(open: bool) -> Rc<Watched> {
		set_clock(1_000);
		let state = Rc::new(Watched {
			running: Cell::new(true),
			open: Cell::new(open),
			lefts: Cell::new(0),
		});
		let (current, screen, left) = (Rc::clone(&state), Rc::clone(&state), Rc::clone(&state));
		watch_screen(
			move || current.running.get(),
			move || screen.open.get(),
			move || {
				left.running.set(false);
				left.lefts.set(left.lefts.get() + 1);
			},
		);
		after(0);
		state
	}

	#[test]
	fn leaving_the_screen_ends_a_recording_at_once() {
		let state = watched(true);
		after(60_000);
		assert_eq!(state.lefts.get(), 0);
		state.open.set(false);
		after(250);
		assert_eq!(state.lefts.get(), 1);
		// Coming back doesn't bring it back, and leaving again changes nothing.
		state.open.set(true);
		after(1_000);
		state.open.set(false);
		after(1_000);
		assert_eq!(state.lefts.get(), 1);
	}

	#[test]
	fn a_recording_that_started_after_the_person_left_ends_first_thing() {
		assert_eq!(watched(false).lefts.get(), 1);
	}

	#[test]
	fn a_recording_that_the_person_stopped_is_kept_when_they_leave() {
		let state = watched(true);
		after(1_000);
		state.running.set(false);
		state.open.set(false);
		after(1_000);
		assert_eq!(state.lefts.get(), 0);
	}

	#[test]
	fn a_recording_that_ended_is_not_stopped_again() {
		Owner::new().with(|| {
			let (clock, running, stops) = started(3, 10);
			after(4_000);
			running.set(false);
			after(60_000);
			assert_eq!(clock.seconds.get_untracked(), 4);
			assert_eq!(clock.length.get_untracked(), Length::LongEnough);
			assert_eq!(stops.get(), 0);
		});
	}

	#[test]
	fn a_reached_target_ends_a_recording_that_is_long_enough() {
		Owner::new().with(|| {
			for (reached, end) in [(1_000, 5_100), (6_000, 7_500)] {
				let (clock, running, stops) = started(5, 60);
				let stopped = Rc::clone(&stops);
				let current = Rc::clone(&running);
				after(reached);
				clock.finish(
					move || current.get(),
					move || stopped.set(stopped.get() + 1),
				);
				after(end - reached - 1);
				assert_eq!(stops.get(), 0, "reached after {reached} ms");
				after(1);
				assert_eq!(stops.get(), 1, "reached after {reached} ms");
			}
			// Somebody who stopped it already isn't followed into the next one.
			let (clock, running, stops) = started(5, 60);
			let stopped = Rc::clone(&stops);
			let current = Rc::clone(&running);
			clock.finish(
				move || current.get(),
				move || stopped.set(stopped.get() + 1),
			);
			running.set(false);
			after(30_000);
			assert_eq!(stops.get(), 0);
		});
	}

	#[test]
	fn a_window_without_limits_still_allows_a_minute() {
		let mut window: CaptureWindow = serde_json::from_value(serde_json::json!({
			"attempt_id": "attempt",
			"requirement_id": "sound",
			"challenge": "challenge",
			"spoken_word": null,
			"kind": ProofKind::Audio,
		}))
		.unwrap();
		assert_eq!(limits(&window).max_seconds, 60);
		window.recording = Some(RecordingLimits {
			min_seconds: 90,
			max_seconds: 240,
		});
		assert_eq!(limits(&window).min_seconds, 90);
		assert_eq!(limits(&window).max_seconds, 240);
	}

	#[test]
	fn lengths_read_like_a_clock() {
		assert_eq!(
			[0, 9, 60, 125, 300].map(clock_label),
			["0:00", "0:09", "1:00", "2:05", "5:00"]
		);
		assert_eq!([1, 499, 1_499, 1_500].map(whole_seconds), [1, 1, 1, 2]);
	}
}
