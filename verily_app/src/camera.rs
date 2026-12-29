//! Which of the phone's cameras a photo or video is taken with.

use leptoskit::prelude::*;

use crate::chrome;
use crate::host::Camera;
use crate::host::coaching::Target;
use crate::l10n::use_l10n;
use crate::model::ProofKind;
use crate::model::ProofNeed;
use crate::theme;

/// The camera until the person picks one. Exercises use the front camera, so
/// that people see themselves and their count.
pub(crate) fn usual(target: Option<Target>) -> Camera {
	if target.is_some() {
		Camera::Front
	} else {
		Camera::Back
	}
}

/// Lets the person pick the camera for a step that films or takes a photo.
/// Every other step has nothing to pick.
#[component]
pub(crate) fn CameraChoice(proof: ProofNeed, chosen: RwSignal<Option<Camera>>) -> Element {
	if !matches!(proof.kind, ProofKind::Photo | ProofKind::Video) {
		return View().class("hidden");
	}
	let l10n = use_l10n();
	let target = Target::new(proof.movement_kind.as_deref(), proof.target_repetitions);
	let current = chosen.get().unwrap_or(usual(target));
	let choices = [
		(l10n.capture_camera_back(), Camera::Back, 827),
		(l10n.capture_camera_front(), Camera::Front, 829),
	]
	.map(|(label, camera, seed)| {
		chrome::Choice::builder()
			.label(label)
			.selected(camera == current)
			.on_press(move || chosen.set(Some(camera)))
			.seed(seed)
			.build()
	});
	View()
		.test_id("camera-choice")
		.class(format!("{} pt-2", theme::ROW))
		.children(choices)
}
