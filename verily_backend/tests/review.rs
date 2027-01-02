//! A person deciding proof, the payout that follows, and appeals.

#![allow(
	clippy::assert_is_empty,
	clippy::too_many_lines,
	clippy::similar_names,
	reason = "tests read best as one story per scenario"
)]

mod support;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::SeqCst;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_auth::Mail;
use leptoskit_auth::MailError;
use leptoskit_auth::MailFuture;
use leptoskit_auth::Mailbox;
use leptoskit_auth::Mailer;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Timestamp;
use leptoskit_db::Value;
use leptoskit_rpc::server::jobs::JobRow;
use leptoskit_rpc::server::jobs::JobState;
use leptoskit_rpc::testing::TestJobs;
use solana_kit_core::crypto::Keypair;
use support::*;
use tokio::sync::Notify;
use uuid::Uuid;
use verily_api::ActionFilter;
use verily_api::AppealItem;
use verily_api::AppealStatus;
use verily_api::AttemptStatus;
use verily_api::EmailSetting;
use verily_api::PayoutStatus;
use verily_api::ProofKind;
use verily_api::ProofMeasurement;
use verily_api::ProofNeed;
use verily_api::ProofReason;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CanReview;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::CountWaitingAppeals;
use verily_app::ops::CreateWalletLinkChallenge;
use verily_app::ops::GetAction;
use verily_app::ops::GetAppealEmails;
use verily_app::ops::GetAppealProof;
use verily_app::ops::GetResultEmails;
use verily_app::ops::LinkPayoutWallet;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::ListMyAppeals;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::ListMyPayouts;
use verily_app::ops::ListReviewAppeals;
use verily_app::ops::ListReviewQueue;
use verily_app::ops::ResolveAppeal;
use verily_app::ops::ReviewAttempt;
use verily_app::ops::SetAppealEmails;
use verily_app::ops::SetResultEmails;
use verily_app::ops::SubmitAppeal;
use verily_app::ops::SubmitLiveProof;
use verily_backend::jobs::appeal_mail::tell_creator;
use verily_backend::jobs::result_mail::tell_participant;
use verily_backend::jobs::run_payout_recovery_sweep;
use verily_backend::jobs::wallet_mail::queue_wallet_reminders;
use verily_backend::jobs::wallet_mail::tell_winner;
use verily_backend::schema::Account;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Appeal;
use verily_backend::schema::AppealResolutionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::CaptureWindowRow;
use verily_backend::schema::Evidence;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::NewAppeal;
use verily_backend::schema::NewAppealResolutionRow;
use verily_backend::schema::NewAttempt;
use verily_backend::schema::NewEvidence;
use verily_backend::schema::NewEvidenceDecision;
use verily_backend::schema::NewModerationCaseRow;
use verily_backend::schema::Reviewer;
use verily_backend::schema::RewardPayoutRow;
use verily_backend::schema::RewardPoolRow;
use verily_rewards::Rewards;
use verily_rewards::RewardsError;
use verily_rewards::schema::NewRewardPayoutRow;
use verily_rewards::store::accept_review;
use verily_rewards::store::release_payout;
use verily_rewards::store::reserve_payout;
use verily_shared::RewardPayoutStatus;

/// `who` does the seeded action titled with `needle` and sends every proof,
/// so it waits for a person. Returns the attempt id.
async fn pending_attempt(world: &World, who: &Person, needle: &str) -> String {
	submit_attempt(world, who, needle, true).await
}

async fn submit_attempt(world: &World, who: &Person, needle: &str, upload_media: bool) -> String {
	let (attempt_id, proofs) = begin(world, who, needle).await;
	for (index, proof) in (1..).zip(&proofs) {
		let bytes = upload_media.then(|| media_type(proof.kind)).flatten();
		send_proof(world, who, &attempt_id, proof, bytes.ok_or(index)).await;
	}
	let outcome = world
		.call(
			&who.identity,
			CompleteAttempt {
				attempt_id: attempt_id.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(outcome.status, AttemptStatus::PendingReview);
	attempt_id
}

/// `who` starts the seeded action titled with `needle`, or goes on with it.
/// Returns the attempt's id and what the action asks for.
async fn begin(world: &World, who: &Person, needle: &str) -> (String, Vec<ProofNeed>) {
	let cards = world
		.call(
			&who.identity,
			ListAvailableActions {
				filter: ActionFilter::All,
				latitude: None,
				longitude: None,
			},
		)
		.await
		.unwrap();
	let card = cards
		.into_iter()
		.find(|card| card.title.contains(needle))
		.unwrap();
	let detail = world
		.call(
			&who.identity,
			GetAction {
				action_id: card.id.clone(),
			},
		)
		.await
		.unwrap();
	let opened = world
		.call(&who.identity, BeginAttempt { action_id: card.id })
		.await
		.unwrap();
	(opened.attempt_id, detail.proofs)
}

/// Sends `proof` as a file of the given type, or as a digest of its own.
async fn send_proof(
	world: &World,
	who: &Person,
	attempt_id: &str,
	proof: &ProofNeed,
	sent: Result<&str, u8>,
) {
	world
		.call(
			&who.identity,
			BeginCapture {
				attempt_id: attempt_id.to_owned(),
				requirement_id: proof.id.clone(),
			},
		)
		.await
		.unwrap();
	match sent {
		Ok(mime) => {
			world
				.submit_review_media(who, attempt_id, &proof.id, mime)
				.await;
		}
		Err(byte) => {
			world
				.call(
					&who.identity,
					SubmitLiveProof {
						attempt_id: attempt_id.to_owned(),
						requirement_id: proof.id.clone(),
						digest_hex: digest(byte),
					},
				)
				.await
				.unwrap();
		}
	}
}

fn media_type(kind: ProofKind) -> Option<&'static str> {
	match kind {
		ProofKind::Photo => Some("image/jpeg"),
		ProofKind::Audio => Some("audio/mp4"),
		ProofKind::Video => Some("video/mp4"),
		_ => None,
	}
}

fn review(id: &str, accept: bool, note: &str) -> ReviewAttempt {
	ReviewAttempt {
		review_id: id.to_owned(),
		accept,
		note: note.to_owned(),
	}
}

async fn status(world: &World, who: &Person) -> AttemptStatus {
	world.call(&who.identity, ListMyAttempts {}).await.unwrap()[0].status
}

#[tokio::test]
async fn only_a_reviewer_is_told_about_the_queue() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	assert!(!world.call(&ada.identity, CanReview {}).await.unwrap());
	assert!(world.call(&rex.identity, CanReview {}).await.unwrap());
	assert_unauthorized(world.call(&world.anonymous(), CanReview {}).await);
}

#[tokio::test]
async fn nobody_signed_out_reviews_or_appeals() {
	let world = world().await;
	let nobody = world.anonymous();
	assert_unauthorized(world.call(&nobody, ListReviewQueue {}).await);
	assert_unauthorized(
		world
			.call(
				&nobody,
				review(&uuid::Uuid::new_v4().to_string(), true, "looks right"),
			)
			.await,
	);
	assert_unauthorized(
		world
			.call(
				&nobody,
				SubmitAppeal {
					attempt_id: uuid::Uuid::new_v4().to_string(),
					reason: "please look again".to_owned(),
				},
			)
			.await,
	);
}

#[tokio::test]
async fn a_reviewer_is_told_the_word_in_the_recording_and_not_a_later_one() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let attempt = pending_attempt(&world, &ada, "squats").await;
	let db = world.db.system("read the recorded word");
	let bound = verily_backend::schema::SpokenChallengeRow::query()
		.one(&db)
		.await
		.unwrap();
	assert!(bound.bound_at.is_some());
	verily_backend::schema::NewSpokenChallengeRow {
		attempt_id: leptoskit_db::Id::from_uuid(attempt.parse().unwrap()),
		participant_id: ada.account(),
		requirement_id: bound.requirement_id.clone(),
		word: "never-recorded".into(),
		issued_at: chrono::Utc::now(),
		expires_at: chrono::Utc::now() + chrono::Duration::minutes(5),
		bound_at: None,
	}
	.insert(&db)
	.await
	.unwrap();

	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	let recording = queue
		.iter()
		.find(|row| row.kind == ProofKind::Video)
		.unwrap();
	assert_eq!(recording.spoken_word.as_deref(), Some(bound.word.as_str()));
	assert!(!recording.instructions.is_empty());
}

#[tokio::test]
async fn only_reviewers_see_the_queue_and_never_their_own_proof() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	pending_attempt(&world, &ada, "Westminster").await;

	// Not a reviewer: nothing to decide, and deciding is refused.
	assert!(
		world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap()
			.is_empty()
	);
	let probe = uuid::Uuid::new_v4().to_string();
	assert_forbidden(
		world
			.call(&rex.identity, review(&probe, true, "fine"))
			.await,
		"notReviewer",
	);

	world.grant_reviewer(&rex).await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2, "both proofs wait for a person");
	for row in &queue {
		let reason = if row.kind == ProofKind::Photo {
			"verifier_unavailable"
		} else {
			"needs_review"
		};
		assert_eq!(row.reason, reason);
	}
	assert!(queue.iter().all(|row| row.action.contains("Westminster")));
	assert!(queue.iter().all(|row| !row.instructions.is_empty()));
	assert!(queue.iter().all(|row| row.spoken_word.is_none()));
	assert!(queue.iter().any(|row| row.kind == ProofKind::Photo));
	assert!(queue.iter().any(|row| row.kind == ProofKind::Presence));
	let location = queue
		.iter()
		.find(|row| row.kind == ProofKind::Presence)
		.unwrap();
	assert!(location.media_review_url.is_none());
	assert!(location.media_expires_at_ms.is_none());
	assert_eq!(queue[0].creator, "Verily Field Notes");
	let json = serde_json::to_string(&queue).unwrap();
	for leak in ["manual-review", "media_verifier", "sha", &digest(1)] {
		assert!(!json.contains(leak), "{leak} appeared in a review row");
	}

	// A reviewer's own proof is not theirs to decide.
	world.grant_reviewer(&ada).await;
	assert!(
		world
			.call(&ada.identity, ListReviewQueue {})
			.await
			.unwrap()
			.is_empty()
	);
	assert_forbidden(
		world
			.call(&ada.identity, review(&queue[0].id, true, "mine is fine"))
			.await,
		"ownProof",
	);
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
}

#[tokio::test]
async fn a_review_link_names_only_the_pinned_version_and_expires_in_five_minutes() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "Ten squats").await;
	let evidence = verily_backend::schema::Evidence::query()
		.first(&world.db.system("read the pinned version for a test"))
		.await
		.unwrap()
		.unwrap();
	let path = evidence.storage_path.unwrap();
	let version = evidence.storage_version_id.unwrap();
	let store = &world.backend.0.evidence_store;
	let verily_verification::storage::EvidenceStore::Local(local) = store.as_ref() else {
		panic!("expected local storage");
	};
	let (other, _) = local
		.put_bytes(&path, "video/mp4", b"newer version")
		.unwrap();
	assert_ne!(other, version);
	let before = chrono::Utc::now().timestamp_millis();
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	let after = chrono::Utc::now().timestamp_millis();
	assert_eq!(queue.len(), 1);
	let row = &queue[0];
	assert_eq!(row.kind, ProofKind::Video);
	let link = row
		.media_review_url
		.as_deref()
		.unwrap()
		.parse::<leptoskit_axum::axum::http::Uri>()
		.unwrap();
	assert_eq!(link.path(), format!("/_verily/local-evidence/{path}"));
	let grant = leptoskit_axum::axum::extract::Query::try_from_uri(&link).unwrap();
	let expires =
		chrono::DateTime::from_timestamp_millis(row.media_expires_at_ms.unwrap()).unwrap();
	assert_eq!(
		local.clone().authorized_version(
			&path,
			&grant.0,
			expires - chrono::Duration::milliseconds(1)
		),
		Some(version.as_str())
	);
	assert_eq!(local.authorized_version(&path, &grant.0, expires), None);
	assert!(!format!("{row:?}").contains(&version));
	assert!((before + 300_000..=after + 300_000).contains(&row.media_expires_at_ms.unwrap()));

	// An outstanding link and a different version cannot stand in for deleted proof.
	store.delete_version(&path, &version).await.unwrap();
	for accept in [true, false] {
		assert_conflict(
			world
				.call(&rex.identity, review(&row.id, accept, "Seen it."))
				.await,
			"reviewMediaUnavailable",
		);
	}
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
}

#[tokio::test]
async fn a_changed_digest_cannot_clear_review_through_a_worker_or_reviewer() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "book market").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	let db = world
		.db
		.system("simulate a mismatch with the stored original");
	let mut proof = Evidence::query().one(&db).await.unwrap();
	proof.sha256_digest = Some(digest(42));
	proof.save(&db).await.unwrap();
	assert_eq!(
		Box::pin(verily_backend::jobs::run_evidence_verification_sweep(
			&world.db,
			&world.backend
		))
		.await
		.unwrap(),
		1
	);
	assert!(
		EvidenceDecision::query()
			.filter(|d| d.status.eq("manual_review") & d.reason_code.eq("media_unavailable"))
			.exists(&db)
			.await
			.unwrap()
	);
	assert_conflict(
		world
			.call(&rex.identity, review(&queue[0].id, true, "Checked."))
			.await,
		"reviewMediaUnavailable",
	);
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
	assert_eq!(RewardPayoutRow::query().count(&db).await.unwrap(), 0);
}

#[tokio::test]
async fn a_closed_reviewer_cannot_refresh_or_use_a_private_queue_entry() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "book market").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert!(queue[0].media_review_url.is_some());
	NewAccountClosureRow {
		account_id: rex.account(),
	}
	.insert(&world.db.system("simulate a stale reviewer session"))
	.await
	.unwrap();
	assert_forbidden(
		world.call(&rex.identity, ListReviewQueue {}).await,
		"accountClosed",
	);
	assert_forbidden(
		world
			.call(&rex.identity, review(&queue[0].id, true, "Seen."))
			.await,
		"accountClosed",
	);
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
}

#[tokio::test]
async fn a_digest_without_media_is_never_enough_for_a_review_decision() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	submit_attempt(&world, &ada, "book market", false).await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	let row = &queue[0];
	assert_eq!(row.kind, ProofKind::Audio);
	assert!(row.media_review_url.is_none());
	assert!(row.media_expires_at_ms.is_none());
	for accept in [true, false] {
		assert_conflict(
			world
				.call(&rex.identity, review(&row.id, accept, "Heard it."))
				.await,
			"reviewMediaUnavailable",
		);
	}
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
}

#[tokio::test]
async fn a_person_accepting_every_proof_verifies_and_reserves_the_payout() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "Westminster").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();

	for bad in ["", "   ", "invalid\0note", &"a".repeat(501)] {
		assert_invalid(
			world
				.call(&rex.identity, review(&queue[0].id, true, bad))
				.await,
			"reviewNote",
		);
	}
	assert_not_found(
		world
			.call(
				&rex.identity,
				review(&uuid::Uuid::new_v4().to_string(), true, "fine"),
			)
			.await,
	);

	assert!(
		world
			.call(
				&rex.identity,
				review(&queue[0].id, true, "The river is in frame.")
			)
			.await
			.unwrap()
			.saved
	);
	assert_eq!(
		status(&world, &ada).await,
		AttemptStatus::PendingReview,
		"one proof still waits"
	);
	assert_conflict(
		world
			.call(
				&rex.identity,
				review(&queue[0].id, false, "changed my mind"),
			)
			.await,
		"reviewClosed",
	);
	world
		.call(&rex.identity, review(&queue[1].id, true, "On the bridge."))
		.await
		.unwrap();
	assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	assert!(
		world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap()
			.is_empty()
	);

	// The 2 USDC pool reserved a payout. Nothing marks it released: there is
	// no wallet, and a release only ever comes from chain state.
	let payouts = world.call(&ada.identity, ListMyPayouts {}).await.unwrap();
	assert_eq!(payouts.len(), 1);
	assert_eq!(payouts[0].amount_label, "2 USDC");
	assert_eq!(payouts[0].status, PayoutStatus::AwaitingWallet);
	assert!(
		world
			.call(&rex.identity, ListMyPayouts {})
			.await
			.unwrap()
			.is_empty()
	);
}

#[tokio::test]
async fn a_rejection_can_be_appealed_once_by_its_participant() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	let eve = world.person("eve@example.com").await;
	world.grant_reviewer(&rex).await;
	let attempt = pending_attempt(&world, &ada, "book market").await;
	let appeal = |reason: &str| SubmitAppeal {
		attempt_id: attempt.clone(),
		reason: reason.to_owned(),
	};
	assert_eq!(
		world.call(&ada.identity, ListMyAttempts {}).await.unwrap()[0].appeal,
		AppealStatus::Unavailable
	);
	assert!(
		world
			.call(&eve.identity, ListMyAttempts {})
			.await
			.unwrap()
			.is_empty()
	);

	assert_invalid(
		world.call(&ada.identity, appeal("not yet rejected")).await,
		"notRejected",
	);

	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 1);
	world
		.call(
			&rex.identity,
			review(&queue[0].id, false, "The word is not audible."),
		)
		.await
		.unwrap();
	let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(mine[0].status, AttemptStatus::Rejected);
	assert_eq!(mine[0].appeal, AppealStatus::Available);
	// The reviewer's own note stays with the reviewers.
	assert_eq!(mine[0].reason, Some(ProofReason::NotShown));
	assert!(
		world
			.call(&ada.identity, ListMyPayouts {})
			.await
			.unwrap()
			.is_empty()
	);

	assert_not_found(world.call(&eve.identity, appeal("let me appeal it")).await);
	for bad in ["", "  ", &"a".repeat(1001), "please\u{0}look"] {
		assert_invalid(world.call(&ada.identity, appeal(bad)).await, "appealReason");
	}
	let receipt = world
		.call(
			&ada.identity,
			appeal("I said it clearly; please listen again."),
		)
		.await
		.unwrap();
	assert!(!receipt.id.is_empty());
	assert_eq!(
		world.call(&ada.identity, ListMyAttempts {}).await.unwrap()[0].appeal,
		AppealStatus::Pending
	);
	assert!(
		world
			.call(&eve.identity, ListMyAttempts {})
			.await
			.unwrap()
			.is_empty()
	);
	assert_conflict(
		world.call(&ada.identity, appeal("once more")).await,
		"alreadyAppealed",
	);
	for (stored, expected) in [
		("upheld", AppealStatus::Rejected),
		("overturned", AppealStatus::Accepted),
	] {
		Appeal::update()
			.filter(|row| {
				row.id
					.eq(leptoskit_db::Id::from_uuid(receipt.id.parse().unwrap()))
			})
			.set(|row| row.status, stored.to_owned())
			.run(&world.db.system("test appeal outcome"))
			.await
			.unwrap();
		assert_eq!(
			world.call(&ada.identity, ListMyAttempts {}).await.unwrap()[0].appeal,
			expected
		);
		assert_conflict(
			world.call(&ada.identity, appeal("another request")).await,
			"alreadyAppealed",
		);
	}
}

/// A recording that a reviewer refused `ago`, long after it came in. With its
/// participant, the reviewer and the attempt.
async fn refused_recording(ago: chrono::Duration) -> (World, Person, Person, String) {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let attempt = pending_attempt(&world, &ada, "squats").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	world
		.call(
			&rex.identity,
			review(&queue[0].id, false, "Too few squats."),
		)
		.await
		.unwrap();
	let db = world.db.system("let time pass in a test");
	let now = chrono::Utc::now();
	EvidenceDecision::update()
		.set(|row| row.created_at, now - ago)
		.run(&db)
		.await
		.unwrap();
	Evidence::update()
		.set(|row| row.submitted_at, now - chrono::Duration::days(60))
		.run(&db)
		.await
		.unwrap();
	Attempt::update()
		.set(
			|row| row.submitted_at,
			Some(now - chrono::Duration::days(60)),
		)
		.run(&db)
		.await
		.unwrap();
	(world, ada, rex, attempt)
}

/// How many files the clean-up deletes now.
async fn cleaned_up(world: &World) -> usize {
	verily_backend::jobs::run_evidence_retention_sweep(&world.db, &world.backend)
		.await
		.unwrap()
}

#[tokio::test]
async fn a_refusal_can_be_appealed_for_a_week_and_its_proof_stays_as_long() {
	let week = chrono::Duration::days(7);
	let hour = chrono::Duration::hours(1);
	let minute = chrono::Duration::minutes(1);
	for (ago, open, deleted) in [
		(week - minute, true, 0),
		(week, false, 0),
		// An appeal that was sent just in time can be stored a little later.
		(week + hour - minute, false, 0),
		(week + hour, false, 1),
	] {
		let (world, ada, _, attempt) = refused_recording(ago).await;
		let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
		let until: chrono::DateTime<chrono::Utc> =
			mine[0].appeal_until.as_deref().unwrap().parse().unwrap();
		assert_eq!(until > chrono::Utc::now(), open);
		assert_eq!(mine[0].appeal == AppealStatus::Available, open);
		assert_eq!(cleaned_up(&world).await, deleted, "{ago}");
		let sent = world
			.call(
				&ada.identity,
				SubmitAppeal {
					attempt_id: attempt,
					reason: "All ten are in the second half.".to_owned(),
				},
			)
			.await;
		if open {
			sent.unwrap();
			let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
			assert_eq!(mine[0].appeal, AppealStatus::Pending);
			assert_eq!(mine[0].appeal_until, None);
		} else {
			assert_conflict(sent, "appealClosed");
		}
	}
}

