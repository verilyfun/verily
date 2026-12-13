//! Partner Verily Apps list and registration, `/apps`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextArea;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::VerilyAppCreated;
use crate::model::VerilyAppRow;
use crate::ops::CreateApp;
use crate::ops::ListMyApps;
use crate::routes::AppDetail;
use crate::routes::Navigation;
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
	let name = remember("apps.create.name", String::new);
	let webhook = remember("apps.create.webhook", String::new);
	let error_line = remember("apps.create.error", String::new);
	let created = remember("apps.create.once", || None::<VerilyAppCreated>);
	let register = use_mutation(
		mutation_scope::<CreateApp>()
			.with_on_success_async(move |args| async move {
				name.set(String::new());
				webhook.set(String::new());
				error_line.set(String::new());
				created.set(Some(args.data));
				args.client
					.invalidate_scope(&query_scope::<ListMyApps>())
					.await;
			})
			.with_on_error(move |_| {
				error_line.set(l10n.apps_register_failed().to_owned());
			}),
	);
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
					.children(created.get().map(|bundle| {
						chrome::RoleCard(
							Role::Review,
							703,
							Fragment::new()
								.with(chrome::Title(l10n.apps_key_title()))
								.with(chrome::Body(l10n.apps_key_warning()))
								.with(chrome::Body(l10n.apps_key_body(&bundle.app.name)))
								.with(selectable_code(bundle.api_key_once, l10n.apps_key_title()))
								.with(WiredDivider::builder().seed(704).theme(theme::PEN).build())
								.with(chrome::Title(l10n.apps_secret_title()))
								.with(chrome::Body(l10n.apps_secret_warning()))
								.with(chrome::Body(l10n.apps_secret_body(&bundle.app.name)))
								.with(selectable_code(
									bundle.webhook_secret_once,
									l10n.apps_secret_title(),
								))
								.with(
									chrome::Quiet::builder()
										.label(l10n.apps_key_saved())
										.on_press(move || created.set(None))
										.seed(705)
										.build(),
								),
						)
					}))
					.child(chrome::Card(
						707,
						Fragment::new()
							.with(chrome::Title(l10n.apps_register_heading()))
							.with(
								chrome::Field::builder()
									.label(l10n.apps_name_label())
									.placeholder(l10n.apps_name_hint())
									.value(name.get())
									.on_change(move |next| name.set(next.to_owned()))
									.seed(709)
									.build(),
							)
							.with(
								chrome::Field::builder()
									.label(l10n.apps_webhook_label())
									.placeholder(l10n.apps_webhook_hint())
									.value(webhook.get())
									.on_change(move |next| webhook.set(next.to_owned()))
									.seed(711)
									.build(),
							)
							.with(webhook_preview(&webhook.get()))
							.with(chrome::Muted(l10n.apps_webhook_not_sending()))
							.with(
								chrome::Primary::builder()
									.label(l10n.apps_register())
									.disabled(register.is_pending())
									.on_press(move || {
										let trimmed = name.get().trim().to_owned();
										if trimmed.is_empty() {
											error_line.set(l10n.apps_name_required().to_owned());
											return;
										}
										let slug = slug_from_name(&trimmed);
										let webhook_url = {
											let raw = webhook.get();
											let t = raw.trim();
											(!t.is_empty()).then(|| t.to_owned())
										};
										error_line.set(String::new());
										register.mutate(CreateApp {
											name: trimmed,
											slug,
											webhook_url,
										});
									})
									.seed(713)
									.build(),
							)
							.with(
								(!error_line.get().is_empty())
									.then(|| chrome::Body(error_line.get())),
							),
					))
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

pub(in crate::routes) fn code_text(value: String) -> Element {
	selectable_code(value, use_l10n().sign_in_code_label())
}
