//! Account linking with a registered partner. Only the server builds a return URL.

use leptoskit::auth::client::use_auth;
use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::QueryHandle;
use leptoskit::query::QueryObserverOptions;
use leptoskit::query::QueryScope;
use leptoskit::query::use_query_in;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::CallOptions;
use leptoskit::rpc::client::call;
use leptoskit::rpc::client::call_with;
use verily_ink::sketches;

use crate::chrome;
use crate::follow::At;
use crate::follow::Follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AppLinkView;
use crate::ops::DecideAppLink;
use crate::ops::DescribeAppLink;
use crate::partner_return;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::is_final;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// Keep duplicate parameters visible. The router decodes each value once.
#[derive(leptoskit_router::Route, Clone, Debug, Default, PartialEq)]
pub struct Link {
	pub app: Vec<String>,
	pub redirect_uri: Vec<String>,
	pub state: Vec<String>,
}

impl Link {
	pub(crate) fn request(&self) -> Option<DescribeAppLink> {
		let ([app], [uri]) = (self.app.as_slice(), self.redirect_uri.as_slice()) else {
			return None;
		};
		if app.is_empty() || app.len() > 64 || uri.is_empty() || uri.len() > 512 {
			return None;
		}
		let state = match self.state.as_slice() {
			[] => None,
			[value]
				if (1..=256).contains(&value.len())
					&& value.bytes().all(|b| matches!(b, b' '..=b'~')) =>
			{
				Some(value.clone())
			}
			_ => return None,
		};
		Some(DescribeAppLink {
			app: app.clone(),
			redirect_uri: uri.clone(),
			state,
		})
	}
}

#[component]
pub fn Page(route: &Link, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let body = match route.request() {
		None => invalid(),
		Some(_) if !cfg!(any(feature = "web", feature = "android", feature = "ios")) => {
			chrome::Body(l10n.app_link_browser())
		}
		Some(request) => {
			let session = use_auth();
			match session.data() {
				_ if session.is_error() => invalid(),
				None => chrome::Loading(l10n.sign_in_checking()),
				Some(None) => invalid(),
				Some(Some(person)) => consent(route, navigation, request, &person.id.to_string()),
			}
		}
	};
	let back = navigation.clone();
	chrome::Page(
		Fragment::new().with(
			View()
				.class("w-full max-w-xl self-center flex flex-col gap-4")
				.child(
					View()
						.class("gap-1")
						.child(chrome::Heading(l10n.app_link_header_title(), None))
						.child(sketches::underline(112.0, 849, Role::Review.tone())),
				)
				.child(body)
				.child(chrome::Quiet(
					l10n.verify_request_back_to_verily(),
					move || back.replace(Route::Do),
					false,
					867,
				)),
		),
	)
}

fn invalid() -> Element {
	let l10n = use_l10n();
	chrome::RoleCard(
		Role::Review,
		857,
		Fragment::new()
			.with(title(l10n.app_link_invalid_title()))
			.with(chrome::Body(l10n.app_link_invalid_body())),
	)
}

#[derive(Clone, Copy, PartialEq)]
enum Decision {
	Ready,
	Pending,
	/// The App opened; whether the person agreed to link.
	Returned(bool),
	/// The answer may not have arrived. Sending it again is safe, because each
	/// one brings its own code.
	Failed,
	/// The App was renamed meanwhile.
	Changed,
	/// The answer arrived and the App didn't open.
	OpenFailed,
	/// Too many links with this App in the last hour.
	RateLimited,
	/// The App was switched off meanwhile.
	Unavailable,
	/// The link itself no longer works.
	Invalid,
}

impl Decision {
	fn refused(error: &FnError) -> Self {
		match error.message() {
			"tooManyLinks" => Self::RateLimited,
			"appInactive" => Self::Unavailable,
			"appChanged" => Self::Changed,
			_ if never_works(error) => Self::Invalid,
			_ => Self::Failed,
		}
	}

