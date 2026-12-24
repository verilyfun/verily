//! Durable background workers and recurring maintenance sweeps replacing all
//! 16 Serverpod `FutureCalls`.
//!
//! Runs via `leptoskit_rpc::server::Jobs` (`#[rpc::cron]` + background sweeps)
//! and exposes deterministic sweep entrypoints that integration tests can invoke
//! directly without waiting on wall-clock timers.

#![allow(
	clippy::missing_errors_doc,
	reason = "background sweeps propagate leptoskit_db::DbError directly"
)]

use std::path::PathBuf;
use std::time::Instant;

use chrono::Duration;
use chrono::Utc;
use leptoskit_db::Column;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_rewards::RewardsError;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::WalletLinkChallengeRow;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::ActionVerificationPolicy;
use verily_shared::EvidenceDecisionStatus;
use verily_verification::binding::sha256_hex;
use verily_verification::council::PROMPT_INJECTION;
use verily_verification::council::Verdict;
use verily_verification::local_check::LocalCheckReplayOutcome;
use verily_verification::openrouter::Budget;
use verily_verification::openrouter::IssuedMediaUrl;
use verily_verification::openrouter::MediaKind;
use verily_verification::openrouter::MediaProof;
use verily_verification::openrouter::Outcome;
use verily_verification::openrouter_http::ReqwestOpenRouterProvider;
use verily_verification::storage::StorageError;

use crate::partner_http::PullCheckVerdict;
use crate::partner_http::parse_pull_check_verdict;
use crate::partner_http::webhook_event_id;
use crate::partner_http::{WebhookEvent, post_pull_check, post_signed};
use crate::schema::ActionQrChallengeRow;
use crate::schema::AppAttestChallengeRow;
use crate::schema::AppAttestKeyRow;
use crate::schema::Appeal;
use crate::schema::Attempt;
use crate::schema::CaptureWindowRow;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;
use crate::schema::EvidenceUploadReservationRow;
use crate::schema::EvidenceVerificationJobRow;
use crate::schema::NewEvidenceDecision;
use crate::schema::NewEvidenceVerificationVoteRow;
use crate::schema::SpokenChallengeRow;
use crate::schema::VerificationRequestRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppPullCheckRow;
use crate::schema::VerilyAppRow;
use crate::schema::VerilyAppWebhookDeliveryRow;
use crate::serve::BackendHandle;
use crate::serve::external::{self, AppDecision, PULL_LIFETIME};
use crate::webhook::{OVERLAP, WebhookKeys, WebhookMaster};

/// Estimated cost in micro-USD reserved per outbound AI verification model call (\$0.005).
const ESTIMATED_VERIFICATION_CALL_MICRO_USD: i64 = 5_000;
/// Evidence originals are deleted 7 days after submission once settled.
pub(crate) const STANDARD_EVIDENCE_RETENTION_DAYS: i64 = 7;
/// Open appeals extend raw evidence retention to 30 days so human reviewers can inspect proof.
const APPEAL_EVIDENCE_RETENTION_DAYS: i64 = 30;

/// Summary returned by a maintenance sweep pass (useful for tests & metrics).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MaintenanceSummary {
	pub expired_capture_windows: usize,
	pub expired_spoken_challenges: usize,
	pub expired_qr_challenges: usize,
	pub expired_wallet_challenges: usize,
	pub expired_app_attest_challenges: usize,
	pub expired_verification_requests: usize,
}

/// RAII temporary media file written for `MediaPipe` replay and always removed on drop.
struct TempMediaFile {
	path: PathBuf,
}

impl TempMediaFile {
	fn write(bytes: &[u8], mime_type: &str) -> std::io::Result<Self> {
		let ext = match mime_type.split(';').next().map(str::trim) {
			Some("video/mp4") => "mp4",
			Some("video/quicktime") => "mov",
			Some("video/webm") => "webm",
			Some("image/jpeg") => "jpg",
			Some("image/png") => "png",
			Some("image/webp") => "webp",
			Some("audio/wav" | "audio/x-wav") => "wav",
			Some("audio/mp4" | "audio/m4a") => "m4a",
			Some("audio/mpeg") => "mp3",
			_ => "bin",
		};
		let path = std::env::temp_dir().join(format!("verily-replay-{}.{ext}", Uuid::new_v4()));
		let mut options = std::fs::OpenOptions::new();
		options.write(true).create_new(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt;
			options.mode(0o600);
		}
		let mut file = options.open(&path)?;
		let temp = Self { path };
		std::io::Write::write_all(&mut file, bytes)?;
		Ok(temp)
	}

	fn path(&self) -> &std::path::Path {
		&self.path
	}
}

impl Drop for TempMediaFile {
	fn drop(&mut self) {
		let _ = std::fs::remove_file(&self.path);
	}
}

/// Database-backed inference budget enforcing daily micro-USD caps before every model call.
struct DbInferenceBudget {
	db: Db,
	handle: tokio::runtime::Handle,
	daily_budget_micro_usd: Option<i64>,
}

impl Budget for DbInferenceBudget {
	fn reserve(&mut self, model_id: &str) -> bool {
		let db = self.db.clone();
		let model_id = model_id.to_owned();
		let cap = self.daily_budget_micro_usd;
		self.handle.block_on(async move {
			let sys = db.system("verily inference budget");
			crate::serve::reserve_inference_call(
				&sys,
				&model_id,
				ESTIMATED_VERIFICATION_CALL_MICRO_USD,
				cap,
			)
			.await
			.unwrap_or(false)
		})
	}
}

