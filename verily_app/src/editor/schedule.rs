//! Creator timing and payout fields. Keep partial text while typing, then
//! send complete instants and integers when the creator saves.

pub(super) mod dates;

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
use super::budget;
use super::notice::Notice;
use super::problems::Issue;
use super::problems::Problem;
use super::problems::Problems;
use super::problems::Spot;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::state::remember;
use crate::theme;

/// The most times one reward can be paid.
const MAX_PAYOUTS: i64 = RewardTermsDraft::MAX_PAYOUTS as i64;
/// The most times one person can win it.
const MAX_WINS: i64 = RewardTermsDraft::MAX_WINS_PER_ACCOUNT;

#[derive(Clone, Copy)]
pub(super) struct Schedule {
	recurrence: RwSignal<DraftRecurrence>,
	zone: RwSignal<String>,
	opens: Date,
	closes: Date,
	capacity: RwSignal<String>,
	payouts: RwSignal<String>,
	wins: RwSignal<String>,
	expiry: Date,
	delay: RwSignal<String>,
	pub funding: RwSignal<DraftFunding>,
	pub pending: RwSignal<bool>,
	pub saved: RwSignal<Option<(String, DraftSchedule)>>,
}

impl Schedule {
	pub fn new(key: &str) -> Self {
		let defaults = DraftSchedule::default();
		Self {
			recurrence: remember(&format!("{key}.recurrence"), || defaults.recurrence),
			zone: remember(&format!("{key}.zone"), || defaults.time_zone),
			opens: Date::new(Spot::Opens, &format!("{key}.opens")),
			closes: Date::new(Spot::Closes, &format!("{key}.closes")),
			capacity: remember(&format!("{key}.capacity"), String::new),
			payouts: remember(&format!("{key}.payouts"), || {
				defaults.max_payouts.to_string()
			}),
			wins: remember(&format!("{key}.wins"), || {
				defaults.max_wins_per_account.to_string()
			}),
			expiry: Date::at_close(Spot::Ends, &format!("{key}.expiry")),
			delay: remember(&format!("{key}.delay"), || "7".to_owned()),
			funding: remember(&format!("{key}.funding"), DraftFunding::default),
			pending: remember(&format!("{key}.funding_pending"), || false),
			saved: remember(&format!("{key}.saved_schedule"), || None),
		}
	}

	pub fn load(self, amount: String, schedule: DraftSchedule) {
		self.recurrence.set(schedule.recurrence);
		self.zone.set(schedule.time_zone.clone());
		self.opens.load(schedule.opens_at.as_deref());
		self.closes.load(schedule.closes_at.as_deref());
		self.capacity.set(
			schedule
				.max_verified_completions
				.map(|n| n.to_string())
				.unwrap_or_default(),
		);
		if !amount.is_empty() {
			self.payouts.set(schedule.max_payouts.to_string());
			self.wins.set(schedule.max_wins_per_account.to_string());
			self.expiry.load(schedule.expires_at.as_deref());
			if self.ends().is_ok_and(|end| end == self.closing()) {
				self.expiry.follow_close();
			}
			self.delay.set(schedule.refund_delay_days.to_string());
		}
		self.funding.set(schedule.funding);
		self.saved.set(Some((amount, schedule)));
	}

	/// Takes over how often an AI draft says the action happens. A draft without
	/// a schedule happens once. It never says when the action opens or what it
	/// pays, so those stay as the creator left them.
	pub fn suggest(self, drafted: Option<DraftSchedule>) {
		if self.locked() {
			return;
		}
		match drafted {
			Some(daily) if daily.recurrence == DraftRecurrence::Daily => {
				self.zone.set(daily.time_zone);
				self.recurrence.set(DraftRecurrence::Daily);
			}
			_ => self.once(),
		}
	}

