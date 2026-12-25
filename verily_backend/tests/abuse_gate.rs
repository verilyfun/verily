//! The abuse gate on stored proof: replays, shared phones and crowds.

mod support;

use std::sync::Arc;

use chrono::Utc;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use support::*;
use verily_api::AttemptStatus;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::ResolveAppeal;
use verily_app::ops::ReviewAttempt;
use verily_app::ops::SubmitAppeal;
use verily_app::ops::SubmitMotionProof;
use verily_backend::jobs::run_evidence_verification_sweep;
use verily_backend::schema::AbuseAssessmentRow;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::Evidence;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::NewAttempt;
use verily_backend::schema::NewEvidence;
use verily_backend::schema::NewEvidenceDecision;
use verily_backend::schema::RewardPayoutRow;
use verily_backend::serve::AbuseGate;
use verily_verification::motion::MotionSample;
use verily_verification::motion::canonical_motion_trace_json;

const SECRET: &str = "a secret only the abuse gate tests use";

/// A paid action that asks for one recording, on a server with the gate on.
struct Scene {
	world: World,
	action: ActionRow,
	requirement: String,
}

impl Scene {
	async fn new() -> Self {
		Self::on(world().await).await
	}

	async fn on(mut world: World) -> Self {
		Arc::get_mut(&mut world.backend.0).unwrap().abuse_gate = Some(AbuseGate::new(SECRET));
		world.seed().await;
		let action = ActionRow::query()
			.filter(|row| row.action_key.eq("seed-book-market-hello"))
			.one(&world.db.system("pick the tested action"))
			.await
			.unwrap();
		let requirement = verily_rewards::store::requirements(&action).unwrap()[0]
			.id
			.to_string();
		Self {
			world,
			action,
			requirement,
		}
	}

	fn db(&self) -> Db {
		self.world.db.system("abuse gate test")
	}

	/// An open attempt whose signed recording the automatic checks accepted.
	/// `change` makes it differ from everyone else's.
	async fn accepted(&self, who: &Person, change: impl FnOnce(&mut NewEvidence)) -> Evidence {
		let db = self.db();
		let attempt = NewAttempt {
			action_id: self.action.id,
			participant_id: who.account(),
			period_key: "once".into(),
			idempotency_key: "abuse-gate".into(),
			status: "collecting_evidence".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: None,
			verified_at: None,
		}
		.insert(&db)
		.await
		.unwrap();
		let mut proof = NewEvidence {
			attempt_id: attempt.id,
			requirement_key: self.requirement.clone(),
			kind: "audio".into(),
			storage_path: Some("action-evidence/recording.m4a".into()),
			storage_version_id: Some("version".into()),
			mime_type: Some("audio/mp4".into()),
			sha256_digest: Some(verily_shared::sha256_hex(attempt.id.uuid().as_bytes())),
			byte_length: Some(1024),
			provenance_level: "hardware_attested".into(),
			capture_manifest: None,
			capture_signature: None,
			capture_public_key: None,
			capture_key_id: None,
			capture_key_storage: None,
			measurement: None,
			captured_at: Utc::now(),
		};
		change(&mut proof);
		let evidence = proof.insert(&db).await.unwrap();
		self.accept(evidence.id).await;
		evidence
	}

	/// The action asks for a check-in instead of a recording.
	async fn ask_for_location(&self) {
		self.ask_for("location").await;
	}

	async fn ask_for(&self, kind: &str) {
		let mut action = ActionRow::get(&self.db(), self.action.id).await.unwrap();
		action.requirements_json = action
			.requirements_json
			.replace("\"audio\"", &format!("\"{kind}\""));
		action.save(&self.db()).await.unwrap();
	}

	/// An automatic check accepts the proof, as the worker would.
	async fn accept(&self, evidence: Id<Evidence>) {
		NewEvidenceDecision {
			evidence_id: evidence,
			status: "accepted".into(),
			verifier_type: "openrouter-single-model".into(),
			reason_code: "media_requirements_met".into(),
			summary: String::new(),
			reviewed_by: None,
		}
		.insert(&self.db())
		.await
		.unwrap();
	}

	async fn complete(&self, who: &Person, proof: &Evidence) -> AttemptStatus {
		self.world
			.call(
				&who.identity,
				CompleteAttempt {
					attempt_id: proof.attempt_id.to_string(),
				},
			)
			.await
			.unwrap()
			.status
	}

