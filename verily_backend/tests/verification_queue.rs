//! Offline verification queue regressions on the backend's in-memory SQLite fixture.

mod support;

use chrono::Duration;
use chrono::Utc;
use support::World;
use support::world;
use verily_backend::ActionRow;
use verily_backend::Attempt;
use verily_backend::jobs::run_evidence_verification_sweep;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::EvidenceVerificationJobRow as Job;
use verily_backend::schema::NewAttempt;
use verily_backend::schema::NewEvidence;
use verily_backend::schema::NewEvidenceDecision;
use verily_backend::schema::NewEvidenceVerificationJobRow;

struct Queue {
	world: World,
	attempt: Attempt,
	requirement: String,
}

impl Queue {
	async fn new() -> Self {
		let world = world().await;
		world.seed().await;
		let participant = world.person("participant@example.com").await;
		let db = world.db.system("set up verification jobs");
		let action = ActionRow::query()
			.filter(|r| r.action_key.eq("seed-hyde-park-squats"))
			.one(&db)
			.await
			.unwrap();
		let requirement = verily_rewards::store::requirements(&action).unwrap()[0]
			.id
			.to_string();
		let attempt = NewAttempt {
			action_id: action.id,
			participant_id: participant.account(),
			period_key: "once".into(),
			idempotency_key: "verification".into(),
			status: "verifying".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: None,
			verified_at: None,
		}
		.insert(&db)
		.await
		.unwrap();
		Self {
			world,
			attempt,
			requirement,
		}
	}

	async fn insert(&self, key: &str, status: &str, attempt_count: i64) -> Job {
		let db = self.world.db.system("queue test evidence");
		let evidence = NewEvidence {
			attempt_id: self.attempt.id,
			requirement_key: key.into(),
			kind: "video".into(),
			storage_path: None,
			storage_version_id: None,
			mime_type: Some("video/mp4".into()),
			sha256_digest: Some(support::digest(42)),
			byte_length: None,
			provenance_level: "basic".into(),
			capture_manifest: None,
			capture_signature: None,
			capture_public_key: None,
			capture_key_id: None,
			capture_key_storage: None,
			measurement: None,
			captured_at: Utc::now(),
		}
		.insert(&db)
		.await
		.unwrap();
		NewEvidenceVerificationJobRow {
			attempt_id: self.attempt.id,
			evidence_id: evidence.id,
			status: status.into(),
			attempt_count,
			last_error_code: None,
		}
		.insert(&db)
		.await
		.unwrap()
	}

	async fn sweep(&self) -> Result<usize, leptoskit_db::DbError> {
		Box::pin(run_evidence_verification_sweep(
			&self.world.db,
			&self.world.backend,
		))
		.await
	}

	async fn block_settlement(&self) {
		self.world
			.db
			.run_script(
				"CREATE TRIGGER fail_settle BEFORE UPDATE ON attempts
			 BEGIN SELECT RAISE(ABORT, 'settlement unavailable'); END;",
			)
			.await
			.unwrap();
	}
}

#[tokio::test]
async fn older_ineligible_jobs_do_not_hide_queued_work() {
	let queue = Queue::new().await;
	for i in 0..30 {
		let (status, count) = [
			("completed", 1),
			("failed", 3),
			("running", 1),
			("queued", 3),
		][i % 4];
		queue.insert(&format!("old-{i}"), status, count).await;
	}
	let db = queue.world.db.system("check verification queue");
	Job::update()
		.set(|j| j.created_at, Utc::now() - Duration::days(1))
		.run(&db)
		.await
		.unwrap();
	let job = queue.insert(&queue.requirement, "queued", 0).await;
	assert_eq!(queue.sweep().await.unwrap(), 1);
	assert_eq!(Job::get(&db, job.id).await.unwrap().status, "completed");
	assert_eq!(
		Job::query()
			.filter(|j| j.status.eq("running"))
			.count(&db)
			.await
			.unwrap(),
		7
	);
	assert_eq!(
		Job::query()
			.filter(|j| j.status.eq("queued"))
			.count(&db)
			.await
			.unwrap(),
		7
	);
	assert_eq!(queue.sweep().await.unwrap(), 0);
}

#[tokio::test]
async fn settlement_rolls_back_and_retry_completes_once() {
	let queue = Queue::new().await;
	let db = queue.world.db.system("check settlement rollback");
	let job = queue.insert(&queue.requirement, "queued", 0).await;
	queue.block_settlement().await;
	assert!(queue.sweep().await.is_err());
	let failed = Job::get(&db, job.id).await.unwrap();
	assert_eq!(failed.status, "queued");
	assert_eq!(failed.attempt_count, 1);
	assert_eq!(failed.last_error_code.as_deref(), Some("settlement_failed"));
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 0);
	assert_eq!(
		Attempt::get(&db, job.attempt_id).await.unwrap().status,
		"verifying"
	);

	db.run_script("DROP TRIGGER fail_settle").await.unwrap();
	assert_eq!(queue.sweep().await.unwrap(), 1);
	assert_eq!(queue.sweep().await.unwrap(), 0);
	let completed = Job::get(&db, job.id).await.unwrap();
	assert_eq!(completed.status, "completed");
	assert_eq!(completed.attempt_count, 2);
	assert_eq!(completed.last_error_code, None);
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 1);
	assert_eq!(
		Attempt::get(&db, job.attempt_id).await.unwrap().status,
		"pending_review"
	);
}

