//! One date of the form. A tap is enough for most of them. For any other, the
//! creator picks or types a day, and a time when it matters. Right under it,
//! the form says in words what it understood.

use std::time::Duration;

use leptoskit::native::{Live, Role};
use leptoskit::prelude::{
	DatePicker, Element, FocusRequest, Get, RwSignal, Set, Text, TimePicker, Update, View,
};
use verily_shared::{LocalTime, Timestamp};

use crate::availability;
use crate::chrome;
use crate::editor::problems::{Issue, Problems, Spot};
use crate::l10n::{L10n, use_l10n};
use crate::state::remember;
use crate::theme;
use crate::zone;

/// What a creator can choose for a date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pick {
	/// No date: it opens straight away, or never closes.
	None,
	/// Payouts end when the action closes.
	AtClose,
	Week,
	Month,
	/// A day of their own.
	Own,
}

impl Pick {
	fn label(self, spot: Spot, l10n: &L10n) -> &'static str {
		match self {
			Self::None if spot == Spot::Opens => l10n.editor_opens_now(),
			Self::None => l10n.editor_closes_never(),
			Self::AtClose => l10n.editor_ends_at_close(),
			Self::Week => l10n.editor_date_week(),
			Self::Month => l10n.editor_date_month(),
			Self::Own => l10n.editor_date_own(),
		}
	}

	/// The day it stands for today, unless that isn't its own to say.
	fn day(self, now: Timestamp) -> Option<String> {
		let now = zone::local(now);
		Some(match self {
			Self::None => String::new(),
			Self::Week => (now + Duration::from_secs(7 * 86_400))
				.format("%Y-%m-%d")
				.to_string(),
			Self::Month => next_month(now),
			Self::AtClose | Self::Own => return None,
		})
	}
}

/// The same day next month, or the last day of a month that's too short.
fn next_month(now: LocalTime) -> String {
	let part = |format| now.format(format).to_string().parse::<u32>().unwrap_or(1);
	let month = part("%m");
	let (year, month) = (part("%Y") + month / 12, month % 12 + 1);
	(1..=part("%d"))
		.rev()
		.map(|day| format!("{year:04}-{month:02}-{day:02}"))
		.find(|day| date(day, true).is_ok())
		.unwrap_or_default()
}

/// Where the text of a date comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
	/// A tap, or a saved draft. No day means no date.
	Choice,
	/// The day and time fields. No day means it's unfinished, never that there
	/// is no date: a browser hands over nothing until every part is filled in,
	/// and a year of 0002 on the way to 2027.
	Fields,
	/// The closing date, or this one while the action has none. No day means in a
	/// month.
	Closing,
}

/// A day as `YYYY-MM-DD` and maybe a time, both as they were typed and in the
/// creator's own time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
	source: Source,
	day: String,
	time: String,
	/// The instant that is stored, until the creator changes the date. It can be
	/// finer than the fields show, and it stays the same when they turn out to
	/// be in another time zone.
	stored: Option<Timestamp>,
}

impl Entry {
	fn new(source: Source, day: &str, time: &str) -> Self {
		Self {
			source,
			day: day.to_owned(),
			time: time.to_owned(),
			stored: None,
		}
	}

	fn stored(source: Source, at: Timestamp) -> Self {
		Self {
			stored: Some(at),
			..Self::new(source, "", "")
		}
	}

	fn is_unfinished(&self) -> bool {
		let early = || self.day.starts_with('0') && date(&self.day, true).is_ok();
		self.stored.is_none()
			&& self.source == Source::Fields
			&& (self.day.trim().is_empty() || early())
	}

	/// The date, where one without a time is at the `end` of its day or at the
	/// start.
	fn read(&self, end: bool) -> Result<Option<Timestamp>, ()> {
		match self.stored {
			Some(at) => Ok(Some(at)),
			None => parse(&self.day, &self.time, end),
		}
	}

	/// The day and the time as their fields show them: as they were typed, while
	/// that still means what is stored.
	fn shown(&self, end: bool) -> (String, String) {
		match self.stored {
			Some(at) if parse(&self.day, &self.time, end) != Ok(Some(at)) => {
				let at = zone::local(at);
				let part = |format| at.format(format).to_string();
				(part("%Y-%m-%d"), part("%H:%M"))
			}
			_ => (self.day.clone(), self.time.clone()),
		}
	}
}

/// All of it is one signal. The page is drawn again after every write, and a
/// browser forgets a half-typed date when it's handed the old one in between.
#[derive(Clone, Copy)]
pub(super) struct Date {
	spot: Spot,
	entry: RwSignal<Entry>,
}

impl Date {
	/// No date, until the creator chooses one.
	pub fn new(spot: Spot, key: &str) -> Self {
		Self {
			spot,
			entry: remember(key, || Entry::new(Source::Choice, "", "")),
		}
	}

	/// What the creator chose or typed, for telling whether they did again since.
	/// It stays the same when midnight passes, when the phone learns its time zone,
	/// and when a save stores the moment it means.
	pub fn typed(self) -> Entry {
		let entry = self.entry.get();
		match entry.source {
			Source::Closing => Entry::new(entry.source, "", ""),
			// Without a day, the moment is all there is of a saved date.
			Source::Choice | Source::Fields => Entry {
				stored: entry.stored.filter(|_| entry.day.is_empty()),
				..entry
			},
		}
	}

	/// Whether a day without a time stands for its end.
	fn at_end(self) -> bool {
		self.spot != Spot::Opens
	}

	/// The closing date, or in a month while there is none.
	pub fn at_close(spot: Spot, key: &str) -> Self {
		Self {
			spot,
			entry: remember(key, || Entry::new(Source::Closing, "", "")),
		}
	}

	/// The entry, where in a month counts from today: midnight can pass while the
	/// form is open, and a phone can learn later that it's another day there.
	fn entry(self) -> Entry {
		let entry = self.entry.get();
		if entry.source == Source::Closing && entry.stored.is_none() && entry.day.is_empty() {
			let month = next_month(zone::local(availability::now()));
			return Entry::new(entry.source, &month, "");
		}
		entry
	}

	/// The date in `text`, with its time after a space, or no date.
	pub fn set(self, text: &str) {
		let (day, time) = text.split_once(' ').unwrap_or((text, ""));
		self.put(Source::Choice, day, time);
	}

	/// Shows a date that is stored. Text that isn't one stays, so that it gets a
	/// message.
	pub fn load(self, instant: Option<&str>) {
		let instant = instant.unwrap_or_default();
		match instant.parse() {
			Ok(at) => self.entry.set(Entry::stored(Source::Choice, at)),
			Err(_) => self.set(instant),
		}
	}

