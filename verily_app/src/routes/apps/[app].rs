//! Owner settings for one partner App, including one-time credential reveals.

use std::future::poll_fn;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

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
use leptoskit::prelude::Update;
use leptoskit::prelude::View;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryHandle;
use leptoskit::query::Refetches;
use leptoskit::query::try_sleep;
use leptoskit::query::use_query_client;
use leptoskit::reactive::Executor;
use leptoskit::reactive::UpdateUntracked;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::CallOptions;
use leptoskit::rpc::client::call_with;

use leptoskit_router::Routable as _;
use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;
use verily_shared::Timestamp;

use super::index::{
	Problems, app_status, check_name, copyable_code, corrected, plain_code, refusal,
	selectable_code,
};
use crate::availability;
use crate::chrome;
use crate::follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ActionAvailability;
use crate::model::ConfirmationMode;
use crate::model::SigningSecretState;
use crate::model::VerificationRequestKind;
use crate::model::VerilyAppAction;
use crate::model::VerilyAppConfirmation;
use crate::model::VerilyAppDeliveryRow;
use crate::model::VerilyAppKey;
use crate::model::VerilyAppProofRequest;
use crate::model::VerilyAppRow;
use crate::ops::AddAppRedirectUri;
use crate::ops::AppProofStatus;
use crate::ops::GetAction;
use crate::ops::ListActionMap;
use crate::ops::ListAppActions;
use crate::ops::ListAppConfirmations;
use crate::ops::ListAppDeliveries;
use crate::ops::ListAppProofRequests;
use crate::ops::ListAvailableActions;
use crate::ops::ListMyActions;
use crate::ops::ListMyApps;
use crate::ops::ListMyAttempts;
use crate::ops::ListMyModerationCases;
use crate::ops::RemoveAppRedirectUri;
use crate::ops::RevokeAppKey;
use crate::ops::RotateAppKey;
use crate::ops::RotateAppWebhookSecret;
use crate::ops::SendWebhookTest;
use crate::ops::UpdateApp;
use crate::partner_return::{returnable, safe_destination};
use crate::routes::Navigation;
use crate::routes::Route;
use crate::routes::approve::request::page_origin;
use crate::routes::link::Link;
use crate::safety;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_fresh_query;
use crate::state::use_visit_query;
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
	RotateSecret(RotateAppWebhookSecret),
}

impl Change {
	fn place(&self) -> Place {
		match self {
			Self::Update(edit) if edit.active => Place::Webhook,
			Self::Update(_) => Place::App,
			Self::NewKey => Place::NewKey,
			Self::Add(_) => Place::NewAddress,
			Self::Revoke(key) => Place::Key(key.id.clone()),
			Self::Remove(uri) => Place::Address(uri.clone()),
			Self::RotateSecret(_) => Place::Secret,
		}
	}

	/// Whether the App no longer has what this is about, for example because
	/// another tab revoked that key. Then its button is gone, too.
	fn is_over(&self, app: &VerilyAppRow) -> bool {
		match self {
			Self::Revoke(key) => !app.keys.iter().any(|row| row.id == key.id && !row.revoked),
			Self::Remove(uri) => !app.redirect_uris.contains(uri),
			Self::RotateSecret(_) => secret_state(app) == Some(SigningSecretState::Unavailable),
			Self::Update(_) | Self::NewKey | Self::Add(_) => false,
		}
	}
}

/// The button that a change is made with. Its question, its wait and what came
/// of it stand there.
#[derive(Clone, PartialEq)]
enum Place {
	/// "Save changes", for the name and the webhook address.
	Webhook,
	Secret,
	NewKey,
	/// The key with this ID.
	Key(String),
	Address(String),
	NewAddress,
	/// "Revoke this App".
	App,
}

#[derive(Clone)]
enum Panel {
	Ready,
	Confirm(Change),
	Pending(Place),
	Saved,
	/// Why the change made there failed, when that's about none of the fields.
	Failed(Place, &'static str),
	Key(String),
	Secret(String),
}

impl Panel {
	/// Whether the question at `place` still waits for its answer.
	fn asks(&self, place: &Place) -> bool {
		matches!(self, Self::Confirm(change) if change.place() == *place)
	}

	/// Whether the change made at `place` is on its way.
	fn sends(&self, place: &Place) -> bool {
		matches!(self, Self::Pending(at) if at == place)
	}

	/// Whether the change made at `place` is asked about or on its way, so
	/// that what it sends can't change any more.
	fn holds(&self, place: &Place) -> bool {
		self.asks(place) || self.sends(place)
	}

	/// The question that the page shows. It shows none about what is gone.
	fn asked(&self, app: &VerilyAppRow) -> Option<&Change> {
		match self {
			Self::Confirm(change) if !change.is_over(app) => Some(change),
			_ => None,
		}
	}

	/// Whether a change has to be answered before there can be another.
	fn busy(&self, app: &VerilyAppRow) -> bool {
		self.asked(app).is_some() || matches!(self, Self::Pending(_))
	}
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
		Change::RotateSecret(rotation) => {
			let result = call_with(rotation, options).await?;
			Ok(Panel::Secret(result.webhook_secret_once))
		}
	}
}

/// Manages one partner Verily App.
#[component]
pub fn Page(route: &AppDetail, navigation: &Navigation) -> Element {
	manage(route, navigation, apply)
}

fn manage<F>(
	route: &AppDetail,
	navigation: &Navigation,
	apply: impl Fn(String, Change) -> F + Clone + Send + Sync + 'static,
) -> Element
where
	F: Future<Output = Result<Panel, FnError>> + 'static,
{
	let l10n = use_l10n();
	let panel = remember("app_detail.panel", || Panel::Ready);
	let apps = use_visit_query(ListMyApps {});
	let back = navigation.clone();
	let current = apps
		.data()
		.and_then(|rows| rows.into_iter().find(|r| r.id == route.app));
	let heading = current
		.as_ref()
		.map(|a| a.name.clone())
		.unwrap_or_else(|| l10n.apps_title().into());
	let body = if let Some(credential) = credential(panel) {
		// Nothing else has it, so it stays whatever the list says meanwhile.
		credential
	} else if apps.is_error() {
		chrome::Failed(
			l10n.apps_load_failed_title(),
			l10n.dialog_retry(),
			move || {
				apps.refetch();
			},
		)
	} else if let Some(app) = &current {
		detail(app, panel, apply)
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
								.child(app_status(app))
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

fn detail<F>(
	app: &VerilyAppRow,
	panel: RwSignal<Panel>,
	apply: impl Fn(String, Change) -> F + Clone + Send + Sync + 'static,
) -> Element
where
	F: Future<Output = Result<Panel, FnError>> + 'static,
{
	let l10n = use_l10n();
	let client = use_query_client();
	let visit = crate::partner_visit_active();
	let redirect = remember("app_detail.redirect", String::new);
	let problems = problems();
	let test = last_test();
	let app_id = app.id.clone();
	let submit = move |change: Change| {
		if visit.try_get() != Some(true)
			|| !matches!(
				panel.try_get(),
				Some(Panel::Ready | Panel::Confirm(_) | Panel::Saved | Panel::Failed(..))
			) {
			return;
		}
		if matches!(change, Change::Update(_) | Change::RotateSecret(_)) {
			// The last test was about what this changes.
			test.update(|(.., test)| *test = Test::Ready);
		}
		let place = change.place();
		panel.set(Panel::Pending(place.clone()));
		let client = client.clone();
		let result = apply(app_id.clone(), change);
		Executor::spawn_local(async move {
			let result = result.await;
			// The App can turn out to be stopped now. The last answer about why can be
			// from before that.
			drop(client.invalidate_scope(&query_scope::<ListMyModerationCases>()));
			// Whoever leaves and comes back sees what this changed, too.
			let listed = refresh(&client);
			// A new credential doesn't wait for the list. Settle destructive edits
			// before enabling controls.
			if !matches!(result, Ok(Panel::Key(_) | Panel::Secret(_))) {
				listed.await;
			}
			if visit.try_get() == Some(true) && matches!(panel.try_get(), Some(Panel::Pending(_))) {
				let mut wrong = problems.get_untracked();
				let next = match result {
					Ok(next) => {
						// What was saved is right.
						if place == Place::Webhook {
							(wrong.name, wrong.webhook) = (None, None);
						} else if place == Place::NewAddress {
							wrong.redirect = None;
							redirect.set(String::new());
						}
						next
					}
					Err(error) => wrong
						.refuse(l10n, &error, l10n.error_generic())
						.map_or(Panel::Ready, |why| Panel::Failed(place, why)),
				};
				problems.set(wrong);
				panel.set(next);
			}
		});
	};
	let actions = actions(app.id.clone());
	View()
		.class(theme::STACK)
		.children(
			(app.active && app.stopped).then(|| safety::SafetyDecisions(Some(app.id.clone()))),
		)
		.children((app.active && app.stopped).then(|| chrome::Body(l10n.apps_stopped_notice())))
		.child(controls(app, panel, redirect, submit).on_focus(follow::elsewhere()))
		.child(action_list(app.active, actions))
		// A revoked App can't send anything.
		.children(app.active.then(|| example(actions)).flatten())
		// Every App that confirms people sends these, and only some have a webhook.
		// A test already says its result beside its button.
		.child(confirmations(app.id.clone()))
		.children(app.active.then(|| proof_example(app)).flatten())
		.child(proof_requests(app.id.clone()))
		.child(deliveries(app))
}

/// Reads the creator's Apps again, which is what the answer waits for. Whether
/// people can start an action, or go on with one, depends on its App. So every page
/// that offers one, says where it stands or waits for the App is read again, too.
pub(crate) fn refresh(client: &QueryClient) -> Refetches {
	drop(client.invalidate_scope(&query_scope::<ListAppActions>()));
	drop(client.invalidate_scope(&query_scope::<ListMyActions>()));
	drop(client.invalidate_scope(&query_scope::<GetAction>()));
	drop(client.invalidate_scope(&query_scope::<ListAvailableActions>()));
	drop(client.invalidate_scope(&query_scope::<ListActionMap>()));
	drop(client.invalidate_scope(&query_scope::<ListMyAttempts>()));
	drop(client.invalidate_scope(&query_scope::<AppProofStatus>()));
	client.invalidate_scope(&query_scope::<ListMyApps>())
}

fn controls(
	app: &VerilyAppRow,
	panel: RwSignal<Panel>,
	redirect: RwSignal<String>,
	submit: impl Fn(Change) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	// Every button keeps it, and each address has one.
	let app = &Arc::new(app.clone());
	let revoked = FocusRequest::new();
	if !app.active {
		return View()
			.class(theme::STACK)
			.child(
				chrome::RoleCard(
					crate::theme::Role::Review,
					750,
					Fragment::new().with(chrome::Body(l10n.apps_revoked_notice())),
				)
				.test_id("app-revoked")
				.focus_on(revoked),
			)
			.child(keys(app, panel, submit));
	}
	let revoke = UpdateApp {
		app_id: app.id.clone(),
		name: app.name.clone(),
		webhook_url: app.webhook_url.clone(),
		active: false,
	};
	let end = {
		let submit = submit.clone();
		move |change| {
			// Most of the page goes with the App, so the focus goes to the notice
			// as soon as there is one.
			revoked.request();
			submit(change);
		}
	};
	let (button, said) = ChangeButton::quiet(Place::App, l10n.apps_revoke_app(), 779).show(
		app,
		panel,
		end,
		move || panel.set(Panel::Confirm(Change::Update(revoke.clone()))),
	);
	View()
		.class(theme::STACK)
		.child(webhook(app, panel, submit.clone()))
		.child(keys(app, panel, submit.clone()))
		.child(redirects(app, panel, redirect, submit))
		.children(button)
		.children(said)
}

/// A button that changes the App.
struct ChangeButton {
	place: Place,
	label: &'static str,
	/// Which one it is to a screen reader, where several have the same label.
	name: Option<String>,
	primary: bool,
	disabled: bool,
	seed: i64,
}

impl ChangeButton {
	fn quiet(place: Place, label: &'static str, seed: i64) -> Self {
		Self {
			place,
			label,
			name: None,
			primary: false,
			disabled: false,
			seed,
		}
	}

	/// The button, and what stands under it: the question that takes its place,
	/// or what came of its change. `press` asks that question or makes the
	/// change.
	///
	/// The page makes one change at a time, so every other button is off until
	/// this one's is answered.
	fn show(
		self,
		app: &Arc<VerilyAppRow>,
		panel: RwSignal<Panel>,
		submit: impl Fn(Change) + Send + Sync + 'static,
		press: impl Fn() + Send + Sync + 'static,
	) -> (Option<Element>, Option<Element>) {
		let l10n = use_l10n();
		let (question, back) = (FocusRequest::new(), FocusRequest::new());
		let now = panel.get();
		let asked = now.asked(app);
		if let Some(change) = asked.filter(|change| change.place() == self.place) {
			let asked = confirmation(app, change.clone(), panel, back, submit);
			return (None, Some(asked.focus_on(question)));
		}
		let button = if now.holds(&self.place) {
			chrome::Waiting(l10n.saving(), self.primary)
		} else {
			let off = self.disabled || now.busy(app);
			let app = Arc::clone(app);
			let press = move || {
				// Another press can come before the page shows the first.
				if panel.get_untracked().busy(&app) {
					return;
				}
				press();
				if matches!(panel.get_untracked(), Panel::Confirm(_)) {
					question.request();
				}
			};
			let button = if self.primary {
				chrome::Primary(self.label, press, off, self.seed)
			} else {
				chrome::Quiet(self.label, press, off, self.seed)
			};
			match self.name {
				Some(name) => button.aria_label(name),
				None => button,
			}
		};
		let said = match now {
			Panel::Failed(place, why) if place == self.place => {
				Some(chrome::Body(why).role(AriaRole::Alert))
			}
			Panel::Saved if self.place == Place::Webhook => {
				Some(chrome::Body(l10n.apps_webhook_saved()).role(AriaRole::Status))
			}
			_ => None,
		};
		(Some(button.focus_on(back)), said)
	}
}

/// A new key or signing secret, until its owner has saved it.
fn credential(panel: RwSignal<Panel>) -> Option<Element> {
	let l10n = use_l10n();
	let (title, warning, copy, value) = match panel.get() {
		Panel::Key(value) => (
			l10n.apps_key_title(),
			l10n.apps_key_warning(),
			l10n.apps_key_copy(),
			value,
		),
		Panel::Secret(value) => (
			l10n.apps_secret_title(),
			l10n.apps_secret_warning(),
			l10n.apps_secret_copy(),
			value,
		),
		_ => return None,
	};
	let client = use_query_client();
	Some(chrome::Card(
		765,
		Fragment::new()
			.with(chrome::Title(title))
			.with(chrome::Muted(warning))
			.with(copyable_code(value, title, copy, 766))
			.with(chrome::Quiet(
				l10n.apps_key_saved(),
				move || {
					panel.set(Panel::Ready);
					// The page shows the new key, or which version signs now.
					drop(client.invalidate_scope(&query_scope::<ListMyApps>()));
				},
				false,
				767,
			)),
	))
}

/// Asks before a change that takes something away. The focus then goes `back`
/// to the button that asked.
fn confirmation(
	app: &VerilyAppRow,
	change: Change,
	panel: RwSignal<Panel>,
	back: FocusRequest,
	submit: impl Fn(Change) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let place = change.place();
	// Both of its buttons can be pressed before the page shows what the first
	// one did. Only that one counts.
	let open = move || panel.get_untracked().asks(&place);
	let still_open = open.clone();
	let mut last_use = None;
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
		Change::Revoke(key) => {
			// The list can bring a newer use while the owner decides.
			let key = app.keys.iter().find(|row| row.id == key.id).unwrap_or(key);
			last_use = key_last_use(key, l10n);
			(
				l10n.apps_revoke_key_title().into(),
				if app.stopped {
					l10n.apps_revoke_key_stopped_body(&key.prefix)
				} else {
					l10n.apps_revoke_key_body(&key.prefix)
				},
				l10n.apps_revoke_confirm(),
			)
		}
		Change::Remove(uri) => (
			l10n.apps_redirect_remove_title().into(),
			l10n.apps_redirect_remove_body(uri),
			l10n.apps_redirect_remove_confirm(),
		),
		Change::RotateSecret(_) => (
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
			.with(chrome::Title(title.clone()))
			.with(chrome::Body(body))
			.with(last_use.map(chrome::Body))
			.with(chrome::Quiet(
				l10n.dialog_cancel(),
				move || {
					if open() {
						panel.set(Panel::Ready);
						back.request();
					}
				},
				false,
				783,
			))
			.with(chrome::Primary(
				label,
				move || {
					if still_open() {
						back.request();
						submit(change.clone());
					}
				},
				false,
				785,
			)),
	)
	.role(AriaRole::Group)
	.aria_label(title)
}

fn webhook(
	app: &Arc<VerilyAppRow>,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let secret = secret(app, panel, submit.clone());
	let name = remember("app_detail.name", || app.name.clone());
	let webhook = remember("app_detail.webhook", || {
		app.webhook_url.clone().unwrap_or_default()
	});
	let app_id = app.id.clone();
	let configured = app.webhook_url.is_some();
	let now = panel.get();
	let held = now.holds(&Place::Webhook);
	let problems = problems();
	let wrong = shown(problems, &now, &Place::Webhook);
	let name_field = FocusRequest::new();
	let save = ChangeButton {
		primary: true,
		..ChangeButton::quiet(Place::Webhook, l10n.apps_webhook_save(), 759)
	};
	let (save, said) = save.show(app, panel, submit.clone(), move || {
		let written = name.get();
		if let Some(wrong) = check_name(l10n, written.trim()) {
			problems.update(|found| found.name = Some(wrong));
			// What came of the last change is over.
			panel.set(Panel::Ready);
			name_field.request();
			return;
		}
		let raw = webhook.get();
		let url = raw.trim();
		let edit = Change::Update(UpdateApp {
			app_id: app_id.clone(),
			name: written.trim().to_owned(),
			webhook_url: (!url.is_empty()).then(|| url.to_owned()),
			active: true,
		});
		if configured && url.is_empty() {
			panel.set(Panel::Confirm(edit));
		} else {
			submit(edit);
		}
	});
	let testable = app
		.webhook_url
		.as_ref()
		.filter(|_| can_sign(app))
		.map(|saved| {
			let client = use_query_client();
			let (test, calls) = (
				SendWebhookTest {
					app_id: app.id.clone(),
				},
				Args::new(ListAppDeliveries {
					app_id: app.id.clone(),
				}),
			);
			webhook_test(
				app.stopped,
				webhook.get().trim() != saved,
				move || matches!(panel.get(), Panel::Pending(_)),
				last_test(),
				move || call_with(test.clone(), CallOptions::new()),
				move || {
					let (client, calls) = (client.clone(), calls.clone());
					async move {
						let scope = query_scope::<ListAppDeliveries>();
						drop(client.invalidate_query(&scope, &calls));
						client.fetch_query(&scope, calls).await.unwrap_or_default()
					}
				},
			)
		});
	chrome::Card(
		753,
		Fragment::new()
			.with(chrome::Title(l10n.apps_webhook_heading()))
			.with(chrome::Muted(l10n.apps_webhook_body()))
			.with(chrome::Field(
				l10n.apps_name_label(),
				name.get(),
				move |next| {
					name.set(next.to_owned());
					corrected(problems, |wrong| &mut wrong.name);
				},
				None,
				held,
				755,
				wrong.name,
				Some(name_field),
			))
			.with(chrome::Field(
				l10n.apps_webhook_label(),
				webhook.get(),
				move |next| {
					webhook.set(next.to_owned());
					corrected(problems, |wrong| &mut wrong.webhook);
				},
				Some(l10n.apps_webhook_hint().into()),
				held,
				757,
				wrong.webhook,
				None,
			))
			.with(save)
			.with(said)
			.with(testable)
			.with(secret),
	)
}

/// What's wrong with the fields. It's apart from the [`Panel`], because no other
/// button changes any of it.
fn problems() -> RwSignal<Problems> {
	remember("app_detail.problems", Problems::default)
}

/// What to show of the `problems` with the fields that the button at `place` sends.
/// That's nothing while they're on their way. If they're still wrong, a screen
/// reader says so again once it's back.
fn shown(problems: RwSignal<Problems>, now: &Panel, place: &Place) -> Problems {
	if now.sends(place) {
		Problems::default()
	} else {
		problems.get()
	}
}

/// What the App's secret can do. An older server sends only what this follows
/// from, or not even that.
fn secret_state(app: &VerilyAppRow) -> Option<SigningSecretState> {
	app.signing_secret_state.or_else(|| {
		let version = app.signing_secret_version?;
		Some(match version {
			_ if app.webhook_signed => SigningSecretState::Signs,
			0 => SigningSecretState::NotIssued,
			_ => SigningSecretState::Unavailable,
		})
	})
}

/// Whether Verily can sign what it sends to the App.
fn can_sign(app: &VerilyAppRow) -> bool {
	secret_state(app).map_or(app.webhook_signed, |state| {
		state == SigningSecretState::Signs
	})
}

/// Which secret signs the App's calls, and the button for the next one.
fn secret(
	app: &Arc<VerilyAppRow>,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let body = View().class(theme::STACK);
	let state = secret_state(app);
	let about = View().class("flex flex-col gap-1");
	let about = match state {
		Some(SigningSecretState::Signs) => {
			let version = app.signing_secret_version;
			let overlap = app
				.previous_secret_until_unix
				.and_then(|until| moment(until, l10n))
				.map(|until| chrome::Muted(l10n.apps_secret_overlap(&until)));
			Some(
				about
					.children(
						version.map(|version| chrome::Body(l10n.apps_secret_version(version))),
					)
					.children(overlap),
			)
		}
		Some(SigningSecretState::NotIssued) => Some(
			about
				.child(chrome::Body(l10n.apps_secret_none()))
				.child(chrome::Muted(l10n.apps_secret_none_help())),
		),
		// Nothing can sign now, and the server makes no other secret.
		Some(SigningSecretState::Unavailable) => {
			return body.child(chrome::Body(l10n.apps_delivery_unavailable()));
		}
		// An older server doesn't say.
		None => None,
	};
	// The server refuses this once the App has another secret than the page shows.
	let change = Change::RotateSecret(RotateAppWebhookSecret {
		app_id: app.id.clone(),
		seen_version: app.signing_secret_version,
	});
	// The first one replaces nothing, so there's nothing to confirm.
	let first = state == Some(SigningSecretState::NotIssued);
	let label = if first {
		l10n.apps_secret_issue()
	} else {
		l10n.apps_secret_rotate()
	};
	let (button, said) = ChangeButton::quiet(Place::Secret, label, 760).show(
		app,
		panel,
		submit.clone(),
		move || {
			if first {
				submit(change.clone());
			} else {
				panel.set(Panel::Confirm(change.clone()));
			}
		},
	);
	body.children(about).children(button).children(said)
}

fn keys(
	app: &Arc<VerilyAppRow>,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let mut body = View()
		.class(theme::STACK)
		.child(chrome::Title(l10n.apps_keys_heading()));
	if app.keys.is_empty() {
		body = body.child(chrome::Muted(l10n.apps_active_keys(0)));
	}
	for key in &app.keys {
		body = body.child(key_entry(key, app, panel, submit.clone()));
	}
	if app.active {
		let full = app.keys.iter().filter(|key| !key.revoked).count() >= 2;
		let make = submit.clone();
		let (button, said) = ChangeButton::quiet(Place::NewKey, l10n.apps_new_key(), 763).show(
			app,
			panel,
			submit,
			move || make(Change::NewKey),
		);
		// Another tab can make the second key while this one waits for its own.
		// Then only the button goes, not the wait and what came of it.
		let now = panel.get();
		let button = button.filter(|_| !full || now.holds(&Place::NewKey));
		let limit = l10n.apps_key_limit();
		let refused = matches!(now, Panel::Failed(Place::NewKey, why) if why == limit);
		// That is no reason any more once a key is revoked.
		let said = said.filter(|_| full || !refused);
		body = body
			.children(button)
			.children(said)
			.children((full && !refused).then(|| chrome::Muted(limit)));
	}
	// A link address and a receipt name the App by its ID. A revoked App has no
	// more of either.
	let id = app.active.then(|| {
		View()
			.class("flex flex-col gap-2")
			.child(chrome::Label(l10n.apps_id_label()))
			.child(copyable_code(
				app.id.clone(),
				l10n.apps_id_label(),
				l10n.apps_id_copy(),
				762,
			))
	});
	chrome::Card(761, Fragment::new().with(body).with(id))
}

/// One key: its first characters, what the server knows of it, and the button
/// that revokes it.
fn key_entry(
	key: &VerilyAppKey,
	app: &Arc<VerilyAppRow>,
	panel: RwSignal<Panel>,
	submit: impl Fn(Change) + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let revoked = key.revoked || !app.active;
	let made = key.created_at_unix.and_then(|at| moment(at, l10n));
	let stopped = revoked.then(|| {
		key.revoked_at_unix
			.and_then(|at| moment(at, l10n))
			.map_or_else(
				|| l10n.apps_status_revoked().to_owned(),
				|at| l10n.apps_key_revoked_on(&at),
			)
	});
	let dates = [
		made.map(|at| l10n.apps_key_created(&at)),
		key_last_use(key, l10n),
		stopped,
	];
	let (revoke, said) = if revoked {
		(None, None)
	} else {
		let (place, seed) = (Place::Key(key.id.clone()), chrome::seed_for(&key.id));
		let revoke = ChangeButton {
			name: Some(l10n.apps_revoke_key_tooltip(&key.prefix)),
			..ChangeButton::quiet(place, l10n.apps_revoke_confirm(), seed)
		};
		let key = key.clone();
		revoke.show(app, panel, submit, move || {
			panel.set(Panel::Confirm(Change::Revoke(key.clone())));
		})
	};
	let entry = View()
		.class("flex flex-col gap-1")
		.child(
			View()
				.class("flex flex-row flex-wrap items-center justify-between gap-3")
				.child(
					View()
						.class("grow shrink basis-40 min-w-0")
						.child(plain_code(key.prefix.clone())),
				)
				.children(revoke),
		)
		.children(dates.into_iter().flatten().map(chrome::Muted));
	View().class(theme::STACK).child(entry).children(said)
}

/// When a key was last used, as far as Verily knows. An older server sends no
/// dates at all, and then this says nothing.
fn key_last_use(key: &VerilyAppKey, l10n: L10n) -> Option<String> {
	key.created_at_unix?;
	let used = key.last_used_at_unix.and_then(|at| moment(at, l10n));
	Some(used.map_or_else(
		|| l10n.apps_key_no_use().to_owned(),
		|at| l10n.apps_key_last_used(&at),
	))
}

fn redirects(
	app: &Arc<VerilyAppRow>,
	panel: RwSignal<Panel>,
	redirect: RwSignal<String>,
	submit: impl Fn(Change) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let mut body = View()
		.class(theme::STACK)
		.child(chrome::Title(l10n.apps_redirect_heading()))
		.child(chrome::Muted(l10n.apps_redirect_body()));
	if app.redirect_uris.is_empty() {
		body = body.child(chrome::Muted(l10n.apps_redirect_empty()));
	}
	let origin = page_origin();
	if origin.is_some() && app.redirect_uris.iter().any(|uri| safe_destination(uri)) {
		body = body.child(chrome::Muted(l10n.apps_link_body()));
	}
	for uri in &app.redirect_uris {
		let seed = chrome::seed_for(uri);
		let link = origin.as_deref().map(|origin| link(origin, &app.id, uri));
		let uri = uri.clone();
		let remove = ChangeButton {
			name: Some(l10n.apps_redirect_remove_tooltip(&uri)),
			..ChangeButton::quiet(
				Place::Address(uri.clone()),
				l10n.apps_redirect_remove_confirm(),
				seed,
			)
		};
		body = body
			.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
			.child(selectable_code(uri.clone(), l10n.apps_redirect_label()))
			.children(link);
		let (remove, said) = remove.show(app, panel, submit.clone(), move || {
			panel.set(Panel::Confirm(Change::Remove(uri.clone())));
		});
		body = body.children(remove).children(said);
	}
	let duplicate = app
		.redirect_uris
		.iter()
		.any(|uri| uri == redirect.get().trim());
	let add = ChangeButton {
		disabled: duplicate || redirect.get().trim().is_empty(),
		..ChangeButton::quiet(Place::NewAddress, l10n.apps_redirect_add(), 773)
	};
	let (add, said) = add.show(app, panel, submit.clone(), move || {
		let uri = redirect.get().trim().to_owned();
		if !uri.is_empty() {
			submit(Change::Add(uri));
		}
	});
	let now = panel.get();
	let problems = problems();
	chrome::Card(
		769,
		Fragment::new()
			.with(body)
			.with(chrome::Field(
				l10n.apps_redirect_label(),
				redirect.get(),
				move |next| {
					redirect.set(next.to_owned());
					corrected(problems, |wrong| &mut wrong.redirect);
					// What came of the last address isn't about this one.
					if matches!(panel.get_untracked(), Panel::Failed(Place::NewAddress, _)) {
						panel.set(Panel::Ready);
					}
				},
				Some(l10n.apps_redirect_hint().into()),
				now.holds(&Place::NewAddress),
				771,
				shown(problems, &now, &Place::NewAddress).redirect,
				None,
			))
			.with(duplicate.then(|| chrome::Body(l10n.apps_redirect_duplicate())))
			.with(said)
			.with(add),
	)
}

/// The address that links people to the App and returns them to `uri`, with a
/// button that copies it. The server also keeps addresses that the page for
/// linking never returns to. Those only say so.
fn link(origin: &str, app_id: &str, uri: &str) -> Element {
	let l10n = use_l10n();
	if !safe_destination(uri) {
		return chrome::Muted(l10n.apps_link_unusable());
	}
	let page = Route::Link(Link {
		app: vec![app_id.to_owned()],
		redirect_uri: vec![uri.to_owned()],
		state: Vec::new(),
	});
	let address = format!("{origin}{}", page.href().as_str());
	View()
		.class("flex flex-col gap-2")
		.child(chrome::Label(l10n.apps_link_label()))
		.child(selectable_code(address.clone(), l10n.apps_link_label()))
		.child(chrome::CopyButton(
			address,
			l10n.apps_link_copy(),
			Some(l10n.apps_link_copy_for(uri)),
			chrome::seed_for(uri),
		))
}

/// The owner's newest actions that this App confirms.
fn actions(app_id: String) -> QueryHandle<Vec<VerilyAppAction>, FnError> {
	// The owner posts or pauses one elsewhere and comes back here for its key.
	use_fresh_query(ListAppActions { app_id })
}

fn action_list(active: bool, rows: QueryHandle<Vec<VerilyAppAction>, FnError>) -> Element {
	let l10n = use_l10n();
	let (about, empty) = if active {
		(
			l10n.apps_actions_body(),
			l10n.apps_actions_empty(l10n.do_proof_app()),
		)
	} else {
		(
			l10n.apps_actions_revoked(),
			l10n.apps_actions_none().to_owned(),
		)
	};
	Log {
		heading: l10n.apps_actions_heading(),
		about: &[about],
		loading: l10n.hub_loading(),
		failed: l10n.hub_load_failed_title(),
		empty,
		seed: 789,
	}
	.show(rows, |row| row.id.clone(), ActionCard)
}

/// How the App's server confirms someone, as a request that runs as it is. A
/// phone build without a server has no address for it.
fn example(rows: QueryHandle<Vec<VerilyAppAction>, FnError>) -> Option<Element> {
	let l10n = use_l10n();
	let origin = page_origin()?;
	let open = remember("app_detail.example", || false);
	let body = section(l10n.apps_guide_heading(), 791).child(chrome::Muted(
		l10n.apps_guide_body(l10n.editor_app_mode_push()),
	));
	let reference = chrome::OutsideLink(l10n.apps_reference(), chrome::APP_REFERENCE);
	if !open.get() {
		let show = chrome::Quiet(l10n.apps_guide_show(), move || open.set(true), false, 793);
		return Some(body.child(show).child(reference));
	}
	let code = move || {
		let rows = rows.data().unwrap_or_default();
		copyable_code(
			request(&origin, example_key(&rows).unwrap_or("your-action-key")),
			l10n.apps_guide_heading(),
			l10n.apps_guide_copy(),
			795,
		)
	};
	Some(
		body.child(chrome::Body(
			l10n.apps_guide_values(l10n.action_link_code_show()),
		))
		.child(Show(|| true, code))
		.child(chrome::Body(l10n.apps_guide_answer()))
		.child(reference),
	)
}

/// The newest action that the App itself can confirm someone for. One that
/// nobody can do now is only better than none, and one that is over comes last.
fn example_key(rows: &[VerilyAppAction]) -> Option<&str> {
	use ActionAvailability::{AppUnavailable, Draft, NotYetOpen, Open, Paused};

	rows.iter()
		.filter(|row| row.mode == ConfirmationMode::Push)
		.min_by_key(|row| match row.availability {
			Open => 0,
			Draft | NotYetOpen | Paused | AppUnavailable => 1,
			_ => 2,
		})
		.map(|row| row.action_key.as_str())
}

/// The documented confirmation, for `bash` and `zsh`. A key has only letters,
/// digits and hyphens, so it needs no escaping. Verily answers an event's id
/// only once, so each run makes a new one, also within the same second.
fn request(origin: &str, action_key: &str) -> String {
	format!(
		r#"VERILY_APP_KEY='your-app-key'
VERILY_SUBJECT='their-subject'
VERILY_ACTION='{action_key}'
curl --include '{origin}/api/v1/confirmations' \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --header 'Content-Type: application/json' \
  --data @- <<EOF
{{
  "eventId": "test-$(date +%s)-$RANDOM",
  "action": "$VERILY_ACTION",
  "subject": "$VERILY_SUBJECT",
  "occurredAt": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}}
EOF"#
	)
}

fn confirmations(app_id: String) -> Element {
	let l10n = use_l10n();
	// The owner sends one and comes back here to see what became of it.
	let rows = use_fresh_query(ListAppConfirmations { app_id });
	Log {
		heading: l10n.apps_confirmations_heading(),
		about: &[
			l10n.apps_confirmations_body(),
			l10n.apps_confirmations_unlisted(),
		],
		loading: l10n.apps_confirmations_loading(),
		failed: l10n.apps_confirmations_failed(),
		empty: l10n.apps_confirmations_empty().to_owned(),
		seed: 787,
	}
	.show(rows, |row| row.id.clone(), ConfirmationCard)
}

/// How the App's server asks somebody for a proof, as a request that runs as it
/// is. It names the first return address that it may.
fn proof_example(app: &VerilyAppRow) -> Option<Element> {
	let l10n = use_l10n();
	let origin = page_origin()?;
	let open = remember("app_detail.proof_example", || false);
	let body = section(l10n.apps_ask_heading(), 797).child(chrome::Muted(l10n.apps_ask_body()));
	let reference = chrome::OutsideLink(l10n.apps_ask_reference(), chrome::PROOF_REFERENCE);
	let Some(uri) = app.redirect_uris.iter().find(|uri| returnable(uri)) else {
		return Some(
			body.child(chrome::Body(l10n.apps_ask_address()))
				.child(reference),
		);
	};
	if !open.get() {
		let show = chrome::Quiet(l10n.apps_ask_show(), move || open.set(true), false, 799);
		return Some(body.child(show).child(reference));
	}
	Some(
		body.child(chrome::Body(l10n.apps_ask_values()))
			.child(copyable_code(
				proof_request(&origin, uri),
				l10n.apps_ask_heading(),
				l10n.apps_ask_copy(),
				801,
			))
			.child(chrome::Body(l10n.apps_ask_answer()))
			.child(chrome::Body(l10n.apps_ask_return()))
			.child(reference),
	)
}

/// The documented verification request, for `bash` and `zsh`. Both replace what
/// follows a `$` in it. Phones open no address with a quotation mark, a backtick or
/// a backslash, so nothing else in one is special here or in JSON. Each run makes a
/// new `state`.
fn proof_request(origin: &str, uri: &str) -> String {
	let uri = uri.replace('$', r"\$");
	format!(
		r#"VERILY_APP_KEY='your-app-key'
curl --include '{origin}/api/v1/verification-requests' \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --header 'Content-Type: application/json' \
  --data @- <<EOF
{{
  "kind": "photo",
  "instructions": "Show a pen and a piece of paper.",
  "check": "content",
  "shareEvidence": false,
  "redirectUri": "{uri}",
  "expiresInSeconds": 900,
  "state": "$(openssl rand -hex 16)"
}}
EOF"#
	)
}

fn proof_requests(app_id: String) -> Element {
	let l10n = use_l10n();
	// The owner answers one on a phone and comes back here to see what became of it.
	let rows = use_fresh_query(ListAppProofRequests { app_id });
	Log {
		heading: l10n.apps_requests_heading(),
		about: &[l10n.apps_requests_body()],
		loading: l10n.apps_requests_loading(),
		failed: l10n.apps_requests_failed(),
		empty: l10n.apps_requests_empty().to_owned(),
		seed: 803,
	}
	.show(rows, |row| row.id.clone(), ProofRequestCard)
}

fn deliveries(app: &VerilyAppRow) -> Element {
	let l10n = use_l10n();
	// What they send makes Verily call their server, too.
	let rows = use_fresh_query(ListAppDeliveries {
		app_id: app.id.clone(),
	});
	let empty = if !app.active || app.stopped {
		l10n.apps_deliveries_empty()
	} else if app.webhook_url.is_some() && can_sign(app) {
		l10n.apps_deliveries_empty_test()
	} else {
		l10n.apps_deliveries_empty_setup()
	};
	Log {
		heading: l10n.apps_deliveries_heading(),
		about: &[l10n.apps_deliveries_body()],
		loading: l10n.apps_deliveries_loading(),
		failed: l10n.apps_deliveries_failed(),
		empty: empty.to_owned(),
		seed: 775,
	}
	.show(rows, |row| row.id.clone(), DeliveryCard)
}

/// A part of the page below its cards.
fn section(heading: &'static str, seed: i64) -> Element {
	View()
		.class(theme::STACK)
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
		.child(
			View()
				.class("flex flex-col gap-1")
				.child(chrome::Title(heading))
				.child(sketches::underline(112.0, seed + 2, verily_ink::INK_TONE)),
		)
}

/// The words of one of the page's lists.
struct Log<'a> {
	heading: &'static str,
	about: &'a [&'static str],
	loading: &'static str,
	failed: &'static str,
	empty: String,
	seed: i64,
}

