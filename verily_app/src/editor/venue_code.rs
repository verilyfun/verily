//! A creator's single-use venue code. Only the server issues and redeems it.

use std::time::Duration;

use leptoskit::auth::client::qr_code;
use leptoskit::native::{Live, Paint, PathData, Role, VectorPath, ViewBox};
use leptoskit::prelude::{Element, Fragment, Get, GetUntracked, Set, Vector, View, remember_keyed};
use leptoskit::query::{MutationHandle, now_ms, try_sleep};
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use verily_ink::{CHALK, CHALK_INK, tone_class};

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::{ProofKind, QrChallengeView};
use crate::ops::CreateQrChallenge;
use crate::state::mutation;
use crate::theme;

type Issuer = MutationHandle<CreateQrChallenge, QrChallengeView, FnError>;

pub(super) fn card(
	action_id: Option<String>,
	proofs: &[ProofKind],
	title: &str,
) -> Option<Element> {
	let action_id =
		action_id.filter(|id| !id.is_empty() && proofs.contains(&ProofKind::VenueCode))?;
	let l10n = use_l10n();
	// The new-action editor can save different actions over its lifetime. A late
	// reply must stay with the action that requested it, even across rebuilds.
	let issuer = mutation(
		&format!("venue.{action_id}"),
		mutation_scope::<CreateQrChallenge>(),
	);
	let pending = issuer.is_pending();
	let content = if pending {
		Some(chrome::Loading(l10n.venue_code_refreshing()).aria_live(Live::Polite))
	} else if issuer.is_error() {
		Some(chrome::Body(l10n.venue_code_failed()).aria_live(Live::Polite))
	} else {
		issuer
			.data()
			.map(|challenge| display(issuer, &action_id, title, challenge))
	};
	Some(chrome::Card(
		227,
		Fragment::new()
			.with(chrome::Title(l10n.venue_code_title()))
			.with(chrome::Muted(l10n.venue_code_body()))
			.with(content)
			.with(
				chrome::Quiet::builder()
					.label(if issuer.is_idle() {
						l10n.hub_venue_code()
					} else {
						l10n.venue_code_new()
					})
					.disabled(pending)
					.on_press(move || {
						if !issuer.is_pending() {
							issuer.mutate(CreateQrChallenge {
								action_id: action_id.clone(),
								ttl_seconds: Some(300),
							});
						}
					})
					.seed(229)
					.build(),
			),
	))
}

fn display(issuer: Issuer, action_id: &str, title: &str, challenge: QrChallengeView) -> Element {
	let l10n = use_l10n();
	let remaining = seconds_left(challenge.expires_at_unix, now_ms());
	// A response already expired on arrival must not start a retry loop.
	if remaining == 0 || challenge.code.is_empty() {
		return chrome::Body(l10n.venue_code_failed());
	}

	// Unlike session state, these signals are disposed when this code leaves
	// the screen. Only the bound countdown text changes on each tick.
	let key = (action_id, &challenge.code);
	let seconds = remember_keyed(&key, || 0);
	let failed = remember_keyed(&key, || false);
	if failed.get() {
		return chrome::Body(l10n.venue_code_failed());
	}
	if seconds.get_untracked() == 0 {
		seconds.set(remaining);
		let shown = challenge.clone();
		Executor::spawn_local(async move {
			loop {
				let until_next_second = 1000 - now_ms() % 1000;
				let waited = try_sleep(Duration::from_millis(until_next_second)).await;
				if seconds.try_get_untracked().is_none() {
					return;
				}
				if waited.is_err() {
					failed.set(true);
					return;
				}
				let Some(left) = tick(issuer, &shown, now_ms()) else {
					return;
				};
				seconds.set(left);
			}
		});
	}

	View()
		.class("flex flex-col items-center gap-3")
		.children(drawing(&challenge.code, l10n.venue_code_image_label(title)))
		.child(chrome::Body(challenge.code).class("font-mono max-w-full text-center"))
		.child(
			Element::text_from(move || l10n.venue_code_changes_in(&countdown(seconds.get())))
				.class(format!("{} {}", theme::TITLE, theme::ink())),
		)
}

// A manual replacement can win the race with a timer. Only renew the
// challenge still on display, never a pending or failed request.
fn tick(issuer: Issuer, shown: &QrChallengeView, now: u64) -> Option<u64> {
	if issuer.data().as_ref() != Some(shown) {
		return None;
	}
	let left = seconds_left(shown.expires_at_unix, now);
	if left == 0 {
		issuer.mutate(issuer.variables()?);
		return None;
	}
	Some(left)
}

fn seconds_left(expires_at_unix: i64, now: u64) -> u64 {
	// Expiry is a whole Unix second. Flooring the current time rounds the
	// remaining interval up, so the last fraction still reads 0:01.
	u64::try_from(expires_at_unix)
		.unwrap_or_default()
		.saturating_sub(now / 1000)
}

