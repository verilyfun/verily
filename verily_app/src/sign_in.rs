//! Signing in: an emailed code, and the authenticator code when the account
//! has two-step verification.
//!
//! The behaviour is `leptoskit::auth::client`'s; this is only the page. A
//! successful step updates the session query, and the root layout swaps this
//! page for the app.

use leptoskit::auth::ErrorResponse;
use leptoskit::auth::ProviderOutcome;
use leptoskit::auth::PublicSession;
use leptoskit::auth::client::EmailCode;
use leptoskit::auth::client::SignInStep;
use leptoskit::auth::client::complete_sign_in;
#[cfg(not(test))]
use leptoskit::auth::client::provider_outcome;
use leptoskit::auth::client::send_code;
use leptoskit::auth::client::verify_code;
use leptoskit::component;
use leptoskit::native::Capitalize;
use leptoskit::native::Keyboard;
use leptoskit::native::Role;
use leptoskit::native::SubmitLabel;
use leptoskit::native::TextSpan;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextInput;
use leptoskit::prelude::View;
use leptoskit::query::MutateCallbacks;
use leptoskit::query::now_ms;
use leptoskit::reactive::use_context;
use leptoskit_skribble::SkribblePage;

use crate::Navigation;
use crate::Route;
use crate::chrome;
use crate::handoff;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
#[cfg(test)]
use crate::partner_test::provider_outcome;
use crate::routes::r::request::valid_id;
use crate::state::Session;
use crate::state::Store;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;

/// Where signing in has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Step {
	/// Asking for the address.
	Email,
	/// A code was emailed; asking for it.
	Code,
	/// The account has two-step verification; asking for that code.
	SecondFactor,
}

/// What to say about a failed step, in product language.
pub(crate) fn problem(l10n: &L10n, error: &ErrorResponse) -> String {
	match error.error.as_str() {
		"invalid_email" => l10n.sign_in_email_invalid().to_owned(),
		"invalid_code" | "sign_in_expired" => l10n.sign_in_code_invalid().to_owned(),
		"rate_limited" => l10n.sign_in_rate_limited().to_owned(),
		"config" | "unsupported" => l10n.sign_in_unavailable().to_owned(),
		_ => l10n.sign_in_failed().to_owned(),
	}
}

/// What to say when a provider sent somebody back who isn't signed in.
fn provider_problem(l10n: &L10n, code: &str) -> &'static str {
	match code {
		"cancelled" => l10n.sign_in_provider_cancelled(),
		"sign_in_expired" => l10n.sign_in_provider_expired(),
		_ => l10n.sign_in_provider_failed(),
	}
}

/// How signing in with a provider ended, until a form has said so. It belongs
/// to the session, because a visit to a page keeps its own values.
fn unsaid(session: &Store) -> RwSignal<Option<ProviderOutcome>> {
	session.signal("sign_in.provider_outcome", || None)
}

/// Whether the next form has something to say to somebody who is back from a
/// provider.
pub(crate) fn has_news() -> bool {
	use_context::<Session>().is_some_and(|Session(store)| unsaid(&store).get_untracked().is_some())
}

/// Reads how signing in with a provider ended from the address that the browser
/// came back to, and takes it out of there. A reload, or signing out on that
/// page later, would say it again.
#[cfg(any(test, feature = "web"))]
pub(crate) fn come_back(session: &Store, navigation: &Navigation) {
	let Some(ended) = provider_outcome() else {
		return;
	};
	let news = matches!(
		ended,
		ProviderOutcome::SecondFactor(_) | ProviderOutcome::EmailInUse | ProviderOutcome::Failed(_)
	);
	unsaid(session).set(news.then_some(ended));
	// The route holds only what its page reads.
	navigation.replace(navigation.current());
}

/// The sign-in page on the notebook's paper.
pub(crate) fn page(navigation: &Navigation) -> Element {
	SkribblePage::builder()
		.theme(theme::PEN)
		.class("flex flex-col flex-1")
		.children(Fragment::new().with(form(Some(navigation))))
		.build()
}

/// While the session query answers, announce the wait on the same paper.
pub(crate) fn checking() -> Element {
	let l10n = use_l10n();
	paper(
		View()
			.class("flex flex-col items-center gap-4 pt-12 md:pt-24")
			.role(Role::Status)
			.child(verily_ink::lockup(48.0, Some(l10n.app_title())))
			.child(chrome::Muted(l10n.sign_in_checking())),
	)
}

/// Whether a failed session query leaves open who is signed in, such as when
/// the server can't be reached or answers 502. The other codes say that nobody
/// is, or that this build can't sign anyone in.
pub(crate) fn is_unanswered(error: &ErrorResponse) -> bool {
	!matches!(
		error.error.as_str(),
		"config" | "unsupported" | "signed_out" | "disabled" | "locked"
	)
}

/// The session query failed, so nobody knows who this is. The device keeps
/// its sign-in, and asking again is all it takes.
pub(crate) fn unreachable(on_retry: impl Fn() + Send + Sync + 'static) -> Element {
	let l10n = use_l10n();
	paper(
		View()
			.class("w-full max-w-sm self-center flex flex-col gap-6 pt-12 md:pt-24")
			.child(
				View()
					.class("items-center")
					.child(verily_ink::lockup(48.0, Some(l10n.app_title()))),
			)
			.child(
				View()
					.class("flex flex-col gap-2")
					.role(Role::Alert)
					.child(chrome::Title(l10n.sign_in_unreachable_title()))
					.child(chrome::Body(l10n.sign_in_unreachable_body())),
			)
			.child(
				chrome::Primary::builder()
					.label(l10n.dialog_retry())
					.on_press(on_retry)
					.build(),
			),
	)
}

fn paper(content: Element) -> Element {
	SkribblePage::builder()
		.theme(theme::PEN)
		.class("flex flex-col flex-1")
		.children(
			Fragment::new().with(
				chrome::Page::builder()
					.children(Fragment::new().with(content))
					.build(),
			),
		)
		.build()
}

/// The routed page already has a navigation header.
#[component]
pub fn SignIn() -> Element {
	form(None)
}

/// The form on a page that has a header of its own and goes on once somebody is
/// signed in.
pub(crate) fn on_page(navigation: &Navigation) -> Element {
	form(Some(navigation))
}

#[derive(Clone)]
enum Notice {
	Resent,
	EmailInUse,
	Error(String),
}

