//! Doing an action: the attempt, its capture windows, spoken words, proof,
//! and the server's decision.
//!
//! The order is the one in `docs/verification.md`. `begin_capture` opens a
//! window before any sensor does. Proof is accepted only inside an open
//! window, once, and pinned to the SHA-256 the phone reports: a different
//! digest for the same proof is refused, never swapped in. Every decision
//! here comes from `verily_verification`; with the manual-review verifier
//! (the default without secrets) proof goes to a person, never to a pass.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Column;
use leptoskit_db::Connection;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::AttemptOpened;
use verily_api::AttemptOutcome;
use verily_api::AttemptRow;
use verily_api::AttemptStatus;
use verily_api::AttestationReceipt;
use verily_api::CaptureWindow;
use verily_api::PhoneMotion;
use verily_api::PlaceCheck;
use verily_api::PlaceRetry;
use verily_api::ProofMeasurement;
use verily_api::ProofReceipt;
use verily_api::RecordingLimits;
use verily_api::SpokenWord;
use verily_api::StoredProof;
use verily_rewards::RewardsError;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPoolRow;
use verily_shared::ActionDefinitionStatus;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::ActionVerificationPolicy;
use verily_shared::EvidenceDecisionStatus;
use verily_shared::LocationObservation;
use verily_shared::RewardProblem;
use verily_verification::capture::KeyStorage;
use verily_verification::capture::SignatureMode;
use verily_verification::config::VerifierMode;
use verily_verification::key_attestation::AndroidKeyAttestationVerifier;
use verily_verification::key_attestation::KeySecurityLevel;
use verily_verification::motion;
use verily_verification::motion::MotionAnalysis;
use verily_verification::motion::MotionError;
use verily_verification::ops::OpError;
use verily_verification::spoken::SpokenChallenge;

use super::Backend;
use super::attest::IphoneCaptureInput;
use super::attest::redeem_qr_challenge;
use super::attest::verify_registered_app_attest_assertion;
use super::backend;
use super::catalogue::accepts_proof;
use super::catalogue::is_open;
use super::db;
use super::device_risk::assess_iphone;
use super::device_risk::phone_check_unavailable;
use super::device_risk::play_finding;
use super::device_risk::play_verdict;
use super::device_risk::record_finding;
use super::me;
use super::measurement;
use super::moderation::is_action_safety_held;
use super::name;
use super::parse_id;
use super::progress;
use super::progress::period_key;
use super::require_active;
use super::requirements;
use crate::jobs::result_mail;
use crate::jobs::result_mail::STILL_LOOKING;
use crate::schema::AppAttestKeyRow;
use crate::schema::Attempt;
use crate::schema::CaptureWindowRow;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;
use crate::schema::EvidenceUploadReservationRow;
use crate::schema::EvidenceVerificationJobRow;
use crate::schema::NewAttempt;
use crate::schema::NewCaptureWindowRow;
use crate::schema::NewEvidence;
use crate::schema::NewEvidenceDecision;
use crate::schema::NewEvidenceVerificationJobRow;
use crate::schema::NewSpokenChallengeRow;
use crate::schema::SpokenChallengeRow;

#[cfg(all(test, debug_assertions))]
mod partner_event_tests;
#[cfg(all(test, debug_assertions))]
pub(super) mod settlement_tests;

/// An attempt may open this many capture windows an hour.
const WINDOWS_PER_HOUR: u64 = 10;
/// An attempt may check in from outside the place this many times. The last
/// one is final. Each answer tells inside from outside, so more of them would
/// help someone guess where the exact place is.
const CHECKS_OUTSIDE: u32 = 5;
/// The most place checks someone can take in the time that a journey needs before
/// a person looks at their proof. It is also the most to compare a new one with.
const MOST_CHECKS: usize = 100;
/// Confidence a model must reach when one is configured. The default
/// verifier is a person, so this only matters in a model mode.
const MIN_CONFIDENCE: f64 = 0.7;

/// The signed-in person's attempts, newest first.
pub async fn list_my_attempts(cx: &rpc::QueryCx) -> rpc::Result<Vec<AttemptRow>> {
	let participant = me(cx.context())?;
	let attempts = Attempt::query()
		.filter(|row| row.participant_id.eq(participant))
		.order_by(|row| row.started_at.desc())
		.limit(100)
		.all(cx.db())
		.await
		.map_err(db)?;
	let mut answers = progress::appeal_answers(cx.db(), &attempts).await?;
	let mut rows = Vec::with_capacity(attempts.len());
	for attempt in attempts {
		let action = ActionRow::query()
			.filter(|row| row.id.eq(attempt.action_id))
			.first(cx.db())
			.await
			.map_err(db)?;
		let answer = answers.remove(&attempt.id);
		rows.push(progress::attempt_row(cx.db(), &attempt, action.as_ref(), answer).await?);
	}
	Ok(rows)
}

/// Opens, or returns, the signed-in person's attempt at a live action for
/// this period, and the first proof they still have to capture or sign.
pub async fn begin_attempt(cx: &rpc::MutationCx, action_id: String) -> rpc::Result<AttemptOpened> {
	let participant = me(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let action_uuid = parse_id(&action_id)?;
	let action = ActionRow::query()
		.filter(|row| row.id.eq(Id::<ActionRow>::from_uuid(action_uuid)))
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let now = Utc::now();
	// Say the same as for a closed action: a participant is never told that
	// something was reported.
	if !is_open(&action, now) || is_action_safety_held(cx.tx(), &action.id.to_string()).await? {
		return Err(rpc::Error::invalid("actionUnavailable"));
	}
	let requirements = requirements(&action)?;
	if requirements
		.iter()
		.any(|r| r.kind == ActionRequirementKind::ExternalApp)
	{
		super::external::confirming_app(cx.tx(), &action, &requirements).await?;
	}
	let period_key = period_key(&action, now);
	let attempt = match progress::current_attempt(cx.tx(), participant, &action, now).await? {
		Some(attempt) => attempt,
		None => NewAttempt {
			action_id: action.id,
			participant_id: participant,
			idempotency_key: format!("{}:{period_key}", action.id),
			period_key,
			status: status_name(AttemptStatus::CollectingEvidence).to_owned(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: None,
			verified_at: None,
		}
		.insert(cx.tx())
		.await
		.map_err(db)?,
	};
	let backend = backend(cx.context())?;
	let next = first_unfinished_required(cx.tx(), backend, &attempt, &requirements)
		.await?
		.or_else(|| requirements.first());
	Ok(AttemptOpened {
		attempt_id: attempt.id.to_string(),
		requirement_id: next
			.map(|requirement| requirement.id.to_string())
			.unwrap_or_default(),
	})
}

/// Opens a capture window for one proof. The camera, microphone, sensors,
/// and scanner start only after this answers. The challenge it returns is
/// what the device's fresh key attests to.
pub async fn begin_capture(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
) -> rpc::Result<CaptureWindow> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, _action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;
	let now = Utc::now();
	if let Some(evidence) = evidence_for(cx.tx(), &attempt, &requirement).await? {
		// Another capture never replaces stored proof, so opening the sensors
		// again would only waste the person's time.
		let (window, stored) = stored_window(cx.tx(), backend, &attempt, &evidence, now)
			.await?
			.ok_or_else(|| rpc::Error::conflict("proofAlreadySubmitted"))?;
		return Ok(window_view(
			&requirement,
			window.challenge,
			attempt.id,
			Some(stored),
		));
	}
	let recent = CaptureWindowRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id) & row.opened_at.gt(now - chrono::Duration::hours(1))
		})
		.count(cx.tx())
		.await
		.map_err(db)?;
	if recent >= WINDOWS_PER_HOUR {
		return Err(rpc::Error::conflict("tooManyCaptures"));
	}
	let window = backend
		.verification
		.begin_capture(&attempt.id.to_string(), &requirement.id.to_string(), now)
		.map_err(|error| op_error(&error))?;
	NewCaptureWindowRow {
		attempt_id: attempt.id,
		participant_id: participant,
		requirement_id: window.requirement_id.clone(),
		challenge: window.capture_challenge.clone(),
		opened_at: window.opened_at,
		expires_at: window.expires_at,
		consumed_at: None,
		sha256_digest: None,
		place_observation: None,
		place_reason: None,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;
	let mut view = window_view(&requirement, window.capture_challenge, attempt.id, None);
	if requirement.spoken_challenge_required {
		view.spoken_word = Some(issue_word(cx.tx(), backend, &attempt, &requirement, now).await?);
	}
	Ok(view)
}

/// The movement a video counts, by its stored name, and how many are asked for.
pub(super) fn video_target(requirement: &ActionRequirementView) -> (Option<String>, Option<u32>) {
	if requirement.kind != ActionRequirementKind::Video {
		return (None, None);
	}
	(
		requirement.movement_kind.as_ref().map(name),
		requirement
			.target_repetitions
			.and_then(|count| u32::try_from(count).ok()),
	)
}

/// What the capture screen needs to know about a window for `requirement`.
fn window_view(
	requirement: &ActionRequirementView,
	challenge: String,
	attempt: Id<Attempt>,
	stored: Option<StoredProof>,
) -> CaptureWindow {
	let rule = if requirement.kind == ActionRequirementKind::Motion {
		motion_rule_from_requirement(requirement)
	} else {
		None
	};
	let (movement_kind, target_repetitions) = video_target(requirement);
	CaptureWindow {
		movement_kind,
		target_repetitions,
		recording: recording_limits(requirement),
		motion: rule.and_then(phone_motion),
		motion_duration_ms: rule.map(motion_duration_ms),
		motion_rule: rule,
		attempt_id: attempt.to_string(),
		requirement_id: requirement.id.to_string(),
		challenge,
		spoken_word: None,
		kind: super::proof_kind(requirement.kind),
		stored,
	}
}

/// The lengths a recording for `requirement` may have, if it asks for one. A
/// rule without its own takes up to five minutes, the longest that any phone
/// records.
pub(super) fn recording_limits(requirement: &ActionRequirementView) -> Option<RecordingLimits> {
	const LONGEST: u32 = 300;
	if !matches!(
		requirement.kind,
		ActionRequirementKind::Video | ActionRequirementKind::Audio
	) {
		return None;
	}
	let seconds = |value: Option<i64>, otherwise: u32| {
		value
			.and_then(|seconds| u32::try_from(seconds).ok())
			.filter(|seconds| (1..=LONGEST).contains(seconds))
			.unwrap_or(otherwise)
	};
	let min_seconds = seconds(requirement.min_duration_seconds, 1);
	Some(RecordingLimits {
		min_seconds,
		max_seconds: seconds(requirement.max_duration_seconds, LONGEST).max(min_seconds),
	})
}

