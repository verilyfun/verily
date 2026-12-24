//! Twelve built-in starter templates and rate-limited AI action drafting.

use chrono::Duration;
use chrono::Utc;
use leptoskit_rpc as rpc;
use verily_api::ActionDraftSuggestion;
use verily_api::ActionTemplateItem;
use verily_api::CameraMovement;
use verily_api::DraftInput;
use verily_api::PhoneMotion;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;

use super::backend;
use super::db;
use super::me;
use super::require_active;
use crate::schema::AiUsageRow;
use crate::schema::NewAiUsageRow;

const MAX_DRAFTS_PER_HOUR: usize = 10;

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
	let mut rule = ProofRule::new(
		ProofKind::Video,
		"Record the movement",
		"Keep your whole body in view and complete the target in one continuous take.",
	);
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
			summary: "Scan the host's rotating QR code while standing inside the venue.".into(),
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
			summary: "Record a short voice clip speaking the challenge word clearly.".into(),
			category: "audio".into(),
			place_name: "Anywhere".into(),
			radius_meters: 0,
			proofs: vec![ProofKind::Audio],
			proof_rules: vec![media(
				ProofKind::Audio,
				"Read the note",
				"Read the note aloud and say the word on screen clearly.",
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
			summary: "Visit the cafe and scan the counter code for a verified visit.".into(),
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
			summary: "Link your partner app account and verify the completed milestone.".into(),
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

/// Drafts an editable action proposal from a plain-language creator idea,
/// enforcing per-account hourly quotas and `ModelInputSecurity`.
pub async fn draft_action_from_prompt(
	cx: &rpc::MutationCx,
	prompt: String,
) -> rpc::Result<ActionDraftSuggestion> {
	let creator = me(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let backend = backend(cx.context())?;

	let cutoff = Utc::now() - Duration::hours(1);
	let recent = AiUsageRow::query()
		.filter(|row| row.account_id.eq(creator) & row.created_at.gte(cutoff))
		.all(cx.tx())
		.await
		.map_err(db)?;
	if recent.len() >= MAX_DRAFTS_PER_HOUR {
		return Err(rpc::Error::invalid("rateLimited"));
	}

	NewAiUsageRow {
		account_id: creator,
		feature: "action_draft".to_owned(),
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let generated = backend
		.draft_generator
		.generate(&prompt)
		.await
		.map_err(|err| match err {
			verily_verification::openrouter_http::DraftError::Rejected(_) => {
				rpc::Error::invalid("promptRefused")
			}
			verily_verification::openrouter_http::DraftError::Unavailable(_) => {
				rpc::Error::retry("draftingUnavailable")
			}
		})?;

	suggestion(generated)
}

fn suggestion(
	generated: verily_verification::openrouter_http::GeneratedActionDraft,
) -> rpc::Result<ActionDraftSuggestion> {
	let mut proofs = Vec::new();
	let mut proof_rules = Vec::new();
	let mut motion = None;
	let refused = || rpc::Error::invalid("promptRefused");
	let mut radius_meters = 0_i64;
	let mut latitude = None;
	let mut longitude = None;
	for req in &generated.requirements {
		let kind = match req.kind.as_str() {
			"video" => ProofKind::Video,
			"audio" => ProofKind::Audio,
			"location" => {
				if let Some(r) = req.radius_meters {
					#[allow(
						clippy::cast_possible_truncation,
						reason = "clamped into 10.0..=50_000.0 before rounding to i64"
					)]
					{
						radius_meters = r.clamp(10.0, 50_000.0).round() as i64;
					}
				}
				latitude = req.latitude;
				longitude = req.longitude;
				ProofKind::Presence
			}
			"motion" => {
				motion = match (req.motion_type.as_deref(), req.target_repetitions) {
					(Some("rotation"), Some(repetitions)) => {
						Some(PhoneMotion::Rotation { repetitions })
					}
					(Some("shake"), Some(repetitions)) => Some(PhoneMotion::Shake { repetitions }),
					(Some("stillness"), _) => req
						.min_duration_seconds
						.map(|seconds| PhoneMotion::Stillness { seconds }),
					_ => None,
				}
				.filter(|target| target.is_valid());
				if motion.is_none() {
					return Err(refused());
				}
				ProofKind::Movement
			}
			"photo" => ProofKind::Photo,
			_ => return Err(refused()),
		};
		if proofs.contains(&kind) {
			return Err(refused());
		}
		let mut rule = ProofRule::new(kind, &req.title, &req.instructions);
		if let Some(text) = &req.verification_prompt {
			let ProofCheck::Media { prompt, .. } = &mut rule.check else {
				return Err(refused());
			};
			*prompt = verily_verification::model_input::validate_verification_policy(text)
				.map_err(|_| refused())?;
		}
		if let Some(recording) = &mut rule.recording {
			recording.min_seconds = req.min_duration_seconds.unwrap_or(recording.min_seconds);
			recording.max_seconds = req.max_duration_seconds.unwrap_or(recording.max_seconds);
		}
		proofs.push(kind);
		proof_rules.push(rule);
	}
	if proofs.is_empty() {
		return Err(refused());
	}

	Ok(ActionDraftSuggestion {
		draft: DraftInput {
			id: None,
			status: verily_api::DraftStatus::Draft,
			title: generated.title,
			summary: generated.description,
			place_name: if radius_meters > 0 {
				"Choose a place".to_owned()
			} else {
				"Anywhere".to_owned()
			},
			radius_meters,
			reward_amount: String::new(), // AI drafts never propose money terms.
			schedule: None,
			proofs,
			proof_rules,
			motion,
			latitude,
			longitude,
		},
		safety_notes: generated.safety_notes,
		assumptions: generated.assumptions,
	})
}
