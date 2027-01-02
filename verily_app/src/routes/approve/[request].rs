//! One change an agent prepared, `/approve/:request`.
//!
//! Only the app on the person's phone can confirm it. A browser shows the
//! change with a code for the phone to scan, so an agent that controls the
//! browser gets no further than that.

use std::time::Duration;

use leptoskit::auth::client::session;
use leptoskit::auth::client::use_auth;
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
use leptoskit::query::QueryClient;
use leptoskit::query::QueryFilter;
use leptoskit::query::QueryObserverOptions;
use leptoskit::query::QueryScope;
use leptoskit::query::Retry;
use leptoskit::query::now_ms;
use leptoskit::query::use_query_client;
use leptoskit::query::use_query_in;
use leptoskit::reactive::Executor;
use leptoskit::reactive::use_context;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::call;
use verily_ink::sketches;

use crate::agent_change;
use crate::chrome;
use crate::handoff::PHONE;
use crate::handoff::in_a_phones_browser;
use crate::handoff::open_app;
use crate::handoff::scan;
use crate::host::ApprovalFault;
use crate::host::approve_change;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AgentChange;
use crate::model::AgentConfirmation;
use crate::model::AgentRequestOutcome;
use crate::model::AgentRequestStatus;
use crate::model::AgentRequestView;
use crate::model::PhoneApproval;
use crate::ops::BeginAgentConfirmation;
use crate::ops::ConfirmAgentRequest;
use crate::ops::DeclineAgentRequest;
use crate::ops::GetAgentRequest;
use crate::ops::GetDraft;
use crate::ops::ListAgentRequests;
use crate::ops::ListMyActions;
use crate::routes::Action;
use crate::routes::EditAction;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::Session;
use crate::state::query_scope;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;
use crate::wallet::mobile_link_supported;

/// How soon a browser notices what the phone decided.
const WATCH: Duration = Duration::from_secs(5);

#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct Approve {
	pub request: String,
}

impl Approve {
	/// A request id is a UUID. Anything else never reaches the server.
	pub(crate) fn valid(&self) -> bool {
		self.request.len() == 36
			&& self.request.bytes().enumerate().all(|(at, b)| match at {
				8 | 13 | 18 | 23 => b == b'-',
				_ => b.is_ascii_hexdigit(),
			})
	}

	/// Opens this request in the installed app, from the phone's browser.
	fn app_link(&self) -> String {
		format!("verily://approve/{}", self.request)
	}
}

#[component]
pub fn Page(route: &Approve, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let account = use_auth();
	let content = if !route.valid() {
		unavailable()
	} else if account.data().flatten().is_some() {
		load(query_scope::<GetAgentRequest>(), route, navigation)
	} else {
		signed_out(route, navigation)
	};
	let back = navigation.clone();
	chrome::Page(
		Fragment::new().with(
			View()
				.class("w-full max-w-xl self-center flex flex-col gap-4")
				.child(
					View()
						.class("gap-1")
						.child(chrome::Heading(l10n.approve_heading(), None))
						.child(sketches::underline(144.0, 921, Role::Review.tone())),
				)
				.child(content)
				.child(chrome::Quiet(
					l10n.verify_request_back_to_verily(),
					move || back.replace(Route::Do),
					false,
					923,
				)),
		),
	)
}

fn unavailable() -> Element {
	let l10n = use_l10n();
	chrome::Card(
		925,
		Fragment::new()
			.with(chrome::Title(l10n.approve_not_found()))
			.with(chrome::Body(l10n.approve_not_found_help())),
	)
}

/// A phone's camera opens the code in the browser, which is rarely signed in.
/// Offer the app there first, and tell a stranger nothing about the request.
/// A computer never gets here: it has the sign-in page instead.
fn signed_out(route: &Approve, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	// Somebody who is back from a provider chose the form before they left.
	let is_back = crate::sign_in::has_news();
	let here = remember("approve.sign_in", || is_back);
	if here.get() {
		return crate::sign_in::on_page(navigation);
	}
	chrome::Card(
		927,
		Fragment::new()
			.with(chrome::Body(l10n.approve_handoff()))
			.with(open_app(route.app_link()))
			.with(chrome::Quiet(
				l10n.approve_sign_in(),
				move || here.set(true),
				false,
				929,
			)),
	)
}

fn load(
	scope: QueryScope<Args<GetAgentRequest>, AgentRequestView, FnError>,
	route: &Approve,
	navigation: &Navigation,
) -> Element {
	let l10n = use_l10n();
	let client = use_query_client();
	// Only a request that still waits is worth asking about again. Asking
	// after a failure would hide what went wrong every few seconds.
	let watch = remember("approve.watch", || true);
	let args = Args::new(GetAgentRequest {
		request_id: route.request.clone(),
	});
	// Each visit needs a fresh answer: the agent may have taken it back.
	let request = remember("approve.details", || {
		client.remove_queries(QueryFilter::key(&scope, &args));
		// A refusal is an answer. Asking again only delays it.
		let retry = Retry::decide(|failures, error: &FnError| failures < 3 && error.retryable());
		let options = QueryObserverOptions::default().with_enabled(move || watch.get());
		use_query_in(
			client,
			scope.with_retry(retry),
			move || args.clone(),
			if PHONE {
				options
			} else {
				options.with_refetch_interval(WATCH)
			},
		)
	})
	.get();
	let data = request.data();
	let waits = data.as_ref().map_or_else(
		|| request.error().is_none(),
		|item| item.status == AgentRequestStatus::Waiting,
	);
	if watch.get_untracked() != waits {
		watch.set(waits);
	}
	if let Some(item) = data {
		// A link may spell the id in capitals. The server answers with its own.
		return if item.id.eq_ignore_ascii_case(&route.request) {
			answer(route, navigation, &item)
		} else {
			unavailable()
		};
	}
	match request.error() {
		None => chrome::Loading(l10n.approve_loading()),
		Some(FnError::Invalid(_)) => unavailable(),
		Some(FnError::Server(code)) if code == "notFound" => unavailable(),
		Some(_) => chrome::Failed(l10n.approve_load_failed(), l10n.dialog_retry(), move || {
			request.refetch();
		}),
	}
}

fn answer(route: &Approve, navigation: &Navigation, item: &AgentRequestView) -> Element {
	let expired = u64::try_from(item.expires_at_unix)
		.ok()
		.is_none_or(|limit| limit <= now_ms() / 1000);
	// A browser learns here what the phone decided. An old request that was
	// opened again changes nothing now.
	let waited = remember("approve.waited", || false);
	if item.status == AgentRequestStatus::Waiting {
		if !waited.get_untracked() {
			waited.set(true);
		}
	} else {
		if waited.get_untracked() {
			waited.set(false);
			settled(&Visit::current(route), item);
		}
		return closed(navigation, item, item.status, mobile_link_supported());
	}
	if expired {
		return closed(
			navigation,
			item,
			AgentRequestStatus::Expired,
			mobile_link_supported(),
		);
	}
	let visit = Visit::current(route);
	if PHONE {
		on_phone(visit, item)
	} else {
		elsewhere(visit, item, page_origin().as_deref())
	}
}

