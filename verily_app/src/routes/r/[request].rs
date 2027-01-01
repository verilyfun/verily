//! A partner's verification request, `/r/:request`.
//!
//! The page says who is asking, for what, and exactly what they will get,
//! before anything is captured. Accepting runs the normal live capture on the
//! request's own attempt. Declining or finishing hands the person back to the
//! App.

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
use leptoskit::query::Retry;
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
use crate::follow::At;
use crate::follow::Follow;
use crate::handoff;
use crate::l10n::use_l10n;
use crate::model::VerificationRequestAnswer;
use crate::model::VerificationRequestCapture;
use crate::model::VerificationRequestKind;
use crate::model::VerificationRequestState;
use crate::model::VerificationRequestView;
use crate::ops::AcceptVerificationRequest;
use crate::ops::DeclineVerificationRequest;
use crate::ops::FinishVerificationRequest;
use crate::ops::GetVerificationRequest;
use crate::partner_return;
use crate::routes::Capture;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct VerifyRequest {
	pub request: String,
}

/// Whether an id from a link looks like one of Verily's own.
pub(crate) fn valid_id(id: &str) -> bool {
	(1..=128).contains(&id.len())
		&& id
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl VerifyRequest {
	pub(crate) fn valid(&self) -> bool {
		valid_id(&self.request)
	}
}

/// Capturing for an accepted request creates a continuation. It stays in this
/// session and leads from that capture back to the request, which says what
/// comes next.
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
}

pub(crate) fn requests() -> QueryScope<String, VerificationRequestView, FnError> {
	QueryScope::new(|request_id| call(GetVerificationRequest { request_id }))
		// Asking again never makes a wrong link right, so say so at once.
		.with_retry(Retry::decide(|failures, error| {
			failures < 3 && !is_missing(error)
		}))
}

/// Whether the server has said there is no such request for this person.
fn is_missing(error: &FnError) -> bool {
	match error {
		FnError::Server(code) => code == "notFound",
		FnError::Invalid(_)
		| FnError::Refused {
			status: 400 | 403 | 404,
			..
		} => true,
		_ => false,
	}
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
	Accept,
	Decline,
	Return,
}

#[derive(Clone, Copy, PartialEq)]
enum Answer {
	Ready,
	Sending,
	Failed,
	/// Too many requests from this App in the last hour.
	RateLimited,
	/// The App cannot be told yet, because the proof is not in.
	ProofMissing,
	OpenFailed,
	Returned,
}