#[tokio::test]
async fn people_hear_when_their_appeal_cannot_be_accepted_any_more() {
	let (world, ada, rex, attempt) = refused_recording(chrono::Duration::days(1)).await;
	let appeal = world
		.call(
			&ada.identity,
			SubmitAppeal {
				attempt_id: attempt,
				reason: "All ten are in the second half.".to_owned(),
			},
		)
		.await
		.unwrap()
		.id;
	let gone = async || {
		let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
		(mine[0].appeal, mine[0].appeal_proof_gone)
	};
	assert_eq!(cleaned_up(&world).await, 0);
	assert_eq!(gone().await, (AppealStatus::Pending, false));
	Appeal::update()
		.set(
			|row| row.created_at,
			chrono::Utc::now() - chrono::Duration::days(31),
		)
		.run(&world.db.system("let time pass in a test"))
		.await
		.unwrap();
	assert_eq!(cleaned_up(&world).await, 1);
	assert_eq!(gone().await, (AppealStatus::Pending, true));

	let resolve = |overturn| ResolveAppeal {
		appeal_id: appeal.clone(),
		overturn,
		note: "I looked at it again.".to_owned(),
	};
	assert_conflict(
		world.call(&rex.identity, resolve(true)).await,
		"reviewMediaUnavailable",
	);
	world.call(&rex.identity, resolve(false)).await.unwrap();
	assert_eq!(gone().await, (AppealStatus::Rejected, false));
}

async fn reviewed_world() -> World {
	let world = world_with(low_threshold()).await;
	world.seed().await;
	world
}

/// Every reward is large enough to need a reviewer.
fn low_threshold() -> Rewards {
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	rewards
}

async fn link(world: &World, who: &Person, seed: u8) -> String {
	let key = Keypair::from_seed(&[seed; 32]);
	let wallet_address = key.address().to_string();
	let challenge = world
		.call(
			&who.identity,
			CreateWalletLinkChallenge {
				wallet_address: wallet_address.clone(),
			},
		)
		.await
		.unwrap();
	world
		.call(
			&who.identity,
			LinkPayoutWallet {
				wallet_address: wallet_address.clone(),
				signature: key.sign(challenge.message.as_bytes()).to_string(),
			},
		)
		.await
		.unwrap();
	wallet_address
}

async fn sweep(world: &World) -> usize {
	run_payout_recovery_sweep(&world.db, &world.backend)
		.await
		.unwrap()
}

#[tokio::test]
async fn a_person_accepting_valuable_proof_leaves_only_the_wallet_to_link() {
	let world = reviewed_world().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "book market").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	world
		.call(&rex.identity, review(&queue[0].id, true, "Heard the word."))
		.await
		.unwrap();
	assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	let payouts = world.call(&ada.identity, ListMyPayouts {}).await.unwrap();
	assert_eq!(payouts[0].status, PayoutStatus::AwaitingWallet);
	let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(payouts[0].attempt_id.as_ref(), Some(&mine[0].id));
	assert_eq!(sweep(&world).await, 0);
	let wallet = link(&world, &ada, 7).await;
	let row = RewardPayoutRow::query()
		.first(&world.db.system("read a payout in a test"))
		.await
		.unwrap()
		.unwrap();
	assert_eq!(row.person_accepted_by, Some(rex.account().uuid()));
	assert!(row.person_accepted_at.is_some());
	assert_eq!(row.recipient_wallet, Some(wallet));
	assert_eq!(row.status, "reserved");
	assert!(row.release_signature.is_none());
	assert_eq!(sweep(&world).await, 1);
	let retry = RewardPayoutRow::get(&world.db, row.id).await.unwrap();
	assert_eq!(retry.status, "releasing");
	assert_eq!(retry.payout_index, row.payout_index);
	assert_eq!(retry.person_accepted_by, row.person_accepted_by);
}

#[tokio::test]
async fn a_reviewer_sees_when_proof_arrived_and_what_it_would_pay() {
	let world = reviewed_world().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let before = chrono::Utc::now();
	pending_attempt(&world, &ada, "Westminster").await;
	let after = chrono::Utc::now();
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	for proof in queue {
		let sent = proof.submitted_at.unwrap();
		let sent = sent.parse::<chrono::DateTime<chrono::Utc>>().unwrap();
		let slack = chrono::Duration::milliseconds(1);
		assert!(before - slack <= sent && sent <= after + slack, "{sent}");
		assert_eq!(proof.pays.as_deref(), Some("2 USDC"));
	}

	// Others took every payout meanwhile, so accepting it pays nothing.
	let db = world.db.system("empty a pool in a test");
	for mut pool in RewardPoolRow::query().all(&db).await.unwrap() {
		pool.payouts_reserved = pool.max_payouts;
		pool.save(&db).await.unwrap();
	}
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	assert!(queue.iter().all(|proof| proof.pays.is_none()));
}

#[tokio::test]
async fn proof_shows_no_amount_once_others_took_every_completion() {
	let world = reviewed_world().await;
	let ada = world.person("ada@example.com").await;
	let moe = world.person("moe@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let first = pending_attempt(&world, &moe, "book market").await;
	let second = pending_attempt(&world, &ada, "book market").await;
	let db = world.db.system("limit an action in a test");
	let attempt = Id::<Attempt>::from_uuid(first.parse().unwrap());
	let attempt = Attempt::get(&db, attempt).await.unwrap();
	let mut action = ActionRow::get(&db, attempt.action_id).await.unwrap();
	action.max_verified_completions = Some(action.verified_completions + 1);
	action.save(&db).await.unwrap();

	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	let amounts = queue.iter().map(|proof| proof.pays.as_deref());
	assert!(amounts.eq([Some("1 USDC"); 2]));
	let proof = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.one(&db)
		.await
		.unwrap();
	let accept = review(&proof.id.to_string(), true, "Heard the word.");
	world.call(&rex.identity, accept).await.unwrap();
	assert_eq!(status(&world, &moe).await, AttemptStatus::Verified);

	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 1);
	assert_eq!(queue[0].pays, None);
	// Accepting it pays nothing, as the queue says.
	let accept = review(&queue[0].id, true, "Heard the word.");
	world.call(&rex.identity, accept).await.unwrap();
	assert_eq!(status(&world, &ada).await, AttemptStatus::CapacityReached);
	let paid = RewardPayoutRow::query().all(&db).await.unwrap();
	assert_eq!(paid.len(), 1);
	assert_ne!(paid[0].attempt_id.to_string(), second);
}

#[tokio::test]
async fn a_large_payout_goes_to_another_reviewer_when_the_first_one_leaves() {
	let world = reviewed_world().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	let moe = world.person("moe@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "Westminster").await;
	for proof in world.call(&rex.identity, ListReviewQueue {}).await.unwrap() {
		assert!(!proof.accept_only);
		world
			.call(&rex.identity, review(&proof.id, true, "It is there."))
			.await
			.unwrap();
	}
	link(&world, &ada, 7).await;
	let db = world.db.system("read a payout in a test");
	let before = RewardPayoutRow::query().one(&db).await.unwrap();
	assert_eq!(before.status, "reserved");
	let removed = Reviewer::query()
		.filter(|row| row.account_id.eq(rex.account()))
		.delete(&db)
		.await
		.unwrap();
	assert_eq!(removed, 1);
	assert_eq!(sweep(&world).await, 1);
	let held = RewardPayoutRow::get(&db, before.id).await.unwrap();
	assert_eq!(held.status, "heldForReview");
	// It took the last completion itself, so it's still paid.
	let mut action = ActionRow::query()
		.filter(|row| row.verified_completions.eq(1))
		.one(&db)
		.await
		.unwrap();
	action.max_verified_completions = Some(1);
	action.save(&db).await.unwrap();

	// Its winner can't accept it, nor can someone without the role.
	world.grant_reviewer(&ada).await;
	for person in [&ada, &moe] {
		assert!(
			world
				.call(&person.identity, ListReviewQueue {})
				.await
				.unwrap()
				.is_empty()
		);
	}
	world.grant_reviewer(&moe).await;
	let queue = world.call(&moe.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	for proof in &queue {
		assert!(proof.accept_only);
		assert_eq!(proof.reason, "payout_review");
		assert_eq!(proof.pays.as_deref(), Some("2 USDC"));
	}
	assert!(queue.iter().any(|proof| proof.media_review_url.is_some()));
	assert_forbidden(
		world
			.call(&ada.identity, review(&queue[0].id, true, "Mine."))
			.await,
		"ownProof",
	);
	assert_conflict(
		world
			.call(&moe.identity, review(&queue[0].id, false, "No."))
			.await,
		"reviewAcceptOnly",
	);

	for (index, proof) in queue.iter().enumerate() {
		let row = RewardPayoutRow::get(&db, before.id).await.unwrap();
		assert_eq!(row.status, "heldForReview", "{index} accepted");
		world
			.call(&moe.identity, review(&proof.id, true, "It is there."))
			.await
			.unwrap();
		assert_conflict(
			world
				.call(&moe.identity, review(&proof.id, true, "Again."))
				.await,
			"reviewClosed",
		);
	}
	assert!(
		world
			.call(&moe.identity, ListReviewQueue {})
			.await
			.unwrap()
			.is_empty()
	);
	let accepted = RewardPayoutRow::get(&db, before.id).await.unwrap();
	assert_eq!(accepted.status, "reserved");
	assert_eq!(accepted.person_accepted_by, Some(moe.account().uuid()));
	assert_eq!(accepted.payout_index, before.payout_index);
	assert_eq!(accepted.recipient_wallet, before.recipient_wallet);
	assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	assert_eq!(sweep(&world).await, 1);
	let tried = RewardPayoutRow::get(&db, before.id).await.unwrap();
	assert_eq!(tried.status, "releasing");
}

/// Two reviewers who each accept one of the two proofs, before the attempt
/// was settled.
async fn plant_shared_review(world: &World, attempt: &str, reviewers: [&Person; 2]) {
	let db = world.db.system("share a review in a test");
	let attempt = Id::<Attempt>::from_uuid(attempt.parse().unwrap());
	let proofs = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt))
		.all(&db)
		.await
		.unwrap();
	assert_eq!(proofs.len(), 2);
	for (proof, reviewer) in proofs.iter().zip(reviewers) {
		NewEvidenceDecision {
			evidence_id: proof.id,
			status: "accepted".to_owned(),
			verifier_type: "human-review".to_owned(),
			reason_code: "manual_review_accepted".to_owned(),
			summary: "It is there.".to_owned(),
			reviewed_by: Some(reviewer.account()),
		}
		.insert(&db)
		.await
		.unwrap();
	}
	Attempt::update()
		.filter(|row| row.id.eq(attempt))
		.set(|row| row.status, "collecting_evidence".to_owned())
		.run(&db)
		.await
		.unwrap();
}

#[tokio::test]
async fn two_reviewers_may_share_the_proof_of_a_large_reward() {
	// The one who accepts the last proof settles the attempt, or its
	// participant does. Neither can read the reviewers' accounts.
	for by_participant in [false, true] {
		let world = reviewed_world().await;
		let ada = world.person("ada@example.com").await;
		let rex = world.person("rex@example.com").await;
		let moe = world.person("moe@example.com").await;
		world.grant_reviewer(&rex).await;
		world.grant_reviewer(&moe).await;
		let attempt = pending_attempt(&world, &ada, "Westminster").await;
		if by_participant {
			plant_shared_review(&world, &attempt, [&rex, &moe]).await;
			let outcome = world
				.call(
					&ada.identity,
					CompleteAttempt {
						attempt_id: attempt.clone(),
					},
				)
				.await
				.unwrap();
			assert_eq!(outcome.status, AttemptStatus::Verified);
		} else {
			for (index, reviewer) in [&rex, &moe].into_iter().enumerate() {
				let queue = world
					.call(&reviewer.identity, ListReviewQueue {})
					.await
					.unwrap();
				assert_eq!(queue.len(), 2 - index);
				world
					.call(
						&reviewer.identity,
						review(&queue[0].id, true, "It is there."),
					)
					.await
					.unwrap();
			}
			let payout = RewardPayoutRow::query().one(&world.db).await.unwrap();
			assert_eq!(payout.status, "awaitingWallet");
			assert_eq!(payout.person_accepted_by, Some(moe.account().uuid()));
			for reviewer in [&rex, &moe] {
				let queue = world.call(&reviewer.identity, ListReviewQueue {}).await;
				assert!(queue.unwrap().is_empty());
			}
		}
		assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	}
}

/// Rex and Moe each accepted one of the two proofs, Moe the last one.
async fn shared_payout(world: &World, reviewers: [&Person; 2]) -> RewardPayoutRow {
	let ada = world.person("ada@example.com").await;
	pending_attempt(world, &ada, "Westminster").await;
	for reviewer in reviewers {
		world.grant_reviewer(reviewer).await;
		let queue = world
			.call(&reviewer.identity, ListReviewQueue {})
			.await
			.unwrap();
		world
			.call(
				&reviewer.identity,
				review(&queue[0].id, true, "It is there."),
			)
			.await
			.unwrap();
	}
	link(world, &ada, 7).await;
	let payout = RewardPayoutRow::query().one(&world.db).await.unwrap();
	assert_eq!(payout.status, "reserved");
	assert_eq!(
		payout.person_accepted_by,
		Some(reviewers[1].account().uuid())
	);
	payout
}

#[tokio::test]
async fn a_large_payout_needs_every_reviewer_who_accepted_its_proof() {
	let world = reviewed_world().await;
	let rex = world.person("rex@example.com").await;
	let moe = world.person("moe@example.com").await;
	let payout = shared_payout(&world, [&rex, &moe]).await;
	let db = world.db.system("read a payout in a test");
	Reviewer::query()
		.filter(|row| row.account_id.eq(rex.account()))
		.delete(&db)
		.await
		.unwrap();

	// Moe accepted the payout, but only one of its proofs.
	assert_eq!(sweep(&world).await, 1);
	let held = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(
		(held.status.as_str(), held.release_tries),
		("heldForReview", 0)
	);
	assert_eq!(held.person_accepted_by, payout.person_accepted_by);
	assert_eq!(sweep(&world).await, 0, "it doesn't crowd out the others");

	let queue = world.call(&moe.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 1);
	assert!(queue[0].accept_only);
	world
		.call(&moe.identity, review(&queue[0].id, true, "It is there."))
		.await
		.unwrap();
	let accepted = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(accepted.status, "reserved");
	assert_eq!(sweep(&world).await, 1, "it is due at once");
	let tried = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(
		(tried.status.as_str(), tried.release_tries),
		("releasing", 1)
	);
}

#[tokio::test]
async fn a_large_payout_is_held_when_required_proof_is_missing() {
	let world = reviewed_world().await;
	let rex = world.person("rex@example.com").await;
	let moe = world.person("moe@example.com").await;
	let payout = shared_payout(&world, [&rex, &moe]).await;
	let db = world.db.system("lose proof in a test");
	let lost = Evidence::query()
		.filter(|row| {
			row.attempt_id
				.eq(Id::<Attempt>::from_uuid(payout.attempt_id))
		})
		.first(&db)
		.await
		.unwrap()
		.unwrap();
	Evidence::query()
		.filter(|row| row.id.eq(lost.id))
		.delete(&db)
		.await
		.unwrap();

	// A reviewer accepted all that is left.
	assert_eq!(sweep(&world).await, 1);
	let held = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(
		(held.status.as_str(), held.release_tries),
		("heldForReview", 0)
	);
}

#[tokio::test]
async fn a_large_payout_goes_on_when_its_reviewer_is_enabled_again() {
	let world = reviewed_world().await;
	let rex = world.person("rex@example.com").await;
	let moe = world.person("moe@example.com").await;
	let payout = shared_payout(&world, [&rex, &moe]).await;
	let db = world.db.system("disable a reviewer in a test");
	world
		.auth
		.disable(rex.account(), &leptoskit_auth::RequestInfo::default())
		.await
		.unwrap();
	assert_eq!(sweep(&world).await, 1);
	let held = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(held.status, "heldForReview");

	world.auth.enable(rex.account()).await.unwrap();
	// As if ten minutes had passed.
	RewardPayoutRow::update()
		.set(|row| row.release_due_at, None)
		.run(&db)
		.await
		.unwrap();
	assert_eq!(sweep(&world).await, 1);
	let tried = RewardPayoutRow::get(&db, payout.id).await.unwrap();
	assert_eq!(tried.status, "releasing");
}