/// Catches the rest of the app up once a request that waited is answered.
fn settled(visit: &Visit, item: &AgentRequestView) {
	visit.forget_replaced(item);
	let visit = visit.clone();
	Executor::spawn_local(async move { visit.refresh_lists().await });
}

/// What confirming or declining has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
	Ready,
	Confirming,
	Declining,
	Stopped(Stop),
}

/// Why a confirmation did not go through, by what the person can do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
	/// The person closed the prompt. They know, so nothing is said.
	Cancelled,
	NeedsLock,
	Unsupported,
	/// It never reached the server, so nothing can have changed.
	Failed,
	/// The text to sign is not the text on the page.
	Changed,
	/// Someone or something closed the request first.
	Closed,
	PhoneRefused,
	CheckDown,
	/// The change itself broke a rule.
	Refused,
	/// It was sent, and no answer came back.
	Unsure,
}

impl Stop {
	fn before_signing(error: &FnError) -> Self {
		match error.message() {
			"requestClosed" | "requestExpired" | "notFound" => Self::Closed,
			_ => Self::Failed,
		}
	}

	fn after_declining(error: &FnError) -> Self {
		if answer_lost(error) {
			return Self::Unsure;
		}
		Self::before_signing(error)
	}

	fn after_signing(error: &FnError) -> Self {
		if answer_lost(error) {
			return Self::Unsure;
		}
		match error.message() {
			"requestClosed" | "requestExpired" | "notFound" => Self::Closed,
			"phoneNotConfirmed" => Self::PhoneRefused,
			"phoneCheckUnavailable" => Self::CheckDown,
			"challengeExpired" => Self::Failed,
			_ => Self::Refused,
		}
	}

	fn words(self, l10n: &L10n) -> Option<&'static str> {
		match self {
			// The page itself shows what became of a closed request.
			Self::Cancelled | Self::Closed => None,
			Self::NeedsLock => Some(l10n.approve_needs_lock()),
			Self::Unsupported => Some(l10n.approve_unsupported()),
			Self::Failed => Some(l10n.approve_failed()),
			Self::Changed => Some(l10n.approve_changed()),
			Self::PhoneRefused => Some(l10n.approve_phone_refused()),
			Self::CheckDown => Some(l10n.approve_check_down()),
			Self::Refused => Some(l10n.approve_refused()),
			Self::Unsure => Some(l10n.approve_unsure()),
		}
	}
}

/// Whether the server may have done what it was asked without us hearing so.
const fn answer_lost(error: &FnError) -> bool {
	matches!(
		error,
		FnError::Network(_) | FnError::Decode(_) | FnError::Other(_)
	)
}

impl From<ApprovalFault> for Stop {
	fn from(fault: ApprovalFault) -> Self {
		match fault {
			ApprovalFault::Cancelled => Self::Cancelled,
			ApprovalFault::NoScreenLock => Self::NeedsLock,
			ApprovalFault::Unsupported => Self::Unsupported,
			ApprovalFault::Failed => Self::Failed,
		}
	}
}

/// The text a phone will sign, exactly as the server sent it.
type Text = Option<Result<String, Stop>>;

/// This visit's state. Leaving the page drops it, so an answer that comes
/// late has nothing to change.
#[derive(Clone)]
struct Visit {
	request: String,
	client: QueryClient,
	step: RwSignal<Step>,
	text: RwSignal<Text>,
	active: RwSignal<bool>,
	/// The forms of the whole session, which outlive this visit.
	session: Option<Session>,
	/// What the phone's own prompt says.
	prompt: &'static str,
}

impl Visit {
	fn current(route: &Approve) -> Self {
		Self {
			request: route.request.clone(),
			client: use_query_client(),
			step: remember("approve.step", || Step::Ready),
			text: remember("approve.text", || None),
			active: crate::partner_visit_active(),
			session: use_context(),
			prompt: use_l10n().approve_prompt(),
		}
	}

	fn is_active(&self) -> bool {
		self.active.try_get_untracked() == Some(true)
	}

	fn busy(&self) -> bool {
		!matches!(
			self.step.try_get_untracked(),
			Some(Step::Ready | Step::Stopped(_))
		)
	}

	/// Fetches the text to show and sign.
	fn read(&self) {
		self.text.set(None);
		let answer = call(BeginAgentConfirmation {
			request_id: self.request.clone(),
		});
		let visit = self.clone();
		Executor::spawn_local(async move {
			let text = answer
				.await
				.map(|confirmation| confirmation.change_json)
				.map_err(|error| Stop::before_signing(&error));
			if visit.is_active() {
				let closed = text == Err(Stop::Closed);
				visit.text.set(Some(text));
				if closed {
					visit.refresh().await;
				}
			}
		});
	}

	fn confirm(&self, shown: String) {
		if self.busy() {
			return;
		}
		let Some(person) = self
			.client
			.get_query_data(&session(), &())
			.flatten()
			.map(|session| session.account_id.to_string())
		else {
			return;
		};
		self.step.set(Step::Confirming);
		// A fresh challenge every time. The first one may be minutes old.
		let begin = call(BeginAgentConfirmation {
			request_id: self.request.clone(),
		});
		let visit = self.clone();
		Executor::spawn_local(async move {
			let result = sign_and_send(
				&shown,
				|| visit.is_active(),
				begin,
				async |confirmation: &AgentConfirmation| {
					approve_change(confirmation, &person, visit.prompt).await
				},
				async |signed: ConfirmAgentRequest| call(signed).await,
			)
			.await;
			visit.finish(result).await;
		});
	}

	/// Drops this session's copies of a draft once a confirmed request replaced
	/// it. The editor would show the old text and save it over the change. Any
	/// other answer left the draft alone, so what the person typed stays.
	fn forget_replaced(&self, item: &AgentRequestView) {
		let Some(AgentChange::Edit { action_id, .. }) = &item.change else {
			return;
		};
		if item.status != AgentRequestStatus::Confirmed {
			return;
		}
		if let Some(Session(store)) = &self.session {
			store.forget_draft(action_id);
		}
		self.client.remove_queries(QueryFilter::key(
			&query_scope::<GetDraft>(),
			&Args::new(GetDraft {
				action_id: action_id.clone(),
			}),
		));
	}

	fn decline(&self) {
		if self.busy() {
			return;
		}
		self.step.set(Step::Declining);
		let answer = call(DeclineAgentRequest {
			request_id: self.request.clone(),
		});
		let visit = self.clone();
		Executor::spawn_local(async move {
			let result = answer.await.map_err(|error| Stop::after_declining(&error));
			visit.finish(result).await;
		});
	}