fn field(current: Step, label: &str, input: Element) -> Element {
	let l10n = use_l10n();
	let input = input
		.key(current)
		.class(theme::INPUT)
		.class(theme::ink())
		.autocorrect(false)
		.aria_required(true)
		.aria_label(label)
		.aria_labelled_by(["sign-in-label"]);
	let input = match current {
		Step::Email => input
			.placeholder(l10n.sign_in_email_hint())
			.keyboard(Keyboard::Email)
			.autocomplete("email")
			.capitalize(Capitalize::None)
			.submit_label(SubmitLabel::Send),
		Step::Code | Step::SecondFactor => input
			.class(theme::NUMERAL)
			.keyboard(Keyboard::Text)
			.autocomplete("one-time-code")
			.capitalize(Capitalize::Characters)
			.submit_label(SubmitLabel::Go),
	};
	let input = if current == Step::Code {
		input.aria_described_by(["sign-in-hint"])
	} else {
		input
	};
	View()
		.class("w-full min-w-0 gap-2")
		.child(chrome::Label(label).id("sign-in-label"))
		.child(
			View()
				.class(theme::FRAME)
				.class(verily_ink::tone_class("!border", verily_ink::MUTED_INK))
				.child(input),
		)
		.children(
			(current == Step::Code)
				.then(|| chrome::Muted(l10n.sign_in_code_hint()).id("sign-in-hint")),
		)
}

fn submit_button(
	label: &str,
	disabled: bool,
	submit: impl Fn() + Send + Sync + 'static,
) -> Element {
	if !disabled {
		return chrome::Primary::builder()
			.label(label.to_owned())
			.on_press(submit)
			.build();
	}
	// Keep the soft fill and label opaque despite app.css's button:disabled fade.
	Pressable(label)
		.enabled(false)
		.class("w-full min-h-14 items-center justify-center rounded-2xl px-5 py-3 opacity-100!")
		.class(theme::BUTTON)
		.class(theme::SOFT)
		.child(
			Text(label)
				.class("text-base font-medium text-center max-w-full")
				.class(theme::ink()),
		)
}

fn code_action(label: &str, working: bool, on_press: impl Fn() + Send + Sync + 'static) -> Element {
	let text = if working {
		Text(label).class(theme::muted())
	} else {
		Text("")
			.spans([TextSpan::new(label).underline()])
			.class(theme::ink())
	};
	Pressable(label)
		.enabled(!working)
		.class("min-h-11 min-w-11 max-w-full items-center justify-center")
		.class(if working {
			"opacity-100!"
		} else {
			theme::PRESS
		})
		.child(text.class(theme::LABEL).class("text-center"))
		.on_press(on_press)
}

/// Where a provider sends the person back to: the page that asked them to
/// sign in, when the page says so and its address holds nothing but ids of
/// Verily's own. Every other page ends at Do.
fn provider_return(route: Option<Route>) -> String {
	use leptoskit_router::Routable as _;
	route
		.filter(|route| match route {
			Route::Link(link) => *link == crate::Link::default() || link.request().is_some(),
			Route::VerifyRequest(request) => request.valid(),
			Route::Approve(request) => request.valid(),
			Route::Action(page) => valid_id(&page.action),
			Route::EditAction(page) => valid_id(&page.action),
			Route::CopyAction(page) => valid_id(&page.action),
			Route::AppDetail(page) => valid_id(&page.app),
			Route::Create | Route::NewAction | Route::Me | Route::Appeals | Route::Apps => true,
			_ => false,
		})
		.map_or_else(
			|| "/do".to_owned(),
			|route| route.href().as_str().to_owned(),
		)
}

/// What the person wanted when the page asked who they are. They stay on that
/// page, so it's also what they see next.
fn purpose(route: &Route, l10n: &L10n) -> Option<&'static str> {
	Some(match route {
		Route::Action(_) | Route::Capture(_) => l10n.sign_in_title_do_action(),
		Route::Create | Route::NewAction | Route::EditAction(_) | Route::CopyAction(_) => {
			l10n.sign_in_title_create_action()
		}
		Route::Me | Route::Appeals => l10n.sign_in_title_private_history(),
		Route::Apps | Route::AppDetail(_) => l10n.sign_in_title_manage_apps(),
		Route::VerifyRequest(_) | Route::Approve(_) => l10n.sign_in_title_answer_request(),
		Route::Link(_) => l10n.sign_in_title_link_app(),
		_ => return None,
	})
}

/// The way to a link's page in the app, where the person is probably signed in
/// already. A creator comes to their draft that way, to fund it. Nobody knows
/// yet who they are, so it says nothing about the page.
fn in_app(route: &Route) -> Option<Element> {
	let linked = match route {
		Route::Action(page) => valid_id(&page.action),
		Route::EditAction(page) => valid_id(&page.action),
		Route::VerifyRequest(request) => request.valid(),
		_ => false,
	};
	if linked {
		handoff::offer_app(route)
	} else {
		None
	}
}

