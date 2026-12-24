//! A person deciding proof, and a participant asking for another look.
//!
//! Only accounts Verily granted review see the queue, and never their own
//! proof in it. A model verdict is not this: a decision here is a person's,
//! and it is the only path that accepts proof the verifier sent to review.

use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Connection;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use verily_api::AppealReceipt;
use verily_api::AttemptStatus;
use verily_api::ReviewDecision;
use verily_api::ReviewRow;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPayoutRow;
use verily_shared::ActionRequirementKind;
use verily_shared::EvidenceDecisionStatus;
use verily_shared::RewardPayoutStatus;
use verily_verification::evidence::stored_for;

use super::Backend;
use super::attempts::answers;
use super::attempts::decision_history;
use super::attempts::decision_status;
use super::attempts::is_media;
use super::attempts::latest_decision;
use super::attempts::owned_attempt;
use super::attempts::proof_received_at;
use super::attempts::record_decision;
use super::attempts::settle;
use super::attempts::status_name;
use super::attempts::status_of;
use super::backend;
use super::db;
use super::me;
use super::measurement::from_stored;
use super::name;
use super::parse_id;
use super::proof_kind;
use super::require_active;
use super::requirements;
use crate::schema::AccountClosureRow;
use crate::schema::Appeal;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;
use crate::schema::NewAppeal;
use crate::schema::NewReviewer;
use crate::schema::Reviewer;
use crate::schema::SpokenChallengeRow;

const REVIEW_LINK_SECONDS: u32 = 5 * 60;

/// Reviewers and workers must read the current decision *after* acquiring
/// the same lock. SQLite already begins an immediate write transaction.
pub(crate) async fn lock_for_decision(
	tx: &leptoskit_db::Tx,
	evidence: &Evidence,
) -> Result<(), leptoskit_db::DbError> {
	if tx.dialect() == Dialect::Postgres {
		Statement::new(
			"SELECT a.id FROM attempts a JOIN evidence e ON e.attempt_id = a.id
			 JOIN actions act ON act.id = a.action_id
			 WHERE a.id = $1 AND e.id = $2 FOR UPDATE OF a, e, act",
			vec![
				Value::Uuid(evidence.attempt_id.uuid()),
				Value::Uuid(evidence.id.uuid()),
			],
		)
		.reads::<Attempt>()
		.reads::<Evidence>()
		.reads::<ActionRow>()
		.fetch(tx)
		.await?;
	}
	Ok(())
}

/// A digest alone is not viewable proof. Only offer storage versions bound
/// to a media requirement of the corresponding type.
pub(crate) fn media_pin(evidence: &Evidence, kind: ActionRequirementKind) -> Option<(&str, &str)> {
	let path = evidence.storage_path.as_deref()?;
	let version = evidence.storage_version_id.as_deref()?;
	if evidence.kind != name(&kind)
		|| !stored_for(
			path,
			&evidence.attempt_id.to_string(),
			&evidence.requirement_key,
		)
		|| version.is_empty()
		|| !matches_media(&evidence.kind, evidence.mime_type.as_deref()?)
		|| evidence.byte_length? <= 0
		|| verily_verification::binding::normalize_sha256(evidence.sha256_digest.as_deref()?)
			.is_err()
	{
		return None;
	}
	Some((path, version))
}

fn matches_media(kind: &str, mime: &str) -> bool {
	let prefix = match kind {
		"photo" => "image/",
		"video" => "video/",
		"audio" => "audio/",
		_ => return false,
	};
	mime.starts_with(prefix)
}