	/// What was typed goes out as `instant`. From here on it's that moment, also
	/// when the creator turns out to be in another time zone.
	pub fn pin(self, instant: Option<&str>) {
		let Some(at) = instant.and_then(|at| at.parse().ok()) else {
			return;
		};
		let entry = self.entry();
		if entry.stored.is_none() && entry.read(self.at_end()) == Ok(Some(at)) {
			self.entry.set(Entry {
				stored: Some(at),
				..entry
			});
		}
	}

	/// Follows the closing date, and keeps its own for when there is none.
	pub fn follow_close(self) {
		self.entry.update(|entry| entry.source = Source::Closing);
	}

	fn put(self, source: Source, day: &str, time: &str) {
		self.entry.set(Entry::new(source, day, time));
	}

	/// The date, or what's wrong with it. `closes` is the one it can follow.
	pub fn read(self, closes: Option<Timestamp>) -> Result<Option<Timestamp>, Issue> {
		let entry = self.entry();
		match closes {
			Some(closes) if entry.source == Source::Closing => Ok(Some(closes)),
			_ if entry.is_unfinished() => Err(Issue::DateUnfinished),
			_ => entry.read(self.at_end()).map_err(|()| Issue::Date),
		}
	}

	fn offers(self, can_follow: bool) -> &'static [Pick] {
		use Pick::{AtClose, Month, None, Own, Week};
		match self.spot {
			Spot::Opens => &[None, Own],
			Spot::Closes => &[None, Week, Month, Own],
			_ if can_follow => &[AtClose, Week, Month, Own],
			_ => &[Week, Month, Own],
		}
	}

	/// The choice in force. A date that no choice stands for is their own.
	fn chosen(self, closes: Option<Timestamp>, now: Timestamp) -> Pick {
		let entry = self.entry();
		match entry.source {
			Source::Fields => return Pick::Own,
			Source::Closing if closes.is_some() => return Pick::AtClose,
			Source::Closing | Source::Choice => {}
		}
		let at = entry.read(self.at_end());
		self.offers(false)
			.iter()
			.copied()
			.find(|pick| {
				pick.day(now)
					.is_some_and(|day| date(&day, self.at_end()) == at)
			})
			.unwrap_or(Pick::Own)
	}

	fn choose(self, pick: Pick, closes: Option<Timestamp>) {
		let entry = self.entry();
		match (pick, closes) {
			(Pick::AtClose, _) => self.follow_close(),
			// Their own starts from the one in force.
			(Pick::Own, Some(closes)) if entry.source == Source::Closing => {
				self.entry.set(Entry::stored(Source::Fields, closes));
			}
			(Pick::Own, _) => self.entry.set(Entry {
				source: Source::Fields,
				..entry
			}),
			_ => self.set(&pick.day(availability::now()).unwrap_or_default()),
		}
	}

	/// What the form understood.
	fn words(self, closes: Option<Timestamp>, now: Timestamp, l10n: &L10n) -> String {
		let entry = self.entry();
		let typing = entry.day.trim().len() < 10 || (1..5).contains(&entry.time.trim().len());
		match self.read(closes) {
			Ok(Some(at)) => in_words(at, now, l10n),
			Ok(None) if self.spot == Spot::Opens => l10n.editor_opens_now_means().to_owned(),
			Ok(None) if self.spot == Spot::Closes => l10n.editor_closes_never_means().to_owned(),
			Err(Issue::Date) if !typing => Issue::Date.text(l10n),
			_ => Issue::DateUnfinished.text(l10n),
		}
	}

	/// The choices, the fields of a date of their own, and what the form
	/// understood, or what's wrong instead. `closes` is the date it can follow,
	/// and `focus` moves the focus to the choices.
	pub fn field(
		self,
		closes: Option<Timestamp>,
		locked: bool,
		problems: Problems,
		focus: Option<FocusRequest>,
	) -> Element {
		let l10n = use_l10n();
		let now = availability::now();
		let chosen = self.chosen(closes, now);
		let chips = self
			.offers(closes.is_some())
			.iter()
			.map(|&pick| {
				chrome::Choice::builder()
					.label(pick.label(self.spot, &l10n))
					.selected(pick == chosen)
					.on_press(move || {
						if pick != chosen {
							self.choose(pick, closes);
							problems.clear(self.spot);
						}
					})
					.build()
			})
			.collect::<Vec<_>>();
		let error = problems.at(self.spot);
		let words = error
			.as_ref()
			.map_or_else(|| format!("{}-means", self.id()), |error| error.id.clone());
		let label = self.spot.label(&l10n);
		let choices = View()
			.class("w-full min-w-0 gap-3")
			.role(Role::Group)
			.aria_label(label)
			.aria_described_by([words.clone()])
			.enabled(!locked)
			.child(View().class(theme::ROW).children(chips))
			.children(
				(chosen == Pick::Own)
					.then(|| self.fields(&words, error.is_some(), locked, problems)),
			);
		let choices = match focus {
			Some(focus) => choices.focus_on(focus),
			None => choices,
		};
		View()
			.class("w-full min-w-0 gap-2")
			.child(
				Text(label)
					.id(self.id())
					.class(format!("{} {}", theme::LABEL, theme::ink()))
					.aria_hidden(true),
			)
			.child(problems.choices(self.spot, choices))
			.child(
				View().aria_live(Live::Polite).children(
					error
						.is_none()
						.then(|| chrome::Muted(self.words(closes, now, &l10n)).id(words)),
				),
			)
	}

	/// The day and the time. A browser has a calendar for the one and a clock
	/// for the other. Phones show the form that each has to be typed in.
	fn fields(self, words: &str, wrong: bool, locked: bool, problems: Problems) -> Element {
		let l10n = use_l10n();
		let (day, time) = self.entry().shown(self.at_end());
		// A day that can be read leaves only its time to be wrong.
		let late = wrong
			&& date(&day, self.at_end()).is_ok_and(|day| day.is_some())
			&& parse(&day, &time, self.at_end()).is_err();
		let part = |name: &str, label: &'static str, wrong: bool, input: Element| {
			let id = format!("{}-{name}", self.id());
			let frame = View()
				.class(theme::FRAME)
				.class(if locked { "opacity-70" } else { "" });
			let input = input
				.class(format!("{} {}", theme::INPUT, theme::ink()))
				.enabled(!locked)
				.aria_labelled_by([self.id(), id.clone()])
				.aria_described_by([words]);
			let (frame, input) = if wrong {
				(frame.class(theme::flagged()), input.aria_invalid(true))
			} else {
				(frame, input)
			};
			View()
				.class("grow shrink min-w-0 gap-1")
				.child(
					Text(label)
						.id(id)
						.class(format!("{} {}", theme::LABEL, theme::ink()))
						.aria_hidden(true),
				)
				.child(frame.child(input))
		};
		let (kept_day, kept_time) = (day.clone(), time.clone());
		let picker = DatePicker()
			.value(day)
			.max("9999-12-31")
			.on_change(move |next: &str| {
				self.put(Source::Fields, next, &kept_time);
				problems.clear(self.spot);
			});
		let clock = TimePicker().value(time).on_change(move |next: &str| {
			self.put(Source::Fields, &kept_day, next);
			problems.clear(self.spot);
		});
		View()
			.class("flex flex-row flex-wrap gap-3")
			.child(part("day", l10n.editor_date_day(), wrong && !late, picker).class("basis-36"))
			.child(part("time", l10n.editor_date_time(), late, clock).class("basis-28"))
	}

	/// Ties its name and its words to its fields.
	fn id(self) -> String {
		format!("date-{:?}", self.spot)
	}
}

