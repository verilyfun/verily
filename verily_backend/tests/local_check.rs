//! What the server's replay of a local check decides, with a scripted model.

mod support;

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use leptoskit_db::Db;
use serde_json::Value;
use serde_json::json;
use support::*;
use verily_api::AttemptStatus;
use verily_api::ProofMeasurement;
use verily_api::QuickTask;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::ListReviewQueue;
use verily_backend::jobs::run_evidence_verification_sweep;
use verily_backend::jobs::start_worker;
use verily_backend::schema::ActionRow;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::EvidenceVerificationJobRow;
use verily_backend::schema::EvidenceVerificationVoteRow;
use verily_shared::ActionLocalCheck;
use verily_shared::LocalCheckTask;
use verily_verification::local_check::LocalCheckReplay;
use verily_verification::local_check::LocalCheckReplayer;
use verily_verification::local_check::ReplayFuture;
use verily_verification::local_check::Unavailable;
use verily_verification::local_check::model_pin_for;

/// One call: the rule, the bytes in the copy, its type, and where it was.
type Seen = (ActionLocalCheck, Vec<u8>, String, PathBuf);

struct Scripted {
	answer: LocalCheckReplay,
	seen: Arc<Mutex<Vec<Seen>>>,
}

impl LocalCheckReplayer for Scripted {
	fn replay<'a>(
		&'a self,
		check: &'a ActionLocalCheck,
		media: &'a Path,
		mime_type: &'a str,
	) -> ReplayFuture<'a> {
		self.seen.lock().unwrap().push((
			check.clone(),
			std::fs::read(media).unwrap(),
			mime_type.to_owned(),
			media.to_owned(),
		));
		Box::pin(async { self.answer.clone() })
	}
}

/// An action that asks for a sound, and one person's recording for it.
struct Scene {
	world: World,
	ada: Person,
	attempt: String,
	seen: Arc<Mutex<Vec<Seen>>>,
}

impl Scene {
	/// Hands in a recording for a rule that `change` altered, on a server
	/// whose model answers `answer`, and lets the recovery sweep check it.
	async fn checked(answer: LocalCheckReplay, change: impl FnOnce(&mut Value)) -> Self {
		let scene = Self::sent(answer, change).await;
		scene.sweep().await;
		scene
	}

	/// The same, before anything looked at the recording.
	async fn sent(answer: LocalCheckReplay, change: impl FnOnce(&mut Value)) -> Self {
		let mut world = world().await;
		let seen = Arc::new(Mutex::new(Vec::new()));
		Arc::get_mut(&mut world.backend.0)
			.unwrap()
			.local_check_replayer = Arc::new(Scripted {
			answer,
			seen: seen.clone(),
		});
		world.seed().await;
		let db = world.db.system("ask for a sound");
		let mut action = ActionRow::query()
			.filter(|row| row.action_key.eq("seed-book-market-hello"))
			.one(&db)
			.await
			.unwrap();
		let mut rules: Value = serde_json::from_str(&action.requirements_json).unwrap();
		rules[0]["draft"]["localCheck"] = json!({
			"task": "sound", "label": "Clapping", "minScore": 0.5, "minFrames": 2,
		});
		rules[0]["draft"]["verificationPrompt"] = Value::Null;
		rules[0]["draft"]["spokenChallengeRequired"] = json!(false);
		change(&mut rules[0]["draft"]);
		action.requirements_json = rules.to_string();
		action.save(&db).await.unwrap();
		let requirement = rules[0]["id"].as_str().unwrap().to_owned();

		let ada = world.person("ada@example.com").await;
		let attempt = world
			.call(
				&ada.identity,
				BeginAttempt {
					action_id: action.id.to_string(),
				},
			)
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
		world
			.submit_review_media(&ada, &attempt, &requirement, "audio/mp4")
			.await;
		Self {
			world,
			ada,
			attempt,
			seen,
		}
	}

	async fn sweep(&self) {
		Box::pin(run_evidence_verification_sweep(
			&self.world.db,
			&self.world.backend,
		))
		.await
		.unwrap();
	}

	/// How many proofs a reviewer is asked to decide.
	async fn waiting_for_a_person(&self) -> usize {
		let rex = self.world.person("rex@example.com").await;
		self.world.grant_reviewer(&rex).await;
		self.world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap()
			.len()
	}

	fn db(&self) -> Db {
		self.world.db.system("read what the replay decided")
	}

	/// The newest decision: its verifier, reason and status.
	async fn decision(&self) -> (String, String, String) {
		let row = EvidenceDecision::query()
			.order_by(|row| row.created_at.desc())
			.order_by(|row| row.id.desc())
			.first(&self.db())
			.await
			.unwrap()
			.unwrap();
		(row.verifier_type, row.reason_code, row.status)
	}