/// Runs all 7 expiry cleanup sweeps in one bounded pass.
pub async fn run_cleanup_sweeps(db: &Db) -> Result<MaintenanceSummary, leptoskit_db::DbError> {
	let db = &db.system("verily cleanup sweeps");
	let now = Utc::now();
	let mut summary = MaintenanceSummary::default();

	VerilyAppRow::update()
		.filter(|r| {
			r.webhook_secret_version.eq(1)
				& r.legacy_webhook_secret.is_not_null()
				& r.webhook_secret_rotated_at.lte(now - OVERLAP)
		})
		.set(|r| r.legacy_webhook_secret, None::<String>)
		.run(db)
		.await?;

	for mut row in CaptureWindowRow::query()
		.filter(|r| r.expires_at.lt(now) & r.consumed_at.is_null())
		.limit(200)
		.all(db)
		.await?
	{
		row.delete(db).await?;
		summary.expired_capture_windows += 1;
	}

	// A recording may still arrive with a word that ran out during its upload,
	// for as long as the recording itself is kept.
	let word_cutoff = now - Duration::days(STANDARD_EVIDENCE_RETENTION_DAYS);
	for mut row in SpokenChallengeRow::query()
		.filter(|r| r.expires_at.lt(word_cutoff) & r.bound_at.is_null())
		.limit(200)
		.all(db)
		.await?
	{
		row.delete(db).await?;
		summary.expired_spoken_challenges += 1;
	}

	for mut row in ActionQrChallengeRow::query()
		.filter(|r| r.expires_at.lt(now))
		.limit(200)
		.all(db)
		.await?
	{
		if row.consumed_at.is_none() {
			row.delete(db).await?;
			summary.expired_qr_challenges += 1;
		}
	}

	for mut row in WalletLinkChallengeRow::query()
		.filter(|r| r.expires_at.lt(now))
		.limit(200)
		.all(db)
		.await?
	{
		row.delete(db).await?;
		summary.expired_wallet_challenges += 1;
	}

	for mut row in AppAttestChallengeRow::query()
		.filter(|r| r.expires_at.lt(now))
		.limit(200)
		.all(db)
		.await?
	{
		if row.consumed_at.is_none() {
			row.delete(db).await?;
			summary.expired_app_attest_challenges += 1;
		}
	}

	for mut row in VerificationRequestRow::query()
		.filter(|r| r.expires_at.lt(now))
		.limit(200)
		.all(db)
		.await?
	{
		if matches!(row.status.as_str(), "open" | "in_progress") {
			"expired".clone_into(&mut row.status);
			row.save(db).await?;
			summary.expired_verification_requests += 1;
		}
	}

	Ok(summary)
}

const MAX_VERIFICATION_ATTEMPTS: i64 = 3;

/// Claims up to 25 queued or abandoned jobs. Returns the number completed,
/// or the first processing error after recording failures and draining the batch.
#[tracing::instrument(skip_all, err)]
pub async fn run_evidence_verification_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, DbError> {
	let db = &db.system("verily evidence verification sweep");
	let stale_cutoff = Utc::now() - Duration::minutes(5);
	// A crash on the last try leaves no worker to record its failure.
	EvidenceVerificationJobRow::update()
		.filter(|r| {
			r.status.eq("running")
				& r.updated_at.lt(stale_cutoff)
				& r.attempt_count.gte(MAX_VERIFICATION_ATTEMPTS)
		})
		.set(|r| r.status, "failed")
		.set(|r| r.last_error_code, Some("lease_expired".to_owned()))
		.run(db)
		.await?;
	let jobs = EvidenceVerificationJobRow::query()
		.filter(|r| {
			r.attempt_count.lt(MAX_VERIFICATION_ATTEMPTS)
				& (r.status.eq("queued") | (r.status.eq("running") & r.updated_at.lt(stale_cutoff)))
		})
		.order_by(|r| r.created_at.asc())
		.order_by(|r| r.id.asc())
		.limit(25)
		.all(db)
		.await?;
	let mut processed = 0;
	let mut first_error = None;
	for mut job in jobs {
		// Claim just before assessment. The incremented count fences both success
		// and failure writes if a slow worker outlives its lease.
		let claimed = EvidenceVerificationJobRow::update()
			.filter(|r| {
				r.id.eq(job.id)
					& r.status.eq(job.status.clone())
					& r.attempt_count.eq(job.attempt_count)
					& r.updated_at.eq(job.updated_at)
			})
			.set(|r| r.status, "running")
			.set(|r| r.attempt_count, job.attempt_count + 1)
			.run(db)
			.await?;
		if claimed == 0 {
			continue;
		}
		job.attempt_count += 1;
		match verify_claim(db, backend, &job).await {
			Ok(completed) => processed += usize::from(completed),
			Err(error) => {
				let (code, cause) = match error {
					VerificationError::Invalid(code) => (code, None),
					VerificationError::Database(error) => ("verification_failed", Some(error)),
					VerificationError::Settlement(error) => {
						("settlement_failed", Some(DbError::Query(Box::new(error))))
					}
				};
				let status = if cause.is_some() && job.attempt_count < MAX_VERIFICATION_ATTEMPTS {
					"queued"
				} else {
					"failed"
				};
				tracing::warn!(job_id = %job.id, attempt = job.attempt_count, code, "Evidence verification failed");
				finish_claim(db, &job, status, Some(code)).await?;
				if let Some(error) = cause {
					first_error.get_or_insert(error);
				}
			}
		}
	}
	first_error.map_or(Ok(processed), Err)
}

