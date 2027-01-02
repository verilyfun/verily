//! Verily's screens.
//!
//! The shell mounts [`App`] and nothing else from this crate. Screens are
//! files under `src/routes/`, laid out by the file router: the root stack in
//! `_layout.rs`, the tab bar in `(tabs)/_layout.rs`, and one file per page.
//! [`routes::Route`] parses their paths, which match the old app's links.
//! Copy comes from `l10n/en.arb`. Colours and the Skribble pen come from
//! [`theme`], which draws with the ink in `verily_ink`.

mod agent_change;
mod agents;
mod appeal_proof;
mod attempt;
mod availability;
mod camera;
mod chrome;
mod creator_name;
mod editor;
mod emails;
mod escrow;
mod external;
mod follow;
mod handoff;
mod host;
#[allow(dead_code)]
mod l10n;
#[allow(dead_code)]
mod live;
mod location;
mod measured;
mod moderation;
mod partner_return;
#[cfg(test)]
mod partner_test;
#[cfg(any(test, feature = "android", feature = "ios"))]
mod phone_links;
mod proof_media;
// The generated module publishes `axum_route_list`, which this app does not
// call, and each path is built with `.into()` the router generator emits.
#[allow(dead_code, clippy::useless_conversion)]
mod routes;
mod safety;
mod scroll;
mod sending;
mod sign_in;
mod state;
mod step;
mod street_map;
#[cfg(test)]
mod test_runtime;
mod wallet;
mod wallet_card;
mod wallet_choice;
mod written;
mod zone;

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

pub mod model;
pub mod movement;
pub mod ops;
pub mod theme;

pub use routes::Action;
pub use routes::AppDetail;
pub use routes::Approve;
pub use routes::Capture;
pub use routes::Consent;
pub use routes::CopyAction;
pub use routes::EditAction;
pub use routes::Link;
pub use routes::Navigation;
pub use routes::NewAction;
pub use routes::Route;
pub use routes::SignIn;
pub use routes::VerifyRequest;

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::{Get, RwSignal, Set};
use leptoskit::reactive::ImmediateEffect;

/// What every screen reads: one query cache, the messages, and the state
/// that outlives a rebuild. Create it once where the app starts; [`screen`]
/// provides it to each rebuild, so a rebuild never drops the cache.
#[derive(Clone)]
pub struct Shared {
	cache: Arc<Mutex<SessionCache>>,
	l10n: l10n::L10n,
}

/// Queries and form values belong to one session. Replacing the whole cache
/// also isolates late answers and callbacks from the previous session.
struct SessionCache {
	identity: Option<String>,
	query: leptoskit::query::QueryClient,
	state: state::Store,
	places: scroll::Places,
	visit: Option<PartnerVisit>,
}

// The observer must outlive a redraw, but never its session. A system Back
// followed by the same URL can happen before the next frame is rendered.
struct PartnerVisit {
	route: Route,
	state: state::Store,
	active: RwSignal<bool>,
}

const VISIT_ACTIVE: &str = "partner.active";

fn partner_visit_active() -> RwSignal<bool> {
	state::remember(VISIT_ACTIVE, || true)
}

impl PartnerVisit {
	fn new(navigation: &Navigation, route: Route) -> Self {
		let state = state::Store::default();
		let active = state.signal(VISIT_ACTIVE, || true);
		let nav = navigation.clone();
		let expected = route.clone();
		let _observer = state.signal("partner.observer", || {
			ImmediateEffect::new(move || {
				if nav.current() != expected {
					active.set(false);
				}
			})
		});
		Self {
			route,
			state,
			active,
		}
	}
}

impl SessionCache {
	fn new() -> Self {
		let query = leptoskit::query::QueryClient::new().with_defaults(
			leptoskit::query::QueryDefaults::new()
				.with_stale_time(std::time::Duration::from_secs(30))
				.with_retry_on_mount(false),
		);
		Self {
			identity: None,
			query,
			state: state::Store::default(),
			places: scroll::Places::default(),
			visit: None,
		}
	}
}

impl Shared {
	/// Starts an empty cache with English messages.
	#[must_use]
	pub fn new() -> Self {
		Self {
			cache: Arc::new(Mutex::new(SessionCache::new())),
			l10n: l10n::L10n::new(&[]),
		}
	}

