//! The creator's notebook, `/create`: drafts, live/paused actions, appeals,
//! and partner Verily Apps.

use std::collections::HashMap;

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::reactive::UpdateUntracked;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;

use crate::availability;
use crate::chrome;
use crate::editor::make_copy;
use crate::editor::post_action;
use crate::editor::preview;
use crate::editor::refresh;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ActionAvailability;
use crate::model::DraftBlock;
use crate::model::DraftRow;
use crate::ops::GetAction;
use crate::ops::GetDraft;
use crate::ops::ListMyActions;
use crate::ops::PauseAction;
use crate::routes::Action;
use crate::routes::EditAction;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::routes::appeals::waiting_card;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::use_visit_query;
use crate::theme;
use crate::theme::Role;

/// What each card offered when this visit last drew it.
type Seen = HashMap<String, Option<bool>>;

/// Drafts, live/paused actions, and links to creator tools.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let rows = use_visit_query(ListMyActions {});
	// Here, because a list's rows can't remember anything in a browser.
	let seen = remember_keyed("hub.seen", Seen::new);
	let waiting = waiting_card(navigation);
	let none_waits = waiting.is_none();
	let appeals = navigation.clone();
	let apps = navigation.clone();
	let navigation = navigation.clone();
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(
					View()
						.class("flex flex-row flex-wrap items-center gap-4")
						.child(
							View()
								.class("grow shrink basis-72 min-w-0")
								.child(chrome::Heading(
									l10n.hub_title(),
									Some(l10n.hub_subtitle().into()),
								)),
						)
						.child(
							View().class("grow shrink basis-56 min-w-0").child(
								chrome::Primary::builder()
									.label(l10n.hub_post_action())
									.on_press(post_action(navigation.clone()))
									.seed(301)
									.build(),
							),
						),
				)
				.with(waiting)
				.with(
					View()
						.child(
							View()
								.class("pb-3")
								.child(chrome::Title(l10n.hub_actions_heading())),
						)
						.child(Show(
							move || rows.is_loading(),
							move || chrome::Loading(l10n.hub_loading()),
						))
						.child(Show(
							move || rows.is_error(),
							move || {
								chrome::Failed(
									l10n.hub_load_failed_title(),
									l10n.dialog_retry(),
									move || {
										rows.refetch();
									},
								)
							},
						))
						.child(Show(
							move || rows.data().is_some_and(|list| list.is_empty()),
							move || {
								chrome::Card(
									303,
									Fragment::new().with(
										View()
											.class("flex flex-row flex-wrap items-center gap-4")
											.child(
												View()
													.class(
														"grow shrink basis-60 min-w-0 items-center",
													)
													.child(sketches::place_map(309)),
											)
											.child(
												View()
													.class("grow shrink basis-64 min-w-0 gap-3")
													.child(chrome::Title(l10n.hub_empty_title()))
													.child(chrome::Body(l10n.hub_empty_body())),
											),
									),
								)
							},
						))
						.child(
							For(
								move || rows.data().unwrap_or_default(),
								|row: &DraftRow| row.id.clone(),
								move |row| {
									View()
										.class("grow shrink basis-80 min-w-0")
										.child(DraftCard(navigation.clone(), row, seen))
								},
							)
							.class("flex flex-row flex-wrap items-start gap-3"),
						),
				)
				.with(
					View()
						.class("flex flex-row flex-wrap items-start gap-6")
						.children(none_waits.then(|| {
							View()
								.class("grow shrink basis-64 min-w-0 gap-3")
								.child(chrome::Title(l10n.hub_appeals_heading()))
								.child(chrome::Muted(l10n.hub_appeals_body()))
								.child(
									chrome::Quiet::builder()
										.label(l10n.hub_appeals_open())
										.on_press(move || appeals.navigate(Route::Appeals))
										.seed(305)
										.build(),
								)
						}))
						.child(
							View()
								.class("grow shrink basis-64 min-w-0 gap-3")
								.child(chrome::Title(l10n.hub_apps_heading()))
								.child(chrome::Muted(l10n.hub_apps_intro()))
								.child(
									chrome::Quiet::builder()
										.label(l10n.hub_apps_open())
										.on_press(move || apps.navigate(Route::Apps))
										.seed(307)
										.build(),
								),
						)
						.child(
							View()
								.class("grow shrink basis-64 min-w-0 gap-3")
								.child(chrome::Title(l10n.hub_guide_heading()))
								.child(chrome::Muted(l10n.hub_guide_body()))
								.child(chrome::OutsideLink(
									l10n.hub_guide_open(),
									chrome::CREATOR_GUIDE,
								)),
						),
				),
		)
		.build()
}

/// Where the server says that an action stands. Older answers only know what
/// its creator did with it.
fn state(row: &DraftRow) -> ActionAvailability {
	row.availability.unwrap_or(if row.paused {
		ActionAvailability::Paused
	} else if row.live {
		ActionAvailability::Open
	} else {
		ActionAvailability::Draft
	})
}

/// Whether a card offers to pause its action, or else to publish it again.
/// Nothing when neither would work or change anything.
fn offered(row: &DraftRow) -> Option<bool> {
	match state(row) {
		// A draft is published where its creator can read all of it. The others
		// never open again: a verified completion stays one, and a published
		// action keeps its dates and its limit.
		ActionAvailability::Draft
		| ActionAvailability::Closed
		| ActionAvailability::Full
		| ActionAvailability::Completed => None,
		// The server refuses to publish it until the review is over. It's live
		// again then, unless its creator pauses it first.
		ActionAvailability::Held => row.live.then_some(true),
		ActionAvailability::Paused => Some(false),
		ActionAvailability::Open
		| ActionAvailability::NotYetOpen
		| ActionAvailability::AppUnavailable => Some(true),
	}
}

