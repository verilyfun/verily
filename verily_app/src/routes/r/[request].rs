//! Partner-initiated verification request handoff, `/r/:request`.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::QueryScope;
use leptoskit::query::use_query_client;
use leptoskit::query::{QueryFilter, QueryObserverOptions, use_query_in};
use leptoskit::reactive::Executor;
use leptoskit::reactive::PinnedLocalFuture;
use leptoskit::reactive::provide_context;
use leptoskit::reactive::use_context;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::CallOptions;
use leptoskit::rpc::client::call;
use leptoskit::rpc::client::call_with;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ProofKind;
use crate::model::VerificationRequestView;
use crate::ops::CancelVerificationRequest;
use crate::ops::GetVerificationRequest;
use crate::ops::ReturnVerificationRequest;
use crate::ops::StartVerificationRequest;
use crate::partner_return;
use crate::routes::Action;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct VerifyRequest {
	pub request: String,
}

impl VerifyRequest {
	pub(crate) fn valid(&self) -> bool {
		(1..=128).contains(&self.request.len())
			&& self
				.request
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
	}
}

/// Only a successful claim creates a continuation. It stays in this session
/// and follows the exact action, then each capture on the same attempt.
#[derive(Clone, Copy)]
pub(crate) struct Journey(RwSignal<Option<(Route, VerifyRequest)>>);

pub(crate) fn track(current: &Route) {
	let journey = Journey(remember("request.journey", || None));
	if journey
		.0
		.get_untracked()
		.is_some_and(|(expected, _)| expected != *current)
	{
		journey.0.set(None);
	}
	provide_context(journey);
}

impl Journey {
	pub(crate) fn current() -> Self {
		use_context().unwrap_or_else(|| Self(remember("request.journey", || None)))
	}

	pub(crate) fn request(self, from: &Route) -> Option<VerifyRequest> {
		self.0
			.try_get_untracked()?
			.filter(|(expected, _)| expected == from)
			.map(|(_, request)| request)
	}

	pub(crate) fn advance(self, from: &Route, to: &Route) {
		if let Some(request) = self.request(from) {
			let follows = match (from, to) {
				(Route::Action(_), Route::Capture(_)) => true,
				(Route::Capture(a), Route::Capture(b)) => a.attempt == b.attempt,
				_ => false,
			};
			self.0.set(follows.then(|| (to.clone(), request)));
		}
	}
}

// The request screen never needs the private fields, even after a claim.
// Keep them out of the query cache, including serialized snapshots.
fn for_display(mut view: VerificationRequestView) -> VerificationRequestView {
	view.callback_url = None;
	view.receipt_jws = None;
	view
}

pub(crate) fn requests() -> QueryScope<String, VerificationRequestView, FnError> {
	QueryScope::new(|request_id| {
		let response = call(GetVerificationRequest { request_id });
		async move { response.await.map(for_display) }
	})
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
	Start,
	Decline,
	Cancel,
	Return,
}

#[derive(Clone, Copy, PartialEq)]
enum Answer {
	Ready,
	Sending,
	Failed,
	OpenFailed,
	Returned,
}

#[component]
pub fn Page(route: &VerifyRequest, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let back = navigation.clone();
	let content = if route.valid() {
		load(route, navigation)
	} else {
		unavailable()
	};
	chrome::Page(
		Fragment::new().with(
			View()
				.class("w-full max-w-xl self-center flex flex-col gap-4")
				.child(
					View()
						.class("gap-1")
						.child(chrome::Heading(l10n.verify_request_header_title(), None))
						.child(sketches::underline(144.0, 881, Role::Review.tone())),
				)
				.child(content)
				.child(chrome::Quiet(
					l10n.verify_request_back_to_verily(),
					move || back.replace(Route::Do),
					false,
					867,
				)),
		),
	)
}

fn unavailable() -> Element {
	let l10n = use_l10n();
	chrome::Card(
		883,
		Fragment::new()
			.with(chrome::Title(l10n.verify_request_not_found_title()))
			.with(chrome::Body(l10n.verify_request_not_found_body())),
	)
}

fn load(route: &VerifyRequest, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let client = use_query_client();
	let id = route.request.clone();
	// A new visit (including Back from capture) needs a fresh answer. An
	// earlier preview may already have been claimed or expired.
	let request = remember("request.details", || {
		client.remove_queries(QueryFilter::key(&requests(), &id));
		use_query_in(
			client,
			requests(),
			move || id.clone(),
			QueryObserverOptions::default(),
		)
	})
	.get();
	if let Some(error) = request.error() {
		if matches!(&error, FnError::Server(code) if code == "notFound")
			|| matches!(
				error,
				FnError::Invalid(_)
					| FnError::Refused {
						status: 400 | 403 | 404,
						..
					}
			) {
			return unavailable();
		}
		return chrome::Failed(
			l10n.verify_request_load_failed_title(),
			l10n.dialog_retry(),
			move || {
				request.refetch();
			},
		);
	}
	match request.data() {
		Some(item) if item.id == route.request => answer(route, navigation, &item),
		Some(_) => unavailable(),
		None => chrome::Loading(l10n.verify_request_loading()),
	}
}

