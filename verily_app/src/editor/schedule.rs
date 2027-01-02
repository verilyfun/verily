//! Creator timing and payout fields. Keep partial text while typing, then
//! send complete instants and integers when the creator saves.

pub(super) mod dates;
mod day;

use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::now_ms;
use verily_api::DraftFunding;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_shared::RewardTermsDraft;
use verily_shared::Timestamp;

use self::dates::Date;
use self::day::NO_ZONE;
use self::day::chosen_zone;
use self::day::zone_issue;
use super::budget;
use super::notice::Notice;
use super::problems::Issue;
use super::problems::Problem;
use super::problems::Problems;
use super::problems::Spot;
use crate::availability;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::state::remember;
use crate::theme;
use crate::zone;

/// How many days after its end a new reward goes back to its creator.
const REFUND_DAYS: &str = "7";
/// The most times one reward can be paid.
const MAX_PAYOUTS: i64 = RewardTermsDraft::MAX_PAYOUTS as i64;
/// The most times one person can win it.
const MAX_WINS: i64 = RewardTermsDraft::MAX_WINS_PER_ACCOUNT;

#[derive(Clone, Copy)]
pub(super) struct Schedule {
	recurrence: RwSignal<DraftRecurrence>,
	/// The time zone that somebody chose, as it was typed. See
	/// [`time_zone`](Self::time_zone) for when nobody did.
	zone: RwSignal<Option<String>>,
	/// Whether the creator opened the field for it.
	zone_open: RwSignal<bool>,
	opens: Date,
	closes: Date,
	capacity: RwSignal<String>,
	payouts: RwSignal<String>,
	/// From the first amount on, the number of payouts is the creator's own.
	had_amount: RwSignal<bool>,
	wins: RwSignal<String>,
	expiry: Date,
	delay: RwSignal<String>,
	pub funding: RwSignal<DraftFunding>,
	pub pending: RwSignal<bool>,
	pub saved: RwSignal<Option<(String, DraftSchedule)>>,
}

/// Everything typed about when it runs and what it pays, finished or not.
#[derive(Clone, PartialEq)]
pub(super) struct Typed {
	recurrence: DraftRecurrence,
	zone: Option<String>,
	texts: [String; 4],
	dates: [dates::Entry; 3],
}

impl Typed {
	/// Whether the fields that a refusal at `spot` is about still say the same in
	/// `now`. Each date is held against the others, in the time zone.
	pub fn is_same_at(&self, spot: Spot, now: &Self) -> bool {
		let same_zone = self.recurrence == now.recurrence && self.zone == now.zone;
		match spot {
			Spot::TimeZone => same_zone,
			Spot::Opens | Spot::Closes | Spot::Ends => same_zone && self.dates == now.dates,
			_ => self.texts == now.texts,
		}
	}
}

impl Schedule {
	pub fn new(key: &str) -> Self {
		let defaults = DraftSchedule::default();
		Self {
			recurrence: remember(&format!("{key}.recurrence"), || defaults.recurrence),
			zone: remember(&format!("{key}.zone"), || None),
			zone_open: remember(&format!("{key}.zone_open"), || false),
			opens: Date::new(Spot::Opens, &format!("{key}.opens")),
			closes: Date::new(Spot::Closes, &format!("{key}.closes")),
			capacity: remember(&format!("{key}.capacity"), String::new),
			payouts: remember(&format!("{key}.payouts"), || {
				defaults.max_payouts.to_string()
			}),
			had_amount: remember(&format!("{key}.had_amount"), || false),
			wins: remember(&format!("{key}.wins"), || {
				defaults.max_wins_per_account.to_string()
			}),
			expiry: Date::at_close(Spot::Ends, &format!("{key}.expiry")),
			delay: remember(&format!("{key}.delay"), || REFUND_DAYS.to_owned()),
			funding: remember(&format!("{key}.funding"), DraftFunding::default),
			pending: remember(&format!("{key}.funding_pending"), || false),
			saved: remember(&format!("{key}.saved_schedule"), || None),
		}
	}

	pub fn load(self, amount: String, schedule: DraftSchedule) {
		self.copy(&amount, &schedule);
		self.opens.load(schedule.opens_at.as_deref());
		self.closes.load(schedule.closes_at.as_deref());
		if amount.is_empty() {
			// The next amount is for a new reward.
			self.had_amount.set(false);
			self.payouts.set(schedule.max_payouts.to_string());
			self.wins.set(schedule.max_wins_per_account.to_string());
			self.delay.set(REFUND_DAYS.to_owned());
			self.expiry.load(None);
			self.expiry.follow_close();
		} else {
			self.expiry.load(schedule.expires_at.as_deref());
			if self.ends().is_ok_and(|end| end == self.closing()) {
				self.expiry.follow_close();
			}
		}
		self.funding.set(schedule.funding);
		self.saved.set(Some((amount, schedule)));
	}

	/// The dates go out as those of `terms`. The time zone can come before the
	/// answer, and must not turn them into other moments than the server has. If it
	/// never gets them, they are still what the creator meant.
	pub fn send(self, terms: &DraftSchedule) {
		self.opens.pin(terms.opens_at.as_deref());
		self.closes.pin(terms.closes_at.as_deref());
		self.expiry.pin(terms.expires_at.as_deref());
	}

	/// Takes over how another action runs and what it gives out for `amount`.
	/// When it runs and whether that was funded stay behind.
	pub fn copy(self, amount: &str, other: &DraftSchedule) {
		self.recurrence.set(other.recurrence);
		self.zone.set(chosen_zone(other));
		self.zone_open.set(false);
		self.capacity.set(
			other
				.max_verified_completions
				.map(|n| n.to_string())
				.unwrap_or_default(),
		);
		if !amount.is_empty() {
			self.had_amount.set(true);
			self.payouts.set(other.max_payouts.to_string());
			self.wins.set(other.max_wins_per_account.to_string());
			self.delay.set(other.refund_delay_days.to_string());
		}
	}