impl Answer {
	/// Why an answer was refused, from the server's code.
	fn refused(error: &FnError) -> Self {
		match error {
			FnError::Server(code) if code == "tooManyRequests" => Self::RateLimited,
			FnError::Invalid(code) if code == "proofMissing" => Self::ProofMissing,
			// The request itself changed, and its new state says how.
			FnError::Server(code) if code == "requestUnavailable" => Self::Ready,
			FnError::Invalid(code) if code == "requestExpired" => Self::Ready,
			_ => Self::Failed,
		}
	}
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
			.with(title(l10n.verify_request_not_found_title()))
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
		if is_missing(&error) {
			return unavailable();
		}
		return chrome::failed(
			title(l10n.verify_request_load_failed_title()),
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

fn expired(expires_at: i64) -> bool {
	u64::try_from(expires_at)
		.ok()
		.is_none_or(|limit| limit <= leptoskit::query::now_ms() / 1000)
}

/// Whether the clock has ended a request the server last called live.
fn out_of_time(item: &VerificationRequestView) -> bool {
	matches!(
		item.state,
		VerificationRequestState::Open | VerificationRequestState::Accepted
	) && expired(item.expires_at_unix)
}

fn answer(
	route: &VerifyRequest,
	navigation: &Navigation,
	item: &VerificationRequestView,
) -> Element {
	let l10n = use_l10n();
	if out_of_time(item) {
		return ended(item, VerificationRequestState::Expired);
	}
	let state = reply();
	let app = &item.app_name;
	let choose = chooser(route, navigation, item, state);
	let notice = match state.get() {
		Answer::Ready => None,
		Answer::Sending => return chrome::Loading(l10n.verify_request_sending()),
		Answer::Returned => return returning(item, choose),
		Answer::RateLimited => {
			return chrome::Card(
				883,
				Fragment::new()
					.with(title(l10n.verify_request_rate_limited_title()))
					.with(chrome::Body(l10n.verify_request_rate_limited_body(app))),
			);
		}
		Answer::Failed => Some(l10n.error_generic().to_owned()),
		Answer::ProofMissing => Some(l10n.verify_request_proof_missing(app)),
		Answer::OpenFailed => Some(l10n.verify_request_open_failed(app)),
	};
	View()
		.class(theme::STACK)
		.children(notice.map(|message| chrome::Body(message).role(AriaRole::Alert)))
		.child(choices(item, choose, capturer(route, navigation, item)))
}

fn reply() -> RwSignal<Answer> {
	remember("request.answer", || Answer::Ready)
}

fn follow() -> Follow {
	Follow::of("request")
}

/// A title that takes the focus when an answer puts it there. The button that was
/// pressed is gone by then.
fn title(text: impl Into<String>) -> Element {
	follow().at(At::Answer, chrome::Title(text))
}

/// The App was asked to open. Nothing says whether it did, so this keeps a way to
/// open it again. Each time brings the App its own code, or the same no.
fn returning(
	item: &VerificationRequestView,
	choose: impl Fn(Choice) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let app = &item.app_name;
	let again = if item.state == VerificationRequestState::Declined {
		Choice::Decline
	} else {
		Choice::Return
	};
	chrome::Card(
		883,
		Fragment::new()
			.with(title(l10n.verify_request_returning_title(app)))
			.with(chrome::Body(progress(item)))
			.with(chrome::Body(l10n.verify_request_not_open(app)))
			.with(chrome::Quiet(
				l10n.verify_request_open_app(app),
				move || choose(again),
				false,
				885,
			)),
	)
}

/// Sends an answer. Only the visit that asked, for the same person, hears back.
fn chooser(
	route: &VerifyRequest,
	navigation: &Navigation,
	item: &VerificationRequestView,
	state: RwSignal<Answer>,
) -> impl Fn(Choice) + Clone + Send + Sync + 'static {
	let visit = crate::partner_visit_active();
	let nav = navigation.clone();
	let expected = Route::VerifyRequest(route.clone());
	let item = item.clone();
	let client = use_query_client();
	let session = partner_return::session_id(&client);
	let follow = follow();
	move |choice| {
		if visit.try_get() != Some(true)
			|| nav.current() != expected
			|| !matches!(
				state.try_get(),
				Some(
					Answer::Ready
						| Answer::Failed
						| Answer::ProofMissing
						| Answer::OpenFailed
						| Answer::Returned
				)
			)
			|| !partner_return::current(&client, session.as_deref())
		{
			return;
		}
		follow.here();
		let answered = move |answer| {
			state.set(answer);
			follow.answered(At::Answer);
		};
		if out_of_time(&item) {
			answered(Answer::Failed);
			return;
		}
		state.set(Answer::Sending);
		let active = {
			let (nav, expected) = (nav.clone(), expected.clone());
			let (auth, session) = (client.clone(), session.clone());
			move || {
				visit.try_get() == Some(true)
					&& nav.current() == expected
					&& state.try_get() == Some(Answer::Sending)
					&& partner_return::current(&auth, session.as_deref())
			}
		};
		// Resolve the session's RPC client while still in the click handler.
		let response = send(choice, item.id.clone());
		let client = client.clone();
		let expected_id = item.id.clone();
		Executor::spawn_local(async move {
			let result = response.await;
			if !active() {
				return;
			}
			let reply = match result {
				Ok(reply) if reply.view.id == expected_id => reply,
				Ok(_) => return answered(Answer::Failed),
				Err(error) => {
					// Someone else may have answered, or it ran out of time.
					client.invalidate_scope(&requests()).await;
					if active() {
						answered(Answer::refused(&error));
					}
					return;
				}
			};
			client.set_query_data(&requests(), expected_id.clone(), reply.view);
			if choice == Choice::Accept {
				answered(Answer::Ready);
				return;
			}
			// The address may hold a one-time code. Open it once, and keep nothing.
			let opened = match reply.redirect_to {
				Some(address) => {
					let declined = choice == Choice::Decline;
					partner_return::open_verification(address, &expected_id, declined).await
				}
				None => false,
			};
			if active() {
				answered(if opened {
					Answer::Returned
				} else {
					Answer::OpenFailed
				});
			}
		});
	}
}

fn send(
	choice: Choice,
	request_id: String,
) -> PinnedLocalFuture<Result<VerificationRequestAnswer, FnError>> {
	let options = CallOptions::new();
	match choice {
		Choice::Accept => {
			let accepted = call_with(AcceptVerificationRequest { request_id }, options);
			Box::pin(async move {
				accepted.await.map(|view| VerificationRequestAnswer {
					view,
					redirect_to: None,
				})
			})
		}
		Choice::Decline => Box::pin(call_with(
			DeclineVerificationRequest { request_id },
			options,
		)),
		Choice::Return => Box::pin(call_with(FinishVerificationRequest { request_id }, options)),
	}
}

/// Opens the live capture for one step, and remembers the way back here.
fn capturer(
	route: &VerifyRequest,
	navigation: &Navigation,
	item: &VerificationRequestView,
) -> impl Fn(String) + Clone + Send + Sync + 'static {
	let journey = Journey::current();
	let navigation = navigation.clone();
	let request = route.clone();
	let attempt = item
		.capture
		.as_ref()
		.map(|capture| capture.attempt_id.clone());
	move |requirement| {
		if navigation.current() != Route::VerifyRequest(request.clone()) {
			return;
		}
		if let Some(attempt) = attempt.clone() {
			let capture = Capture {
				attempt,
				requirement,
			};
			journey
				.0
				.set(Some((Route::Capture(capture.clone()), request.clone())));
			navigation.navigate(capture);
		}
	}
}