#[tokio::test]
async fn last_abandoned_claim_gets_one_retry_and_stops_on_failure() {
	let queue = Queue::new().await;
	let db = queue.world.db.system("expire lease");
	let job = queue.insert(&queue.requirement, "running", 2).await;
	let started = async |minutes| {
		Job::update()
			.set(|j| j.updated_at, Utc::now() - Duration::minutes(minutes))
			.run(&db)
			.await
			.unwrap();
	};
	// A check may take ten minutes, and nobody may start it again meanwhile.
	started(11).await;
	assert_eq!(queue.sweep().await.unwrap(), 0);
	assert_eq!(Job::get(&db, job.id).await.unwrap().attempt_count, 2);
	started(13).await;
	queue.block_settlement().await;
	assert!(queue.sweep().await.is_err());
	assert_eq!(queue.sweep().await.unwrap(), 0);
	let failed = Job::get(&db, job.id).await.unwrap();
	assert_eq!(failed.status, "failed");
	assert_eq!(failed.attempt_count, 3);
	assert_eq!(failed.last_error_code.as_deref(), Some("settlement_failed"));
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 0);
}

#[tokio::test]
async fn concurrent_sweeps_share_one_claim_and_one_decision() {
	let queue = Queue::new().await;
	let db = queue.world.db.system("check claim count");
	let job = queue.insert(&queue.requirement, "queued", 0).await;
	let (left, right) = tokio::join!(queue.sweep(), queue.sweep());
	assert_eq!(left.unwrap() + right.unwrap(), 1);
	assert_eq!(Job::get(&db, job.id).await.unwrap().attempt_count, 1);
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 1);
}

#[tokio::test]
async fn an_expired_worker_cannot_finish_a_newer_claim() {
	let queue = Queue::new().await;
	let db = queue.world.db.system("simulate a replacement worker");
	let job = queue.insert(&queue.requirement, "queued", 0).await;
	// Advance ownership as soon as the original worker has claimed the job.
	db.run_script(
		"CREATE TRIGGER replace_worker AFTER UPDATE ON evidence_verification_jobs
		 WHEN NEW.status = 'running' AND NEW.attempt_count = 1
		 BEGIN
		    UPDATE evidence_verification_jobs SET attempt_count = 2 WHERE id = NEW.id;
		 END;",
	)
	.await
	.unwrap();
	assert_eq!(queue.sweep().await.unwrap(), 0);
	let current = Job::get(&db, job.id).await.unwrap();
	assert_eq!(current.attempt_count, 2);
	assert_eq!(current.status, "running");
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 0);
}

#[tokio::test]
async fn a_worker_cannot_replace_a_security_review_without_a_reviewer_id() {
	let queue = Queue::new().await;
	let db = queue.world.db.system("record a device risk decision");
	let job = queue.insert(&queue.requirement, "queued", 0).await;
	NewEvidenceDecision {
		evidence_id: job.evidence_id,
		status: "manual_review".into(),
		verifier_type: "google-play-integrity".into(),
		reason_code: "device_capture_risk".into(),
		summary: "Needs security review".into(),
		reviewed_by: None,
	}
	.insert(&db)
	.await
	.unwrap();
	assert_eq!(queue.sweep().await.unwrap(), 1);
	assert_eq!(
		EvidenceDecision::query()
			.one(&db)
			.await
			.unwrap()
			.reason_code,
		"device_capture_risk"
	);
	assert_eq!(Job::get(&db, job.id).await.unwrap().status, "completed");
}

#[tokio::test]
async fn an_open_attempt_does_not_let_a_worker_supersede_a_person() {
	let queue = Queue::new().await;
	let reviewer = queue.world.person("reviewer@example.com").await;
	queue.world.grant_reviewer(&reviewer).await;
	let db = queue.world.db.system("record human review");
	let job = queue.insert(&queue.requirement, "queued", 0).await;
	NewEvidenceDecision {
		evidence_id: job.evidence_id,
		status: "rejected".into(),
		verifier_type: "human-review".into(),
		reason_code: "manual_review_rejected".into(),
		summary: "Rejected".into(),
		reviewed_by: Some(reviewer.account()),
	}
	.insert(&db)
	.await
	.unwrap();
	assert_eq!(queue.sweep().await.unwrap(), 1);
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 1);
	assert_eq!(
		EvidenceDecision::query().one(&db).await.unwrap().status,
		"rejected"
	);
	assert_eq!(
		Attempt::get(&db, job.attempt_id).await.unwrap().status,
		"rejected",
		"the person's decision settles it"
	);
}
