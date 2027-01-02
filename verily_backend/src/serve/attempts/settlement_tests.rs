//! Exercise the pool path directly, without RPC serialization or live services.

use std::sync::Arc;
use std::time::Duration;

use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_auth::Mailbox;
use leptoskit_auth::RequestInfo;
use leptoskit_db::Db;
use leptoskit_db::Tx;

use super::*;
use crate::schema::Account;
use crate::schema::NewVerificationRequestRow;
use crate::schema::NewVerilyAppRow;
use crate::schema::RewardPayoutRow;
use crate::schema::VerilyAppWebhookDeliveryRow;

pub(crate) async fn fixture(db: &Db, limit: i64) -> (Backend, ActionRow, Auth) {
	let mut rewards = crate::rewards::mount_development().unwrap();
	rewards.review_threshold_atoms = i64::MAX;
	crate::seed_development(db, &rewards).await.unwrap();
	let backend = Backend::for_test(
		Arc::new(rewards),
		Arc::new(verily_verification::Verification::closed().unwrap()),
		None,
		None,
	);
	let auth = Auth::builder(db, Keys::single("test", [7; 32]))
		.mailer(Mailbox::new())
		.dev_sign_in()
		.on_sign_up::<Account>()
		.build()
		.unwrap();
	let mut action = ActionRow::query()
		.filter(|r| r.action_key.eq("seed-book-market-hello"))
		.one(db)
		.await
		.unwrap();
	action.max_verified_completions = Some(limit);
	action.save(db).await.unwrap();
	(backend, action, auth)
}

pub(crate) async fn accepted(db: &Db, auth: &Auth, action: &ActionRow, email: &str) -> Attempt {
	let participant = auth
		.dev_sign_in(email, &RequestInfo::default())
		.await
		.unwrap();
	let attempt = NewAttempt {
		action_id: action.id,
		participant_id: participant.signed_in().account,
		period_key: "once".into(),
		idempotency_key: format!("settlement-{}", action.id),
		status: "verifying".into(),
		verification_score: None,
		rejection_code: None,
		reward_outcome: None,
		submitted_at: None,
		verified_at: None,
	}
	.insert(db)
	.await
	.unwrap();
	let proof = NewEvidence {
		attempt_id: attempt.id,
		requirement_key: requirements(action).unwrap()[0].id.to_string(),
		kind: "audio".into(),
		storage_path: None,
		storage_version_id: None,
		mime_type: Some("audio/aac".into()),
		sha256_digest: Some("ab".repeat(32)),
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
	.insert(db)
	.await
	.unwrap();
	record_decision(
		db,
		proof.id,
		EvidenceDecisionStatus::Accepted,
		"test",
		"accepted",
		None,
		"Accepted",
	)
	.await
	.unwrap();
	attempt
}

async fn assert_one_win(db: &Db, winner: &Attempt) {
	let action = ActionRow::get(db, winner.action_id).await.unwrap();
	assert_eq!(action.verified_completions, 1);
	let pool = RewardPoolRow::query()
		.filter(|p| p.action_id.eq(action.id))
		.one(db)
		.await
		.unwrap();
	assert_eq!(pool.payouts_reserved, 1);
	let payouts = RewardPayoutRow::query().all(db).await.unwrap();
	assert_eq!(payouts.len(), 1);
	let payout = &payouts[0];
	assert_eq!(payout.attempt_id, winner.id.uuid());
	assert_eq!(payout.account_id, winner.participant_id.uuid());
	assert_eq!(payout.payout_index, 0);
	assert_eq!(
		payout.status,
		name(&verily_shared::RewardPayoutStatus::AwaitingWallet)
	);
}

#[tokio::test]
async fn stale_pool_retry_counts_reserves_and_notifies_once() {
	let db = leptoskit_db::testing::sqlite()
		.await
		.system("settlement test");
	let (backend, action, auth) = fixture(&db, 2).await;
	let mut first = accepted(&db, &auth, &action, "first@example.com").await;
	let mut retry = Attempt::get(&db, first.id).await.unwrap();
	let app = NewVerilyAppRow {
		owner_id: first.participant_id,
		name: "Partner".into(),
		slug: "partner".into(),
		webhook_url: Some("https://example.invalid/webhook".into()),
		legacy_webhook_secret: Some("test".into()),
		webhook_secret_version: 0,
		webhook_secret_rotated_at: None,
		webhook_key_id: None,
		active: true,
		rate_window_started_at: None,
		rate_window_count: 0,
	}
	.insert(&db)
	.await
	.unwrap();
	NewVerificationRequestRow {
		app_id: app.id,
		kind: "photo".into(),
		checks_content: false,
		instructions: None,
		place_latitude: None,
		place_longitude: None,
		place_radius_meters: None,
		spoken_challenge: false,
		share_evidence: false,
		redirect_uri: "https://example.invalid/done".into(),
		state: None,
		status: "accepted".into(),
		participant_id: Some(first.participant_id),
		subject: Some("vls_person".into()),
		action_id: Some(action.id),
		attempt_id: Some(first.id),
		accepted_at: Some(Utc::now()),
		code_hash: None,
		code_expires_at: None,
		code_used_at: None,
		completed_at: None,
		expires_at: Utc::now() + chrono::Duration::hours(1),
	}
	.insert(&db)
	.await
	.unwrap();
	assert_eq!(
		settle(&db, &backend, &mut first).await.unwrap(),
		AttemptStatus::Verified
	);
	let saved = Attempt::get(&db, first.id).await.unwrap();
	assert_eq!(
		settle(&db, &backend, &mut retry).await.unwrap(),
		AttemptStatus::Verified
	);
	assert_eq!(retry.verified_at, saved.verified_at);
	assert_eq!(retry.reward_outcome.as_deref(), Some("won"));
	assert_one_win(&db, &first).await;
	let deliveries = VerilyAppWebhookDeliveryRow::query().all(&db).await.unwrap();
	assert_eq!(deliveries.len(), 1);
	assert_eq!(deliveries[0].event_type, "verification_request.completed");
}

#[tokio::test]
async fn pool_settlement_rolls_back_capacity_and_payout_on_attempt_failure() {
	let db = leptoskit_db::testing::sqlite()
		.await
		.system("settlement test");
	let (backend, action, auth) = fixture(&db, 1).await;
	let mut attempt = accepted(&db, &auth, &action, "first@example.com").await;
	db.run_script(
		"CREATE TRIGGER fail_settle BEFORE UPDATE ON attempts
		 BEGIN SELECT RAISE(ABORT, 'settlement unavailable'); END;",
	)
	.await
	.unwrap();
	assert!(settle(&db, &backend, &mut attempt).await.is_err());
	assert_eq!(
		ActionRow::get(&db, action.id)
			.await
			.unwrap()
			.verified_completions,
		0
	);
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 0);
	db.run_script("DROP TRIGGER fail_settle").await.unwrap();
	assert_eq!(
		settle(&db, &backend, &mut attempt).await.unwrap(),
		AttemptStatus::Verified
	);
	assert_one_win(&db, &attempt).await;
}