#[derive(Debug, thiserror::Error)]
enum VerificationError {
	#[error("{0}")]
	Invalid(&'static str),
	#[error(transparent)]
	Database(#[from] DbError),
	#[error(transparent)]
	Settlement(#[from] rpc::Error),
}

async fn finish_claim(
	connection: &impl Connection,
	job: &EvidenceVerificationJobRow,
	status: &str,
	error: Option<&str>,
) -> Result<bool, DbError> {
	let changed = EvidenceVerificationJobRow::update()
		.filter(|r| {
			r.id.eq(job.id) & r.status.eq("running") & r.attempt_count.eq(job.attempt_count)
		})
		.set(|r| r.status, status)
		.set(|r| r.last_error_code, error.map(str::to_owned))
		.run(connection)
		.await?;
	Ok(changed == 1)
}

async fn verify_claim(
	db: &Db,
	backend: &BackendHandle,
	job: &EvidenceVerificationJobRow,
) -> Result<bool, VerificationError> {
	let evidence = Evidence::query()
		.filter(|e| e.id.eq(job.evidence_id) & e.attempt_id.eq(job.attempt_id))
		.first(db)
		.await?
		.ok_or(VerificationError::Invalid("evidence_missing"))?;
	let attempt = Attempt::find(db, job.attempt_id)
		.await?
		.ok_or(VerificationError::Invalid("attempt_missing"))?;
	if verification_superseded(db, job, &attempt).await? {
		return Ok(finish_claim(db, job, "completed", None).await?);
	}
	let action = ActionRow::find(db, attempt.action_id)
		.await?
		.ok_or(VerificationError::Invalid("action_missing"))?;
	let requirement = verily_rewards::store::requirements(&action)
		.map_err(|_| VerificationError::Invalid("requirements_invalid"))?
		.into_iter()
		.find(|req| req.id.to_string() == evidence.requirement_key)
		.ok_or(VerificationError::Invalid("requirement_missing"))?;

	let bound_spoken = SpokenChallengeRow::query()
		.filter(|s| {
			s.attempt_id.eq(attempt.id) & s.requirement_id.eq(evidence.requirement_key.clone())
		})
		.order_by(|s| s.issued_at.desc())
		.all(db)
		.await?
		.into_iter()
		.find(|s| s.bound_at.is_some());

	// Storage, replay, model calls and their budget reservations run outside the transaction.
	let (decision, votes) =
		assess_evidence(db, backend, &evidence, requirement, bound_spoken).await;

	db.transaction(async |tx| {
		// This conditional write locks the claim. Completion is visible only if
		// every decision, vote and settlement write commits with it.
		if !finish_claim(tx, job, "completed", None).await? {
			return Ok(false);
		}
		crate::serve::lock_for_decision(tx, &evidence).await?;
		let mut attempt = Attempt::get(tx, job.attempt_id).await?;
		// A person could have decided the proof during assessment.
		if verification_superseded(tx, job, &attempt).await? {
			return Ok(true);
		}
		for vote in votes {
			vote.insert(tx).await?;
		}
		decision.insert(tx).await?;
		crate::serve::settle(tx, &backend.0, &mut attempt).await?;
		Ok(true)
	})
	.await
}

async fn verification_superseded(
	connection: &impl Read,
	job: &EvidenceVerificationJobRow,
	attempt: &Attempt,
) -> Result<bool, DbError> {
	if !matches!(
		attempt.status.as_str(),
		"collecting_evidence" | "verifying" | "pending_review"
	) {
		return Ok(true);
	}
	// Only the provisional fallback recorded by upload can be superseded.
	// Safety and integrity decisions also have no reviewer id.
	EvidenceDecision::query()
		.filter(|d| {
			d.evidence_id.eq(job.evidence_id)
				& (d.reviewed_by.is_not_null()
					| d.status.ne("manual_review")
					| d.verifier_type.ne("manual-review-fallback")
					| d.reason_code.ne("media_verifier_unavailable"))
		})
		.exists(connection)
		.await
}

#[allow(
	clippy::too_many_lines,
	reason = "local-check replay and media assessment share the same fallback"
)]
async fn assess_evidence(
	db: &Db,
	backend: &BackendHandle,
	evidence: &Evidence,
	requirement: ActionRequirementView,
	bound_spoken: Option<SpokenChallengeRow>,
) -> (NewEvidenceDecision, Vec<NewEvidenceVerificationVoteRow>) {
	let unavailable = || {
		(
			NewEvidenceDecision {
				evidence_id: evidence.id,
				status: "manual_review".to_owned(),
				verifier_type: "manual-review-fallback".to_owned(),
				reason_code: "media_unavailable".to_owned(),
				summary: "A person will check this proof.".to_owned(),
				reviewed_by: None,
			},
			Vec::new(),
		)
	};
	let Some((storage_path, version_id)) = crate::serve::media_pin(evidence, requirement.kind)
	else {
		return unavailable();
	};
	if requirement.spoken_challenge_required && bound_spoken.is_none() {
		return unavailable();
	}
	let Ok((bytes, mime_type)) = backend
		.0
		.evidence_store
		.read_version_bytes(storage_path, version_id)
		.await
	else {
		return unavailable();
	};
	if evidence.mime_type.as_ref() != Some(&mime_type)
		|| evidence.byte_length != i64::try_from(bytes.len()).ok()
		|| evidence.sha256_digest.as_ref() != Some(&sha256_hex(&bytes))
	{
		return unavailable();
	}
	// Step 1: Server-side MediaPipe local-check replay over immutable pinned evidence bytes.
	if let Some(local_check) = requirement.local_check {
		let replayer = backend.0.local_check_replayer.clone();
		let replay = tokio::task::spawn_blocking(move || {
			let temp = TempMediaFile::write(&bytes, &mime_type).ok()?;
			Some(replayer.replay_file(&local_check, temp.path()))
		})
		.await
		.ok()
		.flatten();

		if let Some(outcome) = replay {
			let has_extra_checks = requirement.spoken_challenge_required
				|| requirement
					.verification_prompt
					.as_deref()
					.is_some_and(|p| !p.trim().is_empty());
			match outcome {
				LocalCheckReplayOutcome::NotMatched { reason_code, .. } => {
					return (
						NewEvidenceDecision {
							evidence_id: evidence.id,
							status: "rejected".to_owned(),
							verifier_type: "mediapipe-local-check".to_owned(),
							reason_code: reason_code.to_owned(),
							summary: "Proof did not match the required visual or audio check."
								.to_owned(),
							reviewed_by: None,
						},
						Vec::new(),
					);
				}
				LocalCheckReplayOutcome::Matched { reason_code, .. } if !has_extra_checks => {
					return (
						NewEvidenceDecision {
							evidence_id: evidence.id,
							status: "accepted".to_owned(),
							verifier_type: "mediapipe-local-check".to_owned(),
							reason_code: reason_code.to_owned(),
							summary: "Proof matched the required check.".to_owned(),
							reviewed_by: None,
						},
						Vec::new(),
					);
				}
				LocalCheckReplayOutcome::Matched { .. }
				| LocalCheckReplayOutcome::Unavailable { .. } => {}
			}
		}
	} else {
		drop(bytes);
	}

	// Step 2: OpenRouter media assessment or manual-review fallback.
	let issued_url = backend
		.0
		.evidence_store
		.presign_get_version(storage_path, version_id, Utc::now(), 180)
		.ok()
		.and_then(|presigned| IssuedMediaUrl::issue(&presigned.url, version_id));

	let verification = backend.0.verification.clone();
	let timeout = verification.config().timeout;
	let verification_prompt = requirement.verification_prompt;
	let policy = requirement
		.verification_policy
		.unwrap_or(ActionVerificationPolicy::SingleModel);
	let kind = match requirement.kind {
		ActionRequirementKind::Photo => MediaKind::Photo,
		ActionRequirementKind::Audio => MediaKind::Audio,
		_ => MediaKind::Video,
	};
	let mime_type = evidence
		.mime_type
		.clone()
		.unwrap_or_else(|| "application/octet-stream".to_owned());
	let min_duration_seconds = positive_seconds(requirement.min_duration_seconds);
	let max_duration_seconds = positive_seconds(requirement.max_duration_seconds);
	let minimum_confidence = requirement.min_confidence.unwrap_or(0.7);
	let spoken_word = bound_spoken.map(|s| s.word);

	let budget_db = db.clone();
	let rt_handle = tokio::runtime::Handle::current();
	let started = Instant::now();
	let outcome = tokio::task::spawn_blocking(move || {
		let proof = MediaProof {
			verification_prompt: verification_prompt.as_deref(),
			policy,
			kind,
			mime_type: &mime_type,
			duration_seconds: None,
			min_duration_seconds,
			max_duration_seconds,
			minimum_confidence,
			spoken_word: spoken_word.as_deref(),
			media: issued_url.as_ref(),
		};
		let mut provider = ReqwestOpenRouterProvider::new(timeout);
		let mut budget = DbInferenceBudget {
			db: budget_db,
			handle: rt_handle,
			daily_budget_micro_usd: None,
		};
		verification.assess_media_with(&proof, &mut provider, &mut budget)
	})
	.await
	.unwrap_or_else(|_| Outcome::Unreadable {
		code: "worker_join_failed".to_owned(),
	});
	let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);