	/// Whether there's still something to choose.
	const fn is_open(self) -> bool {
		matches!(
			self,
			Self::Ready | Self::Failed | Self::Changed | Self::OpenFailed
		)
	}

	/// Whether this page can send `approve`. Once the App was asked to open, that is
	/// only the same answer again.
	fn takes(self, approve: bool) -> bool {
		self.is_open() || self == Self::Returned(approve)
	}

	/// What to know before choosing again.
	fn notice(self, app: &str, l10n: &L10n) -> Option<String> {
		match self {
			Self::Failed => Some(l10n.error_generic().to_owned()),
			Self::Changed => Some(l10n.app_link_changed().to_owned()),
			Self::OpenFailed => Some(l10n.verify_request_open_failed(app)),
			_ => None,
		}
	}
}

/// Whether the server turned the link itself down. Anything else, such as a
/// lost connection, can still pass.
fn never_works(error: &FnError) -> bool {
	matches!(
		error.message(),
		"notFound"
			| "invalidId"
			| "invalidRequest"
			| "redirectUriNotAllowed"
			| "appInactive"
			| "accountClosed"
			| "accountUnavailable"
			// Asking again would send the same old session.
			| "sessionChanged"
	)
}

/// Why the link can't be shown at all. Its App's name isn't known then.
fn turned_down(error: &FnError) -> Element {
	let l10n = use_l10n();
	if error.message() != "appInactive" {
		return invalid();
	}
	chrome::Card(
		857,
		Fragment::new()
			.with(title(l10n.app_link_unavailable_title()))
			.with(chrome::Body(l10n.app_link_unavailable_body())),
	)
}

fn decision() -> RwSignal<Decision> {
	remember("link.decision", || Decision::Ready)
}

fn follow() -> Follow {
	Follow::of("link")
}

/// A title that takes the focus when an answer puts it there. The button that was
/// pressed is gone by then.
fn title(text: impl Into<String>) -> Element {
	follow().at(At::Answer, chrome::Title(text))
}

fn consent(
	route: &Link,
	navigation: &Navigation,
	request: DescribeAppLink,
	session: &str,
) -> Element {
	let l10n = use_l10n();
	let status = decision();
	let visit = crate::partner_visit_active();
	match status.get() {
		Decision::Invalid => return invalid(),
		Decision::Pending => return chrome::Loading(l10n.app_link_returning()),
		_ => {}
	}
	// Keep the opaque request out of persisted query snapshots.
	let client = leptoskit::query::use_query_client();
	let details = remember("link.details", || {
		use_query_in(
			client.clone(),
			QueryScope::new(|args: Args<DescribeAppLink>| call(args.into_inner()))
				.with_final_errors(is_final),
			move || Args::new(request.clone()),
			QueryObserverOptions::default(),
		)
	})
	.get();
	if let Some(error) = details.error() {
		if never_works(&error) {
			return turned_down(&error);
		}
		return chrome::failed(
			title(l10n.app_link_load_failed_title()),
			l10n.dialog_retry(),
			move || {
				details.refetch();
			},
		);
	}
	let Some(view) = details.data() else {
		return chrome::Loading(l10n.app_link_loading());
	};
	if view.session_id != session
		|| route.redirect_uri.first() != Some(&view.redirect_uri)
		|| route.state.iter().ne(view.state.iter())
		|| !partner_return::safe_destination(&view.redirect_uri)
	{
		return invalid();
	}
	let follow = follow();
	let nav = navigation.clone();
	let expected = Route::Link(route.clone());
	let shown = view.clone();
	let answer = move |approve| {
		if visit.try_get() != Some(true)
			|| nav.current() != expected
			|| !status.try_get().is_some_and(|now| now.takes(approve))
			|| !partner_return::current(&client, Some(&shown.session_id))
		{
			return;
		}
		follow.here();
		status.set(Decision::Pending);
		// No mutation cache, offline replay, or server idempotency receipt:
		// the one-time code only lives between this call and navigation.
		let response = call_with(
			DecideAppLink {
				request: shown.clone(),
				approve,
			},
			CallOptions::new(),
		);
		let nav = nav.clone();
		let expected = expected.clone();
		let shown = shown.clone();
		let client = client.clone();
		Executor::spawn_local(async move {
			let response = response.await;
			let active = || {
				visit.try_get() == Some(true)
					&& nav.current() == expected
					&& status.try_get() == Some(Decision::Pending)
					&& partner_return::current(&client, Some(&shown.session_id))
			};
			if !active() {
				return;
			}
			let next = match response {
				Ok(reply) => {
					if partner_return::Consent(&shown, approve).open(reply).await {
						Decision::Returned(approve)
					} else {
						Decision::OpenFailed
					}
				}
				Err(error) => Decision::refused(&error),
			};
			if active() {
				show(next, status, details, follow).await;
			}
		});
	};
	if let Some(outcome) = outcome(status.get(), &view.app_name, answer.clone()) {
		return outcome;
	}
	let notice = status.get().notice(&view.app_name, &l10n);
	// Until the new name is there, the buttons would answer for the old one.
	let renaming = status.get() == Decision::Changed && details.is_fetching();
	let choices = choices(&view, renaming, answer);
	View()
		.class(theme::STACK)
		.children(notice.map(|message| chrome::Body(message).role(AriaRole::Alert)))
		.child(choices)
}

