//! Appeals management, `/appeals`: participant appeals and the creator/reviewer
//! appeals queue.

use std::time::Duration;

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryFilter;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;
use verily_shared::Timestamp;

use crate::appeal_proof::use_appealed;
use crate::attempt::appeal_answer;
use crate::availability;
use crate::chrome;
use crate::follow;
use crate::follow::Follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AppealEmails;
use crate::model::AppealItem;
use crate::model::AppealStatus;
use crate::moderation::Decided;
use crate::moderation::DecidedNote;
use crate::ops::CountWaitingAppeals;
use crate::ops::GetAction;
use crate::ops::GetAppealEmails;
use crate::ops::GetRewardEscrow;
use crate::ops::ListMyActions;
use crate::ops::ListMyAppeals;
use crate::ops::ListReviewAppeals;
use crate::ops::ResolveAppeal;
use crate::ops::SetAppealEmails;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::safety::SafetyDecisions;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_rpc_query;
use crate::state::use_visit_query;
use crate::theme;
use crate::theme::Role;
use crate::written::Written;

/// The list of appeals to decide, for [`Decided`].
const APPEALS: &str = "appeals";

/// How long before its proof is deleted an appeal says so.
const PROOF_ENDS_SOON: Duration = Duration::from_hours(14 * 24);

/// The appeal that the list on the page follows, when it isn't the first one.
fn listed_after() -> RwSignal<Option<String>> {
	remember("appeals.after", || None)
}

/// Whether `list`, as it was last read, still has this appeal.
fn waits(client: &QueryClient, list: ListReviewAppeals, appeal_id: &str) -> bool {
	client
		.get_query_data(&query_scope::<ListReviewAppeals>(), &list.into())
		.is_none_or(|rows| rows.iter().any(|row| row.id == appeal_id))
}

/// How many appeals wait for this person's answer, and the way to them.
/// Create and Me show it near the top, in place of their usual link. Without
/// any, or before the server said so, there is nothing to show.
pub(crate) fn waiting_card(navigation: &Navigation) -> Option<Element> {
	let l10n = use_l10n();
	let waiting = use_visit_query(CountWaitingAppeals {}).data()?;
	let navigation = navigation.clone();
	(waiting > 0).then(|| {
		chrome::RoleCard(
			Role::Review,
			605,
			Fragment::new()
				.with(chrome::Title(l10n.hub_appeals_waiting(waiting.into())))
				.with(chrome::Body(l10n.hub_appeals_waiting_body()))
				.with(
					chrome::Quiet::builder()
						.label(l10n.hub_appeals_open())
						.on_press(move || navigation.navigate(Route::Appeals))
						.seed(607)
						.build(),
				),
		)
	})
}

/// Participant appeals and open appeals waiting for review.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let after = listed_after();
	// Every visit starts with the ones that have waited longest.
	remember_keyed("appeals.after", || after.set(None));
	let review_appeals = use_rpc_query(move || ListReviewAppeals { after: after.get() });
	let my_appeals = use_rpc_query(|| ListMyAppeals {});
	let more = move || {
		let rows = review_appeals.data()?;
		let last = rows.last().filter(|last| last.more_follow)?;
		Some((rows.len(), last.id.clone()))
	};
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(
					l10n.appeals_title(),
					Some(l10n.hub_appeals_body().into()),
				))
				.with(
					View()
						.child(DecidedNote(APPEALS, l10n.appeals_already_decided()))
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
							move || more().is_some() || after.get().is_some(),
							move || {
								let more = more();
								let count = more.as_ref().map(|(count, _)| *count);
								View()
									.class("gap-3 pb-3")
									.children(count.map(|count| {
										chrome::Body(l10n.appeals_more_follow(count as i64))
									}))
									.child(
										View()
											.class(theme::ROW)
											.children(more.map(|(_, last)| {
												chrome::Quiet::builder()
													.label(l10n.appeals_show_next())
													.on_press(move || after.set(Some(last.clone())))
													.seed(609)
													.build()
											}))
											.children(after.get().map(|_| {
												chrome::Quiet::builder()
													.label(l10n.appeals_show_first())
													.on_press(move || after.set(None))
													.seed(611)
													.build()
											})),
									)
							},
						))
						.child(Show(
							move || {
								after.get().is_none()
									&& review_appeals.data().is_some_and(|rows| rows.is_empty())
							},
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
				))
				.with(emails(mutation_scope::<SetAppealEmails>())),
		)
		.build()
}