	async fn votes(&self) -> Vec<EvidenceVerificationVoteRow> {
		EvidenceVerificationVoteRow::query()
			.all(&self.db())
			.await
			.unwrap()
	}

	async fn status(&self) -> AttemptStatus {
		self.world
			.call(
				&self.ada.identity,
				CompleteAttempt {
					attempt_id: self.attempt.clone(),
				},
			)
			.await
			.unwrap()
			.status
	}
}

fn decided(verifier: &str, reason: &str, status: &str) -> (String, String, String) {
	(verifier.into(), reason.into(), status.into())
}

fn as_is(_: &mut Value) {}

/// What the model saw in a ten-second recording.
fn scored(scores: &[f32]) -> LocalCheckReplay {
	LocalCheckReplay::Scored {
		scores: scores.to_vec(),
		missing: 0,
		length: Some(Duration::from_secs(10)),
	}
}

#[tokio::test]
async fn a_replay_that_finds_the_match_accepts_exactly_the_sealed_bytes() {
	let scene = Scene::checked(scored(&[0.1, 0.8, 0.75]), as_is).await;
	assert_eq!(
		scene.decision().await,
		decided("mediapipe-local-check", "local_check_matched", "accepted")
	);
	assert_eq!(scene.status().await, AttemptStatus::Verified);

	let votes = scene.votes().await;
	let pin = model_pin_for(LocalCheckTask::Sound);
	assert_eq!(votes.len(), 1);
	assert_eq!(votes[0].verdict, "fulfilled");
	assert_eq!(votes[0].model_id, pin.id);
	assert_eq!(votes[0].resolved_model_id.as_ref(), Some(&pin.sha256));
	assert_eq!(
		votes[0].provider_name.as_deref(),
		Some("mediapipe-local-check")
	);
	assert!((votes[0].confidence.unwrap() - 0.8).abs() < 1e-6);

	let seen = scene.seen.lock().unwrap();
	let [(check, bytes, mime_type, copy)] = seen.as_slice() else {
		panic!("the replay should run once");
	};
	assert_eq!(
		(check.label.as_str(), check.min_frames),
		("Clapping", 2),
		"the rule comes from the action"
	);
	assert_eq!(bytes, &media_fixture("audio/mp4"));
	assert_eq!(mime_type, "audio/mp4");
	assert!(!copy.exists(), "the copy is deleted after the replay");
}

