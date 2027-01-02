//! Content moderation and appeal resolution.

use std::collections::HashMap;
use std::collections::HashSet;

use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Column;
use leptoskit_db::Connection;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Table;
use leptoskit_db::Tx;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::AppealItem;
use verily_api::AppealStatus;
use verily_api::AttemptStatus;
use verily_api::MAX_REPORT_CHARS;
use verily_api::MAX_SAFETY_APPEAL_CHARS;
use verily_api::ModerationAuditItem;
use verily_api::ModerationCaseDetail;
use verily_api::ModerationCaseRow as ModerationCaseDto;
use verily_api::ReportCategory;
use verily_api::ReportedContent;
use verily_api::safety_text;
use verily_rewards::PayoutGate;
use verily_rewards::RewardsError;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPayoutRow;
use verily_rewards::schema::RewardPoolRow;
use verily_rewards::store::Contender;
use verily_rewards::store::winnable_pools;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::EvidenceDecisionStatus;

use super::Backend;
use super::accounts_table;
use super::amount_label;
use super::attempts::PROOF_RECEIVED_AT;
use super::attempts::allows_unsigned_capture;
use super::attempts::decisions_on;
use super::attempts::proof_matches;
use super::attempts::required_proofs;
use super::attempts::settle_with_appeal;
use super::attempts::status_name;
use super::backend;
use super::catalogue::display_name;
use super::catalogue::is_full;
use super::catalogue::place_for;
use super::db;
use super::me;
use super::parse_id;
use super::record_decision;
use super::require_active;
use super::requirements;
use super::review::PAYOUT_HOLD;
use super::review::accept_held_payout;
use super::review::check_original;
use super::review::decided_by_reviewer;
use super::review::is_reviewer;
use crate::jobs::appealed_proof_until;
use crate::jobs::result_mail;
use crate::schema::AccountClosureRow;
use crate::schema::Appeal;
use crate::schema::AppealResolutionRow;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::EvidenceDecision;
use crate::schema::ModerationAuditRow;
use crate::schema::ModerationCaseRow;
use crate::schema::NewAppealResolutionRow;
use crate::schema::NewModerationAuditRow;
use crate::schema::NewModerationCaseRow;
use crate::schema::Reviewer;
use crate::schema::VerilyAppPullCheckRow;
use crate::schema::VerilyAppRow;

/// Checks whether an action is currently hidden by an active moderation hold.
pub async fn is_action_safety_held(
	connection: &impl Read,
	action_id: &str,
) -> Result<bool, rpc::Error> {
	is_safety_held(connection, "action", action_id).await
}

async fn is_safety_held(connection: &impl Read, kind: &str, id: &str) -> Result<bool, rpc::Error> {
	Ok(!held_targets(connection, kind, [id.to_owned()])
		.await
		.map_err(db)?
		.is_empty())
}

/// Refuses a creator's change that would put a held action back in use.
pub(super) async fn require_not_held(
	connection: &impl Read,
	action: Id<ActionRow>,
) -> rpc::Result<()> {
	if is_action_safety_held(connection, &action.to_string()).await? {
		return Err(rpc::Error::conflict("safetyHold"));
	}
	Ok(())
}

/// Whether a case in this state keeps its target out of use. An appeal never
/// lifts a hold, and a report that holds does so until a person has decided it.
fn holds(case: &ModerationCaseRow) -> bool {
	match case.status.as_str() {
		"held" | "removed" | "appealed" => true,
		"open" | "under_review" => case.holds_on_report,
		_ => false,
	}
}

/// Apply the same hold rule to a page of targets in a single query.
pub(super) async fn held_targets(
	connection: &impl Read,
	kind: &str,
	ids: impl IntoIterator<Item = String>,
) -> Result<HashSet<String>, leptoskit_db::DbError> {
	let cases = ModerationCaseRow::query()
		.filter(|row| {
			row.target_kind.eq(kind) & row.target_id.in_list(ids) & row.status.ne("cleared")
		})
		.all(connection)
		.await?;
	Ok(cases
		.into_iter()
		.filter(holds)
		.map(|case| case.target_id)
		.collect())
}

/// Participant's own appeals.
pub async fn list_my_appeals(cx: &rpc::QueryCx) -> rpc::Result<Vec<AppealItem>> {
	let participant = me(cx.context())?;
	require_active(cx.db(), participant).await?;
	let appeals = Appeal::query()
		.filter(|row| row.participant_id.eq(participant))
		.order_by(|row| row.created_at.desc())
		.limit(100)
		.all(cx.db())
		.await
		.map_err(db)?;
	build_appeal_items(cx.db(), appeals).await
}

/// The appeals `p` that the account in `$1` may decide, whatever their state.
///
/// An App never sees who answered its verification request, so a private
/// action's appeals go to Verily's reviewers alone.
///
/// Creator access is confined to this join. The normal attempt, evidence and
/// appeal policies intentionally give creators no general access to those rows.
/// The queue, the count and the mutation all scope the result with it *before*
/// applying a limit.
const REVIEWABLE: &str = "FROM appeals p
	JOIN attempts t ON t.id = p.attempt_id AND t.participant_id = p.participant_id
	JOIN actions a ON a.id = t.action_id
	WHERE p.participant_id <> $1
	AND ((a.creator_id = $1 AND a.status <> 'private')
		OR EXISTS (SELECT 1 FROM reviewers WHERE account_id = $1))
	AND NOT EXISTS (SELECT 1 FROM account_closures WHERE account_id = p.participant_id)";

/// The ones among [`REVIEWABLE`] that still wait for an answer.
const OPEN: &str = "p.status = 'open' AND t.status = 'rejected'";

/// How many appeals one answer lists.
const LISTED_APPEALS: usize = 100;

/// Which appeals to read.
enum Which {
	One(Id<Appeal>),
	/// The oldest open ones, or those that follow this one. It reads one more
	/// than an answer lists, which tells whether there are more.
	Open(Option<Id<Appeal>>),
}

async fn reviewable_appeals(
	connection: &impl Read,
	actor: Id<AuthAccount>,
	which: Which,
) -> rpc::Result<Vec<(Appeal, Attempt, String)>> {
	require_active(connection, actor).await?;
	let mut args = vec![Value::Uuid(actor.uuid())];
	let filter = match which {
		Which::One(id) => {
			args.push(Value::Uuid(id.uuid()));
			"p.id = $2".to_owned()
		}
		Which::Open(None) => OPEN.to_owned(),
		// The one before may have been decided since, or its participant may have
		// closed their account, but its row stays. It has to be on an action
		// whose appeals this account decides. Otherwise the answer would tell
		// whether an appeal of somebody else exists.
		Which::Open(Some(before)) => {
			args.push(Value::Uuid(before.uuid()));
			format!(
				"{OPEN} AND (p.created_at, p.id) > (
					SELECT before.created_at, before.id FROM appeals before
					JOIN attempts tried ON tried.id = before.attempt_id
					JOIN actions about ON about.id = tried.action_id
					WHERE before.id = $2
					AND ((about.creator_id = $1 AND about.status <> 'private')
						OR EXISTS (SELECT 1 FROM reviewers WHERE account_id = $1)))"
			)
		}
	};
	let rows = Statement::new(
		format!(
			"SELECT p.{}, t.{}, a.title {REVIEWABLE} AND {filter}
			 ORDER BY p.created_at, p.id LIMIT {}",
			Appeal::COLUMNS.join(", p."),
			Attempt::COLUMNS.join(", t."),
			LISTED_APPEALS + 1,
		),
		args,
	)
	.reads::<Appeal>()
	.reads::<Attempt>()
	.reads::<ActionRow>()
	.reads::<Reviewer>()
	.reads::<AccountClosureRow>()
	.fetch(connection)
	.await
	.map_err(db)?;
	rows.into_iter()
		.map(|mut row| {
			let Some(Value::Text(title)) = row.pop() else {
				return Err(rpc::Error::retry("backendUnavailable"));
			};
			let attempt = Attempt::from_values(row.split_off(Appeal::COLUMNS.len()))
				.map_err(|error| db(error.into()))?;
			let appeal = Appeal::from_values(row).map_err(|error| db(error.into()))?;
			Ok((appeal, attempt, title))
		})
		.collect()
}

