//! Appeals management, `/appeals`: participant appeals and the creator/reviewer
//! appeals queue.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::MutationScope;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::AppealItem;
use crate::model::AppealStatus;
use crate::ops::GetAction;
use crate::ops::GetRewardEscrow;
use crate::ops::ListMyActions;
use crate::ops::ListMyAppeals;
use crate::ops::ListReviewAppeals;
use crate::ops::ResolveAppeal;
use crate::state::mutation;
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
								|item| review_card(item, mutation_scope::<ResolveAppeal>()),
							)
							.class(theme::STACK),
						),
				)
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
fn review_card(
	item: AppealItem,
	resolve: MutationScope<ResolveAppeal, AppealItem, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let note = remember(&format!("appeal.{}.note", item.id), String::new);
	let feedback = remember(&format!("appeal.{}.feedback", item.id), String::new);
	let resolve = mutation(
		&format!("appeal.{}.decision", item.id),
		resolve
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
				args.client
					.invalidate_scope(&query_scope::<GetRewardEscrow>())
					.await;
			})
			.with_on_error(move |_| {
				feedback.set(l10n.appeals_save_failed().to_owned());
			}),
	);
	let sent = resolve.variables().filter(|_| resolve.is_pending());
	let button = |overturn: bool, label: &'static str, offset: i64| {
		if sent.as_ref().is_some_and(|sent| sent.overturn == overturn) {
			// Once it's saved, the row waits for the list, and the message says so.
			let saving = feedback.get().is_empty();
			return chrome::Waiting(if saving { l10n.saving() } else { label }, false);
		}
		let appeal_id = item.id.clone();
		chrome::Quiet::builder()
			.label(label)
			.disabled(sent.is_some())
			.on_press(move || {
				if !resolve.is_pending() {
					resolve.mutate(ResolveAppeal {
						appeal_id: appeal_id.clone(),
						overturn,
						note: note.get(),
					});
					feedback.set(String::new());
				}
			})
			.seed(seed + offset)
			.build()
	};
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
			.with(
				View()
					.class("flex flex-row flex-wrap items-center justify-between gap-3 pt-2")
					.child(button(true, l10n.appeals_accept(), 3))
					.child(button(false, l10n.appeals_reject(), 4)),
			)
			.with(Show(
				move || !feedback.get().is_empty(),
				move || chrome::Body(feedback.get()).role(AriaRole::Alert),
			)),
	)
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

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::query::{QueryClient, use_query_client};
	use leptoskit::reactive::Owner;
	use leptoskit_testing::WidgetTester;

	use crate::partner_test::{
		Visit, any_action, any_escrow, assert_one_request_per_press, button,
	};
	use crate::routes::Route;
	use crate::test_runtime::{install, settle};

	fn appeal(id: &str) -> AppealItem {
		AppealItem {
			id: id.into(),
			attempt_id: format!("{id}-attempt"),
			action_title: format!("Visit the {id}"),
			reason: "The rooftops are at the bottom of my photo.".into(),
			status: AppealStatus::Pending,
			resolution_note: None,
		}
	}

	/// One appeal's card, and what the server says to every decision.
	fn card(answer: Result<AppealItem, FnError>) -> (WidgetTester, QueryClient) {
		install();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		let client = owner.with(|| {
			shared.provide();
			use_query_client()
		});
		let render = move || {
			owner.cleanup();
			owner.with(|| {
				let answer = answer.clone();
				let server = MutationScope::new(move |_| std::future::ready(answer.clone()));
				review_card(appeal("bridge"), server)
			})
		};
		(WidgetTester::new(render, 390.0, 844.0).unwrap(), client)
	}

	/// The creator can be the one who decides, and an accepted appeal reserves
	/// a payout from their escrow.
	#[test]
	fn a_saved_decision_makes_the_actions_counts_and_reward_ask_again() {
		let (mut ui, client) = card(Ok(appeal("bridge")));
		let page = GetAction {
			action_id: "river".into(),
		};
		let escrow = GetRewardEscrow {
			action_id: "river".into(),
		};
		client.set_query_data(
			&query_scope::<GetAction>(),
			page.clone().into(),
			any_action(),
		);
		client.set_query_data(
			&query_scope::<GetRewardEscrow>(),
			escrow.clone().into(),
			any_escrow(),
		);
		ui.tap(&button("Accept")).unwrap();
		settle();
		let page = client.get_query_state(&query_scope::<GetAction>(), &page.into());
		assert!(page.unwrap().meta.is_invalidated, "the action's page");
		let reward = client.get_query_state(&query_scope::<GetRewardEscrow>(), &escrow.into());
		assert!(reward.unwrap().meta.is_invalidated, "its reward");
	}

	#[test]
	fn one_press_decides_an_appeal_once_and_says_so_until_the_answer() {
		let open = || {
			Visit::open(Route::Appeals, |client| {
				let appeals = ["bridge", "gate"].map(appeal);
				client.set_query_data(
					&query_scope::<ListReviewAppeals>(),
					ListReviewAppeals {}.into(),
					appeals.into(),
				);
				client.set_query_data(
					&query_scope::<ListMyAppeals>(),
					ListMyAppeals {}.into(),
					Vec::new(),
				);
			})
		};
		assert_one_request_per_press::<ResolveAppeal>(
			open,
			&["Accept", "Reject"],
			"Saving…",
			"We couldn't save that. Try again.",
		);
	}
}