	/// Hands in the same recording everyone in this file hands in, through the
	/// real upload.
	async fn submit(&self, who: &Person) -> Evidence {
		let attempt = self.begin(who).await;
		self.world
			.submit_review_media(who, &attempt, &self.requirement, "audio/mp4")
			.await;
		self.proof_of(&attempt).await
	}

	/// Hands in one phone's movement, the same one every time.
	async fn move_phone(&self, who: &Person) -> Evidence {
		let attempt = self.begin(who).await;
		let trace: Vec<_> = (0..40)
			.map(|step| MotionSample {
				elapsed_microseconds: step * 20_000,
				gyroscope_x: 0.1,
				gyroscope_y: 0.2,
				gyroscope_z: 0.3,
				acceleration_x: 0.0,
				acceleration_y: 0.0,
				acceleration_z: 9.81,
			})
			.collect();
		self.world
			.call(
				&who.identity,
				SubmitMotionProof {
					attempt_id: attempt.clone(),
					requirement_id: self.requirement.clone(),
					trace_json: canonical_motion_trace_json(&trace).unwrap(),
				},
			)
			.await
			.unwrap();
		self.proof_of(&attempt).await
	}

	async fn begin(&self, who: &Person) -> String {
		let attempt = self
			.world
			.call(
				&who.identity,
				BeginAttempt {
					action_id: self.action.id.to_string(),
				},
			)
			.await
			.unwrap()
			.attempt_id;
		self.world
			.call(
				&who.identity,
				BeginCapture {
					attempt_id: attempt.clone(),
					requirement_id: self.requirement.clone(),
				},
			)
			.await
			.unwrap();
		attempt
	}

	async fn proof_of(&self, attempt: &str) -> Evidence {
		let attempt = Id::<Attempt>::from_uuid(attempt.parse().unwrap());
		Evidence::query()
			.filter(|row| row.attempt_id.eq(attempt))
			.one(&self.db())
			.await
			.unwrap()
	}

	/// The newest decision on a proof: its verifier, reason and status.
	async fn decision(&self, evidence: Id<Evidence>) -> (String, String, String) {
		let row = EvidenceDecision::query()
			.filter(|row| row.evidence_id.eq(evidence))
			.order_by(|row| row.created_at.desc())
			.order_by(|row| row.id.desc())
			.first(&self.db())
			.await
			.unwrap()
			.unwrap();
		(row.verifier_type, row.reason_code, row.status)
	}

	async fn assert_held(&self, proof: &Evidence, signals: &str) {
		assert_eq!(
			self.decision(proof.id).await,
			held(),
			"the gate should have held this proof for {signals}"
		);
		let newest = AbuseAssessmentRow::query()
			.order_by(|row| row.id.desc())
			.first(&self.db())
			.await
			.unwrap()
			.unwrap();
		assert_eq!(newest.signals, signals);
	}

	async fn assessments(&self) -> Vec<AbuseAssessmentRow> {
		AbuseAssessmentRow::query().all(&self.db()).await.unwrap()
	}

	async fn completions(&self) -> i64 {
		ActionRow::get(&self.db(), self.action.id)
			.await
			.unwrap()
			.verified_completions
	}

	async fn payouts(&self) -> usize {
		RewardPayoutRow::query()
			.all(&self.db())
			.await
			.unwrap()
			.len()
	}
}

fn held() -> (String, String, String) {
	(
		"abuse-risk".into(),
		"abuse_review_required".into(),
		"manual_review".into(),
	)
}

fn refused() -> (String, String, String) {
	(
		"abuse-risk".into(),
		"abuse_evidence_replay".into(),
		"rejected".into(),
	)
}

fn on_phone(proof: &mut NewEvidence, storage: &str) {
	proof.capture_key_id = Some("one phone".into());
	proof.capture_key_storage = Some(storage.into());
}

#[tokio::test]
async fn the_second_person_to_send_a_recording_is_refused_before_any_check_runs() {
	let scene = Scene::new().await;
	let ada = scene.world.person("ada@example.com").await;
	let bob = scene.world.person("bob@example.com").await;
	let original = scene.submit(&ada).await;
	let copy = scene.submit(&bob).await;
	assert_eq!(original.sha256_digest, copy.sha256_digest);
	assert_eq!(scene.decision(copy.id).await, refused());

	// The queued check finds the refusal and leaves it alone.
	Box::pin(run_evidence_verification_sweep(
		&scene.world.db,
		&scene.world.backend,
	))
	.await
	.unwrap();
	assert_eq!(scene.decision(copy.id).await, refused());
	assert_eq!(scene.complete(&bob, &copy).await, AttemptStatus::Rejected);

	// Being copied costs the first person nothing.
	assert_ne!(scene.decision(original.id).await.0, "abuse-risk");
	assert_eq!(
		scene.complete(&ada, &original).await,
		AttemptStatus::PendingReview
	);
}

