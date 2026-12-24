//! Advisory only. One tracker belongs to one recording. Frames and counts
//! never enter the captured file, upload, or evidence submission.

use verily_shared::ActionMovementKind;

use super::{CaptureWindow, ProofKind};
use crate::movement::MovementCue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
	pub kind: ActionMovementKind,
	pub repetitions: u32,
}

impl Target {
	pub fn from_window(window: &CaptureWindow) -> Option<Self> {
		if window.kind != ProofKind::Video {
			return None;
		}
		Self::new(window.movement_kind.as_deref(), window.target_repetitions)
	}

	/// The stored movement's camelCase name and count, if this build knows them.
	pub fn new(movement: Option<&str>, repetitions: Option<u32>) -> Option<Self> {
		let kind = serde_json::from_value(movement?.into()).ok()?;
		let repetitions = repetitions.filter(|n| (1..=1000).contains(n))?;
		Some(Self { kind, repetitions })
	}
}

#[cfg(any(test, all(feature = "native", target_arch = "wasm32")))]
pub(super) fn camera_session_id(window: &CaptureWindow) -> u32 {
	match Target::from_window(window) {
		None => 0,
		Some(target) if crate::movement::is_ball_skill(target.kind) => 2,
		Some(_) => 1,
	}
}

/// Only redraw for visible changes, never for each landmark or frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Counter {
	Loading,
	Counting {
		count: u32,
		best: u32,
		cue: MovementCue,
	},
	Unavailable,
}

impl Counter {
	/// Whether the longest run so far has every repetition.
	pub fn reached(self, target: Target) -> bool {
		matches!(self, Self::Counting { best, .. } if best >= target.repetitions)
	}
}

impl From<crate::movement::MovementProgress> for Counter {
	fn from(progress: crate::movement::MovementProgress) -> Self {
		Self::Counting {
			count: progress.count,
			best: progress.best,
			cue: progress.cue,
		}
	}
}

pub(crate) fn start(
	target: Target,
	current: impl Fn() -> bool + 'static,
	publish: impl Fn(Counter) + 'static,
) {
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = target;
		if current() {
			publish(Counter::Unavailable);
		}
	}
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		use leptoskit_bridge::guest::app_state_change;
		use leptoskit_bridge::lifecycle::AppState;

		leptoskit::guest::spawn(async move {
			let Ok(camera) = verily_capture::guest::VerilyCapture::new() else {
				if current() {
					publish(Counter::Unavailable);
				}
				return;
			};
			frames::watch(
				target,
				current,
				publish,
				async || camera.poll_movement().await.map_err(|_| ()),
				app_state_change(AppState::Active),
			)
			.await;
		});
	}
}

#[cfg(any(test, all(feature = "native", target_arch = "wasm32")))]
mod frames {
	use mediapipe::NormalizedLandmark;
	use mediapipe::tasks::PoseJoint;

	use super::{Counter, Target};
	use crate::movement::{BallObservation, MovementObservation, movement_tracker_for};

	#[derive(serde::Deserialize)]
	#[serde(rename_all = "camelCase", deny_unknown_fields)]
	struct Frame {
		timestamp_ms: i64,
		width: u32,
		height: u32,
		pose: Vec<(f64, f64, f64, f32)>,
		ball: Option<[f64; 3]>,
	}

