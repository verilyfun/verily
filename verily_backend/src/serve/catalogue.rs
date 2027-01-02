//! The Do catalogue, one action, and the creator's drafts.

pub(crate) mod proof_rules;
pub(crate) mod schedule;
mod uptake;

use std::collections::HashMap;
use std::slice::from_ref;

use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Tx;
use leptoskit_db::geo::Meters;
use leptoskit_db::geo::Point;
use leptoskit_db::geo::algorithms::Distance;
use leptoskit_db::geo::algorithms::Geodesic;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::ActionAvailability;
use verily_api::ActionCard;
use verily_api::ActionDetail;
use verily_api::ActionFilter;
use verily_api::ActionMapPin;
use verily_api::ActionUptake;
use verily_api::AttemptStatus;
use verily_api::CATALOGUE_PAGE;
use verily_api::CardProof;
use verily_api::DraftBlock;
use verily_api::DraftInput;
use verily_api::DraftRow;
use verily_api::DraftSaved;
use verily_api::DraftSchedule;
use verily_api::DraftStatus;
use verily_api::MapCell;
use verily_api::NEARBY_METERS;
use verily_api::PhoneMotion;
use verily_api::ProofKind;
use verily_api::ProofNeed;
use verily_api::PublishOutcome;
use verily_api::WinLimit;
use verily_rewards::Rewards;
use verily_rewards::RewardsError;
use verily_rewards::decide::publish_block;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::store;
use verily_shared::ActionAuthoringProblem;
use verily_shared::ActionDefinitionStatus;
use verily_shared::ActionMotionType;
use verily_shared::ActionOpportunity;
use verily_shared::ActionRecurrence;
use verily_shared::ActionRequirementDraft;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::CreateActionDefinitionRequest;
use verily_shared::RewardPoolStatus;
use verily_shared::RewardSummary;
use verily_verification::model_input;

use super::Backend;
use super::amount_label;
use super::attempts::is_finished;
use super::attempts::owned_attempt;
use super::attempts::status_of;
use super::attempts::video_target;
use super::backend;
use super::db;
use super::external::unconfirmable;
use super::me;
use super::moderation::held_targets;
use super::moderation::require_not_held;
use super::name;
use super::parse_id;
use super::progress;
use super::proof_kind;
use super::quick_task;
use super::require_active;
use super::requirements;
use crate::schema::Account;
use crate::schema::ActionPlace;
use crate::schema::Attempt;
use crate::schema::NewActionPlace;
use crate::schema::PLACEHOLDER_NAME;
use crate::schema::search_point;

/// How many live actions a catalogue read looks at before filtering: the
/// closest ones for Nearby, and otherwise the newest.
const SCAN: u64 = 500;
/// The most proofs one action asks for.
const MAX_PROOFS: usize = 5;
/// The widest circle an action's place may draw.
const MAX_RADIUS_METERS: i64 = 50_000;

/// Live actions that people can start, newest first; nearby search nearest first.
///
/// A card carries a place name and a radius, never a point.
pub async fn list_available_actions(
	cx: &rpc::QueryCx,
	filter: ActionFilter,
	latitude: Option<f64>,
	longitude: Option<f64>,
) -> rpc::Result<Vec<ActionCard>> {
	let viewer = me(cx.context())?;
	let backend = backend(cx.context())?;
	let mut cards = Vec::new();
	for row in available(cx.db(), filter, latitude, longitude).await? {
		let opportunity = store::opportunity(cx.db(), &backend.rewards, &row.action, viewer.uuid())
			.await
			.map_err(into_rpc)?;
		let mine = progress::current_attempt(cx.db(), viewer, &row.action, Utc::now()).await?;
		cards.push(card(&row, &opportunity, mine.as_ref()));
	}
	Ok(cards)
}

/// No caller-supplied IDs. Apply the same visibility rules and page limit
/// as the list before dropping entries without a place.
pub async fn list_action_map(
	cx: &rpc::QueryCx,
	filter: ActionFilter,
	latitude: Option<f64>,
	longitude: Option<f64>,
) -> rpc::Result<Vec<ActionMapPin>> {
	me(cx.context())?;
	Ok(available(cx.db(), filter, latitude, longitude)
		.await?
		.into_iter()
		.filter_map(|row| {
			Some(ActionMapPin {
				action_id: row.action.id.to_string(),
				cell: row.cell?,
				distance_meters: row.distance.map(|meters| {
					#[expect(
						clippy::cast_possible_truncation,
						reason = "available bounds the rounded 500 m step count to 0..=50"
					)]
					let steps = (meters / 500.0).round() as i64;
					steps * 500
				}),
			})
		})
		.collect())
}

pub(super) struct Available {
	pub action: ActionRow,
	place: Option<ActionPlace>,
	pub requirements: Vec<ActionRequirementView>,
	cell: Option<MapCell>,
	distance: Option<f64>,
}

/// What people can start now, for Do, its map and agents. At most
/// [`CATALOGUE_PAGE`], and fewer only when the candidates have no more.
pub(super) async fn available(
	connection: &impl Read,
	filter: ActionFilter,
	latitude: Option<f64>,
	longitude: Option<f64>,
) -> rpc::Result<Vec<Available>> {
	let candidates = match filter {
		ActionFilter::Nearby => closest(connection, coarse_cell(latitude, longitude)?).await?,
		_ => newest(connection).await?,
	};
	let now = Utc::now();
	let mut candidates = candidates.into_iter();
	let mut found = Vec::new();
	while found.len() < CATALOGUE_PAGE {
		// Asked about in batches as long as a page, because whatever a hold or an App
		// keeps out makes room for the next ones. The last batch can say more than
		// the page still needs.
		let mut batch = Vec::new();
		for (action, place, distance) in candidates.by_ref() {
			if !is_open(&action, now) {
				continue;
			}
			let requirements = requirements(&action)?;
			if !matches_filter(&filter, &requirements) {
				continue;
			}
			let cell = place
				.as_ref()
				.and_then(|p| MapCell::rounded(p.latitude?, p.longitude?));
			batch.push(Available {
				action,
				place,
				requirements,
				cell,
				distance,
			});
			if batch.len() == CATALOGUE_PAGE {
				break;
			}
		}
		if batch.is_empty() {
			break;
		}
		let standings = standings(connection, batch.iter().map(|row| &row.action), now).await?;
		batch.retain(|row| standings[&row.action.id] == ActionAvailability::Open);
		found.append(&mut batch);
	}
	found.truncate(CATALOGUE_PAGE);
	Ok(found)
}

/// A live action, its place, and how far that is from the search point.
type Candidate = (ActionRow, Option<ActionPlace>, Option<f64>);

/// The live actions closest to `cell`, nearest first and then newest.
///
/// The database measures between cell centres, never from the exact place:
/// the cutoff and the order can both be observed.
async fn closest(connection: &impl Read, cell: MapCell) -> rpc::Result<Vec<Candidate>> {
	let origin = search_point(cell);
	let places = ActionPlace::query()
		.filter(|place| {
			place
				.search_point
				.within_distance(&origin, Meters(NEARBY_METERS))
		})
		.filter(|place| {
			let active = name(&ActionDefinitionStatus::Active);
			place.action_id.has(|action| action.status.eq(active))
		})
		.nearest(|place| place.search_point, &origin)
		.order_by(|place| place.created_at.desc())
		.with_distance()
		.limit(SCAN)
		.all(connection)
		.await
		.map_err(db)?;
	let ids: Vec<_> = places.iter().map(|(place, _)| place.action_id).collect();
	let mut actions: HashMap<_, _> = ActionRow::query()
		.filter(|row| row.id.in_list(ids))
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|action| (action.id, action))
		.collect();
	Ok(places
		.into_iter()
		.filter_map(|(place, Meters(distance))| {
			let action = actions.remove(&place.action_id)?;
			Some((action, Some(place), Some(distance)))
		})
		.collect())
}

