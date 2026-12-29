//! A phone movement, from the countdown to a trace worth sending.
//!
//! One movement is one proof: the server decides on the first trace it gets,
//! and a wrong one ends the attempt. So the phone measures the movement with
//! the server's own rules first, and a movement that can't count is never
//! sent.

use std::future::{pending, poll_fn};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use leptoskit::query::{now_ms, try_sleep};
use verily_shared::motion;

use crate::model::{CaptureWindow, MotionRule};

/// Time to put the thumb away and get a grip.
pub(crate) const COUNTDOWN_SECONDS: u32 = 3;

/// Time to put the phone down and step back into frame.
pub(crate) const STEP_BACK_SECONDS: u32 = 5;

/// How often the progress moves on.
const TICK: Duration = Duration::from_millis(250);

/// How long to measure when the server doesn't say.
const USUAL_DURATION_MS: u32 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
	/// Seconds until the phone starts to measure.
	Countdown(u32),
	/// The percentage of the time that has passed.
	Measuring(u32),
}

/// Why there is no movement to send. Trying again costs nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
	/// This phone can't measure how it moves.
	NoSensors,
	/// The trace has a gap, such as after the app was left.
	Interrupted,
	/// The movement doesn't meet the rule. Holds the reason the server would
	/// give.
	NotMatched(&'static str),
}

/// Whether the person is still `here` after the last second.
pub(crate) async fn count_down(
	seconds: u32,
	here: &impl Fn() -> bool,
	show: &impl Fn(Stage),
) -> bool {
	for left in (1..=seconds).rev() {
		if !here() {
			return false;
		}
		show(Stage::Countdown(left));
		if try_sleep(Duration::from_secs(1)).await.is_err() {
			break;
		}
	}
	here()
}

/// Counts down, measures, and checks the movement. `None` when `here` says
/// that the person left, because then nothing may be measured or sent.
pub(crate) async fn run<F>(
	window: &CaptureWindow,
	here: impl Fn() -> bool,
	show: impl Fn(Stage),
	measure: impl FnOnce(u32) -> F,
) -> Option<Result<String, Miss>>
where
	F: Future<Output = Result<String, Miss>>,
{
	if !count_down(COUNTDOWN_SECONDS, &here, &show).await {
		return None;
	}
	let duration_ms = window.motion_duration_ms.unwrap_or(USUAL_DURATION_MS);
	let trace = unless_left(measure(duration_ms), watch(duration_ms, &here, &show)).await?;
	if !here() {
		return None;
	}
	Some(
		trace.and_then(|trace| match missed(window.motion_rule.as_ref(), &trace) {
			Some(miss) => Err(miss),
			None => Ok(trace),
		}),
	)
}

/// What `measure` came to, or `None` as soon as the person has `left`. That
/// stops the phone from measuring, and coming back in time doesn't count.
async fn unless_left<T>(
	measure: impl Future<Output = T>,
	left: impl Future<Output = ()>,
) -> Option<T> {
	let mut measure = pin!(measure);
	let mut left = pin!(left);
	poll_fn(|context| {
		if let Poll::Ready(measured) = measure.as_mut().poll(context) {
			return Poll::Ready(Some(measured));
		}
		left.as_mut().poll(context).map(|()| None)
	})
	.await
}

/// Shows how much of the time has passed, and ends once the person isn't
/// `here` any more.
async fn watch(duration_ms: u32, here: &impl Fn() -> bool, show: &impl Fn(Stage)) {
	let started = now_ms();
	while here() {
		let ran = now_ms().saturating_sub(started);
		let percent = ran * 100 / u64::from(duration_ms.max(1));
		// The trace is still on its way at the end.
		show(Stage::Measuring(
			u32::try_from(percent).unwrap_or(100).min(100),
		));
		if try_sleep(TICK).await.is_err() {
			// Without a clock, only the end of the measurement counts.
			return pending().await;
		}
	}
}

