//! Partner Verily Apps list and registration, `/apps`.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextArea;
use leptoskit::prelude::Update;
use leptoskit::prelude::View;
use leptoskit::query::MutationScope;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::CallOptions;
use leptoskit::rpc::client::call_with;
use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;

use crate::chrome;
use crate::chrome::FieldError;
use crate::editor::post_action;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::VerilyAppRow;
use crate::ops::CreateApp;
use crate::ops::ListMyApps;
use crate::routes::AppDetail;
use crate::routes::Navigation;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_visit_query;
use crate::theme;
use crate::theme::Role;

/// The most characters the server takes for a name.
const NAME_LENGTH: usize = 80;

/// The slug to wish for: what a name has of Latin letters and digits, at most
/// the 64 the server takes. It picks another if this one is empty or taken.
fn slug_from_name(name: &str) -> String {
	let mut out = String::new();
	let mut prev_dash = false;
	for ch in name.trim().chars() {
		if ch.is_ascii_alphanumeric() {
			out.push(ch.to_ascii_lowercase());
			prev_dash = false;
		} else if !prev_dash && !out.is_empty() {
			out.push('-');
			prev_dash = true;
		}
	}
	out.truncate(64);
	out.trim_matches('-').to_owned()
}

/// Registered Verily Apps and new-app registration.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let apps = use_visit_query(ListMyApps {});
	let navigation = navigation.clone();
	chrome::Page::builder()
		.children(
			Fragment::new().with(
				View()
					.class("w-full max-w-2xl self-center flex flex-col gap-6")
					.child(
						View()
							.class("flex flex-col gap-1")
							.child(chrome::Heading(l10n.apps_title(), None))
							.child(sketches::underline(110.0, 701, verily_ink::INK_TONE)),
					)
					.child(
						View()
							.class("flex flex-col gap-1")
							.child(chrome::Body(l10n.apps_intro_body()))
							.child(chrome::OutsideLink(
								l10n.apps_guide_steps(),
								chrome::APP_GUIDE,
							)),
					)
					.child(registration(navigation.clone(), create_app))
					.child(
						View()
							.class(theme::STACK)
							.child(WiredDivider::builder().seed(715).theme(theme::PEN).build())
							.child(chrome::Title(l10n.apps_list_heading()))
							.child(
								View()
									.class("w-full min-w-0")
									.child(Show(
										move || apps.is_loading(),
										move || chrome::Loading(l10n.apps_loading()),
									))
									.child(Show(
										move || apps.is_error(),
										move || {
											chrome::Failed(
												l10n.apps_load_failed_title(),
												l10n.dialog_retry(),
												move || {
													apps.refetch();
												},
											)
										},
									))
									.child(Show(
										move || apps.data().is_some_and(|rows| rows.is_empty()),
										move || {
											chrome::Empty(
												l10n.apps_empty_title(),
												l10n.apps_empty_body(),
												None,
											)
										},
									))
									.child(
										For(
											move || apps.data().unwrap_or_default(),
											|row: &VerilyAppRow| row.id.clone(),
											move |row| AppCard(navigation.clone(), row),
										)
										.class(theme::STACK),
									),
							),
					),
			),
		)
		.build()
}

#[derive(Clone)]
struct Credentials {
	app_id: String,
	name: String,
	key: String,
	secret: String,
}

/// What takes the form's place once an App is registered. Moving on to the
/// next step drops the credentials.
#[derive(Clone)]
enum Registered {
	Save(Credentials),
	Next { app_id: String, name: String },
}

// As on the App detail page, avoid offline replay and idempotency receipts
// for a response containing credentials.
async fn create_app(input: CreateApp) -> Result<Credentials, FnError> {
	let result = call_with(input, CallOptions::new()).await?;
	Ok(Credentials {
		app_id: result.app.id,
		name: result.app.name,
		key: result.api_key_once,
		secret: result.webhook_secret_once,
	})
}