/// The newest live actions, with or without a place.
async fn newest(connection: &impl Read) -> rpc::Result<Vec<Candidate>> {
	let active = name(&ActionDefinitionStatus::Active);
	let actions = ActionRow::query()
		.filter(|row| row.status.eq(active))
		.order_by(|row| row.created_at.desc())
		.order_by(|row| row.id.desc())
		.limit(SCAN)
		.all(connection)
		.await
		.map_err(db)?;
	let ids: Vec<_> = actions.iter().map(|action| action.id).collect();
	let mut places: HashMap<_, _> = ActionPlace::query()
		.filter(|place| place.action_id.in_list(ids))
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|place| (place.action_id, place))
		.collect();
	Ok(actions
		.into_iter()
		.map(|action| {
			let place = places.remove(&action.id);
			(action, place, None)
		})
		.collect())
}

/// One action. Published actions are visible to everyone signed in; a draft
/// only to its creator. Anything else is not found, the same way, so the
/// answer never says which.
pub async fn get_action(cx: &rpc::QueryCx, action_id: String) -> rpc::Result<ActionDetail> {
	let viewer = me(cx.context())?;
	let backend = backend(cx.context())?;
	let id = parse_id(&action_id)?;
	let action = ActionRow::query()
		.filter(|row| row.id.eq(Id::<ActionRow>::from_uuid(id)))
		.first(cx.db())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let is_creator = action.creator_id == viewer.uuid();
	let now = Utc::now();
	let availability = standings(cx.db(), from_ref(&action), now).await?[&action.id];
	let creators_only = matches!(
		availability,
		ActionAvailability::Draft | ActionAvailability::Held
	);
	if action.status == name(&ActionDefinitionStatus::Private) || (creators_only && !is_creator) {
		return Err(rpc::Error::not_found("notFound"));
	}
	let requirements = requirements(&action)?;
	let place = place_for(cx.db(), action.id).await?;
	let opportunity = store::opportunity(cx.db(), &backend.rewards, &action, viewer.uuid())
		.await
		.map_err(into_rpc)?;
	let (rewarded, funded) = reward_state(&opportunity, now);
	// The page of a draft shows what people will see, and only its creator can read
	// it. So the reward that still waits for its escrow is there, too.
	let reward = offered_reward(&opportunity, now).or_else(|| {
		let planned = opportunity.reward.as_ref();
		planned.filter(|_| creators_only && rewarded)
	});
	let blocked_by = if opportunity.status == ActionDefinitionStatus::Draft {
		let app_unavailable = !unconfirmable(cx.db(), [&action]).await?.is_empty();
		draft_block(&opportunity, app_unavailable, now)
	} else {
		None
	};
	let schedule = schedule::read(&opportunity);
	let uptake = if is_creator {
		let counts = uptake::counts(cx.db(), viewer, [action.id]).await?;
		uptake::of(&opportunity, &counts)
	} else {
		None
	};
	let mine = progress::current_attempt(cx.db(), viewer, &action, now).await?;
	let proofs = proof_needs(cx.db(), backend, mine.as_ref(), &requirements, now).await?;
	let mine = match &mine {
		Some(attempt) => {
			let mut answers =
				progress::appeal_answers(cx.db(), std::slice::from_ref(attempt)).await?;
			let answer = answers.remove(&attempt.id);
			Some(progress::attempt_row(cx, attempt, Some(&action), answer).await?)
		}
		None => None,
	};
	let again_at = mine
		.as_ref()
		.filter(|mine| {
			mine.status != AttemptStatus::CollectingEvidence || mine.waiting_for.is_some()
		})
		// Nobody knows when it can be done again while it can't be done now.
		.filter(|_| availability == ActionAvailability::Open)
		.and_then(|_| progress::next_period(&action, now))
		.map(|again| again.to_rfc3339());
	Ok(ActionDetail {
		id: action.id.to_string(),
		title: action.title.clone(),
		summary: action.description.clone(),
		creator: action.creator_display_name.clone(),
		place_name: place
			.as_ref()
			.map(|place| place.place_name.clone())
			.unwrap_or_default(),
		radius_meters: place.as_ref().map_or(0, ActionPlace::pin_radius),
		proofs,
		reward_label: reward_label(reward),
		rewarded,
		funded,
		paused: action.status == name(&ActionDefinitionStatus::Paused),
		payouts_remaining: reward.map(|reward| reward.payouts_remaining),
		win_limit: reward.map(|reward| WinLimit {
			won: reward.my_wins,
			most: reward.max_wins_per_account,
		}),
		viewer_is_creator: is_creator,
		availability: Some(availability),
		blocked_by,
		opens_at: schedule.opens_at,
		closes_at: schedule.closes_at,
		recurrence: Some(schedule.recurrence),
		uptake,
		mine,
		again_at,
	})
}

/// What the action asks for, with what the server already has for `mine`.
async fn proof_needs(
	connection: &impl Read,
	backend: &Backend,
	mine: Option<&Attempt>,
	requirements: &[ActionRequirementView],
	now: chrono::DateTime<Utc>,
) -> rpc::Result<Vec<ProofNeed>> {
	let mut proofs = Vec::with_capacity(requirements.len());
	for requirement in requirements {
		let sent = match mine {
			Some(attempt) => is_finished(connection, backend, attempt, requirement, now).await?,
			None => false,
		};
		proofs.push(proof_need(requirement, sent));
	}
	Ok(proofs)
}

/// What one proof asks a person to do: the creator's words to people, a
/// movement's target, what a quick check looks for, how long to record and
/// whether to say a word. How those are measured, and the prompt a model gets,
/// aren't part of this.
fn proof_need(requirement: &ActionRequirementView, sent: bool) -> ProofNeed {
	let kind = proof_kind(requirement.kind);
	let (movement_kind, target_repetitions) = video_target(requirement);
	ProofNeed {
		id: requirement.id.to_string(),
		kind,
		title: requirement.title.clone(),
		live: kind.needs_live_capture(),
		instructions: Some(requirement.instructions.trim())
			.filter(|text| !text.is_empty())
			.map(ToOwned::to_owned),
		sent,
		movement_kind,
		target_repetitions,
		motion: phone_motion(requirement),
		quick_check: requirement
			.local_check
			.as_ref()
			.map(|check| verily_api::QuickCheckFor {
				task: quick_task(check.task),
				label: check.label.clone(),
			}),
		recording: super::attempts::recording_limits(requirement),
		spoken_word: requirement.spoken_challenge_required,
	}
}