/// What the server would turn down. Without a rule to go by it decides alone.
fn missed(rule: Option<&MotionRule>, trace_json: &str) -> Option<Miss> {
	let rule = rule?;
	let Ok(samples) = motion::parse_canonical_trace_json(trace_json) else {
		return Some(Miss::Interrupted);
	};
	match motion::analyze(&samples, rule) {
		Ok(analysis) if analysis.accepted => None,
		Ok(analysis) => Some(Miss::NotMatched(analysis.reason_code)),
		// A rule that makes no sense is the creator's to correct, not a
		// movement to repeat.
		Err(motion::MotionError::InvalidRule(_)) => None,
		Err(motion::MotionError::InvalidTrace(_)) => Some(Miss::Interrupted),
	}
}

#[cfg(test)]
mod tests {
	use std::cell::{Cell, RefCell};
	use std::rc::Rc;

	use leptoskit::reactive::{Executor, Owner};

	use super::*;
	use crate::model::ProofKind;
	use crate::test_runtime::{advance, set_clock};

	fn rule(kind: &str, repetitions: u32) -> MotionRule {
		serde_json::from_value(serde_json::json!({
			"kind": kind,
			"axis": if kind == "rotation" { "yaw" } else { "any" },
			"target_repetitions": repetitions,
			"minimum_duration_seconds": 2,
			"maximum_duration_seconds": 30,
			"minimum_angular_speed_radians_per_second": 0.1,
			"maximum_angular_speed_radians_per_second":
				if kind == "rotation" { 20.0 } else { 0.5 },
			"minimum_axis_dominance": 0.65,
			"minimum_free_fall_milliseconds": 150,
			"maximum_free_fall_milliseconds": 600,
			"minimum_peak_acceleration_meters_per_second_squared": 10.0,
			"maximum_peak_acceleration_meters_per_second_squared": 50.0
		}))
		.unwrap()
	}

	/// A phone that turns `speed` radians per second for `seconds`.
	fn turning(speed: f64, seconds: i64) -> String {
		let samples: Vec<_> = (0..=seconds * 20)
			.map(|step| motion::MotionSample {
				elapsed_microseconds: step * 50_000,
				gyroscope_x: 0.0,
				gyroscope_y: 0.0,
				gyroscope_z: speed,
				acceleration_x: 0.0,
				acceleration_y: 0.0,
				acceleration_z: 9.81,
			})
			.collect();
		motion::canonical_motion_trace_json(&samples).unwrap()
	}

	fn window(rule: Option<MotionRule>) -> CaptureWindow {
		let mut window: CaptureWindow = serde_json::from_value(serde_json::json!({
			"attempt_id": "attempt",
			"requirement_id": "movement",
			"challenge": "challenge",
			"spoken_word": null,
			"kind": ProofKind::Movement,
			"motion_duration_ms": 4_000,
		}))
		.unwrap();
		window.motion_rule = rule;
		window
	}

	#[test]
	fn only_a_movement_that_can_count_is_sent() {
		use std::f64::consts::TAU;
		let turns = rule("rotation", 2);
		assert_eq!(missed(Some(&turns), &turning(TAU, 3)), None);
		for (trace, reason) in [
			(turning(TAU, 1), "motion_duration_out_of_range"),
			(turning(TAU / 4.0, 3), "motion_rotation_count_not_met"),
			(turning(21.0, 3), "motion_rotation_too_fast"),
		] {
			assert_eq!(missed(Some(&turns), &trace), Some(Miss::NotMatched(reason)));
		}
		let still = rule("stillness", 1);
		assert_eq!(missed(Some(&still), &turning(0.05, 3)), None);
		assert_eq!(
			missed(Some(&still), &turning(1.0, 3)),
			Some(Miss::NotMatched("motion_not_steady"))
		);
	}

	#[test]
	fn a_trace_with_a_gap_was_interrupted() {
		let still = rule("stillness", 1);
		let gap = turning(0.05, 3).replace("[1000000,", "[1,");
		for trace in ["", "{\"version\":1,\"samples\":[]}", &gap] {
			assert_eq!(missed(Some(&still), trace), Some(Miss::Interrupted));
		}
	}