	let mut votes = Vec::new();
	let decision = match outcome {
		Outcome::Decided(assessment) => {
			for checked_vote in assessment.votes {
				let verdict_str = match checked_vote.vote.verdict {
					Verdict::Fulfilled => "fulfilled",
					Verdict::NotFulfilled => "not_fulfilled",
					Verdict::Uncertain => "uncertain",
					Verdict::Failed => "failed",
				};
				let prompt_injection_detected =
					checked_vote.vote.error_code.as_deref() == Some(PROMPT_INJECTION);
				votes.push(NewEvidenceVerificationVoteRow {
					evidence_id: evidence.id,
					model_id: checked_vote.vote.model_id,
					verdict: verdict_str.to_owned(),
					confidence: checked_vote.vote.confidence,
					prompt_injection_detected,
					latency_ms: elapsed_ms,
					error_code: checked_vote.vote.error_code,
				});
			}
			let status_str = match assessment.decision.status {
				EvidenceDecisionStatus::Accepted => "accepted",
				EvidenceDecisionStatus::Rejected => "rejected",
				EvidenceDecisionStatus::ManualReview => "manual_review",
			};
			NewEvidenceDecision {
				evidence_id: evidence.id,
				status: status_str.to_owned(),
				verifier_type: assessment.decision.verifier_type.to_owned(),
				reason_code: assessment.decision.reason_code.to_owned(),
				summary: assessment.decision.summary.to_owned(),
				reviewed_by: None,
			}
		}
		Outcome::Unreadable { code } => NewEvidenceDecision {
			evidence_id: evidence.id,
			status: "manual_review".to_owned(),
			verifier_type: "manual-review-fallback".to_owned(),
			reason_code: code,
			summary: "A person will check this proof.".to_owned(),
			reviewed_by: None,
		},
	};
	(decision, votes)
}

fn positive_seconds(value: Option<i64>) -> Option<u32> {
	u32::try_from(value.unwrap_or(0))
		.ok()
		.filter(|seconds| *seconds > 0)
}

/// Retries payable reservations, including older rows whose wallet or review
/// was recorded without advancing the payout. Release rechecks under lock.
pub async fn run_payout_recovery_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, leptoskit_db::DbError> {
	let db = &db.system("verily payout recovery sweep");
	let (bind, accounts) = match db.dialect() {
		Dialect::Postgres => ("$", "auth.accounts"),
		Dialect::Sqlite => ("?", "auth_accounts"),
	};
	let payouts = db
		.fetch(Statement {
			sql: format!(
				"SELECT p.id, p.status, p.updated_at FROM reward_payouts p
			 JOIN reward_pools pool ON pool.id = p.pool_id
			 WHERE p.status IN ('reserved', 'releasing', 'awaitingWallet', 'heldForReview')
			   AND pool.status IN ('funded', 'ended')
			   AND p.payable_until > {bind}1 AND pool.refund_after > {bind}1
			   AND (p.recipient_wallet IS NOT NULL OR EXISTS (
			       SELECT 1 FROM payout_wallets w WHERE w.account_id = p.account_id))
			   AND ((p.status <> 'heldForReview' AND pool.amount_per_payout <= {bind}2)
			        OR EXISTS (SELECT 1 FROM reviewers r
			                   JOIN {accounts} a ON a.id = r.account_id
			                   WHERE r.account_id = p.person_accepted_by
			                     AND r.account_id <> p.account_id
			                     AND a.disabled_at IS NULL
			                     AND NOT EXISTS (SELECT 1 FROM account_closures c WHERE c.account_id = a.id)
			                     AND p.person_accepted_at <= {bind}1
			                     AND r.granted_at <= p.person_accepted_at))
			 ORDER BY p.updated_at, p.id LIMIT 25"
			),
			args: vec![
				Value::Timestamp(Utc::now()),
				Value::Int(backend.0.rewards.review_threshold_atoms),
			],
		})
		.await?;
	let touched = payouts.len();
	let mut first_error = None;
	for row in payouts {
		let [id, status, updated_at]: [Value; 3] = row.try_into().map_err(|_| {
			leptoskit_db::DecodeError::custom("expected payout id, status and updated_at")
		})?;
		let id = Uuid::from_value(id)?;
		if let Err(error) = verily_rewards::store::release_payout(db, &backend.0.rewards, id).await
		{
			tracing::warn!(?error, %id, "payout recovery did not settle");
			// A rollback leaves the oldest rows at the front of every batch.
			// Rotate only the version we selected, after the release lock is gone.
			db.execute(Statement {
				sql: format!(
					"UPDATE reward_payouts SET updated_at = {bind}1
					 WHERE id = {bind}2 AND status = {bind}3 AND updated_at = {bind}4
					   AND updated_at < {bind}1"
				),
				args: vec![
					Value::Timestamp(Utc::now()),
					Value::Uuid(id),
					status,
					updated_at,
				],
			})
			.await?;
			// The rewards store maps database errors to these public variants.
			if matches!(
				error,
				RewardsError::Store
					| RewardsError::Contended
					| RewardsError::NotFound
					| RewardsError::Conflict("conflict")
			) {
				first_error.get_or_insert_with(|| {
					DbError::Query(format!("payout recovery failed: {error:?}").into())
				});
			}
		}
	}
	first_error.map_or(Ok(touched), Err)
}

