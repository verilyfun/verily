//! What one proof asks for, in the creator's words and Verily's: the same on
//! the action's page and on the capture screen, where someone needs it most.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::View;
use verily_shared::ActionMovementKind;

use crate::camera::CameraChoice;
use crate::chrome;
use crate::editor::quick_name;
use crate::host::Camera;
use crate::host::coaching::Target;
use crate::l10n::use_l10n;
use crate::live::motion_target;
use crate::model::ProofKind;
use crate::model::ProofNeed;
use crate::model::QuickCheckFor;
use crate::model::QuickTask;
use crate::model::RecordingLimits;
use crate::model::RecordingRule;
use crate::ops::GetProofStep;
use crate::state::use_rpc_query;

/// A step's lines, each said once.
pub(crate) struct Words {
	/// What the step is called: the creator's title, or the kind of proof.
	pub title: String,
	/// The kind of proof, when the title is the creator's own.
	pub kind: Option<&'static str>,
	/// How many repetitions of which movement, such as "10 squats".
	pub goal: Option<String>,
	pub instructions: Vec<String>,
	/// What Verily looks or listens for in it, such as a thumbs up.
	pub checked_for: Option<String>,
	/// How long to record, when the creator cares.
	pub length: Option<String>,
	/// That there's a word to say while recording.
	pub word: Option<&'static str>,
	/// Where to put the phone so that every repetition can be counted.
	pub placement: Option<&'static str>,
}

impl Words {
	pub fn new(proof: &ProofNeed) -> Self {
		let target = Target::new(proof.movement_kind.as_deref(), proof.target_repetitions);
		let kind = kind_name(proof.kind, target.is_some());
		let title = proof.title.trim();
		let custom = !title.is_empty() && !title.eq_ignore_ascii_case(kind);
		let said = |line: &str| line.eq_ignore_ascii_case(title);
		Self {
			title: if custom { title } else { kind }.to_owned(),
			kind: custom.then_some(kind),
			goal: target
				.map(goal)
				.or_else(|| proof.motion.map(motion_target))
				.filter(|goal| !said(goal)),
			instructions: proof
				.instructions
				.as_deref()
				.unwrap_or_default()
				.lines()
				.map(str::trim)
				.filter(|line| !line.is_empty() && !said(line))
				.map(ToOwned::to_owned)
				.collect(),
			checked_for: proof.quick_check.as_ref().map(checked_for),
			length: proof.recording.and_then(length),
			word: proof.spoken_word.then(|| use_l10n().step_spoken_word()),
			placement: target.map(|target| placement(target.kind)),
		}
	}
}

/// A kind of proof in a word or two. `counts_reps` is a video whose
/// repetitions are counted.
pub(crate) fn kind_name(kind: ProofKind, counts_reps: bool) -> &'static str {
	let l10n = use_l10n();
	match kind {
		ProofKind::Photo => l10n.do_proof_photo(),
		ProofKind::Video if counts_reps => l10n.do_proof_movement(),
		ProofKind::Video => l10n.do_proof_video(),
		ProofKind::Audio => l10n.do_proof_audio(),
		ProofKind::Note => l10n.review_kind_note(),
		ProofKind::Presence => l10n.do_proof_place(),
		ProofKind::Movement => l10n.do_proof_motion(),
		ProofKind::VenueCode => l10n.do_proof_venue_code(),
		ProofKind::App => l10n.do_proof_app(),
	}
}

pub(crate) fn goal(target: Target) -> String {
	use ActionMovementKind::*;
	let l10n = use_l10n();
	let n = i64::from(target.repetitions);
	match target.kind {
		Squats => l10n.movement_target_squats(n),
		PressUps => l10n.movement_target_press_ups(n),
		SitUps => l10n.movement_target_sit_ups(n),
		Lunges => l10n.movement_target_lunges(n),
		StarJumps => l10n.movement_target_star_jumps(n),
		Burpees => l10n.movement_target_burpees(n),
		HighKnees => l10n.movement_target_high_knees(n),
		LateralRaises => l10n.movement_target_lateral_raises(n),
		BicepsCurls => l10n.movement_target_biceps_curls(n),
		SideBends => l10n.movement_target_side_bends(n),
		FootballKickUps => l10n.movement_target_football_kick_ups(n),
		TableTennisBounces => l10n.movement_target_table_tennis_bounces(n),
	}
}

fn checked_for(check: &QuickCheckFor) -> String {
	let l10n = use_l10n();
	let name = quick_name(check.task, &check.label);
	match check.task {
		QuickTask::Gesture | QuickTask::Object => l10n.local_check_after_finish_look(&name),
		QuickTask::Sound => l10n.local_check_after_finish_listen(&name),
	}
}

/// Nothing for the lengths that every recording starts with. A recording stops
/// by itself at the longest, so one that has to be exactly that long only has to
/// go on until then, also when that's as short as they come.
fn length(limits: RecordingLimits) -> Option<String> {
	let l10n = use_l10n();
	let usual = RecordingRule::default();
	let (shortest, longest) = (limits.min_seconds, limits.max_seconds);
	let at_least = shortest > usual.min_seconds || shortest == longest;
	let at_most = longest < usual.max_seconds && longest > shortest;
	let (shortest, longest) = (i64::from(shortest), i64::from(longest));
	match (at_least, at_most) {
		(true, true) => Some(l10n.step_record_between(shortest, longest)),
		(true, false) => Some(l10n.capture_minimum_hint(shortest)),
		(false, true) => Some(l10n.step_record_at_most(longest)),
		(false, false) => None,
	}
}

pub(crate) fn placement(kind: ActionMovementKind) -> &'static str {
	use ActionMovementKind::*;
	let l10n = use_l10n();
	match kind {
		Squats => l10n.movement_guide_squats(),
		PressUps => l10n.movement_guide_press_ups(),
		SitUps => l10n.movement_guide_sit_ups(),
		Lunges => l10n.movement_guide_lunges(),
		StarJumps => l10n.movement_guide_star_jumps(),
		Burpees => l10n.movement_guide_burpees(),
		HighKnees => l10n.movement_guide_high_knees(),
		LateralRaises => l10n.movement_guide_lateral_raises(),
		BicepsCurls => l10n.movement_guide_biceps_curls(),
		SideBends => l10n.movement_guide_side_bends(),
		FootballKickUps => l10n.movement_guide_football_kick_ups(),
		TableTennisBounces => l10n.movement_guide_table_tennis_bounces(),
	}
}

/// The step on the capture screen. Its heading already says that this is
/// proof, and Start works without these lines, so a failed load says nothing.
/// `word_shown` is when the screen already has the word to say itself.
#[component]
pub(crate) fn Step(
	attempt_id: String,
	requirement_id: String,
	word_shown: bool,
	camera: RwSignal<Option<Camera>>,
) -> Element {
	let step = use_rpc_query(move || GetProofStep {
		attempt_id: attempt_id.clone(),
		requirement_id: requirement_id.clone(),
	});
	let Some(proof) = step.data() else {
		return View().class("hidden");
	};
	let words = Words::new(&proof);
	View()
		.test_id("proof-step")
		.class("w-full min-w-0 gap-1")
		.child(chrome::Title(words.title))
		.children(words.goal.map(chrome::Body))
		.children(words.instructions.into_iter().map(chrome::Body))
		.children(words.checked_for.map(chrome::Body))
		.children(words.length.map(chrome::Body))
		.children(words.word.filter(|_| !word_shown).map(chrome::Body))
		.children(Fragment::new().with(words.placement.map(chrome::Muted)))
		.child(CameraChoice(proof, camera))
}