	/// Makes the cache and messages available to every component below.
	pub fn provide(&self) {
		let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
		cache.query.provide();
		self.l10n.provide();
		leptoskit::reactive::provide_context(state::Session(cache.state.clone()));
		leptoskit::reactive::provide_context(cache.state.clone());
		leptoskit::reactive::provide_context(cache.places.clone());
		follow::request(&cache.state);
	}

	fn synchronize_session(&self, session: Option<leptoskit::auth::PublicSession>) {
		let identity = session.as_ref().map(|session| session.id.to_string());
		let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
		if cache.identity != identity {
			cache
				.query
				.cancel_queries(leptoskit::query::QueryFilter::all());
			*cache = SessionCache::new();
			cache.identity = identity;
			cache
				.query
				.set_query_data(&leptoskit::auth::client::session(), (), session);
		}
		drop(cache);
		self.provide();
		// Subscribe to the replacement's session query as well. Its next
		// sign-out or expiry must rebuild the gate, too.
		let _ = leptoskit::auth::client::use_auth().data();
	}
}

impl Default for Shared {
	fn default() -> Self {
		Self::new()
	}
}

/// The screen for the current route. Hosts call this from the closure that
/// rebuilds the screen, so every signal it reads, the route included, is
/// tracked there; the browser and the native runtime rebuild it when one
/// changes.
#[must_use]
pub fn screen(shared: &Shared, navigation: &Navigation) -> Element {
	shared.provide();
	if signs_in_for_an_agent(&navigation.current()) {
		return route(shared, navigation);
	}
	gate(shared, navigation, leptoskit::auth::client::use_auth())
}

/// Whether the IdP's sign-in screen shows. It owns the session transition
/// through the final redirect, including reauthentication, how a provider's
/// sign-in ended, and its second step.
fn signs_in_for_an_agent(route: &Route) -> bool {
	cfg!(feature = "web")
		&& matches!(route, Route::SignIn(page) if page.authorize_target().is_some())
}

/// Takes in how signing in with a provider ended, once, as the page arrives.
#[cfg(any(test, feature = "web"))]
fn come_back(shared: &Shared, navigation: &Navigation) {
	if signs_in_for_an_agent(&navigation.current()) {
		return;
	}
	let session = {
		let cache = shared.cache.lock().unwrap_or_else(PoisonError::into_inner);
		cache.state.clone()
	};
	sign_in::come_back(&session, navigation);
}

/// Every screen is someone's: their attempts, drafts, and payouts. Until the
/// session query says who, nothing below asks the server anything.
fn gate(
	shared: &Shared,
	navigation: &Navigation,
	session: leptoskit::query::QueryHandle<
		Option<leptoskit::auth::PublicSession>,
		leptoskit::auth::ErrorResponse,
	>,
) -> Element {
	let current_route = navigation.current();
	let public = match current_route {
		Route::Index | Route::Consent(_) => true,
		// A phone's camera opens an agent's code in the browser. That page
		// offers the app before it asks anyone to sign in.
		Route::Approve(_) => handoff::in_a_phones_browser(),
		_ => false,
	};
	let stranger = || {
		// The welcome page has no place for what a provider left to say.
		if current_route == Route::Index && sign_in::has_news() {
			navigation.replace(SignIn::default());
		} else if public {
			return route(shared, navigation);
		}
		sign_in::page(navigation)
	};
	match session.data() {
		Some(current) => {
			let signed_in = current.is_some();
			shared.synchronize_session(current);
			if signed_in {
				// The front door is for people who aren't in yet.
				if matches!(current_route, Route::SignIn(_) | Route::Index) {
					navigation.replace(Route::Do);
				}
				route(shared, navigation)
			} else {
				stranger()
			}
		}
		None => match session.error() {
			None => sign_in::checking(),
			// The device may well be signed in, so don't greet a stranger. Only
			// the consent page says itself that it got no answer.
			Some(error)
				if sign_in::is_unanswered(&error)
					&& !matches!(current_route, Route::Consent(_)) =>
			{
				sign_in::unreachable(move || {
					// The fetch runs without its handle, and the answer rebuilds
					// this screen.
					drop(session.refetch());
				})
			}
			Some(_) => {
				shared.synchronize_session(None);
				stranger()
			}
		},
	}
}