/// One appeal that `actor` may decide, whatever its state.
pub(super) async fn reviewable_appeal(
	connection: &impl Read,
	actor: Id<AuthAccount>,
	appeal_id: &str,
) -> rpc::Result<(Appeal, Attempt, String)> {
	let id = Id::<Appeal>::from_uuid(parse_id(appeal_id)?);
	reviewable_appeals(connection, actor, Which::One(id))
		.await?
		.pop()
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

/// Open appeals on the caller's actions, or all others' for a Verily reviewer,
/// the oldest first. `after` is the last one of an answer that said there are
/// more.
pub async fn list_review_appeals(
	cx: &rpc::QueryCx,
	after: Option<String>,
) -> rpc::Result<Vec<AppealItem>> {
	let actor = me(cx.context())?;
	let backend = backend(cx.context())?;
	let after = after.as_deref().map(parse_id).transpose()?;
	let which = Which::Open(after.map(Id::from_uuid));
	let mut appeals = reviewable_appeals(cx.db(), actor, which).await?;
	let more_follow = appeals.len() > LISTED_APPEALS;
	appeals.truncate(LISTED_APPEALS);
	let reviewer = is_reviewer(cx.db(), actor).await?;
	let proofs = AppealProofs::load(cx.db(), appeals.iter().map(|(_, attempt, _)| attempt)).await?;
	let mut items = Vec::with_capacity(appeals.len());
	let mut acceptable = Vec::new();
	for ((appeal, attempt, title), proofs) in appeals.into_iter().zip(proofs) {
		let sent_at = appeal.created_at;
		let proof_until = appealed_proof_until(&appeal);
		let mut item = appeal_item(appeal, title, None);
		item.sent_at_unix = Some(sent_at.timestamp());
		item.proof_until_unix = proofs
			.keeps_a_refused_recording()
			.then(|| proof_until.timestamp());
		item.accept_blocked =
			is_accept_blocked(cx.db(), backend, &attempt, &proofs, reviewer).await?;
		// For a reviewer, more than the role is in the way.
		item.reviewer_can_accept = !reviewer
			&& item.accept_blocked
			&& can_reviewer_accept(cx.db(), backend, &attempt, &proofs).await?;
		if !item.accept_blocked {
			acceptable.push((items.len(), attempt, proofs));
		}
		items.push(item);
	}
	name_rewards(cx.db(), backend, &mut items, &acceptable).await?;
	if let Some(last) = items.last_mut() {
		last.more_follow = more_follow;
	}
	Ok(items)
}

/// Says beside each of these appeals what accepting it would pay now. Each comes
/// with its place in the list and is one that the caller can accept.
///
/// Two reads find the rewards, however many appeals there are. Only one that
/// would pay takes a few more, because settling refuses proof that doesn't
/// belong to its capture.
async fn name_rewards(
	connection: &impl Read,
	backend: &Backend,
	items: &mut [AppealItem],
	acceptable: &[(usize, Attempt, AppealProofs)],
) -> rpc::Result<()> {
	let (verifying, contenders): (Vec<_>, Vec<_>) = acceptable
		.iter()
		.filter_map(|(place, attempt, proofs)| {
			let contender = Contender {
				action_id: attempt.action_id,
				attempt_id: attempt.id.uuid(),
				account_id: attempt.participant_id.uuid(),
				proof_received_at: proofs.completed_by_accepting(attempt, backend)?,
			};
			Some(((*place, attempt, proofs), contender))
		})
		.unzip();
	let pools = winnable_pools(connection, &contenders)
		.await
		.map_err(into_rpc)?;
	for ((place, attempt, proofs), pool) in verifying.into_iter().zip(pools) {
		let Some(pool) = pool else {
			continue;
		};
		// The attempt waits until a reviewer has seen its other proof as well.
		if payout_needs_reviewer(backend, pool.amount_per_payout) != Some(false)
			&& !proofs.others_seen_by_reviewer(connection).await?
		{
			continue;
		}
		match required_proofs(
			connection,
			backend,
			attempt,
			Some(proofs),
			&proofs.requirements,
		)
		.await
		{
			Ok(_) => {}
			Err(error) if is_known_refusal(&error) => continue,
			Err(error) => return Err(error),
		}
		items[place].reward_label = Some(amount_label(
			pool.amount_per_payout,
			pool.decimals,
			&pool.token_symbol,
		));
	}
	Ok(())
}

/// How many of a creator's open appeals are counted at most, the oldest first.
const COUNTED_APPEALS: usize = 1000;

/// How many open appeals wait for the caller's answer: those in
/// `list_review_appeals`, on all of its pages, without the ones it tells a
/// creator to leave to Verily's reviewers. One that nobody can accept any more
/// does count, because the person who sent it still waits.
///
/// Two tabs ask this, so it takes the same few reads however many there are:
/// three, or seven more when some of a creator's rewards need a reviewer.
pub async fn count_waiting_appeals(cx: &rpc::QueryCx) -> rpc::Result<u32> {
	let actor = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.db(), actor).await?;
	let waiting = if is_reviewer(cx.db(), actor).await? {
		count_open(cx.db(), actor).await?
	} else {
		count_for_creator(cx.db(), backend, actor).await?
	};
	Ok(u32::try_from(waiting).unwrap_or(u32::MAX))
}

/// All that a Verily reviewer may decide.
async fn count_open(connection: &impl Read, reviewer: Id<AuthAccount>) -> rpc::Result<usize> {
	let rows = Statement::new(
		format!("SELECT COUNT(*) {REVIEWABLE} AND {OPEN}"),
		vec![Value::Uuid(reviewer.uuid())],
	)
	.reads::<Appeal>()
	.reads::<Attempt>()
	.reads::<ActionRow>()
	.reads::<Reviewer>()
	.reads::<AccountClosureRow>()
	.fetch(connection)
	.await
	.map_err(db)?;
	match rows.first().map(Vec::as_slice) {
		Some([Value::Int(count)]) => Ok(usize::try_from(*count).unwrap_or_default()),
		_ => Err(rpc::Error::retry("backendUnavailable")),
	}
}

/// Those that wait for somebody as the creator of the actions.
pub(crate) async fn count_for_creator(
	connection: &impl Read,
	backend: &Backend,
	creator: Id<AuthAccount>,
) -> rpc::Result<usize> {
	// Named again, so that the database starts from the creator's own actions.
	// Someone without any costs next to nothing.
	let rows = Statement::new(
		format!(
			"SELECT t.{}, (SELECT amount_per_payout FROM reward_pools WHERE action_id = a.id)
			 {REVIEWABLE} AND {OPEN} AND a.creator_id = $1
			 ORDER BY p.created_at, p.id LIMIT {COUNTED_APPEALS}",
			Attempt::COLUMNS.join(", t."),
		),
		vec![Value::Uuid(creator.uuid())],
	)
	.reads::<Appeal>()
	.reads::<Attempt>()
	.reads::<ActionRow>()
	.reads::<RewardPoolRow>()
	.reads::<Reviewer>()
	.reads::<AccountClosureRow>()
	.fetch(connection)
	.await
	.map_err(db)?;
	let open = rows.len();
	let mut need_reviewer = Vec::new();
	for mut row in rows {
		if let Some(Value::Int(amount)) = row.pop()
			&& payout_needs_reviewer(backend, amount) == Some(true)
		{
			need_reviewer.push(Attempt::from_values(row).map_err(|error| db(error.into()))?);
		}
	}
	Ok(open - count_left_to_reviewers(connection, backend, &need_reviewer).await?)
}

