//! One time zone as a small table, so a screen can show and take dates in the
//! person's own time.
//!
//! The database of every zone is over 100 KB in an app after compression, and
//! nobody needs more than their own. A browser can fill the table by itself. A
//! phone only knows its zone's name, so it asks the server for the rest.

use std::ops::Range;

use chrono::{DateTime, Months, NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// A date and time as a clock on the wall shows it, which only means something
/// together with a [`Zone`].
pub type LocalTime = NaiveDateTime;

/// The start of 2026, in Unix seconds. Nothing in Verily is older.
const FIRST: i64 = 1_767_225_600;
/// 20 years.
const AHEAD: Months = Months::new(20 * 12);
/// Clocks never change twice within a week.
const STEP: i64 = 7 * 86_400;

/// The name of a time zone, and when its offset from UTC changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Table")]
pub struct Zone {
	name: String,
	/// Unix seconds, and the offset in seconds from then on. The first is where
	/// the table starts, so there is always one.
	changes: Vec<(i64, i32)>,
}

impl Zone {
	/// The longest name.
	pub const MAX_NAME: usize = 64;
	/// The most changes. Real zones have about 40 in 20 years.
	pub const MAX_CHANGES: usize = 200;
	/// The furthest a clock can be from UTC, in seconds. No real one is further
	/// than 14 hours.
	pub const MAX_OFFSET: i32 = 26 * 3600;

	/// The zone `name` from 2026 until 20 years after `now`, from the offset in
	/// seconds that `offset` gives for an instant. Nothing when that can't be a
	/// time zone.
	#[must_use]
	pub fn known(name: &str, now: Timestamp, offset: impl Fn(Timestamp) -> i32) -> Option<Self> {
		let first = DateTime::from_timestamp(FIRST, 0)?;
		// A clock can be years behind, and the table still needs what is ahead.
		let last = now.max(first).checked_add_months(AHEAD)?;
		Self::between(name, first..last, offset)
	}

	/// The same over `range`. Its offset at the start is always in the table.
	#[must_use]
	pub fn between(
		name: &str,
		range: Range<Timestamp>,
		offset: impl Fn(Timestamp) -> i32,
	) -> Option<Self> {
		let offset = |at| DateTime::from_timestamp(at, 0).map(&offset);
		let end = range.end.timestamp();
		let mut at = range.start.timestamp();
		let mut current = offset(at)?;
		let mut changes = vec![(at, current)];
		while at < end {
			let mut after = at.saturating_add(STEP).min(end);
			if offset(after)? == current {
				at = after;
				continue;
			}
			// The first second with another offset is after `at`, up to `after`.
			while after - at > 1 {
				let middle = at + (after - at) / 2;
				if offset(middle)? == current {
					at = middle;
				} else {
					after = middle;
				}
			}
			at = after;
			current = offset(at)?;
			changes.push((at, current));
			if changes.len() > Self::MAX_CHANGES {
				return None;
			}
		}
		Table {
			name: name.to_owned(),
			changes,
		}
		.try_into()
		.ok()
	}

	/// Its IANA name, such as `Africa/Lagos`.
	#[must_use]
	pub fn name(&self) -> &str {
		&self.name
	}

	/// Whether it is UTC itself, which is also what a device without a time zone
	/// says.
	#[must_use]
	pub fn is_utc(&self) -> bool {
		let named = [
			"UTC",
			"GMT",
			"UCT",
			"Zulu",
			"Universal",
			"Greenwich",
			"GMT0",
			"GMT+0",
			"GMT-0",
		]
		.contains(&self.name.as_str())
			|| self.name.starts_with("Etc/");
		named && self.changes.iter().all(|(_, offset)| *offset == 0)
	}

	/// The offset from UTC at an instant, in seconds. Outside the table it is the
	/// nearest one in it.
	#[must_use]
	pub fn offset(&self, at: Timestamp) -> i32 {
		let after = self
			.changes
			.partition_point(|(from, _)| *from <= at.timestamp());
		self.changes[after.saturating_sub(1)].1
	}

	/// What the clocks there show at an instant.
	#[must_use]
	pub fn local(&self, at: Timestamp) -> LocalTime {
		let utc = at.naive_utc();
		utc.checked_add_signed(seconds(self.offset(at)))
			.unwrap_or(utc)
	}

	/// When the clocks there show `local`. A time that they skip stands for the
	/// first moment after the gap, and one that they show twice for the first of
	/// the two. Nothing for a date that is out of range.
	#[must_use]
	pub fn instant(&self, local: LocalTime) -> Option<Timestamp> {
		for (index, (from, offset)) in self.changes.iter().enumerate() {
			let at = local.checked_sub_signed(seconds(*offset))?.and_utc();
			let until = self.changes.get(index + 1).map(|(until, _)| *until);
			if until.is_some_and(|until| at.timestamp() >= until) {
				continue;
			}
			// It would be before this offset began, so it was skipped.
			if index > 0 && at.timestamp() < *from {
				return DateTime::from_timestamp(*from, 0);
			}
			return Some(at);
		}
		None
	}
}

fn seconds(offset: i32) -> TimeDelta {
	TimeDelta::seconds(offset.into())
}

/// A [`Zone`] as it arrives, before anything about it is known to be right.
#[derive(Deserialize)]
struct Table {
	name: String,
	changes: Vec<(i64, i32)>,
}

/// Why a table can't be a time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
enum NotAZone {
	#[error("a time zone needs a short name")]
	Name,
	#[error("a time zone has between one and {} changes", Zone::MAX_CHANGES)]
	Length,
	#[error("a change is out of order or out of range")]
	Change,
}

impl TryFrom<Table> for Zone {
	type Error = NotAZone;

	fn try_from(Table { name, changes }: Table) -> Result<Self, NotAZone> {
		if name.is_empty()
			|| name.len() > Self::MAX_NAME
			|| !name.bytes().all(|byte| byte.is_ascii_graphic())
		{
			return Err(NotAZone::Name);
		}
		if changes.is_empty() || changes.len() > Self::MAX_CHANGES {
			return Err(NotAZone::Length);
		}
		let in_order = changes.is_sorted_by(|before, after| before.0 < after.0);
		let in_range = changes.iter().all(|(at, offset)| {
			DateTime::from_timestamp(*at, 0).is_some()
				&& offset.unsigned_abs() <= Self::MAX_OFFSET.unsigned_abs()
		});
		if in_order && in_range {
			Ok(Self { name, changes })
		} else {
			Err(NotAZone::Change)
		}
	}
}

#[cfg(test)]
mod tests {
	use chrono::{LocalResult, Offset, TimeZone};
	use chrono_tz::Tz;
	use serde_json::json;

	use super::*;

	const ZONES: [&str; 8] = [
		"Europe/London",
		"America/New_York",
		"Asia/Kolkata",
		"Australia/Lord_Howe",
		"Africa/Lagos",
		// Two changes a year that are only a month apart, around Ramadan.
		"Africa/Casablanca",
		// Clocks change at midnight.
		"America/Havana",
		"UTC",
	];

	fn at(text: &str) -> Timestamp {
		text.parse().unwrap()
	}

	fn local(text: &str) -> LocalTime {
		text.parse().unwrap()
	}

	fn real(name: &str) -> Tz {
		name.parse().unwrap()
	}

	fn zone(name: &str) -> Zone {
		zone_on("2026-12-30T12:00:00Z", name)
	}

	/// The zone `name` as a device has it whose clock says `now`.
	fn zone_on(now: &str, name: &str) -> Zone {
		let zone = real(name);
		Zone::known(name, at(now), |at| {
			zone.offset_from_utc_datetime(&at.naive_utc())
				.fix()
				.local_minus_utc()
		})
		.unwrap()
	}

	#[test]
	fn a_table_agrees_with_the_real_zone_for_20_years() {
		for name in ZONES {
			let (zone, real) = (zone(name), real(name));
			assert_eq!(zone.name(), name);
			let end = at("2046-12-30T12:00:00Z").timestamp();
			// Every few hours, and the seconds around each change.
			let around = zone
				.changes
				.iter()
				.skip(1)
				.flat_map(|(at, _)| [at - 1, *at, at + 1]);
			for second in (FIRST..end).step_by(341 * 60).chain(around) {
				let instant = DateTime::from_timestamp(second, 0).unwrap();
				let shown = instant.with_timezone(&real).naive_local();
				assert_eq!(zone.local(instant), shown, "{name} {instant}");
				let first = real.from_local_datetime(&shown).earliest().unwrap();
				assert_eq!(zone.instant(shown), Some(first.to_utc()), "{name} {shown}");
			}
		}
	}

	#[test]
	fn changes_are_known_to_the_second() {
		let london = zone("Europe/London");
		assert_eq!(
			london.changes[..3],
			[
				(FIRST, 0),
				(at("2026-03-29T01:00:00Z").timestamp(), 3600),
				(at("2026-10-25T01:00:00Z").timestamp(), 0),
			]
		);
		assert_eq!(london.changes.len(), 1 + 21 * 2);
		assert_eq!(zone("Africa/Lagos").changes, [(FIRST, 3600)]);
		assert_eq!(zone("Asia/Kolkata").changes, [(FIRST, 19_800)]);
		let half = zone("Australia/Lord_Howe");
		assert_eq!(half.changes[0].1 - half.changes[1].1, 1800);
	}

	#[test]
	fn changes_within_one_step_are_all_found() {
		let start = at("2026-01-01T00:00:00Z");
		let day = |days: i64| start + TimeDelta::days(days);
		let zone = Zone::between("Test/Fast", start..day(30), |at| {
			match (at - start).num_days() {
				0 => 0,
				1 => 3600,
				2..=8 => 7200,
				_ => 0,
			}
		})
		.unwrap();
		let expected = [(0, 0), (1, 3600), (2, 7200), (9, 0)];
		assert_eq!(
			zone.changes,
			expected.map(|(days, offset)| (day(days).timestamp(), offset))
		);
	}

	#[test]
	fn outside_the_table_the_nearest_offset_counts() {
		let new_york = zone("America/New_York");
		let last = new_york.changes.last().unwrap().1;
		for (instant, offset) in [
			("1999-07-01T00:00:00Z", -5 * 3600),
			("2026-01-01T00:00:00Z", -5 * 3600),
			("2026-07-01T00:00:00Z", -4 * 3600),
			("9999-07-01T00:00:00Z", last),
		] {
			let instant = at(instant);
			assert_eq!(new_york.offset(instant), offset, "{instant}");
			let shown = new_york.local(instant);
			assert_eq!(new_york.instant(shown), Some(instant), "{instant}");
		}
	}

	#[test]
	fn a_skipped_time_is_the_first_moment_after_the_gap() {
		for (name, skipped, after) in [
			(
				"Europe/London",
				"2027-03-28T01:00:00",
				"2027-03-28T01:00:00Z",
			),
			(
				"Europe/London",
				"2027-03-28T01:30:00",
				"2027-03-28T01:00:00Z",
			),
			(
				"America/New_York",
				"2027-03-14T02:59:59.999",
				"2027-03-14T07:00:00Z",
			),
			(
				"Australia/Lord_Howe",
				"2027-10-03T02:15:00",
				"2027-10-02T15:30:00Z",
			),
			(
				"America/Havana",
				"2027-03-14T00:20:00",
				"2027-03-14T05:00:00Z",
			),
		] {
			let skipped = local(skipped);
			assert_eq!(real(name).from_local_datetime(&skipped), LocalResult::None);
			assert_eq!(zone(name).instant(skipped), Some(at(after)), "{name}");
		}
	}

	#[test]
	fn a_time_that_happens_twice_is_the_first_of_the_two() {
		for (name, twice, first) in [
			(
				"Europe/London",
				"2027-10-31T01:00:00",
				"2027-10-31T00:00:00Z",
			),
			(
				"Europe/London",
				"2027-10-31T01:30:00",
				"2027-10-31T00:30:00Z",
			),
			(
				"America/New_York",
				"2027-11-07T01:59:59.999",
				"2027-11-07T05:59:59.999Z",
			),
			(
				"Australia/Lord_Howe",
				"2027-04-04T01:45:00",
				"2027-04-03T14:45:00Z",
			),
			(
				"America/Havana",
				"2027-11-07T00:20:00",
				"2027-11-07T04:20:00Z",
			),
		] {
			let twice = local(twice);
			let both = real(name).from_local_datetime(&twice);
			assert!(matches!(both, LocalResult::Ambiguous(..)), "{name}");
			assert_eq!(zone(name).instant(twice), Some(at(first)), "{name}");
		}
	}

	#[test]
	fn dates_at_the_ends_of_time_do_not_panic() {
		let (lagos, new_york) = (zone("Africa/Lagos"), zone("America/New_York"));
		for zone in [&lagos, &new_york] {
			let _ = zone.local(Timestamp::MAX_UTC);
			let _ = zone.local(Timestamp::MIN_UTC);
		}
		assert_eq!(lagos.instant(LocalTime::MIN), None);
		assert_eq!(new_york.instant(LocalTime::MAX), None);
		assert_eq!(Zone::known("UTC", Timestamp::MAX_UTC, |_| 0), None);
		// A phone whose clock says 1970 still gets the offset it has today.
		let early = Zone::known("Africa/Lagos", Timestamp::UNIX_EPOCH, |_| 3600);
		assert_eq!(early, Some(lagos));
		// And it knows when the clocks change.
		assert_eq!(
			zone_on("1970-01-01T00:00:00Z", "America/New_York"),
			zone_on("2026-01-01T00:00:00Z", "America/New_York")
		);
	}

	#[test]
	fn only_utc_itself_is_utc() {
		for name in ["UTC", "GMT", "UCT", "Zulu", "Universal", "Greenwich"] {
			assert!(zone(name).is_utc(), "{name}");
			assert!(zone(&format!("Etc/{name}")).is_utc(), "{name}");
		}
		for name in ["GMT0", "GMT+0", "GMT-0"] {
			assert!(zone(name).is_utc(), "{name}");
			assert!(zone(&format!("Etc/{name}")).is_utc(), "{name}");
		}
		for name in [
			"Etc/GMT+5",
			"Africa/Lagos",
			"Europe/London",
			"Atlantic/Reykjavik",
		] {
			assert!(!zone(name).is_utc(), "{name}");
		}
	}

	#[test]
	fn a_table_survives_the_trip_and_anything_else_is_refused() {
		for name in ZONES {
			let zone = zone(name);
			let sent = serde_json::to_string(&zone).unwrap();
			assert!(sent.len() < 1200, "{name}: {}", sent.len());
			assert_eq!(serde_json::from_str::<Zone>(&sent).unwrap(), zone);
		}
		let read = |name: &str, changes: Vec<(i64, i32)>| {
			let sent = json!({ "name": name, "changes": changes });
			serde_json::from_value::<Zone>(sent).is_ok()
		};
		let many = |count: i64| (0..count).map(|at| (at, 0)).collect::<Vec<_>>();
		assert!(read("Test/Zone", many(200)));
		assert!(read(&"x".repeat(64), many(1)));
		assert!(read("Test/Zone", vec![(0, 93_600), (1, -93_600)]));
		for (name, changes) in [
			("Test/Zone", many(201)),
			("Test/Zone", vec![]),
			("", many(1)),
			("Test Zone", many(1)),
			(&"x".repeat(65), many(1)),
			("Test/Zone", vec![(0, 93_601)]),
			("Test/Zone", vec![(0, -93_601)]),
			("Test/Zone", vec![(0, i32::MIN)]),
			("Test/Zone", vec![(1, 0), (0, 0)]),
			("Test/Zone", vec![(1, 0), (1, 60)]),
			("Test/Zone", vec![(i64::MAX, 0)]),
		] {
			assert!(!read(name, changes.clone()), "{name} {changes:?}");
		}
		// What a broken clock says is no zone either.
		let start = at("2026-01-01T00:00:00Z");
		let end = start + TimeDelta::days(3000);
		assert_eq!(Zone::between("Test/Zone", start..end, |_| 93_601), None);
		let restless = |at: Timestamp| i32::from(at.timestamp() / STEP % 2 == 0);
		assert_eq!(Zone::between("Test/Zone", start..end, restless), None);
	}
}
