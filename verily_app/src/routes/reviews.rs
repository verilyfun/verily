//! The review queue, `/reviews`: proof waiting for a person, plus the open
//! moderation queue for reviewers.
//!
//! The screen says what was checked. It does not say a scene is real, and it
//! does not show a model, a score, or a storage path.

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
use leptoskit_skribble::WiredCheckbox;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ModerationCaseRow;
use crate::model::ProofKind;
use crate::model::ReviewRow;
use crate::ops::ListModerationQueue;
use crate::ops::ListReviewQueue;
use crate::ops::ReviewAttempt;
use crate::ops::ReviewModerationCase;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// The review and moderation queues.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let queue = use_rpc_query(|| ListReviewQueue {});
	let moderation = use_rpc_query(|| ListModerationQueue {});
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(l10n.review_title(), None))
				.with(
					View()
						.child(Show(
							move || queue.is_loading(),
							move || {
								View()
									.class("pb-3")
									.child(chrome::Loading(l10n.review_loading()))
							},
						))
						.child(Show(
							move || queue.is_error(),
							move || {
								View().class("pb-3").child(chrome::Failed(
									l10n.review_load_failed_title(),
									l10n.dialog_retry(),
									move || {
										queue.refetch();
									},
								))
							},
						))
						.child(Show(
							move || queue.data().is_some_and(|rows| rows.is_empty()),
							move || {
								chrome::Empty(
									l10n.review_empty_title(),
									l10n.review_empty_body(),
									Some(sketches::underline(76.0, 501, Role::Review.tone())),
								)
							},
						))
						.child(
							For(
								move || queue.data().unwrap_or_default(),
								|row: &ReviewRow| row.id.clone(),
								move |row| {
									ReviewCard(
										row,
										move || {
											queue.data_updated_at().filter(|_| {
												!queue.is_fetching() && !queue.is_error()
											})
										},
										move || {
											queue.refetch();
										},
									)
								},
							)
							.class(theme::STACK),
						),
				)
				.with(Show(
					move || moderation.data().is_some_and(|rows| !rows.is_empty()),
					move || {
						View()
							.class(theme::STACK)
							.child(
								View()
									.class("gap-1")
									.child(chrome::Title(l10n.review_reason_abuse()))
									.child(sketches::underline(76.0, 503, Role::Review.tone())),
							)
							.child(
								For(
									move || moderation.data().unwrap_or_default(),
									|case: &ModerationCaseRow| case.id.clone(),
									ModerationCard,
								)
								.class(theme::STACK),
							)
					},
				)),
		)
		.build()
}

/// One proof for a person to decide, with its own note.
#[component]
fn ReviewCard(
	row: ReviewRow,
	version: impl Fn() -> Option<u64> + Copy + Send + Sync + 'static,
	on_reload: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let note = remember(&format!("review.{}.note", row.id), String::new);
	let message = remember(&format!("review.{}.message", row.id), String::new);
	let scope = mutation_scope::<ReviewAttempt>()
		.with_on_success(move |args| {
			message.set(if args.data.saved {
				l10n.review_saved().to_owned()
			} else {
				l10n.review_save_failed().to_owned()
			});
		})
		.with_on_error(move |_| {
			message.set(l10n.review_save_failed().to_owned());
		});
	let kind = match row.kind {
		ProofKind::Photo => l10n.review_kind_photo(),
		ProofKind::Note => l10n.review_kind_note(),
		ProofKind::Video => l10n.review_kind_video(),
		ProofKind::Audio => l10n.review_kind_audio(),
		ProofKind::Presence => l10n.review_kind_location(),
		ProofKind::Movement => l10n.review_kind_motion(),
		ProofKind::VenueCode => l10n.review_kind_qr_code(),
		ProofKind::App => l10n.review_kind_external_app(),
	};
	let reason = if row.needs_person {
		l10n.review_reason_needs_person()
	} else {
		l10n.review_reason_verifier()
	};
	// A fresh private link still can't be displayed or played in this client.
	let is_media = matches!(
		row.kind,
		ProofKind::Photo | ProofKind::Video | ProofKind::Audio
	);
	let decide = if is_media {
		crate::state::mutation(&format!("review.{}.decision", row.id), scope)
	} else {
		use_mutation(scope)
	};
	// A redraw recreates local signals. Bind confirmation to this evidence and queue fetch.
	let reviewed = remember(&format!("review.{}.reviewed", row.id), || None::<u64>);
	let checked = move || reviewed_current_proof(reviewed.get(), version());
	let disabled = move || decide.is_pending() || (is_media && !checked());
	let accept_id = row.id.clone();
	let reject_id = row.id.clone();
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Chip(Role::Review, kind, seed + 1))
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Title(
						l10n.review_context(&row.creator, &row.requirement),
					))
					.child(chrome::Body(l10n.review_reason_label(reason))),
			)
			.with(is_media.then(|| {
				View()
					.class("gap-2")
					.child(chrome::Body(l10n.review_media_unavailable()))
					.child(
						chrome::Quiet::builder()
							.label(l10n.review_media_reload())
							.on_press(move || {
								reviewed.set(None);
								on_reload();
							})
							.seed(seed + 5)
							.build(),
					)
					.child(
						WiredCheckbox::builder()
							.label(l10n.review_already_seen())
							.checked(checked())
							.theme(theme::PEN)
							.seed(seed + 6)
							.disabled(decide.is_pending() || version().is_none())
							.on_toggle(move |next| {
								reviewed.set(if next { version() } else { None })
							})
							.build(),
					)
			}))
			.with(
				chrome::Field::builder()
					.label(l10n.review_note_label())
					.value(note.get())
					.placeholder(l10n.review_note_hint())
					.on_change(move |next| note.set(next.to_owned()))
					.seed(seed + 2)
					.build(),
			)
			.with(
				View()
					.class("flex flex-row flex-wrap items-center justify-end gap-3")
					.child(
						chrome::Quiet::builder()
							.label(l10n.review_accept())
							.disabled(disabled())
							.on_press(move || {
								if disabled() {
									return;
								}
								decide.mutate(ReviewAttempt {
									review_id: accept_id.clone(),
									accept: true,
									note: note.get(),
								});
							})
							.seed(seed + 3)
							.build(),
					)
					.child(
						chrome::Quiet::builder()
							.label(l10n.review_reject())
							.disabled(disabled())
							.on_press(move || {
								if disabled() {
									return;
								}
								decide.mutate(ReviewAttempt {
									review_id: reject_id.clone(),
									accept: false,
									note: note.get(),
								});
							})
							.seed(seed + 4)
							.build(),
					),
			)
			.with(Show(
				move || !message.get().is_empty(),
				move || chrome::Body(message.get()),
			)),
	)
}