/// How many of these appeals, whose rewards all need a reviewer, one could
/// still accept.
///
/// It applies the checks of [`can_reviewer_accept`] to all of them at once. Of
/// a signature it only sees that there is one. So an appeal about proof that
/// doesn't match its signature is missing from the count, and never the other
/// way round.
async fn count_left_to_reviewers(
	connection: &impl Read,
	backend: &Backend,
	attempts: &[Attempt],
) -> rpc::Result<usize> {
	if attempts.is_empty() {
		return Ok(0);
	}
	let reviewers = two_reviewers(connection).await?;
	let mut held = HashSet::new();
	for (kind, id) in HOLDABLE {
		held.extend(
			held_targets(connection, kind, attempts.iter().map(id))
				.await
				.map_err(db)?,
		);
	}
	let proofs = AppealProofs::load(connection, attempts).await?;
	let left = attempts.iter().zip(&proofs).filter(|(attempt, proofs)| {
		attempt.rejection_code.as_deref() == Some(PROOF_REJECTED)
			&& !HOLDABLE.iter().any(|(_, id)| held.contains(&id(attempt)))
			&& reviewers.iter().any(|id| *id != attempt.participant_id)
			&& proofs.are_signed(backend)
			&& proofs
				.rejection(attempt, backend, true)
				.is_ok_and(|refused| !refused.is_deleted())
	});
	Ok(left.count())
}

/// Whether `resolve_appeal` is known to refuse to accept this appeal, by the
/// checks it makes first, and because the refused recording is deleted. Storage
/// itself isn't asked, because it can be out of reach for a moment, and settling
/// the attempt can still refuse.
async fn is_accept_blocked(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	proofs: &AppealProofs,
	reviewer: bool,
) -> rpc::Result<bool> {
	let accepted = async {
		check_overturn(connection, backend, attempt, reviewer).await?;
		proofs.rejection(attempt, backend, true)
	};
	match accepted.await {
		Ok(refused) => Ok(refused.is_deleted()),
		Err(error) if is_known_refusal(&error) => Ok(true),
		// Rejecting it would be refused as well.
		Err(error) if error.message() == "notRejected" => Ok(false),
		Err(error) => Err(error),
	}
}

fn is_known_refusal(error: &rpc::Error) -> bool {
	matches!(
		error.message(),
		// Someone can close their account while the list is read. The next one
		// leaves them out, and this one still has to show everyone else.
		"reviewClosed" | "missingProof" | "ambiguousProof" | "notReviewer" | "accountClosed"
	)
}

/// Whether only the role is missing: one of Verily's reviewers could accept an
/// appeal that the action's creator can't.
///
/// `check_overturn` names the role before anyone looks at the proof, so every
/// check runs again as a reviewer's. A creator who reads this leaves the appeal
/// open, so it also needs the signature that settling asks for, a recording that
/// isn't deleted yet, and a reviewer who isn't the participant.
async fn can_reviewer_accept(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	proofs: &AppealProofs,
) -> rpc::Result<bool> {
	let accepted = async {
		check_overturn(connection, backend, attempt, true).await?;
		let refused = proofs.rejection(attempt, backend, true)?;
		required_proofs(
			connection,
			backend,
			attempt,
			Some(proofs),
			&proofs.requirements,
		)
		.await?;
		Ok(refused)
	};
	let refused = match accepted.await {
		Ok(refused) => refused,
		Err(error) if is_known_refusal(&error) || error.message() == "notRejected" => {
			return Ok(false);
		}
		Err(error) => return Err(error),
	};
	Ok(!refused.is_deleted()
		&& two_reviewers(connection)
			.await?
			.iter()
			.any(|id| *id != attempt.participant_id))
}

/// Two accounts that decide proof for Verily now, or as many as there are.
/// Nobody decides their own, and of two people one is always someone else.
async fn two_reviewers(connection: &impl Read) -> rpc::Result<Vec<Id<AuthAccount>>> {
	Statement::new(
		format!(
			"SELECT r.account_id FROM reviewers r JOIN {} a ON a.id = r.account_id
			 WHERE a.disabled_at IS NULL
			 AND NOT EXISTS (SELECT 1 FROM account_closures c WHERE c.account_id = a.id)
			 LIMIT 2",
			accounts_table(connection.dialect())
		),
		Vec::new(),
	)
	.reads::<Reviewer>()
	.reads::<AuthAccount>()
	.reads::<AccountClosureRow>()
	.fetch(connection)
	.await
	.map_err(db)?
	.into_iter()
	.flatten()
	.map(|id| Id::from_value(id).map_err(|error| db(error.into())))
	.collect()
}

/// Resolves one open appeal. A successful challenge changes one decision,
/// then the same completion rules apply as for an ordinary human review.
pub async fn resolve_appeal(
	cx: &rpc::MutationCx,
	appeal_id: String,
	overturn: bool,
	note: String,
) -> rpc::Result<AppealItem> {
	let actor = me(cx.context())?;
	let tx = cx.tx();
	let (mut appeal, mut attempt, title) = reviewable_appeal(tx, actor, &appeal_id).await?;
	if appeal.status != "open" {
		return Err(rpc::Error::conflict("alreadyResolved"));
	}
	if attempt.status != status_name(AttemptStatus::Rejected) || attempt.verified_at.is_some() {
		return Err(rpc::Error::conflict("notRejected"));
	}
	let note = verily_verification::review::review_note(&note)
		.map_err(|_| rpc::Error::invalid("reviewNote"))?;
	let decision = if overturn { "overturned" } else { "upheld" };
	// Claim this authorized row inside the serializable RPC transaction. Any
	// later refusal rolls back the claim, decisions, reservation and outbox.
	let claimed = tx
		.execute(Statement::new(
			"UPDATE appeals SET status = $1 WHERE id = $2 AND attempt_id = $3
		 AND participant_id = $4 AND status = 'open'",
			vec![
				Value::Text(decision.to_owned()),
				Value::Uuid(appeal.id.uuid()),
				Value::Uuid(attempt.id.uuid()),
				Value::Uuid(attempt.participant_id.uuid()),
			],
		))
		.await
		.map_err(db)?;
	if claimed != 1 {
		return Err(rpc::Error::conflict("alreadyResolved"));
	}
	decision.clone_into(&mut appeal.status);
	let backend = backend(cx.context())?;
	let reviewer = overturn && is_reviewer(tx, actor).await?;
	if overturn {
		check_overturn(tx, backend, &attempt, reviewer).await?;
	}
	let proofs = AppealProofs::load(tx, [&attempt])
		.await?
		.pop()
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let rejection = proofs.rejection(&attempt, backend, overturn)?;
	if overturn {
		if rejection.is_media() {
			let AppealedProof { id, key, kind, .. } = rejection;
			check_original(tx, backend, &attempt, *id, key, kind).await?;
		}
		record_decision(
			tx,
			rejection.id,
			EvidenceDecisionStatus::Accepted,
			"appeal-review",
			"appeal_accepted",
			Some(actor),
			note,
		)
		.await?;
		attempt.rejection_code = None;
		let status = settle_with_appeal(tx, backend, &mut attempt, Some(&proofs)).await?;
		if status == AttemptStatus::Rejected {
			return Err(rpc::Error::conflict("reviewClosed"));
		}
		if reviewer && status == AttemptStatus::Verified {
			accept_held_payout(tx, actor, &attempt).await?;
		}
	}
	NewAppealResolutionRow {
		appeal_id: appeal.id,
		resolved_by: actor,
		decision: decision.to_owned(),
		note: note.to_owned(),
	}
	.insert(tx)
	.await
	.map_err(db)?;
	// The answer is a result of its own, whatever the attempt does now.
	result_mail::due(tx, attempt.participant_id)
		.await
		.map_err(db)?;
	Ok(appeal_item(appeal, title, Some(note.to_owned())))
}

/// What deciding the appeal of one attempt looks at. Only constructed for
/// appeals that the caller may decide, which needs proof identities and
/// provenance, never media paths or signatures.
pub(super) struct AppealProofs {
	attempt_id: Id<Attempt>,
	/// Whether the action already has every completion it asked for.
	is_full: bool,
	requirements: Vec<ActionRequirementView>,
	proofs: Vec<AppealedProof>,
}

