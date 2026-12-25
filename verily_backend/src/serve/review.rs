//! A person deciding proof, and a participant asking for another look.
//!
//! Only accounts Verily granted review see the queue, and never their own
//! proof in it. A model verdict is not this: a decision here is a person's,
//! and it is the only path that accepts proof the verifier sent to review.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Table;
use leptoskit_db::Timestamp;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::AppealReceipt;
use verily_api::AttemptStatus;
use verily_api::ReviewDecision;
use verily_api::ReviewRow;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPayoutRow;
use verily_rewards::schema::RewardPoolRow;
use verily_rewards::store::reviewer_statement;
use verily_rewards::store::waits_for_review;
use verily_rewards::store::winnable_pool;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::EvidenceDecisionStatus;
use verily_shared::RewardPayoutStatus;
use verily_verification::evidence::stored_for;
use verily_verification::storage::PresignedRead;

use super::Backend;
use super::amount_label;
use super::attempts::answers;
use super::attempts::decision_history;
use super::attempts::decision_status;
use super::attempts::evidence_for;
use super::attempts::is_media;
use super::attempts::latest_decision;
use super::attempts::newest_decisions;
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

/// Why accepted proof still waits for a reviewer: its reward is large.
const PAYOUT_HOLD: &str = "high_value_payout_review";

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