	async fn finish(&self, result: Result<AgentRequestView, Stop>) {
		let result = match result {
			Err(Stop::Unsure) => {
				look_again(call(GetAgentRequest {
					request_id: self.request.clone(),
				}))
				.await
			}
			known => known,
		};
		// Even after the person left, so before looking at the page.
		if let Ok(view) = &result {
			self.forget_replaced(view);
		}
		if !self.is_active() {
			if matches!(result, Ok(_) | Err(Stop::Unsure)) {
				self.refresh_lists().await;
			}
			return;
		}
		match result {
			Ok(view) => {
				self.client.set_query_data(
					&query_scope::<GetAgentRequest>(),
					Args::new(GetAgentRequest {
						request_id: self.request.clone(),
					}),
					view,
				);
				self.step.set(Step::Ready);
			}
			Err(stop) => {
				self.step.set(Step::Stopped(stop));
				if stop == Stop::Changed {
					self.read();
				}
				if stop == Stop::Cancelled {
					return;
				}
				self.refresh().await;
			}
		}
		self.refresh_lists().await;
	}

	/// Lists on other screens show the same request and the same action.
	async fn refresh_lists(&self) {
		self.client
			.invalidate_scope(&query_scope::<ListAgentRequests>())
			.await;
		self.client
			.invalidate_scope(&query_scope::<ListMyActions>())
			.await;
		self.client
			.invalidate_scope(&query_scope::<GetDraft>())
			.await;
	}

	async fn refresh(&self) {
		self.client
			.invalidate_scope(&query_scope::<GetAgentRequest>())
			.await;
	}
}

/// What became of a request after its answer got lost. One that still waits may
/// yet be answered, so that is no more certain than hearing nothing.
async fn look_again(
	look: impl Future<Output = Result<AgentRequestView, FnError>>,
) -> Result<AgentRequestView, Stop> {
	look.await
		.ok()
		.filter(|view| view.status != AgentRequestStatus::Waiting)
		.ok_or(Stop::Unsure)
}

/// Signs only when the fresh confirmation carries the very text that was
/// `shown`, so nothing can be swapped between reading and confirming.
///
/// Leaving the page takes the tap back. The prompt must never appear over a
/// different request, and nothing is sent once the page is no longer `open`.
async fn sign_and_send(
	shown: &str,
	open: impl Fn() -> bool,
	begin: impl Future<Output = Result<AgentConfirmation, FnError>>,
	approve: impl AsyncFnOnce(&AgentConfirmation) -> Result<PhoneApproval, ApprovalFault>,
	send: impl AsyncFnOnce(ConfirmAgentRequest) -> Result<AgentRequestView, FnError>,
) -> Result<AgentRequestView, Stop> {
	let confirmation = begin.await.map_err(|error| Stop::before_signing(&error))?;
	if confirmation.change_json != shown {
		return Err(Stop::Changed);
	}
	if !open() {
		return Err(Stop::Cancelled);
	}
	let approval = approve(&confirmation).await?;
	if !open() {
		return Err(Stop::Cancelled);
	}
	send(ConfirmAgentRequest {
		request_id: confirmation.request_id,
		challenge: confirmation.challenge,
		approval,
	})
	.await
	.map_err(|error| Stop::after_signing(&error))
}

fn prepared_by(item: &AgentRequestView) -> Element {
	let l10n = use_l10n();
	View()
		.class("gap-1")
		.child(chrome::Label(l10n.approve_from(&item.agent_name)))
		.child(chrome::Muted(l10n.approve_from_help()))
}

/// On the phone the page shows what it parsed from the text it will sign,
/// never the separate copy that a browser shows.
fn on_phone(visit: Visit, item: &AgentRequestView) -> Element {
	let l10n = use_l10n();
	let opened = remember("approve.opened", || false);
	if !opened.get_untracked() {
		opened.set(true);
		visit.read();
	}
	match visit.text.get() {
		None => chrome::Loading(l10n.approve_loading()),
		Some(Err(_)) => {
			chrome::Failed(l10n.approve_load_failed(), l10n.dialog_retry(), move || {
				visit.read()
			})
		}
		Some(Ok(text)) => match AgentChange::from_json(&text) {
			Ok(change) if agent_change::says_everything(&change) => {
				let decline = visit.clone();
				let step = visit.step.get();
				review(
					item,
					&change,
					step,
					move || visit.confirm(text.clone()),
					move || decline.decline(),
				)
			}
			// Never offer to sign terms that aren't on the page.
			Ok(_) => unreadable(visit, item, l10n.approve_incomplete()),
			// A newer server can prepare changes that this build can't show.
			Err(_) => unreadable(visit, item, l10n.approve_update()),
		},
	}
}

/// A request this page can't show in full. Turning it down is still safe.
fn unreadable(visit: Visit, item: &AgentRequestView, why: &'static str) -> Element {
	let step = visit.step.get();
	View()
		.class(theme::STACK)
		.child(prepared_by(item))
		.child(notice(why))
		.children(problem(step))
		.child(decline_button(step, move || visit.decline()))
}

fn notice(why: &'static str) -> Element {
	chrome::Card(933, Fragment::new().with(chrome::Body(why)))
}

fn review(
	item: &AgentRequestView,
	change: &AgentChange,
	step: Step,
	confirm: impl Fn() + Send + Sync + 'static,
	decline: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let busy = matches!(step, Step::Confirming | Step::Declining);
	View()
		.class(theme::STACK)
		.child(prepared_by(item))
		.child(agent_change::details(change))
		.children(problem(step))
		.child(chrome::Primary(
			if step == Step::Confirming {
				l10n.approve_working()
			} else {
				l10n.approve_confirm()
			},
			confirm,
			busy,
			935,
		))
		.child(decline_button(step, decline))
}

fn decline_button(step: Step, decline: impl Fn() + Send + Sync + 'static) -> Element {
	let l10n = use_l10n();
	chrome::Quiet(
		if step == Step::Declining {
			l10n.approve_declining()
		} else {
			l10n.approve_decline()
		},
		decline,
		matches!(step, Step::Confirming | Step::Declining),
		937,
	)
}

fn problem(step: Step) -> Option<Element> {
	let Step::Stopped(stop) = step else {
		return None;
	};
	stop.words(&use_l10n())
		.map(|words| chrome::Body(words).role(AriaRole::Alert))
}

