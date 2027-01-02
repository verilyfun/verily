//! Looking at someone's private recording: the reviewers' queue and whoever
//! decides an appeal open it the same way.

use std::time::Duration;

use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Update;
use leptoskit::prelude::View;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryData;
use leptoskit::query::QueryFilter;
use leptoskit::query::QueryHandle;
use leptoskit::query::QueryKey;
use leptoskit::query::QueryScope;
use leptoskit::query::RefetchOptions;
use leptoskit::query::now_ms;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ProofKind;
use crate::state::is_final;
use crate::state::remember;
use crate::theme;

/// A kind of proof, as someone who judges it reads it.
pub(crate) fn kind_name(kind: ProofKind) -> &'static str {
	let l10n = use_l10n();
	match kind {
		ProofKind::Photo => l10n.review_kind_photo(),
		ProofKind::Note => l10n.review_kind_note(),
		ProofKind::Video => l10n.review_kind_video(),
		ProofKind::Audio => l10n.review_kind_audio(),
		ProofKind::Presence => l10n.review_kind_location(),
		ProofKind::Movement => l10n.review_kind_motion(),
		ProofKind::VenueCode => l10n.review_kind_qr_code(),
		ProofKind::App => l10n.review_kind_external_app(),
	}
}

/// The element that shows this kind of proof, for a kind that has one.
pub(crate) const fn media_tag(kind: ProofKind) -> Option<&'static str> {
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

/// What the player of one recording is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Player {
	#[default]
	Closed,
	Loading,
	/// Only a browser waits for the person to press play.
	#[cfg_attr(
		not(any(test, all(feature = "web", target_arch = "wasm32"))),
		allow(dead_code, reason = "phones open their own player")
	)]
	AwaitingPlay,
	#[cfg_attr(
		not(any(test, all(feature = "web", target_arch = "wasm32"))),
		allow(dead_code, reason = "a phone's player is closed when it answers")
	)]
	Playing,
	Failed,
}

/// How far the person got with looking at one recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Inspection {
	player: Player,
	/// Until when their look at it counts, which is as long as its link works.
	/// It outlasts the player, because a browser keeps only one open.
	seen_until: Option<u64>,
}

impl Inspection {
	/// It broke, or the server no longer gives the recording.
	pub const GONE: Self = Self {
		player: Player::Failed,
		seen_until: None,
	};

	/// Whether they have looked at it through a link that still works.
	pub fn permits(self, expiry: Option<u64>, now: u64) -> bool {
		self.seen_until
			.is_some_and(|until| Some(until) == expiry && now > 0 && now < until)
	}

	pub const fn with(self, player: Player) -> Self {
		Self { player, ..self }
	}

	/// They looked at it, and closed the player again.
	pub const fn seen(until: u64) -> Self {
		Self {
			player: Player::Closed,
			seen_until: Some(until),
		}
	}

	/// The player couldn't show it. An earlier look still counts, but not one
	/// at a recording that broke while it played.
	fn failed(self) -> Self {
		match self.player {
			Player::Playing => Self::GONE,
			_ => self.with(Player::Failed),
		}
	}
}

#[cfg(test)]
impl From<Player> for Inspection {
	fn from(player: Player) -> Self {
		Self::default().with(player)
	}
}

/// How long the links in an answer work.
pub(crate) const LINKS_WORK: Duration = Duration::from_mins(5);

/// How long an answer with links stays fresh. Another one closes the recording
/// and forgets that they looked at it. It's ten seconds less than the links work,
/// because they're made before the answer arrives, and the draw when they end has
/// to read it again.
pub(crate) const LINKS_FRESH: Duration = LINKS_WORK.saturating_sub(Duration::from_secs(10));

/// How young an answer has to be to open a recording without reading it again.
const YOUNG: Duration = Duration::from_secs(30);

/// A recording as an answer gives it, with the link that opens it.
pub(crate) struct Recording {
	pub id: String,
	pub url: String,
	pub until: u64,
	pub inspection: RwSignal<Inspection>,
}