/// The window `evidence` was captured in, when its participant can still finish
/// it, and what is left to do.
///
/// Proof that still needs its signature is handed back only until its window
/// would have closed. The window stays used up and keeps its pinned digest, so
/// nothing else can be submitted or signed in it.
async fn stored_window(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	evidence: &Evidence,
	now: DateTime<Utc>,
) -> rpc::Result<Option<(CaptureWindowRow, StoredProof)>> {
	let Some(digest_hex) = evidence.sha256_digest.clone() else {
		return Ok(None);
	};
	let window = CaptureWindowRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id)
				& row.participant_id.eq(attempt.participant_id)
				& row.requirement_id.eq(evidence.requirement_key.clone())
				& row.consumed_at.is_not_null()
				& row.sha256_digest.eq(Some(digest_hex.clone()))
		})
		.order_by(|row| row.opened_at.desc())
		.order_by(|row| row.id.desc())
		.first(connection)
		.await
		.map_err(db)?;
	let needs_signature = evidence.capture_signature.is_none() && !allows_unsigned_capture(backend);
	let stored = StoredProof {
		digest_hex,
		needs_signature,
	};
	Ok(window
		.filter(|window| !needs_signature || now < window.expires_at)
		.map(|window| (window, stored)))
}

/// The word to say while recording this proof, from the server's list, or
/// nothing when the proof asks for none.
///
/// It is a query the capture screen reads as it opens, so it issues in its
/// own transaction as the caller. Issuing is idempotent: a word that is
/// still live, or one proof is already bound to, comes back unchanged, so a
/// refetch never spends another word.
pub async fn issue_spoken_challenge(
	cx: &rpc::QueryCx,
	attempt_id: String,
	requirement_id: String,
) -> rpc::Result<Option<SpokenWord>> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	let tx = cx
		.db()
		.connection()
		.begin_serializable()
		.await
		.map_err(db)?;
	let word = async {
		require_active(&tx, participant).await?;
		let (attempt, _action, requirement) =
			open_attempt(&tx, participant, &attempt_id, &requirement_id).await?;
		if !requirement.spoken_challenge_required {
			return Ok(None);
		}
		issue_word(&tx, backend, &attempt, &requirement, Utc::now())
			.await
			.map(Some)
	}
	.await;
	match word {
		Ok(word) => {
			tx.commit().await.map_err(db)?;
			Ok(word.map(|word| SpokenWord { word }))
		}
		Err(error) => {
			let _ = tx.rollback().await;
			Err(error)
		}
	}
}

/// The proof's open window, for a capture that wasn't taken before it.
async fn open_window(
	connection: &impl Read,
	attempt: &Attempt,
	requirement_key: &str,
	now: DateTime<Utc>,
	captured_at: DateTime<Utc>,
) -> rpc::Result<CaptureWindowRow> {
	let window = unused_window(connection, attempt, requirement_key, now)
		.await?
		.ok_or_else(|| rpc::Error::invalid("captureWindowClosed"))?;
	if verily_verification::capture::captured_before_window(captured_at, window.opened_at) {
		return Err(rpc::Error::invalid("captureWindowClosed"));
	}
	Ok(window)
}

/// The newest window of this proof that nothing has used and is still open.
pub(super) async fn unused_window(
	connection: &impl Read,
	attempt: &Attempt,
	requirement_key: &str,
	now: DateTime<Utc>,
) -> rpc::Result<Option<CaptureWindowRow>> {
	CaptureWindowRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id)
				& row.participant_id.eq(attempt.participant_id)
				& row.requirement_id.eq(requirement_key.to_owned())
				& row.consumed_at.is_null()
				& row.expires_at.gt(now)
		})
		.order_by(|row| row.opened_at.desc())
		// As in `decision_history`: two windows can open in one millisecond.
		.order_by(|row| row.id.desc())
		.first(connection)
		.await
		.map_err(db)
}

/// Pins the digest of a live capture to this attempt's proof.
///
/// The capture must come from a window the server opened for this proof and
/// that is still open; the window is then used up. The same digest again is
/// the same proof; a different digest for proof already pinned is refused.
pub async fn submit_live_proof(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	digest_hex: String,
) -> rpc::Result<ProofReceipt> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, _action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;
	// Digest-only proof is a manual-review fallback. Required captures must use
	// the upload, scanner or sensor operation that checks the evidence itself.
	if !allows_unsigned_capture(backend) || requirement.kind == ActionRequirementKind::ExternalApp {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let digest = verily_verification::binding::normalize_sha256(&digest_hex)
		.map_err(|_| rpc::Error::invalid("invalidDigest"))?;

	if let Some(existing) = evidence_for(cx.tx(), &attempt, &requirement).await? {
		return if existing.sha256_digest.as_deref() == Some(digest.as_str()) {
			Ok(ProofReceipt {
				digest_hex: digest,
				stored: true,
			})
		} else {
			Err(rpc::Error::conflict("proofAlreadySubmitted"))
		};
	}

	let now = Utc::now();
	let requirement_key = requirement.id.to_string();
	let mut window = open_window(cx.tx(), &attempt, &requirement_key, now, now).await?;

	let spoken = requirement.spoken_challenge_required;
	if spoken {
		let mut word = live_word(cx.tx(), &attempt, &requirement_key, now)
			.await?
			.ok_or_else(|| rpc::Error::invalid("spokenChallengeMissing"))?;
		if word.issued_at > window.opened_at {
			return Err(rpc::Error::invalid("spokenChallengeMissing"));
		}
		word.bound_at = Some(now);
		word.save(cx.tx()).await.map_err(db)?;
	}

	window.consumed_at = Some(now);
	window.sha256_digest = Some(digest.clone());
	window.save(cx.tx()).await.map_err(db)?;

	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key,
		kind: name(&requirement.kind),
		storage_path: None,
		storage_version_id: None,
		mime_type: None,
		sha256_digest: Some(digest.clone()),
		byte_length: None,
		provenance_level: "basic".to_owned(),
		capture_manifest: None,
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement: None,
		captured_at: now,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let decision = proof_decision(backend, &requirement);
	record_decision(
		cx.tx(),
		evidence.id,
		decision.0,
		decision.1,
		decision.2,
		None,
		decision.3,
	)
	.await?;

	Ok(ProofReceipt {
		digest_hex: digest,
		stored: true,
	})
}

/// Both attestation paths must find the exact window consumed by this proof.
/// Never choose among requirements or windows by digest alone.
async fn pinned_capture(
	cx: &rpc::MutationCx,
	attempt_id: &str,
	requirement_id: &str,
	challenge: &str,
	digest_hex: &str,
) -> rpc::Result<Option<(Evidence, CaptureWindowRow)>> {
	let participant = me(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let attempt = owned_attempt(cx.tx(), participant, attempt_id).await?;
	let Ok(digest) = verily_verification::binding::normalize_sha256(digest_hex) else {
		return Ok(None);
	};
	let Some(evidence) = Evidence::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id)
				& row.requirement_key.eq(requirement_id.to_owned())
				& row.sha256_digest.eq(Some(digest.clone()))
		})
		.first(cx.tx())
		.await
		.map_err(db)?
	else {
		return Ok(None);
	};
	let window = CaptureWindowRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id)
				& row.participant_id.eq(participant)
				& row.requirement_id.eq(evidence.requirement_key.clone())
				& row.challenge.eq(challenge.to_owned())
				& row.consumed_at.is_not_null()
				& row.sha256_digest.eq(Some(digest))
		})
		.first(cx.tx())
		.await
		.map_err(db)?;
	Ok(window
		.filter(|w| {
			w.consumed_at
				.is_some_and(|time| time >= w.opened_at && time < w.expires_at)
		})
		.map(|w| (evidence, w)))
}

// Production rejects local storage at startup. An optional local server can
// test manual review without hardware, but never downgrade a configured verifier.
pub(super) fn allows_unsigned_capture(backend: &Backend) -> bool {
	backend.verification.signature_mode() == SignatureMode::Optional
		&& matches!(
			backend.evidence_store.as_ref(),
			verily_verification::storage::EvidenceStore::Local(_)
		)
		&& backend.android_attestation.is_none()
		&& backend.play_integrity.is_none()
		&& backend.app_attest.is_none()
}

/// A development server without verifiers may acknowledge a pinned digest.
/// This does not write attestation metadata or change a content decision.
pub async fn submit_attestation(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	challenge: String,
	digest_hex: String,
) -> rpc::Result<AttestationReceipt> {
	let pinned = pinned_capture(cx, &attempt_id, &requirement_id, &challenge, &digest_hex).await?;
	let backend = backend(cx.context())?;
	Ok(AttestationReceipt {
		bound: pinned.is_some() && allows_unsigned_capture(backend),
	})
}