#[tokio::test]
async fn closed_accounts_do_not_fill_the_queue() {
	queue_leaves_out_closed_accounts(&reviewed_world().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_review_queue_test with PostGIS"]
async fn postgres_leaves_closed_accounts_out_of_the_queue() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_review_queue_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let world = build_world(db, low_threshold());
	world.seed().await;
	queue_leaves_out_closed_accounts(&world).await;
}

async fn queue_leaves_out_closed_accounts(world: &World) {
	const MANY: i64 = 101;
	let rex = world.person("rex@example.com").await;
	let gone = world.person("gone@example.com").await;
	world.grant_reviewer(&rex).await;
	let ada = world.person("ada@example.com").await;
	pending_attempt(world, &ada, "Westminster").await;
	let db = world.db.system("fill the queue in a test");
	let pool = RewardPoolRow::query().first(&db).await.unwrap().unwrap();
	let before = chrono::Utc::now() - chrono::Duration::days(1);
	for index in 0..MANY {
		for (status, held) in [("pending_review", false), ("verified", true)] {
			let attempt = NewAttempt {
				action_id: pool.action_id,
				participant_id: gone.account(),
				period_key: format!("{status}-{index}"),
				idempotency_key: format!("{status}-{index}"),
				status: status.to_owned(),
				verification_score: None,
				rejection_code: None,
				reward_outcome: None,
				submitted_at: Some(before),
				verified_at: None,
			}
			.insert(&db)
			.await
			.unwrap();
			if held {
				hold_payout(&db, &pool, &attempt, index, before).await;
			}
		}
	}
	let queue = async || {
		world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap()
			.len()
	};
	assert_eq!(queue().await, 0, "the oldest hundred have no proof");
	NewAccountClosureRow {
		account_id: gone.account(),
	}
	.insert(&db)
	.await
	.unwrap();
	assert_eq!(queue().await, 2);
	hold_payout_of_ada(world, &rex, &db).await;
	assert_eq!(queue().await, 2);
}

/// Ada's reward is held because its threshold was lowered after a reviewer
/// accepted the proof.
async fn hold_payout_of_ada(world: &World, rex: &Person, db: &Db) {
	for proof in world.call(&rex.identity, ListReviewQueue {}).await.unwrap() {
		world
			.call(&rex.identity, review(&proof.id, true, "It is there."))
			.await
			.unwrap();
	}
	RewardPayoutRow::update()
		.filter(|row| row.status.eq("awaitingWallet"))
		.set(|row| row.status, "heldForReview".to_owned())
		.run(db)
		.await
		.unwrap();
}

async fn hold_payout(
	db: &Db,
	pool: &RewardPoolRow,
	attempt: &Attempt,
	index: i64,
	created_at: chrono::DateTime<chrono::Utc>,
) {
	NewRewardPayoutRow {
		pool_id: pool.id,
		attempt_id: attempt.id.uuid(),
		account_id: attempt.participant_id.uuid(),
		payout_index: 1_000 + index,
		amount: pool.amount_per_payout,
		status: "heldForReview".to_owned(),
		action_title: "Photograph the river".to_owned(),
		recipient_wallet: None,
		release_signature: None,
		person_accepted_at: None,
		person_accepted_by: None,
		payable_until: pool.refund_after,
		release_tries: 0,
		release_due_at: None,
		last_error_code: None,
		sent_signature: None,
		sent_last_valid_height: None,
		reported_at: None,
		created_at,
		updated_at: created_at,
	}
	.insert(db)
	.await
	.unwrap();
}

#[tokio::test]
async fn proof_accepted_by_a_reviewer_who_left_is_looked_at_again_before_a_large_reward() {
	let world = reviewed_world().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	let moe = world.person("moe@example.com").await;
	world.grant_reviewer(&rex).await;
	world.grant_reviewer(&moe).await;
	pending_attempt(&world, &ada, "Westminster").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	world
		.call(&rex.identity, review(&queue[0].id, true, "It is there."))
		.await
		.unwrap();
	// The role is still theirs, but the account is not.
	NewAccountClosureRow {
		account_id: rex.account(),
	}
	.insert(&world.db.system("close a reviewer in a test"))
	.await
	.unwrap();
	world
		.call(&moe.identity, review(&queue[1].id, true, "It is there."))
		.await
		.unwrap();
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
	let again = world.call(&moe.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(again.len(), 1);
	assert_eq!(again[0].id, queue[0].id);
	assert_eq!(again[0].reason, "payout_review");
	assert!(!again[0].accept_only);
	world
		.call(&moe.identity, review(&again[0].id, true, "I agree."))
		.await
		.unwrap();
	assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	let payout = RewardPayoutRow::query().one(&world.db).await.unwrap();
	assert_eq!(payout.status, "awaitingWallet");
	assert_eq!(payout.person_accepted_by, Some(moe.account().uuid()));
}

#[tokio::test]
async fn a_payout_held_by_a_lower_threshold_only_needs_a_reviewer_to_accept_it() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	pending_attempt(&world, &ada, "Westminster").await;
	for proof in world.call(&rex.identity, ListReviewQueue {}).await.unwrap() {
		world
			.call(&rex.identity, review(&proof.id, true, "It is there."))
			.await
			.unwrap();
	}
	let db = world.db.system("hold a payout in a test");
	let mut row = RewardPayoutRow::query().one(&db).await.unwrap();
	assert_eq!(row.person_accepted_by, None);
	row.status = "heldForReview".to_owned();
	row.save(&db).await.unwrap();

	// A reviewer accepted all of it before, so one more look is enough.
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	world
		.call(&rex.identity, review(&queue[1].id, true, "Still there."))
		.await
		.unwrap();
	let accepted = RewardPayoutRow::get(&db, row.id).await.unwrap();
	assert_eq!(accepted.person_accepted_by, Some(rex.account().uuid()));
	assert!(
		world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap()
			.is_empty()
	);

	// The photo stays for as long as somebody still has to see it, and no
	// longer. Creators can end a reward early, which moves the pool's date only.
	let retain = async || {
		verily_backend::jobs::run_evidence_retention_sweep_at(
			&world.db,
			&world.backend,
			chrono::Utc::now() + chrono::Duration::days(8),
		)
		.await
		.unwrap()
	};
	row.status = "heldForReview".to_owned();
	row.save(&db).await.unwrap();
	assert_eq!(retain().await, 0);
	let mut pool = RewardPoolRow::get(&db, row.pool_id).await.unwrap();
	pool.status = "ended".to_owned();
	pool.refund_after = chrono::Utc::now();
	pool.save(&db).await.unwrap();
	assert_conflict(
		world
			.call(&rex.identity, review(&queue[1].id, true, "Too late."))
			.await,
		"reviewClosed",
	);
	assert_eq!(retain().await, 1);
	assert!(
		world
			.call(&rex.identity, ListReviewQueue {})
			.await
			.unwrap()
			.is_empty()
	);
	assert_conflict(
		world
			.call(&rex.identity, review(&queue[0].id, true, "Too late."))
			.await,
		"reviewClosed",
	);
}

/// The file of an unfinished attempt goes after 30 days, and the attempt can
/// still be finished then. So the person is asked for that proof again.
#[tokio::test]
async fn an_attempt_whose_old_proof_was_deleted_can_still_be_finished() {
	// The first asks for more than one proof, and the second for a spoken word.
	for title in ["Westminster", "squats"] {
		let world = world().await;
		world.seed().await;
		let ada = world.person("ada@example.com").await;
		let rex = world.person("rex@example.com").await;
		world.grant_reviewer(&rex).await;
		let (attempt, proofs) = begin(&world, &ada, title).await;
		let first = &proofs[0];
		send_proof(
			&world,
			&ada,
			&attempt,
			first,
			media_type(first.kind).ok_or(1),
		)
		.await;
		let db = world.db.system("read proof in a test");
		let old = Evidence::query().one(&db).await.unwrap();
		let again = BeginCapture {
			attempt_id: attempt.clone(),
			requirement_id: first.id.clone(),
		};
		let window = world.call(&ada.identity, again.clone()).await.unwrap();
		assert!(window.stored.is_some());

		let sweep = async |days| {
			verily_backend::jobs::run_evidence_retention_sweep_at(
				&world.db,
				&world.backend,
				chrono::Utc::now() + chrono::Duration::days(days),
			)
			.await
			.unwrap()
		};
		assert_eq!(sweep(29).await, 0);
		assert_eq!(sweep(31).await, 1);
		assert_eq!(sweep(31).await, 0);
		let gone = Evidence::get(&db, old.id).await.unwrap();
		assert_eq!(
			(&gone.storage_path, &gone.storage_version_id),
			(&None, &None)
		);
		assert_eq!(gone.sha256_digest, old.sha256_digest);
		let window = world.call(&ada.identity, again).await.unwrap();
		assert!(window.stored.is_none());

		// The same attempt goes on, with every proof it asks for.
		assert_eq!(pending_attempt(&world, &ada, title).await, attempt);
		let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
		assert!(queue.iter().any(|proof| proof.kind == first.kind));
		assert!(queue.iter().all(|proof| proof.id != old.id.to_string()));
		for proof in queue {
			world
				.call(&rex.identity, review(&proof.id, true, "It is there."))
				.await
				.unwrap();
		}
		assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	}
}

/// The clean-up reads an appeal and its attempt one after the other. Here
/// somebody accepts the appeal in between, while the other proof still waits
/// for a reviewer.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_old_proof_test with PostGIS"]
async fn postgres_keeps_old_proof_whose_appeal_is_accepted_meanwhile() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_old_proof_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let world = build_world(db, low_threshold());
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let attempt_id = pending_attempt(&world, &ada, "Westminster").await;
	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	assert_eq!(queue.len(), 2);
	world
		.call(&rex.identity, review(&queue[0].id, false, "It is not."))
		.await
		.unwrap();
	let reason = "It is there, on the left.".to_owned();
	let appeal = SubmitAppeal { attempt_id, reason };
	let appeal_id = world.call(&ada.identity, appeal).await.unwrap().id;
	let accept = ResolveAppeal {
		appeal_id,
		overturn: true,
		note: "It is, on the left.".to_owned(),
	};
	world.call(&rex.identity, accept).await.unwrap();
	let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(
		mine[0].appeal_answer.as_deref(),
		Some("It is, on the left.")
	);

	// Both change in one transaction. Take that back, and do it again while
	// the clean-up runs.
	let db = world.db.system("decide an appeal in a test");
	let decided = async |attempt: &str, appeal: &str, on: &leptoskit_db::Tx| {
		for (table, status) in [("attempts", attempt), ("appeals", appeal)] {
			let update = format!("UPDATE {table} SET status = '{status}'");
			assert_eq!(on.execute(plain(&update)).await.unwrap(), 1);
		}
	};
	assert_eq!(status(&world, &ada).await, AttemptStatus::PendingReview);
	db.transaction(async |tx| {
		decided("rejected", "open", tx).await;
		Ok::<_, leptoskit_db::DbError>(())
	})
	.await
	.unwrap();
	let removed = db
		.transaction(async |tx| {
			tx.execute(plain("LOCK TABLE appeals IN ACCESS EXCLUSIVE MODE"))
				.await?;
			let (db, backend) = (world.db.clone(), world.backend.clone());
			let sweep = tokio::spawn(async move {
				let later = chrono::Utc::now() + chrono::Duration::days(8);
				verily_backend::jobs::run_evidence_retention_sweep_at(&db, &backend, later).await
			});
			while world
				.db
				.system("wait for the clean-up in a test")
				.fetch(plain("SELECT 1 FROM pg_locks WHERE NOT granted"))
				.await?
				.is_empty()
			{
				assert!(!sweep.is_finished());
				tokio::task::yield_now().await;
			}
			decided("pending_review", "overturned", tx).await;
			Ok::<_, leptoskit_db::DbError>(sweep)
		})
		.await
		.unwrap();
	assert_eq!(removed.await.unwrap().unwrap(), 0);
	let kept = Evidence::query().all(&db).await.unwrap();
	assert!(kept.iter().any(|proof| proof.storage_path.is_some()));
}

fn plain(sql: &str) -> Statement {
	Statement::new(sql, Vec::<Value>::new())
}

/// Somebody sent all of their proof in time, and only the last request got
/// lost. They can still finish after the action has ended, so a reviewer still
/// needs the photo.
#[tokio::test]
async fn an_attempt_sent_in_time_can_be_finished_after_its_action_has_ended() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let (attempt_id, proofs) = begin(&world, &ada, "Westminster").await;
	for (index, proof) in (1..).zip(&proofs) {
		let sent = media_type(proof.kind).ok_or(index);
		send_proof(&world, &ada, &attempt_id, proof, sent).await;
	}
	let db = world.db.system("end an action in a test");
	let now = chrono::Utc::now();
	let attempt = Attempt::query().one(&db).await.unwrap();
	let mut action = ActionRow::get(&db, attempt.action_id).await.unwrap();
	action.status = "completed".to_owned();
	action.closes_at = Some(now - chrono::Duration::days(1));
	action.save(&db).await.unwrap();
	Evidence::update()
		.filter(|row| row.storage_path.is_not_null())
		.set(|row| row.submitted_at, now - chrono::Duration::days(8))
		.run(&db)
		.await
		.unwrap();

	let sweep = verily_backend::jobs::run_evidence_retention_sweep_at(&db, &world.backend, now);
	assert_eq!(sweep.await.unwrap(), 0);
	let finish = CompleteAttempt { attempt_id };
	let outcome = world.call(&ada.identity, finish).await.unwrap();
	assert_eq!(outcome.status, AttemptStatus::PendingReview);
	for proof in world.call(&rex.identity, ListReviewQueue {}).await.unwrap() {
		world
			.call(&rex.identity, review(&proof.id, true, "It is there."))
			.await
			.unwrap();
	}
	assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
}

#[tokio::test]
async fn a_wallet_first_hold_needs_another_granted_reviewer_and_keeps_its_recipient() {
	let world = reviewed_world().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&ada).await;
	let pool = RewardPoolRow::query()
		.first(&world.db)
		.await
		.unwrap()
		.unwrap();
	let payout = reserve_payout(
		&world.db,
		&world.rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		ada.account().uuid(),
		chrono::Utc::now(),
	)
	.await
	.unwrap();
	let wallet = link(&world, &ada, 8).await;
	link(&world, &ada, 9).await;
	let accept = async |person: &Person| {
		accept_review(&world.db, person.account().uuid(), payout.view.id).await
	};
	for person in [&ada, &rex] {
		assert!(matches!(
			accept(person).await,
			Err(RewardsError::Unauthorized)
		));
	}
	assert_eq!(sweep(&world).await, 0);
	let mut held = RewardPayoutRow::query().one(&world.db).await.unwrap();
	assert_eq!(held.status, "heldForReview");
	assert!(held.person_accepted_by.is_none());
	// Even a legacy acceptance written before the grant cannot authorize a release.
	held.person_accepted_by = Some(rex.account().uuid());
	held.person_accepted_at = Some(chrono::Utc::now() - chrono::Duration::days(1));
	held.save(&world.db).await.unwrap();
	world.grant_reviewer(&rex).await;
	assert_eq!(sweep(&world).await, 0);
	let blocked = release_payout(&world.db, &world.rewards, payout.view.id)
		.await
		.unwrap();
	assert_eq!(blocked.payout.status, RewardPayoutStatus::HeldForReview);
	let ready = accept(&rex).await.unwrap();
	assert_eq!(ready.status, RewardPayoutStatus::Reserved);
	assert_eq!(ready.recipient_wallet, Some(wallet));
	assert!(matches!(
		accept(&rex).await,
		Err(RewardsError::Conflict("reviewClosed"))
	));
	// This payout has no attempt whose proof the server's own job could check.
	release_payout(&world.db, &world.rewards, payout.view.id)
		.await
		.unwrap();
	let retry = RewardPayoutRow::get(&world.db, held.id).await.unwrap();
	assert_eq!(retry.status, "releasing");
	assert_eq!(retry.payout_index, held.payout_index);
	assert_ne!(retry.person_accepted_at, held.person_accepted_at);
	assert!(retry.release_signature.is_none());
}

#[tokio::test]
async fn recovery_skips_old_closed_and_blocked_rows_before_limiting_and_repairs_legacy_waits() {
	let world = world().await;
	world.seed().await;
	let pools = RewardPoolRow::query().all(&world.db).await.unwrap();
	for index in 0..30 {
		let account = Uuid::new_v4();
		reserve_payout(
			&world.db,
			&world.rewards,
			pools[index % 2].chain_pool_id,
			Uuid::new_v4(),
			account,
			chrono::Utc::now(),
		)
		.await
		.unwrap();
		let mut row = RewardPayoutRow::query()
			.filter(|p| p.account_id.eq(account))
			.one(&world.db)
			.await
			.unwrap();
		row.status = [
			"released",
			"failed",
			"expired",
			"heldForReview",
			"awaitingWallet",
		][index % 5]
			.to_owned();
		if index % 5 < 3 {
			row.recipient_wallet = Some(Keypair::from_seed(&[3; 32]).address().to_string());
		}
		if row.status == "failed" {
			row.release_due_at = Some(chrono::Utc::now() + chrono::Duration::hours(1));
		}
		row.save(&world.db).await.unwrap();
		if matches!(row.status.as_str(), "released" | "expired") {
			let result = release_payout(&world.db, &world.rewards, row.id.uuid()).await;
			if row.status == "released" {
				assert_eq!(
					result.unwrap().outcome,
					verily_rewards::ReleaseOutcome::AlreadyReleased
				);
			} else {
				assert!(matches!(
					result,
					Err(verily_rewards::RewardsError::Conflict("payoutClosed"))
				));
			}
			assert_eq!(
				RewardPayoutRow::get(&world.db, row.id)
					.await
					.unwrap()
					.status,
				row.status
			);
		}
	}
	assert_eq!(sweep(&world).await, 0);
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let wallet = link(&world, &ada, 7).await;
	for pool in &pools {
		reserve_payout(
			&world.db,
			&world.rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			ada.account().uuid(),
			chrono::Utc::now(),
		)
		.await
		.unwrap();
	}
	let rows = RewardPayoutRow::query()
		.filter(|p| p.account_id.eq(ada.account().uuid()))
		.all(&world.db)
		.await
		.unwrap();
	assert_eq!(rows.len(), 2);
	for (index, mut row) in rows.into_iter().enumerate() {
		row.recipient_wallet = None;
		if index == 0 {
			row.status = "awaitingWallet".into();
		} else {
			row.status = "heldForReview".into();
			row.person_accepted_at = Some(chrono::Utc::now());
			row.person_accepted_by = Some(rex.account().uuid());
		}
		row.save(&world.db).await.unwrap();
	}
	assert_eq!(sweep(&world).await, 2);
	assert_eq!(sweep(&world).await, 0, "the next try waits a minute");
	let rows = RewardPayoutRow::query()
		.filter(|p| p.account_id.eq(ada.account().uuid()))
		.all(&world.db)
		.await
		.unwrap();
	for row in rows {
		assert_eq!(row.payout_index, 15);
		assert!(row.release_signature.is_none());
		if row.person_accepted_by.is_some() {
			// Rex accepted the payout, but nobody the proof behind it.
			assert_eq!(row.status, "heldForReview");
			assert_eq!(row.release_tries, 0);
			continue;
		}
		assert_eq!(row.recipient_wallet.as_ref(), Some(&wallet));
		assert_eq!(row.status, "releasing");
	}
}

#[tokio::test]
async fn payouts_that_cannot_be_tried_do_not_hold_up_the_others() {
	let world = world().await;
	world.seed().await;
	let mut pools = RewardPoolRow::query().all(&world.db).await.unwrap();
	let mut broken = pools.pop().unwrap();
	let healthy = pools.pop().unwrap();
	broken.max_payouts = 25;
	broken.save(&world.db).await.unwrap();
	world
		.db
		.run_script(&format!(
			"CREATE TRIGGER fail_claim BEFORE UPDATE OF status ON reward_payouts
			 WHEN OLD.pool_id = x'{}' BEGIN SELECT RAISE(ABORT, 'broken'); END;",
			broken.id.uuid().simple()
		))
		.await
		.unwrap();
	let wallet = Keypair::from_seed(&[7; 32]).address().to_string();
	let mut rows = Vec::new();
	for index in 0..=25 {
		let pool = if index < 25 { &broken } else { &healthy };
		let payout = reserve_payout(
			&world.db,
			&world.rewards,
			pool.chain_pool_id,
			Uuid::new_v4(),
			Uuid::new_v4(),
			chrono::Utc::now(),
		)
		.await
		.unwrap();
		let id = Id::from_uuid(payout.view.id);
		RewardPayoutRow::update()
			.filter(|row| row.id.eq(id))
			.set(|row| row.recipient_wallet, Some(wallet.clone()))
			.run(&world.db)
			.await
			.unwrap();
		rows.push(RewardPayoutRow::get(&world.db, id).await.unwrap());
	}
	let ready = rows.pop().unwrap();

	assert_eq!(sweep(&world).await, 26);
	assert_eq!(sweep(&world).await, 0);
	let tried = RewardPayoutRow::get(&world.db, ready.id).await.unwrap();
	assert_eq!(tried.release_tries, 1);
	assert_eq!(tried.payout_index, ready.payout_index);
	assert_eq!(tried.recipient_wallet, ready.recipient_wallet);
	assert!(tried.release_signature.is_none());
	for before in rows {
		let after = RewardPayoutRow::get(&world.db, before.id).await.unwrap();
		assert!(after.release_due_at.unwrap() > chrono::Utc::now());
		assert_eq!(after.release_tries, 0);
		assert_eq!(after.status, before.status);
		assert_eq!(after.payout_index, before.payout_index);
	}
	for (pool, reserved) in [(broken, 25), (healthy, 1)] {
		let pool = RewardPoolRow::get(&world.db, pool.id).await.unwrap();
		assert_eq!(pool.payouts_reserved, reserved);
		assert_eq!(pool.payouts_released, 0);
	}
}

#[tokio::test]
async fn a_payout_that_failed_is_tried_again_once_it_is_due() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	link(&world, &ada, 7).await;
	let pool = RewardPoolRow::query()
		.first(&world.db)
		.await
		.unwrap()
		.unwrap();
	let payout = reserve_payout(
		&world.db,
		&world.rewards,
		pool.chain_pool_id,
		Uuid::new_v4(),
		ada.account().uuid(),
		chrono::Utc::now(),
	)
	.await
	.unwrap();
	let id = Id::from_uuid(payout.view.id);
	// Someone thawed the token account, or topped up the escrow.
	for (status, tries) in [("reserved", 0), ("releasing", 1), ("failed", 2)] {
		let mut row = RewardPayoutRow::get(&world.db, id).await.unwrap();
		assert_eq!(row.release_tries, tries);
		row.status = status.to_owned();
		row.release_due_at = Some(chrono::Utc::now() + chrono::Duration::hours(1));
		row.save(&world.db).await.unwrap();
		assert_eq!(sweep(&world).await, 0, "{status} isn't due");
		row.release_due_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
		row.save(&world.db).await.unwrap();
		assert_eq!(sweep(&world).await, 1, "{status} is due");
		let tried = RewardPayoutRow::get(&world.db, id).await.unwrap();
		assert_eq!(tried.status, "releasing");
		assert_eq!(tried.last_error_code.as_deref(), Some("signer_unavailable"));
		assert_eq!(tried.payout_index, 0);
	}
}

/// How many appeals Create and Me say are waiting for `who`.
async fn waiting(world: &World, who: &leptoskit_rpc::Identity) -> u32 {
	world.call(who, CountWaitingAppeals {}).await.unwrap()
}

struct OpenAppeal {
	creator: Person,
	participant: Person,
	reviewer: Person,
	action: ActionRow,
	id: String,
}

impl OpenAppeal {
	async fn new(world: &World, title: &str) -> Self {
		world.seed().await;
		let creator = world.person("creator@example.com").await;
		let participant = world.person("participant@example.com").await;
		let reviewer = world.person("reviewer@example.com").await;
		world.grant_reviewer(&reviewer).await;
		let attempt_id = pending_attempt(world, &participant, title).await;
		let sys = world
			.db
			.system("give the synthetic action a signed-in creator");
		let attempt = Attempt::get(&sys, Id::from_uuid(attempt_id.parse().unwrap()))
			.await
			.unwrap();
		let mut action = ActionRow::get(&sys, attempt.action_id).await.unwrap();
		action.creator_id = creator.account().uuid();
		action.save(&sys).await.unwrap();
		let queue = world
			.call(&reviewer.identity, ListReviewQueue {})
			.await
			.unwrap();
		world
			.call(
				&reviewer.identity,
				review(&queue[0].id, false, "Not clear enough."),
			)
			.await
			.unwrap();
		let receipt = world
			.call(
				&participant.identity,
				SubmitAppeal {
					attempt_id,
					reason: "Please check the last frame.".into(),
				},
			)
			.await
			.unwrap();
		Self {
			creator,
			participant,
			reviewer,
			action,
			id: receipt.id,
		}
	}