/// The current route's screen without the sign-in gate, for tests and
/// previews. It shows nothing private by itself: every operation a screen
/// calls runs as the signed-in person, and the server refuses it otherwise.
#[must_use]
pub fn route(shared: &Shared, navigation: &Navigation) -> Element {
	shared.provide();
	let route = navigation.current();
	routes::r::request::track(&route);
	// Consent and one-time credentials live only for this visit. Leaving
	// invalidates pending callbacks even if the same URL is opened again.
	{
		let mut cache = shared.cache.lock().unwrap_or_else(PoisonError::into_inner);
		cache.places.show(&route);
		if matches!(
			route,
			Route::Link(_)
				| Route::VerifyRequest(_)
				| Route::Approve(_)
				| Route::Apps
				| Route::AppDetail(_)
		) {
			if cache
				.visit
				.as_ref()
				.is_none_or(|visit| visit.route != route || !visit.active.get())
			{
				cache.visit = Some(PartnerVisit::new(navigation, route));
			}
			if let Some(visit) = &cache.visit {
				leptoskit::reactive::provide_context(visit.state.clone());
			}
		} else {
			cache.visit = None;
		}
	}
	navigation.render()
}

/// Points sign-in, and the operations that run as the signed-in person, at
/// the server: the page's own origin in the browser, and in a native app the
/// origin `VERILY_API_ORIGIN` named at build time. A native build without one
/// says sign-in isn't available.
pub fn connect() {
	let config = leptoskit::auth::client::ClientConfig::new();
	let config = match native_origin() {
		Some(origin) => config.origin(origin),
		None => config,
	};
	leptoskit::auth::client::configure(config);
}

/// The server a native build talks to, if any.
///
/// There is no local fallback: the CLI compiles the app's Wasm guest with
/// optimizations and without debug assertions even inside a debug host, so
/// nothing here could tell a development build from a release.
#[must_use]
pub fn native_origin() -> Option<&'static str> {
	if cfg!(feature = "native") {
		option_env!("VERILY_API_ORIGIN")
	} else {
		None
	}
}

/// The root a test or a single render mounts, inside a reactive owner:
/// fresh [`Shared`] state and the current route's screen.
///
/// Native is Android first; the same tree is the web target. Live capture
/// calls the shell plugins and does not offer a gallery.
#[component]
pub fn App(navigation: Navigation) -> Element {
	screen(&Shared::new(), &navigation)
}

/// The route a path on this site opens: the front door at the root, and the
/// not-found page for a path no page claims.
#[must_use]
pub fn initial_route(path: &str) -> Route {
	use leptoskit_router::Routable as _;

	Route::parse(path).unwrap_or(Route::Index)
}

/// The browser and server adapter: the same [`App`], with the route the
/// address bar names. The server passes the request's `path`; the browser
/// reads its own location and keeps history in step.
#[cfg(feature = "web")]
pub fn web_app(path: &str) -> impl Fn() -> Element + Send + Sync + 'static {
	#[cfg(target_arch = "wasm32")]
	let navigation = {
		let _ = path;
		zone::watch();
		Navigation::from_browser().unwrap_or_else(|_| Navigation::new(Route::Index))
	};
	#[cfg(not(target_arch = "wasm32"))]
	let navigation = Navigation::new(initial_route(path));
	connect();
	let shared = Shared::new();
	come_back(&shared, &navigation);
	move || screen(&shared, &navigation)
}

/// Hydrates the server's markup when the document's hydration script calls it.
#[cfg(all(target_arch = "wasm32", feature = "hydrate"))]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
	#[cfg(feature = "devtools")]
	leptoskit::devtools::install(env!("CARGO_PKG_NAME"));
	leptoskit::web::hydrate_element_body(web_app("/")).forget();
}

/// Mounts the client-rendered app when the browser loads its Wasm module.
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "hydrate")))]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
	#[cfg(feature = "devtools")]
	leptoskit::devtools::install(env!("CARGO_PKG_NAME"));
	leptoskit::web::mount_element_to_body(web_app("/")).forget();
}

/// Mounts the same app in the native Wasm runtime.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_main() {
	let navigation = Navigation::new(Route::Index);
	navigation.bind_system_back();
	let configure = std::sync::Once::new();
	let shared = Shared::new();
	let router = navigation.clone();
	leptoskit::guest::mount(move || {
		// With an origin, connect starts the RPC client on the executor
		// installed by mount. Configure it once, before the first query.
		configure.call_once(connect);
		screen(&shared, &router)
	});
	#[cfg(any(feature = "android", feature = "ios"))]
	phone_links::listen(navigation);
	zone::watch();
	// Mount queues the session query. Start it so the first plugin request
	// can reach the host, which only polls us after a reply.
	run_tasks();
}

