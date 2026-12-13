//! Partner Verily Apps list and registration, `/apps`.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextArea;
use leptoskit::prelude::View;
use leptoskit::query::MutationScope;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::CallOptions;
use leptoskit::rpc::client::call_with;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::VerilyAppRow;
use crate::ops::CreateApp;
use crate::ops::ListMyApps;
use crate::routes::AppDetail;
use crate::routes::Navigation;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// Derives a URL-safe slug from an app display name.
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
	out.trim_matches('-').to_owned()
}

/// Registered Verily Apps and new-app registration.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let apps = use_rpc_query(|| ListMyApps {});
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
					.child(chrome::Body(l10n.apps_intro_body()))
					.child(registration(create_app))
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
	name: String,
	key: String,
	secret: String,
}

// As on the App detail page, avoid offline replay and idempotency receipts
// for a response containing credentials.
async fn create_app(input: CreateApp) -> Result<Credentials, FnError> {
	let result = call_with(input, CallOptions::new()).await?;
	Ok(Credentials {
		name: result.app.name,
		key: result.api_key_once,
		secret: result.webhook_secret_once,
	})
}

fn registration<F>(create: impl Fn(CreateApp) -> F + Send + Sync + 'static) -> Element
where
	F: Future<Output = Result<Credentials, FnError>> + Send + 'static,
{
	let l10n = use_l10n();
	let created = remember("apps.create.once", || None::<Credentials>);
	let visit = crate::partner_visit_active();
	if let Some(credentials) = created.get() {
		return chrome::RoleCard(
			Role::Review,
			703,
			Fragment::new()
				.with(chrome::Title(l10n.apps_key_title()))
				.with(chrome::Body(l10n.apps_key_warning()))
				.with(chrome::Body(l10n.apps_key_body(&credentials.name)))
				.with(selectable_code(credentials.key, l10n.apps_key_title()))
				.with(WiredDivider::builder().seed(704).theme(theme::PEN).build())
				.with(chrome::Title(l10n.apps_secret_title()))
				.with(chrome::Body(l10n.apps_secret_warning()))
				.with(chrome::Body(l10n.apps_secret_body(&credentials.name)))
				.with(selectable_code(
					credentials.secret,
					l10n.apps_secret_title(),
				))
				.with(chrome::Quiet(
					l10n.apps_key_saved(),
					move || created.set(None),
					false,
					705,
				)),
		);
	}
	let name = remember("apps.create.name", String::new);
	let webhook = remember("apps.create.webhook", String::new);
	let name_required = remember("apps.create.name_required", || false);
	// Only the visit owns the reveal. The mutation cache gets no credentials
	// and a late response writes to a disposed signal after navigation.
	let scope = MutationScope::new(move |input| {
		let response = create(input);
		async move {
			let credentials = response.await.map_err(|_| ())?;
			if visit.try_get() == Some(true) {
				name.set(String::new());
				webhook.set(String::new());
				created.set(Some(credentials));
			}
			Ok::<(), ()>(())
		}
	})
	.with_retry(false)
	.with_on_success_async(|args| async move {
		args.client
			.invalidate_scope(&query_scope::<ListMyApps>())
			.await;
	});
	let register = mutation("apps.create.register", scope);
	let pending = register.is_pending();
	let error = if name_required.get() {
		Some(l10n.apps_name_required())
	} else if register.is_error() {
		Some(l10n.apps_register_failed())
	} else {
		None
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
					.on_change(move |next| name.set(next.to_owned()))
					.disabled(pending)
					.seed(709)
					.build(),
			)
			.with(
				chrome::Field::builder()
					.label(l10n.apps_webhook_label())
					.placeholder(l10n.apps_webhook_hint())
					.value(webhook.get())
					.on_change(move |next| webhook.set(next.to_owned()))
					.disabled(pending)
					.seed(711)
					.build(),
			)
			.with(webhook_preview(&webhook.get()))
			.with(chrome::Muted(l10n.apps_webhook_not_sending()))
			.with(chrome::Primary(
				l10n.apps_register(),
				move || {
					if visit.try_get() != Some(true) || register.is_pending() {
						return;
					}
					let trimmed = name.get().trim().to_owned();
					if trimmed.is_empty() {
						name_required.set(true);
						return;
					}
					let url = webhook.get();
					let url = url.trim();
					register.mutate(CreateApp {
						slug: slug_from_name(&trimmed),
						name: trimmed,
						webhook_url: (!url.is_empty()).then(|| url.to_owned()),
					});
					name_required.set(false);
				},
				pending,
				713,
			))
			.with(error.map(|message| chrome::Body(message).role(AriaRole::Alert))),
	)
}

#[component]
fn AppCard(navigation: Navigation, row: VerilyAppRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let id = row.id.clone();
	chrome::Card(
		seed,
		Fragment::new()
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Title(row.name))
					.child(plain_code(row.slug)),
			)
			.with(
				View()
					.class("flex flex-row flex-wrap items-center justify-between gap-3")
					.child(app_status(row.active, seed + 1))
					.child(
						chrome::Quiet::builder()
							.label(l10n.hub_apps_open())
							.on_press(move || navigation.navigate(AppDetail { app: id.clone() }))
							.seed(seed + 2)
							.build(),
					),
			),
	)
}

pub(super) fn app_status(active: bool, seed: i64) -> Element {
	let l10n = use_l10n();
	if active {
		chrome::Label(l10n.apps_status_active())
	} else {
		chrome::Chip(Role::Review, l10n.apps_status_revoked(), seed)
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

pub(super) fn webhook_preview(raw: &str) -> Option<Element> {
	let url = raw.trim();
	(!url.is_empty()).then(|| selectable_code(url.to_owned(), use_l10n().apps_webhook_label()))
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::atomic::{AtomicUsize, Ordering};

	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::partner_test::{button, credential_count, tester};
	use crate::routes::Route;
	use crate::test_runtime;

	fn credentials() -> Credentials {
		Credentials {
			name: "My Demo".into(),
			key: "synthetic-app-key".into(),
			secret: "synthetic-signing-secret".into(),
		}
	}

	#[test]
	fn registration_survives_rebuilds_retries_once_and_dismisses_both_credentials() {
		let calls = Arc::new(AtomicUsize::new(0));
		let seen = calls.clone();
		let mut ui = tester(move || {
			let seen = seen.clone();
			registration(move |input| {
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
		ui.tap(&submit).unwrap();
		ui.pump();
		assert!(ui.tap(&submit).is_err());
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
		assert!(ui.tap(&submit).is_err());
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
		ui.tap(&button("I've saved it")).unwrap();
		ui.pump();
		assert!(ui.find(&submit).is_ok());
		for (label, value) in [
			("Save your app key", credentials().key),
			("Save your signing secret", credentials().secret),
		] {
			assert_eq!(credential_count(&ui, label, &value), 0);
		}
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
			let reveal = || remember("apps.create.once", || None::<Credentials>);
			let _ = crate::route(&shared, &navigation);
			let original = reveal();
			original.set(Some(credentials()));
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