	#[test]
	fn the_server_decides_what_the_phone_has_no_rule_for() {
		assert_eq!(missed(None, "anything"), None);
		// Counted turns need one axis, so this rule makes no sense.
		let mut broken = rule("rotation", 2);
		broken.axis = motion::MotionAxis::Any;
		assert_eq!(missed(Some(&broken), &turning(1.0, 3)), None);
	}

	type Outcome = Option<Result<String, Miss>>;

	/// A movement under way.
	#[derive(Clone)]
	struct Run {
		shown: Rc<RefCell<Vec<Stage>>>,
		/// Whether the person is still on the screen.
		here: Rc<Cell<bool>>,
		/// How long the phone measures. Zero before it starts.
		measured: Rc<Cell<u32>>,
		ended: Rc<RefCell<Option<Outcome>>>,
	}

	fn started(window: CaptureWindow, trace: Result<String, Miss>) -> Run {
		set_clock(1_000);
		let started = Run {
			shown: Rc::default(),
			here: Rc::new(Cell::new(true)),
			measured: Rc::default(),
			ended: Rc::default(),
		};
		let run_of = started.clone();
		Executor::spawn_local(async move {
			let Run {
				shown,
				here,
				measured,
				ended,
			} = run_of;
			let outcome = run(
				&window,
				move || here.get(),
				move |stage| shown.borrow_mut().push(stage),
				|duration_ms| async move {
					measured.set(duration_ms);
					try_sleep(Duration::from_millis(duration_ms.into()))
						.await
						.unwrap();
					trace
				},
			)
			.await;
			*ended.borrow_mut() = Some(outcome);
		});
		advance(Duration::ZERO);
		started
	}

	#[test]
	fn it_counts_down_and_measures_before_anything_is_sent() {
		Owner::new().with(|| {
			let trace = turning(0.05, 3);
			let Run {
				shown,
				measured,
				ended,
				..
			} = started(window(Some(rule("stillness", 1))), Ok(trace.clone()));
			assert_eq!(*shown.borrow(), [Stage::Countdown(3)]);
			advance(Duration::from_secs(1));
			advance(Duration::from_secs(1));
			assert_eq!(shown.borrow().last(), Some(&Stage::Countdown(1)));
			assert_eq!(measured.get(), 0);
			advance(Duration::from_secs(1));
			assert_eq!(measured.get(), 4_000);
			assert_eq!(shown.borrow().last(), Some(&Stage::Measuring(0)));
			for _ in 0..8 {
				advance(TICK);
			}
			assert_eq!(shown.borrow().last(), Some(&Stage::Measuring(50)));
			assert_eq!(*ended.borrow(), None);
			for _ in 0..8 {
				advance(TICK);
			}
			assert_eq!(*ended.borrow(), Some(Some(Ok(trace))));
		});
	}

	#[test]
	fn leaving_measures_and_sends_nothing() {
		Owner::new().with(|| {
			let trace = turning(0.05, 3);
			let run = started(window(None), Ok(trace.clone()));
			run.here.set(false);
			advance(Duration::from_secs(1));
			assert_eq!((run.measured.get(), &*run.ended.borrow()), (0, &Some(None)));

			// Leaving while the phone measures stops it at once, so coming back
			// in time doesn't count.
			let run = started(window(None), Ok(trace));
			for _ in 0..3 {
				advance(Duration::from_secs(1));
			}
			assert_eq!(run.measured.get(), 4_000);
			assert_eq!(*run.ended.borrow(), None);
			run.here.set(false);
			advance(TICK);
			assert_eq!(*run.ended.borrow(), Some(None));
			run.here.set(true);
			advance(Duration::from_secs(4));
			assert_eq!(*run.ended.borrow(), Some(None));
		});
	}

	#[test]
	fn a_phone_without_sensors_says_so() {
		Owner::new().with(|| {
			let run = started(window(None), Err(Miss::NoSensors));
			for _ in 0..7 {
				advance(Duration::from_secs(1));
			}
			assert_eq!(*run.ended.borrow(), Some(Some(Err(Miss::NoSensors))));
		});
	}
}
