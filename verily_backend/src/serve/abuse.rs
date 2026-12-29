//! Runs the rules in [`verily_verification::abuse`] on stored proof.
//!
//! Media and motion are checked as they are handed in, before a model is paid
//! or a person is asked to look at them. All proof is checked again just before
//! its attempt verifies, once the phone's signature is in, unless a Verily
//! reviewer already accepted it. A failure here fails the transaction, so
//! nothing verifies without an answer.

use std::collections::HashMap;

use chrono::DateTime;
use hmac::Hmac;
use hmac::Mac;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Column;
use leptoskit_db::Connection;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use sha2::Sha256;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionRequirementKind;
use verily_shared::EvidenceDecisionStatus;
use verily_verification::abuse;
use verily_verification::abuse::Assessment;
use verily_verification::abuse::Candidate;
use verily_verification::abuse::Disposition;
use verily_verification::abuse::Observation;
use verily_verification::abuse::PlaceCell;
use verily_verification::abuse::Signal;

use super::Backend;
use super::attempts::decision_status;
use super::attempts::observed_location;
use super::attempts::record_decision;
use super::db;
use super::name;
use super::review::decided_by_reviewer;
use crate::schema::AbuseAssessmentRow;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;
use crate::schema::NewAbuseAssessmentRow;

/// Names the gate on a decision. An appeal cannot waive it.
const VERIFIER: &str = "abuse-risk";
const REVIEW_REASON: &str = "abuse_review_required";

/// The secret behind the keys of stored assessments, so a row names neither
/// the proof nor the attempt it is about.
pub struct AbuseGate {
	secret: Vec<u8>,
}

impl AbuseGate {
	const MODE: &str = "VERILY_ABUSE_RUNTIME_MODE";
	const SECRET: &str = "VERILY_ABUSE_RISK_SALT";
	/// The value the test profile in `monosecret.toml` publishes.
	const PUBLIC_SECRET: &str = "public-test-only-abuse-risk-salt";

	/// Reads the gate's settings. Production enforces it unless told not to,
	/// development runs it only when asked, and a gate that is on needs its
	/// own secret of at least 32 bytes.
	pub(super) fn configured(
		env: &HashMap<String, String>,
		production: bool,
	) -> Result<Option<Self>, &'static str> {
		let value = |name| env.get(name).map_or("", |value: &String| value.trim());
		let enforced = match value(Self::MODE) {
			"" => production,
			"enforced" => true,
			"disabled" => false,
			_ => return Err("VERILY_ABUSE_RUNTIME_MODE must be enforced or disabled"),
		};
		if !enforced {
			if production {
				tracing::warn!("the abuse gate is off; replayed proof will not be refused");
			}
			return Ok(None);
		}
		let secret = value(Self::SECRET);
		if secret.len() < 32 || (production && secret == Self::PUBLIC_SECRET) {
			return Err("VERILY_ABUSE_RISK_SALT must be a secret of at least 32 bytes");
		}
		Ok(Some(Self::new(secret)))
	}

	#[must_use]
	pub fn new(secret: impl Into<Vec<u8>>) -> Self {
		Self {
			secret: secret.into(),
		}
	}

	/// The same proof in the same phase always has the same key, so a retry
	/// finds the answer it was given before.
	///
	/// # Panics
	///
	/// Never: HMAC-SHA256 takes a key of any length.
	fn assessment_key(&self, phase: Phase, evidence: Id<Evidence>) -> String {
		let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC takes any key");
		mac.update(format!("{}\n{}\n{evidence}", abuse::POLICY_VERSION, phase.name()).as_bytes());
		mac.finalize()
			.into_bytes()
			.iter()
			.fold(String::with_capacity(64), |mut hex, byte| {
				use std::fmt::Write;
				let _ = write!(hex, "{byte:02x}");
				hex
			})
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
	/// The proof was just stored. Its signature has not arrived yet.
	Submission,
	/// The attempt is about to verify, and a payout may be reserved.
	ValueAuthorization,
}

impl Phase {
	const fn name(self) -> &'static str {
		match self {
			Self::Submission => "evidence_submission",
			Self::ValueAuthorization => "value_authorization",
		}
	}
}

