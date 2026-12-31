//! Authoring through the operations the editor calls.
mod support;

use support::*;
use verily_api::CameraMovement;
use verily_api::ConfirmationMode;
use verily_api::DraftInput;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;
use verily_api::QuickCheck;
use verily_api::QuickTask;
use verily_app::ops::CreateApp;
use verily_app::ops::GetDraft;
use verily_app::ops::ListTemplates;
use verily_app::ops::PublishAction;
use verily_app::ops::UpdateApp;

async fn register(world: &World, owner: &Person) -> String {
	world
		.call(
			&owner.identity,
			CreateApp {
				name: "Trail club".into(),
				slug: "trail-club".into(),
				webhook_url: None,
			},
		)
		.await
		.unwrap()
		.app
		.id
}

async fn round_trip(world: &World, owner: &Person, draft: DraftInput) -> DraftInput {
	let saved = world
		.call(&owner.identity, save_draft(draft))
		.await
		.unwrap();
	world
		.call(
			&owner.identity,
			GetDraft {
				action_id: saved.id,
			},
		)
		.await
		.unwrap()
}

#[tokio::test]
async fn presence_needs_a_circle_and_an_optional_pin_can_be_cleared() {
	let world = world().await;
	let creator = world.person("creator@example.com").await;
	let mut draft = DraftInput {
		title: "Visit the trailhead".into(),
		summary: "Meet at the trail marker.".into(),
		place_name: "South trailhead".into(),
		proofs: vec![ProofKind::Presence],
		proof_rules: vec![ProofRule::new(
			ProofKind::Presence,
			"Check in",
			"Share your location.",
		)],
		..DraftInput::blank()
	};
	for (lat, lon, radius) in [
		(None, None, 120),
		(Some(51.5), None, 120),
		(Some(51.5), Some(-0.1), 0),
	] {
		draft.latitude = lat;
		draft.longitude = lon;
		draft.radius_meters = radius;
		assert_invalid(
			world
				.call(&creator.identity, save_draft(draft.clone()))
				.await,
			"invalidRequest",
		);
	}
	draft.radius_meters = 120;
	let mut saved = round_trip(&world, &creator, draft).await;
	assert_eq!(saved.radius_meters, 120);
	assert_eq!(saved.latitude.zip(saved.longitude), Some((51.5, -0.1)));
	saved.proofs = vec![ProofKind::VenueCode];
	saved.proof_rules = vec![ProofRule::new(
		ProofKind::VenueCode,
		"Scan the code",
		"Scan the code at the gate.",
	)];
	saved.latitude = None;
	saved.longitude = None;
	let cleared = round_trip(&world, &creator, saved).await;
	assert_eq!((cleared.latitude, cleared.longitude), (None, None));
}

#[tokio::test]
async fn every_starter_survives_a_save_read_and_edit() {
	let world = world().await;
	let creator = world.person("owner@example.com").await;
	let app = register(&world, &creator).await;
	let templates = world
		.call(&creator.identity, ListTemplates {})
		.await
		.unwrap();
	assert_eq!(templates.len(), 12);
	for starter in templates {
		let mut input = DraftInput {
			title: starter.title,
			summary: starter.summary,
			place_name: starter.place_name,
			radius_meters: starter.radius_meters,
			proofs: starter.proofs,
			proof_rules: starter.proof_rules,
			motion: starter.motion,
			..DraftInput::blank()
		};
		assert_eq!(input.proof_rules.len(), input.proofs.len());
		if input.proofs.contains(&ProofKind::Presence) {
			input.latitude = Some(51.5);
			input.longitude = Some(-0.1);
		}
		if starter.id == "app-milestone" {
			let ProofCheck::Partner { app_id, .. } = &mut input.proof_rules[0].check else {
				panic!("the milestone must require an App");
			};
			assert_eq!(app_id, "");
			app_id.clone_from(&app);
		}
		let target = match starter.id.as_str() {
			"ten-squats" => Some(CameraMovement::Squats),
			"ten-push-ups" => Some(CameraMovement::PressUps),
			"football-kick-ups" => Some(CameraMovement::FootballKickUps),
			_ => None,
		};
		if let Some(movement) = target {
			assert_eq!(
				input.proof_rules[0].check,
				ProofCheck::Repetitions {
					movement,
					repetitions: 10
				}
			);
			// Kick-ups are counted from the ball, so it has to be in the picture.
			assert_eq!(
				input.proof_rules[0].instructions.contains("the ball"),
				movement == CameraMovement::FootballKickUps
			);
		}
		// Whoever checks the recording has to know which sentence it should be.
		if starter.id == "spoken-pledge" {
			let ProofCheck::Media { prompt, .. } = &input.proof_rules[0].check else {
				panic!("somebody checks the note");
			};
			assert!(prompt.contains("“I will pick up one piece of litter today.”"));
			assert_eq!(*prompt, input.proof_rules[0].instructions);
		}
		for _ in 0..2 {
			let loaded = round_trip(&world, &creator, input.clone()).await;
			assert_eq!(loaded.proofs, input.proofs, "{}", starter.id);
			assert_eq!(loaded.proof_rules, input.proof_rules, "{}", starter.id);
			assert_eq!(loaded.motion, input.motion, "{}", starter.id);
			input = loaded;
			input.proof_rules[0].instructions = "Complete this step before the next one.".into();
		}
	}
}

