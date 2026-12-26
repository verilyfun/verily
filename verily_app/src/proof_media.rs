//! Looking at someone's private recording: the reviewers' queue and whoever
//! decides an appeal open it the same way.

use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Update;
use leptoskit::prelude::View;
use leptoskit::query::now_ms;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ProofKind;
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
	/// The link ran out, or the server no longer gives the recording.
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
		_ if now == 0 || now >= until => Inspection::GONE,
		Ok(true) => Inspection::seen(until),
		Ok(false) => before.with(Player::Closed),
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
	let after = match event {
		_ if now == 0 || now >= until => Inspection::GONE,
		"viewed" => Inspection::seen(until).with(Player::Playing),
		"play" => before.with(Player::AwaitingPlay),
		"closed" => before.with(Player::Closed),
		_ => before.failed(),
	};
	inspection.set(after);
	if after.permits(Some(until), now) && !before.permits(Some(until), now) {
		leptoskit::reactive::Executor::spawn_local(expire(inspection, until));
	}
}

/// Ends what a look allows when the link runs out, even if nobody touches the
/// screen and the player is closed.
async fn expire(inspection: RwSignal<Inspection>, until: u64) {
	let left = std::time::Duration::from_millis(until.saturating_sub(now_ms()));
	// A rejected timer must also close access.
	let _ = leptoskit::query::try_sleep(left).await;
	if inspection
		.try_get_untracked()
		.is_some_and(|state| state.seen_until == Some(until))
	{
		inspection.set(Inspection::GONE);
	}
}

/// One private recording and the button that opens it. Nothing is loaded
/// before that, and the link is never printed.
pub(crate) fn media_view(
	(id, kind): (&str, ProofKind),
	link: Option<(&str, u64)>,
	label: &'static str,
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	reload: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(id);
	let mut view = View().class(theme::STACK);
	let mobile = crate::host::MOBILE_VIEWER;
	let now = now_ms();
	if (mobile || cfg!(all(feature = "web", target_arch = "wasm32")))
		&& let Some((url, until)) = link.filter(|(_, until)| now > 0 && *until > now)
	{
		let host = format!("proof-{id}-{until}");
		let url = url.to_owned();
		let is = move |player| {
			inspection
				.try_get()
				.is_some_and(|state| state.player == player)
		};
		view = view
			.child(chrome::Muted(l10n.review_media_expires()))
			.child(Show(move || !mobile && !is(Player::Failed), {
				let host = host.clone();
				move || View().id(host.clone())
			}))
			.child(Show(
				move || is(Player::Closed),
				move || {
					let host = host.clone();
					let url = url.clone();
					chrome::Quiet::builder()
						.label(l10n.me_link_review())
						.on_press(move || {
							if mounted.try_get_untracked() == Some(true) && is(Player::Closed) {
								inspection.update(|state| *state = state.with(Player::Loading));
								open_media(&host, &url, kind, label, until, inspection, mounted);
							}
						})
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
			|| inspection
				.try_get_untracked()
				.is_none_or(|state| state.player != Player::Loading)
		{
			return;
		}
		let result = crate::host::inspect_review_media(&url, kind, until).await;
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

	let notify =
		Closure::<dyn Fn(String)>::new(move |event: String| heard(inspection, &event, until));
	let lifetime = u32::try_from(until.saturating_sub(now_ms()).min(300_000)).unwrap_or_default();
	if inspect_proof(host, url, tag, label, lifetime, notify.into_js_value()).is_err() {
		inspection.set(Inspection::GONE);
	}
}

#[cfg(test)]
mod tests {
	use leptoskit::reactive::Owner;

	use super::*;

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
			// Nothing a player says counts once the link has run out.
			for event in ["viewed", "play", "closed", "failed"] {
				let inspection = RwSignal::new(seen.with(Player::Playing));
				heard(inspection, event, 50);
				assert_eq!(inspection.get_untracked(), Inspection::GONE, "{event}");
			}
		});
	}
}