/// Refreshes expiring Apple App Attest receipts when `apple_device_client` is configured.
#[tracing::instrument(skip_all, err)]
pub async fn run_app_attest_receipt_refresh_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, leptoskit_db::DbError> {
	let db = &db.system("verily app attest receipt refresh");
	let Some(client) = &backend.0.apple_device_client else {
		return Ok(0);
	};
	let threshold = Utc::now() + Duration::days(3);
	let keys = AppAttestKeyRow::query()
		.filter(|r| {
			r.revoked_at.is_null()
				& r.receipt_b64.is_not_null()
				& (r.receipt_expires_at.is_null() | r.receipt_expires_at.lte(threshold))
		})
		.limit(50)
		.all(db)
		.await?;
	let mut refreshed = 0usize;
	for key in keys {
		let Some(receipt_b64) = key.receipt_b64.as_deref() else {
			continue;
		};
		let Ok(next_receipt) = client.refresh_receipt(receipt_b64, Utc::now()).await else {
			tracing::warn!("Apple App Attest receipt refresh failed");
			continue;
		};
		refreshed += usize::from(store_refreshed_receipt(db, &key, next_receipt).await?);
	}
	Ok(refreshed)
}

// The registration and receipt must still match the request sent to Apple.
// Assertions can advance the counter independently while that request is in flight.
async fn store_refreshed_receipt(
	db: &Db,
	key: &AppAttestKeyRow,
	next_receipt: String,
) -> Result<bool, DbError> {
	let changed = AppAttestKeyRow::update()
		.filter(|r| {
			r.id.eq(key.id)
				& r.account_id.eq(key.account_id)
				& r.key_id_hash.eq(key.key_id_hash.as_str())
				& r.public_key_b64.eq(key.public_key_b64.as_str())
				& r.revoked_at.is_null()
				& r.receipt_b64.eq(&key.receipt_b64)
				& r.receipt_expires_at.eq(key.receipt_expires_at)
		})
		.set(|r| r.receipt_b64, next_receipt)
		.set(|r| r.receipt_expires_at, Utc::now() + Duration::days(30))
		.run(db)
		.await?;
	Ok(changed == 1)
}

/// Older integrations could leave several mappings for a pair. As at link
/// exchange, never guess which of those identities should receive an event.
pub(crate) async fn creator_link(
	db: &impl Read,
	app: &VerilyAppRow,
	attempt: &Attempt,
) -> Result<Option<VerilyAppLinkRow>, DbError> {
	let mut links = VerilyAppLinkRow::query()
		.filter(|l| l.app_id.eq(app.id) & l.account_id.eq(attempt.participant_id))
		.limit(2)
		.all(db)
		.await?;
	Ok(if links.len() == 1 { links.pop() } else { None })
}

// The queue can predate pairwise subjects. Never replay a legacy fallback
// receipt, and never edit an already signed payload to remove its subject.
fn shareable_delivery(body: &serde_json::Value) -> bool {
	match body.get("receipt") {
		None | Some(serde_json::Value::Null) => true,
		Some(serde_json::Value::String(receipt)) => {
			crate::partner_http::shareable_receipt(receipt, body["externalSubject"].as_str())
		}
		Some(_) => false,
	}
}

async fn delivery_authorized(
	db: &impl Read,
	app: &VerilyAppRow,
	row: &VerilyAppWebhookDeliveryRow,
) -> Result<bool, DbError> {
	let Ok(body) = serde_json::from_str::<serde_json::Value>(&row.payload_json) else {
		return Ok(false);
	};
	if !app.active || !shareable_delivery(&body) {
		return Ok(false);
	}
	let id = |key: &str| body[key].as_str()?.parse::<Uuid>().ok();
	let (Some(attempt_id), Some(action_id)) = (id("attemptId"), id("actionId")) else {
		return Ok(false);
	};
	let Some(attempt) = Attempt::query()
		.filter(|a| a.id.eq(Id::from_uuid(attempt_id)) & a.action_id.eq(Id::from_uuid(action_id)))
		.first(db)
		.await?
	else {
		return Ok(false);
	};
	if body.get("requestId").is_some() {
		let Some(request_id) = id("requestId") else {
			return Ok(false);
		};
		if body.get("externalUserId").is_some() {
			return Ok(false);
		}
		// Consent to this request does not imply an account link.
		return VerificationRequestRow::query()
			.filter(|r| {
				r.id.eq(Id::from_uuid(request_id))
					& r.app_id.eq(app.id)
					& r.action_id.eq(attempt.action_id)
					& r.attempt_id.eq(Some(attempt.id))
					& r.participant_id.eq(Some(attempt.participant_id))
					& (r.status.eq("verified") | r.status.eq("rejected"))
					& r.external_subject
						.eq(body["externalSubject"].as_str().map(str::to_owned))
			})
			.exists(db)
			.await;
	}
	let Some(external) = body["externalUserId"].as_str() else {
		return Ok(false);
	};
	if !ActionRow::query()
		.filter(|a| a.id.eq(attempt.action_id) & a.creator_id.eq(app.owner_id.uuid()))
		.exists(db)
		.await?
	{
		return Ok(false);
	}
	// Revocation ends even a pending retry. Reusing an external ID on a
	// subsequent link does not authorize events queued for the previous one.
	Ok(creator_link(db, app, &attempt)
		.await?
		.is_some_and(|link| link.external_user_id == external && link.created_at <= row.created_at))
}