/// Shows what an answer came to, and leads the focus there.
async fn show(
	next: Decision,
	status: RwSignal<Decision>,
	details: QueryHandle<AppLinkView, FnError>,
	follow: Follow,
) {
	status.set(next);
	// Only its new name tells them what they'd agree to now, so that comes first.
	if next == Decision::Changed {
		details.refetch().await;
	}
	follow.answered(At::Answer);
}

/// What an answer came to, once there is nothing left to choose. Nothing says whether
/// the App opened, so there's a way to open it `again`, with the same answer.
fn outcome(
	decision: Decision,
	app: &str,
	again: impl Fn(bool) + Send + Sync + 'static,
) -> Option<Element> {
	let l10n = use_l10n();
	let (name, body) = match decision {
		// The App still has to finish the link, so this doesn't say it's done.
		Decision::Returned(true) => (l10n.verify_request_returning_title(app), None),
		Decision::Returned(false) => (
			l10n.app_link_declined_title().to_owned(),
			Some(l10n.app_link_declined_body(app)),
		),
		Decision::RateLimited => (
			l10n.app_link_rate_limited_title().to_owned(),
			Some(l10n.app_link_rate_limited_body(app)),
		),
		Decision::Unavailable => (
			l10n.verify_request_app_unavailable_title(app),
			Some(l10n.app_link_unavailable_body().to_owned()),
		),
		_ => return None,
	};
	let way_back = if let Decision::Returned(approve) = decision {
		let open = chrome::Quiet(
			l10n.verify_request_open_app(app),
			move || again(approve),
			false,
			859,
		);
		vec![chrome::Body(l10n.verify_request_not_open(app)), open]
	} else {
		Vec::new()
	};
	Some(chrome::Card(
		857,
		Fragment::new()
			.with(title(name))
			.with(body.map(chrome::Body))
			.with(way_back),
	))
}

