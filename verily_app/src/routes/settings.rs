//! Appearance and account, `/settings`.
//!
//! Nothing on this screen is a token, a key, or a chain address.

use leptoskit::appearance::Appearance;
use leptoskit::auth::ErrorResponse;
use leptoskit::component;
use leptoskit::idp::client::disconnect_app;
use leptoskit::idp::client::use_connected_apps;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
#[cfg(any(feature = "android", feature = "ios"))]
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::MutateCallbacks;
use leptoskit::query::MutationScope;
use leptoskit::query::now_ms;
#[cfg(any(feature = "android", feature = "ios"))]
use leptoskit::reactive::Executor;
use leptoskit::rpc::client::mutation_scope;

use crate::agents;
use crate::agents::Access;
use crate::chrome;
use crate::creator_name;
#[cfg(any(feature = "android", feature = "ios"))]
use crate::host;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AgentRequestStatus;
use crate::ops::CloseAccount;
use crate::ops::ListAgentRequests;
#[cfg(any(feature = "android", feature = "ios"))]
use crate::phone_links;
use crate::routes::Approve;
use crate::routes::Navigation;
#[cfg(any(feature = "android", feature = "ios"))]
use crate::routes::Route;
use crate::state::mutation;
use crate::state::remember;
use crate::state::use_rpc_query;
use crate::theme;

fn can_close_account(confirmation: &str, pending: bool) -> bool {
	!pending && matches!(confirmation.trim(), "DELETE" | "DELETE ANYWAY")
}

/// Why the account is still open, and what to do first.
fn close_refusal(code: &str, l10n: &L10n) -> &'static str {
	match code {
		"rewardInEscrow" => l10n.settings_close_account_reward_in_escrow(),
		"rewardMayBeInEscrow" => l10n.settings_close_account_reward_unsure(),
		_ => l10n.settings_close_account_failed(),
	}
}

/// Appearance and account actions.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let notice = remember("settings.notice", String::new);
	let confirmation = remember("settings.confirmation", String::new);
	let confirm_open = remember("settings.confirm_open", || false);
	// Signing out empties the session query, so the app shows sign-in.
	let sign_out = mutation(
		"settings.sign_out",
		leptoskit::auth::client::sign_out_mutation(),
	);
	let sign_out_now = move || {
		sign_out.mutate_with(
			(),
			MutateCallbacks::new().on_error(move |_| {
				notice.set(l10n.settings_sign_out_failed().to_owned());
			}),
		);
	};
	let close = mutation(
		"settings.close",
		mutation_scope::<CloseAccount>()
			.with_on_success(move |_| {
				// The server ended every session; forget this one too.
				confirm_open.set(false);
				sign_out_now();
			})
			.with_on_error(move |args| {
				notice.set(close_refusal(args.error.message(), &l10n).to_owned());
			}),
	);

	// Track both inputs on the page even while Show's condition stays true.
	let closing = close.is_pending();
	let can_close = can_close_account(&confirmation.get(), closing);
	let sign_out_label = if sign_out.is_pending() {
		l10n.settings_signing_out()
	} else {
		l10n.settings_sign_out()
	};
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(
					l10n.settings_title(),
					Some(l10n.settings_subtitle().into()),
				))
				.with(
					View()
						.class(theme::STACK)
						.child(
							View()
								.class("gap-1")
								.child(chrome::Title(l10n.appearance_title()))
								.child(chrome::Muted(l10n.appearance_subtitle())),
						)
						.child(AppearanceChoices()),
				)
				.with(waiting(navigation))
				.with(connected_agents(disconnect_app()))
				.with(
					View()
						.class(theme::STACK)
						.child(chrome::Title(l10n.settings_account_title()))
						.child(creator_name::settings())
						.child(chrome::Body(l10n.settings_sign_out_subtitle()))
						.child(
							chrome::Quiet::builder()
								.label(sign_out_label)
								.disabled(sign_out.is_pending())
								.on_press(sign_out_now)
								.seed(607)
								.build(),
						),
				)
				.with(chrome::Card(
					608,
					Fragment::new()
						.with(chrome::Title(l10n.settings_close_account_dialog_title()))
						.with(chrome::Body(l10n.settings_close_account_dialog_body()))
						.with(Show(
							move || !confirm_open.get(),
							move || {
								chrome::Quiet::builder()
									.label(l10n.settings_close_account())
									.on_press(move || {
										confirmation.set(String::new());
										confirm_open.set(true);
									})
									.seed(609)
									.build()
							},
						))
						.with(Show(
							move || confirm_open.get(),
							move || {
								let close_label = if closing {
									l10n.settings_closing_account()
								} else {
									l10n.settings_close_account_confirm()
								};
								View()
									.class(theme::STACK)
									.child(
										chrome::Field::builder()
											.label(l10n.settings_close_account_confirmation_label())
											.value(confirmation.get())
											.on_change(move |next| {
												confirmation.set(next.to_owned())
											})
											.seed(613)
											.build(),
									)
									.child(
										View()
											.class(theme::ROW)
											.child(
												chrome::Quiet::builder()
													.label(close_label)
													.disabled(!can_close)
													.on_press(move || {
														let phrase = confirmation.get();
														if !can_close_account(
															&phrase,
															close.is_pending(),
														) {
															return;
														}
														close.mutate(CloseAccount {
															confirmation: phrase,
														});
													})
													.seed(615)
													.build(),
											)
											.child(
												chrome::Quiet::builder()
													.label(l10n.dialog_cancel())
													.disabled(closing)
													.on_press(move || {
														if !close.is_pending() {
															confirmation.set(String::new());
															confirm_open.set(false);
														}
													})
													.seed(617)
													.build(),
											),
									)
							},
						)),
				))
				.with(Show(
					move || !notice.get().is_empty(),
					move || chrome::Body(notice.get()),
				)),
		)
		.build()
}

