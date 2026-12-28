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
use leptoskit::query::QueryClient;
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
use crate::moderation::DecidedFirst;
use crate::moderation::decided_first;
use crate::ops::GetAction;
use crate::ops::GetRewardEscrow;
use crate::ops::ListMyActions;
use crate::ops::ListMyAppeals;
use crate::ops::ListReviewAppeals;
use crate::ops::ResolveAppeal;
use crate::safety::SafetyDecisions;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// The list of appeals to decide, for [`DecidedFirst`].
const APPEALS: &str = "appeals";

/// Whether the list, as it was last read, still has this appeal.
fn waits(client: &QueryClient, appeal_id: &str) -> bool {
	client
		.get_query_data(
			&query_scope::<ListReviewAppeals>(),
			&ListReviewAppeals {}.into(),
		)
		.is_none_or(|rows| rows.iter().any(|row| row.id == appeal_id))
}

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
						.child(DecidedFirst(APPEALS, l10n.appeals_already_decided()))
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
fn review_card(
	item: AppealItem,
	resolve: MutationScope<ResolveAppeal, AppealItem, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let note = remember(&format!("appeal.{}.note", item.id), String::new);
	let proof = use_appealed(&item.id);
	let feedback = remember(&format!("appeal.{}.feedback", item.id), String::new);
	let decided_first = decided_first(APPEALS);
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
			.with_on_error_async(move |args| async move {
				let error = args.error.message();
				let overturn = args.variables.overturn;
				feedback.set(refusal(error, overturn, &l10n).to_owned());
				if !is_final(error, overturn) {
					return;
				}
				// Read again, the list turns Accept off where it can tell.
				args.client
					.invalidate_scope(&query_scope::<ListReviewAppeals>())
					.await;
				if !waits(&args.client, &args.variables.appeal_id) {
					feedback.set(String::new());
					decided_first.set(true);
				}
			}),
	);
	// They read the answer, so there has to be one.
	let answered = !note.get().trim().is_empty();
	let sent = resolve.variables().filter(|_| resolve.is_pending());
	let button = |overturn: bool, label: &'static str, offset: i64| {
		if sent.as_ref().is_some_and(|sent| sent.overturn == overturn) {
			// Once it's saved, the row waits for the list, and the message says so.
			let saving = feedback.get().is_empty();
			return chrome::Waiting(if saving { l10n.saving() } else { label }, false);
		}
		let seen = if overturn {
			proof.can_accept()
		} else {
			proof.can_reject()
		};
		let appeal_id = item.id.clone();
		chrome::Quiet::builder()
			.label(label)
			.disabled(sent.is_some() || !answered || !seen || (overturn && item.accept_blocked))
			.on_press(move || {
				if !resolve.is_pending() {
					resolve.mutate(ResolveAppeal {
						appeal_id: appeal_id.clone(),
						overturn,
						note: note.get(),
					});
					feedback.set(String::new());
					decided_first.set(false);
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
			.with(proof.view())
			.with(item.accept_blocked.then(|| {
				chrome::Body(if item.reviewer_can_accept {
					l10n.appeals_reviewer_can_accept()
				} else {
					l10n.appeals_cannot_accept()
				})
			}))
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
			.with((!item.accept_blocked).then(|| chrome::Muted(l10n.appeals_accept_body())))
			.with(chrome::Muted(l10n.appeals_reject_body()))
			.with(
				View()
					.class("flex flex-row flex-wrap items-center justify-between gap-3 pt-2")
					.child(button(true, l10n.appeals_accept(), 3))
					.child(button(false, l10n.appeals_reject(), 4)),
			)
			.with(Show(
				move || {
					let feedback = feedback.get();
					// The card says that itself once the list knows it.
					let said = item.accept_blocked && feedback == l10n.appeals_cannot_accept();
					!feedback.is_empty() && !said
				},
				move || chrome::Body(feedback.get()).role(AriaRole::Alert),
			)),
	)
}

/// Whether the same decision would be refused again, so that the list has to be
/// read again instead.
fn is_final(error: &str, overturn: bool) -> bool {
	match error {
		"alreadyResolved" | "notFound" | "notRejected" => true,
		"reviewClosed" | "missingProof" | "ambiguousProof" | "notReviewer" => overturn,
		_ => false,
	}
}

/// Why a decision wasn't saved, and whether trying again helps.
fn refusal(error: &str, overturn: bool, l10n: &L10n) -> &'static str {
	match error {
		"alreadyResolved" | "notFound" | "notRejected" => l10n.appeals_already_decided(),
		"reviewMediaUnavailable" => l10n.review_media_unavailable(),
		// Nobody can send an empty one.
		"reviewNote" => l10n.review_note_too_long(),
		_ if is_final(error, overturn) => l10n.appeals_cannot_accept(),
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

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::atomic::{AtomicBool, Ordering};

	use super::*;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::l10n::L10n;
	use crate::partner_test::{
		ButtonState, Visit, any_action, any_escrow, assert_one_request_per_press, button, tester,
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
			accept_blocked: false,
			reviewer_can_accept: false,
		}
	}

	/// One appeal's card, and what the server says to every decision.
	fn card(
		item: impl Fn() -> AppealItem + 'static,
		answer: Result<AppealItem, FnError>,
	) -> (WidgetTester, QueryClient) {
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
				let item = item();
				crate::appeal_proof::answer_without_recordings(&use_query_client(), &item.id);
				let answer = answer.clone();
				let server = MutationScope::new(move |_| std::future::ready(answer.clone()));
				review_card(item, server)
			})
		};
		let mut ui = WidgetTester::new(render, 390.0, 844.0).unwrap();
		ui.enter_text(&answer_field(), "I looked again.").unwrap();
		(ui, client)
	}

	fn answer_field() -> Finder {
		Finder::aria_role(AriaRole::TextBox, L10n::new(&[]).appeals_note_label())
	}

	/// The creator can be the one who decides, and an accepted appeal reserves
	/// a payout from their escrow.
	#[test]
	fn a_saved_decision_makes_the_actions_counts_and_reward_ask_again() {
		let (mut ui, client) = card(|| appeal("bridge"), Ok(appeal("bridge")));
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

	const CANNOT_ACCEPT: &str = "You can't accept this one. You can reject it and explain why, but then nobody else can accept it either.";
	const FOR_REVIEWERS: &str = "Only Verily's reviewers can accept this one. If it looks right to you, leave it to them. If you reject it, nobody can accept it any more.";
	const DECIDED: &str = "That appeal was already decided, so your answer wasn't saved.";
	const TOO_LONG: &str = "That's too long. Use up to 500 characters.";
	const NO_LINK: &str = "This proof can't play here. Reload to get a fresh link.";
	const TRY_AGAIN: &str = "We couldn't save that. Try again.";

	#[test]
	fn a_refused_accept_says_what_is_left_to_do_when_trying_again_cannot_help() {
		for (code, choice, said, unsaid) in [
			("reviewClosed", "Accept", CANNOT_ACCEPT, TRY_AGAIN),
			("missingProof", "Accept", CANNOT_ACCEPT, TRY_AGAIN),
			("ambiguousProof", "Accept", CANNOT_ACCEPT, TRY_AGAIN),
			("notReviewer", "Accept", CANNOT_ACCEPT, TRY_AGAIN),
			("alreadyResolved", "Accept", DECIDED, TRY_AGAIN),
			("alreadyResolved", "Reject", DECIDED, TRY_AGAIN),
			("notRejected", "Reject", DECIDED, CANNOT_ACCEPT),
			("reviewMediaUnavailable", "Accept", NO_LINK, CANNOT_ACCEPT),
			("reviewNote", "Accept", TOO_LONG, CANNOT_ACCEPT),
			("reviewNote", "Reject", TOO_LONG, TRY_AGAIN),
			("network", "Accept", TRY_AGAIN, CANNOT_ACCEPT),
			("network", "Reject", TRY_AGAIN, CANNOT_ACCEPT),
		] {
			let refusal = FnError::Server(code.into());
			let (mut ui, client) = card(|| appeal("bridge"), Err(refusal));
			client.set_query_data(
				&query_scope::<ListReviewAppeals>(),
				ListReviewAppeals {}.into(),
				vec![appeal("bridge")],
			);
			ui.tap(&button(choice)).unwrap();
			settle();
			ui.pump();
			let list = client.get_query_state(
				&query_scope::<ListReviewAppeals>(),
				&ListReviewAppeals {}.into(),
			);
			let asked_again = list.unwrap().meta.is_invalidated;
			let is_final = [CANNOT_ACCEPT, DECIDED].contains(&said);
			assert_eq!(asked_again, is_final, "{choice}: {code}");
			let alerts = ui.find_all(&Finder::aria_role(AriaRole::Alert, said));
			assert_eq!(alerts.len(), 1, "{choice}: {code}");
			assert!(ui.find_all(&Finder::text(unsaid)).is_empty(), "{code}");
			let reject = ui.find(&button("Reject")).unwrap();
			assert_eq!(ButtonState::of(&reject), ButtonState::Ready, "{code}");
		}
	}

	/// Its card is gone, and with it everything that the card could say.
	#[test]
	fn an_appeal_that_someone_else_decided_first_is_named_above_the_others() {
		let list = |client: &QueryClient, rows| {
			client.set_query_data(
				&query_scope::<ListReviewAppeals>(),
				ListReviewAppeals {}.into(),
				rows,
			);
		};
		crate::test_runtime::set_clock(0);
		let mut listed = false;
		let mut ui = tester(move || {
			let client = use_query_client();
			if !std::mem::replace(&mut listed, true) {
				crate::appeal_proof::answer_without_recordings(&client, "bridge");
				list(&client, vec![appeal("bridge")]);
			}
			let server = MutationScope::new(move |_: ResolveAppeal| {
				list(&client, Vec::new());
				let refusal = FnError::Server("alreadyResolved".into());
				std::future::ready(Err::<AppealItem, _>(refusal))
			});
			let waiting = use_rpc_query(|| ListReviewAppeals {});
			View()
				.child(DecidedFirst(APPEALS, use_l10n().appeals_already_decided()))
				.children(
					waiting
						.data()
						.into_iter()
						.flatten()
						.map(|item| review_card(item, server.clone())),
				)
		});
		ui.enter_text(&answer_field(), "I looked again.").unwrap();
		ui.tap(&button("Accept")).unwrap();
		// No answer comes to reading the list again, which gives up after a while.
		crate::test_runtime::advance(std::time::Duration::from_mins(5));
		ui.pump();
		assert!(ui.find_all(&Finder::text("Visit the bridge")).is_empty());
		let said = Finder::aria_role(AriaRole::Alert, DECIDED);
		assert_eq!(ui.find_all(&said).len(), 1, "{}", ui.tree());
	}

	#[test]
	fn an_appeal_that_cannot_be_accepted_says_so_before_anyone_presses() {
		let state = |ui: &WidgetTester, name| ButtonState::of(&ui.find(&button(name)).unwrap());
		for (reviewer_can_accept, code, said, unsaid) in [
			(false, "reviewClosed", CANNOT_ACCEPT, FOR_REVIEWERS),
			(false, "notReviewer", CANNOT_ACCEPT, FOR_REVIEWERS),
			(true, "notReviewer", FOR_REVIEWERS, CANNOT_ACCEPT),
		] {
			let blocked = Arc::new(AtomicBool::new(false));
			let known = blocked.clone();
			let item = move || {
				let accept_blocked = known.load(Ordering::Relaxed);
				AppealItem {
					accept_blocked,
					reviewer_can_accept: accept_blocked && reviewer_can_accept,
					..appeal("bridge")
				}
			};
			let (mut ui, _) = card(item, Err(FnError::Server(code.into())));
			assert!(ui.find_all(&Finder::text(said)).is_empty());
			assert_eq!(state(&ui, "Accept"), ButtonState::Ready);

			ui.tap(&button("Accept")).unwrap();
			settle();
			blocked.store(true, Ordering::Relaxed);
			ui.pump();
			// Once, although the refusal spoke of it too.
			assert_eq!(ui.find_all(&Finder::text(said)).len(), 1, "{code}");
			assert!(ui.find_all(&Finder::text(unsaid)).is_empty(), "{code}");
			assert_eq!(state(&ui, "Accept"), ButtonState::Disabled);
			assert_eq!(state(&ui, "Reject"), ButtonState::Ready);

			ui.tap(&button("Reject")).unwrap();
			settle();
			ui.pump();
			assert_eq!(ui.find_all(&Finder::text(TRY_AGAIN)).len(), 1);
			assert_eq!(ui.find_all(&Finder::text(said)).len(), 1);
			assert_eq!(state(&ui, "Accept"), ButtonState::Disabled);
		}
	}

	#[test]
	fn a_list_that_is_read_again_keeps_the_answer_that_was_typed() {
		const ANSWER: &str = "The rooftops aren't in it.";
		let list = |client: &QueryClient, accept_blocked| {
			client.set_query_data(
				&query_scope::<ListReviewAppeals>(),
				ListReviewAppeals {}.into(),
				vec![AppealItem {
					accept_blocked,
					..appeal("bridge")
				}],
			);
		};
		let mut visit = Visit::open(Route::Appeals, |client| {
			crate::appeal_proof::answer_without_recordings(client, "bridge");
			client.set_query_data(
				&query_scope::<ListMyAppeals>(),
				ListMyAppeals {}.into(),
				Vec::new(),
			);
		});
		list(&visit.client, false);
		visit.ui.pump();
		let note = answer_field();
		visit.ui.enter_text(&note, ANSWER).unwrap();
		assert_eq!(visit.state("Accept"), [ButtonState::Ready]);

		list(&visit.client, true);
		visit.ui.pump();
		assert_eq!(visit.state("Accept"), [ButtonState::Disabled]);
		assert_eq!(visit.state("Reject"), [ButtonState::Ready]);
		let note = visit.ui.find(&note).unwrap();
		assert_eq!(note.props.value.as_deref(), Some(ANSWER));
	}

	#[test]
	fn one_press_decides_an_appeal_once_and_says_so_until_the_answer() {
		let open = || {
			let mut page = Visit::open(Route::Appeals, |client| {
				for id in ["bridge", "gate"] {
					crate::appeal_proof::answer_without_recordings(client, id);
				}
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
			});
			for row in 0..2 {
				page.write("Your answer", row, "Seen.");
			}
			page
		};
		assert_one_request_per_press::<ResolveAppeal>(
			open,
			&["Accept", "Reject"],
			"Saving…",
			"We couldn't save that. Try again.",
		);
	}
}
