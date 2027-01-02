//! The review queue, `/reviews`: proof waiting for a person, plus the open
//! moderation queue for reviewers.
//!
//! The screen says what was checked. It does not say a scene is real, and it
//! does not show a model, a score, or a storage path.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::MutateCallbacks;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryFilter;
use leptoskit::query::QueryScope;
use leptoskit::query::now_ms;
use leptoskit::query::use_query;
use leptoskit::query::use_query_client;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::call;
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;

use crate::availability;
use crate::chrome;
use crate::follow::Follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ModerationCaseRow;
use crate::model::ReviewDecision;
use crate::model::ReviewRow;
use crate::moderation::CaseCard;
use crate::moderation::Decided;
use crate::moderation::DecidedNote;
use crate::moderation::REPORTS;
use crate::ops::GetAction;
use crate::ops::GetRewardEscrow;
use crate::ops::ListModerationQueue;
use crate::ops::ListMyActions;
use crate::ops::ListReviewQueue;
use crate::ops::ReviewAttempt;
use crate::proof_media::Inspection;
use crate::proof_media::LINKS_FRESH;
use crate::proof_media::Recording;
use crate::proof_media::given;
use crate::proof_media::is_missing;
use crate::proof_media::kind_name;
use crate::proof_media::media_tag;
use crate::proof_media::media_view;
use crate::proof_media::mounted_page;
use crate::proof_media::newest;
use crate::proof_media::said;
use crate::state::Store;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_rpc_query;
use crate::theme;
use crate::theme::Role;
use crate::written::Written;

// Inspection belongs to this response, even if a later fetch returns the
// same row and deadline. Callbacks hold only handles, never the store.
#[derive(Clone)]
struct ReviewQueue {
	rows: Vec<ReviewRow>,
	inspections: Store,
}

impl ReviewQueue {
	fn new(rows: Vec<ReviewRow>) -> Self {
		Self {
			rows,
			inspections: Store::default(),
		}
	}

	fn cards(self) -> Vec<(ReviewRow, RwSignal<Inspection>)> {
		self.rows
			.into_iter()
			.map(|row| {
				let state = self.inspections.signal(&row.id, Inspection::default);
				(row, state)
			})
			.collect()
	}

	fn recordings(self) -> Vec<Recording> {
		self.cards()
			.into_iter()
			.filter_map(|(row, inspection)| {
				let (url, until) = link(&row)?;
				Some(Recording {
					id: row.id.clone(),
					url: url.to_owned(),
					until,
					inspection,
				})
			})
			.collect()
	}
}

fn link(row: &ReviewRow) -> Option<(&str, u64)> {
	let until = row
		.media_expires_at_ms
		.and_then(|ms| u64::try_from(ms).ok());
	row.media_review_url
		.as_deref()
		.filter(|url| !url.is_empty())
		.zip(until)
}

// Keep bearer links out of server-rendered HTML and persisted query snapshots.
fn private_queue() -> QueryScope<(), Option<ReviewQueue>, FnError> {
	QueryScope::new(|()| async { said(call(ListReviewQueue {}).await.map(ReviewQueue::new)) })
		.with_name("review.queue")
		.with_stale_time(LINKS_FRESH)
		.with_gc_time(std::time::Duration::ZERO)
}

// A signal write can synchronously rebuild the page and dispose its query
// handle mid-click. Reset through the session client so the old links are
// gone before the new request starts, even if that request fails.
fn reload_queue() -> impl Fn() + Send + Sync + 'static {
	let client = use_query_client();
	move || drop(client.reset_queries(QueryFilter::scope(&private_queue())))
}

/// The list of proof, for [`Decided`].
const PROOF: &str = "review";

/// Whether the queue, as it was last read, still has this proof.
fn waits(client: &QueryClient, review_id: &str) -> bool {
	client
		.get_query_data(&private_queue(), &())
		.flatten()
		.is_none_or(|queue| queue.rows.iter().any(|row| row.id == review_id))
}

/// Whether the proof isn't as the card shows it any more, because of someone
/// else's decision or a closed account.
fn is_out_of_date(error: &str) -> bool {
	matches!(
		error,
		"reviewClosed" | "reviewAcceptOnly" | "notFound" | "accountClosed"
	)
}

/// Why a decision wasn't saved, unless the proof's player says it.
fn refusal(error: &str, l10n: &L10n) -> Option<&'static str> {
	match error {
		"reviewMediaUnavailable" => None,
		// The app sends none that this server's rules refuse, so another's do.
		"reviewNote" => Some(l10n.review_note_refused()),
		// The card is read again, and offers only to accept it.
		"reviewAcceptOnly" => Some(l10n.review_verified_first()),
		_ => Some(l10n.review_save_failed()),
	}
}

