//! Signed receipts: what an App learns about its verification request.
//!
//! A receipt says only what Verily established. It never holds coordinates,
//! storage paths, account ids, or a download link. See `docs/platform.md`.

use chrono::DateTime;
use chrono::Utc;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use serde_json::json;
use verily_api::AttemptStatus;
use verily_api::VerificationRequestKind;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::EvidenceDecisionStatus;

use super::Backend;
use super::attempts::attested;
use super::attempts::decision_history;
use super::attempts::decision_status;
use super::attempts::evidence_for;
use super::attempts::status_of;
use super::db;
use super::requirements;
use super::verification_requests::kind_of;
use crate::events::timestamp;
use crate::partner_http::ReceiptSigner;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;
use crate::schema::VerificationRequestRow;

const ISSUER: &str = "https://verily.fun";

const PASSED: &str = "passed";
const FAILED: &str = "failed";
const NOT_CHECKED: &str = "notChecked";

/// Verifiers that judge what a capture shows. Another one can refuse proof
/// for a different reason, which says nothing about the content.
const CONTENT_VERIFIERS: [&str; 5] = [
	"openrouter",
	"cloud-ai-media",
	"human-review",
	"appeal-review",
	"mediapipe-local-check",
];

/// One piece of proof and every decision on it, newest first.
struct Proof {
	evidence: Evidence,
	decisions: Vec<EvidenceDecision>,
	/// A capture window Verily opened holds the digest of these exact bytes.
	live: bool,
	/// A word Verily picked belongs to this recording.
	word: bool,
	/// The proof came through the phone and the capture window it claims.
	attested: bool,
}

impl Proof {
	fn outcome(&self) -> Option<EvidenceDecisionStatus> {
		decision_status(&self.decisions.first()?.status)
	}

	fn accepted(&self) -> bool {
		self.outcome() == Some(EvidenceDecisionStatus::Accepted)
	}
}

/// The proof an App asked for, and where it was made.
#[derive(Default)]
struct Proofs {
	primary: Option<Proof>,
	/// The check-in, when it is a step of its own.
	place: Option<Proof>,
}

/// Whether an App gets no result yet. `held` is whether staff hold the attempt:
/// until they have decided, neither a receipt nor the recording leaves Verily,
/// whatever was decided before.
pub(crate) fn is_waiting(
	request: &VerificationRequestRow,
	attempt: Option<&Attempt>,
	held: bool,
) -> bool {
	match (request.status.as_str(), attempt) {
		("open", _) | ("accepted", None) => true,
		("accepted" | "completed", Some(attempt)) => {
			held || attempt.status == "collecting_evidence"
		}
		_ => false,
	}
}

/// The receipt's status. Everything but `pendingReview` is final, unless an
/// appeal changes a rejection.
pub(crate) fn status(request: &VerificationRequestRow, attempt: Option<&Attempt>) -> &'static str {
	match request.status.as_str() {
		"declined" => "declined",
		"expired" => "expired",
		_ => match attempt.map(|attempt| status_of(&attempt.status)) {
			Some(AttemptStatus::Verified) => "verified",
			Some(AttemptStatus::Rejected | AttemptStatus::CapacityReached) => "rejected",
			_ => "pendingReview",
		},
	}
}

/// Signs what Verily knows about this request now.
pub(crate) async fn sign(
	connection: &impl Read,
	backend: &Backend,
	signer: &ReceiptSigner,
	request: &VerificationRequestRow,
	attempt: Option<&Attempt>,
	now: DateTime<Utc>,
) -> rpc::Result<String> {
	// A request that was declined or ran out shares nothing about its proof.
	let proofs = match attempt {
		Some(attempt) if !matches!(request.status.as_str(), "declined" | "expired") => {
			load(connection, backend, attempt).await?
		}
		_ => Proofs::default(),
	};
	Ok(signer.sign_jws(&claims(request, status(request, attempt), &proofs, now)))
}

/// The proof the App may download: media of an answered request, when it
/// asked for a copy and the person accepted that.
pub(crate) async fn shared_media(
	connection: &impl Read,
	request: &VerificationRequestRow,
	attempt: Option<&Attempt>,
) -> rpc::Result<Option<(Evidence, ActionRequirementKind)>> {
	let (Some(attempt), true) = (attempt, request.share_evidence) else {
		return Ok(None);
	};
	if matches!(request.status.as_str(), "declined" | "expired") {
		return Ok(None);
	}
	let Some(rule) = rules(connection, attempt)
		.await?
		.into_iter()
		.find(|rule| rule.is_required)
	else {
		return Ok(None);
	};
	Ok(evidence_for(connection, attempt, &rule)
		.await?
		.map(|evidence| (evidence, rule.kind)))
}

async fn rules(
	connection: &impl Read,
	attempt: &Attempt,
) -> rpc::Result<Vec<ActionRequirementView>> {
	let action = ActionRow::get(connection, attempt.action_id)
		.await
		.map_err(db)?;
	requirements(&action)
}

async fn load(connection: &impl Read, backend: &Backend, attempt: &Attempt) -> rpc::Result<Proofs> {
	let mut proofs = Proofs::default();
	for rule in rules(connection, attempt).await? {
		let proof = proof(connection, backend, attempt, &rule).await?;
		if rule.is_required {
			proofs.primary = proof;
		} else {
			proofs.place = proof;
		}
	}
	Ok(proofs)
}