/// Whether Verily emails them about new appeals, and the way to change it. It's
/// nothing while that isn't known, and where Verily can't email them.
fn emails(save: MutationScope<SetAppealEmails, AppealEmails, FnError>) -> Option<Element> {
	let l10n = use_l10n();
	let query = use_visit_query(GetAppealEmails {});
	let save = mutation(
		"appeals.emails",
		save.with_on_success(|args| {
			let (emails, own) = (query_scope::<GetAppealEmails>(), GetAppealEmails {}.into());
			// A read that began before the save can still bring the old answer.
			args.client.cancel_queries(QueryFilter::key(&emails, &own));
			args.client.set_query_data(&emails, own, args.data);
		}),
	);
	// A failure is over with the visit.
	remember_keyed("appeals.emails", || {
		if save.is_error() {
			save.reset();
		}
	});
	let (says, label, on) = match query.data()? {
		AppealEmails::On => (l10n.appeals_emails_on(), l10n.appeals_emails_stop(), true),
		AppealEmails::Off => (
			l10n.appeals_emails_off(),
			l10n.appeals_emails_start(),
			false,
		),
		AppealEmails::Unavailable => return None,
	};
	let button = if save.is_pending() {
		chrome::Waiting(l10n.saving(), false)
	} else {
		chrome::Quiet::builder()
			.label(label)
			.on_press(move || {
				if !save.is_pending() {
					save.mutate(SetAppealEmails { on: !on });
				}
			})
			.seed(613)
			.build()
	};
	let failed = save
		.is_error()
		.then(|| chrome::Body(l10n.appeals_save_failed()).role(AriaRole::Alert));
	Some(
		View()
			.class(theme::STACK)
			.child(chrome::Muted(says))
			// The button stays in its place, so it keeps the focus.
			.child(button)
			.children(failed),
	)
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
	let decided = Decided::of(APPEALS);
	let key = format!("appeal.{}", item.id);
	let written = Written::note(&key, note, Follow::of(&key));
	// Both taken here, because an answer comes when no screen is being drawn, and
	// the signals can't be found then.
	let after = listed_after();
	// The list that had it when they decided. They can look at the next ones
	// before the answer comes.
	let decided_in = remember(&format!("appeal.{}.list", item.id), || None);
	let resolve = mutation(
		&format!("appeal.{}.decision", item.id),
		resolve
			.with_on_success_async(move |args| async move {
				let action = &args.data.action_title;
				decided.saved(if args.variables.overturn {
					l10n.appeals_accepted(action)
				} else {
					l10n.appeals_rejected(action)
				});
				read_again(&args.client).await;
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
				if !is_final(error, overturn) && error != RECORDING_UNAVAILABLE {
					return;
				}
				// Read again, the list turns Accept off where it can tell.
				read_again(&args.client).await;
				let list = ListReviewAppeals {
					after: decided_in.get_untracked(),
				};
				if list.after != after.get_untracked() {
					// Out of sight, so nothing has read it again.
					let list = list.clone().into();
					let list = QueryFilter::key(&query_scope::<ListReviewAppeals>(), &list);
					args.client.refetch_queries(list).await;
				}
				if !waits(&args.client, list, &args.variables.appeal_id) {
					feedback.set(String::new());
					decided.too_late();
				}
			}),
	);
	// They read the answer, so there has to be one.
	let answered = !note.get().trim().is_empty();
	let sent = resolve.variables().filter(|_| resolve.is_pending());
	let button = |overturn: bool, label: &'static str, offset: i64| {
		if sent.as_ref().is_some_and(|sent| sent.overturn == overturn) {
			// Once it's refused, the row can wait for the list, and says why.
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
				if !resolve.is_pending() && written.sends() {
					decided_in.set(after.get_untracked());
					resolve.mutate(ResolveAppeal {
						appeal_id: appeal_id.clone(),
						overturn,
						note: note.get(),
					});
					feedback.set(String::new());
					decided.forget();
				}
			})
			.seed(seed + offset)
			.build()
	};
	let now = availability::now();
	let instant = |unix: Option<i64>| Timestamp::from_timestamp(unix?, 0);
	let sent_at = instant(item.sent_at_unix)
		.map(|at| chrome::Muted(l10n.appeals_sent(&availability::date(at, now, &l10n))));
	let proof_until = instant(item.proof_until_unix)
		.filter(|until| {
			(*until - now)
				.to_std()
				.is_ok_and(|left| left <= PROOF_ENDS_SOON)
		})
		// Nobody can accept this one already.
		.filter(|_| !item.accept_blocked || item.reviewer_can_accept)
		.map(|until| {
			chrome::Body(l10n.appeals_proof_until(&availability::date(until, now, &l10n)))
		});
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Chip(
				Role::Review,
				l10n.appeals_status_pending(),
				seed + 1,
			))
			.with(
				View()
					.class("gap-1")
					.child(chrome::Title(item.action_title))
					.children(sent_at),
			)
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Label(l10n.appeals_reason_heading()))
					.child(chrome::Body(item.reason)),
			)
			.with(proof.view())
			.with(proof_until)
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
					.child(written.field(
						&item.id,
						l10n.appeals_note_label(),
						"",
						false,
						decided.write(note, move || resolve.is_pending()),
					))
					.child(chrome::Muted(if proof.waits_for_a_look() {
						l10n.appeals_note_hint_look()
					} else {
						l10n.appeals_note_hint()
					})),
			)
			.with((!item.accept_blocked).then(|| match &item.reward_label {
				Some(reward) => chrome::Body(l10n.appeals_accept_reward(reward)),
				None => chrome::Muted(l10n.appeals_accept_body()),
			}))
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
					// The card says that itself once the list knows it. And then the
					// recording is deleted, so trying again can't help.
					let said = item.accept_blocked
						&& [
							l10n.appeals_cannot_accept(),
							l10n.appeals_recording_unavailable(),
						]
						.contains(&feedback.as_str());
					!feedback.is_empty() && !said
				},
				move || chrome::Body(feedback.get()).role(AriaRole::Alert),
			)),
	)
	.on_focus(follow::elsewhere())
}

/// What a decided appeal changes for the one who decides: the list, and the
/// number on Create and Me.
async fn read_again(client: &QueryClient) {
	client
		.invalidate_scope(&query_scope::<ListReviewAppeals>())
		.await;
	client
		.invalidate_scope(&query_scope::<CountWaitingAppeals>())
		.await;
}

