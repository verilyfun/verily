//! Durable background workers and recurring maintenance sweeps.
//!
//! Runs via `leptoskit_rpc::server::Jobs` (`#[rpc::cron]` + background sweeps)
//! and exposes deterministic sweep entrypoints that integration tests can invoke
//! directly without waiting on wall-clock timers.

#![allow(
	clippy::missing_errors_doc,
	reason = "background sweeps propagate leptoskit_db::DbError directly"
)]

pub mod appeal_mail;
mod replayed;
pub mod result_mail;
pub mod wallet_mail;

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration as StdDuration;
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
use leptoskit_db::Table;
use leptoskit_db::Tx;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use leptoskit_rpc::Job;
use leptoskit_rpc::server::jobs::JobRow;
use leptoskit_rpc::server::jobs::JobState;
use tokio::sync::Semaphore;
use tokio::sync::SemaphorePermit;
use tokio::task::JoinSet;
use uuid::Uuid;
use verily_api::ProofMeasurement;
use verily_rewards::ReleaseOutcome;
use verily_rewards::ReleaseReport;
use verily_rewards::RewardsError;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPayoutRow;
use verily_rewards::schema::WalletLinkChallengeRow;
use verily_shared::ActionLocalCheck;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::ActionVerificationPolicy;
use verily_shared::EvidenceDecisionStatus;
use verily_shared::RewardPayoutStatus;
use verily_verification::binding::sha256_hex;
use verily_verification::cloud_verifier::StoredMedia;
use verily_verification::council::PROMPT_INJECTION;
use verily_verification::council::SpokenVerdict;
use verily_verification::council::Verdict;
use verily_verification::local_check;
use verily_verification::local_check::LocalCheckReplay;
use verily_verification::local_check::Unavailable;
use verily_verification::openrouter::CheckedVote;
use verily_verification::openrouter::IssuedMediaUrl;
use verily_verification::openrouter::MediaKind;
use verily_verification::openrouter::MediaProof;
use verily_verification::openrouter::Outcome;
use verily_verification::openrouter_http::ReqwestOpenRouterProvider;
use verily_verification::storage::StorageError;

use crate::budget::AttemptBudget;
use crate::partner_http::PullCheckVerdict;
use crate::partner_http::parse_pull_check_verdict;
use crate::partner_http::post_pull_check;
use crate::partner_http::webhook_event_id;
use crate::schema::ActionQrChallengeRow;
use crate::schema::AgentRequestRow;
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
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppPullCheckRow;
use crate::schema::VerilyAppRow;
use crate::serve::BackendHandle;
use crate::serve::app_attest_limit_since;
use crate::serve::external::{self, AppDecision, PULL_LIFETIME};
use crate::webhook::{OVERLAP, WebhookKeys, WebhookMaster};
use replayed::Replayed;

/// Stored proof is deleted this long after it came in, unless somebody still
/// needs it.
pub(crate) const STANDARD_EVIDENCE_RETENTION_DAYS: i64 = 7;
/// The longest an appeal can keep it once it is open, and an unfinished attempt
/// once it came in.
const LONGEST_EVIDENCE_RETENTION_DAYS: i64 = 30;
/// Proof the retention sweep reads at once.
const RETENTION_PAGE: u64 = 100;
/// Proof one retention sweep deletes or fails to delete, so that neither a long
/// backlog nor a storage outage can hold up the rest of the maintenance.
const PURGED_AT_ONCE: usize = 500;
/// How long one sweep goes on asking storage to delete files. The maintenance
/// starts every five minutes, so a slow storage must not let runs pile up.
const PURGE_TIME: std::time::Duration = std::time::Duration::from_secs(120);
/// The largest proof copied to `/tmp` for a replay, below the 128 MiB that
/// `LeptosKit` Cloud gives it. Filling `/tmp` there restarts the server, so a
/// larger proof is checked without a replay.
const MAX_REPLAY_BYTES: usize = 112 * 1024 * 1024;

/// Proofs are read and replayed one at a time. Each holds the whole file in
/// memory and in `/tmp`, beside a decoder and a model.
static REPLAY_SLOT: Semaphore = Semaphore::const_new(1);
/// A request an agent made is deleted 30 days after its time to confirm ran out.
const AGENT_REQUEST_RETENTION_DAYS: i64 = 30;

/// Summary returned by a maintenance sweep pass (useful for tests & metrics).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MaintenanceSummary {
	pub expired_capture_windows: usize,
	pub expired_spoken_challenges: usize,
	pub expired_qr_challenges: usize,
	pub expired_wallet_challenges: usize,
	pub expired_app_attest_challenges: usize,
	pub old_agent_requests: usize,
}

/// RAII temporary media file written for `MediaPipe` replay and always removed on drop.
struct TempMediaFile {
	path: PathBuf,
	/// Given back once the file is gone, also when the check that wanted it was
	/// stopped while it was being written.
	_slot: SemaphorePermit<'static>,
}