/// Binds a confirmed immutable storage upload (`reservation_id`) to an open
/// capture window and queues background verification (`EvidenceVerificationJobRow`).
#[allow(
	clippy::too_many_lines,
	reason = "linear transactional verification of upload reservation, capture window, spoken challenge, evidence, and job"
)]
pub async fn submit_media_proof(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	reservation_id: String,
) -> rpc::Result<ProofReceipt> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, _action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;

	if !is_media(requirement.kind) {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let res_id = Id::<EvidenceUploadReservationRow>::from_uuid(parse_id(&reservation_id)?);
	let reservation = EvidenceUploadReservationRow::query()
		.filter(|r| {
			r.id.eq(res_id) & r.attempt_id.eq(attempt.id) & r.participant_id.eq(participant)
		})
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if reservation.requirement_id != requirement.id.to_string() {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let now = Utc::now();
	let is_expired = super::uploads::is_expired(&reservation, now);
	let (Some(version_id), Some(digest)) = (reservation.version_id, reservation.sha256_digest)
	else {
		return Err(rpc::Error::invalid("uploadNotConfirmed"));
	};

	if let Some(existing) = evidence_for(cx.tx(), &attempt, &requirement).await? {
		return if existing.sha256_digest.as_deref() == Some(digest.as_str()) {
			Ok(ProofReceipt {
				digest_hex: digest,
				stored: true,
			})
		} else {
			Err(rpc::Error::conflict("proofAlreadySubmitted"))
		};
	}
	if is_expired {
		return Err(rpc::Error::invalid("uploadExpired"));
	}

	let requirement_key = requirement.id.to_string();
	// The recording existed when its upload was reserved. One from before this
	// window opened was not captured in it.
	let recorded = reservation.created_at;
	let mut window = open_window(cx.tx(), &attempt, &requirement_key, now, recorded).await?;

	if requirement.spoken_challenge_required {
		// The word had to be live when the recording was handed over, not
		// after a slow upload of it.
		let mut word = live_word(cx.tx(), &attempt, &requirement_key, recorded)
			.await?
			.ok_or_else(|| rpc::Error::invalid("spokenChallengeMissing"))?;
		// A later preview may have replaced the word after this window opened.
		// Only the word shown during recording can bind to the media.
		if word.issued_at > window.opened_at {
			return Err(rpc::Error::invalid("spokenChallengeMissing"));
		}
		word.bound_at = Some(now);
		word.save(cx.tx()).await.map_err(db)?;
	}

	window.consumed_at = Some(now);
	window.sha256_digest = Some(digest.clone());
	window.save(cx.tx()).await.map_err(db)?;

	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key,
		kind: name(&requirement.kind),
		storage_path: Some(reservation.object_key),
		storage_version_id: Some(version_id),
		mime_type: Some(reservation.mime_type),
		sha256_digest: Some(digest.clone()),
		byte_length: reservation.byte_length,
		provenance_level: "basic".to_owned(),
		capture_manifest: None,
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement: None,
		captured_at: now,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	NewEvidenceVerificationJobRow {
		evidence_id: evidence.id,
		attempt_id: attempt.id,
		status: "queued".to_owned(),
		attempt_count: 0,
		last_error_code: None,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let decision = proof_decision(backend, &requirement);
	record_decision(
		cx.tx(),
		evidence.id,
		decision.0,
		decision.1,
		decision.2,
		None,
		decision.3,
	)
	.await?;
	super::abuse::screen(cx.tx(), backend, &attempt, evidence.id).await?;

	Ok(ProofReceipt {
		digest_hex: digest,
		stored: true,
	})
}

/// What the action's own rule makes of a trace. Without a rule, a person
/// decides.
fn motion_decision(
	analysis: Option<&Result<MotionAnalysis, MotionError>>,
) -> (EvidenceDecisionStatus, &'static str, &'static str) {
	let Some(analysis) = analysis else {
		let hold = motion::hold_for_review(0);
		return (hold.status, hold.reason_code, hold.summary);
	};
	match analysis {
		Ok(analysis) if analysis.accepted => (
			EvidenceDecisionStatus::Accepted,
			analysis.reason_code,
			"Motion trace satisfied the action rule.",
		),
		Ok(analysis) => (
			EvidenceDecisionStatus::Rejected,
			analysis.reason_code,
			"Motion trace did not meet the action rule.",
		),
		Err(_) => (
			EvidenceDecisionStatus::Rejected,
			"motion_trace_invalid",
			"Motion trace failed validation.",
		),
	}
}

/// Evaluates a canonical device gyroscope + accelerometer motion trace
/// deterministically on the server (never trusting client repetition counts).
#[allow(
	clippy::too_many_lines,
	reason = "linear transactional verification of motion trace, capture window, evidence, and deterministic scoring"
)]
pub async fn submit_motion_proof(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	trace_json: String,
) -> rpc::Result<ProofReceipt> {
	let participant = me(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, _action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;
	if requirement.kind != ActionRequirementKind::Motion {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let samples = motion::parse_canonical_trace_json(&trace_json)
		.map_err(|_| rpc::Error::invalid("invalidMotionTrace"))?;
	let digest = motion::motion_trace_sha256(&samples)
		.map_err(|_| rpc::Error::invalid("invalidMotionTrace"))?;

	if let Some(existing) = evidence_for(cx.tx(), &attempt, &requirement).await? {
		return if existing.sha256_digest.as_deref() == Some(digest.as_str()) {
			Ok(ProofReceipt {
				digest_hex: digest,
				stored: true,
			})
		} else {
			Err(rpc::Error::conflict("proofAlreadySubmitted"))
		};
	}

	let now = Utc::now();
	let requirement_key = requirement.id.to_string();
	let mut window = open_window(cx.tx(), &attempt, &requirement_key, now, now).await?;

	window.consumed_at = Some(now);
	window.sha256_digest = Some(digest.clone());
	window.save(cx.tx()).await.map_err(db)?;

	let rule = motion_rule_from_requirement(&requirement);
	let analysis = rule.map(|rule| motion::analyze(&samples, &rule));
	let measurement = rule
		.zip(
			analysis
				.as_ref()
				.and_then(|analysis| analysis.as_ref().ok()),
		)
		.and_then(|(rule, analysis)| measurement::to_stored(&measurement::motion(&rule, analysis)));
	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key,
		kind: name(&requirement.kind),
		storage_path: None,
		storage_version_id: None,
		mime_type: Some("application/json".to_owned()),
		sha256_digest: Some(digest.clone()),
		byte_length: i64::try_from(trace_json.len()).ok(),
		provenance_level: "basic".to_owned(),
		capture_manifest: None,
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement,
		captured_at: now,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let (status, reason_code, summary) = motion_decision(analysis.as_ref());
	record_decision(
		cx.tx(),
		evidence.id,
		status,
		"motion-deterministic",
		reason_code,
		None,
		summary,
	)
	.await?;
	// A trace no rule can decide goes straight to a person, who can't tell that
	// it was used before.
	if status != EvidenceDecisionStatus::Rejected {
		super::abuse::screen(cx.tx(), backend(cx.context())?, &attempt, evidence.id).await?;
	}

	Ok(ProofReceipt {
		digest_hex: digest,
		stored: true,
	})
}

/// Redeems a rotating creator-issued venue QR code once for a `QrCode` requirement.
pub async fn submit_qr_proof(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	code: String,
) -> rpc::Result<ProofReceipt> {
	let participant = me(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;
	if requirement.kind != ActionRequirementKind::QrCode {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let now = Utc::now();
	let requirement_key = requirement.id.to_string();
	let mut window = open_window(cx.tx(), &attempt, &requirement_key, now, now).await?;
	redeem_qr_challenge(cx.tx(), action.id, attempt.id, &code).await?;
	let digest = verily_shared::sha256_hex(code.trim().as_bytes());
	window.consumed_at = Some(now);
	window.sha256_digest = Some(digest.clone());
	window.save(cx.tx()).await.map_err(db)?;

	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key,
		kind: name(&requirement.kind),
		storage_path: None,
		storage_version_id: None,
		mime_type: None,
		sha256_digest: Some(digest.clone()),
		byte_length: None,
		provenance_level: "basic".to_owned(),
		capture_manifest: None,
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement: measurement::to_stored(&ProofMeasurement::VenueCode),
		captured_at: now,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	record_decision(
		cx.tx(),
		evidence.id,
		EvidenceDecisionStatus::Accepted,
		"venue-qr-verifier",
		"venue_code_verified",
		None,
		"Venue code redeemed once.",
	)
	.await?;

	Ok(ProofReceipt {
		digest_hex: digest,
		stored: true,
	})
}

// Keep the exact observation bytes, which the proof's digest covers, when
// attaching a signature.
#[derive(serde::Serialize, serde::Deserialize)]
struct SignedLocation {
	observation: String,
	manifest_b64: String,
}

/// The observation in a location's manifest, before or after its signature
/// was attached.
fn stored_observation(manifest: &str) -> Option<LocationObservation> {
	let signed = serde_json::from_str::<SignedLocation>(manifest).ok();
	let observation = signed.as_ref().map_or(manifest, |s| s.observation.as_str());
	serde_json::from_str(observation).ok()
}

/// Latitude and longitude from a location's manifest.
pub(super) fn observed_location(manifest: &str) -> Option<(f64, f64)> {
	stored_observation(manifest).map(|place| (place.latitude, place.longitude))
}

/// Evaluates a live device GPS fix against the action's geofence, accuracy,
/// freshness, and implausible-travel rules via [`verily_verification::location::decide`].
///
/// A phone's position can be tens of metres out, so a check that fails leaves
/// the attempt open: its window is used up, and the person may take another.
/// [`CHECKS_OUTSIDE`] limits the checks from outside the place. A position with
/// a trustworthy time stays part of the travel rules even when its check didn't
/// count.
///
/// Coordinates stay private on the server (their columns are `#[db(private)]`)
/// and mock/simulated fixes are rejected unconditionally.
#[allow(
	clippy::too_many_arguments,
	clippy::too_many_lines,
	reason = "linear transactional verification of location fix, capture window, geofence, and travel plausibility"
)]
pub async fn submit_location_proof(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	latitude: f64,
	longitude: f64,
	accuracy_meters: f64,
	captured_at_ms: i64,
	is_mock: bool,
) -> rpc::Result<PlaceCheck> {
	let participant = me(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;
	if requirement.kind != ActionRequirementKind::Location {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	if is_mock {
		return Err(rpc::Error::invalid("mockLocationRejected"));
	}
	if !latitude.is_finite()
		|| !longitude.is_finite()
		|| !(-90.0..=90.0).contains(&latitude)
		|| !(-180.0..=180.0).contains(&longitude)
		|| !accuracy_meters.is_finite()
		|| accuracy_meters < 0.0
	{
		return Err(rpc::Error::invalid("invalidLocation"));
	}
	let captured_at = DateTime::from_timestamp_millis(captured_at_ms)
		.ok_or_else(|| rpc::Error::invalid("invalidLocation"))?;

	let manifest_json = LocationObservation {
		latitude,
		longitude,
		accuracy_meters,
		captured_at_ms,
	}
	.canonical_json()
	.map_err(|_| rpc::Error::invalid("invalidLocation"))?;
	let digest = verily_shared::sha256_hex(manifest_json.as_bytes());

	if let Some(existing) = evidence_for(cx.tx(), &attempt, &requirement).await? {
		return if existing.sha256_digest.as_deref() == Some(digest.as_str()) {
			Ok(PlaceCheck::Stored(ProofReceipt {
				digest_hex: digest,
				stored: true,
			}))
		} else {
			Err(rpc::Error::conflict("proofAlreadySubmitted"))
		};
	}

	let now = Utc::now();
	let requirement_key = requirement.id.to_string();
	let refused = refused_checks(cx.tx(), &attempt, &requirement_key).await?;
	let outside = refused
		.iter()
		.filter(|window| window.place_reason.as_deref() == Some("outside_geofence"))
		.count();
	let outside = u32::try_from(outside).unwrap_or(u32::MAX);
	// The answer to this very check may not have reached the phone.
	if let Some(retry) = refused
		.iter()
		.find(|window| window.sha256_digest.as_deref() == Some(digest.as_str()))
		.and_then(|window| place_retry(window.place_reason.as_deref()?, outside))
	{
		return Ok(PlaceCheck::Again(retry));
	}
	let mut window = unused_window(cx.tx(), &attempt, &requirement_key, now)
		.await?
		.ok_or_else(|| rpc::Error::invalid("captureWindowClosed"))?;
	let too_old =
		verily_verification::capture::captured_before_window(captured_at, window.opened_at);

	let place = super::catalogue::place_for(cx.tx(), action.id).await?;
	let target_coords = requirement
		.latitude
		.zip(requirement.longitude)
		.or_else(|| place.as_ref().and_then(|p| p.latitude.zip(p.longitude)));
	let radius_meters = requirement.radius_meters.or_else(|| {
		place.as_ref().and_then(|p| {
			(p.radius_meters > 0)
				.then(|| u32::try_from(p.radius_meters).ok().map(f64::from))
				.flatten()
		})
	});
	let max_accuracy_meters = requirement.max_accuracy_meters.unwrap_or(100.0);

	let measured = target_coords
		.zip(radius_meters.filter(|radius| *radius > 0.0))
		.map(|(target, radius)| {
			let distance = super::catalogue::meters_between((latitude, longitude), target);
			(distance, radius)
		});
	let decision = match measured {
		_ if too_old => verily_verification::location::LocationDecision::too_old(),
		Some((distance_meters, radius)) => {
			let policy = verily_verification::location::LocationPolicy::default();
			let since = now - policy.lookback();
			let others =
				other_positions(cx.tx(), participant, since, (latitude, longitude)).await?;
			let decision = verily_verification::location::decide(
				policy,
				now,
				verily_verification::location::Observation {
					accuracy_meters,
					captured_at,
				},
				max_accuracy_meters,
				distance_meters,
				radius,
				&others,
			)
			.map_err(|_| rpc::Error::invalid("invalidLocation"))?;
			if decision.status == EvidenceDecisionStatus::Accepted && others.len() >= MOST_CHECKS {
				verily_verification::location::LocationDecision {
					status: EvidenceDecisionStatus::ManualReview,
					verifier_type: "location-risk",
					reason_code: "location_travel_needs_review",
					summary: "A person will check this proof.",
				}
			} else {
				decision
			}
		}
		None => verily_verification::location::LocationDecision {
			status: EvidenceDecisionStatus::ManualReview,
			verifier_type: "geofence",
			reason_code: "location_target_missing",
			summary: "A person will check this location proof.",
		},
	};
	let retry = (decision.status == EvidenceDecisionStatus::Rejected)
		.then(|| place_retry(decision.reason_code, outside + 1))
		.flatten();

	window.consumed_at = Some(now);
	window.sha256_digest = Some(digest.clone());
	// A position without a trustworthy time says nothing about travel.
	window.place_observation =
		(!matches!(retry, Some(PlaceRetry::TooOld | PlaceRetry::PhoneClock)))
			.then(|| manifest_json.clone());
	if let Some(retry) = retry {
		window.place_reason = Some(decision.reason_code.to_owned());
		window.save(cx.tx()).await.map_err(db)?;
		return Ok(PlaceCheck::Again(retry));
	}
	window.save(cx.tx()).await.map_err(db)?;

	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key,
		kind: name(&requirement.kind),
		storage_path: None,
		storage_version_id: None,
		mime_type: Some("application/json".to_owned()),
		sha256_digest: Some(digest.clone()),
		byte_length: i64::try_from(manifest_json.len()).ok(),
		provenance_level: "basic".to_owned(),
		capture_manifest: Some(manifest_json),
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement: measured.and_then(|(distance, radius)| {
			measurement::to_stored(&measurement::place(distance, radius, accuracy_meters))
		}),
		captured_at,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	record_decision(
		cx.tx(),
		evidence.id,
		decision.status,
		decision.verifier_type,
		decision.reason_code,
		None,
		decision.summary,
	)
	.await?;

	Ok(PlaceCheck::Stored(ProofReceipt {
		digest_hex: digest,
		stored: true,
	}))
}

/// What the person hears about a check that didn't count, when they may take
/// another. `outside` counts this attempt's checks from outside the place,
/// this one included.
fn place_retry(reason_code: &str, outside: u32) -> Option<PlaceRetry> {
	match reason_code {
		"outside_geofence" => CHECKS_OUTSIDE
			.checked_sub(outside)
			.filter(|left| *left > 0)
			.map(|checks_left| PlaceRetry::OutsideArea { checks_left }),
		"location_accuracy_too_low" => Some(PlaceRetry::NotPrecise),
		"location_capture_stale" => Some(PlaceRetry::TooOld),
		"location_capture_time_invalid" => Some(PlaceRetry::PhoneClock),
		_ => None,
	}
}

/// The windows of this proof's checks that didn't count.
async fn refused_checks(
	connection: &impl Read,
	attempt: &Attempt,
	requirement_key: &str,
) -> rpc::Result<Vec<CaptureWindowRow>> {
	CaptureWindowRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id)
				& row.requirement_id.eq(requirement_key.to_owned())
				& row.place_reason.is_not_null()
		})
		.all(connection)
		.await
		.map_err(db)
}

/// The person's other positions since `since`, whether their checks counted or
/// not, with how far each is from `current_coords`. It stops at the newest
/// [`MOST_CHECKS`].
async fn other_positions(
	connection: &impl Read,
	participant: Id<AuthAccount>,
	since: DateTime<Utc>,
	current_coords: (f64, f64),
) -> Result<Vec<verily_verification::location::PreviousObservation>, rpc::Error> {
	let windows = CaptureWindowRow::query()
		.filter(|row| {
			row.participant_id.eq(participant)
				& row.consumed_at.gt(since)
				& row.place_observation.is_not_null()
		})
		.order_by(|row| row.consumed_at.desc())
		.limit(MOST_CHECKS as u64)
		.all(connection)
		.await
		.map_err(db)?;
	Ok(windows
		.iter()
		.filter_map(|window| {
			serde_json::from_str::<LocationObservation>(window.place_observation.as_deref()?).ok()
		})
		.filter_map(|other| {
			Some(verily_verification::location::PreviousObservation {
				distance_meters: super::catalogue::meters_between(
					(other.latitude, other.longitude),
					current_coords,
				),
				accuracy_meters: other.accuracy_meters,
				captured_at: DateTime::from_timestamp_millis(other.captured_at_ms)?,
			})
		})
		.collect())
}

/// Cryptographically verifies Android Key Attestation + Play Integrity OR
/// registered Apple App Attest assertions bound to an already-pinned evidence digest.
///
/// On Android the submitted manifest must equal the one the server rebuilds
/// from this attempt, this requirement, the consumed window's challenge, and the
/// digest of the evidence it stored, and the capture signature must verify
/// over it with the leaf key the attestation chain vouched for. Provenance is
/// raised only after that. Key storage level and hardware provenance are
/// derived solely from verified certificate chains or registered App Attest
/// keys — never from client claims.
///
/// A genuine signature from a phone Apple or Google rules out is still
/// recorded, with a refusal the attempt settles on. A phone they flag has its
/// proof held for a person. `bound` answers only whether the signature
/// belongs to this proof; completing the attempt says how it went.
#[allow(
	clippy::too_many_arguments,
	reason = "flat RPC arguments match the app's submit_device_attestation contract"
)]
pub async fn submit_device_attestation(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	challenge: String,
	digest_hex: String,
	platform: String,
	payload_b64: String,
	manifest_b64: Option<String>,
	signature_b64: Option<String>,
	key_id_b64: Option<String>,
	integrity_token: Option<String>,
	device_check_token: Option<String>,
) -> rpc::Result<AttestationReceipt> {
	let Some((evidence, window)) =
		pinned_capture(cx, &attempt_id, &requirement_id, &challenge, &digest_hex).await?
	else {
		return Ok(AttestationReceipt { bound: false });
	};
	let backend = backend(cx.context())?;
	let Some(digest) = evidence.sha256_digest.as_deref() else {
		return Ok(AttestationReceipt { bound: false });
	};
	let attempt_text = evidence.attempt_id.to_string();
	let request_hash = verily_shared::capture_integrity_request_hash(
		&attempt_text,
		&evidence.requirement_key,
		&window.challenge,
		digest,
	)
	.map_err(|_| rpc::Error::invalid("invalidRequest"))?;
	let now = Utc::now();
	// The answer to an earlier signature may never have reached the phone. One
	// that verifies again stands, with the provenance and finding it recorded.
	let already_signed = evidence.capture_signature.is_some();
	let mut finding = None;
	let signed = match platform.as_str() {
		"android" => {
			let Some(verifier) = &backend.android_attestation else {
				return Ok(AttestationReceipt { bound: false });
			};
			refresh_revoked_keys(verifier, now).await?;
			let capture = AndroidCaptureInput {
				verifier: verifier.as_ref(),
				attempt_id: &attempt_text,
				requirement_id: &window.requirement_id,
				challenge: &window.challenge,
				digest,
				payload_b64: &payload_b64,
				manifest_b64: manifest_b64.as_deref(),
				signature_b64: signature_b64.as_deref(),
			};
			let Some(mut signed) = verified_android_capture(&capture, now) else {
				return Ok(AttestationReceipt { bound: false });
			};
			if already_signed {
				return Ok(AttestationReceipt { bound: true });
			}
			if let Some(play) = &backend.play_integrity {
				let token = integrity_token.as_deref();
				let Some(verdict) =
					play_verdict(cx.tx(), backend, play, &window, token, &request_hash).await?
				else {
					return Ok(AttestationReceipt { bound: false });
				};
				if verdict.trusted {
					signed.level = "play_integrity_verified";
				}
				finding = play_finding(&verdict);
			}
			signed
		}
		"ios" => {
			let Some(key_id) = key_id_b64.as_deref() else {
				return Ok(AttestationReceipt { bound: false });
			};
			let manifest = verily_shared::capture_provenance_manifest(
				&attempt_text,
				&evidence.requirement_key,
				&request_hash,
				digest,
			)
			.map_err(|_| rpc::Error::invalid("invalidRequest"))?;
			let capture = IphoneCaptureInput {
				account: window.participant_id,
				key_id_b64: key_id,
				assertion_b64: &payload_b64,
				manifest: &manifest,
				device_check_token: device_check_token.as_deref(),
			};
			let Some(key) =
				verify_registered_app_attest_assertion(cx.tx(), backend, &capture).await?
			else {
				return Ok(AttestationReceipt { bound: false });
			};
			if already_signed {
				return Ok(AttestationReceipt { bound: true });
			}
			let signed = VerifiedCapture::iphone(&capture, &key);
			finding = assess_iphone(cx.tx(), backend, key, capture.device_check_token).await?;
			signed
		}
		_ => return Ok(AttestationReceipt { bound: false }),
	};
	super::lock_for_decision(cx.tx(), &evidence)
		.await
		.map_err(db)?;
	save_verified_capture(cx.tx(), &evidence, &window, signed).await?;
	if let Some(finding) = finding {
		record_finding(cx.tx(), evidence.id, finding).await?;
	}
	Ok(AttestationReceipt { bound: true })
}