/// What the person's own attempt asks for in one step, so that the capture
/// screen can say it. An App's private action has no page that would.
pub async fn get_proof_step(
	cx: &rpc::QueryCx,
	attempt_id: String,
	requirement_id: String,
) -> rpc::Result<ProofNeed> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	let attempt = owned_attempt(cx.db(), participant, &attempt_id).await?;
	let requirement_id = parse_id(&requirement_id)?;
	let action = ActionRow::get(cx.db(), attempt.action_id)
		.await
		.map_err(db)?;
	let requirement = requirements(&action)?
		.into_iter()
		.find(|requirement| requirement.id == requirement_id)
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let sent = is_finished(cx.db(), backend, &attempt, &requirement, Utc::now()).await?;
	Ok(proof_need(&requirement, sent))
}

/// Loads one of the creator's own actions into an editable [`DraftInput`].
pub async fn get_draft(cx: &rpc::QueryCx, action_id: String) -> rpc::Result<DraftInput> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	let action = owned_action(cx.db(), creator, parse_id(&action_id)?).await?;
	stored_draft(cx.db(), &backend.rewards, &action).await
}

pub(super) async fn stored_draft(
	connection: &impl Read,
	rewards: &Rewards,
	action: &ActionRow,
) -> rpc::Result<DraftInput> {
	let reqs = requirements(action)?;
	let place = place_for(connection, action.id).await?;
	let opportunity = store::opportunity(connection, rewards, action, action.creator_id)
		.await
		.map_err(into_rpc)?;
	let reward_amount = opportunity
		.reward
		.as_ref()
		.map(|r| format_atoms_plain(r.amount_per_payout, r.decimals))
		.unwrap_or_default();
	Ok(DraftInput {
		id: Some(action.id.to_string()),
		revision: Some(action.revision),
		status: match opportunity.status {
			ActionDefinitionStatus::Draft => DraftStatus::Draft,
			ActionDefinitionStatus::Active => DraftStatus::Live,
			ActionDefinitionStatus::Paused => DraftStatus::Paused,
			ActionDefinitionStatus::Completed => DraftStatus::Completed,
			ActionDefinitionStatus::Private => return Err(rpc::Error::not_found("notFound")),
		},
		title: action.title.clone(),
		summary: action.description.clone(),
		place_name: place
			.as_ref()
			.map(|p| p.place_name.clone())
			.unwrap_or_default(),
		radius_meters: place.as_ref().map_or(0, |p| p.radius_meters),
		reward_amount,
		schedule: Some(schedule::read(&opportunity)),
		motion: reqs
			.iter()
			.find(|r| r.kind == ActionRequirementKind::Motion)
			.and_then(phone_motion),
		proof_rules: reqs
			.iter()
			.map(proof_rules::to_rule)
			.collect::<rpc::Result<_>>()?,
		proofs: reqs.into_iter().map(|r| proof_kind(r.kind)).collect(),
		latitude: place.as_ref().and_then(|p| p.latitude),
		longitude: place.as_ref().and_then(|p| p.longitude),
	})
}

/// The signed-in creator's drafts and live actions, most recently changed first.
pub async fn list_my_actions(cx: &rpc::QueryCx) -> rpc::Result<Vec<DraftRow>> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	let private = name(&ActionDefinitionStatus::Private);
	let actions = ActionRow::query()
		.filter(|row| row.creator_id.eq(creator.uuid()) & row.status.ne(private))
		.order_by(|row| row.updated_at.desc())
		.limit(200)
		.all(cx.db())
		.await
		.map_err(db)?;
	let counts = uptake::counts(cx.db(), creator, actions.iter().map(|action| action.id)).await?;
	let now = Utc::now();
	let standings = standings(cx.db(), &actions, now).await?;
	let is_draft = |action: &ActionRow| standings[&action.id] == ActionAvailability::Draft;
	let drafts = actions.iter().filter(|action| is_draft(action));
	let unconfirmable = unconfirmable(cx.db(), drafts).await?;
	let mut rows = Vec::with_capacity(actions.len());
	for action in actions {
		let opportunity = store::opportunity(cx.db(), &backend.rewards, &action, creator.uuid())
			.await
			.map_err(into_rpc)?;
		let availability = standings[&action.id];
		let uptake = uptake::of(&opportunity, &counts);
		let blocked_by = is_draft(&action)
			.then(|| draft_block(&opportunity, unconfirmable.contains(&action.id), now))
			.flatten();
		let row = draft_row(action, &opportunity, availability, uptake, now);
		rows.push(DraftRow { blocked_by, ..row });
	}
	Ok(rows)
}

/// One of the creator's own actions, as their list and a pause answer it. Only
/// the list has drafts, and says what keeps one from going live.
fn draft_row(
	action: ActionRow,
	opportunity: &ActionOpportunity,
	availability: ActionAvailability,
	uptake: Option<ActionUptake>,
	now: chrono::DateTime<Utc>,
) -> DraftRow {
	let (rewarded, funded) = reward_state(opportunity, now);
	DraftRow {
		id: action.id.to_string(),
		rewarded,
		funded,
		has_escrow: has_escrow(opportunity),
		live: action.status == name(&ActionDefinitionStatus::Active),
		paused: action.status == name(&ActionDefinitionStatus::Paused),
		availability: Some(availability),
		closed_for_good: closed_for_good(opportunity, now),
		blocked_by: None,
		opens_at_unix: action.opens_at.map(|opens| opens.timestamp()),
		uptake,
		title: action.title,
	}
}

/// Pauses or resumes one of the creator's own published actions.
pub async fn pause_action(
	cx: &rpc::MutationCx,
	action_id: String,
	paused: bool,
) -> rpc::Result<DraftRow> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let mut action = owned_action(cx.tx(), creator, parse_id(&action_id)?).await?;
	let active_str = name(&ActionDefinitionStatus::Active);
	let paused_str = name(&ActionDefinitionStatus::Paused);
	if action.status != active_str && action.status != paused_str {
		return Err(rpc::Error::invalid("actionNotPublished"));
	}
	if !paused {
		require_not_held(cx.tx(), action.id).await?;
		proof_rules::authorize_stored(cx.tx(), creator, &action).await?;
		store::ensure_can_go_live(cx.tx(), action.id)
			.await
			.map_err(into_rpc)?;
	}
	action.status = if paused { paused_str } else { active_str };
	action.updated_at = Utc::now();
	action.save(cx.tx()).await.map_err(db)?;
	let opportunity = store::opportunity(cx.tx(), &backend.rewards, &action, creator.uuid())
		.await
		.map_err(into_rpc)?;
	let now = Utc::now();
	let availability = standings(cx.tx(), from_ref(&action), now).await?[&action.id];
	// The list asks again after a pause, which doesn't change any count.
	Ok(draft_row(action, &opportunity, availability, None, now))
}

