//! Creator timing and payout fields. Keep partial text while typing, then
//! send complete instants and integers when the creator saves.

use leptoskit::prelude::Element;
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

use super::budget;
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
	opens: RwSignal<String>,
	closes: RwSignal<String>,
	capacity: RwSignal<String>,
	payouts: RwSignal<String>,
	wins: RwSignal<String>,
	expiry: RwSignal<String>,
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
			opens: remember(&format!("{key}.opens"), String::new),
			closes: remember(&format!("{key}.closes"), String::new),
			capacity: remember(&format!("{key}.capacity"), String::new),
			payouts: remember(&format!("{key}.payouts"), || {
				defaults.max_payouts.to_string()
			}),
			wins: remember(&format!("{key}.wins"), || {
				defaults.max_wins_per_account.to_string()
			}),
			expiry: remember(&format!("{key}.expiry"), || {
				i64::try_from(now_ms() / 1000 + 30 * 86_400)
					.ok()
					.and_then(|seconds| Timestamp::from_timestamp(seconds, 0))
					.map(|date| date.format("%Y-%m-%d").to_string())
					.unwrap_or_default()
			}),
			delay: remember(&format!("{key}.delay"), || "7".to_owned()),
			funding: remember(&format!("{key}.funding"), DraftFunding::default),
			pending: remember(&format!("{key}.funding_pending"), || false),
			saved: remember(&format!("{key}.saved_schedule"), || None),
		}
	}

	pub fn load(self, amount: String, schedule: DraftSchedule) {
		self.recurrence.set(schedule.recurrence);
		self.zone.set(schedule.time_zone.clone());
		self.opens.set(display(schedule.opens_at.as_deref()));
		self.closes.set(display(schedule.closes_at.as_deref()));
		self.capacity.set(
			schedule
				.max_verified_completions
				.map(|n| n.to_string())
				.unwrap_or_default(),
		);
		if !amount.is_empty() {
			self.payouts.set(schedule.max_payouts.to_string());
			self.wins.set(schedule.max_wins_per_account.to_string());
			self.expiry.set(display(schedule.expires_at.as_deref()));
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

	/// Whether the reward would be over already, so that nobody can fund it.
	pub fn has_ended(self) -> bool {
		date(&self.expiry.get(), true).is_ok_and(|end| {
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
		let opens = date(&self.opens.get(), false);
		let closes = date(&self.closes.get(), true);
		if opens.is_err() {
			wrong(Spot::Opens, Issue::Date);
		}
		if closes.is_err() {
			wrong(Spot::Closes, Issue::Date);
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
			let expiry = date(&self.expiry.get(), true);
			terms.expires_at = expiry.ok().flatten().map(|at| at.to_rfc3339());
			let issue = match expiry {
				Err(()) => Some(Issue::Date),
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
				.with(chrome::Muted(l10n.editor_schedule_dates()))
				.with(self.field(Spot::Opens, self.opens, problems))
				.with(self.field(Spot::Closes, self.closes, problems))
				.with(self.field(Spot::Capacity, self.capacity, problems)),
		)
	}

	/// The terms of a reward of `amount`, and what it costs in total.
	pub fn reward(self, amount: &str, problems: Problems) -> Element {
		let l10n = use_l10n();
		View()
			.class(theme::STACK)
			.child(self.field(Spot::Payouts, self.payouts, problems))
			.child(budget::line(amount, self.payouts()))
			.child(self.field(Spot::Wins, self.wins, problems))
			.child(self.field(Spot::Ends, self.expiry, problems))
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

// Do not round an imported instant just because the creator edited another field.
fn display(text: Option<&str>) -> String {
	let Some(text) = text else {
		return String::new();
	};
	text.parse::<Timestamp>().map_or_else(
		|_| text.to_owned(),
		|date| date.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
	)
}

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
	time.parse().map(Some).map_err(|_| ())
}

#[cfg(test)]
mod tests {
	use super::*;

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
					.set(at.format("%Y-%m-%d %H:%M:%S").to_string());
			};
			assert_eq!(found(""), []);
			assert_eq!(found("2.5"), []);

			editor.zone.set("x".repeat(65));
			editor.opens.set("soon".into());
			editor.closes.set("2030-02-30".into());
			editor.capacity.set("0".into());
			editor.payouts.set("2049".into());
			editor.wins.set("366".into());
			editor.expiry.set(" ".into());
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
			editor.opens.set("2030-06-12".into());
			editor.closes.set("2030-06-11".into());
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
			editor.closes.set(String::new());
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
	fn date_fields_allow_clearing_and_keep_exact_instants() {
		assert_eq!(date("", false), Ok(None));
		assert_eq!(date("2030-06-12", false), date("2030-06-12 00:00", false));
		assert_eq!(date("2030-06-12", true), date("2030-06-12 23:59", false));
		let instant = "2030-06-12T18:12:34.567891+03:00";
		assert_eq!(
			date(&display(Some(instant)), false),
			Ok(Some(instant.parse().unwrap()))
		);
		assert!(date("2030-02-30", false).is_err());
		assert!(date("2030-12-01 25:00", true).is_err());
	}

	#[test]
	fn limits_reject_partial_and_out_of_range_numbers() {
		for invalid in ["", "-1", "0", "1.5", "3", "9223372036854775808"] {
			assert_eq!(positive(invalid, 2), None);
		}
		assert_eq!(positive(" 2 ", 2), Some(2));
	}
}
