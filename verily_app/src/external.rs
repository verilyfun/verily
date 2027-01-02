//! Resolve partner proof before opening any live capture controls.

use leptoskit::prelude::{Element, Fragment, Get, GetUntracked, Set, View, remember_keyed};
use leptoskit::query::{
	MutationScope, QueryClient, QueryFilter, Retry, use_mutation, use_query_client, use_query_with,
};
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::{Args, mutation_scope};
use verily_ink::sketches;

use crate::chrome;
use crate::emails;
use crate::l10n::use_l10n;
use crate::model::{AppProofPhase, AttemptStatus, valid_pull_reference};
use crate::ops::{
	AppLinkCode, AppProofStatus, GetAction, ListAvailableActions, ListMyAttempts,
	RequestAppVerification,
};
use crate::routes::apps::index::copyable_code;
use crate::routes::r::request::{self, Journey};
use crate::routes::{Capture, Navigation, Route};
use crate::state::query_scope;
use crate::state::{mutation, remember, visit_options};
use crate::theme;
use crate::theme::Role;

/// Only a resolved phone requirement can fall through to the viewfinder.
pub(crate) fn page(route: &Capture, navigation: &Navigation) -> Option<Element> {
	let l10n = use_l10n();
	let args = Args::new(AppProofStatus {
		attempt_id: route.attempt.clone(),
		requirement_id: route.requirement.clone(),
	});
	// A refusal is an answer. Asking again only delays it.
	let retry = Retry::decide(|failures, error| failures < 3 && !is_over(error));
	let scope = query_scope::<AppProofStatus>().with_retry(retry);
	let mut options = visit_options(&scope, &args);
	// The cache keeps the scope options from the first load, before we know
	// the phase. Only the observer showing Checking should poll.
	let checking = use_query_client()
		.get_query_state(&scope, &args)
		.filter(|known| !known.error.as_ref().is_some_and(is_over))
		.and_then(|known| known.data.flatten())
		.is_some_and(|(_, phase)| phase == AppProofPhase::Checking);
	if checking {
		options = options.with_refetch_interval(std::time::Duration::from_secs(5));
	}
	let proof = use_query_with(scope, move || args.clone(), options);
	let retry = move || {
		if !proof.is_fetching() {
			proof.refetch();
		}
	};

	if proof.error().is_some_and(|error| is_over(&error)) {
		// It was paused, or its App was turned off, since the attempt began.
		return Some(chrome::Page(
			Fragment::new()
				.with(chrome::Heading(
					l10n.capture_action_closed_title(),
					Some(l10n.capture_action_closed_body().to_owned()),
				))
				.with(
					chrome::Primary::builder()
						.label(l10n.action_app_check_again())
						.disabled(proof.is_fetching())
						.on_press(retry)
						.seed(821)
						.build(),
				),
		));
	}
	if proof.is_error() {
		return Some(chrome::Page(Fragment::new().with(chrome::Failed(
			l10n.action_load_failed_title(),
			l10n.dialog_retry(),
			retry,
		))));
	}
	let Some(resolved) = proof.data() else {
		return Some(chrome::Page(
			Fragment::new().with(chrome::Loading(l10n.action_loading())),
		));
	};
	let (partner, state) = resolved?;
	let (title, body) = match state {
		AppProofPhase::Outcome(status) => {
			return Some(outcome_page(route, navigation, status, &partner));
		}
		AppProofPhase::Ready | AppProofPhase::Retry => {
			return Some(ask_partner(
				route,
				&partner,
				state == AppProofPhase::Retry,
				proof.is_fetching(),
				mutation_scope::<RequestAppVerification>(),
			));
		}
		AppProofPhase::Checking => (
			l10n.action_pull_waiting_title(&partner),
			l10n.action_pull_waiting_body(&partner),
		),
		AppProofPhase::Expired => (
			l10n.action_pull_unanswered_title(&partner),
			l10n.action_pull_rejected_body(&partner),
		),
		AppProofPhase::AwaitPush => (
			l10n.action_pull_waiting_title(&partner),
			l10n.action_app_wait(&partner),
		),
		AppProofPhase::LinkFirst => (
			l10n.action_step_app().to_owned(),
			l10n.action_app_link_first(&partner),
		),
	};

	let emailed = emails::later_result(state == AppProofPhase::Checking);
	let code = matches!(state, AppProofPhase::LinkFirst | AppProofPhase::AwaitPush)
		.then(|| link_code(route, &partner, mutation_scope::<AppLinkCode>()));
	Some(chrome::Page(
		Fragment::new()
			.with(chrome::Heading(title, None))
			.with(
				View()
					.class(theme::STACK)
					.child(chrome::Body(body))
					.children(emailed.map(chrome::Body)),
			)
			.with(code)
			.with(if state == AppProofPhase::Expired {
				outcome_button(route, navigation, AttemptStatus::Rejected)
			} else {
				chrome::Primary::builder()
					.label(l10n.action_app_check_again())
					.disabled(proof.is_fetching())
					.on_press(retry)
					.seed(821)
					.build()
			}),
	))
}