/// What agents prepared and the person has not answered yet. It takes no room
/// until there is something, except on a phone, which can scan a code.
fn waiting(navigation: &Navigation) -> Option<Element> {
	let l10n = use_l10n();
	let requests = use_rpc_query(|| ListAgentRequests {});
	let mut rows = Vec::new();
	if let Some(requests) = requests.data() {
		let now = i64::try_from(now_ms() / 1000).unwrap_or(i64::MAX);
		rows.extend(
			requests
				.into_iter()
				.filter(|request| {
					request.status == AgentRequestStatus::Waiting && request.expires_at_unix > now
				})
				.map(|request| {
					let navigation = navigation.clone();
					let route = Approve {
						request: request.id.clone(),
					};
					View()
						.class("gap-2")
						.child(chrome::Label(l10n.approve_from(&request.agent_name)))
						.child(chrome::Quiet(
							l10n.agent_review(&request.title),
							move || navigation.navigate(route.clone()),
							false,
							chrome::seed_for(&request.id),
						))
				}),
		);
	} else if requests.is_error() {
		rows.push(chrome::Body(l10n.agent_waiting_failed()));
		rows.push(chrome::Quiet(
			l10n.dialog_retry(),
			move || {
				requests.refetch();
			},
			false,
			625,
		));
	}
	#[cfg(any(feature = "android", feature = "ios"))]
	rows.push(scanner(navigation));
	(!rows.is_empty()).then(|| {
		chrome::RoleCard(
			theme::Role::Review,
			627,
			Fragment::new()
				.with(chrome::Title(l10n.agent_waiting()))
				.with(rows),
		)
	})
}

/// Reads the code an agent shows, for a phone whose camera app doesn't open
/// it in Verily.
#[cfg(any(feature = "android", feature = "ios"))]
fn scanner(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let scanning = remember("settings.scanning", || false);
	let problem = remember("settings.scan_problem", || None::<&'static str>);
	let navigation = navigation.clone();
	let scan = move || {
		if scanning.get_untracked() {
			return;
		}
		scanning.set(true);
		problem.set(None);
		let navigation = navigation.clone();
		Executor::spawn_local(async move {
			let code = host::scan_code().await;
			// The person may have left Settings while the camera was open.
			if scanning.try_get_untracked() != Some(true) {
				return;
			}
			scanning.set(false);
			problem.set(follow(&navigation, code, &l10n));
		});
	};
	View()
		.class(theme::STACK)
		.child(chrome::Quiet(l10n.agent_scan(), scan, scanning.get(), 629))
		.children(problem.get().map(chrome::Body))
}

/// Opens the request in a scanned code, or says why there is none. A scan that
/// ends after the person left Settings is one they no longer want, so it takes
/// them nowhere and leaves no error for their next visit.
#[cfg(any(feature = "android", feature = "ios"))]
fn follow(
	navigation: &Navigation,
	code: Result<String, host::HostFault>,
	l10n: &L10n,
) -> Option<&'static str> {
	if navigation.current() != Route::Settings {
		return None;
	}
	let Ok(code) = code else {
		return Some(l10n.agent_scan_failed());
	};
	let Some(request) = phone_links::scanned(&code, crate::native_origin()) else {
		return Some(l10n.agent_scan_wrong());
	};
	navigation.navigate(request);
	None
}

