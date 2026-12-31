//! Starts a new action: a blank one, or one that says the same as another.

use leptoskit::prelude::{Get, GetUntracked, Set};
use leptoskit::query::QueryClient;
use leptoskit::reactive::use_context;

use super::status;
use crate::routes::{CopyAction, Navigation, NewAction, Route};
use crate::state::{Session, remember};

/// Counts the forms for blank actions.
const BLANK: &str = "editor.new";

/// Counts the forms for copies of `action`.
fn copies(action: &str) -> String {
	format!("editor.copy.{action}")
}

fn form(forms: &str, number: u32) -> String {
	format!("{forms}.{number}")
}

/// The key of the form that `/actions/new` shows.
pub(super) fn blank_key() -> String {
	form(BLANK, remember(BLANK, || 0_u32).get())
}

/// The key of the form that `/actions/:action/copy` shows.
pub(super) fn copy_key(action: &str) -> String {
	let forms = copies(action);
	form(&forms, remember(&forms, || 0_u32).get())
}

/// What a press on "Post an action" does.
pub(crate) fn post_action(navigation: Navigation) -> impl Fn() + Clone + Send + Sync + 'static {
	start(navigation, BLANK.to_owned(), NewAction.into())
}

/// What a press on "Make a copy" of `action` does.
pub(crate) fn make_copy(
	navigation: Navigation,
	action: String,
) -> impl Fn() + Clone + Send + Sync + 'static {
	start(navigation, copies(&action), CopyAction { action }.into())
}

/// Goes on with a new action that isn't saved yet. A saved one is an action of
/// its own, in the creator's list, so then this starts another.
fn start(
	navigation: Navigation,
	forms: String,
	page: Route,
) -> impl Fn() + Clone + Send + Sync + 'static {
	// The forms outlive the visit to a page that keeps its own values.
	let session = use_context::<Session>().zip(use_context::<QueryClient>());
	move || {
		// Asked at the press: a list can stay on the screen for several actions.
		if let Some((Session(store), client)) = &session {
			let number = store.signal(&forms, || 0_u32);
			let form = form(&forms, number.get_untracked());
			if status::is_known_saved(store, client, &form) {
				number.set(number.get_untracked() + 1);
			}
		}
		navigation.navigate(page.clone());
	}
}

#[cfg(test)]
mod tests {
	use leptoskit::native::Role;
	use leptoskit::query::use_query_client;
	use leptoskit::rpc::FnError;
	use leptoskit_testing::Finder;

	use crate::editor::problems::tests::{NO_TIME, ready, river_club};
	use crate::editor::schedule::dates::tests::{NOW, at, enter as enter_date};
	use crate::editor::status::tests::{
		CHANGED, LOAD, NEWER, PREVIEW, PUBLISH, SAVE, Screen, VIEW, action, sent, server_answers,
		times_sent,
	};
	use crate::l10n::L10n;
	use crate::model::{
		CameraMovement, ConfirmationMode, DraftFunding, DraftInput, DraftRecurrence, DraftSaved,
		DraftSchedule, DraftStatus, PhoneMotion, ProofCheck, ProofKind, ProofRule, PublishOutcome,
		QuickCheck, QuickTask, RecordingRule,
	};
	use crate::ops::{GetDraft, ListMyApps, PauseAction, PublishAction, SaveAction};
	use crate::partner_test::button;
	use crate::state::query_scope;
	use crate::test_runtime::set_clock;
	use crate::zone::somewhere::set_zone;
	use crate::{Action, CopyAction, EditAction, Route};

	const COPY: &str = "Make a copy";
	const LOADING: &str = "Opening your action…";
	const OF_THE_RIVER: &str = "This is a copy of “Photograph the river”, without its dates.";

	fn copy_of(action: &str) -> Route {
		CopyAction {
			action: action.into(),
		}
		.into()
	}

	/// A published action whose proof has something to check.
	fn published(status: DraftStatus) -> DraftInput {
		DraftInput { status, ..ready() }
	}

	/// The form for a copy of `original`, which the server has answered for.
	fn copying(original: DraftInput) -> Screen {
		let mut screen = Screen::open(copy_of("river"));
		// Five proofs make a long form.
		screen.ui.resize(390.0, 9000.0).unwrap();
		screen.answer(original);
		screen.settle();
		screen
	}