async fn proof(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	rule: &ActionRequirementView,
) -> rpc::Result<Option<Proof>> {
	let Some(evidence) = evidence_for(connection, attempt, rule).await? else {
		return Ok(None);
	};
	let decisions = decision_history(evidence.id)
		.all(connection)
		.await
		.map_err(db)?;
	// Windows and words are readable only by the participant, and a reviewer's
	// decision signs a receipt too. Only their existence is used.
	let exists = async |query: &'static str| {
		connection
			.fetch(Statement::new(query, vec![Value::Uuid(evidence.id.uuid())]))
			.await
			.map(|rows| !rows.is_empty())
			.map_err(db)
	};
	let live = exists(
		"SELECT 1 FROM evidence e JOIN capture_windows w ON w.attempt_id = e.attempt_id
		 AND w.requirement_id = e.requirement_key AND w.sha256_digest = e.sha256_digest
		 WHERE e.id = $1 AND w.consumed_at IS NOT NULL LIMIT 1",
	)
	.await?;
	let word = exists(
		"SELECT 1 FROM evidence e JOIN spoken_challenges c ON c.attempt_id = e.attempt_id
		 AND c.requirement_id = e.requirement_key
		 WHERE e.id = $1 AND c.bound_at IS NOT NULL LIMIT 1",
	)
	.await?;
	let attested = attested(connection, backend, attempt, rule, &evidence).await?;
	Ok(Some(Proof {
		evidence,
		decisions,
		live,
		word,
		attested,
	}))
}

fn claims(
	request: &VerificationRequestRow,
	status: &str,
	proofs: &Proofs,
	now: DateTime<Utc>,
) -> serde_json::Value {
	let mut claims = json!({
		"iss": ISSUER,
		"aud": request.app_id.to_string(),
		"jti": request.id.to_string(),
		"iat": now.timestamp(),
		"kind": request.kind,
		"status": status,
		"checks": checks(request, proofs),
	});
	// The App is never told who turned it down.
	if status != "declined"
		&& let Some(subject) = &request.subject
	{
		claims["sub"] = subject.as_str().into();
	}
	if let Some(Proof { evidence, .. }) = &proofs.primary {
		// When it arrived. Verily knows no exact moment for a recording, only
		// that it was made inside the capture window before this.
		claims["submittedAt"] = timestamp(evidence.submitted_at).into();
		if kind_of(request) != VerificationRequestKind::Location {
			claims["evidence"] = json!({
				"sha256": evidence.sha256_digest,
				"mimeType": evidence.mime_type,
			});
		}
	}
	claims
}

fn checks(request: &VerificationRequestRow, proofs: &Proofs) -> serde_json::Value {
	let primary = proofs.primary.as_ref();
	let level = primary.map_or("", |proof| proof.evidence.provenance_level.as_str());
	let passed = |passed: bool| if passed { PASSED } else { NOT_CHECKED };
	// Bytes someone sent before were not captured for this request.
	let replayed = primary
		.and_then(|proof| proof.decisions.first())
		.is_some_and(|decision| decision.reason_code == "abuse_evidence_replay");
	let location = kind_of(request) == VerificationRequestKind::Location;
	let media = primary.filter(|_| !location);
	json!({
		"liveCapture": if replayed {
			FAILED
		} else {
			passed(primary.is_some_and(|proof| proof.live))
		},
		"deviceIntegrity": passed(level == "play_integrity_verified"),
		"captureSignature": passed(matches!(
			level,
			"play_integrity_verified" | "hardware_attested" | "secure_enclave_attested"
		)),
		"place": place(if location { primary } else { proofs.place.as_ref() }),
		"liveChallenge": media.map_or(NOT_CHECKED, live_challenge),
		"content": media
			.filter(|_| request.checks_content)
			.map_or(NOT_CHECKED, content),
	})
}

/// A check-in beside another proof is optional, so nothing has refused one
/// that no phone vouches for. The App is not told where it claims to be.
fn place(proof: Option<&Proof>) -> &'static str {
	let Some(proof) = proof.filter(|proof| proof.attested) else {
		return NOT_CHECKED;
	};
	proof
		.decisions
		.iter()
		.find_map(|decision| match decision.reason_code.as_str() {
			"inside_geofence" => Some("inside"),
			"outside_geofence" => Some("outside"),
			// The place matched, and a person then accepted how they got there.
			"location_travel_needs_review" if proof.accepted() => Some("inside"),
			_ => None,
		})
		.unwrap_or(NOT_CHECKED)
}

fn live_challenge(proof: &Proof) -> &'static str {
	let unheard = proof
		.decisions
		.first()
		.is_some_and(|decision| decision.reason_code == "spoken_challenge_not_heard");
	match proof.outcome() {
		_ if !proof.word => NOT_CHECKED,
		Some(EvidenceDecisionStatus::Accepted) => PASSED,
		Some(EvidenceDecisionStatus::Rejected) if unheard => FAILED,
		_ => NOT_CHECKED,
	}
}

fn content(proof: &Proof) -> &'static str {
	let judged = proof.decisions.first().is_some_and(|decision| {
		decision.reason_code != "spoken_challenge_not_heard"
			&& CONTENT_VERIFIERS
				.iter()
				.any(|verifier| decision.verifier_type.starts_with(verifier))
	});
	match proof.outcome() {
		Some(EvidenceDecisionStatus::Accepted) => PASSED,
		Some(EvidenceDecisionStatus::Rejected) if judged => FAILED,
		_ => NOT_CHECKED,
	}
}