	fn resolve(&self, overturn: bool) -> ResolveAppeal {
		ResolveAppeal {
			appeal_id: self.id.clone(),
			overturn,
			note: "  Checked the original.  ".into(),
		}
	}

	/// The appeal as the list shows it to `who`. It counts as waiting for
	/// their answer, unless the list tells them to leave it to a reviewer.
	async fn listed(&self, world: &World, who: &leptoskit_rpc::Identity) -> AppealItem {
		let mut queue = world
			.call(who, ListReviewAppeals { after: None })
			.await
			.unwrap();
		assert_eq!((queue.len(), &queue[0].id), (1, &self.id));
		let item = queue.remove(0);
		let left = item.accept_blocked && item.reviewer_can_accept;
		assert_eq!(waiting(world, who).await, u32::from(!left), "{item:?}");
		item
	}

	/// Whether the list says up front that `who` can't accept it.
	async fn accept_blocked(&self, world: &World, who: &leptoskit_rpc::Identity) -> bool {
		self.listed(world, who).await.accept_blocked
	}

	/// Whether the list says to `who`, who can't accept it, that a reviewer can.
	async fn reviewer_can_accept(&self, world: &World, who: &leptoskit_rpc::Identity) -> bool {
		let item = self.listed(world, who).await;
		assert!(item.accept_blocked);
		item.reviewer_can_accept
	}

	async fn assert_open(&self, world: &World) {
		let mine = world
			.call(&self.participant.identity, ListMyAppeals {})
			.await
			.unwrap();
		assert_eq!(mine[0].status, AppealStatus::Pending);
		assert!(mine[0].resolution_note.is_none());
		assert_eq!(
			status(world, &self.participant).await,
			AttemptStatus::Rejected
		);
		let sys = world.db.system("inspect appeal rollback");
		assert_eq!(AppealResolutionRow::query().count(&sys).await.unwrap(), 0);
		assert_eq!(RewardPayoutRow::query().count(&sys).await.unwrap(), 0);
		assert_eq!(
			ActionRow::get(&sys, self.action.id)
				.await
				.unwrap()
				.verified_completions,
			0
		);
	}
}

#[tokio::test]
async fn an_appeal_cannot_replace_a_required_device_signature() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let strict = world.requiring_signatures(&case.reviewer);
	assert!(case.accept_blocked(&world, &strict).await);
	// Legacy App Attest rows carried a label but no signed window manifest.
	let sys = world.db.system("model an unbound legacy assertion");
	let mut proof = Evidence::query().one(&sys).await.unwrap();
	"secure_enclave_attested".clone_into(&mut proof.provenance_level);
	proof.save(&sys).await.unwrap();
	// Only settling the attempt finds this out, so the list can't say it. It
	// doesn't promise a reward for it either.
	let item = case.listed(&world, &strict).await;
	assert!(!item.accept_blocked);
	assert_eq!(item.reward_label, None);
	assert_conflict(
		world.call(&strict, case.resolve(true)).await,
		"reviewClosed",
	);
	case.assert_open(&world).await;
}

#[tokio::test]
async fn only_the_creator_and_other_scoped_reviewers_can_answer_an_appeal() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let other = world.person("other@example.com").await;
	world.grant_reviewer(&case.participant).await;
	assert_unauthorized(
		world
			.call(&world.anonymous(), ListReviewAppeals { after: None })
			.await,
	);
	assert_unauthorized(world.call(&world.anonymous(), CountWaitingAppeals {}).await);
	assert_unauthorized(world.call(&world.anonymous(), case.resolve(false)).await);
	let mut missing = case.resolve(true);
	missing.appeal_id = uuid::Uuid::new_v4().to_string();
	assert_not_found(world.call(&other.identity, missing).await);
	let mut invalid = case.resolve(false);
	invalid.appeal_id = "malformed".into();
	assert_invalid(
		world.call(&case.creator.identity, invalid).await,
		"invalidRequest",
	);
	for actor in [&other, &case.participant] {
		assert!(
			world
				.call(&actor.identity, ListReviewAppeals { after: None })
				.await
				.unwrap()
				.is_empty()
		);
		assert_eq!(waiting(&world, &actor.identity).await, 0);
		assert_not_found(world.call(&actor.identity, case.resolve(true)).await);
	}
	for actor in [&case.creator, &case.reviewer] {
		let item = case.listed(&world, &actor.identity).await;
		assert_eq!(item.action_title, case.action.title);
		assert!(!item.accept_blocked && !item.reviewer_can_accept);
		assert_eq!(waiting(&world, &actor.identity).await, 1);
	}
	assert!(
		world
			.call(&case.creator.identity, ListMyAttempts {})
			.await
			.unwrap()
			.is_empty()
	);
	for note in ["  ", "invalid\0note", &"a".repeat(501)] {
		let mut op = case.resolve(false);
		op.note = note.into();
		assert_invalid(world.call(&case.creator.identity, op).await, "reviewNote");
	}
	case.assert_open(&world).await;
	let result = world
		.call(&case.creator.identity, case.resolve(false))
		.await
		.unwrap();
	assert_eq!(result.status, AppealStatus::Rejected);
	assert!(
		world
			.call(&case.creator.identity, ListReviewAppeals { after: None })
			.await
			.unwrap()
			.is_empty()
	);
	for actor in [&case.creator, &case.reviewer] {
		assert_eq!(waiting(&world, &actor.identity).await, 0);
	}
	assert_eq!(
		world
			.call(&case.participant.identity, ListMyAppeals {})
			.await
			.unwrap(),
		std::slice::from_ref(&result)
	);
	assert_eq!(
		result.resolution_note.as_deref(),
		Some("Checked the original.")
	);
	assert_eq!(
		status(&world, &case.participant).await,
		AttemptStatus::Rejected
	);
	assert_conflict(
		world
			.call(&case.reviewer.identity, case.resolve(true))
			.await,
		"alreadyResolved",
	);
	assert_not_found(world.call(&other.identity, case.resolve(true)).await);
	let sys = world.db.system("inspect upheld appeal");
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 2);
	assert_eq!(RewardPayoutRow::query().count(&sys).await.unwrap(), 0);
	assert_eq!(
		AppealResolutionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.resolved_by,
		case.creator.account()
	);
}

/// Whoever decides sees what they decide about, and nobody else does. Verily's
/// site tells people that a creator may look at their proof for an appeal.
#[tokio::test]
async fn an_appealed_proof_is_shown_to_whoever_decides_it() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let other = world.person("other@example.com").await;
	let ask = || GetAppealProof {
		appeal_id: case.id.clone(),
	};
	let sys = world.db.system("find the proof and what was measured");
	let mut evidence = Evidence::query().one(&sys).await.unwrap();
	let measured = ProofMeasurement::VenueCode;
	evidence.measurement = Some(serde_json::to_string(&measured).unwrap());
	evidence.save(&sys).await.unwrap();
	for actor in [&case.creator, &case.reviewer] {
		let shown = world.call(&actor.identity, ask()).await.unwrap();
		let [proof] = shown.as_slice() else {
			panic!("one rejected proof: {shown:?}")
		};
		assert_eq!(proof.id, evidence.id.to_string());
		assert_eq!(proof.kind, ProofKind::Audio);
		assert_eq!(proof.measured, Some(measured.clone()));
		assert!(proof.media_review_url.is_some() && proof.media_expires_at_ms.is_some());
		let printed = format!("{shown:?}");
		assert!(!printed.contains("http"), "{printed}");
	}
	// A place leaves nothing to look at, and a creator isn't told how far away
	// someone was.
	let mut action = ActionRow::get(&sys, case.action.id).await.unwrap();
	let audio = action.requirements_json.clone();
	let mut stored: serde_json::Value = serde_json::from_str(&audio).unwrap();
	stored[0]["draft"]["kind"] = serde_json::json!("location");
	action.requirements_json = stored.to_string();
	action.save(&sys).await.unwrap();
	for (actor, measured) in [
		(&case.creator, None),
		(&case.reviewer, Some(measured.clone())),
	] {
		let shown = world.call(&actor.identity, ask()).await.unwrap();
		assert_eq!(shown[0].kind, ProofKind::Presence);
		assert_eq!(shown[0].measured, measured);
		assert_eq!(shown[0].media_review_url, None);
	}
	let mut action = ActionRow::get(&sys, case.action.id).await.unwrap();
	action.requirements_json = audio;
	action.save(&sys).await.unwrap();

	assert_unauthorized(world.call(&world.anonymous(), ask()).await);
	for actor in [&other, &case.participant] {
		assert_not_found(world.call(&actor.identity, ask()).await);
	}
	world
		.call(&case.creator.identity, case.resolve(false))
		.await
		.unwrap();
	for actor in [&case.creator, &case.reviewer] {
		assert_conflict(world.call(&actor.identity, ask()).await, "alreadyResolved");
	}
}

#[tokio::test]
async fn closed_accounts_cannot_review_or_have_an_appeal_settled() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let sys = world.db.system("simulate closures with stale sessions");
	for actor in [&case.creator, &case.reviewer] {
		NewAccountClosureRow {
			account_id: actor.account(),
		}
		.insert(&sys)
		.await
		.unwrap();
		assert_forbidden(
			world
				.call(&actor.identity, ListReviewAppeals { after: None })
				.await,
			"accountClosed",
		);
		assert_forbidden(
			world.call(&actor.identity, CountWaitingAppeals {}).await,
			"accountClosed",
		);
		assert_forbidden(
			world.call(&actor.identity, case.resolve(true)).await,
			"accountClosed",
		);
	}
	let active = world.person("active@example.com").await;
	world.grant_reviewer(&active).await;
	assert_eq!(waiting(&world, &active.identity).await, 1);
	NewAccountClosureRow {
		account_id: case.participant.account(),
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(
		world
			.call(&active.identity, ListReviewAppeals { after: None })
			.await
			.unwrap()
			.is_empty()
	);
	assert_eq!(waiting(&world, &active.identity).await, 0);
	assert_not_found(world.call(&active.identity, case.resolve(true)).await);
	assert_eq!(AppealResolutionRow::query().count(&sys).await.unwrap(), 0);
}

#[tokio::test]
async fn a_missing_original_blocks_an_overturn_even_after_a_worker_retry() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let db = world.db.system("simulate retention during an appeal");
	let proof = Evidence::query().one(&db).await.unwrap();
	world
		.backend
		.0
		.evidence_store
		.delete_version(
			proof.storage_path.as_deref().unwrap(),
			proof.storage_version_id.as_deref().unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(
		Box::pin(verily_backend::jobs::run_evidence_verification_sweep(
			&world.db,
			&world.backend,
		))
		.await
		.unwrap(),
		1
	);
	assert_eq!(EvidenceDecision::query().count(&db).await.unwrap(), 2);
	for actor in [&case.creator, &case.reviewer] {
		assert_conflict(
			world.call(&actor.identity, case.resolve(true)).await,
			"reviewMediaUnavailable",
		);
		// Storage can be out of reach for a moment, so the list doesn't look.
		assert!(!case.accept_blocked(&world, &actor.identity).await);
		case.assert_open(&world).await;
	}
}

#[tokio::test]
async fn competing_overturns_append_one_decision_and_reserve_once() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let sys = world.db.system("observe appeal settlement");
	let (first, second) = tokio::join!(
		world.call(&case.creator.identity, case.resolve(true)),
		world.call(&case.creator.identity, case.resolve(true)),
	);
	let (result, conflict) = match (first, second) {
		(Ok(ok), other) | (other, Ok(ok)) => (ok, other),
		(first, second) => panic!("neither resolution succeeded: {first:?}, {second:?}"),
	};
	assert_eq!(result.status, AppealStatus::Accepted);
	assert_conflict(conflict, "alreadyResolved");
	let payout = RewardPayoutRow::query().one(&sys).await.unwrap();
	assert_eq!(payout.account_id, case.participant.account().uuid());
	assert_eq!(payout.payout_index, 0);
	assert!(payout.person_accepted_by.is_none());
	assert_conflict(
		world
			.call(&case.reviewer.identity, case.resolve(true))
			.await,
		"alreadyResolved",
	);
	let attempt = Attempt::query().one(&sys).await.unwrap();
	assert_eq!(attempt.status, "verified");
	assert!(attempt.rejection_code.is_none());
	assert!(attempt.verified_at.is_some());
	assert_eq!(attempt.reward_outcome.as_deref(), Some("won"));
	assert_eq!(attempt.id.uuid(), payout.attempt_id);
	assert_eq!(RewardPayoutRow::query().count(&sys).await.unwrap(), 1);
	assert_eq!(
		RewardPoolRow::get(&sys, payout.pool_id)
			.await
			.unwrap()
			.payouts_reserved,
		1
	);
	assert_eq!(
		ActionRow::get(&sys, case.action.id)
			.await
			.unwrap()
			.verified_completions,
		1
	);
	assert_eq!(AppealResolutionRow::query().count(&sys).await.unwrap(), 1);
	let decisions = EvidenceDecision::query()
		.order_by(|d| d.id.asc())
		.all(&sys)
		.await
		.unwrap();
	assert_eq!(decisions.len(), 3);
	assert_eq!(decisions[1].status, "rejected");
	assert_eq!(decisions[2].evidence_id, decisions[1].evidence_id);
	assert_eq!(decisions[2].status, "accepted");
	assert_eq!(decisions[2].verifier_type, "appeal-review");
	assert_eq!(decisions[2].reviewed_by, Some(case.creator.account()));
}

#[tokio::test]
async fn overturn_leaves_other_proof_pending_and_honors_capacity() {
	for (title, expected) in [
		("Westminster", AttemptStatus::PendingReview),
		("book market", AttemptStatus::CapacityReached),
	] {
		let world = world().await;
		let mut case = OpenAppeal::new(&world, title).await;
		let sys = world.db.system("inspect partial settlement");
		if expected == AttemptStatus::CapacityReached {
			case.action.verified_completions = 1;
			case.action.max_verified_completions = Some(1);
			case.action.save(&sys).await.unwrap();
		}
		world
			.call(&case.creator.identity, case.resolve(true))
			.await
			.unwrap();
		assert_eq!(status(&world, &case.participant).await, expected);
		assert_eq!(
			ActionRow::get(&sys, case.action.id)
				.await
				.unwrap()
				.verified_completions,
			case.action.verified_completions
		);
		assert_eq!(RewardPayoutRow::query().count(&sys).await.unwrap(), 0);
		assert!(
			Attempt::query()
				.one(&sys)
				.await
				.unwrap()
				.verified_at
				.is_none()
		);
		if expected == AttemptStatus::PendingReview {
			let pending = world
				.call(&case.reviewer.identity, ListReviewQueue {})
				.await
				.unwrap();
			assert_eq!(pending.len(), 1);
			world
				.call(
					&case.reviewer.identity,
					review(&pending[0].id, true, "Checked."),
				)
				.await
				.unwrap();
			assert_eq!(
				status(&world, &case.participant).await,
				AttemptStatus::Verified
			);
		}
	}
}

/// Puts something in the way of the reward of an appealed attempt, or takes it
/// away again.
async fn change_reward(world: &World, case: &OpenAppeal, change: &str) {
	let sys = world.db.system("change what an appealed attempt can win");
	let mut pool = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(case.action.id))
		.one(&sys)
		.await
		.unwrap();
	let sent_at = Evidence::query()
		.order_by(|row| row.submitted_at.asc())
		.first(&sys)
		.await
		.unwrap()
		.unwrap()
		.submitted_at;
	match change {
		"as it was" | "its other proof waits" => {}
		"its other proof is accepted" => accept_other_proof(world, None).await,
		// Such a reward needed a reviewer then.
		"its other proof was held for its reward" => {
			accept_other_proof(world, None).await;
			let accepted = EvidenceDecision::query()
				.filter(|row| row.status.eq("accepted"))
				.one(&sys)
				.await
				.unwrap();
			NewEvidenceDecision {
				evidence_id: accepted.evidence_id,
				status: "manual_review".into(),
				verifier_type: "payout-value-review".into(),
				reason_code: "high_value_payout_review".into(),
				summary: String::new(),
				reviewed_by: None,
			}
			.insert(&sys)
			.await
			.unwrap();
		}
		"the reward ended since" => {
			pool.status = "ended".into();
			pool.expires_at = chrono::Utc::now();
		}
		"the reward ended before the proof came" => {
			pool.status = "ended".into();
			pool.expires_at = sent_at - chrono::Duration::seconds(1);
		}
		"the creator can take the rest back" => pool.refund_after = chrono::Utc::now(),
		"the escrow was never funded" => pool.status = "awaitingFunding".into(),
		"every payout is taken" => pool.payouts_reserved = pool.max_payouts,
		"they won it before" => {
			reserve_payout(
				&sys,
				&world.rewards,
				pool.chain_pool_id,
				Uuid::new_v4(),
				case.participant.account().uuid(),
				sent_at,
			)
			.await
			.unwrap();
			return;
		}
		"there is no reward" => {
			RewardPoolRow::query()
				.filter(|row| row.id.eq(pool.id))
				.delete(&sys)
				.await
				.unwrap();
			return;
		}
		"the action has all it asked for" => {
			let mut action = ActionRow::get(&sys, case.action.id).await.unwrap();
			action.verified_completions = 1;
			action.max_verified_completions = Some(1);
			action.save(&sys).await.unwrap();
		}
		_ => unreachable!("{change}"),
	}
	pool.save(&sys).await.unwrap();
}

/// A check, or this reviewer, accepts the proof that nobody turned down.
async fn accept_other_proof(world: &World, reviewer: Option<&Person>) {
	let sys = world.db.system("accept the proof that wasn't turned down");
	let rejected = EvidenceDecision::query()
		.filter(|row| row.status.eq("rejected"))
		.one(&sys)
		.await
		.unwrap();
	let other = Evidence::query()
		.filter(|row| row.id.ne(rejected.evidence_id))
		.one(&sys)
		.await
		.unwrap();
	NewEvidenceDecision {
		evidence_id: other.id,
		status: "accepted".into(),
		verifier_type: reviewer.map_or("geofence", |_| "human-review").into(),
		reason_code: "accepted_in_a_test".into(),
		summary: String::new(),
		reviewed_by: reviewer.map(Person::account),
	}
	.insert(&sys)
	.await
	.unwrap();
}

/// What the appealed attempt was paid once `who` accepted the appeal.
async fn paid_by_accepting(world: &World, case: &OpenAppeal, who: &Person) -> Option<i64> {
	let decided = world.call(&who.identity, case.resolve(true)).await.unwrap();
	assert_eq!(decided.reward_label, None, "only of one that waits");
	let sys = world.db.system("read what an accepted appeal paid");
	let attempt = Attempt::query().one(&sys).await.unwrap();
	RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(attempt.id.uuid()))
		.first(&sys)
		.await
		.unwrap()
		.map(|payout| payout.amount)
}

#[tokio::test]
async fn an_appeal_names_the_reward_exactly_when_accepting_it_pays_one() {
	const MARKET: &str = "book market";
	for (title, change, label) in [
		(MARKET, "as it was", Some("1 USDC")),
		(MARKET, "the reward ended since", Some("1 USDC")),
		(MARKET, "the reward ended before the proof came", None),
		(MARKET, "the creator can take the rest back", None),
		(MARKET, "the escrow was never funded", None),
		(MARKET, "every payout is taken", None),
		(MARKET, "they won it before", None),
		(MARKET, "there is no reward", None),
		(MARKET, "the action has all it asked for", None),
		("Westminster", "its other proof waits", None),
		("Westminster", "its other proof is accepted", Some("2 USDC")),
		(
			"Westminster",
			"its other proof was held for its reward",
			Some("2 USDC"),
		),
	] {
		let world = world().await;
		let case = OpenAppeal::new(&world, title).await;
		change_reward(&world, &case, change).await;
		for who in [&case.creator, &case.reviewer] {
			let item = case.listed(&world, &who.identity).await;
			assert!(!item.accept_blocked, "{change}");
			assert_eq!(item.reward_label.as_deref(), label, "{change}");
		}
		let paid = paid_by_accepting(&world, &case, &case.creator).await;
		let paid = paid.map(|atoms| format!("{} USDC", atoms / 1_000_000));
		assert_eq!(paid.as_deref(), label, "{change}");
	}
}

/// What `who` reads as the answers to their appeals: in Me, and on the action's
/// own page.
async fn answers(world: &World, case: &OpenAppeal, who: &Person) -> [Vec<Option<String>>; 2] {
	let page = GetAction {
		action_id: case.action.id.to_string(),
	};
	let mine = world.call(&who.identity, ListMyAttempts {}).await.unwrap();
	let page = world.call(&who.identity, page).await.unwrap();
	[mine, page.mine.into_iter().collect()]
		.map(|rows| rows.into_iter().map(|row| row.appeal_answer).collect())
}

