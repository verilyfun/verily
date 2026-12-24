//! The creator's notebook, `/create`: drafts, live/paused actions, appeals,
//! and partner Verily Apps.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::DraftRow;
use crate::ops::GetDraft;
use crate::ops::ListMyActions;
use crate::ops::PauseAction;
use crate::routes::Action;
use crate::routes::EditAction;
use crate::routes::Navigation;
use crate::routes::NewAction;
use crate::routes::Route;
use crate::theme;
use crate::theme::Role;

/// Drafts, live/paused actions, and links to creator tools.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let rows = use_rpc_query(|| ListMyActions {});
	let post = navigation.clone();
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
									.on_press(move || post.navigate(NewAction))
									.seed(301)
									.build(),
							),
						),
				)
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
										.child(DraftCard(navigation.clone(), row))
								},
							)
							.class("flex flex-row flex-wrap items-start gap-3"),
						),
				)
				.with(
					View()
						.class("flex flex-row flex-wrap items-start gap-6")
						.child(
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
								),
						)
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
						),
				),
		)
		.build()
}

/// One of the creator's actions, with how it's going and what it needs next.
#[component]
fn DraftCard(navigation: Navigation, row: DraftRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let id = row.id.clone();
	let view_id = row.id.clone();
	let view = navigation.clone();
	let pause_id = row.id.clone();
	let is_paused = row.paused;
	let pause = use_mutation(mutation_scope::<PauseAction>().with_on_success_async(
		move |args| async move {
			args.client
				.invalidate_scope(&query_scope::<ListMyActions>())
				.await;
			// The editor shows the same status.
			drop(args.client.invalidate_scope(&query_scope::<GetDraft>()));
		},
	));
	let status = if row.paused {
		l10n.hub_status_paused()
	} else if row.live {
		l10n.hub_status_live()
	} else {
		l10n.hub_status_draft()
	};
	let reward = row.rewarded.then(|| {
		if row.funded {
			chrome::Chip(Role::Reward, l10n.editor_reward_status_funded(), seed + 4)
		} else {
			chrome::Body(l10n.hub_reward_needs_funding())
		}
	});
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
					.children(Fragment::new().with(reward)),
			)
			.with(uptake)
			.with(
				View()
					.class(theme::ROW)
					.child(
						chrome::Quiet::builder()
							.label(l10n.hub_edit())
							.on_press(move || {
								navigation.navigate(EditAction { action: id.clone() })
							})
							.seed(seed + 2)
							.build(),
					)
					.children((row.live || row.paused).then(|| {
						let label = if is_paused {
							l10n.hub_publish()
						} else {
							l10n.hub_pause()
						};
						chrome::Quiet::builder()
							.label(label)
							.disabled(pause.is_pending())
							.on_press(move || {
								pause.mutate(PauseAction {
									action_id: pause_id.clone(),
									paused: !is_paused,
								});
							})
							.seed(seed + 3)
							.build()
					}))
					.child(
						chrome::Quiet::builder()
							.label(l10n.hub_view())
							.on_press(move || {
								view.navigate(Action {
									action: view_id.clone(),
								})
							})
							.seed(seed + 5)
							.build(),
					),
			),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::model::ActionUptake;

	fn row(id: &str, uptake: Option<ActionUptake>) -> DraftRow {
		DraftRow {
			id: id.into(),
			title: format!("Visit the {id}"),
			rewarded: false,
			funded: false,
			live: uptake.is_some(),
			paused: false,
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
	fn an_action_opens_as_a_participant_sees_it() {
		for counts in [None, Some(uptake(0, 0))] {
			let (mut ui, navigation) = screen(vec![row("bridge", counts)]);
			let view = Finder::aria_role(AriaRole::Button, "View as a participant");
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
}