	fn save_as(screen: &mut Screen, id: &str) -> SaveAction {
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: id.into(),
			revision: 1,
		}));
		screen.press(SAVE);
		screen.settle();
		sent()
	}

	fn go(screen: &mut Screen, to: impl Into<Route>) {
		screen.navigation.navigate(to);
		screen.ui.pump();
	}

	fn back(screen: &mut Screen) {
		assert!(screen.navigation.back());
		screen.ui.pump();
	}

	fn enter(screen: &mut Screen, label: &str, text: &str) {
		let field = Finder::aria_role(Role::TextBox, label);
		screen.ui.enter_text(&field, text).unwrap();
		screen.ui.pump();
	}

	fn assert_nothing_sent() {
		assert_eq!(
			[
				times_sent::<SaveAction>(),
				times_sent::<PublishAction>(),
				times_sent::<PauseAction>()
			],
			[0; 3]
		);
	}

	/// A live action with something in every field, and people who earned from it.
	fn full() -> DraftInput {
		let rule = |kind, check, recording| ProofRule {
			check,
			recording,
			..ProofRule::new(kind, format!("The {kind:?}"), format!("Do the {kind:?}."))
		};
		DraftInput {
			id: Some("river".into()),
			revision: Some(7),
			status: DraftStatus::Live,
			title: "Photograph the river".into(),
			summary: "Stand on the bridge and take one photo.".into(),
			place_name: "Westminster Bridge".into(),
			radius_meters: 120,
			reward_amount: "2.5".into(),
			schedule: Some(DraftSchedule {
				recurrence: DraftRecurrence::Daily,
				time_zone: "Europe/London".into(),
				opens_at: Some("2026-11-01T08:00:00+00:00".into()),
				closes_at: Some("2026-12-24T18:30:00+00:00".into()),
				max_verified_completions: Some(40),
				max_payouts: 25,
				max_wins_per_account: 3,
				expires_at: Some("2026-12-20T12:00:00+00:00".into()),
				refund_delay_days: 9,
				funding: DraftFunding::Ended,
			}),
			proofs: vec![
				ProofKind::Presence,
				ProofKind::VenueCode,
				ProofKind::Movement,
				ProofKind::Video,
				ProofKind::Photo,
			],
			proof_rules: vec![
				rule(ProofKind::Presence, ProofCheck::Standard {}, None),
				rule(ProofKind::VenueCode, ProofCheck::Standard {}, None),
				rule(ProofKind::Movement, ProofCheck::Standard {}, None),
				rule(
					ProofKind::Video,
					ProofCheck::Repetitions {
						movement: CameraMovement::StarJumps,
						repetitions: 12,
					},
					Some(RecordingRule {
						min_seconds: 5,
						max_seconds: 90,
						spoken_word: false,
					}),
				),
				rule(
					ProofKind::Photo,
					ProofCheck::Media {
						prompt: "The river and one bank are visible.".into(),
						local_check: Some(QuickCheck {
							task: QuickTask::Object,
							label: "boat".into(),
							min_score: 0.74,
							min_frames: 1,
						}),
					},
					None,
				),
			],
			motion: Some(PhoneMotion::Shake { repetitions: 3 }),
			latitude: Some(51.500_812),
			longitude: Some(-0.121_944),
		}
	}

	#[test]
	fn the_first_save_of_a_copy_sends_everything_but_the_dates_as_a_new_action() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = copying(full());
		assert_eq!(screen.shows(OF_THE_RIVER), 1);
		assert_eq!(screen.shows("New action"), 1);
		assert_nothing_sent();

		let save = save_as(&mut screen, "lake");
		let original = full();
		let expected = DraftInput {
			id: None,
			revision: None,
			status: DraftStatus::Draft,
			schedule: Some(DraftSchedule {
				opens_at: None,
				closes_at: None,
				// Where every new reward starts: in a month.
				expires_at: Some("2027-01-26T23:59:00+00:00".into()),
				funding: DraftFunding::Editable,
				..original.schedule.clone().unwrap()
			}),
			..original
		};
		assert_eq!(save.draft, expected);
		assert_eq!(save.new_id.expect("an id of its own").len(), 36);
		assert_eq!(times_sent::<SaveAction>(), 1);
	}

	/// Its creator can be somewhere else by now.
	#[test]
	fn a_copy_of_a_daily_action_keeps_its_day_and_any_other_gets_their_own() {
		let l10n = L10n::new(&[]);
		let _here = set_zone("Africa/Lagos");
		for (recurrence, zone, day) in [
			(DraftRecurrence::Daily, "Europe/London", "Europe/London"),
			(DraftRecurrence::Daily, "UTC", "UTC"),
			(DraftRecurrence::Once, "UTC", "Africa/Lagos"),
		] {
			let mut original = published(DraftStatus::Live);
			let terms = original.schedule.as_mut().unwrap();
			terms.recurrence = recurrence;
			terms.time_zone = zone.into();
			let mut screen = copying(original);
			let terms = save_as(&mut screen, "lake").draft.schedule.unwrap();
			assert_eq!(
				(terms.recurrence, terms.time_zone.as_str()),
				(recurrence, zone)
			);
			screen.press(l10n.editor_daily());
			assert_eq!(screen.shows(&l10n.editor_day_starts(day)), 1, "{zone}");
		}
	}

	/// The dates that make a reward impossible to earn stay with the original.
	#[test]
	fn a_copy_never_starts_with_a_reward_that_nobody_has_time_to_earn() {
		set_clock(at(NOW).timestamp_millis());
		let mut original = full();
		original.schedule.as_mut().unwrap().opens_at = Some("2027-03-01T00:00:00+00:00".into());
		let mut screen = copying(original);
		// A new reward ends in a month.
		enter_date(&mut screen, "Opens", "2027-03-01");
		screen.press(SAVE);
		assert_eq!(screen.shows(NO_TIME), 1);
		screen.settle();
		assert_nothing_sent();

		screen.press(L10n::new(&[]).editor_opens_now());
		assert_eq!(screen.shows(NO_TIME), 0);
		let terms = save_as(&mut screen, "lake").draft.schedule.unwrap();
		assert_eq!(terms.opens_at, None);
	}

	#[test]
	fn a_copy_without_a_reward_offers_one_like_any_new_action() {
		set_clock(at(NOW).timestamp_millis());
		let mut screen = copying(published(DraftStatus::Paused));
		enter(&mut screen, "Per completion (USDC)", "1.25");
		let terms = save_as(&mut screen, "lake").draft.schedule.unwrap();
		assert_eq!(
			(terms.max_payouts, terms.max_wins_per_account),
			(10, 1),
			"{terms:?}"
		);
		assert_eq!(terms.refund_delay_days, 7);
	}

	#[test]
	fn an_app_confirms_the_copy_too_unless_it_is_gone() {
		let rule = ProofRule {
			check: ProofCheck::Partner {
				app_id: "club".into(),
				mode: ConfirmationMode::Pull,
			},
			..ProofRule::new(ProofKind::App, "Join the walk", "Check in with the guide.")
		};
		let original = DraftInput {
			proofs: vec![ProofKind::App],
			proof_rules: vec![rule.clone()],
			..action(DraftStatus::Live)
		};
		let club = river_club();
		let other = crate::model::VerilyAppRow {
			id: "other".into(),
			name: "Lake Club".into(),
			..river_club()
		};
		let revoked = crate::model::VerilyAppRow {
			active: false,
			..river_club()
		};
		let choose = "Choose the App that confirms this.";
		let none = "You have no active Apps yet. Create one first.";
		for (apps, says) in [
			(vec![club, other.clone()], [0, 0]),
			(vec![revoked.clone(), other], [1, 0]),
			(vec![revoked], [0, 1]),
		] {
			let mut screen = copying(original.clone());
			screen.owner.with(|| {
				use_query_client().set_query_data(
					&query_scope::<ListMyApps>(),
					ListMyApps {}.into(),
					apps,
				);
			});
			screen.ui.pump();
			assert_eq!([screen.shows(choose), screen.shows(none)], says);
			// The server decides, and says so at the App.
			server_answers::<SaveAction>(Err(FnError::Invalid("appUnavailable".into())));
			screen.press(SAVE);
			screen.settle();
			let save = sent::<SaveAction>();
			assert_eq!(save.draft.proof_rules, std::slice::from_ref(&rule));
			assert_eq!(screen.shows(choose), 1);
		}
	}

	/// Leaving it blank keeps the target of a stored action, and a copy has none.
	#[test]
	fn a_movement_that_only_the_stored_action_knows_has_to_be_chosen_again() {
		let mut screen = copying(DraftInput {
			proofs: vec![ProofKind::Movement],
			proof_rules: vec![ProofRule::new(
				ProofKind::Movement,
				"Turn around",
				"Turn on the spot.",
			)],
			..published(DraftStatus::Live)
		});
		assert_eq!(
			screen.shows("Leave these choices blank to keep the existing movement check."),
			0
		);
		assert_eq!(screen.shows("Choose what the phone should measure."), 1);
		screen.press(SAVE);
		assert_nothing_sent();

		screen.press(L10n::new(&[]).editor_motion_shake());
		let save = save_as(&mut screen, "lake");
		assert_eq!(
			save.draft.motion,
			Some(PhoneMotion::Shake { repetitions: 1 })
		);
	}

	/// Older actions can have proof that nothing checks. The server only keeps
	/// that for them.
	#[test]
	fn proof_that_nothing_checks_needs_something_to_check_in_the_copy() {
		let mut screen = copying(action(DraftStatus::Live));
		screen.press(SAVE);
		assert_nothing_sent();
		enter(
			&mut screen,
			L10n::new(&[]).editor_verifier_prompt_label(),
			"The river and one bank are visible.",
		);
		let save = save_as(&mut screen, "lake");
		assert_eq!(
			save.draft.proof_rules,
			published(DraftStatus::Live).proof_rules
		);
	}

	#[test]
	fn a_copy_has_a_venue_code_of_its_own_once_it_is_saved() {
		const SHOW: &str = "Show venue code";
		let mut screen = copying(full());
		assert_eq!(screen.buttons(&[SHOW]), [0]);
		save_as(&mut screen, "lake");
		assert_eq!(screen.buttons(&[SHOW]), [1]);
	}

	#[test]
	fn a_copy_and_a_new_action_keep_what_was_typed_in_each() {
		let mut screen = Screen::open(Route::NewAction);
		screen.type_title("Something of my own");
		go(&mut screen, copy_of("river"));
		screen.answer(published(DraftStatus::Live));
		assert_eq!(screen.title(), "Photograph the river");
		screen.type_title("Film the river");

		go(&mut screen, Route::NewAction);
		assert_eq!(screen.title(), "Something of my own");
		assert_eq!(screen.shows(OF_THE_RIVER), 0);
		go(&mut screen, copy_of("river"));
		assert_eq!(screen.title(), "Film the river");
		assert_eq!(screen.shows(OF_THE_RIVER), 1);
		assert_nothing_sent();
	}

	#[test]
	fn an_action_that_does_not_load_can_be_asked_for_again() {
		let mut screen = Screen::open(copy_of("river"));
		assert_eq!(screen.shows(LOADING), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH]), [0, 0]);
		screen.settle();
		assert_eq!(screen.shows("We couldn't open this action"), 1);
		assert_eq!(screen.buttons(&[SAVE, "Try again"]), [0, 1]);

		screen.press("Try again");
		assert_eq!(screen.shows(LOADING), 1);
		screen.answer(published(DraftStatus::Live));
		assert_eq!(screen.title(), "Photograph the river");
		assert_eq!(screen.buttons(&[SAVE, "Try again"]), [1, 0]);
	}

	#[test]
	fn an_answer_that_is_out_of_date_is_not_copied() {
		let mut screen = Screen::editing(published(DraftStatus::Live));
		screen.settle();
		screen.owner.with(|| {
			drop(use_query_client().invalidate_scope(&query_scope::<GetDraft>()));
		});
		screen.press(COPY);
		assert_eq!([screen.shows(OF_THE_RIVER), screen.shows(LOADING)], [0, 1]);
		screen.later(DraftInput {
			title: "Photograph the river at noon".into(),
			..published(DraftStatus::Live)
		});
		assert_eq!(screen.title(), "Photograph the river at noon");
	}

	/// It was read before the last save and arrived after it. The draft is read
	/// again then, and without a network that can take a while.
	#[test]
	fn an_answer_that_is_older_than_the_last_save_is_not_copied() {
		let mut screen = Screen::editing(published(DraftStatus::Draft));
		screen.settle();
		screen.type_title("Film the river");
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 2,
		}));
		screen.press(SAVE);
		screen.settle();
		screen.later(published(DraftStatus::Draft));
		assert_eq!(screen.title(), "Film the river");

		go(&mut screen, copy_of("river"));
		assert_eq!([screen.shows(OF_THE_RIVER), screen.shows(LOADING)], [0, 1]);
		screen.later(DraftInput {
			title: "Film the river".into(),
			revision: Some(2),
			..published(DraftStatus::Draft)
		});
		assert_eq!(screen.title(), "Film the river");
	}

	#[test]
	fn what_becomes_of_the_original_leaves_the_copy_alone() {
		for typed in [None, Some("Film the river")] {
			let mut screen = copying(published(DraftStatus::Live));
			if let Some(typed) = typed {
				screen.type_title(typed);
			}
			screen.later(DraftInput {
				revision: Some(9),
				title: "Photograph the lake".into(),
				..published(DraftStatus::Completed)
			});
			assert_eq!(screen.title(), typed.unwrap_or("Photograph the river"));
			assert_eq!(screen.shows(OF_THE_RIVER), 1);
			assert_eq!(screen.buttons(&[SAVE, PUBLISH, VIEW]), [1, 1, 0]);
		}
	}

	#[test]
	fn a_saved_copy_is_a_draft_of_its_own_and_the_next_press_starts_another() {
		let mut screen = Screen::editing(published(DraftStatus::Live));
		screen.settle();
		screen.press(COPY);
		screen.settle();
		screen.type_title("Film the river");
		// Nothing is saved yet, so the button leads back to what was typed.
		back(&mut screen);
		assert_eq!(screen.title(), "Photograph the river");
		screen.press(COPY);
		assert_eq!(screen.title(), "Film the river");
		let first = save_as(&mut screen, "lake");
		assert_eq!(first.draft.title, "Film the river");
		// It has the address of an action of its own from here on.
		let lake = EditAction {
			action: "lake".into(),
		};
		assert_eq!(screen.navigation.current(), lake.into());
		screen.ui.pump();
		assert_eq!(screen.shows("Draft saved."), 1);
		assert_eq!(
			[screen.shows(OF_THE_RIVER), screen.shows("Edit action")],
			[0, 1]
		);

		// Coming back is no press, so what was typed since is still there.
		screen.type_title("Film the river twice");
		go(&mut screen, Route::Create);
		back(&mut screen);
		assert_eq!(screen.title(), "Film the river twice");
		let again = save_as(&mut screen, "lake");
		assert_eq!(
			(again.draft.id.as_deref(), again.draft.revision),
			(Some("lake"), Some(1))
		);

		back(&mut screen);
		screen.later(published(DraftStatus::Live));
		screen.press(COPY);
		screen.settle();
		assert_eq!(screen.title(), "Photograph the river");
		assert_eq!(screen.shows(OF_THE_RIVER), 1);
		let second = save_as(&mut screen, "pond");
		assert_eq!((second.draft.id, second.draft.revision), (None, None));
		assert!(first.new_id.is_some() && second.new_id.is_some());
		assert_ne!(first.new_id, second.new_id);
	}

	/// A copy of the river that was saved as "Film the river", under `lake`.
	fn saved_copy() -> Screen {
		let mut screen = copying(published(DraftStatus::Live));
		screen.type_title("Film the river");
		save_as(&mut screen, "lake");
		screen.later(stored(1, "Film the river", DraftStatus::Draft));
		screen
	}

	/// What the server has of that copy, or of a later version.
	fn stored(revision: i64, title: &str, status: DraftStatus) -> DraftInput {
		DraftInput {
			id: Some("lake".into()),
			revision: Some(revision),
			title: title.into(),
			..published(status)
		}
	}

	#[test]
	fn a_saved_copy_opened_from_the_list_has_what_was_typed_since() {
		let mut screen = saved_copy();
		screen.type_title("Film the river twice");

		screen.open_from_list("lake", DraftStatus::Draft);
		assert_eq!(screen.title(), "Film the river twice");
		let says = [OF_THE_RIVER, "Edit action", "Draft saved."];
		assert_eq!(says.map(|text| screen.shows(text)), [0, 1, 0]);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, COPY]), [1, 1, 0]);
		let save = save_as(&mut screen, "lake");
		assert_eq!(save.draft.title, "Film the river twice");
		assert_eq!(
			(save.draft.id.as_deref(), save.draft.revision, save.new_id),
			(Some("lake"), Some(1), None)
		);
	}

	#[test]
	fn a_saved_copy_that_was_changed_elsewhere_keeps_only_unsaved_edits() {
		let noon = "Film the river at noon";
		let open = |typed: Option<&str>, later: DraftInput| {
			let mut screen = saved_copy();
			if let Some(typed) = typed {
				screen.type_title(typed);
			}
			go(&mut screen, Route::Create);
			let status = later.status;
			screen.later(later);
			screen.open_from_list("lake", status);
			screen
		};
		// Nothing was typed, so there is nothing to keep.
		let screen = open(None, stored(2, noon, DraftStatus::Draft));
		assert_eq!(screen.title(), noon);
		assert_eq!([screen.shows(NEWER), screen.shows(CHANGED)], [1, 0]);

		let typed = "Film the river twice";
		let mut screen = open(Some(typed), stored(2, noon, DraftStatus::Draft));
		assert_eq!(screen.title(), typed);
		server_answers::<SaveAction>(Err(FnError::Server("revisionConflict".into())));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(sent::<SaveAction>().draft.revision, Some(1));
		assert_eq!(screen.title(), typed);
		assert_eq!(screen.buttons(&[SAVE, LOAD]), [0, 1]);
		screen.press(LOAD);
		screen.later(stored(2, noon, DraftStatus::Draft));
		assert_eq!(screen.title(), noon);
		assert_eq!(save_as(&mut screen, "lake").draft.revision, Some(2));

		// It's published by now, so no save can succeed.
		let screen = open(Some(typed), stored(2, noon, DraftStatus::Live));
		assert_eq!(screen.title(), typed);
		assert_eq!(screen.shows(CHANGED), 1);
		assert_eq!(screen.buttons(&[SAVE, LOAD]), [0, 1]);
	}

	#[test]
	fn a_copy_published_from_the_list_opens_as_published_and_the_next_is_another() {
		let mut screen = saved_copy();
		screen.open_from_list("lake", DraftStatus::Draft);
		screen.publish();
		assert_eq!(sent::<PublishAction>().action_id, "lake");

		screen.open_from_list("lake", DraftStatus::Live);
		assert_eq!(screen.shows("Film the river is live."), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, VIEW, COPY]), [0, 0, 1, 1]);
		// So does the address that the copy was made at.
		go(&mut screen, copy_of("river"));
		assert_eq!(screen.shows("Film the river is live."), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH]), [0, 0]);

		go(
			&mut screen,
			EditAction {
				action: "river".into(),
			},
		);
		screen.later(published(DraftStatus::Live));
		screen.press(COPY);
		screen.settle();
		assert_eq!(screen.title(), "Photograph the river");
		assert_eq!(screen.shows(OF_THE_RIVER), 1);
		let next = save_as(&mut screen, "pond");
		assert_eq!((next.draft.id, next.draft.revision), (None, None));
	}

	/// Its page is the copy's own, and not the one of what it was copied from.
	#[test]
	fn a_copy_is_saved_as_its_own_draft_before_its_page_shows() {
		let mut screen = copying(published(DraftStatus::Live));
		screen.type_title("Film the river");
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "lake".into(),
			revision: 1,
		}));
		screen.press(PREVIEW);
		screen.settle();
		let action = || String::from("lake");
		let page = Action { action: action() };
		assert_eq!(screen.navigation.current(), page.into());
		back(&mut screen);
		let own = EditAction { action: action() };
		assert_eq!(screen.navigation.current(), own.into());
		assert_eq!(screen.title(), "Film the river");
	}

	#[test]
	fn a_first_save_whose_answer_got_lost_is_not_a_second_copy() {
		let mut screen = Screen::editing(published(DraftStatus::Live));
		screen.settle();
		screen.press(COPY);
		screen.settle();
		server_answers::<SaveAction>(Err(FnError::Network("offline".into())));
		screen.press(SAVE);
		screen.settle();
		let lost = sent::<SaveAction>();
		back(&mut screen);
		screen.press(COPY);
		assert_eq!(save_as(&mut screen, "lake").new_id, lost.new_id);
	}

	#[test]
	fn a_published_copy_can_be_copied_and_coming_back_finds_it() {
		let mut screen = copying(published(DraftStatus::Live));
		screen.type_title("Film the river");
		save_as(&mut screen, "lake");
		server_answers::<PublishAction>(Ok(PublishOutcome {
			published: true,
			rewarded: false,
			funded: false,
		}));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		assert_eq!(sent::<PublishAction>().action_id, "lake");
		assert_eq!(screen.shows("Film the river is live."), 1);

		screen.press(COPY);
		assert_eq!(screen.navigation.current(), copy_of("lake"));
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<GetDraft>(),
				GetDraft {
					action_id: "lake".into(),
				}
				.into(),
				DraftInput {
					id: Some("lake".into()),
					title: "Film the river".into(),
					..published(DraftStatus::Live)
				},
			);
		});
		screen.ui.pump();
		screen.settle();
		assert_eq!(screen.title(), "Film the river");
		let says = "This is a copy of “Film the river”, without its dates.";
		assert_eq!(screen.shows(says), 1);
		let copy = save_as(&mut screen, "pond");
		assert_eq!((copy.draft.id, copy.draft.revision), (None, None));

		back(&mut screen);
		let own = EditAction {
			action: "lake".into(),
		};
		assert_eq!(screen.navigation.current(), own.into());
	}

	#[test]
	fn every_published_action_can_be_copied_and_a_draft_cannot() {
		assert_eq!(
			Screen::editing(published(DraftStatus::Draft)).buttons(&[COPY]),
			[0]
		);
		for status in [
			DraftStatus::Live,
			DraftStatus::Paused,
			DraftStatus::Completed,
		] {
			let mut screen = Screen::editing(published(status));
			assert_eq!(screen.buttons(&[COPY, VIEW]), [1, 1], "{status:?}");
			screen.press(COPY);
			assert_eq!(screen.navigation.current(), copy_of("river"));
			assert_eq!(screen.buttons(&[SAVE, PUBLISH, COPY]), [1, 1, 0]);
			assert_nothing_sent();
		}
	}

	/// The page says that nothing can change, so another way comes right after
	/// it, and before the whole form.
	#[test]
	fn the_copy_comes_between_the_sentence_and_the_form() {
		let l10n = L10n::new(&[]);
		for status in [
			DraftStatus::Live,
			DraftStatus::Paused,
			DraftStatus::Completed,
		] {
			let mut screen = Screen::editing(published(status));
			let sentence = Finder::text(l10n.editor_read_only());
			let above = screen.ui.find(&sentence).unwrap().frame;
			let copy = screen.ui.find(&button(COPY)).unwrap().frame;
			let gap = copy.y - (above.y + above.height);
			assert!((0.0..=24.0).contains(&gap), "{status:?}: {gap}");

			let read = screen.ui.semantics();
			let places = [
				l10n.action_creator_title(),
				l10n.editor_read_only(),
				COPY,
				l10n.editor_title_label(),
				VIEW,
			]
			.map(|text| read.find(&format!("{text:?}")).expect(text));
			assert!(places.is_sorted(), "{status:?}: {places:?}\n{read}");

			// Asking whether to bring it back leaves everything where it is.
			if status == DraftStatus::Paused {
				screen.press(PUBLISH);
				assert_eq!(screen.buttons(&["Publish now", COPY]), [1, 1]);
				assert_eq!(screen.ui.find(&button(COPY)).unwrap().frame, copy);
			}
		}
	}

	/// They fill a blank form, and this one is filled in.
	#[test]
	fn a_copy_offers_no_other_start() {
		let l10n = L10n::new(&[]);
		let starters = [l10n.editor_prompt_label(), l10n.editor_templates_heading()];
		assert_eq!(Screen::open(Route::NewAction).buttons(&starters), [1, 1]);
		let screen = copying(published(DraftStatus::Live));
		assert_eq!(screen.buttons(&starters), [0, 0]);
	}
}