/// A short-lived link to the exact version of a recording that was judged.
pub(super) fn review_link(
	backend: &Backend,
	evidence: &Evidence,
	kind: ActionRequirementKind,
	now: chrono::DateTime<chrono::Utc>,
) -> Option<PresignedRead> {
	let (path, version) = media_pin(evidence, kind)?;
	backend
		.evidence_store
		.presign_get_version(path, version, now, REVIEW_LINK_SECONDS)
		.ok()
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

/// Whether the signed-in account decides proof and reports, so that the app
/// offers the way there to nobody else. Each operation checks it again.
pub async fn can_review(cx: &rpc::QueryCx) -> rpc::Result<bool> {
	is_reviewer(cx.db(), me(cx.context())?).await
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
	// The row itself stays the participant's. A reviewer gets only the word.
	let words = cx
		.db()
		.connection()
		.system("show a reviewer the spoken word");
	// Somebody won these already, and the time to pay them runs out.
	let held = attempts_with_held_payouts(cx.db(), reviewer).await?;
	let pending = pending_attempts(cx.db(), reviewer).await?;
	let rewards = QueueRewards::of(cx.db(), held.iter().chain(&pending)).await?;
	let mut waiting = Vec::new();
	for attempt in held {
		waiting.extend(held_proof(cx.db(), &words, attempt).await?);
	}
	waiting.extend(pending_proof(cx.db(), &words, pending).await?);
	let mut queue = Vec::new();
	let now = chrono::Utc::now();
	for Waiting {
		attempt,
		action,
		newest_at,
		proofs,
	} in waiting
	{
		let requirements = requirements(&action)?;
		let accept_only = status_of(&attempt.status) == AttemptStatus::Verified;
		let pays = newest_at.and_then(|newest_at| rewards.pays(&attempt, newest_at));
		for (evidence, reason, spoken_word) in proofs {
			let Some(requirement) = requirements
				.iter()
				.find(|requirement| requirement.id.to_string() == evidence.requirement_key)
			else {
				continue;
			};
			if !answers(requirement.kind, &evidence.kind) {
				continue;
			}
			let link = review_link(backend, &evidence, requirement.kind, now);
			queue.push(ReviewRow {
				id: evidence.id.to_string(),
				action: action.title.clone(),
				creator: action.creator_display_name.clone(),
				requirement: requirement.title.clone(),
				instructions: requirement
					.verification_prompt
					.clone()
					.unwrap_or_else(|| requirement.instructions.clone()),
				spoken_word,
				kind: proof_kind(requirement.kind),
				reason: reason.to_owned(),
				accept_only,
				submitted_at: Some(evidence.submitted_at.to_rfc3339()),
				pays: pays.clone(),
				measured: from_stored(evidence.measurement.as_deref()),
				media_expires_at_ms: link.as_ref().map(|read| read.expires_at.timestamp_millis()),
				media_review_url: link.map(|read| read.url),
			});
		}
	}
	Ok(queue)
}

/// An attempt in the queue, with what its rows show.
struct Waiting {
	attempt: Attempt,
	action: Arc<ActionRow>,
	/// When its newest proof came in, which decides what it can still win.
	newest_at: Option<Timestamp>,
	/// Each proof to look at, why, and the word said in it.
	proofs: Vec<(Evidence, &'static str, Option<String>)>,
}

/// The rewards of the attempts in the queue, read at once.
struct QueueRewards {
	pools: HashMap<Id<ActionRow>, RewardPoolRow>,
	payouts: HashMap<(Id<RewardPoolRow>, Uuid), Vec<RewardPayoutRow>>,
}

impl QueueRewards {
	async fn of(
		connection: &impl Read,
		attempts: impl Iterator<Item = &Attempt> + Clone + Send,
	) -> rpc::Result<Self> {
		let mut rewards = Self {
			pools: HashMap::new(),
			payouts: HashMap::new(),
		};
		let actions: Vec<_> = attempts.clone().map(|attempt| attempt.action_id).collect();
		if actions.is_empty() {
			return Ok(rewards);
		}
		let pools = RewardPoolRow::query()
			.filter(|row| row.action_id.in_list(actions))
			.all(connection)
			.await
			.map_err(db)?;
		if pools.is_empty() {
			return Ok(rewards);
		}
		let ids: Vec<_> = pools.iter().map(|pool| pool.id).collect();
		let accounts: Vec<_> = attempts
			.map(|attempt| attempt.participant_id.uuid())
			.collect();
		let payouts = RewardPayoutRow::query()
			.filter(|row| row.pool_id.in_list(ids) & row.account_id.in_list(accounts))
			.all(connection)
			.await
			.map_err(db)?;
		for payout in payouts {
			let own = (payout.pool_id, payout.account_id);
			rewards.payouts.entry(own).or_default().push(payout);
		}
		rewards.pools = pools
			.into_iter()
			.map(|pool| (pool.action_id, pool))
			.collect();
		Ok(rewards)
	}

	/// What an attempt is paid, or would win when it verifies now.
	fn pays(&self, attempt: &Attempt, newest_at: Timestamp) -> Option<String> {
		let pool = self.pools.get(&attempt.action_id)?;
		let payouts = self
			.payouts
			.get(&(pool.id, attempt.participant_id.uuid()))
			.map_or(&[][..], Vec::as_slice);
		winnable_pool(pool, payouts, attempt.id.uuid(), newest_at)
			.map(|pool| amount_label(pool.amount_per_payout, pool.decimals, &pool.token_symbol))
	}
}

/// What a reviewer has to look at before a held payout can go out. Few
/// attempts wait for that, so each is read on its own.
async fn held_proof(
	connection: &impl Read,
	words: &impl Read,
	attempt: Attempt,
) -> rpc::Result<Option<Waiting>> {
	let Some(action) = ActionRow::query()
		.filter(|row| row.id.eq(attempt.action_id))
		.first(connection)
		.await
		.map_err(db)?
	else {
		return Ok(None);
	};
	let shown = accepted_proof(connection, &attempt, &requirements(&action)?)
		.await?
		.into_shown();
	let newest = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.order_by(|row| row.submitted_at.desc())
		.first(connection)
		.await
		.map_err(db)?;
	let mut proofs = Vec::new();
	for evidence in shown {
		let word = recorded_word(words, &evidence).await?;
		proofs.push((evidence, verily_verification::reasons::PAYOUT_REVIEW, word));
	}
	Ok(Some(Waiting {
		attempt,
		action: action.into(),
		newest_at: newest.map(|row| row.submitted_at),
		proofs,
	}))
}

/// Proof of pending attempts that a person has to decide, and why. All of it is
/// read at once, because the queue is long and loads again after each decision.
async fn pending_proof(
	connection: &impl Read,
	words: &impl Read,
	attempts: Vec<Attempt>,
) -> rpc::Result<Vec<Waiting>> {
	if attempts.is_empty() {
		return Ok(Vec::new());
	}
	let actions: HashMap<_, _> = ActionRow::query()
		.filter(|row| {
			row.id
				.in_list(attempts.iter().map(|attempt| attempt.action_id))
		})
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|action| (action.id, Arc::new(action)))
		.collect();
	let evidence = Evidence::query()
		.filter(|row| {
			row.attempt_id
				.in_list(attempts.iter().map(|attempt| attempt.id))
		})
		.order_by(|row| row.submitted_at.asc())
		.order_by(|row| row.id.asc())
		.all(connection)
		.await
		.map_err(db)?;
	let decisions =
		newest_decisions(connection, evidence.iter().map(|row| row.id).collect()).await?;
	let mut newest_at = HashMap::new();
	let mut undecided = HashMap::<_, Vec<_>>::new();
	for evidence in evidence {
		newest_at.insert(evidence.attempt_id, evidence.submitted_at);
		if let Some(decision) = decisions.get(&evidence.id)
			&& decision_status(&decision.status) == Some(EvidenceDecisionStatus::ManualReview)
		{
			let reason = verily_verification::reasons::public_review_reason(&decision.reason_code);
			undecided
				.entry(evidence.attempt_id)
				.or_default()
				.push((evidence, reason));
		}
	}
	let mut said = recorded_words(words, undecided.keys().copied().collect()).await?;
	Ok(attempts
		.into_iter()
		.filter_map(|attempt| {
			let proofs = undecided.remove(&attempt.id).unwrap_or_default();
			Some(Waiting {
				action: actions.get(&attempt.action_id)?.clone(),
				newest_at: newest_at.get(&attempt.id).copied(),
				proofs: proofs
					.into_iter()
					.map(|(evidence, reason)| {
						let word = said.remove(&(attempt.id, evidence.requirement_key.clone()));
						(evidence, reason, word)
					})
					.collect(),
				attempt,
			})
		})
		.collect())
}

/// The payout of a verified attempt, while it waits for a reviewer and can
/// still be sent. A payout comes back here when the reviewer who accepted its
/// proof lost that role before it was sent, or when the threshold was lowered
/// meanwhile.
async fn held_payout(
	connection: &impl Read,
	attempt: &Attempt,
) -> rpc::Result<Option<RewardPayoutRow>> {
	if status_of(&attempt.status) != AttemptStatus::Verified {
		return Ok(None);
	}
	let payout = RewardPayoutRow::query()
		.filter(|row| row.attempt_id.eq(attempt.id.uuid()))
		.first(connection)
		.await
		.map_err(db)?;
	match payout {
		Some(payout)
			if waits_for_review(connection, &payout, Utc::now())
				.await
				.map_err(db)? =>
		{
			Ok(Some(payout))
		}
		_ => Ok(None),
	}
}

/// Up to 100 attempts of other people that wait for a reviewer, the oldest
/// first.
async fn pending_attempts(
	connection: &impl Read,
	reviewer: Id<AuthAccount>,
) -> rpc::Result<Vec<Attempt>> {
	attempts_of_others(
		connection,
		reviewer,
		"",
		"t.status = $2",
		"t.submitted_at, t.id LIMIT 100",
		[Value::Text(
			status_name(AttemptStatus::PendingReview).into(),
		)],
	)
	.await
}

/// Attempts of other people, without those of closed accounts, because nobody
/// reviews their proof. It is raw SQL so that they are left out before any
/// limit counts them. The attempts are `t`, and `args` start at `$2` in the
/// filter; SQLite numbers them in the order they appear. The caller has checked
/// that this is a reviewer.
async fn attempts_of_others(
	connection: &impl Read,
	reviewer: Id<AuthAccount>,
	join: &str,
	filter: &str,
	order: &str,
	args: impl IntoIterator<Item = Value>,
) -> rpc::Result<Vec<Attempt>> {
	let mut all = vec![Value::Uuid(reviewer.uuid())];
	all.extend(args);
	let rows = Statement::new(
		format!(
			"SELECT t.{} FROM attempts t {join} WHERE t.participant_id <> $1
			 AND NOT EXISTS (SELECT 1 FROM account_closures c WHERE c.account_id = t.participant_id)
			 AND {filter} ORDER BY {order}",
			Attempt::COLUMNS.join(", t."),
		),
		all,
	)
	.reads::<Attempt>()
	.reads::<RewardPayoutRow>()
	.reads::<AccountClosureRow>()
	.fetch(connection)
	.await
	.map_err(db)?;
	rows.into_iter()
		.map(|row| Attempt::from_values(row).map_err(|error| db(error.into())))
		.collect()
}

/// Up to 100 verified attempts whose payouts wait for a reviewer other than
/// their winner, the oldest first. Nobody reviews the proof of a closed
/// account, so those don't count.
async fn attempts_with_held_payouts(
	connection: &impl Read,
	reviewer: Id<AuthAccount>,
) -> rpc::Result<Vec<Attempt>> {
	let held = attempts_of_others(
		connection,
		reviewer,
		"JOIN reward_payouts p ON p.attempt_id = t.id",
		"p.status = $2 AND p.payable_until > $3",
		"p.created_at, p.id",
		[
			Value::Text(name(&RewardPayoutStatus::HeldForReview)),
			Value::Timestamp(Utc::now()),
		],
	)
	.await?;
	let mut attempts = Vec::new();
	for attempt in held {
		if held_payout(connection, &attempt).await?.is_some() {
			attempts.push(attempt);
		}
		if attempts.len() == 100 {
			break;
		}
	}
	Ok(attempts)
}

/// The accepted proof of a verified attempt.
struct AcceptedProof {
	/// What a reviewer accepted whose word still counts for a payout.
	seen: Vec<Evidence>,
	unseen: Vec<Evidence>,
	/// Whether a required proof was never sent.
	is_missing: bool,
}

impl AcceptedProof {
	/// What another reviewer has to look at. If each piece was seen, only the
	/// acceptance of the payout is missing, and any of it will do.
	fn into_shown(self) -> Vec<Evidence> {
		if self.unseen.is_empty() {
			self.seen
		} else {
			self.unseen
		}
	}
}

/// Whether each required proof behind the payout was accepted by a reviewer
/// whose word still counts.
pub(super) async fn all_proof_accepted(
	connection: &impl Read,
	payout: &RewardPayoutRow,
) -> rpc::Result<bool> {
	let Some(attempt) = Attempt::find(connection, Id::from_uuid(payout.attempt_id))
		.await
		.map_err(db)?
	else {
		return Ok(false);
	};
	let action = ActionRow::get(connection, attempt.action_id)
		.await
		.map_err(db)?;
	let requirements = requirements(&action)?;
	let proof = accepted_proof(connection, &attempt, &requirements).await?;
	Ok(!proof.is_missing && !proof.seen.is_empty() && proof.unseen.is_empty())
}

async fn accepted_proof(
	connection: &impl Read,
	attempt: &Attempt,
	requirements: &[ActionRequirementView],
) -> rpc::Result<AcceptedProof> {
	let mut proof = AcceptedProof {
		seen: Vec::new(),
		unseen: Vec::new(),
		is_missing: false,
	};
	for requirement in requirements.iter().filter(|row| row.is_required) {
		let Some(evidence) = evidence_for(connection, attempt, requirement).await? else {
			proof.is_missing = true;
			continue;
		};
		let decision = decision_history(evidence.id)
			.first(connection)
			.await
			.map_err(db)?;
		match decision {
			Some(decision) if decided_by_reviewer(connection, &decision).await? => {
				proof.seen.push(evidence);
			}
			_ => proof.unseen.push(evidence),
		}
	}
	Ok(proof)
}

/// The word the person was asked to say in this recording. A word that was
/// never bound to one was never in it, so it is not shown.
pub(super) async fn recorded_word(
	connection: &impl Read,
	evidence: &Evidence,
) -> rpc::Result<Option<String>> {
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

/// [`recorded_word`] of every proof of these attempts, by attempt and
/// requirement.
async fn recorded_words(
	connection: &impl Read,
	attempts: Vec<Id<Attempt>>,
) -> rpc::Result<HashMap<(Id<Attempt>, String), String>> {
	if attempts.is_empty() {
		return Ok(HashMap::new());
	}
	Ok(SpokenChallengeRow::query()
		.filter(|row| row.attempt_id.in_list(attempts) & row.bound_at.is_not_null())
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|row| ((row.attempt_id, row.requirement_id), row.word))
		.collect())
}

/// A reviewer's accept or reject of one piece of proof, with a note.
///
/// The reviewer must hold review, may not decide their own proof, and may
/// decide only proof that is still waiting for a person. The attempt then
/// moves on from the decision; an accepted proof that earns a payout above
/// the review threshold counts as a person's acceptance of that payout. A
/// payout that is held although its attempt is verified is sent once a
/// reviewer has accepted all of that proof again.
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
	let action = ActionRow::get(cx.tx(), attempt.action_id)
		.await
		.map_err(db)?;
	let requirements = requirements(&action)?;
	let held = held_payout(cx.tx(), &attempt).await?;
	let waits = if held.is_some() {
		accepted_proof(cx.tx(), &attempt, &requirements)
			.await?
			.into_shown()
			.iter()
			.any(|row| row.id == evidence.id)
	} else {
		status_of(&attempt.status) == AttemptStatus::PendingReview
			&& latest_decision(cx.tx(), evidence.id).await?
				== Some(EvidenceDecisionStatus::ManualReview)
	};
	let requirement = requirements
		.iter()
		.find(|r| r.id.to_string() == evidence.requirement_key && answers(r.kind, &evidence.kind))
		.filter(|_| waits)
		.ok_or_else(|| rpc::Error::conflict("reviewClosed"))?;
	if held.is_some() && !accept {
		return Err(rpc::Error::conflict("reviewAcceptOnly"));
	}
	// A link may still be in the queue after retention removed the bytes.
	// Never trust an app's claim that it could open the original.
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
	if let Some(payout) = held {
		let proof = accepted_proof(cx.tx(), &attempt, &requirements).await?;
		if proof.unseen.is_empty() {
			accept_payout(cx.tx(), reviewer, &payout).await?;
		}
	} else if settle(cx.tx(), backend, &mut attempt).await? == AttemptStatus::Verified {
		accept_held_payout(cx.tx(), reviewer, &attempt).await?;
	}
	Ok(ReviewDecision { saved: true })
}