/// Checks media or motion the moment it is stored. A replay or a hold replaces the
/// provisional decision, and with it the queued automatic check.
pub(super) async fn screen(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &Attempt,
	evidence: Id<Evidence>,
) -> rpc::Result<()> {
	let Some(gate) = &backend.abuse_gate else {
		return Ok(());
	};
	// Two people sending the same bytes at once must see each other. Settling
	// already holds this row, so both take their locks in the same order.
	if connection.dialect() == Dialect::Postgres {
		Statement::new(
			"SELECT id FROM actions WHERE id = $1 FOR NO KEY UPDATE",
			vec![Value::Uuid(attempt.action_id.uuid())],
		)
		.reads::<ActionRow>()
		.fetch(connection)
		.await
		.map_err(db)?;
	}
	block(connection, gate, evidence, Phase::Submission).await?;
	Ok(())
}

/// Takes the newest decision on every proof an attempt needs, and returns what
/// the attempt settles on.
///
/// Once all of them are accepted, the proof no Verily reviewer has looked at is
/// checked here first. A creator who overturns a rejection judges what the proof
/// shows, and never sees who else used it. A hold or a refusal joins the
/// decisions and stops the attempt.
pub(super) async fn authorize(
	connection: &impl Connection,
	backend: &Backend,
	latest: &[Option<EvidenceDecision>],
) -> rpc::Result<Vec<Option<EvidenceDecisionStatus>>> {
	let mut decisions: Vec<_> = latest
		.iter()
		.map(|row| row.as_ref().and_then(|row| decision_status(&row.status)))
		.collect();
	let Some(gate) = &backend.abuse_gate else {
		return Ok(decisions);
	};
	if decisions
		.iter()
		.any(|decision| *decision != Some(EvidenceDecisionStatus::Accepted))
	{
		return Ok(decisions);
	}
	for row in latest.iter().flatten() {
		if decided_by_reviewer(connection, row).await? {
			continue;
		}
		let blocked = block(connection, gate, row.evidence_id, Phase::ValueAuthorization).await?;
		decisions.extend(blocked.map(Some));
	}
	Ok(decisions)
}

/// Assesses one proof, and records the decision when it may not go ahead.
async fn block(
	connection: &impl Connection,
	gate: &AbuseGate,
	evidence: Id<Evidence>,
	phase: Phase,
) -> rpc::Result<Option<EvidenceDecisionStatus>> {
	let (status, reason, summary) = match assess(connection, gate, evidence, phase)
		.await
		.map_err(db)?
	{
		Disposition::Allow => return Ok(None),
		Disposition::ManualReview => (
			EvidenceDecisionStatus::ManualReview,
			REVIEW_REASON,
			"A person will check this proof.",
		),
		Disposition::Reject => (
			EvidenceDecisionStatus::Rejected,
			"abuse_evidence_replay",
			"This proof could not be accepted.",
		),
	};
	record_decision(
		connection, evidence, status, VERIFIER, reason, None, summary,
	)
	.await?;
	Ok(Some(status))
}

/// Returns the stored answer for this proof and phase, or works one out and
/// stores it.
async fn assess(
	connection: &impl Connection,
	gate: &AbuseGate,
	evidence: Id<Evidence>,
	phase: Phase,
) -> Result<Disposition, DbError> {
	let assessment_key = gate.assessment_key(phase, evidence);
	if let Some(stored) = AbuseAssessmentRow::query()
		.filter(|row| row.assessment_key.eq(assessment_key.clone()))
		.first(connection)
		.await?
	{
		return Ok(disposition_of(&stored.disposition));
	}
	let candidate = candidate(connection, evidence, phase).await?;
	let history = history(connection, evidence, &candidate.observation).await?;
	let Assessment {
		disposition,
		score,
		signals,
	} = abuse::assess(&candidate, &history);
	NewAbuseAssessmentRow {
		action_id: Id::from_uuid(candidate.observation.action),
		assessment_key,
		phase: phase.name().to_owned(),
		policy_version: abuse::POLICY_VERSION.to_owned(),
		disposition: disposition_name(disposition).to_owned(),
		score: i64::from(score),
		signals: signals
			.into_iter()
			.map(Signal::code)
			.collect::<Vec<_>>()
			.join(","),
	}
	.insert(connection)
	.await?;
	Ok(disposition)
}

const fn disposition_name(disposition: Disposition) -> &'static str {
	match disposition {
		Disposition::Allow => "allow",
		Disposition::ManualReview => "manual_review",
		Disposition::Reject => "reject",
	}
}

