//! Twelve built-in starter templates.

use verily_api::ActionTemplateItem;
use verily_api::CameraMovement;
use verily_api::PhoneMotion;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;

fn presence() -> ProofRule {
	ProofRule::new(
		ProofKind::Presence,
		"Check in",
		"Share your location while you are there.",
	)
}

fn venue() -> ProofRule {
	ProofRule::new(
		ProofKind::VenueCode,
		"Scan the code",
		"Scan the current code at the venue.",
	)
}

fn media(kind: ProofKind, title: &str, instructions: &str) -> ProofRule {
	let mut rule = ProofRule::new(kind, title, instructions);
	rule.check = ProofCheck::Media {
		prompt: instructions.to_owned(),
		local_check: None,
	};
	rule
}

fn reps(movement: CameraMovement) -> ProofRule {
	let instructions = match movement {
		// The ball is what gets counted.
		CameraMovement::FootballKickUps => {
			"Keep your whole body and the ball in view, and complete the target in one continuous take."
		}
		_ => "Keep your whole body in view and complete the target in one continuous take.",
	};
	let mut rule = ProofRule::new(ProofKind::Video, "Record the movement", instructions);
	rule.check = ProofCheck::Repetitions {
		movement,
		repetitions: 10,
	};
	rule
}

/// Built-in starter templates creators can customize without AI keys.
#[allow(
	clippy::too_many_lines,
	reason = "static catalog of twelve built-in starter templates"
)]
#[must_use]
pub fn list_templates() -> Vec<ActionTemplateItem> {
	vec![
		ActionTemplateItem {
			id: "visit-a-place".into(),
			title: "Visit a neighbourhood spot".into(),
			summary: "Check in on site and snap a live photo of the landmark.".into(),
			category: "place".into(),
			place_name: "Town Square".into(),
			radius_meters: 150,
			proofs: vec![ProofKind::Presence, ProofKind::Photo],
			proof_rules: vec![
				presence(),
				media(
					ProofKind::Photo,
					"Show the landmark",
					"Take one clear photo of the landmark at the square.",
				),
			],
			motion: None,
		},
		ActionTemplateItem {
			id: "ten-squats".into(),
			title: "Ten squats in one take".into(),
			summary: "Record ten full bodyweight squats in a single continuous take.".into(),
			category: "movement".into(),
			place_name: "Anywhere".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Video],
			proof_rules: vec![reps(CameraMovement::Squats)],
			motion: None,
		},
		ActionTemplateItem {
			id: "ten-push-ups".into(),
			title: "Ten push-ups".into(),
			summary: "Keep your whole body in frame and complete ten clean push-ups.".into(),
			category: "movement".into(),
			place_name: "Anywhere".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Video],
			proof_rules: vec![reps(CameraMovement::PressUps)],
			motion: None,
		},
		ActionTemplateItem {
			id: "event-check-in".into(),
			title: "Check in at a live venue".into(),
			summary: "Check in at the venue and scan the code that the host shows on a screen."
				.into(),
			category: "venue".into(),
			place_name: "Community Hall".into(),
			radius_meters: 100,
			proofs: vec![ProofKind::Presence, ProofKind::VenueCode],
			proof_rules: vec![presence(), venue()],
			motion: None,
		},
		ActionTemplateItem {
			id: "clean-up-a-park".into(),
			title: "Pick up a bag of litter".into(),
			summary: "Show the filled bag at the park bin with a short video clip.".into(),
			category: "community".into(),
			place_name: "River Park".into(),
			radius_meters: 250,
			proofs: vec![ProofKind::Presence, ProofKind::Video],
			proof_rules: vec![
				presence(),
				media(
					ProofKind::Video,
					"Show the clean-up",
					"Show the filled bag of litter beside the park bin in one continuous take.",
				),
			],
			motion: None,
		},
		ActionTemplateItem {
			id: "spoken-pledge".into(),
			title: "Read a live audio note".into(),
			summary:
				"Read a short note aloud and say the word on the screen, all in one recording."
					.into(),
			category: "audio".into(),
			place_name: "Anywhere".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Audio],
			proof_rules: vec![media(
				ProofKind::Audio,
				"Read the note",
				"Say “I will pick up one piece of litter today.” and then the word on the screen, clearly and in one recording.",
			)],
			motion: None,
		},
		ActionTemplateItem {
			id: "football-kick-ups".into(),
			title: "Ten football kick-ups".into(),
			summary: "Keep the ball off the ground for ten touches in one continuous clip.".into(),
			category: "movement".into(),
			place_name: "Pitch".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Video],
			proof_rules: vec![reps(CameraMovement::FootballKickUps)],
			motion: None,
		},
		ActionTemplateItem {
			id: "phone-spin".into(),
			title: "Three full phone turns".into(),
			summary: "Hold the phone flat and rotate smoothly through three full circles.".into(),
			category: "motion".into(),
			place_name: "Anywhere".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Movement],
			proof_rules: vec![ProofRule::new(
				ProofKind::Movement,
				"Turn the phone",
				"Hold the phone flat and turn it smoothly through full circles.",
			)],
			motion: Some(PhoneMotion::Rotation { repetitions: 3 }),
		},
		ActionTemplateItem {
			id: "still-minute".into(),
			title: "Hold still for twenty seconds".into(),
			summary: "Rest your phone steadily in hand with minimal shake for twenty seconds."
				.into(),
			category: "motion".into(),
			place_name: "Anywhere".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Movement],
			proof_rules: vec![ProofRule::new(
				ProofKind::Movement,
				"Keep still",
				"Keep the phone steady in your hand until the timer finishes.",
			)],
			motion: Some(PhoneMotion::Stillness { seconds: 20 }),
		},
		ActionTemplateItem {
			id: "coffee-shop-stamp".into(),
			title: "Local cafe visit".into(),
			summary: "Visit the cafe and scan the code on the screen at the counter.".into(),
			category: "venue".into(),
			place_name: "Corner Roasters".into(),
			radius_meters: 80,
			proofs: vec![ProofKind::Presence, ProofKind::VenueCode],
			proof_rules: vec![presence(), venue()],
			motion: None,
		},
		ActionTemplateItem {
			id: "app-milestone".into(),
			title: "Complete a partner app milestone".into(),
			summary: "Link your account and reach the milestone. The partner app confirms it."
				.into(),
			category: "app".into(),
			place_name: "Online".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::App],
			proof_rules: vec![ProofRule::new(
				ProofKind::App,
				"Reach the milestone",
				"Link your account and complete the milestone in the partner app.",
			)],
			motion: None,
		},
		ActionTemplateItem {
			id: "morning-run-check".into(),
			title: "Morning trail arrival".into(),
			summary: "Arrive at the trailhead and snap a live photo at the marker post.".into(),
			category: "place".into(),
			place_name: "North Trailhead".into(),
			radius_meters: 200,
			proofs: vec![ProofKind::Presence, ProofKind::Photo],
			proof_rules: vec![
				presence(),
				media(
					ProofKind::Photo,
					"Show the marker",
					"Photograph the trailhead marker with the trail name visible.",
				),
			],
			motion: None,
		},
	]
}