/// Whether the action's App can't confirm this attempt any more, or not now.
fn is_over(error: &FnError) -> bool {
	error.message() == "appProofUnavailable"
}

/// Asks again how the App's proof stands.
async fn read_again(client: &QueryClient, attempt_id: String, requirement_id: String) {
	let status = Args::new(AppProofStatus {
		attempt_id,
		requirement_id,
	});
	client
		.invalidate_query(&query_scope::<AppProofStatus>(), &status)
		.await;
}

/// The link code on this visit.
#[derive(Clone, PartialEq)]
enum LinkCode {
	Hidden,
	Asked,
	Failed,
	Shown(String),
}

/// The code that tells the App whom to confirm, once the person asks for it.
/// Apps that link accounts by themselves don't need it.
fn link_code(
	route: &Capture,
	partner: &str,
	scope: MutationScope<AppLinkCode, String, FnError>,
) -> Element {
	let l10n = use_l10n();
	// It goes when the person leaves. Removing the link ends the code, so a
	// kept one could tell the App about nobody.
	let key = (&route.attempt, &route.requirement);
	let code = remember_keyed(&key, || LinkCode::Hidden);
	let ask = use_mutation(
		scope
			.with_on_success(move |args| {
				let _ = code.try_set(LinkCode::Shown(args.data));
			})
			.with_on_error_async(move |args| async move {
				let _ = code.try_set(LinkCode::Failed);
				if is_over(&args.error) {
					let sent = args.variables;
					read_again(&args.client, sent.attempt_id, sent.requirement_id).await;
				}
			}),
	);
	let state = code.get();
	if let LinkCode::Shown(code) = state {
		return chrome::Card(
			827,
			Fragment::new()
				.with(chrome::Title(l10n.action_link_code_title(partner)))
				.with(chrome::Body(l10n.action_link_code_body(partner)))
				.with(copyable_code(
					code,
					&l10n.action_link_code_title(partner),
					l10n.action_link_code_copy(),
					829,
				))
				.with(chrome::Muted(l10n.action_link_code_privacy(partner))),
		);
	}
	let route = route.clone();
	View()
		.class(theme::STACK)
		.child(chrome::Muted(l10n.action_link_code_ask(partner)))
		.children((state == LinkCode::Failed).then(|| chrome::Body(l10n.action_link_code_failed())))
		.child(
			chrome::Quiet::builder()
				.label(l10n.action_link_code_show())
				.disabled(state == LinkCode::Asked)
				.on_press(move || {
					if code.get_untracked() != LinkCode::Asked {
						// First, because a write redraws the page in a browser,
						// and that ends `ask`.
						ask.mutate(AppLinkCode {
							attempt_id: route.attempt.clone(),
							requirement_id: route.requirement.clone(),
						});
						code.set(LinkCode::Asked);
					}
				})
				.seed(831)
				.build(),
		)
}