/// Called only after authorization. An appeal may need to check a private
/// original without granting the creator a link or access to capture data.
pub(super) async fn check_original(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	evidence: Id<Evidence>,
	key: &str,
	kind: &str,
) -> rpc::Result<()> {
	let unavailable = || rpc::Error::conflict("reviewMediaUnavailable");
	let rows = Statement::new(
		"SELECT storage_path, storage_version_id, mime_type, byte_length, sha256_digest
		 FROM evidence WHERE id = $1 AND attempt_id = $2 AND requirement_key = $3 AND kind = $4",
		vec![
			Value::Uuid(evidence.uuid()),
			Value::Uuid(attempt.id.uuid()),
			Value::Text(key.to_owned()),
			Value::Text(kind.to_owned()),
		],
	)
	.reads::<Evidence>()
	.fetch(connection)
	.await
	.map_err(db)?;
	let [
		Value::Text(path),
		Value::Text(version),
		Value::Text(mime),
		Value::Int(len),
		Value::Text(digest),
	] = rows.first().ok_or_else(unavailable)?.as_slice()
	else {
		return Err(unavailable());
	};
	if !stored_for(path, &attempt.id.to_string(), key) || !matches_media(kind, mime) || *len <= 0 {
		return Err(unavailable());
	}
	let inspected = backend
		.evidence_store
		.inspect_version(path, version)
		.await
		.map_err(|_| unavailable())?;
	if inspected.version_id != *version
		|| inspected.sha256_digest != *digest
		|| inspected.content_type != *mime
		|| i64::try_from(inspected.byte_length).ok() != Some(*len)
	{
		return Err(unavailable());
	}
	Ok(())
}

/// Lets `account` decide proof sent to a person. Server code only, such as
/// an administrator's tool; no operation grants it. Granting twice is fine.
///
/// # Errors
///
/// When the database refuses the row.
pub async fn grant_reviewer(
	connection: &impl Connection,
	account: Id<AuthAccount>,
) -> Result<(), leptoskit_db::DbError> {
	let granted = Reviewer::query()
		.filter(|row| row.account_id.eq(account))
		.exists(connection)
		.await?;
	if !granted {
		NewReviewer {
			account_id: account,
		}
		.insert(connection)
		.await?;
	}
	Ok(())
}

/// Proof waiting for a person, oldest first, for a reviewer. Anyone else
/// gets an empty queue: there is nothing here they may decide.
pub async fn list_review_queue(cx: &rpc::QueryCx) -> rpc::Result<Vec<ReviewRow>> {
	let reviewer = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.db(), reviewer).await?;
	if !is_reviewer(cx.db(), reviewer).await? {
		return Ok(Vec::new());
	}
	let pending = status_name(AttemptStatus::PendingReview);
	let attempts = Attempt::query()
		.filter(|row| row.status.eq(pending) & row.participant_id.ne(reviewer))
		.order_by(|row| row.submitted_at.asc())
		.limit(100)
		.all(cx.db())
		.await
		.map_err(db)?;
	let mut queue = Vec::new();
	let now = chrono::Utc::now();
	// The row itself stays the participant's. A reviewer gets only the word.
	let words = cx
		.db()
		.connection()
		.system("show a reviewer the spoken word");
	for attempt in attempts {
		if AccountClosureRow::query()
			.filter(|row| row.account_id.eq(attempt.participant_id))
			.exists(cx.db())
			.await
			.map_err(db)?
		{
			continue;
		}
		let Some(action) = ActionRow::query()
			.filter(|row| row.id.eq(attempt.action_id))
			.first(cx.db())
			.await
			.map_err(db)?
		else {
			continue;
		};
		let requirements = requirements(&action)?;
		let evidence = Evidence::query()
			.filter(|row| row.attempt_id.eq(attempt.id))
			.order_by(|row| row.submitted_at.asc())
			.all(cx.db())
			.await
			.map_err(db)?;
		for evidence in evidence {
			let Some(decision) = decision_history(evidence.id)
				.first(cx.db())
				.await
				.map_err(db)?
				.filter(|row| {
					decision_status(&row.status) == Some(EvidenceDecisionStatus::ManualReview)
				})
			else {
				continue;
			};
			let Some(requirement) = requirements
				.iter()
				.find(|requirement| requirement.id.to_string() == evidence.requirement_key)
			else {
				continue;
			};
			if !answers(requirement.kind, &evidence.kind) {
				continue;
			}
			let link = media_pin(&evidence, requirement.kind).and_then(|(path, version)| {
				backend
					.evidence_store
					.presign_get_version(path, version, now, REVIEW_LINK_SECONDS)
					.ok()
			});
			queue.push(ReviewRow {
				id: evidence.id.to_string(),
				action: action.title.clone(),
				creator: action.creator_display_name.clone(),
				requirement: requirement.title.clone(),
				instructions: requirement
					.verification_prompt
					.clone()
					.unwrap_or_else(|| requirement.instructions.clone()),
				spoken_word: recorded_word(&words, &evidence).await?,
				kind: proof_kind(requirement.kind),
				reason: verily_verification::reasons::public_review_reason(&decision.reason_code)
					.to_owned(),
				measured: from_stored(evidence.measurement.as_deref()),
				media_expires_at_ms: link.as_ref().map(|read| read.expires_at.timestamp_millis()),
				media_review_url: link.map(|read| read.url),
			});
		}
	}
	Ok(queue)
}