impl Log<'_> {
	fn show<T: Clone + Send + Sync + 'static>(
		self,
		rows: QueryHandle<Vec<T>, FnError>,
		id: fn(&T) -> String,
		card: fn(T) -> Element,
	) -> Element {
		let l10n = use_l10n();
		let Self {
			heading,
			about,
			loading,
			failed,
			empty,
			seed,
		} = self;
		section(heading, seed)
			.children(about.iter().copied().map(chrome::Muted))
			.child(
				View()
					.class("w-full min-w-0")
					.child(Show(
						move || rows.is_loading(),
						move || chrome::Loading(loading),
					))
					.child(Show(
						move || rows.is_error(),
						move || {
							chrome::Failed(failed, l10n.dialog_retry(), move || {
								rows.refetch();
							})
						},
					))
					.child(Show(
						move || rows.data().is_some_and(|rows| rows.is_empty()),
						move || chrome::Muted(empty.clone()),
					))
					.child(
						For(move || rows.data().unwrap_or_default(), id, card).class(theme::STACK),
					),
			)
	}
}

/// The event that a press of "Send a test" makes.
const TEST_EVENT: &str = "webhook.test";
/// A call that asks the App about someone's proof, not one that reports to it.
const QUESTION_EVENT: &str = "attempt.verify";

/// How long the page waits for a test's result. The call itself ends after ten
/// seconds, so then Verily is busy or the network is slow.
const PATIENCE: Duration = Duration::from_secs(30);

/// The last press of "Send a test" by its number, whether the page called the App
/// stopped then, and what came of it. A late answer to an earlier press no longer
/// matches, so it changes nothing.
type LastTest = RwSignal<(u32, bool, Test)>;

