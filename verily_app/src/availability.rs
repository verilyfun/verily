//! When an action can be done, and why it can't be started now, in words.
//!
//! Dates are in the person's own time, or in UTC while [`zone`] doesn't know
//! that. The server decides whether an action can be started. The phone's clock
//! only picks the words around a date and when to ask again.

use std::time::Duration;

use leptoskit::query::QueryState;
use leptoskit::query::now_ms;
use leptoskit::rpc::FnError;
use verily_shared::Timestamp;

use crate::l10n::L10n;
use crate::model::ActionAvailability;
use crate::model::ActionDetail;
use crate::model::AttemptRow;
use crate::model::AttemptStatus;
use crate::model::DraftRecurrence;
use crate::model::ProofKind;
use crate::zone;

/// The least and the most time between questions the server has answered the
/// same way.
pub(crate) const SOONEST: Duration = Duration::from_secs(1);
const LATEST: Duration = Duration::from_mins(1);
/// How often to ask about proof that is being checked.
const CHECKING: Duration = Duration::from_secs(5);

/// The phone's clock.
pub(crate) fn now() -> Timestamp {
	time(now_ms())
}

fn time(unix_ms: u64) -> Timestamp {
	i64::try_from(unix_ms)
		.ok()
		.and_then(Timestamp::from_timestamp_millis)
		.unwrap_or_default()
}

/// What the server last said. Older answers only know about a pause.
pub(crate) fn state(item: &ActionDetail) -> ActionAvailability {
	item.availability.unwrap_or(if item.paused {
		ActionAvailability::Paused
	} else {
		ActionAvailability::Open
	})
}

/// Whether the server says that there's no such action.
pub(crate) fn is_gone(error: &FnError) -> bool {
	error.message() == "notFound"
}

/// How long until the server should be asked again, because the action was due
/// to open or close, or the person's proof is being checked, for which an App may
/// take longer. Whichever comes first counts. Nothing when only something
/// unforeseen will change the answer, or when the action is gone.
///
/// The phone's clock can be fast, and a question can fail. The longer the last
/// one came after the date without an answer that moves on, the longer the
/// next one waits.
pub(crate) fn ask_again_in(known: &QueryState<ActionDetail, FnError>) -> Option<Duration> {
	// What was known before stays, and says nothing about an action that's gone.
	if known.error.as_ref().is_some_and(is_gone) {
		return None;
	}
	let item = known.data.as_ref()?;
	let now = now();
	// A question from the future was asked before the clock was set back, so
	// nobody knows how long ago that was.
	let asked = [known.meta.data_updated_at, known.meta.error_updated_at]
		.into_iter()
		.flatten()
		.map(time)
		.filter(|asked| *asked <= now)
		.max();
	let checked_every = |mine: &AttemptRow| match mine.status {
		AttemptStatus::Verifying => Some(CHECKING),
		_ => mine.waiting_for.as_ref().map(|_| LATEST),
	};
	let every = item.mine.as_ref().and_then(checked_every);
	let checked = every.map(|every| asked.map_or(now, |asked| asked + every));
	let due = match state(item) {
		ActionAvailability::NotYetOpen => item.opens_at.as_deref(),
		// It closes later than that, or there would be no next time.
		ActionAvailability::Open => item.again_at.as_deref().or(item.closes_at.as_deref()),
		_ => None,
	};
	let due = due.and_then(|due| due.parse::<Timestamp>().ok());
	let moves_on = due.map(|due| {
		let late = asked.and_then(|asked| Some((asked, (asked - due).to_std().ok()?)));
		late.map_or(due, |(asked, late)| asked + late.clamp(SOONEST, LATEST))
	});
	let next = checked.into_iter().chain(moves_on).min()?;
	Some((next - now).to_std().unwrap_or_default())
}

