//! Appeals management, `/appeals`: participant appeals and the creator/reviewer
//! appeals queue.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit::view;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::AppealItem;
use crate::model::AppealStatus;
use crate::ops::ListMyAppeals;
use crate::ops::ListReviewAppeals;
use crate::ops::ResolveAppeal;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// Participant appeals and open appeals waiting for review.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let review_appeals = use_rpc_query(|| ListReviewAppeals {});
	let my_appeals = use_rpc_query(|| ListMyAppeals {});
	view! {
		<chrome::Page>
			<chrome::Heading text=l10n.appeals_title() body=l10n.hub_appeals_body() />
			<View>
				{Show(
					move || review_appeals.is_loading() || my_appeals.is_loading(),
					move || {
						view! {
							<View class="pb-3">
								<chrome::Loading text=l10n.appeals_loading() />
							</View>
						}
					},
				)}
				{Show(
					move || review_appeals.is_error() || my_appeals.is_error(),
					move || {
						view! {
							<View class="pb-3">
								<chrome::Failed
									title=l10n.appeals_load_failed_title()
									retry=l10n.dialog_retry()
									on_retry=move || {
										review_appeals.refetch();
										my_appeals.refetch();
									}
								/>
							</View>
						}
					},
				)}
				{Show(
					move || review_appeals.data().is_some_and(|rows| rows.is_empty()),
					move || {
						view! {
							<chrome::Empty
								title=l10n.appeals_empty_title()
								body=l10n.appeals_empty_body()
								picture=sketches::underline(76.0, 601, Role::Review.tone())
							/>
						}
					},
				)}
				{For(
					move || review_appeals.data().unwrap_or_default(),
					|item: &AppealItem| item.id.clone(),
					|item| view! { <ReviewAppealCard item=item /> },
				).class(theme::STACK)}
			</View>
			{Show(
				move || my_appeals.data().is_some_and(|rows| !rows.is_empty()),
				move || {
					view! {
						<View class=theme::STACK>
							<View class="gap-1">
								<chrome::Title text=l10n.appeals_yours_heading() />
								{sketches::underline(76.0, 603, Role::Review.tone())}
							</View>
							{For(
								move || my_appeals.data().unwrap_or_default(),
								|item: &AppealItem| item.id.clone(),
								|item| view! { <MyAppealCard item=item /> },
							).class(theme::STACK)}
						</View>
					}
				},
			)}
		</chrome::Page>
	}
}

/// One open appeal waiting for a reviewer or creator decision.
#[component]
fn ReviewAppealCard(item: AppealItem) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let note = remember(&format!("appeal.{}.note", item.id), String::new);
	let feedback = remember(&format!("appeal.{}.feedback", item.id), String::new);
	let resolve = use_mutation(
		mutation_scope::<ResolveAppeal>()
			.with_on_success_async(move |args| async move {
				feedback.set(l10n.appeals_saved().to_owned());
				args.client
					.invalidate_scope(&query_scope::<ListReviewAppeals>())
					.await;
				args.client
					.invalidate_scope(&query_scope::<ListMyAppeals>())
					.await;
			})
			.with_on_error(move |_| {
				feedback.set(l10n.appeals_save_failed().to_owned());
			}),
	);
	let accept_id = item.id.clone();
	let reject_id = item.id.clone();
	view! {
		<chrome::Card seed=seed>
			<chrome::Chip role=Role::Review text=l10n.appeals_status_pending() seed=seed + 1 />
			<chrome::Title text=item.action_title />
			<View class="flex flex-col gap-1">
				<chrome::Label text=l10n.appeals_reason_heading() />
				<chrome::Body text=item.reason />
			</View>
			<View class="flex flex-col gap-2">
				<chrome::Field
					label=l10n.appeals_note_label()
					value=note.get()
					on_change=move |next| note.set(next.to_owned())
					seed=seed + 2
				/>
				<chrome::Muted text=l10n.appeals_note_hint() />
			</View>
			<View class="flex flex-row flex-wrap items-center justify-between gap-3 pt-2">
				<chrome::Quiet
					label=l10n.appeals_accept()
					disabled=resolve.is_pending()
					on_press=move || {
						resolve.mutate(ResolveAppeal {
							appeal_id: accept_id.clone(),
							overturn: true,
							note: note.get(),
						});
					}
					seed=seed + 3
				/>
				<chrome::Quiet
					label=l10n.appeals_reject()
					disabled=resolve.is_pending()
					on_press=move || {
						resolve.mutate(ResolveAppeal {
							appeal_id: reject_id.clone(),
							overturn: false,
							note: note.get(),
						});
					}
					seed=seed + 4
				/>
			</View>
			{Show(
				move || !feedback.get().is_empty(),
				move || view! { <chrome::Body text=feedback.get() /> },
			)}
		</chrome::Card>
	}
}

/// One appeal the signed-in participant filed.
#[component]
fn MyAppealCard(item: AppealItem) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let status = match item.status {
		AppealStatus::Accepted => view! { <chrome::Label text=l10n.action_appeal_accepted() /> },
		AppealStatus::Rejected => view! { <chrome::Label text=l10n.action_appeal_rejected() /> },
		AppealStatus::Pending => {
			view! { <chrome::Chip role=Role::Review text=l10n.me_appeal_pending() seed=seed + 1 /> }
		}
		AppealStatus::Available | AppealStatus::Unavailable => {
			view! { <chrome::Muted text=l10n.appeals_status_pending() /> }
		}
	};
	let note = item.resolution_note.filter(|text| !text.trim().is_empty());
	view! {
		<chrome::Card seed=seed>
			<chrome::Title text=item.action_title />
			{status}
			<View class="flex flex-col gap-1">
				<chrome::Label text=l10n.me_appeal() />
				<chrome::Body text=item.reason />
			</View>
			{note.map(|text| view! {
				<View class="flex flex-col gap-1">
					<chrome::Label text=l10n.appeals_reason_heading() />
					<chrome::Body text=text />
				</View>
			})}
		</chrome::Card>
	}
}