// Evidence has no general update policy. Only this verified transition can
// attach provenance, once, without changing the original or its digest.
async fn save_verified_capture(
	connection: &impl Connection,
	evidence: &Evidence,
	window: &CaptureWindowRow,
	signed: VerifiedCapture,
) -> rpc::Result<()> {
	let manifest = if evidence.kind == name(&ActionRequirementKind::Location) {
		let observation = evidence
			.capture_manifest
			.clone()
			.ok_or_else(|| rpc::Error::invalid("invalidLocation"))?;
		serde_json::to_string(&SignedLocation {
			observation,
			manifest_b64: signed.manifest_b64,
		})
		.map_err(|_| rpc::Error::invalid("invalidLocation"))?
	} else {
		signed.manifest_b64
	};
	let updated = connection
		.execute(Statement::new(
			"UPDATE evidence SET provenance_level = $1, capture_manifest = $2,
		 capture_signature = $3, capture_public_key = $4, capture_key_id = $5, capture_key_storage = $6
		 WHERE id = $7 AND attempt_id = $8 AND requirement_key = $9 AND sha256_digest = $10
		 AND provenance_level = 'basic' AND capture_signature IS NULL
		 AND EXISTS (SELECT 1 FROM attempts WHERE id = $8 AND participant_id = $11)",
			vec![
				Value::Text(signed.level.to_owned()),
				Value::Text(manifest),
				Value::Text(signed.signature_b64),
				signed.public_key_b64.map_or(Value::Null, Value::Text),
				signed.key_id.map_or(Value::Null, Value::Text),
				signed.key_storage.map_or(Value::Null, Value::Text),
				Value::Uuid(evidence.id.uuid()),
				Value::Uuid(window.attempt_id.uuid()),
				Value::Text(window.requirement_id.clone()),
				window
					.sha256_digest
					.clone()
					.map_or(Value::Null, Value::Text),
				Value::Uuid(window.participant_id.uuid()),
			],
		))
		.await
		.map_err(db)?;
	if updated != 1 {
		return Err(rpc::Error::conflict("reviewClosed"));
	}
	Ok(())
}