#[tokio::test]
async fn the_answer_to_an_appeal_reaches_only_whoever_sent_it() {
	for overturn in [false, true] {
		let world = world().await;
		let case = OpenAppeal::new(&world, "book market").await;
		let other = world.person("other@example.com").await;
		pending_attempt(&world, &other, "book market").await;
		assert_eq!(
			answers(&world, &case, &case.participant).await,
			[[None], [None]]
		);
		world
			.call(&case.creator.identity, case.resolve(overturn))
			.await
			.unwrap();
		let answer = Some("Checked the original.".to_owned());
		assert_eq!(
			answers(&world, &case, &case.participant).await,
			[[answer.clone()], [answer]]
		);
		assert_eq!(answers(&world, &case, &other).await, [[None], [None]]);
		for decider in [&case.creator, &case.reviewer] {
			assert!(answers(&world, &case, decider).await.concat().is_empty());
		}
	}
}

/// One read answers for the whole list, so each attempt has to find its own.
#[tokio::test]
async fn each_attempt_in_a_list_has_the_answer_to_its_own_appeal() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	let db = world.db.system("plant decided appeals in a test");
	let mut planted = Vec::new();
	for (needle, answer) in [
		("book market", Some("Too quiet.")),
		("squats", Some("Only nine.")),
		("Westminster", None),
	] {
		let (attempt, _) = begin(&world, &ada, needle).await;
		if let Some(answer) = answer {
			let appeal = NewAppeal {
				attempt_id: Id::from_uuid(attempt.parse().unwrap()),
				participant_id: ada.account(),
				reason: "Please look again.".into(),
				status: "upheld".into(),
			}
			.insert(&db)
			.await
			.unwrap();
			NewAppealResolutionRow {
				appeal_id: appeal.id,
				resolved_by: rex.account(),
				decision: "upheld".into(),
				note: answer.into(),
			}
			.insert(&db)
			.await
			.unwrap();
		}
		planted.push((attempt, answer.map(str::to_owned)));
	}
	let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	let mut listed: Vec<_> = mine
		.into_iter()
		.map(|row| (row.id, row.appeal_answer))
		.collect();
	listed.sort();
	planted.sort();
	assert_eq!(listed, planted);
}

#[tokio::test]
async fn a_large_reward_is_named_to_a_reviewer_once_one_has_seen_the_other_proof() {
	for (seen_by_reviewer, label) in [(false, None), (true, Some("2 USDC"))] {
		let world = world_of_large_rewards().await;
		let case = OpenAppeal::new(&world, "Westminster").await;
		accept_other_proof(&world, seen_by_reviewer.then_some(&case.reviewer)).await;
		// The creator can't accept this one.
		let item = case.listed(&world, &case.creator.identity).await;
		assert!(item.accept_blocked);
		assert_eq!(item.reward_label, None);
		let item = case.listed(&world, &case.reviewer.identity).await;
		assert_eq!(item.reward_label.as_deref(), label);
		let paid = paid_by_accepting(&world, &case, &case.reviewer).await;
		assert_eq!(paid.is_some(), seen_by_reviewer);
	}
}

#[tokio::test]
async fn each_appeal_in_a_list_names_its_own_reward() {
	let world = world().await;
	let bridge = OpenAppeal::new(&world, "Westminster").await;
	accept_other_proof(&world, None).await;
	let market = OpenAppeal::new(&world, "book market").await;
	let other = world.person("other@example.com").await;
	let db = world.db.system("appeal about the same action in a test");
	let other = plant_appeal(&db, &market, &other, "other".into()).await;
	let labels = async || {
		let listed = world
			.call(&bridge.creator.identity, ListReviewAppeals { after: None })
			.await
			.unwrap();
		[&bridge.id, &market.id, &other].map(|id| {
			let item = listed.iter().find(|item| item.id == *id).unwrap();
			item.reward_label.clone()
		})
	};
	let [two, one] = ["2 USDC", "1 USDC"].map(|label| Some(label.to_owned()));
	assert_eq!(labels().await, [two.clone(), one.clone(), one.clone()]);
	// What someone won with one action counts neither for another action nor for
	// anyone else.
	change_reward(&world, &market, "they won it before").await;
	assert_eq!(labels().await, [two, None, one]);
}

/// A world in which every reward is large enough to need a reviewer.
async fn world_of_large_rewards() -> World {
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	world_with(rewards).await
}

#[tokio::test]
async fn a_creator_hears_of_a_reviewer_only_when_the_role_is_all_they_lack() {
	let world = world_of_large_rewards().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let creator = &case.creator.identity;
	let sys = world.db.system("put more in the way of an appeal");
	assert!(case.reviewer_can_accept(&world, creator).await);

	let attempt = Attempt::query().one(&sys).await.unwrap();
	let mut hold = NewModerationCaseRow {
		reporter_id: case.participant.account(),
		owner_id: None,
		target_kind: "attempt".into(),
		target_id: attempt.id.to_string(),
		reason: "unsafe_location".into(),
		holds_on_report: false,
		status: "held".into(),
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(!case.reviewer_can_accept(&world, creator).await, "held");
	hold.status = "cleared".into();
	hold.save(&sys).await.unwrap();
	assert!(case.reviewer_can_accept(&world, creator).await);

	// Nobody accepts their own proof, so this reviewer can't be the one.
	world.grant_reviewer(&case.participant).await;
	sys.execute(Statement::new(
		"UPDATE auth_accounts SET disabled_at = $1 WHERE id = $2",
		vec![
			Value::Timestamp(chrono::Utc::now()),
			Value::Uuid(case.reviewer.account().uuid()),
		],
	))
	.await
	.unwrap();
	assert!(!case.reviewer_can_accept(&world, creator).await, "disabled");
	let second = world.person("second@example.com").await;
	world.grant_reviewer(&second).await;
	assert!(case.reviewer_can_accept(&world, creator).await);
	NewAccountClosureRow {
		account_id: second.account(),
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(!case.reviewer_can_accept(&world, creator).await, "closed");
}

#[tokio::test]
async fn a_creator_is_not_sent_to_a_reviewer_about_two_rejected_proofs() {
	let world = world_of_large_rewards().await;
	let case = OpenAppeal::new(&world, "Westminster").await;
	let creator = &case.creator.identity;
	let sys = world.db.system("reject the second proof as well");
	assert!(case.reviewer_can_accept(&world, creator).await);
	let rejected = EvidenceDecision::query()
		.filter(|row| row.status.eq("rejected"))
		.one(&sys)
		.await
		.unwrap();
	let other = Evidence::query()
		.filter(|row| row.id.ne(rejected.evidence_id))
		.one(&sys)
		.await
		.unwrap();
	NewEvidenceDecision {
		evidence_id: other.id,
		status: "rejected".into(),
		verifier_type: "human-review".into(),
		reason_code: "manual_review_rejected".into(),
		summary: "Also unclear.".into(),
		reviewed_by: Some(case.reviewer.account()),
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(!case.reviewer_can_accept(&world, creator).await);
	// They hear of the role alone, which would hide the second reason.
	assert_forbidden(world.call(creator, case.resolve(true)).await, "notReviewer");
	assert_conflict(
		world
			.call(&case.reviewer.identity, case.resolve(true))
			.await,
		"ambiguousProof",
	);
	case.assert_open(&world).await;
}

#[tokio::test]
async fn a_creator_is_not_sent_to_a_reviewer_once_the_recording_is_deleted() {
	let world = world_of_large_rewards().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let creator = &case.creator.identity;
	let sweep = async |unix| {
		let at = chrono::DateTime::from_timestamp(unix, 0).unwrap();
		verily_backend::jobs::run_evidence_retention_sweep_at(&world.db, &world.backend, at)
			.await
			.unwrap()
	};
	let sys = world.db.system("read when the appeal was sent");
	let sent_at = Appeal::query().one(&sys).await.unwrap().created_at;
	let item = case.listed(&world, creator).await;
	assert_eq!(item.sent_at_unix, Some(sent_at.timestamp()));
	// The page says until when it stays, and the sweep keeps to that.
	let until = item.proof_until_unix.unwrap();
	assert_eq!(sweep(until).await, 0);
	assert!(case.reviewer_can_accept(&world, creator).await);
	assert_eq!(sweep(until + 1).await, 1);
	assert!(!case.reviewer_can_accept(&world, creator).await);
	let item = case.listed(&world, creator).await;
	assert_eq!(item.proof_until_unix, None);
	assert_conflict(
		world
			.call(&case.reviewer.identity, case.resolve(true))
			.await,
		"reviewMediaUnavailable",
	);
	case.assert_open(&world).await;
}

#[tokio::test]
async fn nobody_is_offered_to_accept_an_appeal_once_its_recording_is_deleted() {
	// The reward is small, so the creator could accept it too.
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let deciders = [&case.creator.identity, &case.reviewer.identity];
	let mut last_moment = 0;
	for who in deciders {
		let item = case.listed(&world, who).await;
		assert!(!item.accept_blocked);
		last_moment = item.proof_until_unix.unwrap();
	}
	let after = chrono::DateTime::from_timestamp(last_moment + 1, 0).unwrap();
	let deleted =
		verily_backend::jobs::run_evidence_retention_sweep_at(&world.db, &world.backend, after)
			.await
			.unwrap();
	assert_eq!(deleted, 1);
	for who in deciders {
		// It still counts as waiting for their answer.
		let item = case.listed(&world, who).await;
		assert!(item.accept_blocked && !item.reviewer_can_accept);
		assert_conflict(
			world.call(who, case.resolve(true)).await,
			"reviewMediaUnavailable",
		);
	}
	case.assert_open(&world).await;
	world.call(deciders[0], case.resolve(false)).await.unwrap();
	assert_eq!(waiting(&world, deciders[0]).await, 0);
}

#[tokio::test]
async fn every_appeal_is_counted_and_can_be_reached() {
	more_appeals_than_one_answer_lists(&world_of_large_rewards().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_waiting_appeals_test with PostGIS"]
async fn postgres_counts_every_appeal_and_lists_them_all() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_waiting_appeals_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = 1;
	more_appeals_than_one_answer_lists(&build_world(db, rewards)).await;
}

/// The same proof and refusal as in `case` for the same action, with an appeal by
/// `who`. Returns the appeal's id.
async fn plant_appeal(db: &Db, case: &OpenAppeal, who: &Person, key: String) -> String {
	let appeal = NewAppeal {
		attempt_id: plant_rejection(db, case, who, key).await,
		participant_id: who.account(),
		reason: "Please look again.".into(),
		status: "open".into(),
	};
	appeal.insert(db).await.unwrap().id.to_string()
}

/// An attempt of `who` whose proof was rejected like the one in `case`.
async fn plant_rejection(db: &Db, case: &OpenAppeal, who: &Person, key: String) -> Id<Attempt> {
	let first = Appeal::get(db, Id::from_uuid(case.id.parse().unwrap()))
		.await
		.unwrap();
	let proof = Evidence::query()
		.filter(|row| row.attempt_id.eq(first.attempt_id))
		.one(db)
		.await
		.unwrap();
	let attempt = NewAttempt {
		action_id: case.action.id,
		participant_id: who.account(),
		period_key: key.clone(),
		idempotency_key: key,
		status: "rejected".into(),
		verification_score: None,
		rejection_code: Some("proof_rejected".into()),
		reward_outcome: None,
		submitted_at: Some(chrono::Utc::now()),
		verified_at: None,
	}
	.insert(db)
	.await
	.unwrap();
	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key: proof.requirement_key,
		kind: proof.kind,
		storage_path: proof.storage_path,
		storage_version_id: proof.storage_version_id,
		mime_type: proof.mime_type,
		sha256_digest: proof.sha256_digest,
		byte_length: proof.byte_length,
		provenance_level: proof.provenance_level,
		capture_manifest: None,
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement: None,
		captured_at: proof.captured_at,
	}
	.insert(db)
	.await
	.unwrap();
	NewEvidenceDecision {
		evidence_id: evidence.id,
		status: "rejected".into(),
		verifier_type: "human-review".into(),
		reason_code: "manual_review_rejected".into(),
		summary: "Not clear enough.".into(),
		reviewed_by: Some(case.reviewer.account()),
	}
	.insert(db)
	.await
	.unwrap();
	attempt.id
}

/// The creator has to leave the oldest hundred and one to the reviewers. Only
/// the newest is theirs to answer, because nobody can accept it.
async fn more_appeals_than_one_answer_lists(world: &World) {
	const OLDER: u32 = 101;
	let case = OpenAppeal::new(world, "book market").await;
	let ada = world.person("ada@example.com").await;
	let db = world.db.system("send many more appeals in a test");
	for index in 0..OLDER {
		plant_appeal(&db, &case, &ada, format!("older-{index}")).await;
	}
	// All in one moment, so only their ids say which one comes next.
	Appeal::update()
		.filter(|row| row.participant_id.eq(ada.account()))
		.set(
			|row| row.created_at,
			chrono::Utc::now() - chrono::Duration::days(1),
		)
		.run(&db)
		.await
		.unwrap();
	NewModerationCaseRow {
		reporter_id: case.reviewer.account(),
		owner_id: None,
		target_kind: "account".into(),
		target_id: case.participant.account().to_string(),
		reason: "fraud".into(),
		holds_on_report: false,
		status: "held".into(),
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&db)
	.await
	.unwrap();

	let list = async |who: &Person, after: Option<&String>| {
		let after = after.cloned();
		world
			.call(&who.identity, ListReviewAppeals { after })
			.await
			.unwrap()
	};
	let first = list(&case.creator, None).await;
	assert_eq!(first.len(), 100);
	assert!(first.iter().all(|item| item.reviewer_can_accept));
	let last = first.iter().filter(|item| item.more_follow);
	let last = last.map(|item| &item.id).collect::<Vec<_>>();
	assert_eq!(last, [&first[99].id]);
	let rest = list(&case.creator, Some(last[0])).await;
	assert_eq!((rest.len(), &rest[1].id), (2, &case.id));
	assert!(rest.iter().all(|item| !item.more_follow));
	let ids = first.iter().chain(&rest).map(|item| &item.id);
	let ids = ids.collect::<std::collections::HashSet<_>>();
	assert_eq!(ids.len(), 102, "each of them once");

	// Accepting one of them would pay, whichever a reviewer picks.
	for item in list(&case.reviewer, None).await {
		assert_eq!(item.reward_label.as_deref(), Some("1 USDC"));
	}

	assert_eq!(waiting(world, &case.creator.identity).await, 1);
	assert_eq!(waiting(world, &case.reviewer.identity).await, OLDER + 1);
	// Their own never counts, and nobody else is told of any.
	assert_eq!(waiting(world, &ada.identity).await, 0);
	world.grant_reviewer(&ada).await;
	assert_eq!(waiting(world, &ada.identity).await, 1);
	assert!(
		list(&case.participant, Some(last[0])).await.is_empty(),
		"an id from elsewhere opens nothing"
	);

	// The one the page follows can be decided in the meantime.
	let decided = ResolveAppeal {
		appeal_id: last[0].clone(),
		..case.resolve(false)
	};
	world.call(&case.reviewer.identity, decided).await.unwrap();
	assert_eq!(list(&case.creator, Some(last[0])).await, rest);
	assert_eq!(waiting(world, &case.reviewer.identity).await, OLDER);
	assert_invalid(
		world
			.call(
				&case.creator.identity,
				ListReviewAppeals {
					after: Some("malformed".into()),
				},
			)
			.await,
		"invalidRequest",
	);
	// An older app doesn't know that there can be more.
	let older: ListReviewAppeals = serde_json::from_value(serde_json::json!({})).unwrap();
	assert_eq!(older.after, None);

	// The person behind the one that the page follows can be gone, too.
	let closure = NewAccountClosureRow {
		account_id: ada.account(),
	};
	closure.insert(&db).await.unwrap();
	let ids = |items: Vec<AppealItem>| items.into_iter().map(|item| item.id).collect::<Vec<_>>();
	let newest = [case.id.clone()];
	assert_eq!(ids(list(&case.creator, Some(last[0])).await), newest);

	// The newest one is on somebody else's action now, and the others aren't.
	// Whoever decides it can't tell from the answer that the others exist.
	let other = world.person("other@example.com").await;
	let mut theirs = ActionRow::query()
		.filter(|row| row.id.ne(case.action.id))
		.order_by(|row| row.id.asc())
		.first(&db)
		.await
		.unwrap()
		.unwrap();
	theirs.creator_id = other.account().uuid();
	theirs.save(&db).await.unwrap();
	Attempt::update()
		.filter(|row| row.participant_id.eq(case.participant.account()))
		.set(|row| row.action_id, theirs.id)
		.run(&db)
		.await
		.unwrap();
	assert_eq!(ids(list(&other, None).await), newest);
	assert_eq!(ids(list(&case.reviewer, Some(last[0])).await), newest);
	let unknown = Uuid::now_v7().to_string();
	for after in [last[0], &unknown] {
		assert!(list(&other, Some(after)).await.is_empty(), "{after}");
	}
}

#[tokio::test]
async fn a_creator_is_sent_to_a_reviewer_only_with_the_signature_that_settling_needs() {
	let world = world_of_large_rewards().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let creator = world.requiring_signatures(&case.creator);
	let reviewer = world.requiring_signatures(&case.reviewer);
	let sys = world.db.system("sign the recording");
	let mut proof = Evidence::query().one(&sys).await.unwrap();
	"secure_enclave_attested".clone_into(&mut proof.provenance_level);
	proof.save(&sys).await.unwrap();
	assert!(!case.reviewer_can_accept(&world, &creator).await);
	let refused = async || {
		// Not with `listed`, because the count of those that wait only sees that
		// there is a signature.
		let listed = world.call(&creator, ListReviewAppeals { after: None });
		let item = listed.await.unwrap().remove(0);
		assert!(item.accept_blocked && !item.reviewer_can_accept);
		assert_eq!(case.listed(&world, &reviewer).await.reward_label, None);
		assert_conflict(
			world.call(&reviewer, case.resolve(true)).await,
			"reviewClosed",
		);
	};
	refused().await;

	let window = CaptureWindowRow::query().one(&sys).await.unwrap();
	let attempt = proof.attempt_id.to_string();
	let digest = proof.sha256_digest.clone().unwrap();
	let request = verily_shared::capture_integrity_request_hash(
		&attempt,
		&proof.requirement_key,
		&window.challenge,
		&digest,
	)
	.unwrap();
	let manifest = verily_shared::capture_provenance_manifest(
		&attempt,
		&proof.requirement_key,
		&request,
		&digest,
	)
	.unwrap();
	// A signature alone isn't enough. It has to be about this capture.
	proof.capture_signature = Some("signature".into());
	proof.capture_manifest = Some(STANDARD.encode("another capture"));
	proof.save(&sys).await.unwrap();
	refused().await;

	proof.capture_manifest = Some(STANDARD.encode(manifest));
	proof.save(&sys).await.unwrap();
	assert!(case.reviewer_can_accept(&world, &creator).await);
	let item = case.listed(&world, &reviewer).await;
	assert_eq!(item.reward_label.as_deref(), Some("1 USDC"));
	world.call(&reviewer, case.resolve(true)).await.unwrap();
	assert_eq!(
		status(&world, &case.participant).await,
		AttemptStatus::Verified
	);
}

#[tokio::test]
async fn above_threshold_appeal_needs_a_scoped_reviewer() {
	let world = world_of_large_rewards().await;
	let case = OpenAppeal::new(&world, "book market").await;
	assert!(
		case.reviewer_can_accept(&world, &case.creator.identity)
			.await
	);
	let theirs = case.listed(&world, &case.reviewer.identity).await;
	assert!(!theirs.accept_blocked && !theirs.reviewer_can_accept);
	assert_forbidden(
		world.call(&case.creator.identity, case.resolve(true)).await,
		"notReviewer",
	);
	case.assert_open(&world).await;
	// Simulate replay after an earlier reservation. A retry must use that
	// exact row and index, including when it still needs human acceptance.
	let sys = world.db.system("plant an outstanding reservation");
	let attempt = Attempt::query().one(&sys).await.unwrap();
	let pool = RewardPoolRow::query()
		.filter(|p| p.action_id.eq(case.action.id))
		.one(&sys)
		.await
		.unwrap();
	let reserved = verily_rewards::store::reserve_payout(
		&sys,
		&world.rewards,
		pool.chain_pool_id,
		attempt.id.uuid(),
		case.participant.account().uuid(),
		chrono::Utc::now(),
	)
	.await
	.unwrap();
	let existing = RewardPayoutRow::query().one(&sys).await.unwrap();
	assert!(existing.person_accepted_by.is_none());
	world
		.call(&case.reviewer.identity, case.resolve(true))
		.await
		.unwrap();
	let payout = RewardPayoutRow::query().one(&sys).await.unwrap();
	assert_eq!(payout.id, existing.id);
	assert_eq!(payout.payout_index, i64::from(reserved.payout_index));
	assert_eq!(
		RewardPoolRow::get(&sys, pool.id)
			.await
			.unwrap()
			.payouts_reserved,
		1
	);
	assert_eq!(
		payout.person_accepted_by,
		Some(case.reviewer.account().uuid())
	);
	assert!(payout.release_signature.is_none());
}

#[tokio::test]
async fn missing_ambiguous_and_stale_proof_do_not_consume_the_appeal() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "Westminster").await;
	let sys = world.db.system("simulate an additional proof decision");
	let rejected = EvidenceDecision::query()
		.filter(|d| d.status.eq("rejected"))
		.one(&sys)
		.await
		.unwrap();
	let other = Evidence::query()
		.filter(|e| e.id.ne(rejected.evidence_id))
		.one(&sys)
		.await
		.unwrap();
	NewEvidenceDecision {
		evidence_id: other.id,
		status: "rejected".into(),
		verifier_type: "human-review".into(),
		reason_code: "manual_review_rejected".into(),
		summary: "Also unclear.".into(),
		reviewed_by: Some(case.reviewer.account()),
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(
		!case
			.reviewer_can_accept(&world, &case.creator.identity)
			.await
	);
	assert_conflict(
		world.call(&case.creator.identity, case.resolve(true)).await,
		"ambiguousProof",
	);
	case.assert_open(&world).await;
	for id in [other.id, rejected.evidence_id] {
		NewEvidenceDecision {
			evidence_id: id,
			status: "accepted".into(),
			verifier_type: "human-review".into(),
			reason_code: "manual_review_accepted".into(),
			summary: "Already resolved.".into(),
			reviewed_by: Some(case.reviewer.account()),
		}
		.insert(&sys)
		.await
		.unwrap();
	}
	// Nobody can reject this one either.
	assert!(!case.accept_blocked(&world, &case.creator.identity).await);
	assert_conflict(
		world.call(&case.creator.identity, case.resolve(true)).await,
		"notRejected",
	);
	case.assert_open(&world).await;
	Evidence::query()
		.filter(|e| e.id.eq(other.id))
		.delete(&sys)
		.await
		.unwrap();
	assert!(case.accept_blocked(&world, &case.creator.identity).await);
	assert_conflict(
		world.call(&case.creator.identity, case.resolve(true)).await,
		"missingProof",
	);
	case.assert_open(&world).await;
}

#[tokio::test]
async fn safety_holds_and_integrity_rejections_cannot_be_overturned() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let sys = world
		.db
		.system("simulate a safety hold and attestation refusal");
	let attempt = Attempt::query().one(&sys).await.unwrap();
	for (kind, id) in [
		("action", case.action.id.to_string()),
		("attempt", attempt.id.to_string()),
		("account", case.participant.account().to_string()),
	] {
		let mut hold = NewModerationCaseRow {
			reporter_id: case.participant.account(),
			owner_id: None,
			target_kind: kind.into(),
			target_id: id,
			reason: "unsafe_location".into(),
			holds_on_report: false,
			status: "held".into(),
			notes: None,
			assigned_moderator_id: None,
		}
		.insert(&sys)
		.await
		.unwrap();
		assert!(
			!case
				.reviewer_can_accept(&world, &case.reviewer.identity)
				.await
		);
		assert_conflict(
			world
				.call(&case.reviewer.identity, case.resolve(true))
				.await,
			"reviewClosed",
		);
		case.assert_open(&world).await;
		hold.status = "cleared".into();
		hold.save(&sys).await.unwrap();
		assert!(!case.accept_blocked(&world, &case.reviewer.identity).await);
	}
	NewEvidenceDecision {
		evidence_id: Evidence::query().one(&sys).await.unwrap().id,
		status: "rejected".into(),
		verifier_type: "android-key-attestation".into(),
		reason_code: "capture_signature_invalid".into(),
		summary: String::new(),
		reviewed_by: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	assert_conflict(
		world
			.call(&case.reviewer.identity, case.resolve(true))
			.await,
		"reviewClosed",
	);
	case.assert_open(&world).await;
	NewEvidenceDecision {
		evidence_id: Evidence::query().one(&sys).await.unwrap().id,
		status: "rejected".into(),
		verifier_type: "human-review".into(),
		reason_code: "manual_review_rejected".into(),
		summary: "Later content decision.".into(),
		reviewed_by: Some(case.reviewer.account()),
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(case.accept_blocked(&world, &case.creator.identity).await);
	assert_conflict(
		world.call(&case.creator.identity, case.resolve(true)).await,
		"reviewClosed",
	);
	case.assert_open(&world).await;
}

#[tokio::test]
async fn a_late_resolution_conflict_rolls_back_proof_capacity_and_payout() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let sys = world.db.system("simulate an existing unique resolution");
	NewAppealResolutionRow {
		appeal_id: Id::from_uuid(case.id.parse().unwrap()),
		resolved_by: case.reviewer.account(),
		decision: "upheld".into(),
		note: "Existing decision.".into(),
	}
	.insert(&sys)
	.await
	.unwrap();
	assert!(
		world
			.call(&case.creator.identity, case.resolve(true))
			.await
			.is_err()
	);
	assert_eq!(
		status(&world, &case.participant).await,
		AttemptStatus::Rejected
	);
	assert_eq!(
		world
			.call(&case.participant.identity, ListMyAppeals {})
			.await
			.unwrap()[0]
			.status,
		AppealStatus::Pending
	);
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 2);
	assert_eq!(RewardPayoutRow::query().count(&sys).await.unwrap(), 0);
	assert_eq!(
		ActionRow::get(&sys, case.action.id)
			.await
			.unwrap()
			.verified_completions,
		0
	);
}

/// A mailer that first refuses this many emails.
#[derive(Clone, Default)]
struct Post {
	refuses: Arc<AtomicUsize>,
	sent: Mailbox,
}

impl Mailer for Post {
	fn send(&self, mail: Mail) -> MailFuture<'_> {
		let refused = self
			.refuses
			.try_update(SeqCst, SeqCst, |left| left.checked_sub(1));
		if refused.is_ok() {
			// Whoever stores this tells on the creator.
			let said = format!("{} can't get: {}", mail.to, mail.text);
			return Box::pin(std::future::ready(Err(MailError(said))));
		}
		self.sent.send(mail)
	}
}