/// The IdP refreshes the grants after a disconnect, including when another
/// device has already revoked it. Keep the row until the server answers.
fn connected_agents(scope: MutationScope<String, bool, ErrorResponse>) -> Element {
	let l10n = use_l10n();
	let grants = use_connected_apps();
	let disconnect = mutation("settings.disconnect", scope);
	let content = if grants.is_error() {
		chrome::Failed(l10n.agent_list_failed(), l10n.dialog_retry(), move || {
			grants.refetch();
		})
	} else if let Some(apps) = grants.data() {
		if apps.is_empty() {
			chrome::Muted(l10n.agent_empty())
		} else {
			View()
				.class(theme::STACK)
				.children(apps.into_iter().map(|grant| {
					let description = Access::from_scopes(&grant.scopes).map_or_else(
						|| l10n.agent_unknown_grant(),
						|access| access.description(&l10n),
					);
					let client_id = grant.app.client_id.clone();
					View()
						.class(theme::STACK)
						.child(agents::identity(&grant.app))
						.child(chrome::Body(description))
						.child(chrome::Quiet(
							l10n.agent_disconnect(&grant.app.name),
							move || {
								if !disconnect.is_pending() {
									disconnect.mutate(client_id.clone());
								}
							},
							disconnect.is_pending(),
							623,
						))
				}))
		}
	} else {
		chrome::Loading(l10n.agent_loading())
	};
	chrome::Card(
		621,
		Fragment::new()
			.with(chrome::Title(l10n.agent_settings()))
			.with(content)
			.with(
				disconnect
					.is_error()
					.then(|| chrome::Body(l10n.agent_disconnect_failed())),
			),
	)
}