/// The label `docs/verification.md` gives a key's storage.
const fn storage_name(storage: KeyStorage) -> &'static str {
	match storage {
		KeyStorage::StrongBox => "strongBox",
		KeyStorage::TrustedEnvironment => "trustedEnvironment",
	}
}

/// Everything the server checks an Android capture signature against.
struct AndroidCaptureInput<'a> {
	verifier: &'a AndroidKeyAttestationVerifier,
	attempt_id: &'a str,
	requirement_id: &'a str,
	challenge: &'a str,
	digest: &'a str,
	payload_b64: &'a str,
	manifest_b64: Option<&'a str>,
	signature_b64: Option<&'a str>,
}

/// The provenance material a verified device capture may persist.
struct VerifiedCapture {
	level: &'static str,
	manifest_b64: String,
	signature_b64: String,
	public_key_b64: Option<String>,
	key_id: Option<String>,
	key_storage: Option<String>,
}

impl VerifiedCapture {
	/// The manifest `key` signed. Its public key stays with the registration.
	fn iphone(capture: &IphoneCaptureInput<'_>, key: &AppAttestKeyRow) -> Self {
		Self {
			level: "secure_enclave_attested",
			manifest_b64: STANDARD.encode(capture.manifest),
			signature_b64: capture.assertion_b64.trim().to_owned(),
			public_key_b64: None,
			key_id: Some(key.key_id_hash.clone()),
			key_storage: Some("secureEnclave".to_owned()),
		}
	}
}

/// Brings Google's revocation list up to date, because verifying a chain reads
/// it from memory only.
pub(super) async fn refresh_revoked_keys(
	verifier: &AndroidKeyAttestationVerifier,
	now: DateTime<Utc>,
) -> rpc::Result<()> {
	verifier.status_source.refresh(now).await;
	if verifier.status_source.status_at(now).is_err() {
		tracing::warn!("Google's key revocation list is unavailable");
		return Err(phone_check_unavailable());
	}
	Ok(())
}

/// Verifies the chain and the signature over the manifest the server rebuilt.
///
/// The chain must be one Google's roots vouch for, created for
/// `SHA-256(captureChallenge ‖ attemptId)`. The manifest the phone sent must
/// equal the server's own bytes for this attempt, requirement, window, and
/// stored digest, and the IEEE P1363 signature must verify with the leaf key.
/// Anything short of that is `None`, so nothing raises provenance.
fn verified_android_capture(
	input: &AndroidCaptureInput<'_>,
	now: DateTime<Utc>,
) -> Option<VerifiedCapture> {
	// Payload is JSON array of base64 DER certificates.
	let raw_json = STANDARD.decode(input.payload_b64.trim().as_bytes()).ok()?;
	let cert_b64s = serde_json::from_slice::<Vec<String>>(&raw_json).ok()?;
	let mut certs = Vec::with_capacity(cert_b64s.len());
	for b64 in &cert_b64s {
		certs.push(STANDARD.decode(b64.trim().as_bytes()).ok()?);
	}
	let refs: Vec<&[u8]> = certs.iter().map(Vec::as_slice).collect();
	let expected_challenge =
		verily_shared::capture_key_attestation_challenge(input.challenge, input.attempt_id).ok()?;

	let verdict = input.verifier.verify(&refs, &expected_challenge, now);
	if !verdict.trusted {
		return None;
	}
	let public_key = verdict.public_key.as_deref()?;
	let submitted_manifest = STANDARD
		.decode(input.manifest_b64?.trim().as_bytes())
		.ok()?;
	let signature = STANDARD
		.decode(input.signature_b64?.trim().as_bytes())
		.ok()?;
	let bound = verily_verification::capture::verify_capture_manifest(
		input.attempt_id,
		input.requirement_id,
		input.challenge,
		input.digest,
		&submitted_manifest,
		&signature,
		public_key,
	)
	.ok()?;
	Some(VerifiedCapture {
		level: "hardware_attested",
		manifest_b64: STANDARD.encode(bound.manifest()),
		signature_b64: STANDARD.encode(bound.signature_p1363()),
		public_key_b64: Some(STANDARD.encode(bound.public_key_sec1())),
		key_id: verdict.device_key_id,
		key_storage: verdict
			.security_level
			.and_then(KeySecurityLevel::as_key_storage)
			.map(|storage| storage_name(storage).to_owned()),
	})
}

/// Only offer targets the editor and capture screen can describe accurately.
pub(super) fn phone_motion(rule: motion::MotionRule) -> Option<PhoneMotion> {
	use motion::MotionActionType::{Rotation, Shake, Stillness};
	use motion::MotionAxis::{Pitch, Yaw};

	let repetitions = rule.target_repetitions;
	let target = match (rule.kind, rule.axis) {
		(Rotation, Yaw) => PhoneMotion::Rotation { repetitions },
		(Shake, Pitch) => PhoneMotion::Shake { repetitions },
		(Stillness, _) => PhoneMotion::Stillness {
			seconds: rule.minimum_duration_seconds,
		},
		_ => return None,
	};
	target.is_valid().then_some(target)
}

fn motion_duration_ms(rule: motion::MotionRule) -> u32 {
	// The first sample starts the trace clock. Leave half a second for
	// startup and the last sample, and give longer sets time to finish.
	let minimum = rule.minimum_duration_seconds * 1_000 + 500;
	let preferred = if rule.kind == motion::MotionActionType::Stillness {
		minimum
	} else {
		10_000.max(rule.target_repetitions * 1_250).max(minimum)
	};
	preferred.min(rule.maximum_duration_seconds * 1_000)
}

pub(super) fn motion_rule_from_requirement(
	req: &ActionRequirementView,
) -> Option<motion::MotionRule> {
	let kind = match req.motion_type? {
		verily_shared::ActionMotionType::PhoneToss => motion::MotionActionType::PhoneToss,
		verily_shared::ActionMotionType::Rotation => motion::MotionActionType::Rotation,
		verily_shared::ActionMotionType::Shake => motion::MotionActionType::Shake,
		verily_shared::ActionMotionType::Stillness => motion::MotionActionType::Stillness,
	};
	let axis = match req.motion_axis {
		Some(verily_shared::ActionMotionAxis::Yaw) => motion::MotionAxis::Yaw,
		Some(verily_shared::ActionMotionAxis::Pitch) => motion::MotionAxis::Pitch,
		Some(verily_shared::ActionMotionAxis::Roll) => motion::MotionAxis::Roll,
		_ => motion::MotionAxis::Any,
	};
	let rule = motion::MotionRule {
		kind,
		axis,
		target_repetitions: u32::try_from(req.target_repetitions.unwrap_or(1)).unwrap_or(1),
		minimum_duration_seconds: u32::try_from(req.min_duration_seconds.unwrap_or(1)).unwrap_or(1),
		maximum_duration_seconds: u32::try_from(req.max_duration_seconds.unwrap_or(30))
			.unwrap_or(30),
		minimum_angular_speed_radians_per_second: req
			.min_angular_speed_radians_per_second
			.unwrap_or(1.5),
		maximum_angular_speed_radians_per_second: req
			.max_angular_speed_radians_per_second
			.unwrap_or(20.0),
		minimum_axis_dominance: req.min_axis_dominance.unwrap_or(0.65),
		minimum_free_fall_milliseconds: u32::try_from(
			req.min_free_fall_milliseconds.unwrap_or(150),
		)
		.unwrap_or(150),
		maximum_free_fall_milliseconds: u32::try_from(
			req.max_free_fall_milliseconds.unwrap_or(600),
		)
		.unwrap_or(600),
		minimum_peak_acceleration_meters_per_second_squared: req
			.min_peak_acceleration_meters_per_second_squared
			.unwrap_or(10.0),
		maximum_peak_acceleration_meters_per_second_squared: req
			.max_peak_acceleration_meters_per_second_squared
			.unwrap_or(50.0),
	};
	motion::validate_rule(&rule).ok()?;
	Some(rule)
}