fn answer(
	route: &VerifyRequest,
	navigation: &Navigation,
	item: &VerificationRequestView,
) -> Element {
	let l10n = use_l10n();
	let expired = |expires_at: i64| {
		u64::try_from(expires_at)
			.ok()
			.is_none_or(|limit| limit <= leptoskit::query::now_ms() / 1000)
	};
	let expires_at = item.expires_at_unix;
	if matches!(item.status.as_str(), "open" | "in_progress") && expired(expires_at) {
		return chrome::Card(
			883,
			Fragment::new()
				.with(chrome::Title(l10n.verify_request_expired_title()))
				.with(chrome::Body(
					l10n.verify_request_expired_body(&item.app_name),
				)),
		);
	}
	let visit = crate::partner_visit_active();
	let state = remember("request.answer", || Answer::Ready);
	let personal = remember("request.declined", || false);
	let declined = personal.get() && item.status == "open";
	let notice = match state.get() {
		Answer::Sending => return chrome::Loading(l10n.verify_request_sending()),
		Answer::Returned => {
			return chrome::Body(l10n.verify_request_returning_title(&item.app_name));
		}
		Answer::Failed => Some(chrome::Body(l10n.verify_request_load_failed_title())),
		Answer::OpenFailed => Some(chrome::Body(
			l10n.verify_request_open_failed(&item.app_name),
		)),
		Answer::Ready => None,
	};
	let nav = navigation.clone();
	let expected = Route::VerifyRequest(route.clone());
	let id = item.id.clone();
	let action_id = item.action_id.clone();
	let client = use_query_client();
	let session = partner_return::session_id(&client);
	let journey = Journey::current();
	let choose = move |choice| {
		if visit.try_get() != Some(true)
			|| nav.current() != expected
			|| !matches!(
				state.try_get(),
				Some(Answer::Ready | Answer::Failed | Answer::OpenFailed)
			) {
			return;
		}
		if expired(expires_at) {
			state.set(Answer::Failed);
			return;
		}
		if choice == Choice::Decline {
			personal.set(true);
			state.set(Answer::Ready);
			return;
		}
		if !partner_return::current(&client, session.as_deref()) {
			return;
		}
		state.set(Answer::Sending);
		let navigation = nav.clone();
		let nav = nav.clone();
		let expected = expected.clone();
		let session = session.clone();
		let auth = client.clone();
		let active = move || {
			visit.try_get() == Some(true)
				&& nav.current() == expected
				&& state.try_get() == Some(Answer::Sending)
				&& partner_return::current(&auth, session.as_deref())
		};
		let request_id = id.clone();
		if choice == Choice::Return {
			let response = call_with(
				ReturnVerificationRequest {
					request_id,
					declined,
				},
				CallOptions::new(),
			);
			Executor::spawn_local(async move {
				let result = response.await;
				if !active() {
					return;
				}
				let opened = match result {
					Ok(reply) if !expired(expires_at) => {
						partner_return::open_verification(reply, declined).await
					}
					_ => false,
				};
				if active() {
					state.set(if opened {
						Answer::Returned
					} else {
						Answer::OpenFailed
					});
				}
			});
			return;
		}
		// Resolve the session's RPC client while still in the click handler.
		let response: PinnedLocalFuture<Result<VerificationRequestView, FnError>> = match choice {
			Choice::Start => Box::pin(call_with(
				StartVerificationRequest { request_id },
				CallOptions::new(),
			)),
			Choice::Cancel => Box::pin(call_with(
				CancelVerificationRequest { request_id },
				CallOptions::new(),
			)),
			_ => return,
		};
		let client = client.clone();
		let expected_id = id.clone();
		let expected_action = action_id.clone();
		Executor::spawn_local(async move {
			let result = response.await;
			if !active() {
				return;
			}
			let Ok(view) = result.map(for_display) else {
				state.set(Answer::Failed);
				client.invalidate_scope(&requests()).await;
				return;
			};
			if view.id != expected_id || view.action_id != expected_action {
				state.set(Answer::Failed);
				return;
			}
			let id = view.id.clone();
			let action = Action {
				action: view.action_id.clone(),
			};
			let start = choice == Choice::Start
				&& view.is_participant
				&& view.status == "in_progress"
				&& !expired(view.expires_at_unix);
			client.set_query_data(&requests(), id.clone(), view);
			state.set(Answer::Ready);
			if start {
				journey.0.set(Some((
					Route::Action(action.clone()),
					VerifyRequest { request: id },
				)));
				navigation.navigate(action);
			}
		});
	};
	View()
		.class(theme::STACK)
		.children(notice.map(|message| message.role(AriaRole::Alert)))
		.child(choices(item, declined, choose))
}