fn registration<F>(
	navigation: Navigation,
	create: impl Fn(CreateApp) -> F + Send + Sync + 'static,
) -> Element
where
	F: Future<Output = Result<Credentials, FnError>> + Send + 'static,
{
	let l10n = use_l10n();
	let registered = remember("apps.create.once", || None::<Registered>);
	let visit = crate::partner_visit_active();
	match registered.get() {
		Some(Registered::Save(credentials)) => return save_both(credentials, registered),
		Some(Registered::Next { app_id, name }) => return next_steps(navigation, app_id, &name),
		None => {}
	}
	let name = remember("apps.create.name", String::new);
	let webhook = remember("apps.create.webhook", String::new);
	let problems = remember("apps.create.problems", Problems::default);
	let failed = remember("apps.create.failed", || None::<&'static str>);
	let name_field = FocusRequest::new();
	// Only the visit owns the reveal. The mutation cache gets no credentials
	// and a late response writes to a disposed signal after navigation.
	let scope = MutationScope::new(move |input| {
		let response = create(input);
		async move {
			let credentials = response.await?;
			if visit.try_get() == Some(true) {
				name.set(String::new());
				webhook.set(String::new());
				registered.set(Some(Registered::Save(credentials)));
			}
			Ok::<(), FnError>(())
		}
	})
	.with_retry(false)
	.with_on_error(move |args| {
		// The answer to an earlier press can get lost. Its App is there, so
		// the list below has to show it.
		if args.error.message() == DUPLICATE_NAME {
			drop(args.client.invalidate_scope(&query_scope::<ListMyApps>()));
		}
		if visit.try_get() == Some(true) {
			let mut wrong = problems.get_untracked();
			let otherwise = l10n.apps_register_failed();
			failed.set(wrong.refuse(l10n, &args.error, otherwise));
			problems.set(wrong);
		}
	})
	.with_on_success_async(|args| async move {
		args.client
			.invalidate_scope(&query_scope::<ListMyApps>())
			.await;
	});
	let register = mutation("apps.create.register", scope);
	let pending = register.is_pending();
	// What was wrong is what somebody sends again now. If it still is, a screen
	// reader says so again once it's back.
	let wrong = if pending {
		Problems::default()
	} else {
		problems.get()
	};
	chrome::Card(
		707,
		Fragment::new()
			.with(chrome::Title(l10n.apps_register_heading()))
			.with(
				chrome::Field::builder()
					.label(l10n.apps_name_label())
					.placeholder(l10n.apps_name_hint())
					.value(name.get())
					.on_change(move |next| {
						name.set(next.to_owned());
						corrected(problems, |wrong| &mut wrong.name);
					})
					.disabled(pending)
					.seed(709)
					.error(wrong.name)
					.focus(Some(name_field))
					.build(),
			)
			.with(
				chrome::Field::builder()
					.label(l10n.apps_webhook_label())
					.placeholder(l10n.apps_webhook_hint())
					.value(webhook.get())
					.on_change(move |next| {
						webhook.set(next.to_owned());
						corrected(problems, |wrong| &mut wrong.webhook);
					})
					.disabled(pending)
					.seed(711)
					.error(wrong.webhook)
					.build(),
			)
			.with(chrome::Muted(l10n.apps_webhook_optional()))
			.with(if pending {
				chrome::Waiting(l10n.apps_register(), true)
			} else {
				chrome::Primary(
					l10n.apps_register(),
					move || {
						if visit.try_get() != Some(true) || register.is_pending() {
							return;
						}
						failed.set(None);
						let trimmed = name.get().trim().to_owned();
						if let Some(wrong) = check_name(l10n, &trimmed) {
							problems.update(|found| found.name = Some(wrong));
							name_field.request();
							return;
						}
						let url = webhook.get();
						let url = url.trim();
						register.mutate(CreateApp {
							slug: slug_from_name(&trimmed),
							name: trimmed,
							webhook_url: (!url.is_empty()).then(|| url.to_owned()),
						});
					},
					false,
					713,
				)
			})
			.with(
				failed
					.get()
					.map(|why| chrome::Body(why).role(AriaRole::Alert)),
			),
	)
}

/// A new App's key and signing secret, shown together this once.
fn save_both(credentials: Credentials, registered: RwSignal<Option<Registered>>) -> Element {
	let l10n = use_l10n();
	let Credentials {
		app_id,
		name,
		key,
		secret,
	} = credentials;
	chrome::Card(
		703,
		Fragment::new()
			.with(chrome::Title(l10n.apps_key_title()))
			.with(chrome::Body(l10n.apps_key_warning()))
			.with(chrome::Muted(l10n.apps_key_body(&name)))
			.with(copyable_code(
				key,
				l10n.apps_key_title(),
				l10n.apps_key_copy(),
				717,
			))
			.with(WiredDivider::builder().seed(704).theme(theme::PEN).build())
			.with(chrome::Title(l10n.apps_secret_title()))
			.with(chrome::Body(l10n.apps_secret_warning()))
			.with(chrome::Muted(l10n.apps_secret_body(&name)))
			.with(copyable_code(
				secret,
				l10n.apps_secret_title(),
				l10n.apps_secret_copy(),
				719,
			))
			.with(WiredDivider::builder().seed(706).theme(theme::PEN).build())
			.with(chrome::Quiet(
				l10n.apps_keys_saved(),
				move || {
					registered.set(Some(Registered::Next {
						app_id: app_id.clone(),
						name: name.clone(),
					}))
				},
				false,
				705,
			)),
	)
}

/// What a new App still needs before it can confirm anything: an action that
/// asks for it, and a return address so people can link their accounts.
fn next_steps(navigation: Navigation, app_id: String, name: &str) -> Element {
	let l10n = use_l10n();
	let settings = navigation.clone();
	chrome::Card(
		721,
		Fragment::new()
			.with(chrome::Title(l10n.apps_next_title(name)))
			.with(chrome::Body(l10n.apps_next_body(l10n.do_proof_app())))
			.with(chrome::Primary(
				l10n.hub_post_action(),
				post_action(navigation),
				false,
				723,
			))
			.with(chrome::Muted(l10n.apps_next_return(name)))
			.with(chrome::Quiet(
				l10n.apps_next_return_open(),
				move || {
					settings.navigate(AppDetail {
						app: app_id.clone(),
					})
				},
				false,
				725,
			)),
	)
}

/// What's wrong with each field of an App, as a press or the server found it. It
/// stays until that field changes or is saved, whatever else happens on the page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Problems {
	pub name: Option<FieldError>,
	pub webhook: Option<FieldError>,
	pub redirect: Option<FieldError>,
}