fn form(navigation: Option<&Navigation>) -> Element {
	let l10n = use_l10n();
	let step = remember("sign_in.step", || Step::Email);
	let email = remember("sign_in.email", String::new);
	let code = remember("sign_in.code", String::new);
	let notice = remember("sign_in.feedback", || None::<Notice>);
	let resend_after = remember("sign_in.resend_after", || 0_u64);
	let send = mutation("sign_in.send", send_code());
	let verify = mutation("sign_in.verify", verify_code());
	let finish = mutation("sign_in.finish", complete_sign_in());
	let start_oauth = mutation(
		"sign_in.oauth",
		leptoskit::auth::client::sign_in_with_provider(),
	);
	let busy = move || {
		send.is_pending() || verify.is_pending() || finish.is_pending() || start_oauth.is_pending()
	};
	let take_in = move |ended: ProviderOutcome| match ended {
		ProviderOutcome::SecondFactor(_) => {
			code.set(String::new());
			step.set(Step::SecondFactor);
		}
		ProviderOutcome::EmailInUse => {
			code.set(String::new());
			step.set(Step::Email);
			notice.set(Some(Notice::EmailInUse));
		}
		ProviderOutcome::Failed(why) => {
			let words = provider_problem(&l10n, &why).to_owned();
			notice.set(Some(Notice::Error(words)));
		}
		_ => {}
	};
	if let Some(unsaid) = use_context::<Session>().map(|Session(store)| unsaid(&store))
		&& let Some(ended) = unsaid.get_untracked()
	{
		unsaid.set(None);
		take_in(ended);
	}
	let working = busy();
	let current = step.get();
	let (title, label, value, action) = match current {
		Step::Email => (
			navigation
				.and_then(|nav| purpose(&nav.current(), &l10n))
				.unwrap_or(l10n.sign_in_email_title()),
			l10n.sign_in_email_label(),
			email,
			l10n.sign_in_send_code(),
		),
		Step::Code => (
			l10n.sign_in_title(),
			l10n.sign_in_code_label(),
			code,
			l10n.sign_in_verify(),
		),
		Step::SecondFactor => (
			l10n.sign_in_second_factor_label(),
			l10n.sign_in_second_factor_label(),
			code,
			l10n.sign_in_verify(),
		),
	};

	// Share the server's retry window across both send buttons. Expiry never
	// sends an email on its own, even after changing the address.
	let wait = move |milliseconds: u64| {
		let seconds = i64::try_from(milliseconds.div_ceil(1000)).expect("seconds fit in i64");
		notice.set(Some(Notice::Error(l10n.sign_in_resend_wait(seconds))));
	};
	let request_code = move || {
		if busy()
			|| step.get() != current
			|| current == Step::SecondFactor
			|| email.get().is_empty()
		{
			return;
		}
		let remaining = resend_after.get().saturating_sub(now_ms());
		if remaining > 0 {
			wait(remaining);
			return;
		}
		notice.set(None);
		send.mutate_with(
			email.get(),
			MutateCallbacks::<String, (), ErrorResponse>::new()
				.on_success(move |_| {
					code.set(String::new());
					notice.set((current == Step::Code).then_some(Notice::Resent));
					step.set(Step::Code);
				})
				.on_error(move |args| {
					if args.error.error == "rate_limited" {
						let delay = args
							.error
							.retry_after
							.unwrap_or(60)
							.max(1)
							.saturating_mul(1000);
						resend_after.set(now_ms().saturating_add(delay));
						wait(delay);
						return;
					}
					let message = if current == Step::Code {
						l10n.sign_in_resend_failed().to_owned()
					} else {
						problem(&l10n, &args.error)
					};
					notice.set(Some(Notice::Error(message)));
				}),
		);
	};
	let submit = move || {
		let typed = value.get();
		if busy() || step.get() != current || typed.is_empty() {
			return;
		}
		notice.set(None);
		match current {
			Step::Email => request_code(),
			Step::Code => verify.mutate_with(
				EmailCode {
					email: email.get(),
					code: typed,
				},
				MutateCallbacks::new()
					.on_success(move |args| {
						if let SignInStep::SecondFactor(_) = args.data {
							code.set(String::new());
							step.set(Step::SecondFactor);
						}
					})
					.on_error(move |args| {
						notice.set(Some(Notice::Error(problem(&l10n, &args.error))))
					}),
			),
			Step::SecondFactor => finish.mutate_with(
				typed,
				MutateCallbacks::<String, PublicSession, ErrorResponse>::new().on_error(
					move |args| {
						if args.error.error == "sign_in_expired" {
							code.set(String::new());
							step.set(Step::Email);
						}
						notice.set(Some(Notice::Error(problem(&l10n, &args.error))));
					},
				),
			),
		}
	};

	let input = TextInput()
		.value(value.get())
		.enabled(!working)
		.on_submit(submit)
		.on_change(move |next| {
			if !busy() && step.get() == current {
				notice.set(None);
				value.set(next.trim().to_owned());
			}
		});
	let prompt = match current {
		Step::Email => chrome::Body(l10n.sign_in_email_prompt()),
		Step::Code => chrome::Body(l10n.sign_in_code_sent(&email.get())),
		Step::SecondFactor => chrome::Body(l10n.sign_in_second_factor_prompt()),
	};
	let feedback = notice.get().map(|notice| match notice {
		Notice::Resent => View()
			.role(Role::Status)
			.child(chrome::Body(l10n.sign_in_code_resent())),
		Notice::EmailInUse => View()
			.role(Role::Status)
			.child(chrome::Body(l10n.sign_in_email_in_use())),
		Notice::Error(message) => View().role(Role::Alert).child(chrome::Body(message)),
	});
	let change_email = move || {
		notice.set(None);
		code.set(String::new());
		step.set(Step::Email);
	};
	// Somebody without their authenticator has no other way out of its step.
	let code_actions = (current != Step::Email).then(|| {
		View()
			.class("flex-row flex-wrap items-center justify-center gap-x-6 gap-y-2")
			.children(
				(current == Step::Code)
					.then(|| code_action(l10n.sign_in_resend_code(), working, request_code)),
			)
			.child(code_action(
				l10n.sign_in_other_email(),
				working,
				change_email,
			))
	});
	let form = View()
		.class(theme::STACK)
		.child(chrome::Heading(title, None))
		.child(prompt)
		.child(field(current, label, input))
		.children(feedback)
		.child(submit_button(
			action,
			working || value.get().is_empty(),
			submit,
		))
		.children(code_actions);

	// Only the two entries from welcome offer an exit. Never pop history,
	// which may contain a private page or a pending authorization.
	let back = navigation
		.filter(|nav| match nav.current() {
			Route::Do => true,
			Route::SignIn(page) => page.return_to.is_empty(),
			_ => false,
		})
		.cloned()
		.map(|nav| {
			Pressable(l10n.sign_in_back_to_welcome())
				.class("self-start flex-row items-center gap-2 min-h-11 min-w-11 max-w-full")
				.class(if working { "" } else { theme::PRESS })
				.enabled(!working)
				.child(verily_ink::sketches::arrow_back(28.0, 41))
				.child(chrome::Label(l10n.sign_in_back_to_welcome()).class("shrink"))
				.on_press(move || {
					if !busy() {
						change_email();
						email.set(String::new());
						nav.replace(Route::Index);
					}
				})
		});
	let in_app = navigation
		.filter(|_| current == Step::Email)
		.and_then(|nav| in_app(&nav.current()));
	let google = leptoskit::auth::client::use_providers()
		.data()
		.and_then(|list| list.into_iter().find(|p| p.id == "google"));
	let google_button = google.map(|provider| {
		let redirect_to = provider_return(navigation.map(Navigation::current));
		chrome::Quiet::builder()
			.label(provider.name)
			.disabled(working)
			.seed(319)
			.on_press(move || {
				notice.set(None);
				start_oauth.mutate_with(
					leptoskit::auth::StartProvider {
						provider: "google".to_owned(),
						redirect_to: Some(redirect_to.clone()),
						prompt: None,
					},
					MutateCallbacks::new()
						// An app is back by now. A browser only leaves, and its
						// address says nothing yet.
						.on_success(move |_| {
							if let Some(ended) = provider_outcome() {
								take_in(ended);
							}
						})
						.on_error(move |args| {
							notice.set(Some(Notice::Error(problem(&l10n, &args.error))));
						}),
				);
			})
			.build()
	});

	chrome::Page::builder()
		.children(
			Fragment::new().with(
				View()
					.class("w-full max-w-md self-center flex flex-col gap-6 md:pt-16")
					.child(
						View()
							.class(if back.is_some() {
								"flex-row flex-wrap items-center justify-between gap-2"
							} else {
								"self-center"
							})
							.children(back)
							.child(verily_ink::lockup(48.0, Some(l10n.app_title()))),
					)
					.children(in_app)
					.child(chrome::Card(
						317,
						Fragment::new().with(form).with(google_button),
					))
					.child(chrome::Muted(l10n.sign_in_subtitle())),
			),
		)
		.build()
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::atomic::AtomicUsize;
	use std::sync::atomic::Ordering;
	#[cfg(feature = "web")]
	use std::time::Duration;

	use leptoskit::auth::ProviderInfo;
	use leptoskit::auth::StartProvider;
	use leptoskit::auth::client::providers;
	use leptoskit::auth::client::session;
	use leptoskit::native::Color;
	use leptoskit::native::StyleContext;
	use leptoskit::prelude::Dimension;
	use leptoskit::query::MutationScope;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::ImmediateEffect;
	use leptoskit::reactive::Owner;
	use leptoskit_router::Routable as _;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::handoff::Device;
	use crate::handoff::Phone;
	use crate::partner_test::provider_answers;
	use crate::partner_test::went_to;

	fn signed_out(
		nav: Navigation,
		step: Step,
		sender: MutationScope<String, (), ErrorResponse>,
	) -> WidgetTester {
		opened(crate::Shared::new(), nav, step, sender)
	}

	/// Opens `address` in a browser that a provider sent there.
	fn sent_back_to(address: &str) -> (WidgetTester, Navigation) {
		crate::test_runtime::install();
		let (_, query) = address.split_once('?').unwrap();
		provider_answers(query);
		let nav = Navigation::new(crate::initial_route(address));
		let shared = crate::Shared::new();
		crate::come_back(&shared, &nav);
		(opened(shared, nav.clone(), Step::Email, send_code()), nav)
	}

	fn opened(
		shared: crate::Shared,
		nav: Navigation,
		step: Step,
		sender: MutationScope<String, (), ErrorResponse>,
	) -> WidgetTester {
		crate::test_runtime::install();
		let owner = Owner::new();
		owner.with(|| {
			shared.provide();
			use_query_client().set_query_data(&session(), (), None);
			let google = ProviderInfo {
				id: "google".to_owned(),
				name: "Google".to_owned(),
			};
			use_query_client().set_query_data(&providers(), (), vec![google]);
			mutation("sign_in.send", sender);
			mutation(
				"sign_in.oauth",
				MutationScope::new(|_: StartProvider| {
					std::future::ready(Ok::<_, ErrorResponse>(()))
				}),
			);
			remember("sign_in.step", || step);
			if step != Step::Email {
				remember("sign_in.email", || "reader@example.test".to_owned());
			}
		});
		WidgetTester::new(
			move || owner.with_cleanup(|| crate::screen(&shared, &nav)),
			320.0,
			800.0,
		)
		.unwrap()
	}

	fn button(name: &str) -> Finder {
		Finder::aria_role(Role::Button, name)
	}

	const IN_USE: &str = "You already have a Verily account with that email address. Enter it \
	                      here, and we'll email you a code to sign in.";
	const CANCELLED: &str = "You're not signed in yet. Try again, or use your email.";
	const EXPIRED: &str = "That took too long. Try again, or use your email.";
	const FAILED: &str = "That didn't sign you in. Try again, or use your email.";

	/// What the form says about a provider, and how a screen reader hears it.
	fn news(ui: &WidgetTester) -> Option<(Role, &'static str)> {
		let mut said = [IN_USE, CANCELLED, EXPIRED, FAILED]
			.into_iter()
			.filter(|words| ui.find(&Finder::text(*words)).is_ok())
			.map(|words| {
				let role = [Role::Status, Role::Alert]
					.into_iter()
					.find(|role| ui.find(&Finder::aria_role(*role, words)).is_ok());
				(role.expect("a screen reader hears it"), words)
			});
		let first = said.next();
		assert!(said.next().is_none());
		first
	}

	fn contrast(a: Color, b: Color) -> f64 {
		fn luminance(color: Color) -> f64 {
			assert_eq!(color.alpha(), 255);
			let [r, g, b] = [color.red(), color.green(), color.blue()].map(|byte| {
				let channel = f64::from(byte) / 255.0;
				if channel <= 0.04045 {
					channel / 12.92
				} else {
					((channel + 0.055) / 1.055).powf(2.4)
				}
			});
			0.2126 * r + 0.7152 * g + 0.0722 * b
		}
		let [a, b] = [a, b].map(luminance);
		(a.max(b) + 0.05) / (a.min(b) + 0.05)
	}

	#[test]
	fn the_page_says_what_signing_in_is_for() {
		for (path, title) in [
			("/do", "Sign in with email"),
			("/settings", "Sign in with email"),
			("/actions/river", "Sign in to do this action"),
			("/capture/walk/photo", "Sign in to do this action"),
			("/create", "Sign in to post an action"),
			("/actions/new", "Sign in to post an action"),
			("/actions/river/edit", "Sign in to post an action"),
			("/actions/river/copy", "Sign in to post an action"),
			("/me", "Sign in to see your proof and payouts"),
			("/appeals", "Sign in to see your proof and payouts"),
			("/apps", "Sign in to manage your Verily Apps"),
			("/apps/hiker", "Sign in to manage your Verily Apps"),
			("/r/request", "Sign in to answer this request"),
			("/link", "Sign in to link this app"),
		] {
			let nav = Navigation::new(crate::initial_route(path));
			let route = nav.current();
			let ui = signed_out(nav.clone(), Step::Email, send_code());
			ui.find(&Finder::text(title)).unwrap();
			ui.find(&button("Email me a code")).unwrap();
			assert_eq!(nav.current(), route, "{path}");
			// The next step is about the code.
			let ui = signed_out(nav, Step::Code, send_code());
			ui.find(&Finder::text("Sign in to Verily")).unwrap();
		}
	}

	const OPEN_APP: &str = "Open the Verily app";

	#[test]
	fn a_phones_browser_offers_the_app_above_the_form() {
		let _browser = handoff::on_phone(Phone::Iphone, Device::Browser);
		for (path, link) in [
			("/actions/river", "verily://actions/river"),
			("/actions/river/edit", "verily://actions/river/edit"),
			("/r/req_99?return_to=//elsewhere.test", "verily://r/req_99"),
		] {
			let nav = Navigation::new(crate::initial_route(path));
			let here = nav.current();
			let mut ui = signed_out(nav.clone(), Step::Email, send_code());
			ui.find(&Finder::text(
				"Have the Verily app on this phone? Open this page there.",
			))
			.unwrap();
			let way = ui.find(&button(OPEN_APP)).unwrap().frame;
			let address = Finder::aria_role(Role::TextBox, "Email");
			assert!(way.height >= 44.0);
			assert!(way.y + way.height <= ui.find(&address).unwrap().frame.y);
			ui.tap(&button(OPEN_APP)).unwrap();
			assert_eq!(went_to().as_deref(), Some(link));

			// Without the app they stay here, and the form is as it was.
			assert_eq!(nav.current(), here);
			ui.enter_text(&address, "reader@example.test").unwrap();
			let send = ui.find(&button("Email me a code")).unwrap();
			assert_eq!(send.props.enabled, Some(true));
			// The form's own button stays the only filled one.
			let way = ui.find(&button(OPEN_APP)).unwrap();
			assert_ne!(way.props.background, send.props.background);
		}
	}

	#[test]
	fn only_a_link_that_opens_in_the_app_is_offered_there() {
		const ANDROID: Option<Phone> = Some(Phone::Android);
		let offered = |device, phone: Option<Phone>, route: &Route, step| {
			let _device = match phone {
				Some(phone) => handoff::on_phone(phone, device),
				None => handoff::on(device),
			};
			let mut ui = signed_out(Navigation::new(route.clone()), step, send_code());
			let submit = match step {
				Step::Email => "Email me a code",
				Step::Code | Step::SecondFactor => "Sign in",
			};
			// Held sideways, it's still the same phone.
			let [upright, sideways] = [390.0, 844.0].map(|width| {
				ui.resize(width, 900.0).unwrap();
				ui.pump();
				ui.find(&button(submit)).unwrap();
				ui.find(&button(OPEN_APP)).is_ok()
			});
			assert_eq!(upright, sideways);
			upright
		};
		let linked = [
			crate::initial_route("/actions/river"),
			crate::initial_route("/actions/river/edit"),
			crate::initial_route("/r/req_99"),
		];
		for route in &linked {
			assert!(offered(Device::Browser, ANDROID, route, Step::Email));
			assert!(!offered(Device::Browser, None, route, Step::Email));
			assert!(!offered(Device::Browser, ANDROID, route, Step::Code));
			assert!(!offered(
				Device::Browser,
				ANDROID,
				route,
				Step::SecondFactor
			));
			assert!(!offered(Device::Phone, ANDROID, route, Step::Email));
			assert!(!offered(Device::Desktop, None, route, Step::Email));
		}
		for path in [
			"/do",
			"/sign-in",
			"/settings",
			"/capture/walk/photo",
			"/create",
			"/actions/new",
			"/actions/river/copy",
			"/me",
			"/apps/hiker",
			"/link",
		] {
			let route = crate::initial_route(path);
			assert!(
				!offered(Device::Browser, ANDROID, &route, Step::Email),
				"{path}"
			);
		}
		for id in ["../outside", "id?next=x", "//elsewhere.test", ""] {
			let action = crate::Action { action: id.into() };
			let editor = crate::EditAction { action: id.into() };
			let request = crate::VerifyRequest { request: id.into() };
			for route in [action.into(), editor.into(), request.into()] {
				assert!(
					!offered(Device::Browser, ANDROID, &route, Step::Email),
					"{id}"
				);
			}
		}
	}

	#[test]
	fn disabled_submit_and_field_outline_keep_their_contrast_in_both_themes() {
		let submit = submit_button("Sign in", true, || {});
		assert!(submit.classes().css().contains("opacity:1!important"));
		let email = Owner::new().with(|| {
			L10n::new(&[]).provide();
			field(Step::Email, "Email", TextInput())
		});
		for dark in [false, true] {
			let context = StyleContext {
				dark,
				..Default::default()
			};
			let pill = submit.resolved(&context);
			assert_eq!(pill.props.enabled, Some(false));
			assert_eq!(pill.props.opacity, Some(1.0));
			let text = pill.children[0].props.color.unwrap();
			assert!(contrast(text, pill.props.background.unwrap()) >= 4.5);

			let card = View().class(theme::RAISED).resolved(&context);
			let frame = &email.resolved(&context).children[1].props;
			let border = frame.border_color.unwrap();
			assert!(contrast(border, frame.background.unwrap()) >= 3.0);
			assert!(contrast(border, card.props.background.unwrap()) >= 3.0);
		}
	}

	#[test]
	fn submit_buttons_match_start_and_stay_borderless_with_readable_copy() {
		let enabled = submit_button("Sign in", false, || {});
		let disabled = submit_button("Sign in", true, || {});
		assert!(disabled.classes().css().contains("opacity:1!important"));
		for dark in [false, true] {
			let context = StyleContext {
				dark,
				..Default::default()
			};
			let start = chrome::Primary::builder()
				.label("Start")
				.on_press(|| {})
				.build()
				.resolved(&context);
			let enabled = enabled.resolved(&context);
			let disabled = disabled.resolved(&context);
			for button in [&start, &enabled, &disabled] {
				assert_eq!(button.props.corner_radius, Some(16.0));
				assert!(button.props.border_width.is_none());
				assert!(button.props.border_color.is_none());
				assert_eq!(button.style.min_height, Dimension::Points(56.0));
				let text = button.children[0].props.color.unwrap();
				assert!(contrast(text, button.props.background.unwrap()) >= 4.5);
			}
			assert_eq!(disabled.props.enabled, Some(false));
			assert_eq!(disabled.props.opacity, Some(1.0));
			let soft = View().class(theme::SOFT).resolved(&context);
			assert_eq!(disabled.props.background, soft.props.background);
		}
	}

	#[test]
	fn recovery_actions_stay_separate_and_unfilled_when_sign_in_is_ready() {
		let mut ui = signed_out(Navigation::new(Route::Do), Step::Code, send_code());
		ui.enter_text(&Finder::aria_role(Role::TextBox, "Code"), "K7QM-R2XD")
			.unwrap();
		let primary = ui.find(&button("Sign in")).unwrap();
		assert_eq!(primary.props.enabled, Some(true));
		assert!(primary.props.background.is_some());
		let [resend, change] = ["Resend code", "Use a different email"].map(|label| {
			let action = ui.find(&button(label)).unwrap();
			assert_eq!(action.props.background, None);
			assert!(action.frame.height >= 44.0 && action.frame.width >= 44.0);
			assert!(action.frame.y >= primary.frame.y + primary.frame.height);
			let text = ui.find(&Finder::text(label)).unwrap();
			assert_eq!(text.props.spans.as_ref().unwrap()[0].underline, Some(true));
			action.frame
		});
		assert!(change.x > resend.x + resend.width || change.y > resend.y + resend.height);
	}

	#[test]
	fn a_browser_that_is_back_from_a_provider_says_how_it_went() {
		let email = Some("Email");
		for (query, field, said) in [
			("auth=email_in_use", email, Some((Role::Status, IN_USE))),
			(
				"auth=error&auth_error=cancelled",
				email,
				Some((Role::Alert, CANCELLED)),
			),
			(
				"auth=error&auth_error=sign_in_expired",
				email,
				Some((Role::Alert, EXPIRED)),
			),
			(
				"auth=error&auth_error=provider",
				email,
				Some((Role::Alert, FAILED)),
			),
			(
				"auth=error&auth_error=server",
				email,
				Some((Role::Alert, FAILED)),
			),
			("auth=error", email, Some((Role::Alert, FAILED))),
			(
				"auth=second_factor&auth_factors=totp,recovery_code",
				Some("Authenticator code"),
				None,
			),
			("auth=signed_in", email, None),
			("auth=linked", email, None),
			("auth=elsewhere", email, None),
			// The welcome page stays when there's nothing to say.
			("auth=signed_in", None, None),
		] {
			let page = if field.is_some() { "/me" } else { "/" };
			let (ui, nav) = sent_back_to(&format!("{page}?{query}"));
			for name in ["Email", "Authenticator code"] {
				let shown = ui.find(&Finder::aria_role(Role::TextBox, name)).is_ok();
				assert_eq!(shown, field == Some(name), "{query}, {name}");
			}
			assert_eq!(news(&ui), said, "{query}");
			assert_eq!(nav.current(), crate::initial_route(page), "{query}");
		}
	}

	#[test]
	fn cancelling_leads_from_the_welcome_page_to_the_form_that_says_so() {
		for query in ["auth=error&auth_error=cancelled", "auth=email_in_use"] {
			let (mut ui, nav) = sent_back_to(&format!("/?{query}"));
			assert_eq!(nav.current(), crate::SignIn::default().into());
			assert!(!nav.can_go_back());
			assert!(news(&ui).is_some());
			assert!(ui.find(&button("Get started")).is_err());

			// It's said once, and the welcome page stays open after that.
			ui.tap(&button("Back to welcome")).unwrap();
			ui.pump();
			assert_eq!(nav.current(), Route::Index);
			ui.tap(&button("Get started")).unwrap();
			assert_eq!(nav.current(), Route::Do);
			assert_eq!(news(&ui), None);
		}
	}

	#[test]
	fn what_a_provider_left_to_say_goes_once_somebody_types_or_tries_again() {
		for query in ["auth=email_in_use", "auth=error&auth_error=cancelled"] {
			let (mut ui, _) = sent_back_to(&format!("/do?{query}"));
			assert!(news(&ui).is_some());
			let address = Finder::aria_role(Role::TextBox, "Email");
			ui.enter_text(&address, "r").unwrap();
			ui.pump();
			assert_eq!(news(&ui), None);

			let (mut ui, _) = sent_back_to(&format!("/do?{query}"));
			provider_answers("");
			ui.tap(&button("Google")).unwrap();
			ui.pump();
			assert_eq!(news(&ui), None);
		}
	}

	/// An app keeps how the last one ended in memory, so it can be from before
	/// somebody signed out.
	#[test]
	fn an_app_says_how_it_went_only_after_the_press() {
		let field = |ui: &WidgetTester, name| ui.find(&Finder::aria_role(Role::TextBox, name));
		for (query, step, opens, said) in [
			(
				"auth=email_in_use",
				Step::Email,
				"Email",
				Some((Role::Status, IN_USE)),
			),
			// They have to give their address first.
			(
				"auth=email_in_use",
				Step::Code,
				"Email",
				Some((Role::Status, IN_USE)),
			),
			// The code they were emailed still works.
			(
				"auth=error&auth_error=cancelled",
				Step::Code,
				"Code",
				Some((Role::Alert, CANCELLED)),
			),
			("auth=second_factor", Step::Code, "Authenticator code", None),
		] {
			provider_answers(query);
			let mut ui = signed_out(Navigation::new(Route::Do), step, send_code());
			assert_eq!(news(&ui), None, "{query}");
			assert!(field(&ui, "Authenticator code").is_err());
			if step == Step::Code {
				let code = Finder::aria_role(Role::TextBox, "Code");
				ui.enter_text(&code, "K7QM-R2XD").unwrap();
			}
			ui.tap(&button("Google")).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			assert_eq!(news(&ui), said, "{query}");
			let kept = match opens {
				"Code" => "K7QM-R2XD",
				"Email" if step == Step::Code => "reader@example.test",
				_ => "",
			};
			let shown = field(&ui, opens).unwrap();
			assert_eq!(shown.props.value.as_deref(), Some(kept), "{query}");
		}
	}

	/// Somebody without their authenticator can sign in to another account, on
	/// pages without a way back to welcome too.
	#[test]
	fn the_second_step_leads_back_to_the_email() {
		let second = Finder::aria_role(Role::TextBox, "Authenticator code");
		let other = button("Use a different email");
		let (mut ui, _) = sent_back_to("/me?auth=second_factor");
		assert!(ui.find(&button("Back to welcome")).is_err());
		ui.enter_text(&second, "123456").unwrap();

		// Cancelling the next try leaves the step, and what's in it, alone.
		provider_answers("auth=error&auth_error=cancelled");
		ui.tap(&button("Google")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert_eq!(news(&ui), Some((Role::Alert, CANCELLED)));
		let kept = ui.find(&second).unwrap().props.value.clone();
		assert_eq!(kept.as_deref(), Some("123456"));

		ui.tap(&other).unwrap();
		ui.pump();
		assert_eq!(news(&ui), None);
		assert!(ui.find(&second).is_err() && ui.find(&other).is_err());
		ui.find(&Finder::aria_role(Role::TextBox, "Email")).unwrap();
	}

	/// Counts how often the address is written while `address` opens.
	fn writes(address: &str) -> (usize, Navigation) {
		crate::test_runtime::install();
		let (_, query) = address.split_once('?').unwrap();
		provider_answers(query);
		let nav = Navigation::new(crate::initial_route(address));
		let count = Arc::new(AtomicUsize::new(0));
		let (written, watched) = (count.clone(), nav.clone());
		Owner::new().with(|| {
			let _writes = ImmediateEffect::new(move || {
				let _ = watched.current();
				written.fetch_add(1, Ordering::SeqCst);
			});
			crate::come_back(&crate::Shared::new(), &nav);
		});
		// The first run only starts to watch.
		(count.load(Ordering::SeqCst) - 1, nav)
	}

	#[test]
	fn the_address_says_it_once_and_keeps_what_the_page_needs() {
		for (address, clean) in [
			("/do?auth=signed_in", "/do"),
			("/me?auth=error&auth_error=provider", "/me"),
			(
				"/link?app=hiker&redirect_uri=demo://cb&state=a%2Bb&auth=email_in_use",
				"/link?app=hiker&redirect_uri=demo://cb&state=a%2Bb",
			),
		] {
			let (written, nav) = writes(address);
			assert_eq!(written, 1, "{address}");
			assert!(!nav.can_go_back());
			assert_eq!(nav.current(), crate::initial_route(clean));
			assert!(!nav.current().href().as_str().contains("auth"));
		}
		// Without an answer there's nothing to take out.
		assert_eq!(writes("/actions/river?from=mail").0, 0);
	}

	#[cfg(feature = "web")]
	#[test]
	fn the_web_app_reads_its_address_as_it_opens() {
		crate::test_runtime::set_clock(1_798_243_200_000);
		provider_answers("auth=error&auth_error=cancelled");
		let app = crate::web_app("/?auth=error&auth_error=cancelled");
		let owner = Owner::new();
		let mut ui = WidgetTester::new(move || owner.with_cleanup(&app), 320.0, 800.0).unwrap();
		// Nobody can be signed in here, and the app asks a few times first.
		crate::test_runtime::advance(Duration::from_secs(60));
		ui.pump();
		assert_eq!(news(&ui), Some((Role::Alert, CANCELLED)));
	}

	/// That page reads its own answer, from the address.
	#[cfg(feature = "web")]
	#[test]
	fn an_agents_sign_in_keeps_its_answer() {
		let address = "/sign-in?return_to=%2Foauth%2Fauthorize%3Fclient_id%3Dagent&auth=\
		               second_factor";
		assert_eq!(writes(address).0, 0);
		// Any other return address has the ordinary form.
		let address = "/sign-in?return_to=//elsewhere.test&auth=second_factor";
		assert_eq!(writes(address).0, 1);
	}

	#[test]
	fn back_to_welcome_clears_the_form_instead_of_popping_private_history() {
		let nav = Navigation::new(Route::Settings);
		nav.navigate(crate::SignIn::default());
		let mut ui = signed_out(nav.clone(), Step::Code, send_code());
		ui.enter_text(&Finder::aria_role(Role::TextBox, "Code"), "K7QM-R2XD")
			.unwrap();
		ui.tap(&button("Back to welcome")).unwrap();
		assert_eq!(nav.current(), Route::Index);
		ui.tap(&button("Get started")).unwrap();
		assert_eq!(nav.current(), Route::Do);
		let email = ui.find(&Finder::aria_role(Role::TextBox, "Email")).unwrap();
		assert_eq!(email.props.value.as_deref(), Some(""));
		assert_eq!(email.props.keyboard, Some(Keyboard::Email));
		assert_eq!(
			ui.find(&button("Email me a code")).unwrap().props.enabled,
			Some(false)
		);
		assert!(ui.find(&button("Resend code")).is_err());
		ui.tap(&button("Back to welcome")).unwrap();
		assert_eq!(nav.current(), Route::Index);
	}

	#[test]
	fn private_and_partner_gates_do_not_offer_a_detour() {
		for (path, redirect) in [
			("/settings", "/do"),
			("/link", "/link"),
			("/r/req_99?return_to=//elsewhere.test", "/r/req_99"),
			("/sign-in?return_to=//elsewhere.test", "/do"),
		] {
			let route = crate::initial_route(path);
			let ui = signed_out(Navigation::new(route.clone()), Step::Email, send_code());
			assert!(ui.find(&button("Back to welcome")).is_err());
			assert!(ui.find(&button("Email me a code")).is_ok());
			assert_eq!(provider_return(Some(route)), redirect);
		}
		let invalid = Route::VerifyRequest(crate::VerifyRequest {
			request: "../outside".into(),
		});
		assert_eq!(provider_return(Some(invalid)), "/do");
	}

	#[test]
	fn only_an_explicit_successful_resend_clears_the_typed_code() {
		let calls = Arc::new(AtomicUsize::new(0));
		let count = calls.clone();
		let sender = MutationScope::new(move |address: String| {
			assert_eq!(address, "reader@example.test");
			let result = match count.fetch_add(1, Ordering::SeqCst) {
				1 => Err(error("network")),
				_ => Ok(()),
			};
			std::future::ready(result)
		});
		let mut ui = signed_out(Navigation::new(Route::Do), Step::Email, sender);
		let prompt = Finder::text("We'll email you a code to sign in or create an account.");
		assert!(ui.find(&prompt).is_ok());
		ui.enter_text(
			&Finder::aria_role(Role::TextBox, "Email"),
			"reader@example.test",
		)
		.unwrap();
		ui.tap(&button("Email me a code")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.find(&prompt).is_err());
		assert!(
			ui.find(&Finder::text("We sent another code. Check your email."))
				.is_err()
		);
		let code = Finder::aria_role(Role::TextBox, "Code");
		let resend = button("Resend code");
		let field = ui.find(&code).unwrap();
		assert_eq!(field.props.keyboard, Some(Keyboard::Text));
		assert_eq!(field.props.autocomplete.as_deref(), Some("one-time-code"));
		assert_eq!(field.props.aria().described_by, ["sign-in-hint"]);
		assert_eq!(
			ui.find(&button("Sign in")).unwrap().props.enabled,
			Some(false)
		);
		ui.enter_text(&code, "K7QM-R2XD").unwrap();
		assert!(
			ui.find(&Finder::text("8 letters and numbers, like K7QM-R2XD"))
				.is_ok()
		);
		assert_eq!(
			ui.find(&button("Sign in")).unwrap().props.enabled,
			Some(true)
		);
		assert!(ui.find(&resend).unwrap().frame.height >= 44.0);
		crate::test_runtime::settle();
		assert_eq!(calls.load(Ordering::SeqCst), 1);
		ui.tap(&resend).unwrap();
		for action in [
			"Resend code",
			"Use a different email",
			"Sign in",
			"Back to welcome",
		] {
			assert_eq!(ui.find(&button(action)).unwrap().props.enabled, Some(false));
		}
		crate::test_runtime::settle();
		ui.pump();
		assert!(
			ui.find(&Finder::text("We couldn't send another code. Try again."))
				.is_ok()
		);
		assert_eq!(
			ui.find(&code).unwrap().props.value.as_deref(),
			Some("K7QM-R2XD")
		);
		ui.tap(&resend).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert_eq!(calls.load(Ordering::SeqCst), 3);
		assert_eq!(ui.find(&code).unwrap().props.value.as_deref(), Some(""));
		assert!(
			ui.find(&Finder::text("We sent another code. Check your email."))
				.is_ok()
		);
	}

	#[test]
	fn server_retry_window_covers_resend_and_the_original_send_button() {
		let calls = Arc::new(AtomicUsize::new(0));
		let count = calls.clone();
		let sender = MutationScope::new(move |_| {
			count.fetch_add(1, Ordering::SeqCst);
			let mut limited = error("rate_limited");
			limited.retry_after = Some(90);
			std::future::ready(Err(limited))
		});
		let mut ui = signed_out(Navigation::new(Route::Do), Step::Code, sender);
		let code = Finder::aria_role(Role::TextBox, "Code");
		ui.enter_text(&code, "K7QM-R2XD").unwrap();
		ui.tap(&button("Resend code")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.find(&Finder::text("Try again in 90 seconds.")).is_ok());
		ui.tap(&button("Resend code")).unwrap();
		assert_eq!(
			ui.find(&code).unwrap().props.value.as_deref(),
			Some("K7QM-R2XD")
		);
		ui.tap(&button("Use a different email")).unwrap();
		ui.tap(&button("Email me a code")).unwrap();
		crate::test_runtime::settle();
		assert_eq!(calls.load(Ordering::SeqCst), 1);
	}

	#[test]
	fn authenticator_entry_does_not_offer_an_email_code() {
		let ui = signed_out(Navigation::new(Route::Do), Step::SecondFactor, send_code());
		assert!(
			ui.find(&Finder::aria_role(Role::TextBox, "Authenticator code"))
				.is_ok()
		);
		assert!(ui.find(&button("Resend code")).is_err());
	}

	#[test]
	fn provider_continues_only_a_valid_local_link() {
		let nav = crate::Navigation::new(crate::initial_route(
			"/link?app=hiker&redirect_uri=https%3A%2F%2Fhiker.example%2Fcb%3Fa%3D1%26b%3D2&state=+a%2Bb%26%3D%25+&return_to=//other.example",
		));
		let path = provider_return(Some(nav.current()));
		assert!(path.starts_with("/link?") && !path.contains("other.example"));
		assert_eq!(crate::initial_route(&path), nav.current());
		for url in [
			"/link?app=hiker&app=x&redirect_uri=demo://cb",
			"/sign-in?return_to=//other.example",
		] {
			nav.replace(crate::initial_route(url));
			assert_eq!(provider_return(Some(nav.current())), "/do");
		}
	}

	#[test]
	fn provider_keeps_only_the_local_request_id() {
		let nav =
			crate::Navigation::new(crate::initial_route("/r/req_99?return_to=//elsewhere.test"));
		assert_eq!(provider_return(Some(nav.current())), "/r/req_99");
		for request in ["../outside", "id?next=x", "a/b", "", &"a".repeat(129)] {
			nav.replace(crate::VerifyRequest {
				request: request.into(),
			});
			assert_eq!(provider_return(Some(nav.current())), "/do");
		}
	}

	#[test]
	fn provider_returns_to_the_page_that_asked_them_to_sign_in() {
		for path in [
			"/actions/0198a1b2-6c3d-7e4f-8a90-b1c2d3e4f506",
			"/actions/new",
			"/actions/river/edit",
			"/actions/river/copy",
			"/create",
			"/me",
			"/appeals",
			"/apps",
			"/apps/hiker",
			"/approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff",
		] {
			let there = format!("{path}?return_to=//elsewhere.test");
			assert_eq!(provider_return(Some(crate::initial_route(&there))), path);
		}
		// A capture belongs to the phone that opened it.
		for path in [
			"/capture/walk/photo",
			"/reviews",
			"/nowhere",
			"/approve/one",
		] {
			assert_eq!(provider_return(Some(crate::initial_route(path))), "/do");
		}
		for action in ["../outside", "id?next=x", "//elsewhere.test", ""] {
			let page = crate::Action {
				action: action.into(),
			};
			assert_eq!(provider_return(Some(page.into())), "/do");
		}
	}

	fn error(code: &str) -> ErrorResponse {
		serde_json::from_value(serde_json::json!({ "error": code, "message": "" }))
			.expect("an error response")
	}

	#[test]
	fn problems_are_said_in_product_language() {
		let l10n = L10n::new(&[]);
		assert_eq!(
			problem(&l10n, &error("invalid_email")),
			l10n.sign_in_email_invalid()
		);
		assert_eq!(
			problem(&l10n, &error("invalid_code")),
			l10n.sign_in_code_invalid()
		);
		assert_eq!(
			problem(&l10n, &error("sign_in_expired")),
			l10n.sign_in_code_invalid()
		);
		assert_eq!(
			problem(&l10n, &error("rate_limited")),
			l10n.sign_in_rate_limited()
		);
		assert_eq!(problem(&l10n, &error("config")), l10n.sign_in_unavailable());
		assert_eq!(problem(&l10n, &error("server")), l10n.sign_in_failed());
	}
}