/// Match device, Light, or Dark. Every `dark:` class, Skribble's ink
/// included, follows the choice.
#[component]
fn AppearanceChoices() -> Element {
	let l10n = use_l10n();
	let chosen = leptoskit::appearance::get();
	let choices = [
		(
			Appearance::System,
			l10n.appearance_system(),
			l10n.appearance_system_subtitle(),
		),
		(
			Appearance::Light,
			l10n.appearance_light(),
			l10n.appearance_light_subtitle(),
		),
		(
			Appearance::Dark,
			l10n.appearance_dark(),
			l10n.appearance_dark_subtitle(),
		),
	];
	let current = choices
		.iter()
		.find(|(appearance, _, _)| *appearance == chosen)
		.map_or_else(String::new, |(_, _, about)| (*about).to_owned());
	let mut buttons = choices
		.into_iter()
		.enumerate()
		.map(|(index, (appearance, label, _))| {
			chrome::Choice::builder()
				.label(label)
				.selected(appearance == chosen)
				.seed(651 + index as i64 * 2)
				.on_press(move || leptoskit::appearance::set(appearance))
				.build()
		});
	let system = buttons.next();
	let modes = buttons.collect::<Vec<_>>();
	View()
		.class(theme::STACK)
		.child(
			View()
				.class(theme::ROW)
				.children(Fragment::new().with(system))
				.child(
					View()
						.class(theme::ROW)
						.children(Fragment::new().with(modes)),
				),
		)
		.child(chrome::Label(current))
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;

	use leptoskit::idp::ConnectedApp;
	use leptoskit::idp::client::connected_apps;
	use leptoskit::query::use_query_client;

	use super::*;
	use crate::agents::fixture::*;

	#[test]
	fn failed_disconnect_keeps_the_grant_and_retry_targets_the_same_client() {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let calls = sent.clone();
		let revoke = MutationScope::new(move |id: String| {
			let mut calls = calls.lock().unwrap();
			calls.push(id);
			std::future::ready(if calls.len() == 1 {
				Err(ErrorResponse {
					error: "network".into(),
					message: "private diagnostic".into(),
					retry_after: None,
				})
			} else {
				Ok(true)
			})
		})
		.with_on_success(|args| {
			// Stand in for the SDK's refetch after a successful revocation.
			args.client.set_query_data(&connected_apps(), (), vec![]);
		});
		let mut grant = Some(ConnectedApp {
			app: app(),
			scopes: vec![scope(agents::PROGRESS)],
			connected_at: Default::default(),
			last_used_at: None,
		});
		let mut ui = tester(move || {
			if let Some(grant) = grant.take() {
				use_query_client().set_query_data(&connected_apps(), (), vec![grant]);
			}
			connected_agents(revoke.clone())
		});
		assert!(ui.tree().contains("summaries of your own attempts"));
		assert!(!ui.tree().contains(agents::PROGRESS));
		assert!(!ui.tree().contains("private-client-id"));
		let action = button("Disconnect Hiker");
		ui.tap(&action).unwrap();
		assert!(ui.tap(&action).is_err());
		crate::test_runtime::settle();
		ui.pump();
		assert!(ui.tree().contains("couldn’t disconnect"));
		assert!(!ui.tree().contains("private diagnostic"));
		ui.tap(&action).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert_eq!(
			*sent.lock().unwrap(),
			["private-client-id", "private-client-id"]
		);
		assert!(ui.tree().contains("No agents have access."));
		assert!(ui.find_all(&action).is_empty());
	}

	#[test]
	fn only_live_requests_wait_and_each_opens_its_own_page() {
		use leptoskit::rpc::client::Args;

		use crate::model::AgentRequestView;
		use crate::state::query_scope;

		let request = |id: &str, title: &str, status, expires_at_unix| AgentRequestView {
			id: id.into(),
			agent_name: "Hiker".into(),
			status,
			title: title.into(),
			// Of a kind this build doesn't know, which must not hide the row.
			change: None,
			action_id: None,
			outcome: None,
			reward_ended: false,
			created_at_unix: 0,
			expires_at_unix,
		};
		let mut requests = Some(vec![
			request("one", "Canal walk", AgentRequestStatus::Waiting, i64::MAX),
			request("two", "Old walk", AgentRequestStatus::Waiting, 1),
			request("three", "Done walk", AgentRequestStatus::Declined, i64::MAX),
		]);
		let nav = Navigation::new(crate::Route::Settings);
		let router = nav.clone();
		let mut ui = tester(move || {
			if let Some(requests) = requests.take() {
				use_query_client().set_query_data(
					&query_scope::<ListAgentRequests>(),
					Args::new(ListAgentRequests {}),
					requests,
				);
			}
			View().children(waiting(&router))
		});
		let tree = ui.tree();
		assert!(tree.contains("Waiting for you") && tree.contains("Prepared by Hiker"));
		assert!(!tree.contains("Old walk") && !tree.contains("Done walk"));
		assert_eq!(
			ui.find(&button("Scan your agent’s code")).is_ok(),
			cfg!(any(feature = "android", feature = "ios"))
		);
		ui.tap(&button("Review “Canal walk”")).unwrap();
		assert_eq!(nav.current(), crate::initial_route("/approve/one"));
	}

	#[cfg(any(feature = "android", feature = "ios"))]
	#[test]
	fn a_scan_that_ends_after_leaving_settings_does_nothing() {
		const REQUEST: &str = "/approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
		let scans = || {
			[
				Ok(format!("https://verily.fun{REQUEST}")),
				Ok("https://example.com/menu".to_owned()),
				Err(host::HostFault::Rejected),
			]
		};
		let _ui = tester(move || {
			let l10n = use_l10n();
			let here = || Navigation::new(Route::Settings);
			let said = scans().map(|code| follow(&here(), code, &l10n));
			assert_eq!(
				said,
				[
					None,
					Some(l10n.agent_scan_wrong()),
					Some(l10n.agent_scan_failed())
				]
			);
			let nav = here();
			assert_eq!(
				follow(&nav, scans().into_iter().next().unwrap(), &l10n),
				None
			);
			assert_eq!(nav.current(), crate::initial_route(REQUEST));
			let left = Navigation::new(Route::Do);
			for code in scans() {
				assert_eq!(follow(&left, code, &l10n), None);
				assert_eq!(left.current(), Route::Do);
			}
			View()
		});
	}

	#[test]
	fn closing_requires_the_exact_trimmed_phrase_and_an_idle_request() {
		for invalid in ["", " ", "DELET", "delete", "DELETE!"] {
			assert!(!can_close_account(invalid, false));
		}
		assert!(can_close_account(" DELETE ", false));
		assert!(!can_close_account("DELETE", true));
		// What the refusal below asks for.
		assert!(can_close_account(" DELETE ANYWAY ", false));
		assert!(!can_close_account("DELETE ANYWAY", true));
	}

	#[test]
	fn closing_says_what_becomes_of_the_name() {
		let l10n = L10n::new(&[]);
		let body = l10n.settings_close_account_dialog_body();
		// The name that the server writes on them.
		let words = "All your actions then show “Closed account” instead of your name.";
		assert!(body.contains(words), "{body}");
	}

	#[test]
	fn an_account_that_stays_open_for_a_reward_says_what_to_do_first() {
		let l10n = L10n::new(&[]);
		let in_escrow = close_refusal("rewardInEscrow", &l10n);
		for words in [
			"still has an open escrow",
			l10n.tab_create(),
			l10n.hub_reward(),
			"type DELETE ANYWAY",
			"give up all the money",
			"can't get it back",
		] {
			assert!(in_escrow.contains(words), "{in_escrow}");
		}
		let unsure = close_refusal("rewardMayBeInEscrow", &l10n);
		for words in ["Check your wallet", "can't tell", "type DELETE ANYWAY"] {
			assert!(unsure.contains(words), "{unsure}");
		}
		assert_eq!(
			close_refusal("backendUnavailable", &l10n),
			l10n.settings_close_account_failed()
		);
	}
}