/// `world` as a server at `origin` that sends its emails with `mailer`.
fn mailing<M: Mailer + Clone>(mut world: World, mailer: Option<&M>, origin: Option<&str>) -> World {
	let mut auth = Auth::builder(&world.db, Keys::single("test", [7; 32]));
	if let Some(origin) = origin {
		auth = auth.origin(origin);
	}
	let backend = Arc::get_mut(&mut world.backend.0).unwrap();
	backend.auth = Some(auth.mailer(Mailbox::new()).build().unwrap());
	backend.mailer = mailer.map(|mailer| Arc::new(mailer.clone()) as Arc<dyn Mailer>);
	world
}

const ORIGIN: Option<&str> = Some("https://verily.test/");

/// What the job for this creator does at `now`.
async fn mail_to(world: &World, creator: &Person, now: Timestamp) -> leptoskit_rpc::Result<()> {
	tell_creator(&world.db, &world.backend.0, creator.account(), now).await
}

/// The jobs that wait to email somebody about appeals, oldest first.
async fn mail_jobs(world: &World) -> Vec<JobRow> {
	JobRow::query()
		.filter(|job| job.name.eq("email_about_appeals"))
		.order_by(|job| job.created_at.asc())
		.all(&world.db.system("read the queued emails"))
		.await
		.unwrap()
}

async fn profile(world: &World, who: &Person) -> Account {
	let sys = world.db.system("read somebody's setting");
	Account::get(&sys, who.account()).await.unwrap()
}

/// When the last email to `who` goes or went out.
async fn email_at(world: &World, who: &Person) -> Option<Timestamp> {
	profile(world, who).await.appeals_email_at
}

/// As if the last email to `who` was for then.
async fn last_email(world: &World, who: &Person, at: Timestamp) {
	Account::update()
		.filter(|row| row.id.eq(who.account()))
		.set(|row| row.appeals_email_at, Some(at))
		.run(&world.db.system("move an email in a test"))
		.await
		.unwrap();
}

/// A new appeal to the creator of `case`, sent by somebody new.
async fn appeal_from(world: &World, case: &OpenAppeal, name: &str) {
	let who = world.person(&format!("{name}@example.com")).await;
	let sys = world.db.system("reject a proof in a test");
	let attempt = plant_rejection(&sys, case, &who, name.to_owned()).await;
	let appeal = SubmitAppeal {
		attempt_id: attempt.to_string(),
		reason: "Please look again.".into(),
	};
	world.call(&who.identity, appeal).await.unwrap();
}

/// Changes the one address of `who` with this statement.
async fn on_address_of(world: &World, who: &Person, change: &str) {
	let sql = format!("{change} WHERE account_id = $1");
	let change = Statement::new(sql, vec![Value::Uuid(who.account().uuid())]);
	let sys = world.db.system("change an address in a test");
	assert_eq!(sys.execute(change).await.unwrap(), 1);
}

/// When the job of an appeal that was sent now runs.
fn in_ten_minutes() -> Timestamp {
	leptoskit_db::now() + chrono::Duration::minutes(10)
}

#[tokio::test]
async fn a_creator_is_emailed_how_many_appeals_wait_and_nothing_about_them() {
	for (more, subject, text) in [
		(
			0,
			"An appeal is waiting for your answer",
			"Someone's proof for one of your actions was rejected, and they asked you to look \
			 again.\n\n\
			 Read it and answer: https://verily.test/appeals\n\n\
			 If there's a reward, it's only paid while one is left and its refund date hasn't \
			 passed, so don't wait too long.\n\n\
			 Verily sends this at most once a day. You can turn it off on that page.\n",
		),
		(
			2,
			"3 appeals are waiting for your answer",
			"Proof for your actions was rejected, and whoever sent it asked you to look again.\n\n\
			 Read them and answer: https://verily.test/appeals\n\n\
			 If there's a reward, it's only paid while one is left and its refund date hasn't \
			 passed, so don't wait too long.\n\n\
			 Verily sends this at most once a day. You can turn it off on that page.\n",
		),
	] {
		let post = Post::default();
		let world = mailing(world().await, Some(&post), ORIGIN);
		let case = OpenAppeal::new(&world, "book market").await;
		let sys = world.db.system("read the appeal");
		let at = email_at(&world, &case.creator).await;
		for index in 0..more {
			appeal_from(&world, &case, &format!("more-{index}")).await;
		}
		mail_to(&world, &case.creator, in_ten_minutes())
			.await
			.unwrap();
		let mails = post.sent.messages();
		let [mail] = mails.as_slice() else {
			panic!("one email: {mails:?}")
		};
		assert_eq!(mail.to, "creator@example.com");
		assert_eq!((mail.subject.as_str(), mail.text.as_str()), (subject, text));
		assert_eq!(mail.html, None);
		let appeal = Appeal::get(&sys, Id::from_uuid(case.id.parse().unwrap()))
			.await
			.unwrap();
		let participant = profile(&world, &case.participant).await.display_name;
		for told in [&appeal.reason, &participant, &case.action.title, &case.id] {
			assert!(
				!mail.subject.contains(told) && !mail.text.contains(told),
				"{told}"
			);
		}
		// The next one waits for a day after this.
		assert!(at.is_some());
		assert_eq!(email_at(&world, &case.creator).await, at);
		for other in [&case.participant, &case.reviewer] {
			assert_eq!(email_at(&world, other).await, None);
		}
	}
}

#[tokio::test]
async fn nobody_is_emailed_about_an_appeal_without_a_reason_or_a_way_to() {
	for why in [
		"no mailer",
		"no origin",
		"turned off",
		"closed",
		"disabled",
		"no address",
		"not verified",
		"not primary",
		"answered",
		"for the reviewers",
	] {
		let post = Post::default();
		let rewards = if why == "for the reviewers" {
			low_threshold()
		} else {
			planted_rewards()
		};
		let world = mailing(
			world_with(rewards).await,
			(why != "no mailer").then_some(&post),
			ORIGIN.filter(|_| why != "no origin"),
		);
		let case = OpenAppeal::new(&world, "book market").await;
		let creator = case.creator.account();
		let sys = world.db.system("keep an email from being sent");
		match why {
			"turned off" => {
				let off = SetAppealEmails { on: false };
				world.call(&case.creator.identity, off).await.unwrap();
			}
			"closed" => {
				let closure = NewAccountClosureRow {
					account_id: creator,
				};
				closure.insert(&sys).await.unwrap();
			}
			"disabled" => {
				let info = leptoskit_auth::RequestInfo::default();
				world.auth.disable(creator, &info).await.unwrap();
			}
			"no address" => {
				on_address_of(&world, &case.creator, "DELETE FROM auth_emails").await;
			}
			"not verified" => {
				let unverified = "UPDATE auth_emails SET verified_at = NULL";
				on_address_of(&world, &case.creator, unverified).await;
			}
			"not primary" => {
				let second = "UPDATE auth_emails SET is_primary = 0";
				on_address_of(&world, &case.creator, second).await;
			}
			"answered" => {
				let answer = case.resolve(false);
				world.call(&case.creator.identity, answer).await.unwrap();
			}
			"for the reviewers" => {
				assert!(
					case.reviewer_can_accept(&world, &case.creator.identity)
						.await
				);
			}
			_ => {}
		}
		mail_to(&world, &case.creator, in_ten_minutes())
			.await
			.unwrap();
		assert_eq!(post.sent.messages().len(), 0, "{why}");
		// So the next appeal doesn't wait for a day.
		assert_eq!(email_at(&world, &case.creator).await, None, "{why}");
		// But an email that is queued by now stays queued.
		let later = in_ten_minutes() + chrono::Duration::hours(1);
		last_email(&world, &case.creator, later).await;
		mail_to(&world, &case.creator, in_ten_minutes())
			.await
			.unwrap();
		assert_eq!(email_at(&world, &case.creator).await, Some(later), "{why}");
	}
}

#[tokio::test]
async fn an_appeal_queues_an_email_only_when_none_will_count_it() {
	use chrono::Duration;
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	let case = OpenAppeal::new(&world, "book market").await;
	let first = email_at(&world, &case.creator).await.unwrap();
	// That one is for the first appeal in ten minutes, and counts this one too.
	appeal_from(&world, &case, "soon").await;
	assert_eq!(email_at(&world, &case.creator).await, Some(first));
	assert_eq!(mail_jobs(&world).await.len(), 1);

	let (day, soon) = (Duration::hours(24), Duration::minutes(10));
	for (name, last, next) in [
		// It's so close that it may not count this one.
		("close", Duration::seconds(50), Some(day)),
		("sending", Duration::zero(), Some(day)),
		("an-hour-ago", -Duration::hours(1), Some(day)),
		(
			"nearly-a-day-ago",
			soon - day + Duration::minutes(1),
			Some(day),
		),
		("a-day-ago", -day, None),
		("last-week", -Duration::days(7), None),
	] {
		let queued = mail_jobs(&world).await.len();
		let before = leptoskit_db::now();
		last_email(&world, &case.creator, before + last).await;
		appeal_from(&world, &case, name).await;
		let after = leptoskit_db::now();
		let at = email_at(&world, &case.creator).await.unwrap();
		match next {
			Some(wait) => assert_eq!(at, before + last + wait, "{name}"),
			None => assert!(at >= before + soon && at <= after + soon, "{name}"),
		}
		let jobs = mail_jobs(&world).await;
		assert_eq!(jobs.len(), queued + 1, "{name}");
		assert_eq!(jobs[queued].run_at, at, "{name}");
		assert_eq!(
			jobs[queued].arguments.0,
			serde_json::json!({ "creator": case.creator.account() }),
			"{name}"
		);
		// The next one finds it queued.
		appeal_from(&world, &case, &format!("after-{name}")).await;
		assert_eq!(mail_jobs(&world).await.len(), queued + 1, "{name}");
	}
}

/// What an App asks somebody for is a private action of the App's owner. They
/// can't see an appeal there, so no email may tell them of one, not even while
/// others wait.
#[tokio::test]
async fn an_appeal_about_an_apps_request_queues_no_email_to_its_owner() {
	let world = world().await;
	let case = OpenAppeal::new(&world, "book market").await;
	let last = leptoskit_db::now() - chrono::Duration::days(2);
	last_email(&world, &case.creator, last).await;
	let queued = mail_jobs(&world).await.len();
	let sys = world.db.system("make it an App's request in a test");
	for (status, more) in [("private", 0), ("published", 1)] {
		let mut action = ActionRow::get(&sys, case.action.id).await.unwrap();
		status.clone_into(&mut action.status);
		action.save(&sys).await.unwrap();
		appeal_from(&world, &case, status).await;
		assert_eq!(mail_jobs(&world).await.len(), queued + more, "{status}");
		let untouched = email_at(&world, &case.creator).await == Some(last);
		assert_eq!(untouched, more == 0, "{status}");
	}
}

/// Two people whose appeals to one creator arrive together.
async fn two_appeals_at_once_queue_one_email(world: World) {
	let case = OpenAppeal::new(&world, "book market").await;
	let queued = mail_jobs(&world).await.len();
	let day = chrono::Duration::hours(24);
	for round in 0..3 {
		last_email(&world, &case.creator, leptoskit_db::now() - day * 2).await;
		let names = ["ada", "bea"].map(|name| format!("{name}-{round}"));
		tokio::join!(
			Box::pin(appeal_from(&world, &case, &names[0])),
			Box::pin(appeal_from(&world, &case, &names[1])),
		);
		assert_eq!(mail_jobs(&world).await.len(), queued + round + 1);
	}
}