// Delivery sweeps skip an unavailable signer. Leased pull jobs request
// a retry. Error codes never include key material.
fn job_webhook_keys(master: &WebhookMaster, app: &VerilyAppRow) -> Option<WebhookKeys> {
	match master.keys(app) {
		Ok(keys) => Some(keys),
		Err(code) => {
			tracing::error!(app_id = %app.id, code, "Webhook signing unavailable");
			None
		}
	}
}

/// Standalone entry point for callers without a host. The cron uses the
/// backend's startup snapshot directly.
pub async fn run_webhook_delivery_sweep(db: &Db) -> Result<usize, leptoskit_db::DbError> {
	let raw = std::env::var(WebhookMaster::ENV).ok();
	let master = WebhookMaster::configured(raw.as_deref(), !cfg!(debug_assertions))
		.map_err(|message| DbError::Query(message.into()))?;
	deliver_webhooks(db, &master).await
}

async fn deliver_webhooks(db: &Db, master: &WebhookMaster) -> Result<usize, DbError> {
	let db = &db.system("verily webhook delivery sweep");
	let now = Utc::now();
	let pending = VerilyAppWebhookDeliveryRow::query()
		.filter(|r| r.status.eq("pending") & r.next_attempt_at.lte(now))
		.order_by(|r| r.created_at.asc())
		.limit(25)
		.all(db)
		.await?;
	let mut delivered = 0usize;
	for mut row in pending {
		let Some(app) = VerilyAppRow::query()
			.filter(|a| a.id.eq(row.app_id))
			.first(db)
			.await?
		else {
			"failed".clone_into(&mut row.status);
			row.save(db).await?;
			continue;
		};
		let Some(url) = app.webhook_url.as_deref() else {
			"failed".clone_into(&mut row.status);
			row.save(db).await?;
			continue;
		};
		if !delivery_authorized(db, &app, &row).await? {
			"failed".clone_into(&mut row.status);
			row.save(db).await?;
			continue;
		}
		let Some(keys) = job_webhook_keys(master, &app) else {
			continue;
		};
		row.attempts += 1;
		let event = WebhookEvent {
			kind: &row.event_type,
			id: Some(row.id.uuid()),
			attempt: Some(row.attempts),
		};
		match post_signed(url, &keys, event, row.payload_json.as_bytes())
			.await
			.map(|response| response.status().as_u16())
		{
			Ok(code) if (200..300).contains(&code) => {
				"delivered".clone_into(&mut row.status);
				row.last_status_code = Some(i64::from(code));
				delivered += 1;
			}
			Ok(code) => {
				row.last_status_code = Some(i64::from(code));
				if row.attempts >= 5 {
					"failed".clone_into(&mut row.status);
				} else {
					let backoff_secs = 30_i64 * (1_i64 << row.attempts.min(5));
					row.next_attempt_at = now + Duration::seconds(backoff_secs);
				}
			}
			Err(_) => {
				if row.attempts >= 5 {
					"failed".clone_into(&mut row.status);
				} else {
					let backoff_secs = 30_i64 * (1_i64 << row.attempts.min(5));
					row.next_attempt_at = now + Duration::seconds(backoff_secs);
				}
			}
		}
		row.save(db).await?;
	}
	Ok(delivered)
}

/// The RPC worker leases this job and backs off between transport failures.
/// A successful pending response finishes the job. Only an authenticated
/// callback for the same attempt can then decide it before the deadline.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m))]
pub async fn ask_partner(
	cx: &rpc::JobCx,
	check_id: Id<VerilyAppPullCheckRow>,
	reference: Option<String>,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	let db = cx.db();
	let Some(row) = VerilyAppPullCheckRow::query()
		.filter(|r| r.id.eq(check_id) & r.status.eq("pending") & r.attempts.eq(0))
		.first(db)
		.await?
	else {
		return Ok(());
	};
	let response = match external::pull_target(db, &backend.0, &row).await {
		Ok((attempt, app, link)) if row.created_at + PULL_LIFETIME > Utc::now() => {
			let keys = job_webhook_keys(&backend.0.webhook_master, &app)
				.ok_or_else(|| rpc::Error::retry("webhooksUnavailable"))?;
			let payload = serde_json::json!({
				"id": webhook_event_id(row.id.uuid()),
				"type": "attempt.verify",
				"attemptId": attempt.id.to_string(),
				"actionId": attempt.action_id.to_string(),
				"requirementId": row.requirement_id,
				"externalUserId": link.external_user_id,
				"subject": link.subject,
				"reference": reference,
				"requestedAt": row.created_at,
			});
			let url = app
				.webhook_url
				.as_deref()
				.ok_or_else(|| rpc::Error::invalid("missingWebhook"))?;
			let verdict = match post_pull_check(
				url,
				&keys,
				Some(row.id.uuid()),
				payload.to_string().as_bytes(),
			)
			.await
			{
				Ok((200, body)) => parse_pull_check_verdict(&body),
				_ => None,
			};
			if verdict.is_none() && cx.attempt() < 12 && row.created_at + PULL_LIFETIME > Utc::now()
			{
				return Err(rpc::Error::retry("appUnreachable"));
			}
			Some((link, app, verdict))
		}
		Err(error) if error.status() >= 500 || error.is_contended() => return Err(error),
		_ => None,
	};
	finish_pull(db, backend, &row, i64::from(cx.attempt()), response).await
}