/// The recording is deleted, which the list knows, or its storage doesn't answer.
const RECORDING_UNAVAILABLE: &str = "reviewMediaUnavailable";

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
		RECORDING_UNAVAILABLE if overturn => l10n.appeals_recording_unavailable(),
		// The app sends none that this server's rules refuse, so another's do.
		"reviewNote" => l10n.review_note_refused(),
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
			.with(appeal_answer(item.resolution_note.as_deref())),
	)
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicBool, Ordering};
	use std::sync::{Arc, Mutex};

	use super::*;
	use leptoskit::native::NativeEvent;
	use leptoskit::query::{QueryScope, sleep, use_query_client};
	use leptoskit::reactive::Owner;
	use leptoskit::rpc::client::Args;
	use leptoskit::yoga::NodeId;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::follow::tests::{go_to, leads_to};
	use crate::l10n::L10n;
	use crate::model::ModerationCaseRow;
	use crate::ops::ListMyModerationCases;
	use crate::partner_test::{
		ButtonState, Visit, any_action, any_escrow, assert_one_request_per_press, button, tester,
	};
	use crate::routes::Route;
	use crate::test_runtime::{advance, install, settle};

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
			sent_at_unix: None,
			proof_until_unix: None,
			reward_label: None,
			more_follow: false,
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

	/// Keeps the number that Create and Me show, and tells whether they have to
	/// ask for it again.
	fn counted(client: &QueryClient) -> impl Fn() -> bool {
		let scope = query_scope::<CountWaitingAppeals>();
		let client = client.clone();
		client.set_query_data(&scope, CountWaitingAppeals {}.into(), 2);
		move || {
			let known = client.get_query_state(&scope, &CountWaitingAppeals {}.into());
			known.unwrap().meta.is_invalidated
		}
	}

	/// The creator can be the one who decides, and an accepted appeal reserves
	/// a payout from their escrow.
	#[test]
	fn a_saved_decision_makes_the_actions_counts_and_reward_ask_again() {
		let (mut ui, client) = card(|| appeal("bridge"), Ok(appeal("bridge")));
		let count_is_old = counted(&client);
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
		assert!(count_is_old(), "how many still wait");
	}

	/// 27 December 2026, 09:00 UTC.
	const TODAY: i64 = 1_798_362_000;
	const DAY: i64 = 24 * 60 * 60;

	#[test]
	fn an_appeal_says_when_it_was_sent_and_near_the_end_how_long_its_proof_stays() {
		crate::test_runtime::set_clock(TODAY * 1000);
		let stays = |date| {
			format!("The proof stays until {date}. After that, nobody can accept this appeal.")
		};
		let last_day = Some(stays("28 December, 09:00 UTC"));
		let two_weeks = Some(stays("10 January 2027, 09:00 UTC"));
		for (sent, until, accept_blocked, reviewer_can_accept, says) in [
			(TODAY - 29 * DAY, Some(TODAY + DAY), false, false, &last_day),
			(TODAY - 29 * DAY, Some(TODAY + DAY), true, true, &last_day),
			(
				TODAY - 16 * DAY,
				Some(TODAY + 14 * DAY),
				false,
				false,
				&two_weeks,
			),
			// There's plenty of time.
			(
				TODAY - 15 * DAY,
				Some(TODAY + 15 * DAY),
				false,
				false,
				&None,
			),
			// It's due to be deleted, there is none, or nobody can accept it.
			(TODAY - 31 * DAY, Some(TODAY - DAY), false, false, &None),
			(TODAY - 29 * DAY, None, false, false, &None),
			(TODAY - 29 * DAY, Some(TODAY + DAY), true, false, &None),
		] {
			let item = move || AppealItem {
				sent_at_unix: Some(sent),
				proof_until_unix: until,
				accept_blocked,
				reviewer_can_accept,
				..appeal("bridge")
			};
			let (ui, _) = card(item, Ok(appeal("bridge")));
			let case = (sent - TODAY) / DAY;
			assert!(ui.tree().contains("Sent "), "{case}: {}", ui.tree());
			let shown = ui.tree().contains("The proof stays until");
			assert_eq!(shown, says.is_some(), "{case}: {}", ui.tree());
			if let Some(says) = says {
				ui.find(&Finder::text(says)).unwrap();
			}
		}
		let sent = move || AppealItem {
			sent_at_unix: Some(TODAY - DAY),
			..appeal("bridge")
		};
		let (ui, _) = card(sent, Ok(appeal("bridge")));
		ui.find(&Finder::text("Sent 26 December, 09:00 UTC"))
			.unwrap();
	}

	#[test]
	fn an_answer_from_an_older_server_shows_no_dates_and_no_way_on() {
		let mut page = visit(vec![
			serde_json::from_value(serde_json::json!({
				"id": "bridge", "attempt_id": "bridge-attempt",
				"action_title": "Visit the bridge", "reason": "Look again.",
				"status": "pending", "resolution_note": null,
			}))
			.unwrap(),
		]);
		page.ui.pump();
		assert_eq!(page.shows("Visit the bridge"), 1);
		let tree = page.ui.tree();
		for unsaid in ["Sent ", "The proof stays until", "There are more", "earn"] {
			assert!(!tree.contains(unsaid), "{unsaid}: {tree}");
		}
		assert!(page.state("Show the next ones").is_empty());
	}

	/// The page with these appeals as the ones that have waited longest.
	fn visit(first: Vec<AppealItem>) -> Visit {
		let page = Visit::open(Route::Appeals, |client| {
			for id in ["bridge", "gate", "oak"] {
				crate::appeal_proof::answer_without_recordings(client, id);
			}
			client.set_query_data(
				&query_scope::<ListMyAppeals>(),
				ListMyAppeals {}.into(),
				Vec::new(),
			);
		});
		list_after(&page.client, None, first);
		page
	}

	fn list_after(client: &QueryClient, after: Option<&str>, rows: Vec<AppealItem>) {
		let after = after.map(str::to_owned);
		client.set_query_data(
			&query_scope::<ListReviewAppeals>(),
			ListReviewAppeals { after }.into(),
			rows,
		);
	}

	/// The answer to their own appeal can take a while.
	#[test]
	fn whoever_goes_on_to_answer_an_appeal_is_not_led_back_to_their_own() {
		let mut page = Visit::open(Route::Appeals, |client| {
			list_after(client, None, vec![appeal("gate")]);
			crate::appeal_proof::answer_without_recordings(client, "gate");
			let held = ModerationCaseRow {
				id: "case".into(),
				target_kind: "action".into(),
				target_id: "mural".into(),
				reason: "privacy".into(),
				status: "held".into(),
				notes: None,
				held: true,
				can_appeal: true,
				owned: true,
				title: Some("Mural crossing".into()),
			};
			let own = ListMyModerationCases { about: None };
			let scope = query_scope::<ListMyModerationCases>();
			client.set_query_data(&scope, own.into(), vec![held]);
		});
		page.press("Appeal", 0);
		assert!(leads_to(&page.ui, "Appeal this decision"));
		let note = L10n::new(&[]).appeals_note_label();
		go_to(&mut page.ui, note);
		page.write(note, 0, "I looked again.");
		assert_eq!(page.shows("Appeal this decision"), 1);
		assert!(!leads_to(&page.ui, "Appeal this decision"));
	}

	#[test]
	fn a_list_that_is_not_all_of_them_says_so_and_leads_to_the_rest() {
		const MORE: &str = "There are more than these 2. Whoever has waited longest comes first.";
		let last = AppealItem {
			more_follow: true,
			..appeal("gate")
		};
		let mut page = visit(vec![appeal("bridge"), last.clone()]);
		list_after(&page.client, Some("gate"), vec![appeal("oak")]);
		page.ui.pump();
		assert_eq!((page.shows(MORE), page.shows("Visit the oak")), (1, 0));
		assert!(page.state("Back to the first ones").is_empty());
		let line = page.ui.find(&Finder::text(MORE)).unwrap().frame;
		let first = page.ui.find(&Finder::text("Visit the bridge")).unwrap();
		assert!(line.y < first.frame.y, "it's seen before the whole list");

		page.press("Show the next ones", 0);
		assert_eq!((page.shows(MORE), page.shows("Visit the oak")), (0, 1));
		assert_eq!(page.shows("Visit the bridge"), 0);
		assert!(page.state("Show the next ones").is_empty());

		// All of these were decided. The first ones still wait.
		list_after(&page.client, Some("gate"), Vec::new());
		page.ui.pump();
		assert_eq!(page.shows("No appeals"), 0);
		page.press("Back to the first ones", 0);
		assert_eq!((page.shows(MORE), page.shows("Visit the bridge")), (1, 1));

		page.press("Show the next ones", 0);
		page.leave();
		page.enter();
		assert_eq!(page.shows("Visit the bridge"), 1, "a new visit starts over");
	}

	#[test]
	fn an_appeal_says_what_its_sender_earns_when_it_is_accepted() {
		const COUNTS: &str = "Accepting counts the proof as verified.";
		const EARNS: &str = "Accepting counts the proof as verified, and they earn 2 USDC from the action's reward.";
		for (reward, accept_blocked, shown) in [
			(None, false, [1, 0]),
			(Some("2 USDC"), false, [0, 1]),
			(Some("2 USDC"), true, [0, 0]),
		] {
			let item = AppealItem {
				reward_label: reward.map(str::to_owned),
				accept_blocked,
				..appeal("bridge")
			};
			let mut page = visit(vec![item]);
			page.ui.pump();
			let says = [COUNTS, EARNS].map(|words| page.shows(words));
			assert_eq!(says, shown, "{reward:?}, {accept_blocked}");
		}
	}

	#[test]
	fn an_appeal_says_that_it_needs_an_answer_before_it_can_be_decided() {
		const HINT: &str = "You can decide once you've said why, in a sentence. They'll read it.";
		// The proof of this one isn't read yet, so it may have no recording.
		let mut page = visit(vec![appeal("river")]);
		page.ui.pump();
		assert_eq!(page.shows(HINT), 1);
		let mut page = visit(vec![appeal("bridge")]);
		page.ui.pump();
		assert_eq!(page.shows(HINT), 1);
		for (answer, state) in [
			("", ButtonState::Disabled),
			("  ", ButtonState::Disabled),
			("I see it.", ButtonState::Ready),
		] {
			page.write("Your answer", 0, answer);
			for choice in ["Accept", "Reject"] {
				assert_eq!(page.state(choice), [state], "{choice}: {answer:?}");
			}
		}
	}

	#[test]
	fn an_answer_that_cannot_be_sent_says_why_and_decides_nothing() {
		for (answer, said) in [
			("a".repeat(501), "Too long by 1 character."),
			(
				"Look\0again.".to_owned(),
				"Part of that text can't be sent. Type it yourself instead of pasting it.",
			),
		] {
			let mut page = visit(vec![appeal("bridge")]);
			page.ui.pump();
			for choice in ["Accept", "Reject"] {
				page.write("Your answer", 0, "");
				page.write("Your answer", 0, &answer);
				assert_eq!(page.shows(said), 0, "nothing before a press");
				assert_eq!(page.state(choice), [ButtonState::Ready], "{choice}");
				page.press(choice, 0);
				assert_eq!(page.shows(said), 1, "{choice}");
				assert_eq!(page.sent::<ResolveAppeal>(), 0, "{choice}");
				let field = page.ui.find(&answer_field()).unwrap();
				assert!(field.props.focus_request.is_some(), "{choice}");
			}
			page.write("Your answer", 0, "I see it.\nThank you.");
			assert_eq!(page.shows(said), 0);
		}
	}

	/// What the participant wrote is "Your appeal" to them, and never "Their
	/// words".
	#[test]
	fn your_own_appeal_shows_the_answer_to_it() {
		for (note, count) in [(Some("I see the bridge."), 1), (Some(" "), 0), (None, 0)] {
			let item = AppealItem {
				status: AppealStatus::Rejected,
				resolution_note: note.map(str::to_owned),
				..appeal("bridge")
			};
			let ui = tester(move || MyAppealCard(item.clone()));
			let shows = |words| ui.find_all(&Finder::text(words)).len();
			assert_eq!(shows("The answer"), count, "{note:?}");
			assert_eq!(shows("I see the bridge."), count, "{note:?}");
			assert_eq!(shows("Their words"), 0, "{note:?}");
		}
	}

	const CANNOT_ACCEPT: &str = "You can't accept this one. You can reject it and explain why, but then nobody else can accept it either.";
	const FOR_REVIEWERS: &str = "Only Verily's reviewers can accept this one. If it looks right to you, leave it to them. If you reject it, nobody can accept it any more.";
	const DECIDED: &str = "That appeal was already decided, so your answer wasn't saved.";
	const NOTE_REFUSED: &str = "We couldn't save that note. Change it and try again.";
	const NO_RECORDING: &str = "We can't open the recording right now, so your answer isn't saved. Try again in a few minutes.";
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
			(RECORDING_UNAVAILABLE, "Accept", NO_RECORDING, CANNOT_ACCEPT),
			("reviewNote", "Accept", NOTE_REFUSED, CANNOT_ACCEPT),
			("reviewNote", "Reject", NOTE_REFUSED, TRY_AGAIN),
			("network", "Accept", TRY_AGAIN, CANNOT_ACCEPT),
			("network", "Reject", TRY_AGAIN, CANNOT_ACCEPT),
		] {
			let refusal = FnError::Server(code.into());
			let (mut ui, client) = card(|| appeal("bridge"), Err(refusal));
			client.set_query_data(
				&query_scope::<ListReviewAppeals>(),
				ListReviewAppeals { after: None }.into(),
				vec![appeal("bridge")],
			);
			let count_is_old = counted(&client);
			ui.tap(&button(choice)).unwrap();
			settle();
			ui.pump();
			let list = client.get_query_state(
				&query_scope::<ListReviewAppeals>(),
				&ListReviewAppeals { after: None }.into(),
			);
			let asked_again = list.unwrap().meta.is_invalidated;
			let is_behind = [CANNOT_ACCEPT, DECIDED, NO_RECORDING].contains(&said);
			assert_eq!(asked_again, is_behind, "{choice}: {code}");
			assert_eq!(count_is_old(), is_behind, "{choice}: {code}");
			let alerts = ui.find_all(&Finder::aria_role(AriaRole::Alert, said));
			assert_eq!(alerts.len(), 1, "{choice}: {code}");
			assert!(ui.find_all(&Finder::text(unsaid)).is_empty(), "{code}");
			let reject = ui.find(&button("Reject")).unwrap();
			assert_eq!(ButtonState::of(&reject), ButtonState::Ready, "{code}");
		}
	}

	/// The list on the page once the server refused to accept the appeal in it
	/// with `code`, and had `left` in that list by then.
	fn refused(
		after: Option<&'static str>,
		code: &'static str,
		left: Vec<AppealItem>,
	) -> WidgetTester {
		refused_on(after, after, code, left).0
	}

	/// The same, but they looked at the list after `then` before the answer came.
	fn refused_on(
		after: Option<&'static str>,
		then: Option<&'static str>,
		code: &'static str,
		left: Vec<AppealItem>,
	) -> (WidgetTester, QueryClient, RwSignal<Option<String>>) {
		let refuse = move |_: &ResolveAppeal| Err(FnError::Server(code.into()));
		decided_on(after, then, "Accept", refuse, left)
	}

	/// The same, for a `choice` that the server `answers` in some other way.
	fn decided_on(
		after: Option<&'static str>,
		then: Option<&'static str>,
		choice: &str,
		answers: impl Fn(&ResolveAppeal) -> Result<AppealItem, FnError> + Clone + Send + Sync + 'static,
		left: Vec<AppealItem>,
	) -> (WidgetTester, QueryClient, RwSignal<Option<String>>) {
		let (mut ui, client, on_page) = deciding(after, then, answers, left);
		decide(&mut ui, choice);
		(ui, client, on_page)
	}

	/// The page before they decide. The server takes a second for its answer.
	fn deciding(
		after: Option<&'static str>,
		then: Option<&'static str>,
		answers: impl Fn(&ResolveAppeal) -> Result<AppealItem, FnError> + Clone + Send + Sync + 'static,
		left: Vec<AppealItem>,
	) -> (WidgetTester, QueryClient, RwSignal<Option<String>>) {
		crate::test_runtime::set_clock(0);
		let known = Arc::new(Mutex::new(None));
		let seen = known.clone();
		let ui = tester(move || {
			let client = use_query_client();
			let on_page = listed_after();
			if seen.lock().unwrap().is_none() {
				*seen.lock().unwrap() = Some((client.clone(), on_page));
				for other in [None, Some("gate")] {
					list_after(&client, other, vec![appeal("oak")]);
				}
				list_after(&client, after, vec![appeal("bridge")]);
				on_page.set(after.map(str::to_owned));
			}
			for id in ["bridge", "oak"] {
				crate::appeal_proof::answer_without_recordings(&client, id);
			}
			let left = left.clone();
			let answers = answers.clone();
			let server = MutationScope::new(move |sent: ResolveAppeal| {
				on_page.set(then.map(str::to_owned));
				let answer = answers(&sent);
				let (client, left) = (client.clone(), left.clone());
				async move {
					leptoskit::query::sleep(Duration::from_secs(1)).await;
					list_after(&client, after, left);
					answer
				}
			});
			let waiting = use_rpc_query(move || ListReviewAppeals {
				after: on_page.get(),
			});
			View()
				.child(DecidedNote(APPEALS, use_l10n().appeals_already_decided()))
				.children(
					waiting
						.data()
						.into_iter()
						.flatten()
						.map(|item| review_card(item, server.clone())),
				)
		});
		let (client, on_page) = known.lock().unwrap().clone().unwrap();
		(ui, client, on_page)
	}

	/// Answers the only appeal on the page.
	fn decide(ui: &mut WidgetTester, choice: &str) {
		ui.enter_text(&answer_field(), "I looked again.").unwrap();
		ui.tap(&button(choice)).unwrap();
		// No answer comes to reading the list again, which gives up after a while.
		crate::test_runtime::advance(Duration::from_mins(1));
		ui.pump();
	}

	const ACCEPTED: &str = "You accepted the appeal about “Visit the bridge”.";
	const REJECTED: &str = "You rejected the appeal about “Visit the bridge”.";

	/// The pressed button leaves with the card, so the focus has to go somewhere.
	#[test]
	fn a_saved_decision_is_said_above_the_list_and_takes_the_focus() {
		for (choice, said) in [("Accept", ACCEPTED), ("Reject", REJECTED)] {
			// The second list couldn't be read again.
			for left in [Vec::new(), vec![appeal("bridge")]] {
				let count = left.len();
				let answer = |_: &ResolveAppeal| Ok(appeal("bridge"));
				let (ui, ..) = decided_on(None, None, choice, answer, left);
				let cards = ui.find_all(&Finder::text("Visit the bridge"));
				assert_eq!(cards.len(), count, "{choice}");
				let note = ui.find(&Finder::aria_role(AriaRole::Status, said));
				let note = note.unwrap_or_else(|_| panic!("{choice}: {}", ui.tree()));
				assert!(note.props.focus_request.is_some(), "{choice}");
				// Phones don't scroll to what has the focus.
				assert!(note.props.reveal.is_some(), "{choice}");
			}
		}
	}

	#[test]
	fn what_was_decided_is_said_until_the_next_decision() {
		let answers = |sent: &ResolveAppeal| match sent.appeal_id.as_str() {
			"bridge" => Ok(appeal("bridge")),
			_ => Err(FnError::Server("network".into())),
		};
		let (mut ui, ..) = decided_on(None, None, "Accept", answers, vec![appeal("oak")]);
		assert_eq!(ui.find_all(&Finder::text(ACCEPTED)).len(), 1);
		decide(&mut ui, "Reject");
		assert!(ui.find_all(&Finder::text(ACCEPTED)).is_empty());
		assert_eq!(ui.find_all(&Finder::text(TRY_AGAIN)).len(), 1);
	}

	/// Its card is gone, and with it everything that the card could say.
	#[test]
	fn an_appeal_that_someone_else_decided_first_is_named_above_the_others() {
		for after in [None, Some("gate")] {
			let ui = refused(after, "alreadyResolved", Vec::new());
			assert!(ui.find_all(&Finder::text("Visit the bridge")).is_empty());
			let said = ui.find(&Finder::aria_role(AriaRole::Alert, DECIDED));
			let said = said.unwrap();
			assert!(said.props.focus_request.is_some() && said.props.reveal.is_some());
		}
	}

	/// The answer can take a while, and they may write the next one by then.
	#[test]
	fn an_answer_leaves_whoever_writes_about_the_next_appeal_where_they_are() {
		for (role, said) in [(AriaRole::Status, ACCEPTED), (AriaRole::Alert, DECIDED)] {
			// They can also go on in the card that leaves with the answer.
			for (then, writes) in [(Some("gate"), false), (Some("gate"), true), (None, true)] {
				let answer = move |_: &ResolveAppeal| match role {
					AriaRole::Status => Ok(appeal("bridge")),
					_ => Err(FnError::Server("alreadyResolved".into())),
				};
				let (mut ui, ..) = deciding(None, then, answer, Vec::new());
				ui.enter_text(&answer_field(), "I looked again.").unwrap();
				ui.tap(&button("Accept")).unwrap();
				settle();
				ui.pump();
				let next = ui.find_all(&Finder::text("Visit the oak")).len();
				assert_eq!(next, usize::from(then.is_some()));
				if writes {
					ui.enter_text(&answer_field(), "Its leaves are").unwrap();
				}
				crate::test_runtime::advance(Duration::from_mins(1));
				ui.pump();
				let said = ui.find(&Finder::aria_role(role, said)).unwrap();
				let moves = (
					said.props.focus_request.is_some(),
					said.props.reveal.is_some(),
				);
				let stays = writes && then.is_some();
				assert_eq!(moves, (!stays, !stays));
			}
		}
	}

	/// The first list never had this one, which doesn't mean that it's decided.
	#[test]
	fn an_appeal_that_still_waits_on_a_later_page_is_not_called_decided() {
		for after in [None, Some("gate")] {
			let ui = refused(after, "reviewClosed", vec![appeal("bridge")]);
			assert_eq!(ui.find_all(&Finder::text("Visit the bridge")).len(), 1);
			let said = Finder::aria_role(AriaRole::Alert, CANNOT_ACCEPT);
			assert_eq!(ui.find_all(&said).len(), 1, "{after:?}: {}", ui.tree());
			assert!(ui.find_all(&Finder::text(DECIDED)).is_empty(), "{after:?}");
		}
	}

	/// The list that they look at by then never had it, either.
	#[test]
	fn a_refusal_is_about_the_list_that_they_decided_in() {
		for (after, then) in [(None, Some("gate")), (Some("gate"), None)] {
			let bridge = Finder::text("Visit the bridge");
			let decided = Finder::aria_role(AriaRole::Alert, DECIDED);
			let (mut ui, client, on_page) =
				refused_on(after, then, "reviewClosed", vec![appeal("bridge")]);
			assert_eq!(ui.find_all(&Finder::text("Visit the oak")).len(), 1);
			assert!(ui.find_all(&decided).is_empty(), "{after:?}: {}", ui.tree());
			let list = ListReviewAppeals {
				after: after.map(str::to_owned),
			};
			let list = client.get_query_state(&query_scope::<ListReviewAppeals>(), &list.into());
			assert!(list.unwrap().error.is_some(), "it was asked for again");
			// The answer waits where they left it.
			on_page.set(after.map(str::to_owned));
			ui.pump();
			assert_eq!(ui.find_all(&bridge).len(), 1, "{after:?}");
			let said = Finder::aria_role(AriaRole::Alert, CANNOT_ACCEPT);
			assert_eq!(ui.find_all(&said).len(), 1, "{after:?}: {}", ui.tree());

			let (ui, ..) = refused_on(after, then, "alreadyResolved", Vec::new());
			assert_eq!(ui.find_all(&decided).len(), 1, "{after:?}: {}", ui.tree());
		}
	}

	#[test]
	fn an_appeal_that_cannot_be_accepted_says_so_before_anyone_presses() {
		let state = |ui: &WidgetTester, name| ButtonState::of(&ui.find(&button(name)).unwrap());
		for (reviewer_can_accept, code, said, unsaid) in [
			(false, "reviewClosed", CANNOT_ACCEPT, FOR_REVIEWERS),
			(false, "notReviewer", CANNOT_ACCEPT, FOR_REVIEWERS),
			(true, "notReviewer", FOR_REVIEWERS, CANNOT_ACCEPT),
			(false, RECORDING_UNAVAILABLE, CANNOT_ACCEPT, NO_RECORDING),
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
				ListReviewAppeals { after: None }.into(),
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
					ListReviewAppeals { after: None }.into(),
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

	const EMAILED: &str =
		"Verily emails you about new appeals on your actions, at most once a day.";
	const NOT_EMAILED: &str = "Verily doesn't email you about new appeals.";
	const STOP: &str = "Don't email me";
	const START: &str = "Email me";
	const UNSAVED: &str = "We couldn't save that. Try again.";

	fn emailed(client: &QueryClient, emails: AppealEmails) {
		let scope = query_scope::<GetAppealEmails>();
		client.set_query_data(&scope, GetAppealEmails {}.into(), emails);
	}

	/// The setting of somebody whom `knows` tells the page about. The server needs
	/// a second for each change, and gives `answers` in turn.
	fn emails_of(
		knows: impl Fn(&QueryClient) + 'static,
		answers: Vec<Result<AppealEmails, FnError>>,
	) -> (WidgetTester, Arc<Mutex<Vec<bool>>>) {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let (calls, answers) = (sent.clone(), Arc::new(Mutex::new(answers.into_iter())));
		let scope = MutationScope::new(move |set: SetAppealEmails| {
			calls.lock().unwrap().push(set.on);
			let answer = answers.lock().unwrap().next().expect("an answer");
			async move {
				sleep(Duration::from_secs(1)).await;
				answer
			}
		});
		crate::test_runtime::set_clock(TODAY * 1000);
		let mut knows = Some(knows);
		let ui = tester(move || {
			if let Some(knows) = knows.take() {
				knows(&use_query_client());
			}
			View().children(emails(scope.clone()))
		});
		(ui, sent)
	}

	/// The node that a press on this button reaches. It keeps the focus for as
	/// long as it's the same.
	fn node(ui: &WidgetTester, name: &str) -> NodeId {
		let frame = ui.find(&button(name)).unwrap().frame;
		let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
		ui.surface().hit_test(x, y).unwrap()
	}

	fn ready(ui: &WidgetTester, name: &str) -> bool {
		ButtonState::of(&ui.find(&button(name)).unwrap()) == ButtonState::Ready
	}

	fn alerts(ui: &WidgetTester) -> usize {
		let alert = Finder::aria_role(AriaRole::Alert, UNSAVED);
		ui.find_all(&alert).len()
	}

	#[test]
	fn one_button_turns_the_emails_off_and_on_and_keeps_the_focus() {
		let (mut ui, sent) = emails_of(
			|client| emailed(client, AppealEmails::On),
			vec![Ok(AppealEmails::Off), Ok(AppealEmails::On)],
		);
		let focus = node(&ui, STOP);
		for (says, press, then, next, asked) in [
			(EMAILED, STOP, NOT_EMAILED, START, &[false][..]),
			(NOT_EMAILED, START, EMAILED, STOP, &[false, true]),
		] {
			ui.find(&Finder::text(says)).unwrap();
			let pressed = node(&ui, press);
			for _ in 0..2 {
				ui.surface().dispatch_event(pressed, &NativeEvent::Press);
			}
			ui.pump();
			let saving = ui.find(&button("Saving…")).unwrap();
			assert_eq!(ButtonState::of(&saving), ButtonState::BUSY);
			assert_eq!(node(&ui, "Saving…"), focus);
			// Nothing has changed yet, and another press asks for nothing.
			ui.find(&Finder::text(says)).unwrap();
			let _ = ui.tap(&button("Saving…"));

			advance(Duration::from_secs(1));
			ui.pump();
			ui.find(&Finder::text(then)).unwrap();
			assert!(ui.find_all(&Finder::text(says)).is_empty());
			assert!(ready(&ui, next));
			assert_eq!(node(&ui, next), focus);
			assert_eq!(*sent.lock().unwrap(), asked);
			assert_eq!(alerts(&ui), 0);
		}
	}

	#[test]
	fn emails_that_could_not_be_turned_off_say_so_and_stay_on() {
		let refused = Err(FnError::Network("private diagnostic".into()));
		let (mut ui, sent) = emails_of(
			|client| emailed(client, AppealEmails::On),
			vec![refused, Ok(AppealEmails::Off)],
		);
		let focus = node(&ui, STOP);
		ui.tap(&button(STOP)).unwrap();
		advance(Duration::from_secs(1));
		ui.pump();
		assert_eq!(alerts(&ui), 1, "{}", ui.tree());
		ui.find(&Finder::text(EMAILED)).unwrap();
		assert!(ready(&ui, STOP));
		assert_eq!(node(&ui, STOP), focus);

		ui.tap(&button(STOP)).unwrap();
		assert_eq!(alerts(&ui), 0, "nobody knows yet");
		assert_eq!(node(&ui, "Saving…"), focus);
		advance(Duration::from_secs(1));
		ui.pump();
		ui.find(&Finder::text(NOT_EMAILED)).unwrap();
		assert_eq!(alerts(&ui), 0);
		assert_eq!(*sent.lock().unwrap(), [false, false]);
	}

	#[test]
	fn a_read_that_began_before_the_save_does_not_turn_the_emails_back_on() {
		// It reads the setting before the change, and its answer takes longer.
		let server = QueryScope::new(|_: Args<GetAppealEmails>| async {
			sleep(Duration::from_secs(5)).await;
			Ok::<_, FnError>(AppealEmails::On)
		})
		.with_name(query_scope::<GetAppealEmails>().name());
		let knows = move |client: &QueryClient| {
			client.set_query_data(&server, GetAppealEmails {}.into(), AppealEmails::On);
			drop(client.invalidate_scope(&server));
		};
		let (mut ui, _) = emails_of(knows, vec![Ok(AppealEmails::Off)]);
		ui.tap(&button(STOP)).unwrap();
		for seconds in [1, 10] {
			advance(Duration::from_secs(seconds));
			ui.pump();
			ui.find(&Finder::text(NOT_EMAILED)).unwrap();
		}
	}

	#[test]
	fn the_page_offers_to_change_the_emails_only_where_it_knows_about_them() {
		for (emails, says, offers) in [
			(Some(AppealEmails::On), Some(EMAILED), Some(STOP)),
			(Some(AppealEmails::Off), Some(NOT_EMAILED), Some(START)),
			(Some(AppealEmails::Unavailable), None, None),
			// Before the server said so, and once it has refused to.
			(None, None, None),
		] {
			for appeals in [vec![], vec![appeal("bridge")]] {
				let case = format!("{emails:?} with {} appeals", appeals.len());
				let empty = usize::from(appeals.is_empty());
				let mut page = visit(appeals);
				if let Some(emails) = emails {
					emailed(&page.client, emails);
				}
				page.ui.pump();
				for answered in [false, true] {
					if answered {
						page.answer();
					}
					for line in [EMAILED, NOT_EMAILED] {
						let shown = usize::from(says == Some(line));
						assert_eq!(page.shows(line), shown, "{case}: {line}");
					}
					for name in [STOP, START] {
						let shown = usize::from(offers == Some(name));
						assert_eq!(page.state(name).len(), shown, "{case}: {name}");
					}
					assert_eq!(page.shows("No appeals"), empty, "{case}");
					assert_eq!(page.shows("Visit the bridge"), 1 - empty, "{case}");
					assert_eq!(page.shows("We couldn't load appeals"), 0, "{case}");
				}
			}
		}
	}

	#[test]
	fn a_failure_about_the_emails_is_over_with_the_visit() {
		let mut page = visit(Vec::new());
		emailed(&page.client, AppealEmails::On);
		page.ui.pump();
		page.press(STOP, 0);
		assert_eq!(page.sent::<SetAppealEmails>(), 1);
		page.answer();
		assert_eq!(page.shows(UNSAVED), 1);
		page.leave();
		page.enter();
		assert_eq!(page.shows(EMAILED), 1);
		assert_eq!(page.shows(UNSAVED), 0);
		assert_eq!(page.state(STOP), [ButtonState::Ready]);
	}
}
