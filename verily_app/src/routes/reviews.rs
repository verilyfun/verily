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
use leptoskit::query::QueryFilter;
use leptoskit::query::QueryScope;
use leptoskit::query::now_ms;
use leptoskit::query::use_query;
use leptoskit::query::use_query_client;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::call;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ModerationCaseRow;
use crate::model::ProofKind;
use crate::model::ReviewDecision;
use crate::model::ReviewRow;
use crate::ops::GetAction;
use crate::ops::GetRewardEscrow;
use crate::ops::ListModerationQueue;
use crate::ops::ListMyActions;
use crate::ops::ListReviewQueue;
use crate::ops::ReviewAttempt;
use crate::ops::ReviewModerationCase;
use crate::state::Store;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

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
				let state = self.inspections.signal(&row.id, || Inspection::Idle);
				(row, state)
			})
			.collect()
	}
}

// Keep bearer links out of server-rendered HTML and persisted query snapshots.
fn private_queue() -> QueryScope<(), ReviewQueue, FnError> {
	QueryScope::new(|()| async { call(ListReviewQueue {}).await.map(ReviewQueue::new) })
		.with_gc_time(std::time::Duration::ZERO)
}

// A signal write can synchronously rebuild the page and dispose its query
// handle mid-click. Reset through the session client so the old links are
// gone before the new request starts, even if that request fails.
fn reload_queue() -> impl Fn() + Send + Sync + 'static {
	let client = use_query_client();
	move || drop(client.reset_queries(QueryFilter::scope(&private_queue())))
}

