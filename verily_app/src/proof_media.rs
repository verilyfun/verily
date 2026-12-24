//! Looking at someone's private recording: the reviewers' queue and whoever
//! decides an appeal open it the same way.

use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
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

/// How far the person got with looking at one recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inspection {
	Idle,
	Loading,
	/// Only a browser waits for the person to press play.
	#[cfg_attr(
		not(all(feature = "web", target_arch = "wasm32")),
		allow(dead_code, reason = "phones open their own player")
	)]
	AwaitingPlay,
	Viewed(u64),
	Failed,
}

impl Inspection {
	/// Whether they have looked at it through a link that still works.
	pub fn permits(self, expiry: Option<u64>, now: u64) -> bool {
		matches!(self, Self::Viewed(until) if Some(until) == expiry && now > 0 && now < until)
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