/// What the server says about proof, or `None` when it refuses. As an answer, a
/// refusal takes the links away, and a later error that can pass doesn't bring them
/// back.
pub(crate) fn said<A>(answer: Result<A, FnError>) -> Result<Option<A>, FnError> {
	match answer {
		Err(error) if is_final(&error) => Ok(None),
		answer => answer.map(Some),
	}
}

/// The answer with the links, unless the server refuses it.
pub(crate) fn given<A: QueryData>(query: QueryHandle<Option<A>, FnError>) -> Option<A> {
	query.data().flatten()
}

/// Whether the server refuses, or couldn't be asked at all.
pub(crate) fn is_missing<A: QueryData>(query: QueryHandle<Option<A>, FnError>) -> bool {
	given(query).is_none() && (query.is_error() || query.data().is_some())
}

/// The recording `id` of the newest answer. The one that's there is new enough
/// while it's young, and while a look at something in it counts, because reading it
/// again forgets that look. Otherwise it's read now. If that fails, the old one
/// stays, unless the server refuses.
pub(crate) async fn newest<K, A>(
	client: &QueryClient,
	scope: &QueryScope<K, Option<A>, FnError>,
	key: &K,
	recordings: fn(A) -> Vec<Recording>,
	id: &str,
) -> Option<Recording>
where
	K: QueryKey,
	A: QueryData,
{
	let known = || client.get_query_state(scope, key);
	let stays = known().is_some_and(|known| {
		let read_at = known.meta.data_updated_at.unwrap_or_default();
		let age = Duration::from_millis(now_ms().saturating_sub(read_at));
		let looked = |recording: &Recording| {
			let seen = recording.inspection.try_get_untracked();
			seen.is_some_and(|seen| seen.permits(Some(recording.until), now_ms()))
		};
		// The next draw reads one that isn't fresh, whatever they looked at.
		age < YOUNG
			|| (age < LINKS_FRESH
				&& known
					.data
					.flatten()
					.is_some_and(|answer| recordings(answer).iter().any(looked)))
	});
	if !stays {
		// `fetch_query` goes by the stale time that the page reads it with.
		let join = RefetchOptions {
			cancel_refetch: false,
		};
		client
			.refetch_queries_with(QueryFilter::key(scope, key), join)
			.await;
	}
	recordings(known()?.data??)
		.into_iter()
		.find(|recording| recording.id == id)
}

/// A screen rebuild replaces its owner. Track the latest render under `key`,
/// so that returning from the player can distinguish a rebuild from leaving
/// the screen, even before the unobserved private query is collected.
pub(crate) fn mounted_page(key: &str) -> RwSignal<bool> {
	let mounted = remember(key, || true);
	mounted.set(true);
	leptoskit::reactive::on_cleanup(move || mounted.set(false));
	mounted
}

pub(crate) fn finish_inspection(
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	result: Result<bool, crate::host::HostFault>,
	until: u64,
	now: u64,
) {
	let Some(before) = inspection
		.try_get_untracked()
		.filter(|state| state.player == Player::Loading)
	else {
		return;
	};
	inspection.set(match result {
		_ if mounted.try_get_untracked() != Some(true) => before.with(Player::Closed),
		Ok(true) if now > 0 && now < until => Inspection::seen(until),
		Ok(_) => before.with(Player::Closed),
		Err(_) => before.failed(),
	});
}

/// Takes in what the player inside a browser's page reports.
#[cfg(any(test, all(feature = "web", target_arch = "wasm32")))]
pub(crate) fn heard(inspection: RwSignal<Inspection>, event: &str, until: u64) {
	let Some(before) = inspection
		.try_get_untracked()
		.filter(|state| state.player != Player::Failed)
	else {
		return;
	};
	let now = now_ms();
	// The player's timer doesn't go by this clock.
	let late = event == "ended" || now == 0 || now >= until;
	let after = match event {
		// It was too late to show anything.
		_ if late && before.player == Player::Loading => Inspection::GONE,
		_ if late => Inspection::default(),
		"viewed" => Inspection::seen(until).with(Player::Playing),
		"play" => before.with(Player::AwaitingPlay),
		"closed" => before.with(Player::Closed),
		_ => before.failed(),
	};
	inspection.set(after);
	if after.permits(Some(until), now) && !before.permits(Some(until), now) {
		Executor::spawn_local(expire(inspection, until));
	}
}