	fn decode(bytes: &[u8]) -> Result<Option<MovementObservation>, ()> {
		if bytes.is_empty() {
			return Ok(None);
		}
		// Bound allocation before parsing the host's JSON (at most 33 joints).
		if bytes.len() > 16 * 1024 {
			return Err(());
		}
		let frame: Frame = serde_json::from_slice(bytes).map_err(|_| ())?;
		if frame.timestamp_ms < 0
			|| frame.width == 0
			|| frame.height == 0
			|| (!frame.pose.is_empty() && frame.pose.len() != PoseJoint::COUNT)
		{
			return Err(());
		}
		let aspect_ratio = f64::from(frame.width) / f64::from(frame.height);
		let mut pose = Vec::with_capacity(frame.pose.len());
		for (x, y, z, visibility) in frame.pose {
			if !(0.0..=1.0).contains(&visibility) {
				return Err(());
			}
			// MediaPipe can project off-screen joints beyond the image edges.
			let visible = if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
				visibility
			} else {
				0.0
			};
			pose.push(NormalizedLandmark::new(x, y, z).with_confidence(Some(visible), None));
		}
		let ball = match frame.ball {
			Some([x, y, radius])
				if (0.0..=1.0).contains(&x)
					&& (0.0..=1.0).contains(&y)
					&& radius > 0.0
					&& radius <= 1.0 =>
			{
				Some(BallObservation {
					x,
					y,
					// The wire uses image widths, the tracker uses image heights.
					radius: radius * aspect_ratio,
					// Native reports detections without a confidence score.
					score: 0.0,
				})
			}
			Some(_) => return Err(()),
			None => None,
		};
		Ok(Some(MovementObservation {
			timestamp_ms: frame.timestamp_ms,
			aspect_ratio,
			pose,
			ball,
		}))
	}

	/// Keep one rate-limited call in flight. Leaving the foreground cancels
	/// it. Recheck the window after every await so a retake cannot inherit it.
	pub(super) async fn watch<B: AsRef<[u8]>>(
		target: Target,
		current: impl Fn() -> bool,
		mut publish: impl FnMut(Counter),
		mut poll: impl AsyncFnMut() -> Result<B, ()>,
		inactive: impl Future,
	) {
		let mut tracker = movement_tracker_for(target.kind);
		let mut shown = Counter::Loading;
		let mut inactive = std::pin::pin!(inactive);
		while current() {
			let mut reply = std::pin::pin!(poll());
			let result = std::future::poll_fn(|cx| {
				if inactive.as_mut().poll(cx).is_ready() {
					return std::task::Poll::Ready(Err(()));
				}
				reply.as_mut().poll(cx)
			})
			.await;
			if !current() {
				return;
			}
			match result.and_then(|bytes| decode(bytes.as_ref())) {
				Ok(None) => continue,
				Ok(Some(frame)) => {
					let next = Counter::from(tracker.update(&frame));
					if shown != next {
						publish(next);
						shown = next;
					}
				}
				Err(()) => {
					publish(Counter::Unavailable);
					return;
				}
			}
		}
	}

	#[cfg(test)]
	mod tests {
		use std::cell::Cell;
		use std::future::{pending, ready};
		use std::task::{Context, Waker};

		use super::*;
		use crate::movement::MovementCue;
		use verily_shared::ActionMovementKind;

		const SQUATS: Target = Target {
			kind: ActionMovementKind::Squats,
			repetitions: 1,
		};

		#[test]
		fn raw_frames_distinguish_no_update_from_lost_pose_and_convert_radius() {
			assert_eq!(decode(b""), Ok(None));
			let bytes = br#"{"timestampMs":123,"width":720,"height":1280,"pose":[],"ball":[0.5,0.25,0.125]}"#;
			let frame = decode(bytes).unwrap().unwrap();
			assert_eq!(frame.timestamp_ms, 123);
			assert!(frame.pose.is_empty());
			assert_eq!(frame.aspect_ratio, 0.5625);
			assert_eq!(frame.ball.unwrap().radius, 0.0703125);
			let valid: serde_json::Value = serde_json::from_slice(bytes).unwrap();
			for (field, bad) in [
				("pose", serde_json::json!([[0, 0, 0, 1]])),
				("ball", serde_json::json!([0, 0, -1])),
				("height", serde_json::json!(0)),
				("timestampMs", serde_json::json!(-1)),
			] {
				let mut invalid = valid.clone();
				invalid[field] = bad;
				assert!(decode(invalid.to_string().as_bytes()).is_err());
			}
			assert!(decode(&[0xff]).is_err());
		}

		fn squat(t: i64) -> Vec<u8> {
			let deep = (400..900).contains(&t);
			let mut pose = vec![[0.5, 0.5, 0.0, 1.0]; PoseJoint::COUNT];
			for (hip, knee, ankle) in [
				(
					PoseJoint::LeftHip,
					PoseJoint::LeftKnee,
					PoseJoint::LeftAnkle,
				),
				(
					PoseJoint::RightHip,
					PoseJoint::RightKnee,
					PoseJoint::RightAnkle,
				),
			] {
				pose[hip.index()] = if deep {
					[0.3, 0.6, 0.0, 1.0]
				} else {
					[0.5, 0.4, 0.0, 1.0]
				};
				pose[knee.index()] = [0.5, 0.6, 0.0, 1.0];
				pose[ankle.index()] = [0.5, 0.8, 0.0, 1.0];
			}
			serde_json::to_vec(&serde_json::json!({
				"timestampMs": t, "width": 720, "height": 1280, "pose": pose, "ball": null
			}))
			.unwrap()
		}

		fn run(future: impl Future<Output = ()>) {
			let mut cx = Context::from_waker(Waker::noop());
			assert!(std::pin::pin!(future).poll(&mut cx).is_ready());
		}

		#[test]
		fn one_cycle_counts_once_and_an_unsupported_poll_ends_the_stream() {
			let mut replies = [0, 100, 200, 400, 500, 600, 900, 1000, 1100]
				.into_iter()
				.flat_map(|t| [Ok(squat(t)), Ok(Vec::new())])
				.chain([Err(())]);
			let mut shown = Vec::new();
			run(watch(
				SQUATS,
				|| true,
				|next| shown.push(next),
				async || replies.next().expect("polled after failure"),
				pending::<()>(),
			));
			assert_eq!(
				shown,
				[
					Counter::Counting {
						count: 0,
						best: 0,
						cue: MovementCue::GetIntoPosition
					},
					Counter::Counting {
						count: 0,
						best: 0,
						cue: MovementCue::Perform
					},
					Counter::Counting {
						count: 0,
						best: 0,
						cue: MovementCue::ReturnToStart
					},
					Counter::Counting {
						count: 1,
						best: 1,
						cue: MovementCue::Perform
					},
					Counter::Unavailable,
				]
			);
		}

		#[test]
		fn leaving_the_window_discards_an_in_flight_reply_and_backgrounding_stops_polling() {
			let active = Cell::new(true);
			run(watch(
				SQUATS,
				|| active.get(),
				|_| panic!("stale progress"),
				async || {
					assert!(active.replace(false));
					Ok(squat(0))
				},
				pending::<()>(),
			));
			let mut shown = Vec::new();
			run(watch::<Vec<u8>>(
				SQUATS,
				|| true,
				|next| shown.push(next),
				async || panic!("polled in background"),
				ready(()),
			));
			assert_eq!(shown, [Counter::Unavailable]);
		}
	}
}