#[tokio::test]
async fn appeals_that_arrive_at_once_queue_one_email() {
	two_appeals_at_once_queue_one_email(world().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_appeal_mail_test with PostGIS"]
async fn postgres_queues_one_email_for_appeals_that_arrive_at_once() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_appeal_mail_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	two_appeals_at_once_queue_one_email(world_on(db)).await;
}

#[tokio::test]
async fn an_email_that_was_refused_is_tried_again_for_whoever_still_waits() {
	for (meanwhile, sent) in [("nothing", 1), ("answered", 1), ("turned off", 0)] {
		let post = Post::default();
		let world = mailing(world().await, Some(&post), ORIGIN);
		let case = OpenAppeal::new(&world, "book market").await;
		appeal_from(&world, &case, "another").await;
		let at = email_at(&world, &case.creator).await;
		let now = in_ten_minutes();
		post.refuses.store(2, SeqCst);
		for _ in 0..2 {
			let refused = mail_to(&world, &case.creator, now).await.unwrap_err();
			// The participant's job keeps this, so it says nothing else.
			assert!(
				matches!(&refused, leptoskit_rpc::Error::Retry(said) if said == "emailNotSent"),
				"{refused:?}"
			);
			assert_eq!(email_at(&world, &case.creator).await, at);
		}
		match meanwhile {
			// The job's own appeal needs no answer any more, but the other one does.
			"answered" => {
				let answer = case.resolve(false);
				world.call(&case.creator.identity, answer).await.unwrap();
			}
			"turned off" => {
				let off = SetAppealEmails { on: false };
				world.call(&case.creator.identity, off).await.unwrap();
			}
			_ => {}
		}
		mail_to(&world, &case.creator, now).await.unwrap();
		assert_eq!(post.sent.messages().len(), sent, "{meanwhile}");
		let jobs = mail_jobs(&world).await;
		assert_eq!(jobs.len(), 1, "{meanwhile}");
	}
}

#[tokio::test]
async fn everybody_turns_only_their_own_emails_on_and_off() {
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let get = || GetAppealEmails {};
	for who in [&ada, &bea] {
		assert_eq!(world.call(&who.identity, get()).await, Ok(EmailSetting::On));
	}
	for (on, now) in [
		(false, EmailSetting::Off),
		(false, EmailSetting::Off),
		(true, EmailSetting::On),
		(false, EmailSetting::Off),
	] {
		let set = world.call(&ada.identity, SetAppealEmails { on }).await;
		assert_eq!(set, Ok(now));
		assert_eq!(world.call(&ada.identity, get()).await, Ok(now));
		assert_eq!(world.call(&bea.identity, get()).await, Ok(EmailSetting::On));
	}

	let nobody = world.anonymous();
	assert_unauthorized(world.call(&nobody, get()).await);
	assert_unauthorized(world.call(&nobody, SetAppealEmails { on: true }).await);
	let sys = world.db.system("close an account");
	on_address_of(&world, &bea, "DELETE FROM auth_emails").await;
	let none = Ok(EmailSetting::Unavailable);
	assert_eq!(world.call(&bea.identity, get()).await, none);
	let closure = NewAccountClosureRow {
		account_id: ada.account(),
	};
	closure.insert(&sys).await.unwrap();
	assert_forbidden(world.call(&ada.identity, get()).await, "accountClosed");
	let on = SetAppealEmails { on: true };
	assert_forbidden(world.call(&ada.identity, on).await, "accountClosed");
	assert!(!profile(&world, &ada).await.emails_about_appeals);

	for (post, origin) in [(None, ORIGIN), (Some(&post), None)] {
		let world = mailing(support::world().await, post, origin);
		let ada = world.person("ada@example.com").await;
		let answer = world.call(&ada.identity, get()).await;
		assert_eq!(answer, Ok(EmailSetting::Unavailable));
	}
}

#[tokio::test]
async fn an_appeal_queues_one_email_for_ten_minutes_later() {
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	let before = leptoskit_db::now();
	let case = OpenAppeal::new(&world, "book market").await;
	let sys = world.db.system("find the appealed attempt");
	let appeal = Appeal::query().one(&sys).await.unwrap();
	let again = SubmitAppeal {
		attempt_id: appeal.attempt_id.to_string(),
		reason: "Please look at it once more.".into(),
	};
	let short = SubmitAppeal {
		reason: "No".into(),
		..again.clone()
	};
	for refused in [again, short] {
		let answer = world.call(&case.participant.identity, refused).await;
		answer.unwrap_err();
	}
	let jobs = mail_jobs(&world).await;
	let [job] = jobs.as_slice() else {
		panic!("one job: {jobs:?}")
	};
	assert_eq!(
		job.arguments.0,
		serde_json::json!({ "creator": case.creator.account() })
	);
	let wait = chrono::Duration::minutes(10);
	assert!(job.run_at >= before + wait && job.run_at <= leptoskit_db::now() + wait);

	// Ten minutes later, a worker sends it.
	let due = Statement::new(
		"UPDATE rpc_jobs SET run_at = $1 WHERE id = $2",
		vec![Value::Timestamp(before), Value::Uuid(job.id.uuid())],
	);
	assert_eq!(sys.execute(due).await.unwrap(), 1);
	let worker = verily_backend::jobs::start_worker(world.db.clone(), world.backend.clone());
	assert!(eventually(async || post.sent.messages().len() == 1).await);
	drop(worker);
	assert_eq!(post.sent.messages()[0].to, "creator@example.com");
}

/// What the job for the email about results that was due to `who` `at` does then.
async fn mail_results(world: &World, who: &Person, at: Timestamp) -> leptoskit_rpc::Result<()> {
	tell_participant(&world.db, &world.backend.0, who.account(), at, at).await
}

/// When an email about results is due to `who`, and when the last one went out.
async fn result_mail(world: &World, who: &Person) -> (Option<Timestamp>, Option<Timestamp>) {
	let account = profile(world, who).await;
	(account.results_email_at, account.results_emailed_at)
}

/// As if that is how it stands for `who`.
async fn set_result_mail(
	world: &World,
	who: &Person,
	due: Option<Timestamp>,
	last: Option<Timestamp>,
) {
	Account::update()
		.filter(|row| row.id.eq(who.account()))
		.set(|row| row.results_email_at, due)
		.set(|row| row.results_emailed_at, last)
		.run(&world.db.system("move an email in a test"))
		.await
		.unwrap();
}

/// Moves the time at which the server got the proof of `attempt`.
async fn proof_arrived(world: &World, attempt: &str, at: Timestamp) {
	let moved = Statement::new(
		"UPDATE evidence SET submitted_at = $1 WHERE attempt_id = $2",
		vec![Value::Timestamp(at), Value::Uuid(attempt.parse().unwrap())],
	);
	let sys = world.db.system("move time in a test");
	assert!(sys.execute(moved).await.unwrap() > 0);
}

/// The proof of `who` for the book market, which arrived this long ago, gets the
/// decision of `reviewer`. Another `full` action takes no more by then.
async fn book_market_result(
	world: &World,
	[who, reviewer]: [&Person; 2],
	ago: chrono::Duration,
	accept: bool,
	full: bool,
) -> AttemptStatus {
	let attempt = pending_attempt(world, who, "book market").await;
	proof_arrived(world, &attempt, leptoskit_db::now() - ago).await;
	if full {
		let sys = world.db.system("fill an action in a test");
		let attempt = Attempt::get(&sys, Id::from_uuid(attempt.parse().unwrap()))
			.await
			.unwrap();
		let mut action = ActionRow::get(&sys, attempt.action_id).await.unwrap();
		action.max_verified_completions = Some(1);
		action.verified_completions = 1;
		action.save(&sys).await.unwrap();
	}
	let queue = world
		.call(&reviewer.identity, ListReviewQueue {})
		.await
		.unwrap();
	let decision = review(&queue[0].id, accept, "The word is hard to hear.");
	world.call(&reviewer.identity, decision).await.unwrap();
	status(world, who).await
}

#[tokio::test]
async fn a_later_result_is_emailed_once_and_says_nothing_about_it() {
	let (wait, moment) = (
		chrono::Duration::minutes(10),
		chrono::Duration::milliseconds(1),
	);
	for (accept, full, result) in [
		(true, false, AttemptStatus::Verified),
		(false, false, AttemptStatus::Rejected),
		(true, true, AttemptStatus::CapacityReached),
	] {
		for soon in [true, false] {
			let post = Post::default();
			let world = mailing(world().await, Some(&post), ORIGIN);
			world.seed().await;
			let ada = world.person("ada@example.com").await;
			let rex = world.person("rex@example.com").await;
			world.grant_reviewer(&rex).await;
			let ago = wait - chrono::Duration::seconds(if soon { 30 } else { 0 });
			let before = leptoskit_db::now();
			let said = book_market_result(&world, [&ada, &rex], ago, accept, full).await;
			assert_eq!(said, result);
			let (due, last) = result_mail(&world, &ada).await;
			assert_eq!((due.is_none(), last), (soon, None), "{result:?}");
			// Whoever decided has nothing to hear about.
			assert_eq!(result_mail(&world, &rex).await, (None, None));
			let Some(due) = due else {
				continue;
			};
			assert!(due >= before + wait && due <= leptoskit_db::now() + wait);

			mail_results(&world, &ada, due - moment).await.unwrap();
			assert_eq!(result_mail(&world, &ada).await, (Some(due), None));
			assert_eq!(post.sent.messages().len(), 0, "another one is due");
			for _ in 0..2 {
				mail_results(&world, &ada, due).await.unwrap();
				assert_eq!(result_mail(&world, &ada).await, (None, Some(due)));
			}
			let mails = post.sent.messages();
			let [mail] = mails.as_slice() else {
				panic!("one email: {mails:?}")
			};
			assert_eq!(mail.to, "ada@example.com");
			assert_eq!(
				mail.subject,
				"There's news about something you did with Verily"
			);
			assert_eq!(
				mail.text,
				"There's a result for something you did with Verily, or a check with an App ended \
				 without one.\n\n\
				 See how it stands: https://verily.test/me\n\n\
				 If it wasn't accepted, you may be able to appeal, for 7 days after the \
				 decision. If you earned a reward and haven't linked a wallet yet, link one to \
				 get it: on that page in a browser that has a Solana wallet, or in Verily on an \
				 Android phone.\n\n\
				 Verily sends this at most once a day. You can turn it off on that page.\n"
			);
			assert_eq!(mail.html, None);
			let sys = world.db.system("read what the email must not say");
			let action = ActionRow::query()
				.filter(|row| row.title.contains("book market"))
				.one(&sys)
				.await
				.unwrap();
			let ada = profile(&world, &ada).await.display_name;
			for told in [
				&action.title,
				&action.creator_display_name,
				&ada,
				"hard to hear",
				"USDC",
			] {
				assert!(!mail.text.contains(told), "{told}");
			}
		}
	}
}

#[tokio::test]
async fn an_answered_appeal_is_emailed_to_whoever_sent_it() {
	for (title, overturn, then) in [
		("book market", false, AttemptStatus::Rejected),
		("book market", true, AttemptStatus::Verified),
		// Its other proof still waits for a reviewer.
		("Westminster", true, AttemptStatus::PendingReview),
	] {
		let world = world().await;
		let case = OpenAppeal::new(&world, title).await;
		// That result came at once.
		assert_eq!(result_mail(&world, &case.participant).await, (None, None));
		let answer = case.resolve(overturn);
		world.call(&case.creator.identity, answer).await.unwrap();
		assert_eq!(status(&world, &case.participant).await, then);
		let (due, _) = result_mail(&world, &case.participant).await;
		assert!(due.is_some(), "{then:?}");
		for other in [&case.creator, &case.reviewer] {
			assert_eq!(result_mail(&world, other).await, (None, None));
		}
	}
}

#[tokio::test]
async fn a_result_waits_for_the_email_that_is_due_or_for_the_end_of_the_day() {
	use chrono::Duration;
	let (day, wait, minute) = (
		Duration::hours(24),
		Duration::minutes(10),
		Duration::minutes(1),
	);
	// When one is due and when the last one went out, and the wait of the next.
	for (due, last, next) in [
		(None, None, None),
		(None, Some(-day * 7), None),
		(None, Some(wait - day - minute), None),
		(None, Some(wait - day + minute), Some(wait + minute)),
		(
			None,
			Some(-Duration::hours(1)),
			Some(day - Duration::hours(1)),
		),
		(None, Some(Duration::zero()), Some(day)),
		// It's about both results then.
		(Some(minute), None, Some(minute)),
		(Some(day), Some(Duration::zero()), Some(day)),
		// It may be on its way without this result, or never go out.
		(Some(Duration::zero()), None, None),
		(Some(-minute), Some(-day * 2), None),
		(Some(-day * 2), None, None),
		(Some(-minute), Some(-minute), Some(day - minute)),
	] {
		let case = format!("due {due:?}, last {last:?}");
		let world = world().await;
		let appeal = OpenAppeal::new(&world, "book market").await;
		let who = &appeal.participant;
		let before = leptoskit_db::now();
		let last = last.map(|last| before + last);
		set_result_mail(&world, who, due.map(|due| before + due), last).await;
		let answer = appeal.resolve(false);
		world.call(&appeal.creator.identity, answer).await.unwrap();
		let (at, then) = result_mail(&world, who).await;
		let at = at.unwrap();
		match next {
			Some(next) => assert_eq!(at, before + next, "{case}"),
			None => assert!(
				at >= before + wait && at <= leptoskit_db::now() + wait,
				"{case}"
			),
		}
		assert_eq!(then, last, "{case}");
	}
}

/// Why somebody can't get an email about results or rewards.
const UNREACHABLE: [&str; 6] = [
	"no mailer",
	"no origin",
	"turned off",
	"closed",
	"disabled",
	"no address",
];

/// A server that sends its emails with `post`, and somebody who gets none of them.
async fn unreachable(why: &str, post: &Post) -> (World, Person) {
	let world = mailing(
		world().await,
		(why != "no mailer").then_some(post),
		ORIGIN.filter(|_| why != "no origin"),
	);
	let ada = world.person("ada@example.com").await;
	let sys = world.db.system("keep an email from being sent");
	match why {
		"turned off" => {
			let off = SetResultEmails { on: false };
			world.call(&ada.identity, off).await.unwrap();
		}
		"closed" => {
			let closure = NewAccountClosureRow {
				account_id: ada.account(),
			};
			closure.insert(&sys).await.unwrap();
		}
		"disabled" => {
			let info = leptoskit_auth::RequestInfo::default();
			world.auth.disable(ada.account(), &info).await.unwrap();
		}
		"no address" => on_address_of(&world, &ada, "DELETE FROM auth_emails").await,
		_ => {}
	}
	(world, ada)
}

#[tokio::test]
async fn nobody_is_emailed_about_a_result_without_a_way_to_and_the_next_one_is_not_late() {
	for why in UNREACHABLE {
		let post = Post::default();
		let (world, ada) = unreachable(why, &post).await;
		let now = leptoskit_db::now();
		let last = Some(now - chrono::Duration::days(3));
		set_result_mail(&world, &ada, Some(now), last).await;
		mail_results(&world, &ada, now).await.unwrap();
		assert_eq!(post.sent.messages().len(), 0, "{why}");
		assert_eq!(result_mail(&world, &ada).await, (None, last), "{why}");
	}
}

#[tokio::test]
async fn an_email_about_a_result_that_was_refused_stays_due() {
	for (turned_off, sent) in [(false, 1), (true, 0)] {
		let post = Post::default();
		let world = mailing(world().await, Some(&post), ORIGIN);
		let ada = world.person("ada@example.com").await;
		let now = leptoskit_db::now();
		set_result_mail(&world, &ada, Some(now), None).await;
		post.refuses.store(2, SeqCst);
		for _ in 0..2 {
			let refused = mail_results(&world, &ada, now).await.unwrap_err();
			assert!(
				matches!(&refused, leptoskit_rpc::Error::Retry(said) if said == "emailNotSent"),
				"{refused:?}"
			);
			assert_eq!(result_mail(&world, &ada).await, (Some(now), None));
		}
		if turned_off {
			let off = SetResultEmails { on: false };
			world.call(&ada.identity, off).await.unwrap();
		}
		mail_results(&world, &ada, now).await.unwrap();
		assert_eq!(post.sent.messages().len(), sent);
		let last = (!turned_off).then_some(now);
		assert_eq!(result_mail(&world, &ada).await, (None, last));
	}
}

#[tokio::test]
async fn a_result_counts_from_the_last_proof_when_the_attempt_was_finished_later() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let rex = world.person("rex@example.com").await;
	world.grant_reviewer(&rex).await;
	let attempt = pending_attempt(&world, &ada, "book market").await;
	let now = leptoskit_db::now();
	proof_arrived(&world, &attempt, now - chrono::Duration::hours(3)).await;
	let sys = world.db.system("take back the last request in a test");
	let id = Id::from_uuid(attempt.parse().unwrap());
	let mut row = Attempt::get(&sys, id).await.unwrap();
	"collecting_evidence".clone_into(&mut row.status);
	row.submitted_at = None;
	row.save(&sys).await.unwrap();

	// That it's done reaches the server only now, and then it waits for a reviewer.
	let done = CompleteAttempt {
		attempt_id: attempt,
	};
	let outcome = world.call(&ada.identity, done).await.unwrap();
	assert_eq!(outcome.status, AttemptStatus::PendingReview);
	row = Attempt::get(&sys, id).await.unwrap();
	assert!(row.submitted_at >= Some(now));
	assert_eq!(result_mail(&world, &ada).await, (None, None));

	let queue = world.call(&rex.identity, ListReviewQueue {}).await.unwrap();
	let decision = review(&queue[0].id, true, "The word is easy to hear.");
	world.call(&rex.identity, decision).await.unwrap();
	assert_eq!(status(&world, &ada).await, AttemptStatus::Verified);
	assert!(result_mail(&world, &ada).await.0 > Some(now));
}

#[tokio::test]
async fn a_server_whose_clock_is_behind_sends_the_email_that_another_queued() {
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	let ada = world.person("ada@example.com").await;
	let at = leptoskit_db::now();
	let here = at - chrono::Duration::seconds(2);
	set_result_mail(&world, &ada, Some(at), None).await;
	tell_participant(&world.db, &world.backend.0, ada.account(), at, here)
		.await
		.unwrap();
	assert_eq!(post.sent.messages().len(), 1);
	assert_eq!(result_mail(&world, &ada).await, (None, Some(here)));
}

/// A mailer that says when an email reaches it, and answers once it's told to.
#[derive(Clone, Default)]
struct Slow {
	reached: Arc<Notify>,
	answers: Arc<Notify>,
}

impl Mailer for Slow {
	fn send(&self, _: Mail) -> MailFuture<'_> {
		Box::pin(async {
			self.reached.notify_one();
			self.answers.notified().await;
			Ok(())
		})
	}
}

#[tokio::test]
async fn a_result_that_comes_while_an_email_goes_out_gets_its_own() {
	another_result_while_an_email_goes_out(world().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_result_mail_test with PostGIS"]
async fn postgres_gives_a_result_that_comes_while_an_email_goes_out_its_own() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_result_mail_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	another_result_while_an_email_goes_out(world_on(db)).await;
}

async fn another_result_while_an_email_goes_out(world: World) {
	let slow = Slow::default();
	let world = mailing(world, Some(&slow), ORIGIN);
	let appeal = OpenAppeal::new(&world, "book market").await;
	let who = &appeal.participant;
	let now = leptoskit_db::now();
	set_result_mail(&world, who, Some(now), None).await;
	let another = async {
		slow.reached.notified().await;
		let answer = appeal.resolve(false);
		world.call(&appeal.creator.identity, answer).await.unwrap();
		let (next, last) = result_mail(&world, who).await;
		assert!(next > Some(now) && last.is_none());
		slow.answers.notify_one();
	};
	let (sent, ()) = tokio::join!(mail_results(&world, who, now), another);
	sent.unwrap();
	let next = now + chrono::Duration::days(1);
	assert_eq!(result_mail(&world, who).await, (Some(next), Some(now)));
}

/// The jobs that email somebody about results.
async fn result_jobs(world: &World) -> Vec<JobRow> {
	JobRow::query()
		.filter(|job| job.name.eq("email_about_results"))
		.all(&world.db.system("read the queued emails"))
		.await
		.unwrap()
}

#[tokio::test]
async fn every_minute_queues_the_emails_about_results_that_are_due_once() {
	use chrono::Duration;
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	let now = leptoskit_db::now();
	let day = Duration::hours(24);
	let mut due = Vec::new();
	for (name, at) in [
		("ada", Some(now)),
		("bea", Some(now - day + Duration::minutes(5))),
		("cam", Some(now - day)),
		("dan", Some(now + Duration::minutes(5))),
		("eve", None),
	] {
		let who = world.person(&format!("{name}@example.com")).await;
		set_result_mail(&world, &who, at, None).await;
		due.push(who);
	}
	verily_backend::jobs::link_jobs();
	let jobs = TestJobs::new(&world.db);
	let sys = world.db.system("read the queued emails");
	// How many jobs each of them has.
	let queued = async || {
		let jobs = result_jobs(&world).await;
		Vec::from_iter(due.iter().map(|who| {
			let account = serde_json::json!(who.account());
			let theirs = jobs
				.iter()
				.filter(|job| job.arguments.0["account_id"] == account);
			theirs.count()
		}))
	};
	// These jobs can't reach the mailer and try again later, so each stays due.
	for _ in 0..3 {
		jobs.advance(std::time::Duration::from_mins(1)).await;
		jobs.run_jobs_until_idle().await;
		assert_eq!(queued().await, [1, 1, 0, 0, 0]);
	}
	// A worker that can reach it sends each of them.
	let again = Statement::new(
		"UPDATE rpc_jobs SET run_at = $1 WHERE name = 'email_about_results'",
		vec![Value::Timestamp(now)],
	);
	assert_eq!(sys.execute(again).await.unwrap(), 2);
	let worker = verily_backend::jobs::start_worker(world.db.clone(), world.backend.clone());
	let done = JobRow::query()
		.filter(|job| job.name.eq("email_about_results") & job.state.eq(JobState::Done));
	assert!(eventually(async || done.clone().count(&sys).await.unwrap() == 2).await);
	drop(worker);
	let mut to = Vec::from_iter(post.sent.messages().into_iter().map(|mail| mail.to));
	to.sort();
	assert_eq!(to, ["ada@example.com", "bea@example.com"]);

	// A later one of the same person gets a job of its own.
	let later = now + Duration::milliseconds(1);
	set_result_mail(&world, &due[0], Some(later), None).await;
	jobs.advance(std::time::Duration::from_mins(1)).await;
	jobs.run_jobs_until_idle().await;
	assert_eq!(queued().await, [2, 1, 0, 0, 0]);
}

#[tokio::test]
async fn every_email_about_a_result_is_queued_when_there_is_more_than_a_page() {
	let world = world().await;
	let sys = world.db.system("fill a page in a test");
	let now = Value::Timestamp(leptoskit_db::now());
	for more in [
		"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 501)
		 INSERT INTO auth_accounts (id, created_at) SELECT randomblob(16), $1 FROM n",
		"INSERT INTO accounts (id, display_name, created_at, updated_at, results_email_at)
		 SELECT id, 'Somebody', $1, $1, $1 FROM auth_accounts",
	] {
		let more = Statement::new(more, vec![now.clone()]);
		assert_eq!(sys.execute(more).await.unwrap(), 501);
	}
	verily_backend::jobs::link_jobs();
	let jobs = TestJobs::new(&world.db);
	jobs.advance(std::time::Duration::from_mins(1)).await;
	jobs.run_jobs_until_idle().await;
	assert_eq!(result_jobs(&world).await.len(), 501);
}

#[tokio::test]
async fn the_emails_about_results_have_a_setting_of_their_own() {
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let get = || GetResultEmails {};
	for (on, now) in [(false, EmailSetting::Off), (true, EmailSetting::On)] {
		let set = world.call(&ada.identity, SetResultEmails { on }).await;
		assert_eq!(set, Ok(now));
		assert_eq!(world.call(&ada.identity, get()).await, Ok(now));
		assert_eq!(world.call(&bea.identity, get()).await, Ok(EmailSetting::On));
		let appeals = world.call(&ada.identity, GetAppealEmails {}).await;
		assert_eq!(appeals, Ok(EmailSetting::On));
	}

	let nobody = world.anonymous();
	assert_unauthorized(world.call(&nobody, get()).await);
	assert_unauthorized(world.call(&nobody, SetResultEmails { on: true }).await);
	on_address_of(&world, &bea, "DELETE FROM auth_emails").await;
	let none = Ok(EmailSetting::Unavailable);
	assert_eq!(world.call(&bea.identity, get()).await, none);
	let closure = NewAccountClosureRow {
		account_id: ada.account(),
	};
	let sys = world.db.system("close an account");
	closure.insert(&sys).await.unwrap();
	assert_forbidden(world.call(&ada.identity, get()).await, "accountClosed");
	let off = SetResultEmails { on: false };
	assert_forbidden(world.call(&ada.identity, off).await, "accountClosed");
	assert!(profile(&world, &ada).await.emails_about_results);
}

/// What the job that reminds `who` to link a wallet does at `now`.
async fn remind(world: &World, who: &Person, now: Timestamp) -> leptoskit_rpc::Result<()> {
	tell_winner(&world.db, &world.backend.0, who.account(), now).await
}

/// When `who` was last reminded.
async fn reminded(world: &World, who: &Person) -> Option<Timestamp> {
	profile(world, who).await.wallet_reminded_at
}

/// As if `who` was last reminded then.
async fn set_reminded(world: &World, who: &Person, at: Option<Timestamp>) {
	Account::update()
		.filter(|row| row.id.eq(who.account()))
		.set(|row| row.wallet_reminded_at, at)
		.run(&world.db.system("move a reminder in a test"))
		.await
		.unwrap();
}

/// A reward that `who` earned at `earned`, in the pool of the seeded action titled
/// with `needle`. Its payout and the pool can be paid until `ends`.
async fn earn(
	world: &World,
	who: &Person,
	needle: &str,
	earned: Timestamp,
	ends: Timestamp,
) -> (RewardPayoutRow, RewardPoolRow) {
	let sys = world.db.system("earn a reward in a test");
	let action = ActionRow::query()
		.filter(|row| row.title.contains(needle))
		.one(&sys)
		.await
		.unwrap();
	let mut pool = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action.id))
		.one(&sys)
		.await
		.unwrap();
	let won = Uuid::new_v4();
	reserve_payout(
		&sys,
		&world.rewards,
		pool.chain_pool_id,
		won,
		who.account().uuid(),
		chrono::Utc::now(),
	)
	.await
	.unwrap();
	let mut payout = RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(won))
		.one(&sys)
		.await
		.unwrap();
	payout.created_at = earned;
	payout.payable_until = ends;
	payout.save(&sys).await.unwrap();
	pool = RewardPoolRow::get(&sys, pool.id).await.unwrap();
	pool.refund_after = ends;
	pool.save(&sys).await.unwrap();
	(payout, pool)
}