/// The review and moderation queues.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let mounted = mounted_page("review.mounted");
	let queue = use_query(private_queue(), || ());
	let moderation = use_rpc_query(|| ListModerationQueue {});
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(l10n.review_title(), None))
				.with(
					View()
						.child(DecidedNote(PROOF, l10n.review_decided_first()))
						.child(Show(
							move || queue.is_loading(),
							move || {
								View()
									.class("pb-3")
									.child(chrome::Loading(l10n.review_loading()))
							},
						))
						.child(Show(
							move || is_missing(queue),
							move || {
								View().class("pb-3").child(chrome::Failed(
									l10n.review_load_failed_title(),
									l10n.dialog_retry(),
									reload_queue(),
								))
							},
						))
						.child(Show(
							move || given(queue).is_some_and(|queue| queue.rows.is_empty()),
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
								move || given(queue).map(ReviewQueue::cards).unwrap_or_default(),
								|(_, state)| *state,
								move |(row, state)| {
									let decide = mutation_scope::<ReviewAttempt>();
									review_card(row, state, mounted, reload_queue(), decide)
								},
							)
							.class(theme::STACK),
						),
				)
				.with(DecidedNote(REPORTS, l10n.moderation_decided_first()))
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
									CaseCard,
								)
								.class(theme::STACK),
							)
					},
				)),
		)
		.build()
}