/// Whether its creator can still change what it says. A draft that's held back
/// is one too. An action that's held once it was completed isn't: only what was
/// published has an uptake.
fn is_draft(row: &DraftRow) -> bool {
	!row.live && !row.paused && state(row) != ActionAvailability::Completed && row.uptake.is_none()
}

/// Whether it takes a new action to go on: this one is done for good, or it's a
/// draft that can't go live and can't change any more.
fn needs_copy(row: &DraftRow) -> bool {
	match state(row) {
		ActionAvailability::Closed | ActionAvailability::Full | ActionAvailability::Completed => {
			true
		}
		ActionAvailability::Draft => {
			row.closed_for_good || row.blocked_by == Some(DraftBlock::AppUnavailableLocked)
		}
		_ => false,
	}
}

/// The one thing its creator has to do next, if there is one: about what keeps
/// the draft from going live, or else about its reward.
fn next_step(row: &DraftRow, l10n: &L10n) -> Option<&'static str> {
	let is_draft = state(row) == ActionAvailability::Draft;
	Some(match row.blocked_by {
		None if row.rewarded && !row.funded => l10n.hub_reward_needs_funding(),
		// The chip reads as if all was done, but the money waits for this.
		None if row.rewarded && is_draft && !row.closed_for_good => l10n.hub_reward_ready(),
		None | Some(DraftBlock::Other) => return None,
		Some(DraftBlock::Closed) if !row.closed_for_good => l10n.hub_draft_closed(),
		Some(DraftBlock::Closed) if row.has_escrow => l10n.hub_draft_closed_take_back(),
		Some(DraftBlock::Closed) => l10n.hub_draft_closed_copy(),
		Some(DraftBlock::RewardEnded) => l10n.hub_draft_reward_ended(),
		Some(DraftBlock::AppUnavailable) => l10n.hub_draft_app(),
		Some(DraftBlock::AppUnavailableLocked) if row.has_escrow => l10n.hub_draft_app_take_back(),
		Some(DraftBlock::AppUnavailableLocked) => l10n.hub_draft_app_copy(),
		Some(DraftBlock::FundingUnsettled) => l10n.hub_draft_funding(),
	})
}

/// One of the creator's actions, with how it's going and what it needs next.
#[component]
fn DraftCard(navigation: Navigation, row: DraftRow, seen: RwSignal<Seen>) -> Element {
	draft_card(navigation, row, seen, mutation_scope::<PauseAction>())
}

/// Why an action can't be paused or published, when that comes down to where it
/// stands.
fn refusal(code: &str, l10n: &L10n) -> Option<&'static str> {
	Some(match code {
		"safetyHold" => l10n.editor_safety_hold(),
		"actionNotPublished" => l10n.editor_not_published(),
		"appUnavailable" => l10n.editor_app_unavailable(),
		_ => return None,
	})
}

