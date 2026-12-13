//! Resolve partner proof before opening any live capture controls.

use leptoskit::prelude::{Element, Fragment, Get, Set, View};
use leptoskit::query::{
	MutationScope, QueryFilter, QueryObserverOptions, use_query_client, use_query_with,
};
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::{Args, mutation_scope, query_scope};
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::{AppProofPhase, AttemptStatus, valid_pull_reference};
use crate::ops::{AppProofStatus, ListMyAttempts, RequestAppVerification};
use crate::routes::r::request::{self, Journey};
use crate::routes::{Capture, Navigation, Route};
use crate::state::{mutation, remember};
use crate::theme::Role;

/// Only a resolved phone requirement can fall through to the viewfinder.
pub(crate) fn page(route: &Capture, navigation: &Navigation) -> Option<Element> {
	let l10n = use_l10n();
	let args = Args::new(AppProofStatus {
		attempt_id: route.attempt.clone(),
		requirement_id: route.requirement.clone(),
	});
	let scope = query_scope::<AppProofStatus>();
	// The cache keeps the scope options from the first load, before we know
	// the phase. Only the observer showing Checking should poll.
	let mut options = QueryObserverOptions::new();
	if matches!(
		use_query_client().get_query_data(&scope, &args),
		Some(Some((_, AppProofPhase::Checking)))
	) {
		options = options.with_refetch_interval(std::time::Duration::from_secs(5));
	}
	let proof = use_query_with(scope, move || args.clone(), options);
	let retry = move || {
		if !proof.is_fetching() {
			proof.refetch();
		}
	};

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

	Some(chrome::Page(
		Fragment::new()
			.with(chrome::Heading(title, None))
			.with(chrome::Body(body))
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
		scope.with_on_success_async(move |args| async move {
			let status = Args::new(AppProofStatus {
				attempt_id: args.variables.attempt_id,
				requirement_id: args.variables.requirement_id,
			});
			args.client
				.invalidate_query(&query_scope::<AppProofStatus>(), &status)
				.await;
			reference.set(String::new());
		}),
	);
	let busy = refreshing || ask.is_pending();
	let reference_label = l10n.action_pull_reference_label();
	let valid = valid_pull_reference(&reference.get());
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
				),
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
	let stamp = (status == AttemptStatus::Verified).then(|| {
		View()
			.test_id("verified-stamp")
			.class("items-center -rotate-[8deg]")
			.child(sketches::slammed_stamp(132.0, 41, 0, false))
	});

	let content = Fragment::new()
		.with(stamp)
		.with(chrome::Title(title))
		.with(chrome::Body(body));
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
				journey.advance(&current, &destination);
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

	fn proof_screen(phase: AppProofPhase) -> WidgetTester {
		crate::test_runtime::install();
		let owner = Owner::new();
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "partner".into(),
		};
		client.set_query_data(
			&query_scope::<AppProofStatus>(),
			AppProofStatus {
				attempt_id: route.attempt.clone(),
				requirement_id: route.requirement.clone(),
			}
			.into(),
			Some(("Hiker".into(), phase)),
		);
		let nav = Navigation::new(route.clone());
		WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					provide_context(store.clone());
					crate::l10n::L10n::new(&[]).provide();
					client.provide();
					page(&route, &nav).expect("partner proof must never open a sensor")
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