	/// Takes over how often an AI draft says the action happens. A draft without
	/// a schedule happens once. It never says when the action opens or what it
	/// pays, so those stay as the creator left them.
	pub fn suggest(self, drafted: Option<DraftSchedule>) {
		if self.locked() {
			return;
		}
		let daily = drafted.filter(|terms| terms.recurrence == DraftRecurrence::Daily);
		self.recurrence.set(if daily.is_some() {
			DraftRecurrence::Daily
		} else {
			DraftRecurrence::Once
		});
		// It says UTC when the idea named no place.
		let named = daily
			.map(|terms| terms.time_zone)
			.filter(|zone| zone != NO_ZONE);
		self.zone.set(named);
		self.zone_open.set(false);
	}

	/// The server refused the time zone that was `sent`. Somebody who chose "Once"
	/// since doesn't see that, and nothing would say so when they come back to it.
	pub fn refuse_zone(self, sent: &Typed) {
		let is_hidden = self.recurrence.get() == DraftRecurrence::Once;
		if is_hidden && sent.recurrence == DraftRecurrence::Daily && self.zone.get() == sent.zone {
			self.zone.set(None);
		}
	}

	/// The time zone chosen for an action that happens daily, if any was. This is
	/// all that [`suggest`](Self::suggest) replaces.
	pub fn daily(self) -> Option<Option<String>> {
		(self.recurrence.get() == DraftRecurrence::Daily).then(|| self.zone.get())
	}

	pub fn typed(self) -> Typed {
		let texts = [self.capacity, self.payouts, self.wins, self.delay];
		Typed {
			recurrence: self.recurrence.get(),
			zone: self.zone.get(),
			texts: texts.map(|text| text.get()),
			dates: [self.opens, self.closes, self.expiry].map(Date::typed),
		}
	}

	/// Goes back to what was saved, with its reward `funding`.
	pub fn set_funding(self, funding: DraftFunding) {
		if let Some((amount, terms)) = self.saved.get_untracked() {
			self.load(amount, DraftSchedule { funding, ..terms });
		}
	}

	pub fn locked(self) -> bool {
		self.pending.get() || self.funding.get() != DraftFunding::Editable
	}

	fn closing(self) -> Option<Timestamp> {
		self.closes.read(None).ok().flatten()
	}

	/// When payouts end: with the action, unless it never closes or the creator
	/// chose another date.
	fn ends(self) -> Result<Option<Timestamp>, Issue> {
		self.expiry.read(self.closing())
	}

	/// Whether the reward would be over already, so that nobody can fund it.
	pub fn has_ended(self) -> bool {
		self.ends().is_ok_and(|end| end.is_some_and(has_passed))
	}

	/// Whether the action would be over already. Nobody could earn its reward, and
	/// a draft can't go live.
	pub fn has_closed(self) -> bool {
		self.closing().is_some_and(has_passed)
	}

	/// Whether the reward of `amount` is the one that was saved, however it's
	/// written, and can still be funded.
	pub fn can_fund(self, amount: &str) -> bool {
		!self.pending.get()
			&& !self.funding.get().was_funded()
			&& !self.has_ended()
			&& !self.has_closed()
			&& self.saved.get().is_some_and(|(saved, terms)| {
				budget::payout(amount).is_ok_and(|atoms| budget::payout(&saved) == Ok(atoms))
					&& self.terms(amount, false).as_ref() == Ok(&terms)
			})
	}

	/// The terms for a reward of `amount`, or for none while that's blank.
	/// Otherwise everything wrong with them, in the order the form asks.
	///
	/// Only `saving` looks at the clock: the reward needs a full hour before it
	/// ends, from now and from when the action opens, and the action can't have
	/// closed. A previously saved pool can still be funded during its final hour.
	pub fn terms(self, amount: &str, saving: bool) -> Result<DraftSchedule, Vec<Problem>> {
		let mut found = Vec::new();
		let mut wrong = |spot, issue| found.push(Problem::new(spot, issue));
		let mut terms = DraftSchedule {
			recurrence: self.recurrence.get(),
			time_zone: self.time_zone().trim().to_owned(),
			funding: self.funding.get(),
			..DraftSchedule::default()
		};
		if let Some(issue) = zone_issue(&terms.time_zone) {
			wrong(Spot::TimeZone, issue);
		}
		let opens = self.opens.read(None);
		let closes = self.closes.read(None);
		if let Err(issue) = opens {
			wrong(Spot::Opens, issue);
		}
		if let Err(issue) = closes {
			wrong(Spot::Closes, issue);
		}
		let (opens, closes) = (opens.ok().flatten(), closes.ok().flatten());
		let closes_first = opens.zip(closes).is_some_and(|(start, end)| end <= start);
		let rewarded = !amount.trim().is_empty();
		let closed = saving && rewarded && self.has_closed();
		if closes_first {
			wrong(Spot::Closes, Issue::ClosesFirst);
		} else if closed {
			wrong(Spot::Closes, Issue::ClosesPassed);
		}
		terms.opens_at = opens.map(|at| at.to_rfc3339());
		terms.closes_at = closes.map(|at| at.to_rfc3339());
		let capacity = self.capacity.get();
		if !capacity.trim().is_empty() {
			terms.max_verified_completions = positive(&capacity, i64::MAX);
			if terms.max_verified_completions.is_none() {
				wrong(Spot::Capacity, Issue::WholeNumber);
			}
		}
		if rewarded {
			if let Err(issue) = budget::payout(amount) {
				wrong(Spot::Amount, issue);
			}
			match self.payouts() {
				Some(payouts) => terms.max_payouts = payouts,
				None => wrong(Spot::Payouts, Issue::Payouts),
			}
			// While that's wrong, hold this to the most any number would allow.
			let most = self.payouts().unwrap_or(MAX_PAYOUTS).min(MAX_WINS);
			match positive(&self.wins.get(), most) {
				Some(wins) => terms.max_wins_per_account = wins,
				None => wrong(Spot::Wins, Issue::Wins { most }),
			}
			let expiry = self.ends();
			terms.expires_at = expiry.ok().flatten().map(|at| at.to_rfc3339());
			let issue = match expiry {
				Err(issue) => Some(issue),
				Ok(None) => Some(Issue::Empty),
				// Payouts that end when it closes get their later date from there.
				Ok(end) if closed && end == closes => None,
				Ok(Some(expiry)) => saving
					.then(|| too_near_or_far(expiry))
					.flatten()
					// Either date may be the wrong one until they agree.
					.or_else(|| before_opening(expiry, opens.filter(|_| !closes_first), saving)),
			};
			if let Some(issue) = issue {
				wrong(Spot::Ends, issue);
			}
			match positive(&self.delay.get(), RewardTermsDraft::MAX_REFUND_DELAY_DAYS)
				.filter(|days| *days >= RewardTermsDraft::MIN_REFUND_DELAY_DAYS)
			{
				Some(days) => terms.refund_delay_days = days,
				None => wrong(Spot::Refund, Issue::Refund),
			}
		}
		if found.is_empty() {
			Ok(terms)
		} else {
			Err(found)
		}
	}

