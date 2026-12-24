//! One browser authorization, bound to the signed-in person by the IdP.

use leptoskit::auth::ErrorResponse;
use leptoskit::auth::client::go_to;
use leptoskit::auth::client::use_auth;
use leptoskit::component;
use leptoskit::idp::ConsentDecision;
use leptoskit::idp::ConsentRedirect;
use leptoskit::idp::ConsentRequest;
use leptoskit::idp::client::decide_consent;
use leptoskit::idp::client::use_consent;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::query::MutateCallbacks;

use crate::agents;
use crate::agents::Access;
use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;

/// Only the opaque request handle comes from the URL.
#[derive(leptoskit_router::Route, Clone, Debug, Default, PartialEq)]
pub struct Consent {
	pub request: Vec<String>,
}

impl Consent {
	fn handle(&self) -> Option<&str> {
		let [handle] = self.request.as_slice() else {
			return None;
		};
		(!handle.is_empty()
			&& handle
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
		.then_some(handle)
	}
}

fn problem(l10n: &L10n, code: &str) -> &'static str {
	match code {
		"login_required" | "signed_out" => l10n.agent_signed_out(),
		"not_found" | "invalid_request" | "invalid_scope" => l10n.agent_expired(),
		_ => l10n.agent_failed(),
	}
}

#[component]
pub fn Page(route: &Consent, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let body = match route.handle() {
		None => chrome::Body(l10n.agent_expired()),
		Some(_) if !cfg!(feature = "web") => chrome::Body(l10n.agent_browser()),
		Some(handle) => {
			let session = use_auth();
			match session.data() {
				Some(Some(_)) if !session.is_error() => request_card(handle, navigation),
				Some(None) => chrome::Body(l10n.agent_signed_out()),
				_ if session.is_error() => chrome::Body(l10n.agent_failed()),
				_ => chrome::Loading(l10n.sign_in_checking()),
			}
		}
	};
	chrome::Page(
		Fragment::new()
			.with(chrome::Heading(l10n.agent_consent(), None))
			.with(body),
	)
}

fn request_card(handle: &str, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let request = handle.to_owned();
	let details = use_consent(move || request.clone());
	let decide = mutation(
		&format!("consent.answer.{handle}"),
		decide_consent().with_gc_time(std::time::Duration::ZERO),
	);
	let returned = remember(&format!("consent.returned.{handle}"), || None);
	if let Some(sent) = returned.get() {
		return chrome::Body(if sent {
			l10n.agent_returning()
		} else {
			l10n.agent_failed()
		});
	}
	if let Some(error) = decide.error().or_else(|| details.error()) {
		return chrome::Body(problem(&l10n, &error.error));
	}
	let Some(details) = details.data() else {
		return chrome::Loading(l10n.agent_loading());
	};
	let nav = navigation.clone();
	let answer = move |decision: ConsentDecision| {
		if !decide.is_idle() || returned.get().is_some() {
			return;
		}
		let nav = nav.clone();
		decide.mutate_with(
			decision,
			MutateCallbacks::<ConsentDecision, ConsentRedirect, ErrorResponse>::new().on_success(
				move |args| {
					// A late answer must never navigate a different request. Never
					// expose the callback URL or its code as text or a fallback link.
					if decide.is_success() {
						let current = matches!(nav.current(), Route::Consent(page)
							if page.handle() == Some(args.variables.request.as_str()));
						returned.set(Some(current && go_to(&args.data.redirect_to).is_ok()));
						decide.reset();
					}
				},
			),
		);
	};
	choices(handle, &details, decide.is_pending(), answer)
}

/// The buttons in order. Reading only starts from the least. Preparing comes
/// first when asked for: it is what the person connected the agent to do, and
/// each change still needs their phone.
fn offered(levels: &[Access]) -> Vec<Access> {
	let mut order = levels.to_vec();
	if order.last() == Some(&Access::Create) {
		order.reverse();
	}
	order
}

