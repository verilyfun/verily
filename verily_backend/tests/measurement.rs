//! What a reviewer learns about proof that leaves nothing to look at.

mod support;

use chrono::Utc;
use serde_json::Value;
use serde_json::json;
use support::*;
use verily_api::AttemptStatus;
use verily_api::ProofKind;
use verily_api::ProofMeasurement;
use verily_api::ProofReason;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::ListReviewQueue;
use verily_app::ops::SubmitLiveProof;
use verily_app::ops::SubmitLocationProof;
use verily_app::ops::SubmitMotionProof;
use verily_backend::schema::ActionRow;
use verily_verification::motion::MotionSample;
use verily_verification::motion::canonical_motion_trace_json;

/// A rewarded action that asks for one proof, on a server where every reward
/// is large enough to wait for a person.
struct Scene {
	world: World,
	ada: Person,
	attempt: String,
	requirement: String,
}

impl Scene {
	async fn asking_for(rule: Value) -> Self {
		let mut rewards = planted_rewards();
		rewards.review_threshold_atoms = 1;
		let world = world_with(rewards).await;
		world.seed().await;
		let db = world.db.system("ask for another proof");
		let mut action = ActionRow::query()
			.filter(|row| row.action_key.eq("seed-book-market-hello"))
			.one(&db)
			.await
			.unwrap();
		let mut rules: Value = serde_json::from_str(&action.requirements_json).unwrap();
		let draft = rules[0]["draft"].as_object_mut().unwrap();
		for (name, value) in [
			("verificationPrompt", Value::Null),
			("spokenChallengeRequired", json!(false)),
		]
		.into_iter()
		.chain(
			rule.as_object()
				.unwrap()
				.iter()
				.map(|(k, v)| (k.as_str(), v.clone())),
		) {
			draft.insert(name.to_owned(), value);
		}
		let requirement = rules[0]["id"].as_str().unwrap().to_owned();
		action.requirements_json = rules.to_string();
		action.save(&db).await.unwrap();

		let ada = world.person("ada@example.com").await;
		let action_id = action.id.to_string();
		let attempt = world
			.call(&ada.identity, BeginAttempt { action_id })
			.await
			.unwrap()
			.attempt_id;
		world
			.call(
				&ada.identity,
				BeginCapture {
					attempt_id: attempt.clone(),
					requirement_id: requirement.clone(),
				},
			)
			.await
			.unwrap();
		Self {
			world,
			ada,
			attempt,
			requirement,
		}
	}

	/// What the reviewer sees once the attempt waits for them.
	async fn reviewed(&self) -> (ProofKind, String, Option<ProofMeasurement>) {
		let attempt_id = self.attempt.clone();
		let outcome = self
			.world
			.call(&self.ada.identity, CompleteAttempt { attempt_id })
			.await
			.unwrap();
		assert_eq!(outcome.status, AttemptStatus::PendingReview);
		let rex = self.world.person("rex@example.com").await;
		self.world.grant_reviewer(&rex).await;
		let mut queue = self
			.world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap();
		assert_eq!(queue.len(), 1);
		let row = queue.remove(0);
		(row.kind, row.reason, row.measured)
	}
}

#[tokio::test]
async fn a_check_in_says_how_far_it_was_and_never_where() {
	let scene = Scene::asking_for(json!({
		"kind": "location", "latitude": 51.5065, "longitude": -0.1167, "radiusMeters": 100.0,
	}))
	.await;
	scene
		.world
		.call(
			&scene.ada.identity,
			SubmitLocationProof {
				attempt_id: scene.attempt.clone(),
				requirement_id: scene.requirement.clone(),
				latitude: 51.5069,
				longitude: -0.1167,
				accuracy_meters: 7.4,
				captured_at_ms: Utc::now().timestamp_millis(),
				is_mock: false,
			},
		)
		.await
		.unwrap();
	let (kind, reason, measured) = scene.reviewed().await;
	assert_eq!(
		(kind, reason.as_str()),
		(ProofKind::Presence, "payout_review")
	);
	// Ada hears that it's the reward, not her proof, that a person looks at.
	let mine = scene
		.world
		.call(&scene.ada.identity, ListMyAttempts {})
		.await;
	assert_eq!(mine.unwrap()[0].reason, Some(ProofReason::PayoutReview));
	let measured = measured.unwrap();
	assert_eq!(
		measured,
		ProofMeasurement::Place {
			distance_meters: 45,
			radius_meters: 100,
			accuracy_meters: 8,
		}
	);
	let sent = serde_json::to_string(&measured).unwrap();
	assert!(!sent.contains("51.5") && !sent.contains("0.11"), "{sent}");
}

#[tokio::test]
async fn a_movement_says_what_the_server_counted() {
	let scene = Scene::asking_for(json!({
		"kind": "motion", "motionType": "stillness",
		"minDurationSeconds": 1, "maxDurationSeconds": 5,
		"minAngularSpeedRadiansPerSecond": 0.1, "maxAngularSpeedRadiansPerSecond": 0.5,
	}))
	.await;
	let trace: Vec<_> = (0..=100)
		.map(|step| MotionSample {
			elapsed_microseconds: step * 20_000,
			gyroscope_x: 0.01,
			gyroscope_y: 0.0,
			gyroscope_z: 0.0,
			acceleration_x: 0.0,
			acceleration_y: 0.0,
			acceleration_z: 9.81,
		})
		.collect();
	scene
		.world
		.call(
			&scene.ada.identity,
			SubmitMotionProof {
				attempt_id: scene.attempt.clone(),
				requirement_id: scene.requirement.clone(),
				trace_json: canonical_motion_trace_json(&trace).unwrap(),
			},
		)
		.await
		.unwrap();
	assert_eq!(
		scene.reviewed().await,
		(
			ProofKind::Movement,
			"payout_review".to_owned(),
			Some(ProofMeasurement::Stillness {
				steady: true,
				seconds: 2,
			})
		)
	);
}

/// A local server takes a digest instead of the code, and never sees the code.
#[tokio::test]
async fn a_code_that_nobody_compared_is_never_called_right() {
	let scene = Scene::asking_for(json!({ "kind": "qrCode" })).await;
	scene
		.world
		.call(
			&scene.ada.identity,
			SubmitLiveProof {
				attempt_id: scene.attempt.clone(),
				requirement_id: scene.requirement.clone(),
				digest_hex: digest(3),
			},
		)
		.await
		.unwrap();
	let (kind, _, measured) = scene.reviewed().await;
	assert_eq!((kind, measured), (ProofKind::VenueCode, None));
}