/// The word the person was asked to say in this recording. A word that was
/// never bound to one was never in it, so it is not shown.
async fn recorded_word(connection: &impl Read, evidence: &Evidence) -> rpc::Result<Option<String>> {
	Ok(SpokenChallengeRow::query()
		.filter(|row| {
			row.attempt_id.eq(evidence.attempt_id)
				& row.requirement_id.eq(evidence.requirement_key.clone())
				& row.bound_at.is_not_null()
		})
		.first(connection)
		.await
		.map_err(db)?
		.map(|row| row.word))
}

/// A reviewer's accept or reject of one piece of proof, with a note.
///
/// The reviewer must hold review, may not decide their own proof, and may
/// decide only proof that is still waiting for a person. The attempt then
/// moves on from the decision; an accepted proof that earns a payout above
/// the review threshold counts as a person's acceptance of that payout.
pub async fn review_attempt(
	cx: &rpc::MutationCx,
	review_id: String,
	accept: bool,
	note: String,
) -> rpc::Result<ReviewDecision> {
	let reviewer = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), reviewer).await?;
	if !is_reviewer(cx.tx(), reviewer).await? {
		return Err(rpc::Error::forbidden("notReviewer"));
	}
	let decision = if accept {
		EvidenceDecisionStatus::Accepted
	} else {
		EvidenceDecisionStatus::Rejected
	};
	let note = backend
		.verification
		.resolve_review(decision, &note)
		.map_err(|_| rpc::Error::invalid("reviewNote"))?
		.to_owned();

	let evidence_id = Id::<Evidence>::from_uuid(parse_id(&review_id)?);
	let evidence = Evidence::query()
		.filter(|row| row.id.eq(evidence_id))
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	lock_for_decision(cx.tx(), &evidence).await.map_err(db)?;
	let mut attempt = Attempt::query()
		.filter(|row| row.id.eq(evidence.attempt_id))
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if attempt.participant_id == reviewer {
		return Err(rpc::Error::forbidden("ownProof"));
	}
	require_active(cx.tx(), attempt.participant_id).await?;
	if status_of(&attempt.status) != AttemptStatus::PendingReview
		|| latest_decision(cx.tx(), evidence.id).await?
			!= Some(EvidenceDecisionStatus::ManualReview)
	{
		return Err(rpc::Error::conflict("reviewClosed"));
	}

	// A link may still be in the queue after retention removed the bytes.
	// Never trust an app's claim that it could open the original.
	let action = ActionRow::get(cx.tx(), attempt.action_id)
		.await
		.map_err(db)?;
	let requirement = requirements(&action)?
		.into_iter()
		.find(|r| r.id.to_string() == evidence.requirement_key && answers(r.kind, &evidence.kind))
		.ok_or_else(|| rpc::Error::conflict("reviewClosed"))?;
	if is_media(requirement.kind) {
		check_original(
			cx.tx(),
			backend,
			&attempt,
			evidence.id,
			&evidence.requirement_key,
			&evidence.kind,
		)
		.await?;
	}

	let reason = if accept {
		"manual_review_accepted"
	} else {
		"manual_review_rejected"
	};
	record_decision(
		cx.tx(),
		evidence.id,
		decision,
		"human-review",
		reason,
		Some(reviewer),
		&note,
	)
	.await?;
	let status = settle(cx.tx(), backend, &mut attempt).await?;

	if status == AttemptStatus::Verified {
		accept_held_payout(cx.tx(), reviewer, &attempt).await?;
	}
	Ok(ReviewDecision { saved: true })
}