struct AppealedProof {
	id: Id<Evidence>,
	key: String,
	level: String,
	kind: String,
	has_file: bool,
	is_signed: bool,
	/// Its [`PROOF_RECEIVED_AT`].
	received_at: DateTime<Utc>,
	/// Every decision on it, the newest first.
	history: Vec<EvidenceDecision>,
}

impl AppealedProof {
	/// Whether it is a photo, a video or a sound recording.
	fn is_media(&self) -> bool {
		matches!(self.kind.as_str(), "photo" | "video" | "audio")
	}

	/// Whether the retention sweep has deleted this recording.
	fn is_deleted(&self) -> bool {
		self.is_media() && !self.has_file
	}

	/// The newest decision on what it shows, as `decision_on_proof` reads it.
	fn decision(&self) -> Option<&EvidenceDecision> {
		self.history
			.iter()
			.find(|row| row.reason_code != PAYOUT_HOLD)
	}
}

impl AppealProofs {
	/// The proofs of each of these attempts, in the same order. It takes three
	/// reads, however many attempts there are.
	async fn load<'a>(
		connection: &impl Read,
		attempts: impl IntoIterator<Item = &'a Attempt>,
	) -> rpc::Result<Vec<Self>> {
		let attempts = attempts.into_iter().collect::<Vec<_>>();
		if attempts.is_empty() {
			return Ok(Vec::new());
		}
		let ids = attempts.iter().map(|attempt| attempt.action_id);
		let actions = ActionRow::query()
			.filter(|row| row.id.in_list(ids))
			.all(connection)
			.await
			.map_err(db)?;
		let listed = (1..=attempts.len())
			.map(|n| format!("${n}"))
			.collect::<Vec<_>>()
			.join(", ");
		let rows = Statement::new(
			format!(
				"SELECT proof.attempt_id, proof.id, requirement_key, provenance_level, kind,
				 CASE WHEN storage_path IS NULL OR storage_version_id IS NULL THEN 0 ELSE 1 END,
				 CASE WHEN capture_signature IS NULL OR capture_signature = '' THEN 0 ELSE 1 END,
				 {PROOF_RECEIVED_AT}
				 FROM evidence proof WHERE proof.attempt_id IN ({listed})"
			),
			attempts
				.iter()
				.map(|attempt| Value::Uuid(attempt.id.uuid()))
				.collect(),
		)
		.reads::<Evidence>()
		.reads::<VerilyAppPullCheckRow>()
		.fetch(connection)
		.await
		.map_err(db)?;
		let mut proofs = HashMap::<_, Vec<_>>::new();
		for row in rows {
			let [
				attempt,
				id,
				Value::Text(key),
				Value::Text(level),
				Value::Text(kind),
				Value::Int(has_file),
				Value::Int(is_signed),
				received_at,
			] = row.as_slice()
			else {
				return Err(rpc::Error::retry("backendUnavailable"));
			};
			let attempt =
				Id::<Attempt>::from_value(attempt.clone()).map_err(|error| db(error.into()))?;
			let id = Id::<Evidence>::from_value(id.clone()).map_err(|error| db(error.into()))?;
			proofs.entry(attempt).or_default().push(AppealedProof {
				id,
				key: key.clone(),
				level: level.clone(),
				kind: kind.clone(),
				has_file: *has_file == 1,
				is_signed: *is_signed == 1,
				received_at: DateTime::from_value(received_at.clone())
					.map_err(|error| db(error.into()))?,
				history: Vec::new(),
			});
		}
		let ids = proofs.values().flatten().map(|proof| proof.id);
		let mut histories = HashMap::<_, Vec<_>>::new();
		for decision in decisions_on(ids).all(connection).await.map_err(db)? {
			histories
				.entry(decision.evidence_id)
				.or_default()
				.push(decision);
		}
		for proof in proofs.values_mut().flatten() {
			proof.history = histories.remove(&proof.id).unwrap_or_default();
		}
		attempts
			.into_iter()
			.map(|attempt| {
				let action = actions
					.iter()
					.find(|action| action.id == attempt.action_id)
					.ok_or_else(|| rpc::Error::not_found("notFound"))?;
				Ok(Self {
					attempt_id: attempt.id,
					is_full: is_full(action),
					requirements: requirements(action)?,
					proofs: proofs.remove(&attempt.id).unwrap_or_default(),
				})
			})
			.collect()
	}

	pub(super) fn evidence_id(&self, attempt: Id<Attempt>, key: &str) -> Option<Id<Evidence>> {
		self.proof(key)
			.filter(|_| self.attempt_id == attempt)
			.map(|proof| proof.id)
	}

	fn proof(&self, key: &str) -> Option<&AppealedProof> {
		self.proofs.iter().find(|proof| proof.key == key)
	}

	/// Every proof that the action needs, as far as there is one.
	fn required(&self) -> impl Iterator<Item = (&ActionRequirementView, Option<&AppealedProof>)> {
		self.requirements
			.iter()
			.filter(|requirement| requirement.is_required)
			.map(|requirement| (requirement, self.proof(&requirement.id.to_string())))
	}

	/// Whether whoever decides can still see a photo or recording that was
	/// turned down.
	fn keeps_a_refused_recording(&self) -> bool {
		self.required().any(|(_, proof)| {
			proof.is_some_and(|proof| {
				proof.is_media()
					&& proof.has_file
					&& proof
						.history
						.first()
						.is_some_and(|decision| decision.status == "rejected")
			})
		})
	}

	/// Whether each proof carries the signature that settling asks for, without
	/// a look at what it says.
	fn are_signed(&self, backend: &Backend) -> bool {
		allows_unsigned_capture(backend)
			|| self.required().all(|(requirement, proof)| {
				requirement.kind == ActionRequirementKind::ExternalApp
					|| proof.is_some_and(|proof| proof.is_signed)
			})
	}

	// The port stores one appeal per attempt, without a proof id. Never
	// turn an ambiguous appeal into approval of several rejected proofs.
	fn rejection(
		&self,
		attempt: &Attempt,
		backend: &Backend,
		overturn: bool,
	) -> rpc::Result<&AppealedProof> {
		let mut rejected = None;
		for (requirement, proof) in self.required() {
			let Some(proof) = proof else {
				// A place check refused for good ends the attempt before the
				// other proofs. A reviewer can still uphold that.
				if overturn {
					return Err(rpc::Error::conflict("missingProof"));
				}
				continue;
			};
			if overturn && !proof_matches(backend, requirement.kind, &proof.kind, &proof.level) {
				return Err(rpc::Error::conflict("reviewClosed"));
			}
			let decision = proof
				.history
				.first()
				.ok_or_else(|| rpc::Error::conflict("missingProof"))?;
			// A later content judgment cannot erase an integrity refusal.
			if overturn
				&& proof
					.history
					.iter()
					.any(|d| d.status == "rejected" && !eligible_rejection(d, attempt))
			{
				return Err(rpc::Error::conflict("reviewClosed"));
			}
			if decision.status == "rejected" {
				if overturn && rejected.is_some() {
					return Err(rpc::Error::conflict("ambiguousProof"));
				}
				rejected = Some(proof);
			}
		}
		rejected.ok_or_else(|| rpc::Error::conflict("notRejected"))
	}

	/// From when all of the proof counts, if the attempt lacks nothing else to
	/// verify once the refused proof is accepted.
	///
	/// Settling asks the same, and the abuse gate besides. That one compares the
	/// proof with other people's, which a creator is never told about, so the
	/// attempt can still go to a reviewer first.
	fn completed_by_accepting(
		&self,
		attempt: &Attempt,
		backend: &Backend,
	) -> Option<DateTime<Utc>> {
		if self.is_full || !self.are_signed(backend) {
			return None;
		}
		let refused = self.rejection(attempt, backend, true).ok()?;
		let mut received_at = None;
		for (_, proof) in self.required() {
			let proof = proof?;
			if proof.id != refused.id && proof.decision()?.status != "accepted" {
				return None;
			}
			received_at = received_at.max(Some(proof.received_at));
		}
		received_at
	}

	/// Whether one of Verily's reviewers accepted all of the proof that is
	/// accepted already.
	async fn others_seen_by_reviewer(&self, connection: &impl Read) -> rpc::Result<bool> {
		let accepted = self
			.required()
			.filter_map(|(_, proof)| proof?.decision())
			.filter(|decision| decision.status == "accepted");
		for decision in accepted {
			if !decided_by_reviewer(connection, decision).await? {
				return Ok(false);
			}
		}
		Ok(true)
	}

	/// Persist only settlement fields on this rejected attempt. A creator
	/// cannot use the general attempt update policy.
	pub(super) async fn save_outcome(
		&self,
		connection: &impl Connection,
		attempt: &Attempt,
	) -> rpc::Result<()> {
		if self.attempt_id != attempt.id {
			return Err(rpc::Error::conflict("reviewClosed"));
		}
		let saved = connection
			.execute(Statement::new(
				"UPDATE attempts SET status = $1, submitted_at = $2, verified_at = $3,
			 reward_outcome = $4, rejection_code = NULL, updated_at = $5
			 WHERE id = $6 AND status = 'rejected' AND participant_id = $7",
				vec![
					Value::Text(attempt.status.clone()),
					attempt.submitted_at.map_or(Value::Null, Value::Timestamp),
					attempt.verified_at.map_or(Value::Null, Value::Timestamp),
					attempt
						.reward_outcome
						.clone()
						.map_or(Value::Null, Value::Text),
					Value::Timestamp(Utc::now()),
					Value::Uuid(self.attempt_id.uuid()),
					Value::Uuid(attempt.participant_id.uuid()),
				],
			))
			.await
			.map_err(db)?;
		if saved != 1 {
			return Err(rpc::Error::conflict("reviewClosed"));
		}
		Ok(())
	}
}