/// Whether a Verily reviewer made this decision and still speaks for Verily:
/// they had the role by then and have it now, and their account is open. A
/// creator who overturns a rejection is a person too, but not a reviewer.
pub(super) async fn decided_by_reviewer(
	connection: &impl Read,
	decision: &EvidenceDecision,
) -> rpc::Result<bool> {
	let Some(person) = decision.reviewed_by else {
		return Ok(false);
	};
	let rows = reviewer_statement(connection.dialect(), person.uuid(), decision.created_at)
		.reads::<Reviewer>()
		.reads::<AuthAccount>()
		.reads::<AccountClosureRow>()
		.fetch(connection)
		.await
		.map_err(db)?;
	Ok(!rows.is_empty())
}

/// The newest decision on what a proof shows. A hold for a large reward says
/// nothing about that, and [`hold_for_payout`] decides it anew each time.
pub(super) async fn decision_on_proof(
	connection: &impl Read,
	evidence: Id<Evidence>,
) -> rpc::Result<Option<EvidenceDecision>> {
	decision_history(evidence)
		.filter(|row| row.reason_code.ne(PAYOUT_HOLD))
		.first(connection)
		.await
		.map_err(db)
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
		let newest = decision_history(evidence)
			.first(connection)
			.await
			.map_err(db)?;
		if newest.is_some_and(|row| row.reason_code == PAYOUT_HOLD) {
			continue;
		}
		record_decision(
			connection,
			evidence,
			EvidenceDecisionStatus::ManualReview,
			"payout-value-review",
			PAYOUT_HOLD,
			None,
			"A person checks this proof because its reward is large.",
		)
		.await?;
	}
	Ok(true)
}