/// The empty database at `VERILY_TEST_POSTGRES_URL`, which has to have this name.
async fn postgres(name: &str) -> Db {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), format!("/{name}"));
	assert!(parsed.query().is_none());
	let db = Db::connect(&url).await.unwrap().system("settlement test");
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(crate::POSTGRES_MIGRATIONS).await.unwrap();
	db
}

/// Holds this commit until another transaction actually waits on it.
async fn commit_once_awaited(tx: Tx) {
	tokio::time::timeout(Duration::from_secs(5), async {
		loop {
			let waiting = tx
				.fetch(Statement::new(
					"SELECT 1 FROM pg_locks WHERE NOT granted
					 AND pg_backend_pid() = ANY(pg_blocking_pids(pid)) LIMIT 1",
					vec![],
				))
				.await
				.unwrap();
			if !waiting.is_empty() {
				break;
			}
			tokio::task::yield_now().await;
		}
	})
	.await
	.expect("another transaction must wait on the first");
	tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_settlement_test with PostGIS"]
async fn postgres_competing_attempts_share_the_last_slot() {
	let db = postgres("verily_settlement_test").await;
	let (backend, action, auth) = fixture(&db, 1).await;
	let mut winner = accepted(&db, &auth, &action, "first@example.com").await;
	let mut other = accepted(&db, &auth, &action, "other@example.com").await;
	let tx = db.begin().await.unwrap();
	assert_eq!(
		settle(&tx, &backend, &mut winner).await.unwrap(),
		AttemptStatus::Verified
	);

	let other_settles = Box::pin(settle(&db, &backend, &mut other));
	let (result, ()) = tokio::join!(other_settles, commit_once_awaited(tx));
	assert_eq!(result.unwrap(), AttemptStatus::CapacityReached);
	let saved = Attempt::get(&db, other.id).await.unwrap();
	assert_eq!(saved.status, "capacity_reached");
	assert!(saved.verified_at.is_none() && saved.reward_outcome.is_none());
	assert_one_win(&db, &winner).await;
}

/// Two sweeps settle two attempts of one person, neither in a serializable
/// transaction. The second finds the email that the first has noted.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_result_mail_test with PostGIS"]
async fn postgres_notes_one_email_for_results_that_come_at_once() {
	let db = postgres("verily_result_mail_test").await;
	let (backend, action, auth) = fixture(&db, 2).await;
	let squats = ActionRow::query()
		.filter(|row| row.action_key.eq("seed-hyde-park-squats"))
		.one(&db)
		.await
		.unwrap();
	let mut first = accepted(&db, &auth, &action, "ada@example.com").await;
	let mut second = accepted(&db, &auth, &squats, "ada@example.com").await;
	assert_eq!(first.participant_id, second.participant_id);
	let refused = newest(&db, &second).await.evidence_id;
	record_decision(
		&db,
		refused,
		EvidenceDecisionStatus::Rejected,
		"test",
		"rejected",
		None,
		"Rejected",
	)
	.await
	.unwrap();
	for attempt in [&first, &second] {
		let arrived = Statement::new(
			"UPDATE evidence SET submitted_at = $1 WHERE attempt_id = $2",
			vec![
				Value::Timestamp(Utc::now() - STILL_LOOKING),
				Value::Uuid(attempt.id.uuid()),
			],
		);
		assert_eq!(db.execute(arrived).await.unwrap(), 1);
	}
	let tx = db.begin().await.unwrap();
	assert_eq!(
		settle(&tx, &backend, &mut first).await.unwrap(),
		AttemptStatus::Verified
	);
	let noted = Account::get(&tx, first.participant_id).await.unwrap();
	assert!(noted.results_email_at.is_some());
	let second_settles = Box::pin(settle(&db, &backend, &mut second));
	let (result, ()) = tokio::join!(second_settles, commit_once_awaited(tx));
	assert_eq!(result.unwrap(), AttemptStatus::Rejected);
	let after = Account::get(&db, first.participant_id).await.unwrap();
	assert_eq!(after.results_email_at, noted.results_email_at);
}

/// The newest decision on the attempt's only proof.
async fn newest(db: &Db, attempt: &Attempt) -> EvidenceDecision {
	let proof = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.one(db)
		.await
		.unwrap();
	decision_history(proof.id).first(db).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_large_reward_waits_for_a_reviewer_before_anything_is_reserved() {
	let db = leptoskit_db::testing::sqlite()
		.await
		.system("large reward test");
	let (mut backend, action, auth) = fixture(&db, 5).await;
	let mut rewards = crate::rewards::mount_development().unwrap();
	rewards.review_threshold_atoms = 0;
	backend.rewards = Arc::new(rewards);
	let mut attempt = accepted(&db, &auth, &action, "winner@example.com").await;
	assert_eq!(
		settle(&db, &backend, &mut attempt).await.unwrap(),
		AttemptStatus::PendingReview
	);
	let hold = newest(&db, &attempt).await;
	assert_eq!(
		(hold.status.as_str(), hold.reason_code.as_str()),
		("manual_review", "high_value_payout_review")
	);
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 0);
	let action = ActionRow::get(&db, action.id).await.unwrap();
	assert_eq!(action.verified_completions, 0);

	// A creator's word does not release it; a reviewer's does.
	let person = |email: &'static str| {
		let auth = &auth;
		async move {
			auth.dev_sign_in(email, &RequestInfo::default())
				.await
				.unwrap()
				.signed_in()
				.account
		}
	};
	let reviewer = person("staff@example.com").await;
	crate::serve::grant_reviewer(&db, reviewer).await.unwrap();
	for (decided_by, status) in [
		(
			person("creator@example.com").await,
			AttemptStatus::PendingReview,
		),
		(reviewer, AttemptStatus::Verified),
	] {
		record_decision(
			&db,
			hold.evidence_id,
			EvidenceDecisionStatus::Accepted,
			"human-review",
			"manual_review_accepted",
			Some(decided_by),
			"Looks right.",
		)
		.await
		.unwrap();
		assert_eq!(settle(&db, &backend, &mut attempt).await.unwrap(), status);
	}
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 1);
}