fn eligible_rejection(rejection: &EvidenceDecision, attempt: &Attempt) -> bool {
	// Allow known content judgments only. Integrity, safety, invalid inputs,
	// external confirmations and unknown verifier failures cannot be waived.
	match (
		rejection.verifier_type.as_str(),
		rejection.reason_code.as_str(),
	) {
		("human-review", "manual_review_rejected") => rejection
			.reviewed_by
			.is_some_and(|actor| actor != attempt.participant_id),
		(
			"openrouter-single-model" | "openrouter-model-council" | "cloud-ai-media",
			"media_requirements_not_met"
			| "media_council_requirements_not_met"
			| "spoken_challenge_not_heard",
		)
		| ("mediapipe-local-check", "local_check_not_matched") => true,
		_ => false,
	}
}

pub(super) async fn check_safety(connection: &impl Read, attempt: &Attempt) -> rpc::Result<()> {
	require_active(connection, attempt.participant_id).await?;
	if is_attempt_held(connection, attempt).await? {
		return Err(rpc::Error::conflict("reviewClosed"));
	}
	Ok(())
}

type TargetId = fn(&Attempt) -> String;

/// What staff can hold that keeps an attempt from counting: its action, the
/// attempt itself, or the person who made it.
const HOLDABLE: [(&str, TargetId); 3] = [
	("action", |attempt| attempt.action_id.to_string()),
	("attempt", |attempt| attempt.id.to_string()),
	("account", |attempt| attempt.participant_id.to_string()),
];

/// Whether staff hold the attempt, its action, or the person who made it.
pub(crate) async fn is_attempt_held(
	connection: &impl Read,
	attempt: &Attempt,
) -> rpc::Result<bool> {
	for (kind, id) in HOLDABLE {
		if is_safety_held(connection, kind, &id(attempt)).await? {
			return Ok(true);
		}
	}
	Ok(false)
}

/// The ones among `attempts` that [`is_attempt_held`] is true for, with a fixed
/// number of reads.
pub(super) async fn held_attempts(
	connection: &impl Read,
	attempts: &[Attempt],
) -> rpc::Result<HashSet<Id<Attempt>>> {
	let mut held = HashSet::new();
	for (kind, id) in HOLDABLE {
		let targets = held_targets(connection, kind, attempts.iter().map(id))
			.await
			.map_err(db)?;
		held.extend(
			attempts
				.iter()
				.filter(|attempt| targets.contains(&id(attempt)))
				.map(|attempt| attempt.id),
		);
	}
	Ok(held)
}

/// The states of a case in which staff decided against its target.
pub(crate) const DECIDED_AGAINST: [&str; 3] = ["held", "removed", "appealed"];

/// What staff decided about a payout's winner, their attempt and its proof.
pub(crate) struct StaffDecisions;

impl PayoutGate for StaffDecisions {
	/// Whether staff hold the winner's account or their attempt.
	///
	/// Only what a person decided counts. A report alone doesn't, because the
	/// creator gets back what isn't paid in time and could file one. Neither
	/// does a hold on the action, which isn't the winner's fault.
	async fn keeps(&self, tx: &Tx, payout: &RewardPayoutRow) -> Result<bool, DbError> {
		ModerationCaseRow::query()
			.filter(|row| {
				row.status.in_list(DECIDED_AGAINST)
					& ((row.target_kind.eq("account")
						& row.target_id.eq(payout.account_id.to_string()))
						| (row.target_kind.eq("attempt")
							& row.target_id.eq(payout.attempt_id.to_string())))
			})
			.exists(tx)
			.await
	}

	async fn proof_accepted(
		&self,
		tx: &Tx,
		payout: &RewardPayoutRow,
	) -> Result<bool, RewardsError> {
		super::review::all_proof_accepted(tx, payout)
			.await
			.map_err(|error| {
				if error.is_contended() {
					return RewardsError::Contended;
				}
				tracing::error!(%error, id = %payout.id, "a payout's proof could not be read");
				RewardsError::Store
			})
	}
}

/// Whether only a Verily reviewer may accept proof that wins this amount.
fn payout_needs_reviewer(backend: &Backend, amount_per_payout: i64) -> Option<bool> {
	verily_shared::payout_needs_person(
		amount_per_payout,
		Some(backend.rewards.review_threshold_atoms),
	)
}

/// Why an attempt was refused, when that was about its proof.
const PROOF_REJECTED: &str = "proof_rejected";

async fn check_overturn(
	connection: &impl Read,
	backend: &Backend,
	attempt: &Attempt,
	reviewer: bool,
) -> rpc::Result<()> {
	if attempt.rejection_code.as_deref() != Some(PROOF_REJECTED) {
		return Err(rpc::Error::conflict("reviewClosed"));
	}
	check_safety(connection, attempt).await?;
	if let Some(pool) = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(attempt.action_id))
		.first(connection)
		.await
		.map_err(db)?
	{
		match payout_needs_reviewer(backend, pool.amount_per_payout) {
			Some(false) => {}
			Some(true) if reviewer => {}
			_ => return Err(rpc::Error::forbidden("notReviewer")),
		}
	}
	Ok(())
}

/// Reports one account may make about one other account in a day.
const REPORTS_PER_OWNER_PER_DAY: u64 = 20;

/// How long the owner of a held target has to appeal a decision.
const MODERATION_APPEAL_WINDOW: Duration = Duration::days(7);

const REPORT_TARGET: &str = "find the account answerable for a reported item";
const REPORTED_NAME: &str = "show a reviewer the name of a reported account";