/// Saves a new draft, or replaces the version of the creator's own that they
/// read. Anything newer stays, and the save is refused as `revisionConflict`.
///
/// Saving never funds anything: a reward becomes a draft pool that still has to
/// be escrowed and read back from chain state.
///
/// A form without a draft yet sends the id it chose for one as `new_id`. When
/// the answer to its first save gets lost, it sends that save again, and the id
/// leads to the draft that is already there. One that says anything else is
/// refused like any other save: it can be older than what is stored, and only a
/// revision would tell.
pub async fn save_action(
	cx: &rpc::MutationCx,
	draft: DraftInput,
	new_id: Option<String>,
) -> rpc::Result<DraftSaved> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let (existing, new_id) =
		saved_before(cx.tx(), creator, draft.id.as_deref(), new_id.as_deref()).await?;
	let previous = existing
		.as_ref()
		.map(requirements)
		.transpose()?
		.unwrap_or_default();
	let decimals = backend.rewards.decimals;
	if let Some(action) = existing
		.as_ref()
		.filter(|action| draft.revision != Some(action.revision))
	{
		let stored = stored_draft(cx.tx(), &backend.rewards, action).await?;
		// Pressed again after the first answer got lost: it's what is stored.
		if stored.status.is_draft() && same_contents(&draft, &stored, &previous, decimals) {
			return Ok(DraftSaved {
				id: action.id.to_string(),
				revision: action.revision,
			});
		}
		return Err(rpc::Error::conflict("revisionConflict"));
	}
	let content = DraftContent::parse(&draft, decimals, &previous)?;
	if let Some(app) = content
		.requirements
		.iter()
		.find(|r| r.kind == ActionRequirementKind::ExternalApp)
	{
		proof_rules::authorize_app(cx.tx(), creator, app.app_id, app.app_verification_mode).await?;
	}
	let saved = match existing {
		None => {
			let display_name = display_name(cx.tx(), creator).await?;
			let schedule = draft
				.schedule
				.unwrap_or_else(|| schedule::legacy(DraftSchedule::default()));
			let request = content.request(action_key(&content.title), schedule)?;
			store::create_action_with_id(
				cx.tx(),
				&backend.rewards,
				new_id.unwrap_or_else(Id::new),
				creator.uuid(),
				&display_name,
				&request,
			)
			.await
			.map_err(|error| match error {
				// The same form's other save made the draft since it was looked
				// for. Running again finds it.
				RewardsError::Conflict(_) => rpc::Error::Contended,
				error => into_rpc(error),
			})?
		}
		Some(action) => {
			// An older editor only knows the amount. Keep the stored window and
			// pool terms, including the exact expiry, on unrelated changes.
			let schedule = if let Some(schedule) = draft.schedule {
				schedule
			} else {
				let current =
					store::opportunity(cx.tx(), &backend.rewards, &action, creator.uuid())
						.await
						.map_err(into_rpc)?;
				schedule::legacy(schedule::read(&current))
			};
			let request = content.request(action.action_key.clone(), schedule)?;
			store::save_action(
				cx.tx(),
				&backend.rewards,
				creator.uuid(),
				action.id.uuid(),
				action.revision,
				&request,
			)
			.await
			.map_err(into_rpc)?
		}
	};

	save_place(
		cx.tx(),
		Id::from_uuid(saved.id),
		content,
		// Only a rules-aware editor can explicitly clear an optional pin.
		!draft.proof_rules.is_empty(),
	)
	.await?;
	Ok(DraftSaved {
		id: saved.id.to_string(),
		revision: saved.revision,
	})
}

/// The creator's own action that a save is about, if it's stored already. When
/// the draft names none, the id its form chose comes back too.
async fn saved_before(
	tx: &Tx,
	creator: Id<AuthAccount>,
	id: Option<&str>,
	new_id: Option<&str>,
) -> rpc::Result<(Option<ActionRow>, Option<Id<ActionRow>>)> {
	if let Some(id) = id.map(str::trim).filter(|id| !id.is_empty()) {
		let action = owned_action(tx, creator, parse_id(id)?).await?;
		return Ok((Some(action), None));
	}
	let Some(new_id) = new_id else {
		return Ok((None, None));
	};
	let new_id = Id::from_uuid(parse_id(new_id)?);
	if ActionRow::find(tx, new_id).await.map_err(db)?.is_none() {
		return Ok((None, Some(new_id)));
	}
	// The id is taken, so what's there has to be theirs.
	let action = owned_action(tx, creator, new_id.uuid()).await?;
	Ok((Some(action), Some(new_id)))
}

/// Whether saving `sent` would store what `stored` already says.
fn same_contents(
	sent: &DraftInput,
	stored: &DraftInput,
	previous: &[ActionRequirementView],
	decimals: i64,
) -> bool {
	let read = |draft: &DraftInput| {
		let content = DraftContent::parse(draft, decimals, previous).ok()?;
		let request = content
			.request(String::new(), draft.schedule.clone()?)
			.ok()?;
		Some((content, request))
	};
	read(sent).is_some_and(|sent| read(stored) == Some(sent))
}

/// Saves where an action happens. The exact pin and the public search point
/// always change together, so a search can never point at an old place.
async fn save_place(
	tx: &Tx,
	action_id: Id<ActionRow>,
	content: DraftContent,
	may_clear: bool,
) -> rpc::Result<()> {
	let search_point = content
		.latitude
		.zip(content.longitude)
		.and_then(|(lat, lon)| MapCell::rounded(lat, lon))
		.map(search_point);
	if let Some(mut place) = place_for(tx, action_id).await? {
		place.place_name = content.place_name;
		place.radius_meters = content.radius_meters;
		if content.latitude.is_some() || may_clear {
			place.latitude = content.latitude;
			place.longitude = content.longitude;
			place.search_point = search_point;
		}
		place.save(tx).await.map_err(db)?;
	} else {
		NewActionPlace {
			action_id,
			place_name: content.place_name,
			radius_meters: content.radius_meters,
			latitude: content.latitude,
			longitude: content.longitude,
			search_point,
		}
		.insert(tx)
		.await
		.map_err(db)?;
	}
	Ok(())
}

/// Publishes one of the creator's drafts, if it's still at the `revision` they
/// read. A rewarded draft publishes only
/// once `verily_rewards` has read its escrow from chain state; until then the
/// answer is "not published, not funded", and nothing changes.
///
/// `with_reward` is what they confirmed. A draft goes live only if that's still
/// true: `poolEnded` when its reward has ended since. A repeated request and a
/// paused action publish nothing new, so neither is asked.
///
/// A draft that has closed is refused: `draftClosed` without a reward,
/// `rewardAfterClosing` while it runs, and `poolEnded` after it has ended.
pub async fn publish_action(
	cx: &rpc::MutationCx,
	action_id: String,
	revision: i64,
	with_reward: bool,
) -> rpc::Result<PublishOutcome> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let action = owned_action(cx.tx(), creator, parse_id(&action_id)?).await?;
	require_not_held(cx.tx(), action.id).await?;
	proof_rules::authorize_stored(cx.tx(), creator, &action).await?;
	let draft = action.status == name(&ActionDefinitionStatus::Draft);
	match store::publish_action(
		cx.tx(),
		&backend.rewards,
		creator.uuid(),
		action.id.uuid(),
		revision,
	)
	.await
	{
		Ok(published) => {
			let (rewarded, funded) = reward_state(&published, Utc::now());
			// An error rolls the publishing back.
			if draft && with_reward != funded {
				return Err(if with_reward {
					rpc::Error::invalid("poolEnded")
				} else {
					rpc::Error::conflict("revisionConflict")
				});
			}
			Ok(PublishOutcome {
				published: published.status == ActionDefinitionStatus::Active,
				rewarded,
				funded,
			})
		}
		Err(RewardsError::Authoring(ActionAuthoringProblem::RewardNotFunded)) => {
			Ok(PublishOutcome {
				published: false,
				rewarded: true,
				funded: false,
			})
		}
		Err(error) => Err(into_rpc(error)),
	}
}