#[derive(Clone, Debug, PartialEq)]
enum Test {
	/// None was sent, or the App's address or secret has changed since.
	Ready,
	Waiting,
	/// The call ended, well or not.
	Settled(VerilyAppDeliveryRow),
	/// There was no result in [`PATIENCE`].
	Late,
	/// Verily didn't send it.
	Refused(&'static str),
	/// Verily didn't send it, because it has stopped the App for safety.
	Stopped,
}

fn last_test() -> LastTest {
	remember("app_detail.test", || (0, false, Test::Ready))
}

/// The button that sends a test to the saved address, and what came of it. It's
/// off while the page is `changing` the App, so that the answer is about what
/// that leaves. A press asks again, as it can come before the page shows that.
/// Whether the App is `stopped` can change after the answer.
///
/// `send` asks for one and answers with its id. `look` reads the App's calls.
fn webhook_test<S, L>(
	stopped: bool,
	unsaved: bool,
	changing: impl Fn() -> bool + Send + Sync + 'static,
	last: LastTest,
	send: impl Fn() -> S + Send + Sync + 'static,
	look: impl Fn() -> L + Clone + Send + Sync + 'static,
) -> Element
where
	S: Future<Output = Result<String, FnError>> + 'static,
	L: Future<Output = Vec<VerilyAppDeliveryRow>> + 'static,
{
	let l10n = use_l10n();
	let visit = crate::partner_visit_active();
	let client = use_query_client();
	let off = unsaved || changing();
	let press = move || {
		let (number, _, test) = last.get_untracked();
		if test == Test::Waiting || changing() {
			return;
		}
		let number = number.wrapping_add(1);
		last.set((number, stopped, Test::Waiting));
		// The page is still open, and nothing has replaced this press.
		let waiting = move || {
			visit.try_get_untracked() == Some(true)
				&& last
					.try_get_untracked()
					.is_some_and(|(newest, _, test)| newest == number && test == Test::Waiting)
		};
		let (sent, look, client) = (send(), look.clone(), client.clone());
		Executor::spawn_local(async move {
			let result = async {
				let answer = sent.await;
				let refused = answer.as_ref().err().map(FnError::message);
				let held = refused == Some("safetyHold");
				if held {
					// The last answer can be from before this hold, and then it has no
					// reason.
					drop(client.invalidate_scope(&query_scope::<ListMyModerationCases>()));
				}
				let news = match refused {
					Some("safetyHold" | "appInactive") => true,
					// The server only gets this far when the App isn't stopped.
					None | Some("tooManyTests") => stopped,
					Some(_) => false,
				};
				if news {
					// The rest of the page doesn't know yet, and says so together with
					// this.
					refresh(&client).await;
				}
				match answer {
					Ok(id) => follow(&id, look, waiting).await,
					Err(_) if held => Test::Stopped,
					Err(error) => Test::Refused(refusal(l10n, &error, l10n.error_generic())),
				}
			};
			let result = patiently(result).await;
			if waiting() {
				last.update(|last| last.2 = result);
			}
		});
	};
	let (_, during, test) = last.get();
	if !stopped {
		// Whatever stop there was is over, and what came of this would contradict
		// the next one.
		last.update_untracked(|last| last.1 = false);
	}
	// What came of a test before the stop would contradict the rest of the page.
	// During one there is no call, only a refusal or no answer.
	let over = match test {
		Test::Settled(_) => stopped,
		Test::Late | Test::Refused(_) => stopped && !during,
		_ => false,
	};
	let test = if over { Test::Ready } else { test };
	let button = if test == Test::Waiting {
		chrome::Waiting(l10n.apps_test_send(), false)
	} else {
		chrome::Quiet(l10n.apps_test_send(), press, off, 758)
	};
	let said = match test {
		Test::Waiting => Some(chrome::Body(l10n.apps_test_waiting()).role(AriaRole::Status)),
		_ if unsaved => Some(chrome::Muted(l10n.apps_test_unsaved())),
		Test::Ready => None,
		Test::Settled(row) => Some(match row.last_status_code {
			Some(code) if row.status == "delivered" => {
				chrome::Body(l10n.apps_test_delivered(code)).role(AriaRole::Status)
			}
			Some(code) if row.failure.is_none() => {
				chrome::Body(l10n.apps_test_refused(code)).role(AriaRole::Alert)
			}
			_ => chrome::Body(outcome(&row, l10n)).role(AriaRole::Alert),
		}),
		Test::Late => Some(chrome::Body(l10n.apps_test_late()).role(AriaRole::Status)),
		Test::Refused(why) => Some(chrome::Body(why).role(AriaRole::Alert)),
		Test::Stopped => stopped.then(|| chrome::Body(l10n.apps_test_held()).role(AriaRole::Alert)),
	};
	View()
		.class("flex flex-col gap-2")
		.child(button)
		.children(said)
}

/// Looks at the App's calls until this one has ended, or nobody waits for it.
async fn follow<L>(id: &str, look: impl Fn() -> L, waiting: impl Fn() -> bool) -> Test
where
	L: Future<Output = Vec<VerilyAppDeliveryRow>>,
{
	// Most servers answer at once, so the first looks come sooner.
	for wait in [1, 1, 2, 2].into_iter().chain(std::iter::repeat(3)) {
		if try_sleep(Duration::from_secs(wait)).await.is_err() || !waiting() {
			break;
		}
		let ended = |row: &VerilyAppDeliveryRow| row.id == id && row.status != "pending";
		if let Some(row) = look().await.into_iter().find(ended) {
			return Test::Settled(row);
		}
	}
	Test::Late
}

/// The result, or [`Test::Late`] when there's none in [`PATIENCE`].
async fn patiently(result: impl Future<Output = Test>) -> Test {
	let mut result = pin!(result);
	let mut late = pin!(try_sleep(PATIENCE));
	poll_fn(|context| match result.as_mut().poll(context) {
		Poll::Pending => late.as_mut().poll(context).map(|_| Test::Late),
		ended => ended,
	})
	.await
}

/// What came of a call that has ended, in plain words.
fn outcome(row: &VerilyAppDeliveryRow, l10n: L10n) -> String {
	let question = row.event_type == QUESTION_EVENT;
	if let Some(answer) = row.answer.as_deref() {
		let said = match answer {
			"accepted" => l10n.apps_question_accepted(),
			"rejected" => l10n.apps_question_rejected(),
			"pending" => l10n.apps_question_pending(),
			"confirmed" => l10n.apps_question_confirmed(),
			"expired" => l10n.apps_question_expired(),
			"closed" => l10n.apps_question_closed(),
			_ => l10n.apps_question_answered(),
		};
		return said.to_owned();
	}
	let why = match (row.failure.as_deref(), row.last_status_code) {
		(None, _) if row.status == "delivered" => l10n.apps_delivery_succeeded(),
		(None, Some(code)) if question && code != 200 => {
			return l10n.apps_question_wrong_status(code);
		}
		(None, Some(code)) => return l10n.apps_delivery_refused(code),
		// From before Verily kept the reason.
		(None, None) => l10n.apps_delivery_no_answer(),
		(Some("timeout"), _) => l10n.apps_delivery_timeout(),
		(Some("connection_failed"), _) => l10n.apps_delivery_connection_failed(),
		(Some("tls_failure"), _) => l10n.apps_delivery_tls_failure(),
		(Some("host_not_public"), _) => l10n.apps_delivery_host_not_public(),
		(Some("invalid_url"), _) => l10n.apps_delivery_invalid_url(),
		(Some("no_secret"), _) => l10n.apps_delivery_no_secret(),
		(Some("unavailable"), _) => l10n.apps_delivery_unavailable(),
		(Some("withheld"), _) if question => l10n.apps_question_withheld(),
		(Some("withheld"), _) => l10n.apps_delivery_withheld(),
		(Some("invalid_answer"), _) => l10n.apps_delivery_invalid_response(),
		(Some("too_large"), _) => l10n.apps_delivery_too_large(),
		(Some(_), _) => l10n.apps_delivery_failed_other(),
	};
	why.to_owned()
}

#[component]
fn DeliveryCard(row: VerilyAppDeliveryRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let name = match row.event_type.as_str() {
		"attempt.verified" => l10n.apps_event_attempt_verified(),
		"attempt.rejected" => l10n.apps_event_attempt_rejected(),
		"payout.released" => l10n.apps_event_payout_released(),
		"verification_request.completed" => l10n.apps_event_request_completed(),
		QUESTION_EVENT => l10n.apps_event_attempt_verify(),
		TEST_EVENT => l10n.apps_event_test(),
		_ => l10n.apps_event_other(),
	};
	let under_way = row.status == "delivering" || (row.status == "pending" && row.attempts == 0);
	// Nobody expects another call after a test or an event that was held back.
	let final_call = row.event_type == TEST_EVENT || row.failure.as_deref() == Some("withheld");
	let next = match row.status.as_str() {
		_ if under_way => Some(l10n.apps_event_status_delivering().to_owned()),
		"pending" => Some(l10n.apps_event_status_pending().to_owned()),
		"delivered" => row
			.last_status_code
			.map(|code| l10n.apps_delivery_http(code)),
		"failed" => (!final_call).then(|| l10n.apps_event_status_failed().to_owned()),
		other => Some(other.to_owned()),
	};
	let due = row.created_at_unix.and_then(|at| moment(at, l10n));
	View()
		.class("flex flex-col gap-2")
		.child(chrome::Label(name))
		.children(due.map(chrome::Muted))
		.children((!under_way).then(|| chrome::Body(outcome(&row, l10n))))
		.children(next.map(chrome::Muted))
		.child(chrome::Muted(l10n.apps_delivery_event(&row.event_type)))
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
}

/// Why Verily answered a confirmation as it did, in plain words.
fn reason(row: &VerilyAppConfirmation, l10n: L10n) -> &'static str {
	if row.accepted {
		return l10n.apps_reason_confirmed();
	}
	match row.code.as_deref() {
		Some("unknown_action") => l10n.apps_reason_unknown_action(),
		Some("unknown_subject") => l10n.apps_reason_unknown_subject(),
		Some("unknown_attempt") => l10n.apps_reason_unknown_attempt(),
		Some("pull_requires_attempt") => l10n.apps_reason_attempt_missing(),
		Some("no_open_pull_check") => l10n.apps_reason_not_asked(),
		Some("occurred_at_out_of_range") => l10n.apps_reason_out_of_range(),
		Some("occurred_outside_period") => l10n.apps_reason_outside_period(),
		Some("occurred_outside_window") => l10n.apps_reason_outside_window(),
		Some("action_unavailable") => l10n.apps_reason_unavailable(),
		_ => l10n.apps_reason_other(),
	}
}

#[component]
fn ConfirmationCard(row: VerilyAppConfirmation) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let outcome = if row.accepted {
		l10n.apps_confirmation_accepted()
	} else {
		l10n.apps_confirmation_rejected()
	};
	let action = row.action_title.as_deref();
	let code = row.code.as_deref();
	View()
		.class("flex flex-col gap-2")
		// The next section starts with a line, so the last entry doesn't end in one.
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
		.child(chrome::Label(outcome))
		.children(moment(row.received_at_unix, l10n).map(chrome::Muted))
		.child(chrome::Body(reason(&row, l10n)))
		.children(action.map(|title| chrome::Muted(l10n.apps_confirmation_action(title))))
		.child(chrome::Muted(l10n.apps_confirmation_event(&row.event_id)))
		.children(code.map(|code| chrome::Muted(l10n.apps_confirmation_code(code))))
}

/// What the receipt of a request says now, in plain words.
fn receipt_status(status: Option<&str>, l10n: L10n) -> &'static str {
	match status {
		None => l10n.apps_request_waiting(),
		Some("pendingReview") => l10n.apps_request_checking(),
		Some("verified") => l10n.apps_request_passed(),
		Some("rejected") => l10n.apps_request_failed(),
		Some("declined") => l10n.apps_request_declined(),
		Some("expired") => l10n.apps_request_expired(),
		Some(_) => l10n.apps_request_unknown(),
	}
}

#[component]
fn ProofRequestCard(row: VerilyAppProofRequest) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let kind = match row.kind {
		VerificationRequestKind::Video => l10n.review_kind_video(),
		VerificationRequestKind::Photo => l10n.review_kind_photo(),
		VerificationRequestKind::Audio => l10n.review_kind_audio(),
		VerificationRequestKind::Location => l10n.review_kind_location(),
	};
	let asked = row.instructions.as_deref().map_or_else(
		|| kind.to_owned(),
		|words| l10n.apps_request_asked(kind, words),
	);
	View()
		.class("flex flex-col gap-2")
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
		.child(chrome::Label(receipt_status(row.status.as_deref(), l10n)))
		.children(moment(row.created_at_unix, l10n).map(chrome::Muted))
		.child(chrome::Body(asked))
		.child(chrome::Muted(l10n.apps_request_id(&row.id)))
}

#[component]
fn ActionCard(row: VerilyAppAction) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let how = match row.mode {
		ConfirmationMode::Push => l10n.editor_app_mode_push(),
		ConfirmationMode::Pull => l10n.editor_app_mode_pull(),
	};
	let stands = availability::standing(row.availability, row.opens_at_unix, &l10n);
	let label = l10n.apps_action_key_label(&row.title);
	let copy = l10n.apps_action_key_copy(&row.title);
	View()
		.class("flex flex-col gap-2")
		.child(WiredDivider::builder().seed(seed).theme(theme::PEN).build())
		.child(chrome::Label(row.title.clone()))
		.child(
			View()
				.class("flex-row flex-wrap items-center gap-x-3")
				.child(chrome::Body(stands))
				.child(chrome::Muted(how)),
		)
		.child(selectable_code(row.action_key.clone(), &label))
		.child(chrome::CopyButton(
			row.action_key,
			l10n.apps_key_copy(),
			Some(copy),
			seed,
		))
}

fn moment(unix: i64, l10n: L10n) -> Option<String> {
	let at = Timestamp::from_timestamp(unix, 0)?;
	Some(availability::date(at, availability::now(), &l10n))
}

#[cfg(test)]
mod tests {
	use std::cell::RefCell;
	use std::sync::Mutex;
	use std::sync::atomic::AtomicBool;
	use std::sync::atomic::AtomicUsize;
	use std::sync::atomic::Ordering;

	use leptoskit::native::NativeKind;
	use leptoskit::query::QueryFilter;
	use leptoskit::query::QueryScope;
	use leptoskit::reactive::Owner;
	use leptoskit::rpc::Operation;
	use leptoskit_testing::Finder;
	use leptoskit_testing::Widget;

	use super::*;
	use crate::follow::tests::{go_to, leads_to};
	use crate::model::ActionFilter;
	use crate::model::ModerationCaseRow;
	use crate::partner_test::{
		ButtonState, Visit, any_action, assert_asks_once, assert_link, button, copied,
		credential_count, serve_from, serving, tester, wrong,
	};

	/// A working key, from a server that doesn't say when anything happened.
	fn key(name: &str) -> VerilyAppKey {
		VerilyAppKey {
			id: name.into(),
			prefix: format!("vly_{name}"),
			revoked: false,
			created_at_unix: None,
			last_used_at_unix: None,
			revoked_at_unix: None,
		}
	}