#[tokio::test]
async fn a_movement_only_a_person_can_judge_is_still_refused_the_second_time() {
	let scene = Scene::new().await;
	scene.ask_for("motion").await;
	let ada = scene.world.person("ada@example.com").await;
	let bob = scene.world.person("bob@example.com").await;
	let original = scene.move_phone(&ada).await;
	assert_eq!(scene.decision(original.id).await.2, "manual_review");
	assert_ne!(scene.decision(original.id).await, held());

	let copy = scene.move_phone(&bob).await;
	assert_eq!(scene.decision(copy.id).await, refused());
	assert_eq!(scene.complete(&bob, &copy).await, AttemptStatus::Rejected);
	assert_eq!(
		scene.complete(&ada, &original).await,
		AttemptStatus::PendingReview
	);
}

/// Three accounts on one phone. The third one's proof was rejected by staff,
/// and its appeal is open.
async fn appeal_from_a_shared_phone(scene: &Scene, creator: &Person, staff: &Person) -> String {
	scene.ask_for_location().await;
	let mut action = ActionRow::get(&scene.db(), scene.action.id).await.unwrap();
	action.creator_id = creator.account().uuid();
	action.save(&scene.db()).await.unwrap();
	scene.world.grant_reviewer(staff).await;
	for email in ["one@example.com", "two@example.com", "three@example.com"] {
		let who = scene.world.person(email).await;
		let proof = scene
			.accepted(&who, |proof| {
				proof.kind = "location".into();
				on_phone(proof, "strongBox");
			})
			.await;
		if email != "three@example.com" {
			assert_eq!(scene.complete(&who, &proof).await, AttemptStatus::Verified);
			continue;
		}
		NewEvidenceDecision {
			evidence_id: proof.id,
			status: "rejected".into(),
			verifier_type: "human-review".into(),
			reason_code: "manual_review_rejected".into(),
			summary: String::new(),
			reviewed_by: Some(staff.account()),
		}
		.insert(&scene.db())
		.await
		.unwrap();
		assert_eq!(scene.complete(&who, &proof).await, AttemptStatus::Rejected);
		return scene
			.world
			.call(
				&who.identity,
				SubmitAppeal {
					attempt_id: proof.attempt_id.to_string(),
					reason: "I was standing at the stall.".into(),
				},
			)
			.await
			.unwrap()
			.id;
	}
	unreachable!()
}

#[tokio::test]
async fn a_creator_cannot_overturn_what_only_staff_can_see() {
	for (by_staff, status, completions) in [(false, "pending_review", 2), (true, "verified", 3)] {
		let scene = Scene::new().await;
		let creator = scene.world.person("creator@example.com").await;
		let staff = scene.world.person("staff@example.com").await;
		let appeal_id = appeal_from_a_shared_phone(&scene, &creator, &staff).await;
		let actor = if by_staff { &staff } else { &creator };
		scene
			.world
			.call(
				&actor.identity,
				ResolveAppeal {
					appeal_id,
					overturn: true,
					note: "The stall is in the picture.".into(),
				},
			)
			.await
			.unwrap();
		let attempt = Attempt::query()
			.order_by(|row| row.id.desc())
			.first(&scene.db())
			.await
			.unwrap()
			.unwrap();
		assert_eq!(attempt.status, status);
		assert_eq!(scene.completions().await, completions);
	}
}

#[tokio::test]
async fn a_busy_action_does_not_send_everyone_to_a_person() {
	let scene = Scene::new().await;
	let ada = scene.world.person("ada@example.com").await;
	let bob = scene.world.person("bob@example.com").await;
	let other = scene.accepted(&bob, |_| {}).await;
	scene
		.db()
		.execute(Statement::new(
			"WITH RECURSIVE more(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM more WHERE n < 2100)
			 INSERT INTO evidence (id, attempt_id, requirement_key, kind, provenance_level,
				captured_at, submitted_at)
			 SELECT randomblob(16), attempt_id, 'proof ' || n, kind, provenance_level,
				captured_at, submitted_at
			 FROM evidence, more WHERE id = $1",
			vec![Value::Uuid(other.id.uuid())],
		))
		.await
		.unwrap();
	let proof = scene.accepted(&ada, |_| {}).await;
	assert_eq!(scene.complete(&ada, &proof).await, AttemptStatus::Verified);
}