	pub(super) fn payouts(self) -> Option<i64> {
		positive(&self.payouts.get(), MAX_PAYOUTS)
	}

	/// The number of payouts, while people could go on without one after the
	/// last. Fixed terms and a wrong number leave nothing to offer.
	fn unpaid_after(self) -> Option<i64> {
		let payouts = self.payouts().filter(|_| !self.locked())?;
		let capacity = self.capacity.get();
		let goes_on = capacity.trim().is_empty()
			|| positive(&capacity, i64::MAX).is_some_and(|most| most > payouts);
		goes_on.then_some(payouts)
	}

	/// When payouts end, while people could go on without one after that. A date
	/// that can't be read has its own message, and an action can't close before
	/// it opens.
	fn unpaid_from(self) -> Option<Timestamp> {
		if self.locked() || self.has_ended() {
			return None;
		}
		let ends = self.ends().ok().flatten()?;
		let opens = self.opens.read(None).ok()?;
		let closes = self.closes.read(None).ok()?;
		let can_close = opens.is_none_or(|opens| opens < ends);
		let goes_on = closes.is_none_or(|closes| closes > ends);
		(can_close && goes_on).then_some(ends)
	}

	pub fn timing(self, problems: Problems) -> Element {
		let l10n = use_l10n();
		let choice = |value, label: &'static str, seed| {
			chrome::Choice::builder()
				.label(label)
				.selected(self.recurrence.get() == value)
				.seed(seed)
				.on_press(move || {
					if self.locked() {
						return;
					}
					self.recurrence.set(value);
					// The zone stays, for whoever only looked at the other choice. One
					// that is wrong doesn't: nothing would say so when they come back.
					if value == DraftRecurrence::Once {
						self.zone_open.set(false);
						if problems.is_at(Spot::TimeZone) {
							self.zone.set(None);
							problems.clear(Spot::TimeZone);
						}
					}
				})
				.build()
		};
		chrome::Card(
			300,
			Fragment::new()
				.with(super::section(4, l10n.editor_timing_heading(), 299))
				.with(chrome::Muted(zone::current().map_or_else(
					|| l10n.editor_times_utc().to_owned(),
					|zone| l10n.editor_times_here(zone.name()),
				)))
				.with(
					View()
						.class(theme::ROW)
						.enabled(!self.locked())
						.child(choice(DraftRecurrence::Once, l10n.editor_once(), 301))
						.child(choice(DraftRecurrence::Daily, l10n.editor_daily(), 302)),
				)
				.with((self.recurrence.get() == DraftRecurrence::Daily).then(|| self.day(problems)))
				.with(self.opens.field(None, self.locked(), problems, None))
				.with(self.closes.field(None, self.locked(), problems, None))
				.with(self.field(Spot::Capacity, self.capacity, problems)),
		)
	}

	/// Takes in what is paid each time. A new reward starts with a payout for each
	/// completion, if its creator has said how many there can be.
	pub fn pay(self, amount: &str) {
		if amount.trim().is_empty() || self.had_amount.get_untracked() {
			return;
		}
		self.had_amount.set(true);
		if let Some(most) = positive(&self.capacity.get_untracked(), MAX_PAYOUTS) {
			self.payouts.set(most.to_string());
		}
	}

	/// The terms of a reward of `amount`, and what it costs in total. The
	/// `notice` by the form's buttons says what a tap here changed elsewhere.
	pub fn reward(self, amount: &str, notice: Notice, problems: Problems) -> Element {
		let ends = FocusRequest::new();
		View()
			.class(theme::STACK)
			.child(self.field(Spot::Payouts, self.payouts, problems))
			.child(budget::line(amount, self.payouts()))
			.child(self.field(Spot::Wins, self.wins, problems))
			.child(
				self.expiry
					.field(self.closing(), self.locked(), problems, Some(ends)),
			)
			.children(self.unpaid(notice, problems, ends))
			.child(self.field(Spot::Refund, self.delay, problems))
			.child(chrome::Muted(use_l10n().editor_refund_range()))
	}

	/// That people can go on once the reward is over, and a button that stops the
	/// action there. `above` moves the focus to the field over this.
	fn unpaid(self, notice: Notice, problems: Problems, above: FocusRequest) -> Option<Element> {
		const SAYS: &str = "editor-reward-unpaid";
		let l10n = use_l10n();
		let says = match (self.unpaid_after(), self.unpaid_from()) {
			(Some(_), Some(_)) => l10n.editor_reward_unpaid(),
			(Some(_), None) => l10n.editor_reward_unpaid_count(),
			(None, Some(_)) => l10n.editor_reward_unpaid_date(),
			(None, None) => return None,
		};
		let stop = move || {
			// A second press can come before the frame that takes the button away,
			// and finds nothing left to do.
			let (last, end) = (self.unpaid_after(), self.unpaid_from());
			let date = |end| availability::date(end, availability::now(), &l10n);
			let set = match (last, end) {
				(Some(last), Some(end)) => l10n.editor_completions_and_closes_set(last, &date(end)),
				(Some(last), None) => l10n.editor_completions_set(last),
				(None, Some(end)) => l10n.editor_closes_set(&date(end)),
				(None, None) => return,
			};
			if let Some(last) = last {
				self.capacity.set(last.to_string());
				problems.clear(Spot::Capacity);
			}
			if let Some(end) = end {
				self.closes.load(Some(&end.to_rfc3339()));
				self.expiry.follow_close();
				problems.clear(Spot::Closes);
			}
			let here = zone::current();
			notice.set_while(set, move || {
				last.is_none_or(|last| positive(&self.capacity.get(), i64::MAX) == Some(last))
					&& end.is_none_or(|end| self.closing() == Some(end) && zone::current() == here)
			});
			above.request();
		};
		Some(
			View()
				.class(theme::STACK)
				.child(chrome::Body(says).id(SAYS))
				.child(
					chrome::Quiet::builder()
						.label(l10n.editor_reward_stop())
						.on_press(stop)
						.build()
						.aria_described_by([SAYS]),
				),
		)
	}

	fn field(self, spot: Spot, value: RwSignal<String>, problems: Problems) -> Element {
		problems.field(spot, value.get(), self.locked(), move |next| {
			value.set(next.to_owned());
		})
	}
}