#[tokio::test]
async fn nobody_waits_for_a_reviewer_once_the_last_large_reward_is_gone() {
	let db = leptoskit_db::testing::sqlite()
		.await
		.system("last large reward test");
	let (mut backend, action, auth) = fixture(&db, 5).await;
	let mut rewards = crate::rewards::mount_development().unwrap();
	rewards.review_threshold_atoms = 0;
	backend.rewards = Arc::new(rewards);
	let mut pool = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action.id))
		.one(&db)
		.await
		.unwrap();
	pool.payouts_reserved = pool.max_payouts - 1;
	pool.save(&db).await.unwrap();
	let mut first = accepted(&db, &auth, &action, "first@example.com").await;
	let mut second = accepted(&db, &auth, &action, "second@example.com").await;
	for attempt in [&mut first, &mut second] {
		// Settling twice asks for a reviewer once.
		for _ in 0..2 {
			assert_eq!(
				settle(&db, &backend, attempt).await.unwrap(),
				AttemptStatus::PendingReview
			);
		}
	}
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 4);
	let sweep = || crate::serve::settle_lost_rewards(&db, &backend);
	assert_eq!(sweep().await.unwrap(), 0);

	let reviewer = auth
		.dev_sign_in("staff@example.com", &RequestInfo::default())
		.await
		.unwrap()
		.signed_in()
		.account;
	crate::serve::grant_reviewer(&db, reviewer).await.unwrap();
	record_decision(
		&db,
		newest(&db, &first).await.evidence_id,
		EvidenceDecisionStatus::Accepted,
		"human-review",
		"manual_review_accepted",
		Some(reviewer),
		"Looks right.",
	)
	.await
	.unwrap();
	assert_eq!(
		settle(&db, &backend, &mut first).await.unwrap(),
		AttemptStatus::Verified
	);
	assert_eq!(first.reward_outcome.as_deref(), Some("won"));

	assert_eq!(sweep().await.unwrap(), 1);
	let second = Attempt::get(&db, second.id).await.unwrap();
	assert_eq!(second.status, "verified");
	assert_eq!(second.reward_outcome.as_deref(), Some("pool_empty"));
	assert_eq!(sweep().await.unwrap(), 0);
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 1);
}

