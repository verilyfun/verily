//! Where the days of an action that happens daily start. That's wherever its
//! creator is, so the form says it in a sentence, and few have to change it.

use leptoskit::prelude::{Element, Get, Set, View};
use verily_api::{DraftRecurrence, DraftSchedule};
use verily_shared::Zone;

use super::Schedule;
use crate::chrome;
use crate::editor::problems::{Issue, Problems, Spot};
use crate::l10n::use_l10n;
use crate::theme;
use crate::zone;

/// The time zone of an action for which nobody chose one, and of an AI draft
/// whose idea named no place.
pub(super) const NO_ZONE: &str = "UTC";

/// The time zone that somebody chose in `terms`. One that happens once has UTC
/// by itself, and every daily one was saved with its own.
pub(super) fn chosen_zone(terms: &DraftSchedule) -> Option<String> {
	let is_chosen = terms.recurrence == DraftRecurrence::Daily || terms.time_zone != NO_ZONE;
	is_chosen.then(|| terms.time_zone.clone())
}

/// What the form can tell is wrong with a time zone. The server knows the names.
pub(super) fn zone_issue(zone: &str) -> Option<Issue> {
	match zone.trim().len() {
		0 => Some(Issue::Empty),
		1..=Zone::MAX_NAME => None,
		_ => Some(Issue::TimeZone),
	}
}

impl Schedule {
	/// The time zone in which each day of a daily action starts. Until somebody
	/// chooses one, that's what was saved, and before that wherever the creator
	/// is. So a day that is stored stays the same when they travel. For an action
	/// that happens once it says nothing, and stays what was saved.
	pub(super) fn time_zone(self) -> String {
		let saved = || chosen_zone(&self.saved.get()?.1);
		let here = || Some(zone::current()?.name().to_owned());
		match self.recurrence.get() {
			DraftRecurrence::Once => saved(),
			DraftRecurrence::Daily => self.zone.get().or_else(saved).or_else(here),
		}
		.unwrap_or_else(|| NO_ZONE.to_owned())
	}