fn has_passed(at: Timestamp) -> bool {
	u64::try_from(at.timestamp_millis()).unwrap_or(0) <= now_ms()
}

/// A new reward has to run for at least an hour, and at most a year.
fn too_near_or_far(expiry: Timestamp) -> Option<Issue> {
	let remaining = expiry
		.timestamp_millis()
		.saturating_sub(i64::try_from(now_ms()).unwrap_or(i64::MAX));
	if remaining < 3_600_000 {
		Some(Issue::EndsTooSoon)
	} else {
		(remaining > 365 * 86_400_000_i64).then_some(Issue::EndsTooLate)
	}
}

/// Whether nobody could earn a reward that ends at `expiry`, because the action
/// `opens` later. `saving` also needs an hour in between.
fn before_opening(expiry: Timestamp, opens: Option<Timestamp>, saving: bool) -> Option<Issue> {
	let opens = opens?;
	let too_late = if saving {
		let open = expiry.signed_duration_since(opens);
		open.num_hours() < RewardTermsDraft::MIN_HOURS_TO_EARN
	} else {
		expiry <= opens
	};
	too_late.then_some(Issue::EndsBeforeOpening)
}

fn positive(text: &str, max: i64) -> Option<i64> {
	text.trim()
		.parse::<i64>()
		.ok()
		.filter(|value| (1..=max).contains(value))
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::atomic::{AtomicUsize, Ordering};

	use leptoskit::native::{NativeEvent, Role};
	use leptoskit::reactive::ImmediateEffect;
	use leptoskit_testing::{Finder, Widget};
	use verily_api::{DraftInput, DraftStatus};

	use super::dates::tests::{
		AT_CLOSE, CLOSES, ENDS, MONTH, NO_END, NOW, OPENS, OWN, WEEK, at, chosen, group, said,
		saved, tap,
	};
	use super::*;
	use crate::Route;
	use crate::editor::problems::tests::ready;
	use crate::editor::status::tests::{Screen, rewarded, sent};
	use crate::ops::SaveAction;
	use crate::partner_test::button;
	use crate::test_runtime::set_clock;

	const COMPLETIONS: &str = "Most completions (optional)";
	const WINS: &str = "Most payouts one person can earn";
	const PAYOUTS: &str = "Number of payouts";
	const AMOUNT: &str = "Per completion (USDC)";
	const STOP: &str = "Stop the action then";
	const LAST_PAYOUT: &str =
		"After the last payout, people can still do this, but they won't be paid.";
	const PAYOUTS_END: &str =
		"After payouts end, people can still do this, but they won't be paid.";
	const EITHER: &str =
		"Once payouts run out or end, people can still do this, but they won't be paid.";
	const SOON: &str = "2027-02-10T18:30:00+00:00";

	fn input(label: &str) -> Finder {
		Finder::aria_role(Role::TextBox, label)
	}

	fn enter(screen: &mut Screen, label: &str, text: &str) {
		screen.ui.enter_text(&input(label), text).unwrap();
		screen.ui.pump();
	}

	fn completions(screen: &Screen) -> String {
		let field = screen.ui.find(&input(COMPLETIONS)).unwrap();
		field.props.value.clone().unwrap_or_default()
	}

	/// A draft that pays 20 people until `ends`, and closes at `closes`.
	fn paying(closes: Option<&str>, ends: &str) -> DraftInput {
		DraftInput {
			reward_amount: "2".into(),
			schedule: Some(DraftSchedule {
				closes_at: closes.map(str::to_owned),
				max_payouts: 20,
				expires_at: Some(ends.to_owned()),
				..DraftSchedule::default()
			}),
			..ready()
		}
	}

	/// Under "Payouts end", the form `says` once what happens after the reward,
	/// with one button to stop there, or it has neither.
	fn assert_offers(screen: &Screen, says: Option<&str>, when: &str) {
		for text in [LAST_PAYOUT, PAYOUTS_END, EITHER] {
			let shown = usize::from(says == Some(text));
			assert_eq!(screen.shows(text), shown, "{when}: {text}");
		}
		let offered = usize::from(says.is_some());
		assert_eq!(screen.buttons(&[STOP]), [offered], "{when}");
		if let Some(says) = says {
			let top = |text| screen.ui.find(&Finder::text(text)).unwrap().frame.y;
			let ends = group(screen, ENDS).frame;
			let next = top("Days until you can take back unused funds");
			assert!((ends.y + ends.height..next).contains(&top(says)), "{when}");
			// The label leaves it to these words to say when.
			let stop = screen.ui.find(&button(STOP)).unwrap();
			assert_eq!(stop.props.aria().description.as_deref(), Some(says));
		}
	}

	/// After that the number is the creator's, also when they write another amount
	/// over the first.
	#[test]
	fn a_reward_starts_with_a_payout_for_everybody_who_can_do_it() {
		let said = |screen: &Screen, name| {
			let field = screen.ui.find(&input(name)).unwrap();
			field.props.value.clone().unwrap_or_default()
		};
		let payouts = |screen: &Screen| said(screen, PAYOUTS);
		for (most, starts) in [
			("25", "25"),
			(" 2048 ", "2048"),
			("2049", "10"),
			("", "10"),
			("some", "10"),
		] {
			let mut screen = Screen::open(Route::NewAction);
			enter(&mut screen, COMPLETIONS, most);
			enter(&mut screen, AMOUNT, "2");
			assert_eq!(payouts(&screen), starts, "{most:?}");
		}
		let mut screen = Screen::open(Route::NewAction);
		enter(&mut screen, COMPLETIONS, "25");
		enter(&mut screen, AMOUNT, "2");
		assert_eq!(screen.shows(EITHER) + screen.shows(LAST_PAYOUT), 0);
		enter(&mut screen, PAYOUTS, "10");
		for amount in ["", "3"] {
			enter(&mut screen, AMOUNT, amount);
		}
		assert_eq!(payouts(&screen), "10");
		enter(&mut screen, COMPLETIONS, "30");
		enter(&mut screen, AMOUNT, "35");
		assert_eq!(payouts(&screen), "10");
		// A stored reward has its own number from the start.
		let mut screen = Screen::editing(paying(None, SOON));
		enter(&mut screen, COMPLETIONS, "25");
		for amount in ["", "3"] {
			enter(&mut screen, AMOUNT, amount);
		}
		assert_eq!(payouts(&screen), "20");
		// Without that one, as when it was taken away elsewhere, the next is new.
		for (most, starts) in [("25", "25"), ("", "10")] {
			let mut draft = paying(None, SOON);
			draft.schedule.as_mut().unwrap().max_wins_per_account = 15;
			let mut screen = Screen::editing(draft);
			assert_eq!(
				[PAYOUTS, WINS].map(|name| said(&screen, name)),
				["20", "15"]
			);
			screen.later(DraftInput {
				revision: Some(2),
				..ready()
			});
			enter(&mut screen, COMPLETIONS, most);
			enter(&mut screen, AMOUNT, "3");
			assert_eq!(
				[PAYOUTS, WINS].map(|name| said(&screen, name)),
				[starts, "1"]
			);
		}
	}

	#[test]
	fn a_reward_offers_to_stop_the_action_only_while_people_could_go_on_unpaid() {
		set_clock(at(NOW).timestamp_millis());
		for (closes, with, without) in [
			(None, EITHER, Some(PAYOUTS_END)),
			(Some(SOON), LAST_PAYOUT, None),
		] {
			let mut screen = Screen::editing(paying(closes, SOON));
			for (completions, payouts, goes_on) in [
				("", "20", true),
				(" ", " 20 ", true),
				("21", "20", true),
				("20", "20", false),
				("5", "20", false),
				("", "1", true),
				("", "2048", true),
				// Each of these has its own message once she saves.
				("", "", false),
				("", "0", false),
				("", "1.5", false),
				("", "2049", false),
				("0", "20", false),
				("many", "20", false),
			] {
				enter(&mut screen, COMPLETIONS, completions);
				enter(&mut screen, PAYOUTS, payouts);
				let says = if goes_on { Some(with) } else { without };
				let when = format!("{completions:?} {payouts:?} {closes:?}");
				assert_offers(&screen, says, &when);
			}
		}
	}

	#[test]
	fn the_end_of_payouts_counts_only_while_the_action_could_close_with_them() {
		set_clock(at(NOW).timestamp_millis());
		for (opens, closes, ends, goes_on) in [
			(None, None, SOON, true),
			(None, Some("2027-02-10T18:30:00.001Z"), SOON, true),
			(None, Some("2027-02-10T19:30:00+01:00"), SOON, false),
			(None, Some("2027-02-10T18:29:59Z"), SOON, false),
			// It would close as it opens, or before.
			(Some("2027-02-10T18:29:59Z"), None, SOON, true),
			(Some(SOON), None, SOON, false),
			(Some("2027-02-11T00:00:00Z"), None, SOON, false),
			(
				Some("2027-02-11T00:00:00Z"),
				Some("2027-03-01T00:00:00Z"),
				SOON,
				false,
			),
			// Over already, and a second before that.
			(None, None, NOW, false),
			(None, None, "2026-12-26T09:30:01Z", true),
		] {
			let mut draft = paying(closes, ends);
			let terms = draft.schedule.as_mut().unwrap();
			terms.opens_at = opens.map(str::to_owned);
			terms.max_verified_completions = Some(20);
			let when = format!("{opens:?} {closes:?} {ends}");
			let says = goes_on.then_some(PAYOUTS_END);
			assert_offers(&Screen::editing(draft), says, &when);
		}
	}

	#[test]
	fn a_date_that_cannot_be_read_has_only_its_own_message() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = Screen::editing(paying(None, SOON));
		enter(&mut screen, COMPLETIONS, "20");
		for (date, later) in [
			(CLOSES, "2027-03-01"),
			(OPENS, "2027-02-01"),
			(ENDS, "2027-02-10"),
		] {
			assert_offers(&screen, Some(PAYOUTS_END), date);
			for unread in ["", "0002-03-01", "2027-03-", "2027-02-30"] {
				dates::tests::enter(&mut screen, date, unread);
				assert_offers(&screen, None, &format!("{date} {unread:?}"));
			}
			dates::tests::enter(&mut screen, date, later);
		}
		assert_offers(&screen, Some(PAYOUTS_END), "all of them can be read");
	}

	#[test]
	fn one_press_on_a_new_action_settles_both_and_names_both() {
		const IN_A_MONTH: &str = "Tuesday 26 January 2027, 23:59 UTC, in 31 days";
		const SET: &str =
			"Most completions set to 10. Closing date set to 26 January 2027, 23:59 UTC.";
		set_clock(at(NOW).timestamp_millis());
		let mut screen = Screen::open(Route::NewAction);
		enter(&mut screen, AMOUNT, "2");
		assert_offers(&screen, Some(EITHER), "new");
		assert_eq!(screen.shows(SET), 0);

		screen.press(STOP);
		assert_offers(&screen, None, "after the press");
		assert_eq!(completions(&screen), "10");
		assert_eq!(chosen(&screen, CLOSES), [MONTH]);
		assert_eq!(chosen(&screen, ENDS), [AT_CLOSE]);
		assert_eq!(said(&screen, CLOSES), IN_A_MONTH);
		assert_eq!(said(&screen, ENDS), IN_A_MONTH);
		assert_eq!(screen.shows(SET), 1);

		// The date it names is another one where they are now.
		let _here = crate::zone::somewhere::set_zone("Africa/Lagos");
		screen.ui.pump();
		assert_eq!(screen.shows(SET), 0);
	}

	#[test]
	fn a_press_changes_and_names_only_what_applies() {
		set_clock(at(NOW).timestamp_millis());
		for (typed, closes, says, left, choices, set) in [
			(
				"",
				None,
				EITHER,
				"20",
				[OWN, AT_CLOSE],
				"Most completions set to 20. Closing date set to 10 February 2027, 18:30 UTC.",
			),
			(
				"30",
				Some("2027-02-01T00:00:00Z"),
				LAST_PAYOUT,
				"20",
				[OWN, OWN],
				"Most completions set to 20.",
			),
			(
				"5",
				None,
				PAYOUTS_END,
				"5",
				[OWN, AT_CLOSE],
				"Closing date set to 10 February 2027, 18:30 UTC.",
			),
			(
				"many",
				None,
				PAYOUTS_END,
				"many",
				[OWN, AT_CLOSE],
				"Closing date set to 10 February 2027, 18:30 UTC.",
			),
		] {
			let mut screen = Screen::editing(paying(closes, SOON));
			enter(&mut screen, COMPLETIONS, typed);
			assert_offers(&screen, Some(says), typed);
			let before = said(&screen, CLOSES);
			let ends = said(&screen, ENDS);

			screen.press(STOP);
			assert_offers(&screen, None, set);
			assert_eq!(completions(&screen), left, "{set}");
			let closing = if closes.is_some() { &before } else { &ends };
			assert_eq!(&said(&screen, CLOSES), closing, "{set}");
			assert_eq!(said(&screen, ENDS), ends, "{set}");
			let now = [CLOSES, ENDS].map(|date| chosen(&screen, date));
			assert_eq!(now, choices.map(|choice| vec![choice]), "{set}");
			assert_eq!(screen.shows(set), 1, "{set}");
			let lines = screen.ui.tree().matches(" set to ").count();
			assert_eq!(lines, set.matches(" set to ").count(), "{set}");
		}
	}

	#[test]
	fn a_second_press_before_the_page_is_drawn_changes_nothing_more() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = Screen::editing(paying(None, SOON));
		// The form's own values, and how often any of them was written.
		let writes = Arc::new(AtomicUsize::new(0));
		let _watching = screen.owner.with(|| {
			let (form, notice) = (Schedule::new("editor.river"), Notice::new("editor.river"));
			let writes = Arc::clone(&writes);
			ImmediateEffect::new(move || {
				let _ = (
					form.capacity.get(),
					form.closing(),
					form.ends(),
					notice.text(),
				);
				writes.fetch_add(1, Ordering::Relaxed);
			})
		});
		let written = || writes.load(Ordering::Relaxed);
		let press = |stop: &Widget| {
			let (surface, at) = (screen.ui.surface(), stop.frame);
			let target = surface
				.hit_test(at.x + at.width / 2.0, at.y + at.height / 2.0)
				.unwrap();
			surface.dispatch_event(target, &NativeEvent::Press);
			written()
		};
		let stop = screen.ui.find(&button(STOP)).unwrap();
		let before = written();
		let after = press(&stop);
		assert!(after > before);
		assert_eq!(press(&stop), after);

		screen.ui.pump();
		assert_offers(&screen, None, "after both presses");
		assert_eq!(completions(&screen), "20");
		let end = Some(at(SOON));
		assert_eq!(saved(&mut screen), [None, end, end]);
	}

	#[test]
	fn after_the_press_only_the_creator_changes_the_completions_again() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = Screen::editing(paying(Some(SOON), SOON));
		screen.press(STOP);
		saved(&mut screen);
		let terms = sent::<SaveAction>().draft.schedule.unwrap();
		assert_eq!(terms.max_verified_completions, Some(20));
		assert_eq!(terms.max_payouts, 20);

		for (payouts, says) in [("30", None), ("8", Some(LAST_PAYOUT)), ("20", None)] {
			enter(&mut screen, PAYOUTS, payouts);
			assert_eq!(completions(&screen), "20", "{payouts}");
			assert_offers(&screen, says, payouts);
		}
		enter(&mut screen, COMPLETIONS, "");
		assert_offers(&screen, Some(LAST_PAYOUT), "emptied");
	}

	#[test]
	fn the_action_closes_at_the_very_moment_payouts_end() {
		set_clock(at(NOW).timestamp_millis());
		for (closes, ends, choice) in [
			(None, "2027-01-26T23:59:00Z", MONTH),
			(None, SOON, OWN),
			(Some("2027-03-01T00:00:00Z"), SOON, OWN),
			// A saved date can be finer than the fields show.
			(None, "2027-02-10T18:30:59.999001Z", OWN),
			(None, "2027-02-10T18:30:00+03:00", OWN),
		] {
			let mut screen = Screen::editing(paying(closes, ends));
			let before = said(&screen, ENDS);
			screen.press(STOP);
			assert_eq!(said(&screen, CLOSES), before);
			assert_eq!(said(&screen, ENDS), before);
			assert_eq!(chosen(&screen, CLOSES), [choice], "{ends}");
			assert_eq!(chosen(&screen, ENDS), [AT_CLOSE], "{ends}");
			let end = Some(at(ends));
			assert_eq!(saved(&mut screen), [None, end, end]);

			// From now on there's one date to change.
			tap(&mut screen, CLOSES, WEEK);
			let week = Some(at("2027-01-02T23:59:00Z"));
			assert_eq!(saved(&mut screen), [None, week, week]);
		}

		// A date that was just typed, with a time of its own.
		let mut screen = Screen::editing(paying(None, SOON));
		dates::tests::enter(&mut screen, ENDS, "2027-02-11");
		dates::tests::enter_time(&mut screen, ENDS, "07:05");
		screen.press(STOP);
		let end = Some(at("2027-02-11T07:05:00Z"));
		assert_eq!(saved(&mut screen), [None, end, end]);
	}

	#[test]
	fn the_offer_comes_back_once_a_date_moves() {
		set_clock(at(NOW).timestamp_millis());
		for (date, choice, says) in [
			// Payouts follow the closing date, until there is none to follow.
			(CLOSES, MONTH, None),
			(CLOSES, NO_END, Some(PAYOUTS_END)),
			(ENDS, WEEK, Some(PAYOUTS_END)),
		] {
			let mut screen = Screen::editing(paying(None, SOON));
			screen.press(STOP);
			tap(&mut screen, date, choice);
			assert_offers(&screen, says, &format!("{date} {choice}"));
		}
	}

	#[test]
	fn what_the_press_set_is_said_until_any_of_it_changes() {
		const COUNT: &str = "Most completions set to 20.";
		const DATE: &str = "Closing date set to 10 February 2027, 18:30 UTC.";
		const BOTH: &str =
			"Most completions set to 20. Closing date set to 10 February 2027, 18:30 UTC.";
		set_clock(at(NOW).timestamp_millis());
		for (typed, closes, set) in [
			("", None, BOTH),
			("", Some(SOON), COUNT),
			("20", None, DATE),
		] {
			for (date, to) in [
				(None, "25"),
				(None, ""),
				(None, "many"),
				(Some(NO_END), ""),
				(Some(WEEK), ""),
				(Some(OWN), "2027-02-11"),
				(Some(OWN), ""),
			] {
				let when = format!("{set} {date:?} {to:?}");
				let mut screen = Screen::editing(paying(closes, SOON));
				enter(&mut screen, COMPLETIONS, typed);
				screen.press(STOP);
				assert_eq!(screen.shows(set), 1, "{when}");

				// None of these changes what it speaks of.
				screen.type_title("Film the river");
				enter(&mut screen, AMOUNT, "3");
				enter(&mut screen, PAYOUTS, "30");
				enter(&mut screen, COMPLETIONS, " 20");
				tap(&mut screen, ENDS, WEEK);
				tap(&mut screen, CLOSES, OWN);
				assert_eq!(screen.shows(set), 1, "{when}");

				match date {
					None => enter(&mut screen, COMPLETIONS, to),
					Some(OWN) => dates::tests::enter(&mut screen, CLOSES, to),
					Some(choice) => tap(&mut screen, CLOSES, choice),
				}
				let spoken_of = set == BOTH || (set == COUNT) == date.is_none();
				assert_eq!(screen.shows(set), usize::from(!spoken_of), "{when}");
				assert_eq!(screen.ui.tree().contains(" set to "), !spoken_of, "{when}");
				if spoken_of {
					// It was read out once, and filling it in by hand isn't the press.
					enter(&mut screen, COMPLETIONS, "20");
					dates::tests::enter(&mut screen, CLOSES, "2027-02-10");
					dates::tests::enter_time(&mut screen, CLOSES, "18:30");
					assert!(!screen.ui.tree().contains(" set to "), "{when} and back");
				}
			}
		}
	}

	#[test]
	fn focus_goes_to_the_dates_above_when_the_button_leaves() {
		set_clock(at(NOW).timestamp_millis());
		for (typed, closes, says) in [
			("", None, EITHER),
			("", Some(SOON), LAST_PAYOUT),
			("20", None, PAYOUTS_END),
		] {
			let mut screen = Screen::editing(paying(closes, SOON));
			enter(&mut screen, COMPLETIONS, typed);
			let focus = |screen: &Screen| group(screen, ENDS).props.focus_request;
			assert_offers(&screen, Some(says), typed);
			assert_eq!(focus(&screen), None, "{says}");
			screen.press(STOP);
			let asked = focus(&screen);
			assert!(asked.is_some(), "{says}");

			// It moves once, not again when the offer comes back.
			enter(&mut screen, COMPLETIONS, "");
			assert_offers(&screen, Some(LAST_PAYOUT), "emptied");
			assert_eq!(focus(&screen), asked, "{says}");
		}

		// That date can be the first problem, which leads there as well. The latest
		// request counts.
		let mut screen = Screen::editing(paying(None, SOON));
		screen.owner.with(|| {
			let problems = Problems::new("editor.river");
			problems.refuse(vec![Problem::new(Spot::Ends, Issue::EndsBeforeOpening)]);
			problems.focus();
		});
		screen.ui.pump();
		let focus = |screen: &Screen| group(screen, ENDS).props.focus_request;
		let refused = focus(&screen);
		assert!(refused.is_some());
		screen.press(STOP);
		assert!(focus(&screen) > refused);
	}

	#[test]
	fn without_a_reward_or_with_fixed_terms_there_is_nothing_to_offer() {
		let mut screen = Screen::open(Route::NewAction);
		assert_offers(&screen, None, "no reward");
		enter(&mut screen, AMOUNT, "2");
		assert_offers(&screen, Some(EITHER), "a reward");
		enter(&mut screen, AMOUNT, " ");
		assert_offers(&screen, None, "no reward any more");

		for (status, funding) in [
			(DraftStatus::Draft, DraftFunding::AwaitingFunding),
			(DraftStatus::Draft, DraftFunding::Locked),
			(DraftStatus::Live, DraftFunding::Locked),
			(DraftStatus::Paused, DraftFunding::Locked),
			(DraftStatus::Completed, DraftFunding::Ended),
		] {
			let screen = Screen::editing(DraftInput {
				status,
				..rewarded(funding)
			});
			assert_eq!(completions(&screen), "");
			assert_offers(&screen, None, &format!("{status:?} {funding:?}"));
		}
		let open = Screen::editing(rewarded(DraftFunding::Editable));
		assert_offers(&open, Some(EITHER), "the same terms, not fixed");
	}

	#[test]
	fn a_draft_without_a_reward_starts_its_next_one_anew() {
		leptoskit::reactive::Owner::new().with(|| {
			let editor = Schedule::new("test");
			let mut terms = editor.terms("2.5", true).unwrap();
			terms.max_payouts = 20;
			terms.max_wins_per_account = 5;
			terms.refund_delay_days = 30;
			let day = std::time::Duration::from_secs(86_400);
			let in_days = |days| (availability::now() + day * days).to_rfc3339();
			terms.expires_at = Some(in_days(9));
			for closes_at in [None, Some(in_days(5))] {
				editor.load("2.5".to_owned(), terms.clone());
				assert_eq!(editor.terms("2.5", true), Ok(terms.clone()));
				let without = DraftSchedule {
					closes_at,
					..DraftSchedule::default()
				};
				let new = Schedule::new("new");
				new.closes.load(without.closes_at.as_deref());
				editor.load(String::new(), without);
				assert_eq!(editor.terms("2.5", true), new.terms("2.5", true));
			}
		});
	}

	#[test]
	fn loaded_terms_are_fundable_only_until_the_form_changes() {
		leptoskit::reactive::Owner::new().with(|| {
			let editor = Schedule::new("test");
			let mut terms = editor.terms("2.5", true).unwrap();
			terms.recurrence = DraftRecurrence::Daily;
			terms.time_zone = "Europe/London".to_owned();
			terms.max_verified_completions = Some(20);
			terms.max_wins_per_account = 5;
			editor.load("2.5".to_owned(), terms.clone());
			assert_eq!(editor.terms("2.5", true), Ok(terms.clone()));
			assert!(editor.can_fund("2.5"));
			assert!(!editor.can_fund("3"));
			editor.payouts.set("4".to_owned());
			assert_eq!(
				editor.terms("2.5", true),
				Err(vec![Problem::new(Spot::Wins, Issue::Wins { most: 4 })])
			);
			editor.payouts.set("6".to_owned());
			assert!(!editor.can_fund("2.5"));
			terms.funding = DraftFunding::Locked;
			editor.load("2.5".to_owned(), terms);
			assert!(editor.locked());
			assert!(!editor.can_fund("2.5"));
		});
	}

	#[test]
	fn the_limits_people_read_are_the_ones_that_count() {
		let l10n = crate::l10n::L10n::new(&[]);
		for (says, limit) in [
			(
				l10n.editor_reward_amount_too_large(),
				format!(
					"at most {} USDC",
					RewardTermsDraft::MAX_AMOUNT_PER_PAYOUT_ATOMS / 1_000_000
				),
			),
			(
				l10n.editor_reward_max_payouts_invalid(),
				format!("1 and {MAX_PAYOUTS} payouts"),
			),
			(
				l10n.editor_refund_range(),
				format!(
					"{} to {} days",
					RewardTermsDraft::MIN_REFUND_DELAY_DAYS,
					RewardTermsDraft::MAX_REFUND_DELAY_DAYS
				),
			),
		] {
			assert!(says.replace(',', "").contains(&limit), "{says} {limit}");
		}
	}

	#[test]
	fn the_terms_report_everything_wrong_with_them_in_page_order() {
		leptoskit::reactive::Owner::new().with(|| {
			let editor = Schedule::new("test");
			let found = |amount: &str| {
				editor
					.terms(amount, true)
					.err()
					.unwrap_or_default()
					.into_iter()
					.map(|problem| (problem.spot, problem.issue))
					.collect::<Vec<_>>()
			};
			let ends_in = |seconds: u64| {
				let at = i64::try_from(now_ms() / 1000 + seconds).unwrap();
				let at = Timestamp::from_timestamp(at, 0).unwrap();
				editor
					.expiry
					.set(&at.format("%Y-%m-%d %H:%M:%S").to_string());
			};
			assert_eq!(found(""), []);
			assert_eq!(found("2.5"), []);

			editor.recurrence.set(DraftRecurrence::Daily);
			editor.zone.set(Some("x".repeat(65)));
			editor.opens.set("soon");
			editor.closes.set("2030-02-30");
			editor.capacity.set("0".into());
			editor.payouts.set("2049".into());
			editor.wins.set("366".into());
			editor.expiry.set(" ");
			editor.delay.set("2".into());
			let timing = [
				(Spot::TimeZone, Issue::TimeZone),
				(Spot::Opens, Issue::Date),
				(Spot::Closes, Issue::Date),
				(Spot::Capacity, Issue::WholeNumber),
			];
			// Without a reward, its terms aren't asked for.
			assert_eq!(found(" "), timing);
			let reward = [
				(Spot::Amount, Issue::Amount),
				(Spot::Payouts, Issue::Payouts),
				(Spot::Wins, Issue::Wins { most: 365 }),
				(Spot::Ends, Issue::Empty),
				(Spot::Refund, Issue::Refund),
			];
			assert_eq!(found("two"), [&timing[..], &reward[..]].concat());

			editor.zone.set(Some("UTC".into()));
			editor.opens.set("2030-06-12");
			editor.closes.set("2030-06-11");
			editor.capacity.set(String::new());
			editor.payouts.set("2048".into());
			editor.wins.set("365".into());
			ends_in(60);
			assert_eq!(
				editor.terms("1", false).unwrap_err().len(),
				2,
				"a saved reward can be funded in its last hour"
			);
			assert_eq!(
				found("1000000.1"),
				[
					(Spot::Closes, Issue::ClosesFirst),
					(Spot::Amount, Issue::AmountTooLarge),
					(Spot::Ends, Issue::EndsTooSoon),
					(Spot::Refund, Issue::Refund),
				]
			);
			editor.closes.set("");
			editor.delay.set("30".into());
			ends_in(366 * 86_400);
			assert_eq!(found("1000000"), [(Spot::Ends, Issue::EndsTooLate)]);
			ends_in(364 * 86_400);
			assert_eq!(found("1000000"), [(Spot::Ends, Issue::EndsBeforeOpening)]);
			editor.opens.set("");
			assert_eq!(found("1000000"), []);
		});
	}

	#[test]
	fn an_ai_draft_sets_how_often_and_nothing_else() {
		leptoskit::reactive::Owner::new().with(|| {
			let editor = Schedule::new("drafted");
			editor.capacity.set("20".to_owned());
			editor.payouts.set("6".to_owned());
			let before = editor.terms("2.5", true).unwrap();
			let daily = DraftSchedule {
				recurrence: DraftRecurrence::Daily,
				time_zone: "Africa/Lagos".to_owned(),
				..DraftSchedule::default()
			};
			editor.suggest(Some(daily.clone()));
			assert_eq!(
				editor.terms("2.5", true),
				Ok(DraftSchedule {
					recurrence: DraftRecurrence::Daily,
					time_zone: "Africa/Lagos".to_owned(),
					..before.clone()
				})
			);
			// The dates are the creator's own, and are held to the same rule.
			editor.opens.set("2030-06-12");
			editor.suggest(Some(daily.clone()));
			assert_eq!(
				editor.terms("2.5", true),
				Err(vec![Problem::new(Spot::Ends, Issue::EndsBeforeOpening)])
			);
			editor.opens.set("");

			// The next idea happens once, so nothing of the daily one is left.
			editor.suggest(None);
			assert_eq!(editor.terms("2.5", true), Ok(before));

			// A funded reward fixes the terms, so a draft can't change them.
			editor.funding.set(DraftFunding::Locked);
			editor.suggest(Some(daily));
			assert_eq!(editor.recurrence.get(), DraftRecurrence::Once);
		});
	}

	#[test]
	fn limits_reject_partial_and_out_of_range_numbers() {
		for invalid in ["", "-1", "0", "1.5", "3", "9223372036854775808"] {
			assert_eq!(positive(invalid, 2), None);
		}
		assert_eq!(positive(" 2 ", 2), Some(2));
	}
}