#[tokio::test]
async fn a_burst_is_still_noticed_when_its_check_took_an_hour() {
	let scene = Scene::new().await;
	let ada = scene.world.person("ada@example.com").await;
	for n in 0..4 {
		let who = scene.world.person(&format!("other{n}@example.com")).await;
		let proof = scene.accepted(&who, |_| {}).await;
		scene
			.db()
			.execute(Statement::new(
				"UPDATE attempts SET participant_id = $1, period_key = $2, idempotency_key = $2
					WHERE id = $3",
				vec![
					Value::Uuid(ada.account().uuid()),
					Value::Text(format!("day {n}")),
					Value::Uuid(proof.attempt_id.uuid()),
				],
			))
			.await
			.unwrap();
	}
	let proof = scene.accepted(&ada, |_| {}).await;
	scene
		.db()
		.execute(Statement::new(
			"UPDATE evidence SET submitted_at = $1, captured_at = $1",
			vec![Value::Timestamp(Utc::now() - chrono::Duration::hours(1))],
		))
		.await
		.unwrap();
	assert_eq!(
		scene.complete(&ada, &proof).await,
		AttemptStatus::PendingReview
	);
	scene.assert_held(&proof, "account_velocity").await;
}

#[tokio::test]
async fn a_replay_is_refused_however_old_the_original_is() {
	let scene = Scene::new().await;
	let ada = scene.world.person("ada@example.com").await;
	let bob = scene.world.person("bob@example.com").await;
	let digest = Some(digest(7));
	let original = scene
		.accepted(&ada, |proof| proof.sha256_digest.clone_from(&digest))
		.await;
	scene
		.db()
		.execute(Statement::new(
			"UPDATE evidence SET submitted_at = $1, captured_at = $1 WHERE id = $2",
			vec![
				Value::Timestamp(Utc::now() - chrono::Duration::days(90)),
				Value::Uuid(original.id.uuid()),
			],
		))
		.await
		.unwrap();
	let copy = scene
		.accepted(&bob, |proof| proof.sha256_digest = digest)
		.await;

	assert_eq!(scene.complete(&bob, &copy).await, AttemptStatus::Rejected);
	assert_eq!(scene.decision(copy.id).await, refused());
	assert_eq!(scene.completions().await, 0);
	assert_eq!(
		scene.complete(&ada, &original).await,
		AttemptStatus::Verified
	);
}

#[tokio::test]
async fn a_third_account_on_one_phone_waits_for_a_person_before_anything_is_paid() {
	let scene = Scene::new().await;
	for (email, status) in [
		("one@example.com", AttemptStatus::Verified),
		("two@example.com", AttemptStatus::Verified),
	] {
		let who = scene.world.person(email).await;
		let proof = scene
			.accepted(&who, |proof| on_phone(proof, "strongBox"))
			.await;
		assert_eq!(scene.complete(&who, &proof).await, status);
	}
	let paid = scene.payouts().await;
	let third = scene.world.person("three@example.com").await;
	let proof = scene
		.accepted(&third, |proof| on_phone(proof, "strongBox"))
		.await;
	assert_eq!(
		scene.complete(&third, &proof).await,
		AttemptStatus::PendingReview
	);
	scene
		.assert_held(&proof, "device_account_concentration")
		.await;
	assert_eq!(
		(scene.completions().await, scene.payouts().await),
		(2, paid)
	);

	// A late automatic answer cannot lift the hold.
	scene.accept(proof.id).await;
	let before = scene.assessments().await.len();
	reopen(&scene, &proof).await;
	assert_eq!(
		scene.complete(&third, &proof).await,
		AttemptStatus::PendingReview
	);
	assert_eq!(scene.assessments().await.len(), before);
	assert_eq!(scene.decision(proof.id).await, held());
}

/// Puts an attempt back to collecting, so completing it settles again.
async fn reopen(scene: &Scene, proof: &Evidence) {
	let mut attempt = Attempt::get(&scene.db(), proof.attempt_id).await.unwrap();
	attempt.status = "collecting_evidence".into();
	attempt.save(&scene.db()).await.unwrap();
}