/// How the proof went, as far as this phone knows.
fn progress(item: &VerificationRequestView) -> String {
	let l10n = use_l10n();
	match item.state {
		VerificationRequestState::Verified => l10n.verify_request_returning_passed().to_owned(),
		VerificationRequestState::Rejected => l10n.verify_request_returning_failed(&item.app_name),
		VerificationRequestState::Declined => l10n.verify_request_declined_body(&item.app_name),
		_ => l10n.verify_request_returning_checking(&item.app_name),
	}
}

fn choices(
	item: &VerificationRequestView,
	choose: impl Fn(Choice) + Clone + Send + Sync + 'static,
	capture: impl Fn(String) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let app = &item.app_name;
	match (item.state, &item.capture) {
		(VerificationRequestState::Open, _) => consent(item, choose),
		(VerificationRequestState::Accepted, Some(steps)) => View()
			.class("gap-6")
			.child(title(l10n.verify_request_proof_title(app)))
			.child(if handoff::captures() {
				next_step(item, steps, capture)
			} else {
				in_the_app(item)
			})
			.child(chrome::Quiet(
				l10n.verify_request_decline_instead(),
				move || choose(Choice::Decline),
				false,
				seed + 2,
			)),
		(
			VerificationRequestState::Checking
			| VerificationRequestState::Verified
			| VerificationRequestState::Rejected,
			_,
		) => View()
			.class("gap-6")
			.child(chrome::Card(
				seed,
				Fragment::new()
					.with(
						(item.state == VerificationRequestState::Verified)
							.then(|| sketches::stamp(88.0, seed + 1)),
					)
					.with(title(l10n.verify_request_proof_in()))
					.with(chrome::Body(progress(item))),
			))
			.child(chrome::Primary(
				l10n.verify_request_return(app),
				move || choose(Choice::Return),
				false,
				seed + 3,
			)),
		// Declining again gives the same address, so the App still hears it.
		(VerificationRequestState::Declined, _) => View()
			.class("gap-6")
			.child(ended(item, item.state))
			.child(chrome::Primary(
				l10n.verify_request_return(app),
				move || choose(Choice::Decline),
				false,
				seed + 3,
			)),
		(state, _) => ended(item, state),
	}
}