/// Ties what's wrong with an App's name to its field.
const NAME_PROBLEM: &str = "app-name-problem";

impl Problems {
	/// Adds what the server refused, in the words of [`refusal`]. If that's about
	/// none of the fields, it returns the words instead, for the button to say.
	///
	/// Whoever sent it may be somewhere else by now, so the focus stays there and
	/// a screen reader says the words at once.
	pub fn refuse(
		&mut self,
		l10n: L10n,
		error: &FnError,
		otherwise: &'static str,
	) -> Option<&'static str> {
		let why = refusal(l10n, error, otherwise);
		let (field, id) = match error.message() {
			DUPLICATE_NAME | "nameRequired" | "nameTooLong" | "nameUnsafe" => {
				(&mut self.name, NAME_PROBLEM)
			}
			"invalidWebhookUrl" | "webhookUrlTooLong" => (&mut self.webhook, "app-webhook-refused"),
			"invalidRedirectUri" => (&mut self.redirect, "app-return-address-refused"),
			_ => return Some(why),
		};
		*field = Some(FieldError {
			id: id.into(),
			text: why.into(),
			alert: true,
		});
		None
	}
}

/// Takes away what was wrong with a `field` that changes.
pub(super) fn corrected(
	problems: RwSignal<Problems>,
	field: fn(&mut Problems) -> &mut Option<FieldError>,
) {
	let mut left = problems.get_untracked();
	if field(&mut left).take().is_some() {
		problems.set(left);
	}
}

/// What is wrong with an App's trimmed name, if anything. The press that finds
/// it takes the focus to the field, and a screen reader says it there.
pub(super) fn check_name(l10n: L10n, name: &str) -> Option<FieldError> {
	let why = if name.is_empty() {
		l10n.apps_name_required()
	} else if name.chars().count() > NAME_LENGTH {
		l10n.apps_name_too_long()
	} else {
		return None;
	};
	Some(FieldError {
		id: NAME_PROBLEM.into(),
		text: why.into(),
		alert: false,
	})
}

/// The server's code for a name that another App of this creator has.
const DUPLICATE_NAME: &str = "duplicateAppName";