/// Each button is an explicit decision. No radio value defaults to approval.
fn choices(
	handle: &str,
	details: &ConsentRequest,
	pending: bool,
	answer: impl Fn(ConsentDecision) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let requested = Access::requested(&details.scopes);
	let mut body = View()
		.class(theme::STACK)
		.child(agents::identity(&details.app))
		.child(chrome::Muted(l10n.agent_returns(&details.redirect_host)))
		.children(
			details
				.returns_to_device
				.then(|| chrome::Body(l10n.agent_device())),
		);
	if let Some(levels) = requested {
		let widest = levels[levels.len() - 1];
		body = body
			.child(chrome::Body(widest.description(&l10n)))
			.child(chrome::Muted(widest.limits(&l10n)));
		for (index, level) in offered(&levels).into_iter().enumerate() {
			let allow = answer.clone();
			let scopes = levels
				.iter()
				.filter(|included| **included <= level)
				.map(|included| included.scope());
			let decision = ConsentDecision::approve_scopes(handle, scopes);
			let press = move || allow(decision.clone());
			let label = level.allow(&l10n);
			body = body.child(match index {
				0 => chrome::Primary(label, press, pending, 703),
				1 => chrome::Quiet(label, press, pending, 705),
				_ => chrome::Quiet(label, press, pending, 707),
			});
		}
	} else {
		body = body.child(chrome::Body(l10n.agent_unknown()));
	}
	let deny = ConsentDecision::deny(handle);
	chrome::Card(
		701,
		Fragment::new().with(body.child(chrome::Quiet(
			l10n.dialog_cancel(),
			move || answer(deny.clone()),
			pending,
			709,
		))),
	)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;

	use super::*;
	use crate::agents::CATALOGUE;
	use crate::agents::CREATE;
	use crate::agents::PROGRESS;
	use crate::agents::fixture::*;

	fn request(scopes: &[&str]) -> ConsentRequest {
		ConsentRequest {
			app: app(),
			scopes: scopes.iter().map(|name| scope(name)).collect(),
			redirect_host: "localhost".into(),
			returns_to_device: true,
		}
	}

	#[test]
	fn only_an_explicit_tap_sends_the_selected_subset_or_denial() {
		for (label, expected) in [
			(
				"Allow open actions only",
				ConsentDecision::approve_scopes("opaque", [CATALOGUE]),
			),
			(
				"Allow actions and my progress",
				ConsentDecision::approve_scopes("opaque", [CATALOGUE, PROGRESS]),
			),
			("Cancel", ConsentDecision::deny("opaque")),
		] {
			let seen = Arc::new(Mutex::new(Vec::new()));
			let answers = seen.clone();
			let mut ui = tester(move || {
				let answers = answers.clone();
				choices(
					"opaque",
					&request(&[PROGRESS, CATALOGUE]),
					false,
					move |answer| {
						answers.lock().unwrap().push(answer);
					},
				)
			});
			assert!(seen.lock().unwrap().is_empty());
			let tree = ui.tree();
			assert!(tree.contains("hiker.example") && tree.contains("localhost"));
			for private in [
				"private-client-id",
				"opaque",
				"raw permission",
				CATALOGUE,
				PROGRESS,
			] {
				assert!(!tree.contains(private));
			}
			ui.tap(&button(label)).unwrap();
			assert_eq!(*seen.lock().unwrap(), [expected]);
		}
	}

	#[test]
	fn an_agent_that_prepares_actions_says_so_and_can_be_allowed_less() {
		let all = [CREATE, CATALOGUE, PROGRESS];
		for (label, expected) in [
			("Allow preparing actions", vec![CATALOGUE, PROGRESS, CREATE]),
			("Allow actions and my progress", vec![CATALOGUE, PROGRESS]),
			("Allow open actions only", vec![CATALOGUE]),
		] {
			let seen = Arc::new(Mutex::new(Vec::new()));
			let answers = seen.clone();
			let mut ui = tester(move || {
				let answers = answers.clone();
				choices("opaque", &request(&all), false, move |answer| {
					answers.lock().unwrap().push(answer);
				})
			});
			let tree = ui.tree();
			assert!(tree.contains("until you confirm it on your phone"));
			assert!(!tree.contains("can’t change anything") && !tree.contains(CREATE));
			ui.tap(&button(label)).unwrap();
			assert_eq!(
				*seen.lock().unwrap(),
				[ConsentDecision::approve_scopes("opaque", expected)]
			);
		}
		let alone = tester(|| choices("opaque", &request(&[CREATE]), false, |_| panic!()));
		for label in ["Allow actions and my progress", "Allow open actions only"] {
			assert_eq!(alone.find_all(&button(label)).len(), 0, "{label}");
		}
	}

	#[test]
	fn cannot_grant_unrequested_or_unknown_permissions_or_answer_twice() {
		let catalogue = tester(|| choices("opaque", &request(&[CATALOGUE]), false, |_| panic!()));
		assert!(
			catalogue
				.find_all(&button("Allow actions and my progress"))
				.is_empty()
		);
		let progress = tester(|| choices("opaque", &request(&[PROGRESS]), false, |_| panic!()));
		assert!(
			progress
				.find_all(&button("Allow open actions only"))
				.is_empty()
		);
		let unknown = tester(|| {
			choices(
				"opaque",
				&request(&[CATALOGUE, "other"]),
				false,
				|_| panic!(),
			)
		});
		assert!(
			unknown
				.find_all(&button("Allow open actions only"))
				.is_empty()
		);
		assert!(unknown.find(&button("Cancel")).is_ok());
		let mut busy = tester(|| choices("opaque", &request(&[CATALOGUE]), true, |_| panic!()));
		assert!(busy.tap(&button("Allow open actions only")).is_err());
		assert!(busy.tap(&button("Cancel")).is_err());
	}

	#[test]
	fn invalid_requests_and_session_errors_never_show_server_details() {
		for path in [
			"/consent",
			"/consent?request=",
			"/consent?request=a&request=b",
			"/consent?request=a%26b",
		] {
			let Route::Consent(page) = crate::initial_route(path) else {
				panic!("expected consent route");
			};
			assert_eq!(page.handle(), None);
		}
		let l10n = L10n::new(&[]);
		assert_eq!(problem(&l10n, "not_found"), l10n.agent_expired());
		assert_eq!(problem(&l10n, "login_required"), l10n.agent_signed_out());
		assert_eq!(problem(&l10n, "private diagnostic"), l10n.agent_failed());
	}
}