/// The account answerable for a target. A draft, a proof or an id the
/// reporter cannot see is not found, the same way, so a report never
/// confirms that something private exists.
async fn target_owner(
	connection: &impl Read,
	reporter: Id<AuthAccount>,
	kind: &str,
	id: Uuid,
) -> rpc::Result<Id<AuthAccount>> {
	let owner = match kind {
		"action" => ActionRow::query()
			.filter(|row| row.id.eq(Id::<ActionRow>::from_uuid(id)))
			.first(connection)
			.await
			.map_err(db)?
			.filter(|action| {
				action.status != "private"
					&& (action.status != "draft" || action.creator_id == reporter.uuid())
			})
			.map(|action| Id::from_uuid(action.creator_id)),
		"attempt" => {
			let attempt = Attempt::query()
				.filter(|row| row.id.eq(Id::<Attempt>::from_uuid(id)))
				.first(connection)
				.await
				.map_err(db)?;
			match attempt {
				Some(attempt)
					if attempt.participant_id == reporter
						|| is_reviewer(connection, reporter).await?
						|| ActionRow::query()
							.filter(|row| {
								row.id.eq(attempt.action_id)
									& row.creator_id.eq(reporter.uuid())
									& row.status.ne("private")
							})
							.exists(connection)
							.await
							.map_err(db)? =>
				{
					Some(attempt.participant_id)
				}
				_ => None,
			}
		}
		"account" => AuthAccount::query()
			.filter(|row| row.id.eq(Id::<AuthAccount>::from_uuid(id)))
			.first(connection)
			.await
			.map_err(db)?
			.map(|account| account.id),
		"app" => VerilyAppRow::query()
			.filter(|row| row.id.eq(Id::<VerilyAppRow>::from_uuid(id)))
			.first(connection)
			.await
			.map_err(db)?
			.map(|app| app.owner_id),
		_ => return Err(rpc::Error::invalid("invalidRequest")),
	};
	owner.ok_or_else(|| rpc::Error::not_found("notFound"))
}

/// Reports an action, attempt, account, or app for a person to review.
///
/// A report never deletes anything. A high-risk category holds the target
/// until staff decide, except that nobody can hold a target again after staff
/// cleared their earlier report of it, and only staff can hold an App. Sending
/// the same report again returns the case it already opened, decided or not.
pub async fn report_content(
	cx: &rpc::MutationCx,
	target_kind: String,
	target_id: String,
	category: ReportCategory,
	details: String,
) -> rpc::Result<ModerationCaseDto> {
	let reporter = me(cx.context())?;
	let tx = cx.tx();
	require_active(tx, reporter).await?;
	let details = bounded_text(&details, MAX_REPORT_CHARS)?;
	let id = parse_id(&target_id)?;
	let system = tx.system(REPORT_TARGET).map_err(db)?;
	let owner = target_owner(&system, reporter, &target_kind, id).await?;
	let target_id = id.to_string();

	if let Some(existing) = ModerationCaseRow::query()
		.filter(|row| {
			row.reporter_id.eq(reporter)
				& row.target_kind.eq(target_kind.clone())
				& row.target_id.eq(target_id.clone())
				& row.reason.eq(category.as_str())
				& row.notes.eq(Some(details.to_owned()))
		})
		.first(tx)
		.await
		.map_err(db)?
	{
		return case_dto(tx, existing, reporter).await;
	}
	let recent = ModerationCaseRow::query()
		.filter(|row| {
			row.reporter_id.eq(reporter)
				& row.owner_id.eq(Some(owner))
				& row.created_at.gt(Utc::now() - Duration::days(1))
		})
		.count(tx)
		.await
		.map_err(db)?;
	if recent >= REPORTS_PER_OWNER_PER_DAY {
		return Err(rpc::Error::conflict("rateLimited"));
	}

	let holds_on_report = report_holds(tx, reporter, &target_kind, &target_id, category).await?;
	let row = NewModerationCaseRow {
		reporter_id: reporter,
		owner_id: Some(owner),
		target_kind,
		target_id,
		reason: category.as_str().to_owned(),
		holds_on_report,
		status: "open".to_owned(),
		notes: Some(details.to_owned()),
		assigned_moderator_id: None,
	}
	.insert(tx)
	.await
	.map_err(db)?;
	audit(
		tx,
		row.id,
		reporter,
		"reported",
		if holds_on_report {
			"Held until a person has reviewed it."
		} else {
			"A person needs to review it."
		},
	)
	.await?;
	// Its owner can change the name before anyone looks, and for an account the
	// name is all there is to see. Only staff ever read the trail. An attempt
	// shows nobody the name of whoever makes it, so there's none to keep.
	if row.target_kind != "attempt"
		&& let Some(target) = target(&system, &row).await?
	{
		audit(tx, row.id, reporter, "named", &target.name()).await?;
	}
	case_dto(tx, row, reporter).await
}

/// Whether a new report keeps its target out of use before anyone has looked.
///
/// One report must not undo a decision, so a person whose report of this target
/// staff already cleared only gets another look at it. Nor can one report cut
/// off an App, because that would stop every person and partner who uses it.
async fn report_holds(
	connection: &impl Read,
	reporter: Id<AuthAccount>,
	target_kind: &str,
	target_id: &str,
	category: ReportCategory,
) -> rpc::Result<bool> {
	if target_kind == "app" || !category.holds_before_review() {
		return Ok(false);
	}
	let cleared = ModerationCaseRow::query()
		.filter(|row| {
			row.reporter_id.eq(reporter)
				& row.target_kind.eq(target_kind.to_owned())
				& row.target_id.eq(target_id.to_owned())
				& row.status.eq("cleared")
		})
		.exists(connection)
		.await
		.map_err(db)?;
	Ok(!cleared)
}

/// Cases the signed-in account reported, and cases about what it owns. The
/// owner sees the decision, never who reported it or what they wrote.
///
/// The owner's decided cases come first, then what waits for a first review
/// and is out of use until then, each with the latest change on top. An appeal
/// has only a week, and an owner has to be able to find out what is on hold.
/// So each part has a limit of its own, and newer reports push nothing decided
/// off the list, whether they hold something or not.
///
/// `about` is the id of one thing. Then these are only the cases that keep it
/// out of use, however many others there are. It's still their own things they
/// can ask about, and nobody else's.
pub async fn list_my_moderation_cases(
	cx: &rpc::QueryCx,
	about: Option<String>,
) -> rpc::Result<Vec<ModerationCaseDto>> {
	const LISTED: u64 = 50;
	let account = me(cx.context())?;
	require_active(cx.db(), account).await?;
	let owned = || {
		let owned = ModerationCaseRow::query()
			.filter(|row| row.owner_id.eq(Some(account)))
			.order_by(|row| row.updated_at.desc())
			.limit(LISTED);
		match &about {
			Some(target) => owned.filter(|row| row.target_id.eq(target.clone())),
			None => owned,
		}
	};
	let mut rows = owned()
		.filter(|row| row.status.in_list(DECIDED_AGAINST))
		.all(cx.db())
		.await
		.map_err(db)?;
	rows.extend(
		owned()
			.filter(|row| {
				row.status.in_list(["open", "under_review"]) & row.holds_on_report.eq(true)
			})
			.all(cx.db())
			.await
			.map_err(db)?,
	);
	if about.is_none() {
		let listed = rows.iter().map(|row| row.id).collect::<HashSet<_>>();
		rows.extend(
			ModerationCaseRow::query()
				.filter(|row| row.reporter_id.eq(account) | row.owner_id.eq(Some(account)))
				.order_by(|row| row.created_at.desc())
				.limit(LISTED)
				.all(cx.db())
				.await
				.map_err(db)?
				.into_iter()
				.filter(|row| !listed.contains(&row.id)),
		);
	}
	let mut cases = Vec::with_capacity(rows.len());
	for row in rows {
		cases.push(case_dto(cx.db(), row, account).await?);
	}
	Ok(cases)
}

/// Lists open or appealed moderation cases for reviewers/moderators, without
/// the ones they are part of.
pub async fn list_moderation_queue(cx: &rpc::QueryCx) -> rpc::Result<Vec<ModerationCaseDto>> {
	let reviewer = me(cx.context())?;
	require_active(cx.db(), reviewer).await?;
	if !is_reviewer(cx.db(), reviewer).await? {
		return Ok(Vec::new());
	}
	let rows = ModerationCaseRow::query()
		.filter(|row| {
			row.status.in_list(["open", "under_review", "appealed"])
				& row.reporter_id.ne(reviewer)
				& (row.owner_id.is_null() | row.owner_id.ne(Some(reviewer)))
		})
		.order_by(|row| row.created_at.asc())
		.limit(100)
		.all(cx.db())
		.await
		.map_err(db)?;
	Ok(rows.into_iter().map(staff_dto).collect())
}

