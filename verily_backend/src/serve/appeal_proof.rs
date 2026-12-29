//! The proof an appeal is about, for whoever decides it.

use chrono::Utc;
use leptoskit_rpc as rpc;
use verily_api::AppealProof;
use verily_rewards::schema::ActionRow;

use super::attempts::decision_history;
use super::attempts::is_media;
use super::backend;
use super::db;
use super::me;
use super::measurement::from_stored;
use super::moderation::reviewable_appeal;
use super::proof_kind;
use super::requirements;
use super::review::is_reviewer;
use super::review::recorded_word;
use super::review::review_link;
use crate::schema::Evidence;

/// The rejected proof of an open appeal, for the action's creator or a Verily
/// reviewer. Asked for on its own, because the links live for five minutes and
/// the list of appeals is kept longer than that.
pub async fn get_appeal_proof(
	cx: &rpc::QueryCx,
	appeal_id: String,
) -> rpc::Result<Vec<AppealProof>> {
	let actor = me(cx.context())?;
	let backend = backend(cx.context())?;
	let (appeal, attempt, _) = reviewable_appeal(cx.db(), actor, &appeal_id).await?;
	if appeal.status != "open" {
		return Err(rpc::Error::conflict("alreadyResolved"));
	}
	let reviewer = is_reviewer(cx.db(), actor).await?;
	// The rows themselves stay the participant's: a creator may see the proof
	// of this one attempt, and only while its appeal waits for an answer.
	let system = cx
		.db()
		.connection()
		.system("show whoever decides an appeal its proof");
	let action = ActionRow::get(&system, attempt.action_id)
		.await
		.map_err(db)?;
	let now = Utc::now();
	let mut proofs = Vec::new();
	for requirement in requirements(&action)?.iter().filter(|r| r.is_required) {
		let Some(evidence) = Evidence::query()
			.filter(|row| {
				row.attempt_id.eq(attempt.id) & row.requirement_key.eq(requirement.id.to_string())
			})
			.first(&system)
			.await
			.map_err(db)?
		else {
			continue;
		};
		if decision_history(evidence.id)
			.first(&system)
			.await
			.map_err(db)?
			.is_none_or(|decision| decision.status != "rejected")
		{
			continue;
		}
		let link = review_link(backend, &evidence, requirement.kind, now);
		proofs.push(AppealProof {
			id: evidence.id.to_string(),
			kind: proof_kind(requirement.kind),
			requirement: requirement.title.clone(),
			instructions: requirement
				.verification_prompt
				.clone()
				.unwrap_or_else(|| requirement.instructions.clone()),
			spoken_word: recorded_word(&system, &evidence).await?,
			// How far someone was from the place is for Verily's reviewers.
			measured: from_stored(evidence.measurement.as_deref())
				.filter(|_| reviewer || is_media(requirement.kind)),
			media_expires_at_ms: link.as_ref().map(|read| read.expires_at.timestamp_millis()),
			media_review_url: link.map(|read| read.url),
		});
	}
	Ok(proofs)
}