/// Asks the server to decide the attempt from the proof it holds.
///
/// Until every required proof is in, the attempt keeps collecting. A proof a
/// person still has to look at sends it to review; a rejected one rejects
/// it; only when every proof is accepted is it verified, and only then is a
/// payout reserved.
pub async fn complete_attempt(
	cx: &rpc::MutationCx,
	attempt_id: String,
) -> rpc::Result<AttemptOutcome> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let mut attempt = owned_attempt(cx.tx(), participant, &attempt_id).await?;
	let mut status = status_of(&attempt.status);
	if status == AttemptStatus::CollectingEvidence {
		status = settle(cx.tx(), backend, &mut attempt).await?;
		if status == AttemptStatus::Verifying {
			// Not before here, because the phone signs a recording only after
			// it is stored.
			cx.enqueue(crate::jobs::LineUpRecordings {}).await?;
		}
	}
	let action = ActionRow::query()
		.filter(|row| row.id.eq(attempt.action_id))
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let requirements = requirements(&action)?;
	let next_requirement_id = if status == AttemptStatus::CollectingEvidence {
		first_unfinished_required(cx.tx(), backend, &attempt, &requirements)
			.await?
			.map(|requirement| requirement.id.to_string())
	} else {
		None
	};
	Ok(AttemptOutcome {
		status,
		next_requirement_id,
		reason: progress::reason(cx.tx(), &attempt, &requirements).await?,
		no_reward: progress::no_reward(&attempt),
	})
}

/// What an attempt with undecided proof waits for: an automatic check that can
/// still answer, or else a person. Without a model or a local check, only a
/// person can, and an appeal is always a person's to decide.
async fn waiting_for(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	requirements: &[ActionRequirementView],
	appeal: Option<&super::moderation::AppealProofs>,
) -> rpc::Result<AttemptStatus> {
	let manual = backend.verification.config().mode == VerifierMode::ManualReview;
	if appeal.is_some()
		|| !requirements
			.iter()
			.any(|rule| is_media(rule.kind) && (!manual || rule.local_check.is_some()))
	{
		return Ok(AttemptStatus::PendingReview);
	}
	let checking = EvidenceVerificationJobRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id) & (row.status.eq("queued") | row.status.eq("running"))
		})
		.exists(connection)
		.await
		.map_err(db)?;
	Ok(if checking {
		AttemptStatus::Verifying
	} else {
		AttemptStatus::PendingReview
	})
}

/// Moves an attempt that is collecting evidence or pending review to where
/// its proof puts it, reserves any payout earned, and notifies partner apps
/// (stamping verification request receipts and queuing signed webhooks).
pub(crate) async fn settle(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &mut Attempt,
) -> Result<AttemptStatus, rpc::Error> {
	settle_with_appeal(connection, backend, attempt, None).await
}

/// An authorized appeal supplies only the proof ids for its own attempt.
/// Every path reads the latest decisions and settles them here.
pub(super) async fn settle_with_appeal(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &mut Attempt,
	appeal: Option<&super::moderation::AppealProofs>,
) -> Result<AttemptStatus, rpc::Error> {
	// Join the caller's transaction, including finish_pull's. For a pool,
	// start one to keep the locks, reservation and outbox together.
	let Some(tx) = connection.begin_unless_in_transaction().await.map_err(db)? else {
		return settle_in_transaction(connection, backend, attempt, appeal).await;
	};
	let result = settle_in_transaction(&tx, backend, attempt, appeal).await;
	if result.is_ok() {
		tx.commit().await.map_err(db)?;
	} else {
		tx.rollback().await.map_err(db)?;
	}
	result
}

/// Locks an attempt and then its action until the transaction ends.
///
/// Whoever settles an attempt takes both. A transaction that first stores a row
/// pointing to the action has to call this before that: the foreign key locks
/// the action too, but shared. Two that share it each wait for the other as soon
/// as they settle, until Postgres notices the deadlock a second later.
pub(crate) async fn lock_attempt_and_action(
	connection: &impl Connection,
	attempt: &Attempt,
) -> rpc::Result<()> {
	// Match lock_for_decision's attempt → action order, before the reward
	// pool. SQLite already holds the write lock from BEGIN IMMEDIATE.
	if connection.dialect() == Dialect::Postgres {
		let rows = Statement::new(
			"SELECT a.id FROM attempts a JOIN actions act ON act.id = a.action_id
			 WHERE a.id = $1 AND a.action_id = $2 AND a.participant_id = $3
			 FOR UPDATE OF a, act",
			vec![
				Value::Uuid(attempt.id.uuid()),
				Value::Uuid(attempt.action_id.uuid()),
				Value::Uuid(attempt.participant_id.uuid()),
			],
		)
		.reads::<Attempt>()
		.reads::<ActionRow>()
		.fetch(connection)
		.await
		.map_err(db)?;
		if rows.is_empty() {
			return Err(rpc::Error::not_found("notFound"));
		}
	}
	Ok(())
}

async fn lock_for_settlement(
	connection: &impl Connection,
	attempt: &mut Attempt,
	appeal: Option<&super::moderation::AppealProofs>,
) -> rpc::Result<()> {
	lock_attempt_and_action(connection, attempt).await?;
	// A pull may have waited on a webhook or another completion. Appeals
	// already claimed the rejection in this serializable transaction and
	// use a scoped conditional save, without general creator read access.
	if appeal.is_none() {
		*attempt = Attempt::query()
			.filter(|row| {
				row.id.eq(attempt.id)
					& row.action_id.eq(attempt.action_id)
					& row.participant_id.eq(attempt.participant_id)
			})
			.one(connection)
			.await
			.map_err(db)?;
	}
	Ok(())
}