fn countdown(seconds: u64) -> String {
	format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Draws `payload` as a QR code on white, with its quiet zone.
pub(crate) fn drawing(payload: &str, label: String) -> Option<Element> {
	let code = qr_code(payload)?;
	// side(), unlike size(), includes four blank modules on every edge.
	let side = f32::from(u16::try_from(code.side()).ok()?);
	let view_box = ViewBox::new(0.0, 0.0, side, side).ok()?;
	let modules = PathData::parse(&code.path()).ok()?;
	Some(
		Vector(view_box)
			.class("w-64 h-64 max-w-full")
			.class(tone_class("bg", CHALK))
			.class(tone_class("text", CHALK_INK))
			.role(Role::Img)
			.accessibility_label(label)
			.path(VectorPath::new(modules).fill(Paint::CurrentColor)),
	)
}

#[cfg(test)]
mod tests {
	use leptoskit::native::StyleContext;
	use leptoskit::query::MutationScope;
	use leptoskit::reactive::Owner;
	use leptoskit::remember::ScreenState;

	use super::*;
	use crate::test_runtime;

	const CODE: &str = "vqr_aB9-T_f2AZh6cs-xNgp9UVa2";
	const VENUE: &[ProofKind] = &[ProofKind::VenueCode];

	#[test]
	fn vector_encodes_only_the_issued_bytes_with_the_whole_quiet_zone() {
		let label = "Venue code for the market";
		let image = drawing(CODE, label.into()).unwrap();
		assert_eq!(image.props.aria().role, Some(Role::Img));
		assert_eq!(image.props.accessible_name(), Some(label));
		let paper = View()
			.class(theme::paper())
			.class(theme::ink())
			.resolved(&StyleContext::default());
		for dark in [false, true] {
			let resolved = image.resolved(&StyleContext {
				dark,
				..Default::default()
			});
			assert_eq!(resolved.props.background, paper.props.background);
			assert_eq!(resolved.props.color, paper.props.color);
		}
		let drawing = image.props.drawing.as_ref().unwrap();
		let encoded = qr_code(CODE).unwrap();
		let side = f32::from(u16::try_from(encoded.size() + 8).unwrap());
		assert_eq!(
			drawing.view_box(),
			ViewBox::new(0.0, 0.0, side, side).unwrap()
		);
		assert_eq!(drawing.paths().len(), 1);
		assert_eq!(
			drawing.paths()[0].data(),
			&PathData::parse(&encoded.path()).unwrap()
		);
		assert_eq!(drawing.paths()[0].fill_paint(), Some(Paint::CurrentColor));
	}

	fn contains(element: &Element, name: &str) -> bool {
		element.props.accessible_name() == Some(name)
			|| element.children.iter().any(|child| contains(child, name))
	}

	fn request() -> CreateQrChallenge {
		CreateQrChallenge {
			action_id: "market".into(),
			ttl_seconds: Some(300),
		}
	}

	#[test]
	fn a_late_answer_only_appears_on_its_saved_venue_action() {
		test_runtime::install();
		Owner::new().with(|| {
			crate::Shared::new().provide();
			let state = ScreenState::new();
			state.provide();
			let show = |id: &str| state.build(|| card(Some(id.into()), VENUE, "Market").unwrap());
			let issuer: Issuer = mutation(
				"venue.market",
				MutationScope::new(|_| async {
					Ok(QrChallengeView {
						code: CODE.into(),
						expires_at_unix: i64::MAX,
					})
				}),
			);
			assert!(card(None, VENUE, "Market").is_none());
			assert!(card(Some("market".into()), &[ProofKind::Photo], "Market").is_none());
			issuer.mutate(request());
			assert!(contains(&show("market"), "Getting a fresh code…"));
			assert!(!contains(&show("other"), CODE));
			test_runtime::settle();
			assert!(!contains(&show("other"), CODE));
			let market = show("market");
			assert!(contains(&market, CODE));
			assert!(contains(&market, "Venue code for Market"));
			assert!(contains(&market, "Show a new code"));
		});
	}

	#[test]
	fn expiry_renews_once_and_stale_ticks_cannot_replace_a_newer_code() {
		test_runtime::install();
		Owner::new().with(|| {
			crate::Shared::new().provide();
			let issuer: Issuer = mutation(
				"venue.market",
				MutationScope::new(|_| async {
					Ok(QrChallengeView {
						code: CODE.into(),
						expires_at_unix: 300,
					})
				}),
			);
			issuer.mutate(request());
			test_runtime::settle();
			let shown = issuer.data().unwrap();
			assert_eq!(countdown(tick(issuer, &shown, 27_999).unwrap()), "4:33");
			assert_eq!(countdown(tick(issuer, &shown, 299_999).unwrap()), "0:01");
			let stale = QrChallengeView {
				code: "old".into(),
				..shown.clone()
			};
			assert_eq!(tick(issuer, &stale, 300_000), None);
			assert!(issuer.is_success());
			assert_eq!(tick(issuer, &shown, 300_000), None);
			assert!(issuer.is_pending());
			assert_eq!(issuer.variables().unwrap().action_id, "market");
			assert_eq!(tick(issuer, &shown, 300_001), None);
			test_runtime::settle();
			let expired = card(Some("market".into()), VENUE, "Market").unwrap();
			assert!(!contains(&expired, CODE));
			assert!(contains(&expired, "We couldn't get a venue code."));
			assert!(issuer.is_success(), "no automatic retry on expired arrival");
		});
	}

	#[test]
	fn an_unencodable_payload_still_has_its_text_fallback() {
		test_runtime::install();
		Owner::new().with(|| {
			crate::Shared::new().provide();
			let issuer: Issuer = mutation("venue.market", mutation_scope::<CreateQrChallenge>());
			let code = "x".repeat(4096);
			let shown = QrChallengeView {
				code: code.clone(),
				expires_at_unix: i64::MAX,
			};
			let view = display(issuer, "market", "Market", shown);
			assert!(!contains(&view, "Venue code for Market"));
			assert!(contains(&view, &code));
		});
	}
}
