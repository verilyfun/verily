//! How a person's own attempt stands, in the same words wherever it is shown:
//! on the action's page, right after the last proof, and in Me.

use leptoskit::component;
use leptoskit::native::Live;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryObserverOptions;
use leptoskit::query::use_query_with;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;

use crate::availability;
use crate::chrome;
use crate::emails;
use crate::follow::At;
use crate::follow::Follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AppealReceipt;
use crate::model::AppealStatus;
use crate::model::AttemptRow;
use crate::model::AttemptStatus;
use crate::model::NoReward;
use crate::model::PayoutRow;
use crate::model::PayoutStatus;
use crate::model::ProofReason;
use crate::ops::GetAction;
use crate::ops::ListMyAttempts;
use crate::ops::ListMyPayouts;
use crate::ops::SubmitAppeal;
use crate::routes::Capture;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;
use crate::written::Written;

/// `3 January, 09:00` in the person's own time, or nothing without a date.
pub(crate) fn dated(instant: Option<&str>, l10n: &L10n) -> Option<String> {
	instant.and_then(|at| availability::words(at, availability::now(), l10n))
}

/// What the person who decided an appeal wrote to the one who sent it, if it says
/// anything. It's someone else's, so it is only ever plain text, and nothing
/// here says whose.
pub(crate) fn appeal_answer(answer: Option<&str>) -> Option<Element> {
	let answer = answer.filter(|answer| !answer.trim().is_empty())?;
	Some(
		View()
			.class("flex flex-col gap-1")
			.child(chrome::Label(use_l10n().appeal_answer_heading()))
			.child(chrome::Body(answer.to_owned())),
	)
}

/// Where an attempt stands and why. A verified one gets the stamp; one with a
/// person says so in violet; an appeal, when the server allows it, is made
/// right here.
pub(crate) fn standing(row: &AttemptRow, seed: i64) -> Fragment {
	let l10n = use_l10n();
	let status = match row.status {
		AttemptStatus::Verified => View()
			.class(theme::ROW)
			.child(
				View()
					.class("-rotate-[8deg]")
					.child(sketches::stamp(72.0, seed + 1)),
			)
			.child(chrome::Label(l10n.attempt_status_verified())),
		AttemptStatus::PendingReview => {
			chrome::Chip(Role::Review, l10n.attempt_status_pending_review(), seed + 1)
		}
		AttemptStatus::CollectingEvidence | AttemptStatus::Verifying => chrome::ProofRow::builder()
			.text(match &row.waiting_for {
				Some(app) => l10n.action_pull_waiting_title(app),
				None if row.status == AttemptStatus::CollectingEvidence && !row.can_continue => {
					l10n.attempt_status_unfinished().to_owned()
				}
				None => status_name(row.status).to_owned(),
			})
			.outcome(chrome::Outcome::Open)
			.seed(seed + 1)
			.build(),
		AttemptStatus::Rejected | AttemptStatus::CapacityReached => {
			chrome::Label(status_name(row.status))
		}
	};
	let until = dated(row.appeal_until.as_deref(), &l10n);
	let deadline = until.filter(|_| row.status == AttemptStatus::Rejected);
	let deadline = match row.appeal {
		AppealStatus::Available => deadline.map(|date| l10n.me_appeal_until(&date)),
		AppealStatus::Unavailable => deadline.map(|date| l10n.me_appeal_ended(&date)),
		AppealStatus::Pending if row.appeal_proof_gone => {
			Some(l10n.me_appeal_proof_gone().to_owned())
		}
		_ => None,
	};
	// Without an appeal, the answer to one that came too late is above.
	let follow = Follow::of(&appeal_key(&row.id));
	let answers = |element| follow.at(At::Answer, element);
	let deadline = deadline.map(chrome::Muted);
	let (status, deadline) = match (row.appeal, deadline) {
		(AppealStatus::Unavailable, Some(deadline)) => (status, Some(answers(deadline))),
		(AppealStatus::Unavailable, None) => (answers(status), None),
		(_, deadline) => (status, deadline),
	};
	let appeal = match row.appeal {
		AppealStatus::Available => Some(AppealForm(row.id.clone(), false)),
		AppealStatus::Pending => Some(AppealForm(row.id.clone(), true)),
		AppealStatus::Accepted => Some(answers(chrome::Muted(l10n.me_appeal_accepted()))),
		AppealStatus::Rejected => Some(answers(chrome::Muted(l10n.action_appeal_rejected()))),
		AppealStatus::Unavailable => None,
	};
	let is_decided = matches!(row.appeal, AppealStatus::Accepted | AppealStatus::Rejected);
	let answer = row.appeal_answer.as_deref().filter(|_| is_decided);
	Fragment::new()
		.with(status)
		.with(why(row.status, row.reason, row.no_reward, &l10n).map(chrome::Body))
		.with(deadline)
		.with(appeal)
		.with(appeal_answer(answer))
}

/// Where an attempt stands, in a few words.
pub(crate) fn status_name(status: AttemptStatus) -> &'static str {
	let l10n = use_l10n();
	match status {
		AttemptStatus::CollectingEvidence => l10n.attempt_status_collecting_evidence(),
		AttemptStatus::Verifying => l10n.attempt_status_verifying(),
		AttemptStatus::PendingReview => l10n.attempt_status_pending_review(),
		AttemptStatus::Verified => l10n.attempt_status_verified(),
		AttemptStatus::Rejected => l10n.attempt_status_rejected(),
		AttemptStatus::CapacityReached => l10n.attempt_status_capacity_reached(),
	}
}