/// What the editor sent, checked: the text crosses no model unchecked.
#[derive(PartialEq)]
struct DraftContent {
	title: String,
	summary: String,
	place_name: String,
	radius_meters: i64,
	latitude: Option<f64>,
	longitude: Option<f64>,
	requirements: Vec<ActionRequirementDraft>,
	amount_per_payout: Option<i64>,
}

impl DraftContent {
	fn parse(
		draft: &DraftInput,
		decimals: i64,
		previous: &[ActionRequirementView],
	) -> Result<Self, rpc::Error> {
		let title =
			model_input::validate_short_copy(&draft.title).map_err(|error| unsafe_text(&error))?;
		let place_name = model_input::validate_short_copy(&draft.place_name)
			.map_err(|error| unsafe_text(&error))?;
		let summary = model_input::validate_description(&draft.summary)
			.map_err(|error| unsafe_text(&error))?;
		if !(0..=MAX_RADIUS_METERS).contains(&draft.radius_meters) {
			return Err(rpc::Error::invalid("invalidRequest"));
		}
		let (latitude, longitude) = match (draft.latitude, draft.longitude) {
			(Some(lat), Some(lon)) => {
				if !lat.is_finite()
					|| !lon.is_finite()
					|| !(-90.0..=90.0).contains(&lat)
					|| !(-180.0..=180.0).contains(&lon)
				{
					return Err(rpc::Error::invalid("invalidRequest"));
				}
				(Some(lat), Some(lon))
			}
			(None, None) => (None, None),
			_ => return Err(rpc::Error::invalid("invalidRequest")),
		};
		if draft.proofs.is_empty() || draft.proofs.len() > MAX_PROOFS {
			return Err(rpc::Error::invalid("invalidRequest"));
		}
		if draft.proofs.contains(&ProofKind::Presence)
			&& (latitude.is_none() || draft.radius_meters == 0)
		{
			return Err(rpc::Error::invalid("invalidRequest"));
		}
		if let Some(target) = draft.motion
			&& (!draft.proofs.contains(&ProofKind::Movement) || !target.is_valid())
		{
			return Err(rpc::Error::invalid("invalidMotion"));
		}
		let requirements = proof_rules::build(draft, previous)?;
		let amount_per_payout = match draft.reward_amount.trim() {
			"" => None,
			amount => Some(parse_amount(amount, decimals)?),
		};
		Ok(Self {
			title,
			summary,
			place_name,
			radius_meters: draft.radius_meters,
			latitude,
			longitude,
			requirements,
			amount_per_payout,
		})
	}

	fn request(
		&self,
		action_key: String,
		schedule: DraftSchedule,
	) -> rpc::Result<CreateActionDefinitionRequest> {
		let (opens_at, closes_at) = schedule::window(&schedule)?;
		let reward = self
			.amount_per_payout
			.map(|amount| schedule::terms(&schedule, amount))
			.transpose()?;
		Ok(CreateActionDefinitionRequest {
			action_key,
			title: self.title.clone(),
			description: self.summary.clone(),
			recurrence: match schedule.recurrence {
				verily_api::DraftRecurrence::Once => ActionRecurrence::Once,
				verily_api::DraftRecurrence::Daily => ActionRecurrence::Daily,
			},
			time_zone: schedule.time_zone,
			max_verified_completions: schedule.max_verified_completions,
			opens_at,
			closes_at,
			requirements: self.requirements.clone(),
			reward,
		})
	}
}

/// Custom axes and targets outside the picker stay intact on unrelated edits.
fn phone_motion(req: &ActionRequirementView) -> Option<PhoneMotion> {
	use verily_shared::ActionMotionAxis::{Pitch, Yaw};

	let repetitions = || u32::try_from(req.target_repetitions.unwrap_or(1)).ok();
	let target = match (req.motion_type?, req.motion_axis) {
		(ActionMotionType::Rotation, Some(Yaw)) => PhoneMotion::Rotation {
			repetitions: repetitions()?,
		},
		(ActionMotionType::Shake, Some(Pitch)) => PhoneMotion::Shake {
			repetitions: repetitions()?,
		},
		(ActionMotionType::Stillness, _) => PhoneMotion::Stillness {
			seconds: u32::try_from(req.min_duration_seconds.unwrap_or(1)).ok()?,
		},
		_ => return None,
	};
	target.is_valid().then_some(target)
}

fn set_phone_motion(req: &mut ActionRequirementDraft, target: PhoneMotion) {
	use verily_shared::ActionMotionAxis::{Any, Pitch, Yaw};
	use verily_shared::ActionMotionType::{Rotation, Shake, Stillness};

	let (kind, axis, repetitions, seconds) = match target {
		PhoneMotion::Rotation { repetitions } => (Rotation, Yaw, repetitions, 1),
		PhoneMotion::Shake { repetitions } => {
			// Signed X peaks alternate left/right. Magnitude alone loses the sign.
			req.min_peak_acceleration_meters_per_second_squared = Some(5.0);
			(Shake, Pitch, repetitions, 1)
		}
		PhoneMotion::Stillness { seconds } => {
			req.min_angular_speed_radians_per_second = Some(0.1);
			req.max_angular_speed_radians_per_second = Some(0.5);
			(Stillness, Any, 1, seconds)
		}
	};
	req.motion_type = Some(kind);
	req.motion_axis = Some(axis);
	req.target_repetitions = Some(i64::from(repetitions));
	req.min_duration_seconds = Some(i64::from(seconds));
	req.max_duration_seconds = Some(i64::from(
		verily_verification::motion::MAXIMUM_DURATION_SECONDS,
	));
}

/// Older clients omit the target. Even a current editor only owns the count
/// or hold time, so keep the stored thresholds unless the creator switches type.
fn preserve_motion_rule(
	next: &mut ActionRequirementDraft,
	old: &ActionRequirementView,
) -> rpc::Result<()> {
	if next.motion_type.is_some()
		&& (next.motion_type != old.motion_type || phone_motion(old).is_none())
	{
		return Ok(());
	}
	let edit = next.motion_type;
	next.requirement_key.clone_from(&old.requirement_key);
	next.title.clone_from(&old.title);
	next.instructions.clone_from(&old.instructions);
	next.is_required = old.is_required;
	next.movement_kind = old.movement_kind;
	next.motion_type = old.motion_type;
	next.motion_axis = old.motion_axis;
	if !matches!(
		edit,
		Some(ActionMotionType::Rotation | ActionMotionType::Shake)
	) {
		next.target_repetitions = old.target_repetitions;
	}
	if edit != Some(ActionMotionType::Stillness) {
		next.min_duration_seconds = old.min_duration_seconds;
	} else if let (Some(seconds), Some(limit)) =
		(next.min_duration_seconds, old.max_duration_seconds)
		&& Some(seconds) != old.min_duration_seconds
		&& seconds >= limit
	{
		return Err(rpc::Error::invalid("invalidMotion"));
	}
	next.max_duration_seconds = old.max_duration_seconds;
	next.min_angular_speed_radians_per_second = old.min_angular_speed_radians_per_second;
	next.max_angular_speed_radians_per_second = old.max_angular_speed_radians_per_second;
	next.min_axis_dominance = old.min_axis_dominance;
	next.min_free_fall_milliseconds = old.min_free_fall_milliseconds;
	next.max_free_fall_milliseconds = old.max_free_fall_milliseconds;
	next.min_peak_acceleration_meters_per_second_squared =
		old.min_peak_acceleration_meters_per_second_squared;
	next.max_peak_acceleration_meters_per_second_squared =
		old.max_peak_acceleration_meters_per_second_squared;
	Ok(())
}