/// One case and every step taken on it, for staff who aren't part of it. The
/// owner must never learn who reported them, nor either side who decided.
pub async fn get_moderation_case(
	cx: &rpc::QueryCx,
	case_id: String,
) -> rpc::Result<ModerationCaseDetail> {
	let reviewer = me(cx.context())?;
	require_active(cx.db(), reviewer).await?;
	if !is_reviewer(cx.db(), reviewer).await? {
		return Err(rpc::Error::forbidden("notReviewer"));
	}
	let case = moderation_case(cx.db(), &case_id).await?;
	require_independent(&case, reviewer)?;
	let trail = trail(cx.db(), case.id).await?;
	let decided_by_viewer = case.status == "appealed"
		&& decision(&trail).is_some_and(|entry| entry.actor_id == reviewer);
	let audit = trail
		.into_iter()
		.map(|entry| ModerationAuditItem {
			action: entry.action,
			note: entry.note,
			actor_id: entry.actor_id.to_string(),
			created_at_unix: entry.created_at.timestamp(),
		})
		.collect();
	let reported = if case.target_kind == "account" {
		// People can only read their own account, and nobody opens a case about
		// theirs. Of a reported one, this reads nothing but the name.
		let system = cx.db().connection().system(REPORTED_NAME);
		reported_content(&system, &case).await?
	} else {
		reported_content(cx.db(), &case).await?
	};
	Ok(ModerationCaseDetail {
		reported,
		case: staff_dto(case),
		decided_by_viewer,
		audit,
	})
}

/// What a case is about, as other people see it. Private evidence is never part
/// of it, nor what a proof is checked against.
async fn reported_content(
	connection: &impl Read,
	case: &ModerationCaseRow,
) -> rpc::Result<Option<ReportedContent>> {
	let action = match target(connection, case).await? {
		Some(Target::Action(action)) => action,
		Some(Target::Account(name)) => {
			return Ok(Some(ReportedContent {
				title: name,
				text: Vec::new(),
			}));
		}
		Some(Target::App(app)) => {
			return Ok(Some(ReportedContent {
				title: app.name,
				text: vec![app.slug],
			}));
		}
		None => return Ok(None),
	};
	let mut text = vec![
		action.creator_display_name.clone(),
		action.description.clone(),
	];
	if case.target_kind == "action" {
		text.extend(
			place_for(connection, action.id)
				.await?
				.map(|place| place.place_name),
		);
		for requirement in requirements(&action)? {
			text.push(requirement.title);
			text.push(requirement.instructions);
		}
	}
	text.retain(|line| !line.trim().is_empty());
	Ok(Some(ReportedContent {
		title: action.title,
		text,
	}))
}

/// What a case is about.
enum Target {
	/// The reported action, or the one that a reported attempt is on.
	Action(ActionRow),
	/// An account, by the name other people see.
	Account(String),
	App(VerilyAppRow),
}

impl Target {
	fn title(self) -> String {
		match self {
			Self::Action(action) => action.title,
			Self::Account(name) => name,
			Self::App(app) => app.name,
		}
	}

	/// The name that says whose it is.
	fn name(self) -> String {
		match self {
			Self::Action(action) => action.creator_display_name,
			Self::Account(name) => name,
			Self::App(app) => app.name,
		}
	}
}

/// What `case` is about, or nothing when it no longer exists.
async fn target(connection: &impl Read, case: &ModerationCaseRow) -> rpc::Result<Option<Target>> {
	let Ok(id) = parse_id(&case.target_id) else {
		return Ok(None);
	};
	let action = match case.target_kind.as_str() {
		"action" => id,
		"attempt" => {
			let Some(attempt) = Attempt::query()
				.filter(|row| row.id.eq(Id::<Attempt>::from_uuid(id)))
				.first(connection)
				.await
				.map_err(db)?
			else {
				return Ok(None);
			};
			attempt.action_id.uuid()
		}
		"account" => {
			let name = display_name(connection, Id::from_uuid(id)).await?;
			return Ok(Some(Target::Account(name)));
		}
		"app" => {
			let app = VerilyAppRow::query()
				.filter(|row| row.id.eq(Id::<VerilyAppRow>::from_uuid(id)))
				.first(connection)
				.await
				.map_err(db)?;
			return Ok(app.map(Target::App));
		}
		_ => return Ok(None),
	};
	let action = ActionRow::query()
		.filter(|row| row.id.eq(Id::<ActionRow>::from_uuid(action)))
		.first(connection)
		.await
		.map_err(db)?;
	Ok(action.map(Target::Action))
}

fn require_independent(case: &ModerationCaseRow, staff: Id<AuthAccount>) -> rpc::Result<()> {
	if case.owner_id == Some(staff) || case.reporter_id == staff {
		return Err(rpc::Error::forbidden("independentReviewer"));
	}
	Ok(())
}