fn reviewed_current_proof(reviewed: Option<u64>, current: Option<u64>) -> bool {
	reviewed.is_some() && reviewed == current
}

#[test]
fn media_needs_confirmation_for_the_current_queue_result() {
	assert!(!reviewed_current_proof(None, None));
	assert!(!reviewed_current_proof(None, Some(1)));
	assert!(reviewed_current_proof(Some(1), Some(1)));
	assert!(!reviewed_current_proof(Some(1), None));
	assert!(!reviewed_current_proof(Some(1), Some(2)));
}

/// One open moderation report awaiting reviewer action.
#[component]
fn ModerationCard(case: ModerationCaseRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&case.id);
	let note = remember(&format!("moderation.{}.note", case.id), String::new);
	let feedback = remember(&format!("moderation.{}.feedback", case.id), String::new);
	let decide = use_mutation(
		mutation_scope::<ReviewModerationCase>()
			.with_on_success_async(move |args| async move {
				feedback.set(l10n.review_saved().to_owned());
				args.client
					.invalidate_scope(&query_scope::<ListModerationQueue>())
					.await;
			})
			.with_on_error(move |_| {
				feedback.set(l10n.review_save_failed().to_owned());
			}),
	);
	let clear_id = case.id.clone();
	let remove_id = case.id.clone();
	let notes = case.notes.clone();
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Chip(
				Role::Review,
				l10n.moderation_case_status(&case.status),
				seed + 1,
			))
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Title(case.reason))
					.children(notes.map(chrome::Body)),
			)
			.with(
				chrome::Field::builder()
					.label(l10n.review_note_label())
					.value(note.get())
					.placeholder(l10n.review_note_hint())
					.on_change(move |next| note.set(next.to_owned()))
					.seed(seed + 2)
					.build(),
			)
			.with(
				View()
					.class("flex flex-row flex-wrap items-center justify-end gap-3")
					.child(
						chrome::Quiet::builder()
							.label(l10n.moderation_clear_case())
							.disabled(decide.is_pending())
							.on_press(move || {
								decide.mutate(ReviewModerationCase {
									case_id: clear_id.clone(),
									new_status: "cleared".to_owned(),
									note: note.get(),
								});
							})
							.seed(seed + 3)
							.build(),
					)
					.child(
						chrome::Quiet::builder()
							.label(l10n.moderation_mark_removed())
							.disabled(decide.is_pending())
							.on_press(move || {
								decide.mutate(ReviewModerationCase {
									case_id: remove_id.clone(),
									new_status: "removed".to_owned(),
									note: note.get(),
								});
							})
							.seed(seed + 4)
							.build(),
					),
			)
			.with(Show(
				move || !feedback.get().is_empty(),
				move || chrome::Body(feedback.get()),
			)),
	)
}