/// Runs the tasks that wait, and the ones that a screen queues as it opens.
///
/// `guest::poll` in LeptosKit 0.5.1 ran the tasks first and built the view
/// last. A query that the new view started then waited for the next reply or
/// touch, so a screen that a reply opened kept loading for up to 23 seconds.
/// Since 0.5.2 one call runs those tasks too (leptoskit/leptoskit#1572). The
/// rounds can go once a phone has shown that.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
fn run_tasks() {
	/// Each round starts what the one before it queued. A round without
	/// tasks costs next to nothing.
	const ROUNDS: usize = 4;
	for _ in 0..ROUNDS {
		leptoskit::guest::poll();
	}
}

/// Android system Back and similar host signals: 1 when the router popped a
/// route, 0 when the host should leave the app.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_system_back() -> i32 {
	match leptoskit_router::dispatch_system_back() {
		leptoskit_router::SystemBack::Consumed => {
			run_tasks();
			1
		}
		leptoskit_router::SystemBack::Propagate => 0,
	}
}

/// Runs the handlers and starts any queries or mutations they queued.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_event(node: i64, kind: i32, ptr: i32, len: i32) -> i32 {
	let handled = leptoskit::guest::dispatch(node, kind, ptr, len);
	run_tasks();
	handled
}

/// Settles the values application state bound, after a turn.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_flush() {
	leptoskit::guest::flush();
}

/// Runs tasks the runtime queued, then settles what they wrote. The host
/// calls this after a plugin reply.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_poll() {
	run_tasks();
}

/// Allocates the native runtime's event payload buffer.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_alloc(len: i32) -> i32 {
	leptoskit::guest::alloc(len)
}

/// Reports the native UI bridge ABI this app implements.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
#[unsafe(no_mangle)]
pub extern "C" fn leptoskit_abi_version() -> i32 {
	leptoskit::guest::ABI_VERSION as i32
}

#[cfg(test)]
mod session_tests {
	use leptoskit::auth::PublicSession;
	use leptoskit::auth::client::session;
	use leptoskit::native::Role;
	use leptoskit::prelude::Get;
	use leptoskit::prelude::Set;
	use leptoskit::query::QueryScope;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;

	const APPROVE: &str = "/approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff";

	pub(crate) fn signed_in(id: &str) -> PublicSession {
		serde_json::from_value(serde_json::json!({
			"id": id,
			"account_id": id,
			"aal": "aal1",
			"authenticated_at": "2026-11-10T00:00:00Z",
			"mfa_at": null,
			"last_seen_at": "2026-11-10T00:00:00Z",
			"idle_expires_at": "2026-12-10T00:00:00Z",
			"expires_at": "2026-12-10T00:00:00Z",
			"device": "Test browser",
			"revoked_at": null,
			"created_at": "2026-11-10T00:00:00Z"
		}))
		.expect("public session")
	}

