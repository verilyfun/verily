//! A partner's verification request, `/r/:request`.
//!
//! The page says who is asking, for what, and exactly what they will get,
//! before anything is captured. Accepting runs the normal live capture on the
//! request's own attempt. Declining or finishing hands the person back to the
//! App. A browser can't capture, so there the page goes along with what the
//! phone does.

use std::time::Duration;

use leptoskit::component;
use leptoskit::native::Live;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::QueryScope;
use leptoskit::query::Retry;
use leptoskit::query::try_sleep;
use leptoskit::query::use_query_client;
use leptoskit::query::{QueryFilter, QueryObserverOptions, use_query_in};
use leptoskit::reactive::Executor;
use leptoskit::reactive::PinnedLocalFuture;
use leptoskit::reactive::Track;
use leptoskit::reactive::provide_context;
use leptoskit::reactive::use_context;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::CallOptions;
#[cfg(not(test))]
use leptoskit::rpc::client::call;
#[cfg(not(test))]
use leptoskit::rpc::client::call_with;
use verily_ink::sketches;

#[cfg(test)]
use self::tests::call_with;
use crate::chrome;
#[cfg(test)]
use crate::editor::call;
use crate::follow::At;
use crate::follow::Follow;
use crate::follow::elsewhere;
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

/// How soon the page notices what the phone did, or that its proof was checked.
const WATCH: Duration = Duration::from_secs(5);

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

/// What came of an answer, and what the page was about then. It says nothing about
/// what came after that.
#[derive(Clone, Copy, PartialEq)]
struct Outcome {
	answer: Answer,
	about: VerificationRequestState,
}

impl Outcome {
	/// What that is while the page is about this `step`.
	fn on(self, step: VerificationRequestState) -> Answer {
		if self.answer == Answer::Sending || self.about == step {
			self.answer
		} else {
			Answer::Ready
		}
	}
}

impl Answer {
	/// Why an answer was refused, from the server's code.
	fn refused(error: &FnError) -> Self {
		match error {
			FnError::Server(code) if code == "tooManyRequests" => Self::RateLimited,
			FnError::Invalid(code) if code == "proofMissing" => Self::ProofMissing,
			_ => Self::Failed,
		}
	}
}

