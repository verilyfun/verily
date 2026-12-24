//! Appeals management, `/appeals`: participant appeals and the creator/reviewer
//! appeals queue.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use verily_ink::sketches;

use crate::appeal_proof::use_appealed;
use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AppealItem;
use crate::model::AppealStatus;
use crate::ops::GetAction;
use crate::ops::ListMyActions;
use crate::ops::ListMyAppeals;
use crate::ops::ListReviewAppeals;
use crate::ops::ResolveAppeal;
use crate::safety::SafetyDecisions;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// Participant appeals and open appeals waiting for review.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let review_appeals = use_rpc_query(|| ListReviewAppeals {});
	let my_appeals = use_rpc_query(|| ListMyAppeals {});
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(
					l10n.appeals_title(),
					Some(l10n.hub_appeals_body().into()),
				))
				.with(
					View()
						.child(Show(
							move || review_appeals.is_loading() || my_appeals.is_loading(),
							move || {
								View()
									.class("pb-3")
									.child(chrome::Loading(l10n.appeals_loading()))
							},
						))
						.child(Show(
							move || review_appeals.is_error() || my_appeals.is_error(),
							move || {
								View().class("pb-3").child(chrome::Failed(
									l10n.appeals_load_failed_title(),
									l10n.dialog_retry(),
									move || {
										review_appeals.refetch();
										my_appeals.refetch();
									},
								))
							},
						))
						.child(Show(
							move || review_appeals.data().is_some_and(|rows| rows.is_empty()),
							move || {
								chrome::Empty(
									l10n.appeals_empty_title(),
									l10n.appeals_empty_body(),
									Some(sketches::underline(76.0, 601, Role::Review.tone())),
								)
							},
						))
						.child(
							For(
								move || review_appeals.data().unwrap_or_default(),
								|item: &AppealItem| item.id.clone(),
								ReviewAppealCard,
							)
							.class(theme::STACK),
						),
				)
				.with(SafetyDecisions(None))
				.with(Show(
					move || my_appeals.data().is_some_and(|rows| !rows.is_empty()),
					move || {
						View()
							.class(theme::STACK)
							.child(
								View()
									.class("gap-1")
									.child(chrome::Title(l10n.appeals_yours_heading()))
									.child(sketches::underline(76.0, 603, Role::Review.tone())),
							)
							.child(
								For(
									move || my_appeals.data().unwrap_or_default(),
									|item: &AppealItem| item.id.clone(),
									MyAppealCard,
								)
								.class(theme::STACK),
							)
					},
				)),
		)
		.build()
}

/// One open appeal waiting for a reviewer or creator decision.
#[component]
fn ReviewAppealCard(item: AppealItem) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let note = remember(&format!("appeal.{}.note", item.id), String::new);
	let proof = use_appealed(&item.id);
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
				// An accepted appeal changes how the creator's action is going.
				args.client
					.invalidate_scope(&query_scope::<ListMyActions>())
					.await;
				args.client
					.invalidate_scope(&query_scope::<GetAction>())
					.await;
			})
			.with_on_error(move |args| {
				feedback.set(refusal(&args.error, &l10n).to_owned());
			}),
	);
	// They read the answer, so there has to be one.
	let answered = !note.get().trim().is_empty();
	let accept_id = item.id.clone();
	let reject_id = item.id.clone();
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Chip(
				Role::Review,
				l10n.appeals_status_pending(),
				seed + 1,
			))
			.with(chrome::Title(item.action_title))
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Label(l10n.appeals_reason_heading()))
					.child(chrome::Body(item.reason)),
			)
			.with(proof.view())
			.with(
				View()
					.class("flex flex-col gap-2")
					.child(
						chrome::Field::builder()
							.label(l10n.appeals_note_label())
							.value(note.get())
							.on_change(move |next| note.set(next.to_owned()))
							.seed(seed + 2)
							.build(),
					)
					.child(chrome::Muted(l10n.appeals_note_hint())),
			)
			.with(chrome::Muted(l10n.appeals_accept_body()))
			.with(chrome::Muted(l10n.appeals_reject_body()))
			.with(
				View()
					.class("flex flex-row flex-wrap items-center justify-between gap-3 pt-2")
					.child(
						chrome::Quiet::builder()
							.label(l10n.appeals_accept())
							.disabled(resolve.is_pending() || !answered || !proof.can_accept())
							.on_press(move || {
								resolve.mutate(ResolveAppeal {
									appeal_id: accept_id.clone(),
									overturn: true,
									note: note.get(),
								});
							})
							.seed(seed + 3)
							.build(),
					)
					.child(
						chrome::Quiet::builder()
							.label(l10n.appeals_reject())
							.disabled(resolve.is_pending() || !answered || !proof.can_reject())
							.on_press(move || {
								resolve.mutate(ResolveAppeal {
									appeal_id: reject_id.clone(),
									overturn: false,
									note: note.get(),
								});
							})
							.seed(seed + 4)
							.build(),
					),
			)
			.with(Show(
				move || !feedback.get().is_empty(),
				move || chrome::Body(feedback.get()),
			)),
	)
}

/// Why a decision wasn't saved, and whether trying again helps.
fn refusal(error: &FnError, l10n: &L10n) -> &'static str {
	match error.message() {
		"notReviewer" => l10n.appeals_large_reward(),
		"alreadyResolved" | "notFound" => l10n.appeals_already_decided(),
		"reviewMediaUnavailable" => l10n.review_media_unavailable(),
		"reviewClosed" | "missingProof" | "ambiguousProof" | "notRejected" => {
			l10n.appeals_cannot_accept()
		}
		_ => l10n.appeals_save_failed(),
	}
}

/// One appeal the signed-in participant filed.
#[component]
fn MyAppealCard(item: AppealItem) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let status = match item.status {
		AppealStatus::Accepted => chrome::Label(l10n.action_appeal_accepted()),
		AppealStatus::Rejected => chrome::Label(l10n.action_appeal_rejected()),
		AppealStatus::Pending => chrome::Chip(Role::Review, l10n.me_appeal_pending(), seed + 1),
		AppealStatus::Available | AppealStatus::Unavailable => {
			chrome::Muted(l10n.appeals_status_pending())
		}
	};
	let note = item.resolution_note.filter(|text| !text.trim().is_empty());
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(item.action_title))
			.with(status)
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Label(l10n.me_appeal()))
					.child(chrome::Body(item.reason)),
			)
			.with(note.map(|text| {
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Label(l10n.appeals_reason_heading()))
					.child(chrome::Body(text))
			})),
	)
}