fn disposition_of(stored: &str) -> Disposition {
	match stored {
		"allow" => Disposition::Allow,
		"reject" => Disposition::Reject,
		_ => Disposition::ManualReview,
	}
}

/// What both queries below read about when, where and by whom a proof was
/// captured, in the order [`observation`] expects.
///
/// Only the key Google certified on an Android phone identifies hardware. An
/// iPhone's key belongs to one account and one install, so counting it would
/// find several phones where there is one.
const OBSERVED: &str = "e.attempt_id, a.participant_id, a.action_id,
	CASE WHEN e.capture_key_storage IN ('strongBox', 'trustedEnvironment')
		THEN e.capture_key_id END,
	CASE WHEN e.kind = 'location' THEN e.capture_manifest END,
	e.captured_at, e.submitted_at
	FROM evidence e JOIN attempts a ON a.id = e.attempt_id";

fn observation(row: &[Value]) -> Result<Observation, DbError> {
	let [
		attempt,
		account,
		action,
		device,
		place,
		captured_at,
		submitted_at,
	] = row
	else {
		return Err(missing());
	};
	Ok(Observation {
		attempt: Id::<Attempt>::from_value(attempt.clone())?.uuid(),
		account: Id::<AuthAccount>::from_value(account.clone())?.uuid(),
		action: Id::<ActionRow>::from_value(action.clone())?.uuid(),
		device: Option::from_value(device.clone())?,
		cell: Option::<String>::from_value(place.clone())?
			.as_deref()
			.and_then(observed_location)
			.and_then(|(latitude, longitude)| PlaceCell::containing(latitude, longitude)),
		captured_at: DateTime::from_value(captured_at.clone())?,
		submitted_at: DateTime::from_value(submitted_at.clone())?,
	})
}

fn missing() -> DbError {
	DbError::NotFound {
		table: "evidence".to_owned(),
	}
}

/// Reads one proof as the gate sees it. A creator settling an appeal has no
/// access of their own to it, and nothing read here leaves this module.
async fn candidate(
	connection: &impl Read,
	evidence: Id<Evidence>,
	phase: Phase,
) -> Result<Candidate, DbError> {
	let rows = connection
		.fetch(Statement::new(
			format!(
				"SELECT e.kind, e.provenance_level, e.storage_version_id, e.sha256_digest,
				 {OBSERVED} WHERE e.id = $1"
			),
			vec![Value::Uuid(evidence.uuid())],
		))
		.await?;
	let Some([kind, level, version, digest, observed @ ..]) = rows.first().map(Vec::as_slice)
	else {
		return Err(missing());
	};
	let kind = String::from_value(kind.clone())?;
	let version = Option::<String>::from_value(version.clone())?;
	let digest = Option::<String>::from_value(digest.clone())?;
	let is = |wanted: ActionRequirementKind| kind == name(&wanted);
	let media = is(ActionRequirementKind::Video)
		|| is(ActionRequirementKind::Photo)
		|| is(ActionRequirementKind::Audio);
	let motion = is(ActionRequirementKind::Motion);
	let observation = observation(observed)?;
	let replayed = match &digest {
		Some(digest) if media || motion => {
			replayed(connection, evidence, &observation, digest).await?
		}
		_ => false,
	};
	Ok(Candidate {
		replayed,
		// The partner's own key vouches for an app's confirmation, and a
		// signature arrives only after its proof is stored.
		capture_trusted: phase == Phase::Submission
			|| kind == "external_app"
			|| String::from_value(level.clone())? != "basic",
		evidence_sealed: match (media, motion) {
			(true, _) => digest.is_some() && version.is_some_and(|version| !version.is_empty()),
			(_, true) => digest.is_some(),
			_ => true,
		},
		observation,
	})
}

/// Whether these bytes already came in with another attempt, however long
/// ago. Only the later one is a replay, so copying someone's recording cannot
/// cost them their own proof.
async fn replayed(
	connection: &impl Read,
	evidence: Id<Evidence>,
	proof: &Observation,
	digest: &str,
) -> Result<bool, DbError> {
	let earlier = connection
		.fetch(Statement::new(
			"SELECT 1 FROM evidence
			 WHERE sha256_digest = $1 AND attempt_id <> $2
				AND (submitted_at < $3 OR (submitted_at = $3 AND id < $4))
			 LIMIT 1",
			vec![
				Value::Text(digest.to_owned()),
				Value::Uuid(proof.attempt),
				Value::Timestamp(proof.submitted_at),
				Value::Uuid(evidence.uuid()),
			],
		))
		.await?;
	Ok(!earlier.is_empty())
}