/// Whether a Verily reviewer made this decision. A creator who overturns a
/// rejection is a person too, but not one who may speak for Verily.
pub(super) async fn decided_by_reviewer(
	connection: &impl Read,
	decision: &EvidenceDecision,
) -> rpc::Result<bool> {
	match decision.reviewed_by {
		Some(person) => is_reviewer(connection, person).await,
		None => Ok(false),
	}
}

/// Sends an accepted attempt to a person when it would win a payout above the
/// review threshold and a reviewer has not seen all of its proof. Without
/// this the payout would be reserved, held, and shown to nobody.
pub(super) async fn hold_for_payout(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &Attempt,
	accepted: &[Option<EvidenceDecision>],
) -> rpc::Result<bool> {
	let mut unseen = Vec::new();
	for decision in accepted.iter().flatten() {
		if !decided_by_reviewer(connection, decision).await? {
			unseen.push(decision.evidence_id);
		}
	}
	if unseen.is_empty() {
		return Ok(false);
	}
	let proofs: Vec<_> = accepted
		.iter()
		.flatten()
		.map(|decision| decision.evidence_id)
		.collect();
	let received_at = proof_received_at(connection, &proofs)
		.await?
		.unwrap_or_else(Utc::now);
	let wins = verily_rewards::store::wins_reviewed_payout(
		connection,
		&backend.rewards,
		attempt.action_id,
		attempt.id.uuid(),
		attempt.participant_id.uuid(),
		received_at,
	)
	.await
	.map_err(into_rpc)?;
	if !wins {
		return Ok(false);
	}
	for evidence in unseen {
		record_decision(
			connection,
			evidence,
			EvidenceDecisionStatus::ManualReview,
			"payout-value-review",
			"high_value_payout_review",
			None,
			"A person checks this proof because its reward is large.",
		)
		.await?;
	}
	Ok(true)
}

/// Only a scoped reviewer deciding someone else's proof may accept a hold.
pub(super) async fn accept_held_payout(
	connection: &impl Connection,
	reviewer: Id<AuthAccount>,
	attempt: &Attempt,
) -> rpc::Result<()> {
	if let Some(payout) = RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(attempt.id.uuid()))
		.first(connection)
		.await
		.map_err(db)?
		&& payout.status == name(&RewardPayoutStatus::HeldForReview)
		&& payout.person_accepted_by.is_none()
	{
		verily_rewards::store::accept_review(connection, reviewer.uuid(), payout.id.uuid())
			.await
			.map_err(into_rpc)?;
	}
	Ok(())
}

/// Asks for another look at one of the participant's own rejected attempts.
/// Each attempt may be appealed once.
pub async fn submit_appeal(
	cx: &rpc::MutationCx,
	attempt_id: String,
	reason: String,
) -> rpc::Result<AppealReceipt> {
	let participant = me(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let attempt = owned_attempt(cx.tx(), participant, &attempt_id).await?;
	if status_of(&attempt.status) != AttemptStatus::Rejected {
		return Err(rpc::Error::invalid("notRejected"));
	}
	let reason = reason.trim();
	if !verily_api::valid_appeal_reason(reason) {
		return Err(rpc::Error::invalid("appealReason"));
	}
	let already = Appeal::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.exists(cx.tx())
		.await
		.map_err(db)?;
	if already {
		return Err(rpc::Error::conflict("alreadyAppealed"));
	}
	let appeal = NewAppeal {
		attempt_id: attempt.id,
		participant_id: participant,
		reason: reason.to_owned(),
		status: "open".to_owned(),
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;
	Ok(AppealReceipt {
		id: appeal.id.to_string(),
	})
}

pub(crate) async fn is_reviewer(
	connection: &impl Read,
	account: Id<AuthAccount>,
) -> Result<bool, rpc::Error> {
	Reviewer::query()
		.filter(|row| row.account_id.eq(account))
		.exists(connection)
		.await
		.map_err(db)
}