	/// Discards an unfinished zone, because choosing once hides the field.
	fn once(self) {
		if self.recurrence.get() != DraftRecurrence::Once {
			self.zone.set(
				self.saved
					.get()
					.map_or_else(|| "UTC".to_owned(), |(_, saved)| saved.time_zone),
			);
			self.recurrence.set(DraftRecurrence::Once);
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
		self.ends().is_ok_and(|end| {
			end.is_some_and(|end| u64::try_from(end.timestamp_millis()).unwrap_or(0) <= now_ms())
		})
	}

	pub fn can_fund(self, amount: &str) -> bool {
		!self.pending.get()
			&& !self.funding.get().was_funded()
			&& !self.has_ended()
			&& self.saved.get().is_some_and(|(saved, terms)| {
				!saved.is_empty()
					&& amount == saved
					&& self.terms(amount, false).as_ref() == Ok(&terms)
			})
	}

	/// The terms for a reward of `amount`, or for none while that's blank.
	/// Otherwise everything wrong with them, in the order the form asks.
	///
	/// Only `saving` needs a full hour before the reward ends. A previously
	/// saved pool can still be funded during its final hour.
	pub fn terms(self, amount: &str, saving: bool) -> Result<DraftSchedule, Vec<Problem>> {
		let mut found = Vec::new();
		let mut wrong = |spot, issue| found.push(Problem::new(spot, issue));
		let mut terms = DraftSchedule {
			recurrence: self.recurrence.get(),
			time_zone: self.zone.get().trim().to_owned(),
			funding: self.funding.get(),
			..DraftSchedule::default()
		};
		if terms.time_zone.is_empty() {
			wrong(Spot::TimeZone, Issue::Empty);
		} else if terms.time_zone.len() > 64 {
			wrong(Spot::TimeZone, Issue::TimeZone);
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
		if opens.zip(closes).is_some_and(|(start, end)| end <= start) {
			wrong(Spot::Closes, Issue::ClosesFirst);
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
		if !amount.trim().is_empty() {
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
				Ok(Some(expiry)) if saving => too_near_or_far(expiry),
				Ok(Some(_)) => None,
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

	fn payouts(self) -> Option<i64> {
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
					match value {
						DraftRecurrence::Once => {
							self.once();
							problems.clear(Spot::TimeZone);
						}
						DraftRecurrence::Daily => self.recurrence.set(value),
					}
				})
				.build()
		};
		chrome::Card(
			300,
			Fragment::new()
				.with(super::section(4, l10n.editor_timing_heading(), 299))
				.with(
					View()
						.class(theme::ROW)
						.enabled(!self.locked())
						.child(choice(DraftRecurrence::Once, l10n.editor_once(), 301))
						.child(choice(DraftRecurrence::Daily, l10n.editor_daily(), 302)),
				)
				.with((self.recurrence.get() == DraftRecurrence::Daily).then(|| {
					View()
						.class(theme::STACK)
						.child(self.field(Spot::TimeZone, self.zone, problems))
						.child(chrome::Muted(l10n.editor_time_zone_help()))
				}))
				.with(self.opens.field(None, self.locked(), problems))
				.with(self.closes.field(None, self.locked(), problems))
				.with(self.field(Spot::Capacity, self.capacity, problems)),
		)
	}

	/// The terms of a reward of `amount`, and what it costs in total. The
	/// `notice` by the form's buttons says what a tap here changed elsewhere.
	pub fn reward(self, amount: &str, notice: Notice, problems: Problems) -> Element {
		let l10n = use_l10n();
		// Focus goes to the total when the button under it leaves.
		let total = FocusRequest::new();
		let unpaid = self.unpaid_after().map(|payouts| {
			let stop = move || {
				// A press can come before the frame that takes this away.
				if self.locked() {
					return;
				}
				self.capacity.set(payouts.to_string());
				problems.clear(Spot::Capacity);
				notice.set_while(l10n.editor_completions_set(payouts), move || {
					positive(&self.capacity.get(), i64::MAX) == Some(payouts)
				});
				total.request();
			};
			View()
				.class(theme::STACK)
				.child(chrome::Body(l10n.editor_reward_unpaid()))
				.child(
					chrome::Quiet::builder()
						.label(l10n.editor_reward_stop_after(payouts))
						.on_press(stop)
						.build(),
				)
		});
		View()
			.class(theme::STACK)
			.child(self.field(Spot::Payouts, self.payouts, problems))
			.child(budget::line(amount, self.payouts()).focus_on(total))
			.children(unpaid)
			.child(self.field(Spot::Wins, self.wins, problems))
			.child(self.expiry.field(self.closing(), self.locked(), problems))
			.child(self.field(Spot::Refund, self.delay, problems))
			.child(chrome::Muted(l10n.editor_refund_range()))
	}

	fn field(self, spot: Spot, value: RwSignal<String>, problems: Problems) -> Element {
		problems.field(spot, value.get(), self.locked(), move |next| {
			value.set(next.to_owned());
		})
	}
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

fn positive(text: &str, max: i64) -> Option<i64> {
	text.trim()
		.parse::<i64>()
		.ok()
		.filter(|value| (1..=max).contains(value))
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use leptoskit::native::Role;
	use leptoskit_testing::Finder;
	use verily_api::{DraftInput, DraftSaved, DraftStatus};

	use super::*;
	use crate::Route;
	use crate::editor::problems::tests::ready;
	use crate::editor::status::tests::{SAVE, Screen, rewarded, sent, server_answers};
	use crate::ops::SaveAction;

	const COMPLETIONS: &str = "Most completions (optional)";
	const PAYOUTS: &str = "Number of payouts";
	const AMOUNT: &str = "Per completion (USDC)";
	const UNPAID: &str = "After the last payout, people can still do this, but they won't be paid.";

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

	/// The form says what happens after the last payout and has `button` to
	/// stop there, or says nothing about it.
	fn assert_offers(screen: &Screen, button: Option<&str>, when: &str) {
		assert_eq!(
			screen.shows(UNPAID),
			usize::from(button.is_some()),
			"{when}"
		);
		assert_eq!(
			screen.ui.tree().contains("Stop after"),
			button.is_some(),
			"{when}"
		);
		if let Some(button) = button {
			assert_eq!(screen.buttons(&[button]), [1], "{when}");
		}
	}

	#[test]
	fn a_reward_offers_to_stop_the_action_only_while_people_could_go_on_unpaid() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		for (completions, payouts, button) in [
			("", "20", Some("Stop after 20 completions")),
			(" ", " 20 ", Some("Stop after 20 completions")),
			("21", "20", Some("Stop after 20 completions")),
			("20", "20", None),
			("5", "20", None),
			("", "1", Some("Stop after 1 completion")),
			("", "2048", Some("Stop after 2048 completions")),
			// Each of these has its own message once she saves.
			("", "", None),
			("", "0", None),
			("", "1.5", None),
			("", "2049", None),
			("0", "20", None),
			("many", "20", None),
		] {
			enter(&mut screen, COMPLETIONS, completions);
			enter(&mut screen, PAYOUTS, payouts);
			assert_offers(&screen, button, &format!("{completions:?} {payouts:?}"));
		}
	}

	#[test]
	fn one_tap_stops_the_action_and_only_the_creator_changes_that_again() {
		let ends = crate::availability::now() + Duration::from_secs(30 * 86_400);
		let mut screen = Screen::editing(DraftInput {
			reward_amount: "2".into(),
			schedule: Some(DraftSchedule {
				max_payouts: 20,
				expires_at: Some(ends.to_rfc3339()),
				..DraftSchedule::default()
			}),
			..ready()
		});
		let total = Finder::text("You lock 40 USDC in escrow");
		let focus = |screen: &Screen| screen.ui.find(&total).unwrap().props.focus_request;
		assert_eq!(focus(&screen), None);

		screen.press("Stop after 20 completions");
		assert_eq!(completions(&screen), "20");
		assert_offers(&screen, None, "after the tap");
		// The button had the focus, and the field can be out of sight.
		assert!(focus(&screen).is_some());
		assert_eq!(screen.shows("Most completions set to 20."), 1);

		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 1,
		}));
		screen.press(SAVE);
		screen.settle();
		let terms = sent::<SaveAction>().draft.schedule.unwrap();
		assert_eq!(terms.max_verified_completions, Some(20));
		assert_eq!(terms.max_payouts, 20);

