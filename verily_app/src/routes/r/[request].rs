//! Partner-initiated verification request handoff, `/r/:request`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::use_query;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ActionDetail;
use crate::model::ProofKind;
use crate::model::VerificationRequestView;
use crate::ops::CancelVerificationRequest;
use crate::ops::GetAction;
use crate::ops::GetVerificationRequest;
use crate::ops::StartVerificationRequest;
use crate::routes::Action;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::mutation;
use crate::theme;
use crate::theme::Role;

/// `/r/:request`.
#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct VerifyRequest {
	pub request: String,
}

/// Shows a partner verification request so the participant can accept or decline.
#[component]
pub fn Page(route: &VerifyRequest, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let request_id = route.request.clone();
	if request_id.trim().is_empty() {
		return chrome::Page::builder()
			.children(
				Fragment::new().with(chrome::Heading(l10n.verify_request_not_found_title(), None)),
			)
			.build();
	}
	let request = use_rpc_query(move || GetVerificationRequest {
		request_id: request_id.clone(),
	});
	let nav_accept = navigation.clone();
	let start = mutation(
		&format!("verify.{}.start", route.request),
		mutation_scope::<StartVerificationRequest>().with_on_success(move |args| {
			nav_accept.navigate(Action {
				action: args.data.action_id,
			});
		}),
	);
	let cancel = mutation(
		&format!("verify.{}.cancel", route.request),
		mutation_scope::<CancelVerificationRequest>().with_on_success_async(
			move |args| async move {
				args.client
					.invalidate_scope(&query_scope::<GetVerificationRequest>())
					.await;
			},
		),
	);
	// A completed decision supersedes a cached open request, even if the
	// refresh failed. Later server states (including settlement) still win.
	let current = move || {
		let item = request.data()?;
		if item.status == "open" {
			cancel.data().or_else(|| start.data()).or(Some(item))
		} else {
			Some(item)
		}
	};
	let pending = move || start.is_pending() || cancel.is_pending();
	let failed = move || !pending() && (start.is_error() || cancel.is_error());
	let can_decide = move |id: &str| {
		!pending() && current().is_some_and(|item| item.id == id && item.status == "open")
	};
	// No query key until there is a decision to make. The public action
	// may be unavailable, so it never gates the disclosure or the controls.
	let detail = use_query(query_scope::<GetAction>(), move || {
		current()
			.filter(|item| item.status == "open" && !item.action_id.trim().is_empty())
			.map(|item| {
				Args::new(GetAction {
					action_id: item.action_id,
				})
			})
	});
	let nav_home = navigation.clone();
	chrome::Page::builder()
		.children(
			Fragment::new().with(
				View()
					.class("w-full max-w-xl self-center flex flex-col gap-4")
					.child(
						View()
							.class("flex flex-col gap-1")
							.child(chrome::Heading(l10n.verify_request_header_title(), None))
							.child(sketches::underline(144.0, 881, Role::Review.tone())),
					)
					.child(
						View()
							.class("w-full min-w-0")
							.child(Show(
								move || request.is_loading(),
								move || chrome::Loading(l10n.verify_request_loading()),
							))
							.child(Show(
								move || request.is_error(),
								move || {
									chrome::Failed(
										l10n.verify_request_load_failed_title(),
										l10n.dialog_retry(),
										move || {
											request.refetch();
										},
									)
								},
							))
							.child(
								For(
									move || current().into_iter().collect::<Vec<_>>(),
									move |item: &VerificationRequestView| {
										(item.id.clone(), item.status.clone(), item.action_id.clone(), pending(), failed())
									},
									move |item| {
										let l10n = use_l10n();
										let seed = chrome::seed_for(&item.id);
										let accept_id = item.id.clone();
										let decline_id = item.id.clone();
										let action_id = item.action_id.clone();
										let back = nav_home.clone();
										View()
											.class("gap-6")
											.child(
												View()
													.class("gap-1")
													.child(chrome::Label(
														l10n.verify_request_from(&item.app_name),
													))
													.child(chrome::Title(item.action_title.clone())),
											)
											.children(Fragment::new().with(if item.status == "open" {
												View()
													.class(theme::STACK)
													.child(For(
														move || detail.data().filter(|action| action.id == action_id).into_iter().collect::<Vec<_>>(),
														|action: &ActionDetail| action.id.clone(),
														action_scope,
													))
													.child(chrome::RoleCard(
														Role::Review,
														seed,
														Fragment::new()
															.with(chrome::Title(
																l10n.verify_request_shared_heading(
																	&item.app_name,
																),
															))
															.with(chrome::Body(
																l10n.verify_request_shares_result(),
															))
															.with(chrome::Body(
																l10n.verify_request_shares_subject(
																	&item.app_name,
																),
															)),
													))
													.children(failed().then(|| chrome::Body(
														l10n.review_save_failed(),
													)))
													.child(
														chrome::Primary::builder()
															.label(l10n.verify_request_accept())
															.disabled(pending())
															.on_press(move || {
																if !can_decide(&accept_id) {
																	return;
																}
																start.mutate(StartVerificationRequest {
																	request_id: accept_id.clone(),
																});
															})
															.seed(seed + 2)
															.build(),
													)
													.child(
														chrome::Quiet::builder()
															.label(l10n.verify_request_decline())
															.disabled(pending())
															.on_press(move || {
																if !can_decide(&decline_id) {
																	return;
																}
																cancel.mutate(CancelVerificationRequest {
																	request_id: decline_id.clone(),
																});
															})
															.seed(seed + 3)
															.build(),
													)
											} else {
												let (title, body) = match item.status.as_str() {
													"cancelled" => (l10n.verify_request_declined_title(), None),
													"expired" => (
														l10n.verify_request_expired_title(),
														Some(l10n.verify_request_expired_body(&item.app_name)),
													),
													"in_progress" => (l10n.attempt_status_collecting_evidence(), None),
													"verified" => (l10n.action_verified_title(), None),
													"rejected" => (l10n.attempt_status_rejected(), None),
													_ => (
														l10n.verify_request_closed_title(),
														Some(l10n.verify_request_closed_body(&item.app_name)),
													),
												};
												View()
													.class(theme::STACK)
													.child(chrome::Card(
														seed,
														Fragment::new()
															.with(
																(item.status == "verified").then(
																	|| sketches::stamp(88.0, seed + 1),
																),
															)
															.with(chrome::Title(title))
															.with(body.map(chrome::Body)),
													))
													.child(
														chrome::Quiet::builder()
															.label(l10n.verify_request_back_to_verily())
															.on_press(move || back.replace(Route::Do))
															.seed(seed + 4)
															.build(),
													)
											}))
									},
								)
								.class(theme::STACK),
							),
					),
			),
		)
		.build()
}