/// A request this person can no longer answer, in plain words.
fn ended(item: &VerificationRequestView, state: VerificationRequestState) -> Element {
	let l10n = use_l10n();
	let app = &item.app_name;
	let (name, body) = match state {
		VerificationRequestState::Expired => (
			l10n.verify_request_expired_title(),
			l10n.verify_request_expired_body(app),
		),
		VerificationRequestState::Taken => (
			l10n.verify_request_taken_title(),
			l10n.verify_request_taken_body(app),
		),
		VerificationRequestState::Declined => (
			l10n.verify_request_you_declined_title(),
			l10n.verify_request_you_declined_body(app),
		),
		_ => (
			l10n.verify_request_closed_title(),
			l10n.verify_request_closed_body(app),
		),
	};
	chrome::Card(
		chrome::seed_for(&item.id),
		Fragment::new().with(title(name)).with(chrome::Body(body)),
	)
}

/// Who is asking, for what, and exactly what they will get.
fn consent(
	item: &VerificationRequestView,
	choose: impl Fn(Choice) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let app = &item.app_name;
	let kind = item.kind.as_str();
	let media = item.kind != VerificationRequestKind::Location;
	let accept = choose.clone();
	let left = u64::try_from(item.expires_at_unix)
		.unwrap_or_default()
		.saturating_sub(leptoskit::query::now_ms() / 1000)
		/ 60;
	let how = [
		Some(l10n.verify_request_how_capture(kind)),
		item.spoken_word
			.then(|| l10n.verify_request_how_word().to_owned()),
		(media && item.checks_place).then(|| l10n.verify_request_how_place().to_owned()),
		media.then(|| {
			if item.checks_content {
				l10n.verify_request_how_content()
			} else {
				l10n.verify_request_how_capture_only()
			}
			.to_owned()
		}),
	];
	let shared = [
		Some(l10n.verify_request_shares_result().to_owned()),
		item.checks_place
			.then(|| l10n.verify_request_shares_place().to_owned()),
		media.then(|| {
			if item.shares_media {
				l10n.verify_request_shares_media(kind)
			} else {
				l10n.verify_request_keeps_media(kind)
			}
		}),
		Some(l10n.verify_request_shares_subject(app)),
	];
	let lines = |lines: [Option<String>; 4]| {
		lines
			.into_iter()
			.flatten()
			.map(chrome::Body)
			.collect::<Vec<_>>()
	};
	View()
		.class("gap-6")
		.child(
			View()
				.class("gap-1")
				.child(chrome::Label(l10n.verify_request_from(app)))
				.child(title(l10n.verify_request_asks(kind, app))),
		)
		// The App's own words, quoted so they never read as Verily's.
		.children(item.instructions.as_deref().map(|words| {
			chrome::Card(
				seed,
				Fragment::new()
					.with(chrome::Label(l10n.verify_request_their_words()))
					.with(chrome::Body(l10n.verify_request_instructions(words))),
			)
		}))
		.child(chrome::Card(
			seed + 1,
			Fragment::new()
				.with(chrome::Title(l10n.verify_request_how_heading()))
				.with(lines(how)),
		))
		.child(chrome::RoleCard(
			Role::Review,
			seed + 2,
			Fragment::new()
				.with(chrome::Title(l10n.verify_request_shared_heading(app)))
				.with(lines(shared)),
		))
		.child(chrome::Muted(l10n.verify_request_time_left(
			i64::try_from(left.max(1)).unwrap_or(i64::MAX),
		)))
		// Nobody else can answer once someone accepts, so that waits for the app.
		.child(if handoff::captures() {
			chrome::Primary(
				l10n.verify_request_accept(),
				move || accept(Choice::Accept),
				false,
				seed + 3,
			)
		} else {
			in_the_app(item)
		})
		.child(chrome::Quiet(
			l10n.verify_request_decline(),
			move || choose(Choice::Decline),
			false,
			seed + 4,
		))
}