/// The proof that came in within a day of this one from the same account or
/// phone, and the check-ins for the same action at the same moment as this one, if it is one.
/// Reading a busy action's other proof would only use up the limit.
async fn history(
	connection: &impl Read,
	evidence: Id<Evidence>,
	proof: &Observation,
) -> Result<Vec<Observation>, DbError> {
	connection
		.fetch(Statement::new(
			format!(
				"SELECT {OBSERVED}
				 WHERE e.submitted_at BETWEEN $1 AND $2 AND e.id <> $3 AND (
					a.participant_id = $4
					OR (e.capture_key_id = $5
						AND e.capture_key_storage IN ('strongBox', 'trustedEnvironment'))
					OR (a.action_id = $6 AND e.kind = 'location'
						AND e.captured_at BETWEEN $7 AND $8)
				 )
				 ORDER BY e.submitted_at DESC LIMIT {}",
				abuse::HISTORY_LIMIT + 1
			),
			vec![
				Value::Timestamp(proof.submitted_at - abuse::HISTORY_WINDOW),
				Value::Timestamp(proof.submitted_at + abuse::HISTORY_WINDOW),
				Value::Uuid(evidence.uuid()),
				Value::Uuid(proof.account),
				proof.device.clone().map_or(Value::Null, Value::Text),
				proof
					.cell
					.map_or(Value::Null, |_| Value::Uuid(proof.action)),
				Value::Timestamp(proof.captured_at - abuse::SAME_MOMENT),
				Value::Timestamp(proof.captured_at + abuse::SAME_MOMENT),
			],
		))
		.await?
		.iter()
		.map(|row| observation(row))
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	const SECRET: &str = "0123456789abcdef0123456789abcdef";

	fn configured(settings: &[(&str, &str)], production: bool) -> Result<bool, &'static str> {
		let env = settings
			.iter()
			.map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
			.collect();
		AbuseGate::configured(&env, production).map(|gate| gate.is_some())
	}

	#[test]
	fn production_enforces_the_gate_unless_it_is_switched_off() {
		let secret = (AbuseGate::SECRET, SECRET);
		assert_eq!(configured(&[secret], true), Ok(true));
		assert_eq!(configured(&[secret], false), Ok(false));
		assert_eq!(configured(&[], false), Ok(false));
		assert_eq!(
			configured(&[(AbuseGate::MODE, "disabled")], true),
			Ok(false)
		);
		assert_eq!(
			configured(&[secret, (AbuseGate::MODE, " enforced ")], false),
			Ok(true)
		);
	}

	#[test]
	fn a_gate_without_its_own_secret_or_a_known_mode_stops_startup() {
		assert!(configured(&[], true).is_err());
		assert!(configured(&[(AbuseGate::MODE, "enforced")], false).is_err());
		assert!(configured(&[(AbuseGate::SECRET, "too short")], true).is_err());
		let public = (AbuseGate::SECRET, AbuseGate::PUBLIC_SECRET);
		assert!(configured(&[public], true).is_err());
		for mode in ["advisory", "off", "ENFORCED"] {
			let settings = [(AbuseGate::SECRET, SECRET), (AbuseGate::MODE, mode)];
			assert!(configured(&settings, true).is_err(), "{mode}");
			assert!(configured(&settings, false).is_err(), "{mode}");
		}
	}

	#[test]
	fn a_key_depends_on_the_proof_the_phase_and_the_secret() {
		let gate = AbuseGate::new(SECRET);
		let proof = Id::<Evidence>::new();
		let key = gate.assessment_key(Phase::Submission, proof);
		assert_eq!(key.len(), 64);
		assert_eq!(key, gate.assessment_key(Phase::Submission, proof));
		for other in [
			gate.assessment_key(Phase::ValueAuthorization, proof),
			gate.assessment_key(Phase::Submission, Id::new()),
			AbuseGate::new("another secret").assessment_key(Phase::Submission, proof),
		] {
			assert_ne!(key, other);
		}
	}
}