/// Ends what a look allows when the link runs out, even if nobody touches the
/// screen and the player is closed. Another press opens it with a new link.
async fn expire(inspection: RwSignal<Inspection>, until: u64) {
	let left = Duration::from_millis(until.saturating_sub(now_ms()));
	// A rejected timer must also close access.
	let _ = leptoskit::query::try_sleep(left).await;
	let Some(state) = inspection
		.try_get_untracked()
		.filter(|state| state.seen_until == Some(until))
	else {
		return;
	};
	inspection.set(Inspection::default().with(match state.player {
		// They pressed the button just now.
		Player::Loading => Player::Loading,
		_ => Player::Closed,
	}));
}

/// The element in which a browser plays the recording. Another link gets another
/// one, which closes a player that still has the old link.
fn player_id(id: &str, until: u64) -> String {
	format!("proof-{id}-{until}")
}

/// One private recording, whose link works `until` then, and the button that
/// opens it as the `newest` answer gives it. Nothing is loaded before that, and
/// the link is never printed.
pub(crate) fn media_view(
	(id, kind): (&str, ProofKind),
	until: Option<u64>,
	label: &'static str,
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	newest: impl AsyncFn(String) -> Option<Recording> + Clone + Send + Sync + 'static,
	reload: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(id);
	let mut view = View().class(theme::STACK);
	let mobile = crate::host::MOBILE_VIEWER;
	if (mobile || cfg!(any(test, all(feature = "web", target_arch = "wasm32"))))
		&& let Some(until) = until
	{
		let host = player_id(id, until);
		let id = id.to_owned();
		let is = move |player| {
			inspection
				.try_get()
				.is_some_and(|state| state.player == player)
		};
		let presses = remember("proof.presses", || 0_u32);
		let open = move || {
			if mounted.try_get_untracked() != Some(true) || !is(Player::Closed) {
				return;
			}
			let (id, newest) = (id.clone(), newest.clone());
			presses.update(|count| *count += 1);
			let press = presses.get_untracked();
			inspection.update(|state| *state = state.with(Player::Loading));
			Executor::spawn_local(async move {
				let recording = newest(id).await;
				// They can have left since, or pressed the button of another one.
				let waits = mounted.try_get_untracked() == Some(true)
					&& presses.try_get_untracked() == Some(press);
				match recording.filter(|_| waits) {
					Some(recording) => {
						let current = recording.inspection;
						current.update(|state| *state = state.with(Player::Loading));
						open_media(recording, kind, label, mounted);
					}
					None => finish_inspection(inspection, mounted, Ok(false), until, now_ms()),
				}
			});
		};
		view = view
			.child(chrome::Muted(l10n.review_media_expires()))
			.child(Show(
				move || !mobile && !is(Player::Failed),
				move || View().id(host.clone()),
			))
			.child(Show(
				move || is(Player::Closed),
				move || {
					chrome::Quiet::builder()
						.label(l10n.me_link_review())
						.on_press(open.clone())
						.seed(seed + 5)
						.build()
				},
			))
			.child(Show(
				move || is(Player::Loading),
				move || chrome::Loading(l10n.review_media_loading()),
			))
			.child(Show(
				move || is(Player::Failed),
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
fn open_media(recording: Recording, kind: ProofKind, _: &str, mounted: RwSignal<bool>) {
	let Recording {
		url,
		until,
		inspection,
		..
	} = recording;
	Executor::spawn_local(async move {
		if mounted.try_get_untracked() != Some(true)
			|| inspection
				.try_get_untracked()
				.is_none_or(|state| state.player != Player::Loading)
		{
			return;
		}
		let worked = now_ms() < until;
		let result = match crate::host::inspect_review_media(&url, kind, until).await {
			// A viewer that's open when the link ends closes, and calls that a
			// failure. Its timer doesn't go by this clock.
			Err(_) if worked && now_ms() + 1_000 >= until => Ok(false),
			result => result,
		};
		drop(url);
		finish_inspection(inspection, mounted, result, until, now_ms());
		if inspection
			.try_get_untracked()
			.is_some_and(|state| state.permits(Some(until), now_ms()))
		{
			expire(inspection, until).await;
		}
	});
}

// In the browser keep the player in its own shadow tree so a LeptosKit
// redraw never replaces its controls.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn open_media(recording: Recording, kind: ProofKind, label: &str, _: RwSignal<bool>) {
	use wasm_bindgen::prelude::*;
	let Recording {
		id,
		url,
		until,
		inspection,
	} = recording;
	let Some(tag) = media_tag(kind) else {
		inspection.set(Inspection::GONE);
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
    const timer = setTimeout(() => stop("ended"), lifetime);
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

	let notify =
		Closure::<dyn Fn(String)>::new(move |event: String| heard(inspection, &event, until));
	let lifetime = u32::try_from(until.saturating_sub(now_ms()).min(300_000)).unwrap_or_default();
	let host = player_id(&id, until);
	if inspect_proof(&host, &url, tag, label, lifetime, notify.into_js_value()).is_err() {
		inspection.set(Inspection::GONE);
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use std::cell::Cell;

	use leptoskit::query::sleep;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::host::viewer::close_before_the_end;
	use crate::host::viewer::opened;
	use crate::partner_test::ButtonState;
	use crate::partner_test::Visit;
	use crate::partner_test::button;
	use crate::test_runtime::advance;
	use crate::test_runtime::set_clock;
	use crate::test_runtime::settle;

	const NOW: i64 = 1_767_225_600_000;
	const REVIEW: &str = "Review proof";
	const LOADING: &str = "Loading proof…";
	const UNAVAILABLE: &str = "This proof can't play here. Reload to get a fresh link.";

	/// What this thread's server says when a page asks for its recordings.
	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	enum Server {
		Links,
		/// The originals were deleted.
		NoLinks,
		/// Somebody else decided about the first one.
		OnlySecond,
		/// They may not see any of it now.
		Refused,
		Offline,
	}

	thread_local! {
		static SERVER: Cell<Server> = const { Cell::new(Server::Links) };
		static READS: Cell<usize> = const { Cell::new(0) };
	}

	/// The id, link and deadline of a recording.
	pub(crate) type Link = (&'static str, Option<String>, Option<i64>);

	fn url(id: &str, read: usize) -> String {
		format!("https://example.invalid/{id}?versionId=private-version&read={read}")
	}

	/// What the server says now about the recordings "first" and "second".
	pub(crate) fn links() -> Vec<Link> {
		let until = now_ms() + LINKS_WORK.as_millis() as u64;
		["first", "second"]
			.map(|id| (id, Some(url(id, READS.get())), Some(until as i64)))
			.into()
	}

	/// The server behind `scope`. It makes the links at once, but its `answer` takes
	/// a second to arrive.
	pub(crate) fn server<K: QueryKey, A: QueryData>(
		scope: &QueryScope<K, Option<A>, FnError>,
		answer: fn(Vec<Link>) -> A,
	) -> QueryScope<K, Option<A>, FnError> {
		QueryScope::new(move |_: K| async move {
			READS.set(READS.get() + 1);
			let mut links = links();
			sleep(Duration::from_secs(1)).await;
			match SERVER.get() {
				Server::Links => {}
				Server::NoLinks => {
					for (_, url, until) in &mut links {
						(*url, *until) = (None, None);
					}
				}
				Server::OnlySecond => drop(links.remove(0)),
				Server::Refused => return said(Err(FnError::Server("notFound".into()))),
				Server::Offline => return said(Err(FnError::Network("offline".into()))),
			}
			said(Ok(answer(links)))
		})
		.with_name(scope.name())
		.with_options(scope.options().clone())
	}

	/// Opens a page about the recordings "first" and "second".
	type Open = fn() -> Visit;
	/// The recordings that the page knows about.
	type Known = fn(&QueryClient) -> Vec<Recording>;

	const PAGES: [(Open, Known); 2] = [
		(
			crate::appeal_proof::tests::open_with_two,
			crate::appeal_proof::tests::known,
		),
		(
			crate::routes::reviews::tests::open_with_two,
			crate::routes::reviews::tests::known,
		),
	];

	/// Opens the page, and lets this many seconds pass without drawing it again.
	fn open_and_wait(open: Open, seconds: u64) -> Visit {
		set_clock(NOW);
		SERVER.set(Server::Links);
		READS.set(0);
		let page = open();
		assert_eq!(page.state(REVIEW).len(), 2, "{}", page.ui.tree());
		advance(Duration::from_secs(seconds));
		page
	}

	/// Presses the button that opens the recording in this row.
	fn press(page: &mut Visit, row: usize) {
		page.press(REVIEW, row);
		settle();
	}

	/// Lets this many seconds pass, and draws what they changed.
	fn wait(page: &mut Visit, seconds: u64) {
		advance(Duration::from_secs(seconds));
		page.ui.pump();
	}

	/// What the page says when it has no proof to show.
	const MISSING: [&str; 2] = ["We couldn't load the proof", "We couldn't load the queue"];

	fn failures(page: &Visit) -> usize {
		MISSING.iter().map(|title| page.shows(title)).sum()
	}

	/// Presses the button right under that. Other lists can have one too.
	fn try_again(page: &mut Visit) {
		let top = |finder: &Finder| {
			let found = page.ui.find_all(finder);
			found.iter().map(|one| one.frame.y).collect::<Vec<_>>()
		};
		let title = MISSING.iter().flat_map(|title| top(&Finder::text(*title)));
		let title = title.last().unwrap();
		let above = |y: &f32| *y < title;
		let row = top(&button("Try again")).into_iter().filter(above).count();
		page.press("Try again", row);
		settle();
	}

	/// Which recordings they have looked at.
	fn looks(page: &Visit, known: Known) -> Vec<bool> {
		let counts = |recording: Recording| {
			let seen = recording.inspection.get_untracked();
			seen.permits(Some(recording.until), now_ms())
		};
		known(&page.client).into_iter().map(counts).collect()
	}

	#[test]
	fn one_press_opens_a_recording_with_a_link_that_is_new_enough() {
		for (open, known) in PAGES {
			for (seconds, reads) in [(0, 0), (29, 0), (30, 1), (240, 1), (295, 1), (301, 1)] {
				let mut page = open_and_wait(open, seconds);
				press(&mut page, 0);
				if reads > 0 {
					assert_eq!(opened(), [""; 0], "{seconds} s");
					assert_eq!(page.shows(LOADING), 1, "{seconds} s: {}", page.ui.tree());
					assert_eq!(page.state(REVIEW).len(), 1, "{seconds} s");
					assert_eq!(page.shows(UNAVAILABLE), 0, "{seconds} s");
				}
				wait(&mut page, 1);
				assert_eq!(opened(), [url("first", reads)], "{seconds} s");
				assert_eq!(READS.get(), reads, "{seconds} s");
				assert_eq!(looks(&page, known), [true, false], "{seconds} s");
				assert_eq!(page.state(REVIEW).len(), 2, "{seconds} s");
				let said = page.ui.tree() + &page.ui.semantics();
				assert!(!said.contains("private-version"), "{said}");
			}
		}
	}

	#[test]
	fn a_second_press_while_it_is_read_starts_nothing() {
		for (open, _) in PAGES {
			let mut page = open_and_wait(open, 60);
			let spot = page.spot(REVIEW, 0);
			page.press_at(spot, 2);
			page.press_at(spot, 1);
			wait(&mut page, 1);
			assert_eq!(opened(), [url("first", 1)]);
			assert_eq!(READS.get(), 1);
		}
	}

	#[test]
	fn only_the_recording_that_was_pressed_last_opens() {
		for (open, known) in PAGES {
			for (server, seconds, reads, link) in
				[(Server::Links, 1, 1, 1), (Server::Offline, 11, 4, 0)]
			{
				let mut page = open_and_wait(open, 60);
				SERVER.set(server);
				press(&mut page, 0);
				press(&mut page, 0);
				assert_eq!(page.shows(LOADING), 2, "{server:?}");
				wait(&mut page, seconds);
				assert_eq!(opened(), [url("second", link)], "{server:?}");
				assert_eq!(READS.get(), reads, "{server:?}");
				assert_eq!(page.state(REVIEW).len(), 2, "{server:?}");
				assert_eq!(looks(&page, known), [false, true], "{server:?}");
			}
		}
	}

	#[test]
	fn a_look_still_counts_after_another_recording_was_opened() {
		for (open, known) in PAGES {
			let mut page = open_and_wait(open, 0);
			press(&mut page, 0);
			wait(&mut page, 240);
			press(&mut page, 1);
			wait(&mut page, 1);
			assert_eq!(opened(), ["first", "second"].map(|id| url(id, 0)));
			assert_eq!(READS.get(), 0);
			assert_eq!(looks(&page, known), [true, true]);

			// From now on any draw reads it again, so that look is over either way.
			wait(&mut page, 50);
			press(&mut page, 1);
			wait(&mut page, 1);
			assert_eq!(opened(), [url("second", 1)]);
			assert_eq!(looks(&page, known), [false, true]);
		}
	}

	#[test]
	fn without_the_server_the_old_link_opens_it_while_it_works() {
		for (open, known) in PAGES {
			for (seconds, plays) in [(60, true), (295, false), (301, false)] {
				let mut page = open_and_wait(open, seconds);
				SERVER.set(Server::Offline);
				press(&mut page, 0);
				// Four tries, with seven seconds between them.
				wait(&mut page, 10);
				assert_eq!(opened(), [""; 0], "{seconds} s");
				assert_eq!(page.shows(LOADING), 1, "{seconds} s");
				wait(&mut page, 1);
				let old = plays.then(|| url("first", 0));
				assert_eq!(opened(), Vec::from_iter(old), "{seconds} s");
				assert_eq!(READS.get(), 4, "{seconds} s");
				assert_eq!(looks(&page, known), [plays, false], "{seconds} s");
				let shown = [UNAVAILABLE, LOADING].map(|words| page.shows(words));
				assert_eq!(shown, [usize::from(!plays), 0], "{seconds} s");
				assert_eq!(page.state("Reload proof").len(), 2, "{seconds} s");
				// What's there is still of use, so only the player says it.
				for title in ["We couldn't load the proof", "We couldn't load the queue"] {
					assert_eq!(page.shows(title), 0, "{seconds} s: {title}");
				}
			}
		}
	}

	#[test]
	fn a_recording_that_is_gone_by_now_does_not_open() {
		for (open, _) in PAGES {
			for (server, unavailable, buttons) in
				[(Server::NoLinks, 2, 0), (Server::OnlySecond, 0, 1)]
			{
				let mut page = open_and_wait(open, 60);
				SERVER.set(server);
				press(&mut page, 0);
				wait(&mut page, 1);
				assert_eq!(opened(), [""; 0], "{server:?}");
				let shown = [UNAVAILABLE, LOADING].map(|words| page.shows(words));
				assert_eq!(shown, [unavailable, 0], "{server:?}");
				assert_eq!(page.state(REVIEW).len(), buttons, "{server:?}");
			}
		}
	}

	#[test]
	fn what_the_server_refuses_by_now_is_taken_away() {
		for (open, known) in PAGES {
			// By the press, or by a draw once the links ended.
			for seconds in [60, 300] {
				let mut page = open_and_wait(open, seconds);
				SERVER.set(Server::Refused);
				if seconds == 60 {
					press(&mut page, 0);
				} else {
					page.ui.pump();
				}
				wait(&mut page, 1);
				assert_eq!(READS.get(), 1, "{seconds} s");
				assert_eq!(opened(), [""; 0], "{seconds} s");
				let is_refused = |page: &Visit| {
					assert_eq!(failures(page), 1, "{}", page.ui.tree());
					let gone = [REVIEW, LOADING, UNAVAILABLE].map(|words| page.shows(words));
					assert_eq!(gone, [0; 3], "{seconds} s: {}", page.ui.tree());
				};
				is_refused(&page);

				// A draw much later asks again, and hears nothing.
				SERVER.set(Server::Offline);
				advance(LINKS_FRESH);
				page.ui.pump();
				is_refused(&page);
				for _ in 0..12 {
					wait(&mut page, 1);
					is_refused(&page);
				}
				assert!(READS.get() > 1, "{seconds} s");

				SERVER.set(Server::Links);
				try_again(&mut page);
				wait(&mut page, 1);
				assert_eq!(page.state(REVIEW).len(), 2, "{}", page.ui.tree());
				assert_eq!(looks(&page, known), [false, false], "{seconds} s");
			}
		}
	}

	#[test]
	fn proof_that_was_never_read_is_missing_only_once_the_server_was_asked() {
		for (open, _) in PAGES {
			let mut page = open_and_wait(open, 60);
			SERVER.set(Server::Refused);
			press(&mut page, 0);
			wait(&mut page, 1);
			SERVER.set(Server::Offline);
			try_again(&mut page);
			assert_eq!(failures(&page), 0, "{}", page.ui.tree());
			for _ in 0..12 {
				wait(&mut page, 1);
			}
			assert_eq!(failures(&page), 1, "{}", page.ui.tree());
		}
	}

	#[test]
	fn an_appeal_whose_proof_is_refused_by_now_cannot_be_decided() {
		const LOOK: &str = "You can decide once you've looked at the proof and said why, in a \
		                    sentence. They'll read your answer.";
		let (open, _) = PAGES[0];
		let mut page = open_and_wait(open, 0);
		page.write("Your answer", 0, "I looked again.");
		assert_eq!(page.shows(LOOK), 1, "{}", page.ui.tree());
		for row in [0, 1] {
			press(&mut page, row);
			page.ui.pump();
		}
		assert_eq!(page.state("Reject"), [ButtonState::Ready]);

		// Both looks still count, but this draw reads the proof again.
		advance(Duration::from_secs(295));
		SERVER.set(Server::Refused);
		page.ui.pump();
		wait(&mut page, 1);
		assert_eq!(page.state("Reject"), [ButtonState::Disabled]);
		assert_eq!(page.shows(LOOK), 0, "{}", page.ui.tree());
	}

	#[test]
	fn a_viewer_that_the_end_of_the_link_closes_did_not_fail() {
		for (open, known) in PAGES {
			for (early, unavailable) in [(0, 0), (200, 0), (60_000, 1)] {
				let mut page = open_and_wait(open, 0);
				close_before_the_end(Duration::from_millis(early));
				press(&mut page, 0);
				advance(
					LINKS_WORK
						.checked_sub(Duration::from_millis(early))
						.unwrap(),
				);
				let first = known(&page.client).remove(0).inspection.get_untracked();
				let after = if unavailable == 0 {
					Inspection::default()
				} else {
					Inspection::GONE
				};
				assert_eq!(first, after, "{early} ms early");
				assert_eq!(opened(), [url("first", 0)], "{early} ms early");
				assert_eq!(READS.get(), 0, "{early} ms early");
			}
		}
	}

	#[test]
	fn a_draw_once_the_links_ended_reads_it_again() {
		for (open, _) in PAGES {
			let mut page = open_and_wait(open, 60);
			press(&mut page, 0);
			// The answer takes one of the five minutes' seconds to arrive.
			wait(&mut page, 1);
			advance(LINKS_WORK.checked_sub(Duration::from_secs(1)).unwrap());
			assert_eq!(READS.get(), 1);
			page.ui.pump();
			wait(&mut page, 1);
			assert_eq!(READS.get(), 2);
			assert_eq!(page.shows(UNAVAILABLE), 0);
			assert_eq!(page.state(REVIEW).len(), 2);
		}
	}

	/// Opens the page and looks at the first recording in a browser's player, which
	/// ends the look by itself.
	fn open_and_look(open: Open, known: Known) -> Visit {
		let mut page = open_and_wait(open, 0);
		press(&mut page, 0);
		assert_eq!(opened(), [url("first", 0)]);
		let recording = known(&page.client).remove(0);
		recording.inspection.set(Player::Loading.into());
		for event in ["play", "viewed", "closed"] {
			heard(recording.inspection, event, recording.until);
		}
		page.ui.pump();
		assert_eq!(looks(&page, known), [true, false]);
		page
	}

	#[test]
	fn one_press_opens_a_recording_again_once_a_look_is_over() {
		for (open, known) in PAGES {
			let mut page = open_and_look(open, known);
			wait(&mut page, 300);
			assert_eq!(looks(&page, known), [false, false]);
			assert_eq!(page.shows(UNAVAILABLE), 0, "{}", page.ui.tree());
			press(&mut page, 0);
			wait(&mut page, 1);
			assert_eq!(opened(), [url("first", 1)]);
			assert_eq!(READS.get(), 1);
			assert_eq!(looks(&page, known), [true, false]);
		}
	}

	#[test]
	fn a_look_that_ends_while_it_is_read_again_changes_nothing() {
		for (open, known) in PAGES {
			let mut page = open_and_look(open, known);
			advance(Duration::from_millis(299_500));
			press(&mut page, 0);
			advance(Duration::from_millis(600));
			page.ui.pump();
			assert_eq!(page.shows(LOADING), 1, "{}", page.ui.tree());
			assert_eq!(page.state(REVIEW).len(), 1);
			wait(&mut page, 1);
			assert_eq!(opened(), [url("first", 1)]);
			assert_eq!(looks(&page, known), [true, false]);
		}
	}

	#[test]
	fn whoever_leaves_while_it_is_read_opens_nothing() {
		for (open, known) in PAGES {
			for server in [Server::Links, Server::Offline] {
				let mut page = open_and_wait(open, 60);
				SERVER.set(server);
				press(&mut page, 0);
				let pressed = known(&page.client).remove(0).inspection;
				assert_eq!(pressed.get_untracked(), Player::Loading.into());
				page.leave();
				wait(&mut page, 11);
				assert_eq!(opened(), [""; 0], "{server:?}");
				let state = pressed.try_get_untracked();
				assert_ne!(state, Some(Player::Loading.into()), "{server:?}");
				page.enter();
				assert_eq!(page.state(REVIEW).len(), 2, "{server:?}");
			}
		}
	}

	#[test]
	fn reloading_while_it_is_read_opens_nothing() {
		for (open, _) in PAGES {
			let mut page = open_and_wait(open, 60);
			press(&mut page, 0);
			page.press("Reload proof", 0);
			wait(&mut page, 1);
			assert_eq!(opened(), [""; 0]);
			assert_eq!(page.state(REVIEW).len(), 2, "{}", page.ui.tree());
		}
	}

	#[test]
	fn a_recording_that_was_looked_at_can_be_opened_again() {
		crate::test_runtime::set_clock(50);
		let seen = Inspection::seen(100);
		Owner::new().with(|| {
			for (before, event, after) in [
				// A look counts, whatever its player does after that.
				(seen.with(Player::Playing), "closed", seen),
				(
					seen.with(Player::Loading),
					"play",
					seen.with(Player::AwaitingPlay),
				),
				(seen.with(Player::AwaitingPlay), "closed", seen),
				(
					seen.with(Player::Loading),
					"failed",
					seen.with(Player::Failed),
				),
				// Nobody saw all of one that broke while it played.
				(seen.with(Player::Playing), "failed", Inspection::GONE),
				// Without a look, closing or failing gives none.
				(Player::AwaitingPlay.into(), "closed", Inspection::default()),
				(Player::Loading.into(), "failed", Inspection::GONE),
				// What an earlier player says after it failed is too late.
				(Inspection::GONE, "viewed", Inspection::GONE),
			] {
				let inspection = RwSignal::new(before);
				heard(inspection, event, 100);
				assert_eq!(inspection.get_untracked(), after, "{before:?} {event}");
			}
			// Nothing a player says counts once the link has run out. Another press
			// opens it with a new one, unless this one was too late already.
			for event in ["viewed", "play", "closed", "failed"] {
				for (player, after) in [
					(Player::Playing, Inspection::default()),
					(Player::AwaitingPlay, Inspection::default()),
					(Player::Loading, Inspection::GONE),
				] {
					let inspection = RwSignal::new(seen.with(player));
					heard(inspection, event, 50);
					assert_eq!(inspection.get_untracked(), after, "{player:?} {event}");
				}
			}
			// The player's own timer ends it too, even if this clock runs behind it.
			for (player, after) in [
				(Player::Playing, Inspection::default()),
				(Player::AwaitingPlay, Inspection::default()),
				(Player::Loading, Inspection::GONE),
			] {
				let inspection = RwSignal::new(seen.with(player));
				heard(inspection, "ended", 100);
				assert_eq!(inspection.get_untracked(), after, "{player:?}");
			}
		});
	}
}