async fn settle_in_transaction(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &mut Attempt,
	appeal: Option<&super::moderation::AppealProofs>,
) -> rpc::Result<AttemptStatus> {
	lock_for_settlement(connection, attempt, appeal).await?;
	let prev_status = status_of(&attempt.status);
	if matches!(
		prev_status,
		AttemptStatus::Verified | AttemptStatus::CapacityReached
	) || (prev_status == AttemptStatus::Rejected && appeal.is_none())
	{
		return Ok(prev_status);
	}
	let mut action = ActionRow::query()
		.filter(|row| row.id.eq(attempt.action_id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let requirements = requirements(&action)?;
	if requirements
		.iter()
		.any(|r| r.kind == ActionRequirementKind::ExternalApp)
	{
		super::external::requirement(&requirements)?;
	}
	let found = required_proofs(connection, backend, attempt, appeal, &requirements).await?;
	let decisions = if let Some((_, latest)) = &found {
		super::abuse::authorize(connection, backend, latest).await?
	} else if place_refused(connection, backend, attempt, &requirements).await? {
		vec![Some(EvidenceDecisionStatus::Rejected)]
	} else {
		return Ok(prev_status);
	};
	let (proofs, latest) = found.unwrap_or_default();

	let now = Utc::now();
	let status = if decisions
		.iter()
		.any(|decision| decision == &Some(EvidenceDecisionStatus::Rejected))
	{
		attempt.rejection_code = Some("proof_rejected".to_owned());
		AttemptStatus::Rejected
	} else if decisions
		.iter()
		.any(|decision| decision != &Some(EvidenceDecisionStatus::Accepted))
	{
		waiting_for(connection, backend, attempt, &requirements, appeal).await?
	} else if super::catalogue::is_full(&action) {
		AttemptStatus::CapacityReached
	} else if super::review::hold_for_payout(connection, backend, attempt, &latest).await? {
		AttemptStatus::PendingReview
	} else {
		if appeal.is_none() {
			super::moderation::check_safety(connection, attempt).await?;
		}
		action.verified_completions += 1;
		action.updated_at = now;
		action.save(connection).await.map_err(db)?;
		attempt.verified_at.get_or_insert(now);
		if attempt.reward_outcome.is_none() {
			attempt.reward_outcome =
				reserve_reward(connection, backend, &action, attempt, &proofs).await?;
		}
		AttemptStatus::Verified
	};
	status_name(status).clone_into(&mut attempt.status);
	attempt.submitted_at.get_or_insert(now);
	if let Some(appeal) = appeal {
		appeal.save_outcome(connection, attempt).await?;
	} else {
		attempt.save(connection).await.map_err(db)?;
	}

	if prev_status != status && matches!(status, AttemptStatus::Verified | AttemptStatus::Rejected)
	{
		notify_attempt_outcome(connection, backend, &action, attempt).await?;
	}
	if matches!(
		status,
		AttemptStatus::Verified | AttemptStatus::Rejected | AttemptStatus::CapacityReached
	) && last_act_at(connection, &proofs)
		.await?
		.is_some_and(|at| now - at >= STILL_LOOKING)
	{
		result_mail::due(connection, attempt.participant_id)
			.await
			.map_err(db)?;
	}
	Ok(status)
}

/// Every proof the attempt needs with its newest decision, or `None` while one
/// is still missing.
pub(super) async fn required_proofs(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	appeal: Option<&super::moderation::AppealProofs>,
	requirements: &[ActionRequirementView],
) -> rpc::Result<Option<(Vec<Id<Evidence>>, Vec<Option<EvidenceDecision>>)>> {
	let mut proofs = Vec::new();
	let mut latest = Vec::new();
	for requirement in requirements
		.iter()
		.filter(|requirement| requirement.is_required)
	{
		let id = if let Some(appeal) = appeal {
			appeal
				.evidence_id(attempt.id, &requirement.id.to_string())
				.ok_or_else(|| rpc::Error::conflict("missingProof"))?
		} else {
			let Some(row) = evidence_for(connection, attempt, requirement).await? else {
				return Ok(None);
			};
			// Play refuses some phones whose own signature is genuine. That proof
			// never reaches Play's level, and still has to settle as refused.
			if latest_decision(connection, row.id).await? != Some(EvidenceDecisionStatus::Rejected)
				&& !proof_matches(backend, requirement.kind, &row.kind, &row.provenance_level)
			{
				return Err(rpc::Error::conflict("reviewClosed"));
			}
			row.id
		};
		// A reviewer or appeal may change a content decision, never the binding.
		if requirement.kind != ActionRequirementKind::ExternalApp
			&& !allows_unsigned_capture(backend)
			&& !has_bound_capture(connection, attempt, requirement, id).await?
		{
			return Err(rpc::Error::conflict("reviewClosed"));
		}
		proofs.push(id);
		latest.push(super::review::decision_on_proof(connection, id).await?);
	}
	Ok(Some((proofs, latest)))
}

/// Whether a place check that the attempt needs was refused for good. Nothing
/// can change that, so the person isn't asked for the proof still missing.
async fn place_refused(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	requirements: &[ActionRequirementView],
) -> rpc::Result<bool> {
	for requirement in requirements.iter().filter(|requirement| {
		requirement.is_required && requirement.kind == ActionRequirementKind::Location
	}) {
		let Some(proof) = evidence_for(connection, attempt, requirement).await? else {
			continue;
		};
		if latest_decision(connection, proof.id).await? == Some(EvidenceDecisionStatus::Rejected)
			&& proof_matches(
				backend,
				requirement.kind,
				&proof.kind,
				&proof.provenance_level,
			)
			&& (allows_unsigned_capture(backend)
				|| has_bound_capture(connection, attempt, requirement, proof.id).await?)
		{
			return Ok(true);
		}
	}
	Ok(false)
}

/// Queues what partner Apps hear about a settled attempt. An attempt that
/// answers one App's request is only that App's to hear about.
pub(crate) async fn notify_attempt_outcome(
	connection: &impl Connection,
	backend: &Backend,
	action: &ActionRow,
	attempt: &Attempt,
) -> Result<(), rpc::Error> {
	if super::verification_requests::attempt_settled(connection, backend, attempt).await? {
		return Ok(());
	}
	crate::events::attempt_settled(connection, action, attempt).await
}

/// When the server stored the last of `proofs`, or `None` without any.
///
/// Proof is stored once, with its digest, and never replaced, so this is when
/// the server had what the decision rests on. `captured_at` can come from the
/// phone, and the attempt's own `submitted_at` is when it was first settled.
/// Read by id: a creator answering an appeal has no general access to proof.
pub(super) async fn proof_received_at(
	connection: &impl Read,
	proofs: &[Id<Evidence>],
) -> rpc::Result<Option<DateTime<Utc>>> {
	latest_of(
		connection,
		proofs,
		"SELECT submitted_at FROM evidence WHERE id = $1",
	)
	.await
}

/// When somebody last did something for `proofs`, or `None` without any.
///
/// For most proof that's when it was stored. An App's is stored when the App
/// answers, so if they asked for it, this is when they last asked.
async fn last_act_at(
	connection: &impl Read,
	proofs: &[Id<Evidence>],
) -> rpc::Result<Option<DateTime<Utc>>> {
	latest_of(
		connection,
		proofs,
		"SELECT COALESCE(
			 (SELECT MAX(asked.created_at) FROM verily_app_pull_checks asked
			  WHERE asked.attempt_id = proof.attempt_id
			  AND asked.requirement_id = proof.requirement_key),
			 proof.submitted_at)
		 FROM evidence proof WHERE proof.id = $1",
	)
	.await
}

/// The latest of the times that `time_of` reads, one for each of `proofs`.
async fn latest_of(
	connection: &impl Read,
	proofs: &[Id<Evidence>],
	time_of: &str,
) -> rpc::Result<Option<DateTime<Utc>>> {
	let mut latest = None;
	for proof in proofs {
		let rows = connection
			.fetch(Statement::new(time_of, vec![Value::Uuid(proof.uuid())]))
			.await
			.map_err(db)?;
		let Some([time]) = rows.first().map(Vec::as_slice) else {
			return Err(rpc::Error::retry("backendUnavailable"));
		};
		let time = DateTime::<Utc>::from_value(time.clone()).map_err(|error| db(error.into()))?;
		latest = latest.max(Some(time));
	}
	Ok(latest)
}

/// Stored outcomes of an attempt that won no payout.
pub(super) const POOL_EMPTY: &str = "pool_empty";
pub(super) const ACCOUNT_LIMIT: &str = "account_limit";
pub(super) const POOL_CLOSED: &str = "pool_closed";

/// Reserves the payout index a verified attempt earned, in this transaction,
/// under the pool row `verily_rewards` updates. A retry gets the same index.
/// The store decides, under that lock, whether `proofs` arrived in time.
async fn reserve_reward(
	connection: &impl Connection,
	backend: &Backend,
	action: &ActionRow,
	attempt: &Attempt,
	proofs: &[Id<Evidence>],
) -> Result<Option<String>, rpc::Error> {
	let Some(pool) = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action.id))
		.first(connection)
		.await
		.map_err(db)?
	else {
		return Ok(None);
	};
	// An action that requires no proof is only as early as this decision.
	let received_at = proof_received_at(connection, proofs)
		.await?
		.unwrap_or_else(Utc::now);
	match verily_rewards::store::reserve_payout(
		connection,
		&backend.rewards,
		pool.chain_pool_id,
		attempt.id.uuid(),
		attempt.participant_id.uuid(),
		received_at,
	)
	.await
	{
		Ok(_) => Ok(Some("won".to_owned())),
		Err(RewardsError::Reward(RewardProblem::PoolEnded)) => Ok(Some(POOL_CLOSED.to_owned())),
		Err(RewardsError::Conflict("accountLimitReached")) => Ok(Some(ACCOUNT_LIMIT.to_owned())),
		Err(RewardsError::Conflict("poolEmpty")) => Ok(Some(POOL_EMPTY.to_owned())),
		Err(error) => Err(into_rpc(error)),
	}
}

pub(super) async fn latest_decision(
	connection: &impl Read,
	evidence: Id<Evidence>,
) -> Result<Option<EvidenceDecisionStatus>, rpc::Error> {
	Ok(decision_history(evidence)
		.first(connection)
		.await
		.map_err(db)?
		.and_then(|decision| decision_status(&decision.status)))
}

pub(super) fn decision_history(evidence: Id<Evidence>) -> leptoskit_db::Query<EvidenceDecision> {
	decisions_on([evidence])
}

/// Every decision on any of these proofs, the newest first.
pub(super) fn decisions_on(
	evidence: impl IntoIterator<Item = Id<Evidence>>,
) -> leptoskit_db::Query<EvidenceDecision> {
	EvidenceDecision::query()
		.filter(|row| row.evidence_id.in_list(evidence))
		.order_by(|row| row.created_at.desc())
		// Timestamps have millisecond precision. UUIDv7 breaks same-tick ties.
		.order_by(|row| row.id.desc())
}

pub(crate) async fn record_decision(
	connection: &impl Connection,
	evidence: Id<Evidence>,
	status: EvidenceDecisionStatus,
	verifier_type: &str,
	reason_code: &str,
	reviewed_by: Option<Id<AuthAccount>>,
	summary: &str,
) -> Result<(), rpc::Error> {
	NewEvidenceDecision {
		evidence_id: evidence,
		status: decision_name(status).to_owned(),
		verifier_type: verifier_type.to_owned(),
		reason_code: reason_code.to_owned(),
		summary: summary.to_owned(),
		reviewed_by,
	}
	.insert(connection)
	.await
	.map_err(db)?;
	Ok(())
}

pub(super) const fn decision_name(status: EvidenceDecisionStatus) -> &'static str {
	match status {
		EvidenceDecisionStatus::Accepted => "accepted",
		EvidenceDecisionStatus::Rejected => "rejected",
		EvidenceDecisionStatus::ManualReview => "manual_review",
	}
}

pub(super) fn decision_status(value: &str) -> Option<EvidenceDecisionStatus> {
	match value {
		"accepted" => Some(EvidenceDecisionStatus::Accepted),
		"rejected" => Some(EvidenceDecisionStatus::Rejected),
		"manual_review" => Some(EvidenceDecisionStatus::ManualReview),
		_ => None,
	}
}

pub(super) const fn status_name(status: AttemptStatus) -> &'static str {
	match status {
		AttemptStatus::CollectingEvidence => "collecting_evidence",
		AttemptStatus::Verifying => "verifying",
		AttemptStatus::PendingReview => "pending_review",
		AttemptStatus::Verified => "verified",
		AttemptStatus::Rejected => "rejected",
		AttemptStatus::CapacityReached => "capacity_reached",
	}
}

/// An unknown stored status is never shown as progress.
pub(super) fn status_of(value: &str) -> AttemptStatus {
	match value {
		"collecting_evidence" => AttemptStatus::CollectingEvidence,
		"verifying" => AttemptStatus::Verifying,
		"pending_review" => AttemptStatus::PendingReview,
		"verified" => AttemptStatus::Verified,
		"capacity_reached" => AttemptStatus::CapacityReached,
		_ => AttemptStatus::Rejected,
	}
}

/// The signed-in person's own attempt. Anyone else's is not found.
pub(super) async fn owned_attempt(
	connection: &impl Read,
	participant: Id<AuthAccount>,
	attempt_id: &str,
) -> Result<Attempt, rpc::Error> {
	let id = Id::<Attempt>::from_uuid(parse_id(attempt_id)?);
	Attempt::query()
		.filter(|row| row.id.eq(id) & row.participant_id.eq(participant))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

/// The caller's attempt, still collecting proof for a live action, and the
/// requirement of that action's revision it names.
pub(super) async fn open_attempt(
	connection: &impl Read,
	participant: Id<AuthAccount>,
	attempt_id: &str,
	requirement_id: &str,
) -> Result<(Attempt, ActionRow, ActionRequirementView), rpc::Error> {
	let attempt = owned_attempt(connection, participant, attempt_id).await?;
	if status_of(&attempt.status) != AttemptStatus::CollectingEvidence {
		return Err(rpc::Error::invalid("attemptClosed"));
	}
	let action = ActionRow::query()
		.filter(|row| row.id.eq(attempt.action_id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if !accepts_proof(&action, Utc::now())
		|| is_action_safety_held(connection, &action.id.to_string()).await?
	{
		return Err(rpc::Error::invalid("actionUnavailable"));
	}
	if action.status == name(&ActionDefinitionStatus::Private)
		&& !super::verification_requests::app_still_asks(connection, &attempt).await?
	{
		return Err(rpc::Error::invalid("actionUnavailable"));
	}
	let requirement_id = parse_id(requirement_id)?;
	let requirement = requirements(&action)?
		.into_iter()
		.find(|requirement| requirement.id == requirement_id)
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	// No live submission, including a bare digest, can stand in for an app.
	if requirement.kind == ActionRequirementKind::ExternalApp {
		return Err(rpc::Error::invalid("externalProof"));
	}
	Ok((attempt, action, requirement))
}

pub(super) async fn evidence_for(
	connection: &impl Read,
	attempt: &Attempt,
	requirement: &ActionRequirementView,
) -> Result<Option<Evidence>, rpc::Error> {
	let key = requirement.id.to_string();
	Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id) & row.requirement_key.eq(key))
		.first(connection)
		.await
		.map_err(db)
}

/// The first required proof, in the action's order, that has no evidence or
/// can still be signed.
async fn first_unfinished_required<'a>(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	requirements: &'a [ActionRequirementView],
) -> Result<Option<&'a ActionRequirementView>, rpc::Error> {
	let now = Utc::now();
	for requirement in requirements
		.iter()
		.filter(|requirement| requirement.is_required)
	{
		if !is_finished(connection, backend, attempt, requirement, now).await? {
			return Ok(Some(requirement));
		}
	}
	Ok(None)
}