/// One proof for a person to decide, with its own note.
fn review_card(
	row: ReviewRow,
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	reload: impl Fn() + Send + Sync + 'static,
	decide: MutationScope<ReviewAttempt, ReviewDecision, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let note = remember(&format!("review.{}.note", row.id), String::new);
	let message = remember(&format!("review.{}.message", row.id), String::new);
	let decided = Decided::of(PROOF);
	let key = format!("review.{}", row.id);
	let written = Written::note(&key, note, Follow::of(&key));
	let decide = mutation(
		&format!("review.{}.decision", row.id),
		decide
			.with_on_success_async(move |args| async move {
				if args.data.saved {
					message.set(l10n.review_saved().to_owned());
					// It changes how the action is going, and that can be the
					// reviewer's own. Its counts don't wait for the queue.
					drop(args.client.invalidate_scope(&query_scope::<GetAction>()));
					drop(
						args.client
							.invalidate_scope(&query_scope::<ListMyActions>()),
					);
					// Accepted proof reserves a payout from the escrow.
					drop(
						args.client
							.invalidate_scope(&query_scope::<GetRewardEscrow>()),
					);
					args.client
						.reset_queries(QueryFilter::scope(&private_queue()))
						.await;
					// A lagging queue response must not reopen a saved decision.
					args.client
						.update_query_data(&private_queue(), (), |queue| {
							let mut queue = queue??;
							let index = queue
								.rows
								.iter()
								.position(|row| row.id == args.variables.review_id)?;
							queue.rows.remove(index);
							Some(Some(queue))
						});
				} else {
					message.set(l10n.review_save_failed().to_owned());
				}
			})
			.with_on_error_async(move |args| async move {
				let error = args.error.message();
				message.set(refusal(error, &l10n).unwrap_or_default().to_owned());
				if !is_out_of_date(error) {
					return;
				}
				args.client
					.reset_queries(QueryFilter::scope(&private_queue()))
					.await;
				if !waits(&args.client, &args.variables.review_id) {
					message.set(String::new());
					decided.too_late();
				}
			}),
	);
	let kind = kind_name(row.kind);
	let reason = match row.reason.as_str() {
		"payout_review" => l10n.review_reason_payout(),
		"security_review" => l10n.review_reason_security(),
		"challenge_word_unclear" => l10n.review_reason_challenge_word(),
		"location_review" => l10n.review_reason_location(),
		"abuse_review" => l10n.review_reason_abuse(),
		"local_check_unavailable" => l10n.review_reason_local_check(),
		"local_check_missed" => l10n.review_reason_local_check_missed(),
		"recording_length" => l10n.review_reason_recording_length(),
		"verifier_unavailable" => l10n.review_reason_verifier(),
		"low_confidence" => l10n.review_reason_low_confidence(),
		_ => l10n.review_reason_needs_person(),
	};
	let measured = crate::measured::sentences(row.kind, row.measured.as_ref());
	let accept_only = row.accept_only;
	let sent = row
		.submitted_at
		.as_deref()
		.and_then(|at| availability::words(at, availability::now(), &l10n));
	let media = media_tag(row.kind);
	let until = link(&row).map(|(_, until)| until);
	let can_decide = move || {
		media.is_none()
			|| inspection
				.try_get()
				.is_some_and(|state| state.permits(until, now_ms()))
	};
	let client = use_query_client();
	let newest = async move |id: String| {
		newest(&client, &private_queue(), &(), ReviewQueue::recordings, &id).await
	};
	let id = row.id.clone();
	let button = move |accept: bool, label: &'static str, offset: i64| {
		let sent = decide.variables().filter(|_| decide.is_pending());
		if sent.as_ref().is_some_and(|sent| sent.accept == accept) {
			return chrome::Waiting(l10n.saving(), false);
		}
		let id = id.clone();
		chrome::Quiet::builder()
			.label(label)
			// The record needs a reason.
			.disabled(sent.is_some() || note.get().trim().is_empty())
			.on_press(move || {
				if mounted.try_get_untracked() == Some(true)
					&& can_decide()
					&& !decide.is_pending()
					&& written.sends()
				{
					decide.mutate_with(
						ReviewAttempt {
							review_id: id.clone(),
							accept,
							note: note.get(),
						},
						MutateCallbacks::<ReviewAttempt, ReviewDecision, FnError>::new().on_error(
							move |args| {
								if args.error.message() == "reviewMediaUnavailable" {
									inspection.set(Inspection::GONE);
								}
							},
						),
					);
					message.set(String::new());
					decided.forget();
				}
			})
			.seed(seed + offset)
			.build()
	};
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Chip(Role::Review, kind, seed + 1))
			.with(
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Title(row.action.clone()))
					.child(chrome::Muted(
						l10n.review_context(&row.creator, &row.requirement),
					))
					.children(sent.map(|date| chrome::Muted(l10n.review_sent(&date))))
					.child(chrome::Body(row.instructions.clone()))
					.children(
						row.spoken_word
							.as_deref()
							.map(|word| chrome::Label(l10n.review_listen_for(word))),
					)
					.child(chrome::Muted(l10n.review_reason_label(reason)))
					.children(
						row.pays
							.as_deref()
							.map(|amount| chrome::Label(l10n.review_payout(amount))),
					)
					.children(accept_only.then(|| chrome::Body(l10n.review_accept_only()))),
			)
			.with((!measured.is_empty()).then(|| {
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Label(l10n.review_measured_title()))
					.children(measured.into_iter().map(chrome::Body))
			}))
			.with(media.map(|_| {
				media_view(
					(&row.id, row.kind),
					until,
					kind,
					inspection,
					mounted,
					newest,
					reload,
				)
			}))
			.with(Show(can_decide, move || {
				View()
					.class(theme::STACK)
					.child(written.field(
						&row.id,
						l10n.review_note_label(),
						l10n.review_note_hint(),
						false,
						decided.write(note, move || decide.is_pending()),
					))
					.child(
						View()
							.class("flex flex-row flex-wrap items-center justify-end gap-3")
							.child(button(true, l10n.review_accept(), 3))
							.children(
								(!accept_only).then(|| button(false, l10n.review_reject(), 4)),
							),
					)
			}))
			.with(Show(
				move || !message.get().is_empty(),
				move || chrome::Body(message.get()).role(AriaRole::Alert),
			)),
	)
}

#[cfg(test)]
pub(crate) mod tests {
	use std::cell::Cell;
	use std::sync::{Arc, Mutex};

	use super::*;
	use crate::model::ProofKind;
	use crate::model::ProofMeasurement;
	use crate::proof_media::Player;
	use crate::proof_media::finish_inspection;
	use crate::proof_media::tests::{Link, links, server};
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::QueryClient;
	use leptoskit::reactive::Owner;
	use leptoskit::rpc::client::Args;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::model::ModerationCaseDetail;
	use crate::ops::{GetModerationCase, ReviewModerationCase};
	use crate::partner_test::{
		ButtonState, Visit, any_action, any_escrow, assert_one_request_per_press, button, tester,
	};
	use crate::routes::Route;

	#[test]
	fn media_needs_confirmation_for_the_current_queue_result() {
		Owner::new().with(|| {
			let row = proof(ProofKind::Video, true);
			let first = ReviewQueue::new(vec![row.clone()]);
			let inspection = first.clone().cards()[0].1;
			assert!(!inspection.get().permits(None, 99));
			assert!(!inspection.get().permits(Some(100), 99));
			inspection.set(Inspection::seen(100));
			assert!(first.clone().cards()[0].1.get().permits(Some(100), 99));
			assert!(!inspection.get().permits(None, 99));
			assert!(!inspection.get().permits(Some(101), 99));

			let refreshed = ReviewQueue::new(vec![row]);
			assert!(!refreshed.clone().cards()[0].1.get().permits(Some(100), 99));
		});
	}