fn at(time: &str) -> Timestamp {
	time.parse().unwrap()
}

#[tokio::test]
async fn a_reward_that_waits_for_a_wallet_brings_two_reminders_that_say_nothing_about_it() {
	use chrono::Duration;
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let (now, ends) = (at("2027-02-04T12:00:00Z"), at("2027-02-07T23:59:59.999Z"));
	let earned = now - Duration::days(9);
	let (payout, _) = earn(&world, &ada, "book market", earned, ends).await;
	assert_eq!(payout.status, "awaitingWallet");
	let (two_days, moment) = (Duration::days(2), Duration::milliseconds(1));
	for (later, sent, last) in [
		(Duration::zero(), 1, now),
		(moment, 1, now),
		(two_days - moment, 1, now),
		(two_days, 2, now + two_days),
		(Duration::days(3), 2, now + two_days),
	] {
		remind(&world, &ada, now + later).await.unwrap();
		assert_eq!(post.sent.messages().len(), sent, "{later}");
		assert_eq!(reminded(&world, &ada).await, Some(last), "{later}");
	}
	let mails = post.sent.messages();
	assert_eq!(mails[0].text, mails[1].text);
	let mail = &mails[0];
	assert_eq!(mail.to, "ada@example.com");
	assert_eq!(mail.subject, "Link a wallet to get your reward");
	assert_eq!(
		mail.text,
		"You earned a reward with Verily, and it's waiting for a wallet.\n\n\
		 Link one before 7 February 2027, 23:59 UTC. After that, the reward can't be paid any \
		 more.\n\n\
		 To link one, open https://verily.test/me in a browser that has a Solana wallet. Or open \
		 Verily on an Android phone with a Solana wallet app, and go to Me.\n\n\
		 Verily never asks for your wallet's secret words.\n\n\
		 You can turn these emails off here: https://verily.test/me\n"
	);
	assert_eq!(mail.html, None);
	let sys = world.db.system("read what the email must not say");
	let action = ActionRow::query()
		.filter(|row| row.title.contains("book market"))
		.one(&sys)
		.await
		.unwrap();
	let ada = profile(&world, &ada).await.display_name;
	for told in [
		&payout.action_title,
		&action.title,
		&action.creator_display_name,
		&ada,
		"USDC",
	] {
		assert!(
			!mail.text.contains(told) && !mail.subject.contains(told),
			"{told}"
		);
	}
}

#[tokio::test]
async fn only_a_reward_that_waits_for_a_wallet_and_ends_soon_brings_a_reminder() {
	rewards_that_bring_a_reminder(world().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_wallet_mail_test with PostGIS"]
async fn postgres_reminds_only_about_a_reward_that_waits_for_a_wallet_and_ends_soon() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_wallet_mail_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	rewards_that_bring_a_reminder(world_on(db)).await;
}

async fn rewards_that_bring_a_reminder(world: World) {
	use chrono::Duration;
	let post = Post::default();
	let world = mailing(world, Some(&post), ORIGIN);
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let now = leptoskit_db::now();
	let (mut payout, mut pool) = earn(&world, &ada, "book market", now, now).await;
	let sys = world.db.system("change a reward in a test");
	let (day, moment) = (Duration::days(1), Duration::milliseconds(1));
	let (waits, runs) = ("awaitingWallet", "funded");
	// How long ago it was earned, how long the payout and then the pool can still be
	// paid, how both stand, and whether that brings a reminder.
	for (ago, payable, refund, status, pool_status, brings) in [
		(day, day * 4, day * 4, waits, runs, true),
		(day - moment, day * 4, day * 4, waits, runs, false),
		(day, day * 4 + moment, day * 4 + moment, waits, runs, false),
		(day * 9, moment, moment, waits, runs, true),
		(
			day * 9,
			Duration::zero(),
			Duration::zero(),
			waits,
			runs,
			false,
		),
		// Its creator ended it early.
		(day, day * 90, day * 4, waits, "ended", true),
		(day, day * 90, day * 4 + moment, waits, "ended", false),
		(day, day * 90, Duration::zero(), waits, "ended", false),
		(day, day * 4, day * 90, waits, runs, true),
		(day, Duration::zero(), day * 90, waits, runs, false),
		(day, day, day, waits, "closed", false),
		(day, day, day, "reserved", runs, false),
		(day, day, day, "releasing", runs, false),
		(day, day, day, "released", runs, false),
		(day, day, day, "failed", runs, false),
		(day, day, day, "expired", runs, false),
		(day, day, day, "heldForReview", runs, false),
	] {
		let case = format!("{status} in {pool_status}: {ago}, {payable}, {refund}");
		payout.created_at = now - ago;
		payout.payable_until = now + payable;
		payout.status = status.to_owned();
		payout.save(&sys).await.unwrap();
		pool.refund_after = now + refund;
		pool.status = pool_status.to_owned();
		pool.save(&sys).await.unwrap();
		set_reminded(&world, &ada, None).await;
		let before = post.sent.messages().len();
		remind(&world, &ada, now).await.unwrap();
		let sent = post.sent.messages().len() - before;
		assert_eq!(sent, usize::from(brings), "{case}");
		assert_eq!(
			reminded(&world, &ada).await,
			brings.then_some(now),
			"{case}"
		);
		if brings {
			let ends = now + payable.min(refund);
			let says = ends.format("before %-d %B %Y, %H:%M UTC").to_string();
			assert!(post.sent.messages()[before].text.contains(&says), "{case}");
		}
	}

	// What staff decided about it, and whether it still brings a reminder.
	payout.status = waits.to_owned();
	payout.save(&sys).await.unwrap();
	let bea = world.person("bea@example.com").await;
	let mut staff = NewModerationCaseRow {
		reporter_id: bea.account(),
		owner_id: None,
		target_kind: "action".into(),
		target_id: pool.action_id.to_string(),
		reason: "fraud".into(),
		holds_on_report: true,
		status: "held".into(),
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	for (kind, target, status, brings) in [
		("action", pool.action_id.to_string(), "held", true),
		("attempt", payout.attempt_id.to_string(), "open", true),
		(
			"attempt",
			payout.attempt_id.to_string(),
			"under_review",
			true,
		),
		("attempt", payout.attempt_id.to_string(), "held", false),
		("attempt", payout.attempt_id.to_string(), "removed", false),
		("attempt", payout.attempt_id.to_string(), "appealed", false),
		("attempt", payout.attempt_id.to_string(), "cleared", true),
		("attempt", bea.account().to_string(), "held", true),
		("account", ada.account().to_string(), "held", false),
		("account", ada.account().to_string(), "removed", false),
		("account", ada.account().to_string(), "appealed", false),
		("account", ada.account().to_string(), "cleared", true),
		("account", bea.account().to_string(), "held", true),
	] {
		staff.target_kind = kind.to_owned();
		staff.target_id = target;
		staff.status = status.to_owned();
		staff.save(&sys).await.unwrap();
		set_reminded(&world, &ada, None).await;
		remind(&world, &ada, now).await.unwrap();
		let last = reminded(&world, &ada).await;
		assert_eq!(last, brings.then_some(now), "{kind} {status}");
	}
}

#[tokio::test]
async fn whoever_turns_the_emails_on_again_gets_the_reminder_that_is_due() {
	use chrono::Duration;
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	// It's the last day, so no other job comes after this one.
	let (now, hour) = (leptoskit_db::now(), Duration::hours(1));
	earn(
		&world,
		&ada,
		"book market",
		now - hour * 24,
		now + hour * 20,
	)
	.await;
	let turn = async |on| {
		let setting = SetResultEmails { on };
		world.call(&ada.identity, setting).await.unwrap();
	};
	// The first job waits for a mailer that's down when they turn them off.
	queue_wallet_reminders(&world.db, now).await.unwrap();
	for (on, jobs, sent) in [(false, 1, 0), (true, 2, 1)] {
		turn(on).await;
		for later in [now + hour, now + hour * 2] {
			queue_wallet_reminders(&world.db, later).await.unwrap();
			assert_eq!(wallet_jobs(&world, &ada).await, jobs, "{on}");
		}
		remind(&world, &ada, now + hour * 2).await.unwrap();
		assert_eq!(post.sent.messages().len(), sent, "{on}");
	}
}

#[tokio::test]
async fn nobody_with_a_wallet_is_reminded_to_link_one() {
	let day = chrono::Duration::days(1);
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	world.seed().await;
	let now = leptoskit_db::now();
	let ada = world.person("ada@example.com").await;
	let (mut payout, _) = earn(&world, &ada, "book market", now - day, now + day).await;
	queue_wallet_reminders(&world.db, now).await.unwrap();
	assert_eq!(wallet_jobs(&world, &ada).await, 1);

	// They link one before the job runs.
	let wallet = link(&world, &ada, 7).await;
	remind(&world, &ada, now).await.unwrap();
	// As a payout that the new wallet didn't reach, and one that only has the wallet
	// it goes to.
	let sys = world.db.system("change a payout in a test");
	payout = RewardPayoutRow::get(&sys, payout.id).await.unwrap();
	payout.status = "awaitingWallet".to_owned();
	payout.recipient_wallet = None;
	payout.save(&sys).await.unwrap();
	remind(&world, &ada, now).await.unwrap();
	payout.recipient_wallet = Some(wallet);
	payout.save(&sys).await.unwrap();
	let unlink = Statement::new("DELETE FROM payout_wallets", vec![]);
	assert_eq!(sys.execute(unlink).await.unwrap(), 1);
	remind(&world, &ada, now).await.unwrap();
	assert_eq!(post.sent.messages().len(), 0);
	assert_eq!(reminded(&world, &ada).await, None);
}

#[tokio::test]
async fn one_reminder_is_about_every_reward_and_names_the_earliest_end() {
	use chrono::Duration;
	let (now, day) = (at("2027-02-04T12:00:00Z"), Duration::days(1));
	// When each of two rewards was earned and ends, and what the email says.
	for (first, second, says) in [
		((day, day * 3), (day, day * 2), Some("6 February")),
		((day, day * 2), (day, day * 3), Some("6 February")),
		((day, day * 3), (day, day * 30), Some("7 February")),
		// It's too new to bring a reminder, but it ends before the other one.
		(
			(day, day * 3),
			(Duration::hours(1), day),
			Some("5 February"),
		),
		// Neither is enough alone: one is too new, and the other ends too late.
		((day, day * 30), (Duration::hours(1), day), None),
	] {
		let case = format!("{first:?} and {second:?}");
		let post = Post::default();
		let world = mailing(world().await, Some(&post), ORIGIN);
		world.seed().await;
		let ada = world.person("ada@example.com").await;
		let bea = world.person("bea@example.com").await;
		for (needle, (ago, left)) in [("book market", first), ("Westminster", second)] {
			earn(&world, &ada, needle, now - ago, now + left).await;
		}
		for _ in 0..2 {
			// A reward of somebody else brings no reminder.
			remind(&world, &bea, now).await.unwrap();
			remind(&world, &ada, now).await.unwrap();
		}
		let mails = post.sent.messages();
		assert_eq!(mails.len(), usize::from(says.is_some()), "{case}");
		if let Some(says) = says {
			let before = format!("before {says} 2027, 12:00 UTC");
			assert!(mails[0].text.contains(&before), "{case}: {}", mails[0].text);
		}
	}
}

/// How many jobs there have been to remind `who`.
async fn wallet_jobs(world: &World, who: &Person) -> usize {
	let account = serde_json::json!(who.account());
	let jobs = JobRow::query()
		.filter(|job| job.name.eq("remind_to_link_wallet"))
		.all(&world.db.system("read the queued reminders"))
		.await
		.unwrap();
	let theirs = jobs
		.iter()
		.filter(|job| job.arguments.0["account_id"] == account);
	theirs.count()
}

#[tokio::test]
async fn somebody_who_cannot_be_reminded_gets_one_job_a_day() {
	use chrono::Duration;
	let day = Duration::days(1);
	for why in UNREACHABLE {
		let post = Post::default();
		let (world, ada) = unreachable(why, &post).await;
		world.seed().await;
		let now = leptoskit_db::now();
		let ends = now + day * 4 - Duration::hours(1);
		earn(&world, &ada, "book market", now - day, ends).await;
		for (later, jobs) in [
			(Duration::zero(), 1),
			(Duration::minutes(5), 1),
			(Duration::hours(22), 1),
			(day, 2),
			(day * 2, 3),
			(day * 3, 4),
			(day * 4, 4),
		] {
			let now = now + later;
			queue_wallet_reminders(&world.db, now).await.unwrap();
			// What they chose themselves needs no tries.
			let jobs = if why == "turned off" { 0 } else { jobs };
			assert_eq!(wallet_jobs(&world, &ada).await, jobs, "{why}: {later}");
			remind(&world, &ada, now).await.unwrap();
		}
		assert_eq!(post.sent.messages().len(), 0, "{why}");
		assert_eq!(reminded(&world, &ada).await, None, "{why}");
	}
}

#[tokio::test]
async fn a_reminder_that_was_refused_is_tried_again() {
	let day = chrono::Duration::days(1);
	for (turned_off, sent) in [(false, 1), (true, 0)] {
		let post = Post::default();
		let world = mailing(world().await, Some(&post), ORIGIN);
		world.seed().await;
		let ada = world.person("ada@example.com").await;
		let now = leptoskit_db::now();
		earn(&world, &ada, "book market", now - day, now + day).await;
		post.refuses.store(2, SeqCst);
		for _ in 0..2 {
			let refused = remind(&world, &ada, now).await.unwrap_err();
			assert!(
				matches!(&refused, leptoskit_rpc::Error::Retry(said) if said == "emailNotSent"),
				"{refused:?}"
			);
			assert_eq!(reminded(&world, &ada).await, None);
		}
		if turned_off {
			let off = SetResultEmails { on: false };
			world.call(&ada.identity, off).await.unwrap();
		}
		remind(&world, &ada, now).await.unwrap();
		assert_eq!(post.sent.messages().len(), sent);
		assert_eq!(reminded(&world, &ada).await, (!turned_off).then_some(now));
	}
}

#[tokio::test]
async fn every_five_minutes_queue_the_reminders_that_are_due_once() {
	use chrono::Duration;
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	world.seed().await;
	let now = leptoskit_db::now();
	let day = Duration::days(1);
	let mut people = Vec::new();
	// When each of them earned a reward, when it ends and when they were reminded.
	for (name, reward, last) in [
		("ada", Some((day, day * 2)), None),
		("bea", Some((day, day * 2)), Some(day * 2)),
		("cam", Some((day, day * 2)), Some(day)),
		("dan", Some((Duration::hours(1), day * 2)), None),
		("eve", None, None),
	] {
		let who = world.person(&format!("{name}@example.com")).await;
		if let Some((ago, left)) = reward {
			earn(&world, &who, "book market", now - ago, now + left).await;
		}
		set_reminded(&world, &who, last.map(|ago| now - ago)).await;
		people.push(who);
	}
	verily_backend::jobs::link_jobs();
	let jobs = TestJobs::new(&world.db);
	let queued = async || {
		let mut counts = Vec::new();
		for who in &people {
			counts.push(wallet_jobs(&world, who).await);
		}
		counts
	};
	// These jobs can't reach the mailer and try again later.
	for _ in 0..3 {
		jobs.advance(std::time::Duration::from_mins(5)).await;
		jobs.run_jobs_until_idle().await;
		assert_eq!(queued().await, [1, 1, 0, 0, 0]);
	}
	// A worker that can reach it sends each of them.
	let sys = world.db.system("run the reminders now");
	let again = Statement::new(
		"UPDATE rpc_jobs SET run_at = $1 WHERE name = 'remind_to_link_wallet'",
		vec![Value::Timestamp(now)],
	);
	assert_eq!(sys.execute(again).await.unwrap(), 2);
	let worker = verily_backend::jobs::start_worker(world.db.clone(), world.backend.clone());
	let done = JobRow::query()
		.filter(|job| job.name.eq("remind_to_link_wallet") & job.state.eq(JobState::Done));
	assert!(eventually(async || done.clone().count(&sys).await.unwrap() == 2).await);
	drop(worker);
	let mut to = Vec::from_iter(post.sent.messages().into_iter().map(|mail| mail.to));
	to.sort();
	assert_eq!(to, ["ada@example.com", "bea@example.com"]);
}

#[tokio::test]
async fn a_server_whose_clock_is_behind_sends_the_reminder_that_another_queued() {
	let post = Post::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let (now, day) = (leptoskit_db::now(), chrono::Duration::days(1));
	let there = now + chrono::Duration::hours(1);
	earn(&world, &ada, "book market", now - day, there + day * 4).await;
	queue_wallet_reminders(&world.db, there).await.unwrap();
	let worker = verily_backend::jobs::start_worker(world.db.clone(), world.backend.clone());
	assert!(eventually(async || reminded(&world, &ada).await == Some(there)).await);
	drop(worker);
	assert_eq!(post.sent.messages().len(), 1);
}

/// A mailer that takes a moment for each email.
#[derive(Clone, Default)]
struct Steady(Mailbox);

impl Mailer for Steady {
	fn send(&self, mail: Mail) -> MailFuture<'_> {
		Box::pin(async {
			tokio::time::sleep(std::time::Duration::from_millis(200)).await;
			self.0.send(mail).await
		})
	}
}

#[tokio::test]
async fn two_jobs_for_one_person_send_one_reminder() {
	let post = Steady::default();
	let world = mailing(world().await, Some(&post), ORIGIN);
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let (now, day) = (leptoskit_db::now(), chrono::Duration::days(1));
	earn(&world, &ada, "book market", now - day, now + day * 2).await;
	// The first one still tries when the next day's comes.
	for now in [now, now + day] {
		queue_wallet_reminders(&world.db, now).await.unwrap();
	}
	assert_eq!(wallet_jobs(&world, &ada).await, 2);
	let sys = world.db.system("read the queued reminders");
	let worker = verily_backend::jobs::start_worker(world.db.clone(), world.backend.clone());
	let done = JobRow::query()
		.filter(|job| job.name.eq("remind_to_link_wallet") & job.state.eq(JobState::Done));
	assert!(eventually(async || done.clone().count(&sys).await.unwrap() == 2).await);
	drop(worker);
	assert_eq!(post.0.messages().len(), 1);
}