fn draft_card(
	navigation: Navigation,
	row: DraftRow,
	seen: RwSignal<Seen>,
	pause: MutationScope<PauseAction, DraftRow, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let id = row.id.clone();
	let view_id = row.id.clone();
	let view = navigation.clone();
	let reward_id = row.id.clone();
	let manage = navigation.clone();
	let pause_id = row.id.clone();
	let offer = offered(&row);
	let copy = needs_copy(&row).then(|| make_copy(navigation.clone(), row.id.clone()));
	// The same button as in the form.
	let draft_page = is_draft(&row).then(|| preview(navigation.clone(), row.id.clone()));
	let details = if is_draft(&row) {
		l10n.hub_edit()
	} else {
		l10n.hub_details()
	};
	let pause = mutation(
		&format!("hub.{}.pause", row.id),
		pause
			.with_on_success_async(move |args| async move {
				// Its page says whether it's paused, too.
				let page = GetAction {
					action_id: args.variables.action_id,
				};
				drop(
					args.client
						.invalidate_query(&query_scope::<GetAction>(), &page.into()),
				);
				args.client
					.invalidate_scope(&query_scope::<ListMyActions>())
					.await;
				// The editor shows the same status.
				drop(args.client.invalidate_scope(&query_scope::<GetDraft>()));
			})
			.with_on_error(move |args| {
				// The action may not stand where this list says any more.
				if refusal(args.error.message(), &l10n).is_some() {
					refresh(&args.client);
				}
			}),
	);
	// The call is remembered for the whole session. A refusal is about the action
	// as it was, so it's over with the visit, or once the action has changed.
	let before = seen.try_update_untracked(|seen| seen.insert(row.id.clone(), offer));
	if before != Some(Some(offer)) && pause.is_error() {
		pause.reset();
	}
	let label = match pause.variables().filter(|_| pause.is_pending()) {
		Some(sent) if sent.paused => l10n.hub_pausing(),
		Some(_) => l10n.hub_publishing(),
		None if offer == Some(false) => l10n.hub_publish(),
		None => l10n.hub_pause(),
	};
	// Only while the button still offers what was refused: the action can
	// change in the editor, too.
	let refused = pause
		.error()
		.filter(|_| {
			pause
				.variables()
				.is_some_and(|sent| offer == Some(sent.paused))
		})
		.map(|error| {
			chrome::Body(refusal(error.message(), &l10n).unwrap_or(l10n.error_generic()))
				.role(AriaRole::Alert)
		});
	let status = availability::standing(state(&row), row.opens_at_unix, &l10n);
	let funded = (row.rewarded && row.funded)
		.then(|| chrome::Chip(Role::Reward, l10n.editor_reward_status_funded(), seed + 4));
	let next = next_step(&row, &l10n).map(chrome::Body);
	let uptake = row.uptake.map(|uptake| {
		let line = if uptake.people_started > 0 {
			l10n.hub_uptake(uptake.people_started, uptake.verified)
		} else {
			l10n.hub_uptake_nobody().to_owned()
		};
		chrome::Label(line).test_id("uptake")
	});
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(row.title))
			.with(
				View()
					.class(theme::ROW)
					.child(Text(status).class(format!("{} {}", theme::LABEL, theme::muted())))
					.children(Fragment::new().with(funded).with(next)),
			)
			.with(uptake)
			.with(
				View()
					.class(theme::ROW)
					.child(
						chrome::Quiet::builder()
							.label(details)
							.on_press(move || {
								navigation.navigate(EditAction { action: id.clone() })
							})
							.seed(seed + 2)
							.build(),
					)
					.children(row.has_escrow.then(|| {
						chrome::Quiet::builder()
							.label(l10n.hub_reward())
							.on_press(move || {
								manage.navigate(Action {
									action: reward_id.clone(),
								})
							})
							.seed(seed + 6)
							.build()
					}))
					.children(offer.map(|paused| {
						if pause.is_pending() {
							return chrome::Waiting(label, false);
						}
						chrome::Quiet::builder()
							.label(label)
							.on_press(move || {
								if !pause.is_pending() {
									pause.mutate(PauseAction {
										action_id: pause_id.clone(),
										paused,
									});
								}
							})
							.seed(seed + 3)
							.build()
					}))
					.children(copy.map(|copy| {
						chrome::Quiet::builder()
							.label(l10n.hub_copy())
							.on_press(copy)
							.seed(seed + 3)
							.build()
					}))
					.child(match draft_page {
						Some(preview) => {
							chrome::Quiet(l10n.editor_preview(), preview, false, seed + 5)
						}
						None => chrome::Quiet::builder()
							.label(l10n.hub_view())
							.on_press(move || {
								view.navigate(Action {
									action: view_id.clone(),
								})
							})
							.seed(seed + 5)
							.build(),
					}),
			)
			.with(refused),
	)
}

#[cfg(test)]
mod tests {
	use std::sync::{Arc, Mutex};

	use super::*;
	use leptoskit::query::QueryClient;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::CopyAction;
	use crate::model::ActionAvailability;
	use crate::model::ActionDetail;
	use crate::model::ActionUptake;
	use crate::model::PayoutsTaken;
	use crate::ops::CountWaitingAppeals;
	use crate::partner_test::{
		Visit, any_action, assert_link, assert_one_request_per_press, button, tester,
	};

	fn row(id: &str, uptake: Option<ActionUptake>) -> DraftRow {
		DraftRow {
			id: id.into(),
			title: format!("Visit the {id}"),
			rewarded: false,
			funded: false,
			has_escrow: false,
			live: uptake.is_some(),
			paused: false,
			availability: None,
			closed_for_good: false,
			blocked_by: None,
			opens_at_unix: None,
			uptake,
		}
	}

	fn uptake(people_started: i64, verified: i64) -> ActionUptake {
		ActionUptake {
			people_started,
			verified,
			..ActionUptake::default()
		}
	}