/// A positive call count on a still-pending row means the app acknowledged
/// the request. The RPC job owns transport retry counts until that point.
async fn finish_pull(
	db: &Db,
	backend: &BackendHandle,
	row: &VerilyAppPullCheckRow,
	calls: i64,
	response: Option<(VerilyAppLinkRow, VerilyAppRow, Option<PullCheckVerdict>)>,
) -> rpc::Result<()> {
	let tx = db.begin_serializable().await?;
	let mut status = "failed";
	let mut decision = None;
	match external::pull_target(&tx, &backend.0, row).await {
		Ok((attempt, app, link)) => {
			if row.created_at + PULL_LIFETIME <= Utc::now() {
				status = "rejected";
				decision = Some((attempt, AppDecision::Expired));
			} else if let Some((sent_link, sent_app, verdict)) = response
				&& link.id == sent_link.id
				&& link.account_id == sent_link.account_id
				&& link.external_user_id == sent_link.external_user_id
				&& link.subject == sent_link.subject
				&& app.same_webhook_target(&sent_app)
			{
				match verdict {
					Some(PullCheckVerdict::Accepted) => {
						status = "verified";
						decision = Some((attempt, AppDecision::Accepted));
					}
					Some(PullCheckVerdict::Rejected) => {
						status = "rejected";
						decision = Some((attempt, AppDecision::Rejected));
					}
					Some(PullCheckVerdict::Pending) => status = "pending",
					None => {}
				}
			}
		}
		Err(error) if error.status() >= 500 || error.is_contended() => return Err(error),
		Err(_) => {}
	}
	let changed = VerilyAppPullCheckRow::update()
		.filter(|r| {
			r.id.eq(row.id)
				& r.status.eq("pending")
				& r.attempts.eq(row.attempts)
				& r.app_id.eq(row.app_id)
				& r.attempt_id.eq(row.attempt_id)
				& r.requirement_id.eq(row.requirement_id.clone())
		})
		.set(|r| r.attempts, calls)
		.set(|r| r.status, status)
		.run(&tx)
		.await?;
	if changed == 1
		&& let Some((mut attempt, outcome)) = decision
	{
		external::decide(
			&tx,
			&backend.0,
			&mut attempt,
			&row.requirement_id,
			outcome,
			None,
		)
		.await?;
	}
	tx.commit().await?;
	Ok(())
}

/// Expire unanswered checks and retire invalid legacy rows. Only a leased
/// job with the original link may send a request, never the recovery sweep.
pub async fn run_pull_check_sweep(db: &Db, backend: &BackendHandle) -> Result<usize, DbError> {
	let db = &db.system("verily pull check sweep");
	let cutoff = Utc::now() - PULL_LIFETIME;
	let pending = VerilyAppPullCheckRow::query()
		.filter(|r| r.status.eq("pending") & (r.created_at.lte(cutoff) | r.attempts.eq(0)))
		.order_by(|r| r.created_at.asc())
		.limit(25)
		.all(db)
		.await?;
	let mut checked = 0;
	for row in pending {
		if row.created_at > cutoff {
			match external::pull_target(db, &backend.0, &row).await {
				Ok(_) => continue,
				Err(error) if error.status() >= 500 || error.is_contended() => {
					return Err(DbError::Query(Box::new(error)));
				}
				Err(_) => {}
			}
		}
		finish_pull(db, backend, &row, row.attempts, None)
			.await
			.map_err(|error| DbError::Query(Box::new(error)))?;
		checked += 1;
	}
	Ok(checked)
}

/// Deletes expired private evidence objects from storage past 7 days (or 30 days
/// when an open appeal holds the attempt), clearing `storage_path` and
/// `storage_version_id` while retaining `sha256_digest`, `EvidenceDecision`, and
/// audit records.
pub async fn run_evidence_retention_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, leptoskit_db::DbError> {
	run_evidence_retention_sweep_at(db, backend, Utc::now()).await
}

/// Deterministic clock variant of [`run_evidence_retention_sweep`].
pub async fn run_evidence_retention_sweep_at(
	db: &Db,
	backend: &BackendHandle,
	now: chrono::DateTime<Utc>,
) -> Result<usize, leptoskit_db::DbError> {
	let sys_db = &db.system("verily evidence retention sweep");
	let standard_cutoff = now - Duration::days(STANDARD_EVIDENCE_RETENTION_DAYS);
	let appeal_cutoff = now - Duration::days(APPEAL_EVIDENCE_RETENTION_DAYS);

	let candidates = Evidence::query()
		.filter(|e| e.submitted_at.lt(standard_cutoff))
		.order_by(|e| e.submitted_at.asc())
		.limit(100)
		.all(sys_db)
		.await?;

	let mut purged = 0usize;
	for mut evidence in candidates {
		let (Some(storage_path), Some(version_id)) = (
			evidence.storage_path.clone(),
			evidence.storage_version_id.clone(),
		) else {
			continue;
		};

		// Never purge raw evidence while its attempt is still collecting or awaiting review.
		let active_attempt = Attempt::query()
			.filter(|a| a.id.eq(evidence.attempt_id))
			.first(sys_db)
			.await?
			.is_some_and(|a| {
				matches!(
					a.status.as_str(),
					"collecting_evidence" | "verifying" | "pending_review"
				)
			});
		if active_attempt {
			continue;
		}

		// Hold evidence for 30 days when an open appeal exists on this attempt.
		let has_open_appeal = Appeal::query()
			.filter(|ap| ap.attempt_id.eq(evidence.attempt_id) & ap.status.eq("open"))
			.exists(sys_db)
			.await?;
		if has_open_appeal && evidence.submitted_at >= appeal_cutoff {
			continue;
		}

		match backend
			.0
			.evidence_store
			.delete_version(&storage_path, &version_id)
			.await
		{
			Ok(()) | Err(StorageError::NotFound) => {
				evidence.storage_path = None;
				evidence.storage_version_id = None;
				evidence.save(sys_db).await?;
				purged += 1;
			}
			Err(_) => {
				// Leave intact to retry on next sweep.
			}
		}
	}

	Ok(purged)
}

/// Deletes recordings that never became proof, stored bytes first, once they
/// are as old as proof may get. Returns how many were removed.
pub async fn run_upload_cleanup_sweep(
	db: &Db,
	backend: &BackendHandle,
	now: chrono::DateTime<Utc>,
) -> Result<usize, DbError> {
	let system = &db.system("verily upload cleanup sweep");
	let cutoff = now - Duration::days(STANDARD_EVIDENCE_RETENTION_DAYS);
	// Bytes that proof still points at belong to the evidence sweep, which
	// also knows about appeals.
	let expired = Statement::new(
		"SELECT id, object_key FROM evidence_upload_reservations
		 WHERE created_at < $1 AND NOT EXISTS (
			SELECT 1 FROM evidence WHERE evidence.storage_path = evidence_upload_reservations.object_key
		 )
		 ORDER BY created_at LIMIT 100",
		vec![Value::Timestamp(cutoff)],
	)
	.reads::<EvidenceUploadReservationRow>()
	.reads::<Evidence>()
	.fetch(system)
	.await?;

	let mut removed = 0;
	for row in &expired {
		let [id, Value::Text(object_key)] = row.as_slice() else {
			continue;
		};
		let id = Id::<EvidenceUploadReservationRow>::from_value(id.clone())?;
		if let Err(error) = backend.0.evidence_store.delete_object(object_key).await {
			tracing::warn!(%error, "an expired recording was not deleted; the next sweep retries");
			continue;
		}
		removed += EvidenceUploadReservationRow::query()
			.filter(|row| row.id.eq(id))
			.delete(system)
			.await?;
	}
	Ok(usize::try_from(removed).unwrap_or(usize::MAX))
}