#[tokio::test]
async fn a_person_decides_what_the_gate_holds() {
	let scene = Scene::new().await;
	let ada = scene.world.person("ada@example.com").await;
	// The gate never trusts a capture without a verified signature. Location
	// has no original to open, so a reviewer can decide it here.
	scene.ask_for_location().await;
	let proof = scene
		.accepted(&ada, |proof| {
			proof.kind = "location".into();
			proof.provenance_level = "basic".into();
		})
		.await;
	assert_eq!(
		scene.complete(&ada, &proof).await,
		AttemptStatus::PendingReview
	);
	scene.assert_held(&proof, "untrusted_capture").await;

	let staff = scene.world.person("staff@example.com").await;
	scene.world.grant_reviewer(&staff).await;
	scene
		.world
		.call(
			&staff.identity,
			ReviewAttempt {
				review_id: proof.id.to_string(),
				accept: true,
				note: "Checked with the venue.".into(),
			},
		)
		.await
		.unwrap();
	let attempt = Attempt::get(&scene.db(), proof.attempt_id).await.unwrap();
	assert_eq!(attempt.status, "verified");
	assert_eq!(scene.completions().await, 1);
}

#[tokio::test]
async fn an_iphones_key_is_not_taken_for_the_phone() {
	let scene = Scene::new().await;
	for index in 0..4 {
		let who = scene
			.world
			.person(&format!("iphone{index}@example.com"))
			.await;
		let proof = scene
			.accepted(&who, |proof| on_phone(proof, "secureEnclave"))
			.await;
		assert_eq!(scene.complete(&who, &proof).await, AttemptStatus::Verified);
	}
}

#[tokio::test]
async fn an_assessment_names_nobody() {
	let scene = Scene::new().await;
	let ada = scene.world.person("ada@example.com").await;
	let proof = scene
		.accepted(&ada, |proof| on_phone(proof, "strongBox"))
		.await;
	scene.complete(&ada, &proof).await;
	let [row] = scene.assessments().await.try_into().ok().unwrap();
	assert_eq!(
		(row.phase.as_str(), row.disposition.as_str(), row.score),
		("value_authorization", "allow", 0)
	);
	assert_eq!(row.policy_version, "verily-abuse-v2");
	let stored = format!("{} {} {}", row.assessment_key, row.signals, row.phase);
	for secret in [
		ada.account().to_string(),
		proof.attempt_id.to_string(),
		proof.id.to_string(),
		proof.sha256_digest.unwrap(),
		"one phone".to_owned(),
	] {
		assert!(!stored.contains(&secret));
	}
}

#[tokio::test]
async fn a_crowd_at_one_place_and_moment_waits_for_a_person() {
	crowd(&Scene::new().await).await;
}

/// The eighth account to check in at one place in the same two minutes.
async fn crowd(scene: &Scene) {
	scene.ask_for_location().await;
	for index in 0..8 {
		let who = scene
			.world
			.person(&format!("crowd{index}@example.com"))
			.await;
		let proof = scene
			.accepted(&who, |proof| {
				let place = r#"{"latitude":51.5007,"longitude":-0.1246,"accuracy_meters":5.0,"captured_at_ms":1}"#;
				proof.kind = "location".into();
				// Half of them carry the signature that is attached later.
				proof.capture_manifest = Some(if index % 2 == 0 {
					place.to_owned()
				} else {
					serde_json::json!({ "observation": place, "manifest_b64": "" }).to_string()
				});
			})
			.await;
		let status = scene.complete(&who, &proof).await;
		if index < 7 {
			assert_eq!(status, AttemptStatus::Verified);
		} else {
			assert_eq!(status, AttemptStatus::PendingReview);
			scene
				.assert_held(&proof, "location_time_concentration")
				.await;
		}
	}
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_abuse_test with PostGIS"]
async fn postgres_refuses_one_of_two_identical_recordings_sent_at_once() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_abuse_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let scene = Scene::on(world_on(db)).await;
	let ada = scene.world.person("ada@example.com").await;
	let bob = scene.world.person("bob@example.com").await;
	let (first, second) = tokio::join!(scene.submit(&ada), scene.submit(&bob));
	let decisions = [
		scene.decision(first.id).await,
		scene.decision(second.id).await,
	];
	assert_eq!(
		decisions.iter().filter(|one| **one == refused()).count(),
		1,
		"{decisions:?}"
	);

	crowd(&scene).await;
	for rewrite in [
		"UPDATE abuse_risk_assessments SET score = 0",
		"DELETE FROM abuse_risk_assessments",
	] {
		assert!(scene.db().run_script(rewrite).await.is_err(), "{rewrite}");
	}
}