#[tokio::test]
async fn a_recording_is_checked_as_soon_as_its_sender_finishes() {
	let scene = Scene::sent(scored(&[0.8, 0.75]), as_is).await;
	let worker = start_worker(scene.world.db.clone(), scene.world.backend.clone());
	tokio::time::sleep(Duration::from_millis(300)).await;
	assert_eq!(
		scene.seen.lock().unwrap().len(),
		0,
		"the phone may still be signing the recording"
	);
	assert_eq!(scene.status().await, AttemptStatus::Verifying);

	tokio::time::timeout(Duration::from_secs(20), async {
		while scene.status().await == AttemptStatus::Verifying {
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	})
	.await
	.expect("the check should not wait for the recovery sweep");
	assert_eq!(scene.status().await, AttemptStatus::Verified);
	worker.shutdown().await;
	scene.sweep().await;
	assert_eq!(scene.seen.lock().unwrap().len(), 1, "it is checked once");
}

#[tokio::test]
async fn nobody_is_asked_to_review_what_is_still_being_checked() {
	let scene = Scene::sent(scored(&[0.8, 0.75]), as_is).await;
	assert_eq!(scene.status().await, AttemptStatus::Verifying);
	assert_eq!(scene.waiting_for_a_person().await, 0);

	// Every try failed, or the server stopped on the last one.
	EvidenceVerificationJobRow::update()
		.filter(|row| row.status.eq("queued"))
		.set(|row| row.status, "failed")
		.run(&scene.db())
		.await
		.unwrap();
	scene.sweep().await;
	assert_eq!(scene.status().await, AttemptStatus::PendingReview);
	assert_eq!(scene.waiting_for_a_person().await, 1);
}

#[tokio::test]
async fn a_server_that_can_only_ask_a_person_says_so_at_once() {
	let scene = Scene::sent(scored(&[]), |rule| {
		rule["localCheck"] = Value::Null;
	})
	.await;
	assert_eq!(scene.status().await, AttemptStatus::PendingReview);
	assert_eq!(scene.waiting_for_a_person().await, 1);
	scene.sweep().await;
	assert_eq!(scene.status().await, AttemptStatus::PendingReview);
}

#[tokio::test]
async fn a_replay_that_misses_the_match_rejects_the_proof() {
	let scene = Scene::checked(scored(&[0.1, 0.8, 0.2]), as_is).await;
	assert_eq!(
		scene.decision().await,
		decided(
			"mediapipe-local-check",
			"local_check_not_matched",
			"rejected"
		)
	);
	assert_eq!(scene.votes().await[0].verdict, "not_fulfilled");
	assert_eq!(scene.status().await, AttemptStatus::Rejected);
}

#[tokio::test]
async fn a_replay_that_cannot_run_leaves_the_proof_to_a_person_and_says_why() {
	let scene = Scene::checked(LocalCheckReplay::Unavailable(Unavailable::Runtime), as_is).await;
	assert_eq!(
		scene.decision().await,
		decided(
			"manual-review-fallback",
			"mp_replay_unavailable",
			"manual_review"
		)
	);
	let votes = scene.votes().await;
	assert_eq!(votes.len(), 1);
	assert_eq!(votes[0].verdict, "failed");
	assert_eq!(votes[0].confidence, None);
	assert_eq!(
		votes[0].error_code.as_deref(),
		Some("mp_runtime_unavailable")
	);
	assert_eq!(scene.status().await, AttemptStatus::PendingReview);

	assert_eq!(scene.waiting_for_a_person().await, 1);
}

#[tokio::test]
async fn a_match_alone_never_covers_what_the_creator_described() {
	for (score, reason) in [
		(0.9, "media_verifier_unavailable"),
		(0.1, "local_check_not_matched"),
	] {
		let scene = Scene::checked(scored(&[score, score]), |rule| {
			rule["verificationPrompt"] = json!("Clap in front of the statue in the square.");
		})
		.await;
		// No model may run on this server, so a person decides. They learn
		// what the replay missed.
		let (_, told, status) = scene.decision().await;
		assert_eq!((told.as_str(), status.as_str()), (reason, "manual_review"));
		let votes = scene.votes().await;
		assert_eq!(votes.len(), 1);
		assert_eq!(votes[0].verdict == "fulfilled", score > 0.5);
		assert_eq!(scene.status().await, AttemptStatus::PendingReview);
	}
}

/// The rule asks for two. The one that is missing could have been the second.
#[tokio::test]
async fn a_video_with_too_few_frames_to_tell_waits_for_a_person() {
	let replay = LocalCheckReplay::Scored {
		scores: vec![0.9, 0.1],
		missing: 1,
		length: Some(Duration::from_secs(10)),
	};
	let scene = Scene::checked(replay, as_is).await;
	assert_eq!(
		scene.decision().await,
		decided(
			"mediapipe-local-check",
			"mp_replay_unavailable",
			"manual_review"
		)
	);
	assert_eq!(scene.status().await, AttemptStatus::PendingReview);
	let votes = scene.votes().await;
	assert_eq!(votes[0].verdict, "failed");
	assert_eq!(votes[0].error_code.as_deref(), Some("mp_frames_missing"));
}

#[tokio::test]
async fn a_match_in_a_recording_of_the_wrong_length_waits_for_a_person() {
	for (millis, reason, status) in [
		(4_000, "media_duration_out_of_range", "manual_review"),
		(12_000, "local_check_matched", "accepted"),
		(31_500, "media_duration_out_of_range", "manual_review"),
	] {
		let replay = LocalCheckReplay::Scored {
			scores: vec![0.9, 0.9],
			missing: 0,
			length: Some(Duration::from_millis(millis)),
		};
		let scene = Scene::checked(replay, |rule| {
			rule["minDurationSeconds"] = json!(8);
			rule["maxDurationSeconds"] = json!(30);
		})
		.await;
		assert_eq!(
			scene.decision().await,
			decided("mediapipe-local-check", reason, status)
		);
		if status == "accepted" {
			continue;
		}
		// The reviewer reads why, next to what the action asked for.
		assert_eq!(scene.status().await, AttemptStatus::PendingReview);
		let rex = scene.world.person("rex@example.com").await;
		scene.world.grant_reviewer(&rex).await;
		let queue = scene
			.world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap();
		assert_eq!(queue[0].reason, "recording_length");
		assert_eq!(
			queue[0].measured,
			Some(ProofMeasurement::Media {
				seconds: Some(u32::try_from((millis + 500) / 1000).unwrap()),
				shortest_seconds: Some(8),
				longest_seconds: Some(30),
				task: QuickTask::Sound,
				label: "Clapping".into(),
				found: true,
			})
		);
	}
}