/// Settles the attempts that wait for a reviewer only because their reward is
/// large, once they can't win it any more: someone else took the last payout, or
/// the reward ended before their proof came in. Returns how many it settled.
pub(crate) async fn settle_lost_rewards(db: &Db, backend: &Backend) -> rpc::Result<usize> {
	const PAGE: u32 = 100;
	let system = db.system("settle attempts that can't win their reward");
	let mut settled = 0;
	let mut after = Uuid::nil();
	loop {
		let page = Statement::new(
			format!(
				"SELECT a.{} FROM attempts a WHERE a.id > $1 AND a.status = 'pending_review'
					AND EXISTS (SELECT 1 FROM evidence e
						JOIN evidence_decisions d ON d.evidence_id = e.id
						WHERE e.attempt_id = a.id AND d.reason_code = '{PAYOUT_HOLD}')
				 ORDER BY a.id LIMIT {PAGE}",
				Attempt::COLUMNS.join(", a.")
			),
			vec![Value::Uuid(after)],
		)
		.reads::<Attempt>()
		.reads::<Evidence>()
		.reads::<EvidenceDecision>()
		.fetch(&system)
		.await?
		.into_iter()
		.map(Attempt::from_values)
		.collect::<Result<Vec<_>, _>>()
		.map_err(DbError::from)?;
		let Some(last) = page.last() else {
			return Ok(settled);
		};
		after = last.id.uuid();
		for mut attempt in page {
			match settle_lost_reward(&system, backend, &mut attempt).await {
				Ok(changed) => settled += usize::from(changed),
				Err(error) => {
					tracing::warn!(%error, attempt_id = %attempt.id, "attempt not settled");
				}
			}
		}
	}
}

async fn settle_lost_reward(
	db: &Db,
	backend: &Backend,
	attempt: &mut Attempt,
) -> rpc::Result<bool> {
	let proofs: Vec<_> = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.all(db)
		.await?
		.into_iter()
		.map(|proof| proof.id)
		.collect();
	let received_at = proof_received_at(db, &proofs)
		.await?
		.unwrap_or_else(Utc::now);
	let wins = verily_rewards::store::wins_reviewed_payout(
		db,
		&backend.rewards,
		attempt.action_id,
		attempt.id.uuid(),
		attempt.participant_id.uuid(),
		received_at,
	)
	.await
	.map_err(into_rpc)?;
	Ok(!wins && settle(db, backend, attempt).await? != AttemptStatus::PendingReview)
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
	{
		accept_payout(connection, reviewer, &payout).await?;
	}
	Ok(())
}

async fn accept_payout(
	connection: &impl Connection,
	reviewer: Id<AuthAccount>,
	payout: &RewardPayoutRow,
) -> rpc::Result<()> {
	verily_rewards::store::accept_review(connection, reviewer.uuid(), payout.id.uuid())
		.await
		.map_err(into_rpc)?;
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