impl TempMediaFile {
	fn write(
		bytes: &[u8],
		mime_type: &str,
		slot: SemaphorePermit<'static>,
	) -> std::io::Result<Self> {
		if bytes.len() > MAX_REPLAY_BYTES {
			return Err(std::io::ErrorKind::FileTooLarge.into());
		}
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
		let temp = Self { path, _slot: slot };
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

/// Runs every expiry cleanup sweep in one bounded pass.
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
		.filter(|r| r.expires_at.lt(now) & r.consumed_at.is_null())
		.limit(200)
		.all(db)
		.await?
	{
		row.delete(db).await?;
		summary.expired_qr_challenges += 1;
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
		.filter(|r| r.created_at.lt(app_attest_limit_since(now)))
		.limit(200)
		.all(db)
		.await?
	{
		row.delete(db).await?;
		summary.expired_app_attest_challenges += 1;
	}

	summary.old_agent_requests = delete_old_agent_requests(db, now).await?;
	Ok(summary)
}

async fn delete_old_agent_requests(
	db: &impl Connection,
	now: chrono::DateTime<Utc>,
) -> Result<usize, DbError> {
	let old = AgentRequestRow::query()
		.filter(|r| {
			r.expires_at
				.lt(now - Duration::days(AGENT_REQUEST_RETENTION_DAYS))
		})
		.limit(200)
		.all(db)
		.await?;
	let count = old.len();
	for mut row in old {
		row.delete(db).await?;
	}
	Ok(count)
}

const MAX_VERIFICATION_ATTEMPTS: i64 = 3;
/// How long one check may take, with its download, its replay and every model
/// asked.
const CHECK_LIMIT: StdDuration = StdDuration::from_mins(10);
/// When a check counts as abandoned. Past [`CHECK_LIMIT`], or a slow one would
/// be started again beside itself and its models paid twice.
const ABANDONED_AFTER: Duration = Duration::minutes(12);
const _: () = assert!(CHECK_LIMIT.as_secs().cast_signed() < ABANDONED_AFTER.num_seconds());
/// The queue recordings are checked on, apart from Verily's other work.
const RECORDINGS: &str = "recordings";
/// Few, because a check can hold a whole recording in memory.
const RECORDINGS_AT_ONCE: usize = 2;
/// Recordings lined up at once. A worker looks for its next job among 32, so a
/// longer line would hide the events for Apps behind it.
const RECORDINGS_IN_LINE: usize = 16;
/// Below Verily's other work and above events for Apps.
const RECORDING_PRIORITY: i32 = -1;
const _: () = assert!(crate::events::PRIORITY < RECORDING_PRIORITY);

/// Claims up to 25 queued or abandoned jobs. Returns the number completed,
/// or the first processing error after recording failures and draining the batch.
#[tracing::instrument(skip_all, err)]
pub async fn run_evidence_verification_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, DbError> {
	let db = &db.system("verily evidence verification sweep");
	let stale_cutoff = Utc::now() - ABANDONED_AFTER;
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
	for job in jobs {
		match check_recording_once(db, backend, job).await {
			Ok(completed) => processed += usize::from(completed),
			Err(error) => {
				first_error.get_or_insert(error);
			}
		}
	}
	if let Err(error) = settle_unchecked(db, backend).await {
		first_error.get_or_insert(error);
	}
	first_error.map_or(Ok(processed), Err)
}

/// Lines up the recordings that wait for their first check, oldest first.
///
/// It runs when a sender finishes and after every check, so the line stays
/// short however many wait, and every minute for an attempt that something
/// else settled, such as an App's confirmation. A recording that failed a
/// check is left to the recovery sweep, and so is one whose sender never
/// finishes.
#[rpc::cron("* * * * *")]
#[rpc::job]
pub(crate) async fn line_up_recordings(cx: &rpc::JobCx) -> rpc::Result<()> {
	let db = &cx.db().system("line up recordings");
	let in_line = JobRow::query()
		.filter(|row| {
			row.name.eq(CheckRecording::NAME)
				& (row.state.eq(JobState::Pending) | row.state.eq(JobState::Running))
		})
		.all(db)
		.await?;
	let free = RECORDINGS_IN_LINE.saturating_sub(in_line.len());
	if free == 0 {
		return Ok(());
	}
	let in_line: HashSet<_> = in_line.into_iter().filter_map(|row| row.key).collect();
	// Oldest first, so every one in line can be ahead of the next.
	let waiting = Statement::new(
		format!(
			"SELECT j.{} FROM evidence_verification_jobs j JOIN attempts a ON a.id = j.attempt_id
			 WHERE j.status = 'queued' AND j.attempt_count = 0 AND a.status = 'verifying'
			 ORDER BY j.created_at, j.id LIMIT {}",
			EvidenceVerificationJobRow::COLUMNS.join(", j."),
			RECORDINGS_IN_LINE + in_line.len()
		),
		Vec::new(),
	)
	.reads::<EvidenceVerificationJobRow>()
	.reads::<Attempt>()
	.fetch(db)
	.await?
	.into_iter()
	.map(EvidenceVerificationJobRow::from_values)
	.collect::<Result<Vec<_>, _>>()
	.map_err(DbError::from)?;
	let waiting = waiting
		.into_iter()
		.map(|row| (format!("check-recording:{}", row.id), row))
		.filter(|(key, _)| !in_line.contains(key))
		.take(free);
	for (key, row) in waiting {
		cx.enqueue(CheckRecording { job_id: row.id })
			.priority(RECORDING_PRIORITY)
			.key(key)
			.await?;
	}
	Ok(())
}

/// Enqueues `job`, unless one of its kind is already in one of these `states`.
///
/// Work on a clock that can wait for somebody else's server starts through
/// this. While that server hangs, its ticks would pile up, and a worker that
/// finds nothing else among the 32 jobs it looks at would do no other work.
async fn enqueue_unless<J: Job>(cx: &rpc::JobCx, job: J, states: &[JobState]) -> rpc::Result<()> {
	let found = JobRow::query()
		.filter(|row| row.name.eq(J::NAME) & row.state.in_list(states.iter().copied()))
		.exists(&cx.db().system("look for a job of the same kind"))
		.await?;
	if !found {
		cx.enqueue(job).await?;
	}
	Ok(())
}

/// Starts the recovery sweep, unless the last one still waits or runs.
#[rpc::cron("*/5 * * * *")]
#[rpc::job]
pub(crate) async fn start_recheck(cx: &rpc::JobCx) -> rpc::Result<()> {
	enqueue_unless(
		cx,
		RecheckRecordings {},
		&[JobState::Pending, JobState::Running],
	)
	.await
}

/// The recovery sweep. It runs in line with the other recordings, so that no
/// more than [`RECORDINGS_AT_ONCE`] are ever checked together, and a slow check
/// holds up nothing else.
#[rpc::job(queue = "recordings", retries = 0)]
pub(crate) async fn recheck_recordings(cx: &rpc::JobCx) -> rpc::Result<()> {
	if let Some(backend) = cx.state::<BackendHandle>() {
		run_evidence_verification_sweep(cx.db(), backend).await?;
	}
	Ok(())
}

/// Checks one recording. The row keeps the tries, so a failure is left to the
/// recovery sweep.
#[rpc::job(queue = "recordings", retries = 0)]
pub(crate) async fn check_recording(
	cx: &rpc::JobCx,
	job_id: Id<EvidenceVerificationJobRow>,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	let checked = check_queued_recording(cx.db(), backend, job_id).await;
	cx.enqueue(LineUpRecordings {}).await?;
	checked?;
	Ok(())
}

/// Checks a recording that is still waiting. Returns whether it was decided.
///
/// # Errors
///
/// When the database fails. The recording then waits for the next sweep.
pub async fn check_queued_recording(
	db: &Db,
	backend: &BackendHandle,
	job_id: Id<EvidenceVerificationJobRow>,
) -> Result<bool, DbError> {
	let db = &db.system("verily evidence verification");
	let job = EvidenceVerificationJobRow::query()
		.filter(|r| r.id.eq(job_id) & r.status.eq("queued"))
		.first(db)
		.await?;
	match job {
		Some(job) => check_recording_once(db, backend, job).await,
		None => Ok(false),
	}
}

/// Claims a job just before its assessment. The incremented count fences both
/// success and failure writes if a slow worker outlives its lease.
async fn check_recording_once(
	db: &Db,
	backend: &BackendHandle,
	mut job: EvidenceVerificationJobRow,
) -> Result<bool, DbError> {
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
		return Ok(false);
	}
	job.attempt_count += 1;
	let checked = tokio::time::timeout(CHECK_LIMIT, verify_claim(db, backend, &job));
	let error = match checked.await {
		Ok(Ok(completed)) => {
			settle_if_unchecked(db, backend, job.attempt_id).await?;
			return Ok(completed);
		}
		Ok(Err(error)) => error,
		Err(_) => VerificationError::Unanswered("verification_timed_out"),
	};
	let (code, cause, again) = match error {
		VerificationError::Invalid(code) => (code, None, false),
		VerificationError::Unanswered(code) => (code, None, true),
		VerificationError::Database(error) => ("verification_failed", Some(error), true),
		VerificationError::Settlement(error) => (
			"settlement_failed",
			Some(DbError::Query(Box::new(error))),
			true,
		),
	};
	let status = if again && job.attempt_count < MAX_VERIFICATION_ATTEMPTS {
		"queued"
	} else {
		"failed"
	};
	tracing::warn!(job_id = %job.id, attempt = job.attempt_count, code, "Evidence verification failed");
	finish_claim(db, &job, status, Some(code)).await?;
	if status == "failed" {
		settle_if_unchecked(db, backend, job.attempt_id).await?;
	}
	cause.map_or(Ok(false), Err)
}

/// Settles attempts that wait for a check although none is left to answer,
/// such as after a server stopped during its last try.
async fn settle_unchecked(db: &Db, backend: &BackendHandle) -> Result<(), DbError> {
	let stranded = Attempt::query()
		.filter(|row| row.status.eq("verifying"))
		.order_by(|row| row.updated_at.asc())
		.limit(100)
		.all(db)
		.await?;
	for attempt in stranded {
		settle_if_unchecked(db, backend, attempt.id).await?;
	}
	Ok(())
}

/// Settles an attempt that waits for a check, once none of its checks is left
/// to answer. Without a decision, a person looks at the proof.
async fn settle_if_unchecked(
	db: &Db,
	backend: &BackendHandle,
	id: Id<Attempt>,
) -> Result<(), DbError> {
	let settled = db
		.transaction(async |tx| {
			let Some(mut attempt) = Attempt::find(tx, id).await? else {
				return Ok(());
			};
			let checking = EvidenceVerificationJobRow::query()
				.filter(|r| r.attempt_id.eq(id) & (r.status.eq("queued") | r.status.eq("running")))
				.exists(tx)
				.await?;
			if attempt.status != "verifying" || checking {
				return Ok(());
			}
			crate::serve::settle(tx, &backend.0, &mut attempt)
				.await
				.map(drop)
				.map_err(|error| DbError::Query(Box::new(error)))
		})
		.await;
	if let Err(error) = settled {
		tracing::warn!(%error, attempt = %id, "An attempt with no check left was not settled");
		// Behind the others, because a safety hold can last.
		let moved = Attempt::update()
			.filter(|row| row.id.eq(id))
			.set(|row| row.updated_at, Utc::now())
			.run(db)
			.await;
		if let Err(error) = moved {
			tracing::warn!(%error, attempt = %id, "An attempt keeps its place in the sweep");
		}
	}
	Ok(())
}

#[derive(Debug, thiserror::Error)]
enum VerificationError {
	#[error("{0}")]
	Invalid(&'static str),
	#[error(transparent)]
	Database(#[from] DbError),
	#[error(transparent)]
	Settlement(#[from] rpc::Error),
	/// The check gave no usable answer, and a try is left.
	#[error("{0}")]
	Unanswered(&'static str),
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
	let budget = AttemptBudget::new(
		db.clone(),
		backend.0.verification.config().cost_policy.clone(),
		job.attempt_id,
		format!("{}:{}", job.id, job.attempt_count),
	);
	let Assessment {
		decision,
		votes,
		measured,
		unanswered,
	} = assess_evidence(budget, backend, &evidence, requirement, bound_spoken).await;
	if let Some(code) = unanswered
		&& job.attempt_count < MAX_VERIFICATION_ATTEMPTS
	{
		return Err(VerificationError::Unanswered(code));
	}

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
		if let Some(measured) = &measured {
			// Only this column. The phone may be adding its signature right now.
			Evidence::update()
				.filter(|row| row.id.eq(evidence.id))
				.set(
					|row| row.measurement,
					crate::serve::stored_measurement(measured),
				)
				.run(tx)
				.await?;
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

/// What the server made of one proof, before anything is written.
struct Assessment {
	decision: NewEvidenceDecision,
	votes: Vec<NewEvidenceVerificationVoteRow>,
	measured: Option<ProofMeasurement>,
	/// Why the verification service has to be asked again. The decision holds
	/// only when no try is left.
	unanswered: Option<&'static str>,
}

async fn assess_evidence(
	budget: AttemptBudget,
	backend: &BackendHandle,
	evidence: &Evidence,
	requirement: ActionRequirementView,
	bound_spoken: Option<SpokenChallengeRow>,
) -> Assessment {
	let unavailable = || Assessment {
		decision: NewEvidenceDecision {
			evidence_id: evidence.id,
			status: "manual_review".to_owned(),
			verifier_type: "manual-review-fallback".to_owned(),
			reason_code: "media_unavailable".to_owned(),
			summary: "A person will check this proof.".to_owned(),
			reviewed_by: None,
		},
		votes: Vec::new(),
		measured: None,
		unanswered: None,
	};
	let Some((storage_path, version_id)) = crate::serve::media_pin(evidence, requirement.kind)
	else {
		return unavailable();
	};
	if requirement.spoken_challenge_required && bound_spoken.is_none() {
		return unavailable();
	}
	let Ok(slot) = REPLAY_SLOT.acquire().await else {
		return unavailable();
	};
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
	// The replay judges exactly the sealed bytes. What the phone reported is
	// never an input.
	let replayed = if let Some(check) = requirement.local_check.clone() {
		let allowed = (
			positive_seconds(requirement.min_duration_seconds),
			positive_seconds(requirement.max_duration_seconds),
		);
		Some(replay_local_check(backend, check, allowed, bytes, mime_type, slot).await)
	} else {
		drop(bytes);
		drop(slot);
		None
	};
	if let Some(replayed) = &replayed
		&& !asks_for_more(&requirement)
	{
		return Assessment {
			decision: replayed.decision(evidence.id),
			votes: vec![replayed.vote(evidence.id)],
			measured: replayed.measured(),
			unanswered: None,
		};
	}

	let mut assessment = assess_with_models(
		budget,
		backend,
		evidence,
		requirement,
		bound_spoken,
		(storage_path, version_id),
		replayed.as_ref().and_then(Replayed::seconds),
	)
	.await;
	if let Some(replayed) = replayed {
		assessment.votes.insert(0, replayed.vote(evidence.id));
		assessment.decision = replayed.weigh(assessment.decision);
		assessment.measured = replayed.measured();
	}
	assessment
}

/// Whether the rule needs more than its local check: a spoken word, which the
/// models here cannot hear, or something the creator described.
fn asks_for_more(requirement: &ActionRequirementView) -> bool {
	requirement.spoken_challenge_required
		|| requirement
			.verification_prompt
			.as_deref()
			.is_some_and(|prompt| !prompt.trim().is_empty())
}

async fn replay_local_check(
	backend: &BackendHandle,
	check: ActionLocalCheck,
	allowed: (Option<u32>, Option<u32>),
	bytes: Vec<u8>,
	mime_type: String,
	slot: SemaphorePermit<'static>,
) -> Replayed {
	let started = Instant::now();
	let kind = mime_type.clone();
	let copy = tokio::task::spawn_blocking(move || TempMediaFile::write(&bytes, &kind, slot))
		.await
		.ok()
		.and_then(Result::ok);
	let replay = match &copy {
		Some(copy) => {
			backend
				.0
				.local_check_replayer
				.replay(&check, copy.path(), &mime_type)
				.await
		}
		None => LocalCheckReplay::Unavailable(Unavailable::Evidence),
	};
	if let LocalCheckReplay::Unavailable(reason) = &replay {
		tracing::warn!(code = reason.code(), "A local check could not be replayed");
	}
	Replayed {
		check,
		allowed,
		replay,
		took: started.elapsed(),
	}
}

/// Asks the models the rule's policy names, or leaves the proof to a person
/// when none may run.
async fn assess_with_models(
	mut budget: AttemptBudget,
	backend: &BackendHandle,
	evidence: &Evidence,
	requirement: ActionRequirementView,
	bound_spoken: Option<SpokenChallengeRow>,
	(storage_path, version_id): (&str, &str),
	duration_seconds: Option<u32>,
) -> Assessment {
	let issued_url = backend
		.0
		.evidence_store
		.presign_get_version(storage_path, version_id, Utc::now(), 180)
		.ok()
		.and_then(|presigned| IssuedMediaUrl::issue(&presigned.url, version_id));

	let verification = backend.0.verification.clone();
	let timeout = verification.config().timeout;
	// A rule that adds only a spoken word to its local check has no words of
	// its creator's. The models get the server's, so that they know what the
	// recording is meant to show.
	let verification_prompt = requirement
		.verification_prompt
		.filter(|prompt| !prompt.trim().is_empty())
		.or_else(|| {
			requirement
				.local_check
				.as_ref()
				.map(local_check::verification_prompt)
		});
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
	let sha256 = evidence.sha256_digest.clone().unwrap_or_default();
	let byte_length = evidence
		.byte_length
		.and_then(|length| u64::try_from(length).ok())
		.unwrap_or_default();
	let submitted_at = evidence.submitted_at;

	let outcome = tokio::task::spawn_blocking(move || {
		let proof = MediaProof {
			verification_prompt: verification_prompt.as_deref(),
			policy,
			kind,
			mime_type: &mime_type,
			duration_seconds,
			min_duration_seconds,
			max_duration_seconds,
			minimum_confidence,
			spoken_word: spoken_word.as_deref(),
			media: issued_url.as_ref(),
		};
		let stored = StoredMedia {
			sha256: &sha256,
			byte_length,
			submitted_at,
		};
		let mut provider = ReqwestOpenRouterProvider::new(timeout);
		verification.assess_stored_media_with(&proof, &stored, &mut provider, &mut budget)
	})
	.await
	.unwrap_or_else(|_| Outcome::Unreadable {
		code: "worker_join_failed".to_owned(),
	});

	match outcome {
		Outcome::Decided(modelled) => stored_assessment(evidence.id, modelled, None),
		Outcome::Unanswered { code, assessment } => {
			stored_assessment(evidence.id, assessment, Some(code))
		}
		Outcome::Unreadable { code } => Assessment {
			decision: NewEvidenceDecision {
				evidence_id: evidence.id,
				status: "manual_review".to_owned(),
				verifier_type: "manual-review-fallback".to_owned(),
				reason_code: code,
				summary: "A person will check this proof.".to_owned(),
				reviewed_by: None,
			},
			votes: Vec::new(),
			measured: None,
			unanswered: None,
		},
	}
}

/// What the models said, as it is stored.
fn stored_assessment(
	evidence: Id<Evidence>,
	modelled: verily_verification::openrouter::Assessment,
	unanswered: Option<&'static str>,
) -> Assessment {
	let status = match modelled.decision.status {
		EvidenceDecisionStatus::Accepted => "accepted",
		EvidenceDecisionStatus::Rejected => "rejected",
		EvidenceDecisionStatus::ManualReview => "manual_review",
	};
	Assessment {
		decision: NewEvidenceDecision {
			evidence_id: evidence,
			status: status.to_owned(),
			verifier_type: modelled.decision.verifier_type.to_owned(),
			reason_code: modelled.decision.reason_code.to_owned(),
			summary: modelled.decision.summary.to_owned(),
			reviewed_by: None,
		},
		votes: modelled
			.votes
			.into_iter()
			.map(|checked| model_vote(evidence, checked))
			.collect(),
		measured: None,
		unanswered,
	}
}

/// One model's vote as it is kept for audit. Its own words are never stored.
fn model_vote(evidence: Id<Evidence>, checked: CheckedVote) -> NewEvidenceVerificationVoteRow {
	let vote = checked.vote;
	let verdict = match vote.verdict {
		Verdict::Fulfilled => "fulfilled",
		Verdict::NotFulfilled => "not_fulfilled",
		Verdict::Uncertain => "uncertain",
		Verdict::Failed => "failed",
	};
	let spoken_challenge = vote.spoken.map(|word| match word {
		SpokenVerdict::Heard => "heard",
		SpokenVerdict::NotHeard => "not_heard",
		SpokenVerdict::Abstained => "abstained",
		SpokenVerdict::Unclear => "unclear",
	});
	NewEvidenceVerificationVoteRow {
		evidence_id: evidence,
		model_id: vote.model_id,
		verdict: verdict.to_owned(),
		confidence: vote.confidence,
		prompt_injection_detected: vote.error_code.as_deref() == Some(PROMPT_INJECTION),
		latency_ms: i64::try_from(checked.latency.as_millis()).unwrap_or(i64::MAX),
		error_code: vote.error_code,
		resolved_model_id: vote.resolved_model_id,
		provider_name: checked.provider_name,
		response_id: checked.response_id,
		spoken_challenge: spoken_challenge.map(str::to_owned),
		input_tokens: checked.input_tokens.map(i64::from),
		output_tokens: checked.output_tokens.map(i64::from),
		cost_credits: checked.cost_credits,
	}
}

fn positive_seconds(value: Option<i64>) -> Option<u32> {
	u32::try_from(value.unwrap_or(0))
		.ok()
		.filter(|seconds| *seconds > 0)
}

/// The queue payouts are sent on, apart from Verily's other work.
const PAYOUTS: &str = "payouts";
/// Passes over the due payouts at once. The second one takes over while the
/// first still waits for Solana.
const PAYOUT_PASSES: usize = 2;
/// Payouts one pass sends at once.
const PAYOUTS_AT_ONCE: usize = 4;
/// How long a pass starts new payouts. The next pass begins every minute.
const PAYOUT_PASS: StdDuration = StdDuration::from_secs(45);
/// After this many failed tries, a payout needs someone to look at it.
const PAYOUT_TRIES_EXPECTED: i64 = 5;

/// Sends every payout that is due: new ones, and those whose last try failed
/// or was lost. Returns how many it tried.
///
/// Claiming a payout sets when it is due next, so passes on several servers
/// share the work.
pub async fn run_payout_recovery_sweep(db: &Db, backend: &BackendHandle) -> Result<usize, DbError> {
	if !backend.0.rewards.chain_ready() {
		return Ok(0);
	}
	let db = &db.system("verily payout recovery sweep");
	let started = Instant::now();
	let mut seen = HashSet::new();
	let mut first_error = None;
	while started.elapsed() < PAYOUT_PASS {
		let mut due = due_payouts(db).await?;
		due.retain(|id| seen.insert(*id));
		if due.is_empty() {
			break;
		}
		let mut sending = JoinSet::new();
		let mut due = due.into_iter();
		loop {
			while sending.len() < PAYOUTS_AT_ONCE
				&& started.elapsed() < PAYOUT_PASS
				&& let Some(id) = due.next()
			{
				let (db, backend) = (db.clone(), backend.clone());
				sending.spawn(async move { send_payout(&db, &backend, id).await });
			}
			match sending.join_next().await {
				None => break,
				Some(Ok(Ok(()))) => {}
				Some(Ok(Err(error))) => {
					first_error.get_or_insert(error);
				}
				Some(Err(panicked)) => {
					first_error.get_or_insert(DbError::Query(Box::new(panicked)));
				}
			}
		}
	}
	first_error.map_or(Ok(seen.len()), Err)
}

/// The next payouts that are due and that nothing holds, the longest due
/// first. While it isn't known whether an earlier release paid one, it is due
/// whatever holds it, and also after its time to be paid. Releasing one checks
/// all of this again under its lock, and also who accepted its proof.
async fn due_payouts(db: &Db) -> Result<Vec<Uuid>, DbError> {
	let accounts = crate::serve::accounts_table(db.dialect());
	let bind = match db.dialect() {
		Dialect::Postgres => "$",
		Dialect::Sqlite => "?",
	};
	let rows = db
		.fetch(Statement {
			sql: format!(
				"SELECT p.id FROM reward_payouts p
			 JOIN reward_pools pool ON pool.id = p.pool_id
			 WHERE (p.release_due_at IS NULL OR p.release_due_at <= {bind}1)
			   AND ((p.sent_signature IS NOT NULL AND p.status <> 'released')
			   OR (p.status IN ('reserved', 'releasing', 'failed', 'awaitingWallet', 'heldForReview')
			   AND pool.status IN ('funded', 'ended')
			   AND p.payable_until > {bind}1 AND pool.refund_after > {bind}1
			   AND NOT (p.status = 'failed' AND COALESCE(p.last_error_code, '') = 'escrow_closed')
			   AND (p.recipient_wallet IS NOT NULL OR EXISTS (
			       SELECT 1 FROM payout_wallets w WHERE w.account_id = p.account_id))
			   AND (p.status <> 'heldForReview' OR EXISTS (SELECT 1 FROM reviewers r
			                   JOIN {accounts} a ON a.id = r.account_id
			                   WHERE r.account_id = p.person_accepted_by
			                     AND r.account_id <> p.account_id
			                     AND a.disabled_at IS NULL
			                     AND NOT EXISTS (SELECT 1 FROM account_closures c WHERE c.account_id = a.id)
			                     AND p.person_accepted_at <= {bind}1
			                     AND r.granted_at <= p.person_accepted_at))))
			 ORDER BY COALESCE(p.release_due_at, p.created_at), p.id LIMIT 25"
			),
			args: vec![Value::Timestamp(Utc::now())],
		})
		.await?;
	rows.into_iter()
		.map(|row| match row.into_iter().next() {
			Some(id) => Ok(Uuid::from_value(id)?),
			None => Err(leptoskit_db::DecodeError::custom("expected a payout id").into()),
		})
		.collect()
}

/// Tries one payout and logs how that went. A try that broke off waits behind
/// the others, so it can't hold them up.
async fn send_payout(db: &Db, backend: &BackendHandle, id: Uuid) -> Result<(), DbError> {
	let error = match verily_rewards::release_due_payout(
		db,
		&backend.0.rewards,
		&crate::serve::moderation::StaffDecisions,
		id,
	)
	.await
	{
		Ok(report) => {
			log_release(&report);
			return Ok(());
		}
		Err(RewardsError::Conflict("payoutKept")) => {
			tracing::info!(%id, "a payout waits because staff hold it, or its review no longer counts");
			return Ok(());
		}
		// Another server was faster, or rewards were switched off meanwhile.
		Err(
			RewardsError::Conflict("payoutInFlight" | "payoutNotDue" | "payoutClosed")
			| RewardsError::Contended
			| RewardsError::Unavailable,
		) => return Ok(()),
		Err(error) => error,
	};
	tracing::error!(?error, %id, "a payout could not be tried");
	verily_rewards::postpone_payout(db, id)
		.await
		.map_err(|error| DbError::Query(format!("a payout was not postponed: {error:?}").into()))
}

fn log_release(report: &ReleaseReport) {
	let (id, tries) = (report.payout.id, report.tries);
	match &report.outcome {
		ReleaseOutcome::Released { .. } | ReleaseOutcome::AlreadyReleased => {
			tracing::info!(%id, tries, "a payout was released");
		}
		// It waits for a wallet or a reviewer.
		_ if matches!(
			report.payout.status,
			RewardPayoutStatus::AwaitingWallet | RewardPayoutStatus::HeldForReview
		) => {}
		ReleaseOutcome::Failed { code, retryable } => {
			if *retryable && tries <= PAYOUT_TRIES_EXPECTED {
				tracing::warn!(%id, tries, ?code, "a payout was not released yet");
			} else {
				tracing::error!(%id, tries, ?code, "a payout needs attention");
			}
		}
	}
}

/// Starts a pass over the due payouts every minute, unless one still waits
/// behind the [`PAYOUT_PASSES`] that run.
#[rpc::cron("* * * * *")]
#[rpc::job]
pub(crate) async fn start_payouts(cx: &rpc::JobCx) -> rpc::Result<()> {
	enqueue_unless(cx, SendPayouts {}, &[JobState::Pending]).await
}

/// One pass over the due payouts.
#[rpc::job(queue = "payouts", retries = 0)]
pub(crate) async fn send_payouts(cx: &rpc::JobCx) -> rpc::Result<()> {
	if let Some(backend) = cx.state::<BackendHandle>() {
		run_payout_recovery_sweep(cx.db(), backend).await?;
	}
	Ok(())
}

/// Looks at the chain for what creators did with their escrows on their own, so
/// nobody works for a reward that is over and no draft waits for its creator's
/// app.
///
/// A chain that doesn't answer isn't a failure of the job. The next run goes on
/// where this one stopped.
pub async fn run_escrow_watch_sweep(db: &Db, backend: &BackendHandle) -> rpc::Result<()> {
	let db = &db.system("verily escrow watch");
	match verily_rewards::store::watch_escrows(db, &backend.0.rewards).await {
		Ok(_) => Ok(()),
		Err(RewardsError::Unavailable) => {
			tracing::warn!("the chain didn't answer, so reward escrows wait for the next look");
			Ok(())
		}
		Err(error) => Err(verily_rewards::ops::into_rpc(error)),
	}
}

/// Refreshes due Apple App Attest receipts, so a phone nobody has used for a
/// while keeps a receipt Apple still accepts. Only receipts that verify are
/// stored.
#[tracing::instrument(skip_all, err)]
pub async fn run_app_attest_receipt_refresh_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, leptoskit_db::DbError> {
	let db = &db.system("verily app attest receipt refresh");
	if backend.0.app_attest.is_none() || backend.0.apple_device_client.is_none() {
		return Ok(0);
	}
	let now = Utc::now();
	let keys = AppAttestKeyRow::query()
		.filter(|r| {
			r.revoked_at.is_null()
				& r.receipt_b64.is_not_null()
				& (r.receipt_refresh_after.is_null() | r.receipt_refresh_after.lte(now))
				& (r.receipt_expires_at.is_null() | r.receipt_expires_at.gt(now))
		})
		.order_by(|r| r.receipt_refresh_after.asc())
		.limit(50)
		.all(db)
		.await?;
	let mut refreshed = 0usize;
	for mut key in keys {
		let fresh = crate::serve::refresh_due_receipt(db, &backend.0, &mut key).await?;
		refreshed += usize::from(fresh);
	}
	Ok(refreshed)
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

// The leased job asks for a retry. Error codes never include key material.
fn job_webhook_keys(
	master: &WebhookMaster,
	app: &VerilyAppRow,
) -> Result<WebhookKeys, &'static str> {
	master.keys(app).inspect_err(|code| {
		tracing::error!(app_id = %app.id, code, "Webhook signing unavailable");
	})
}

/// What a pull check asks the App. All seven fields are always there.
fn pull_question(
	row: &VerilyAppPullCheckRow,
	attempt: &Attempt,
	action: &ActionRow,
	link: &VerilyAppLinkRow,
	reference: Option<&str>,
) -> serde_json::Value {
	serde_json::json!({
		"id": webhook_event_id(row.id.uuid()),
		"type": "attempt.verify",
		"attempt": attempt.id.to_string(),
		"action": action.action_key,
		"subject": crate::events::subject(link),
		"reference": reference,
		"requestedAt": crate::events::timestamp(row.created_at),
	})
}

/// What came of one call about a pull check. Of the answer's body only the
/// verdict is left.
#[derive(Default)]
struct Heard {
	code: Option<u16>,
	failure: Option<&'static str>,
	verdict: Option<PullCheckVerdict>,
}

impl Heard {
	fn from(response: Result<(u16, Vec<u8>), &'static str>) -> Self {
		match response {
			Ok((code, body)) => {
				let verdict = parse_pull_check_verdict(&body).filter(|_| code == 200);
				Self {
					code: Some(code),
					failure: (code == 200 && verdict.is_none()).then_some("invalid_answer"),
					verdict,
				}
			}
			Err(error) => Self::silent(error),
		}
	}

	fn silent(error: &str) -> Self {
		Self {
			failure: Some(crate::events::failure(error)),
			..Self::default()
		}
	}

	/// An answer that came after its check was given up, so it doesn't count.
	fn too_late() -> Self {
		Self {
			code: Some(200),
			failure: Some("withheld"),
			verdict: None,
		}
	}

	/// Keeps it on the check, for the App's page, as call number `calls`. That's
	/// for a call without a verdict. [`finish_pull`] keeps a verdict.
	///
	/// A check can be given up while a call is on its way. Then this is still what
	/// came of the last one. A call can also end after the next one, and then
	/// nothing changes.
	async fn record(
		&self,
		db: &impl Connection,
		check_id: Id<VerilyAppPullCheckRow>,
		calls: i64,
	) -> Result<(), DbError> {
		VerilyAppPullCheckRow::update()
			.filter(|r| r.id.eq(check_id) & r.attempts.eq(0) & r.calls.lt(calls))
			.set(|r| r.calls, calls)
			.set(|r| r.last_status_code, self.code.map(i64::from))
			.set(|r| r.failure, self.failure.map(str::to_owned))
			.run(db)
			.await?;
		Ok(())
	}
}

/// How often Verily asks an App about one proof before it gives up. [`ask_partner`]
/// has one retry less.
pub(crate) const PULL_CALLS: i64 = 12;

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
	let keys = |app: &VerilyAppRow| job_webhook_keys(&backend.0.webhook_master, app);
	let post = async |url: &str, keys: &WebhookKeys, id: Uuid, body: &[u8]| {
		post_pull_check(url, keys, Some(id), body).await
	};
	let calls = i64::from(cx.attempt());
	ask_app(
		cx.db(),
		backend,
		check_id,
		reference.as_deref(),
		calls,
		keys,
		&post,
	)
	.await
}

/// Makes call number `calls` about a pull check, records on it what came of
/// that, and settles what it can. `keys` signs for the App and `post` calls it.
/// `db` bypasses policies, as a job's does.
///
/// # Errors
///
/// Returns a temporary failure while the check has calls left, so the job that
/// runs this waits and tries again.
pub async fn ask_app<K: Send + Sync>(
	db: &Db,
	backend: &BackendHandle,
	check_id: Id<VerilyAppPullCheckRow>,
	reference: Option<&str>,
	calls: i64,
	keys: impl Fn(&VerilyAppRow) -> Result<K, &'static str>,
	post: &impl AsyncFn(&str, &K, Uuid, &[u8]) -> Result<(u16, Vec<u8>), &'static str>,
) -> rpc::Result<()> {
	let Some(row) = VerilyAppPullCheckRow::query()
		.filter(|r| r.id.eq(check_id) & r.status.eq("pending") & r.attempts.eq(0))
		.first(db)
		.await?
	else {
		return Ok(());
	};
	let response = match external::pull_target(db, &row).await {
		Ok((attempt, app, link)) if row.created_at + PULL_LIFETIME > Utc::now() => {
			let keys = match keys(&app) {
				Ok(keys) => keys,
				Err(code) => {
					Heard::silent(code).record(db, row.id, calls).await?;
					return Err(rpc::Error::retry("webhooksUnavailable"));
				}
			};
			let action = ActionRow::get(db, attempt.action_id).await?;
			let payload = pull_question(&row, &attempt, &action, &link, reference);
			let url = app
				.webhook_url
				.as_deref()
				.ok_or_else(|| rpc::Error::invalid("missingWebhook"))?;
			let body = payload.to_string();
			let heard = Heard::from(post(url, &keys, row.id.uuid(), body.as_bytes()).await);
			if heard.verdict.is_none() {
				heard.record(db, row.id, calls).await?;
				if calls < PULL_CALLS && row.created_at + PULL_LIFETIME > Utc::now() {
					return Err(rpc::Error::retry("appUnreachable"));
				}
			}
			Some((link, app, heard.verdict))
		}
		Err(error) if error.status() >= 500 || error.is_contended() => return Err(error),
		_ => None,
	};
	finish_pull(db, backend, &row, calls, response).await
}

/// Whether nothing came of a call about this check, good or bad. One that ends
/// like that is `withheld`, as the App has nothing to fix.
pub(crate) fn never_asked(row: &VerilyAppPullCheckRow) -> bool {
	row.attempts == 0 && row.failure.is_none() && row.last_status_code.is_none()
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
	let called = response.is_some();
	let verdict = response.as_ref().and_then(|(_, _, verdict)| *verdict);
	// What the App said, when that settles the check.
	let mut answer = None;
	match external::pull_target(&tx, row).await {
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
						answer = Some("accepted");
						decision = Some((attempt, AppDecision::Accepted));
					}
					Some(PullCheckVerdict::Rejected) => {
						status = "rejected";
						answer = Some("rejected");
						decision = Some((attempt, AppDecision::Rejected));
					}
					Some(PullCheckVerdict::Pending) => {
						status = "pending";
						answer = Some("pending");
					}
					// Every call failed, and they can't ask again.
					None if external::is_over(&tx, &attempt).await? => {
						status = "rejected";
						decision = Some((attempt, AppDecision::Expired));
					}
					None => {}
				}
			}
		}
		Err(error) if error.status() >= 500 || error.is_contended() => return Err(error),
		Err(_) => {}
	}
	// `row` can be from before a call that has ended by now.
	let now = VerilyAppPullCheckRow::query()
		.filter(|r| r.id.eq(row.id))
		.first(&tx)
		.await?;
	let update = VerilyAppPullCheckRow::update()
		.filter(|r| {
			r.id.eq(row.id)
				& r.status.eq("pending")
				& r.attempts.eq(row.attempts)
				& r.app_id.eq(row.app_id)
				& r.attempt_id.eq(row.attempt_id)
				& r.requirement_id.eq(row.requirement_id.clone())
		})
		.set(|r| r.attempts, if called { calls } else { row.attempts })
		.set(|r| r.status, status);
	// A verdict is kept together with what it led to. Otherwise the App's page
	// could say "yes" about a check that is still open or went another way.
	let withheld = || Some("withheld".to_owned());
	let update = if verdict.is_some() {
		update
			.set(|r| r.calls, now.map_or(calls, |now| now.calls.max(calls)))
			.set(|r| r.last_status_code, Some(200_i64))
			.set(|r| r.failure, withheld().filter(|_| answer.is_none()))
			.set(|r| r.answer, answer.map(str::to_owned))
	} else if !called && now.as_ref().is_some_and(never_asked) {
		update.set(|r| r.failure, withheld())
	} else {
		update
	};
	let changed = update.run(&tx).await?;
	if changed == 0 && verdict.is_some() {
		Heard::too_late().record(&tx, row.id, calls).await?;
	}
	if changed == 1
		&& let Some((mut attempt, outcome)) = decision
	{
		crate::serve::lock_attempt_and_action(&tx, &attempt).await?;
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
	if changed == 1 && status == "failed" {
		email_about_no_answer(&tx, row).await?;
	}
	tx.commit().await?;
	Ok(())
}

/// Lets somebody who left know that their App can't be asked any more. The attempt
/// can go on without a result, so nothing else tells them.
async fn email_about_no_answer(tx: &Tx, row: &VerilyAppPullCheckRow) -> rpc::Result<()> {
	if row.created_at + result_mail::STILL_LOOKING > Utc::now() {
		return Ok(());
	}
	let waits = Attempt::query()
		.filter(|attempt| attempt.id.eq(row.attempt_id) & attempt.status.eq("collecting_evidence"))
		.first(tx)
		.await?;
	if let Some(attempt) = waits {
		result_mail::due(tx, attempt.participant_id).await?;
	}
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
			match external::pull_target(db, &row).await {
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

/// Deletes the stored photo, video or sound of proof that nobody needs any
/// more, and keeps its digest, decisions and audit records. Returns how many
/// were deleted.
///
/// # Errors
///
/// Returns the database's failure to list them. Bytes that could not be
/// deleted are tried again on the next pass.
pub async fn run_evidence_retention_sweep(
	db: &Db,
	backend: &BackendHandle,
) -> Result<usize, DbError> {
	run_evidence_retention_sweep_at(db, backend, Utc::now()).await
}

/// [`run_evidence_retention_sweep`] as of `now`.
///
/// # Errors
///
/// As for [`run_evidence_retention_sweep`].
pub async fn run_evidence_retention_sweep_at(
	db: &Db,
	backend: &BackendHandle,
	now: chrono::DateTime<Utc>,
) -> Result<usize, DbError> {
	let db = &db.system("verily evidence retention sweep");
	let cutoff = now - Duration::days(STANDARD_EVIDENCE_RETENTION_DAYS);
	let mut purged = 0;
	let mut tried = 0;
	let mut after = None;
	let started = std::time::Instant::now();
	// Page by page, because proof that is still needed stays in the list and
	// would otherwise hide everything newer.
	loop {
		let page = Evidence::query()
			.filter(|e| {
				let stored = e.submitted_at.lt(cutoff)
					& e.storage_path.is_not_null()
					& e.storage_version_id.is_not_null();
				match after {
					Some((at, id)) => {
						stored & (e.submitted_at.gt(at) | (e.submitted_at.eq(at) & e.id.gt(id)))
					}
					None => stored,
				}
			})
			.order_by(|e| e.submitted_at.asc())
			.order_by(|e| e.id.asc())
			.limit(RETENTION_PAGE)
			.all(db)
			.await?;
		let Some(last) = page.last() else {
			break;
		};
		after = Some((last.submitted_at, last.id));
		for mut evidence in page {
			if tried == PURGED_AT_ONCE || started.elapsed() > PURGE_TIME {
				return Ok(purged);
			}
			if !may_go(db, &mut evidence, now).await? {
				continue;
			}
			let (Some(path), Some(version)) =
				(&evidence.storage_path, &evidence.storage_version_id)
			else {
				continue;
			};
			tried += 1;
			match backend.0.evidence_store.delete_version(path, version).await {
				Ok(()) | Err(StorageError::NotFound) => {
					evidence.storage_path = None;
					evidence.storage_version_id = None;
					evidence.save(db).await?;
					purged += 1;
				}
				Err(error) => {
					tracing::warn!(%error, evidence_id = %evidence.id, "old proof was not deleted");
				}
			}
		}
	}
	Ok(purged)
}

/// Until when an open appeal keeps the proof it is about. The page that lists
/// appeals names this moment, so the sweep has to wait for the same one.
pub(crate) fn appealed_proof_until(appeal: &Appeal) -> chrono::DateTime<Utc> {
	appeal.created_at + Duration::days(LONGEST_EVIDENCE_RETENTION_DAYS)
}

/// How long refused proof outlasts the time to appeal. An appeal that is sent at
/// the last moment gets stored a little later, and nobody could accept it
/// without the proof.
const LAST_APPEALS_ARRIVE: Duration = Duration::hours(1);

/// Whether nobody has to see this proof any more, a week after it came in. An
/// unfinished attempt is asked for it again before this says yes.
async fn may_go(
	db: &Db,
	evidence: &mut Evidence,
	now: chrono::DateTime<Utc>,
) -> Result<bool, DbError> {
	if evidence.is_set_aside() {
		return Ok(true);
	}
	let longest = now - Duration::days(LONGEST_EVIDENCE_RETENTION_DAYS);
	// The appeal comes first. Deciding it changes both in one transaction, so
	// after a closed appeal this also sees what became of the attempt.
	let appeal = Appeal::query()
		.filter(|appeal| appeal.attempt_id.eq(evidence.attempt_id))
		.first(db)
		.await?;
	let attempt = Attempt::get(db, evidence.attempt_id).await?;
	match attempt.status.as_str() {
		"verifying" | "pending_review" => return Ok(false),
		"collecting_evidence" => {
			// The person may still finish it, even after the action has ended:
			// all of its proof may be here, and only the last request lost.
			if evidence.submitted_at >= longest {
				return Ok(false);
			}
			return set_aside(db, evidence, now).await;
		}
		_ => {}
	}
	// A large payout waits for a reviewer, who has to see the proof first.
	let payout = RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(evidence.attempt_id.uuid()))
		.first(db)
		.await?;
	if let Some(payout) = payout
		&& verily_rewards::store::waits_for_review(db, &payout, now).await?
	{
		return Ok(false);
	}
	// Nobody can accept an appeal without seeing the proof, so it stays until
	// nobody can appeal any more, however late the refusal came.
	Ok(match appeal {
		Some(appeal) => appeal.status != "open" || appealed_proof_until(&appeal) < now,
		None => {
			attempt.status != "rejected"
				|| crate::serve::appeal_ends(db, &attempt).await? + LAST_APPEALS_ARRIVE <= now
		}
	})
}

/// Lets the person send this proof again, before its file goes. Otherwise they
/// could finish the attempt, and nobody could decide it without the file.
///
/// The old proof keeps its digest and decisions under a key that no
/// requirement has. The word in the recording goes with it, so a new one is
/// issued. Answers `false`, and changes nothing, when the attempt was finished
/// in the meantime.
async fn set_aside(
	db: &Db,
	evidence: &mut Evidence,
	now: chrono::DateTime<Utc>,
) -> Result<bool, DbError> {
	let key = evidence.set_aside_key(now);
	let moved = db
		.transaction(async |tx| {
			crate::serve::lock_for_decision(tx, evidence).await?;
			let attempt = Attempt::get(tx, evidence.attempt_id).await?;
			if attempt.status != "collecting_evidence" {
				return Ok(false);
			}
			Evidence::update()
				.filter(|row| row.id.eq(evidence.id))
				.set(|row| row.requirement_key, key.clone())
				.run(tx)
				.await?;
			SpokenChallengeRow::update()
				.filter(|row| {
					row.attempt_id.eq(evidence.attempt_id)
						& row.requirement_id.eq(evidence.requirement_key.clone())
				})
				.set(|row| row.requirement_id, key.clone())
				.run(tx)
				.await?;
			Ok::<_, DbError>(true)
		})
		.await?;
	if moved {
		evidence.requirement_key = key;
	}
	Ok(moved)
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
	let started = std::time::Instant::now();
	for row in &expired {
		if started.elapsed() > PURGE_TIME {
			break;
		}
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

/// Expires the partner requests that ran out of time, and tells their Apps.
/// Returns how many ended.
///
/// # Errors
///
/// Returns an error when the due requests cannot be listed.
pub async fn run_request_expiry_sweep(db: &Db, backend: &BackendHandle) -> rpc::Result<usize> {
	crate::serve::verification_requests::run_expiry_sweep(db, &backend.0).await
}

/// Ends requests within a minute of their deadline, however busy the rest of
/// the maintenance is, because their Apps wait to hear it.
#[rpc::cron("* * * * *")]
#[rpc::job(retries = 0)]
pub(crate) async fn expire_requests(cx: &rpc::JobCx) -> rpc::Result<()> {
	if let Some(backend) = cx.state::<BackendHandle>() {
		run_request_expiry_sweep(cx.db(), backend).await?;
	}
	Ok(())
}

/// Recurring maintenance cron registered with `leptoskit_rpc::server::Jobs`.
#[rpc::cron("*/5 * * * *")]
#[rpc::job]
pub async fn verily_maintenance_cron(cx: &rpc::JobCx) -> rpc::Result<()> {
	let db = cx.db().clone();
	let _ = run_cleanup_sweeps(&db).await;
	if let Some(backend) = cx.state::<BackendHandle>() {
		let _ = run_pull_check_sweep(&db, backend).await;
		let _ = run_app_attest_receipt_refresh_sweep(&db, backend).await;
		let _ = run_evidence_retention_sweep(&db, backend).await;
		let _ = run_upload_cleanup_sweep(&db, backend, Utc::now()).await;
		if let Err(error) = crate::serve::settle_lost_rewards(&db, &backend.0).await {
			tracing::warn!(%error, "attempts without a reward left were not settled");
		}
	}
	Ok(())
}

/// Keeps to its own schedule, so slow maintenance never holds it up. A run that
/// takes too long stops before the next one starts.
#[rpc::cron("* * * * *")]
#[rpc::job(retries = 0, timeout = 50s)]
pub(crate) async fn watch_reward_escrows(cx: &rpc::JobCx) -> rpc::Result<()> {
	match cx.state::<BackendHandle>() {
		Some(backend) => run_escrow_watch_sweep(cx.db(), backend).await,
		None => Ok(()),
	}
}

/// Links `#[rpc::cron]` inventory registrations onto the host process.
pub fn link_jobs() {
	let _ = verily_maintenance_cron;
	let _ = watch_reward_escrows;
	let _ = line_up_recordings;
	let _ = start_recheck;
	let _ = recheck_recordings;
	let _ = start_payouts;
	let _ = send_payouts;
	let _ = expire_requests;
	let _ = appeal_mail::email_about_appeals;
	let _ = result_mail::queue_result_emails;
	let _ = result_mail::email_about_results;
	let _ = wallet_mail::start_wallet_reminders;
	let _ = wallet_mail::remind_to_link_wallet;
	let _ = crate::events::send_events;
}

/// Jobs one server runs at once, whichever queue they came from.
pub(crate) const WORKERS: usize = 16;

// An App that is slow to answer must never hold up verification or payouts.
const _: () = assert!(crate::events::CONCURRENCY <= WORKERS / 2);

/// Starts the `leptoskit_rpc::server::Jobs` worker with `BackendHandle` state
/// attached so every background cron and job can access verification & rewards.
#[must_use]
pub fn start_worker(db: Db, backend: BackendHandle) -> rpc::server::JobsHandle {
	link_jobs();
	rpc::server::Jobs::new(db)
		.workers(WORKERS)
		.queue(crate::events::QUEUE, crate::events::CONCURRENCY)
		.queue(RECORDINGS, RECORDINGS_AT_ONCE)
		.queue(PAYOUTS, PAYOUT_PASSES)
		.state(backend)
		.start()
}

#[cfg(test)]
mod tests {

	use super::*;
	use crate::schema::NewAppeal;
	use crate::schema::NewAttempt;
	use crate::schema::NewEvidence;
	use crate::schema::NewEvidenceDecision;
	use crate::schema::NewEvidenceVerificationJobRow;

	#[test]
	fn a_proof_too_large_for_the_hosts_tmp_is_not_copied_there() {
		static SLOT: Semaphore = Semaphore::const_new(1);
		let slot = SLOT.try_acquire().unwrap();
		let refused = TempMediaFile::write(&vec![0; MAX_REPLAY_BYTES + 1], "video/mp4", slot).err();
		assert_eq!(
			refused.map(|error| error.kind()),
			Some(std::io::ErrorKind::FileTooLarge)
		);

		// The refused proof gave its slot back. The copy keeps it until it's gone.
		let slot = SLOT.try_acquire().unwrap();
		let copy = TempMediaFile::write(b"clip", "video/mp4", slot).unwrap();
		let path = copy.path().to_owned();
		assert_eq!(std::fs::read(&path).unwrap(), b"clip");
		assert_eq!(SLOT.available_permits(), 0);
		drop(copy);
		assert!(!path.exists());
		assert_eq!(SLOT.available_permits(), 1);
	}

	#[tokio::test]
	async fn a_pull_question_has_the_seven_documented_fields_and_no_account() {
		let db = leptoskit_db::testing::sqlite()
			.await
			.system("pull question");
		let rewards = crate::rewards::mount_development().unwrap();
		crate::seed_development(&db, &rewards).await.unwrap();
		let action = ActionRow::query().first(&db).await.unwrap().unwrap();
		let now = "2026-10-12T08:31:00.5Z".parse().unwrap();
		let account = Id::from_uuid(Uuid::from_u128(3));
		let attempt = Attempt {
			id: Id::from_uuid(Uuid::from_u128(2)),
			action_id: action.id,
			participant_id: account,
			period_key: "once".into(),
			idempotency_key: "one".into(),
			status: "collecting_evidence".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: None,
			verified_at: None,
			started_at: now,
			updated_at: now,
		};
		let app_id = Id::from_uuid(Uuid::from_u128(4));
		let row = VerilyAppPullCheckRow {
			id: Id::from_uuid(Uuid::from_u128(1)),
			app_id,
			attempt_id: attempt.id,
			requirement_id: "situps".into(),
			status: "pending".into(),
			attempts: 0,
			calls: 0,
			last_status_code: None,
			failure: None,
			answer: None,
			created_at: now,
			updated_at: now,
		};
		let link = VerilyAppLinkRow {
			id: Id::from_uuid(Uuid::from_u128(5)),
			app_id,
			account_id: account,
			external_user_id: "member-1".into(),
			subject: Some("vls_AAAAAAAAAAAAAAAAAAAAAA".into()),
			created_at: now,
		};
		let question = pull_question(&row, &attempt, &action, &link, None);
		crate::openapi::check_call("attempt.verify", question.to_string().as_bytes());
		assert_eq!(
			question,
			serde_json::json!({
				"id": webhook_event_id(Uuid::from_u128(1)),
				"type": "attempt.verify",
				"attempt": attempt.id.to_string(),
				"action": action.action_key,
				"subject": "vls_AAAAAAAAAAAAAAAAAAAAAA",
				"reference": null,
				"requestedAt": "2026-10-12T08:31:00Z",
			})
		);
	}

	async fn seeded(
		why: &'static str,
	) -> (Db, BackendHandle, ActionRow, Id<leptoskit_auth::Account>) {
		let db = leptoskit_db::testing::sqlite().await.system(why);
		let rewards = crate::rewards::mount_development().unwrap();
		crate::seed_development(&db, &rewards).await.unwrap();
		let backend = BackendHandle::new(crate::serve::Backend::for_test(
			std::sync::Arc::new(rewards),
			std::sync::Arc::new(verily_verification::Verification::closed().unwrap()),
			None,
			None,
		));
		let email = leptoskit_db::Email::parse("ada@example.com").unwrap();
		let person = leptoskit_auth::ensure_verified_email_account(&db, &email)
			.await
			.unwrap();
		let action = ActionRow::query()
			.filter(|row| row.action_key.eq("seed-hyde-park-squats"))
			.one(&db)
			.await
			.unwrap();
		(db, backend, action, person)
	}

	async fn sent(
		db: &Db,
		action: &ActionRow,
		person: Id<leptoskit_auth::Account>,
		period: &str,
	) -> Attempt {
		NewAttempt {
			action_id: action.id,
			participant_id: person,
			period_key: period.into(),
			idempotency_key: period.into(),
			status: "verifying".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: None,
			verified_at: None,
		}
		.insert(db)
		.await
		.unwrap()
	}

	async fn queued(
		db: &Db,
		attempt: &Attempt,
		requirement: &str,
		tries: i64,
	) -> EvidenceVerificationJobRow {
		let evidence = NewEvidence {
			attempt_id: attempt.id,
			requirement_key: requirement.into(),
			kind: "video".into(),
			storage_path: None,
			storage_version_id: None,
			mime_type: None,
			sha256_digest: None,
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
		NewEvidenceVerificationJobRow {
			attempt_id: attempt.id,
			evidence_id: evidence.id,
			status: "queued".into(),
			attempt_count: tries,
			last_error_code: None,
		}
		.insert(db)
		.await
		.unwrap()
	}

	/// A stored photo for `requirement`, whose bytes are on this disk.
	async fn stored(
		db: &Db,
		backend: &BackendHandle,
		attempt: &Attempt,
		requirement: &str,
	) -> Id<Evidence> {
		let job = queued(db, attempt, requirement, 0).await;
		let verily_verification::storage::EvidenceStore::Local(local) = &*backend.0.evidence_store
		else {
			panic!("the test keeps proof on this disk");
		};
		let path = format!("action-evidence/{}/{requirement}.jpg", attempt.id);
		let (version, _) = local.put_bytes(&path, "image/jpeg", b"photo").unwrap();
		Evidence::update()
			.filter(|row| row.id.eq(job.evidence_id))
			.set(|row| row.storage_path, Some(path))
			.set(|row| row.storage_version_id, Some(version))
			.run(db)
			.await
			.unwrap();
		job.evidence_id
	}

	async fn is_stored(db: &Db, id: Id<Evidence>) -> bool {
		let evidence = Evidence::get(db, id).await.unwrap();
		assert_eq!(
			evidence.storage_path.is_some(),
			evidence.storage_version_id.is_some()
		);
		evidence.storage_path.is_some()
	}

	/// Proof that waits for a person may be old, and there may be a lot of it.
	#[tokio::test]
	async fn old_proof_that_is_still_needed_never_keeps_newer_proof() {
		let (db, backend, action, person) = seeded("evidence retention").await;
		let mut waiting = sent(&db, &action, person, "waiting").await;
		waiting.status = "pending_review".into();
		waiting.save(&db).await.unwrap();
		let mut kept = Vec::new();
		for index in 0..RETENTION_PAGE {
			kept.push(stored(&db, &backend, &waiting, &format!("kept-{index}")).await);
		}
		// Proof that never had a file, such as a check-in, is no reason to stop
		// either.
		queued(&db, &waiting, "check-in", 0).await;
		let mut decided = sent(&db, &action, person, "decided").await;
		decided.status = "verified".into();
		decided.save(&db).await.unwrap();
		let photo = stored(&db, &backend, &decided, "photo").await;

		let sweep = async |days| {
			run_evidence_retention_sweep_at(&db, &backend, Utc::now() + Duration::days(days))
				.await
				.unwrap()
		};
		assert_eq!(sweep(6).await, 0);
		assert_eq!(sweep(8).await, 1);
		assert!(!is_stored(&db, photo).await);
		assert!(is_stored(&db, kept[0]).await);

		waiting.status = "rejected".into();
		waiting.save(&db).await.unwrap();
		assert_eq!(sweep(8).await, kept.len());
		assert_eq!(sweep(8).await, 0);
	}

	/// Nobody is made to do it again while they can still finish, which they can
	/// after the action has ended too. But a photo isn't kept for good for an
	/// attempt that was given up.
	#[tokio::test]
	async fn an_unfinished_attempt_keeps_its_photo_for_a_month() {
		let (db, backend, mut action, person) = seeded("abandoned attempts").await;
		let mut attempt = sent(&db, &action, person, "once").await;
		attempt.status = "collecting_evidence".into();
		attempt.save(&db).await.unwrap();
		let first = stored(&db, &backend, &attempt, "first").await;
		let sweep = async |days| {
			run_evidence_retention_sweep_at(&db, &backend, Utc::now() + Duration::days(days))
				.await
				.unwrap()
		};
		assert_eq!(sweep(29).await, 0);
		assert_eq!(sweep(31).await, 1);
		assert!(!is_stored(&db, first).await);

		let second = stored(&db, &backend, &attempt, "second").await;
		action.status = "completed".into();
		action.closes_at = Some(Utc::now());
		action.save(&db).await.unwrap();
		assert_eq!(sweep(29).await, 0);
		assert_eq!(sweep(31).await, 1);
		assert!(!is_stored(&db, second).await);
	}

	/// A reviewer may take longer than a week. Whoever is refused then still gets
	/// a week to appeal, and the appeal a month for its answer.
	#[tokio::test]
	async fn a_refusal_keeps_the_proof_while_it_can_be_appealed() {
		let (db, backend, action, person) = seeded("late refusals").await;
		let start = Utc::now();
		let mut attempt = sent(&db, &action, person, "once").await;
		attempt.status = "rejected".into();
		attempt.submitted_at = Some(start - Duration::days(60));
		attempt.save(&db).await.unwrap();
		let mut proof = Vec::new();
		for key in ["first", "second"] {
			let id = stored(&db, &backend, &attempt, key).await;
			Evidence::update()
				.filter(|row| row.id.eq(id))
				.set(|row| row.submitted_at, start - Duration::days(60))
				.run(&db)
				.await
				.unwrap();
			proof.push(id);
		}
		// The refusal is of today, for the second proof only.
		NewEvidenceDecision {
			evidence_id: proof[1],
			status: "rejected".into(),
			verifier_type: "human-review".into(),
			reason_code: "manual_review_rejected".into(),
			summary: "The river isn't in it.".into(),
			reviewed_by: None,
		}
		.insert(&db)
		.await
		.unwrap();
		let sweep = async |days| {
			run_evidence_retention_sweep_at(&db, &backend, start + Duration::days(days))
				.await
				.unwrap()
		};
		assert_eq!(sweep(0).await, 0);
		assert_eq!(sweep(6).await, 0);
		let mut appeal = NewAppeal {
			attempt_id: attempt.id,
			participant_id: person,
			reason: "It is behind the boat.".into(),
			status: "open".into(),
		}
		.insert(&db)
		.await
		.unwrap();
		assert_eq!(sweep(29).await, 0);
		assert!(is_stored(&db, proof[0]).await);
		appeal.status = "upheld".into();
		appeal.save(&db).await.unwrap();
		assert_eq!(sweep(1).await, 2);

		// Without an appeal, it goes a week after the refusal.
		appeal.delete(&db).await.unwrap();
		let late = stored(&db, &backend, &attempt, "third").await;
		assert_eq!(sweep(7).await, 0);
		assert_eq!(sweep(8).await, 1);
		assert!(!is_stored(&db, late).await);
	}

	/// During an outage every try fails, and each one may take its time.
	#[tokio::test]
	async fn a_storage_outage_ends_the_sweep_too() {
		let (db, backend, action, person) = seeded("storage outage").await;
		let mut attempt = sent(&db, &action, person, "once").await;
		attempt.status = "verified".into();
		attempt.save(&db).await.unwrap();
		for index in 0..PURGED_AT_ONCE {
			let job = queued(&db, &attempt, &format!("refused-{index}"), 0).await;
			Evidence::update()
				.filter(|row| row.id.eq(job.evidence_id))
				.set(|row| row.storage_path, Some("../refused".into()))
				.set(|row| row.storage_version_id, Some("1".into()))
				.run(&db)
				.await
				.unwrap();
		}
		let mut unfinished = sent(&db, &action, person, "unfinished").await;
		unfinished.status = "collecting_evidence".into();
		unfinished.save(&db).await.unwrap();
		let next = stored(&db, &backend, &unfinished, "next").await;
		let later = Utc::now() + Duration::days(31);
		let purged = run_evidence_retention_sweep_at(&db, &backend, later).await;
		assert_eq!(purged.unwrap(), 0);
		assert!(is_stored(&db, next).await);
		// Nobody is asked for proof again whose file is still there.
		let next = Evidence::get(&db, next).await.unwrap();
		assert!(!next.is_set_aside());
	}

	/// Lines up what waits and returns the whole line, finished ones too.
	async fn line(db: &Db) -> Vec<JobRow> {
		let cx = rpc::JobCx::new(db.clone(), rpc::Identity::anonymous(), "line".into(), 1);
		line_up_recordings(&cx).await.unwrap();
		JobRow::query()
			.filter(|row| row.name.eq(CheckRecording::NAME))
			.all(db)
			.await
			.unwrap()
	}

	/// Forty ticks, and then as many again while what they started runs.
	/// Returns how many jobs named `name` there are after each.
	async fn ticks(
		cx: &rpc::JobCx,
		name: &str,
		tick: impl AsyncFn(&rpc::JobCx) -> rpc::Result<()>,
	) -> [u64; 2] {
		let db = cx.db().system("start work on a clock in a test");
		let mut counts = [0; 2];
		for count in &mut counts {
			for _ in 0..40 {
				tick(cx).await.unwrap();
			}
			*count = JobRow::query()
				.filter(|row| row.name.eq(name))
				.count(&db)
				.await
				.unwrap();
			become_all(&db, name, "running").await;
		}
		counts
	}

	async fn become_all(db: &Db, name: &str, state: &str) {
		let update = format!("UPDATE rpc_jobs SET state = '{state}' WHERE name = '{name}'");
		let update = Statement::new(update, Vec::<Value>::new());
		assert_ne!(db.execute(update).await.unwrap(), 0);
	}

	/// A server that hangs holds every place for hours. What the clock starts
	/// meanwhile must not become a line of its own.
	#[tokio::test]
	async fn work_on_a_clock_never_piles_up_behind_a_server_that_hangs() {
		let (db, ..) = seeded("work on a clock").await;
		let cx = rpc::JobCx::new(db.clone(), rpc::Identity::anonymous(), "tick".into(), 1);
		for _ in 0..RECORDINGS_AT_ONCE {
			let job_id = Id::new();
			cx.enqueue(CheckRecording { job_id }).await.unwrap();
		}
		become_all(&db, CheckRecording::NAME, "running").await;
		let recheck = RecheckRecordings::NAME;
		assert_eq!(ticks(&cx, recheck, start_recheck).await, [1, 1]);
		// The next one starts once it has ended, however it did.
		for (count, state) in (2..).zip(["done", "failed"]) {
			become_all(&db, recheck, state).await;
			assert_eq!(ticks(&cx, recheck, start_recheck).await, [count; 2]);
		}
		// The second pass over the payouts takes over from the first.
		let payouts = SendPayouts::NAME;
		assert_eq!(ticks(&cx, payouts, start_payouts).await, [1, 2]);
	}

	/// However many recordings wait, a worker still finds the work behind them.
	#[tokio::test]
	async fn a_long_wait_never_makes_a_long_line() {
		let (db, _, action, person) = seeded("line up recordings").await;
		let attempt = sent(&db, &action, person, "once").await;
		for index in 0..20 {
			// The first one failed before, so the sweep tries it again.
			queued(
				&db,
				&attempt,
				&format!("proof-{index}"),
				i64::from(index == 0),
			)
			.await;
		}
		for _ in 0..2 {
			let line = line(&db).await;
			assert_eq!(line.len(), 16);
			assert!(line.iter().all(|row| row.priority == RECORDING_PRIORITY));
		}
		let first = EvidenceVerificationJobRow::query()
			.filter(|row| row.attempt_count.eq(0))
			.order_by(|row| row.created_at.asc())
			.order_by(|row| row.id.asc())
			.first(&db)
			.await
			.unwrap()
			.unwrap();
		EvidenceVerificationJobRow::update()
			.filter(|row| row.id.eq(first.id))
			.set(|row| row.status, "running")
			.run(&db)
			.await
			.unwrap();
		assert_eq!(
			line(&db).await.len(),
			16,
			"one being checked keeps its place"
		);
		let done = JobRow::query()
			.filter(|row| row.key.eq(format!("check-recording:{}", first.id)))
			.one(&db)
			.await
			.unwrap();
		rpc::server::jobs::cancel(&db, done.id).await.unwrap();
		assert_eq!(line(&db).await.len(), 17, "the next one takes its place");
		assert_eq!(line(&db).await.len(), 17);
	}

	/// Attempts that only wait for the sweep don't hide one that was just sent.
	#[tokio::test]
	async fn a_new_recording_is_lined_up_behind_any_number_of_old_attempts() {
		let (db, _, action, person) = seeded("line up behind old attempts").await;
		for index in 0..201 {
			sent(&db, &action, person, &format!("old-{index}")).await;
		}
		let attempt = sent(&db, &action, person, "new").await;
		queued(&db, &attempt, "proof", 0).await;
		assert_eq!(line(&db).await.len(), 1);
	}

	/// The person who sent it doesn't wait for the next sweep.
	#[tokio::test]
	async fn a_check_that_a_reviewer_overtook_settles_the_attempt() {
		let (db, backend, action, person) = seeded("settle an overtaken check").await;
		let attempt = sent(&db, &action, person, "once").await;
		let requirement = verily_rewards::store::requirements(&action).unwrap()[0].id;
		let job = queued(&db, &attempt, &requirement.to_string(), 0).await;
		let email = leptoskit_db::Email::parse("grace@example.com").unwrap();
		let reviewer = leptoskit_auth::ensure_verified_email_account(&db, &email)
			.await
			.unwrap();
		NewEvidenceDecision {
			evidence_id: job.evidence_id,
			status: "rejected".into(),
			verifier_type: "human-review".into(),
			reason_code: "manual_review_rejected".into(),
			summary: "Rejected".into(),
			reviewed_by: Some(reviewer),
		}
		.insert(&db)
		.await
		.unwrap();
		assert!(check_recording_once(&db, &backend, job).await.unwrap());
		let attempt = Attempt::get(&db, attempt.id).await.unwrap();
		assert_eq!(attempt.status, "rejected");
	}

	/// A recording that nothing can check goes to a person at once.
	#[tokio::test]
	async fn a_check_that_can_never_run_hands_the_attempt_to_a_person() {
		let (db, backend, action, person) = seeded("settle an impossible check").await;
		let attempt = sent(&db, &action, person, "once").await;
		let requirement = verily_rewards::store::requirements(&action).unwrap()[0].id;
		let sent = queued(&db, &attempt, &requirement.to_string(), 0).await;
		EvidenceVerificationJobRow::update()
			.filter(|row| row.id.eq(sent.id))
			.set(|row| row.status, "failed")
			.run(&db)
			.await
			.unwrap();
		let job = queued(&db, &attempt, "not-in-this-action", 0).await;
		let id = job.id;
		assert!(!check_recording_once(&db, &backend, job).await.unwrap());
		let job = EvidenceVerificationJobRow::get(&db, id).await.unwrap();
		assert_eq!(job.status, "failed");
		let attempt = Attempt::get(&db, attempt.id).await.unwrap();
		assert_eq!(attempt.status, "pending_review");
	}
}