/// The same request, where its proof can be captured.
fn in_the_app(item: &VerificationRequestView) -> Element {
	handoff::LiveProof(Route::VerifyRequest(VerifyRequest {
		request: item.id.clone(),
	}))
}

/// What to capture now. The optional check-in comes first, because the
/// attempt can settle as soon as the proof is in.
fn next_step(
	item: &VerificationRequestView,
	steps: &VerificationRequestCapture,
	capture: impl Fn(String) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let app = &item.app_name;
	let kind = item.kind.as_str();
	let skipped = remember("request.place_skipped", || false);
	let optional = steps.place.clone().filter(|_| !skipped.get());
	let place = if item.kind == VerificationRequestKind::Location {
		Some(steps.proof.clone())
	} else {
		optional.clone()
	};
	if let Some(requirement) = place {
		return chrome::Card(
			seed,
			Fragment::new()
				.with(chrome::Title(l10n.verify_request_step_place()))
				.with(chrome::Body(l10n.verify_request_step_place_body(app)))
				.with(chrome::Primary(
					l10n.verify_request_share_place(),
					move || capture(requirement.clone()),
					false,
					seed + 1,
				))
				.with(optional.is_some().then(|| {
					chrome::Quiet(
						l10n.verify_request_skip_place(),
						move || skipped.set(true),
						false,
						seed + 4,
					)
				})),
		);
	}
	let proof = steps.proof.clone();
	let place = if steps.outside_place {
		Some(l10n.verify_request_place_not_confirmed(app))
	} else if steps.place.is_some() {
		Some(l10n.verify_request_place_skipped(app))
	} else {
		None
	};
	chrome::Card(
		seed,
		Fragment::new()
			.with(place.map(chrome::Muted))
			.with(chrome::Title(l10n.verify_request_step_media(kind)))
			.with(chrome::Body(l10n.verify_request_step_media_body()))
			.with(chrome::Primary(
				l10n.verify_request_open_capture(kind),
				move || capture(proof.clone()),
				false,
				seed + 1,
			)),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::follow::tests::Led;
	use crate::follow::tests::led_by_answer;
	use crate::handoff::Device;
	use crate::handoff::Phone;
	use crate::partner_test::{button, tester};

	fn view(state: VerificationRequestState) -> VerificationRequestView {
		VerificationRequestView {
			id: "request-7".into(),
			app_name: "Hiker".into(),
			kind: VerificationRequestKind::Video,
			instructions: Some("Show the view from the summit.".into()),
			checks_content: true,
			checks_place: true,
			spoken_word: true,
			shares_media: true,
			state,
			capture: (state == VerificationRequestState::Accepted).then(|| {
				VerificationRequestCapture {
					attempt_id: "attempt-1".into(),
					place: Some("place-1".into()),
					outside_place: false,
					proof: "proof-1".into(),
				}
			}),
			expires_at_unix: 4_070_908_800,
		}
	}

	fn shows(ui: &leptoskit_testing::WidgetTester, labels: &[&str]) {
		let tree = ui.tree();
		for label in labels {
			assert!(tree.contains(label), "{label} is missing from {tree}");
		}
	}

	#[test]
	fn only_a_failure_that_could_pass_is_asked_again() {
		let refused = |status| FnError::Refused {
			status,
			code: "refused".into(),
			message: String::new(),
			retry_after: None,
		};
		for error in [
			FnError::Server("notFound".into()),
			FnError::Invalid("invalidId".into()),
			refused(400),
			refused(404),
		] {
			assert!(is_missing(&error), "{error:?} is a wrong link");
		}
		for error in [FnError::Server("database".into()), refused(503)] {
			assert!(!is_missing(&error), "{error:?} may pass");
		}
	}

	#[test]
	fn consent_says_who_asks_what_happens_and_exactly_what_is_shared() {
		let item = view(VerificationRequestState::Open);
		let ui = tester(move || choices(&item, |_| {}, |_| {}));
		shows(
			&ui,
			&[
				"From Hiker",
				"Hiker wants a live video",
				"“Show the view from the summit.”",
				"Verily gives you a word to say while you record.",
				"Verily checks your location once, to see if you're at their place.",
				"Verily checks it shows what they asked for.",
				"What Hiker gets",
				"Whether you were inside their place. Never where you were.",
				"A copy of your video to download.",
				"A private ID made only for Hiker.",
			],
		);
		assert!(ui.find(&button("Accept and start")).is_ok());
		assert!(ui.find(&button("Decline")).is_ok());
	}

	#[test]
	fn consent_never_promises_a_check_or_a_share_the_app_did_not_ask_for() {
		let mut item = view(VerificationRequestState::Open);
		item.kind = VerificationRequestKind::Photo;
		item.instructions = None;
		item.checks_content = false;
		item.checks_place = false;
		item.spoken_word = false;
		item.shares_media = false;
		let ui = tester(move || choices(&item, |_| {}, |_| {}));
		shows(
			&ui,
			&[
				"Hiker wants a live photo",
				"Verily checks it's a genuine live capture.",
				"Not your photo. It stays with Verily.",
			],
		);
		let tree = ui.tree();
		for absent in [
			"What they asked for",
			"a word to say",
			"their place",
			"A copy of your",
		] {
			assert!(!tree.contains(absent), "{absent}");
		}

		let mut item = view(VerificationRequestState::Open);
		item.kind = VerificationRequestKind::Location;
		item.spoken_word = false;
		item.shares_media = false;
		let ui = tester(move || choices(&item, |_| {}, |_| {}));
		shows(&ui, &["Hiker wants to check you're at their place"]);
		assert!(!ui.tree().contains("It stays with Verily"));
	}

	#[test]
	fn the_optional_check_in_comes_first_and_can_be_skipped() {
		let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
		let seen = opened.clone();
		let item = view(VerificationRequestState::Accepted);
		let mut ui = tester(move || {
			let seen = seen.clone();
			choices(&item, |_| {}, move |step| seen.lock().unwrap().push(step))
		});
		assert!(ui.find(&button("Open the camera")).is_err());
		ui.tap(&button("Share my location")).unwrap();
		ui.tap(&button("Continue without it")).unwrap();
		ui.pump();
		assert!(ui.find(&button("Share my location")).is_err());
		shows(&ui, &["Skipped. Hiker will see your place wasn't checked."]);
		ui.tap(&button("Open the camera")).unwrap();
		assert_eq!(*opened.lock().unwrap(), ["place-1", "proof-1"]);
		assert!(ui.find(&button("Cancel this request")).is_ok());
	}

	#[test]
	fn someone_outside_the_place_hears_it_before_they_go_on() {
		let mut item = view(VerificationRequestState::Accepted);
		let steps = item.capture.as_mut().unwrap();
		steps.place = None;
		steps.outside_place = true;
		let ui = tester(move || choices(&item, |_| {}, |_| {}));
		shows(
			&ui,
			&["Verily couldn't confirm you're inside their place. Hiker will see that."],
		);
		assert!(ui.find(&button("Open the camera")).is_ok());
		assert!(!ui.tree().contains("Skipped"));
	}

	#[test]
	fn a_location_request_captures_its_place_as_the_proof() {
		let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
		let seen = opened.clone();
		let mut item = view(VerificationRequestState::Accepted);
		item.kind = VerificationRequestKind::Location;
		item.capture.as_mut().unwrap().place = None;
		let mut ui = tester(move || {
			let seen = seen.clone();
			choices(&item, |_| {}, move |step| seen.lock().unwrap().push(step))
		});
		assert!(ui.find(&button("Continue without it")).is_err());
		ui.tap(&button("Share my location")).unwrap();
		assert_eq!(*opened.lock().unwrap(), ["proof-1"]);
	}

	#[test]
	fn only_a_finished_or_declined_request_offers_the_way_back() {
		use VerificationRequestState as State;
		for (state, label, back) in [
			(State::Accepted, "Your proof for Hiker", false),
			(State::Checking, "Verily is still checking your proof", true),
			(
				State::Verified,
				"Verily checked your proof and it passed",
				true,
			),
			(State::Rejected, "Your proof didn't pass", true),
			(State::Declined, "You declined this request", true),
			(State::Expired, "This request has expired", false),
			(State::Taken, "Someone else answered this request", false),
		] {
			let item = view(state);
			let ui = tester(move || choices(&item, |_| {}, |_| {}));
			shows(&ui, &[label]);
			assert_eq!(ui.find(&button("Return to Hiker")).is_ok(), back, "{label}");
			assert!(ui.find(&button("Accept and start")).is_err());
			assert!(ui.find(&button("Decline")).is_err());
		}
	}

	/// The page of somebody who is signed in, once its last answer came to `reached`.
	fn page(state: VerificationRequestState, reached: Answer) -> leptoskit_testing::WidgetTester {
		crate::test_runtime::install();
		crate::test_runtime::set_clock(1_000);
		let item = view(state);
		let request = VerifyRequest {
			request: item.id.clone(),
		};
		let nav = Navigation::new(request.clone());
		let mut reached = Some(reached);
		tester(move || {
			if let Some(reached) = reached.take() {
				let person =
					crate::session_tests::signed_in("00000000-0000-4000-8000-000000000001");
				let session = leptoskit::auth::client::session();
				use_query_client().set_query_data(&session, (), Some(person));
				reply().set(reached);
			}
			answer(&request, &nav, &item)
		})
	}

	/// Nothing says whether the App opened, so there's always a way to open it again.
	#[test]
	fn someone_whose_app_did_not_open_can_open_it_again() {
		use VerificationRequestState as State;
		for (state, again, says) in [
			(
				State::Declined,
				Choice::Decline,
				"Nothing was shared. Hiker will be told you declined.",
			),
			(
				State::Checking,
				Choice::Return,
				"Verily is still checking your proof. Hiker will get the result.",
			),
			(
				State::Verified,
				Choice::Return,
				"Verily checked your proof and it passed.",
			),
			(
				State::Rejected,
				Choice::Return,
				"Your proof didn't pass. Hiker will be told.",
			),
		] {
			let item = view(state);
			let (send, sent) = std::sync::mpsc::channel();
			let mut ui = tester(move || {
				let send = send.clone();
				returning(&item, move |choice| send.send(choice).unwrap())
			});
			shows(
				&ui,
				&[
					"Returning you to Hiker",
					says,
					"If Hiker doesn't open, switch back to it yourself.",
				],
			);
			ui.tap(&button("Open Hiker")).unwrap();
			assert!(sent.try_iter().eq([again]), "{says}");
		}
	}

	/// The buttons are gone while an answer is on its way, and the focus with them.
	#[test]
	fn every_answer_takes_the_focus_to_what_it_says() {
		use VerificationRequestState as State;
		const WRONG: &str = "Something went wrong. Try again in a moment.";
		for (state, reached, press, title) in [
			(
				State::Open,
				Answer::Ready,
				"Decline",
				"Hiker wants a live video",
			),
			(
				State::Declined,
				Answer::Returned,
				"Open Hiker",
				"You declined this request",
			),
			(
				State::Verified,
				Answer::Returned,
				"Open Hiker",
				"Your proof is in",
			),
			(
				State::Verified,
				Answer::OpenFailed,
				"Return to Hiker",
				"Your proof is in",
			),
		] {
			let mut ui = page(state, reached);
			let mut led = Led::default();
			// Nobody who only opens the page is led anywhere.
			assert!(led.stays(&ui), "{press}");
			ui.tap(&button(press)).unwrap();
			ui.pump();
			shows(&ui, &["Sending your answer"]);
			assert!(ui.find(&button(press)).is_err());
			// No call leaves a test, so the server never hears this one.
			crate::test_runtime::settle();
			ui.pump();
			shows(&ui, &[WRONG]);
			assert_eq!(led.to(&ui), title, "{press}");
		}
	}

	/// Most answers end here, and no call in a test gets this far.
	#[test]
	fn an_answer_leads_to_whatever_the_page_shows_then() {
		for state in [
			VerificationRequestState::Declined,
			VerificationRequestState::Verified,
		] {
			let item = view(state);
			assert_eq!(
				led_by_answer(follow, move || returning(&item, |_| {})),
				"Returning you to Hiker"
			);
		}
		assert_eq!(
			led_by_answer(follow, unavailable),
			"We couldn't find this request"
		);
		// The connection that lost an answer can't bring the request again either.
		crate::test_runtime::install();
		let request = VerifyRequest {
			request: "request-7".into(),
		};
		let nav = Navigation::new(request.clone());
		assert_eq!(
			led_by_answer(follow, move || load(&request, &nav)),
			"We couldn't load this request"
		);
	}

	#[test]
	fn malformed_and_late_links_offer_nothing_to_answer() {
		crate::test_runtime::install();
		let invalid = VerifyRequest {
			request: "../outside".into(),
		};
		let nav = Navigation::new(invalid.clone());
		let ui = tester(move || Page(&invalid, &nav));
		shows(&ui, &["We couldn't find this request"]);
		assert!(ui.find(&button("Accept and start")).is_err());
		for state in [
			VerificationRequestState::Open,
			VerificationRequestState::Accepted,
		] {
			let mut item = view(state);
			item.expires_at_unix = 1;
			let request = VerifyRequest {
				request: item.id.clone(),
			};
			let nav = Navigation::new(request.clone());
			let ui = tester(move || answer(&request, &nav, &item));
			shows(&ui, &["This request has expired"]);
			for label in [
				"Accept and start",
				"Decline",
				"Share my location",
				"Cancel this request",
				"Return to Hiker",
			] {
				assert!(ui.find(&button(label)).is_err(), "{label}");
			}
		}
	}

	#[test]
	fn a_refusal_says_what_the_person_can_do() {
		let server = |code: &str| Answer::refused(&FnError::Server(code.into()));
		let invalid = |code: &str| Answer::refused(&FnError::Invalid(code.into()));
		assert!(server("tooManyRequests") == Answer::RateLimited);
		assert!(invalid("proofMissing") == Answer::ProofMissing);
		// The reloaded request explains these two by itself.
		assert!(server("requestUnavailable") == Answer::Ready);
		assert!(invalid("requestExpired") == Answer::Ready);
		assert!(server("anything else") == Answer::Failed);
	}

	#[test]
	fn only_the_capture_it_opened_leads_back_to_the_request() {
		crate::test_runtime::install();
		leptoskit::reactive::Owner::new().with(|| {
			provide_context(crate::state::Store::default());
			let capture = |attempt: &str, step: &str| {
				Route::Capture(Capture {
					attempt: attempt.into(),
					requirement: step.into(),
				})
			};
			let request = VerifyRequest {
				request: "req_99".into(),
			};
			let first = capture("one", "place");
			let second = capture("one", "photo");
			track(&first);
			let journey = Journey::current();
			journey.0.set(Some((first.clone(), request.clone())));
			track(&first);
			assert_eq!(journey.request(&first), Some(request));
			assert_eq!(journey.request(&second), None);
			track(&second);
			assert_eq!(journey.request(&first), None);
		});
	}

	#[test]
	fn a_browser_leads_to_the_app_and_still_takes_a_no() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		for (state, refuse) in [
			(VerificationRequestState::Open, "Decline"),
			(VerificationRequestState::Accepted, "Cancel this request"),
		] {
			let item = view(state);
			let answers = std::sync::Arc::new(std::sync::Mutex::new(0));
			let sent = answers.clone();
			let mut ui = tester(move || {
				let sent = sent.clone();
				choices(
					&item,
					move |choice| {
						assert!(choice == Choice::Decline);
						*sent.lock().unwrap() += 1;
					},
					|step| panic!("{step} can't be captured here"),
				)
			});
			shows(
				&ui,
				&["You take the proof live, in the Verily app on your phone."],
			);
			for label in [
				"Accept and start",
				"Share my location",
				"Continue without it",
				"Open the camera",
			] {
				assert!(ui.find(&button(label)).is_err(), "{label}");
			}
			ui.tap(&button("Open the Verily app")).unwrap();
			assert_eq!(*answers.lock().unwrap(), 0);
			ui.tap(&button(refuse)).unwrap();
			assert_eq!(*answers.lock().unwrap(), 1);
		}
	}
}