/// The review and moderation queues.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let mounted = mounted_review();
	let queue = use_query(private_queue(), || ());
	let moderation = use_rpc_query(|| ListModerationQueue {});
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(l10n.review_title(), None))
				.with(
					View()
						.child(Show(
							move || queue.is_fetching(),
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
									reload_queue(),
								))
							},
						))
						.child(Show(
							move || queue.data().is_some_and(|queue| queue.rows.is_empty()),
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
								move || {
									if queue.is_error() || queue.is_fetching() {
										Vec::new()
									} else {
										queue.data().map(ReviewQueue::cards).unwrap_or_default()
									}
								},
								|(_, state)| *state,
								move |(row, state)| {
									let decide = mutation_scope::<ReviewAttempt>();
									review_card(row, state, mounted, reload_queue(), decide)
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
	let expiry = row
		.media_expires_at_ms
		.and_then(|ms| u64::try_from(ms).ok());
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
							let mut queue = queue?;
							let index = queue
								.rows
								.iter()
								.position(|row| row.id == args.variables.review_id)?;
							queue.rows.remove(index);
							Some(queue)
						});
				} else {
					message.set(l10n.review_save_failed().to_owned());
				}
			})
			.with_on_error(move |_| {
				message.set(l10n.review_save_failed().to_owned());
			}),
	);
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
	let media = media_tag(row.kind);
	let link = row
		.media_review_url
		.as_deref()
		.filter(|url| !url.is_empty())
		.zip(expiry);
	let available = link.is_some();
	let can_decide = move || {
		media.is_none()
			|| (available
				&& inspection
					.try_get()
					.is_some_and(|state| state.permits(expiry, now_ms())))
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
			.disabled(sent.is_some())
			.on_press(move || {
				if mounted.try_get_untracked() == Some(true) && can_decide() && !decide.is_pending()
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
									inspection.set(Inspection::Failed);
								}
							},
						),
					);
					message.set(String::new());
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
					.child(chrome::Body(row.instructions.clone()))
					.children(
						row.spoken_word
							.as_deref()
							.map(|word| chrome::Label(l10n.review_listen_for(word))),
					)
					.child(chrome::Muted(l10n.review_reason_label(reason)))
					.children(accept_only.then(|| chrome::Body(l10n.review_accept_only()))),
			)
			.with((!measured.is_empty()).then(|| {
				View()
					.class("flex flex-col gap-1")
					.child(chrome::Label(l10n.review_measured_title()))
					.children(measured.into_iter().map(chrome::Body))
			}))
			.with(media.map(|_| media_view(&row, link, kind, inspection, mounted, reload)))
			.with(Show(can_decide, move || {
				View()
					.class(theme::STACK)
					.child(
						chrome::Field::builder()
							.label(l10n.review_note_label())
							.value(note.get())
							.placeholder(l10n.review_note_hint())
							.on_change(move |next| note.set(next.to_owned()))
							.seed(seed + 2)
							.build(),
					)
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

const fn media_tag(kind: ProofKind) -> Option<&'static str> {
	match kind {
		ProofKind::Photo => Some("img"),
		ProofKind::Video => Some("video"),
		ProofKind::Audio => Some("audio"),
		ProofKind::Note
		| ProofKind::Presence
		| ProofKind::Movement
		| ProofKind::VenueCode
		| ProofKind::App => None,
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inspection {
	Idle,
	Loading,
	AwaitingPlay,
	Viewed(u64),
	Failed,
}

impl Inspection {
	fn permits(self, expiry: Option<u64>, now: u64) -> bool {
		matches!(self, Self::Viewed(until) if Some(until) == expiry && now > 0 && now < until)
	}
}

// A screen rebuild replaces its owner. Track the latest render so returning
// from the player can distinguish a rebuild from leaving the review screen,
// even before the unobserved private query is collected.
fn mounted_review() -> RwSignal<bool> {
	let mounted = remember("review.mounted", || true);
	mounted.set(true);
	leptoskit::reactive::on_cleanup(move || mounted.set(false));
	mounted
}

fn finish_inspection(
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	result: Result<bool, crate::host::HostFault>,
	until: u64,
	now: u64,
) {
	if inspection.try_get_untracked() != Some(Inspection::Loading) {
		return;
	}
	inspection.set(match result {
		_ if mounted.try_get_untracked() != Some(true) => Inspection::Idle,
		_ if now == 0 || now >= until => Inspection::Failed,
		Ok(true) => Inspection::Viewed(until),
		Ok(false) => Inspection::Idle,
		Err(_) => Inspection::Failed,
	});
}

fn media_view(
	row: &ReviewRow,
	link: Option<(&str, u64)>,
	label: &'static str,
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	reload: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let id = &row.id;
	let seed = chrome::seed_for(id);
	let mut view = View().class(theme::STACK);
	let mobile = crate::host::MOBILE_VIEWER;
	let now = now_ms();
	if (mobile || cfg!(all(feature = "web", target_arch = "wasm32")))
		&& let Some((url, until)) = link.filter(|(_, until)| now > 0 && *until > now)
	{
		let kind = row.kind;
		let host = format!("proof-{id}-{until}");
		let url = url.to_owned();
		let can_open = move || {
			inspection.try_get().is_some_and(|state| {
				state == Inspection::Idle || (mobile && state.permits(Some(until), now_ms()))
			})
		};
		view = view
			.child(chrome::Muted(l10n.review_media_expires()))
			.child(Show(
				move || !mobile && inspection.try_get() != Some(Inspection::Failed),
				{
					let host = host.clone();
					move || View().id(host.clone())
				},
			))
			.child(Show(can_open, move || {
				let host = host.clone();
				let url = url.clone();
				chrome::Quiet::builder()
					.label(l10n.me_link_review())
					.on_press(move || {
						if mounted.try_get_untracked() == Some(true) && can_open() {
							inspection.set(Inspection::Loading);
							open_media(&host, &url, kind, label, until, inspection, mounted);
						}
					})
					.seed(seed + 5)
					.build()
			}))
			.child(Show(
				move || inspection.try_get() == Some(Inspection::Loading),
				move || chrome::Loading(l10n.review_media_loading()),
			))
			.child(Show(
				move || inspection.try_get() == Some(Inspection::Failed),
				move || chrome::Muted(l10n.review_media_unavailable()),
			));
	} else {
		view = view.child(chrome::Muted(l10n.review_media_unavailable()));
	}
	view.child(
		chrome::Quiet::builder()
			.label(l10n.review_media_reload())
			.on_press(reload)
			.seed(seed + 6)
			.build(),
	)
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn open_media(
	_: &str,
	url: &str,
	kind: ProofKind,
	_: &str,
	until: u64,
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
) {
	let url = url.to_owned();
	leptoskit::reactive::Executor::spawn_local(async move {
		if mounted.try_get_untracked() != Some(true)
			|| inspection.try_get_untracked() != Some(Inspection::Loading)
		{
			return;
		}
		let result = crate::host::inspect_review_media(&url, kind, until).await;
		drop(url);
		finish_inspection(inspection, mounted, result, until, now_ms());
		if inspection.try_get_untracked() == Some(Inspection::Viewed(until)) {
			// Hide the buttons at expiry even if there are no more user events.
			let remaining = std::time::Duration::from_millis(until.saturating_sub(now_ms()));
			// A rejected timer must also close access.
			let _ = leptoskit::query::try_sleep(remaining).await;
			if inspection.try_get_untracked() == Some(Inspection::Viewed(until)) {
				inspection.set(Inspection::Failed);
			}
		}
	});
}

// In the browser keep the player in its own shadow tree so a LeptosKit
// redraw never replaces its controls.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn open_media(
	host: &str,
	url: &str,
	kind: ProofKind,
	label: &str,
	until: u64,
	inspection: RwSignal<Inspection>,
	_: RwSignal<bool>,
) {
	use wasm_bindgen::prelude::*;
	let Some(tag) = media_tag(kind) else {
		inspection.set(Inspection::Failed);
		return;
	};

	#[wasm_bindgen(inline_js = r#"
// Keep at most one original buffered, even in a long review queue.
let closePrevious;
export function inspectProof(id, source, tag, label, lifetime, notify) {
    const host = document.getElementById(id);
    if (!host || !lifetime) return notify("failed");
    const url = new URL(source);
    const local = ["http:", "https:"].includes(url.protocol) &&
        url.pathname.startsWith("/_verily/local-evidence/") &&
        (url.origin === location.origin || ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname));
    const signed = url.protocol === "https:" && url.searchParams.has("X-Amz-Signature");
    if ((!local && !signed) || !url.searchParams.get("versionId") ||
        url.username || url.password || url.hash) return notify("failed");
    closePrevious?.("closed");
    const root = host.shadowRoot || host.attachShadow({mode: "open"});
    const media = document.createElement(tag);
    const request = new AbortController();
    let objectUrl;
    const stop = state => {
        if (request.signal.aborted) return;
        if (closePrevious === stop) closePrevious = undefined;
        request.abort();
        clearTimeout(timer);
        observer.disconnect();
        if (tag !== "img") media.pause();
        media.removeAttribute("src");
        media.remove();
        if (objectUrl) URL.revokeObjectURL(objectUrl);
        notify(state);
    };
    const observer = new MutationObserver(() => {
        if (!host.isConnected || host.id !== id) stop("closed");
    });
    observer.observe(document.body, {childList: true, subtree: true, attributeFilter: ["id"]});
    const timer = setTimeout(() => stop("failed"), lifetime);
    closePrevious = stop;
    media.style.cssText = "display:block;width:100%;max-height:65vh;object-fit:contain";
    media.setAttribute("aria-label", label);
    media.onerror = () => stop("failed");
    const viewed = () => {
        if (tag === "video" && !media.videoWidth) return stop("failed");
        if (!request.signal.aborted && host.isConnected && host.id === id) notify("viewed");
    };
    if (tag === "img") {
        media.alt = label;
        media.onload = viewed;
    } else {
        media.controls = true;
        media.playsInline = true;
        media.disableRemotePlayback = true;
        media.disablePictureInPicture = true;
        media.setAttribute("controlslist", "nodownload noremoteplayback");
        media.addEventListener("loadeddata", () => {
            if (!request.signal.aborted) notify("play");
        }, {once: true});
        media.onplaying = viewed;
    }
    // Never navigate to a bearer URL or expose it to the player or its menus.
    fetch(url, {credentials: "omit", redirect: "error", referrerPolicy: "no-referrer",
                   cache: "no-store", signal: request.signal})
        .then(response => response.ok ? response.blob() : Promise.reject())
        .then(blob => {
            if (request.signal.aborted) return;
            const types = {
                img: ["image/jpeg", "image/png", "image/webp", "image/heic"],
                video: ["video/mp4", "video/webm", "video/quicktime"],
                audio: ["audio/mp4", "audio/m4a", "audio/webm", "audio/aac", "audio/ogg", "audio/wav"]
            };
            if (!blob.size || !types[tag].includes(blob.type)) return stop("failed");
            objectUrl = URL.createObjectURL(blob);
            root.replaceChildren(media);
            media.src = objectUrl;
        })
        .catch(() => stop("failed"));
}
"#)]
	extern "C" {
		#[wasm_bindgen(catch, js_name = inspectProof)]
		fn inspect_proof(
			id: &str,
			url: &str,
			tag: &str,
			label: &str,
			lifetime: u32,
			notify: JsValue,
		) -> Result<(), JsValue>;
	}

	let notify = Closure::<dyn Fn(String)>::new(move |event: String| {
		if matches!(inspection.try_get(), None | Some(Inspection::Failed)) {
			return;
		}
		inspection.set(match event.as_str() {
			"viewed" if now_ms() < until => Inspection::Viewed(until),
			"play" => Inspection::AwaitingPlay,
			"closed" => Inspection::Idle,
			_ => Inspection::Failed,
		});
	});
	let lifetime = u32::try_from(until.saturating_sub(now_ms()).min(300_000)).unwrap_or_default();
	if inspect_proof(host, url, tag, label, lifetime, notify.into_js_value()).is_err() {
		inspection.set(Inspection::Failed);
	}
}

/// One open moderation report awaiting reviewer action.
#[component]
fn ModerationCard(case: ModerationCaseRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&case.id);
	let note = remember(&format!("moderation.{}.note", case.id), String::new);
	let feedback = remember(&format!("moderation.{}.feedback", case.id), String::new);
	let decide = mutation(
		&format!("moderation.{}.decision", case.id),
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
	let sent = decide.variables().filter(|_| decide.is_pending());
	let button = |status: &'static str, label: &'static str, offset: i64| {
		if sent.as_ref().is_some_and(|sent| sent.new_status == status) {
			// Once it's saved, the row waits for the list, and the message says so.
			let saving = feedback.get().is_empty();
			return chrome::Waiting(if saving { l10n.saving() } else { label }, false);
		}
		let case_id = case.id.clone();
		chrome::Quiet::builder()
			.label(label)
			.disabled(sent.is_some())
			.on_press(move || {
				if !decide.is_pending() {
					decide.mutate(ReviewModerationCase {
						case_id: case_id.clone(),
						new_status: status.to_owned(),
						note: note.get(),
					});
					feedback.set(String::new());
				}
			})
			.seed(seed + offset)
			.build()
	};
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
					.child(chrome::Title(l10n.moderation_reason(&case.reason)))
					.children(notes.map(chrome::Body))
					.children(
						case.held
							.then(|| chrome::Body(l10n.moderation_held().to_owned())),
					),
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
					.child(button("cleared", l10n.moderation_clear_case(), 3))
					.child(button("removed", l10n.moderation_mark_removed(), 4)),
			)
			.with(Show(
				move || !feedback.get().is_empty(),
				move || chrome::Body(feedback.get()).role(AriaRole::Alert),
			)),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::ProofMeasurement;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::QueryClient;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::partner_test::{Visit, any_action, any_escrow, assert_one_request_per_press};
	use crate::routes::Route;

	#[test]
	fn media_needs_confirmation_for_the_current_queue_result() {
		Owner::new().with(|| {
			let row = proof(ProofKind::Video, true);
			let first = ReviewQueue::new(vec![row.clone()]);
			let inspection = first.clone().cards()[0].1;
			assert!(!inspection.get().permits(None, 99));
			assert!(!inspection.get().permits(Some(100), 99));
			inspection.set(Inspection::Viewed(100));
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
			Inspection::Idle,
			Inspection::Loading,
			Inspection::AwaitingPlay,
			Inspection::Failed,
		] {
			assert!(!state.permits(Some(100), 99));
		}
		let viewed = Inspection::Viewed(100);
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
				mounted_review()
			})
		};
		let mounted = mount();
		let queue = ReviewQueue::new(vec![proof(ProofKind::Video, true)]);
		let inspection = queue.clone().cards()[0].1;
		render.cleanup();
		mount();
		for (reply, now, expected) in [
			(Ok(false), 99, Inspection::Idle),
			(Err(HostFault::Rejected), 99, Inspection::Failed),
			(Err(HostFault::PluginMissing), 99, Inspection::Failed),
			(Ok(true), 0, Inspection::Failed),
			(Ok(true), 100, Inspection::Failed),
			(Ok(true), 99, Inspection::Viewed(100)),
		] {
			inspection.set(Inspection::Loading);
			finish_inspection(inspection, mounted, reply, 100, now);
			assert_eq!(inspection.get(), expected);
		}
		inspection.set(Inspection::Loading);
		render.cleanup();
		finish_inspection(inspection, mounted, Ok(true), 100, 99);
		assert_eq!(inspection.get(), Inspection::Idle);
	}

	#[test]
	fn late_success_cannot_unlock_a_reloaded_row_with_the_same_deadline() {
		Owner::new().with(|| {
			let mounted = mounted_review();
			let row = proof(ProofKind::Audio, true);
			let first = ReviewQueue::new(vec![row.clone()]);
			let old = first.clone().cards()[0].1;
			old.set(Inspection::Loading);
			assert_eq!(first.clone().cards()[0].1.get(), Inspection::Loading);
			drop(first);
			let next = ReviewQueue::new(vec![row]);
			let current = next.clone().cards()[0].1;
			current.set(Inspection::Loading);
			finish_inspection(old, mounted, Ok(true), 100, 99);
			assert_eq!(old.try_get(), None);
			assert_eq!(current.get(), Inspection::Loading);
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
				ReviewQueue::new(vec![proof(ProofKind::Photo, true)]),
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
		card_in_state(kind, linked, Inspection::Idle)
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
						mounted_review(),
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
		let code = card_of(row, Inspection::Idle).tree();
		assert!(code.contains("What Verily measured"));
		assert!(code.contains("The venue code was right."));
		// A recording speaks for itself until the server measured something.
		let video = card(ProofKind::Video, true).tree();
		assert!(!video.contains("What Verily measured"));
	}

	#[test]
	fn a_verified_attempt_that_only_waits_for_its_reward_cannot_be_rejected() {
		let row = ReviewRow {
			accept_only: true,
			reason: "payout_review".into(),
			..proof(ProofKind::Presence, false)
		};
		let tester = card_of(row, Inspection::Idle);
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
		let viewed = Inspection::Viewed(i64::MAX as u64);
		for (linked, state, visible) in [
			(true, Inspection::Loading, false),
			(true, Inspection::Failed, false),
			(true, Inspection::Viewed(1), false),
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
		});
		client.set_query_data(&private_queue(), (), ReviewQueue::new(proofs.collect()));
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
							RwSignal::new(Inspection::Idle),
							mounted_review(),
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
				Visit::open(Route::Reviews, |client| {
					queues(client, &["one", "two"], &[])
				})
			},
			&["Accept", "Reject"],
			"Saving…",
			FAILED,
		);
	}

	#[test]
	fn one_press_decides_a_report_once_and_says_so_until_the_answer() {
		assert_one_request_per_press::<ReviewModerationCase>(
			|| {
				Visit::open(Route::Reviews, |client| {
					queues(client, &[], &["one", "two"])
				})
			},
			&["Clear case", "Mark as removed"],
			"Saving…",
			FAILED,
		);
	}
}