fn unsafe_text(error: &model_input::ModelInputError) -> rpc::Error {
	match error {
		model_input::ModelInputError::Length => rpc::Error::invalid("invalidRequest"),
		model_input::ModelInputError::Unsafe => rpc::Error::invalid("unsafeText"),
	}
}

/// Defaults for phone proof, including drafts from clients without rules.
pub(crate) fn requirement_for(
	kind: ProofKind,
	radius_meters: i64,
) -> Result<ActionRequirementDraft, rpc::Error> {
	let draft = match kind {
		ProofKind::Photo => ActionRequirementDraft::new(
			"photo",
			ActionRequirementKind::Photo,
			"Photo",
			"Take the photo in the app.",
			true,
		),
		ProofKind::Video | ProofKind::Audio => {
			let (key, requirement_kind, title, instructions) = if kind == ProofKind::Video {
				(
					"video",
					ActionRequirementKind::Video,
					"Video",
					"Record the video in the app and say the word on screen.",
				)
			} else {
				(
					"audio",
					ActionRequirementKind::Audio,
					"Audio",
					"Record the audio in the app and say the word on screen.",
				)
			};
			let mut draft =
				ActionRequirementDraft::new(key, requirement_kind, title, instructions, true);
			draft.min_duration_seconds = Some(3);
			draft.max_duration_seconds = Some(300);
			draft.spoken_challenge_required = Some(true);
			draft
		}
		ProofKind::Presence => {
			let mut draft = ActionRequirementDraft::new(
				"presence",
				ActionRequirementKind::Location,
				"Be there",
				"Check in from the place.",
				true,
			);
			#[allow(clippy::cast_precision_loss, reason = "a radius is at most 50 km")]
			let radius = radius_meters as f64;
			draft.radius_meters = (radius_meters > 0).then_some(radius);
			draft
		}
		ProofKind::Movement => ActionRequirementDraft::new(
			"movement",
			ActionRequirementKind::Motion,
			"Movement",
			"Do the movement with your phone.",
			true,
		),
		ProofKind::VenueCode => ActionRequirementDraft::new(
			"venue-code",
			ActionRequirementKind::QrCode,
			"Venue code",
			"Scan the code at the venue.",
			true,
		),
		// Partner confirmation needs a separately authorized App.
		ProofKind::Note | ProofKind::App => {
			return Err(rpc::Error::invalid("unsupportedProof"));
		}
	};
	Ok(draft)
}

/// A token amount as typed, `2.5`, in atoms. No sign, no exponent, and no
/// more places than the token has.
fn parse_amount(text: &str, decimals: i64) -> Result<i64, rpc::Error> {
	let invalid = || rpc::Error::invalid("invalidRequest");
	let places = usize::try_from(decimals).map_err(|_| invalid())?;
	let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
	let digits = |part: &str| part.chars().all(|character| character.is_ascii_digit());
	if whole.is_empty() || !digits(whole) || !digits(fraction) || fraction.len() > places {
		return Err(invalid());
	}
	let padded = format!("{whole}{fraction:0<places$}");
	let atoms: i64 = padded.parse().map_err(|_| invalid())?;
	if atoms < 1 {
		return Err(invalid());
	}
	Ok(atoms)
}