fn choices(
	item: &VerificationRequestView,
	declined: bool,
	choose: impl Fn(Choice) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let app = &item.app_name;
	let mut body = View().class("gap-6").child(
		View()
			.class("gap-1")
			.child(chrome::Label(l10n.verify_request_from(app)))
			.child(chrome::Title(item.action_title.clone())),
	);
	let resume = item.status == "in_progress" && item.is_participant;
	if (item.status == "open" && !item.is_participant && !declined) || resume {
		let start = choose.clone();
		if resume {
			body = body.child(chrome::Label(l10n.attempt_status_collecting_evidence()));
		}
		body = body
			.child(action_scope(item))
			.child(chrome::RoleCard(
				Role::Review,
				seed,
				Fragment::new()
					.with(chrome::Title(l10n.verify_request_shared_heading(app)))
					.with(chrome::Body(l10n.verify_request_shares_result()))
					.with(chrome::Body(l10n.verify_request_shares_subject(app))),
			))
			.child(chrome::Primary(
				if resume {
					l10n.do_nearby_continue()
				} else {
					l10n.verify_request_accept()
				},
				move || start(Choice::Start),
				false,
				seed + 1,
			))
			.child(chrome::Quiet(
				if resume {
					l10n.verify_request_decline_instead()
				} else {
					l10n.verify_request_decline()
				},
				move || {
					choose(if resume {
						Choice::Cancel
					} else {
						Choice::Decline
					})
				},
				false,
				seed + 2,
			));
	} else {
		let label = match item.status.as_str() {
			"open" if declined => l10n.verify_request_declined_title(),
			"expired" => l10n.verify_request_expired_title(),
			"verified" => l10n.attempt_status_verified(),
			"rejected" => l10n.attempt_status_rejected(),
			"pending_review" => l10n.attempt_status_pending_review(),
			"verifying" => l10n.attempt_status_verifying(),
			"capacity_reached" => l10n.attempt_status_capacity_reached(),
			"in_progress" => l10n.verify_request_taken_title(),
			_ => l10n.verify_request_closed_title(),
		};
		let detail = match item.status.as_str() {
			"expired" => Some(l10n.verify_request_expired_body(app)),
			"cancelled" => Some(l10n.verify_request_closed_body(app)),
			"open" if declined && item.can_return => Some(l10n.verify_request_declined_body(app)),
			_ => None,
		};
		body = body.child(chrome::Card(
			seed,
			Fragment::new()
				.with(
					(item.status == "verified" && item.is_participant)
						.then(|| sketches::stamp(88.0, seed + 1)),
				)
				.with(chrome::Title(label))
				.with(detail.map(chrome::Body)),
		));
		if item.can_return
			&& (declined
				|| (item.is_participant
					&& matches!(
						item.status.as_str(),
						"verified" | "rejected" | "pending_review" | "verifying" | "cancelled"
					))) {
			body = body.child(chrome::Primary(
				l10n.verify_request_return(app),
				move || choose(Choice::Return),
				false,
				seed + 3,
			));
		}
	}
	body
}