/// Where an action stands, in a few words for the lists its creator reads.
pub(crate) fn standing(
	state: ActionAvailability,
	opens_at_unix: Option<i64>,
	l10n: &L10n,
) -> String {
	match state {
		ActionAvailability::Draft => l10n.hub_status_draft(),
		ActionAvailability::Open => l10n.hub_status_live(),
		ActionAvailability::Paused => l10n.hub_status_paused(),
		ActionAvailability::Full => l10n.attempt_status_capacity_reached(),
		ActionAvailability::Closed | ActionAvailability::Completed => {
			l10n.editor_status_completed()
		}
		ActionAvailability::Held => l10n.hub_status_held(),
		ActionAvailability::NotYetOpen => {
			let opens = opens_at_unix.and_then(|at| Timestamp::from_timestamp(at, 0));
			return match opens {
				Some(opens) => l10n.action_opens_at(&date(opens, now(), l10n)),
				None => l10n.action_start_unavailable().to_owned(),
			};
		}
		ActionAvailability::AppUnavailable => l10n.hub_status_app_unavailable(),
	}
	.to_owned()
}

/// Why Start is off, or nothing when it can be tried.
pub(crate) fn blocked(item: &ActionDetail, now: Timestamp, l10n: &L10n) -> Option<String> {
	let date = |instant: &Option<String>| instant.as_deref().and_then(|at| words(at, now, l10n));
	let reason = match state(item) {
		// The server refuses an App's word about the account that owns the App.
		ActionAvailability::Open
			if item.viewer_is_creator
				&& item.proofs.iter().any(|proof| proof.kind == ProofKind::App) =>
		{
			l10n.action_start_own_app()
		}
		ActionAvailability::Open => return None,
		ActionAvailability::NotYetOpen => match date(&item.opens_at) {
			Some(date) => return Some(l10n.action_opens_at(&date)),
			None => l10n.action_start_unavailable(),
		},
		ActionAvailability::Closed => match date(&item.closes_at) {
			Some(date) => return Some(l10n.action_closed_at(&date)),
			None => l10n.action_start_unavailable(),
		},
		ActionAvailability::Full => l10n.action_capacity_body(),
		ActionAvailability::Paused => l10n.action_creator_paused(),
		ActionAvailability::Completed => l10n.action_creator_completed(),
		ActionAvailability::Held => l10n.action_creator_held(),
		// Publishing it wouldn't open it any more.
		ActionAvailability::Draft if has_closed(item, now) => l10n.action_start_unavailable(),
		ActionAvailability::Draft => l10n.action_start_draft(),
		ActionAvailability::AppUnavailable => l10n.action_start_unavailable(),
	};
	Some(reason.to_owned())
}

/// The limits on when it can be done, without the date [`blocked`] already
/// gives. An action without limits has nothing to say.
pub(crate) fn schedule(item: &ActionDetail, now: Timestamp, l10n: &L10n) -> Vec<String> {
	let state = state(item);
	if matches!(
		state,
		ActionAvailability::Closed | ActionAvailability::Full | ActionAvailability::Completed
	) {
		return Vec::new();
	}
	let opens = item
		.opens_at
		.as_deref()
		.filter(|_| state != ActionAvailability::NotYetOpen)
		.filter(|at| at.parse::<Timestamp>().is_ok_and(|opens| opens > now))
		.and_then(|at| words(at, now, l10n))
		.map(|date| l10n.action_opens_at(&date));
	let closes = item
		.closes_at
		.as_deref()
		.and_then(|at| words(at, now, l10n))
		.map(|date| {
			if state == ActionAvailability::Open {
				l10n.action_open_until(&date)
			} else if has_closed(item, now) {
				l10n.action_closing_date_passed(&date)
			} else {
				l10n.action_closes_at(&date)
			}
		});
	let daily = (item.recurrence == Some(DraftRecurrence::Daily))
		.then(|| l10n.action_once_a_day().to_owned());
	opens.into_iter().chain(closes).chain(daily).collect()
}

/// Whether its closing date has passed, wherever else it stands.
pub(crate) fn has_closed(item: &ActionDetail, now: Timestamp) -> bool {
	let closes = item.closes_at.as_deref();
	closes
		.and_then(|at| at.parse::<Timestamp>().ok())
		.is_some_and(|at| at <= now)
}

pub(crate) fn words(instant: &str, now: Timestamp, l10n: &L10n) -> Option<String> {
	instant.parse().ok().map(|instant| date(instant, now, l10n))
}