/// Whether the server has this proof and no longer waits for its signature.
pub(super) async fn is_finished(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	requirement: &ActionRequirementView,
	now: DateTime<Utc>,
) -> rpc::Result<bool> {
	let Some(evidence) = evidence_for(connection, attempt, requirement).await? else {
		return Ok(false);
	};
	Ok(!stored_window(connection, backend, attempt, &evidence, now)
		.await?
		.is_some_and(|(_, stored)| stored.needs_signature))
}

/// A word that is live, or the one proof is bound to; otherwise a new word
/// from `verily_verification`'s list.
async fn issue_word(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &Attempt,
	requirement: &ActionRequirementView,
	now: DateTime<Utc>,
) -> Result<String, rpc::Error> {
	let requirement_key = requirement.id.to_string();
	let issued = SpokenChallengeRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id) & row.requirement_id.eq(requirement_key.clone())
		})
		.order_by(|row| row.issued_at.desc())
		.all(connection)
		.await
		.map_err(db)?;
	if let Some(bound) = issued.iter().find(|row| row.bound_at.is_some()) {
		return Ok(bound.word.clone());
	}
	let live = issued
		.iter()
		.find(|row| row.expires_at > now)
		.map(|row| SpokenChallenge {
			word: row.word.clone(),
			issued_at: row.issued_at,
			expires_at: row.expires_at,
		});
	let count = u32::try_from(issued.len()).unwrap_or(u32::MAX);
	let entropy = u64::from_le_bytes(Uuid::new_v4().as_bytes()[..8].try_into().unwrap_or([0; 8]));
	let challenge = backend
		.verification
		.issue_spoken_challenge(live.as_ref(), count, entropy, now)
		.map_err(|_| rpc::Error::conflict("challengesUsed"))?;
	if live.as_ref() != Some(&challenge) {
		NewSpokenChallengeRow {
			attempt_id: attempt.id,
			participant_id: attempt.participant_id,
			requirement_id: requirement_key,
			word: challenge.word.clone(),
			issued_at: challenge.issued_at,
			expires_at: challenge.expires_at,
			bound_at: None,
		}
		.insert(connection)
		.await
		.map_err(db)?;
	}
	Ok(challenge.word)
}

/// The live, unbound word for this proof.
pub(super) async fn live_word(
	connection: &impl Read,
	attempt: &Attempt,
	requirement_key: &str,
	at: DateTime<Utc>,
) -> Result<Option<SpokenChallengeRow>, rpc::Error> {
	SpokenChallengeRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt.id)
				& row.requirement_id.eq(requirement_key.to_owned())
				& row.bound_at.is_null()
				& row.issued_at.lte(at)
				& row.expires_at.gt(at)
		})
		.order_by(|row| row.issued_at.desc())
		.first(connection)
		.await
		.map_err(db)
}

/// Media goes through the verification checks. A model runs only when the
/// guard is confirmed, a budget is approved, and this server has issued a URL
/// for the immutable version. A digest alone has none of those, so a person
/// reviews. Other proof has no observation here.
fn proof_decision(
	backend: &Backend,
	requirement: &ActionRequirementView,
) -> (
	EvidenceDecisionStatus,
	&'static str,
	&'static str,
	&'static str,
) {
	if !is_media(requirement.kind) {
		return (
			EvidenceDecisionStatus::ManualReview,
			"manual-review-fallback",
			"observation_unavailable",
			"",
		);
	}
	let proof = media_proof(requirement);
	let decided = match backend.verification.assess_media(&proof) {
		verily_verification::openrouter::Outcome::Decided(assessment)
		| verily_verification::openrouter::Outcome::Unanswered { assessment, .. } => assessment.decision,
		verily_verification::openrouter::Outcome::Unreadable { .. } => {
			verily_verification::council::manual_review()
		}
	};
	(
		decided.status,
		decided.verifier_type,
		decided.reason_code,
		decided.summary,
	)
}

fn media_proof(
	requirement: &ActionRequirementView,
) -> verily_verification::openrouter::MediaProof<'_> {
	verily_verification::openrouter::MediaProof {
		verification_prompt: requirement.verification_prompt.as_deref(),
		policy: requirement
			.verification_policy
			.unwrap_or(ActionVerificationPolicy::SingleModel),
		kind: match requirement.kind {
			ActionRequirementKind::Photo => verily_verification::openrouter::MediaKind::Photo,
			ActionRequirementKind::Audio => verily_verification::openrouter::MediaKind::Audio,
			_ => verily_verification::openrouter::MediaKind::Video,
		},
		mime_type: "",
		duration_seconds: None,
		min_duration_seconds: seconds(requirement.min_duration_seconds),
		max_duration_seconds: seconds(requirement.max_duration_seconds),
		minimum_confidence: requirement.min_confidence.unwrap_or(MIN_CONFIDENCE),
		spoken_word: None,
		media: None,
	}
}

fn seconds(value: Option<i64>) -> Option<u32> {
	u32::try_from(value.unwrap_or(0))
		.ok()
		.filter(|seconds| *seconds > 0)
}

pub(super) fn proof_matches(
	backend: &Backend,
	required_kind: ActionRequirementKind,
	kind: &str,
	level: &str,
) -> bool {
	answers(required_kind, kind)
		// Partner milestones come from the server's confirmation worker.
		&& (required_kind == ActionRequirementKind::ExternalApp
			|| allows_unsigned_capture(backend)
			|| matches!(level, "play_integrity_verified" | "secure_enclave_attested")
			|| (level == "hardware_attested" && backend.play_integrity.is_none()))
}

/// Whether stored proof is of the kind a requirement asks for. An App's
/// confirmation is stored as `external_app`, unlike the requirement's own
/// `externalApp`.
pub(super) fn answers(required: ActionRequirementKind, stored: &str) -> bool {
	stored == name(&required)
		|| (required == ActionRequirementKind::ExternalApp && stored == "external_app")
}

/// Whether this proof came through the phone and the capture window it claims.
/// Settlement insists on the same of every required proof.
pub(super) async fn attested(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	requirement: &ActionRequirementView,
	proof: &Evidence,
) -> rpc::Result<bool> {
	Ok(proof_matches(
		backend,
		requirement.kind,
		&proof.kind,
		&proof.provenance_level,
	) && (allows_unsigned_capture(backend)
		|| has_bound_capture(connection, attempt, requirement, proof.id).await?))
}

/// Rebuild the verified manifest before settlement. Older provenance labels
/// alone cannot establish which window was signed. A reviewer or creator has
/// no general read access to a participant's windows.
async fn has_bound_capture(
	connection: &impl Read,
	attempt: &Attempt,
	requirement: &ActionRequirementView,
	evidence_id: Id<Evidence>,
) -> rpc::Result<bool> {
	let key = requirement.id.to_string();
	let rows = Statement::new(
		"SELECT e.sha256_digest, e.capture_manifest, w.challenge
		 FROM evidence e JOIN capture_windows w ON w.attempt_id = e.attempt_id
		 AND w.requirement_id = e.requirement_key AND w.sha256_digest = e.sha256_digest
		 WHERE e.id = $1 AND e.attempt_id = $2 AND e.requirement_key = $3 AND e.kind = $4
		 AND w.participant_id = $5 AND w.consumed_at IS NOT NULL
		 AND w.consumed_at >= w.opened_at AND w.consumed_at < w.expires_at
		 AND e.capture_signature IS NOT NULL AND e.capture_signature <> ''",
		vec![
			Value::Uuid(evidence_id.uuid()),
			Value::Uuid(attempt.id.uuid()),
			Value::Text(key.clone()),
			Value::Text(name(&requirement.kind)),
			Value::Uuid(attempt.participant_id.uuid()),
		],
	)
	.reads::<Evidence>()
	.reads::<CaptureWindowRow>()
	.fetch(connection)
	.await
	.map_err(db)?;
	let [row] = rows.as_slice() else {
		return Ok(false);
	};
	let [
		Value::Text(digest),
		Value::Text(saved),
		Value::Text(challenge),
	] = row.as_slice()
	else {
		return Ok(false);
	};
	let attempt_id = attempt.id.to_string();
	let Ok(request) =
		verily_shared::capture_integrity_request_hash(&attempt_id, &key, challenge, digest)
	else {
		return Ok(false);
	};
	let Ok(manifest) =
		verily_shared::capture_provenance_manifest(&attempt_id, &key, &request, digest)
	else {
		return Ok(false);
	};
	let expected = STANDARD.encode(manifest);
	if requirement.kind == ActionRequirementKind::Location {
		return Ok(
			serde_json::from_str::<SignedLocation>(saved).is_ok_and(|location| {
				location.manifest_b64 == expected
					&& verily_shared::sha256_hex(location.observation.as_bytes()) == *digest
			}),
		);
	}
	Ok(saved == &expected)
}

pub(super) const fn is_media(kind: ActionRequirementKind) -> bool {
	matches!(
		kind,
		ActionRequirementKind::Photo | ActionRequirementKind::Video | ActionRequirementKind::Audio
	)
}

fn op_error(error: &OpError) -> rpc::Error {
	match error {
		OpError::Unavailable => rpc::Error::retry("verificationUnavailable"),
		OpError::Refused => rpc::Error::invalid("invalidRequest"),
	}
}
