//! Owner settings for one partner App, including one-time credential reveals.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::use_query_client;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::CallOptions;
use leptoskit::rpc::client::call_with;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;

use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;
use verily_shared::Timestamp;

use super::index::{app_status, copyable_code, plain_code, refusal, selectable_code};
use crate::availability;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::VerilyAppDeliveryRow;
use crate::model::VerilyAppKey;
use crate::model::VerilyAppRow;
use crate::ops::AddAppRedirectUri;
use crate::ops::ListAppDeliveries;
use crate::ops::ListMyApps;
use crate::ops::RemoveAppRedirectUri;
use crate::ops::RevokeAppKey;
use crate::ops::RotateAppKey;
use crate::ops::RotateAppWebhookSecret;
use crate::ops::UpdateApp;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::remember;
use crate::theme;

/// `/apps/:app`.
#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct AppDetail {
	pub app: String,
}

#[derive(Clone)]
enum Change {
	Update(UpdateApp),
	NewKey,
	Add(String),
	Revoke(VerilyAppKey),
	Remove(String),
	RotateSecret,
}

#[derive(Clone)]
enum Panel {
	Ready,
	Confirm(Change),
	Pending,
	Saved,
	Failed(&'static str),
	Key(String),
	Secret(String),
}

// Direct calls keep credentials out of query snapshots, mutation caches,
// offline replay and idempotency receipts. Only this visit holds the answer.
async fn apply(app_id: String, change: Change) -> Result<Panel, FnError> {
	let options = CallOptions::new();
	match change {
		Change::Update(edit) => {
			let updated = call_with(edit, options).await?;
			Ok(if updated.active {
				Panel::Saved
			} else {
				Panel::Ready
			})
		}
		Change::NewKey => {
			let result = call_with(RotateAppKey { app_id }, options).await?;
			Ok(Panel::Key(result.api_key_once))
		}
		Change::Add(uri) => {
			call_with(AddAppRedirectUri { app_id, uri }, options).await?;
			Ok(Panel::Ready)
		}
		Change::Revoke(key) => {
			call_with(
				RevokeAppKey {
					app_id,
					key_id: key.id,
				},
				options,
			)
			.await?;
			Ok(Panel::Ready)
		}
		Change::Remove(uri) => {
			call_with(RemoveAppRedirectUri { app_id, uri }, options).await?;
			Ok(Panel::Ready)
		}
		Change::RotateSecret => {
			let result = call_with(RotateAppWebhookSecret { app_id }, options).await?;
			Ok(Panel::Secret(result.webhook_secret_once))
		}
	}
}

/// Manages one partner Verily App.
#[component]
pub fn Page(route: &AppDetail, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let apps = use_rpc_query(|| ListMyApps {});
	let back = navigation.clone();
	let current = apps
		.data()
		.and_then(|rows| rows.into_iter().find(|r| r.id == route.app));
	let heading = current
		.as_ref()
		.map(|a| a.name.clone())
		.unwrap_or_else(|| l10n.apps_title().into());
	let body = if apps.is_error() {
		chrome::Failed(
			l10n.apps_load_failed_title(),
			l10n.dialog_retry(),
			move || {
				apps.refetch();
			},
		)
	} else if let Some(app) = &current {
		detail(app)
	} else if apps.is_loading() {
		chrome::Loading(l10n.apps_loading())
	} else {
		chrome::Body(l10n.error_not_found())
	};
	chrome::Page(
		Fragment::new().with(
			View()
				.class("w-full max-w-2xl self-center flex flex-col gap-6")
				.child(
					View()
						.class(theme::STACK)
						.child(chrome::Heading(heading, None))
						.children(current.as_ref().map(|app| {
							View()
								.class("flex flex-col gap-2")
								.child(app_status(app.active))
								.child(plain_code(app.slug.clone()))
						}))
						.child(chrome::Quiet(
							l10n.apps_back_to_apps(),
							move || back.navigate(Route::Apps),
							false,
							751,
						)),
				)
				.child(body),
		),
	)
}

fn detail(app: &VerilyAppRow) -> Element {
	let l10n = use_l10n();
	let client = use_query_client();
	let panel = remember("app_detail.panel", || Panel::Ready);
	let visit = crate::partner_visit_active();
	let redirect = remember("app_detail.redirect", String::new);
	let app_id = app.id.clone();
	let submit = move |change| {
		if visit.try_get() != Some(true)
			|| !matches!(
				panel.try_get(),
				Some(Panel::Ready | Panel::Confirm(_) | Panel::Saved | Panel::Failed(_))
			) {
			return;
		}
		panel.set(Panel::Pending);
		let app_id = app_id.clone();
		let client = client.clone();
		Executor::spawn_local(async move {
			let adding = matches!(change, Change::Add(_));
			let result = apply(app_id, change).await;
			// A secret never changes the list. Keep the reveal independent of
			// refetch failures, and settle destructive edits before enabling controls.
			if !matches!(result, Ok(Panel::Secret(_))) {
				client.invalidate_scope(&query_scope::<ListMyApps>()).await;
			}
			if visit.try_get() == Some(true) && matches!(panel.try_get(), Some(Panel::Pending)) {
				if adding && result.is_ok() {
					redirect.set(String::new());
				}
				panel.set(result.unwrap_or_else(|error| {
					Panel::Failed(refusal(l10n, &error, l10n.error_generic()))
				}));
			}
		});
	};
	View()
		.class(theme::STACK)
		.child(controls(app, panel, redirect, submit))
		.child(deliveries(app.id.clone()))
}

fn controls(
	app: &VerilyAppRow,
	panel: RwSignal<Panel>,
	redirect: RwSignal<String>,
	submit: impl Fn(Change) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	if !app.active {
		return View()
			.class(theme::STACK)
			.child(chrome::RoleCard(
				crate::theme::Role::Review,
				750,
				Fragment::new().with(chrome::Body(l10n.apps_revoked_notice())),
			))
			.child(keys(app, panel, submit));
	}
	let mut body = View().class(theme::STACK);
	match panel.get() {
		Panel::Confirm(change) => return confirmation(change, panel, submit),
		Panel::Key(value) => {
			return reveal(
				l10n.apps_key_title(),
				l10n.apps_key_warning(),
				l10n.apps_key_copy(),
				value,
				panel,
			);
		}
		Panel::Secret(value) => {
			return reveal(
				l10n.apps_secret_title(),
				l10n.apps_secret_warning(),
				l10n.apps_secret_copy(),
				value,
				panel,
			);
		}
		Panel::Pending => return chrome::Loading(l10n.apps_loading()),
		Panel::Failed(message) => {
			body = body.child(chrome::Body(message).role(AriaRole::Alert));
		}
		Panel::Saved => {
			body = body.child(chrome::Body(l10n.apps_webhook_saved()).role(AriaRole::Status));
		}
		Panel::Ready => {}
	}
	let revoke = UpdateApp {
		app_id: app.id.clone(),
		name: app.name.clone(),
		webhook_url: app.webhook_url.clone(),
		active: false,
	};
	body.child(webhook(app, panel, submit.clone()))
		.child(keys(app, panel, submit.clone()))
		.child(redirects(app, panel, redirect, submit))
		.child(chrome::Quiet(
			l10n.apps_revoke_app(),
			move || {
				panel.set(Panel::Confirm(Change::Update(revoke.clone())));
			},
			false,
			779,
		))
}

fn reveal(
	title: &str,
	warning: &str,
	copy: &str,
	value: String,
	panel: RwSignal<Panel>,
) -> Element {
	chrome::Card(
		765,
		Fragment::new()
			.with(chrome::Title(title))
			.with(chrome::Muted(warning))
			.with(copyable_code(value, title, copy, 766))
			.with(chrome::Quiet(
				use_l10n().apps_key_saved(),
				move || panel.set(Panel::Ready),
				false,
				767,
			)),
	)
}

fn confirmation(
	change: Change,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let (title, body, label) = match &change {
		Change::Update(edit) if !edit.active => (
			l10n.apps_revoke_app_title(&edit.name),
			l10n.apps_revoke_app_body().into(),
			l10n.apps_revoke_confirm(),
		),
		Change::Update(edit) => (
			l10n.apps_webhook_remove().into(),
			edit.name.clone(),
			l10n.apps_redirect_remove_confirm(),
		),
		Change::Revoke(key) => (
			l10n.apps_revoke_key_title().into(),
			l10n.apps_revoke_key_body(&key.prefix),
			l10n.apps_revoke_confirm(),
		),
		Change::Remove(uri) => (
			l10n.apps_redirect_remove_title().into(),
			l10n.apps_redirect_remove_body(uri),
			l10n.apps_redirect_remove_confirm(),
		),
		Change::RotateSecret => (
			l10n.apps_secret_rotate().into(),
			l10n.apps_secret_help().into(),
			l10n.apps_secret_rotate(),
		),
		Change::Add(_) | Change::NewKey => {
			unreachable!("only destructive changes require confirmation")
		}
	};
	chrome::Card(
		781,
		Fragment::new()
			.with(chrome::Title(title))
			.with(chrome::Body(body))
			.with(chrome::Quiet(
				l10n.dialog_cancel(),
				move || panel.set(Panel::Ready),
				false,
				783,
			))
			.with(chrome::Primary(
				label,
				move || submit(change.clone()),
				false,
				785,
			)),
	)
}

fn webhook(
	app: &VerilyAppRow,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let name = remember("app_detail.name", || app.name.clone());
	let webhook = remember("app_detail.webhook", || {
		app.webhook_url.clone().unwrap_or_default()
	});
	let app_id = app.id.clone();
	let configured = app.webhook_url.is_some();
	chrome::Card(
		753,
		Fragment::new()
			.with(chrome::Title(l10n.apps_webhook_heading()))
			.with(chrome::Muted(l10n.apps_webhook_body()))
			.with(chrome::Field(
				l10n.apps_name_label(),
				name.get(),
				move |next| name.set(next.to_owned()),
				None,
				false,
				755,
				None,
			))
			.with(chrome::Field(
				l10n.apps_webhook_label(),
				webhook.get(),
				move |next| webhook.set(next.to_owned()),
				Some(l10n.apps_webhook_hint().into()),
				false,
				757,
				None,
			))
			.with(chrome::Primary(
				l10n.apps_webhook_save(),
				move || {
					let raw = webhook.get();
					let url = raw.trim();
					let edit = Change::Update(UpdateApp {
						app_id: app_id.clone(),
						name: name.get().trim().to_owned(),
						webhook_url: (!url.is_empty()).then(|| url.to_owned()),
						active: true,
					});
					if configured && url.is_empty() {
						panel.set(Panel::Confirm(edit));
					} else {
						submit(edit);
					}
				},
				false,
				759,
			))
			.with(chrome::Quiet(
				l10n.apps_secret_rotate(),
				move || panel.set(Panel::Confirm(Change::RotateSecret)),
				false,
				760,
			)),
	)
}

fn keys(
	app: &VerilyAppRow,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let mut body = View()
		.class(theme::STACK)
		.child(chrome::Title(l10n.apps_keys_heading()));
	if app.keys.is_empty() {
		body = body.child(chrome::Muted(l10n.apps_active_keys(0)));
	}
	for key in &app.keys {
		if key.revoked || !app.active {
			body = body
				.child(plain_code(key.prefix.clone()))
				.child(chrome::Muted(l10n.apps_status_revoked()));
		} else {
			let key = key.clone();
			let seed = chrome::seed_for(&key.id);
			body = body.child(chrome::Quiet(
				l10n.apps_revoke_key_tooltip(&key.prefix),
				move || panel.set(Panel::Confirm(Change::Revoke(key.clone()))),
				false,
				seed,
			));
		}
	}
	if app.active && app.keys.iter().filter(|key| !key.revoked).count() >= 2 {
		body = body.child(chrome::Muted(l10n.apps_key_limit()));
	} else if app.active {
		body = body.child(chrome::Quiet(
			l10n.apps_new_key(),
			move || submit(Change::NewKey),
			false,
			763,
		));
	}
	chrome::Card(761, Fragment::new().with(body))
}

fn redirects(
	app: &VerilyAppRow,
	panel: RwSignal<Panel>,
	redirect: RwSignal<String>,
	submit: impl Fn(Change) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let mut body = View()
		.class(theme::STACK)
		.child(chrome::Title(l10n.apps_redirect_heading()))
		.child(chrome::Muted(l10n.apps_redirect_body()));
	if app.redirect_uris.is_empty() {
		body = body.child(chrome::Muted(l10n.apps_redirect_empty()));
	}
	for uri in &app.redirect_uris {
		let seed = chrome::seed_for(uri);
		let uri = uri.clone();
		let label = l10n.apps_redirect_remove_tooltip(&uri);
		body = body
			.child(selectable_code(uri.clone(), l10n.apps_redirect_label()))
			.child(
				chrome::Quiet(
					l10n.apps_redirect_remove_confirm(),
					move || panel.set(Panel::Confirm(Change::Remove(uri.clone()))),
					false,
					seed,
				)
				.aria_label(label),
			);
	}
	let duplicate = app
		.redirect_uris
		.iter()
		.any(|uri| uri == redirect.get().trim());
	chrome::Card(
		769,
		Fragment::new()
			.with(body)
			.with(chrome::Field(
				l10n.apps_redirect_label(),
				redirect.get(),
				move |next| redirect.set(next.to_owned()),
				Some(l10n.apps_redirect_hint().into()),
				false,
				771,
				None,
			))
			.with(duplicate.then(|| chrome::Body(l10n.apps_redirect_duplicate())))
			.with(chrome::Quiet(
				l10n.apps_redirect_add(),
				move || {
					let uri = redirect.get().trim().to_owned();
					if !uri.is_empty() {
						submit(Change::Add(uri));
					}
				},
				duplicate || redirect.get().trim().is_empty(),
				773,
			)),
	)
}

fn deliveries(app_id: String) -> Element {
	let l10n = use_l10n();
	let deliveries = use_rpc_query(move || ListAppDeliveries {
		app_id: app_id.clone(),
	});
	View()
		.class(theme::STACK)
		.child(WiredDivider::builder().seed(775).theme(theme::PEN).build())
		.child(
			View()
				.class("flex flex-col gap-1")
				.child(chrome::Title(l10n.apps_deliveries_heading()))
				.child(sketches::underline(112.0, 777, verily_ink::INK_TONE)),
		)
		.child(chrome::Muted(l10n.apps_deliveries_body()))
		.child(
			View()
				.class("w-full min-w-0")
				.child(Show(
					move || deliveries.is_loading(),
					move || chrome::Loading(l10n.apps_deliveries_loading()),
				))
				.child(Show(
					move || deliveries.is_error(),
					move || {
						chrome::Failed(
							l10n.apps_deliveries_failed(),
							l10n.dialog_retry(),
							move || {
								deliveries.refetch();
							},
						)
					},
				))
				.child(Show(
					move || deliveries.data().is_some_and(|rows| rows.is_empty()),
					move || chrome::Muted(l10n.apps_deliveries_empty()),
				))
				.child(
					For(
						move || deliveries.data().unwrap_or_default(),
						|row: &VerilyAppDeliveryRow| row.id.clone(),
						DeliveryCard,
					)
					.class(theme::STACK),
				),
		)
}

#[component]
fn DeliveryCard(row: VerilyAppDeliveryRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let answer = match row.last_status_code {
		Some(code) => l10n.apps_delivery_http(code),
		None => l10n.apps_delivery_no_answer().to_owned(),
	};
	let status = match row.status.as_str() {
		"pending" => l10n.apps_event_status_pending(),
		"delivering" => l10n.apps_event_status_delivering(),
		"delivered" => l10n.apps_event_status_delivered(),
		"failed" => l10n.apps_event_status_failed(),
		_ => &row.status,
	};
	let due = row
		.created_at_unix
		.and_then(|at| Timestamp::from_timestamp(at, 0))
		.map(|at| availability::date(at, availability::now(), &l10n));
	View()
		.class("flex flex-col gap-2")
		.child(chrome::Label(status.to_owned()))
		.children(due.map(chrome::Muted))
		.child(chrome::Body(l10n.apps_delivery_event(&row.event_type)))
		.child(chrome::Muted(answer))
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;

	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::partner_test::{Visit, button, credential_count, tester};

	fn app(active: bool) -> VerilyAppRow {
		VerilyAppRow {
			id: "first".into(),
			name: "Hiker".into(),
			slug: "hiker".into(),
			active,
			webhook_url: None,
			key_prefix: "vly_current".into(),
			keys: vec![
				VerilyAppKey {
					id: "old".into(),
					prefix: "vly_old".into(),
					revoked: true,
				},
				VerilyAppKey {
					id: "current".into(),
					prefix: "vly_current".into(),
					revoked: false,
				},
			],
			redirect_uris: vec!["demo://return".into()],
		}
	}

	#[test]
	fn destructive_changes_wait_for_confirmation_and_cancel_discards_the_selection() {
		for (action, confirm) in [
			("Revoke vly_current", "Revoke"),
			("Revoke this App", "Revoke"),
			("Remove demo://return", "Remove"),
			("Rotate secret", "Rotate secret"),
		] {
			let sent = Arc::new(Mutex::new(Vec::new()));
			let seen = sent.clone();
			let mut ui = tester(move || {
				let seen = seen.clone();
				controls(
					&app(true),
					remember("panel", || Panel::Ready),
					remember("uri", String::new),
					move |change| seen.lock().unwrap().push(change),
				)
			});
			ui.resize(390.0, 2400.0).unwrap();
			assert!(ui.find_all(&button("Revoke vly_old")).is_empty());
			ui.tap(&button(action)).unwrap();
			ui.tap(&button("Cancel")).unwrap();
			ui.tap(&button(action)).unwrap();
			assert!(sent.lock().unwrap().is_empty());
			ui.tap(&button(confirm)).unwrap();
			let changes = sent.lock().unwrap();
			assert!(match changes.as_slice() {
				[Change::Revoke(key)] => action == "Revoke vly_current" && key.id == "current",
				[Change::Update(edit)] =>
					action == "Revoke this App" && edit.app_id == "first" && !edit.active,
				[Change::Remove(uri)] => action == "Remove demo://return" && uri == "demo://return",
				[Change::RotateSecret] => action == "Rotate secret",
				_ => false,
			});
		}
	}

	#[test]
	fn the_webhook_address_is_only_in_its_field() {
		const URL: &str = "https://hiker.example/verily";
		let ui = tester(|| {
			let mut app = app(true);
			app.webhook_url = Some(URL.into());
			controls(
				&app,
				remember("panel", || Panel::Ready),
				remember("uri", String::new),
				|_| panic!(),
			)
		});
		let field = Finder::aria_role(AriaRole::TextBox, "Webhook address");
		let field = ui.find(&field).unwrap();
		assert_eq!(field.props.value.as_deref(), Some(URL));
		assert!(ui.find_all(&Finder::text(URL)).is_empty());
	}

	#[test]
	fn each_call_says_when_it_was_due() {
		let call = |created_at_unix| VerilyAppDeliveryRow {
			id: "first".into(),
			event_type: "visit.done".into(),
			status: "delivered".into(),
			attempts: 1,
			last_status_code: Some(200),
			created_at_unix,
		};
		crate::test_runtime::install();
		crate::test_runtime::set_clock(1_798_231_585_000);
		// This year, another one, and from a server that doesn't say.
		for (created_at_unix, date) in [
			(Some(1_767_430_800), Some("3 January, 09:00 UTC")),
			(Some(1_735_894_800), Some("3 January 2025, 09:00 UTC")),
			(None, None),
		] {
			let ui = tester(move || DeliveryCard(call(created_at_unix)));
			ui.find(&Finder::text("Event: visit.done")).unwrap();
			assert_eq!(ui.tree().matches("UTC").count(), date.iter().count());
			if let Some(date) = date {
				ui.find(&Finder::text(date)).unwrap();
			}
		}
	}

	#[test]
	fn revoked_apps_keep_key_history_without_edit_controls() {
		let ui = tester(|| {
			controls(
				&app(false),
				remember("panel", || Panel::Ready),
				remember("uri", String::new),
				|_| panic!(),
			)
		});
		assert!(ui.find(&Finder::text("vly_current")).is_ok());
		for label in [
			"Revoke vly_current",
			"Revoke this App",
			"New key",
			"Save changes",
			"Rotate secret",
			"Add address",
		] {
			assert!(ui.find_all(&button(label)).is_empty());
		}
	}

	#[test]
	fn dismissing_the_reveal_drops_the_value_on_the_next_render() {
		let mut ui = tester(|| {
			controls(
				&app(true),
				remember("panel", || Panel::Secret("synthetic-once".into())),
				remember("uri", String::new),
				|_| panic!(),
			)
		});
		let count = |ui: &leptoskit_testing::WidgetTester| {
			credential_count(ui, "Save your signing secret", "synthetic-once")
		};
		assert_eq!(count(&ui), 1);
		ui.tap(&button("I've saved it")).unwrap();
		ui.pump();
		assert_eq!(count(&ui), 0);
	}

	#[test]
	fn each_reveal_offers_a_copy_that_names_the_credential() {
		for (panel, copy, other) in [
			(
				Panel::Key("synthetic-once".into()),
				"Copy key",
				"Copy secret",
			),
			(
				Panel::Secret("synthetic-once".into()),
				"Copy secret",
				"Copy key",
			),
		] {
			let ui = tester(move || {
				let panel = panel.clone();
				controls(
					&app(true),
					remember("panel", || panel),
					remember("uri", String::new),
					|_| panic!(),
				)
			});
			assert!(ui.find(&button(copy)).is_ok(), "{copy}");
			assert!(ui.find_all(&button(other)).is_empty());
		}
	}

	#[test]
	fn a_refused_change_says_what_to_correct() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			crate::Shared::new().provide();
			let l10n = use_l10n();
			let words =
				|code: &str| refusal(l10n, &FnError::Invalid(code.into()), l10n.error_generic());
			assert_eq!(words("invalidWebhookUrl"), l10n.apps_webhook_invalid());
			assert_eq!(words("invalidRedirectUri"), l10n.apps_redirect_invalid());
			assert_eq!(words("private diagnostic"), l10n.error_generic());
		});
	}

	#[test]
	fn an_app_named_without_a_latin_letter_has_its_page() {
		let route = Route::AppDetail(AppDetail {
			app: "first".into(),
		});
		let page = Visit::open(route, |client| {
			let app = VerilyAppRow {
				name: "日本語".into(),
				slug: "app-0a1b2c3d".into(),
				..app(true)
			};
			client.set_query_data(
				&query_scope::<ListMyApps>(),
				ListMyApps {}.into(),
				vec![app],
			);
		});
		for text in ["日本語", "app-0a1b2c3d", "Active"] {
			assert_eq!(page.shows(text), 1, "{text}");
		}
	}

	#[test]
	fn navigating_between_apps_drops_the_old_visit_and_its_pending_reveal() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = crate::Shared::new();
			let first = Route::AppDetail(AppDetail {
				app: "first".into(),
			});
			let navigation = Navigation::new(first.clone());
			let _ = crate::route(&shared, &navigation);
			let panel = remember("app_detail.panel", || Panel::Pending);
			let _ = crate::route(&shared, &navigation);
			assert!(matches!(panel.try_get(), Some(Panel::Pending)));
			navigation.replace(Route::AppDetail(AppDetail {
				app: "second".into(),
			}));
			let _ = crate::route(&shared, &navigation);
			navigation.replace(first);
			let _ = crate::route(&shared, &navigation);
			assert!(panel.try_get().is_none());
		});
	}
}