fn choices(
	view: &AppLinkView,
	waits: bool,
	answer: impl Fn(bool) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let name = &view.app_name;
	let approve = answer.clone();
	chrome::Card(
		851,
		Fragment::new().with(
			View()
				.class(theme::STACK)
				.child(title(l10n.app_link_asks(name)))
				.child(chrome::Body(if view.already_linked {
					l10n.app_link_already_linked(name)
				} else {
					l10n.app_link_how(name)
				}))
				.child(chrome::Body(l10n.app_link_shares_subject(name)))
				.child(chrome::Muted(l10n.app_link_shares_nothing_else()))
				.child(chrome::Label(l10n.app_link_destination()))
				// The browser inherits overflow-wrap: anywhere from #notebook.
				.child(chrome::Body(view.redirect_uri.clone()))
				.child(chrome::Primary(
					l10n.app_link_approve(name),
					move || approve(true),
					waits,
					863,
				))
				.child(chrome::Quiet(
					l10n.app_link_decline(),
					move || answer(false),
					waits,
					865,
				)),
		),
	)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;

	use super::*;
	use crate::follow::tests::Led;
	use crate::follow::tests::led_by_answer;
	use crate::initial_route;
	use crate::partner_test::{button, tester};
	use leptoskit_testing::Finder;

	#[test]
	fn consent_survives_redraws_but_never_follows_a_new_request() {
		use leptoskit::reactive::Owner;
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = crate::Shared::new();
			let first = initial_route("/link?app=first&redirect_uri=https://example.org/cb");
			let nav = Navigation::new(Route::Do);
			nav.navigate(first.clone());
			let render = Owner::new();
			let draw = || {
				render.with_cleanup(|| {
					let _ = crate::route(&shared, &nav);
					decision()
				})
			};
			let previous = draw();
			previous.set(Decision::Pending);
			assert!(draw().get() == Decision::Pending);
			assert!(nav.back());
			nav.navigate(first);
			assert!(draw().get() == Decision::Ready);
			assert!(previous.try_get().is_none());
			let next = draw();
			next.set(Decision::Pending);
			nav.replace(initial_route(
				"/link?app=second&redirect_uri=https://example.org/cb",
			));
			assert!(draw().get() == Decision::Ready);
			assert!(next.try_get().is_none());
		});
	}

	#[test]
	fn long_destination_stays_verbatim_through_routing_display_and_decision() {
		use leptoskit_router::Routable as _;
		let prefix = "https://hiker.example/";
		let query = "?from=a%2Fb&next=c+d";
		let path = "x".repeat(512 - prefix.len() - query.len());
		let uri = format!("{prefix}{path}{query}");
		let route = Route::Link(Link {
			app: vec!["hiker".into()],
			redirect_uri: vec![uri.clone()],
			state: vec![],
		});
		let Route::Link(link) = initial_route(route.href().as_str()) else {
			panic!("expected link")
		};
		let request = link.request().unwrap();
		assert_eq!(request.redirect_uri, uri);
		let view = AppLinkView {
			already_linked: false,
			app_id: "private-app-id".into(),
			app_name: "Hiker".into(),
			redirect_uri: request.redirect_uri,
			state: None,
			session_id: "session-id".into(),
		};
		let shown = view.clone();
		let mut ui =
			tester(move || chrome::Page(Fragment::new().with(choices(&shown, false, |_| {}))));
		let destination = Finder::text(uri.clone());
		ui.resize(320.0, 1000.0).unwrap();
		let narrow = ui.find(&destination).unwrap().frame;
		assert!(narrow.x >= 0.0 && narrow.x + narrow.width <= 320.0);

		let decision = DecideAppLink {
			request: view,
			approve: true,
		};
		let json = serde_json::to_value(decision).unwrap();
		assert_eq!(json["request"]["redirect_uri"], uri);
	}

	#[test]
	fn a_lost_connection_never_reads_as_a_broken_link() {
		for error in [
			FnError::Network("offline".into()),
			FnError::Decode("cut off".into()),
			FnError::Server("internal".into()),
		] {
			assert!(!never_works(&error));
			assert!(Decision::refused(&error) == Decision::Failed);
		}
		for code in ["notFound", "accountUnavailable", "sessionChanged"] {
			assert!(Decision::refused(&FnError::Server(code.into())) == Decision::Invalid);
		}
		for code in ["invalidRequest", "redirectUriNotAllowed"] {
			let error = FnError::Invalid(code.into());
			assert!(never_works(&error));
			assert!(Decision::refused(&error) == Decision::Invalid);
		}
	}

	#[test]
	fn an_answer_says_what_it_came_to() {
		let refused = |code: &str| Decision::refused(&FnError::Server(code.into()));
		for (decision, title, words) in [
			(
				Decision::Returned(true),
				"Returning you to Hiker",
				"If Hiker doesn't open, switch back to it yourself.",
			),
			(
				Decision::Returned(false),
				"Not linked",
				"Hiker wasn't linked. Nothing was shared.",
			),
			(
				refused("tooManyLinks"),
				"Too many tries for now",
				"You've tried to link with Hiker many times. Try again later.",
			),
			(
				refused("appInactive"),
				"Hiker isn't available",
				"It can't link accounts at the moment. Nothing was shared.",
			),
		] {
			assert!(!decision.is_open(), "{words}");
			let ui = tester(move || outcome(decision, "Hiker", |_| {}).unwrap());
			assert!(ui.tree().contains(words), "{words}");
			let went = matches!(decision, Decision::Returned(_));
			assert_eq!(ui.find(&button("Open Hiker")).is_ok(), went, "{words}");
			assert!(!ui.tree().contains("is linked"));
			let said = led_by_answer(follow, move || outcome(decision, "Hiker", |_| {}).unwrap());
			assert_eq!(said, title);
		}
		let _ui = tester(move || {
			for (decision, words) in [
				(Decision::Ready, None),
				(
					refused("internal"),
					Some("Something went wrong. Try again in a moment."),
				),
				(
					refused("appChanged"),
					Some("This app has a new name. Check it, then choose again."),
				),
				(
					Decision::OpenFailed,
					Some("Hiker didn't open. Switch back to it yourself to carry on."),
				),
			] {
				assert!(outcome(decision, "Hiker", |_| {}).is_none());
				assert!(decision.is_open(), "{words:?}");
				let notice = decision.notice("Hiker", &use_l10n());
				assert_eq!(notice.as_deref(), words);
			}
			chrome::Body("done")
		});
	}

	#[test]
	fn an_app_that_was_switched_off_is_not_a_broken_link() {
		for (code, title) in [
			("appInactive", "This app isn't available"),
			("notFound", "This link doesn't work"),
			("redirectUriNotAllowed", "This link doesn't work"),
		] {
			let error = FnError::Server(code.into());
			assert!(never_works(&error), "{code}");
			let ui = tester(move || turned_down(&error));
			for shown in ["This app isn't available", "This link doesn't work"] {
				let times = ui.find_all(&Finder::text(shown)).len();
				assert_eq!(times, usize::from(shown == title), "{code}");
			}
			let error = FnError::Server(code.into());
			assert_eq!(led_by_answer(follow, move || turned_down(&error)), title);
		}
	}

	/// The page still shows the old name until the new one arrives, and only then
	/// leads anybody there.
	#[test]
	fn nobody_answers_for_a_name_that_has_changed() {
		read_again_after_a_new_name(
			Ok("Walker"),
			"Walker wants to link with your Verily account",
		);
	}

	#[test]
	fn a_new_name_that_cannot_be_read_leads_to_what_is_wrong() {
		for (error, title) in [
			(
				FnError::Network("offline".into()),
				"We couldn't load this link",
			),
			(
				FnError::Server("appInactive".into()),
				"This app isn't available",
			),
		] {
			read_again_after_a_new_name(Err(error), title);
		}
	}

	/// Somebody answers for "Hiker" and hears that it has a new name. Then the
	/// server says `next`, and the focus goes to `title`.
	fn read_again_after_a_new_name(next: Result<&'static str, FnError>, title: &str) {
		use crate::partner_test::ButtonState;
		use leptoskit::prelude::GetUntracked;
		use std::time::Duration;

		crate::test_runtime::set_clock(1_000);
		let link = Link {
			app: vec!["hiker".into()],
			redirect_uri: vec!["https://hiker.example/return".into()],
			state: Vec::new(),
		};
		let renamed = next.is_ok();
		let first = Mutex::new(Some(Ok("Hiker")));
		let server = QueryScope::new(move |args: Args<DescribeAppLink>| {
			let name = first.lock().unwrap().take().unwrap_or_else(|| next.clone());
			let view = name.map(|name| AppLinkView {
				already_linked: false,
				app_id: "private-app-id".into(),
				app_name: name.into(),
				redirect_uri: args.into_inner().redirect_uri,
				state: None,
				session_id: "session-id".into(),
			});
			async move {
				leptoskit::query::sleep(Duration::from_secs(2)).await;
				view
			}
		})
		.with_final_errors(|_| true)
		.with_name("link");
		let request = link.request().unwrap();
		let nav = Navigation::new(Route::Link(link.clone()));
		let changed = Arc::new(Mutex::new(None));
		let refuse = changed.clone();
		let client = leptoskit::query::QueryClient::new();
		let mut ui = tester(move || {
			client.provide();
			let (server, args) = (server.clone(), request.clone());
			let details = remember("link.details", || {
				let args = move || Args::new(args.clone());
				use_query_in(
					client.clone(),
					server,
					args,
					QueryObserverOptions::default(),
				)
			})
			.get_untracked();
			// What the page does once the server says that the name has changed.
			let (status, follow) = (decision(), follow());
			refuse.lock().unwrap().get_or_insert_with(|| {
				Box::new(move || {
					follow.here();
					Executor::spawn_local(show(Decision::Changed, status, details, follow));
				}) as Box<dyn Fn() + Send>
			});
			consent(&link, &nav, request.clone(), "session-id")
		});
		crate::test_runtime::advance(Duration::from_secs(2));
		ui.pump();
		let state = |ui: &leptoskit_testing::WidgetTester, name: &str| {
			ButtonState::of(&ui.find(&button(name)).unwrap())
		};
		assert_eq!(state(&ui, "Link Hiker"), ButtonState::Ready);

		changed.lock().unwrap().as_ref().unwrap()();
		crate::test_runtime::settle();
		ui.pump();
		for name in ["Link Hiker", "Don't link"] {
			assert_eq!(state(&ui, name), ButtonState::Disabled, "{name}");
		}
		let mut led = Led::default();
		assert!(led.stays(&ui), "{title}");
		crate::test_runtime::advance(Duration::from_secs(2));
		ui.pump();
		assert_eq!(led.to(&ui), title);
		for name in ["Link Walker", "Don't link"] {
			if renamed {
				assert_eq!(state(&ui, name), ButtonState::Ready, "{name}");
			} else {
				assert!(ui.find(&button(name)).is_err(), "{name}");
			}
		}
	}

	/// Nothing says whether the App opened, so it can be opened again. That sends the
	/// same answer, and the focus goes to what comes of it.
	#[test]
	fn someone_whose_app_did_not_open_can_open_it_again() {
		const ID: &str = "00000000-0000-4000-8000-000000000001";
		for (reached, press) in [
			(Decision::Ready, "Link Hiker"),
			(Decision::Returned(true), "Open Hiker"),
			(Decision::Returned(false), "Open Hiker"),
		] {
			crate::test_runtime::install();
			crate::test_runtime::set_clock(1_000);
			let link = Link {
				app: vec!["hiker".into()],
				redirect_uri: vec!["https://hiker.example/return".into()],
				state: Vec::new(),
			};
			let server = QueryScope::new(|args: Args<DescribeAppLink>| {
				std::future::ready(Ok::<_, FnError>(AppLinkView {
					already_linked: false,
					app_id: "private-app-id".into(),
					app_name: "Hiker".into(),
					redirect_uri: args.into_inner().redirect_uri,
					state: None,
					session_id: ID.into(),
				}))
			})
			.with_name("link.again");
			let request = link.request().unwrap();
			let nav = Navigation::new(Route::Link(link.clone()));
			let mut first = Some(reached);
			let mut ui = tester(move || {
				let client = leptoskit::query::use_query_client();
				if let Some(reached) = first.take() {
					let person = crate::session_tests::signed_in(ID);
					let session = leptoskit::auth::client::session();
					client.set_query_data(&session, (), Some(person));
					decision().set(reached);
				}
				let (server, args) = (server.clone(), request.clone());
				let _ = remember("link.details", || {
					let args = move || Args::new(args.clone());
					use_query_in(client, server, args, QueryObserverOptions::default())
				});
				consent(&link, &nav, request.clone(), ID)
			});
			crate::test_runtime::settle();
			ui.pump();
			let mut led = Led::default();
			// Nobody who only opens the page is led anywhere.
			assert!(led.stays(&ui), "{press}");
			let waits = "If Hiker doesn't open, switch back to it yourself.";
			assert_eq!(ui.tree().contains(waits), reached != Decision::Ready);
			ui.tap(&button(press)).unwrap();
			ui.pump();
			assert!(ui.tree().contains("Returning to the app"), "{press}");
			// No call leaves a test, so the server never hears this one.
			crate::test_runtime::settle();
			ui.pump();
			assert!(ui.tree().contains("Something went wrong"), "{press}");
			assert_eq!(
				led.to(&ui),
				L10n::new(&[]).app_link_asks("Hiker"),
				"{press}"
			);
		}
		// It never sends another answer than the one the App was opened with.
		for approve in [true, false] {
			assert!(Decision::Returned(approve).takes(approve));
			assert!(!Decision::Returned(approve).takes(!approve));
			assert!(!Decision::Pending.takes(approve));
		}
	}

	#[test]
	fn someone_who_linked_before_is_told_so() {
		for (already_linked, words) in [
			(true, "You've linked Hiker before"),
			(false, "Once linked, Hiker can tell Verily"),
		] {
			let view = AppLinkView {
				already_linked,
				app_id: "private-app-id".into(),
				app_name: "Hiker".into(),
				redirect_uri: "https://hiker.example/return".into(),
				state: None,
				session_id: "session-id".into(),
			};
			let ui = tester(move || choices(&view, false, |_| {}));
			assert!(ui.tree().contains(words));
			ui.find(&button("Link Hiker")).unwrap();
		}
	}

	#[test]
	fn repeated_or_missing_values_never_request_consent() {
		for path in [
			"/link",
			"/link?app=a",
			"/link?redirect_uri=demo://cb",
			"/link?app=a&app=b&redirect_uri=demo://cb",
			"/link?app=a&redirect_uri=demo://cb&redirect%5Furi=demo://cb",
			"/link?app=a&redirect_uri=demo://cb&state=first&state=last",
			"/link?app=a&redirect_uri=demo://cb&state=",
			"/link?app=a&redirect_uri=demo://cb&state=%0A",
		] {
			let Route::Link(link) = initial_route(path) else {
				panic!("expected link")
			};
			assert!(link.request().is_none(), "{path}");
		}
	}

	#[test]
	fn only_the_selected_button_sends_a_decision() {
		for (label, expected) in [("Link Hiker", true), ("Don't link", false)] {
			let sent = Arc::new(Mutex::new(Vec::new()));
			let seen = sent.clone();
			let mut ui = tester(move || {
				let seen = seen.clone();
				choices(
					&AppLinkView {
						already_linked: false,
						app_id: "private-app-id".into(),
						app_name: "Hiker".into(),
						redirect_uri: "https://hiker.example/return?from=here".into(),
						state: Some("opaque".into()),
						session_id: "session-id".into(),
					},
					false,
					move |decision| seen.lock().unwrap().push(decision),
				)
			});
			let tree = ui.tree();
			assert!(
				tree.contains("Hiker") && tree.contains("https://hiker.example/return?from=here")
			);
			assert!(tree.contains("Hiker gets an ID just for this app"));
			assert!(tree.contains("keeps your Verily account ID private"));
			assert!(!tree.contains("opaque") && !tree.contains("session-id"));
			assert!(sent.lock().unwrap().is_empty());
			ui.tap(&button(label)).unwrap();
			assert_eq!(*sent.lock().unwrap(), [expected]);
		}
	}
}