		for (payouts, button) in [
			("30", None),
			("8", Some("Stop after 8 completions")),
			("20", None),
		] {
			enter(&mut screen, PAYOUTS, payouts);
			assert_eq!(completions(&screen), "20", "{payouts}");
			assert_offers(&screen, button, payouts);
		}
		enter(&mut screen, COMPLETIONS, "");
		assert_offers(&screen, Some("Stop after 20 completions"), "emptied");
	}

	#[test]
	fn what_the_tap_set_is_said_until_that_field_holds_something_else() {
		const SET: &str = "Most completions set to 20.";
		for other in ["25", "", "many"] {
			let mut screen = Screen::editing(DraftInput {
				schedule: Some(DraftSchedule {
					max_payouts: 20,
					..rewarded(DraftFunding::Editable).schedule.unwrap()
				}),
				..rewarded(DraftFunding::Editable)
			});
			assert_eq!(screen.shows(SET), 0);
			screen.press("Stop after 20 completions");
			assert_eq!(screen.shows(SET), 1);

			screen.type_title("Film the river");
			enter(&mut screen, PAYOUTS, "30");
			enter(&mut screen, AMOUNT, "3");
			enter(&mut screen, COMPLETIONS, " 20");
			assert_eq!(screen.shows(SET), 1, "it still holds 20");

			enter(&mut screen, COMPLETIONS, other);
			assert_eq!(screen.shows(SET), 0, "{other:?}");
			// It was read out once, and typing the number isn't the tap.
			enter(&mut screen, COMPLETIONS, "20");
			assert_eq!(screen.shows(SET), 0, "{other:?} and back");
		}
	}

	#[test]
	fn without_a_reward_or_with_fixed_terms_there_is_nothing_to_offer() {
		let mut screen = Screen::open(Route::NewAction);
		assert_offers(&screen, None, "no reward");
		enter(&mut screen, AMOUNT, "2");
		assert_offers(&screen, Some("Stop after 10 completions"), "a reward");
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

			editor.zone.set("x".repeat(65));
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

			editor.zone.set("UTC".into());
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
