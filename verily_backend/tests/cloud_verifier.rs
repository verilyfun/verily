//! What happens to a recording when the deployment's own verification service
//! doesn't answer. Nothing listens at the address, so nothing leaves the test.

mod support;

use std::sync::Arc;

use serde_json::Value;
use support::*;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_backend::jobs::run_evidence_verification_sweep;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::EvidenceVerificationJobRow;
use verily_backend::schema::EvidenceVerificationVoteRow;
use verily_backend::schema::InferenceReservationRow;
use verily_verification::Verification;
use verily_verification::storage::EvidenceStore;
use verily_verification::storage::StorageConfig;

const PRICE: i64 = 9000;

/// One finished recording on a server that may ask the service `calls` times
/// about it.
async fn sent(calls: u32) -> World {
	let settings = [
		("VERILY_MEDIA_VERIFIER_MODE", "cloud".to_owned()),
		(
			"VERILY_MEDIA_VERIFIER_URL",
			"https://127.0.0.1:9/verify".to_owned(),
		),
		("VERILY_MEDIA_VERIFIER_TOKEN", "a-secret".to_owned()),
		("VERILY_MEDIA_VERIFIER_TIMEOUT_SECONDS", "5".to_owned()),
		("VERILY_AI_COST_POLICY_VERSION", "test-costs-1".to_owned()),
		(
			"VERILY_AI_MODEL_MAX_COST_MICROS",
			format!("{}={PRICE}", verily_verification::cloud_verifier::COST_ID),
		),
		("VERILY_AI_MAX_CALLS_PER_ATTEMPT", calls.to_string()),
		("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "50000".to_owned()),
	]
	.map(|(name, value)| (name.to_owned(), value))
	.into();
	let mut world = world().await;
	let backend = Arc::get_mut(&mut world.backend.0).unwrap();
	backend.verification = Arc::new(Verification::from_env(&settings, false).unwrap());
	// A service of its own can only fetch evidence over HTTPS.
	backend.evidence_store = Arc::new(EvidenceStore::from_config(StorageConfig::Local {
		root: std::env::temp_dir().join(format!("verily-test-{}", uuid::Uuid::new_v4())),
		public_origin: "https://evidence.example.test".to_owned(),
	}));
	world.seed().await;
	let db = world.db.system("ask for a recording without a live word");
	let mut action = ActionRow::query()
		.filter(|row| row.action_key.eq("seed-book-market-hello"))
		.one(&db)
		.await
		.unwrap();
	let mut rules: Value = serde_json::from_str(&action.requirements_json).unwrap();
	rules[0]["draft"]["spokenChallengeRequired"] = Value::Bool(false);
	rules[0]["draft"]["verificationPrompt"] = "Verify that the person says hello.".into();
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
	world
		.call(
			&ada.identity,
			CompleteAttempt {
				attempt_id: attempt,
			},
		)
		.await
		.unwrap();
	world
}

/// Runs the recovery sweep, and returns where the check and the attempt are.
async fn sweep(world: &World) -> (String, Option<String>, String) {
	Box::pin(run_evidence_verification_sweep(&world.db, &world.backend))
		.await
		.unwrap();
	let db = world.db.system("read the check");
	let job = EvidenceVerificationJobRow::query().one(&db).await.unwrap();
	let attempt = Attempt::query().one(&db).await.unwrap();
	(job.status, job.last_error_code, attempt.status)
}

async fn newest_reason(world: &World) -> (String, String) {
	let row = EvidenceDecision::query()
		.order_by(|row| row.created_at.desc())
		.order_by(|row| row.id.desc())
		.first(&world.db.system("read the decision"))
		.await
		.unwrap()
		.unwrap();
	(row.status, row.reason_code)
}

#[tokio::test]
async fn a_silent_service_is_asked_three_times_and_then_a_person() {
	let world = sent(12).await;
	let unavailable = Some("cloud_verifier_unavailable".to_owned());
	for _ in 0..2 {
		assert_eq!(
			sweep(&world).await,
			("queued".into(), unavailable.clone(), "verifying".into())
		);
	}
	assert_eq!(
		sweep(&world).await,
		("completed".into(), None, "pending_review".into())
	);
	assert_eq!(
		newest_reason(&world).await,
		("manual_review".into(), "media_verifier_unavailable".into())
	);
	let db = world.db.system("read what the service was asked");
	let votes = EvidenceVerificationVoteRow::query().all(&db).await.unwrap();
	assert_eq!(votes.len(), 1);
	assert_eq!(votes[0].verdict, "failed");
	// Every question may have cost its full price.
	let reserved = InferenceReservationRow::query().all(&db).await.unwrap();
	assert_eq!(reserved.len(), 3);
	assert!(reserved.iter().all(|row| row.reserved_micros == PRICE));
}

#[tokio::test]
async fn a_used_budget_ends_the_questions() {
	let world = sent(1).await;
	assert_eq!(sweep(&world).await.0, "queued");
	assert_eq!(
		sweep(&world).await,
		("completed".into(), None, "pending_review".into())
	);
	assert_eq!(
		newest_reason(&world).await,
		(
			"manual_review".into(),
			"verification_budget_exhausted".into()
		)
	);
}