#[tokio::test]
async fn a_large_reward_that_cannot_be_won_holds_nobody_up() {
	let db = leptoskit_db::testing::sqlite()
		.await
		.system("spent reward test");
	let (mut backend, action, auth) = fixture(&db, 5).await;
	let mut rewards = crate::rewards::mount_development().unwrap();
	rewards.review_threshold_atoms = 0;
	backend.rewards = Arc::new(rewards);
	let mut pool = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action.id))
		.one(&db)
		.await
		.unwrap();
	pool.payouts_reserved = pool.max_payouts;
	pool.save(&db).await.unwrap();
	let mut attempt = accepted(&db, &auth, &action, "late@example.com").await;
	assert_eq!(
		settle(&db, &backend, &mut attempt).await.unwrap(),
		AttemptStatus::Verified
	);
	assert_eq!(attempt.reward_outcome.as_deref(), Some("pool_empty"));
}

#[tokio::test]
async fn a_large_reward_that_ended_waits_only_for_proof_sent_in_time() {
	let db = leptoskit_db::testing::sqlite()
		.await
		.system("ended reward test");
	let (mut backend, action, auth) = fixture(&db, 5).await;
	let mut rewards = crate::rewards::mount_development().unwrap();
	rewards.review_threshold_atoms = 0;
	backend.rewards = Arc::new(rewards);
	let mut in_time = accepted(&db, &auth, &action, "in-time@example.com").await;
	let mut pool = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action.id))
		.one(&db)
		.await
		.unwrap();
	"ended".clone_into(&mut pool.status);
	pool.expires_at = Utc::now();
	pool.refund_after = pool.expires_at + chrono::Duration::days(3);
	pool.save(&db).await.unwrap();
	tokio::time::sleep(Duration::from_millis(5)).await;
	let mut late = accepted(&db, &auth, &action, "late@example.com").await;

	// It can still win, so a person looks before it is paid.
	assert_eq!(
		settle(&db, &backend, &mut in_time).await.unwrap(),
		AttemptStatus::PendingReview
	);
	assert_eq!(
		newest(&db, &in_time).await.reason_code,
		"high_value_payout_review"
	);
	assert_eq!(
		settle(&db, &backend, &mut late).await.unwrap(),
		AttemptStatus::Verified
	);
	assert_eq!(late.reward_outcome.as_deref(), Some("pool_closed"));
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 0);
}