/// Why proof wasn't accepted, waits for a person, or won nothing.
pub(crate) fn why(
	status: AttemptStatus,
	reason: Option<ProofReason>,
	no_reward: Option<NoReward>,
	l10n: &L10n,
) -> Option<&'static str> {
	match status {
		AttemptStatus::Rejected => Some(match reason {
			Some(ProofReason::NotShown) => l10n.proof_reason_not_accepted(),
			Some(ProofReason::RecordingLength) => l10n.proof_reason_recording_length(),
			Some(ProofReason::WordNotHeard) => l10n.proof_reason_challenge_word_not_heard(),
			Some(ProofReason::OutsideArea) => l10n.proof_reason_wrong_place(),
			Some(ProofReason::LocationUnclear) => l10n.proof_reason_location_unclear(),
			Some(ProofReason::PhoneClock) => l10n.proof_reason_clock_wrong(),
			Some(ProofReason::WrongCode) => l10n.proof_reason_code_not_matched(),
			Some(ProofReason::MovementNotMatched) => l10n.proof_reason_motion_not_matched(),
			Some(ProofReason::CaptureNotVerified) => l10n.proof_reason_capture_not_verified(),
			Some(ProofReason::AppNotConfirmed) => l10n.proof_reason_app_not_confirmed(),
			Some(ProofReason::AppNoAnswer) => l10n.proof_reason_app_no_answer(),
			Some(ProofReason::PayoutReview | ProofReason::Other) | None => {
				l10n.action_rejected_body()
			}
		}),
		AttemptStatus::PendingReview if reason == Some(ProofReason::PayoutReview) => {
			Some(l10n.proof_reason_payout_review())
		}
		AttemptStatus::Verified => no_reward.map(|reason| match reason {
			NoReward::AllTaken => l10n.reward_outcome_pool_empty(),
			NoReward::AccountLimit => l10n.reward_outcome_account_limit(),
			NoReward::Ended => l10n.reward_outcome_pool_ended(),
			NoReward::Other => l10n.reward_outcome_other(),
		}),
		_ => None,
	}
}

/// How a payout stands. The words already include the amount.
pub(crate) fn payout(row: &PayoutRow, seed: i64) -> Fragment {
	let l10n = use_l10n();
	let amount = &row.amount_label;
	let status = match row.status {
		PayoutStatus::AwaitingWallet => l10n.payout_awaiting_wallet(amount),
		PayoutStatus::OnItsWay => l10n.payout_on_its_way(amount),
		PayoutStatus::Released => l10n.payout_released(amount),
		PayoutStatus::HeldForReview => l10n.payout_held_for_review(amount),
		PayoutStatus::Failed => l10n.payout_failed(amount),
		PayoutStatus::Expired => l10n.payout_expired(amount),
	};
	let status = match row.status {
		PayoutStatus::HeldForReview => chrome::Chip(Role::Review, status, seed + 2),
		PayoutStatus::Released => chrome::Chip(Role::Reward, status, seed + 2),
		_ => chrome::Body(status),
	};
	// Nobody pays it after that.
	let link_by = dated(row.link_wallet_by.as_deref(), &l10n)
		.map(|date| chrome::Body(l10n.me_payout_payable_until(&date)));
	Fragment::new().with(status).with(link_by)
}

/// The payout that a verified attempt won, if it won one. The list may date
/// from before the attempt was verified, so this always asks for a new one.
pub(crate) fn won(attempt_id: &str) -> Option<PayoutRow> {
	let args = Args::new(ListMyPayouts {});
	let options = QueryObserverOptions::new().with_stale_time(std::time::Duration::ZERO);
	let payouts = use_query_with(
		query_scope::<ListMyPayouts>(),
		move || args.clone(),
		options,
	);
	payouts
		.data()?
		.into_iter()
		.find(|row| row.attempt_id.as_deref() == Some(attempt_id))
}

/// The person's attempt on the action's own page, once it asks nothing more of
/// them. While it waits for an App, the page of its `proof` says when that answers.
#[component]
pub(crate) fn Done(row: AttemptRow, proof: Option<String>, navigation: Navigation) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let next = match (row.status, &row.waiting_for) {
		(AttemptStatus::Verifying, _) => Some(l10n.action_checking_body().to_owned()),
		(AttemptStatus::PendingReview, _) => Some(l10n.action_review_body().to_owned()),
		(_, Some(app)) => Some(l10n.action_pull_waiting_body(app)),
		_ => None,
	};
	let emailed = emails::later_result(next.is_some());
	let asked = row.waiting_for.is_some();
	let wait = proof.filter(|_| asked).map(|requirement| {
		let page = Route::Capture(Capture {
			attempt: row.id.clone(),
			requirement,
		});
		let navigation = navigation.clone();
		chrome::Quiet::builder()
			.label(l10n.action_pull_see_answer())
			.on_press(move || navigation.navigate(page.clone()))
			.seed(seed + 7)
			.build()
	});
	let payout = (row.status == AttemptStatus::Verified)
		.then(|| won(&row.id))
		.flatten();
	let wallet = payout
		.as_ref()
		.is_some_and(|payout| payout.status == PayoutStatus::AwaitingWallet)
		.then(|| {
			chrome::Quiet::builder()
				.label(l10n.action_add_wallet())
				.on_press(move || navigation.navigate(Route::Me))
				.seed(seed + 9)
				.build()
		});
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(l10n.action_your_proof()))
			.with(standing(&row, seed))
			.with(next.map(chrome::Muted))
			.with(emailed.map(chrome::Muted))
			.with(wait)
			.with(payout.map(|payout| self::payout(&payout, seed)))
			.with(wallet),
	)
	.test_id("own-attempt")
}

