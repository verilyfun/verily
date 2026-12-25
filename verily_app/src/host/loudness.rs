//! How loud the sound being recorded is, so that people see that the phone
//! hears it before they send a silent recording.

use std::time::Duration;

use leptoskit::query::try_sleep;

use super::HostFault;

/// How many marks the meter has.
pub(crate) const MARKS: u8 = 12;

/// How far below the loudest sound a phone can record the meter begins, in
/// decibels. A quiet room is about there.
const FLOOR: u32 = 50;

const EVERY: Duration = Duration::from_millis(120);

/// How many marks to light for a sound this many decibels below the loudest.
fn marks(below_loudest: u32) -> u8 {
	let heard = FLOOR.saturating_sub(below_loudest) * u32::from(MARKS);
	u8::try_from(heard.div_ceil(FLOOR)).unwrap_or(MARKS)
}

/// Shows the level until `current` says that this recording is over. A phone
/// that can't tell shows none, and the recording goes on.
pub(crate) async fn watch(
	current: impl Fn() -> bool,
	show: impl Fn(u8),
	mut read: impl AsyncFnMut() -> Result<u32, HostFault>,
) {
	let mut shown = 0;
	show(shown);
	while current() {
		let level = read().await;
		if !current() {
			return;
		}
		let next = level.map_or(0, marks);
		if next != shown {
			shown = next;
			show(shown);
		}
		if level.is_err() || try_sleep(EVERY).await.is_err() {
			return;
		}
	}
}

#[cfg(test)]
mod tests {
	use std::cell::{Cell, RefCell};
	use std::rc::Rc;

	use leptoskit::reactive::Executor;

	use super::*;
	use crate::test_runtime::{advance, set_clock};

	#[test]
	fn the_meter_runs_from_a_quiet_room_to_the_loudest_sound() {
		assert_eq!([0, 10, 25, 49].map(marks), [MARKS, 10, 6, 1]);
		assert_eq!([50, 160, u32::MAX].map(marks), [0; 3]);
	}

	/// Watches the levels in turn, and says what the meter showed.
	fn watched(levels: Vec<Result<u32, HostFault>>, ends_after: usize) -> (Vec<u8>, usize) {
		set_clock(1_000);
		let shown = Rc::new(RefCell::new(Vec::new()));
		let reads = Rc::new(Cell::new(0));
		let (show, read, seen) = (Rc::clone(&shown), Rc::clone(&reads), Rc::clone(&reads));
		Executor::spawn_local(async move {
			watch(
				move || seen.get() < ends_after,
				move |level| show.borrow_mut().push(level),
				async || {
					let level = levels[read.get()];
					read.set(read.get() + 1);
					level
				},
			)
			.await;
		});
		advance(Duration::from_secs(2));
		(shown.take(), reads.get())
	}

	#[test]
	fn the_level_follows_the_sound_until_the_recording_ends() {
		let levels = vec![Ok(160), Ok(25), Ok(25), Ok(0), Ok(160), Ok(0)];
		// What arrives after Stop belongs to nobody.
		assert_eq!(watched(levels, 6), (vec![0, 6, MARKS, 0], 6));
	}

	#[test]
	fn a_phone_that_cannot_tell_is_asked_once_and_shows_nothing() {
		let levels = vec![Ok(0), Err(HostFault::Rejected), Ok(0)];
		assert_eq!(watched(levels, 9), (vec![0, MARKS, 0], 2));
	}
}