	#[test]
	fn only_a_view_of_the_current_unexpired_link_allows_a_decision() {
		for state in [
			Inspection::default(),
			Player::Loading.into(),
			Player::AwaitingPlay.into(),
			Player::Failed.into(),
		] {
			assert!(!state.permits(Some(100), 99));
		}
		let viewed = Inspection::seen(100);
		assert!(viewed.permits(Some(100), 99));
		assert!(!viewed.permits(Some(100), 0));
		assert!(!viewed.permits(None, 99));
		assert!(!viewed.permits(Some(101), 99));
		assert!(!viewed.permits(Some(100), 100));
	}

	#[test]
	fn native_inspection_requires_playback_before_expiry_on_a_mounted_screen() {
		use crate::host::HostFault;
		let render = Owner::new();
		let shared = crate::Shared::new();
		let mount = || {
			render.with(|| {
				shared.provide();
				mounted_page("review.mounted")
			})
		};
		let mounted = mount();
		let queue = ReviewQueue::new(vec![proof(ProofKind::Video, true)]);
		let inspection = queue.clone().cards()[0].1;
		render.cleanup();
		mount();
		for (reply, now, expected) in [
			(Ok(false), 99, Inspection::default()),
			(Err(HostFault::Rejected), 99, Player::Failed.into()),
			(Err(HostFault::PluginMissing), 99, Player::Failed.into()),
			(Ok(true), 0, Inspection::default()),
			(Ok(true), 100, Inspection::default()),
			(Ok(true), 99, Inspection::seen(100)),
		] {
			inspection.set(Player::Loading.into());
			finish_inspection(inspection, mounted, reply, 100, now);
			assert_eq!(inspection.get(), expected);
		}
		// Opening it again and leaving at once keeps the look they had.
		inspection.set(Inspection::seen(100).with(Player::Loading));
		finish_inspection(inspection, mounted, Ok(false), 100, 99);
		assert_eq!(inspection.get(), Inspection::seen(100));
		inspection.set(Player::Loading.into());
		render.cleanup();
		finish_inspection(inspection, mounted, Ok(true), 100, 99);
		assert_eq!(inspection.get(), Inspection::default());
	}

	#[test]
	fn late_success_cannot_unlock_a_reloaded_row_with_the_same_deadline() {
		Owner::new().with(|| {
			let mounted = mounted_page("review.mounted");
			let row = proof(ProofKind::Audio, true);
			let first = ReviewQueue::new(vec![row.clone()]);
			let old = first.clone().cards()[0].1;
			old.set(Player::Loading.into());
			assert_eq!(first.clone().cards()[0].1.get(), Player::Loading.into());
			drop(first);
			let next = ReviewQueue::new(vec![row]);
			let current = next.clone().cards()[0].1;
			current.set(Player::Loading.into());
			finish_inspection(old, mounted, Ok(true), 100, 99);
			assert_eq!(old.try_get(), None);
			assert_eq!(current.get(), Player::Loading.into());
		});
	}

	fn proof(kind: ProofKind, linked: bool) -> ReviewRow {
		ReviewRow {
			id: "proof".into(),
			action: "Walk to the river".into(),
			creator: "Field Notes".into(),
			requirement: "The river".into(),
			instructions: "Show the water and one bank.".into(),
			spoken_word: (kind == ProofKind::Audio).then(|| "lantern".into()),
			kind,
			reason: "challenge_word_unclear".into(),
			accept_only: false,
			submitted_at: None,
			pays: None,
			measured: None,
			media_review_url: linked
				.then(|| "https://example.invalid/?versionId=private-version".into()),
			media_expires_at_ms: linked.then_some(i64::MAX),
		}
	}

	#[test]
	fn reload_after_a_rebuild_discards_the_private_link_and_fetches_again() {
		crate::test_runtime::install();
		let render = Owner::new();
		let shared = crate::Shared::new();
		let reload = render.with(|| {
			shared.provide();
			let client = use_query_client();
			client.set_query_data(
				&private_queue(),
				(),
				Some(ReviewQueue::new(vec![proof(ProofKind::Photo, true)])),
			);
			let queue = use_query(private_queue(), || ());
			assert!(queue.data().is_some());
			assert!(client.dehydrate().queries.is_empty());
			reload_queue()
		});
		render.cleanup();
		render.with(|| {
			shared.provide();
			let queue = use_query(private_queue(), || ());
			assert!(!queue.is_fetching());
			assert!(queue.data().is_some());
			reload();
			assert!(queue.is_fetching());
			assert!(queue.data().is_none());
		});
	}