fn ask_partner(
	route: &Capture,
	partner: &str,
	retry: bool,
	refreshing: bool,
	scope: MutationScope<RequestAppVerification, (), FnError>,
) -> Element {
	let l10n = use_l10n();
	let key = format!("capture.{}.{}.pull", route.attempt, route.requirement);
	let reference = remember(&key, String::new);
	let ask = mutation(
		&format!("{key}.submit"),
		scope
			.with_on_success_async(move |args| async move {
				let sent = args.variables;
				read_again(&args.client, sent.attempt_id, sent.requirement_id).await;
				reference.set(String::new());
			})
			.with_on_error_async(move |args| async move {
				if is_over(&args.error) {
					let sent = args.variables;
					read_again(&args.client, sent.attempt_id, sent.requirement_id).await;
				}
			}),
	);
	let busy = refreshing || ask.is_pending();
	let reference_label = l10n.action_pull_reference_label();
	let valid = valid_pull_reference(&reference.get());
	let code = link_code(route, partner, mutation_scope::<AppLinkCode>());
	let route = route.clone();
	let (title, body, label) = if retry {
		(
			l10n.action_pull_failed_title(partner),
			l10n.action_pull_failed_body().to_owned(),
			l10n.action_pull_ask_again(),
		)
	} else {
		(
			l10n.action_step_app().to_owned(),
			l10n.action_pull_intro(partner),
			l10n.action_pull_ask(),
		)
	};
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(title, Some(body)))
				.with(
					chrome::Field::builder()
						.label(reference_label)
						.placeholder(l10n.action_pull_reference_hint())
						.value(reference.get())
						.on_change(move |text| reference.set(text.to_owned()))
						.disabled(busy)
						.seed(823)
						.build(),
				)
				.with(chrome::Muted(if valid {
					l10n.action_pull_reference_help(partner)
				} else {
					l10n.action_pull_reference_invalid().to_owned()
				}))
				.with(
					ask.is_error()
						.then(|| chrome::Body(l10n.action_pull_unavailable(partner))),
				)
				.with(
					chrome::Primary::builder()
						.label(label)
						.disabled(busy || !valid)
						.on_press(move || {
							let note = reference.get();
							if !refreshing && !ask.is_pending() && valid_pull_reference(&note) {
								ask.mutate(RequestAppVerification {
									attempt_id: route.attempt.clone(),
									requirement_id: route.requirement.clone(),
									reference: (!note.trim().is_empty()).then_some(note),
								});
							}
						})
						.seed(825)
						.build(),
				)
				// Once the App has been asked, how that went matters more.
				.with((!retry).then_some(code)),
		)
		.build()
}

fn outcome_page(
	route: &Capture,
	navigation: &Navigation,
	status: AttemptStatus,
	partner: &str,
) -> Element {
	let l10n = use_l10n();
	let (title, body) = match status {
		AttemptStatus::CollectingEvidence => (
			l10n.attempt_status_collecting_evidence(),
			l10n.proof_reason_missing().to_owned(),
		),
		AttemptStatus::Verifying => (
			l10n.attempt_status_verifying(),
			l10n.action_checking_body().to_owned(),
		),
		AttemptStatus::PendingReview => (
			l10n.attempt_status_pending_review(),
			l10n.proof_reason_needs_review().to_owned(),
		),
		AttemptStatus::Verified => (
			l10n.action_verified_title(),
			l10n.action_app_confirmed(partner),
		),
		AttemptStatus::Rejected => (
			l10n.attempt_status_rejected(),
			l10n.action_pull_rejected_body(partner),
		),
		AttemptStatus::CapacityReached => (
			l10n.attempt_status_capacity_reached(),
			l10n.action_capacity_body().to_owned(),
		),
	};
	let emailed = emails::later_result(matches!(
		status,
		AttemptStatus::Verifying | AttemptStatus::PendingReview
	));
	let stamp = (status == AttemptStatus::Verified).then(|| {
		View()
			.test_id("verified-stamp")
			.class("items-center -rotate-[8deg]")
			.child(sketches::slammed_stamp(132.0, 41, 0, false))
	});

	let content = Fragment::new()
		.with(stamp)
		.with(chrome::Title(title))
		.with(chrome::Body(body))
		.with(emailed.map(chrome::Body));
	let card = if status == AttemptStatus::PendingReview {
		chrome::RoleCard(Role::Review, 807, content)
	} else {
		chrome::Card(807, content)
	};
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(card)
				.with(outcome_button(route, navigation, status)),
		)
		.build()
}