	/// Where it's midnight when a new day starts, and the field that changes it.
	pub(super) fn day(self, problems: Problems) -> Element {
		let l10n = use_l10n();
		let zone = self.time_zone();
		// Nothing wrong is ever hidden.
		let stays_open = problems.is_at(Spot::TimeZone) || zone_issue(&zone).is_some();
		let is_open = stays_open || self.zone_open.get();
		// Half a name is no zone yet, so the field speaks for itself.
		let says = if is_open {
			l10n.editor_day_starts_there().to_owned()
		} else {
			l10n.editor_day_starts(zone.trim())
		};
		let change = chrome::Quiet::builder()
			.label(l10n.editor_time_zone_change())
			.disabled(self.locked())
			.on_press(move || {
				let closes = is_open && !stays_open;
				self.zone_open.set(!closes);
				if !closes {
					problems.lead_to(Spot::TimeZone);
				}
			})
			.seed(303)
			.build()
			.aria_label(l10n.editor_time_zone_change_semantic())
			.aria_expanded(is_open);
		let field = || {
			let field = problems.field(Spot::TimeZone, zone, self.locked(), move |next| {
				// It can be open only for what's wrong, which this may put right.
				self.zone_open.set(true);
				self.zone.set(Some(next.to_owned()));
			});
			View()
				.class(theme::STACK)
				.child(field)
				.child(chrome::Muted(l10n.editor_time_zone_help()))
		};
		View()
			.class(theme::STACK)
			.child(
				View()
					.class(theme::ROW)
					.child(chrome::Body(says).class("grow shrink basis-48 min-w-0"))
					.child(change),
			)
			.children(is_open.then(field))
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use leptoskit::native::Role;
	use leptoskit::rpc::FnError;
	use leptoskit_testing::{Finder, Widget};
	use verily_api::DraftInput;

	use super::*;
	use crate::editor::problems::tests::ready;
	use crate::editor::schedule::dates::tests::saved;
	use crate::editor::status::tests::{
		PUBLISH, SAVE, Screen, rewarded, sent, server_answers, server_answers_late, times_sent,
	};
	use crate::model::DraftFunding;
	use crate::ops::{PublishAction, SaveAction};
	use crate::partner_test::{ButtonState, button};
	use crate::test_runtime::{advance, install, set_clock};
	use crate::zone::somewhere::set_zone;
	use crate::{CopyAction, Route};

	const ONCE: &str = "Once";
	const DAILY: &str = "Every day";
	const CHANGE: &str = "Change the time zone";
	const THERE: &str = "A new day starts at midnight in this time zone.";
	const UNKNOWN: &str = "That isn't a time zone we know.";
	const EMPTY: &str = "Fill this in.";
	const LAGOS: &str = "Africa/Lagos";
	const LONDON: &str = "Europe/London";

	fn field() -> Finder {
		Finder::aria_role(Role::TextBox, "Time zone for daily resets")
	}

	fn enter(screen: &mut Screen, zone: &str) {
		screen.ui.enter_text(&field(), zone).unwrap();
		screen.ui.pump();
	}

	/// The field for the zone, while it's open. The button says the same.
	fn opened(screen: &Screen) -> Option<Widget> {
		let open = screen.ui.find_all(&field()).pop();
		let change = screen.ui.find(&button(CHANGE)).unwrap();
		assert_eq!(change.props.aria().expanded, Some(open.is_some()));
		assert_eq!(screen.shows("Change"), 1, "what the button shows");
		assert_eq!(screen.shows(THERE), usize::from(open.is_some()));
		open
	}

	/// The form says that a new day starts at midnight in `zone`, and nothing else
	/// about it.
	fn assert_day(screen: &Screen, zone: &str) {
		assert!(opened(screen).is_none(), "{zone}");
		let says = match zone {
			"UTC" => "A new day starts at midnight UTC.".to_owned(),
			zone => format!("A new day starts at midnight, {zone} time."),
		};
		assert_eq!(screen.shows(&says), 1, "{says}");
		assert_eq!(screen.ui.tree().matches("A new day starts").count(), 1);
	}

	/// What a press on "Save draft" sends about how often it happens.
	fn sends(screen: &mut Screen) -> (DraftRecurrence, String) {
		let before = times_sent::<SaveAction>();
		saved(screen);
		assert_eq!(times_sent::<SaveAction>(), before + 1);
		let terms = sent::<SaveAction>().draft.schedule.unwrap();
		(terms.recurrence, terms.time_zone)
	}

	fn daily(zone: &str) -> (DraftRecurrence, String) {
		(DraftRecurrence::Daily, zone.to_owned())
	}

	fn once(zone: &str) -> (DraftRecurrence, String) {
		(DraftRecurrence::Once, zone.to_owned())
	}

	/// A new action with everything but its days filled in.
	fn new_action() -> Screen {
		let mut screen = Screen::open(Route::NewAction);
		for (label, text) in [
			("Title", "Photograph the river"),
			("Where the action happens", "Westminster Bridge"),
			("What Verily should check", "The river is visible."),
		] {
			let field = Finder::aria_role(Role::TextBox, label);
			screen.ui.enter_text(&field, text).unwrap();
			screen.ui.pump();
		}
		screen
	}

	/// A stored draft that happens as often as `recurrence` says, in `zone`.
	fn stored((recurrence, zone): (DraftRecurrence, String)) -> DraftInput {
		DraftInput {
			schedule: Some(DraftSchedule {
				recurrence,
				time_zone: zone,
				..DraftSchedule::default()
			}),
			..ready()
		}
	}

	#[test]
	fn a_new_daily_action_starts_its_days_where_its_creator_is() {
		let mut screen = new_action();
		screen.press(DAILY);
		assert_day(&screen, "UTC");
		assert_eq!(sends(&mut screen), daily("UTC"));

		let _here = set_zone(LAGOS);
		let mut screen = new_action();
		assert_eq!(screen.buttons(&[CHANGE]), [0]);
		screen.press(DAILY);
		assert_day(&screen, LAGOS);
		assert_eq!(sends(&mut screen), daily(LAGOS));
	}

	/// A phone asks the server for its zone, and can also land somewhere else.
	#[test]
	fn a_day_follows_the_creator_until_it_is_chosen_or_saved() {
		install();
		let mut screen = new_action();
		screen.press(DAILY);
		assert_day(&screen, "UTC");
		for zone in [LAGOS, "Asia/Tokyo", LAGOS] {
			let _here = set_zone(zone);
			screen.ui.pump();
			assert_day(&screen, zone);
		}
		let here = set_zone(LAGOS);
		screen.ui.pump();
		assert_eq!(sends(&mut screen), daily(LAGOS));
		drop(here);
		let _here = set_zone(LONDON);
		screen.ui.pump();
		assert_day(&screen, LAGOS);
		assert_eq!(sends(&mut screen), daily(LAGOS));
		// Not even by looking at the other choice.
		screen.press(ONCE);
		screen.press(DAILY);
		assert_day(&screen, LAGOS);

		let mut screen = new_action();
		screen.press(DAILY);
		screen.press(CHANGE);
		enter(&mut screen, "Asia/Tokyo");
		let _here = set_zone(LAGOS);
		screen.ui.pump();
		screen.press(CHANGE);
		assert_day(&screen, "Asia/Tokyo");
		assert_eq!(sends(&mut screen), daily("Asia/Tokyo"));
	}

	#[test]
	fn a_stored_day_stays_the_same_wherever_its_creator_opens_it() {
		let _here = set_zone(LAGOS);
		for zone in [LONDON, "UTC", LAGOS] {
			let mut screen = Screen::editing(stored(daily(zone)));
			assert_day(&screen, zone);
			assert_eq!(sends(&mut screen), daily(zone));
			screen.press(ONCE);
			screen.press(DAILY);
			assert_day(&screen, zone);
		}
	}

	/// Nothing is saved yet that it could go back to.
	#[test]
	fn a_copied_or_typed_day_outlives_a_look_at_the_other_choice() {
		let _here = set_zone(LAGOS);
		let mut copied = Screen::open(Route::from(CopyAction {
			action: "river".into(),
		}));
		copied.answer(stored(daily(LONDON)));
		copied.settle();
		let mut typed = new_action();
		typed.press(DAILY);
		typed.press(CHANGE);
		enter(&mut typed, LONDON);
		for mut screen in [copied, typed] {
			let before = times_sent::<SaveAction>();
			screen.press(ONCE);
			assert_eq!(screen.buttons(&[CHANGE]), [0]);
			screen.press(DAILY);
			assert_day(&screen, LONDON);
			assert_eq!(times_sent::<SaveAction>(), before);
			screen.press(ONCE);
			assert_eq!(sends(&mut screen), once("UTC"), "nobody reads it");
			screen.press(DAILY);
			assert_day(&screen, LONDON);
			assert_eq!(sends(&mut screen), daily(LONDON));
		}
	}

	/// Its reward could no longer be funded if anything about it changed.
	#[test]
	fn a_saved_reward_can_be_funded_from_anywhere() {
		install();
		leptoskit::reactive::Owner::new().with(|| {
			for recurrence in [DraftRecurrence::Once, DraftRecurrence::Daily] {
				let _here = set_zone(LAGOS);
				let form = Schedule::new("test");
				form.recurrence.set(recurrence);
				let terms = form.terms("2.5", true).unwrap();
				form.send(&terms);
				form.saved.set(Some(("2.5".to_owned(), terms.clone())));
				let _there = set_zone(LONDON);
				assert!(form.can_fund("2.5"), "{recurrence:?}");
				form.set_funding(DraftFunding::Editable);
				assert_eq!(form.terms("2.5", true), Ok(terms), "{recurrence:?}");
			}
		});
	}

	/// Nobody reads the zone of an action that happens once, but it's stored.
	#[test]
	fn an_action_that_happens_once_keeps_the_zone_it_was_stored_with() {
		let _here = set_zone(LAGOS);
		let mut screen = new_action();
		assert_eq!(sends(&mut screen), once("UTC"));
		let mut screen = new_action();
		screen.press(DAILY);
		screen.press(CHANGE);
		enter(&mut screen, "");
		screen.press(ONCE);
		assert_eq!(sends(&mut screen), once("UTC"));

		// "UTC" is what the form filled in, so it says nothing about a day.
		for (zone, day) in [("UTC", LAGOS), (LONDON, LONDON)] {
			let mut screen = Screen::editing(stored(once(zone)));
			assert_eq!(sends(&mut screen), once(zone));
			screen.press(DAILY);
			assert_day(&screen, day);
			screen.press(ONCE);
			assert_eq!(sends(&mut screen), once(zone));
		}
		let mut screen = Screen::editing(stored(daily(LONDON)));
		screen.press(ONCE);
		assert_eq!(sends(&mut screen), once(LONDON));
	}

	#[test]
	fn an_idea_without_a_place_gets_the_creators_own_day() {
		install();
		let drafted = |zone: &str| stored(daily(zone)).schedule;
		leptoskit::reactive::Owner::new().with(|| {
			let form = Schedule::new("drafted");
			form.suggest(drafted(LONDON));
			assert_eq!(form.time_zone(), LONDON);
			form.suggest(drafted("UTC"));
			assert_eq!(form.time_zone(), "UTC");
			// It can become known after the draft arrived.
			let here = set_zone(LAGOS);
			assert_eq!(form.time_zone(), LAGOS);
			form.suggest(drafted("Asia/Tokyo"));
			assert_eq!(form.time_zone(), "Asia/Tokyo");
			form.suggest(drafted("UTC"));
			assert_eq!(form.time_zone(), LAGOS);
			drop(here);
			// One that happens once leaves nothing of the daily one before it.
			form.suggest(drafted(LONDON));
			form.suggest(None);
			assert_eq!(form.time_zone(), "UTC");
			form.recurrence.set(DraftRecurrence::Daily);
			assert_eq!(form.zone.get(), None);
			// The idea doesn't say anything about a day that is stored either.
			form.load(String::new(), drafted(LONDON).unwrap());
			let _here = set_zone(LAGOS);
			form.suggest(drafted("UTC"));
			assert_eq!(form.time_zone(), LONDON);
		});
	}

	#[test]
	fn the_field_opens_for_the_creator_and_closes_again() {
		let _here = set_zone(LAGOS);
		let mut screen = new_action();
		screen.press(DAILY);
		let part = screen.part(CHANGE);
		screen.press(CHANGE);
		let open = opened(&screen).unwrap();
		assert_eq!(open.props.value.as_deref(), Some(LAGOS));
		let asked = screen.focuses(&field(), None);
		assert_eq!(
			screen.shows("An IANA name, such as Europe/London or America/New_York."),
			1
		);
		screen.press(CHANGE);
		assert_day(&screen, LAGOS);
		screen.press(CHANGE);
		screen.focuses(&field(), asked);
		enter(&mut screen, " Europe/London ");
		assert!(opened(&screen).is_some());
		screen.press(CHANGE);
		assert_day(&screen, LONDON);
		assert_eq!(screen.part(CHANGE), part, "the button keeps the focus");
		assert_eq!(sends(&mut screen), daily(LONDON));

		// The other choice puts it away for good.
		screen.press(CHANGE);
		screen.press(ONCE);
		screen.press(DAILY);
		assert_day(&screen, LONDON);
	}

	/// What the form can tell by itself, and what only the server knows.
	#[test]
	fn a_day_that_starts_nowhere_cannot_be_put_away() {
		let _here = set_zone(LAGOS);
		let long = "x".repeat(65);
		for (wrong, says) in [("", EMPTY), (" ", EMPTY), (long.as_str(), UNKNOWN)] {
			let before = times_sent::<SaveAction>();
			let mut screen = new_action();
			screen.press(DAILY);
			screen.press(CHANGE);
			let asked = screen.focuses(&field(), None);
			enter(&mut screen, wrong);
			screen.press(CHANGE);
			let open = opened(&screen).expect("still open");
			assert_eq!(open.props.value.as_deref(), Some(wrong));
			screen.focuses(&field(), asked);
			screen.press(SAVE);
			let open = opened(&screen).expect("still open");
			assert_eq!(open.props.aria().description.as_deref(), Some(says));
			assert_eq!(times_sent::<SaveAction>(), before);
			enter(&mut screen, "E");
			enter(&mut screen, LONDON);
			assert!(opened(&screen).is_some(), "not while somebody types in it");
			screen.press(CHANGE);
			assert_day(&screen, LONDON);
		}
	}

	#[test]
	fn a_refused_zone_opens_the_field_and_leads_there() {
		let refused = || FnError::Invalid("invalidTimeZone".into());
		let described = |screen: &Screen| {
			let open = opened(screen).expect("the field is open");
			assert_eq!(open.props.aria().description.as_deref(), Some(UNKNOWN));
		};
		let mut screen = Screen::editing(stored(daily("Mars/Olympus")));
		assert_day(&screen, "Mars/Olympus");
		assert!(screen.scrolls().is_empty());
		server_answers::<SaveAction>(Err(refused()));
		screen.press(SAVE);
		screen.settle();
		described(&screen);
		assert_eq!(screen.scrolls().len(), 1, "the page goes there");

		// The button that was pressed is gone, so the focus goes there too.
		let mut screen = Screen::editing(stored(daily("Mars/Olympus")));
		screen.press(PUBLISH);
		server_answers::<PublishAction>(Err(refused()));
		screen.press("Publish now");
		screen.settle();
		described(&screen);
		let asked = screen.focuses(&field(), None);
		screen.press(CHANGE);
		described(&screen);
		screen.focuses(&field(), asked);
		enter(&mut screen, LONDON);
		assert!(opened(&screen).is_some());
		screen.press(CHANGE);
		assert_day(&screen, LONDON);
	}

	/// The field is closed when they come back, so nothing would say that it's
	/// wrong.
	#[test]
	fn a_look_at_the_other_choice_drops_a_zone_that_was_refused() {
		let _here = set_zone(LAGOS);
		for wrong in ["", "Mars/Olympus"] {
			let mut screen = new_action();
			screen.press(DAILY);
			screen.press(CHANGE);
			enter(&mut screen, wrong);
			// The form itself refuses the empty one.
			if !wrong.is_empty() {
				server_answers::<SaveAction>(Err(FnError::Invalid("invalidTimeZone".into())));
			}
			screen.press(SAVE);
			screen.settle();
			let open = opened(&screen).expect("the field is open");
			assert!(open.props.aria().description.is_some(), "{wrong}");
			screen.press(ONCE);
			screen.press(DAILY);
			assert_day(&screen, LAGOS);
			assert_eq!(sends(&mut screen), daily(LAGOS));
		}
	}

	/// The answer is about the zone that was sent, not about the one that's there by
	/// then.
	#[test]
	fn a_zone_typed_before_another_one_is_refused_stays() {
		let _here = set_zone(LAGOS);
		for last in [ONCE, DAILY] {
			set_clock(1_800_000_000_000);
			let mut screen = Screen::editing(stored(daily("Mars/Olympus")));
			server_answers_late::<SaveAction>(Err(FnError::Invalid("invalidTimeZone".into())));
			screen.press(SAVE);
			screen.settle();
			screen.press(CHANGE);
			enter(&mut screen, LONDON);
			advance(Duration::from_secs(1));
			screen.ui.pump();
			let open = opened(&screen).expect("still open");
			assert_eq!(open.props.aria().description.as_deref(), None);
			screen.press(last);
			screen.press(DAILY);
			assert_eq!(sends(&mut screen), daily(LONDON), "{last}");
		}
	}

	/// By then nobody sees the field, so nothing would say that the zone behind it
	/// is wrong.
	#[test]
	fn a_zone_refused_after_a_look_at_the_other_choice_goes_too() {
		let _here = set_zone(LAGOS);
		for (meant, kept) in [("Mars/Olympus", LAGOS), (LONDON, LONDON)] {
			set_clock(1_800_000_000_000);
			let mut screen = new_action();
			screen.press(DAILY);
			screen.press(CHANGE);
			enter(&mut screen, "Mars/Olympus");
			server_answers_late::<SaveAction>(Err(FnError::Invalid("invalidTimeZone".into())));
			screen.press(SAVE);
			screen.settle();
			enter(&mut screen, meant);
			screen.press(ONCE);
			advance(Duration::from_secs(1));
			screen.ui.pump();
			screen.press(DAILY);
			assert_day(&screen, kept);
			assert_eq!(sends(&mut screen), daily(kept));
		}
	}

	#[test]
	fn a_funded_reward_fixes_the_day_too() {
		let mut draft = rewarded(DraftFunding::Locked);
		let terms = draft.schedule.as_mut().unwrap();
		terms.recurrence = DraftRecurrence::Daily;
		terms.time_zone = LONDON.to_owned();
		let _here = set_zone(LAGOS);
		let screen = Screen::editing(draft);
		assert_day(&screen, LONDON);
		let change = screen.ui.find(&button(CHANGE)).unwrap();
		assert_eq!(ButtonState::of(&change), ButtonState::Disabled);
	}
}