/// A computer or a phone's browser: the change, and the way to the app.
fn elsewhere(visit: Visit, item: &AgentRequestView, origin: Option<&str>) -> Element {
	let l10n = use_l10n();
	let route = Approve {
		request: item.id.clone(),
	};
	let address = origin.map(|origin| format!("{origin}/approve/{}", item.id));
	let step = visit.step.get();
	View()
		.class(theme::STACK)
		.child(prepared_by(item))
		.child(match &item.change {
			Some(change) => agent_change::details(change),
			None => notice(l10n.approve_update()),
		})
		.child(chrome::RoleCard(
			Role::Review,
			939,
			Fragment::new()
				.with(chrome::Title(l10n.approve_scan_title()))
				.with(chrome::Body(l10n.approve_scan_body()))
				// A phone can't scan its own screen, so it gets a way across first.
				.with(in_a_phones_browser().then(|| open_app(route.app_link())))
				.with(scan(address, l10n.approve_code())),
		))
		.children(problem(step))
		.child(decline_button(step, move || visit.decline()))
}

/// Where this app is served, to make an address that opens on another device.
pub(crate) fn page_origin() -> Option<String> {
	#[cfg(all(target_arch = "wasm32", feature = "web"))]
	{
		use wasm_bindgen::prelude::wasm_bindgen;

		#[wasm_bindgen]
		extern "C" {
			#[wasm_bindgen(thread_local_v2, js_namespace = location, js_name = origin)]
			static ORIGIN: String;
		}
		Some(ORIGIN.with(String::clone))
	}
	#[cfg(not(all(target_arch = "wasm32", feature = "web")))]
	{
		#[cfg(test)]
		if let Some(origin) = crate::partner_test::served_from() {
			return Some(origin);
		}
		crate::native_origin().map(str::to_owned)
	}
}