/// Applies a moderation decision (`held`, `cleared`, `removed`, `under_review`).
///
/// Nobody decides a case about themselves or one they reported, and an appeal
/// goes to someone other than whoever made the decision. A decided case
/// changes only through its owner's appeal.
///
/// `seen_status` is the status the reviewer had on screen. An owner can appeal
/// once, so a decision about the report must not answer an appeal that came in
/// since.
pub async fn review_moderation_case(
	cx: &rpc::MutationCx,
	case_id: String,
	seen_status: String,
	new_status: String,
	note: String,
) -> rpc::Result<ModerationCaseDto> {
	let moderator = me(cx.context())?;
	let tx = cx.tx();
	require_active(tx, moderator).await?;
	if !is_reviewer(tx, moderator).await? {
		return Err(rpc::Error::forbidden("notReviewer"));
	}
	if !matches!(
		new_status.as_str(),
		"under_review" | "held" | "cleared" | "removed"
	) {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	let note = verily_verification::review::review_note(&note)
		.map_err(|_| rpc::Error::invalid("reviewNote"))?;
	let mut case = moderation_case(tx, &case_id).await?;
	require_independent(&case, moderator)?;
	// First, so that whoever has an old page gets the report as it is now.
	if case.status != seen_status {
		return Err(rpc::Error::conflict("caseChanged"));
	}
	match case.status.as_str() {
		"open" | "under_review" => {}
		"appealed" => {
			let decided = decision(&trail(tx, case.id).await?).map(|entry| entry.actor_id);
			if decided == Some(moderator) {
				return Err(rpc::Error::forbidden("independentReviewer"));
			}
			// Claiming an appeal would lose that it is one.
			if new_status == "under_review" {
				return Err(rpc::Error::invalid("invalidRequest"));
			}
		}
		_ => return Err(rpc::Error::conflict("alreadyResolved")),
	}
	new_status.clone_into(&mut case.status);
	case.assigned_moderator_id = Some(moderator);
	case.save(tx).await.map_err(db)?;
	audit(tx, case.id, moderator, &new_status, note).await?;
	Ok(staff_dto(case))
}

/// Asks a different member of staff to look at a hold again. Only the owner
/// may ask, once, within a week. The hold stays while they wait.
pub async fn appeal_moderation(
	cx: &rpc::MutationCx,
	case_id: String,
	reason: String,
) -> rpc::Result<ModerationCaseDto> {
	let account = me(cx.context())?;
	let tx = cx.tx();
	require_active(tx, account).await?;
	let reason = bounded_text(&reason, MAX_SAFETY_APPEAL_CHARS)?;
	let mut case = moderation_case(tx, &case_id).await?;
	if case.owner_id != Some(account) {
		// Say nothing about a case that belongs to someone else, unless they
		// reported it and so already know of it.
		return Err(if case.reporter_id == account {
			rpc::Error::conflict("cannotAppeal")
		} else {
			rpc::Error::not_found("notFound")
		});
	}
	if !can_appeal(&case, &trail(tx, case.id).await?, account, Utc::now()) {
		return Err(rpc::Error::conflict("cannotAppeal"));
	}
	"appealed".clone_into(&mut case.status);
	case.save(tx).await.map_err(db)?;
	audit(tx, case.id, account, "appealed", reason).await?;
	case_dto(tx, case, account).await
}

async fn moderation_case(connection: &impl Read, id: &str) -> rpc::Result<ModerationCaseRow> {
	let id = Id::<ModerationCaseRow>::from_uuid(parse_id(id)?);
	ModerationCaseRow::query()
		.filter(|row| row.id.eq(id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

/// Every step taken on a case, oldest first.
async fn trail(
	connection: &impl Read,
	case: Id<ModerationCaseRow>,
) -> rpc::Result<Vec<ModerationAuditRow>> {
	ModerationAuditRow::query()
		.filter(|row| row.case_id.eq(case))
		.order_by(|row| row.created_at.asc())
		.order_by(|row| row.id.asc())
		.all(connection)
		.await
		.map_err(db)
}

async fn audit(
	connection: &impl Connection,
	case_id: Id<ModerationCaseRow>,
	actor_id: Id<AuthAccount>,
	action: &str,
	note: &str,
) -> rpc::Result<()> {
	NewModerationAuditRow {
		case_id,
		actor_id,
		action: action.to_owned(),
		note: note.to_owned(),
	}
	.insert(connection)
	.await
	.map_err(db)?;
	Ok(())
}

/// The latest step that held or removed the target.
fn decision(trail: &[ModerationAuditRow]) -> Option<&ModerationAuditRow> {
	trail
		.iter()
		.rev()
		.find(|entry| matches!(entry.action.as_str(), "held" | "removed"))
}

/// One timely appeal, from the owner, against a decision a person made. A
/// hold that is still waiting for its first review has no decision to appeal.
fn can_appeal(
	case: &ModerationCaseRow,
	trail: &[ModerationAuditRow],
	account: Id<AuthAccount>,
	now: DateTime<Utc>,
) -> bool {
	case.owner_id == Some(account)
		&& matches!(case.status.as_str(), "held" | "removed")
		&& !trail.iter().any(|entry| entry.action == "appealed")
		&& decision(trail).is_some_and(|entry| now < entry.created_at + MODERATION_APPEAL_WINDOW)
}

/// Trimmed text a person wrote, long enough to act on.
fn bounded_text(text: &str, most: usize) -> rpc::Result<&str> {
	safety_text(text, most).ok_or_else(|| rpc::Error::invalid("invalidRequest"))
}

async fn build_appeal_items(
	connection: &impl Read,
	appeals: Vec<Appeal>,
) -> Result<Vec<AppealItem>, rpc::Error> {
	let mut items = Vec::with_capacity(appeals.len());
	for appeal in appeals {
		let action_title = if let Some(attempt) = Attempt::query()
			.filter(|row| row.id.eq(appeal.attempt_id))
			.first(connection)
			.await
			.map_err(db)?
		{
			ActionRow::query()
				.filter(|row| row.id.eq(attempt.action_id))
				.first(connection)
				.await
				.map_err(db)?
				.map(|a| a.title)
				.unwrap_or_default()
		} else {
			String::new()
		};
		let resolution_note = AppealResolutionRow::query()
			.filter(|row| row.appeal_id.eq(appeal.id))
			.first(connection)
			.await
			.map_err(db)?
			.map(|r| r.note);
		items.push(appeal_item(appeal, action_title, resolution_note));
	}
	Ok(items)
}

fn appeal_item(
	appeal: Appeal,
	action_title: String,
	resolution_note: Option<String>,
) -> AppealItem {
	let status = match appeal.status.as_str() {
		"open" => AppealStatus::Pending,
		"overturned" => AppealStatus::Accepted,
		"upheld" => AppealStatus::Rejected,
		_ => AppealStatus::Unavailable,
	};
	AppealItem {
		id: appeal.id.to_string(),
		attempt_id: appeal.attempt_id.to_string(),
		action_title,
		reason: appeal.reason,
		status,
		resolution_note,
		accept_blocked: false,
		reviewer_can_accept: false,
		sent_at_unix: None,
		proof_until_unix: None,
		reward_label: None,
		more_follow: false,
	}
}

/// The case as the reporter or the owner sees it.
async fn case_dto(
	connection: &impl Read,
	row: ModerationCaseRow,
	viewer: Id<AuthAccount>,
) -> rpc::Result<ModerationCaseDto> {
	let owned = row.owner_id == Some(viewer);
	let can_appeal = owned
		&& matches!(row.status.as_str(), "held" | "removed")
		&& can_appeal(&row, &trail(connection, row.id).await?, viewer, Utc::now());
	let title = if owned {
		target(connection, &row).await?.map(Target::title)
	} else {
		None
	};
	let reported = row.reporter_id == viewer;
	let mut case = staff_dto(row);
	case.can_appeal = can_appeal;
	case.owned = owned;
	case.title = title;
	if !reported {
		case.notes = None;
	}
	Ok(case)
}

fn staff_dto(row: ModerationCaseRow) -> ModerationCaseDto {
	ModerationCaseDto {
		held: holds(&row),
		id: row.id.to_string(),
		target_kind: row.target_kind,
		target_id: row.target_id,
		reason: row.reason,
		status: row.status,
		notes: row.notes,
		can_appeal: false,
		owned: false,
		title: None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entry(case: Id<ModerationCaseRow>, action: &str, at: DateTime<Utc>) -> ModerationAuditRow {
		ModerationAuditRow {
			id: Id::new(),
			case_id: case,
			actor_id: Id::new(),
			action: action.to_owned(),
			note: String::new(),
			created_at: at,
		}
	}

	fn case(status: &str, holds_on_report: bool) -> ModerationCaseRow {
		ModerationCaseRow {
			id: Id::new(),
			reporter_id: Id::new(),
			owner_id: Some(Id::new()),
			target_kind: "action".to_owned(),
			target_id: Uuid::nil().to_string(),
			reason: "spam".to_owned(),
			holds_on_report,
			status: status.to_owned(),
			notes: None,
			assigned_moderator_id: None,
			created_at: Utc::now(),
			updated_at: Utc::now(),
		}
	}

	#[test]
	fn a_report_holds_only_until_it_is_decided() {
		for held in ["held", "removed", "appealed"] {
			assert!(holds(&case(held, false)), "{held}");
		}
		for waiting in ["open", "under_review"] {
			assert!(holds(&case(waiting, true)), "{waiting}");
			assert!(!holds(&case(waiting, false)), "{waiting}");
		}
		assert!(!holds(&case("cleared", true)));
	}

	#[test]
	fn an_appeal_closes_a_week_after_the_decision() {
		let decided = Utc::now();
		let case = case("held", false);
		let owner = case.owner_id.unwrap();
		let trail = [
			entry(case.id, "reported", decided),
			entry(case.id, "held", decided),
		];
		let deadline = decided + MODERATION_APPEAL_WINDOW;
		assert!(can_appeal(
			&case,
			&trail,
			owner,
			deadline - Duration::seconds(1)
		));
		assert!(!can_appeal(&case, &trail, owner, deadline));
		assert!(!can_appeal(&case, &trail, Id::new(), decided));
		assert!(!can_appeal(&case, &trail[..1], owner, decided));
	}

	#[cfg(debug_assertions)]
	#[tokio::test]
	async fn an_account_closed_while_the_list_is_read_does_not_fail_it() {
		use super::super::attempts::settlement_tests::accepted;
		use super::super::attempts::settlement_tests::fixture;

		let db = leptoskit_db::testing::sqlite()
			.await
			.system("appeal list test");
		let (backend, action, auth) = fixture(&db, 1).await;
		// As the list read it, just before the participant left.
		let mut attempt = accepted(&db, &auth, &action, "walker@example.com").await;
		attempt.rejection_code = Some("proof_rejected".to_owned());
		crate::schema::NewAccountClosureRow {
			account_id: attempt.participant_id,
		}
		.insert(&db)
		.await
		.unwrap();
		let proofs = AppealProofs::load(&db, [&attempt]).await.unwrap();
		let blocked = is_accept_blocked(&db, &backend, &attempt, &proofs[0], false).await;
		assert!(blocked.unwrap());
	}
}