	fn card(kind: ProofKind, linked: bool) -> WidgetTester {
		card_in_state(kind, linked, Inspection::default())
	}

	fn card_in_state(kind: ProofKind, linked: bool, state: Inspection) -> WidgetTester {
		card_of(proof(kind, linked), state)
	}

	fn card_of(row: ReviewRow, state: Inspection) -> WidgetTester {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					shared.provide();
					review_card(
						row.clone(),
						RwSignal::new(state),
						mounted_page("review.mounted"),
						reload_queue(),
						mutation_scope::<ReviewAttempt>(),
					)
				})
			},
			390.0,
			844.0,
		)
		.unwrap()
	}

	#[test]
	fn a_reviewer_sees_what_the_proof_must_show_and_which_word_to_listen_for() {
		let audio = card(ProofKind::Audio, true).tree();
		for text in [
			"Walk to the river",
			"Field Notes · The river",
			"Show the water and one bank.",
			"Listen for “lantern”",
			"Why it's here: Word unclear",
		] {
			assert!(audio.contains(text), "{text}");
		}
		assert!(!card(ProofKind::Photo, true).tree().contains("Listen for"));
	}

	#[test]
	fn proof_that_cannot_be_opened_says_what_was_measured() {
		let row = ReviewRow {
			measured: Some(ProofMeasurement::VenueCode),
			..proof(ProofKind::VenueCode, false)
		};
		let code = card_of(row, Inspection::default()).tree();
		assert!(code.contains("What Verily measured"));
		assert!(code.contains("The venue code was right."));
		// A recording speaks for itself until the server measured something.
		let video = card(ProofKind::Video, true).tree();
		assert!(!video.contains("What Verily measured"));
	}

	#[test]
	fn a_card_says_when_the_proof_was_sent_and_what_it_pays() {
		let row = ReviewRow {
			submitted_at: Some("2025-03-09T07:05:42.5+00:00".into()),
			pays: Some("2.5 USDC".into()),
			..proof(ProofKind::Presence, false)
		};
		let tester = card_of(row, Inspection::default());
		for text in ["Sent 9 March 2025, 07:05 UTC", "Pays 2.5 USDC"] {
			assert_eq!(tester.find_all(&Finder::text(text)).len(), 1, "{text}");
		}
		let unpaid = card(ProofKind::Presence, false).tree();
		assert!(!unpaid.contains("Pays ") && !unpaid.contains("Sent "));
	}

	#[test]
	fn a_verified_attempt_that_only_waits_for_its_reward_cannot_be_rejected() {
		let row = ReviewRow {
			accept_only: true,
			reason: "payout_review".into(),
			..proof(ProofKind::Presence, false)
		};
		let tester = card_of(row, Inspection::default());
		assert!(tester.tree().contains("Why it's here: Large reward"));
		assert!(tester.tree().contains("This attempt is already verified."));
		for (label, count) in [("Accept", 1), ("Reject", 0)] {
			let found = tester.find_all(&Finder::aria_role(AriaRole::Button, label));
			assert_eq!(found.len(), count, "{label}");
		}
		let usual = card(ProofKind::Presence, false).tree();
		assert!(!usual.contains("already verified"));
	}

	#[test]
	fn media_decisions_appear_only_for_a_matching_viewed_link() {
		let viewed = Inspection::seen(i64::MAX as u64);
		for (linked, state, visible) in [
			(true, Player::Loading.into(), false),
			(true, Player::Failed.into(), false),
			(true, Inspection::seen(1), false),
			(false, viewed, false),
			(true, viewed, true),
		] {
			let tester = card_in_state(ProofKind::Audio, linked, state);
			for label in ["Accept", "Reject"] {
				assert_eq!(
					tester
						.find(&Finder::aria_role(AriaRole::Button, label))
						.is_ok(),
					visible
				);
			}
			assert!(!tester.tree().contains("private-version"));
			assert!(!tester.semantics().contains("private-version"));
		}
	}

	#[test]
	fn missing_or_unplayable_media_hides_both_decisions_and_never_prints_the_link() {
		for (kind, tag) in [
			(ProofKind::Photo, "img"),
			(ProofKind::Video, "video"),
			(ProofKind::Audio, "audio"),
		] {
			assert_eq!(media_tag(kind), Some(tag));
			for linked in [false, true] {
				let tester = card(kind, linked);
				assert!(!tester.tree().contains("private-version"));
				assert!(!tester.semantics().contains("private-version"));
				assert!(
					tester
						.find(&Finder::aria_role(AriaRole::Button, "Reload proof"))
						.is_ok()
				);
				for label in ["Accept", "Reject"] {
					assert!(
						tester
							.find_all(&Finder::aria_role(AriaRole::Button, label))
							.is_empty()
					);
				}
			}
		}
		let location = card(ProofKind::Presence, false);
		for label in ["Accept", "Reject"] {
			assert!(
				location
					.find(&Finder::aria_role(AriaRole::Button, label))
					.is_ok()
			);
		}
	}

	/// The page of a reviewer, with two recordings to decide.
	pub(crate) fn open_with_two() -> Visit {
		fn answer(links: Vec<Link>) -> ReviewQueue {
			let rows = links.into_iter().map(|(id, url, until)| ReviewRow {
				id: id.into(),
				media_review_url: url,
				media_expires_at_ms: until,
				..proof(ProofKind::Video, true)
			});
			ReviewQueue::new(rows.collect())
		}
		Visit::open(Route::Reviews, |client| {
			queues(client, &[], &[]);
			client.remove_queries(QueryFilter::scope(&private_queue()));
			client.set_query_data(&server(&private_queue(), answer), (), Some(answer(links())));
		})
	}

	pub(crate) fn known(client: &QueryClient) -> Vec<Recording> {
		let queue = client.get_query_data(&private_queue(), &());
		queue
			.flatten()
			.map(ReviewQueue::recordings)
			.unwrap_or_default()
	}

	fn queues(client: &QueryClient, proofs: &[&str], cases: &[&str]) {
		let proofs = proofs.iter().map(|id| ReviewRow {
			id: (*id).into(),
			..proof(ProofKind::Presence, false)
		});
		let cases = cases.iter().map(|id| ModerationCaseRow {
			id: (*id).into(),
			target_kind: "action".into(),
			target_id: "river".into(),
			reason: "spam".into(),
			status: "open".into(),
			notes: None,
			held: false,
			can_appeal: false,
			owned: false,
			title: None,
		});
		client.set_query_data(
			&private_queue(),
			(),
			Some(ReviewQueue::new(proofs.collect())),
		);
		client.set_query_data(
			&query_scope::<ListModerationQueue>(),
			ListModerationQueue {}.into(),
			cases.collect(),
		);
	}

	/// A reviewer can decide proof on their own action, whose page and row in
	/// "Your actions" say how many are being checked. Its reward card says how
	/// much of the escrow is owed to people.
	#[test]
	fn a_saved_decision_makes_the_creators_counts_and_reward_ask_again() {
		for saved in [true, false] {
			crate::test_runtime::install();
			let owner = Owner::new();
			let shared = crate::Shared::new();
			let client = owner.with(|| {
				shared.provide();
				use_query_client()
			});
			let page = GetAction {
				action_id: "river".into(),
			};
			client.set_query_data(
				&query_scope::<GetAction>(),
				page.clone().into(),
				any_action(),
			);
			client.set_query_data(
				&query_scope::<ListMyActions>(),
				ListMyActions {}.into(),
				Vec::new(),
			);
			let escrow = GetRewardEscrow {
				action_id: "river".into(),
			};
			client.set_query_data(
				&query_scope::<GetRewardEscrow>(),
				escrow.clone().into(),
				any_escrow(),
			);
			let mut ui = WidgetTester::new(
				move || {
					owner.cleanup();
					owner.with(|| {
						review_card(
							proof(ProofKind::Presence, false),
							RwSignal::new(Inspection::default()),
							mounted_page("review.mounted"),
							reload_queue(),
							MutationScope::new(move |_| {
								std::future::ready(Ok(ReviewDecision { saved }))
							}),
						)
					})
				},
				390.0,
				844.0,
			)
			.unwrap();
			ui.enter_text(&note_field(), "I looked at it.").unwrap();
			ui.tap(&Finder::aria_role(AriaRole::Button, "Accept"))
				.unwrap();
			crate::test_runtime::settle();
			let page = client.get_query_state(&query_scope::<GetAction>(), &page.into());
			let hub =
				client.get_query_state(&query_scope::<ListMyActions>(), &ListMyActions {}.into());
			assert_eq!(
				page.unwrap().meta.is_invalidated,
				saved,
				"the action's page"
			);
			assert_eq!(hub.unwrap().meta.is_invalidated, saved, "your actions");
			let reward = client.get_query_state(&query_scope::<GetRewardEscrow>(), &escrow.into());
			assert_eq!(reward.unwrap().meta.is_invalidated, saved, "its reward");
		}
	}

	const FAILED: &str = "We couldn't save that decision. Try again.";

	#[test]
	fn one_press_decides_proof_once_and_says_so_until_the_answer() {
		assert_one_request_per_press::<ReviewAttempt>(
			|| {
				let mut page = Visit::open(Route::Reviews, |client| {
					queues(client, &["one", "two"], &[])
				});
				for row in 0..2 {
					page.write("Note for the record", row, "Seen.");
				}
				page
			},
			&["Accept", "Reject"],
			"Saving…",
			FAILED,
		);
	}

	fn note_field() -> Finder {
		Finder::aria_role(AriaRole::TextBox, "Note for the record")
	}

	#[test]
	fn proof_cannot_be_decided_without_a_note() {
		let mut page = Visit::open(Route::Reviews, |client| queues(client, &["one"], &[]));
		for (note, state) in [
			("", ButtonState::Disabled),
			("  ", ButtonState::Disabled),
			("Seen.", ButtonState::Ready),
		] {
			page.ui.enter_text(&note_field(), note).unwrap();
			for choice in ["Accept", "Reject"] {
				assert_eq!(page.state(choice), [state], "{choice}: {note:?}");
			}
		}
	}

	#[test]
	fn a_note_that_cannot_be_saved_says_why_and_decides_nothing() {
		for (note, said) in [
			("a".repeat(501), "Too long by 1 character."),
			(
				"Seen\0twice.".to_owned(),
				"Part of that text can't be sent. Type it yourself instead of pasting it.",
			),
		] {
			let mut page = Visit::open(Route::Reviews, |client| queues(client, &["one"], &[]));
			page.ui.enter_text(&note_field(), &note).unwrap();
			assert_eq!(page.shows(said), 0, "nothing before a press");
			for choice in ["Accept", "Reject"] {
				page.press(choice, 0);
				assert_eq!(page.shows(said), 1, "{choice}");
				assert_eq!(page.sent::<ReviewAttempt>(), 0, "{choice}");
			}
			let field = page.ui.find(&note_field()).unwrap();
			assert!(field.props.focus_request.is_some());
			page.ui.enter_text(&note_field(), "Seen\ntwice.").unwrap();
			assert_eq!(page.shows(said), 0);
			page.press("Accept", 0);
			assert_eq!(page.sent::<ReviewAttempt>(), 1);
		}
	}

	/// Rejects proof, which the server refuses with `code`. The proof leaves the
	/// queue then, unless it `waits`.
	fn refused(code: &'static str, waits: bool) -> WidgetTester {
		refused_and_read(code, (!waits).then(Vec::new))
	}

	/// The same, and what the page then gets when it reads the queue again.
	fn refused_and_read(code: &'static str, now: Option<Vec<ReviewRow>>) -> WidgetTester {
		crate::test_runtime::set_clock(0);
		let known = Arc::new(Mutex::new(None::<QueryClient>));
		let queries = known.clone();
		let mut ui = tester(move || {
			queries.lock().unwrap().get_or_insert_with(|| {
				let client = use_query_client();
				queues(&client, &["one"], &[]);
				client
			});
			let server = MutationScope::new(move |_: ReviewAttempt| {
				std::future::ready(Err::<ReviewDecision, _>(FnError::Server(code.into())))
			});
			let waiting = use_query(private_queue(), || ());
			let l10n = use_l10n();
			View()
				.child(DecidedNote(PROOF, l10n.review_decided_first()))
				.children(
					given(waiting)
						.into_iter()
						.flat_map(|queue| queue.rows)
						.map(|row| {
							review_card(
								row,
								RwSignal::new(Inspection::default()),
								mounted_page("review.mounted"),
								reload_queue(),
								server.clone(),
							)
						}),
				)
		});
		ui.enter_text(&note_field(), "The river isn't in it.")
			.unwrap();
		ui.tap(&button("Reject")).unwrap();
		crate::test_runtime::settle();
		if let Some(rows) = now {
			// No call can leave a unit test.
			let client = known.lock().unwrap().clone().unwrap();
			client.set_query_data(&private_queue(), (), Some(ReviewQueue::new(rows)));
			crate::test_runtime::advance(std::time::Duration::from_mins(5));
		}
		ui.pump();
		ui
	}

	#[test]
	fn a_refused_decision_says_what_trying_again_cannot_change() {
		const NOTE_REFUSED: &str = "We couldn't save that note. Change it and try again.";
		for (code, said) in [
			("reviewNote", [1, 0]),
			("network", [0, 1]),
			// The proof's player says that its link is over.
			("reviewMediaUnavailable", [0, 0]),
		] {
			let ui = refused(code, true);
			let shown = [NOTE_REFUSED, FAILED].map(|words| {
				ui.find_all(&Finder::aria_role(AriaRole::Alert, words))
					.len()
			});
			assert_eq!(shown, said, "{code}");
		}
	}

	#[test]
	fn proof_that_was_verified_before_its_rejection_is_not_offered_to_try_again() {
		let now = ReviewRow {
			id: "one".into(),
			accept_only: true,
			..proof(ProofKind::Presence, false)
		};
		let ui = refused_and_read("reviewAcceptOnly", Some(vec![now]));
		let says = "This attempt was verified in the meantime, so your decision wasn't saved.";
		let said = Finder::aria_role(AriaRole::Alert, says);
		assert_eq!(ui.find_all(&said).len(), 1, "{}", ui.tree());
		assert!(ui.find_all(&Finder::text(FAILED)).is_empty());
		let offered = ["Accept", "Reject"].map(|label| ui.find_all(&button(label)).len());
		assert_eq!(offered, [1, 0]);
	}

	/// Its card is gone, and with it everything that the card could say.
	#[test]
	fn proof_that_someone_else_decided_first_is_named_above_the_others() {
		let first = "That proof no longer needs a decision, so yours wasn't saved.";
		for code in ["reviewClosed", "notFound", "accountClosed"] {
			let ui = refused(code, false);
			let said = Finder::aria_role(AriaRole::Alert, first);
			assert_eq!(ui.find_all(&said).len(), 1, "{code}: {}", ui.tree());
			assert!(ui.find_all(&Finder::text(FAILED)).is_empty(), "{code}");
			assert!(ui.find_all(&button("Reject")).is_empty(), "{code}");
		}
	}

	/// Both reports, opened and with a reason, so that they can be decided.
	fn opened_reports() -> Visit {
		let mut page = Visit::open(Route::Reviews, |client| {
			queues(client, &[], &["one", "two"]);
			let cases = client
				.get_query_data(
					&query_scope::<ListModerationQueue>(),
					&ListModerationQueue {}.into(),
				)
				.unwrap();
			for case in cases {
				client.set_query_data(
					&query_scope::<GetModerationCase>(),
					GetModerationCase {
						case_id: case.id.clone(),
					}
					.into(),
					ModerationCaseDetail {
						case,
						reported: None,
						decided_by_viewer: false,
						audit: Vec::new(),
					},
				);
			}
		});
		for row in 0..2 {
			// An opened report no longer offers to be opened.
			page.press("See the report", 0);
			page.write("Note for the record", row, "Seen.");
		}
		page
	}

	#[test]
	fn a_report_that_cannot_be_read_again_is_not_asked_for_without_end() {
		thread_local! {
			static ASKED: Cell<usize> = const { Cell::new(0) };
		}
		crate::test_runtime::set_clock(1_800_000_000_000);
		let mut page = Visit::open(Route::Reviews, |client| {
			queues(client, &[], &["one"]);
			let queue = client.get_query_data(
				&query_scope::<ListModerationQueue>(),
				&ListModerationQueue {}.into(),
			);
			let case = queue.unwrap().remove(0);
			let read = GetModerationCase {
				case_id: case.id.clone(),
			};
			let server = QueryScope::new(|_: Args<GetModerationCase>| {
				ASKED.set(ASKED.get() + 1);
				std::future::ready(Err(FnError::Server("notReviewer".into())))
			})
			.with_name(query_scope::<GetModerationCase>().name());
			let detail = ModerationCaseDetail {
				case,
				reported: None,
				decided_by_viewer: false,
				audit: Vec::new(),
			};
			client.set_query_data(&server, read.into(), detail);
		});
		page.press("See the report", 0);
		drop(
			page.client
				.invalidate_scope(&query_scope::<GetModerationCase>()),
		);
		for _ in 0..5 {
			crate::test_runtime::advance(std::time::Duration::from_secs(10));
			page.ui.pump();
		}
		// One read, which the query itself tries three times more.
		assert_eq!(ASKED.get(), 4);
	}

	#[test]
	fn one_press_decides_a_report_once_and_says_so_until_the_answer() {
		assert_one_request_per_press::<ReviewModerationCase>(
			opened_reports,
			&["Clear case", "Put on hold", "Mark as removed"],
			"Saving…",
			FAILED,
		);
	}
}