	fn screen(rows: Vec<DraftRow>) -> (WidgetTester, Navigation) {
		crate::test_runtime::install();
		let navigation = Navigation::new(Route::Create);
		let router = navigation.clone();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		owner.with(|| {
			shared.provide();
			use_query_client().set_query_data(
				&query_scope::<ListMyActions>(),
				ListMyActions {}.into(),
				rows,
			);
		});
		let ui = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &router))
			},
			320.0,
			2400.0,
		)
		.unwrap();
		(ui, navigation)
	}

	#[test]
	fn create_leads_to_the_guide_for_creators() {
		let (mut ui, _) = screen(Vec::new());
		ui.pump();
		assert!(ui.find(&Finder::text("New to this?")).is_ok());
		assert_link(&ui, "Read the guide for creators", chrome::CREATOR_GUIDE);
	}

	#[test]
	fn one_line_says_whether_people_take_an_action_up() {
		for (counts, words) in [
			(uptake(0, 0), "Nobody else has started this."),
			(uptake(1, 0), "1 person started, none verified yet"),
			(uptake(1, 1), "1 person started, 1 verified completion"),
			// Someone can come back to a daily action.
			(uptake(2, 9), "2 people started, 9 verified completions"),
		] {
			let (mut ui, _) = screen(vec![row("bridge", Some(counts))]);
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 2400.0).unwrap();
				ui.pump();
				let title = ui.find(&Finder::text("Visit the bridge")).unwrap().frame;
				let line = ui.find(&Finder::text(words)).unwrap().frame;
				assert!(title.y + title.height <= line.y, "{line:?}");
				assert!(line.x >= 16.0 && line.x + line.width <= width - 16.0);
			}
			assert_eq!(ui.find_all(&Finder::test_id("uptake")).len(), 1);
		}
	}

	#[test]
	fn a_draft_or_an_older_answer_says_nothing_about_uptake() {
		let mut older = row("bridge", None);
		older.live = true;
		let (ui, _) = screen(vec![
			row("gate", None),
			older,
			row("oak", Some(uptake(3, 1))),
		]);
		assert_eq!(ui.find_all(&Finder::test_id("uptake")).len(), 1);
		ui.find(&Finder::text("3 people started, 1 verified completion"))
			.unwrap();
	}

	#[test]
	fn appeals_that_wait_move_above_the_actions_and_say_how_many() {
		let appeals = || query_scope::<CountWaitingAppeals>();
		let mut page = Visit::open(Route::Create, |client| answers(client, false));
		let y = |page: &Visit, finder: &Finder| page.ui.find(finder).unwrap().frame.y;
		let actions = Finder::text("Your actions");
		// Before the server says anything, with none, and with some.
		for (count, says) in [
			(None, None),
			(Some(0), None),
			(Some(1), Some("1 appeal is waiting for your answer")),
			(Some(2), Some("2 appeals are waiting for your answer")),
			(Some(0), None),
		] {
			if let Some(count) = count {
				let asked = CountWaitingAppeals {};
				page.client.set_query_data(&appeals(), asked.into(), count);
				page.ui.pump();
			}
			assert_eq!(page.state("Open appeals").len(), 1, "{count:?}");
			let above = y(&page, &button("Open appeals")) < y(&page, &actions);
			assert_eq!(above, says.is_some(), "{count:?}");
			let usual = usize::from(says.is_none());
			assert_eq!(page.shows("Appeals on your actions"), usual, "{count:?}");
			for sentence in [
				"1 appeal is waiting for your answer",
				"2 appeals are waiting for your answer",
			] {
				let shown = usize::from(says == Some(sentence));
				assert_eq!(page.shows(sentence), shown, "{count:?}: {sentence}");
			}
		}
	}

	/// Which changes the only card on the screen has a button for.
	fn changes(ui: &WidgetTester) -> Vec<&'static str> {
		let has = |name: &&str| ui.find(&button(name)).is_ok();
		["Pause", "Publish"].into_iter().filter(has).collect()
	}

	#[test]
	fn a_card_says_when_its_action_opens_in_the_creators_own_time() {
		crate::test_runtime::set_clock(1_798_231_585_000);
		let _here = crate::zone::somewhere::set_zone("Asia/Kolkata");
		let (ui, _) = screen(vec![DraftRow {
			live: true,
			availability: Some(ActionAvailability::NotYetOpen),
			opens_at_unix: Some(1_798_318_800),
			..row("bridge", None)
		}]);
		ui.find(&Finder::text("Opens 27 December, 02:30")).unwrap();
	}

	#[test]
	fn a_card_says_where_its_action_stands_and_offers_only_what_works() {
		use ActionAvailability::{
			AppUnavailable, Closed, Completed, Draft, Full, Held, NotYetOpen, Open, Paused,
		};
		const HELD: &str = "We've hidden this action for safety. Its page says why.";
		const PAUSE: &[&str] = &["Pause"];
		const PUBLISH: &[&str] = &["Publish"];

		// What its creator did with it, and where the server says it stands.
		for (live, paused, stands, says, offers) in [
			(false, false, Draft, "Draft", &[][..]),
			(true, false, Open, "Live", PAUSE),
			(
				true,
				false,
				NotYetOpen,
				"Opens 26 December, 21:00 UTC",
				PAUSE,
			),
			(false, true, Paused, "Paused", PUBLISH),
			// Neither change would open it again, or close it any further.
			(true, false, Closed, "Ended", &[]),
			(false, true, Closed, "Ended", &[]),
			(true, false, Full, "This action is full", &[]),
			(false, true, Full, "This action is full", &[]),
			(false, false, Completed, "Ended", &[]),
			// It would be live again after the review. Publishing is refused.
			(true, false, Held, HELD, PAUSE),
			(false, true, Held, HELD, &[]),
			(false, false, Held, HELD, &[]),
			(
				true,
				false,
				AppUnavailable,
				"Its App can't confirm it",
				PAUSE,
			),
		] {
			crate::test_runtime::set_clock(1_798_231_585_000);
			let (mut ui, _) = screen(vec![DraftRow {
				live,
				paused,
				availability: Some(stands),
				opens_at_unix: Some(1_798_318_800),
				..row("bridge", None)
			}]);
			assert_eq!(changes(&ui), offers, "{stands:?}, paused: {paused}");
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 2400.0).unwrap();
				ui.pump();
				let title = ui.find(&Finder::text("Visit the bridge")).unwrap().frame;
				let line = ui.find(&Finder::text(says)).unwrap().frame;
				assert!(title.y + title.height <= line.y, "{stands:?}: {line:?}");
				assert!(line.x >= 16.0 && line.x + line.width <= width - 16.0);
			}
		}
	}

	/// How often the only card on the screen has "Edit", "Details" and "Make a
	/// copy".
	fn opens_or_copies(ui: &WidgetTester) -> [usize; 3] {
		["Edit", "Details", "Make a copy"].map(|name| ui.find_all(&button(name)).len())
	}

	#[test]
	fn only_a_draft_is_edited_and_only_what_is_over_is_copied_from_here() {
		use ActionAvailability::{
			AppUnavailable, Closed, Completed, Draft, Full, Held, NotYetOpen, Open, Paused,
		};
		for (live, paused, stands, offers) in [
			(false, false, Draft, [1, 0, 0]),
			(true, false, Open, [0, 1, 0]),
			(true, false, NotYetOpen, [0, 1, 0]),
			(false, true, Paused, [0, 1, 0]),
			(true, false, AppUnavailable, [0, 1, 0]),
			(true, false, Closed, [0, 1, 1]),
			(false, true, Closed, [0, 1, 1]),
			(true, false, Full, [0, 1, 1]),
			(false, true, Full, [0, 1, 1]),
			(false, false, Completed, [0, 1, 1]),
			(true, false, Held, [0, 1, 0]),
			(false, true, Held, [0, 1, 0]),
			// Its creator can still change it while it's under review.
			(false, false, Held, [1, 0, 0]),
		] {
			let (mut ui, navigation) = screen(vec![DraftRow {
				live,
				paused,
				availability: Some(stands),
				..row("bridge", None)
			}]);
			assert_eq!(
				opens_or_copies(&ui),
				offers,
				"{stands:?}, live: {live}, paused: {paused}"
			);
			let action = || "bridge".to_owned();
			for (name, opens) in [
				("Edit", Route::EditAction(EditAction { action: action() })),
				(
					"Details",
					Route::EditAction(EditAction { action: action() }),
				),
				(
					"Make a copy",
					Route::CopyAction(CopyAction { action: action() }),
				),
			] {
				let Ok(found) = ui.find(&button(name)) else {
					continue;
				};
				let frame = found.frame;
				assert!(frame.height >= 44.0 && frame.x + frame.width <= 304.0);
				ui.tap(&button(name)).unwrap();
				assert_eq!(navigation.current(), opens, "{stands:?}");
				assert!(navigation.back());
				ui.pump();
			}
		}
	}

	/// Its dates are fixed and its reward may have ended, so only a new action is
	/// left. It stays that way once the money is back.
	#[test]
	fn a_draft_that_closed_for_good_is_copied_from_here() {
		use ActionAvailability::{Draft, Held};

		for (stands, closed_for_good, has_escrow, offers) in [
			(Draft, true, true, [1, 0, 1]),
			(Draft, true, false, [1, 0, 1]),
			// This one waits to be published.
			(Draft, false, true, [1, 0, 0]),
			// Like every other action that's under review.
			(Held, true, true, [1, 0, 0]),
		] {
			let (mut ui, navigation) = screen(vec![DraftRow {
				availability: Some(stands),
				closed_for_good,
				has_escrow,
				..row("bridge", None)
			}]);
			let case = format!("{stands:?}, {closed_for_good}, {has_escrow}");
			assert_eq!(opens_or_copies(&ui), offers, "{case}");
			assert!(changes(&ui).is_empty(), "{case}");
			if offers[2] == 1 {
				ui.tap(&button("Make a copy")).unwrap();
				let copy = CopyAction {
					action: "bridge".into(),
				};
				assert_eq!(navigation.current(), copy.into(), "{case}");
			}
		}
	}

	const READY: &str = "Your reward is ready. Publish the action so that people can start.";
	const NEEDS_FUNDING: &str = "The reward needs funding before this action can go live.";
	const FUNDED: &str = "Locked in escrow";

	/// The money is there and nobody can start, so publishing is what's left. It
	/// isn't once the reward has ended or the action closed, or under review.
	#[test]
	fn a_draft_whose_reward_is_paid_for_says_to_publish_it() {
		use ActionAvailability::{Closed, Draft, Held, Open, Paused};

		for (stands, rewarded, funded, closed_for_good, says) in [
			(Draft, true, true, false, [1, 1, 0]),
			(Draft, true, false, false, [0, 0, 1]),
			(Draft, false, false, false, [0, 0, 0]),
			// It ended, or its escrow was closed: the server says neither.
			(Draft, false, false, true, [0, 0, 0]),
			(Draft, true, true, true, [0, 1, 0]),
			(Held, true, true, false, [0, 1, 0]),
			(Open, true, true, false, [0, 1, 0]),
			(Paused, true, true, false, [0, 1, 0]),
			(Closed, true, true, false, [0, 1, 0]),
		] {
			let (mut ui, _) = screen(vec![DraftRow {
				rewarded,
				funded,
				has_escrow: true,
				live: matches!(stands, Open | Closed),
				paused: stands == Paused,
				availability: Some(stands),
				closed_for_good,
				..row("bridge", None)
			}]);
			let shown =
				[READY, FUNDED, NEEDS_FUNDING].map(|text| ui.find_all(&Finder::text(text)).len());
			assert_eq!(
				shown, says,
				"{stands:?}, {rewarded}, {funded}, {closed_for_good}"
			);
			if says[0] == 0 {
				continue;
			}
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 2400.0).unwrap();
				ui.pump();
				let chip = ui.find(&Finder::text(FUNDED)).unwrap().frame;
				let line = ui.find(&Finder::text(READY)).unwrap().frame;
				assert!(chip.y + chip.height <= line.y, "{line:?}");
				assert!(line.x >= 16.0 && line.x + line.width <= width - 16.0);
			}
		}
	}

	/// One line, which is what to do next. Neither funding nor publishing would
	/// work before that.
	#[test]
	fn a_draft_that_cannot_go_live_says_why_and_what_to_do() {
		use DraftBlock::{
			AppUnavailable, AppUnavailableLocked, Closed, FundingUnsettled, Other, RewardEnded,
		};
		const CLOSED: &str =
			"Its closing date has passed. Choose a later one before you publish it.";
		const CLOSED_TAKE_BACK: &str = "It closed before it was published. Take your money back \
			under “Your reward”, then make a copy to post it again.";
		const CLOSED_COPY: &str =
			"It closed before it was published. Make a copy to post it again.";
		const REWARD_ENDED: &str =
			"Its reward's end date has passed. Choose a later one before you fund it.";
		const APP: &str = "Its App can't confirm it, so it can't go live. Check the App, or choose \
			another one.";
		const APP_TAKE_BACK: &str = "Its App can't confirm it, so it can't go live. Check the App, \
			or take your money back under “Your reward” and make a copy.";
		const APP_COPY: &str = "Its App can't confirm it, so it can't go live. Check the App, or \
			make a copy with another one.";
		const FUNDING: &str = "It can't go live as it is, and it can't change while its funding \
			is being checked. Open it to see whether your money arrived.";
		const LINES: [&str; 10] = [
			CLOSED,
			CLOSED_TAKE_BACK,
			CLOSED_COPY,
			REWARD_ENDED,
			APP,
			APP_TAKE_BACK,
			APP_COPY,
			FUNDING,
			READY,
			NEEDS_FUNDING,
		];
		// Whether it's rewarded, funded, and can hold money in escrow.
		const UNPAID: [bool; 3] = [false, false, false];
		const UNFUNDED: [bool; 3] = [true, false, false];
		const RUNNING: [bool; 3] = [true, true, true];
		const ENDED: [bool; 3] = [false, false, true];
		const TAKEN_BACK: [bool; 3] = UNPAID;

		for (block, closed_for_good, reward, says, copies) in [
			(Closed, false, UNPAID, Some(CLOSED), 0),
			(Closed, false, UNFUNDED, Some(CLOSED), 0),
			(Closed, true, RUNNING, Some(CLOSED_TAKE_BACK), 1),
			(Closed, true, ENDED, Some(CLOSED_TAKE_BACK), 1),
			(Closed, true, TAKEN_BACK, Some(CLOSED_COPY), 1),
			(RewardEnded, false, UNFUNDED, Some(REWARD_ENDED), 0),
			(AppUnavailable, false, UNPAID, Some(APP), 0),
			(AppUnavailable, false, UNFUNDED, Some(APP), 0),
			(AppUnavailableLocked, false, RUNNING, Some(APP_TAKE_BACK), 1),
			(AppUnavailableLocked, false, ENDED, Some(APP_TAKE_BACK), 1),
			(AppUnavailableLocked, false, TAKEN_BACK, Some(APP_COPY), 1),
			(FundingUnsettled, false, UNFUNDED, Some(FUNDING), 0),
			// A newer server knows why, so this build at least promises nothing.
			(Other, false, RUNNING, None, 0),
			(Other, false, UNFUNDED, None, 0),
		] {
			let [rewarded, funded, has_escrow] = reward;
			let (mut ui, _) = screen(vec![DraftRow {
				rewarded,
				funded,
				has_escrow,
				availability: Some(ActionAvailability::Draft),
				closed_for_good,
				blocked_by: Some(block),
				..row("bridge", None)
			}]);
			let case = format!("{block:?}, {closed_for_good}, {reward:?}");
			let count = |text: &str| ui.find_all(&Finder::text(text)).len();
			for line in LINES {
				assert_eq!(
					count(line),
					usize::from(says == Some(line)),
					"{case}: {line}"
				);
			}
			assert_eq!(count("Draft"), 1, "{case}");
			assert_eq!(count(FUNDED), usize::from(funded), "{case}");
			assert_eq!(opens_or_copies(&ui), [1, 0, copies], "{case}");
			let manages = ui.find_all(&button("Your reward")).len();
			assert_eq!(manages, usize::from(has_escrow), "{case}");
			assert!(changes(&ui).is_empty(), "{case}");
			let Some(says) = says else {
				continue;
			};
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 2400.0).unwrap();
				ui.pump();
				let line = ui.find(&Finder::text(says)).unwrap().frame;
				assert!(line.x >= 16.0 && line.x + line.width <= width - 16.0);
				let edit = ui.find(&button("Edit")).unwrap().frame;
				assert!(line.y + line.height <= edit.y, "{case}: {line:?}");
				if funded {
					let chip = ui.find(&Finder::text(FUNDED)).unwrap().frame;
					assert!(chip.y + chip.height <= line.y, "{case}: {line:?}");
				}
			}
		}
	}

	/// The answer calls both of them held.
	#[test]
	fn a_completed_action_that_is_held_is_not_edited_like_a_draft() {
		for (uptake, offers) in [(None, [1, 0, 0]), (Some(uptake(2, 1)), [0, 1, 0])] {
			let (ui, _) = screen(vec![DraftRow {
				live: false,
				availability: Some(ActionAvailability::Held),
				..row("bridge", uptake)
			}]);
			assert_eq!(opens_or_copies(&ui), offers, "{uptake:?}");
		}
	}

	/// It only knows what the creator did with the action, so the card says and
	/// offers what it always did.
	#[test]
	fn an_answer_from_an_older_server_is_read_as_before() {
		for (live, paused, says, offers) in [
			(false, false, "Draft", &[][..]),
			(true, false, "Live", &["Pause"]),
			(false, true, "Paused", &["Publish"]),
		] {
			let older = serde_json::json!({
				"id": "bridge", "title": "Visit the bridge", "rewarded": false,
				"funded": false, "live": live, "paused": paused,
			});
			let (ui, _) = screen(vec![serde_json::from_value(older).unwrap()]);
			assert!(ui.find(&Finder::text(says)).is_ok(), "{says}");
			assert_eq!(changes(&ui), offers, "{says}");
			let draft = usize::from(!live && !paused);
			assert_eq!(opens_or_copies(&ui), [draft, 1 - draft, 0], "{says}");
		}
		for (funded, says) in [(false, NEEDS_FUNDING), (true, READY)] {
			let older = serde_json::json!({
				"id": "bridge", "title": "Visit the bridge", "rewarded": true,
				"funded": funded, "live": false,
			});
			let (ui, _) = screen(vec![serde_json::from_value(older).unwrap()]);
			assert!(ui.find(&Finder::text(says)).is_ok(), "{says}");
			assert_eq!(opens_or_copies(&ui), [1, 0, 0], "{says}");
		}
	}

	/// The action's page keeps what it read for a while, and says there whether
	/// the action is paused.
	#[test]
	fn pausing_or_resuming_makes_the_page_of_that_action_ask_again() {
		for (paused, button) in [(false, "Pause"), (true, "Publish")] {
			crate::test_runtime::install();
			let owner = Owner::new();
			let shared = crate::Shared::new();
			let page = |id: &str| GetAction {
				action_id: id.into(),
			};
			let read = ActionDetail {
				paused,
				..any_action()
			};
			let pages = query_scope::<GetAction>();
			let client = owner.with(|| {
				shared.provide();
				use_query_client()
			});
			for id in ["bridge", "gate"] {
				client.set_query_data(&pages, page(id).into(), read.clone());
			}
			let old = |id: &str| {
				let state = client.get_query_state(&pages, &page(id).into()).unwrap();
				state.meta.is_invalidated
			};
			let navigation = Navigation::new(Route::Create);
			let mut ui = WidgetTester::new(
				move || {
					owner.cleanup();
					owner.with(|| {
						let mut shown = row("bridge", Some(uptake(0, 0)));
						(shown.live, shown.paused) = (!paused, paused);
						let server = MutationScope::new(|change: PauseAction| {
							let mut saved = row(&change.action_id, None);
							(saved.live, saved.paused) = (!change.paused, change.paused);
							std::future::ready(Ok::<_, FnError>(saved))
						});
						draft_card(navigation.clone(), shown, RwSignal::default(), server)
					})
				},
				390.0,
				844.0,
			)
			.unwrap();
			assert!(!old("bridge"));
			ui.tap(&Finder::aria_role(AriaRole::Button, button))
				.unwrap();
			crate::test_runtime::settle();
			assert!(old("bridge"), "{button}");
			assert!(!old("gate"), "{button}");
		}
	}

	#[test]
	fn a_reward_with_money_in_it_opens_from_the_hub_even_after_it_ends() {
		let taken = Some(ActionUptake {
			payouts: Some(PayoutsTaken {
				taken: 3,
				total: 10,
			}),
			..uptake(4, 3)
		});
		let reward = Finder::aria_role(AriaRole::Button, "Your reward");
		for (rewarded, funded, has_escrow, uptake) in [
			// On offer, before and after it went live.
			(true, true, true, None),
			(true, true, true, taken),
			// Ended, also when the action never went live.
			(false, false, true, taken),
			(false, false, true, None),
			// The money is back, and the page still counts what was taken.
			(false, false, false, taken),
			(true, false, false, None),
			(false, false, false, Some(uptake(4, 3))),
		] {
			let (mut ui, navigation) = screen(vec![DraftRow {
				rewarded,
				funded,
				has_escrow,
				..row("bridge", uptake)
			}]);
			assert_eq!(
				ui.find(&reward).is_ok(),
				has_escrow,
				"{rewarded} {uptake:?}"
			);
			if has_escrow {
				let frame = ui.find(&reward).unwrap().frame;
				assert!(frame.height >= 44.0 && frame.x + frame.width <= 304.0);
				ui.tap(&reward).unwrap();
				assert_eq!(
					navigation.current(),
					Route::Action(Action {
						action: "bridge".into()
					})
				);
			}
		}
	}

	#[test]
	fn each_action_opens_its_own_page() {
		let draft = row("bridge", None);
		let held = Some(ActionAvailability::Held);
		for (row, name, other) in [
			(draft.clone(), "Preview", "View action"),
			// Its creator can still change it while it's under review.
			(
				DraftRow {
					availability: held,
					..draft
				},
				"Preview",
				"View action",
			),
			(row("bridge", Some(uptake(0, 0))), "View action", "Preview"),
		] {
			let (mut ui, navigation) = screen(vec![row]);
			assert!(ui.find_all(&button(other)).is_empty(), "{other}");
			let view = button(name);
			let frame = ui.find(&view).unwrap().frame;
			assert!(frame.height >= 44.0 && frame.x + frame.width <= 304.0);
			ui.tap(&view).unwrap();
			assert_eq!(
				navigation.current(),
				Route::Action(Action {
					action: "bridge".into()
				})
			);
		}
	}

	fn answers(client: &QueryClient, paused: bool) {
		let rows = ["bridge", "gate"].map(|id| DraftRow {
			live: !paused,
			paused,
			..row(id, Some(uptake(0, 0)))
		});
		client.set_query_data(
			&query_scope::<ListMyActions>(),
			ListMyActions {}.into(),
			rows.into(),
		);
	}

	const FAILED: &str = "Something went wrong. Try again in a moment.";

	#[test]
	fn one_press_pauses_or_publishes_once_and_says_so_until_the_answer() {
		assert_one_request_per_press::<PauseAction>(
			|| Visit::open(Route::Create, |client| answers(client, false)),
			&["Pause"],
			"Pausing…",
			FAILED,
		);
		assert_one_request_per_press::<PauseAction>(
			|| Visit::open(Route::Create, |client| answers(client, true)),
			&["Publish"],
			"Publishing…",
			FAILED,
		);
	}

	#[test]
	fn an_action_whose_app_is_off_says_what_to_do_about_it() {
		let mut ui = tester(|| {
			let paused = DraftRow {
				paused: true,
				..row("bridge", None)
			};
			let server = MutationScope::new(|_: PauseAction| {
				let refusal = FnError::Invalid("appUnavailable".into());
				std::future::ready(Err::<DraftRow, _>(refusal))
			});
			let navigation = Navigation::new(Route::Create);
			let seen = remember_keyed("hub.seen", Seen::new);
			draft_card(navigation, paused, seen, server)
		});
		ui.tap(&button("Publish")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		let said = "The App that confirms this action can't do that right now. Check it under \
			Your Apps, or post a new action with another App.";
		ui.find(&Finder::aria_role(AriaRole::Alert, said)).unwrap();
		assert!(ui.find_all(&Finder::text(FAILED)).is_empty());
	}

	#[test]
	fn an_action_that_stands_elsewhere_by_now_is_read_again() {
		for (code, says, again) in [
			(
				"actionNotPublished",
				"This action isn't live, so there's nothing to pause or restart.",
				true,
			),
			(
				"safetyHold",
				"We've hidden this action for safety, so it can't go live. Its page says why.",
				true,
			),
			("private diagnostic", FAILED, false),
		] {
			let queries = Arc::new(Mutex::new(None::<QueryClient>));
			let known = queries.clone();
			let mut ui = tester(move || {
				known.lock().unwrap().get_or_insert_with(|| {
					let client = use_query_client();
					answers(&client, false);
					client
				});
				let server = MutationScope::new(move |_: PauseAction| {
					let refusal = FnError::Server(code.into());
					std::future::ready(Err::<DraftRow, _>(refusal))
				});
				let live = DraftRow {
					live: true,
					..row("bridge", None)
				};
				let seen = remember_keyed("hub.seen", Seen::new);
				draft_card(Navigation::new(Route::Create), live, seen, server)
			});
			ui.tap(&button("Pause")).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			let said = Finder::aria_role(AriaRole::Alert, says);
			assert_eq!(ui.find_all(&said).len(), 1, "{code}: {}", ui.tree());
			let client = queries.lock().unwrap().clone().unwrap();
			let list =
				client.get_query_state(&query_scope::<ListMyActions>(), &ListMyActions {}.into());
			assert_eq!(list.unwrap().meta.is_invalidated, again, "{code}");
		}
	}

	#[test]
	fn a_refusal_goes_once_the_action_changed_some_other_way() {
		let mut page = Visit::open(Route::Create, |client| answers(client, true));
		page.press("Publish", 0);
		page.answer();
		assert_eq!(page.shows(FAILED), 1);
		answers(&page.client, false);
		page.ui.pump();
		assert_eq!((page.state("Pause").len(), page.shows(FAILED)), (2, 0));
		// It was paused again since, and nobody has pressed anything here.
		answers(&page.client, true);
		page.ui.pump();
		assert_eq!((page.state("Publish").len(), page.shows(FAILED)), (2, 0));
	}

	/// The answer that comes next says why, and there's nothing left to press.
	#[test]
	fn a_refusal_goes_once_the_change_is_not_offered_any_more() {
		let stands = |client: &QueryClient, availability| {
			let paused = DraftRow {
				paused: true,
				availability: Some(availability),
				..row("bridge", Some(uptake(0, 0)))
			};
			client.set_query_data(
				&query_scope::<ListMyActions>(),
				ListMyActions {}.into(),
				vec![paused],
			);
		};
		let mut page = Visit::open(Route::Create, |_| {});
		stands(&page.client, ActionAvailability::Paused);
		page.ui.pump();
		page.press("Publish", 0);
		page.answer();
		assert_eq!(page.shows(FAILED), 1);
		stands(&page.client, ActionAvailability::Held);
		page.ui.pump();
		assert_eq!((page.state("Publish").len(), page.shows(FAILED)), (0, 0));
		// The review is over, and nobody has pressed anything since.
		stands(&page.client, ActionAvailability::Paused);
		page.ui.pump();
		assert_eq!((page.state("Publish").len(), page.shows(FAILED)), (1, 0));
	}

	#[test]
	fn a_refusal_is_not_repeated_on_the_next_visit() {
		let mut page = Visit::open(Route::Create, |client| answers(client, true));
		page.press("Publish", 0);
		page.answer();
		assert_eq!(page.shows(FAILED), 1);
		// She publishes it in the editor and pauses it there, all while the hub
		// is out of sight.
		page.leave();
		page.enter();
		assert_eq!((page.state("Publish").len(), page.shows(FAILED)), (2, 0));
	}
}