/// `Sunday 31 January 2027, 23:59, in 36 days`. Days are the calendar's where
/// the creator is.
fn in_words(at: Timestamp, now: Timestamp, l10n: &L10n) -> String {
	let (here, today) = (zone::local(at), zone::local(now));
	l10n.editor_date_means(
		&here.format("%u").to_string(),
		&availability::date(at, now, l10n),
		if at <= now { "past" } else { "ahead" },
		(here.date() - today.date()).num_days(),
	)
}

fn parse(day: &str, time: &str, end: bool) -> Result<Option<Timestamp>, ()> {
	date(&format!("{} {}", day.trim(), time.trim()), end)
}

/// The instant that `text` stands for where the creator is.
fn date(text: &str, end: bool) -> Result<Option<Timestamp>, ()> {
	let text = text.trim();
	if text.is_empty() {
		return Ok(None);
	}
	let time = match text.len() {
		10 if end => format!("{text}T23:59:00Z"),
		10 => format!("{text}T00:00:00Z"),
		16 => format!("{text}:00Z"),
		_ => format!("{text}Z"),
	};
	// The text is read as if it were in UTC, for the date and time that it says.
	let said = time.parse::<Timestamp>().map_err(|_| ())?;
	zone::instant(said.naive_utc()).map(Some).ok_or(())
}

#[cfg(test)]
pub(in crate::editor) mod tests {
	use std::sync::{Arc, Mutex};

	use leptoskit::native::{Keyboard, NativeEvent, Tristate};
	use leptoskit::reactive::{ImmediateEffect, Owner};
	use leptoskit::rpc::FnError;
	use leptoskit_testing::{Finder, Widget};
	use verily_api::{DraftFunding, DraftInput, DraftSaved, DraftSchedule, DraftStatus};

	use super::*;
	use crate::Route;
	use crate::editor::problems::tests::ready;
	use crate::editor::status::tests::{SAVE, Screen, sent, server_answers, server_answers_late};
	use crate::ops::SaveAction;
	use crate::partner_test::button;
	use crate::routes::EditAction;
	use crate::test_runtime::{advance, install, set_clock};
	use crate::zone::somewhere::set_zone;

	pub const OPENS: &str = "Opens";
	pub const CLOSES: &str = "Closes";
	pub const ENDS: &str = "Payouts end";
	pub const NOW: &str = "2026-12-26T09:30:00Z";
	const STRAIGHT_AWAY: &str = "Straight away";
	pub const NO_END: &str = "No end date";
	pub const AT_CLOSE: &str = "When it closes";
	pub const WEEK: &str = "In a week";
	pub const MONTH: &str = "In a month";
	pub const OWN: &str = "Pick a date";
	const NEVER: &str = "It never closes.";
	const UNFINISHED: &str = "Fill in the whole date, or choose something else above.";
	const UNREADABLE: &str =
		"That isn't a date we can read. Use YYYY-MM-DD, and HH:MM for the time.";

	/// The choices for one date, which name themselves.
	pub fn group(screen: &Screen, date: &str) -> Widget {
		screen
			.ui
			.find(&Finder::aria_role(Role::Group, date))
			.unwrap()
	}

	fn chip(screen: &Screen, date: &str, choice: &str) -> Option<Widget> {
		let around = group(screen, date).frame;
		screen
			.ui
			.find_all(&button(choice))
			.into_iter()
			.find(|chip| (around.y..around.y + around.height).contains(&chip.frame.y))
	}