/// Contest one decision: the reason stays on this attempt. It is `sent` when the
/// server says so.
#[component]
fn AppealForm(attempt_id: String, sent: bool) -> Element {
	if sent {
		appeal_sent(Follow::of(&appeal_key(&attempt_id)))
	} else {
		appeal_form(attempt_id, mutation_scope::<SubmitAppeal>())
	}
}

/// The form shows this line before the page is read again, and the page shows it
/// in the same place afterwards. So the focus stays on it.
fn appeal_sent(follow: Follow) -> Element {
	let line = chrome::Chip(Role::Review, use_l10n().me_appeal_pending(), 209);
	follow.at(At::Answer, line)
}

fn appeal_key(attempt_id: &str) -> String {
	format!("me.appeal.{attempt_id}")
}

/// Asks for everything that says how the attempt stands.
async fn read_again(client: &QueryClient) {
	client.invalidate_scope(&query_scope::<GetAction>()).await;
	client
		.invalidate_scope(&query_scope::<ListMyAttempts>())
		.await;
}

fn appeal_form(
	attempt_id: String,
	scope: MutationScope<SubmitAppeal, AppealReceipt, FnError>,
) -> Element {
	let l10n = use_l10n();
	let key = appeal_key(&attempt_id);
	let reason = remember(&format!("{key}.reason"), String::new);
	let open = remember(&format!("{key}.open"), || false);
	let sent = remember(&format!("{key}.sent"), || false);
	let follow = Follow::of(&key);
	let submit = mutation(
		&format!("{key}.submit"),
		scope
			.with_on_success_async(move |args| async move {
				sent.set(true);
				open.set(false);
				reason.set(String::new());
				follow.answered(At::Answer);
				read_again(&args.client).await;
			})
			.with_on_error_async(move |args| async move {
				// Its time is over, it was appealed on another phone, or it was decided
				// anew. The form goes once the page knows. Otherwise it would offer
				// another appeal for a moment.
				let news = ["appealClosed", "alreadyAppealed", "notRejected"];
				if news.contains(&args.error.message()) {
					read_again(&args.client).await;
					follow.answered(At::Answer);
				}
			}),
	);
	if sent.get() {
		return appeal_sent(follow);
	}
	if !open.get() {
		let button = chrome::Quiet::builder()
			.label(l10n.me_appeal())
			.seed(201)
			.on_press(move || {
				open.set(true);
				follow.to(At::Form);
			})
			.build();
		return View()
			.class(theme::STACK)
			.child(chrome::Body(l10n.action_appeal_invite()))
			.child(follow.at(At::Button, button))
			.on_focus(move || follow.here());
	}
	let written = Written::appeal(&key, reason, follow);
	let pending = submit.is_pending();
	// Asking again can't change that the time to appeal has passed.
	let closed = submit
		.error()
		.is_some_and(|error| error.message() == "appealClosed");
	let too_late = closed.then(|| follow.at(At::Answer, chrome::Body(l10n.me_appeal_closed())));
	let failed = (submit.is_error() && !closed).then(|| chrome::Body(l10n.me_appeal_failed()));
	View()
		.class(theme::STACK)
		.child(follow.at(At::Form, chrome::Title(l10n.me_appeal_title())))
		.child(chrome::Muted(l10n.me_appeal_body()))
		.child(written.field(
			&attempt_id,
			l10n.me_appeal_reason_label(),
			l10n.me_appeal_reason_hint(),
			pending,
			move |next| {
				if !submit.is_pending() {
					reason.set(next.to_owned());
				}
			},
		))
		.child(chrome::Muted(l10n.me_appeal_reason_helper()))
		.child(chrome::Muted(l10n.me_appeal_proof_shared()))
		.child(
			View()
				.class(theme::STACK)
				.child(if pending {
					chrome::Waiting(l10n.me_appeal_send(), true)
				} else {
					chrome::Primary::builder()
						.label(l10n.me_appeal_send())
						.seed(207)
						.disabled(closed)
						.on_press(move || {
							if submit.is_pending() || !written.sends() {
								return;
							}
							follow.here();
							submit.mutate(SubmitAppeal {
								attempt_id: attempt_id.clone(),
								reason: reason.get().trim().to_owned(),
							});
						})
						.build()
				})
				.child(
					chrome::Quiet::builder()
						.label(l10n.me_appeal_cancel())
						.seed(211)
						.disabled(pending)
						.on_press(move || {
							open.set(false);
							follow.to(At::Button);
						})
						.build(),
				),
		)
		.children(too_late)
		// It's there while it is empty, so that a screen reader says what comes. The
		// focus stays on the button then.
		.child(View().aria_live(Live::Polite).children(failed))
		.on_focus(move || follow.here())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::emails::tests::assert_tells_who_waits;
	use crate::follow::tests::{Led, announced, assert_only_leads_who_waits};
	use crate::partner_test::{ButtonState, button, tester};
	use crate::state::use_visit_query;
	use leptoskit::query::{QueryScope, try_sleep, use_query_client};
	use leptoskit_testing::{Finder, WidgetTester};
	use std::sync::{Arc, Mutex};
	use std::time::Duration;

	fn row() -> AttemptRow {
		AttemptRow {
			id: "private-attempt-id".into(),
			action_title: "Visit the market".into(),
			status: AttemptStatus::Rejected,
			appeal: AppealStatus::Unavailable,
			appeal_until: None,
			appeal_proof_gone: false,
			appeal_answer: None,
			action_id: None,
			started_at: None,
			reason: None,
			no_reward: None,
			can_continue: false,
			waiting_for: None,
		}
	}

	#[test]
	fn a_refusal_says_until_when_it_can_be_appealed() {
		let refused = |appeal, gone| AttemptRow {
			appeal,
			appeal_until: Some("2026-01-03T09:00:30Z".into()),
			appeal_proof_gone: gone,
			..row()
		};
		let shown = |row: AttemptRow| {
			tester(move || View().children(standing(&row, 3)))
				.tree()
				.to_string()
		};
		let open = shown(refused(AppealStatus::Available, false));
		assert!(open.contains("You can appeal until 3 January"));
		let over = shown(refused(AppealStatus::Unavailable, false));
		assert!(over.contains("You could appeal this until 3 January"));
		let gone = "we delete proof after that";
		assert!(shown(refused(AppealStatus::Pending, true)).contains(gone));
		for other in [
			refused(AppealStatus::Pending, false),
			refused(AppealStatus::Rejected, false),
			row(),
		] {
			let tree = shown(other);
			assert!(!tree.contains("appeal until") && !tree.contains(gone));
		}
	}

	#[test]
	fn a_decided_appeal_shows_the_answer_under_its_outcome() {
		const ANSWER: &str = "The sign is in the corner, so it counts.";
		let l10n = L10n::new(&[]);
		let shown = |appeal, answer: Option<&str>| {
			let row = AttemptRow {
				appeal,
				appeal_answer: answer.map(str::to_owned),
				..row()
			};
			let ui = tester(move || View().children(standing(&row, 3)));
			ui.tree().to_string()
		};
		for (appeal, outcome) in [
			(AppealStatus::Accepted, l10n.me_appeal_accepted()),
			(AppealStatus::Rejected, l10n.action_appeal_rejected()),
		] {
			let tree = shown(appeal, Some(ANSWER));
			let at = [outcome, "The answer", ANSWER].map(|words| tree.find(words));
			assert!(at.is_sorted() && at[0].is_some(), "{at:?}: {tree}");
			for nothing in [None, Some("  ")] {
				let tree = shown(appeal, nothing);
				assert!(tree.contains(outcome) && !tree.contains("The answer"));
			}
		}
		for open in [
			AppealStatus::Available,
			AppealStatus::Pending,
			AppealStatus::Unavailable,
		] {
			let tree = shown(open, Some(ANSWER));
			assert!(!tree.contains("The answer") && !tree.contains(ANSWER));
		}
	}

	/// Sends an appeal that the server refuses with `code`. Also says whether
	/// the page and the list of attempts are asked for again.
	fn refused_appeal(code: &'static str) -> (WidgetTester, [bool; 2]) {
		let scope = MutationScope::new(move |_: SubmitAppeal| {
			std::future::ready(Err::<AppealReceipt, _>(FnError::Invalid(code.into())))
		});
		let queries = Arc::new(Mutex::new(None::<QueryClient>));
		let known = queries.clone();
		let action = GetAction {
			action_id: "river".into(),
		};
		let page = action.clone();
		let mut tester = tester(move || {
			known.lock().unwrap().get_or_insert_with(|| {
				let client = use_query_client();
				client.set_query_data(
					&query_scope::<GetAction>(),
					page.clone().into(),
					crate::partner_test::any_action(),
				);
				client.set_query_data(
					&query_scope::<ListMyAttempts>(),
					ListMyAttempts {}.into(),
					Vec::new(),
				);
				client
			});
			appeal_form("attempt".into(), scope.clone())
		});
		write_appeal(&mut tester);
		tester.tap(&button("Send appeal")).unwrap();
		crate::test_runtime::settle();
		tester.pump();
		let client = queries.lock().unwrap().clone().unwrap();
		let page = client.get_query_state(&query_scope::<GetAction>(), &action.into());
		let list =
			client.get_query_state(&query_scope::<ListMyAttempts>(), &ListMyAttempts {}.into());
		let again = [
			page.unwrap().meta.is_invalidated,
			list.unwrap().meta.is_invalidated,
		];
		(tester, again)
	}

	#[test]
	fn an_appeal_that_came_too_late_is_not_offered_again() {
		let (tester, again) = refused_appeal("appealClosed");
		let said = Finder::text("The time to appeal this has passed.");
		assert_eq!(tester.find_all(&said).len(), 1);
		assert!(!tester.tree().contains("Please try again."));
		let send = tester.find(&button("Send appeal")).unwrap();
		assert_eq!(send.props.enabled, Some(false));
		let mut led = Led::default();
		assert_eq!(led.to(&tester), "The time to appeal this has passed.");
		// Whoever is led there hears it already.
		assert_eq!(announced(&tester), [""]);
		assert_eq!(again, [true; 2]);
	}

	/// The page reads the attempt again after an appeal, and then this says what
	/// came of it.
	#[test]
	fn the_focus_goes_to_how_an_appealed_attempt_stands() {
		// A date in another year than this one says which.
		crate::test_runtime::set_clock(1_767_225_600_000);
		let until = Some("2026-01-03T09:00:30Z".to_owned());
		for (status, appeal, appeal_until, said) in [
			(
				AttemptStatus::Rejected,
				AppealStatus::Pending,
				until.clone(),
				"Appeal sent · waiting for the creator",
			),
			(
				AttemptStatus::Rejected,
				AppealStatus::Unavailable,
				until.clone(),
				"You could appeal this until 3 January, 09:00 UTC.",
			),
			(
				AttemptStatus::Rejected,
				AppealStatus::Rejected,
				until,
				"Your appeal was read and the decision stands.",
			),
			(
				AttemptStatus::Verified,
				AppealStatus::Accepted,
				None,
				"Appeal accepted",
			),
			(
				AttemptStatus::PendingReview,
				AppealStatus::Unavailable,
				None,
				"With a reviewer",
			),
		] {
			let row = AttemptRow {
				status,
				appeal,
				appeal_until,
				..row()
			};
			let mut asks = true;
			let ui = tester(move || {
				if std::mem::take(&mut asks) {
					Follow::of(&appeal_key(&row.id)).to(At::Answer);
				}
				View().children(standing(&row, 3))
			});
			assert_eq!(Led::default().to(&ui), said, "{status:?} {appeal:?}");
		}
	}

	#[test]
	fn a_refusal_that_says_nothing_new_leaves_the_page_as_it_is() {
		let (tester, again) = refused_appeal("private diagnostic");
		assert_eq!(again, [false; 2]);
		let failed = Finder::text("We couldn't send your appeal. Please try again.");
		assert!(tester.find(&failed).is_ok());
		assert!(tester.find(&button("Send appeal")).is_ok());
	}

	/// The attempt says how its appeal stands, once it's read again. Until then,
	/// the page doesn't offer another appeal.
	#[test]
	fn an_attempt_that_was_appealed_or_decided_meanwhile_is_read_again() {
		let appealed = AttemptRow {
			appeal: AppealStatus::Pending,
			..row()
		};
		let reviewed = AttemptRow {
			status: AttemptStatus::PendingReview,
			appeal: AppealStatus::Unavailable,
			appeal_until: None,
			..row()
		};
		for (code, stands, said) in [
			(
				"alreadyAppealed",
				appealed,
				"Appeal sent · waiting for the creator",
			),
			("notRejected", reviewed, "With a reviewer"),
		] {
			crate::test_runtime::set_clock(1_798_231_585_000);
			let answer = Arc::new(Mutex::new(Err(FnError::Server("unavailable".into()))));
			let server = answer.clone();
			let server = QueryScope::new(move |_: Args<ListMyAttempts>| {
				let answer = server.lock().unwrap().clone();
				async move {
					let _ = try_sleep(Duration::from_secs(1)).await;
					answer
				}
			})
			.with_name(query_scope::<ListMyAttempts>().name());
			let scope = MutationScope::new(move |_: SubmitAppeal| {
				std::future::ready(Err::<AppealReceipt, _>(FnError::Server(code.into())))
			});
			let mut known = Some(vec![AttemptRow {
				appeal: AppealStatus::Available,
				..row()
			}]);
			let mut ui = tester(move || {
				if let Some(known) = known.take() {
					use_query_client().set_query_data(&server, ListMyAttempts {}.into(), known);
				}
				let attempts = use_visit_query(ListMyAttempts {});
				let attempt = attempts.data().unwrap().remove(0);
				if attempt.appeal == AppealStatus::Available {
					appeal_form(attempt.id, scope.clone())
				} else {
					View().children(standing(&attempt, 3))
				}
			});
			let mut led = Led::default();
			write_appeal(&mut ui);
			assert_eq!(led.to(&ui), "Appeal this decision");
			let failed = Finder::text("We couldn't send your appeal. Please try again.");
			let send = |ui: &mut WidgetTester| {
				ui.tap(&button("Send appeal")).unwrap();
				crate::test_runtime::advance(Duration::ZERO);
				ui.pump();
				let send = ui.find(&button("Send appeal")).unwrap();
				assert_eq!(ButtonState::of(&send), ButtonState::BUSY, "{code}");
				assert!(led.stays(ui), "{code}");
				for _ in 0..30 {
					crate::test_runtime::advance(Duration::from_secs(1));
					ui.pump();
				}
			};
			send(&mut ui);
			assert!(ui.find(&failed).is_ok(), "{code}");
			*answer.lock().unwrap() = Ok(vec![stands]);
			send(&mut ui);
			assert_eq!(led.to(&ui), said, "{code}");
			assert!(ui.find(&button("Send appeal")).is_err(), "{code}");
		}
	}

	const REASON: &str = "What should they know?";

	/// The open appeal form, and the reasons that it has sent.
	fn written_form() -> (WidgetTester, Arc<Mutex<Vec<String>>>) {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let seen = sent.clone();
		let scope = MutationScope::new(move |input: SubmitAppeal| {
			seen.lock().unwrap().push(input.reason);
			std::future::ready(Ok::<_, FnError>(AppealReceipt {
				id: "stored".into(),
			}))
		});
		let mut ui = tester(move || appeal_form("attempt".into(), scope.clone()));
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		(ui, sent)
	}

	fn write(ui: &mut WidgetTester, text: &str) {
		ui.enter_text(&Finder::label(REASON), text).unwrap();
		ui.pump();
	}

	fn send(ui: &mut WidgetTester) {
		ui.tap(&button("Send appeal")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
	}

	/// What the reason's field says is wrong with it.
	fn wrong(ui: &WidgetTester) -> Option<String> {
		let field = ui.find(&Finder::label(REASON)).unwrap();
		let said = field.props.aria().description.clone();
		if let Some(said) = &said {
			assert_eq!(ui.find_all(&Finder::text(said.as_str())).len(), 1);
		}
		said
	}

	#[test]
	fn a_press_on_a_reason_that_cannot_be_sent_says_why_at_the_field() {
		const EMPTY: &str = "Write what your proof shows, then send it.";
		const TOO_LONG: &str = "Too long by 2 characters.";
		const UNSENDABLE: &str =
			"Part of that text can't be sent. Type it yourself instead of pasting it.";
		let long = "é".repeat(1002);
		for (text, said) in [
			("", EMPTY),
			(" \n ", EMPTY),
			(long.as_str(), TOO_LONG),
			("Look\0again.", UNSENDABLE),
		] {
			let (mut ui, sent) = written_form();
			write(&mut ui, text);
			assert_eq!(wrong(&ui), None, "nothing before a press");
			let mut led = Led::default();
			assert_eq!(led.to(&ui), "Appeal this decision");
			send(&mut ui);
			assert_eq!(wrong(&ui).as_deref(), Some(said), "{text:?}");
			assert!(sent.lock().unwrap().is_empty(), "{said}");
			// The field takes the focus and reads it, so nothing else does.
			led.to(&ui);
			let field = ui.find(&Finder::label(REASON)).unwrap();
			assert_eq!(field.props.focus_request, Some(led.0), "{said}");
			assert_eq!(announced(&ui), [""], "{said}");
			let alert = Finder::aria_role(leptoskit::native::Role::Alert, said);
			assert!(ui.find_all(&alert).is_empty(), "{said}");

			write(&mut ui, " All ten are there. ");
			assert_eq!(wrong(&ui), None, "{said}");
			send(&mut ui);
			assert_eq!(*sent.lock().unwrap(), ["All ten are there."], "{said}");
		}
	}

	#[test]
	fn what_a_press_said_lasts_while_it_is_still_what_is_wrong() {
		let (mut ui, _) = written_form();
		write(&mut ui, &"a".repeat(1002));
		send(&mut ui);
		write(&mut ui, &"a".repeat(1001));
		assert_eq!(wrong(&ui).as_deref(), Some("Too long by 1 character."));
		// Something else is wrong now, which the next press says.
		write(&mut ui, "");
		assert_eq!(wrong(&ui), None);
		write(&mut ui, &"a".repeat(1001));
		assert_eq!(wrong(&ui), None);

		send(&mut ui);
		assert!(wrong(&ui).is_some());
		ui.tap(&button("Cancel")).unwrap();
		ui.pump();
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		assert_eq!(wrong(&ui), None);
	}

	#[test]
	fn what_a_press_said_goes_with_the_visit() {
		let open = leptoskit::prelude::RwSignal::new(true);
		let scope = MutationScope::new(|_: SubmitAppeal| {
			std::future::pending::<Result<AppealReceipt, FnError>>()
		});
		let mut ui = tester(move || {
			if open.get() {
				appeal_form("attempt".into(), scope.clone())
			} else {
				View()
			}
		});
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		send(&mut ui);
		assert!(wrong(&ui).is_some());
		for visit in [false, true] {
			open.set(visit);
			ui.pump();
		}
		assert_eq!(wrong(&ui), None);
	}

	#[test]
	fn a_reason_of_several_lines_and_every_character_allowed_goes() {
		let (mut ui, sent) = written_form();
		let height = |ui: &WidgetTester| ui.find(&Finder::label(REASON)).unwrap().frame.height;
		write(&mut ui, "One line.");
		let short = height(&ui);
		let lines = format!("{}{}", "a\n".repeat(20), "é".repeat(960));
		assert_eq!(lines.chars().count(), 1000);
		write(&mut ui, &lines);
		let field = ui.find(&Finder::label(REASON)).unwrap();
		assert_eq!(field.kind, leptoskit::native::NativeKind::TextArea);
		assert!(height(&ui) > short);
		send(&mut ui);
		assert_eq!(*sent.lock().unwrap(), [lines]);
	}

	fn write_appeal(ui: &mut WidgetTester) {
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		ui.enter_text(&Finder::label("What should they know?"), "Please check it.")
			.unwrap();
		ui.pump();
	}

	#[test]
	fn a_late_answer_only_leads_who_waits_for_it() {
		for refused in [None, Some("appealClosed")] {
			let scope = MutationScope::new(move |_: SubmitAppeal| async move {
				let _ = try_sleep(Duration::from_secs(1)).await;
				let refused = refused.map(|code| FnError::Server(code.into()));
				refused.map_or(
					Ok(AppealReceipt {
						id: "stored".into(),
					}),
					Err,
				)
			});
			let appeal = move || appeal_form("attempt".into(), scope.clone());
			let field = "What should they know?";
			assert_only_leads_who_waits(appeal, write_appeal, field, "Send appeal");
		}
	}

	fn settle(tester: &mut WidgetTester, text: &str) {
		let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
		loop {
			crate::test_runtime::settle();
			tester.pump();
			if !tester.find_all(&Finder::text(text)).is_empty() {
				tester.pump();
				return;
			}
			assert!(
				std::time::Instant::now() < until,
				"waiting for {text}: {}",
				tester.tree()
			);
			std::thread::sleep(std::time::Duration::from_millis(1));
		}
	}

	#[test]
	fn a_finished_attempt_says_why() {
		let l10n = L10n::new(&[]);
		let rejected = |reason| (AttemptStatus::Rejected, Some(reason), None);
		let verified = |reason| (AttemptStatus::Verified, None, Some(reason));
		for ((status, reason, no_reward), words) in [
			(
				rejected(ProofReason::WordNotHeard),
				"We couldn't hear the word you were asked to say.",
			),
			(
				rejected(ProofReason::OutsideArea),
				"Your phone put you outside this action's area.",
			),
			(rejected(ProofReason::Other), l10n.action_rejected_body()),
			(
				verified(NoReward::AllTaken),
				l10n.reward_outcome_pool_empty(),
			),
			(
				verified(NoReward::AccountLimit),
				l10n.reward_outcome_account_limit(),
			),
			(verified(NoReward::Ended), l10n.reward_outcome_pool_ended()),
			(
				verified(NoReward::Other),
				"This attempt didn't win a reward",
			),
			(
				(
					AttemptStatus::PendingReview,
					Some(ProofReason::PayoutReview),
					None,
				),
				l10n.proof_reason_payout_review(),
			),
		] {
			let row = AttemptRow {
				status,
				reason,
				no_reward,
				..row()
			};
			let shown = tester(move || View().children(standing(&row, 3)));
			assert!(shown.find(&Finder::text(words)).is_ok(), "{words}");
		}
	}

	#[test]
	fn an_attempt_that_waits_says_that_an_email_comes() {
		let l10n = L10n::new(&[]);
		let asked = l10n.action_pull_waiting_body("Trail Log");
		for (status, app, wait) in [
			(
				AttemptStatus::Verifying,
				None,
				Some(l10n.action_checking_body()),
			),
			(
				AttemptStatus::PendingReview,
				None,
				Some(l10n.action_review_body()),
			),
			(
				AttemptStatus::CollectingEvidence,
				Some("Trail Log"),
				Some(asked.as_str()),
			),
			(AttemptStatus::CollectingEvidence, None, None),
			(AttemptStatus::Verified, None, None),
			(AttemptStatus::Rejected, None, None),
			(AttemptStatus::CapacityReached, None, None),
		] {
			assert_tells_who_waits(wait, |client| {
				let client = client.clone();
				let row = AttemptRow {
					status,
					waiting_for: app.map(str::to_owned),
					..row()
				};
				let navigation = Navigation::new(Route::Do);
				tester(move || {
					client.provide();
					Done(row.clone(), Some("proof".into()), navigation.clone())
				})
			});
		}
	}

	/// An older app must still read what a newer server says.
	#[test]
	fn a_reason_this_app_does_not_know_still_leaves_the_attempt_readable() {
		let mut sent = serde_json::to_value(row()).unwrap();
		sent["reason"] = "from_a_later_server".into();
		sent["no_reward"] = "from_a_later_server".into();
		let read: AttemptRow = serde_json::from_value(sent).unwrap();
		assert_eq!(read.reason, Some(ProofReason::Other));
		assert_eq!(read.no_reward, Some(NoReward::Other));
	}

	#[test]
	fn an_older_server_leaves_the_answer_to_an_appeal_out() {
		let mut sent = serde_json::to_value(row()).unwrap();
		sent.as_object_mut().unwrap().remove("appeal_answer");
		let read: AttemptRow = serde_json::from_value(sent).unwrap();
		assert_eq!(read, row());
	}

	/// The words behind a rejection never ask for another try, because the
	/// attempt is over.
	#[test]
	fn no_reason_asks_for_another_try() {
		let l10n = L10n::new(&[]);
		for reason in [
			ProofReason::NotShown,
			ProofReason::RecordingLength,
			ProofReason::WordNotHeard,
			ProofReason::OutsideArea,
			ProofReason::LocationUnclear,
			ProofReason::PhoneClock,
			ProofReason::WrongCode,
			ProofReason::MovementNotMatched,
			ProofReason::CaptureNotVerified,
			ProofReason::AppNotConfirmed,
			ProofReason::AppNoAnswer,
			ProofReason::Other,
		] {
			let words = why(AttemptStatus::Rejected, Some(reason), None, &l10n).unwrap();
			assert!(!words.contains("again"), "{words}");
		}
	}

	#[test]
	fn a_finished_attempt_says_what_it_won_and_how_to_get_it() {
		let navigation = Navigation::new(Route::Do);
		let moved = navigation.clone();
		let row = AttemptRow {
			status: AttemptStatus::Verified,
			..row()
		};
		let mut ui = tester(move || {
			let mine = PayoutRow {
				id: "payout".into(),
				action_title: "Visit the market".into(),
				amount_label: "5 USDC".into(),
				status: PayoutStatus::AwaitingWallet,
				attempt_id: Some("private-attempt-id".into()),
				link_wallet_by: None,
			};
			let other = PayoutRow {
				amount_label: "7 USDC".into(),
				attempt_id: Some("another".into()),
				..mine.clone()
			};
			use_query_client().set_query_data(
				&query_scope::<ListMyPayouts>(),
				ListMyPayouts {}.into(),
				vec![other, mine],
			);
			Done(row.clone(), None, navigation.clone())
		});
		assert!(
			ui.find(&Finder::text("Add a wallet to receive 5 USDC"))
				.is_ok()
		);
		assert!(!ui.tree().contains("7 USDC"));
		assert!(!ui.tree().contains("private-attempt-id"));
		ui.tap(&button("Add a wallet")).unwrap();
		assert_eq!(moved.current(), Route::Me);
	}

	#[test]
	fn a_payout_says_until_when_a_wallet_can_be_linked() {
		let won = |link_wallet_by: Option<&str>| PayoutRow {
			id: "payout".into(),
			action_title: "Visit the market".into(),
			amount_label: "5 USDC".into(),
			status: PayoutStatus::AwaitingWallet,
			attempt_id: None,
			link_wallet_by: link_wallet_by.map(ToOwned::to_owned),
		};
		let waiting = won(Some("2026-01-03T09:00:00Z"));
		let shown = tester(move || View().children(payout(&waiting, 3)));
		assert!(shown.tree().contains("Link a wallet by 3 January"));
		let without = won(None);
		let shown = tester(move || View().children(payout(&without, 3)));
		assert!(!shown.tree().contains("Link a wallet by"));
	}

	#[test]
	fn drafts_belong_to_their_attempt_and_submit_uses_the_selected_id() {
		let active = Arc::new(Mutex::new("first".to_owned()));
		let selected = active.clone();
		let submitted = Arc::new(Mutex::new(Vec::new()));
		let requests = submitted.clone();
		let scope = MutationScope::new(move |input: SubmitAppeal| {
			requests
				.lock()
				.unwrap()
				.push((input.attempt_id, input.reason));
			std::future::ready(Ok(AppealReceipt {
				id: "stored".into(),
			}))
		});
		let mut tester =
			tester(move || appeal_form(selected.lock().unwrap().clone(), scope.clone()));
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		tester
			.enter_text(&Finder::label("What should they know?"), "First draft")
			.unwrap();
		tester.pump();
		let shared = "Whoever decides your appeal can open your proof until it's decided.";
		assert!(tester.tree().contains(shared));
		let mut led = Led::default();
		assert_eq!(led.to(&tester), "Appeal this decision");
		tester.tap(&button("Cancel")).unwrap();
		tester.pump();
		assert_eq!(led.to(&tester), "Appeal");
		assert!(
			tester
				.find_all(&Finder::label("What should they know?"))
				.is_empty()
		);
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		assert_eq!(led.to(&tester), "Appeal this decision");
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("First draft")
		);
		*active.lock().unwrap() = "second".into();
		tester.pump();
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		assert!(tester.tree().contains("What should they know?"));
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("")
		);
		tester
			.enter_text(
				&Finder::label("What should they know?"),
				" Second explanation ",
			)
			.unwrap();
		tester.pump();
		tester.tap(&button("Send appeal")).unwrap();
		settle(&mut tester, "Appeal sent · waiting for the creator");
		assert_eq!(
			*submitted.lock().unwrap(),
			[("second".to_owned(), "Second explanation".to_owned())]
		);
		*active.lock().unwrap() = "first".into();
		tester.pump();
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("First draft")
		);
	}

	#[test]
	fn a_failed_send_keeps_the_draft_and_can_be_retried() {
		let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
		let offline = fail.clone();
		let scope = MutationScope::new(move |_input: SubmitAppeal| {
			std::future::ready(if offline.load(std::sync::atomic::Ordering::SeqCst) {
				Err(leptoskit::rpc::FnError::Server("unavailable".into()))
			} else {
				Ok(AppealReceipt {
					id: "stored".into(),
				})
			})
		});
		let mut tester = tester(move || appeal_form("attempt".into(), scope.clone()));
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		tester
			.enter_text(
				&Finder::label("What should they know?"),
				"Please check the ending.",
			)
			.unwrap();
		tester.pump();
		assert_eq!(announced(&tester), [""]);
		let mut led = Led::default();
		assert_eq!(led.to(&tester), "Appeal this decision");
		tester.tap(&button("Send appeal")).unwrap();
		let failed = "We couldn't send your appeal. Please try again.";
		settle(&mut tester, failed);
		assert_eq!(announced(&tester), [failed]);
		// The focus is on the button by now.
		assert!(led.stays(&tester));
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("Please check the ending.")
		);
		fail.store(false, std::sync::atomic::Ordering::SeqCst);
		tester.tap(&button("Send appeal")).unwrap();
		settle(&mut tester, "Appeal sent · waiting for the creator");
		assert!(tester.find_all(&button("Send appeal")).is_empty());
	}

	#[test]
	fn a_send_runs_where_the_screen_renders() {
		let rendered_on = Arc::new(Mutex::new(None));
		let callback_thread = rendered_on.clone();
		let scope = MutationScope::new(move |_: SubmitAppeal| {
			*callback_thread.lock().unwrap() = Some(std::thread::current().id());
			std::future::ready(Ok::<_, leptoskit::rpc::FnError>(AppealReceipt {
				id: "stored".into(),
			}))
		});
		let mut tester = tester(move || appeal_form("attempt".into(), scope.clone()));
		write_appeal(&mut tester);
		tester.tap(&button("Send appeal")).unwrap();
		settle(&mut tester, "Appeal sent · waiting for the creator");
		let mut led = Led::default();
		assert_eq!(led.to(&tester), "Appeal sent · waiting for the creator");
		assert_eq!(
			*rendered_on.lock().unwrap(),
			Some(std::thread::current().id()),
			"the send ran on another thread while the screen rendered here"
		);
	}

	#[test]
	fn pending_send_disables_repeated_submission_and_cancel() {
		let scope = MutationScope::new(|_: SubmitAppeal| {
			std::future::pending::<Result<AppealReceipt, leptoskit::rpc::FnError>>()
		});
		let mut tester = tester(move || appeal_form("attempt".into(), scope.clone()));
		write_appeal(&mut tester);
		tester.tap(&button("Send appeal")).unwrap();
		tester.pump();
		let send = tester.find(&button("Send appeal")).unwrap();
		assert_eq!(ButtonState::of(&send), ButtonState::BUSY);
		assert!(tester.tap(&button("Cancel")).is_err());
		assert!(
			tester
				.enter_text(
					&Finder::label("What should they know?"),
					"Changed while sending"
				)
				.is_err()
		);
	}
}