	fn app(active: bool) -> VerilyAppRow {
		VerilyAppRow {
			id: "first".into(),
			name: "Hiker".into(),
			slug: "hiker".into(),
			active,
			stopped: false,
			webhook_url: None,
			webhook_signed: true,
			signing_secret_state: None,
			signing_secret_version: None,
			previous_secret_until_unix: None,
			key_prefix: "vly_current".into(),
			keys: vec![
				VerilyAppKey {
					revoked: true,
					..key("old")
				},
				key("current"),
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
				[Change::RotateSecret(_)] => action == "Rotate secret",
				_ => false,
			});
		}
	}

	/// The App's own part of the page, and what its buttons send.
	fn settings(app: VerilyAppRow) -> (leptoskit_testing::WidgetTester, Arc<Mutex<Vec<Change>>>) {
		crate::test_runtime::set_clock(1_798_231_585_000);
		let sent = Arc::new(Mutex::new(Vec::new()));
		let seen = sent.clone();
		let mut ui = tester(move || {
			let seen = seen.clone();
			controls(
				&app,
				remember("panel", || Panel::Ready),
				remember("uri", String::new),
				move |change| seen.lock().unwrap().push(change),
			)
		});
		ui.resize(390.0, 2400.0).unwrap();
		(ui, sent)
	}

	/// The lines between two others.
	fn between(ui: &leptoskit_testing::WidgetTester, start: &str, end: &str) -> Vec<String> {
		let lines = lines(ui).into_iter();
		let after = lines.skip_while(|line| line != start).skip(1);
		after.take_while(|line| line != end).collect()
	}

	const MADE: Option<i64> = Some(1_735_894_800);
	const USED: Option<i64> = Some(1_767_430_800);
	const REVOKED: Option<i64> = Some(1_767_434_400);

	#[test]
	fn each_key_says_when_it_was_made_last_used_and_revoked() {
		let dated = |name| VerilyAppKey {
			created_at_unix: MADE,
			..key(name)
		};
		let used = |name| VerilyAppKey {
			last_used_at_unix: USED,
			..dated(name)
		};
		let revoked = |key| VerilyAppKey {
			revoked: true,
			revoked_at_unix: REVOKED,
			..key
		};
		let made = "Made 3 January 2025, 09:00 UTC";
		let last = "Last used 3 January, 09:00 UTC";
		let gone = "Revoked 3 January, 10:00 UTC";
		let unused = "No use recorded";
		let shown = |active, keys: Vec<VerilyAppKey>| {
			let (ui, _) = settings(VerilyAppRow {
				keys,
				..app(active)
			});
			let end = if active {
				"New key"
			} else {
				"nothing comes after them"
			};
			between(&ui, "Keys", end)
		};

		assert_eq!(
			shown(
				true,
				vec![used("a"), revoked(used("b")), revoked(dated("c"))]
			),
			[
				"vly_a", "Revoke", made, last, //
				"vly_b", made, last, gone, //
				"vly_c", made, unused, gone,
			]
		);
		assert_eq!(
			shown(true, vec![dated("a")]),
			["vly_a", "Revoke", made, unused]
		);
		// Revoking the App stops its keys without a date of their own.
		let stopped = VerilyAppKey {
			revoked: true,
			..used("a")
		};
		assert_eq!(
			shown(false, vec![stopped, revoked(dated("b"))]),
			["vly_a", made, last, "Revoked", "vly_b", made, unused, gone]
		);
		// An older server says nothing, so the page doesn't call a key unused.
		let old = VerilyAppKey {
			revoked: true,
			..key("b")
		};
		assert_eq!(
			shown(true, vec![key("a"), old]),
			["vly_a", "Revoke", "vly_b", "Revoked"]
		);
	}

	#[test]
	fn the_last_use_is_there_when_the_owner_revokes_a_key() {
		const BODY: &str =
			"Requests sent with vly_a stop working right away. Any other key keeps working.";
		for (created_at_unix, last_used_at_unix, use_) in [
			(MADE, USED, Some("Last used 3 January, 09:00 UTC")),
			(MADE, None, Some("No use recorded")),
			(None, None, None),
		] {
			let keys = vec![VerilyAppKey {
				created_at_unix,
				last_used_at_unix,
				..key("a")
			}];
			let (mut ui, sent) = settings(VerilyAppRow { keys, ..app(true) });
			ui.tap(&button("Revoke vly_a")).unwrap();
			let expected = [BODY].into_iter().chain(use_).collect::<Vec<_>>();
			assert_eq!(between(&ui, "Revoke this key?", "Cancel"), expected);
			ui.tap(&button("Revoke")).unwrap();
			assert!(
				matches!(sent.lock().unwrap().as_slice(), [Change::Revoke(key)] if key.id == "a")
			);
		}
	}

	#[test]
	fn a_use_while_the_owner_decides_shows_up_in_the_question() {
		let used = |at| VerilyAppRow {
			keys: vec![VerilyAppKey {
				created_at_unix: MADE,
				last_used_at_unix: at,
				..key("a")
			}],
			..app(true)
		};
		let mut page = page(None, true, true);
		let list = |page: &mut Visit, at| {
			LISTED.set(vec![used(at)]);
			list_apps(&page.client);
			page.ui.pump();
		};
		let asked = |page: &Visit| between(&page.ui, "Revoke this key?", "Cancel");
		list(&mut page, USED);
		page.press("Revoke vly_a", 0);
		assert_eq!(asked(&page)[1..], ["Last used 3 January, 09:00 UTC"]);
		list(&mut page, REVOKED);
		assert_eq!(asked(&page)[1..], ["Last used 3 January, 10:00 UTC"]);
	}

	#[test]
	fn the_page_says_which_secret_signs_and_until_when_the_last_one_does() {
		for (version, until, shown) in [
			(Some(1), None, &["Signing secret: version 1"][..]),
			(Some(0), None, &["Signing secret: version 0"]),
			(
				Some(2),
				USED,
				&[
					"Signing secret: version 2",
					"The previous one also signs until 3 January, 09:00 UTC.",
				],
			),
			// An older server.
			(None, None, &[]),
		] {
			// One that sends the version can still be older than the state.
			let state = version.map(|_| SigningSecretState::Signs);
			for state in [None, state] {
				let app = VerilyAppRow {
					signing_secret_state: state,
					signing_secret_version: version,
					previous_secret_until_unix: until,
					..app(true)
				};
				let (mut ui, sent) = settings(app);
				assert_eq!(between(&ui, "Save changes", "Rotate secret"), shown);
				ui.tap(&button("Rotate secret")).unwrap();
				assert!(ui.find(&button("Cancel")).is_ok());
				assert!(sent.lock().unwrap().is_empty());
				ui.tap(&button("Rotate secret")).unwrap();
				assert_eq!(rotations(&sent), [("first".into(), version)]);
			}
		}
	}

	/// The App and the version of its secret in each call for a new secret.
	fn rotations(sent: &Mutex<Vec<Change>>) -> Vec<(String, Option<i64>)> {
		let sent = sent.lock().unwrap();
		let call = |change: &Change| match change {
			Change::RotateSecret(call) => (call.app_id.clone(), call.seen_version),
			_ => panic!("another change"),
		};
		sent.iter().map(call).collect()
	}

	#[test]
	fn an_app_without_a_secret_says_why_to_issue_one() {
		// The first comes from an older server.
		for state in [None, Some(SigningSecretState::NotIssued)] {
			let app = VerilyAppRow {
				webhook_signed: false,
				signing_secret_state: state,
				signing_secret_version: Some(0),
				..app(true)
			};
			let (mut ui, sent) = settings(app);
			assert_eq!(
				between(&ui, "Save changes", "Issue secret"),
				[
					"No signing secret yet",
					"Issue one so your server can check that each call came from Verily.",
				]
			);
			assert!(ui.find_all(&button("Rotate secret")).is_empty());
			// It replaces nothing, so there's nothing to confirm.
			ui.tap(&button("Issue secret")).unwrap();
			assert_eq!(rotations(&sent), [("first".into(), Some(0))]);
		}
	}

	/// The server refuses to make another secret for such an App, and to test
	/// its webhook.
	#[test]
	fn an_app_whose_secret_cannot_sign_offers_no_other() {
		let unavailable = Some(SigningSecretState::Unavailable);
		for (state, signed, version) in [
			// An older server.
			(None, false, 1),
			(unavailable, false, 1),
			// Something says that it had a secret before there were versions.
			(unavailable, false, 0),
			// It has one that this server can't make.
			(unavailable, true, 1),
		] {
			let (ui, _) = settings(VerilyAppRow {
				webhook_url: Some("https://hiker.example/verily".into()),
				webhook_signed: signed,
				signing_secret_state: state,
				signing_secret_version: Some(version),
				..app(true)
			});
			assert_eq!(
				between(&ui, "Save changes", "Keys"),
				["Webhooks aren't available right now. This isn't a problem with your server."],
				"{state:?} {signed} {version}"
			);
			for name in ["Issue secret", "Rotate secret", SEND] {
				assert!(ui.find_all(&button(name)).is_empty(), "{name}");
			}
		}
	}

	#[test]
	fn an_answer_from_before_the_dates_still_reads() {
		let row: VerilyAppRow = serde_json::from_value(serde_json::json!({
			"id": "first", "name": "Hiker", "slug": "hiker", "webhook_url": null,
			"webhook_signed": true, "active": true, "key_prefix": "vly_current",
			"keys": [
				{ "id": "old", "prefix": "vly_old", "revoked": true },
				{ "id": "current", "prefix": "vly_current", "revoked": false },
			],
			"redirect_uris": ["demo://return"],
		}))
		.unwrap();
		assert_eq!(row, app(true));
	}

	const FAILED: &str = "We couldn't load your apps";

	type Answer = fn() -> Result<Panel, FnError>;

	/// The field called `name` that can be typed into. On a phone, an address
	/// that is saved is a text area with the same name.
	fn input(name: &str) -> Finder {
		Finder::role(NativeKind::TextInput, name)
	}

	/// The App's page with a server that answers every change with `answer`.
	/// Reading the list fails, as always in a unit test, until [`Self::list`].
	struct Managed {
		ui: leptoskit_testing::WidgetTester,
		answer: Arc<Mutex<Answer>>,
		sent: Arc<Mutex<Vec<Change>>>,
		client: QueryClient,
		/// Whether its owner is on another page.
		away: RwSignal<bool>,
	}

	impl Managed {
		fn open(app: VerilyAppRow, answer: Answer) -> Self {
			crate::test_runtime::set_clock(1_798_231_585_000);
			LISTED.set(vec![app]);
			let shared = Arc::new(Mutex::new(None));
			let seen = shared.clone();
			let answer = Arc::new(Mutex::new(answer));
			let sent = Arc::new(Mutex::new(Vec::new()));
			let (answers, sending) = (answer.clone(), sent.clone());
			let mut ui = tester(move || {
				let away = remember("away", || false);
				seen.lock().unwrap().get_or_insert_with(|| {
					list_apps(&use_query_client());
					(use_query_client(), away)
				});
				if away.get() {
					// A visit takes these with it when it ends.
					remember("app_detail.panel", || Panel::Ready).set(Panel::Ready);
					problems().set(Problems::default());
					return View();
				}
				let route = AppDetail {
					app: "first".into(),
				};
				let navigation = Navigation::new(Route::AppDetail(route.clone()));
				let (answers, sending) = (answers.clone(), sending.clone());
				manage(&route, &navigation, move |_, change| {
					sending.lock().unwrap().push(change);
					let answer = *answers.lock().unwrap();
					std::future::ready(answer())
				})
			});
			ui.resize(390.0, 9000.0).unwrap();
			let (client, away) = shared.lock().unwrap().take().unwrap();
			Self {
				ui,
				answer,
				sent,
				client,
				away,
			}
		}

		/// The page of [`hooked`], filled in so that every button of
		/// [`CHANGES`] can be pressed. "Save changes" removes its webhook.
		fn ready(answer: Answer) -> Self {
			let mut page = Self::open(hooked(), answer);
			page.write("Webhook address", "");
			page.write("Return address", RETURN);
			page
		}

		fn write(&mut self, field: &str, text: &str) {
			self.ui.enter_text(&input(field), text).unwrap();
		}

		fn written(&self, field: &str) -> String {
			self.ui
				.find(&input(field))
				.unwrap()
				.props
				.value
				.clone()
				.unwrap()
		}

		/// Presses this button and agrees if it asks. The page then waits for
		/// the list.
		fn make(&mut self, name: &str) {
			self.press(name);
			if let Some(question) = question_of(name) {
				self.press(question.confirm);
			}
			assert!(self.reads(), "{name}");
		}

		/// Presses this button, which gets this `answer`, and brings the list.
		fn make_with(&mut self, name: &str, answer: Answer) {
			*self.answer.lock().unwrap() = answer;
			self.press(name);
			self.list(vec![hooked()]);
		}

		fn sent(&self) -> usize {
			self.sent.lock().unwrap().len()
		}

		fn state(&self, name: &str) -> ButtonState {
			ButtonState::of(&self.ui.find(&button(name)).expect(name))
		}

		/// The latest time that something asked for the focus to come here.
		fn focus(&self, finder: &Finder) -> Option<u64> {
			self.ui.find(finder).unwrap().props.focus_request
		}

		fn press(&mut self, name: &str) {
			self.ui.tap(&button(name)).unwrap();
			wait(&mut self.ui, 0);
		}

		/// Presses both before the page redraws.
		fn press_quickly(&mut self, names: [&str; 2]) {
			for name in names {
				let frame = self.ui.find(&button(name)).unwrap().frame;
				let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
				let surface = self.ui.surface();
				let target = surface.hit_test(x, y).unwrap();
				surface.dispatch_event(target, &leptoskit::native::NativeEvent::Press);
			}
			wait(&mut self.ui, 0);
		}

		/// Answers the page's question for the list, or tells it unasked.
		fn list(&mut self, apps: Vec<VerilyAppRow>) {
			self.client.cancel_queries(QueryFilter::all());
			crate::test_runtime::settle();
			self.learn(apps);
		}

		/// Brings a newer list, and leaves the page waiting for its own.
		fn learn(&mut self, apps: Vec<VerilyAppRow>) {
			LISTED.set(apps);
			list_apps(&self.client);
			self.ui.pump();
		}

		/// Whether the page waits for the list.
		fn reads(&self) -> bool {
			let list = QueryFilter::scope(&query_scope::<ListMyApps>());
			self.client.fetching_count_matching(list) == 1
		}

		fn shows(&self, text: &str) -> usize {
			self.ui.find_all(&Finder::text(text)).len()
		}
	}

	/// The page right after it got a new credential, and how often it shows it.
	fn new_credentials() -> [(Managed, impl Fn(&Managed) -> usize); 2] {
		let count = |label: &'static str| {
			move |page: &Managed| credential_count(&page.ui, label, "synthetic-once")
		};
		let mut key = Managed::open(app(true), || Ok(Panel::Key("synthetic-once".into())));
		key.press("New key");
		let mut secret = Managed::open(app(true), || Ok(Panel::Secret("synthetic-once".into())));
		secret.press("Rotate secret");
		secret.press("Rotate secret");
		[
			(key, count("Save your app key")),
			(secret, count("Save your signing secret")),
		]
	}

	#[test]
	fn a_new_credential_does_not_wait_for_the_list() {
		for (page, shown) in new_credentials() {
			assert!(page.reads());
			assert_eq!(shown(&page), 1);
		}
	}

	#[test]
	fn a_new_credential_has_the_page_to_itself() {
		for (page, shown) in new_credentials() {
			assert_eq!(shown(&page), 1);
			for card in CARDS {
				assert_eq!(page.shows(card), 0, "{card}");
			}
			for name in CHANGES {
				assert!(page.ui.find_all(&button(name)).is_empty(), "{name}");
			}
			assert_eq!(page.ui.find_all(&button("I've saved it")).len(), 1);
		}
	}

	const CARDS: [&str; 3] = ["Webhook", "Keys", "Return addresses"];
	const RETURN: &str = "https://hiker.example/verily";
	const GENERIC: &str = "Something went wrong. Try again in a moment.";
	const SAVING: &str = "Saving…";
	const BAD_ADDRESS: &str = "Use an exact https address on a public host, or your app's own scheme with at least two dots, such as com.example.app://verily. Phones don't open others. Wildcards, #fragments, quotation marks and brackets aren't allowed.";
	const KEY_LIMIT: &str = "An App can have two working keys. Revoke one to make another.";

	/// Every button that changes [`hooked`], from the top down.
	const CHANGES: [&str; 7] = [
		"Save changes",
		"Rotate secret",
		"Revoke vly_current",
		"New key",
		"Remove demo://return",
		"Add address",
		"Revoke this App",
	];

	struct Question {
		/// The button that asks it, and the words on that.
		name: &'static str,
		label: &'static str,
		title: &'static str,
		confirm: &'static str,
		/// What stands right above it.
		above: &'static str,
	}

	const QUESTIONS: [Question; 5] = [
		Question {
			name: "Save changes",
			label: "Save changes",
			title: "Remove address",
			confirm: "Remove",
			above: "Webhook address",
		},
		Question {
			name: "Rotate secret",
			label: "Rotate secret",
			title: "Rotate secret",
			confirm: "Rotate secret",
			above: "Signing secret: version 1",
		},
		Question {
			name: "Revoke vly_current",
			label: "Revoke",
			title: "Revoke this key?",
			confirm: "Revoke",
			above: "No use recorded",
		},
		Question {
			name: "Remove demo://return",
			label: "Remove",
			title: "Remove this return address?",
			confirm: "Remove",
			above: "demo://return",
		},
		Question {
			name: "Revoke this App",
			label: "Revoke this App",
			title: "Revoke Hiker?",
			confirm: "Revoke",
			above: "Add address",
		},
	];

	fn question_of(name: &str) -> Option<&'static Question> {
		QUESTIONS.iter().find(|question| question.name == name)
	}

	/// An App with everything that its page can change.
	fn hooked() -> VerilyAppRow {
		VerilyAppRow {
			webhook_url: Some("https://hiker.example/hook".into()),
			signing_secret_version: Some(1),
			keys: vec![VerilyAppKey {
				created_at_unix: MADE,
				..key("current")
			}],
			..app(true)
		}
	}

	#[test]
	fn a_question_takes_the_place_of_its_button_and_moves_nothing_else() {
		for question in &QUESTIONS {
			let Question { name, title, .. } = question;
			let mut page = Managed::ready(|| panic!("nobody agreed"));
			let before = lines(&page.ui);
			let from = page.ui.find(&button(name)).unwrap().frame;
			page.press(name);

			let after = lines(&page.ui);
			// The button is gone, so these are the question's own words.
			let start = after.iter().position(|line| line == title).unwrap();
			let end = start
				+ after[start..]
					.iter()
					.position(|line| line == "Cancel")
					.unwrap();
			assert_eq!(after[end + 1], question.confirm, "{name}");
			// A phone shows an address in a field, which has no line.
			if !cfg!(feature = "native") || question.above != "demo://return" {
				assert_eq!(after[start - 1], question.above, "{name}");
			}
			let mut others = after;
			others.drain(start..=end + 1);
			let mut wanted = before;
			let label = wanted.iter().position(|line| line == question.label);
			wanted.remove(label.unwrap());
			assert_eq!(others, wanted, "{name}");

			// Beside a key's button are its dates, and its question is below both.
			let asked = Finder::aria_role(AriaRole::Group, *title);
			let below = page.ui.find(&asked).unwrap().frame.y - from.y;
			assert!((0.0..=100.0).contains(&below), "{name}: {below}");
		}
	}

	#[test]
	fn a_question_takes_the_focus_and_gives_it_back_to_its_button() {
		for Question {
			name,
			title,
			confirm,
			..
		} in &QUESTIONS
		{
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			let asked = Finder::aria_role(AriaRole::Group, *title);
			page.press(name);
			let first = page.focus(&asked);
			assert!(first.is_some(), "{name}");
			page.press("Cancel");
			assert!(page.ui.find_all(&asked).is_empty());
			let back = page.focus(&button(name));
			assert!(back > first, "{name}");
			assert_eq!(page.sent(), 0);

			page.press(name);
			let second = page.focus(&asked);
			assert!(second > back, "{name}");
			page.press(confirm);
			assert!(page.ui.find_all(&asked).is_empty());
			let waits = page.focus(&button(SAVING));
			assert!(waits > second, "{name}");
			// It stays there when the change is refused.
			page.list(vec![hooked()]);
			assert_eq!(page.focus(&button(name)), waits, "{name}");
		}
	}

	#[test]
	fn the_page_makes_one_change_at_a_time_and_waits_at_its_button() {
		for name in CHANGES {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			let others = || CHANGES.into_iter().filter(|other| *other != name);
			let off = |page: &mut Managed| {
				for other in others() {
					assert_eq!(page.state(other), ButtonState::Disabled, "{name}: {other}");
					page.ui.tap(&button(other)).unwrap_err();
				}
			};
			let (all, spot) = (lines(&page.ui), page.ui.find(&button(name)).unwrap().frame);
			page.press(name);
			if let Some(question) = question_of(name) {
				off(&mut page);
				assert_eq!(page.sent(), 0, "{name}");
				page.press(question.confirm);
			}
			assert_eq!((page.sent(), page.reads()), (1, true), "{name}");
			off(&mut page);
			assert_eq!(page.state(SAVING), ButtonState::BUSY, "{name}");
			let _ = page.ui.tap(&button(SAVING));
			assert_eq!(page.sent(), 1, "{name}");
			// Only the button's own words change, and it stays where it was.
			let label = question_of(name).map_or(name, |question| question.label);
			let mut wanted = all.clone();
			let at = wanted.iter().position(|line| line == label).unwrap();
			wanted[at] = SAVING.into();
			assert_eq!(lines(&page.ui), wanted, "{name}");
			assert_eq!(page.ui.find(&button(SAVING)).unwrap().frame.y, spot.y);

			page.list(vec![hooked()]);
			for each in CHANGES {
				assert_eq!(page.state(each), ButtonState::Ready, "{name}: {each}");
			}
		}
	}

	#[test]
	fn a_second_press_before_the_page_redraws_changes_nothing() {
		for second in CHANGES {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			page.press_quickly(["New key", second]);
			assert!(matches!(
				page.sent.lock().unwrap().as_slice(),
				[Change::NewKey]
			));
			assert_eq!(page.state(SAVING), ButtonState::BUSY, "{second}");
			assert!(page.ui.find_all(&button("Cancel")).is_empty(), "{second}");
		}
	}

	#[test]
	fn a_press_right_after_a_question_was_asked_leaves_it_there() {
		for Question { name, title, .. } in &QUESTIONS {
			for second in CHANGES {
				let mut page = Managed::ready(|| panic!("nobody agreed"));
				page.press_quickly([name, second]);
				let asked = Finder::aria_role(AriaRole::Group, *title);
				assert!(page.ui.find(&asked).is_ok(), "{name}: {second}");
				assert_eq!(page.sent(), 0, "{name}: {second}");
			}
		}
	}

	#[test]
	fn agreeing_twice_makes_the_change_once() {
		for Question { name, confirm, .. } in &QUESTIONS {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			page.press(name);
			page.press_quickly([confirm, confirm]);
			assert_eq!((page.sent(), page.reads()), (1, true), "{name}");
		}
	}

	#[test]
	fn cancelling_what_was_just_agreed_to_changes_nothing() {
		for Question { name, confirm, .. } in &QUESTIONS {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			page.press(name);
			page.press_quickly([confirm, "Cancel"]);
			assert_eq!((page.sent(), page.reads()), (1, true), "{name}");
			assert_eq!(page.state(SAVING), ButtonState::BUSY, "{name}");
			page.list(vec![hooked()]);
			assert!(says(&page.ui, AriaRole::Alert, GENERIC), "{name}");
		}
		// The server shows a new secret only this once.
		let mut page = Managed::open(hooked(), || Ok(Panel::Secret("synthetic-once".into())));
		page.press("Rotate secret");
		page.press_quickly(["Rotate secret", "Cancel"]);
		let shown = credential_count(&page.ui, "Save your signing secret", "synthetic-once");
		assert_eq!(shown, 1);
	}

	#[test]
	fn agreeing_to_what_was_just_cancelled_sends_nothing() {
		for Question { name, confirm, .. } in &QUESTIONS {
			let mut page = Managed::ready(|| panic!("nobody agreed"));
			page.press(name);
			page.press_quickly(["Cancel", confirm]);
			assert_eq!((page.sent(), page.reads()), (0, false), "{name}");
			for each in CHANGES {
				assert_eq!(page.state(each), ButtonState::Ready, "{name}: {each}");
			}
		}
	}

	#[test]
	fn a_refused_change_says_why_at_its_button() {
		for name in CHANGES {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			let all = lines(&page.ui);
			page.make(name);
			page.list(vec![hooked()]);
			assert!(says(&page.ui, AriaRole::Alert, GENERIC), "{name}");
			let mut others = lines(&page.ui);
			others.retain(|line| line != GENERIC);
			assert_eq!(others, all, "{name}");

			let alert = page.ui.find(&Finder::text(GENERIC)).unwrap().frame;
			let button = page.ui.find(&button(name)).unwrap().frame;
			let (above, below) = if name == "Add address" {
				(alert, button)
			} else {
				(button, alert)
			};
			// A key's dates are between its button and what came of that.
			let gap = below.y - (above.y + above.height);
			assert!((0.0..=70.0).contains(&gap), "{name}: {gap}");
			assert_eq!(page.written("Return address"), RETURN, "{name}");
		}
	}

	#[test]
	fn a_refused_return_address_can_be_corrected_in_its_field() {
		let field = input("Return address");
		let mut page = Managed::open(hooked(), || {
			Err(FnError::Invalid("invalidRedirectUri".into()))
		});
		page.write("Return address", "http://example.com");
		page.make("Add address");
		// What is on its way can't change any more.
		assert_eq!(page.ui.find(&field).unwrap().props.enabled, Some(false));
		page.list(vec![hooked()]);

		let input = page.ui.find(&field).unwrap();
		assert_eq!(input.props.enabled, Some(true));
		assert_eq!(input.props.value.as_deref(), Some("http://example.com"));
		// A screen reader hears it at once, and again in the field.
		assert!(says(&page.ui, AriaRole::Alert, BAD_ADDRESS));
		let why = page.ui.find(&Finder::text(BAD_ADDRESS)).unwrap();
		assert!(input.props.aria().invalid.is_some());
		assert_eq!(
			input.props.aria().described_by,
			[why.props.id.clone().unwrap()]
		);
		let add = page.ui.find(&button("Add address")).unwrap().frame;
		assert!(input.frame.y + input.frame.height <= why.frame.y);
		assert!(why.frame.y - (input.frame.y + input.frame.height) < 30.0);
		assert!(why.frame.y + why.frame.height <= add.y);

		*page.answer.lock().unwrap() = || Ok(Panel::Ready);
		page.write("Return address", RETURN);
		page.make("Add address");
		page.list(vec![hooked()]);
		assert_eq!(page.shows(BAD_ADDRESS), 0);
		assert_eq!(page.written("Return address"), "");
		assert!(matches!(
			page.sent.lock().unwrap().as_slice(),
			[Change::Add(first), Change::Add(second)]
				if first == "http://example.com" && second == RETURN
		));
	}

	/// Otherwise a screen reader goes on reading the reason for a good address.
	#[test]
	fn typing_a_return_address_takes_only_its_own_refusal_away() {
		let field = input("Return address");
		let mut page = Managed::open(hooked(), || {
			Err(FnError::Invalid("invalidRedirectUri".into()))
		});
		page.write("Return address", "http://hiker.example");
		page.make("Add address");
		page.list(vec![hooked()]);
		// The field itself, where it stands, and who asked for the focus.
		let place = |page: &Managed| {
			let Widget { props, frame, .. } = page.ui.find(&field).unwrap();
			let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
			let node = page.ui.surface().hit_test(x, y).unwrap();
			(node, frame, props.focus_request, props.enabled)
		};
		let before = place(&page);
		assert_eq!(page.shows(BAD_ADDRESS), 1);
		page.write("Return address", "https://hiker.example");
		assert_eq!(page.shows(BAD_ADDRESS), 0);
		let now = page.ui.find(&field).unwrap().props;
		assert!(now.aria().invalid.is_none());
		assert!(now.aria().described_by.is_empty());
		// Whoever types there goes on in the same field.
		assert_eq!(place(&page), before);
		assert_eq!(page.written("Return address"), "https://hiker.example");
		assert_eq!(page.state("Add address"), ButtonState::Ready);

		for name in CHANGES.into_iter().filter(|name| *name != "Add address") {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			page.make(name);
			page.list(vec![hooked()]);
			page.write("Return address", "https://hiker.example");
			assert!(says(&page.ui, AriaRole::Alert, GENERIC), "{name}");
		}
	}

	const NAMELESS: &str = "Name your app.";
	const TAKEN: &str = "You already have an App with this name.";
	const BAD_WEBHOOK: &str = "Use an https address on a public website: the standard port, no password, and no #fragment. Local, private, and internal addresses can't receive webhooks.";

	#[test]
	fn a_name_found_wrong_at_the_press_takes_the_focus_to_its_field() {
		let name = input("App name");
		let mut page = Managed::open(hooked(), || panic!("nothing is sent"));
		page.write("App name", " ");
		let mut last = None;
		for _ in 0..2 {
			page.press("Save changes");
			assert_eq!(wrong(&page.ui, "App name").as_deref(), Some(NAMELESS));
			assert_eq!(wrong(&page.ui, "Webhook address"), None);
			// Every press leads there, and that alone makes a screen reader say it.
			let asked = page.focus(&name);
			assert!(asked > last);
			last = asked;
			assert!(!says(&page.ui, AriaRole::Alert, NAMELESS));
		}
		assert_eq!(
			(page.sent(), page.state("New key")),
			(0, ButtonState::Ready)
		);

		page.write("Webhook address", "https://hiker.example/other");
		page.write("Return address", RETURN);
		assert_eq!(wrong(&page.ui, "App name").as_deref(), Some(NAMELESS));
		page.write("App name", "Walker");
		assert_eq!(wrong(&page.ui, "App name"), None);
	}

	#[test]
	fn a_refused_name_or_address_says_why_in_its_field_until_that_changes() {
		let answers: [(Answer, _, _, _); 2] = [
			(
				|| Err(FnError::Server("duplicateAppName".into())),
				"App name",
				"Webhook address",
				TAKEN,
			),
			(
				|| Err(FnError::Invalid("invalidWebhookUrl".into())),
				"Webhook address",
				"App name",
				BAD_WEBHOOK,
			),
		];
		for (answer, field, other, why) in answers {
			let mut page = Managed::open(hooked(), answer);
			page.write("App name", "Walker");
			page.write("Webhook address", "http://hiker.example/hook");
			for times in 1..=2 {
				page.press("Save changes");
				assert_eq!(page.shows(why), 0, "{why}");
				page.list(vec![hooked()]);
				assert_eq!(page.sent(), times);
				assert_eq!(wrong(&page.ui, field).as_deref(), Some(why));
				assert_eq!(wrong(&page.ui, other), None, "{why}");
				// They may be somewhere else by now, so only the words come to them.
				assert!(says(&page.ui, AriaRole::Alert, why));
				assert_eq!(page.focus(&input(field)), None, "{why}");
			}
			page.write(other, "https://hiker.example");
			page.write("Return address", RETURN);
			assert_eq!(wrong(&page.ui, field).as_deref(), Some(why));
			page.write(field, "https://hiker.example/verily");
			assert_eq!(wrong(&page.ui, field), None, "{why}");
			assert_eq!(page.shows(why), 0);
		}
	}

	#[test]
	fn a_name_refused_together_with_the_removal_of_the_address_says_so_in_its_field() {
		let mut page = Managed::ready(|| Err(FnError::Server("duplicateAppName".into())));
		page.make("Save changes");
		page.list(vec![hooked()]);
		assert_eq!(wrong(&page.ui, "App name").as_deref(), Some(TAKEN));
	}

	#[test]
	fn a_refused_address_keeps_its_words_while_the_name_is_wrong_too() {
		let mut page = Managed::open(hooked(), || {
			Err(FnError::Invalid("invalidWebhookUrl".into()))
		});
		page.write("Webhook address", "http://hiker.example/hook");
		page.press("Save changes");
		page.list(vec![hooked()]);
		page.write("App name", "");
		page.press("Save changes");
		assert_eq!(page.sent(), 1);
		assert_eq!(wrong(&page.ui, "App name").as_deref(), Some(NAMELESS));
		assert_eq!(
			wrong(&page.ui, "Webhook address").as_deref(),
			Some(BAD_WEBHOOK)
		);
		page.write("App name", "Walker");
		assert_eq!(wrong(&page.ui, "App name"), None);
		assert_eq!(
			wrong(&page.ui, "Webhook address").as_deref(),
			Some(BAD_WEBHOOK)
		);
	}

	/// The page once the server has refused what's in every field of [`REFUSED`],
	/// one after the other.
	fn all_refused() -> Managed {
		let mut page = Managed::open(hooked(), || panic!("nothing is sent yet"));
		page.write("Webhook address", "http://hiker.example/hook");
		page.make_with("Save changes", || {
			Err(FnError::Invalid("invalidWebhookUrl".into()))
		});
		// The server looks at the name before the address.
		page.write("App name", "Walker");
		page.make_with("Save changes", || {
			Err(FnError::Server("duplicateAppName".into()))
		});
		page.write("Return address", "http://hiker.example");
		page.make_with("Add address", || {
			Err(FnError::Invalid("invalidRedirectUri".into()))
		});
		page
	}

	const REFUSED: [(&str, &str); 3] = [
		("App name", TAKEN),
		("Webhook address", BAD_WEBHOOK),
		("Return address", BAD_ADDRESS),
	];

	/// What's wrong with each field of [`REFUSED`].
	fn reasons(page: &Managed) -> [Option<String>; 3] {
		REFUSED.map(|(field, _)| wrong(&page.ui, field))
	}

	fn all() -> [Option<String>; 3] {
		REFUSED.map(|(_, why)| Some(why.to_owned()))
	}

	#[test]
	fn a_refusal_leaves_what_is_wrong_with_the_other_fields() {
		let mut page = all_refused();
		assert_eq!(reasons(&page), all());
		*page.answer.lock().unwrap() = || Err(FnError::Server("duplicateAppName".into()));
		page.press("Save changes");
		// A screen reader says what's still wrong with these two once it's back.
		assert_eq!(reasons(&page), [None, None, Some(BAD_ADDRESS.to_owned())]);
		page.list(vec![hooked()]);
		assert_eq!(reasons(&page), all());
		page.make_with("Save changes", || Err(FnError::Server("unknown".into())));
		assert_eq!((page.shows(GENERIC), reasons(&page)), (1, all()));
		page.write("App name", " ");
		page.press("Save changes");
		assert_eq!(page.shows(GENERIC), 0);
		let [_, webhook, redirect] = all();
		assert_eq!(
			reasons(&page),
			[Some(NAMELESS.to_owned()), webhook, redirect]
		);
	}

	#[test]
	fn a_question_that_is_cancelled_leaves_what_is_wrong_with_the_fields() {
		for question in &QUESTIONS {
			let mut page = all_refused();
			let mut left = all();
			if question.name == "Save changes" {
				page.write("Webhook address", "");
				left[1] = None;
			}
			page.press(question.name);
			assert_eq!(page.shows("Cancel"), 1, "{}", question.name);
			assert_eq!(reasons(&page), left, "{}", question.name);
			page.press("Cancel");
			assert_eq!(reasons(&page), left, "{}", question.name);
		}
	}

	#[test]
	fn a_change_that_is_made_takes_only_what_was_wrong_with_what_it_saved() {
		let saved: [(&str, Answer, [bool; 3]); 5] = [
			("Save changes", || Ok(Panel::Saved), [false, false, true]),
			("Add address", || Ok(Panel::Ready), [true, true, false]),
			(
				"Remove demo://return",
				|| Ok(Panel::Ready),
				[true, true, true],
			),
			(
				"New key",
				|| Ok(Panel::Key("synthetic-once".into())),
				[true, true, true],
			),
			(
				"Rotate secret",
				|| Ok(Panel::Secret("synthetic-once".into())),
				[true, true, true],
			),
		];
		for (name, answer, stays) in saved {
			let mut page = all_refused();
			*page.answer.lock().unwrap() = answer;
			page.press(name);
			if let Some(question) = question_of(name).filter(|_| name != "Save changes") {
				page.press(question.confirm);
			}
			page.list(vec![hooked()]);
			if matches!(answer(), Ok(Panel::Key(_) | Panel::Secret(_))) {
				page.press("I've saved it");
				page.list(vec![hooked()]);
			}
			let mut left = all();
			for (why, stays) in left.iter_mut().zip(stays) {
				*why = why.take().filter(|_| stays);
			}
			assert_eq!(reasons(&page), left, "{name}");
		}
	}

	/// Also what came of "Save changes" itself, when it's about neither field.
	#[test]
	fn typing_a_name_or_an_address_leaves_what_came_of_a_button_there() {
		for name in CHANGES {
			let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
			page.make(name);
			page.list(vec![hooked()]);
			for field in ["App name", "Webhook address"] {
				assert_eq!(wrong(&page.ui, field), None, "{name}");
				page.write(field, "https://hiker.example");
				assert!(says(&page.ui, AriaRole::Alert, GENERIC), "{name}: {field}");
			}
		}
	}

	#[test]
	fn a_new_key_is_answered_also_when_another_tab_made_the_second_one() {
		let with = |keys| VerilyAppRow { keys, ..hooked() };
		let full = with(vec![key("current"), key("other")]);
		let revoked = VerilyAppKey {
			revoked: true,
			..key("current")
		};
		let one_left = with(vec![revoked, key("other")]);
		let new_key = |page: &Managed| page.ui.find_all(&button("New key")).len();

		let mut page = Managed::open(hooked(), || Err(FnError::Server("keyLimit".into())));
		for revoked_here in [false, true] {
			page.make("New key");
			page.learn(vec![full.clone()]);
			assert_eq!(page.state(SAVING), ButtonState::BUSY);
			assert_eq!(page.shows(KEY_LIMIT), 1);
			page.list(vec![full.clone()]);
			assert!(says(&page.ui, AriaRole::Alert, KEY_LIMIT));
			assert_eq!((page.shows(KEY_LIMIT), new_key(&page)), (1, 0));
			assert!(page.ui.find_all(&button(SAVING)).is_empty());

			// Once a key is revoked, here or in another tab, there can be a new one.
			if revoked_here {
				*page.answer.lock().unwrap() = || Ok(Panel::Ready);
				page.make("Revoke vly_current");
			}
			page.list(vec![one_left.clone()]);
			assert_eq!((page.shows(KEY_LIMIT), new_key(&page)), (0, 1));
			assert_eq!(page.state("New key"), ButtonState::Ready);
		}

		// Any other reason doesn't say what to do about the limit.
		let mut page = Managed::open(hooked(), || Err(FnError::Server("unknown".into())));
		page.make("New key");
		page.list(vec![full]);
		assert!(says(&page.ui, AriaRole::Alert, GENERIC));
		assert_eq!((page.shows(KEY_LIMIT), new_key(&page)), (1, 0));
	}

	#[test]
	fn a_saved_change_says_so_under_its_button() {
		let mut page = Managed::open(hooked(), || Ok(Panel::Saved));
		page.write("App name", "Walker");
		page.press("Save changes");
		page.list(vec![hooked()]);
		assert!(says(&page.ui, AriaRole::Status, "Changes saved"));
		assert_eq!(
			between(&page.ui, "Save changes", "Send a test"),
			["Changes saved"]
		);
	}

	#[test]
	fn what_was_typed_outlives_questions_and_other_changes() {
		let typed = [
			("App name", "Walker"),
			("Webhook address", "https://hiker.example/other"),
			("Return address", RETURN),
		];
		let mut page = Managed::open(hooked(), || Ok(Panel::Ready));
		for (field, text) in typed {
			page.write(field, text);
		}
		let kept = |page: &Managed| {
			for (field, text) in typed {
				assert_eq!(page.written(field), text);
			}
		};
		for question in &QUESTIONS[1..] {
			page.press(question.name);
			kept(&page);
			page.press("Cancel");
			kept(&page);
		}
		for name in ["Revoke vly_current", "Remove demo://return"] {
			page.make(name);
			kept(&page);
			page.list(vec![hooked()]);
			kept(&page);
		}
		*page.answer.lock().unwrap() = || Ok(Panel::Key("synthetic-once".into()));
		page.make("New key");
		page.list(vec![hooked()]);
		page.press("I've saved it");
		kept(&page);
	}

	/// The question about the webhook sends what was typed when it opened.
	#[test]
	fn the_webhook_fields_keep_still_while_their_change_is_asked_about_or_made() {
		let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
		let fields = |page: &Managed| {
			["App name", "Webhook address", "Return address"]
				.map(|field| page.ui.find(&input(field)).unwrap().props.enabled != Some(false))
		};
		assert_eq!(fields(&page), [true, true, true]);
		page.press("Save changes");
		assert_eq!(fields(&page), [false, false, true]);
		page.press("Cancel");
		assert_eq!(fields(&page), [true, true, true]);
		page.make("Save changes");
		assert_eq!(fields(&page), [false, false, true]);
		page.list(vec![hooked()]);
		assert_eq!(fields(&page), [true, true, true]);
	}

	/// Another tab can do meanwhile what this one asks about.
	#[test]
	fn a_question_about_what_is_gone_lets_go_of_the_page() {
		let without_key = VerilyAppRow {
			keys: vec![VerilyAppKey {
				revoked: true,
				..key("current")
			}],
			..hooked()
		};
		let without_address = VerilyAppRow {
			redirect_uris: Vec::new(),
			..hooked()
		};
		let without_secret = VerilyAppRow {
			signing_secret_state: Some(SigningSecretState::Unavailable),
			..hooked()
		};
		for (name, now) in [
			("Revoke vly_current", without_key),
			("Remove demo://return", without_address),
			("Rotate secret", without_secret),
		] {
			for other in CHANGES.into_iter().filter(|other| *other != name) {
				let mut page = Managed::ready(|| Err(FnError::Server("unknown".into())));
				page.press(name);
				page.list(vec![now.clone()]);
				assert!(page.ui.find_all(&button("Cancel")).is_empty(), "{name}");
				assert_eq!(page.state(other), ButtonState::Ready, "{name}: {other}");
				page.make(other);
				assert_eq!(page.sent(), 1, "{name}: {other}");
			}
		}
	}

	/// Its button was at the end of a page that is much shorter now.
	#[test]
	fn whoever_revokes_the_app_is_taken_to_what_that_means() {
		let mut page = Managed::ready(|| Ok(Panel::Ready));
		page.make("Revoke this App");
		let waits = page.focus(&button(SAVING));
		assert!(waits.is_some());
		page.list(vec![app(false)]);
		let notice = Finder::test_id("app-revoked");
		assert!(page.focus(&notice) > waits);
	}

	/// Otherwise its answer could be about the secret or the address before.
	#[test]
	fn no_test_is_sent_while_a_change_is_on_its_way() {
		let mut page = Managed::open(hooked(), || Err(FnError::Server("unknown".into())));
		assert_eq!(page.state(SEND), ButtonState::Ready);
		page.press("Rotate secret");
		page.press("Rotate secret");
		assert!(page.reads());
		page.ui.tap(&button(SEND)).unwrap_err();
		assert_eq!(page.shows(WAITING), 0);
		page.list(vec![hooked()]);
		page.ui.tap(&button(SEND)).unwrap();
		assert_eq!(page.shows(WAITING), 1);

		// Nor by a press that comes before the page shows the change.
		let mut page = Managed::open(hooked(), || Err(FnError::Server("unknown".into())));
		page.press_quickly(["Save changes", SEND]);
		assert_eq!((page.sent(), page.reads()), (1, true));
		assert_eq!(page.state(SEND), ButtonState::Disabled);
		// A unit test has no server, so a test that was sent fails at once.
		assert_eq!((page.shows(WAITING), page.shows(GENERIC)), (0, 0));
		page.list(vec![hooked()]);

		// A question about a key that is gone keeps nothing waiting.
		page.press("Revoke vly_current");
		page.list(vec![VerilyAppRow {
			keys: Vec::new(),
			..hooked()
		}]);
		page.ui.tap(&button(SEND)).unwrap();
		assert_eq!(page.shows(WAITING), 1);
	}

	#[test]
	fn a_new_credential_stays_whatever_the_list_says() {
		for (mut page, shown) in new_credentials() {
			// The first read fails.
			wait(&mut page.ui, 20);
			assert_eq!((shown(&page), page.shows(FAILED)), (1, 0));
			// So does the one that the page makes once its list is 30 seconds old.
			page.list(vec![app(true)]);
			wait(&mut page.ui, 31);
			assert!(page.reads());
			wait(&mut page.ui, 20);
			assert_eq!((shown(&page), page.shows(FAILED)), (1, 0));
			// Another tab revoked the App, or the list no longer has it.
			for apps in [vec![app(false)], vec![]] {
				page.list(apps);
				assert_eq!(shown(&page), 1);
			}
		}
	}

	#[test]
	fn the_list_is_read_again_after_a_new_credential_is_saved() {
		for (mut page, shown) in new_credentials() {
			page.list(vec![app(true)]);
			assert!(!page.reads());
			page.press("I've saved it");
			assert!(page.reads());
			assert_eq!(shown(&page), 0);
			assert_eq!(page.ui.find_all(&button("New key")).len(), 1);
		}
	}

	#[test]
	fn revoking_an_app_reads_again_where_its_actions_stand() {
		let mut page = Managed::open(app(true), || Ok(Panel::Saved));
		know_actions(&page.client);
		page.ui.pump();
		// What a page reads by itself may be from before the App was revoked.
		page.press("Revoke this App");
		assert_eq!(page.shows("Live"), 1);
		assert_eq!(outdated(&page.client), [false; 7]);
		page.press("Revoke");
		assert_eq!(outdated(&page.client), [true; 7]);
	}

	fn everything() -> (ListAvailableActions, ListActionMap) {
		(
			ListAvailableActions {
				filter: ActionFilter::All,
				latitude: None,
				longitude: None,
			},
			ListActionMap {
				filter: ActionFilter::All,
				latitude: None,
				longitude: None,
			},
		)
	}

	fn walk() -> GetAction {
		GetAction {
			action_id: "walk".into(),
		}
	}

	fn proof() -> AppProofStatus {
		AppProofStatus {
			attempt_id: "walking".into(),
			requirement_id: "confirmed".into(),
		}
	}

	/// Every page that offers an action of the App, says where it stands or waits
	/// for the App was open before.
	fn know_actions(client: &QueryClient) {
		let live = action("Walk", ActionAvailability::Open, ConfirmationMode::Push);
		list_actions(client, vec![live]);
		let (list, map) = everything();
		client.set_query_data(
			&query_scope::<ListMyActions>(),
			ListMyActions {}.into(),
			Vec::new(),
		);
		client.set_query_data(&query_scope::<GetAction>(), walk().into(), any_action());
		client.set_query_data(
			&query_scope::<ListAvailableActions>(),
			list.into(),
			Vec::new(),
		);
		client.set_query_data(&query_scope::<ListActionMap>(), map.into(), Vec::new());
		client.set_query_data(
			&query_scope::<ListMyAttempts>(),
			ListMyAttempts {}.into(),
			Vec::new(),
		);
		client.set_query_data(&query_scope::<AppProofStatus>(), proof().into(), None);
	}

	/// Which of those are read again when somebody comes back to them.
	fn outdated(client: &QueryClient) -> [bool; 7] {
		fn is<M>(client: &QueryClient, op: M) -> bool
		where
			M: Operation,
			M::Output: Clone,
		{
			let known = client.get_query_state(&query_scope::<M>(), &op.into());
			known.unwrap().meta.is_invalidated
		}
		let (list, map) = everything();
		let app_id = "first".into();
		[
			is(client, ListAppActions { app_id }),
			is(client, ListMyActions {}),
			is(client, walk()),
			is(client, list),
			is(client, map),
			is(client, ListMyAttempts {}),
			is(client, proof()),
		]
	}

	/// The old list doesn't have the new key, so they could make another.
	#[test]
	fn whoever_leaves_a_new_credential_does_not_come_back_to_the_old_list() {
		for (mut page, _) in new_credentials() {
			page.away.set(true);
			wait(&mut page.ui, 10);
			page.away.set(false);
			wait(&mut page.ui, 0);
			assert_eq!(page.shows(FAILED), 1);
		}
	}

	#[test]
	fn a_refused_secret_says_why_and_shows_the_one_that_signs() {
		const WHY: &str = "This App already has a newer signing secret, so nothing was changed. Use that one, or rotate it if you don't have it.";
		let version = |signed, version| VerilyAppRow {
			webhook_signed: signed,
			signing_secret_version: Some(version),
			..app(true)
		};
		for (shown, presses, signs) in [
			(version(false, 0), &["Issue secret"][..], 1),
			(version(true, 1), &["Rotate secret", "Rotate secret"], 2),
		] {
			let mut page = Managed::open(shown, || Err(FnError::Server("secretChanged".into())));
			for press in presses {
				page.press(press);
			}
			assert!(page.reads());
			page.list(vec![version(true, signs)]);
			assert!(says(&page.ui, AriaRole::Alert, WHY));
			assert_eq!(page.shows(&format!("Signing secret: version {signs}")), 1);
			assert_eq!(page.ui.find_all(&button("Issue secret")).len(), 0);
			assert_eq!(page.ui.find_all(&button("Rotate secret")).len(), 1);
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

	fn call(event_type: &str, status: &str) -> VerilyAppDeliveryRow {
		VerilyAppDeliveryRow {
			id: "first".into(),
			event_type: event_type.into(),
			status: status.into(),
			attempts: 1,
			last_status_code: None,
			failure: None,
			answer: None,
			created_at_unix: None,
		}
	}

	fn answered(event_type: &str, status: &str, code: i64) -> VerilyAppDeliveryRow {
		VerilyAppDeliveryRow {
			last_status_code: Some(code),
			..call(event_type, status)
		}
	}

	fn unanswered(event_type: &str, status: &str, why: &str) -> VerilyAppDeliveryRow {
		VerilyAppDeliveryRow {
			failure: Some(why.into()),
			..call(event_type, status)
		}
	}

	/// Every line of a call's card, from the top down.
	fn card(row: VerilyAppDeliveryRow) -> Vec<String> {
		lines(&tester(move || DeliveryCard(row.clone())))
	}

	fn lines(ui: &leptoskit_testing::WidgetTester) -> Vec<String> {
		let surface = ui.surface();
		let mut found = Vec::new();
		let mut left = Vec::from_iter(surface.root());
		while let Some(id) = left.pop() {
			found.extend(surface.props(id).text.as_deref().map(str::to_owned));
			left.extend(surface.children(id).iter().rev());
		}
		found.retain(|text| !text.is_empty());
		found
	}

	const WHY: [(&str, &str); 9] = [
		("timeout", "Your server didn't answer within 10 seconds."),
		(
			"connection_failed",
			"Verily couldn't connect to your server.",
		),
		(
			"tls_failure",
			"The secure connection to your server failed.",
		),
		(
			"host_not_public",
			"The address didn't lead to a public server.",
		),
		("invalid_url", "The webhook address isn't valid."),
		(
			"no_secret",
			"There was no signing secret to sign the call with.",
		),
		(
			"unavailable",
			"Webhooks aren't available right now. This isn't a problem with your server.",
		),
		("other", "The call didn't go through."),
		("a_code_of_tomorrow", "The call didn't go through."),
	];

	#[test]
	fn a_failed_call_says_why_in_plain_words() {
		let event = "Event: attempt.verified";
		for (code, why) in WHY {
			assert_eq!(
				card(unanswered("attempt.verified", "pending", code)),
				["Attempt verified", why, "Verily will try again.", event],
				"{code}"
			);
		}
		assert_eq!(
			card(answered("attempt.verified", "failed", 503)),
			[
				"Attempt verified",
				"Your server answered HTTP 503.",
				"Verily stopped trying.",
				event
			]
		);
		assert_eq!(
			card(answered("attempt.verified", "delivered", 204)),
			[
				"Attempt verified",
				"Your server accepted it.",
				"HTTP 204",
				event
			]
		);
		// A row from before the reasons were kept.
		assert_eq!(
			card(call("attempt.verified", "failed")),
			[
				"Attempt verified",
				"no answer",
				"Verily stopped trying.",
				event
			]
		);
	}

	#[test]
	fn an_event_that_verily_held_back_blames_nobody() {
		let mut row = unanswered("attempt.verified", "failed", "withheld");
		// Even after the App's server answered an earlier call with an error.
		for code in [None, Some(503)] {
			row.last_status_code = code;
			assert_eq!(
				card(row.clone()),
				[
					"Attempt verified",
					"Verily held this event back. This isn't a problem with your server.",
					"Event: attempt.verified",
				]
			);
		}
	}

	#[test]
	fn a_call_has_a_plain_name_and_its_exact_type() {
		for (kind, name) in [
			("attempt.verified", "Attempt verified"),
			("attempt.rejected", "Attempt rejected"),
			("payout.released", "Payout released"),
			(
				"verification_request.completed",
				"Verification request finished",
			),
			("webhook.test", "Test call"),
			("visit.done", "Webhook event"),
		] {
			let lines = card(answered(kind, "delivered", 200));
			assert_eq!(lines[0], name);
			assert_eq!(lines[3], format!("Event: {kind}"));
		}
		// Not called yet, so there's no answer to miss.
		let mut row = call("webhook.test", "pending");
		row.attempts = 0;
		assert_eq!(
			card(row),
			["Test call", "Being delivered now.", "Event: webhook.test"]
		);
		// A test is never called again, and nobody expected it to be.
		assert_eq!(
			card(unanswered("webhook.test", "failed", "timeout")),
			[
				"Test call",
				"Your server didn't answer within 10 seconds.",
				"Event: webhook.test"
			]
		);
	}

	fn question(status: &str, answer: &str) -> VerilyAppDeliveryRow {
		VerilyAppDeliveryRow {
			answer: Some(answer.into()),
			..answered("attempt.verify", status, 200)
		}
	}

	#[test]
	fn a_question_says_which_answer_it_got() {
		for (answer, said) in [
			("accepted", "Your server said yes."),
			("rejected", "Your server said no."),
			(
				"pending",
				"Your server is still checking. A confirmation counts for 24 hours after the question, \
				 as long as the attempt is open and the person hasn't removed their link to your App.",
			),
			(
				"confirmed",
				"Your server was still checking, and confirmed it later.",
			),
			(
				"expired",
				"Your server was still checking, and didn't confirm it within 24 hours.",
			),
			(
				"closed",
				"Your server was still checking when Verily stopped waiting, for example because the \
				 attempt had ended.",
			),
			("an_answer_of_tomorrow", "Your server answered."),
		] {
			assert_eq!(
				card(question("delivered", answer)),
				[
					"Question about someone's proof",
					said,
					"HTTP 200",
					"Event: attempt.verify",
				],
				"{answer}"
			);
		}
	}

	#[test]
	fn a_question_says_why_an_answer_did_not_count() {
		let name = "Question about someone's proof";
		let event = "Event: attempt.verify";
		let failed = [
			(
				answered("attempt.verify", "failed", 204),
				"Your server answered HTTP 204. A question needs HTTP 200 and a verdict.",
			),
			(
				unanswered("attempt.verify", "failed", "invalid_answer"),
				"Your server answered, but not with the JSON that Verily expects: a verdict, maybe a reason, and nothing else.",
			),
			(
				unanswered("attempt.verify", "failed", "too_large"),
				"Your server's answer was too large.",
			),
		];
		for (mut row, why) in failed {
			assert_eq!(
				card(row.clone()),
				[name, why, "Verily stopped trying.", event]
			);
			row.status = "pending".into();
			assert_eq!(card(row), [name, why, "Verily will try again.", event]);
		}
		assert_eq!(
			card(unanswered("attempt.verify", "failed", "withheld")),
			[
				name,
				"Verily no longer needed the answer, for example because the attempt had ended. This isn't a problem with your server.",
				event
			]
		);
	}

	const SEND: &str = "Send a test";
	const WAITING: &str = "Waiting for your server's answer…";

	/// A server that a test tells what to say, and what the page asked of it.
	#[derive(Clone, Default)]
	struct Fake {
		sent: Arc<Mutex<usize>>,
		looks: Arc<Mutex<usize>>,
		/// The answer to every press. Until there is one, it waits for ever.
		accepts: Arc<Mutex<Option<Result<String, FnError>>>>,
		calls: Arc<Mutex<Vec<VerilyAppDeliveryRow>>>,
		/// Whether the page is still open, once it is.
		visit: Arc<Mutex<Option<RwSignal<bool>>>>,
		/// Whether the App is stopped for safety, once the page is open.
		stopped: Arc<Mutex<Option<RwSignal<bool>>>>,
		client: Arc<Mutex<Option<QueryClient>>>,
	}

	impl Fake {
		fn accepting() -> Self {
			let fake = Self::default();
			fake.accept(Ok("first".into()));
			fake
		}

		fn accept(&self, answer: Result<String, FnError>) {
			*self.accepts.lock().unwrap() = Some(answer);
		}

		/// Whether the page calls the App stopped from now on.
		fn stop(&self, ui: &mut leptoskit_testing::WidgetTester, stopped: bool) {
			self.stopped.lock().unwrap().unwrap().set(stopped);
			wait(ui, 0);
		}

		fn list(&self, calls: impl Into<Vec<VerilyAppDeliveryRow>>) {
			*self.calls.lock().unwrap() = calls.into();
		}

		fn sent(&self) -> usize {
			*self.sent.lock().unwrap()
		}

		fn looks(&self) -> usize {
			*self.looks.lock().unwrap()
		}

		/// The part of the webhook card that sends tests, with an unsaved
		/// address or not.
		fn open(&self, unsaved: bool) -> leptoskit_testing::WidgetTester {
			crate::test_runtime::set_clock(1_798_231_585_000);
			let fake = self.clone();
			tester(move || {
				*fake.visit.lock().unwrap() = Some(crate::partner_visit_active());
				*fake.client.lock().unwrap() = Some(use_query_client());
				let stopped = remember("stopped", || false);
				*fake.stopped.lock().unwrap() = Some(stopped);
				fake.part(stopped.get(), unsaved)
			})
		}

		fn part(&self, stopped: bool, unsaved: bool) -> Element {
			let (sending, looking) = (self.clone(), self.clone());
			webhook_test(
				stopped,
				unsaved,
				|| false,
				remember("test", || (0, false, Test::Ready)),
				move || {
					*sending.sent.lock().unwrap() += 1;
					let answer = sending.accepts.lock().unwrap().clone();
					async move {
						match answer {
							Some(answer) => answer,
							None => std::future::pending().await,
						}
					}
				},
				move || {
					*looking.looks.lock().unwrap() += 1;
					std::future::ready(looking.calls.lock().unwrap().clone())
				},
			)
		}

		/// That part under the status and the decision, on a page that knows the
		/// App and the `reasons` from before. The server takes a second to say
		/// how the App is `now`.
		fn under(
			&self,
			[known, now]: [VerilyAppRow; 2],
			reasons: [Vec<ModerationCaseRow>; 2],
		) -> leptoskit_testing::WidgetTester {
			crate::test_runtime::set_clock(1_798_231_585_000);
			let apps = QueryScope::new(move |_: Args<ListMyApps>| {
				let now = now.clone();
				async move {
					let _ = try_sleep(Duration::from_secs(1)).await;
					Ok::<_, FnError>(vec![now])
				}
			})
			.with_name(query_scope::<ListMyApps>().name());
			let [before, after] = reasons;
			let (cases, _) = serving::<ListMyModerationCases>(move || Ok(after.clone()));
			let (fake, mut known) = (self.clone(), Some((known, before)));
			tester(move || {
				if let Some((app, reasons)) = known.take() {
					let client = use_query_client();
					client.set_query_data(&apps, ListMyApps {}.into(), vec![app]);
					client.set_query_data(&cases, moderation_key(), reasons);
				}
				let app = use_visit_query(ListMyApps {}).data().unwrap().remove(0);
				let decisions = app.active && app.stopped;
				View()
					.child(app_status(&app))
					.children(decisions.then(|| safety::SafetyDecisions(Some(app.id.clone()))))
					.child(fake.part(app.stopped, false))
			})
		}
	}

	fn wait(ui: &mut leptoskit_testing::WidgetTester, seconds: u64) {
		crate::test_runtime::advance(std::time::Duration::from_secs(seconds));
		ui.pump();
	}

	fn says(ui: &leptoskit_testing::WidgetTester, role: AriaRole, text: &str) -> bool {
		ui.find_all(&Finder::aria_role(role, text)).len() == 1
	}

	fn send_state(ui: &leptoskit_testing::WidgetTester) -> ButtonState {
		ButtonState::of(&ui.find(&button(SEND)).unwrap())
	}

	#[test]
	fn a_test_waits_and_then_says_what_came_of_it() {
		let refused = "Your server answered HTTP 503. Verily needs an answer from 200 to 299.";
		let mut results = vec![
			(
				answered("webhook.test", "delivered", 204),
				AriaRole::Status,
				"It works. Your server answered HTTP 204.",
			),
			(
				answered("webhook.test", "failed", 503),
				AriaRole::Alert,
				refused,
			),
			(
				unanswered("webhook.test", "failed", "withheld"),
				AriaRole::Alert,
				"Verily held this event back. This isn't a problem with your server.",
			),
		];
		results.extend(WHY.map(|(code, why)| {
			let row = unanswered("webhook.test", "failed", code);
			(row, AriaRole::Alert, why)
		}));
		for (row, role, text) in results {
			let server = Fake::accepting();
			let mut ui = server.open(false);
			assert_eq!(lines(&ui), [SEND]);
			assert_eq!(send_state(&ui), ButtonState::Ready);

			ui.tap(&button(SEND)).unwrap();
			wait(&mut ui, 0);
			assert_eq!(send_state(&ui), ButtonState::BUSY);
			assert!(says(&ui, AriaRole::Status, WAITING));

			// It isn't there yet, then it is on its way. Another test is over.
			let mut other = row.clone();
			other.id = "second".into();
			let mut under_way = call("webhook.test", "pending");
			under_way.attempts = 0;
			server.list([other.clone(), under_way]);
			wait(&mut ui, 1);
			assert!(says(&ui, AriaRole::Status, WAITING));

			server.list([other, row]);
			wait(&mut ui, 1);
			assert!(says(&ui, role, text), "{:?}", lines(&ui));
			assert_eq!(lines(&ui), [SEND, text]);
			assert_eq!(send_state(&ui), ButtonState::Ready);

			// Nothing goes on looking once there's a result.
			let looks = server.looks();
			wait(&mut ui, 60);
			assert_eq!((server.looks(), server.sent()), (looks, 1));
			assert_eq!(lines(&ui), [SEND, text]);

			// The next press starts over.
			server.list([]);
			ui.tap(&button(SEND)).unwrap();
			assert_eq!(server.sent(), 2);
			assert_eq!(lines(&ui), [SEND, WAITING]);
		}
	}

	#[test]
	fn two_presses_in_one_frame_send_one_test() {
		let server = Fake::accepting();
		let mut ui = server.open(false);
		let press = |ui: &leptoskit_testing::WidgetTester, times| {
			let frame = ui.find(&button(SEND)).unwrap().frame;
			let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
			let target = ui.surface().hit_test(x, y).unwrap();
			for _ in 0..times {
				let press = leptoskit::native::NativeEvent::Press;
				ui.surface().dispatch_event(target, &press);
			}
		};
		press(&ui, 2);
		assert_eq!(server.sent(), 1);
		wait(&mut ui, 0);
		press(&ui, 1);
		assert_eq!(server.sent(), 1);
	}

	#[test]
	fn a_test_without_a_result_stops_waiting_after_thirty_seconds() {
		let late = "This is taking longer than usual. Open this page again in a minute to see the answer under “Webhook calls”.";
		// The call has no result, or not even the request has an answer.
		for server in [Fake::accepting(), Fake::default()] {
			let mut ui = server.open(false);
			ui.tap(&button(SEND)).unwrap();
			wait(&mut ui, 29);
			assert_eq!(lines(&ui), [SEND, WAITING]);
			wait(&mut ui, 2);
			assert!(says(&ui, AriaRole::Status, late));
			assert_eq!(send_state(&ui), ButtonState::Ready);
			let looks = server.looks();
			wait(&mut ui, 60);
			assert_eq!(server.looks(), looks);
		}
	}

	#[test]
	fn leaving_the_page_ends_the_wait() {
		let server = Fake::accepting();
		let mut ui = server.open(false);
		ui.tap(&button(SEND)).unwrap();
		wait(&mut ui, 1);
		assert_eq!(server.looks(), 1);
		// What a page remembers outlives it, until the next page of an App.
		server.visit.lock().unwrap().unwrap().set(false);
		wait(&mut ui, 60);
		assert_eq!(server.looks(), 1);
	}

	#[test]
	fn a_refused_test_says_why() {
		for (code, text) in [
			(
				"tooManyTests",
				"You've sent 10 tests in 10 minutes. Try again in a few minutes.",
			),
			(
				"safetyHold",
				"We've stopped this App for safety, so it gets no calls. The top of this page says why.",
			),
			(
				"webhooksUnavailable",
				"Webhooks aren't available right now. This isn't a problem with your server.",
			),
			("webhookMissing", "There was no webhook address to call."),
			(
				"webhookSecretMissing",
				"There was no signing secret to sign the call with.",
			),
			(
				"private diagnostic",
				"Something went wrong. Try again in a moment.",
			),
		] {
			let server = Fake::default();
			server.accept(Err(FnError::Server(code.into())));
			let mut ui = server.open(false);
			server.stop(&mut ui, code == "safetyHold");
			ui.tap(&button(SEND)).unwrap();
			wait(&mut ui, 0);
			assert!(says(&ui, AriaRole::Alert, text), "{:?}", lines(&ui));
			assert_eq!(send_state(&ui), ButtonState::Ready);
			assert_eq!(server.looks(), 0);
		}
	}

	#[test]
	fn a_test_of_a_revoked_or_stopped_app_reads_your_apps_again() {
		for (code, text, again) in [
			(
				"appInactive",
				"This app was revoked. Its keys no longer work and people can no longer link their accounts to it.",
				true,
			),
			(
				"safetyHold",
				"We've stopped this App for safety, so it gets no calls. The top of this page says why.",
				true,
			),
			(
				"private diagnostic",
				"Something went wrong. Try again in a moment.",
				false,
			),
		] {
			let server = Fake::default();
			server.accept(Err(FnError::Server(code.into())));
			let mut ui = server.open(false);
			server.stop(&mut ui, true);
			let client = server.client.lock().unwrap().clone().unwrap();
			list_apps(&client);
			know_actions(&client);
			ui.tap(&button(SEND)).unwrap();
			wait(&mut ui, 0);
			assert!(says(&ui, AriaRole::Alert, text), "{:?}", lines(&ui));
			let apps = client.get_query_state(&query_scope::<ListMyApps>(), &ListMyApps {}.into());
			assert_eq!(apps.unwrap().meta.is_invalidated, again, "{code}");
			assert_eq!(outdated(&client), [again; 7], "{code}");
		}
	}

	/// Whoever presses the button finds out that the App isn't as the page says.
	#[test]
	fn a_test_is_answered_together_with_the_apps_new_status() {
		const HELD: &str = "We've stopped this App for safety, so it gets no calls. The top of this page says why.";
		const REVOKED: &str = "This app was revoked. Its keys no longer work and people can no longer link their accounts to it.";
		const MANY: &str = "You've sent 10 tests in 10 minutes. Try again in a few minutes.";
		let is = |active, stopped| VerilyAppRow {
			stopped,
			..app(active)
		};
		let refused = |code: &str| Err(FnError::Server(code.into()));
		let (works, stopped, gone) = (is(true, false), is(true, true), is(false, false));
		for (answer, apps, reasons, [before, after], said) in [
			(
				Ok("first".into()),
				[stopped.clone(), works.clone()],
				[vec![held()], vec![]],
				[STOPPED, "Active"],
				WAITING,
			),
			(
				refused("tooManyTests"),
				[stopped.clone(), works.clone()],
				[vec![held()], vec![]],
				[STOPPED, "Active"],
				MANY,
			),
			// It was stopped before, and that ended just now.
			(
				refused("safetyHold"),
				[works.clone(), stopped],
				[vec![], vec![held()]],
				["Active", STOPPED],
				HELD,
			),
			(
				refused("appInactive"),
				[works, gone],
				[vec![], vec![]],
				["Active", "Revoked"],
				REVOKED,
			),
		] {
			let server = Fake::default();
			server.accept(answer);
			let mut ui = server.under(apps, reasons);
			let shows = |ui: &leptoskit_testing::WidgetTester, status, said| {
				let lines = lines(ui);
				assert_eq!(lines.first().map(String::as_str), Some(status), "{lines:?}");
				assert_eq!(lines.last().map(String::as_str), Some(said), "{lines:?}");
				let why = lines.iter().any(|line| line == DECISION);
				assert_eq!(why, status == STOPPED, "{lines:?}");
			};
			ui.tap(&button(SEND)).unwrap();
			wait(&mut ui, 0);
			shows(&ui, before, WAITING);
			wait(&mut ui, 1);
			wait(&mut ui, 0);
			shows(&ui, after, said);

			server.list([answered("webhook.test", "delivered", 204)]);
			wait(&mut ui, 1);
			if said == WAITING {
				shows(&ui, after, "It works. Your server answered HTTP 204.");
			}
		}
	}

	/// The top of the page has no reason any more either.
	#[test]
	fn a_refused_test_calls_an_app_stopped_only_while_it_is() {
		let server = Fake::default();
		server.accept(Err(FnError::Server("safetyHold".into())));
		let mut ui = server.open(false);
		server.stop(&mut ui, true);
		ui.tap(&button(SEND)).unwrap();
		wait(&mut ui, 0);
		assert_eq!(lines(&ui).len(), 2);
		server.stop(&mut ui, false);
		assert_eq!(lines(&ui), [SEND]);
	}

	#[test]
	fn what_came_of_a_test_goes_once_the_app_is_stopped() {
		let many = "You've sent 10 tests in 10 minutes. Try again in a few minutes.";
		let late = L10n::new(&[]).apps_test_late();
		for (answer, said, stays) in [
			(
				Some(Ok("first".into())),
				"It works. Your server answered HTTP 204.",
				false,
			),
			(
				Some(Err(FnError::Server("tooManyTests".into()))),
				many,
				true,
			),
			(None, late, true),
		] {
			for during in [false, true] {
				let server = Fake::default();
				server.list([answered("webhook.test", "delivered", 204)]);
				if let Some(answer) = answer.clone() {
					server.accept(answer);
				}
				let mut ui = server.open(false);
				server.stop(&mut ui, during);
				ui.tap(&button(SEND)).unwrap();
				for seconds in [0, 1, 29, 0] {
					wait(&mut ui, seconds);
				}
				if !during {
					assert_eq!(lines(&ui), [SEND, said]);
				}
				server.stop(&mut ui, true);
				// Whoever presses it during a stop still hears why nothing was sent.
				let shown = if during && stays {
					vec![SEND, said]
				} else {
					vec![SEND]
				};
				assert_eq!(lines(&ui), shown, "{said} {during}");
				// The next stop is news.
				server.stop(&mut ui, false);
				server.stop(&mut ui, true);
				assert_eq!(lines(&ui), [SEND], "{said} {during}");
			}
		}
	}

	#[test]
	fn a_test_from_a_stop_that_ended_meanwhile_still_says_what_came_of_it() {
		let server = Fake::default();
		let mut ui = server.open(false);
		server.stop(&mut ui, true);
		ui.tap(&button(SEND)).unwrap();
		wait(&mut ui, 1);
		server.stop(&mut ui, false);
		wait(&mut ui, 29);
		wait(&mut ui, 0);
		assert_eq!(lines(&ui), [SEND, L10n::new(&[]).apps_test_late()]);
		server.stop(&mut ui, true);
		assert_eq!(lines(&ui), [SEND]);
	}

	/// The answer to any change can be the first that the page hears of a stop.
	#[test]
	fn a_change_that_finds_the_app_stopped_says_why() {
		const FAILED: &str = "Something went wrong. Try again in a moment.";
		let row = |stopped| VerilyAppRow {
			stopped,
			webhook_url: Some("https://hiker.example/verily".into()),
			webhook_signed: true,
			..app(true)
		};
		let (apps, _) = serving::<ListMyApps>(move || Ok(vec![row(true)]));
		let (cases, _) = serving::<ListMyModerationCases>(|| Ok(vec![held()]));
		crate::test_runtime::set_clock(1_798_231_585_000);
		let mut page = Visit::open(Route::Do, |_| {});
		page.client
			.set_query_data(&apps, ListMyApps {}.into(), vec![row(false)]);
		// The page read this a moment ago, when an earlier stop had just ended.
		page.client
			.set_query_data(&cases, moderation_key(), Vec::new());
		page.go(Route::AppDetail(AppDetail {
			app: "first".into(),
		}));
		page.press(SEND, 0);
		page.answer();
		assert_eq!((page.shows("Active"), page.shows(FAILED)), (1, 1));

		page.press("New key", 0);
		for _ in 0..4 {
			page.answer();
		}
		assert_eq!((page.shows(STOPPED), page.shows(DECISION)), (1, 1));
		assert_eq!(page.state("Appeal").len(), 1);
		// Only the change says so. The test was before the stop.
		assert_eq!(page.shows(FAILED), 1);
	}

	#[test]
	fn a_name_that_cannot_be_saved_says_why_before_it_is_sent() {
		let mut page = page(None, false, true);
		let longest = "é".repeat(80);
		for (name, problem) in [
			(" ", Some("Name your app.")),
			(
				&format!("{longest}é"),
				Some("Keep the name to 80 characters or fewer."),
			),
			(&longest, None),
		] {
			page.write("App name", 0, name);
			page.press("Save changes", 0);
			assert_eq!(wrong(&page.ui, "App name").as_deref(), problem, "{name}");
			for shown in ["Name your app.", "Keep the name to 80 characters or fewer."] {
				let times = usize::from(problem == Some(shown));
				assert_eq!(page.shows(shown), times, "{name}: {shown}");
			}
		}
	}

	#[test]
	fn an_unsaved_address_is_not_tested() {
		let server = Fake::accepting();
		let mut ui = server.open(true);
		let unsaved = "Save your changes first. A test goes to the saved address.";
		assert_eq!(lines(&ui), [SEND, unsaved]);
		assert_eq!(send_state(&ui), ButtonState::Disabled);
		let _ = ui.tap(&button(SEND));
		assert_eq!(server.sent(), 0);
	}

	thread_local! {
		static LISTED: RefCell<Vec<VerilyAppRow>> = const { RefCell::new(Vec::new()) };
	}

	fn list_apps(client: &QueryClient) {
		let apps = LISTED.with_borrow(Clone::clone);
		client.set_query_data(&query_scope::<ListMyApps>(), ListMyApps {}.into(), apps);
	}

	/// The page of an App with this address.
	fn page(webhook_url: Option<&'static str>, webhook_signed: bool, active: bool) -> Visit {
		page_of(VerilyAppRow {
			webhook_url: webhook_url.map(Into::into),
			webhook_signed,
			..app(active)
		})
	}

	fn page_of(app: VerilyAppRow) -> Visit {
		LISTED.set(vec![app]);
		crate::test_runtime::set_clock(1_798_231_585_000);
		let route = Route::AppDetail(AppDetail {
			app: "first".into(),
		});
		Visit::open(route, list_apps)
	}

	const STOPPED: &str = "Stopped for safety";
	const DECISION: &str = "We put this on hold for safety.";
	const WHAT_STOPS: &str = "Its keys don't work, it gets no webhook calls, and nobody can start an action that it confirms.";

	fn moderation_key() -> Args<ListMyModerationCases> {
		ListMyModerationCases {
			about: Some("first".into()),
		}
		.into()
	}

	/// The decision that stops the App.
	fn held() -> ModerationCaseRow {
		ModerationCaseRow {
			id: "case".into(),
			target_kind: "app".into(),
			target_id: "first".into(),
			reason: "privacy".into(),
			status: "held".into(),
			notes: None,
			held: true,
			can_appeal: true,
			owned: true,
			title: Some("Hiker".into()),
		}
	}

	/// The list, and the decision that stops its App.
	fn list_stopped(client: &QueryClient) {
		list_apps(client);
		client.set_query_data(
			&query_scope::<ListMyModerationCases>(),
			moderation_key(),
			vec![held()],
		);
	}

	/// The page of an App that is or isn't revoked and stopped.
	fn stop_page(active: bool, stopped: bool, answers: fn(&QueryClient)) -> Visit {
		LISTED.set(vec![VerilyAppRow {
			stopped,
			..app(active)
		}]);
		crate::test_runtime::set_clock(1_798_231_585_000);
		let route = Route::AppDetail(AppDetail {
			app: "first".into(),
		});
		Visit::open(route, answers)
	}

	#[test]
	fn a_stopped_app_says_why_at_the_top_and_offers_the_appeal() {
		let mut page = stop_page(true, true, list_stopped);
		page.ui.pump();
		assert_eq!(page.shows(STOPPED), 1);
		assert_eq!(page.shows("Active"), 0);
		assert_eq!(page.state("Appeal").len(), 1);
		// Under the heading, and above everything that the page can change.
		let lines = lines(&page.ui);
		let at = |text: &str| {
			let found = lines.iter().position(|line| line == text);
			found.unwrap_or_else(|| panic!("{text:?} isn't in {lines:?}"))
		};
		let order = [
			STOPPED,
			"Back to your Apps",
			DECISION,
			"Reported for: Privacy",
			WHAT_STOPS,
			"Webhook",
		]
		.map(at);
		assert!(order.is_sorted(), "{lines:?}");
	}

	/// The answer to the appeal can take a while.
	#[test]
	fn whoever_goes_on_to_the_apps_own_fields_is_not_led_back_to_the_appeal() {
		let mut page = stop_page(true, true, list_stopped);
		page.press("Appeal", 0);
		assert!(leads_to(&page.ui, "Appeal this decision"));
		go_to(&mut page.ui, "App name");
		page.write("App name", 0, "Hiker’s friend");
		assert_eq!(page.shows("Appeal this decision"), 1);
		assert!(!leads_to(&page.ui, "Appeal this decision"));
	}

	#[test]
	fn only_an_active_app_that_is_stopped_asks_why() {
		for (active, stopped, status) in [
			(true, false, "Active"),
			(false, false, "Revoked"),
			(false, true, "Revoked"),
		] {
			let page = stop_page(active, stopped, list_apps);
			// The status stands between the App's name and its ID.
			assert_eq!(between(&page.ui, "Hiker", "hiker"), [status]);
			for text in [STOPPED, DECISION, WHAT_STOPS] {
				assert_eq!(page.shows(text), 0, "{active} {stopped}: {text}");
			}
			assert!(page.state("Appeal").is_empty(), "{active} {stopped}");
			let asked = page
				.client
				.get_query_state(&query_scope::<ListMyModerationCases>(), &moderation_key());
			assert!(asked.is_none(), "{active} {stopped}");
		}
		// The same look finds the question of a stopped App.
		let page = stop_page(true, true, list_apps);
		let asked = page
			.client
			.get_query_state(&query_scope::<ListMyModerationCases>(), &moderation_key());
		assert!(asked.is_some());
	}

	/// The decision went while the page was open, so the App works again.
	#[test]
	fn a_page_whose_hold_is_over_reads_the_app_again_once() {
		for back in [true, false] {
			let stopped = |stopped| VerilyAppRow {
				stopped,
				..app(true)
			};
			// Unless the server goes on to say that it's stopped.
			let (apps, asked) = serving::<ListMyApps>(move || Ok(vec![stopped(!back)]));
			let (cases, _) = serving::<ListMyModerationCases>(|| Ok(Vec::new()));
			crate::test_runtime::set_clock(1_798_231_585_000);
			let mut page = Visit::open(Route::Do, |_| {});
			page.client
				.set_query_data(&apps, ListMyApps {}.into(), vec![stopped(true)]);
			page.client
				.set_query_data(&cases, moderation_key(), vec![held()]);
			page.go(Route::AppDetail(AppDetail {
				app: "first".into(),
			}));
			assert_eq!((page.shows(STOPPED), page.shows(DECISION)), (1, 1));
			assert_eq!(asked.load(Ordering::SeqCst), 0);

			drop(page.client.invalidate_scope(&cases));
			for _ in 0..5 {
				page.answer();
			}
			assert_eq!(page.shows(DECISION), 0);
			assert_eq!(asked.load(Ordering::SeqCst), 1);
			let status = if back { "Active" } else { STOPPED };
			assert_eq!(between(&page.ui, "Hiker", "hiker"), [status]);
		}
	}

	/// An answer from before the hold is no reason to think that it's over.
	#[test]
	fn a_page_that_waits_for_the_decision_does_not_read_the_app_again() {
		let over = Arc::new(AtomicBool::new(false));
		let ended = over.clone();
		let row = |stopped| VerilyAppRow {
			stopped,
			..app(true)
		};
		let (apps, asked) = serving::<ListMyApps>(move || Ok(vec![row(false)]));
		let (cases, _) = serving::<ListMyModerationCases>(move || {
			let ended = ended.load(Ordering::SeqCst);
			Ok(if ended { Vec::new() } else { vec![held()] })
		});
		crate::test_runtime::set_clock(1_798_231_585_000);
		let mut page = Visit::open(Route::Do, |_| {});
		page.client
			.set_query_data(&apps, ListMyApps {}.into(), vec![row(true)]);
		page.client
			.set_query_data(&cases, moderation_key(), Vec::new());
		drop(page.client.invalidate_scope(&cases));
		page.go(Route::AppDetail(AppDetail {
			app: "first".into(),
		}));
		assert_eq!(page.shows(DECISION), 0);
		for _ in 0..3 {
			page.answer();
		}
		assert_eq!((page.shows(STOPPED), page.shows(DECISION)), (1, 1));
		assert_eq!(asked.load(Ordering::SeqCst), 0);

		over.store(true, Ordering::SeqCst);
		drop(page.client.invalidate_scope(&cases));
		for _ in 0..5 {
			page.answer();
		}
		assert_eq!((page.shows(STOPPED), page.shows(DECISION)), (0, 0));
		assert_eq!(asked.load(Ordering::SeqCst), 1);
	}

	#[test]
	fn the_page_of_a_stopped_app_asks_once_why_when_there_is_no_answer() {
		let route = AppDetail {
			app: "first".into(),
		};
		LISTED.set(vec![VerilyAppRow {
			stopped: true,
			..app(true)
		}]);
		let why = ListMyModerationCases {
			about: Some("first".into()),
		};
		assert_asks_once(route.into(), list_apps, why, vec![held()]);
	}

	/// Typing in a field draws the page again, and so does any other change of it.
	#[test]
	fn the_page_reads_each_of_its_lists_once_a_visit() {
		/// An empty list that is known, and how often the server is asked for it.
		fn know<Q, T>(client: &QueryClient, list: Q) -> Arc<AtomicUsize>
		where
			Q: Operation<Output = Vec<T>>,
			T: Clone + Send + Sync + 'static,
		{
			let (server, asked) = serving::<Q>(|| Ok(Vec::new()));
			client.set_query_data(&server, Args::new(list), Vec::new());
			asked
		}

		LISTED.set(vec![app(true)]);
		crate::test_runtime::set_clock(1_798_231_585_000);
		let mut page = Visit::open(Route::Do, list_apps);
		let app_id = || "first".to_owned();
		let lists = [
			know(&page.client, ListAppActions { app_id: app_id() }),
			know(&page.client, ListAppConfirmations { app_id: app_id() }),
			know(&page.client, ListAppProofRequests { app_id: app_id() }),
			know(&page.client, ListAppDeliveries { app_id: app_id() }),
		];
		page.go(Route::AppDetail(AppDetail {
			app: "first".into(),
		}));
		for visit in 0..3 {
			for written in ["H", "Hi", "Hike", "Hiker"] {
				// LeptosKit takes a page that is drawn right after an answer for the
				// same one.
				crate::test_runtime::advance(Duration::from_secs(5));
				page.write("App name", 0, written);
			}
			let asked = lists
				.each_ref()
				.map(|asked| asked.swap(0, Ordering::SeqCst));
			assert_eq!(asked, [1; 4], "{visit}");
			page.leave();
			page.enter();
		}
	}

	/// Whoever comes back after a failure sees what is there now, without a press
	/// on "Try again" for each list.
	#[test]
	fn each_list_of_the_page_is_asked_for_once_a_visit_when_it_cannot_be_read() {
		LISTED.set(vec![app(true)]);
		let route = || {
			Route::AppDetail(AppDetail {
				app: "first".into(),
			})
		};
		let app_id = || "first".to_owned();
		let actions = ListAppActions { app_id: app_id() };
		assert_asks_once(route(), list_apps, actions, Vec::new());
		let confirmations = ListAppConfirmations { app_id: app_id() };
		assert_asks_once(route(), list_apps, confirmations, Vec::new());
		let requests = ListAppProofRequests { app_id: app_id() };
		assert_asks_once(route(), list_apps, requests, Vec::new());
		let deliveries = ListAppDeliveries { app_id: app_id() };
		assert_asks_once(route(), list_apps, deliveries, Vec::new());
	}

	#[test]
	fn a_key_of_a_stopped_app_is_not_the_only_one_that_stops_working() {
		for (stopped, body) in [
			(
				false,
				"Requests sent with vly_current stop working right away. Any other key keeps working.",
			),
			(
				true,
				"Requests sent with vly_current won't work again, even when this App is back in use.",
			),
		] {
			let mut page = stop_page(true, stopped, list_stopped);
			page.press("Revoke vly_current", 0);
			assert_eq!(page.shows(body), 1, "{stopped}");
		}
	}

	#[test]
	fn only_an_active_app_with_an_address_and_a_secret_offers_a_test() {
		const URL: Option<&str> = Some("https://hiker.example/verily");
		for (url, signed, active, offered) in [
			(URL, true, true, 1),
			(None, true, true, 0),
			(URL, false, true, 0),
			(URL, true, false, 0),
		] {
			let page = page(url, signed, active);
			assert_eq!(page.state(SEND).len(), offered, "{url:?} {signed} {active}");
		}
		// A newer server says what the secret can do, and that decides.
		for (state, signed, offered) in [
			(SigningSecretState::Signs, true, 1),
			(SigningSecretState::NotIssued, false, 0),
			(SigningSecretState::Unavailable, false, 0),
			(SigningSecretState::Unavailable, true, 0),
		] {
			let page = page_of(VerilyAppRow {
				webhook_url: URL.map(Into::into),
				webhook_signed: signed,
				signing_secret_state: Some(state),
				..app(true)
			});
			assert_eq!(page.state(SEND).len(), offered, "{state:?} {signed}");
		}
	}

	/// Nobody looks for a mistake in an App that is all set.
	#[test]
	fn an_app_without_calls_says_what_comes_next() {
		const URL: Option<&str> = Some("https://hiker.example/verily");
		const TEST: &str = "No calls yet. To see one here, select “Send a test” under Webhook.";
		const SETUP: &str = "No calls yet. Verily needs a webhook address and a signing secret to call your server.";
		const NONE: &str = "Verily hasn't called your server.";
		for (url, signed, active, stopped, says) in [
			(URL, true, true, false, TEST),
			(None, true, true, false, SETUP),
			(URL, false, true, false, SETUP),
			(None, false, true, false, SETUP),
			// Nothing on this page can make Verily call these.
			(URL, true, true, true, NONE),
			(None, false, true, true, NONE),
			(URL, true, false, false, NONE),
			(None, false, false, false, NONE),
		] {
			let mut page = page_of(VerilyAppRow {
				webhook_url: url.map(Into::into),
				webhook_signed: signed,
				stopped,
				..app(active)
			});
			let calls = ListAppDeliveries {
				app_id: "first".into(),
			};
			let scope = query_scope::<ListAppDeliveries>();
			page.client.set_query_data(&scope, calls.into(), Vec::new());
			page.ui.pump();
			for text in [TEST, SETUP, NONE] {
				let shown = usize::from(text == says);
				assert_eq!(
					page.shows(text),
					shown,
					"{url:?} {signed} {active} {stopped}: {text}"
				);
			}
		}
	}

	#[test]
	fn the_page_tests_the_saved_address_only() {
		const URL: &str = "https://hiker.example/verily";
		let unsaved = "Save your changes first. A test goes to the saved address.";
		let mut page = page(Some(URL), true, true);
		page.write("Webhook address", 0, "https://hiker.example/other");
		assert_eq!(page.state(SEND), [ButtonState::Disabled]);
		assert_eq!(page.shows(unsaved), 1);
		// The server trims it, so spaces are no change.
		page.write("Webhook address", 0, " https://hiker.example/verily ");
		assert_eq!(page.state(SEND), [ButtonState::Ready]);
		assert_eq!(page.shows(unsaved), 0);

		page.press(SEND, 0);
		assert_eq!(page.state(SEND), [ButtonState::BUSY]);
		assert_eq!(page.shows(WAITING), 1);
		// A unit test has no server.
		page.answer();
		assert_eq!(page.shows(WAITING), 0);
		assert_eq!(page.state(SEND), [ButtonState::Ready]);
	}

	#[test]
	fn a_saved_change_forgets_the_test_before_it() {
		const FAILED: &str = "Something went wrong. Try again in a moment.";
		let mut page = page(Some("https://hiker.example/verily"), true, true);
		page.press(SEND, 0);
		page.press("Save changes", 0);
		// A unit test has no server, so both fail, and so does reading the App.
		wait(&mut page.ui, 60);
		list_apps(&page.client);
		page.answer();
		assert_eq!(page.state(SEND), [ButtonState::Ready]);
		assert_eq!(page.shows(WAITING), 0);
		// Only the save says so. What came of the test was about what it changed.
		assert_eq!(page.shows(FAILED), 1);
	}

	#[test]
	fn each_call_says_when_it_was_due() {
		let call = |created_at_unix| VerilyAppDeliveryRow {
			created_at_unix,
			..answered("visit.done", "delivered", 200)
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

	fn accepted(event_id: &str) -> VerilyAppConfirmation {
		VerilyAppConfirmation {
			id: event_id.into(),
			event_id: event_id.into(),
			accepted: true,
			code: Some("accepted".into()),
			action_title: Some("Daily sit-ups".into()),
			received_at_unix: 1_767_430_800,
		}
	}

	fn refused(event_id: &str, code: Option<&str>) -> VerilyAppConfirmation {
		VerilyAppConfirmation {
			accepted: false,
			code: code.map(Into::into),
			action_title: None,
			..accepted(event_id)
		}
	}

	/// Every line of a confirmation's card, from the top down.
	fn entry(row: VerilyAppConfirmation) -> Vec<String> {
		crate::test_runtime::set_clock(1_798_231_585_000);
		lines(&tester(move || ConfirmationCard(row.clone())))
	}

	#[test]
	fn an_accepted_confirmation_names_the_action_it_counted_for() {
		assert_eq!(
			entry(accepted("evt_123")),
			[
				"Accepted",
				"3 January, 09:00 UTC",
				"Verily counted it as proof.",
				"Action: Daily sit-ups",
				"Event ID: evt_123",
				"Code: accepted",
			]
		);
	}

	#[test]
	fn a_refused_confirmation_says_why_beside_its_exact_code() {
		let reasons = [
			(
				"unknown_action",
				"None of your actions has that key. Check “action” in the request.",
			),
			(
				"unknown_subject",
				"Nobody linked to your App has that subject. Someone who unlinks and links again gets a new one.",
			),
			(
				"unknown_attempt",
				"This person has no matching attempt. They have to start the action in Verily first, every day if it's daily.",
			),
			(
				"pull_requires_attempt",
				"This action is set to “Verily asks it”, so the event has to name the attempt. Use the one from Verily's call.",
			),
			(
				"no_open_pull_check",
				"Verily wasn't waiting for an answer about that attempt. Name an attempt only to answer Verily's call, within 24 hours.",
			),
			(
				"occurred_at_out_of_range",
				"Its time was more than 24 hours before Verily got it, or more than 5 minutes after. Send events right away and check your server's clock.",
			),
			(
				"occurred_outside_period",
				"It happened on another day in the action's time zone. “occurredAt” is when they did it, not when you send it. An event without “attempt” has to come within two hours after that day.",
			),
			(
				"occurred_outside_window",
				"It happened before this person had linked your App and started the action, or the action wasn't open. While it's paused or full, it only takes answers to what Verily asked.",
			),
			(
				"action_unavailable",
				"This person's attempt already has a result or is being checked, or the action wasn't open when Verily got this.",
			),
			("a_code_of_tomorrow", "Not counted."),
		];
		for (code, why) in reasons {
			assert_eq!(
				entry(refused("evt_123", Some(code))),
				[
					"Rejected",
					"3 January, 09:00 UTC",
					why,
					"Event ID: evt_123",
					&format!("Code: {code}"),
				]
			);
		}
		// From before there were codes.
		assert_eq!(
			entry(refused("old-1", None)),
			[
				"Rejected",
				"3 January, 09:00 UTC",
				"Not counted.",
				"Event ID: old-1"
			]
		);
	}

	const UNLISTED: &str = "A request that Verily didn't decide on, for example with a wrong key or a malformed body, isn't listed. Check the answer your server got.";
	const NO_CONFIRMATIONS: &str =
		"No confirmations yet. They show up here once your App sends them.";

	fn list_confirmations(client: &QueryClient, rows: Vec<VerilyAppConfirmation>) {
		let app_id = "first".into();
		client.set_query_data(
			&query_scope::<ListAppConfirmations>(),
			ListAppConfirmations { app_id }.into(),
			rows,
		);
	}

	#[test]
	fn the_page_lists_confirmations_before_calls_even_of_a_revoked_app() {
		for active in [true, false] {
			serve_from("https://verily.example");
			let mut page = page(None, true, active);
			assert_eq!(page.shows("Confirmations"), 1);
			assert_eq!(page.shows(UNLISTED), 1);
			list_confirmations(&page.client, Vec::new());
			page.ui.pump();
			assert_eq!(page.shows(NO_CONFIRMATIONS), 1);

			let rows = vec![refused("evt:2", Some("unknown_subject")), accepted("evt:1")];
			list_confirmations(&page.client, rows);
			page.ui.pump();
			assert_eq!(page.shows(NO_CONFIRMATIONS), 0);
			let lines = lines(&page.ui);
			let at = |text: &&str| lines.iter().position(|line| line == text).unwrap();
			let order = [
				"Keys",
				ACTIONS,
				"Confirmations",
				"Event ID: evt:2",
				"Event ID: evt:1",
				"Webhook calls",
			];
			assert!(order.iter().map(at).is_sorted(), "{lines:?}");
			// A revoked App can't send anything.
			assert_eq!(page.shows(EXAMPLE), usize::from(active));
			assert_eq!(page.shows(PROOF), usize::from(active));
			if active {
				let order = [
					"Return addresses",
					ACTIONS,
					EXAMPLE,
					"Confirmations",
					PROOF,
					"Webhook calls",
				];
				assert!(order.iter().map(at).is_sorted(), "{lines:?}");
			}
		}
	}

	#[test]
	fn confirmations_that_do_not_load_can_be_asked_for_again() {
		const LOADING: &str = "Loading confirmations…";
		const FAILED: &str = "We couldn't load confirmations";
		const RETRY: &str = "Try again";
		let mut page = page(None, true, true);
		assert_eq!((page.shows(LOADING), page.shows(FAILED)), (1, 0));
		// A unit test has no server, so every list on the page fails.
		wait(&mut page.ui, 60);
		list_apps(&page.client);
		page.ui.pump();
		assert_eq!((page.shows(LOADING), page.shows(FAILED)), (0, 1));
		assert_eq!(page.shows(NO_CONFIRMATIONS), 0);

		let asked_for = |page: &Visit| {
			let lists = QueryFilter::scope(&query_scope::<ListAppConfirmations>());
			page.client.fetching_count_matching(lists)
		};
		assert_eq!(asked_for(&page), 0);
		// The list of actions comes first.
		page.press(RETRY, 1);
		assert_eq!(asked_for(&page), 1);
		list_confirmations(&page.client, vec![accepted("evt:1")]);
		page.ui.pump();
		assert_eq!(page.shows(FAILED), 0);
		assert_eq!(page.shows("Event ID: evt:1"), 1);
	}

	fn asked(id: &str, status: Option<&str>) -> VerilyAppProofRequest {
		VerilyAppProofRequest {
			id: id.into(),
			kind: VerificationRequestKind::Photo,
			instructions: Some("Show a pen and a piece of paper.".into()),
			status: status.map(str::to_owned),
			created_at_unix: 1_767_430_800,
		}
	}

	/// Every line of a request's card, from the top down.
	fn request_lines(row: VerilyAppProofRequest) -> Vec<String> {
		crate::test_runtime::set_clock(1_798_231_585_000);
		lines(&tester(move || ProofRequestCard(row.clone())))
	}

	#[test]
	fn a_request_for_a_proof_says_what_its_receipt_says() {
		for (status, says) in [
			(None, "No result yet"),
			(Some("pendingReview"), "Being checked"),
			(Some("verified"), "Passed"),
			(Some("rejected"), "Didn't pass"),
			(Some("declined"), "Declined"),
			(Some("expired"), "Ran out of time"),
			(Some("a-newer-status"), "No result to show"),
		] {
			assert_eq!(
				request_lines(asked("01a0b2c4", status)),
				[
					says,
					"3 January, 09:00 UTC",
					"Photo proof: “Show a pen and a piece of paper.”",
					"Request ID: 01a0b2c4",
				]
			);
		}
	}

	#[test]
	fn a_request_without_instructions_says_only_which_proof_it_asks_for() {
		for (kind, says) in [
			(VerificationRequestKind::Video, "Video proof"),
			(VerificationRequestKind::Photo, "Photo proof"),
			(VerificationRequestKind::Audio, "Audio proof"),
			(VerificationRequestKind::Location, "Location proof"),
		] {
			let row = VerilyAppProofRequest {
				kind,
				instructions: None,
				..asked("01a0b2c4", None)
			};
			assert_eq!(request_lines(row)[2], says);
		}
	}

	const REQUESTS: &str = "Requests for a proof";
	const NO_REQUESTS: &str =
		"No requests yet. They show up here once Verily has answered them with HTTP 201.";

	fn list_requests(client: &QueryClient, rows: Vec<VerilyAppProofRequest>) {
		let app_id = "first".into();
		client.set_query_data(
			&query_scope::<ListAppProofRequests>(),
			ListAppProofRequests { app_id }.into(),
			rows,
		);
	}

	#[test]
	fn the_page_lists_requests_below_the_example_even_of_a_revoked_app() {
		const ABOUT: &str = "The newest 50, and what your server gets for each. Verily doesn't say here who answered.";
		for active in [true, false] {
			serve_from("https://verily.example");
			let mut page = page(None, true, active);
			assert_eq!((page.shows(REQUESTS), page.shows(ABOUT)), (1, 1));
			list_requests(&page.client, Vec::new());
			page.ui.pump();
			assert_eq!(page.shows(NO_REQUESTS), 1);

			let rows = vec![asked("second", None), asked("first", Some("verified"))];
			list_requests(&page.client, rows);
			page.ui.pump();
			assert_eq!(page.shows(NO_REQUESTS), 0);
			let lines = lines(&page.ui);
			let at = |text: &&str| lines.iter().position(|line| line == text).unwrap();
			let order = [
				"Confirmations",
				REQUESTS,
				"Request ID: second",
				"Request ID: first",
				"Webhook calls",
			];
			assert!(order.iter().map(at).is_sorted(), "{lines:?}");
			assert_eq!(page.shows(PROOF), usize::from(active));
			if active {
				assert!(
					["Confirmations", PROOF, REQUESTS]
						.iter()
						.map(at)
						.is_sorted()
				);
			}
		}
	}

	#[test]
	fn requests_that_do_not_load_can_be_asked_for_again() {
		const LOADING: &str = "Loading requests…";
		const FAILED: &str = "We couldn't load requests";
		const RETRY: &str = "Try again";
		let mut page = page(None, true, true);
		assert_eq!((page.shows(LOADING), page.shows(FAILED)), (1, 0));
		// A unit test has no server, so what isn't known fails.
		wait(&mut page.ui, 60);
		list_apps(&page.client);
		list_actions(&page.client, Vec::new());
		list_confirmations(&page.client, Vec::new());
		let calls = ListAppDeliveries {
			app_id: "first".into(),
		};
		let scope = query_scope::<ListAppDeliveries>();
		page.client.set_query_data(&scope, calls.into(), Vec::new());
		page.ui.pump();
		// Only this section says so, and the rest of the page stays.
		assert_eq!((page.shows(LOADING), page.shows(FAILED)), (0, 1));
		assert_eq!((page.shows(RETRY), page.shows(NO_REQUESTS)), (1, 0));
		assert_eq!(page.shows(NO_CONFIRMATIONS), 1);

		let asked_for = |page: &Visit| {
			let lists = QueryFilter::scope(&query_scope::<ListAppProofRequests>());
			page.client.fetching_count_matching(lists)
		};
		assert_eq!(asked_for(&page), 0);
		page.press(RETRY, 0);
		assert_eq!(asked_for(&page), 1);
		list_requests(&page.client, vec![asked("first", None)]);
		page.ui.pump();
		assert_eq!(page.shows(FAILED), 0);
		assert_eq!(page.shows("Request ID: first"), 1);
	}

	const ACTIONS: &str = "Actions this App confirms";
	const EXAMPLE: &str = "Send a confirmation";
	const SHOW: &str = "Show an example";
	const COPY: &str = "Copy example";
	const NO_ACTIONS: &str = "None of your actions uses this App. Post one, tick “App confirms” as its proof and choose this App.";

	/// An action whose key is its title in small letters.
	fn action(
		title: &str,
		availability: ActionAvailability,
		mode: ConfirmationMode,
	) -> VerilyAppAction {
		VerilyAppAction {
			id: title.into(),
			action_key: title.to_lowercase().replace(' ', "-"),
			title: title.into(),
			availability,
			opens_at_unix: None,
			mode,
		}
	}

	fn list_actions(client: &QueryClient, rows: Vec<VerilyAppAction>) {
		let app_id = "first".into();
		client.set_query_data(
			&query_scope::<ListAppActions>(),
			ListAppActions { app_id }.into(),
			rows,
		);
	}

	/// The page of an App that confirms these actions.
	fn page_with(rows: Vec<VerilyAppAction>, active: bool) -> Visit {
		serve_from("https://verily.example");
		let mut page = page(None, true, active);
		// Only what is on the screen can be pressed.
		page.ui.resize(390.0, 9000.0).unwrap();
		list_actions(&page.client, rows);
		page.ui.pump();
		page
	}

	/// What the button with this name copies.
	fn copy(page: &mut Visit, name: &str) -> String {
		page.press(name, 0);
		page.answer();
		// A unit test has no server, so what the page asks for again fails.
		list_apps(&page.client);
		page.ui.pump();
		copied().unwrap()
	}

	/// The action that the copied example names.
	fn example_names(page: &mut Visit) -> String {
		let example = copy(page, COPY);
		let (_, rest) = example.split_once("\nVERILY_ACTION='").unwrap();
		rest.split_once('\'').unwrap().0.to_owned()
	}

	#[test]
	fn the_example_leads_to_the_reference_before_and_after_it_shows() {
		const WORDS: &str = "Every call, limit and error code";
		let mut page = page_with(Vec::new(), true);
		assert_link(&page.ui, WORDS, chrome::APP_REFERENCE);
		page.press(SHOW, 0);
		page.ui.pump();
		assert!(page.ui.find(&button(COPY)).is_ok());
		assert_link(&page.ui, WORDS, chrome::APP_REFERENCE);
	}

	#[test]
	fn each_action_says_where_it_stands_and_copies_its_key() {
		use ActionAvailability::{
			AppUnavailable, Closed, Completed, Draft, Full, Held, NotYetOpen, Open, Paused,
		};
		use ConfirmationMode::{Pull, Push};

		let mut later = action("Later walk", NotYetOpen, Push);
		later.opens_at_unix = Some(1_798_318_800);
		let opens = opens_on(1_798_318_800);
		let rows = [
			(later, opens.as_str()),
			(action("Draft walk", Draft, Push), "Draft"),
			(action("Live walk", Open, Pull), "Live"),
			(action("Paused walk", Paused, Push), "Paused"),
			(action("Closed walk", Closed, Push), "Ended"),
			(action("Finished walk", Completed, Push), "Ended"),
			(action("Full walk", Full, Push), "This action is full"),
			(
				action("Held walk", Held, Push),
				"We've hidden this action for safety. Its page says why.",
			),
			(
				action("Lost walk", AppUnavailable, Push),
				"Its App can't confirm it",
			),
		];
		let mut page = page_with(rows.iter().map(|(row, _)| row.clone()).collect(), true);
		let all = lines(&page.ui);
		let start = all.iter().position(|line| line == "Later walk").unwrap();
		let end = all.iter().position(|line| line == EXAMPLE).unwrap();
		// A phone shows a key in a field, where it can be selected.
		let keys: Vec<_> = rows.iter().map(|(row, _)| &row.action_key).collect();
		let shown: Vec<_> = all[start..end]
			.iter()
			.filter(|line| !keys.contains(line))
			.map(String::as_str)
			.collect();
		let wanted: Vec<_> = rows
			.iter()
			.flat_map(|(row, stands)| {
				let how = match row.mode {
					Push => "It tells Verily",
					Pull => "Verily asks it",
				};
				[row.title.as_str(), *stands, how, "Copy key"]
			})
			.collect();
		assert_eq!(shown, wanted);

		for (row, _) in &rows {
			let name = format!("Copy key for “{}”", row.title);
			assert_eq!(copy(&mut page, &name), row.action_key);
		}
	}

	/// "Opens" with the date that the page writes for `unix`.
	fn opens_on(unix: i64) -> String {
		let at = Timestamp::from_timestamp(unix, 0).unwrap();
		let now = Timestamp::from_timestamp(1_798_231_585, 0).unwrap();
		let l10n = L10n::new(&[]);
		l10n.action_opens_at(&availability::date(at, now, &l10n))
	}

	#[test]
	fn an_app_without_actions_says_how_to_get_one() {
		let page = page_with(Vec::new(), true);
		assert_eq!(page.shows(NO_ACTIONS), 1);
		let page = page_with(Vec::new(), false);
		assert_eq!(page.shows("None of your actions uses this App."), 1);
	}

	#[test]
	fn the_actions_of_a_revoked_app_are_there_to_be_paused() {
		let lost = ActionAvailability::AppUnavailable;
		let walk = action("Walk", lost, ConfirmationMode::Push);
		let page = page_with(vec![walk], false);
		let pause = "Nobody can start an action that a revoked App confirms. In Create, pause the ones that were live.";
		for text in [ACTIONS, pause, "Walk", "Its App can't confirm it"] {
			assert_eq!(page.shows(text), 1, "{text}");
		}
		for text in [EXAMPLE, SHOW] {
			assert_eq!(page.shows(text), 0, "{text}");
		}
	}

	#[test]
	fn the_example_is_the_documented_request_and_holds_no_key() {
		let walk = action(
			"Guided walk",
			ActionAvailability::Open,
			ConfirmationMode::Push,
		);
		let mut page = page_with(vec![walk], true);
		assert_eq!((page.state(SHOW).len(), page.state(COPY).len()), (1, 0));
		page.press(SHOW, 0);
		assert_eq!((page.state(SHOW).len(), page.state(COPY).len()), (0, 1));
		let example = copy(&mut page, COPY);
		assert_eq!(
			example,
			r#"VERILY_APP_KEY='your-app-key'
VERILY_SUBJECT='their-subject'
VERILY_ACTION='guided-walk'
curl --include 'https://verily.example/api/v1/confirmations' \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --header 'Content-Type: application/json' \
  --data @- <<EOF
{
  "eventId": "test-$(date +%s)-$RANDOM",
  "action": "$VERILY_ACTION",
  "subject": "$VERILY_SUBJECT",
  "occurredAt": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
EOF"#
		);
		// This App's keys start like this.
		assert!(app(true).key_prefix.starts_with("vly_"));
		assert!(!example.contains("vly_"));
	}

	#[test]
	fn the_example_names_the_newest_action_that_its_server_can_confirm() {
		use ActionAvailability::{AppUnavailable, Closed, Draft, Full, Held, Open, Paused};
		use ConfirmationMode::{Pull, Push};

		for (rows, named) in [
			(vec![], "your-action-key"),
			(vec![action("Asked", Open, Pull)], "your-action-key"),
			(
				vec![
					action("Asked", Open, Pull),
					action("Draft", Draft, Push),
					action("New", Open, Push),
					action("Old", Open, Push),
				],
				"new",
			),
			(
				vec![
					action("Full", Full, Push),
					action("Held", Held, Push),
					action("Paused", Paused, Push),
					action("Draft", Draft, Push),
				],
				"paused",
			),
			(
				vec![
					action("Full", Full, Push),
					action("Lost", AppUnavailable, Push),
				],
				"lost",
			),
			(
				vec![action("Full", Full, Push), action("Closed", Closed, Push)],
				"full",
			),
		] {
			let mut page = page_with(rows.clone(), true);
			page.press(SHOW, 0);
			assert_eq!(example_names(&mut page), named, "{rows:?}");
		}
	}

	#[test]
	fn a_changed_list_changes_the_page_and_the_open_example() {
		use ActionAvailability::{Open, Paused};
		use ConfirmationMode::Push;

		let old = action("Old", Open, Push);
		let mut page = page_with(vec![action("New", Open, Push), old.clone()], true);
		page.press(SHOW, 0);
		assert_eq!(example_names(&mut page), "new");
		assert_eq!((page.shows("Live"), page.shows("Paused")), (2, 0));
		list_actions(&page.client, vec![action("New", Paused, Push), old]);
		page.ui.pump();
		assert_eq!(example_names(&mut page), "old");
		assert_eq!((page.shows("Live"), page.shows("Paused")), (1, 1));
	}

	#[test]
	fn actions_that_do_not_load_can_be_asked_for_again() {
		const FAILED: &str = "We couldn't load your actions";
		serve_from("https://verily.example");
		let mut page = page(None, true, true);
		assert_eq!(page.shows("Loading your actions…"), 1);
		// A unit test has no server, so every list on the page fails.
		wait(&mut page.ui, 60);
		list_apps(&page.client);
		page.ui.pump();
		assert_eq!((page.shows(FAILED), page.shows(NO_ACTIONS)), (1, 0));
		page.press(SHOW, 0);
		assert_eq!(example_names(&mut page), "your-action-key");

		page.press("Try again", 0);
		let walk = action("Walk", ActionAvailability::Open, ConfirmationMode::Push);
		list_actions(&page.client, vec![walk]);
		page.ui.pump();
		assert_eq!((page.shows(FAILED), page.shows("Walk")), (0, 1));
	}

	#[test]
	fn a_build_without_a_server_has_no_example() {
		let page = page(None, true, true);
		assert_eq!((page.shows(ACTIONS), page.shows(EXAMPLE)), (1, 0));
	}

	const LINK_HELP: &str = "People open a link address to link your App with Verily. Add &state= and a random value of letters and digits, and check it when they return.";
	const NO_LINK: &str = "People can't link with this address. Use one like https://example.com/verily or com.example.app://verily.";

	/// The page of an App with these return addresses.
	fn page_returning(uris: &[&str], active: bool) -> Visit {
		let mut page = page_of(VerilyAppRow {
			redirect_uris: uris.iter().copied().map(Into::into).collect(),
			..app(active)
		});
		// Only what is on the screen can be pressed.
		page.ui.resize(390.0, 9000.0).unwrap();
		page.ui.pump();
		page
	}

	/// How often the page explains, shows and copies a link address.
	fn links(page: &Visit) -> [usize; 3] {
		[LINK_HELP, "Link address", "Copy link address"].map(|text| page.shows(text))
	}

	#[test]
	fn each_return_address_has_the_address_that_links_people() {
		const RETURNS: [&str; 3] = [
			"https://hiker.example/verily?from=a%2Fb&next=c+d",
			"https://hiker.example/verily",
			"com.example.hiker://verily",
		];
		serve_from("https://verily.example");
		let mut page = page_returning(&RETURNS, true);
		assert_eq!(links(&page), [1, 3, 3]);
		assert_eq!(page.shows(NO_LINK), 0);
		for uri in RETURNS {
			let address = copy(&mut page, &format!("Copy link address for {uri}"));
			// What is shown is what is copied.
			assert_eq!(credential_count(&page.ui, "Link address", &address), 1);
			let path = address.strip_prefix("https://verily.example").unwrap();
			for (added, state) in [
				("", None),
				("&state=a-random-value", Some("a-random-value")),
			] {
				let Route::Link(opened) = crate::initial_route(&format!("{path}{added}")) else {
					panic!("{address}")
				};
				let request = opened.request().unwrap();
				assert_eq!(request.app, "first");
				assert_eq!(request.redirect_uri, uri);
				assert_eq!(request.state.as_deref(), state);
			}
		}
	}

	#[test]
	fn a_return_address_that_cannot_link_says_so_instead() {
		serve_from("https://verily.example");
		for uri in ["demo://return", "https://hiker.example/verily?code=1"] {
			let page = page_returning(&[uri], true);
			assert_eq!((links(&page), page.shows(NO_LINK)), ([0; 3], 1), "{uri}");
			let page = page_returning(&[uri, "https://hiker.example/verily"], true);
			assert_eq!((links(&page), page.shows(NO_LINK)), ([1; 3], 1), "{uri}");
		}
	}

	#[test]
	fn there_is_no_link_without_a_working_app_a_return_address_and_a_server() {
		const RETURN: &str = "https://hiker.example/verily";
		for uri in [RETURN, "demo://return"] {
			let page = page_returning(&[uri], true);
			assert_eq!((links(&page), page.shows(NO_LINK)), ([0; 3], 0), "{uri}");
		}
		serve_from("https://verily.example");
		assert_eq!(links(&page_returning(&[RETURN], true)), [1; 3]);
		assert_eq!(links(&page_returning(&[RETURN], false)), [0; 3]);
		assert_eq!(links(&page_returning(&[], true)), [0; 3]);
	}

	const PROOF: &str = "Ask for a proof";
	const SHOW_PROOF: &str = "Show a request";
	const COPY_PROOF: &str = "Copy request";
	const NO_PROOF: &str = "To bring people back, you need a return address like https://example.com/verily or com.example.app://verily. Add one above first.";

	/// How often the page has the example request for a proof, the button that
	/// shows it, the one that copies it, and what it says instead of them.
	fn proofs(page: &Visit) -> [usize; 4] {
		let [show, copy] = [SHOW_PROOF, COPY_PROOF].map(|name| page.state(name).len());
		[page.shows(PROOF), show, copy, page.shows(NO_PROOF)]
	}

	#[test]
	fn the_request_for_a_proof_is_the_documented_one_and_holds_no_key() {
		serve_from("https://verily.example");
		let mut page = page_returning(&["https://hiker.example/verily?from=a%2Fb&next=c+d"], true);
		assert_eq!(proofs(&page), [1, 1, 0, 0]);
		page.press(SHOW_PROOF, 0);
		assert_eq!(proofs(&page), [1, 0, 1, 0]);
		let request = copy(&mut page, COPY_PROOF);
		// What is shown is what is copied.
		assert_eq!(credential_count(&page.ui, PROOF, &request), 1);
		assert_eq!(
			request,
			r#"VERILY_APP_KEY='your-app-key'
curl --include 'https://verily.example/api/v1/verification-requests' \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --header 'Content-Type: application/json' \
  --data @- <<EOF
{
  "kind": "photo",
  "instructions": "Show a pen and a piece of paper.",
  "check": "content",
  "shareEvidence": false,
  "redirectUri": "https://hiker.example/verily?from=a%2Fb&next=c+d",
  "expiresInSeconds": 900,
  "state": "$(openssl rand -hex 16)"
}
EOF"#
		);
		// This App's keys start like this.
		assert!(app(true).key_prefix.starts_with("vly_"));
		assert!(!request.contains("vly_"));
	}

	/// The return address in the copied request, as the shell reads it.
	fn proof_returns(page: &mut Visit) -> String {
		let request = copy(page, COPY_PROOF);
		let line = request
			.lines()
			.find_map(|line| line.strip_prefix(r#"  "redirectUri": ""#));
		line.and_then(|line| line.strip_suffix("\","))
			.unwrap()
			.to_owned()
	}

	#[test]
	fn a_request_for_a_proof_names_the_first_address_it_may() {
		const PAGE: &str = "https://hiker.example/verily";
		const SCHEME: &str = "com.example.hiker://verily";
		// Phones don't open the first, and Verily adds the others' names itself.
		const UNUSABLE: [&str; 3] = [
			"demo://return",
			"https://hiker.example/verily?request_id=1",
			"https://hiker.example/verily?Status=new",
		];
		serve_from("https://verily.example");
		let [demo, id, status] = UNUSABLE;
		for (uris, named) in [
			(&[PAGE, SCHEME][..], PAGE),
			(&[SCHEME, PAGE], SCHEME),
			(&[demo, id, status, SCHEME, PAGE], SCHEME),
		] {
			let mut page = page_returning(uris, true);
			page.press(SHOW_PROOF, 0);
			assert_eq!(proof_returns(&mut page), named, "{uris:?}");
		}
		for uris in [&[][..], &[demo], &[id], &[status], &UNUSABLE] {
			let page = page_returning(uris, true);
			assert_eq!(proofs(&page), [1, 0, 0, 1], "{uris:?}");
		}
	}

	#[test]
	fn nothing_in_an_address_means_anything_to_the_shell() {
		const NASTY: &str = "https://hiker.example/o'hara?a=$HOME&c=$(id)&d=!!'";
		serve_from("https://verily.example");
		let mut page = page_returning(&[NASTY], true);
		page.press(SHOW_PROOF, 0);
		assert_eq!(
			proof_returns(&mut page),
			r"https://hiker.example/o'hara?a=\$HOME&c=\$(id)&d=!!'"
		);
		// These could do more, but phones don't open them either.
		for uri in [
			"https://hiker.example/?a=`id`",
			r"https://hiker.example/?a=\$(id)",
			r#"https://hiker.example/?a=","check":""#,
		] {
			assert_eq!(proofs(&page_returning(&[uri], true)), [1, 0, 0, 1], "{uri}");
		}
	}

	#[test]
	fn there_is_no_request_for_a_proof_without_a_working_app_and_a_server() {
		const RETURN: &str = "https://hiker.example/verily";
		for uris in [&[RETURN][..], &[]] {
			assert_eq!(proofs(&page_returning(uris, true)), [0; 4], "{uris:?}");
		}
		serve_from("https://verily.example");
		for uris in [&[RETURN][..], &[]] {
			assert_eq!(proofs(&page_returning(uris, false)), [0; 4], "{uris:?}");
		}
	}

	#[test]
	fn an_open_request_for_a_proof_follows_the_return_addresses() {
		const OLD: &str = "https://hiker.example/old";
		const NEW: &str = "com.example.hiker://new";
		serve_from("https://verily.example");
		let mut page = page_returning(&[OLD, NEW], true);
		page.press(SHOW_PROOF, 0);
		let list = |page: &mut Visit, uris: &[&str]| {
			LISTED.set(vec![VerilyAppRow {
				redirect_uris: uris.iter().copied().map(Into::into).collect(),
				..app(true)
			}]);
			list_apps(&page.client);
			page.ui.pump();
		};
		assert_eq!(proof_returns(&mut page), OLD);
		list(&mut page, &[NEW]);
		assert_eq!(proof_returns(&mut page), NEW);
		list(&mut page, &[]);
		assert_eq!(proofs(&page), [1, 0, 0, 1]);
		list(&mut page, &[OLD]);
		assert_eq!(proofs(&page), [1, 0, 1, 0]);
		assert_eq!(proof_returns(&mut page), OLD);
	}

	#[test]
	fn the_request_for_a_proof_leads_to_its_reference_in_every_state() {
		const WORDS: &str = "Every step, from the request to the receipt";
		serve_from("https://verily.example");
		let page = page_returning(&[], true);
		assert_link(&page.ui, WORDS, chrome::PROOF_REFERENCE);
		let mut page = page_returning(&["https://hiker.example/verily"], true);
		assert_link(&page.ui, WORDS, chrome::PROOF_REFERENCE);
		page.press(SHOW_PROOF, 0);
		assert_eq!(proofs(&page), [1, 0, 1, 0]);
		assert_link(&page.ui, WORDS, chrome::PROOF_REFERENCE);
	}

	#[test]
	fn a_working_app_shows_its_id_once_and_copies_it() {
		let mut page = page_returning(&[], true);
		assert_eq!(page.shows("App ID"), 1);
		assert_eq!(credential_count(&page.ui, "App ID", "first"), 1);
		assert_eq!(copy(&mut page, "Copy App ID"), "first");
		let page = page_returning(&[], false);
		assert_eq!((page.shows("App ID"), page.shows("Copy App ID")), (0, 0));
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
			let panel = remember("panel", || Panel::Secret("synthetic-once".into()));
			View().children(credential(panel))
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
				let panel = remember("panel", || panel.clone());
				View().children(credential(panel))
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
			assert_eq!(words("nameRequired"), l10n.apps_name_required());
			assert_eq!(words("nameTooLong"), l10n.apps_name_too_long());
			assert_eq!(words("nameUnsafe"), l10n.settings_name_unsafe());
			assert_eq!(words("invalidWebhookUrl"), l10n.apps_webhook_invalid());
			assert_eq!(words("webhookUrlTooLong"), l10n.apps_webhook_too_long());
			assert_eq!(words("invalidRedirectUri"), l10n.apps_redirect_invalid());
			assert_eq!(words("keyLimit"), l10n.apps_key_limit());
			assert_eq!(
				words("duplicateRedirectUri"),
				l10n.apps_redirect_duplicate()
			);
			assert_eq!(words("appInactive"), l10n.apps_revoked_notice());
			assert_eq!(words("notFound"), l10n.error_not_found());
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
			let panel = remember("app_detail.panel", || Panel::Ready);
			panel.set(Panel::Pending(Place::NewKey));
			let _ = crate::route(&shared, &navigation);
			assert!(matches!(panel.try_get(), Some(Panel::Pending(_))));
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