/// Recurring maintenance cron registered with `leptoskit_rpc::server::Jobs`.
#[rpc::cron("*/5 * * * *")]
#[rpc::job]
pub async fn verily_maintenance_cron(cx: &rpc::JobCx) -> rpc::Result<()> {
	let db = cx.db().clone();
	let _ = run_cleanup_sweeps(&db).await;
	if let Some(backend) = cx.state::<BackendHandle>() {
		let _ = deliver_webhooks(&db, &backend.0.webhook_master).await;
		let _ = run_evidence_verification_sweep(&db, backend).await;
		let _ = run_pull_check_sweep(&db, backend).await;
		let _ = run_payout_recovery_sweep(&db, backend).await;
		let _ = run_app_attest_receipt_refresh_sweep(&db, backend).await;
		let _ = run_evidence_retention_sweep(&db, backend).await;
		let _ = run_upload_cleanup_sweep(&db, backend, Utc::now()).await;
	}
	Ok(())
}

/// Links `#[rpc::cron]` inventory registrations onto the host process.
pub fn link_jobs() {
	let _ = verily_maintenance_cron;
}

/// Starts the `leptoskit_rpc::server::Jobs` worker with `BackendHandle` state
/// attached so every background cron and job can access verification & rewards.
#[must_use]
pub fn start_worker(db: Db, backend: BackendHandle) -> rpc::server::JobsHandle {
	link_jobs();
	rpc::server::Jobs::new(db).state(backend).start()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::partner_http::ReceiptSigner;
	use crate::schema::NewAppAttestKeyRow;

	#[test]
	fn queued_receipts_cannot_replay_an_old_account_id_fallback() {
		let signer = ReceiptSigner::development();
		let delivery = |subject: &str, external: Option<&str>| {
			let receipt = signer.sign_jws(&json!({"sub": subject}));
			json!({"receipt":receipt,"externalSubject":external})
		};
		assert!(!shareable_delivery(&delivery(
			&uuid::Uuid::new_v4().to_string(),
			None
		)));
		assert!(shareable_delivery(&delivery(
			"member_99",
			Some("member_99")
		)));
		assert!(shareable_delivery(&delivery(
			"vls_AAAAAAAAAAAAAAAAAAAAAA",
			None
		)));
		assert!(shareable_delivery(&json!({"event":"attempt.verified"})));
	}

	#[tokio::test]
	async fn app_attest_receipt_refresh_preserves_counter_and_discards_stale_responses() {
		let db = leptoskit_db::testing::sqlite()
			.await
			.system("test App Attest receipt refresh");
		let email = leptoskit_db::Email::parse("attest@example.com").unwrap();
		let account_id = leptoskit_auth::ensure_verified_email_account(&db, &email)
			.await
			.unwrap();
		let original = NewAppAttestKeyRow {
			account_id,
			key_id_hash: "key-id".into(),
			public_key_b64: "cHVibGlj".into(),
			sign_count: 0,
			receipt_b64: Some("original".into()),
			receipt_expires_at: None,
			risk_metric: None,
			revoked_at: None,
		}
		.insert(&db)
		.await
		.unwrap();
		let id = original.id;
		let update = || AppAttestKeyRow::update().filter(|r| r.id.eq(id));
		let refresh = async |key: &AppAttestKeyRow, receipt: &str| {
			store_refreshed_receipt(&db, key, receipt.into())
				.await
				.unwrap()
		};

		// An assertion and a risk assessment finished while Apple was responding.
		update()
			.set(|r| r.sign_count, 7)
			.set(|r| r.risk_metric, Some(12))
			.run(&db)
			.await
			.unwrap();
		assert!(refresh(&original, "fresh").await);
		let fresh = AppAttestKeyRow::get(&db, id).await.unwrap();
		assert_eq!(fresh.receipt_b64.as_deref(), Some("fresh"));
		assert!(fresh.receipt_expires_at.is_some_and(|exp| exp > Utc::now()));
		assert_eq!(fresh.sign_count, 7);
		assert_eq!(fresh.risk_metric, Some(12));
		assert!(!refresh(&original, "late").await);

		// Change one input at a time so each stale response has a single reason to fail.
		update()
			.set(|r| r.receipt_b64, "newer")
			.run(&db)
			.await
			.unwrap();
		assert!(!refresh(&fresh, "late").await);
		let newer = AppAttestKeyRow::get(&db, id).await.unwrap();
		update()
			.set(|r| r.receipt_expires_at, None)
			.run(&db)
			.await
			.unwrap();
		assert!(!refresh(&newer, "late").await);
		let without_expiry = AppAttestKeyRow::get(&db, id).await.unwrap();
		update()
			.set(|r| r.public_key_b64, "cmVwbGFjZWQ=")
			.run(&db)
			.await
			.unwrap();
		assert!(!refresh(&without_expiry, "late").await);
		let replaced = AppAttestKeyRow::get(&db, id).await.unwrap();
		update()
			.set(|r| r.revoked_at, Some(Utc::now()))
			.run(&db)
			.await
			.unwrap();
		assert!(!refresh(&replaced, "late").await);
		let revoked = AppAttestKeyRow::get(&db, id).await.unwrap();
		assert!(revoked.revoked_at.is_some());
		assert_eq!(revoked.receipt_b64.as_deref(), Some("newer"));
		assert_eq!(revoked.receipt_expires_at, None);
		assert_eq!(revoked.sign_count, 7);
	}
}