#[tokio::test]
async fn a_legacy_edit_cannot_flatten_multiple_checks_or_a_custom_recording() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let schedule = DraftSchedule {
		recurrence: DraftRecurrence::Daily,
		time_zone: "Europe/London".into(),
		max_verified_completions: Some(12),
		..DraftSchedule::default()
	};
	let mut draft = DraftInput {
		title: "Field day".into(),
		place_name: "Park".into(),
		schedule: Some(schedule.clone()),
		..DraftInput::blank()
	};
	draft.proofs.clear();
	for (kind, task, label, frames) in [
		(ProofKind::Audio, QuickTask::Sound, "Clapping", 2),
		(ProofKind::Photo, QuickTask::Gesture, "Thumb_Up", 1),
		(ProofKind::Video, QuickTask::Object, "bicycle", 4),
	] {
		let mut rule = ProofRule::new(kind, "At the park", "Complete this step in the park.");
		rule.check = ProofCheck::Media {
			prompt: if kind == ProofKind::Video {
				"Show the bicycle by the gate.".into()
			} else {
				String::new()
			},
			local_check: Some(QuickCheck {
				task,
				label: label.into(),
				min_score: 0.76,
				min_frames: frames,
			}),
		};
		if let Some(recording) = &mut rule.recording {
			recording.spoken_word = false;
			recording.max_seconds = 40;
		}
		draft.proofs.push(kind);
		draft.proof_rules.push(rule);
	}
	let expected = draft.proof_rules.clone();
	let mut legacy = round_trip(&world, &owner, draft).await;
	assert_eq!(legacy.proof_rules, expected);
	assert_eq!(legacy.schedule.as_ref(), Some(&schedule));
	legacy.proof_rules.clear();
	legacy.schedule = None;
	legacy.title = "A day at the park".into();
	let edited = round_trip(&world, &owner, legacy).await;
	assert_eq!(edited.proof_rules, expected);
	assert_eq!(edited.schedule, Some(schedule));
}

#[tokio::test]
async fn milestones_require_one_active_owned_app_and_pull_requires_a_webhook() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let other = world.person("other@example.com").await;
	let id = register(&world, &owner).await;
	let input = |mode| {
		let mut rule = ProofRule::new(
			ProofKind::App,
			"Trail run",
			"Finish the trail in the club app.",
		);
		rule.check = ProofCheck::Partner {
			app_id: id.clone(),
			mode,
		};
		DraftInput {
			title: "Trail run".into(),
			place_name: "Online".into(),
			proofs: vec![ProofKind::App],
			proof_rules: vec![rule],
			..DraftInput::blank()
		}
	};
	let save = |mode| save_draft(input(mode));
	assert_invalid(
		world
			.call(&other.identity, save(ConfirmationMode::Push))
			.await,
		"appUnavailable",
	);
	assert_invalid(
		world
			.call(&owner.identity, save(ConfirmationMode::Pull))
			.await,
		"appUnavailable",
	);
	let mut mixed = input(ConfirmationMode::Push);
	mixed.proofs.push(ProofKind::VenueCode);
	mixed.proof_rules.push(ProofRule::new(
		ProofKind::VenueCode,
		"Scan",
		"Scan the code.",
	));
	assert_invalid(
		world.call(&owner.identity, save_draft(mixed)).await,
		"invalidProofRule",
	);
	let update = |active| UpdateApp {
		app_id: id.clone(),
		name: "Trail club".into(),
		webhook_url: Some("https://partner.example/check".into()),
		active,
	};
	world.call(&owner.identity, update(true)).await.unwrap();
	let pull = input(ConfirmationMode::Pull);
	let saved = round_trip(&world, &owner, pull.clone()).await;
	assert_eq!(saved.proof_rules, pull.proof_rules);
	world.call(&owner.identity, update(false)).await.unwrap();
	assert_invalid(
		world
			.call(&owner.identity, save(ConfirmationMode::Push))
			.await,
		"appUnavailable",
	);
	assert_invalid(
		world
			.call(
				&owner.identity,
				PublishAction {
					action_id: saved.id.unwrap(),
					revision: saved.revision.unwrap(),
					with_reward: false,
				},
			)
			.await,
		"appUnavailable",
	);
}