/// Only show what the action actually specifies, without coordinates or a
/// second way to start the action.
fn action_scope(action: &VerificationRequestView) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&action.id);
	let proofs = action
		.proofs
		.iter()
		.map(|proof| {
			let kind = match proof.kind {
				ProofKind::Photo => l10n.review_kind_photo(),
				ProofKind::Video => l10n.review_kind_video(),
				ProofKind::Audio => l10n.review_kind_audio(),
				ProofKind::Presence => l10n.review_kind_location(),
				ProofKind::Movement => l10n.review_kind_motion(),
				ProofKind::VenueCode => l10n.review_kind_qr_code(),
				ProofKind::App => l10n.review_kind_external_app(),
				ProofKind::Note => l10n.review_kind_note(),
			};
			chrome::ProofRow::builder()
				.text(proof.title.clone())
				.detail(kind)
				.outcome(chrome::Outcome::Open)
				.seed(chrome::seed_for(&proof.id))
				.build()
		})
		.collect::<Vec<_>>();
	View()
		.class("w-full min-w-0 gap-2")
		.children((!action.place_name.trim().is_empty()).then(|| {
			View()
				.class("flex flex-row items-center gap-2")
				.child(sketches::pin(22.0, seed))
				.child(
					View()
						.class("flex-1 min-w-0")
						.child(chrome::Label(action.place_name.clone())),
				)
		}))
		.children(Fragment::new().with(proofs))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::ProofNeed;
	use crate::partner_test::{button, tester};

	fn view(status: &str, participant: bool) -> VerificationRequestView {
		VerificationRequestView {
			id: "request-7".into(),
			app_name: "Hiker".into(),
			action_id: "walk".into(),
			action_title: "Visit the gardens".into(),
			place_name: "The gardens".into(),
			proofs: vec![
				ProofNeed {
					id: "place".into(),
					kind: ProofKind::Presence,
					title: "Check in with your location".into(),
					live: true,
					instructions: None,
				},
				ProofNeed {
					id: "photo".into(),
					kind: ProofKind::Photo,
					title: "Take a photo".into(),
					live: true,
					instructions: None,
				},
			],
			is_participant: participant,
			can_return: true,
			status: status.into(),
			expires_at_unix: 4_070_908_800,
			callback_url: Some("https://private.example/return".into()),
			receipt_jws: Some("signed-private-receipt".into()),
		}
	}

	#[test]
	fn declining_an_open_link_is_personal_and_offers_a_separate_return() {
		crate::test_runtime::install();
		let request = VerifyRequest {
			request: "request-7".into(),
		};
		let nav = Navigation::new(request.clone());
		let mut ui = tester(move || answer(&request, &nav, &view("open", false)));
		let tree = ui.tree();
		for label in [
			"Visit the gardens",
			"Check in with your location",
			"Take a photo",
			"What Hiker gets",
		] {
			assert!(tree.contains(label), "{label}");
		}
		assert!(!tree.contains("private.example") && !tree.contains("signed-private-receipt"));
		assert!(ui.find(&button("Return to Hiker")).is_err());
		ui.tap(&button("Decline")).unwrap();
		ui.pump();
		assert!(ui.tree().contains("Request declined"));
		assert!(ui.find(&button("Return to Hiker")).is_ok());
		assert!(ui.find(&button("Accept and start")).is_err());
	}

	#[test]
	fn only_the_participant_can_resume_or_return_from_a_claimed_link() {
		for (status, participant, label, resume, back) in [
			("in_progress", true, "In progress", true, false),
			("in_progress", false, "Someone else answered", false, false),
			("started", true, "This request is closed", false, false),
			("pending_review", true, "With a reviewer", false, true),
			("verified", true, "Verified", false, true),
			("verified", false, "Verified", false, false),
			("rejected", true, "Not accepted", false, true),
			("expired", true, "This request has expired", false, false),
		] {
			let item = for_display(view(status, participant));
			assert!(item.callback_url.is_none() && item.receipt_jws.is_none());
			let ui = tester(move || choices(&item, false, |_| {}));
			assert!(ui.tree().contains(label), "{status}");
			assert_eq!(ui.find(&button("Continue")).is_ok(), resume);
			assert_eq!(ui.find(&button("Return to Hiker")).is_ok(), back);
			assert!(ui.find(&button("Accept and start")).is_err());
		}
	}

	#[test]
	fn malformed_and_expired_links_have_no_decision_or_return() {
		crate::test_runtime::install();
		let invalid = VerifyRequest {
			request: "../outside".into(),
		};
		let nav = Navigation::new(invalid.clone());
		let ui = tester(move || Page(&invalid, &nav));
		assert!(ui.tree().contains("We couldn't find this request"));
		assert!(ui.find(&button("Accept and start")).is_err());
		for (status, participant) in [("open", false), ("in_progress", true)] {
			let mut item = view(status, participant);
			item.expires_at_unix = 1;
			let request = VerifyRequest {
				request: item.id.clone(),
			};
			let nav = Navigation::new(request.clone());
			let ui = tester(move || answer(&request, &nav, &item));
			assert!(ui.tree().contains("This request has expired"));
			for label in ["Continue", "Accept and start", "Decline", "Return to Hiker"] {
				assert!(ui.find(&button(label)).is_err());
			}
		}
	}

	#[test]
	fn only_the_claimed_action_and_same_attempt_keep_the_continuation() {
		use crate::Capture;
		crate::test_runtime::install();
		leptoskit::reactive::Owner::new().with(|| {
			let action = Route::Action(Action {
				action: "walk".into(),
			});
			let capture = |attempt: &str, step: &str| {
				Route::Capture(Capture {
					attempt: attempt.into(),
					requirement: step.into(),
				})
			};
			let request = VerifyRequest {
				request: "req_99".into(),
			};
			track(&action);
			let journey = Journey::current();
			journey.0.set(Some((action.clone(), request.clone())));
			let first = capture("one", "place");
			let second = capture("one", "photo");
			journey.advance(&action, &first);
			assert_eq!(journey.request(&action), None);
			journey.advance(&first, &second);
			assert_eq!(journey.request(&second), Some(request));
			let unrelated = capture("two", "photo");
			journey.advance(&second, &unrelated);
			assert_eq!(journey.request(&unrelated), None);
		});
	}
}