	#[cfg(feature = "web")]
	#[test]
	fn someone_signed_in_only_sees_the_sign_in_page_for_an_authorization() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			for (path, stay) in [
				("/", false),
				("/sign-in", false),
				("/sign-in?return_to=//example.org", false),
				(
					"/sign-in?return_to=%2Foauth%2Fauthorize%3Fclient_id%3Dagent",
					true,
				),
			] {
				let shared = Shared::new();
				let navigation = Navigation::new(initial_route(path));
				shared.cache.lock().unwrap().query.set_query_data(
					&session(),
					(),
					Some(signed_in("00000000-0000-4000-8000-000000000001")),
				);
				let _ = screen(&shared, &navigation);
				let expected = if stay { initial_route(path) } else { Route::Do };
				assert_eq!(navigation.current(), expected);
			}
		});
	}

	#[cfg(feature = "web")]
	#[test]
	fn a_signed_out_consent_page_never_requests_private_details() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = Shared::new();
			let navigation = Navigation::new(initial_route("/consent?request=opaque"));
			let client = shared.cache.lock().unwrap().query.clone();
			client.set_query_data(&session(), (), None);
			let _ = screen(&shared, &navigation);
			assert!(!client.query_exists(&leptoskit::idp::client::consent(), &"opaque".to_owned()));
		});
	}

	#[test]
	fn a_build_without_sign_in_opens_the_welcome_page_but_keeps_actions_private() {
		use leptoskit::query::RetryPolicy;

		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = Shared::new();
			// The test host has no auth transport. Surface its error without
			// waiting for the client's retry timers.
			let query = shared.cache.lock().unwrap().query.clone();
			query.set_defaults(query.defaults().with_retry(RetryPolicy::Never));
			let navigation = Navigation::new(Route::Index);
			let mut tester =
				WidgetTester::new(move || screen(&shared, &navigation), 390.0, 844.0).unwrap();
			assert!(tester.tree().contains("Checking who you are…"));

			crate::test_runtime::settle();
			tester.pump();
			assert!(query.get_query_state(&session(), &()).unwrap().is_error());
			tester
				.tap(&Finder::aria_role(Role::Button, "Get started"))
				.unwrap();
			tester
				.find(&Finder::aria_role(Role::TextBox, "Email"))
				.unwrap();
		});
	}

	/// Opens the app at `path` on a server that answers the first question
	/// about the session with `code`, and names the person after that.
	fn opened_with(path: &str, code: &str) -> (WidgetTester, Navigation) {
		use std::sync::atomic::AtomicBool;
		use std::sync::atomic::Ordering;

		use leptoskit::auth::ErrorResponse;
		use leptoskit::query::RetryPolicy;
		use leptoskit::query::use_query;

		let shared = Shared::new();
		let query = shared.cache.lock().unwrap().query.clone();
		query.set_defaults(query.defaults().with_retry(RetryPolicy::Never));
		let error = ErrorResponse {
			error: code.to_owned(),
			message: "502 Bad Gateway".to_owned(),
			retry_after: None,
		};
		let asked = Arc::new(AtomicBool::new(false));
		let server = QueryScope::new(move |()| {
			std::future::ready(if asked.swap(true, Ordering::SeqCst) {
				Ok(Some(signed_in("00000000-0000-4000-8000-000000000001")))
			} else {
				Err(error.clone())
			})
		})
		.with_name("test.session");
		let navigation = Navigation::new(initial_route(path));
		come_back(&shared, &navigation);
		let shown = navigation.clone();
		let mut tester = WidgetTester::new(
			move || {
				shared.provide();
				gate(&shared, &shown, use_query(server.clone(), || ()))
			},
			390.0,
			844.0,
		)
		.unwrap();
		assert!(tester.tree().contains("Checking who you are…"));
		crate::test_runtime::settle();
		tester.pump();
		(tester, navigation)
	}

	#[test]
	fn a_server_that_does_not_answer_signs_nobody_out() {
		for code in [
			"network",
			"server",
			"storage",
			"rate_limited",
			"bad_gateway",
		] {
			for (path, on_a_phone) in [
				("/", false),
				("/create", false),
				("/sign-in", false),
				(APPROVE, false),
				(APPROVE, true),
			] {
				crate::test_runtime::install();
				let _browser = if on_a_phone {
					handoff::on_phone(handoff::Phone::Android, handoff::Device::Browser)
				} else {
					handoff::on(handoff::Device::Browser)
				};
				crate::partner_test::provider_answers("auth=error&auth_error=cancelled");
				Owner::new().with(|| {
					let (mut tester, navigation) = opened_with(path, code);
					let shown = tester.tree();
					assert!(shown.contains("We couldn't reach Verily"), "{code} {path}");
					for wrong in ["Get started", "Email", "502", "Confirm it", "not signed in"] {
						assert!(!shown.contains(wrong), "{code} {path} {wrong}");
					}
					assert_eq!(navigation.current(), initial_route(path));

					// The same screen then opens for the person who was signed
					// in all along.
					tester
						.tap(&Finder::aria_role(Role::Button, "Try again"))
						.unwrap();
					assert!(tester.tree().contains("Checking who you are…"));
					for _ in 0..3 {
						crate::test_runtime::settle();
						tester.pump();
					}
					let shown = tester.tree();
					assert!(!shown.contains("We couldn't reach Verily"));
					assert!(!shown.contains("Checking who you are…"));
					let opened = match path {
						"/create" | APPROVE => initial_route(path),
						_ => Route::Do,
					};
					assert_eq!(navigation.current(), opened, "{code} {path}");
				});
			}
		}
	}

	#[test]
	fn someone_the_server_signed_out_can_sign_in() {
		for code in ["signed_out", "disabled", "locked", "config", "unsupported"] {
			crate::test_runtime::install();
			Owner::new().with(|| {
				let (tester, _) = opened_with("/create", code);
				tester
					.find(&Finder::aria_role(Role::TextBox, "Email"))
					.unwrap();
			});
		}
	}

	/// The server links a wallet to whoever is signed in. So Alice's would get what
	/// Bob earns, if her wallet answers once he's there.
	#[test]
	fn a_link_ends_with_the_session_it_was_asked_in() {
		use std::time::Duration;

		use crate::partner_test::button;
		use crate::test_runtime::advance;
		use crate::wallet::browser::test_page::TestWallet;
		use crate::wallet::browser::test_page::arrive;
		use crate::wallet::browser::test_page::asked;

		// Her wallet takes 20 seconds for each answer, and the server takes one.
		for (after, last) in [
			(Duration::from_secs(10), "connect"),
			(Duration::from_millis(20_500), "challenge"),
			(Duration::from_secs(30), "sign"),
		] {
			for next in [
				None,
				Some(signed_in("00000000-0000-4000-8000-00000000000b")),
			] {
				crate::test_runtime::set_clock(1_800_000_000_000);
				let _browser = handoff::on(handoff::Device::Browser);
				let shared = Shared::new();
				let sessions = shared.clone();
				let now = move |person: Option<PublicSession>| {
					let client = sessions.cache.lock().unwrap().query.clone();
					client.set_query_data(&session(), (), person);
				};
				now(Some(signed_in("00000000-0000-4000-8000-00000000000a")));
				let navigation = Navigation::new(Route::Me);
				let owner = Owner::new();
				let draw = move || {
					owner.cleanup();
					owner.with(|| screen(&shared, &navigation))
				};
				let mut ui = WidgetTester::new(draw, 390.0, 3000.0).unwrap();
				arrive(TestWallet {
					takes: Duration::from_secs(20),
					..TestWallet::named("Phantom")
				});
				ui.pump();
				ui.tap(&button("Link a wallet")).unwrap();
				advance(after);
				ui.pump();
				ui.find(&button("Waiting for your wallet…")).unwrap();

				now(None);
				ui.pump();
				ui.find(&Finder::aria_role(Role::TextBox, "Email")).unwrap();
				let bob = next.is_some();
				if bob {
					now(next);
					ui.pump();
					ui.find(&button("Link a wallet")).unwrap();
				}
				advance(Duration::from_mins(5));
				ui.pump();
				let asked = asked();
				assert!(asked.last().unwrap().starts_with(last), "{last}: {asked:?}");
				if bob {
					// Nothing of hers is left in his card.
					ui.find(&button("Link a wallet")).unwrap();
					ui.find(&Finder::text("Link a wallet to get paid")).unwrap();
					assert!(!ui.tree().contains("We couldn't link your wallet"));
				}
				crate::wallet::browser::test_page::leave("Phantom");
			}
		}
	}

	/// The same for a transaction, on the page that asks for one.
	#[test]
	fn a_payment_ends_with_the_session_it_was_asked_in() {
		use std::time::Duration;

		use leptoskit::remember::ScreenState;

		use crate::model::DraftInput;
		use crate::model::DraftSchedule;
		use crate::model::ProofKind;
		use crate::model::ProofRule;
		use crate::ops::GetDraft;
		use crate::partner_test::button;
		use crate::state::query_scope;
		use crate::test_runtime::advance;
		use crate::wallet::browser::test_page::TestWallet;
		use crate::wallet::browser::test_page::arrive;
		use crate::wallet::browser::test_page::asked;
		use crate::wallet::browser::test_page::leave;

		let action_id = || "river".to_owned();
		let pages: [(&str, &[&str]); 1] = [("/actions/river/edit", &["Fund reward"])];
		// Her wallet takes 20 seconds for each answer, and the server takes one.
		for (after, last) in [
			(Duration::from_secs(10), "connect"),
			(Duration::from_millis(20_500), "prepare"),
			(Duration::from_secs(30), "send"),
		] {
			for (path, presses) in pages {
				for bob in [false, true] {
					crate::test_runtime::set_clock(1_800_000_000_000);
					let _browser = handoff::on(handoff::Device::Browser);
					let shared = Shared::new();
					let sessions = shared.clone();
					let now = move |person: Option<PublicSession>| {
						let client = sessions.cache.lock().unwrap().query.clone();
						client.set_query_data(&session(), (), person);
					};
					now(Some(signed_in("00000000-0000-4000-8000-00000000000a")));
					let navigation = Navigation::new(initial_route(path));
					let owner = Owner::new();
					let app = shared.clone();
					let visit = ScreenState::new();
					let draw = move || {
						owner.cleanup();
						owner.with(|| {
							visit.provide();
							visit.build(|| screen(&app, &navigation))
						})
					};
					let mut ui = WidgetTester::new(draw, 390.0, 6000.0).unwrap();
					let client = shared.cache.lock().unwrap().query.clone();
					client.set_query_data(
						&query_scope::<GetDraft>(),
						GetDraft {
							action_id: action_id(),
						}
						.into(),
						DraftInput {
							id: Some(action_id()),
							revision: Some(1),
							title: "Photograph the river".into(),
							summary: "Take one photo.".into(),
							place_name: "Westminster Bridge".into(),
							proofs: vec![ProofKind::Photo],
							proof_rules: vec![ProofRule::new(
								ProofKind::Photo,
								"The river",
								"Show it.",
							)],
							reward_amount: "1.25".into(),
							schedule: Some(DraftSchedule {
								expires_at: Some("2099-01-01T00:00:00+00:00".into()),
								..DraftSchedule::default()
							}),
							..DraftInput::blank()
						},
					);
					arrive(TestWallet {
						takes: Duration::from_secs(20),
						sends_in: Duration::from_secs(20),
						..TestWallet::named("Phantom")
					});
					ui.pump();
					for press in presses {
						ui.tap(&button(press)).unwrap();
						ui.pump();
					}
					advance(after);
					ui.pump();
					let waits = Finder::text("Waiting for your wallet…");
					ui.find(&waits).unwrap();

					now(None);
					ui.pump();
					ui.find(&Finder::aria_role(Role::TextBox, "Email")).unwrap();
					if bob {
						now(Some(signed_in("00000000-0000-4000-8000-00000000000b")));
						ui.pump();
					}
					advance(Duration::from_mins(5));
					ui.pump();
					let asked = asked();
					let question = asked.last().unwrap();
					assert!(question.starts_with(last), "{path} {last}: {asked:?}");
					assert!(ui.find(&waits).is_err());
					leave("Phantom");
				}
			}
		}
	}

	/// What a provider left to say belongs to whoever was signed out then.
	#[test]
	fn signing_out_later_says_nothing_about_a_provider() {
		crate::test_runtime::install();
		crate::partner_test::provider_answers("auth=email_in_use");
		Owner::new().with(|| {
			for person in [
				None,
				Some(signed_in("00000000-0000-4000-8000-000000000001")),
			] {
				let was_signed_in = person.is_some();
				let shared = Shared::new();
				let navigation = Navigation::new(Route::Settings);
				come_back(&shared, &navigation);
				for session_now in [person, None] {
					let client = shared.cache.lock().unwrap().query.clone();
					client.set_query_data(&session(), (), session_now);
					shared.provide();
					let _ = gate(
						&shared,
						&navigation,
						leptoskit::query::use_query(session(), || ()),
					);
				}
				let ui = WidgetTester::new(move || screen(&shared, &navigation), 390.0, 844.0);
				let shown = ui.unwrap().tree();
				assert!(shown.contains("Email me a code"));
				let said = shown.contains("You already have a Verily account");
				assert_eq!(said, !was_signed_in);
			}
		});
	}

	#[test]
	fn partner_returns_require_the_original_session_and_visit() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = Shared::new();
			let request = initial_route("/link?app=hiker&redirect_uri=https://hiker.example/cb");
			let nav = Navigation::new(request.clone());
			let mut person = signed_in("00000000-0000-4000-8000-000000000001");
			person.expires_at = "2099-01-01T00:00:00Z".parse().unwrap();
			person.idle_expires_at = person.expires_at;
			let id = person.id.to_string();
			shared.synchronize_session(Some(person.clone()));
			let client = shared.cache.lock().unwrap().query.clone();
			let _ = route(&shared, &nav);
			let pending = state::remember("pending.return", || true);
			assert!(partner_return::current(&client, Some(&id)));
			assert!(!partner_return::current(&client, None));
			assert!(!partner_return::current(&client, Some("another-session")));
			nav.replace(Route::Index);
			let _ = route(&shared, &nav);
			nav.replace(request);
			let _ = route(&shared, &nav);
			assert_eq!(pending.try_get(), None);
			// A response can arrive after sign-out but before the next render.
			client.set_query_data(&session(), (), None);
			assert!(!partner_return::current(&client, Some(&id)));
			person.idle_expires_at = "2000-01-01T00:00:00Z".parse().unwrap();
			client.set_query_data(&session(), (), Some(person.clone()));
			assert!(!partner_return::current(&client, Some(&id)));
			person.idle_expires_at = person.expires_at;
			person.expires_at = "2000-01-01T00:00:00Z".parse().unwrap();
			client.set_query_data(&session(), (), Some(person));
			assert!(!partner_return::current(&client, Some(&id)));
		});
	}

	#[cfg(not(feature = "web"))]
	#[test]
	fn phone_destinations_survive_the_sign_in_gate() {
		crate::test_runtime::install();
		for target in [
			"actions/act_123",
			"actions/act_123/edit",
			"r/req_99",
			"approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff",
			"link?app=demo&redirect_uri=demo://cb&state=opaque",
		] {
			Owner::new().with(|| {
				let shared = Shared::new();
				let navigation = Navigation::new(Route::Index);
				phone_links::deliver(
					&navigation,
					&format!("verily://{target}"),
					leptoskit_router::OpenMode::Replace,
				);
				let destination = initial_route(&format!("/{target}"));
				let client = shared.cache.lock().unwrap().query.clone();
				client.set_query_data(&session(), (), None);
				let _ = screen(&shared, &navigation);
				assert_eq!(navigation.current(), destination);
				client.set_query_data(
					&session(),
					(),
					Some(signed_in("00000000-0000-4000-8000-000000000001")),
				);
				let _ = screen(&shared, &navigation);
				assert_eq!(navigation.current(), destination);
			});
		}
	}

	#[test]
	fn account_changes_discard_private_queries_and_form_state() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = Shared::new();
			let navigation = Navigation::new(Route::Settings);
			let first = signed_in("00000000-0000-4000-8000-000000000001");
			let second = signed_in("00000000-0000-4000-8000-000000000002");
			let private = QueryScope::new(|()| async { Ok::<_, ()>(String::new()) });

			shared
				.cache
				.lock()
				.unwrap()
				.query
				.set_query_data(&session(), (), Some(first.clone()));
			let _ = screen(&shared, &navigation);
			let old_queries = shared.cache.lock().unwrap().query.clone();
			old_queries.set_query_data(&private, (), "First person's private draft".to_owned());
			state::remember("editor.title", String::new).set("First person's title".to_owned());
			// Rebuilding within a session retains its data and form.
			let _ = screen(&shared, &navigation);
			assert_eq!(
				state::remember("editor.title", String::new).get(),
				"First person's title"
			);

			old_queries.set_query_data(&session(), (), Some(second.clone()));
			let _ = screen(&shared, &navigation);
			let second_queries = shared.cache.lock().unwrap().query.clone();
			assert_eq!(second_queries.get_query_data(&private, &()), None);
			assert_eq!(state::remember("editor.title", String::new).get(), "");
			assert_eq!(
				second_queries.get_query_data(&session(), &()),
				Some(Some(second))
			);
			// An old request or mutation cannot populate the new session.
			old_queries.set_query_data(&private, (), "Late private answer".to_owned());
			assert_eq!(second_queries.get_query_data(&private, &()), None);

			state::remember("settings.confirmation", String::new).set("DELETE".to_owned());
			second_queries.set_query_data(&session(), (), None);
			let _ = screen(&shared, &navigation);
			assert_eq!(
				state::remember("settings.confirmation", String::new).get(),
				""
			);
			assert_eq!(
				shared
					.cache
					.lock()
					.unwrap()
					.query
					.get_query_data(&session(), &()),
				Some(None)
			);
		});
	}
}
