//! Creator timing and payout fields. Keep partial text while typing, then
//! send complete instants and integers when the creator saves.

use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::now_ms;
use verily_api::DraftFunding;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_shared::Timestamp;

use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::state::remember;
use crate::theme;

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

	pub fn locked(self) -> bool {
		self.pending.get() || self.funding.get() != DraftFunding::Editable
	}

	pub fn can_fund(self, amount: &str, l10n: &L10n) -> bool {
		!self.pending.get()
			&& self.funding.get() != DraftFunding::Locked
			&& self.saved.get().is_some_and(|(saved, terms)| {
				!saved.is_empty()
					&& amount == saved
					&& self.input(true, l10n).as_ref() == Ok(&terms)
			})
	}

	pub fn for_save(self, rewarded: bool, l10n: &L10n) -> Result<DraftSchedule, String> {
		let input = self.input(rewarded, l10n)?;
		// Only new saves require a full hour. A previously saved pool can
		// still be funded during its final hour.
		if let Some(expiry) = &input.expires_at {
			let expiry = expiry
				.parse::<Timestamp>()
				.map_err(|_| l10n.editor_schedule_dates().to_owned())?;
			let remaining = expiry
				.timestamp_millis()
				.saturating_sub(i64::try_from(now_ms()).unwrap_or(i64::MAX));
			if remaining < 3_600_000 {
				return Err(l10n.editor_reward_end_too_soon().to_owned());
			}
			if remaining > 365 * 86_400_000_i64 {
				return Err(l10n.editor_reward_end_too_late().to_owned());
			}
		}
		Ok(input)
	}

	/// The terms as typed, without asking whether there is still time to save them.
	pub fn input(self, rewarded: bool, l10n: &L10n) -> Result<DraftSchedule, String> {
		let date_error = || l10n.editor_schedule_dates().to_owned();
		let opens = date(&self.opens.get(), false).map_err(|()| date_error())?;
		let closes = date(&self.closes.get(), true).map_err(|()| date_error())?;
		if opens.zip(closes).is_some_and(|(start, end)| end <= start) {
			return Err(l10n.editor_closes_before_opens().to_owned());
		}
		let capacity = self.capacity.get();
		let max_verified_completions = if capacity.trim().is_empty() {
			None
		} else {
			Some(
				positive(&capacity, i64::MAX)
					.ok_or_else(|| l10n.editor_whole_number_invalid().to_owned())?,
			)
		};
		let mut schedule = DraftSchedule {
			recurrence: self.recurrence.get(),
			time_zone: self.zone.get().trim().to_owned(),
			max_verified_completions,
			opens_at: opens.map(|d| d.to_rfc3339()),
			closes_at: closes.map(|d| d.to_rfc3339()),
			funding: self.funding.get(),
			..DraftSchedule::default()
		};
		if schedule.time_zone.is_empty() || schedule.time_zone.len() > 64 {
			return Err(l10n.editor_time_zone_help().to_owned());
		}
		if rewarded {
			schedule.max_payouts = positive(&self.payouts.get(), 2048)
				.ok_or_else(|| l10n.editor_reward_max_payouts_invalid().to_owned())?;
			let cap = schedule.max_payouts.min(365);
			schedule.max_wins_per_account = positive(&self.wins.get(), cap)
				.ok_or_else(|| l10n.editor_reward_max_wins_invalid(cap))?;
			schedule.refund_delay_days = positive(&self.delay.get(), 30)
				.filter(|days| *days >= 3)
				.ok_or_else(|| l10n.editor_refund_range().to_owned())?;
			let expiry = date(&self.expiry.get(), true)
				.map_err(|()| date_error())?
				.ok_or_else(date_error)?;
			schedule.expires_at = Some(expiry.to_rfc3339());
		}
		Ok(schedule)
	}

	pub fn timing(self) -> Element {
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
						DraftRecurrence::Once => self.once(),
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
						.child(self.field(l10n.editor_time_zone_label(), self.zone, 303))
						.child(chrome::Muted(l10n.editor_time_zone_help()))
				}))
				.with(chrome::Muted(l10n.editor_schedule_dates()))
				.with(self.field(l10n.editor_opens_label(), self.opens, 304))
				.with(self.field(l10n.editor_closes_label(), self.closes, 305))
				.with(self.field(l10n.editor_max_completions_label(), self.capacity, 306)),
		)
	}

	pub fn reward(self) -> Element {
		let l10n = use_l10n();
		View()
			.class(theme::STACK)
			.child(self.field(l10n.editor_reward_max_payouts_label(), self.payouts, 307))
			.child(self.field(l10n.editor_reward_max_wins_label(), self.wins, 308))
			.child(self.field(l10n.editor_reward_ends_label(), self.expiry, 309))
			.child(self.field(l10n.editor_reward_refund_semantic(), self.delay, 310))
			.child(chrome::Muted(l10n.editor_refund_range()))
	}

	fn field(self, label: &'static str, value: RwSignal<String>, seed: i64) -> Element {
		chrome::Field::builder()
			.label(label)
			.value(value.get())
			.disabled(self.locked())
			.on_change(move |next| value.set(next.to_owned()))
			.seed(seed)
			.build()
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
			let l10n = L10n::new(&[]);
			let editor = Schedule::new("test");
			let mut terms = editor.for_save(true, &l10n).unwrap();
			terms.recurrence = DraftRecurrence::Daily;
			terms.time_zone = "Europe/London".to_owned();
			terms.max_verified_completions = Some(20);
			terms.max_wins_per_account = 5;
			editor.load("2.5".to_owned(), terms.clone());
			assert_eq!(editor.for_save(true, &l10n), Ok(terms.clone()));
			assert!(editor.can_fund("2.5", &l10n));
			assert!(!editor.can_fund("3", &l10n));
			editor.payouts.set("4".to_owned());
			assert!(editor.for_save(true, &l10n).is_err());
			editor.payouts.set("6".to_owned());
			assert!(!editor.can_fund("2.5", &l10n));
			terms.funding = DraftFunding::Locked;
			editor.load("2.5".to_owned(), terms);
			assert!(editor.locked());
			assert!(!editor.can_fund("2.5", &l10n));
		});
	}

	#[test]
	fn an_ai_draft_sets_how_often_and_nothing_else() {
		leptoskit::reactive::Owner::new().with(|| {
			let l10n = L10n::new(&[]);
			let editor = Schedule::new("drafted");
			editor.capacity.set("20".to_owned());
			editor.payouts.set("6".to_owned());
			let before = editor.for_save(true, &l10n).unwrap();
			let daily = DraftSchedule {
				recurrence: DraftRecurrence::Daily,
				time_zone: "Africa/Lagos".to_owned(),
				..DraftSchedule::default()
			};
			editor.suggest(Some(daily.clone()));
			assert_eq!(
				editor.for_save(true, &l10n),
				Ok(DraftSchedule {
					recurrence: DraftRecurrence::Daily,
					time_zone: "Africa/Lagos".to_owned(),
					..before.clone()
				})
			);

			// The next idea happens once, so nothing of the daily one is left.
			editor.suggest(None);
			assert_eq!(editor.for_save(true, &l10n), Ok(before));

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