	/// What a creator can tap for a date, in order.
	fn offered(screen: &Screen, date: &str) -> Vec<&'static str> {
		let choices = [STRAIGHT_AWAY, NO_END, AT_CLOSE, WEEK, MONTH, OWN];
		choices
			.into_iter()
			.filter(|choice| chip(screen, date, choice).is_some())
			.collect()
	}

	/// The choice that assistive technology reads as pressed.
	pub fn chosen(screen: &Screen, date: &str) -> Vec<&'static str> {
		offered(screen, date)
			.into_iter()
			.filter(|choice| {
				let chip = chip(screen, date, choice).unwrap();
				chip.props.aria().pressed == Some(Tristate::True)
			})
			.collect()
	}

	pub fn tap(screen: &mut Screen, date: &str, choice: &str) {
		// Several dates have the same choices, so this goes by where one is.
		let frame = chip(screen, date, choice).unwrap().frame;
		let surface = screen.ui.surface();
		let target = surface
			.hit_test(frame.x + frame.width / 2.0, frame.y + frame.height / 2.0)
			.unwrap();
		surface.dispatch_event(target, &NativeEvent::Press);
		screen.ui.pump();
	}

	fn day(date: &str) -> Finder {
		Finder::aria_role(Role::TextBox, format!("{date} Date"))
	}

	fn time(date: &str) -> Finder {
		Finder::aria_role(Role::TextBox, format!("{date} Time (optional)"))
	}

	fn value(screen: &Screen, field: &Finder) -> String {
		let field = screen.ui.find(field).unwrap();
		field.props.value.clone().unwrap_or_default()
	}

	/// Types a day into the date's own field, which a tap opens first.
	pub fn enter(screen: &mut Screen, date: &str, text: &str) {
		tap(screen, date, OWN);
		screen.ui.enter_text(&day(date), text).unwrap();
		screen.ui.pump();
	}

	pub fn enter_time(screen: &mut Screen, date: &str, text: &str) {
		screen.ui.enter_text(&time(date), text).unwrap();
		screen.ui.pump();
	}

	/// What the form says it understood. It's on the page, right under the
	/// choices, and it's what assistive technology reads for them.
	pub fn said(screen: &Screen, date: &str) -> String {
		let group = group(screen, date);
		let said = group.props.aria().description.clone().unwrap();
		let bottom = group.frame.y + group.frame.height;
		assert!(
			screen
				.ui
				.find_all(&Finder::text(said.as_str()))
				.iter()
				.any(|text| (bottom..bottom + 24.0).contains(&text.frame.y)),
			"{date}: {said}"
		);
		for field in [day(date), time(date)] {
			for field in screen.ui.find_all(&field) {
				assert_eq!(field.props.aria().description.as_ref(), Some(&said));
			}
		}
		said
	}

	pub fn at(text: &str) -> Timestamp {
		text.parse().unwrap()
	}

	fn rewarded(schedule: DraftSchedule) -> DraftInput {
		DraftInput {
			reward_amount: "2".into(),
			schedule: Some(DraftSchedule {
				expires_at: schedule
					.expires_at
					.or_else(|| Some("2027-06-30T12:00:00+00:00".into())),
				..schedule
			}),
			..ready()
		}
	}

	fn editing(schedule: DraftSchedule) -> Screen {
		Screen::editing(rewarded(schedule))
	}

	/// When it opens, closes and stops paying, as a save sends it.
	pub fn saved(screen: &mut Screen) -> [Option<Timestamp>; 3] {
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 1,
		}));
		screen.press(SAVE);
		screen.settle();
		let terms = sent::<SaveAction>().draft.schedule.unwrap();
		[terms.opens_at, terms.closes_at, terms.expires_at].map(|date| date.map(|date| at(&date)))
	}

	#[test]
	fn date_fields_allow_clearing_and_keep_exact_instants() {
		assert_eq!(date("", false), Ok(None));
		assert_eq!(date("2030-06-12", false), date("2030-06-12 00:00", false));
		assert_eq!(date("2030-06-12", true), date("2030-06-12 23:59", false));
		Owner::new().with(|| {
			let instant = "2030-06-12T18:12:34.567891+03:00";
			let opens = Date::new(Spot::Opens, "opens");
			opens.load(Some(instant));
			assert_eq!(opens.read(None), Ok(Some(at(instant))));
			opens.load(None);
			assert_eq!(opens.read(None), Ok(None));
			opens.load(Some("soon"));
			assert_eq!(opens.read(None), Err(Issue::Date));
		});
		assert!(date("2030-02-30", false).is_err());
		assert!(date("2030-12-01 25:00", true).is_err());
	}

	#[test]
	fn a_tap_chooses_the_day_it_says() {
		for (now, week, month) in [
			(NOW, "2027-01-02", "2027-01-26"),
			// The last days of a month, and the last second of a year.
			("2027-01-31T12:00:00Z", "2027-02-07", "2027-02-28"),
			("2027-03-31T12:00:00Z", "2027-04-07", "2027-04-30"),
			("2026-12-31T23:59:59Z", "2027-01-07", "2027-01-31"),
			// Into and out of a leap day. 2100 has none.
			("2028-01-31T00:00:00Z", "2028-02-07", "2028-02-29"),
			("2028-02-29T12:00:00Z", "2028-03-07", "2028-03-29"),
			("2028-02-22T12:00:00Z", "2028-02-29", "2028-03-22"),
			("2100-01-30T12:00:00Z", "2100-02-06", "2100-02-28"),
		] {
			set_clock(at(now).timestamp_millis());
			for (choice, day) in [(WEEK, week), (MONTH, month)] {
				let mut screen = editing(DraftSchedule::default());
				for date in [CLOSES, ENDS] {
					tap(&mut screen, date, choice);
					assert_eq!(chosen(&screen, date), [choice], "{now} {date}");
				}
				let end = Some(at(&format!("{day}T23:59:00Z")));
				assert_eq!(saved(&mut screen), [None, end, end], "{now} {choice}");
			}
		}
	}

	#[test]
	fn no_date_is_a_choice_too() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule {
			opens_at: Some("2027-01-10T00:00:00+00:00".into()),
			closes_at: Some("2027-02-10T23:59:00+00:00".into()),
			..DraftSchedule::default()
		});
		assert_eq!(offered(&screen, OPENS), [STRAIGHT_AWAY, OWN]);
		assert_eq!(offered(&screen, CLOSES), [NO_END, WEEK, MONTH, OWN]);
		tap(&mut screen, OPENS, STRAIGHT_AWAY);
		tap(&mut screen, CLOSES, NO_END);
		assert_eq!(chosen(&screen, OPENS), [STRAIGHT_AWAY]);
		assert_eq!(chosen(&screen, CLOSES), [NO_END]);
		assert_eq!(said(&screen, OPENS), "It opens as soon as you publish it.");
		assert_eq!(said(&screen, CLOSES), NEVER);
		assert_eq!(saved(&mut screen)[..2], [None, None]);
	}

	#[test]
	fn a_day_of_their_own_can_have_a_time() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		for date in [OPENS, CLOSES, ENDS] {
			enter(&mut screen, date, "2027-02-10");
			enter_time(&mut screen, date, "");
			assert_eq!(chosen(&screen, date), [OWN]);
		}
		assert_eq!(
			[OPENS, CLOSES, ENDS].map(|date| said(&screen, date)),
			[
				"Wednesday 10 February 2027, 00:00 UTC, in 46 days",
				"Wednesday 10 February 2027, 23:59 UTC, in 46 days",
				"Wednesday 10 February 2027, 23:59 UTC, in 46 days",
			]
		);
		assert_eq!(
			saved(&mut screen),
			["00:00", "23:59", "23:59"].map(|time| Some(at(&format!("2027-02-10T{time}:00Z"))))
		);

		// Payouts can't end before it opens.
		enter(&mut screen, ENDS, "2027-02-11");
		for (date, text) in [(OPENS, "09:15"), (CLOSES, "18:30"), (ENDS, "00:00")] {
			enter_time(&mut screen, date, text);
			assert_eq!(value(&screen, &time(date)), text);
			assert!(said(&screen, date).contains(text));
		}
		assert_eq!(
			saved(&mut screen),
			["10T09:15", "10T18:30", "11T00:00"]
				.map(|time| Some(at(&format!("2027-02-{time}:00Z"))))
		);
	}

	#[test]
	fn a_saved_instant_goes_back_as_it_came_until_it_is_changed() {
		set_clock(at(NOW).timestamp_millis());
		let instants = [
			"2027-01-10T08:15:30.123456Z",
			"2027-02-11T21:12:34.567891+03:00",
			"2027-02-12T23:59:59.999Z",
		];
		let [opens, closes, ends] = instants.map(|instant| Some(instant.to_owned()));
		let mut screen = editing(DraftSchedule {
			opens_at: opens,
			closes_at: closes,
			expires_at: ends,
			..DraftSchedule::default()
		});
		let title = Finder::aria_role(Role::TextBox, "Title");
		screen.ui.enter_text(&title, "Film the river").unwrap();
		screen.ui.pump();
		assert_eq!(
			saved(&mut screen),
			instants.map(|instant| Some(at(instant)))
		);

		// A browser's time field refuses anything finer than a minute's text.
		assert_eq!(value(&screen, &day(CLOSES)), "2027-02-11");
		assert_eq!(value(&screen, &time(CLOSES)), "18:12");
		// Once it's changed, what the page shows is what's sent.
		enter(&mut screen, CLOSES, "2027-02-01");
		assert_eq!(value(&screen, &time(CLOSES)), "18:12");
		assert_eq!(
			saved(&mut screen),
			[
				Some(at(instants[0])),
				Some(at("2027-02-01T18:12:00Z")),
				Some(at(instants[2])),
			]
		);
	}

	#[test]
	fn a_half_filled_date_is_never_taken_for_no_date() {
		set_clock(at(NOW).timestamp_millis());
		let saved_date = || Some("2027-02-11T18:12:34+00:00".to_owned());
		for (date, none, before) in [
			(OPENS, STRAIGHT_AWAY, None),
			(OPENS, STRAIGHT_AWAY, saved_date()),
			(CLOSES, NO_END, None),
			(CLOSES, NO_END, saved_date()),
		] {
			let mut screen = editing(DraftSchedule {
				opens_at: before.clone().filter(|_| date == OPENS),
				closes_at: before.filter(|_| date == CLOSES),
				..DraftSchedule::default()
			});
			// A browser reports this until every part of the date is filled in,
			// and again when one part is deleted.
			enter(&mut screen, date, "");
			assert_eq!(chosen(&screen, date), [OWN]);
			assert_eq!(said(&screen, date), UNFINISHED);

			screen.press(SAVE);
			assert_eq!(screen.shows(&format!("One thing to fix: {date}.")), 1);
			assert_eq!(said(&screen, date), UNFINISHED);
			let field = screen.ui.find(&day(date)).unwrap();
			assert!(field.props.aria().invalid.is_some());
			assert_eq!(screen.buttons(&[SAVE]), [1]);

			// A time alone doesn't make it a date.
			enter_time(&mut screen, date, "18:30");
			assert_eq!(said(&screen, date), UNFINISHED);

			tap(&mut screen, date, none);
			assert_eq!(screen.shows(&format!("One thing to fix: {date}.")), 0);
			assert_eq!(saved(&mut screen)[..2], [None, None]);
		}
	}

	#[test]
	fn payouts_end_when_it_closes_until_the_creator_chooses_otherwise() {
		const DEFAULT: &str = "Tuesday 26 January 2027, 23:59 UTC, in 31 days";
		set_clock(at(NOW).timestamp_millis());
		let mut screen = Screen::open(Route::NewAction);
		let amount = Finder::aria_role(Role::TextBox, "Per completion (USDC)");
		screen.ui.enter_text(&amount, "2").unwrap();
		screen.ui.pump();
		// Nothing to follow yet.
		assert_eq!(offered(&screen, ENDS), [WEEK, MONTH, OWN]);
		assert_eq!(chosen(&screen, ENDS), [MONTH]);
		assert_eq!(said(&screen, ENDS), DEFAULT);
		assert!(screen.ui.find_all(&day(ENDS)).is_empty());

		tap(&mut screen, CLOSES, MONTH);
		assert_eq!(offered(&screen, ENDS), [AT_CLOSE, WEEK, MONTH, OWN]);
		assert_eq!(chosen(&screen, ENDS), [AT_CLOSE]);
		assert_eq!(
			said(&screen, ENDS),
			"Tuesday 26 January 2027, 23:59 UTC, in 31 days"
		);
		enter(&mut screen, CLOSES, "2027-02-10");
		assert_eq!(said(&screen, ENDS), said(&screen, CLOSES));
		// While the closing date is unfinished, there's nothing to follow.
		enter(&mut screen, CLOSES, "");
		assert_eq!(chosen(&screen, ENDS), [MONTH]);
		assert_eq!(said(&screen, ENDS), DEFAULT);
		enter(&mut screen, CLOSES, "2027-02-11");
		assert_eq!(said(&screen, ENDS), said(&screen, CLOSES));
		tap(&mut screen, CLOSES, NO_END);
		assert_eq!(chosen(&screen, ENDS), [MONTH]);
		assert_eq!(said(&screen, ENDS), DEFAULT);

		tap(&mut screen, ENDS, WEEK);
		tap(&mut screen, CLOSES, MONTH);
		assert_eq!(chosen(&screen, ENDS), [WEEK]);
		tap(&mut screen, ENDS, AT_CLOSE);
		assert_eq!(chosen(&screen, ENDS), [AT_CLOSE]);
		assert_eq!(said(&screen, ENDS), said(&screen, CLOSES));
		// Their own date starts from the one in force.
		tap(&mut screen, ENDS, OWN);
		assert_eq!(value(&screen, &day(ENDS)), "2027-01-26");
		assert_eq!(value(&screen, &time(ENDS)), "23:59");
		tap(&mut screen, CLOSES, WEEK);
		assert_eq!(value(&screen, &day(ENDS)), "2027-01-26");
	}

	#[test]
	fn a_saved_reward_follows_the_closing_date_only_when_they_match() {
		set_clock(at(NOW).timestamp_millis());
		let closes = "2027-02-10T18:30:00.5+00:00";
		for (ends, choice, moved) in [
			(closes, AT_CLOSE, "2027-01-02T23:59:00Z"),
			("2027-02-10T18:30:00+00:00", OWN, "2027-02-10T18:30:00Z"),
		] {
			let mut screen = editing(DraftSchedule {
				closes_at: Some(closes.into()),
				expires_at: Some(ends.into()),
				..DraftSchedule::default()
			});
			assert_eq!(chosen(&screen, ENDS), [choice]);
			assert_eq!(
				saved(&mut screen)[1..],
				[closes, ends].map(|date| Some(at(date)))
			);
			tap(&mut screen, CLOSES, WEEK);
			assert_eq!(saved(&mut screen)[2], Some(at(moved)), "{ends}");
		}
	}

	#[test]
	fn fixed_terms_take_no_taps_and_no_typing() {
		set_clock(at(NOW).timestamp_millis());
		let schedule = DraftSchedule {
			opens_at: Some("2027-01-10T00:00:00+00:00".into()),
			closes_at: Some("2027-02-10T23:59:00+00:00".into()),
			..DraftSchedule::default()
		};
		let mut open = editing(schedule.clone());
		tap(&mut open, OPENS, STRAIGHT_AWAY);
		assert_eq!(chosen(&open, OPENS), [STRAIGHT_AWAY]);
		for (status, funding) in [
			(DraftStatus::Draft, DraftFunding::AwaitingFunding),
			(DraftStatus::Draft, DraftFunding::Locked),
			(DraftStatus::Live, DraftFunding::Locked),
			(DraftStatus::Completed, DraftFunding::Ended),
		] {
			let mut screen = Screen::editing(DraftInput {
				status,
				..rewarded(DraftSchedule {
					funding,
					..schedule.clone()
				})
			});
			for date in [OPENS, CLOSES, ENDS] {
				let before = said(&screen, date);
				assert_eq!(chosen(&screen, date), [OWN]);
				for choice in offered(&screen, date) {
					let chip = chip(&screen, date, choice).unwrap();
					assert_eq!(chip.props.enabled, Some(false), "{date} {choice}");
					tap(&mut screen, date, choice);
				}
				for field in [day(date), time(date)] {
					assert!(screen.ui.enter_text(&field, "2027-03-01").is_err());
				}
				assert_eq!(said(&screen, date), before);
				assert_eq!(chosen(&screen, date), [OWN]);
			}
		}
	}

	#[test]
	fn the_words_say_the_weekday_and_how_far_off_it_is() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		for (day, time, words) in [
			("2026-12-26", "", "Saturday 26 December, 23:59 UTC, today"),
			(
				"2026-12-26",
				"09:30",
				"Saturday 26 December, 09:30 UTC, in the past",
			),
			(
				"2026-12-26",
				"09:31",
				"Saturday 26 December, 09:31 UTC, today",
			),
			// One day off in the calendar, however few hours that is.
			(
				"2026-12-27",
				"00:00",
				"Sunday 27 December, 00:00 UTC, tomorrow",
			),
			("2026-12-27", "", "Sunday 27 December, 23:59 UTC, tomorrow"),
			("2026-12-28", "", "Monday 28 December, 23:59 UTC, in 2 days"),
			(
				"2026-12-25",
				"",
				"Friday 25 December, 23:59 UTC, in the past",
			),
			(
				"2027-01-31",
				"",
				"Sunday 31 January 2027, 23:59 UTC, in 36 days",
			),
		] {
			enter(&mut screen, CLOSES, day);
			enter_time(&mut screen, CLOSES, time);
			assert_eq!(said(&screen, CLOSES), words);
		}
	}

	#[test]
	fn a_typed_date_says_which_form_it_takes() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		tap(&mut screen, CLOSES, OWN);
		for (field, keyboard, form) in [
			(day(CLOSES), Keyboard::Date, "YYYY-MM-DD"),
			(time(CLOSES), Keyboard::Time, "HH:MM"),
		] {
			let field = screen.ui.find(&field).unwrap();
			assert_eq!(field.props.keyboard, Some(keyboard));
			assert_eq!(field.props.placeholder.as_deref(), Some(form));
		}
		for (text, time, says, refused) in [
			// On the way to a date. A browser counts the year up from 0002.
			("0002-02-10", "", UNFINISHED, UNFINISHED),
			("0202-02-10", "", UNFINISHED, UNFINISHED),
			("2", "", UNFINISHED, UNREADABLE),
			("2027-02-1", "", UNFINISHED, UNREADABLE),
			("2027-02-10", "1", UNFINISHED, UNREADABLE),
			("01/02/2027", "", UNREADABLE, UNREADABLE),
			("31 January 2027", "", UNREADABLE, UNREADABLE),
			("2027-02-30", "", UNREADABLE, UNREADABLE),
			("2027-02-10", "25:00", UNREADABLE, UNREADABLE),
		] {
			enter(&mut screen, CLOSES, text);
			enter_time(&mut screen, CLOSES, time);
			assert_eq!(said(&screen, CLOSES), says, "{text} {time}");
			// Saving points at the part that has to change.
			screen.press(SAVE);
			assert_eq!(said(&screen, CLOSES), refused, "{text} {time}");
			let wrong = [day(CLOSES), self::time(CLOSES)].map(|field| {
				let field = screen.ui.find(&field).unwrap();
				field.props.aria().invalid.is_some()
			});
			assert_eq!(wrong, [time.is_empty(), !time.is_empty()], "{text} {time}");
		}
	}

	const UTC: &str = "Times are in UTC.";
	const LAGOS: &str = "Times are in your time zone, Africa/Lagos.";

	#[test]
	fn dates_are_typed_and_said_in_the_creators_own_time() {
		set_clock(at(NOW).timestamp_millis());
		assert_eq!(editing(DraftSchedule::default()).shows(UTC), 1);
		let _here = set_zone("Africa/Lagos");
		let mut screen = editing(DraftSchedule::default());
		assert_eq!([LAGOS, UTC].map(|says| screen.shows(says)), [1, 0]);
		for date in [OPENS, CLOSES, ENDS] {
			enter(&mut screen, date, "2027-02-10");
			enter_time(&mut screen, date, "");
		}
		enter_time(&mut screen, ENDS, "18:30");
		assert_eq!(
			[OPENS, CLOSES, ENDS].map(|date| said(&screen, date)),
			[
				"Wednesday 10 February 2027, 00:00, in 46 days",
				"Wednesday 10 February 2027, 23:59, in 46 days",
				"Wednesday 10 February 2027, 18:30, in 46 days",
			]
		);
		assert_eq!(
			saved(&mut screen),
			[
				"2027-02-09T23:00:00Z",
				"2027-02-10T22:59:00Z",
				"2027-02-10T17:30:00Z",
			]
			.map(|instant| Some(at(instant)))
		);
	}

	#[test]
	fn a_choice_is_the_end_of_a_day_where_the_creator_is() {
		for (zone, now, today, says, week, month) in [
			// The year is over in UTC, but not in New York.
			(
				"America/New_York",
				"2027-01-01T03:00:00Z",
				"2026-12-31",
				"Thursday 31 December, 23:59, today",
				"2027-01-08T04:59:00Z",
				"2027-02-01T04:59:00Z",
			),
			// And the other way around in Kolkata.
			(
				"Asia/Kolkata",
				"2026-12-31T20:00:00Z",
				"2027-01-01",
				"Friday 1 January, 23:59, today",
				"2027-01-08T18:29:00Z",
				"2027-02-01T18:29:00Z",
			),
			// The clocks change in between.
			(
				"Europe/London",
				"2027-03-25T12:00:00Z",
				"2027-03-25",
				"Thursday 25 March, 23:59, today",
				"2027-04-01T22:59:00Z",
				"2027-04-25T22:59:00Z",
			),
		] {
			set_clock(at(now).timestamp_millis());
			let _here = set_zone(zone);
			let mut screen = editing(DraftSchedule::default());
			enter(&mut screen, CLOSES, today);
			assert_eq!(said(&screen, CLOSES), says);
			for (choice, end) in [(WEEK, week), (MONTH, month)] {
				for date in [CLOSES, ENDS] {
					tap(&mut screen, date, choice);
					assert_eq!(chosen(&screen, date), [choice], "{zone} {date}");
				}
				let end = Some(at(end));
				assert_eq!(saved(&mut screen), [None, end, end], "{zone} {choice}");
				assert_eq!(chosen(&screen, CLOSES), [choice], "{zone}, once saved");
			}
		}
	}

	#[test]
	fn a_saved_date_is_shown_in_the_zone_that_arrives_later_and_stays_the_same_instant() {
		set_clock(at(NOW).timestamp_millis());
		let instants = [
			"2027-01-10T23:15:30.123456Z",
			"2027-02-11T18:12:34.567891Z",
			"2027-02-12T23:59:59.999Z",
		];
		let [opens, closes, ends] = instants.map(|instant| Some(instant.to_owned()));
		let mut screen = editing(DraftSchedule {
			opens_at: opens,
			closes_at: closes,
			expires_at: ends,
			..DraftSchedule::default()
		});
		let shown = |screen: &Screen| {
			[OPENS, CLOSES].map(|date| (value(screen, &day(date)), value(screen, &time(date))))
		};
		let text = |day: &str, time: &str| (day.to_owned(), time.to_owned());
		assert_eq!(
			shown(&screen),
			[text("2027-01-10", "23:15"), text("2027-02-11", "18:12")]
		);
		let _here = set_zone("Africa/Lagos");
		screen.ui.pump();
		assert_eq!(
			shown(&screen),
			[text("2027-01-11", "00:15"), text("2027-02-11", "19:12")]
		);
		assert_eq!(
			said(&screen, OPENS),
			"Monday 11 January 2027, 00:15, in 16 days"
		);
		assert_eq!(
			saved(&mut screen),
			instants.map(|instant| Some(at(instant)))
		);
		// A change starts from what the page shows.
		enter(&mut screen, CLOSES, "2027-02-01");
		assert_eq!(saved(&mut screen)[1], Some(at("2027-02-01T18:12:00Z")));
	}

	#[test]
	fn what_was_typed_keeps_its_digits_when_the_zone_arrives() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		enter(&mut screen, OPENS, "2027-02-0");
		enter(&mut screen, CLOSES, "2027-02-10");
		enter_time(&mut screen, CLOSES, "18:30");
		assert!(said(&screen, CLOSES).contains("18:30 UTC"));

		let _here = set_zone("Africa/Lagos");
		screen.ui.pump();
		assert_eq!(value(&screen, &day(OPENS)), "2027-02-0");
		assert_eq!(value(&screen, &day(CLOSES)), "2027-02-10");
		assert_eq!(value(&screen, &time(CLOSES)), "18:30");
		assert_eq!(
			said(&screen, CLOSES),
			"Wednesday 10 February 2027, 18:30, in 46 days"
		);
		tap(&mut screen, OPENS, STRAIGHT_AWAY);
		assert_eq!(saved(&mut screen)[1], Some(at("2027-02-10T17:30:00Z")));
	}

	/// A creator who travels must not move the closing date of their draft.
	#[test]
	fn a_typed_date_stays_the_instant_it_was_saved_as() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		enter(&mut screen, CLOSES, "2027-02-10");
		tap(&mut screen, ENDS, AT_CLOSE);
		let end = Some(at("2027-02-10T23:59:00Z"));
		assert_eq!(saved(&mut screen), [None, end, end]);
		assert_eq!(value(&screen, &time(CLOSES)), "", "it stays as typed");

		let _here = set_zone("Africa/Lagos");
		screen.ui.pump();
		assert_eq!(value(&screen, &day(CLOSES)), "2027-02-11");
		assert_eq!(value(&screen, &time(CLOSES)), "00:59");
		assert_eq!(chosen(&screen, ENDS), [AT_CLOSE]);
		assert_eq!(saved(&mut screen), [None, end, end]);
	}

	/// It's the first day of the next month there already, or only once midnight
	/// has passed.
	#[test]
	fn payouts_that_end_in_a_month_still_do_when_it_turns_out_to_be_another_day() {
		const LATE: &str = "2026-12-31T23:30:00Z";
		for (zone, says) in [
			(Some("Africa/Lagos"), "Monday 1 February, 23:59, in 31 days"),
			(None, "Monday 1 February, 23:59 UTC, in 31 days"),
		] {
			set_clock(at(LATE).timestamp_millis());
			let mut screen = Screen::open(Route::NewAction);
			let amount = Finder::aria_role(Role::TextBox, "Per completion (USDC)");
			screen.ui.enter_text(&amount, "2").unwrap();
			screen.ui.pump();
			assert_eq!(chosen(&screen, ENDS), [MONTH]);
			assert_eq!(
				said(&screen, ENDS),
				"Sunday 31 January 2027, 23:59 UTC, in 31 days"
			);
			let _here = zone.map(set_zone);
			if zone.is_none() {
				advance(Duration::from_hours(1));
			}
			screen.ui.pump();
			assert_eq!(chosen(&screen, ENDS), [MONTH]);
			assert_eq!(said(&screen, ENDS), says);
			// Their own date starts from what the form says.
			tap(&mut screen, ENDS, OWN);
			assert_eq!(value(&screen, &day(ENDS)), "2027-02-01");
		}
	}

	/// The page and the focus stay where they are for somebody who is typing.
	#[test]
	fn only_the_creator_changes_what_they_typed() {
		install();
		let typed = |day: &str, time: &str| Entry::new(Source::Fields, day, time);
		let saved = |source| Entry::stored(source, at("2027-02-10T18:30:00Z"));
		Owner::new().with(|| {
			for (name, entry) in [
				("in a month", Entry::new(Source::Closing, "", "")),
				("when it closes", saved(Source::Closing)),
				("no date", Entry::new(Source::Choice, "", "")),
				("a choice", Entry::new(Source::Choice, "2027-02-10", "")),
				("a saved date", saved(Source::Choice)),
				("a saved date in the fields", saved(Source::Fields)),
				("a day", typed("2027-02-10", "")),
				("a day and a time", typed("2027-02-10", "18:30")),
				("half a date", typed("2027-0", "")),
				("no day yet", typed("", "18:30")),
			] {
				for is_sent_first in [true, false] {
					set_clock(at("2026-12-31T23:30:00Z").timestamp_millis());
					let date = Date::new(Spot::Ends, &format!("{name} {is_sent_first}"));
					date.entry.set(entry.clone());
					let before = date.typed();
					let is_same = || date.typed() == before;
					let send = || {
						let sent = date.read(None).ok().flatten();
						date.pin(sent.map(|at| at.to_rfc3339()).as_deref());
					};
					if is_sent_first {
						send();
						assert!(is_same(), "{name}: sent");
					}
					advance(Duration::from_hours(1));
					assert!(is_same(), "{name}: midnight");
					let _here = set_zone("Africa/Lagos");
					assert!(is_same(), "{name}: a time zone");
					send();
					assert!(is_same(), "{name}: sent later");
					date.put(Source::Fields, "2027-02-11", "");
					assert!(!is_same(), "{name}: typed");
				}
			}
		});
	}

	/// A phone learns its zone a moment after it starts, and that can be while a
	/// save is on its way.
	#[test]
	fn a_typed_date_stays_the_instant_it_was_sent_as_whatever_becomes_of_the_save() {
		let end = Some(at("2027-02-10T18:30:00Z"));
		for (answer, says) in [
			(
				Ok(DraftSaved {
					id: "river".into(),
					revision: 2,
				}),
				1,
			),
			(Err(FnError::Invalid("invalidTitle".into())), 0),
		] {
			set_clock(at(NOW).timestamp_millis());
			let mut screen = editing(DraftSchedule::default());
			enter(&mut screen, CLOSES, "2027-02-10");
			enter_time(&mut screen, CLOSES, "18:30");
			tap(&mut screen, ENDS, AT_CLOSE);
			server_answers_late::<SaveAction>(answer);
			screen.press(SAVE);
			let _here = set_zone("Africa/Lagos");
			screen.ui.pump();
			assert_eq!(value(&screen, &time(CLOSES)), "19:30");
			advance(Duration::from_secs(1));
			screen.ui.pump();
			// Nothing was changed since, so nothing is left to save.
			assert_eq!(screen.shows("Draft saved."), says);
			assert_eq!(value(&screen, &time(CLOSES)), "19:30");
			assert_eq!(saved(&mut screen), [None, end, end]);
		}
	}

	#[test]
	fn a_skipped_hour_and_a_doubled_one_say_which_moment_they_are() {
		set_clock(at(NOW).timestamp_millis());
		let _here = set_zone("Europe/London");
		for (day, says, instant) in [
			(
				"2027-03-28",
				"Sunday 28 March 2027, 02:00, in 92 days",
				"2027-03-28T01:00:00Z",
			),
			(
				"2027-10-31",
				"Sunday 31 October 2027, 01:30, in 309 days",
				"2027-10-31T00:30:00Z",
			),
		] {
			let mut screen = editing(DraftSchedule::default());
			enter(&mut screen, CLOSES, day);
			enter_time(&mut screen, CLOSES, "01:30");
			assert_eq!(value(&screen, &time(CLOSES)), "01:30");
			assert_eq!(said(&screen, CLOSES), says);
			tap(&mut screen, ENDS, AT_CLOSE);
			assert_eq!(saved(&mut screen)[1..], [Some(at(instant)); 2]);
		}

		// The second 01:30 was saved, and stays the second one.
		let second = "2027-10-31T01:30:00Z";
		let mut screen = editing(DraftSchedule {
			closes_at: Some(second.into()),
			expires_at: Some(second.into()),
			..DraftSchedule::default()
		});
		assert_eq!(value(&screen, &time(CLOSES)), "01:30");
		tap(&mut screen, ENDS, OWN);
		assert_eq!(value(&screen, &time(ENDS)), "01:30");
		assert_eq!(saved(&mut screen)[1..], [Some(at(second)); 2]);
	}

	#[test]
	fn a_change_draws_the_page_once() {
		// A browser's field forgets the parts already typed when a drawing in
		// between hands it the old date.
		Owner::new().with(|| {
			let date = Date::at_close(Spot::Ends, "ends");
			let drawn = Arc::new(Mutex::new(Vec::new()));
			let seen = Arc::clone(&drawn);
			let _page = ImmediateEffect::new(move || seen.lock().unwrap().push(date.entry.get()));
			let closes = Some(at("2027-02-10T18:30:00Z"));
			for pick in [Pick::Own, Pick::Week, Pick::Own, Pick::AtClose, Pick::Month] {
				date.choose(pick, closes);
			}
			date.put(Source::Fields, "0002-01-31", "18:30");
			date.load(Some("2027-02-10T18:30:00.5+00:00"));
			assert_eq!(drawn.lock().unwrap().len(), 1 + 7);
		});
	}

	#[test]
	fn an_unfinished_date_is_still_there_after_leaving_the_page() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		enter(&mut screen, OPENS, "");
		enter(&mut screen, CLOSES, "2027-02-1");
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.ui.pump();
		assert_eq!(value(&screen, &day(CLOSES)), "2027-02-1");
		assert_eq!(said(&screen, OPENS), UNFINISHED);
		assert_eq!(said(&screen, CLOSES), UNFINISHED);
	}

	#[test]
	fn a_date_keeps_its_names_above_it_and_inside_the_page() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = editing(DraftSchedule::default());
		for date in [OPENS, CLOSES, ENDS] {
			tap(&mut screen, date, OWN);
			let name = screen.ui.find(&Finder::text(date)).unwrap().frame;
			let group = group(&screen, date).frame;
			assert!(name.y + name.height <= group.y, "{date}");
			for (label, field) in [("Date", day(date)), ("Time (optional)", time(date))] {
				let field = screen.ui.find(&field).unwrap().frame;
				assert!(field.x >= 0.0 && field.x + field.width <= 390.0);
				assert!(
					screen.ui.find_all(&Finder::text(label)).iter().any(|text| {
						let gap = field.y - (text.frame.y + text.frame.height);
						(0.0..24.0).contains(&gap) && (text.frame.x - field.x).abs() < 24.0
					}),
					"{date} {label}"
				);
			}
		}
	}
}
