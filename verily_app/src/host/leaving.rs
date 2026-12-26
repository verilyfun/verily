//! Leaving the app ends a recording. The phone can only say so when Stop is
//! pressed, so without this the clock would run on after the person is back.

use leptoskit_bridge::lifecycle::AppState;

use crate::model::ProofKind;

/// Presses `stop` once the person is back from something that ended the
/// recording. Stop then says that it was interrupted, or hands over a video
/// that had already reached its limit.
///
/// `change` answers with the first state that isn't the one it is given. When
/// it fails, the recording goes on, and Stop still says what happened.
pub(crate) async fn stop_when_back(
	kind: ProofKind,
	recording: impl Fn() -> bool,
	stop: impl FnOnce(),
	mut change: impl AsyncFnMut(AppState) -> Result<AppState, leptoskit_bridge::Error>,
) {
	let mut state = AppState::Active;
	let mut ended = false;
	while recording() {
		let Ok(next) = change(state).await else {
			return;
		};
		state = next;
		ended |= ends(kind, state);
		if ended && state == AppState::Active {
			if recording() {
				stop();
			}
			return;
		}
	}
}

/// Whether a recording of this kind is over once the app is in `state`. Both
/// phones close the camera as soon as anything covers the app, and keep the
/// microphone until the app is off the screen.
fn ends(kind: ProofKind, state: AppState) -> bool {
	match state {
		AppState::Active => false,
		AppState::Inactive => kind == ProofKind::Video,
		AppState::Background => true,
	}
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;

	use AppState::{Active, Background, Inactive};
	use leptoskit::reactive::Executor;

	use super::*;
	use crate::test_runtime::{install, settle};

	/// How often Stop is pressed while the app goes through `states`, when the
	/// recording is over by itself after `recording` of them.
	fn stops(kind: ProofKind, states: &'static [AppState], recording: usize) -> u32 {
		thread_local! {
			static SEEN: Cell<usize> = const { Cell::new(0) };
			static STOPS: Cell<u32> = const { Cell::new(0) };
		}
		install();
		SEEN.set(0);
		STOPS.set(0);
		Executor::spawn_local(stop_when_back(
			kind,
			move || SEEN.get() < recording,
			|| STOPS.set(STOPS.get() + 1),
			async |from| {
				let next = states
					.get(SEEN.get())
					.copied()
					.ok_or(leptoskit_bridge::Error::Unavailable)?;
				assert_ne!(next, from, "a change is never to the same state");
				SEEN.set(SEEN.get() + 1);
				Ok(next)
			},
		));
		settle();
		STOPS.get()
	}

	#[test]
	fn a_recording_stops_once_the_person_is_back() {
		for kind in [ProofKind::Video, ProofKind::Audio] {
			assert_eq!(stops(kind, &[Inactive, Background, Active], 9), 1);
			// Android can go straight to the background and back.
			assert_eq!(stops(kind, &[Background, Inactive, Active], 9), 1);
			// Still away, so there is nobody to tell.
			assert_eq!(stops(kind, &[Inactive, Background], 9), 0);
		}
	}

	#[test]
	fn something_over_the_app_ends_a_video_and_not_a_sound() {
		assert_eq!(stops(ProofKind::Video, &[Inactive, Active], 9), 1);
		assert_eq!(stops(ProofKind::Audio, &[Inactive, Active], 9), 0);
		// The sound went on, and leaving ends it later.
		let later = &[Inactive, Active, Background, Active];
		assert_eq!(stops(ProofKind::Audio, later, 9), 1);
	}

	#[test]
	fn a_recording_that_is_already_over_is_left_alone() {
		assert_eq!(stops(ProofKind::Audio, &[Background, Active], 2), 0);
		assert_eq!(stops(ProofKind::Audio, &[Background, Active], 0), 0);
	}

	#[test]
	fn a_phone_that_cannot_tell_keeps_recording() {
		assert_eq!(stops(ProofKind::Video, &[], 9), 0);
	}
}
