//! Partner Verily App detail screen, `/apps/:app`: webhook settings, API key
//! rotation, redirect URIs, and recent webhook delivery logs.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;

use super::index::app_status;
use super::index::plain_code;
use super::index::selectable_code;
use super::index::webhook_preview;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::VerilyAppDeliveryRow;
use crate::ops::AddAppRedirectUri;
use crate::ops::ListAppDeliveries;
use crate::ops::ListMyApps;
use crate::ops::RotateAppKey;
use crate::ops::UpdateApp;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// `/apps/:app`.
#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct AppDetail {
	pub app: String,
}

/// Manages one partner Verily App.
#[component]
pub fn Page(route: &AppDetail, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let app_id = route.app.clone();
	let key_prefix = format!("app_detail.{app_id}");
	let apps = use_rpc_query(|| ListMyApps {});
	let deliveries = use_rpc_query({
		let app_id = app_id.clone();
		move || ListAppDeliveries {
			app_id: app_id.clone(),
		}
	});
	let name_input = remember(&format!("{key_prefix}.name"), String::new);
	let webhook_input = remember(&format!("{key_prefix}.webhook"), String::new);
	let redirect_input = remember(&format!("{key_prefix}.redirect"), String::new);
	let hydrated = remember(&format!("{key_prefix}.hydrated"), || false);
	let notice = remember(&format!("{key_prefix}.notice"), String::new);
	let rotated_key = remember(&format!("{key_prefix}.rotated"), String::new);

	let current = apps
		.data()
		.and_then(|rows| rows.into_iter().find(|r| r.id == app_id));
	if let Some(ref app) = current
		&& !hydrated.get()
	{
		name_input.set(app.name.clone());
		webhook_input.set(app.webhook_url.clone().unwrap_or_default());
		hydrated.set(true);
	}

	let update = use_mutation(mutation_scope::<UpdateApp>().with_on_success_async(
		move |args| async move {
			notice.set(l10n.apps_webhook_saved().to_owned());
			args.client
				.invalidate_scope(&query_scope::<ListMyApps>())
				.await;
		},
	));
	let rotate = use_mutation(mutation_scope::<RotateAppKey>().with_on_success_async(
		move |args| async move {
			rotated_key.set(args.data.api_key_once);
			args.client
				.invalidate_scope(&query_scope::<ListMyApps>())
				.await;
		},
	));
	let add_redirect = use_mutation(mutation_scope::<AddAppRedirectUri>().with_on_success_async(
		move |args| async move {
			redirect_input.set(String::new());
			args.client
				.invalidate_scope(&query_scope::<ListMyApps>())
				.await;
		},
	));

	let back = navigation.clone();
	let save_id = app_id.clone();
	let rotate_id = app_id.clone();
	let redirect_id = app_id.clone();
	let active = current.as_ref().map(|a| a.active).unwrap_or(true);
	let heading = current
		.as_ref()
		.map(|a| a.name.clone())
		.unwrap_or_else(|| l10n.apps_title().to_owned());
	let redirects = current
		.as_ref()
		.map(|a| a.redirect_uris.clone())
		.unwrap_or_default();

	chrome::Page::builder()
		.children(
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
									.child(app_status(app.active, 749))
									.child(plain_code(app.slug.clone()))
							}))
							.children(Fragment::new().with(if !active {
								Some(chrome::RoleCard(
									Role::Review,
									750,
									Fragment::new().with(chrome::Body(l10n.apps_revoked_notice())),
								))
							} else {
								None
							}))
							.child(
								chrome::Quiet::builder()
									.label(l10n.apps_back_to_apps())
									.on_press(move || back.navigate(Route::Apps))
									.seed(751)
									.build(),
							),
					)
					.child(chrome::Card(
						753,
						Fragment::new()
							.with(chrome::Title(l10n.apps_webhook_heading()))
							.with(chrome::Muted(l10n.apps_webhook_body()))
							.with(
								chrome::Field::builder()
									.label(l10n.apps_name_label())
									.value(name_input.get())
									.on_change(move |next| name_input.set(next.to_owned()))
									.seed(755)
									.build(),
							)
							.with(
								chrome::Field::builder()
									.label(l10n.apps_webhook_label())
									.placeholder(l10n.apps_webhook_hint())
									.value(webhook_input.get())
									.on_change(move |next| webhook_input.set(next.to_owned()))
									.seed(757)
									.build(),
							)
							.with(webhook_preview(&webhook_input.get()))
							.with(
								chrome::Primary::builder()
									.label(l10n.apps_webhook_save())
									.disabled(update.is_pending())
									.on_press(move || {
										let raw = webhook_input.get();
										let url = raw.trim();
										update.mutate(UpdateApp {
											app_id: save_id.clone(),
											name: name_input.get().trim().to_owned(),
											webhook_url: (!url.is_empty()).then(|| url.to_owned()),
											active,
										});
									})
									.seed(759)
									.build(),
							)
							.with((!notice.get().is_empty()).then(|| chrome::Body(notice.get()))),
					))
					.child(
						View()
							.class(theme::STACK)
							.child(
								View()
									.class(
										"flex flex-row flex-wrap items-center justify-between gap-3",
									)
									.child(chrome::Title(l10n.apps_keys_heading()))
									.child(
										chrome::Quiet::builder()
											.label(l10n.apps_new_key())
											.disabled(rotate.is_pending())
											.on_press(move || {
												rotate.mutate(RotateAppKey {
													app_id: rotate_id.clone(),
												});
											})
											.seed(763)
											.build(),
									),
							)
							.children(
								current
									.as_ref()
									.map(|app| chrome::Body(l10n.apps_key_body(&app.name))),
							)
							.children((!rotated_key.get().is_empty()).then(|| {
								chrome::RoleCard(
									Role::Review,
									765,
									Fragment::new()
										.with(chrome::Title(l10n.apps_key_title()))
										.with(chrome::Body(l10n.apps_key_warning()))
										.with(selectable_code(
											rotated_key.get(),
											l10n.apps_key_title(),
										))
										.with(
											chrome::Quiet::builder()
												.label(l10n.apps_key_saved())
												.on_press(move || rotated_key.set(String::new()))
												.seed(767)
												.build(),
										),
								)
							})),
					)
					.child(chrome::Card(
						769,
						Fragment::new()
							.with(chrome::Title(l10n.apps_redirect_heading()))
							.with(chrome::Muted(l10n.apps_redirect_body()))
							.with(if redirects.is_empty() {
								chrome::Muted(l10n.apps_redirect_empty())
							} else {
								let items = redirects
									.into_iter()
									.map(|uri| selectable_code(uri, l10n.apps_redirect_label()))
									.collect::<Vec<_>>();
								View()
									.class(theme::STACK)
									.children(Fragment::new().with(items))
							})
							.with(
								chrome::Field::builder()
									.label(l10n.apps_redirect_label())
									.placeholder(l10n.apps_redirect_hint())
									.value(redirect_input.get())
									.on_change(move |next| redirect_input.set(next.to_owned()))
									.seed(771)
									.build(),
							)
							.with(
								chrome::Quiet::builder()
									.label(l10n.apps_redirect_add())
									.disabled(add_redirect.is_pending())
									.on_press(move || {
										let uri = redirect_input.get().trim().to_owned();
										if !uri.is_empty() {
											add_redirect.mutate(AddAppRedirectUri {
												app_id: redirect_id.clone(),
												uri,
											});
										}
									})
									.seed(773)
									.build(),
							),
					))
					.child(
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
										move || {
											deliveries.data().is_some_and(|rows| rows.is_empty())
										},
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
							),
					),
			),
		)
		.build()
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
	View()
		.class("flex flex-col gap-2")
		.child(chrome::Label(status.to_owned()))
		.child(chrome::Body(l10n.apps_delivery_event(&row.event_type)))
		.child(chrome::Muted(answer))
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
}