/// Only show what the action actually specifies, without coordinates or a
/// second way to start the action.
fn action_scope(action: ActionDetail) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&action.id);
	let proofs = action
		.proofs
		.into_iter()
		.map(|proof| {
			let kind = match proof.kind {
				ProofKind::Photo => l10n.review_kind_photo(),
				ProofKind::Video => l10n.review_kind_video(),
				ProofKind::Audio => l10n.review_kind_audio(),
				ProofKind::Presence => l10n.review_kind_location(),
				ProofKind::Movement => l10n.review_kind_motion(),
				ProofKind::VenueCode => l10n.review_kind_qr_code(),
				ProofKind::App => l10n.review_kind_external_app(),
				ProofKind::Note => l10n.review_kind_note(),
			};
			chrome::ProofRow::builder()
				.text(proof.title)
				.detail(kind)
				.outcome(chrome::Outcome::Open)
				.seed(chrome::seed_for(&proof.id))
				.build()
		})
		.collect::<Vec<_>>();
	View()
		.class("w-full min-w-0 gap-2")
		.children((!action.place_name.trim().is_empty()).then(|| {
			View()
				.class("flex flex-row items-center gap-2")
				.child(sketches::pin(22.0, seed))
				.child(
					View()
						.class("flex-1 min-w-0")
						.child(chrome::Label(action.place_name)),
				)
		}))
		.children(Fragment::new().with(proofs))
}