fn outcome_button(route: &Capture, navigation: &Navigation, status: AttemptStatus) -> Element {
	let l10n = use_l10n();
	let current = Route::Capture(route.clone());
	let journey = Journey::current();

	let (label, destination) = match journey.request(&current) {
		Some(request) => (l10n.do_nearby_continue(), Route::VerifyRequest(request)),
		None if matches!(
			status,
			AttemptStatus::CollectingEvidence | AttemptStatus::CapacityReached
		) =>
		{
			(l10n.navigation_find_actions(), Route::Do)
		}
		None => (l10n.me_attempts_title(), Route::Me),
	};
	let navigation = navigation.clone();
	let client = use_query_client();
	chrome::Primary::builder()
		.label(label)
		.on_press(move || {
			if navigation.current() == current {
				// Partner confirmations settle outside CompleteAttempt. Never
				// show the cached resume control while loading the result.
				if let Route::VerifyRequest(request) = &destination {
					client.remove_queries(QueryFilter::key(&request::requests(), &request.request));
				}
				client.remove_queries(QueryFilter::scope(&query_scope::<ListMyAttempts>()));
				client.remove_queries(QueryFilter::scope(&query_scope::<ListAvailableActions>()));
				client.remove_queries(QueryFilter::scope(&query_scope::<GetAction>()));
				navigation.replace(destination.clone());
			}
		})
		.seed(819)
		.build()
}

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::QueryClient;
	use leptoskit::reactive::{Owner, provide_context};
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::emails::tests::assert_tells_who_waits;
	use crate::partner_test::{button, serving, tester};

	fn status() -> Args<AppProofStatus> {
		Args::new(AppProofStatus {
			attempt_id: "attempt".into(),
			requirement_id: "partner".into(),
		})
	}

	fn proof_screen(phase: AppProofPhase) -> WidgetTester {
		crate::test_runtime::install();
		let client = QueryClient::new();
		client.set_query_data(
			&query_scope::<AppProofStatus>(),
			status(),
			Some(("Hiker".into(), phase)),
		);
		screen(client)
	}

	/// The page, with what `client` knows.
	fn screen(client: QueryClient) -> WidgetTester {
		let owner = Owner::new();
		let store = crate::state::Store::default();
		let visit = leptoskit::remember::ScreenState::new();
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "partner".into(),
		};
		let nav = Navigation::new(route.clone());
		WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					provide_context(store.clone());
					crate::l10n::L10n::new(&[]).provide();
					client.provide();
					visit.provide();
					visit
						.build(|| page(&route, &nav))
						.expect("partner proof must never open a sensor")
				})
			},
			390.0,
			844.0,
		)
		.unwrap()
	}

	#[test]
	fn app_confirmation_has_no_sensor_controls_or_client_verdict() {
		for (status, text) in [
			(
				AppProofPhase::LinkFirst,
				"Open Hiker and link your Verily account",
			),
			(AppProofPhase::AwaitPush, "Waiting for Hiker"),
			(AppProofPhase::Ready, "Done it in Hiker?"),
			(AppProofPhase::Checking, "Hiker is checking"),
			(AppProofPhase::Retry, "Hiker didn't answer"),
			(AppProofPhase::Expired, "Hiker never answered"),
			(
				AppProofPhase::Outcome(AttemptStatus::Rejected),
				"Not accepted",
			),
			(
				AppProofPhase::Outcome(AttemptStatus::Verified),
				"Hiker confirmed this",
			),
		] {
			let tester = proof_screen(status);
			assert!(tester.tree().contains(text), "{}", tester.tree());
			assert!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, "Start"))
					.is_empty()
			);
			assert_eq!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, "Check again"))
					.len(),
				usize::from(matches!(
					status,
					AppProofPhase::LinkFirst | AppProofPhase::AwaitPush | AppProofPhase::Checking
				))
			);
			assert_eq!(
				tester.find_all(&Finder::test_id("verified-stamp")).len(),
				usize::from(status == AppProofPhase::Outcome(AttemptStatus::Verified))
			);
			for (label, phase) in [
				("I did it", AppProofPhase::Ready),
				("Ask again", AppProofPhase::Retry),
			] {
				assert_eq!(
					tester
						.find_all(&Finder::aria_role(AriaRole::Button, label))
						.len(),
					usize::from(status == phase)
				);
			}
		}
	}

	#[test]
	fn somebody_who_waits_for_an_app_they_asked_reads_that_an_email_comes() {
		let l10n = crate::l10n::L10n::new(&[]);
		let asked = l10n.action_pull_waiting_body("Hiker");
		for (phase, wait) in [
			(AppProofPhase::Checking, Some(asked.as_str())),
			(
				AppProofPhase::Outcome(AttemptStatus::Verifying),
				Some(l10n.action_checking_body()),
			),
			(
				AppProofPhase::Outcome(AttemptStatus::PendingReview),
				Some(l10n.proof_reason_needs_review()),
			),
			(AppProofPhase::LinkFirst, None),
			// Nobody asked the App, so its answer sends no email.
			(AppProofPhase::AwaitPush, None),
			(AppProofPhase::Ready, None),
			(AppProofPhase::Retry, None),
			(AppProofPhase::Expired, None),
			(
				AppProofPhase::Outcome(AttemptStatus::CollectingEvidence),
				None,
			),
			(AppProofPhase::Outcome(AttemptStatus::Verified), None),
			(AppProofPhase::Outcome(AttemptStatus::Rejected), None),
			(AppProofPhase::Outcome(AttemptStatus::CapacityReached), None),
		] {
			assert_tells_who_waits(wait, |client| {
				let proof = Some(("Hiker".to_owned(), phase));
				let known = proof.clone();
				let (server, _) = serving::<AppProofStatus>(move || Ok(known.clone()));
				client.set_query_data(&server, status(), proof);
				screen(client.clone())
			});
		}
	}

	#[test]
	fn an_action_whose_app_was_turned_off_says_that_it_takes_no_proof() {
		const OVER: &str = "This action isn't taking proof right now";
		const FAILED: &str = "We couldn't open this action";
		for (code, shown) in [
			("appProofUnavailable", [1, 0]),
			("private diagnostic", [0, 1]),
		] {
			crate::test_runtime::install();
			let client = QueryClient::new();
			let server = leptoskit::query::QueryScope::new(move |_: Args<AppProofStatus>| {
				let refusal = FnError::Server(code.into());
				std::future::ready(Err::<Option<(String, AppProofPhase)>, _>(refusal))
			})
			.with_name(query_scope::<AppProofStatus>().name())
			.with_retry(false);
			let waiting = Some(("Hiker".into(), AppProofPhase::AwaitPush));
			client.set_query_data(&server, status(), waiting);
			let observer = Owner::new();
			let _proof = observer.with(|| {
				client.provide();
				leptoskit::query::use_query(server.clone(), status)
			});
			drop(client.invalidate_query(&server, &status()));
			crate::test_runtime::settle();
			let ui = screen(client);
			let found = [OVER, FAILED].map(|title| ui.find_all(&Finder::text(title)).len());
			assert_eq!(found, shown, "{code}: {}", ui.tree());
			let again = ui.find_all(&button("Check again")).len();
			assert_eq!(again, shown[0], "{code}");
		}
	}

	#[test]
	fn a_refusal_is_not_asked_for_again_with_every_redraw() {
		crate::test_runtime::set_clock(1_000);
		let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
		let count = asked.clone();
		let server = leptoskit::query::QueryScope::new(move |_: Args<AppProofStatus>| {
			count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
			let refusal = FnError::Server("appProofUnavailable".into());
			std::future::ready(Err::<Option<(String, AppProofPhase)>, _>(refusal))
		})
		.with_name(query_scope::<AppProofStatus>().name())
		.with_retry(false);
		let known = std::rc::Rc::new(std::cell::OnceCell::new());
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "partner".into(),
		};
		let nav = Navigation::new(route.clone());
		let (seen, answer) = (known.clone(), server.clone());
		let mut ui = tester(move || {
			seen.get_or_init(|| {
				let client = use_query_client();
				let waiting = Some(("Hiker".into(), AppProofPhase::AwaitPush));
				client.set_query_data(&answer, status(), waiting);
				client
			});
			page(&route, &nav).unwrap()
		});
		drop(known.get().unwrap().invalidate_query(&server, &status()));
		for _ in 0..5 {
			crate::test_runtime::settle();
			ui.pump();
		}
		assert!(
			ui.tree()
				.contains("This action isn't taking proof right now")
		);
		assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);

		ui.tap(&button("Check again")).unwrap();
		crate::test_runtime::settle();
		assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 2);
	}

	/// The page turns to what `AppProofStatus` says then, so its text and its
	/// buttons agree.
	#[test]
	fn a_request_that_the_app_can_no_longer_answer_asks_how_the_proof_stands() {
		for (code, again) in [("appProofUnavailable", true), ("private diagnostic", false)] {
			for label in ["Show my link code", "I did it"] {
				let refusal = FnError::Server(code.into());
				let (code_refusal, ask_refusal) = (refusal.clone(), refusal);
				let code_scope = MutationScope::new(move |_: AppLinkCode| {
					std::future::ready(Err::<String, _>(code_refusal.clone()))
				});
				let ask_scope = MutationScope::new(move |_: RequestAppVerification| {
					std::future::ready(Err::<(), _>(ask_refusal.clone()))
				});
				let route = Capture {
					attempt: "attempt".into(),
					requirement: "partner".into(),
				};
				let client = QueryClient::new();
				let known = client.clone();
				let mut ui = tester(move || {
					known.provide();
					if label == "I did it" {
						ask_partner(&route, "Hiker", false, false, ask_scope.clone())
					} else {
						link_code(&route, "Hiker", code_scope.clone())
					}
				});
				let waiting = Some(("Hiker".into(), AppProofPhase::Ready));
				client.set_query_data(&query_scope::<AppProofStatus>(), status(), waiting);
				ui.tap(&button(label)).unwrap();
				crate::test_runtime::settle();
				let proof = client.get_query_state(&query_scope::<AppProofStatus>(), &status());
				let asked = proof.unwrap().meta.is_invalidated;
				assert_eq!(asked, again, "{label}: {code}");
			}
		}
	}

	#[test]
	fn the_link_code_is_offered_until_the_app_was_asked() {
		for (phase, offered) in [
			(AppProofPhase::LinkFirst, true),
			(AppProofPhase::AwaitPush, true),
			(AppProofPhase::Ready, true),
			(AppProofPhase::Checking, false),
			(AppProofPhase::Retry, false),
			(AppProofPhase::Expired, false),
			(AppProofPhase::Outcome(AttemptStatus::Rejected), false),
			(AppProofPhase::Outcome(AttemptStatus::Verified), false),
		] {
			let ui = proof_screen(phase);
			assert_eq!(
				ui.tree().contains("If Hiker asks for a code, get it here."),
				offered,
				"{phase:?}"
			);
			assert_eq!(
				ui.find_all(&button("Show my link code")).len(),
				usize::from(offered)
			);
		}
	}

	#[test]
	fn the_link_code_appears_when_asked_for_and_a_failure_can_be_repeated() {
		use std::sync::Arc;
		use std::sync::atomic::{AtomicUsize, Ordering};

		let calls = Arc::new(AtomicUsize::new(0));
		let seen = calls.clone();
		let scope = MutationScope::new(move |input: AppLinkCode| {
			assert_eq!(
				(input.attempt_id.as_str(), input.requirement_id.as_str()),
				("attempt", "partner")
			);
			std::future::ready(if seen.fetch_add(1, Ordering::SeqCst) == 0 {
				Err(FnError::Server("private diagnostic".into()))
			} else {
				Ok("vls_ABCDEFGHIJKLMNOPQRSTUV".to_owned())
			})
		});
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "partner".into(),
		};
		let mut ui = tester(move || link_code(&route, "Hiker", scope.clone()));
		assert_eq!(calls.load(Ordering::SeqCst), 0, "nobody asked for it yet");
		ui.tap(&button("Show my link code")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.tree().contains("We couldn't get your code. Try again."));
		assert!(!ui.tree().contains("private diagnostic"));
		ui.tap(&button("Show my link code")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		for words in [
			"Your code for Hiker",
			"Paste this into Hiker so it can confirm you.",
			"vls_ABCDEFGHIJKLMNOPQRSTUV",
			"This code is only for Hiker.",
		] {
			assert!(ui.tree().contains(words), "{words}: {}", ui.tree());
		}
		ui.find(&button("Copy code")).unwrap();
		assert!(ui.find_all(&button("Show my link code")).is_empty());
	}

	#[test]
	fn the_link_code_goes_when_the_person_leaves() {
		use leptoskit::prelude::RwSignal;

		crate::test_runtime::install();
		let owner = Owner::new();
		let here = owner.with(|| RwSignal::new(true));
		let scope = MutationScope::new(|_: AppLinkCode| {
			std::future::ready(Ok::<_, FnError>("vls_ABCDEFGHIJKLMNOPQRSTUV".to_owned()))
		});
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "partner".into(),
		};
		let mut ui = tester(move || {
			if here.get() {
				link_code(&route, "Hiker", scope.clone())
			} else {
				chrome::Body("Settings")
			}
		});
		ui.tap(&button("Show my link code")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.tree().contains("vls_"));
		// Meanwhile the person removes the link.
		for shown in [false, true] {
			here.set(shown);
			ui.pump();
		}
		assert!(!ui.tree().contains("vls_"));
		ui.tap(&button("Show my link code")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.tree().contains("vls_"));
	}

	#[test]
	fn an_app_that_is_turned_off_while_it_checks_is_not_asked_about_every_five_seconds() {
		use std::sync::Arc;
		use std::sync::atomic::{AtomicUsize, Ordering};

		// A failure that can pass is asked about again, for as long as it checks.
		for (code, asks) in [("appProofUnavailable", 1), ("private diagnostic", 6)] {
			crate::test_runtime::set_clock(1_800_000_000_000);
			let asked = Arc::new(AtomicUsize::new(0));
			let count = asked.clone();
			let server = leptoskit::query::QueryScope::new(move |_: Args<AppProofStatus>| {
				count.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err::<Option<(String, AppProofPhase)>, _>(FnError::Server(
					code.into(),
				)))
			})
			.with_name(query_scope::<AppProofStatus>().name())
			.with_retry(false);
			let client = QueryClient::new();
			let known = Some(("Hiker".into(), AppProofPhase::Checking));
			client.set_query_data(&server, status(), known);
			let mut ui = screen(client);
			crate::test_runtime::settle();
			ui.pump();
			for _ in 0..5 {
				crate::test_runtime::advance(std::time::Duration::from_secs(5));
				ui.pump();
			}
			assert_eq!(asked.load(Ordering::SeqCst), asks, "{code}");
		}
	}

	#[test]
	fn leaving_the_answer_forgets_every_list_that_says_how_far_someone_got() {
		crate::test_runtime::install();
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "partner".into(),
		};
		let client = QueryClient::new();
		let everything = ListAvailableActions {
			filter: crate::model::ActionFilter::All,
			latitude: None,
			longitude: None,
		};
		let action = GetAction {
			action_id: "river".into(),
		};
		client.set_query_data(
			&query_scope::<ListAvailableActions>(),
			everything.clone().into(),
			Vec::new(),
		);
		client.set_query_data(
			&query_scope::<GetAction>(),
			action.clone().into(),
			crate::partner_test::any_action(),
		);
		let nav = Navigation::new(route.clone());
		let (shared, moved) = (client.clone(), nav.clone());
		let mut ui = tester(move || {
			shared.provide();
			outcome_button(&route, &moved, AttemptStatus::Verified)
		});
		ui.tap(&button("Your attempts")).unwrap();
		assert_eq!(nav.current(), Route::Me);
		let list =
			client.get_query_data(&query_scope::<ListAvailableActions>(), &everything.into());
		assert!(list.is_none());
		let page = client.get_query_data(&query_scope::<GetAction>(), &action.into());
		assert!(page.is_none());
	}

	#[test]
	fn a_failed_app_request_keeps_the_reference_and_retries_after_a_rebuild() {
		use std::sync::Arc;
		use std::sync::atomic::{AtomicUsize, Ordering};

		crate::test_runtime::install();
		for (phase, button) in [
			(AppProofPhase::Ready, "I did it"),
			(AppProofPhase::Retry, "Ask again"),
		] {
			let calls = Arc::new(AtomicUsize::new(0));
			let seen = calls.clone();
			let scope = MutationScope::new(move |input: RequestAppVerification| {
				assert_eq!(input.attempt_id, "attempt1");
				assert_eq!(input.requirement_id, "milestone2");
				assert_eq!(input.reference.as_deref(), Some("order #321"));
				std::future::ready(if seen.fetch_add(1, Ordering::SeqCst) == 0 {
					Err(FnError::Server("private diagnostic".into()))
				} else {
					Ok(())
				})
			});
			let route = Capture {
				attempt: "attempt1".into(),
				requirement: "milestone2".into(),
			};
			let status = leptoskit::query::QueryScope::new(|_: Args<AppProofStatus>| async {
				Ok::<_, FnError>(Some(("Hiker".to_owned(), AppProofPhase::Checking)))
			})
			.with_name(query_scope::<AppProofStatus>().name())
			.with_stale_time(std::time::Duration::from_secs(30));
			let key = Args::new(AppProofStatus {
				attempt_id: route.attempt.clone(),
				requirement_id: route.requirement.clone(),
			});
			let client = QueryClient::new();
			client.set_query_data(&status, key.clone(), Some(("Hiker".into(), phase)));
			let observer = Owner::new();
			let proof = observer.with(|| {
				client.provide();
				leptoskit::query::use_query(status, move || key.clone())
			});
			let store = crate::state::Store::default();
			let owner = Owner::new();
			let mut ui = WidgetTester::new(
				move || {
					owner.cleanup();
					owner.with(|| {
						provide_context(store.clone());
						crate::l10n::L10n::new(&[]).provide();
						client.provide();
						ask_partner(
							&route,
							"Hiker",
							phase == AppProofPhase::Retry,
							proof.is_fetching(),
							scope.clone(),
						)
					})
				},
				320.0,
				844.0,
			)
			.unwrap();
			let label = "Username or order number (optional)";
			let field = Finder::aria_role(AriaRole::TextBox, label);
			let submit = Finder::aria_role(AriaRole::Button, button);
			ui.enter_text(&field, "order #321").unwrap();
			let text = ui.find(&Finder::text(label)).unwrap().frame;
			assert!(text.y + text.height <= ui.find(&field).unwrap().frame.y);
			ui.tap(&submit).unwrap();
			assert!(ui.tap(&submit).is_err());
			crate::test_runtime::settle();
			ui.pump();
			assert!(ui.tree().contains("Hiker can't confirm proof right now"));
			assert!(!ui.tree().contains("private diagnostic"));
			assert_eq!(
				ui.find(&field).unwrap().props.value.as_deref(),
				Some("order #321")
			);
			assert_eq!(proof.data(), Some(Some(("Hiker".into(), phase))));
			ui.tap(&submit).unwrap();
			assert!(!ui.tree().contains("Hiker can't confirm proof right now"));
			crate::test_runtime::settle();
			ui.pump();
			assert_eq!(calls.load(Ordering::SeqCst), 2);
			assert_eq!(
				proof.data(),
				Some(Some(("Hiker".into(), AppProofPhase::Checking)))
			);
			assert_eq!(ui.find(&field).unwrap().props.value.as_deref(), Some(""));
		}
	}
}
