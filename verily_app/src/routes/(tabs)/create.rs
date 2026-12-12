//! The creator's notebook, `/create`: drafts, live/paused actions, appeals,
//! and partner Verily Apps.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit::view;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::DraftRow;
use crate::ops::ListMyActions;
use crate::ops::PauseAction;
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
	view! {
		<chrome::Page>
			<View class="flex flex-row flex-wrap items-center gap-4">
				<View class="grow shrink basis-72 min-w-0">
					<chrome::Heading text=l10n.hub_title() body=l10n.hub_subtitle() />
				</View>
				<View class="grow shrink basis-56 min-w-0">
					<chrome::Primary
						label=l10n.hub_post_action()
						on_press=move || post.navigate(NewAction)
						seed=301
					/>
				</View>
			</View>
			<View>
				<View class="pb-3">
					<chrome::Title text=l10n.hub_actions_heading() />
				</View>
				{Show(
					move || rows.is_loading(),
					move || view! { <chrome::Loading text=l10n.hub_loading() /> },
				)}
				{Show(
					move || rows.is_error(),
					move || {
						view! {
							<chrome::Failed
								title=l10n.hub_load_failed_title()
								retry=l10n.dialog_retry()
								on_retry=move || {
									rows.refetch();
								}
							/>
						}
					},
				)}
				{Show(
					move || rows.data().is_some_and(|list| list.is_empty()),
					move || {
						view! {
							<chrome::Card seed=303>
								<View class="flex flex-row flex-wrap items-center gap-4">
									<View class="grow shrink basis-60 min-w-0 items-center">
										{sketches::place_map(309)}
									</View>
									<View class="grow shrink basis-64 min-w-0 gap-3">
										<chrome::Title text=l10n.hub_empty_title() />
										<chrome::Body text=l10n.hub_empty_body() />
									</View>
								</View>
							</chrome::Card>
						}
					},
				)}
				{For(
					move || rows.data().unwrap_or_default(),
					|row: &DraftRow| row.id.clone(),
					move |row| view! {
						<View class="grow shrink basis-80 min-w-0">
							<DraftCard navigation=navigation.clone() row=row />
						</View>
					},
				).class("flex flex-row flex-wrap items-start gap-3")}
			</View>
			<View class="flex flex-row flex-wrap items-start gap-6">
				<View class="grow shrink basis-64 min-w-0 gap-3">
					<chrome::Title text=l10n.hub_appeals_heading() />
					<chrome::Muted text=l10n.hub_appeals_body() />
					<chrome::Quiet
						label=l10n.hub_appeals_open()
						on_press=move || appeals.navigate(Route::Appeals)
						seed=305
					/>
				</View>
				<View class="grow shrink basis-64 min-w-0 gap-3">
					<chrome::Title text=l10n.hub_apps_heading() />
					<chrome::Muted text=l10n.hub_apps_intro() />
					<chrome::Quiet
						label=l10n.hub_apps_open()
						on_press=move || apps.navigate(Route::Apps)
						seed=307
					/>
				</View>
			</View>
		</chrome::Page>
	}
}

/// One of the creator's actions, with what it needs next.
#[component]
fn DraftCard(navigation: Navigation, row: DraftRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let id = row.id.clone();
	let pause_id = row.id.clone();
	let is_paused = row.paused;
	let pause = use_mutation(mutation_scope::<PauseAction>().with_on_success_async(
		move |args| async move {
			args.client
				.invalidate_scope(&query_scope::<ListMyActions>())
				.await;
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
			view! { <chrome::Chip role=Role::Reward text=l10n.editor_reward_status_funded() seed=seed + 4 /> }
		} else {
			view! { <chrome::Body text=l10n.hub_reward_needs_funding() /> }
		}
	});
	view! {
		<chrome::Card seed=seed>
			<chrome::Title text=row.title />
			<View class=theme::ROW>
				<Text class=format!("{} {}", theme::LABEL, theme::muted())>{status}</Text>
				{reward}
			</View>
			<View class=theme::ROW>
				<chrome::Quiet
					label=l10n.hub_edit()
					on_press=move || navigation.navigate(EditAction { action: id.clone() })
					seed=seed + 2
				/>
				{(row.live || row.paused).then(|| {
					let label = if is_paused {
						l10n.hub_publish()
					} else {
						l10n.hub_pause()
					};
					view! {
						<chrome::Quiet
							label=label
							disabled=pause.is_pending()
							on_press=move || {
								pause.mutate(PauseAction {
									action_id: pause_id.clone(),
									paused: !is_paused,
								});
							}
							seed=seed + 3
						/>
					}
				})}
			</View>
		</chrome::Card>
	}
}