/// `3 January, 09:00` in the person's own time, or `3 January, 09:00 UTC`
/// while that isn't known. The year is there when it isn't this one.
pub(crate) fn date(instant: Timestamp, now: Timestamp, l10n: &L10n) -> String {
	let (at, now) = (zone::local(instant), zone::local(now));
	let part = |format| at.format(format).to_string();
	let year = part("%Y");
	let year = if year == now.format("%Y").to_string() {
		"current"
	} else {
		&year
	};
	let (day, month, time) = (part("%-d"), part("%-m"), part("%H:%M"));
	if zone::current().is_some() {
		l10n.action_date_time(&day, &month, year, &time)
	} else {
		l10n.action_date_time_utc(&day, &month, year, &time)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::ProofNeed;

	const NOW: &str = "2026-12-24T08:00:00Z";

	fn item(availability: ActionAvailability) -> ActionDetail {
		ActionDetail {
			id: "gate".into(),
			title: "Visit the gate".into(),
			summary: String::new(),
			creator: "Ada".into(),
			place_name: String::new(),
			radius_meters: 0,
			proofs: Vec::new(),
			reward_label: String::new(),
			rewarded: false,
			funded: false,
			paused: false,
			payouts_remaining: None,
			viewer_is_creator: false,
			availability: Some(availability),
			blocked_by: None,
			opens_at: None,
			closes_at: None,
			recurrence: Some(DraftRecurrence::Once),
			uptake: None,
			win_limit: None,
			mine: None,
			again_at: None,
		}
	}

	fn said(item: &ActionDetail) -> (Option<String>, Vec<String>) {
		leptoskit::reactive::Owner::new().with(|| {
			let l10n = L10n::new(&[]);
			let now = NOW.parse().unwrap();
			(blocked(item, now, &l10n), schedule(item, now, &l10n))
		})
	}

	#[test]
	fn dates_are_in_the_time_of_whoever_reads_them() {
		crate::test_runtime::set_clock(1_798_099_200_000);
		for (zone, opens, says) in [
			(
				"Africa/Lagos",
				"2026-12-28T09:00:00Z",
				"Opens 28 December, 10:00",
			),
			// The day and the year are those of the calendar on the wall.
			(
				"Africa/Lagos",
				"2026-12-31T23:30:00Z",
				"Opens 1 January 2027, 00:30",
			),
			(
				"America/New_York",
				"2027-01-01T04:59:00Z",
				"Opens 31 December, 23:59",
			),
			(
				"Asia/Kolkata",
				"2026-12-28T09:00:00Z",
				"Opens 28 December, 14:30",
			),
			// Summer time by then.
			(
				"Europe/London",
				"2027-07-01T09:00:00Z",
				"Opens 1 July 2027, 10:00",
			),
			(
				"UTC",
				"2026-12-28T09:00:00Z",
				"Opens 28 December, 09:00 UTC",
			),
		] {
			let _here = crate::zone::somewhere::set_zone(zone);
			let mut item = item(ActionAvailability::NotYetOpen);
			item.opens_at = Some(opens.into());
			assert_eq!(said(&item).0.as_deref(), Some(says), "{zone}");
		}
	}

	#[test]
	fn an_action_without_limits_has_nothing_extra_to_say() {
		assert_eq!(said(&item(ActionAvailability::Open)), (None, vec![]));
		// An answer from before these fields can only know about a pause.
		let mut old = item(ActionAvailability::Open);
		old.availability = None;
		old.recurrence = None;
		assert_eq!(said(&old), (None, vec![]));
		old.paused = true;
		assert_eq!(
			said(&old).0.as_deref(),
			Some("It's paused, so nobody can start it.")
		);
	}

	#[test]
	fn dates_name_the_zone_and_give_the_year_only_when_it_is_another_one() {
		let mut action = item(ActionAvailability::NotYetOpen);
		for (opens, words) in [
			("2026-12-28T09:00:00+00:00", "Opens 28 December, 09:00 UTC"),
			("2027-01-03T09:05:00Z", "Opens 3 January 2027, 09:05 UTC"),
			// Any offset is shown as the same instant in UTC.
			("2027-01-01T00:30:00+01:00", "Opens 31 December, 23:30 UTC"),
		] {
			action.opens_at = Some(opens.into());
			assert_eq!(said(&action), (Some(words.into()), vec![]));
		}
		action.opens_at = Some("soon".into());
		assert_eq!(
			said(&action).0.as_deref(),
			Some("This action can't be started right now.")
		);
	}

	#[test]
	fn each_state_says_its_own_dates_once() {
		for (state, reason, schedule) in [
			(
				ActionAvailability::Open,
				None,
				&["Open until 28 December, 18:30 UTC", "Once a day"][..],
			),
			(
				ActionAvailability::NotYetOpen,
				Some("Opens 26 December, 09:00 UTC"),
				&["Closes 28 December, 18:30 UTC", "Once a day"],
			),
			(
				ActionAvailability::Draft,
				Some("Publish it first, then you can start it."),
				&[
					"Opens 26 December, 09:00 UTC",
					"Closes 28 December, 18:30 UTC",
					"Once a day",
				],
			),
			(
				ActionAvailability::Closed,
				Some("Closed 28 December, 18:30 UTC"),
				&[],
			),
			(
				ActionAvailability::Full,
				Some("Everyone this action could take has already finished it."),
				&[],
			),
			(ActionAvailability::Completed, Some("It's finished."), &[]),
			(
				ActionAvailability::Held,
				Some("We've hidden this action for safety, so nobody can start it."),
				&[
					"Opens 26 December, 09:00 UTC",
					"Closes 28 December, 18:30 UTC",
					"Once a day",
				],
			),
			(
				ActionAvailability::AppUnavailable,
				Some("This action can't be started right now."),
				&[
					"Opens 26 December, 09:00 UTC",
					"Closes 28 December, 18:30 UTC",
					"Once a day",
				],
			),
		] {
			let mut action = item(state);
			action.closes_at = Some("2026-12-28T18:30:00Z".into());
			action.recurrence = Some(DraftRecurrence::Daily);
			action.opens_at = Some(
				if state == ActionAvailability::Open {
					"2026-12-20T09:00:00Z"
				} else {
					"2026-12-26T09:00:00Z"
				}
				.into(),
			);
			let (said_reason, said_schedule) = said(&action);
			assert_eq!(said_reason.as_deref(), reason, "{state:?}");
			assert_eq!(said_schedule, schedule, "{state:?}");
		}
	}

	#[test]
	fn a_closing_date_that_has_passed_is_never_still_to_come() {
		const PASSED: &str = "The closing date has passed: 20 December, 18:30 UTC";
		for (state, reason) in [
			// Publishing it wouldn't open it.
			(
				ActionAvailability::Draft,
				"This action can't be started right now.",
			),
			(
				ActionAvailability::Held,
				"We've hidden this action for safety, so nobody can start it.",
			),
		] {
			let mut action = item(state);
			action.closes_at = Some("2026-12-20T18:30:00Z".into());
			assert_eq!(
				said(&action),
				(Some(reason.into()), vec![PASSED.into()]),
				"{state:?}"
			);
		}
		// It passes at its own second, as it does on the server.
		let mut action = item(ActionAvailability::Draft);
		action.closes_at = Some(NOW.into());
		assert_eq!(
			said(&action).1,
			["The closing date has passed: 24 December, 08:00 UTC"]
		);
	}

	#[test]
	fn a_creator_can_try_their_live_action_unless_their_own_app_confirms_it() {
		let mut action = item(ActionAvailability::Open);
		action.proofs = vec![ProofNeed {
			id: "app".into(),
			kind: ProofKind::App,
			title: "Trail club".into(),
			live: false,
			instructions: None,
			sent: false,
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			quick_check: None,
			recording: None,
			spoken_word: false,
		}];
		assert_eq!(said(&action).0, None);
		action.viewer_is_creator = true;
		assert_eq!(
			said(&action).0.as_deref(),
			Some("Your App can't confirm you, so you can't do this one yourself.")
		);
		action.proofs[0].kind = ProofKind::Photo;
		assert_eq!(said(&action).0, None);
	}
}