fn format_atoms_plain(atoms: i64, decimals: i64) -> String {
	let decimals = u32::try_from(decimals.clamp(0, 18)).unwrap_or(0);
	let scale = 10_i128.pow(decimals);
	let atoms = i128::from(atoms);
	let whole = atoms / scale;
	let fraction = (atoms % scale).abs();
	if fraction == 0 {
		return whole.to_string();
	}
	let digits = format!("{fraction:0width$}", width = decimals as usize);
	format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// The title's letters and a random suffix. An App's server names the action by
/// it, so the creator finds it on the page of the App that confirms the action.
fn action_key(title: &str) -> String {
	let mut slug = String::new();
	for character in title.chars().flat_map(char::to_lowercase) {
		if character.is_ascii_alphanumeric() {
			slug.push(character);
		} else if !slug.ends_with('-') && !slug.is_empty() {
			slug.push('-');
		}
		if slug.len() >= 40 {
			break;
		}
	}
	let slug = slug.trim_matches('-');
	let suffix = &Uuid::new_v4().simple().to_string()[..8];
	if slug.is_empty() {
		format!("action-{suffix}")
	} else {
		format!("{slug}-{suffix}")
	}
}

/// The creator's own action, or not found: someone else's draft looks the
/// same as no draft.
pub(super) async fn owned_action(
	connection: &impl Read,
	creator: Id<AuthAccount>,
	action_id: Uuid,
) -> Result<ActionRow, rpc::Error> {
	ActionRow::query()
		.filter(|row| {
			row.id.eq(Id::<ActionRow>::from_uuid(action_id))
				& row.creator_id.eq(creator.uuid())
				& row.status.ne(name(&ActionDefinitionStatus::Private))
		})
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

pub(crate) async fn display_name(
	connection: &impl Read,
	account: Id<AuthAccount>,
) -> Result<String, rpc::Error> {
	Ok(Account::query()
		.filter(|row| row.id.eq(account))
		.first(connection)
		.await
		.map_err(db)?
		.map_or_else(
			|| PLACEHOLDER_NAME.to_owned(),
			|account| account.display_name,
		))
}

pub(super) async fn place_for(
	connection: &impl Read,
	action_id: Id<ActionRow>,
) -> Result<Option<ActionPlace>, rpc::Error> {
	ActionPlace::query()
		.filter(|row| row.action_id.eq(action_id))
		.first(connection)
		.await
		.map_err(db)
}

/// Published, inside its open and close times, and not yet full.
pub(super) fn is_open(action: &ActionRow, now: chrono::DateTime<Utc>) -> bool {
	availability(action, now) == ActionAvailability::Open
}

/// Whether an attempt that already began may still send proof. The action
/// behind an App's request takes proof only this way, so nobody else joins it.
pub(super) fn accepts_proof(action: &ActionRow, now: chrono::DateTime<Utc>) -> bool {
	is_open(action, now)
		|| (action.status == name(&ActionDefinitionStatus::Private) && within_limits(action, now))
}

fn within_limits(action: &ActionRow, now: chrono::DateTime<Utc>) -> bool {
	within_dates(action, now) && !is_full(action)
}

/// Whether `at` is between its open and close times. It can be paused or full
/// all the same.
pub(super) fn within_dates(action: &ActionRow, at: chrono::DateTime<Utc>) -> bool {
	action.opens_at.is_none_or(|opens| opens <= at)
		&& action.closes_at.is_none_or(|closes| closes > at)
}

/// Whether it has every verified completion its creator asked for.
pub(super) fn is_full(action: &ActionRow) -> bool {
	action
		.max_verified_completions
		.is_some_and(|limit| action.verified_completions >= limit)
}

/// Whether the action can be started, or the most lasting reason it can't. A
/// closed action isn't called paused, because resuming it wouldn't open it.
pub(super) fn availability(action: &ActionRow, now: chrono::DateTime<Utc>) -> ActionAvailability {
	let is = |status| action.status == name(&status);
	if is(ActionDefinitionStatus::Completed) {
		ActionAvailability::Completed
	} else if !is(ActionDefinitionStatus::Active) && !is(ActionDefinitionStatus::Paused) {
		ActionAvailability::Draft
	} else if action.closes_at.is_some_and(|closes| closes <= now) {
		ActionAvailability::Closed
	} else if is_full(action) {
		ActionAvailability::Full
	} else if is(ActionDefinitionStatus::Paused) {
		ActionAvailability::Paused
	} else if action.opens_at.is_some_and(|opens| opens > now) {
		ActionAvailability::NotYetOpen
	} else {
		ActionAvailability::Open
	}
}

/// Where each of these actions stands, for its page and for every list. A hold
/// for safety comes first, then what [`availability`] says, and only what would
/// be open waits for its App.
pub(super) async fn standings<'a>(
	connection: &impl Read,
	actions: impl IntoIterator<Item = &'a ActionRow>,
	now: chrono::DateTime<Utc>,
) -> rpc::Result<HashMap<Id<ActionRow>, ActionAvailability>> {
	let actions: Vec<_> = actions.into_iter().collect();
	let ids = actions.iter().map(|action| action.id.to_string());
	let held = held_targets(connection, "action", ids).await.map_err(db)?;
	let stands = |action: &ActionRow| {
		if held.contains(&action.id.to_string()) {
			ActionAvailability::Held
		} else {
			availability(action, now)
		}
	};
	let mut standings: HashMap<_, _> = actions
		.iter()
		.map(|action| (action.id, stands(action)))
		.collect();
	let open = actions
		.into_iter()
		.filter(|action| standings[&action.id] == ActionAvailability::Open);
	for action in unconfirmable(connection, open).await? {
		standings.insert(action, ActionAvailability::AppUnavailable);
	}
	Ok(standings)
}

fn matches_filter(filter: &ActionFilter, requirements: &[ActionRequirementView]) -> bool {
	let has = |kind: ActionRequirementKind| {
		requirements
			.iter()
			.any(|requirement| requirement.kind == kind)
	};
	match filter {
		ActionFilter::All | ActionFilter::Nearby => true,
		ActionFilter::Place => has(ActionRequirementKind::Location),
		ActionFilter::Movement => {
			has(ActionRequirementKind::Motion) || requirements.iter().any(counts_reps)
		}
		ActionFilter::VenueCode => has(ActionRequirementKind::QrCode),
		ActionFilter::Apps => has(ActionRequirementKind::ExternalApp),
	}
}

fn card(row: &Available, opportunity: &ActionOpportunity, mine: Option<&Attempt>) -> ActionCard {
	let Available {
		action,
		requirements,
		..
	} = row;
	let place = row.place.as_ref();
	let mut proofs = Vec::new();
	for requirement in requirements {
		let proof = CardProof {
			kind: proof_kind(requirement.kind),
			counts_reps: counts_reps(requirement),
		};
		if !proofs.contains(&proof) {
			proofs.push(proof);
		}
	}
	ActionCard {
		id: action.id.to_string(),
		title: action.title.clone(),
		creator: action.creator_display_name.clone(),
		place_name: place
			.map(|place| place.place_name.clone())
			.unwrap_or_default(),
		radius_meters: place.map_or(0, ActionPlace::pin_radius),
		proof_count: i64::try_from(requirements.len()).unwrap_or(i64::MAX),
		// A card can't say that none is left, or that this person has won the most
		// they can, as the action's page does.
		reward_label: reward_label(offered_reward(opportunity, Utc::now()).filter(|reward| {
			reward.payouts_remaining > 0 && reward.my_wins < reward.max_wins_per_account
		})),
		proofs,
		mine: mine.map(|attempt| status_of(&attempt.status)),
	}
}

fn counts_reps(requirement: &ActionRequirementView) -> bool {
	video_target(requirement).0.is_some()
}

/// The reward that runs at `now`, or nothing. It can have no payouts left.
/// Its escrow was read from chain state, and it has not ended: proof that
/// arrives after `expires_at` is never paid, so it must not be advertised.
fn offered_reward(
	opportunity: &ActionOpportunity,
	now: chrono::DateTime<Utc>,
) -> Option<&RewardSummary> {
	opportunity
		.reward
		.as_ref()
		.filter(|reward| reward.status == RewardPoolStatus::Funded && now < reward.expires_at)
}

/// What a reward pays, or empty without one.
fn reward_label(reward: Option<&RewardSummary>) -> String {
	reward
		.map(|reward| {
			amount_label(
				reward.amount_per_payout,
				reward.decimals,
				&reward.token_symbol,
			)
		})
		.unwrap_or_default()
}

/// `(rewarded, funded)` at `now`, as every view of an action says it.
///
/// A reward is named while it is offered, and to its creator while it still
/// waits for its escrow. One that has ended is neither, however it ended: its
/// escrow may still be there, and nothing may ask to fund it again.
fn reward_state(opportunity: &ActionOpportunity, now: chrono::DateTime<Utc>) -> (bool, bool) {
	let funded = offered_reward(opportunity, now).is_some();
	let needs_funding = opportunity.reward.as_ref().is_some_and(|reward| {
		matches!(
			reward.status,
			RewardPoolStatus::Draft | RewardPoolStatus::AwaitingFunding
		)
	});
	(funded || needs_funding, funded)
}

/// Whether the escrow can still hold money, by what the server stored: from
/// when it saw the money there until it recorded that the creator took back
/// what was left. The reward's dates and the action's own status don't matter.
fn has_escrow(opportunity: &ActionOpportunity) -> bool {
	opportunity.reward.as_ref().is_some_and(|reward| {
		matches!(
			reward.status,
			RewardPoolStatus::Funded | RewardPoolStatus::Ended
		)
	})
}

/// Whether it's a draft that has closed and keeps that date, because its reward
/// was funded. What became of the reward since doesn't matter.
fn closed_for_good(opportunity: &ActionOpportunity, now: chrono::DateTime<Utc>) -> bool {
	opportunity.status == ActionDefinitionStatus::Draft
		&& has_closed(opportunity, now)
		&& opportunity.reward.as_ref().is_some_and(was_funded)
}

fn has_closed(opportunity: &ActionOpportunity, now: chrono::DateTime<Utc>) -> bool {
	opportunity.closes_at.is_some_and(|closes| closes <= now)
}

/// Whether a reward no longer keeps its draft from going live for want of money.
/// Nothing in the draft can change from then on, whatever becomes of the reward.
fn was_funded(reward: &RewardSummary) -> bool {
	publish_block(Some(reward.status)).is_none()
}

/// What keeps a draft from going live, by the rules that funding and publishing
/// it follow, too.
///
/// A funded reward that has ended is in nobody's way: until the draft closes, it
/// goes live without it. While one waits for its escrow, nothing in the draft can
/// change, so the creator has to wait for that before they can put anything right.
fn draft_block(
	opportunity: &ActionOpportunity,
	app_unavailable: bool,
	now: chrono::DateTime<Utc>,
) -> Option<DraftBlock> {
	let reward = opportunity.reward.as_ref();
	let block = if has_closed(opportunity, now) {
		DraftBlock::Closed
	} else if reward.is_some_and(|reward| !was_funded(reward) && reward.expires_at <= now) {
		DraftBlock::RewardEnded
	} else if !app_unavailable {
		return None;
	} else if reward.is_some_and(was_funded) {
		DraftBlock::AppUnavailableLocked
	} else {
		DraftBlock::AppUnavailable
	};
	let waits = reward.is_some_and(|reward| reward.status == RewardPoolStatus::AwaitingFunding);
	Some(if waits {
		DraftBlock::FundingUnsettled
	} else {
		block
	})
}

/// Snap even a custom client's search to the public grid.
fn coarse_cell(latitude: Option<f64>, longitude: Option<f64>) -> Result<MapCell, rpc::Error> {
	let (Some(latitude), Some(longitude)) = (latitude, longitude) else {
		return Err(rpc::Error::invalid("locationNeeded"));
	};
	MapCell::rounded(latitude, longitude).ok_or_else(|| rpc::Error::invalid("invalidRequest"))
}

/// Metres between two latitude and longitude pairs on the WGS 84 ellipsoid:
/// the figure `PostGIS` gives for the same two geography points. Treating the
/// Earth as a sphere is out by up to 0.5%, which is 25 m at the edge of a 5 km
/// place.
pub(super) fn meters_between(from: (f64, f64), to: (f64, f64)) -> f64 {
	Geodesic.distance(Point::new(from.1, from.0), Point::new(to.1, to.0))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn amounts_parse_to_atoms_and_refuse_anything_else() {
		assert_eq!(parse_amount("2", 6).unwrap(), 2_000_000);
		assert_eq!(parse_amount("2.5", 6).unwrap(), 2_500_000);
		assert_eq!(parse_amount("0.000001", 6).unwrap(), 1);
		for bad in [
			"",
			"-1",
			"1e3",
			"0",
			"0.0000001",
			"1.2.3",
			".5",
			"two",
			" 1",
		] {
			assert!(parse_amount(bad, 6).is_err(), "{bad:?}");
		}
	}

	#[test]
	fn a_search_point_is_coarsened_and_checked() {
		let cell = coarse_cell(Some(51.507_44), Some(-0.127_76)).unwrap();
		assert_eq!(cell.center(), (51.505, -0.13));
		// GeoJSON and PostGIS both put the longitude first.
		assert_eq!(
			serde_json::to_value(search_point(cell)).unwrap(),
			serde_json::json!({"type": "Point", "coordinates": [-0.13, 51.505]})
		);
		assert!(coarse_cell(None, Some(1.0)).is_err());
		assert!(coarse_cell(Some(91.0), Some(0.0)).is_err());
		assert!(coarse_cell(Some(f64::NAN), Some(0.0)).is_err());
	}

	#[test]
	fn distances_follow_the_ellipsoid() {
		// One degree along the equator and along a meridian from it. A sphere
		// gives 111,195 m for both.
		for (to, meters) in [((0.0, 1.0), 111_319.491), ((1.0, 0.0), 110_574.389)] {
			let measured = meters_between((0.0, 0.0), to);
			assert!((measured - meters).abs() < 0.001, "{measured} for {to:?}");
		}
		assert!(meters_between((51.5, -0.12), (51.5, -0.12)) < 1e-6);
		// Two sides of the date line are neighbours.
		assert!(meters_between((0.0, 179.999), (0.0, -179.999)) < 223.0);
	}

	#[test]
	fn action_keys_are_slugs_with_a_random_suffix() {
		let key = action_key("Find the Oak!  By the gate");
		assert!(key.starts_with("find-the-oak-by-the-gate-"), "{key}");
		assert_ne!(action_key("same"), action_key("same"));
		assert!(action_key("!!!").starts_with("action-"));
	}

	#[test]
	fn phone_motion_edits_preserve_custom_thresholds_and_unrepresented_axes() {
		let mut old: ActionRequirementView = serde_json::from_value(serde_json::json!({
			"id": Uuid::new_v4(), "requirementKey": "custom", "kind": "motion",
			"title": "Turn", "instructions": "Turn twice", "position": 0, "isRequired": true,
			"motionType": "rotation", "motionAxis": "roll", "targetRepetitions": 2,
			"minAxisDominance": 0.8, "maxDurationSeconds": 12
		}))
		.unwrap();
		assert!(phone_motion(&old).is_none());
		let mut next = requirement_for(ProofKind::Movement, 0).unwrap();
		preserve_motion_rule(&mut next, &old).unwrap();
		assert_eq!(next.motion_axis, old.motion_axis);
		assert_eq!(next.target_repetitions, Some(2));
		assert_eq!(next.requirement_key, "custom");
		old.motion_axis = Some(verily_shared::ActionMotionAxis::Yaw);
		set_phone_motion(&mut next, PhoneMotion::Rotation { repetitions: 4 });
		preserve_motion_rule(&mut next, &old).unwrap();
		assert_eq!(next.target_repetitions, Some(4));
		assert_eq!(next.min_axis_dominance, Some(0.8));
		assert_eq!(next.max_duration_seconds, Some(12));
	}

	#[test]
	fn a_reward_is_offered_only_while_funded_and_before_its_end() {
		let tick = chrono::Duration::milliseconds(1);
		let end = Utc::now();
		let action = |status: &str| -> ActionOpportunity {
			serde_json::from_value(serde_json::json!({
				"id": Uuid::new_v4(), "creatorDisplayName": "Ada", "viewerIsCreator": false,
				"actionKey": "oak", "revision": 1, "status": "active", "title": "Oak",
				"description": "", "recurrence": "once", "timeZone": "UTC",
				"verifiedCompletions": 0, "updatedAt": end, "requirements": [],
				"reward": {
					"cluster": "devnet", "mint": "", "tokenSymbol": "USDC", "decimals": 6,
					"amountPerPayout": 2_500_000, "maxPayouts": 1, "payoutsRemaining": 0,
					"maxWinsPerAccount": 1, "myWins": 0, "status": status, "expiresAt": end
				}
			}))
			.unwrap()
		};
		let funded = action("funded");
		// An empty pool is still offered, with a count of zero.
		let offered = offered_reward(&funded, end - tick);
		assert_eq!(offered.unwrap().payouts_remaining, 0);
		assert_eq!(reward_label(offered), "2.5 USDC");
		for now in [end, end + tick] {
			assert!(offered_reward(&funded, now).is_none());
			assert_eq!(reward_state(&funded, now), (false, false));
		}
		assert_eq!(reward_state(&funded, end - tick), (true, true));
		for (status, needs_funding) in [
			("draft", true),
			("awaitingFunding", true),
			("ended", false),
			("closed", false),
		] {
			let action = action(status);
			assert!(offered_reward(&action, end - tick).is_none());
			for now in [end - tick, end] {
				assert_eq!(reward_state(&action, now), (needs_funding, false));
			}
		}
		assert_eq!(reward_label(None), "");
	}

	#[test]
	fn proofs_map_to_server_owned_requirements() {
		let video = requirement_for(ProofKind::Video, 0).unwrap();
		assert_eq!(video.spoken_challenge_required, Some(true));
		let presence = requirement_for(ProofKind::Presence, 120).unwrap();
		assert_eq!(presence.kind, ActionRequirementKind::Location);
		assert_eq!(presence.radius_meters, Some(120.0));
		assert!(presence.latitude.is_none());
		assert!(requirement_for(ProofKind::Note, 0).is_err());
		assert!(requirement_for(ProofKind::App, 0).is_err());
	}
}