#[component]
pub fn Page(route: &VerifyRequest, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let back = navigation.clone();
	let content = if route.valid() {
		load(requests(), route, navigation)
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
				.child(
					chrome::Quiet(
						l10n.verify_request_back_to_verily(),
						move || back.replace(Route::Do),
						false,
						867,
					)
					.on_focus(elsewhere()),
				),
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

fn load(
	scope: QueryScope<String, VerificationRequestView, FnError>,
	route: &VerifyRequest,
	navigation: &Navigation,
) -> Element {
	let l10n = use_l10n();
	let client = use_query_client();
	let id = route.request.clone();
	// A new visit (including Back from capture) needs a fresh answer. An
	// earlier preview may already have been claimed or expired.
	let watch = remember("request.watch", || true);
	let (request, _) = remember("request.details", || {
		client.remove_queries(QueryFilter::key(&scope, &id));
		let read = |options| {
			let id = id.clone();
			use_query_in(client.clone(), scope.clone(), move || id.clone(), options)
		};
		// Only the asking ends with `watch`. An appeal can still change a rejection,
		// and an answer can find the request gone.
		let asks = QueryObserverOptions::default()
			.with_enabled(move || watch.get())
			.with_refetch_interval(WATCH);
		(read(QueryObserverOptions::default()), read(asks))
	})
	.get();
	let (data, error) = (request.data(), request.error());
	// Once it's gone, only a read that brings it says otherwise. One that fails for
	// another reason knows nothing about it, and what was there before is still kept.
	let gone = remember("request.gone", || false);
	let missing = match (&data, &error) {
		(_, Some(error)) if is_missing(error) => true,
		(Some(_), None) => false,
		_ => gone.get_untracked(),
	};
	gone.set(missing);
	let goes_on = !missing
		&& data
			.as_ref()
			.map_or(error.is_none(), |item| goes_on(item.state));
	if watch.get_untracked() != goes_on {
		watch.set(goes_on);
	}
	match data {
		// What's known stays when it can't be read again.
		Some(item) if !missing && item.id == route.request => {
			arrive(Some(step(item.state)));
			answer(route, navigation, &item)
		}
		None if !missing && error.is_none() => chrome::Loading(l10n.verify_request_loading()),
		None if !missing => chrome::failed(
			title(l10n.verify_request_load_failed_title()),
			l10n.dialog_retry(),
			move || {
				request.refetch();
			},
		),
		_ => {
			arrive(None);
			unavailable()
		}
	}
}

/// What the page is about in this state. The same button is there from when the
/// proof is in.
const fn step(state: VerificationRequestState) -> VerificationRequestState {
	match state {
		VerificationRequestState::Verified | VerificationRequestState::Rejected => {
			VerificationRequestState::Checking
		}
		state => state,
	}
}

/// The page is about this `step` now, or the request is gone. That takes away the
/// button that somebody is on here, so it leads them to what came instead.
fn arrive(step: Option<VerificationRequestState>) {
	let before = remember("request.step", || step);
	if before.get_untracked() != step {
		before.set(step);
		follow().answered(At::Answer);
	}
}

/// Whether the phone, or the check of its proof, can still change this.
const fn goes_on(state: VerificationRequestState) -> bool {
	matches!(
		state,
		VerificationRequestState::Open
			| VerificationRequestState::Accepted
			| VerificationRequestState::Checking
	)
}

/// The whole minutes until then. It's at least one until the server says that the
/// time is over, because the clock here can be wrong.
fn minutes_left(expires_at: i64) -> u64 {
	let left = u64::try_from(expires_at)
		.unwrap_or_default()
		.saturating_sub(leptoskit::query::now_ms() / 1000);
	(left / 60).max(1)
}

/// Draws the page again as the minutes go by that it shows.
fn count_down(item: &VerificationRequestView) {
	// Timers stop while a phone sleeps, so look at its clock this often.
	const LOOK: Duration = Duration::from_secs(5);

	if item.state != VerificationRequestState::Open {
		return;
	}
	let expires_at = item.expires_at_unix;
	let counting = remember_keyed(&expires_at, || false);
	let left = remember_keyed(&expires_at, || minutes_left(expires_at));
	left.track();
	if counting.get_untracked() {
		return;
	}
	counting.set(true);
	Executor::spawn_local(async move {
		while try_sleep(LOOK).await.is_ok() {
			let now = minutes_left(expires_at);
			// The signal goes when the page does.
			match left.try_get_untracked() {
				None => return,
				Some(before) if before != now => left.set(now),
				Some(_) => {}
			}
		}
	});
}

fn answer(
	route: &VerifyRequest,
	navigation: &Navigation,
	item: &VerificationRequestView,
) -> Element {
	let l10n = use_l10n();
	count_down(item);
	let (follow, state) = (follow(), reply());
	let app = &item.app_name;
	let choose = chooser(route, navigation, item, state);
	let notice = match state.get().on(step(item.state)) {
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
		.on_focus(move || follow.here())
}

fn reply() -> RwSignal<Outcome> {
	remember("request.answer", || Outcome {
		answer: Answer::Ready,
		about: VerificationRequestState::Open,
	})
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
	let (l10n, follow) = (use_l10n(), follow());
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
	.on_focus(move || follow.here())
}

/// Sends an answer. Only the visit that asked, for the same person, hears back.
fn chooser(
	route: &VerifyRequest,
	navigation: &Navigation,
	item: &VerificationRequestView,
	state: RwSignal<Outcome>,
) -> impl Fn(Choice) + Clone + Send + Sync + 'static {
	let visit = crate::partner_visit_active();
	let nav = navigation.clone();
	let expected = Route::VerifyRequest(route.clone());
	let item = item.clone();
	let client = use_query_client();
	let session = partner_return::session_id(&client);
	let follow = follow();
	let asked = step(item.state);
	move |choice| {
		if visit.try_get() != Some(true)
			|| nav.current() != expected
			|| state
				.try_get()
				.is_none_or(|last| matches!(last.on(asked), Answer::Sending | Answer::RateLimited))
			|| !partner_return::current(&client, session.as_deref())
		{
			return;
		}
		follow.here();
		let answered = move |answer, about| {
			state.set(Outcome { answer, about });
			follow.answered(At::Answer);
		};
		state.set(Outcome {
			answer: Answer::Sending,
			about: asked,
		});
		let active = {
			let (nav, expected) = (nav.clone(), expected.clone());
			let (auth, session) = (client.clone(), session.clone());
			move || {
				visit.try_get() == Some(true)
					&& nav.current() == expected
					&& state
						.try_get()
						.is_some_and(|last| last.answer == Answer::Sending)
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
				Ok(_) => return answered(Answer::Failed, asked),
				Err(error) => {
					// Someone else may have answered, or it ran out of time.
					client.invalidate_scope(&requests()).await;
					if active() {
						answered(Answer::refused(&error), asked);
					}
					return;
				}
			};
			// A read that began before the answer can still bring what was before it.
			client.cancel_queries(QueryFilter::key(&requests(), &expected_id));
			let came_to = step(reply.view.state);
			client.set_query_data(&requests(), expected_id.clone(), reply.view);
			if choice == Choice::Accept {
				answered(Answer::Ready, came_to);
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
				let answer = if opened {
					Answer::Returned
				} else {
					Answer::OpenFailed
				};
				answered(answer, came_to);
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
			.child(
				chrome::Card(
					seed,
					Fragment::new()
						.with(
							(item.state == VerificationRequestState::Verified)
								.then(|| sketches::stamp(88.0, seed + 1)),
						)
						// It keeps the focus when the stamp arrives above it.
						.with(title(l10n.verify_request_proof_in()).key("title"))
						.with(chrome::Body(progress(item))),
				)
				.aria_live(Live::Polite),
			)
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
	.aria_live(Live::Polite)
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
	let left = minutes_left(item.expires_at_unix);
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
			i64::try_from(left).unwrap_or(i64::MAX),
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
	let way = handoff::LiveProof(Route::VerifyRequest(VerifyRequest {
		request: item.id.clone(),
	}));
	if handoff::in_a_phones_browser() {
		return way;
	}
	let l10n = use_l10n();
	View()
		.class(theme::STACK)
		.child(way)
		.child(chrome::Muted(l10n.verify_request_follows(&item.app_name)))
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
	use std::sync::Arc;
	use std::sync::Mutex;
	use std::sync::atomic::AtomicUsize;
	use std::sync::atomic::Ordering;

	use leptoskit::query::QueryClient;
	use leptoskit::reactive::{Owner, RenderEffect};
	use leptoskit::remember::ScreenState;

	use super::*;
	use crate::editor::{server_answers, server_answers_late};
	use crate::follow::tests::Led;
	use crate::follow::tests::go_to;
	use crate::follow::tests::led_by_answer;
	use crate::handoff::Device;
	use crate::handoff::Phone;
	use crate::partner_test::{button, tester, tester_with_height};

	pub(super) fn call_with<M>(
		op: M,
		_options: CallOptions,
	) -> impl Future<Output = Result<M::Output, FnError>> + Send
	where
		M: leptoskit::rpc::Operation + Clone,
	{
		call(op)
	}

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
		let opened = Arc::new(Mutex::new(Vec::new()));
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
		let opened = Arc::new(Mutex::new(Vec::new()));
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
				reply().set(Outcome {
					answer: reached,
					about: step(state),
				});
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

	/// They can go to "Back to Verily" and come back before the request is gone.
	#[test]
	fn somebody_who_comes_back_to_open_the_app_again_is_led_on() {
		const BACK: &str = "Back to Verily";
		for (last, leads) in [("Open Hiker", true), (BACK, false)] {
			let item = view(VerificationRequestState::Checking);
			let mut ui = tester(move || {
				let follow = follow();
				let becomes = move || follow.answered(At::Answer);
				View()
					.child(returning(&item, |_| {}))
					.child(chrome::Quiet(BACK, || {}, false, 1).on_focus(elsewhere()))
					.child(chrome::Quiet("It's gone", becomes, false, 2))
			});
			for place in ["Open Hiker", BACK, last] {
				go_to(&mut ui, place);
			}
			let mut led = Led::default();
			ui.tap(&button("It's gone")).unwrap();
			ui.pump();
			if leads {
				assert_eq!(led.to(&ui), "Returning you to Hiker");
			}
			assert!(led.stays(&ui), "{last}");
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
		for (state, title) in [
			(VerificationRequestState::Open, "Hiker wants a live video"),
			(VerificationRequestState::Accepted, "Your proof for Hiker"),
			(VerificationRequestState::Checking, "Your proof is in"),
			(
				VerificationRequestState::Declined,
				"You declined this request",
			),
			(
				VerificationRequestState::Expired,
				"This request has expired",
			),
			(
				VerificationRequestState::Taken,
				"Someone else answered this request",
			),
		] {
			let item = view(state);
			assert_eq!(
				led_by_answer(follow, move || choices(&item, |_| {}, |_| {})),
				title
			);
		}
		assert_eq!(
			led_by_answer(follow, unavailable),
			"We couldn't find this request"
		);
		crate::test_runtime::install();
		let request = VerifyRequest {
			request: "request-7".into(),
		};
		let nav = Navigation::new(request.clone());
		let (asked, here) = (request.clone(), nav.clone());
		assert_eq!(
			led_by_answer(follow, move || {
				reply().set(Outcome {
					answer: Answer::RateLimited,
					about: VerificationRequestState::Open,
				});
				answer(&asked, &here, &view(VerificationRequestState::Open))
			}),
			"That's a lot of requests for now"
		);
		assert_eq!(
			// The connection that lost an answer can't bring the request again either.
			led_by_answer(follow, move || load(requests(), &request, &nav)),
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
		let item = view(VerificationRequestState::Expired);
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

	#[test]
	fn a_refusal_says_what_the_person_can_do() {
		let server = |code: &str| Answer::refused(&FnError::Server(code.into()));
		let invalid = |code: &str| Answer::refused(&FnError::Invalid(code.into()));
		assert!(server("tooManyRequests") == Answer::RateLimited);
		assert!(invalid("proofMissing") == Answer::ProofMissing);
		// The request says more about these two, once it has been read again.
		assert!(server("requestUnavailable") == Answer::Failed);
		assert!(invalid("requestExpired") == Answer::Failed);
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

	type Answers = Vec<Result<VerificationRequestView, FnError>>;

	/// The page on `device`, which reads these `answers` from the first to the last, and
	/// how many it has read.
	fn read(
		device: Device,
		answers: Answers,
	) -> (leptoskit_testing::WidgetTester, Arc<AtomicUsize>, impl Drop) {
		let on = handoff::on(device);
		crate::test_runtime::install();
		crate::test_runtime::set_clock(1_000);
		let asked = Arc::new(AtomicUsize::new(0));
		let count = asked.clone();
		let scope = QueryScope::new(move |_: String| {
			let at = count.fetch_add(1, Ordering::Relaxed);
			std::future::ready(answers[at.min(answers.len() - 1)].clone())
		})
		.with_name("request.read")
		.with_retry(Retry::decide(|_, _: &FnError| false));
		let route = VerifyRequest {
			request: "request-7".into(),
		};
		let nav = Navigation::new(route.clone());
		let mut ui = tester(move || load(scope.clone(), &route, &nav));
		crate::test_runtime::settle();
		ui.pump();
		(ui, asked, on)
	}

	fn later(ui: &mut leptoskit_testing::WidgetTester) {
		crate::test_runtime::advance(WATCH);
		ui.pump();
	}

	/// A computer learns what the phone did, and the app that its proof was checked.
	#[test]
	fn the_page_goes_along_with_what_happens_elsewhere() {
		use VerificationRequestState as State;
		let states = [
			(State::Open, "Hiker wants a live video"),
			(State::Accepted, "Your proof for Hiker"),
			(State::Checking, "Verily is still checking your proof"),
			(State::Verified, "Verily checked your proof and it passed"),
		];
		for device in [Device::Browser, Device::Phone] {
			let answers = states.map(|(state, _)| Ok(view(state))).to_vec();
			let (mut ui, asked, _on) = read(device, answers);
			for (read, (_, says)) in (1..).zip(states) {
				shows(&ui, &[says]);
				assert_eq!(asked.load(Ordering::Relaxed), read);
				later(&mut ui);
			}
			ui.find(&button("Return to Hiker")).unwrap();
			for _ in 0..9 {
				later(&mut ui);
			}
			assert_eq!(asked.load(Ordering::Relaxed), 4);
		}
	}

	/// A computer's clock can be some minutes fast, so only the server ends a request.
	#[test]
	fn the_minutes_go_by_while_the_page_is_open() {
		use VerificationRequestState as State;
		let item = |state| VerificationRequestView {
			expires_at_unix: 1 + 125,
			..view(state)
		};
		for over_after in [125, 300] {
			let reads = over_after / 5;
			let mut answers = vec![Ok(item(State::Open)); reads];
			answers.push(Ok(item(State::Expired)));
			let (mut ui, _asked, _on) = read(Device::Phone, answers);
			for (until, left) in [
				(10, "Answer within 2 minutes"),
				(over_after, "Answer within 1 minute"),
			] {
				while leptoskit::query::now_ms() / 1000 < 1 + until as u64 {
					shows(&ui, &[left, "Accept and start", "Decline"]);
					later(&mut ui);
				}
			}
			shows(&ui, &["This request has expired"]);
			assert!(ui.find(&button("Accept and start")).is_err());
		}
	}

	/// A page is drawn again only for a reason.
	#[test]
	fn a_page_is_drawn_again_for_each_minute_that_it_shows() {
		use VerificationRequestState as State;
		for (state, draws) in [
			(State::Open, vec![2, 1]),
			(State::Accepted, vec![2]),
			(State::Checking, vec![2]),
		] {
			crate::test_runtime::install();
			crate::test_runtime::set_clock(1_000);
			let item = VerificationRequestView {
				expires_at_unix: 1 + 125,
				..view(state)
			};
			let route = VerifyRequest {
				request: "request-7".into(),
			};
			let nav = Navigation::new(route.clone());
			let drawn = Arc::new(Mutex::new(Vec::new()));
			let draw = drawn.clone();
			let (shared, remembered) = (crate::Shared::new(), ScreenState::new());
			let visit = Owner::new();
			visit.with(|| {
				RenderEffect::new(move |_| {
					shared.provide();
					remembered.provide();
					drop(remembered.build(|| answer(&route, &nav, &item)));
					let left = minutes_left(item.expires_at_unix);
					draw.lock().unwrap().push(left);
				})
			});
			for _ in 0..40 {
				crate::test_runtime::advance(Duration::from_secs(5));
			}
			assert_eq!(*drawn.lock().unwrap(), draws, "{state:?}");
		}
	}

	/// The whole page for somebody who is signed in. The server gives these `answers`.
	fn visit(answers: Answers) -> leptoskit_testing::WidgetTester {
		crate::test_runtime::install();
		crate::test_runtime::set_clock(1_000);
		for answer in answers {
			server_answers::<GetVerificationRequest>(answer);
		}
		let route = VerifyRequest {
			request: "request-7".into(),
		};
		let nav = Navigation::new(route.clone());
		let mut person = Some(crate::session_tests::signed_in(
			"00000000-0000-4000-8000-000000000001",
		));
		let page = move || {
			if let Some(person) = person.take() {
				let session = leptoskit::auth::client::session();
				use_query_client().set_query_data(&session, (), Some(person));
			}
			Page(&route, &nav)
		};
		let mut ui = tester_with_height(page, 1400.0);
		crate::test_runtime::settle();
		ui.pump();
		ui
	}

	#[test]
	fn a_read_from_before_the_answer_does_not_undo_it() {
		use VerificationRequestState as State;
		let _browser = handoff::on(Device::Browser);
		let mut ui = visit(vec![Ok(view(State::Open))]);
		shows(&ui, &["Hiker wants a live video"]);

		// This App has no address to come back to any more. A phone gets that and the
		// new state before the page is drawn again.
		server_answers_late::<GetVerificationRequest>(Ok(view(State::Open)));
		later(&mut ui);
		server_answers::<DeclineVerificationRequest>(Ok(VerificationRequestAnswer {
			view: view(State::Declined),
			redirect_to: None,
		}));
		ui.tap(&button("Decline")).unwrap();
		for _ in 0..3 {
			crate::test_runtime::settle();
			ui.pump();
			shows(&ui, &["You declined this request", "Hiker didn't open."]);
			crate::test_runtime::advance(Duration::from_secs(1));
		}
	}

	#[test]
	fn what_went_wrong_goes_with_the_button_it_was_about() {
		use VerificationRequestState as State;
		const WRONG: &str = "Something went wrong. Try again in a moment.";
		let _browser = handoff::on(Device::Browser);
		let states = [State::Open, State::Open, State::Open, State::Accepted];
		let mut ui = visit(states.map(|state| Ok(view(state))).to_vec());
		// Nobody answers this one, so it fails, and the request is read again.
		ui.tap(&button("Decline")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		shows(&ui, &["Hiker wants a live video", WRONG]);
		later(&mut ui);
		shows(&ui, &["Hiker wants a live video", WRONG]);
		later(&mut ui);
		shows(&ui, &["Your proof for Hiker"]);
		assert!(!ui.tree().contains(WRONG));
	}

	/// The page can learn what became of the request before it hears why an answer
	/// was refused, or that it got lost. That was about what it showed before.
	#[test]
	fn a_late_refusal_says_nothing_about_what_came_meanwhile() {
		use VerificationRequestState as State;
		const WRONG: &str = "Something went wrong. Try again in a moment.";
		const MANY: &str = "That's a lot of requests for now";
		let _browser = handoff::on(Device::Browser);
		let many = FnError::Server("tooManyRequests".into());
		let lost = FnError::Network("offline".into());
		for (error, says, state, next) in [
			(&many, MANY, State::Open, None),
			(
				&many,
				MANY,
				State::Accepted,
				Some(("Your proof for Hiker", "Cancel this request")),
			),
			(&lost, WRONG, State::Open, None),
			(
				&lost,
				WRONG,
				State::Declined,
				Some(("You declined this request", "Return to Hiker")),
			),
		] {
			let mut ui = visit(vec![Ok(view(State::Open)), Ok(view(state))]);
			server_answers_late::<DeclineVerificationRequest>(Err(error.clone()));
			ui.tap(&button("Decline")).unwrap();
			ui.pump();
			shows(&ui, &["Sending your answer"]);
			crate::test_runtime::advance(Duration::from_secs(1));
			crate::test_runtime::settle();
			ui.pump();
			let Some((title, next)) = next else {
				shows(&ui, &[says]);
				continue;
			};
			shows(&ui, &[title]);
			assert!(!ui.tree().contains(says), "{says}");
			// What's there now can be answered.
			server_answers::<DeclineVerificationRequest>(Ok(VerificationRequestAnswer {
				view: view(State::Declined),
				redirect_to: None,
			}));
			ui.tap(&button(next)).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			shows(&ui, &["You declined this request", "Hiker didn't open."]);
		}
	}

	/// What became of the request isn't known then, and its old buttons are still there.
	#[test]
	fn a_refusal_without_a_new_state_is_said_until_there_is_one() {
		use VerificationRequestState as State;
		const WRONG: &str = "Something went wrong. Try again in a moment.";
		let _browser = handoff::on(Device::Browser);
		for (refused, state, title) in [
			(
				FnError::Invalid("requestExpired".into()),
				State::Expired,
				"This request has expired",
			),
			(
				FnError::Server("requestUnavailable".into()),
				State::Taken,
				"Someone else answered this request",
			),
		] {
			let mut ui = visit(vec![Ok(view(State::Open))]);
			server_answers::<DeclineVerificationRequest>(Err(refused));
			// It can't be read again at first, and an app asks four times.
			ui.tap(&button("Decline")).unwrap();
			for _ in 0..4 {
				server_answers::<GetVerificationRequest>(Err(FnError::Network("offline".into())));
			}
			crate::test_runtime::advance(Duration::from_secs(8));
			ui.pump();
			shows(&ui, &["Hiker wants a live video", "Decline", WRONG]);
			server_answers::<GetVerificationRequest>(Ok(view(state)));
			later(&mut ui);
			shows(&ui, &[title]);
			assert!(!ui.tree().contains(WRONG));
		}
	}

	/// Two answers at once would be one too many.
	#[test]
	fn an_answer_on_its_way_holds_the_page_whatever_comes_meanwhile() {
		use VerificationRequestState as State;
		let _browser = handoff::on(Device::Browser);
		let states = [State::Open, State::Accepted, State::Accepted];
		let mut ui = visit(states.map(|state| Ok(view(state))).to_vec());
		let half = Duration::from_millis(500);
		crate::test_runtime::advance(WATCH - half);
		let lost = FnError::Network("offline".into());
		server_answers_late::<DeclineVerificationRequest>(Err(lost));
		ui.tap(&button("Decline")).unwrap();
		crate::test_runtime::advance(half);
		ui.pump();
		shows(&ui, &["Sending your answer"]);
		assert!(ui.find(&button("Cancel this request")).is_err());
		crate::test_runtime::advance(half);
		ui.pump();
		shows(&ui, &["Your proof for Hiker"]);
		assert!(!ui.tree().contains("Something went wrong"));
	}

	/// The page has stopped asking by then, but it still finds out why an answer
	/// didn't go through.
	#[test]
	fn a_finished_request_can_still_turn_out_to_be_gone() {
		use VerificationRequestState as State;
		let _browser = handoff::on(Device::Browser);
		for state in [State::Declined, State::Verified, State::Rejected] {
			let gone = FnError::Server("notFound".into());
			let mut ui = visit(vec![Ok(view(state)), Err(gone.clone())]);
			server_answers::<FinishVerificationRequest>(Err(gone.clone()));
			server_answers::<DeclineVerificationRequest>(Err(gone));
			for _ in 0..9 {
				later(&mut ui);
			}
			let mut led = Led::default();
			ui.tap(&button("Return to Hiker")).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			assert_eq!(led.to(&ui), "We couldn't find this request", "{state:?}");
			assert!(ui.find(&button("Return to Hiker")).is_err());
		}
	}

	#[test]
	fn a_page_without_a_connection_keeps_what_it_shows() {
		use VerificationRequestState as State;
		let (title, gone) = ("Hiker wants a live video", "We couldn't find this request");
		let (mut ui, asked, _on) = read(
			Device::Browser,
			vec![
				Ok(view(State::Open)),
				Err(FnError::Network("offline".into())),
				Ok(view(State::Accepted)),
				Err(FnError::Server("notFound".into())),
			],
		);
		later(&mut ui);
		shows(&ui, &[title]);
		later(&mut ui);
		shows(&ui, &["Your proof for Hiker"]);
		// An App that was revoked meanwhile has no request any more.
		for _ in 0..9 {
			later(&mut ui);
		}
		shows(&ui, &[gone]);
		assert_eq!(asked.load(Ordering::Relaxed), 4);

		// Nothing is known yet, so this asks only when somebody tries again.
		let offline = Err(FnError::Network("offline".into()));
		let (mut ui, asked, _on) = read(Device::Browser, vec![offline, Ok(view(State::Open))]);
		for _ in 0..9 {
			later(&mut ui);
		}
		assert_eq!(asked.load(Ordering::Relaxed), 1);
		ui.tap(&button("Try again")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		shows(&ui, &[title]);
		later(&mut ui);
		assert!(asked.load(Ordering::Relaxed) > 2);
	}

	/// The page for a browser, and the client that knows its request.
	fn open() -> (leptoskit_testing::WidgetTester, QueryClient) {
		crate::test_runtime::install();
		crate::test_runtime::set_clock(1_000);
		let route = VerifyRequest {
			request: "request-7".into(),
		};
		let nav = Navigation::new(route.clone());
		let client = Arc::new(Mutex::new(None));
		let known = client.clone();
		let ui = tester(move || {
			*known.lock().unwrap() = Some(use_query_client());
			Page(&route, &nav)
		});
		let client = client.lock().unwrap().clone().unwrap();
		(ui, client)
	}

	/// What was there before is still kept, and it would come back with its buttons.
	#[test]
	fn a_request_that_is_gone_stays_gone_until_it_can_be_read() {
		use VerificationRequestState as State;
		const GONE: &str = "We couldn't find this request";
		let _browser = handoff::on(Device::Browser);
		let gone = || Err(FnError::Server("notFound".into()));
		for first in [Ok(view(State::Open)), gone()] {
			server_answers::<GetVerificationRequest>(first);
			let (mut ui, client) = open();
			// Somebody comes back to the window.
			let mut reads = |answer, asked| {
				for _ in 0..asked {
					server_answers::<GetVerificationRequest>(Clone::clone(&answer));
				}
				let before = ui.tree();
				drop(client.invalidate_scope(&requests()));
				ui.pump();
				assert_eq!(ui.tree(), before);
				for _ in 0..8 {
					crate::test_runtime::advance(Duration::from_secs(1));
				}
				ui.pump();
				ui.tree()
			};
			assert!(reads(gone(), 1).contains(GONE));
			// A lost connection is asked three times more.
			let offline = reads(Err(FnError::Network("offline".into())), 4);
			assert!(offline.contains(GONE), "{offline}");
			assert!(!offline.contains("Decline"));
			assert!(reads(Ok(view(State::Accepted)), 1).contains("Your proof for Hiker"));
		}
	}

	/// The phone takes the button away that somebody is on, and a browser would put the
	/// focus back at the top of the page.
	#[test]
	fn what_the_phone_did_takes_the_focus_from_the_button_it_takes_away() {
		use VerificationRequestState as State;
		let _browser = handoff::on(Device::Browser);
		for (place, leads) in [
			(None, false),
			(Some("Decline"), true),
			(Some("Back to Verily"), false),
		] {
			let (mut ui, client) = open();
			let becomes = |ui: &mut leptoskit_testing::WidgetTester, state| {
				client.set_query_data(&requests(), "request-7".to_owned(), view(state));
				ui.pump();
			};
			becomes(&mut ui, State::Open);
			// Somebody can have been on it before they went on to the other one.
			for place in place.map(|place| ["Decline", place]).into_iter().flatten() {
				go_to(&mut ui, place);
			}
			let mut led = Led::default();
			assert!(led.stays(&ui), "{place:?}");
			becomes(&mut ui, State::Accepted);
			shows(&ui, &["Your proof for Hiker"]);
			if leads {
				assert_eq!(led.to(&ui), "Your proof for Hiker");
			}
			assert!(led.stays(&ui), "{place:?}");
			if leads {
				go_to(&mut ui, "Cancel this request");
			}
			becomes(&mut ui, State::Checking);
			if leads {
				assert_eq!(led.to(&ui), "Your proof is in");
				go_to(&mut ui, "Return to Hiker");
			}
			// The button is still there once the proof was checked.
			becomes(&mut ui, State::Verified);
			shows(&ui, &["Verily checked your proof and it passed."]);
			assert!(led.stays(&ui), "{place:?}");
			// The App is gone, and its request with it.
			server_answers::<GetVerificationRequest>(Err(FnError::Server("notFound".into())));
			drop(client.invalidate_scope(&requests()));
			crate::test_runtime::settle();
			ui.pump();
			shows(&ui, &["We couldn't find this request"]);
			if leads {
				assert_eq!(led.to(&ui), "We couldn't find this request");
			}
			assert!(led.stays(&ui), "{place:?}");
		}
	}

	#[test]
	fn a_browser_leads_to_the_app_and_still_takes_a_no() {
		const OPEN: &str =
			"Keep this page open. When you're done on your phone, it leads you back to Hiker.";
		let phone = handoff::on_phone(Phone::Android, Device::Browser);
		for (state, refuse) in [
			(VerificationRequestState::Open, "Decline"),
			(VerificationRequestState::Accepted, "Cancel this request"),
		] {
			let item = view(state);
			let answers = Arc::new(Mutex::new(0));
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
			// The app takes over from here.
			assert!(!ui.tree().contains(OPEN));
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
		drop(phone);
		let _computer = handoff::on(Device::Browser);
		for (state, goes_on) in [
			(VerificationRequestState::Open, true),
			(VerificationRequestState::Accepted, true),
			(VerificationRequestState::Checking, false),
		] {
			let item = view(state);
			let ui = tester(move || choices(&item, |_| {}, |_| {}));
			assert_eq!(ui.tree().contains(OPEN), goes_on, "{state:?}");
		}
	}
}