/// The words for a change the server refused, when it said what to correct.
pub(super) fn refusal(l10n: L10n, error: &FnError, otherwise: &'static str) -> &'static str {
	match error.message() {
		"nameRequired" => l10n.apps_name_required(),
		"nameTooLong" => l10n.apps_name_too_long(),
		"nameUnsafe" => l10n.settings_name_unsafe(),
		"invalidWebhookUrl" => l10n.apps_webhook_invalid(),
		"webhookUrlTooLong" => l10n.apps_webhook_too_long(),
		"invalidRedirectUri" => l10n.apps_redirect_invalid(),
		DUPLICATE_NAME => l10n.apps_name_taken(),
		"secretChanged" => l10n.apps_secret_changed(),
		"tooManyTests" => l10n.apps_test_limit(),
		"webhookMissing" => l10n.apps_delivery_no_webhook(),
		"webhookSecretMissing" => l10n.apps_delivery_no_secret(),
		"webhooksUnavailable" => l10n.apps_delivery_unavailable(),
		"keyLimit" => l10n.apps_key_limit(),
		"duplicateRedirectUri" => l10n.apps_redirect_duplicate(),
		"appInactive" => l10n.apps_revoked_notice(),
		// The key or the address, on a page that was open for a while.
		"notFound" => l10n.error_not_found(),
		_ => otherwise,
	}
}

#[component]
fn AppCard(navigation: Navigation, row: VerilyAppRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let id = row.id.clone();
	let label = l10n.apps_manage(&row.name);
	let status = app_status(&row);
	chrome::Card(
		seed,
		Fragment::new().with(
			View()
				.class("flex flex-row flex-wrap items-center justify-between gap-3")
				.child(
					View()
						.class("grow shrink basis-40 min-w-0 gap-2")
						.child(chrome::Title(row.name))
						.child(status),
				)
				// The button aligns itself to the top; this centres it.
				.child(View().class("min-w-0 max-w-full").child(chrome::Quiet(
					label,
					move || navigation.navigate(AppDetail { app: id.clone() }),
					false,
					seed + 1,
				))),
		),
	)
}

/// Whether an App still works, in words. A chip would read as one more
/// button, and none of the colour roles means revoked. An App that is stopped
/// for safety needs its owner's attention, so that one has a review's chip.
pub(super) fn app_status(app: &VerilyAppRow) -> Element {
	let l10n = use_l10n();
	if !app.active {
		chrome::Muted(l10n.apps_status_revoked())
	} else if app.stopped {
		chrome::Chip(
			Role::Review,
			l10n.apps_status_stopped(),
			chrome::seed_for(&app.id),
		)
	} else {
		chrome::Label(l10n.apps_status_active())
	}
}

fn code_style() -> String {
	format!(
		"w-full min-w-0 max-w-full text-sm leading-[1.45] font-[var(--mono)] font-semibold {}",
		theme::ink()
	)
}

pub(super) fn plain_code(value: String) -> Element {
	Text(value).class(code_style())
}

// The web page inherits overflow-wrap: anywhere. Native labels can't always
// be selected, so let a read-only field grow to fit the original value.
pub(super) fn selectable_code(value: String, label: &str) -> Element {
	if cfg!(feature = "native") {
		TextArea()
			.value(value)
			.read_only(true)
			.autocorrect(false)
			.autocomplete("off")
			.aria_label(label)
			.class(code_style())
	} else {
		plain_code(value)
	}
}

/// A credential shown once, with a button that copies it.
pub(crate) fn copyable_code(value: String, label: &str, copy: &str, seed: i64) -> Element {
	View()
		.class(theme::STACK)
		.child(selectable_code(value.clone(), label))
		.child(chrome::CopyButton(value, copy, None, seed))
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};
	use std::sync::{Arc, Mutex};

	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::{Finder, WidgetTester};

	use super::*;
	use crate::follow::tests::Led;
	use crate::partner_test::{
		ButtonState, Visit, assert_link, button, credential_count, tester, wrong,
	};
	use crate::routes::Route;
	use crate::test_runtime;

	fn credentials() -> Credentials {
		Credentials {
			app_id: "my-demo-id".into(),
			name: "My Demo".into(),
			key: "synthetic-app-key".into(),
			secret: "synthetic-signing-secret".into(),
		}
	}

	#[test]
	fn a_long_name_still_makes_a_slug_the_server_takes() {
		assert_eq!(slug_from_name(" My  Demo! "), "my-demo");
		let slug = slug_from_name(&"Birds ".repeat(13));
		assert_eq!(slug, "birds-".repeat(11).get(..64).unwrap());
	}

	#[test]
	fn registration_survives_rebuilds_retries_once_and_dismisses_both_credentials() {
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let nav = navigation.clone();
		let calls = Arc::new(AtomicUsize::new(0));
		let seen = calls.clone();
		let mut ui = tester(move || {
			let seen = seen.clone();
			registration(nav.clone(), move |input| {
				assert_eq!(input.name, "My Demo");
				assert_eq!(input.slug, "my-demo");
				std::future::ready(match seen.fetch_add(1, Ordering::SeqCst) {
					0 => {
						assert_eq!(input.webhook_url, None);
						Err(FnError::Server("private diagnostic".into()))
					}
					1 => {
						assert_eq!(
							input.webhook_url.as_deref(),
							Some("https://example.com/hook")
						);
						Ok(credentials())
					}
					_ => panic!("duplicate registration"),
				})
			})
		});
		for label in ["App name", "Webhook address"] {
			assert!(ui.find(&Finder::text(label)).is_ok());
			assert!(ui.find(&Finder::label(label)).is_ok());
		}
		ui.resize(390.0, 1800.0).unwrap();
		let submit = button("Register App");
		ui.tap(&submit).unwrap();
		test_runtime::settle();
		assert!(ui.find(&Finder::text("Name your app.")).is_ok());
		assert_eq!(calls.load(Ordering::SeqCst), 0);
		ui.enter_text(&Finder::label("App name"), " My Demo ")
			.unwrap();
		ui.pump();
		assert!(ui.find_all(&Finder::text("Name your app.")).is_empty());
		ui.tap(&submit).unwrap();
		ui.pump();
		let state = |ui: &WidgetTester| ButtonState::of(&ui.find(&submit).unwrap());
		assert_eq!(state(&ui), ButtonState::BUSY);
		// Another press sends nothing. A phone's button doesn't even take it.
		let _ = ui.tap(&submit);
		test_runtime::settle();
		ui.pump();
		assert_eq!(calls.load(Ordering::SeqCst), 1);
		assert!(ui.tree().contains("We couldn't register your app"));
		assert!(!ui.tree().contains("private diagnostic"));
		ui.enter_text(
			&Finder::label("Webhook address"),
			" https://example.com/hook ",
		)
		.unwrap();
		ui.tap(&submit).unwrap();
		assert_eq!(state(&ui), ButtonState::BUSY);
		test_runtime::settle();
		ui.pump();
		assert_eq!(calls.load(Ordering::SeqCst), 2);
		assert!(ui.find_all(&submit).is_empty());
		for (label, value) in [
			("Save your app key", credentials().key),
			("Save your signing secret", credentials().secret),
		] {
			assert_eq!(credential_count(&ui, label, &value), 1);
		}
		ui.tap(&button("I've saved both")).unwrap();
		ui.pump();
		for (label, value) in [
			("Save your app key", credentials().key),
			("Save your signing secret", credentials().secret),
		] {
			assert_eq!(credential_count(&ui, label, &value), 0);
			assert!(!ui.tree().contains(&value));
		}
		// The next step takes the form's place, and leads out of the page.
		assert!(ui.find(&Finder::text("My Demo is registered")).is_ok());
		assert!(ui.tree().contains("tick “App confirms”"));
		assert!(ui.find_all(&submit).is_empty());
		ui.tap(&button("Add a return address")).unwrap();
		assert_eq!(
			navigation.current(),
			Route::AppDetail(AppDetail {
				app: "my-demo-id".into()
			})
		);
		ui.tap(&button("Post an action")).unwrap();
		assert_eq!(navigation.current(), Route::NewAction);
	}

	#[test]
	fn the_page_leads_to_the_steps_for_setting_up_an_app() {
		test_runtime::install();
		let shared = crate::Shared::new();
		let navigation = Navigation::new(Route::Apps);
		let mut ui = tester(move || {
			shared.provide();
			crate::route(&shared, &navigation)
		});
		ui.resize(390.0, 6000.0).unwrap();
		ui.pump();
		let steps = "How to set up an App, step by step";
		assert_link(&ui, steps, chrome::APP_GUIDE);
	}

	fn register(answer: fn() -> Result<Credentials, FnError>) -> WidgetTester {
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let mut ui =
			tester(move || registration(navigation.clone(), move |_| std::future::ready(answer())));
		ui.resize(390.0, 1800.0).unwrap();
		ui.enter_text(&Finder::label("App name"), "My Demo")
			.unwrap();
		ui.tap(&button("Register App")).unwrap();
		test_runtime::settle();
		ui.pump();
		ui
	}

	#[test]
	fn a_new_key_and_secret_each_have_a_copy_button_that_can_fail_alone() {
		let failed = Finder::text("That didn't copy. Select the text instead.");
		let mut ui = register(|| Ok(credentials()));
		assert!(ui.find_all(&failed).is_empty());
		// A test has no clipboard, so each copy fails and the text must stay.
		for (count, copy) in [(1, "Copy key"), (2, "Copy secret")] {
			ui.tap(&button(copy)).unwrap();
			test_runtime::settle();
			ui.pump();
			assert_eq!(ui.find_all(&failed).len(), count);
		}
		for (label, value) in [
			("Save your app key", credentials().key),
			("Save your signing secret", credentials().secret),
		] {
			assert_eq!(credential_count(&ui, label, &value), 1);
		}
	}

	#[test]
	fn the_webhook_address_is_only_in_its_field() {
		const URL: &str = "https://hiker.example/verily";
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let mut ui = tester(move || registration(navigation.clone(), |_| std::future::pending()));
		let field = Finder::aria_role(AriaRole::TextBox, "Webhook address");
		ui.enter_text(&field, URL).unwrap();
		ui.pump();
		let field = ui.find(&field).unwrap();
		assert_eq!(field.props.value.as_deref(), Some(URL));
		assert!(ui.find_all(&Finder::text(URL)).is_empty());
	}

	#[test]
	fn a_name_without_a_latin_letter_is_sent_as_typed() {
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let mut ui = tester(move || {
			registration(navigation.clone(), |input| {
				assert_eq!((input.name.as_str(), input.slug.as_str()), ("日本語", ""));
				std::future::ready(Ok(Credentials {
					name: input.name,
					..credentials()
				}))
			})
		});
		ui.resize(390.0, 1800.0).unwrap();
		ui.enter_text(&Finder::label("App name"), " 日本語 ")
			.unwrap();
		ui.tap(&button("Register App")).unwrap();
		test_runtime::settle();
		ui.pump();
		ui.tap(&button("I've saved both")).unwrap();
		ui.pump();
		assert!(ui.find(&Finder::text("日本語 is registered")).is_ok());
	}

	#[test]
	fn a_name_over_80_characters_is_explained_and_never_sent() {
		let too_long = Finder::text("Keep the name to 80 characters or fewer.");
		let submit = button("Register App");
		test_runtime::install();
		// One, three, and four bytes each.
		for letter in ["a", "腹", "𠮷"] {
			let navigation = Navigation::new(Route::Apps);
			let calls = Arc::new(AtomicUsize::new(0));
			let seen = calls.clone();
			let mut ui = tester(move || {
				let seen = seen.clone();
				registration(navigation.clone(), move |_| {
					seen.fetch_add(1, Ordering::SeqCst);
					std::future::pending()
				})
			});
			ui.resize(390.0, 1800.0).unwrap();
			let field = Finder::label("App name");
			ui.enter_text(&field, letter.repeat(81)).unwrap();
			ui.tap(&submit).unwrap();
			test_runtime::settle();
			ui.pump();
			assert_eq!(calls.load(Ordering::SeqCst), 0, "{letter}: sent");
			assert_eq!(ui.find_all(&too_long).len(), 1, "{letter}: not explained");

			ui.enter_text(&field, format!(" {} ", letter.repeat(80)))
				.unwrap();
			ui.pump();
			assert!(ui.find_all(&too_long).is_empty());
			ui.tap(&submit).unwrap();
			test_runtime::settle();
			assert_eq!(calls.load(Ordering::SeqCst), 1, "{letter}: not sent");
		}
	}

	/// The answer to an earlier press can get lost, and its App isn't in the
	/// list yet.
	#[test]
	fn a_name_the_creator_already_uses_is_explained_and_the_list_is_read_again() {
		let key = || (query_scope::<ListMyApps>(), ListMyApps {}.into());
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let client = Arc::new(Mutex::new(None));
		let seen = client.clone();
		let mut ui = tester(move || {
			*seen.lock().unwrap() = Some(use_query_client());
			registration(navigation.clone(), |_| {
				std::future::ready(Err(FnError::Server("duplicateAppName".into())))
			})
		});
		ui.resize(390.0, 1800.0).unwrap();
		let client = client.lock().unwrap().clone().unwrap();
		let (scope, args) = key();
		client.set_query_data(&scope, args, Vec::new());
		ui.enter_text(&Finder::label("App name"), "My Demo")
			.unwrap();
		ui.tap(&button("Register App")).unwrap();
		test_runtime::settle();
		ui.pump();
		let words = Finder::text("You already have an App with this name.");
		assert_eq!(ui.find_all(&words).len(), 1, "{}", ui.tree());
		let (scope, args) = key();
		let list = client.get_query_state(&scope, &args).unwrap();
		assert!(list.meta.is_invalidated);
	}

	const NAME: &str = "App name";
	const WEBHOOK: &str = "Webhook address";
	const REGISTER: &str = "Register App";
	const NAMELESS: &str = "Name your app.";
	const TOO_LONG: &str = "Keep the name to 80 characters or fewer.";
	const TAKEN: &str = "You already have an App with this name.";
	const UNSAFE: &str =
		"Part of that name can't be shown. Type it yourself instead of pasting it.";
	const BAD_WEBHOOK: &str = "Use an https address on a public website: the standard port, no password, and no #fragment. Local, private, and internal addresses can't receive webhooks.";
	const FAILED: &str =
		"We couldn't register your app. Check its name and your connection, then try again.";

	/// The form, and how often it was sent. The server always refuses with `error`.
	fn refusing(error: FnError) -> (WidgetTester, Arc<AtomicUsize>) {
		refusing_in_turn(vec![error])
	}

	/// The same with each of `errors` in turn, and then with the last one.
	fn refusing_in_turn(errors: Vec<FnError>) -> (WidgetTester, Arc<AtomicUsize>) {
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let sent = Arc::new(AtomicUsize::new(0));
		let count = sent.clone();
		let mut ui = tester(move || {
			let (count, errors) = (count.clone(), errors.clone());
			registration(navigation.clone(), move |_| {
				let turn = count.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err(errors[turn.min(errors.len() - 1)].clone()))
			})
		});
		ui.resize(390.0, 1800.0).unwrap();
		(ui, sent)
	}

	fn write(ui: &mut WidgetTester, field: &str, text: &str) {
		ui.enter_text(&Finder::label(field), text).unwrap();
	}

	fn press_register(ui: &mut WidgetTester) {
		ui.tap(&button(REGISTER)).unwrap();
		test_runtime::settle();
		ui.pump();
	}

	fn alerts(ui: &WidgetTester, words: &str) -> bool {
		ui.find(&Finder::aria_role(AriaRole::Alert, words)).is_ok()
	}

	#[test]
	fn a_name_found_wrong_at_the_press_says_so_in_its_field_and_takes_the_focus_there() {
		for (name, why) in [
			("", NAMELESS),
			("  ", NAMELESS),
			("é".repeat(81).as_str(), TOO_LONG),
		] {
			let (mut ui, sent) = refusing(FnError::Network("offline".into()));
			write(&mut ui, NAME, name);
			write(&mut ui, WEBHOOK, "https://hiker.example/hook");
			let mut last = None;
			for _ in 0..2 {
				press_register(&mut ui);
				assert_eq!(wrong(&ui, NAME).as_deref(), Some(why), "{name}");
				assert_eq!(wrong(&ui, WEBHOOK), None, "{name}");
				// Every press leads there, and that alone makes a screen reader say it.
				let asked = ui.find(&Finder::label(NAME)).unwrap().props.focus_request;
				assert!(asked > last, "{name}");
				last = asked;
				assert!(!alerts(&ui, why), "{name}");
			}
			assert_eq!(sent.load(Ordering::SeqCst), 0, "{name}");

			write(&mut ui, WEBHOOK, "https://hiker.example/other");
			assert_eq!(wrong(&ui, NAME).as_deref(), Some(why), "{name}");
			write(&mut ui, NAME, "Hiker");
			assert_eq!(wrong(&ui, NAME), None, "{name}");
		}
	}

	#[test]
	fn what_the_server_refuses_about_a_field_stands_there_until_that_field_changes() {
		for (code, field, other, why) in [
			("duplicateAppName", NAME, WEBHOOK, TAKEN),
			("nameRequired", NAME, WEBHOOK, NAMELESS),
			("nameTooLong", NAME, WEBHOOK, TOO_LONG),
			("nameUnsafe", NAME, WEBHOOK, UNSAFE),
			("invalidWebhookUrl", WEBHOOK, NAME, BAD_WEBHOOK),
			(
				"webhookUrlTooLong",
				WEBHOOK,
				NAME,
				"Keep the webhook address to 512 characters or fewer.",
			),
		] {
			let (mut ui, sent) = refusing(FnError::Invalid(code.into()));
			write(&mut ui, NAME, "Hiker");
			write(&mut ui, WEBHOOK, "http://hiker.example/hook");
			for times in 1..=2 {
				press_register(&mut ui);
				assert_eq!(sent.load(Ordering::SeqCst), times, "{code}");
				assert_eq!(wrong(&ui, field).as_deref(), Some(why), "{code}");
				assert_eq!(wrong(&ui, other), None, "{code}");
				// They may be somewhere else by now, so only the words come to them.
				assert!(alerts(&ui, why), "{code}");
				assert!(Led::default().stays(&ui), "{code}");
			}
			write(&mut ui, other, "https://hiker.example");
			assert_eq!(wrong(&ui, field).as_deref(), Some(why), "{code}");
			write(&mut ui, field, "https://hiker.example/verily");
			assert_eq!(wrong(&ui, field), None, "{code}");
			assert!(!ui.tree().contains(why), "{code}");
		}
	}

	#[test]
	fn a_refused_address_keeps_its_words_while_the_name_is_wrong_too() {
		let (mut ui, sent) = refusing(FnError::Invalid("invalidWebhookUrl".into()));
		write(&mut ui, NAME, "Hiker");
		write(&mut ui, WEBHOOK, "http://hiker.example/hook");
		press_register(&mut ui);
		write(&mut ui, NAME, "");
		press_register(&mut ui);
		assert_eq!(sent.load(Ordering::SeqCst), 1);
		assert_eq!(wrong(&ui, NAME).as_deref(), Some(NAMELESS));
		assert_eq!(wrong(&ui, WEBHOOK).as_deref(), Some(BAD_WEBHOOK));
		write(&mut ui, NAME, "Hiker");
		assert_eq!(wrong(&ui, NAME), None);
		assert_eq!(wrong(&ui, WEBHOOK).as_deref(), Some(BAD_WEBHOOK));
	}

	/// The server looks at the characters of the name first, so its answer says
	/// nothing about the address that it refused before.
	#[test]
	fn a_refusal_leaves_what_is_wrong_with_the_other_field() {
		let (mut ui, sent) = refusing_in_turn(vec![
			FnError::Invalid("invalidWebhookUrl".into()),
			FnError::Invalid("nameUnsafe".into()),
			FnError::Network("offline".into()),
		]);
		write(&mut ui, NAME, "Hiker");
		write(&mut ui, WEBHOOK, "http://hiker.example/hook");
		press_register(&mut ui);
		assert_eq!(wrong(&ui, NAME), None);
		write(&mut ui, NAME, "Walker\u{202e}");
		for failed in [false, true] {
			ui.tap(&button(REGISTER)).unwrap();
			ui.pump();
			// A screen reader says what's still wrong once it's back.
			assert_eq!((wrong(&ui, NAME), wrong(&ui, WEBHOOK)), (None, None));
			test_runtime::settle();
			ui.pump();
			assert_eq!(wrong(&ui, NAME).as_deref(), Some(UNSAFE), "{failed}");
			assert_eq!(wrong(&ui, WEBHOOK).as_deref(), Some(BAD_WEBHOOK));
			assert_eq!(alerts(&ui, FAILED), failed);
		}
		assert_eq!(sent.load(Ordering::SeqCst), 3);
		write(&mut ui, WEBHOOK, "https://hiker.example/hook");
		assert_eq!(wrong(&ui, NAME).as_deref(), Some(UNSAFE));
		assert_eq!(wrong(&ui, WEBHOOK), None);
	}

	#[test]
	fn a_refusal_that_is_about_no_field_stays_at_the_button() {
		let limited = FnError::Refused {
			status: 429,
			code: "rate_limited".into(),
			message: "private diagnostic".into(),
			retry_after: None,
		};
		for error in [
			FnError::Network("offline".into()),
			FnError::Server("backendUnavailable".into()),
			limited,
		] {
			let (mut ui, _) = refusing(error);
			write(&mut ui, NAME, "Hiker");
			press_register(&mut ui);
			let below = |ui: &WidgetTester| {
				assert!(alerts(ui, FAILED), "{}", ui.tree());
				assert_eq!((wrong(ui, NAME), wrong(ui, WEBHOOK)), (None, None));
				let (button, why) = (button(REGISTER), Finder::text(FAILED));
				ui.find(&why).unwrap().frame.y > ui.find(&button).unwrap().frame.y
			};
			assert!(below(&ui));
			write(&mut ui, NAME, "Hiker 2");
			write(&mut ui, WEBHOOK, "https://hiker.example");
			assert!(below(&ui));

			// The next press is about something else.
			write(&mut ui, NAME, "");
			press_register(&mut ui);
			assert!(!ui.tree().contains(FAILED));
			write(&mut ui, NAME, "Hiker");
			assert!(!ui.tree().contains(FAILED));
		}
	}

	#[test]
	fn a_refusal_that_comes_after_the_visit_is_not_there_on_the_next() {
		let mut page = Visit::open(Route::Apps, |client| {
			let own = ListMyApps {}.into();
			client.set_query_data(&query_scope::<ListMyApps>(), own, Vec::new());
		});
		page.write(NAME, 0, "Hiker");
		page.press(REGISTER, 0);
		page.leave();
		page.answer();
		page.enter();
		assert_eq!(page.shows(FAILED), 0);
		// Somebody who stays hears it.
		page.write(NAME, 0, "Hiker");
		page.press(REGISTER, 0);
		page.answer();
		assert_eq!(page.shows(FAILED), 1);
	}

	#[test]
	fn each_app_opens_from_a_button_with_its_name() {
		test_runtime::install();
		let navigation = Navigation::new(Route::Apps);
		let nav = navigation.clone();
		let mut ui = tester(move || {
			View().children(["Hiker", "Sunrise Run Club"].map(|name| {
				AppCard(
					nav.clone(),
					VerilyAppRow {
						id: slug_from_name(name),
						name: name.into(),
						slug: slug_from_name(name),
						webhook_url: None,
						webhook_signed: true,
						signing_secret_state: None,
						signing_secret_version: None,
						previous_secret_until_unix: None,
						active: name == "Hiker",
						stopped: false,
						key_prefix: String::new(),
						keys: Vec::new(),
						redirect_uris: Vec::new(),
					},
				)
			}))
		});
		assert!(ui.find(&Finder::text("Active")).is_ok());
		assert!(ui.find(&Finder::text("Revoked")).is_ok());
		assert!(ui.find(&button("Manage Hiker")).is_ok());
		ui.tap(&button("Manage Sunrise Run Club")).unwrap();
		assert_eq!(
			navigation.current(),
			Route::AppDetail(AppDetail {
				app: "sunrise-run-club".into()
			})
		);
	}

	#[test]
	fn a_stopped_app_says_so_in_place_of_active_unless_it_is_revoked() {
		const STOPPED: &str = "Stopped for safety";
		test_runtime::install();
		for (active, said) in [(true, STOPPED), (false, "Revoked")] {
			let mut ui = tester(move || {
				AppCard(
					Navigation::new(Route::Apps),
					VerilyAppRow {
						id: "hiker".into(),
						name: "Hiker".into(),
						slug: "hiker".into(),
						webhook_url: None,
						webhook_signed: true,
						signing_secret_state: None,
						signing_secret_version: None,
						previous_secret_until_unix: None,
						active,
						stopped: true,
						key_prefix: String::new(),
						keys: Vec::new(),
						redirect_uris: Vec::new(),
					},
				)
			});
			ui.pump();
			for status in ["Active", "Revoked", STOPPED] {
				let shown = ui.find_all(&Finder::text(status)).len();
				assert_eq!(shown, usize::from(status == said), "{active}: {status}");
			}
		}
	}

	/// This page keeps its own values, apart from the forms for actions.
	#[test]
	fn the_first_action_for_an_app_leaves_the_saved_draft_alone() {
		test_runtime::install();
		let shared = crate::Shared::new();
		let navigation = Navigation::new(Route::Apps);
		let (session, page) = (shared.clone(), navigation.clone());
		let mut ui = tester(move || {
			session.provide();
			let shown = crate::route(&session, &page);
			if page.current() == Route::Apps {
				let registered = remember("apps.create.once", || None::<Registered>);
				if registered.get().is_none() {
					registered.set(Some(Registered::Next {
						app_id: "my-demo-id".into(),
						name: "My Demo".into(),
					}));
				}
			}
			shown
		});
		let forms = shared.cache.lock().unwrap().state.clone();
		let saved = forms.signal("editor.new.0.saved", || None::<String>);
		saved.set(Some("river".into()));
		ui.resize(390.0, 6000.0).unwrap();
		ui.pump();
		ui.tap(&button("Post an action")).unwrap();
		ui.pump();
		assert_eq!(navigation.current(), Route::NewAction);
		assert!(ui.find(&Finder::text("New action")).is_ok());
	}

	#[test]
	fn back_never_restores_credentials_or_accepts_a_late_response() {
		test_runtime::install();
		Owner::new().with(|| {
			let shared = crate::Shared::new();
			shared.provide();
			use_query_client().set_query_data(
				&query_scope::<ListMyApps>(),
				ListMyApps {}.into(),
				Vec::new(),
			);
			let navigation = Navigation::new(Route::Apps);
			let reveal = || remember("apps.create.once", || None::<Registered>);
			let _ = crate::route(&shared, &navigation);
			let original = reveal();
			original.set(Some(Registered::Save(credentials())));
			let _ = crate::route(&shared, &navigation);
			assert!(reveal().get().is_some());
			navigation.navigate(Route::Index);
			assert!(navigation.back());
			let _ = crate::route(&shared, &navigation);
			assert!(original.try_get().is_none());
			assert!(reveal().get().is_none());
		});
	}
}