/// What became of a request, and the next step when there is one. Only some
/// builds can open the wallet that funds a reward, so the rest say what can.
fn closed(
	navigation: &Navigation,
	item: &AgentRequestView,
	status: AgentRequestStatus,
	can_fund: bool,
) -> Element {
	use AgentRequestOutcome::NeedsFunding;
	use AgentRequestOutcome::Paused;
	use AgentRequestOutcome::Published;
	use AgentRequestOutcome::Resumed;
	use AgentRequestOutcome::Saved;

	let l10n = use_l10n();
	let (title, body) = match (status, item.outcome) {
		(AgentRequestStatus::Confirmed, Some(Saved)) => {
			(l10n.approve_saved(), l10n.approve_draft_effect())
		}
		(AgentRequestStatus::Confirmed, Some(NeedsFunding)) => {
			(l10n.approve_needs_funding(), l10n.approve_fund_effect())
		}
		(AgentRequestStatus::Confirmed, Some(Paused)) => {
			(l10n.approve_paused(), l10n.approve_pause_effect())
		}
		(AgentRequestStatus::Confirmed, Some(Resumed)) => {
			(l10n.approve_resumed(), l10n.approve_resume_effect())
		}
		(AgentRequestStatus::Confirmed, Some(Published)) => {
			(l10n.approve_published(), l10n.approve_live_done())
		}
		// A newer server did something this build has no words for.
		(AgentRequestStatus::Confirmed, None) => {
			(l10n.approve_confirmed(), l10n.approve_confirmed_help())
		}
		(AgentRequestStatus::Declined, _) => (l10n.approve_declined(), l10n.approve_nothing()),
		(AgentRequestStatus::Withdrawn, _) => (l10n.approve_withdrawn(), l10n.approve_nothing()),
		(AgentRequestStatus::Outdated, _) if item.reward_ended => {
			(l10n.approve_reward_ended(), l10n.approve_without_reward())
		}
		(AgentRequestStatus::Outdated, _) => (l10n.approve_outdated(), l10n.approve_look_again()),
		(AgentRequestStatus::Expired | AgentRequestStatus::Waiting, _) => {
			(l10n.approve_expired(), l10n.approve_ask_again())
		}
	};
	let opens = item
		.change
		.as_ref()
		.filter(|_| status == AgentRequestStatus::Confirmed && item.outcome == Some(Published))
		.and_then(agent_change::opens_later);
	let (title, body) = match opens {
		Some(date) => (
			l10n.approve_published_early(),
			l10n.approve_opens_done(&date),
		),
		None => (title, body.to_owned()),
	};
	let elsewhere =
		status == AgentRequestStatus::Confirmed && item.outcome == Some(NeedsFunding) && !can_fund;
	let next = item
		.action_id
		.clone()
		.filter(|_| {
			item.reward_ended || status == AgentRequestStatus::Confirmed && item.outcome.is_some()
		})
		.map(|action| {
			let edit = Route::EditAction(EditAction {
				action: action.clone(),
			});
			let (label, to) = match item.outcome {
				Some(NeedsFunding) if can_fund => (l10n.approve_fund(), edit),
				Some(Saved | NeedsFunding) => (l10n.approve_open_draft(), edit),
				None if item.reward_ended => (l10n.approve_open_draft(), edit),
				_ => (l10n.approve_open_action(), Route::Action(Action { action })),
			};
			let navigation = navigation.clone();
			chrome::Primary(label, move || navigation.replace(to.clone()), false, 941)
		});
	chrome::Card(
		943,
		Fragment::new()
			.with(chrome::Label(item.title.clone()))
			.with(chrome::Title(title))
			.with(chrome::Body(body))
			.with(elsewhere.then(|| chrome::Body(l10n.funding_needs_wallet())))
			.with(next),
	)
	.aria_live(Live::Polite)
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::cell::RefCell;
	use std::future::ready;
	use std::pin::pin;
	use std::sync::Arc;
	use std::sync::Mutex;
	use std::sync::atomic::AtomicUsize;
	use std::sync::atomic::Ordering;
	use std::task::Context;
	use std::task::Poll;
	use std::task::Waker;

	use leptoskit::prelude::Update;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::handoff;
	use crate::handoff::Device;
	use crate::handoff::Phone;
	use crate::partner_test::button;
	use crate::partner_test::provider_answers;
	use crate::partner_test::tester_with_height;

	const ID: &str = "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
	const SHOWN: &str = r#"{"kind":"pause","action_id":"act","title":"Fill a bag of litter"}"#;

	/// Only what is on screen can be found, so show the whole page.
	fn tester(render: impl FnMut() -> Element + 'static) -> leptoskit_testing::WidgetTester {
		tester_with_height(render, 4000.0)
	}

	fn route() -> Approve {
		Approve { request: ID.into() }
	}

	fn item(status: AgentRequestStatus, outcome: Option<AgentRequestOutcome>) -> AgentRequestView {
		let mut draft = agent_change::fixture::draft();
		draft.schedule.as_mut().unwrap().opens_at = None;
		AgentRequestView {
			id: ID.into(),
			agent_name: "Claude".into(),
			status,
			title: draft.title.clone(),
			change: Some(AgentChange::Create {
				draft,
				publish: true,
				app_name: None,
			}),
			action_id: outcome.map(|_| "act".into()),
			outcome,
			reward_ended: false,
			created_at_unix: 0,
			expires_at_unix: i64::MAX,
		}
	}

	fn waiting() -> AgentRequestView {
		item(AgentRequestStatus::Waiting, None)
	}

	/// Every future here is ready at once. One that isn't is a test failure.
	fn run<T>(future: impl Future<Output = T>) -> T {
		match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
			Poll::Ready(value) => value,
			Poll::Pending => panic!("the confirmation did not finish"),
		}
	}

	#[test]
	fn a_browser_shows_the_change_and_a_code_but_cannot_confirm() {
		let mut ui = tester(|| {
			elsewhere(
				Visit::current(&route()),
				&waiting(),
				Some("https://app.example.com"),
			)
		});
		let tree = ui.tree();
		for text in [
			"Prepared by Claude",
			"Verily hasn’t checked it.",
			"Save a new draft",
			"You lock 50 USDC in escrow",
			"Confirm on your phone",
		] {
			assert!(tree.contains(text), "{text}");
		}
		ui.find(&Finder::aria_role(
			AriaRole::Img,
			"Code that opens this request on your phone",
		))
		.unwrap();
		assert!(ui.find(&button("Confirm")).is_err());
		// Without a transport the answer never comes, so it stays pending.
		ui.tap(&button("Decline")).unwrap();
		ui.pump();
		assert!(ui.tree().contains("Declining…"));
	}

	/// A phone's browser is held either way, and a computer has no app to open.
	#[test]
	fn only_a_phones_browser_leads_to_the_app() {
		let leads = |phone: Option<Phone>| {
			let _browser = match phone {
				Some(phone) => handoff::on_phone(phone, Device::Browser),
				None => handoff::on(Device::Browser),
			};
			let mut ui = tester(|| {
				let origin = Some("https://app.example.com");
				elsewhere(Visit::current(&route()), &waiting(), origin)
			});
			[390.0, 844.0, 1200.0].map(|width| {
				ui.resize(width, 4000.0).unwrap();
				ui.pump();
				ui.find(&button("Open the Verily app")).is_ok()
			})
		};
		assert_eq!(leads(Some(Phone::Android)), [true; 3]);
		assert_eq!(leads(Some(Phone::Iphone)), [true; 3]);
		assert_eq!(leads(None), [false; 3]);
	}

	/// Opens the request's link in a browser that is signed out, and that a
	/// provider sent there if it `answers` something.
	fn visited(answers: &str) -> (leptoskit_testing::WidgetTester, crate::Shared) {
		crate::test_runtime::install();
		provider_answers(answers);
		let shared = crate::Shared::new();
		let nav = Navigation::new(route());
		crate::come_back(&shared, &nav);
		questions(&shared).set_query_data(&session(), (), None);
		let shown = shared.clone();
		(tester(move || crate::screen(&shown, &nav)), shared)
	}

	fn questions(shared: &crate::Shared) -> QueryClient {
		shared.cache.lock().unwrap().query.clone()
	}

	fn has_form(ui: &leptoskit_testing::WidgetTester) -> bool {
		ui.find(&button("Email me a code")).is_ok()
	}

	#[test]
	fn a_signed_out_visitor_learns_nothing_about_the_request() {
		assert_eq!(route().app_link(), format!("verily://approve/{ID}"));
		let asked = |shared: &crate::Shared| {
			questions(shared).query_exists(
				&query_scope::<GetAgentRequest>(),
				&Args::new(GetAgentRequest {
					request_id: ID.into(),
				}),
			)
		};
		for on_a_phone in [true, false] {
			let _browser = if on_a_phone {
				handoff::on_phone(Phone::Android, Device::Browser)
			} else {
				handoff::on(Device::Browser)
			};
			let (mut ui, shared) = visited("");
			assert_eq!(ui.find(&button("Open the Verily app")).is_ok(), on_a_phone);
			// There's no app to open on a computer, so it has the sign-in page.
			let title = Finder::text("Sign in to answer this request");
			assert_eq!(has_form(&ui), !on_a_phone);
			assert_eq!(ui.find(&title).is_ok(), !on_a_phone);
			assert_eq!(ui.semantics().matches("heading(1)").count(), 1);
			if on_a_phone {
				ui.tap(&button("Sign in here instead")).unwrap();
				ui.pump();
				assert!(has_form(&ui));
			}
			crate::test_runtime::settle();
			ui.pump();
			assert!(!asked(&shared), "on a phone: {on_a_phone}");

			// The same page asks once it knows who they are.
			let person = crate::session_tests::signed_in("00000000-0000-4000-8000-000000000001");
			questions(&shared).set_query_data(&session(), (), Some(person));
			ui.pump();
			assert!(asked(&shared), "on a phone: {on_a_phone}");
		}
	}

	#[test]
	fn a_phone_that_is_back_from_a_provider_sees_the_form_at_once() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		let says = "You already have a Verily account";
		let (mut ui, _) = visited("auth=email_in_use");
		assert!(has_form(&ui) && ui.tree().contains(says));
		assert!(ui.find(&button("Sign in here instead")).is_err());
		// The form stays when what it said goes.
		ui.enter_text(&Finder::aria_role(AriaRole::TextBox, "Email"), "r")
			.unwrap();
		ui.pump();
		assert!(has_form(&ui) && !ui.tree().contains(says));

		let (ui, _) = visited("auth=second_factor");
		ui.find(&Finder::aria_role(AriaRole::TextBox, "Authenticator code"))
			.unwrap();
		// Without anything to say, the app comes first as always.
		let (ui, _) = visited("auth=signed_in");
		ui.find(&button("Sign in here instead")).unwrap();
	}

	#[test]
	fn a_missing_request_says_so_after_one_look() {
		for (error, says) in [
			(
				FnError::Server("notFound".into()),
				"We couldn’t find this request",
			),
			(
				FnError::Invalid("invalidRequest".into()),
				"We couldn’t find this request",
			),
			(
				FnError::Server("down".into()),
				"We couldn’t open this request.",
			),
		] {
			let asked = Arc::new(AtomicUsize::new(0));
			let count = asked.clone();
			let mut ui = tester(move || {
				let (count, error) = (count.clone(), error.clone());
				let scope = QueryScope::new(move |_: Args<GetAgentRequest>| {
					count.fetch_add(1, Ordering::Relaxed);
					ready(Err(error.clone()))
				})
				.with_name("approve.test");
				load(scope, &route(), &Navigation::new(route()))
			});
			for _ in 0..3 {
				crate::test_runtime::settle();
				ui.pump();
			}
			assert!(ui.tree().contains(says), "{says}: {}", ui.tree());
			assert_eq!(asked.load(Ordering::Relaxed), 1);
		}
	}

	#[test]
	fn a_malformed_request_is_never_looked_up() {
		for request in [
			"",
			"one",
			"../settings",
			&"a".repeat(36),
			&"a".repeat(37),
			&"g".repeat(36),
			&"-".repeat(36),
			"6f9619ff-8b86-4d01-b42d-00cf4fc964f-",
			"6f9619ff8-b86-4d01-b42d-00cf4fc964ff",
			"6f9619ff-8b86-4d01-b42da00cf4fc964ff",
		] {
			let route = Approve {
				request: request.into(),
			};
			assert!(!route.valid(), "{request}");
			let nav = Navigation::new(route.clone());
			let ui = tester(move || Page(&route, &nav));
			assert!(ui.tree().contains("We couldn’t find this request"));
		}
		assert!(route().valid());
	}

	#[test]
	fn a_phone_shows_the_text_it_signs_not_the_browsers_copy() {
		let ui = tester(|| {
			let _ = remember("approve.opened", || true);
			let _ = remember("approve.text", || Text::Some(Ok(SHOWN.into())));
			on_phone(Visit::current(&route()), &waiting())
		});
		assert!(ui.tree().contains("Pause your action"));
		assert!(!ui.tree().contains("Save a new draft"));
		ui.find(&button("Confirm")).unwrap();
	}

	#[test]
	fn a_change_this_build_cannot_show_has_nothing_to_confirm() {
		for text in [
			r#"{"kind":"transfer","action_id":"act","title":"Fill a bag"}"#,
			r#"{"kind":"pause","action_id":"act","title":"Fill a bag","extra":1}"#,
			"not json",
		] {
			let ui = tester(move || {
				let _ = remember("approve.opened", || true);
				let _ = remember("approve.text", || Text::Some(Ok(text.into())));
				on_phone(Visit::current(&route()), &waiting())
			});
			assert!(ui.tree().contains("needs a newer version of Verily"));
			assert!(ui.find(&button("Confirm")).is_err(), "{text}");
			ui.find(&button("Decline")).unwrap();
		}
	}

	#[test]
	fn a_phone_confirms_dates_in_its_own_time() {
		crate::test_runtime::install();
		let _here = crate::zone::somewhere::set_zone("Africa/Lagos");
		let text = serde_json::to_string(&AgentChange::Create {
			draft: agent_change::fixture::draft(),
			publish: false,
			app_name: None,
		})
		.unwrap();
		let ui = tester(move || {
			let _ = remember("approve.opened", || true);
			let text = text.clone();
			let _ = remember("approve.text", move || Text::Some(Ok(text)));
			on_phone(Visit::current(&route()), &waiting())
		});
		for term in [
			"Opens 2030-06-01 10:00",
			"Closes 2030-06-30 18:00",
			"Payouts end 2030-07-02 00:59",
			"Times are in your time zone, Africa/Lagos.",
		] {
			ui.find(&Finder::text(term)).unwrap();
		}
		assert!(!ui.tree().contains("UTC"));
		ui.find(&button("Confirm")).unwrap();
	}

	#[test]
	fn a_published_action_says_when_it_opens() {
		for (opens, says) in [
			(
				Some("2999-06-01T09:00:00Z"),
				"People can start it from 2999-06-01 09:00 UTC.",
			),
			(Some("2020-06-01T09:00:00Z"), "Everyone can see it now."),
			(None, "Everyone can see it now."),
		] {
			let mut published = item(
				AgentRequestStatus::Confirmed,
				Some(AgentRequestOutcome::Published),
			);
			let Some(AgentChange::Create { draft, .. }) = &mut published.change else {
				unreachable!("the fixture creates an action");
			};
			draft.schedule.as_mut().unwrap().opens_at = opens.map(str::to_owned);
			let nav = Navigation::new(route());
			let ui = tester(move || answer(&route(), &nav, &published));
			assert!(ui.tree().contains(says), "{says}: {}", ui.tree());
			assert_eq!(
				ui.tree().contains("It’s live"),
				says.starts_with("Everyone")
			);
		}
	}

	#[test]
	fn a_newer_kind_of_request_asks_for_an_update_everywhere() {
		let newer = |status| AgentRequestView {
			change: None,
			..item(status, None)
		};
		let nav = Navigation::new(route());
		let router = nav.clone();
		let ui = tester(move || answer(&route(), &router, &newer(AgentRequestStatus::Confirmed)));
		assert!(ui.tree().contains("Fill a bag of litter"));
		assert!(ui.tree().contains("You confirmed this"));
		assert!(!ui.tree().contains("It’s live"));
		let ui = tester(move || {
			elsewhere(
				Visit::current(&route()),
				&newer(AgentRequestStatus::Waiting),
				Some("https://verily.fun"),
			)
		});
		assert!(ui.tree().contains("needs a newer version of Verily"));
		ui.find(&button("Decline")).unwrap();
	}

	#[test]
	fn a_link_in_capitals_opens_the_same_request() {
		let shouted = Approve {
			request: ID.to_uppercase(),
		};
		assert!(shouted.valid() && shouted != route());
		let mut ui = tester(move || {
			let scope = QueryScope::new(|_: Args<GetAgentRequest>| {
				ready(Ok(item(AgentRequestStatus::Declined, None)))
			})
			.with_name("approve.test");
			load(scope, &shouted, &Navigation::new(shouted.clone()))
		});
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.tree().contains("Fill a bag of litter"), "{}", ui.tree());
	}

	#[test]
	fn a_change_that_leaves_a_term_out_has_nothing_to_confirm() {
		let mut draft = agent_change::fixture::draft();
		// The total can't be worked out, so the page can't say it.
		draft.reward_amount = "about 2".into();
		let text = serde_json::to_string(&AgentChange::Create {
			draft,
			publish: true,
			app_name: None,
		})
		.unwrap();
		let root = Owner::new();
		let stopped = root.with(|| RwSignal::new(false));
		let mut ui = tester(move || {
			let _ = remember("approve.opened", || true);
			let text = text.clone();
			let _ = remember("approve.text", move || Text::Some(Ok(text)));
			let visit = Visit::current(&route());
			if stopped.get() {
				visit.step.set(Step::Stopped(Stop::Failed));
			}
			on_phone(visit, &waiting())
		});
		assert!(ui.tree().contains("leaves out something you need to read"));
		assert!(ui.find(&button("Confirm")).is_err());
		ui.find(&button("Decline")).unwrap();
		// Declining it can fail like any other.
		stopped.set(true);
		ui.pump();
		assert!(ui.tree().contains("That didn’t go through"));
	}

	#[test]
	fn one_tap_confirms_once_and_a_failure_says_what_to_do() {
		let taps = Arc::new(AtomicUsize::new(0));
		for (step, label, says) in [
			(Step::Ready, "Confirm", None),
			(Step::Stopped(Stop::Cancelled), "Confirm", None),
			(
				Step::Stopped(Stop::NeedsLock),
				"Confirm",
				Some("Set a screen lock on this phone"),
			),
			(
				Step::Stopped(Stop::Unsure),
				"Confirm",
				Some("We lost the connection before Verily answered."),
			),
			(Step::Confirming, "Confirming…", None),
		] {
			taps.store(0, Ordering::Relaxed);
			let count = taps.clone();
			let mut ui = tester(move || {
				let count = count.clone();
				review(
					&waiting(),
					waiting().change.as_ref().unwrap(),
					step,
					move || {
						count.fetch_add(1, Ordering::Relaxed);
					},
					|| panic!("declined instead"),
				)
			});
			let tapped = ui.tap(&button(label)).is_ok();
			assert_eq!(tapped, step != Step::Confirming, "{label}");
			assert_eq!(taps.load(Ordering::Relaxed), usize::from(tapped));
			if let Some(says) = says {
				assert!(ui.tree().contains(says), "{step:?}");
			} else if let Step::Stopped(stop) = step {
				assert_eq!(stop.words(&L10n::new(&[])), None);
			}
		}
	}

	fn fresh(change_json: &str) -> Result<AgentConfirmation, FnError> {
		Ok(AgentConfirmation {
			request_id: ID.into(),
			challenge: "challenge".into(),
			change_json: change_json.into(),
		})
	}

	fn approval() -> PhoneApproval {
		PhoneApproval::Ios {
			key_id: "key".into(),
			assertion: "assertion".into(),
		}
	}

	#[test]
	fn nothing_is_signed_unless_it_is_the_text_that_was_shown() {
		let swapped = SHOWN.replace("pause", "resume");
		for (begin, expected) in [
			(fresh(&swapped), Stop::Changed),
			// The same change spelled differently is still not what was shown.
			(fresh(&format!("{SHOWN} ")), Stop::Changed),
			(Err(FnError::Network("offline".into())), Stop::Failed),
			(Err(FnError::Server("requestClosed".into())), Stop::Closed),
		] {
			let result = run(sign_and_send(
				SHOWN,
				|| true,
				ready(begin),
				async |_: &AgentConfirmation| panic!("asked to sign"),
				async |_| panic!("sent"),
			));
			assert_eq!(result, Err(expected));
		}
	}

	#[test]
	fn leaving_the_page_takes_the_tap_back() {
		// Gone before the prompt, then gone while the prompt was up.
		for (checks, prompts) in [(0, 0), (1, 1)] {
			let left = Cell::new(checks);
			let prompted = Cell::new(0);
			let result = run(sign_and_send(
				SHOWN,
				|| {
					let open = left.get() > 0;
					left.set(left.get() - i32::from(open));
					open
				},
				ready(fresh(SHOWN)),
				async |_: &AgentConfirmation| {
					prompted.set(prompted.get() + 1);
					Ok(approval())
				},
				async |_| panic!("sent"),
			));
			assert_eq!(result, Err(Stop::Cancelled));
			assert_eq!(prompted.get(), prompts);
		}
	}

	#[test]
	fn a_refused_prompt_sends_nothing() {
		for (fault, expected) in [
			(ApprovalFault::Cancelled, Stop::Cancelled),
			(ApprovalFault::NoScreenLock, Stop::NeedsLock),
			(ApprovalFault::Unsupported, Stop::Unsupported),
			(ApprovalFault::Failed, Stop::Failed),
		] {
			let result = run(sign_and_send(
				SHOWN,
				|| true,
				ready(fresh(SHOWN)),
				async |_: &AgentConfirmation| Err(fault),
				async |_| panic!("sent"),
			));
			assert_eq!(result, Err(expected));
		}
	}

	#[test]
	fn the_signed_answer_goes_out_once_with_its_own_challenge() {
		let sent = RefCell::new(Vec::new());
		let done = item(
			AgentRequestStatus::Confirmed,
			Some(AgentRequestOutcome::Paused),
		);
		let result = run(sign_and_send(
			SHOWN,
			|| true,
			ready(fresh(SHOWN)),
			async |confirmation: &AgentConfirmation| {
				assert_eq!(confirmation.change_json, SHOWN);
				Ok(approval())
			},
			async |signed| {
				sent.borrow_mut().push(signed);
				Ok(done.clone())
			},
		));
		assert_eq!(result.as_ref(), Ok(&done));
		let sent = sent.into_inner();
		assert_eq!(sent.len(), 1);
		assert_eq!(sent[0].request_id, ID);
		assert_eq!(sent[0].challenge, "challenge");
		assert_eq!(sent[0].approval, approval());
	}

	/// A session where the person opened the draft `act` in the editor and typed.
	struct Typed {
		ui: leptoskit_testing::WidgetTester,
		shown: RwSignal<AgentRequestView>,
		visit: Visit,
		store: crate::state::Store,
		_root: Owner,
	}

	fn draft_key() -> Args<GetDraft> {
		Args::new(GetDraft {
			action_id: "act".into(),
		})
	}

	impl Typed {
		/// Then opened this request, which is still `status`.
		fn new(change: &AgentChange, status: AgentRequestStatus) -> Self {
			let root = Owner::new();
			let shown = root.with(|| {
				RwSignal::new(AgentRequestView {
					change: Some(change.clone()),
					..item(status, None)
				})
			});
			let opened = Arc::new(Mutex::new(None));
			let session = opened.clone();
			let nav = Navigation::new(route());
			let ui = tester(move || {
				let visit = Visit::current(&route());
				session.lock().unwrap().get_or_insert_with(|| {
					let store = use_context::<Session>().unwrap().0;
					store.signal("editor.act.saved", || Some("act".to_owned()));
					store.signal("editor.act.title", || "Old words".to_owned());
					visit.client.set_query_data(
						&query_scope::<GetDraft>(),
						draft_key(),
						agent_change::fixture::draft(),
					);
					(visit, store)
				});
				answer(&route(), &nav, &shown.get())
			});
			let (visit, store) = opened.lock().unwrap().take().unwrap();
			Self {
				ui,
				shown,
				visit,
				store,
				_root: root,
			}
		}

		/// Whether the editor would still show what it held before.
		fn keeps_the_form(&self) -> bool {
			let form = self.store.signal("editor.act.title", String::new);
			let kept = form.get_untracked() == "Old words";
			let cached = self
				.visit
				.client
				.get_query_data(&query_scope::<GetDraft>(), &draft_key());
			assert_eq!(kept, cached.is_some());
			kept
		}
	}

	fn edit() -> AgentChange {
		AgentChange::Edit {
			action_id: "act".into(),
			revision: 2,
			current_title: Some("Old words".into()),
			draft: agent_change::fixture::draft(),
			publish: false,
			app_name: None,
		}
	}

	#[test]
	fn only_a_confirmed_edit_empties_the_editor() {
		use AgentRequestStatus::*;
		let pause = AgentChange::from_json(SHOWN).unwrap();
		for (change, first, last, keeps) in [
			(edit(), Waiting, Confirmed, false),
			(edit(), Waiting, Declined, true),
			// The server changed nothing, so the person's own words stay.
			(edit(), Waiting, Outdated, true),
			(edit(), Waiting, Withdrawn, true),
			// An old request, opened again after the person typed more.
			(edit(), Confirmed, Confirmed, true),
			(pause.clone(), Waiting, Confirmed, true),
		] {
			// A browser notices what the phone decided.
			let mut typed = Typed::new(&change, first);
			typed.shown.update(|item| item.status = last);
			typed.ui.pump();
			crate::test_runtime::settle();
			assert_eq!(typed.keeps_the_form(), keeps, "{first:?} to {last:?}");

			if first == Waiting {
				// The phone hears it itself, even after the person has left.
				let typed = Typed::new(&change, first);
				typed.visit.active.set(false);
				run(typed.visit.finish(Ok(AgentRequestView {
					change: Some(change.clone()),
					..item(last, None)
				})));
				assert_eq!(typed.keeps_the_form(), keeps, "{last:?} on the phone");
			}
		}
	}

	#[test]
	fn a_lost_answer_is_looked_up_before_anything_is_dropped() {
		use AgentRequestStatus::*;
		for status in [Confirmed, Declined, Outdated, Expired] {
			let found = run(look_again(ready(Ok(item(status, None)))));
			assert_eq!(found.map(|view| view.status), Ok(status));
		}
		for unknown in [Ok(waiting()), Err(FnError::Network("offline".into()))] {
			assert_eq!(run(look_again(ready(unknown))), Err(Stop::Unsure));
		}
	}

	#[test]
	fn a_lost_answer_to_a_decline_is_not_a_failure() {
		for (error, stop) in [
			(FnError::Network("reset".into()), Stop::Unsure),
			(FnError::Decode("cut off".into()), Stop::Unsure),
			(FnError::Server("requestClosed".into()), Stop::Closed),
			(FnError::Server("down".into()), Stop::Failed),
		] {
			assert_eq!(Stop::after_declining(&error), stop, "{error:?}");
		}
	}

	#[test]
	fn a_lost_answer_never_claims_that_nothing_changed() {
		let l10n = L10n::new(&[]);
		for (error, stop) in [
			(FnError::Network("reset".into()), Stop::Unsure),
			(FnError::Decode("cut off".into()), Stop::Unsure),
			(
				FnError::Invalid("phoneNotConfirmed".into()),
				Stop::PhoneRefused,
			),
			(
				FnError::Server("phoneCheckUnavailable".into()),
				Stop::CheckDown,
			),
			(FnError::Invalid("challengeExpired".into()), Stop::Failed),
			(FnError::Invalid("requestExpired".into()), Stop::Closed),
			(FnError::Server("rewardExpired".into()), Stop::Refused),
		] {
			let result = run(sign_and_send(
				SHOWN,
				|| true,
				ready(fresh(SHOWN)),
				async |_: &AgentConfirmation| Ok(approval()),
				async |_| Err(error.clone()),
			));
			assert_eq!(result, Err(stop), "{error:?}");
			let words = stop.words(&l10n).unwrap_or_default();
			assert!(!words.contains(error.message()), "{words}");
			assert!(stop != Stop::Unsure || !words.contains("nothing changed"));
		}
	}

	#[test]
	fn a_closed_request_says_what_happened_and_offers_the_next_step() {
		use AgentRequestOutcome::*;
		use AgentRequestStatus::*;
		for (status, outcome, says, next, to) in [
			(
				Confirmed,
				Some(Saved),
				"Saved as a draft",
				Some("Open the draft"),
				"/actions/act/edit",
			),
			(
				Confirmed,
				Some(NeedsFunding),
				"open the draft in a browser that has a Solana wallet",
				Some("Open the draft"),
				"/actions/act/edit",
			),
			(
				Confirmed,
				Some(Published),
				"It’s live",
				Some("See the action"),
				"/actions/act",
			),
			(
				Confirmed,
				Some(Paused),
				"Nobody can start it",
				Some("See the action"),
				"/actions/act",
			),
			(Declined, None, "You declined this", None, ""),
			(Withdrawn, None, "Your agent took this back", None, ""),
			(
				Outdated,
				None,
				"Ask your agent to look at the action again",
				None,
				"",
			),
			(
				Expired,
				None,
				"Ask your agent to prepare it again",
				None,
				"",
			),
		] {
			let nav = Navigation::new(route());
			let router = nav.clone();
			let mut ui = tester(move || answer(&route(), &router, &item(status, outcome)));
			assert!(ui.tree().contains(says), "{says}: {}", ui.tree());
			for absent in ["Confirm", "Decline"] {
				assert!(ui.find(&button(absent)).is_err());
			}
			if let Some(next) = next {
				ui.tap(&button(next)).unwrap();
				assert_eq!(nav.current(), crate::initial_route(to));
			}
		}
	}

	#[test]
	fn a_reward_that_ended_first_leads_to_the_draft() {
		let nav = Navigation::new(route());
		let router = nav.clone();
		let mut ui = tester(move || {
			let ended = AgentRequestView {
				action_id: Some("act".into()),
				reward_ended: true,
				..item(AgentRequestStatus::Outdated, None)
			};
			answer(&route(), &router, &ended)
		});
		let tree = ui.tree();
		assert!(tree.contains("The reward has ended"));
		assert!(tree.contains("to publish it yourself without the reward"));
		assert!(!tree.contains("your agent to"), "it would be refused");
		ui.tap(&button("Open the draft")).unwrap();
		assert_eq!(nav.current(), crate::initial_route("/actions/act/edit"));
	}

	#[test]
	fn a_phone_that_can_open_a_wallet_goes_on_to_fund() {
		let nav = Navigation::new(route());
		let router = nav.clone();
		let mut ui = tester(move || {
			let status = AgentRequestStatus::Confirmed;
			let funding = item(status, Some(AgentRequestOutcome::NeedsFunding));
			closed(&router, &funding, status, true)
		});
		assert!(
			!ui.tree()
				.contains("open the draft in a browser that has a Solana wallet")
		);
		ui.tap(&button("Fund the reward")).unwrap();
		assert_eq!(nav.current(), crate::initial_route("/actions/act/edit"));
	}

	#[test]
	fn time_running_out_closes_an_open_page() {
		let nav = Navigation::new(route());
		let ui = tester(move || {
			let mut old = waiting();
			old.expires_at_unix = 1;
			answer(&route(), &nav, &old)
		});
		assert!(ui.tree().contains("This request has expired"));
		assert!(ui.find(&button("Decline")).is_err());
	}
}
