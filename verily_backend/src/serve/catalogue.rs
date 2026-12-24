//! The Do catalogue, one action, and the creator's drafts.

mod proof_rules;
mod schedule;

use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Connection;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::geo::Geography;
use leptoskit_db::geo::Point;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::ActionCard;
use verily_api::ActionDetail;
use verily_api::ActionFilter;
use verily_api::ActionMapPin;
use verily_api::DraftInput;
use verily_api::DraftRow;
use verily_api::DraftSaved;
use verily_api::DraftSchedule;
use verily_api::MapCell;
use verily_api::PhoneMotion;
use verily_api::ProofKind;
use verily_api::ProofNeed;
use verily_api::PublishOutcome;
use verily_rewards::RewardsError;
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
use verily_verification::model_input;

use super::amount_label;
use super::backend;
use super::db;
use super::me;
use super::moderation::is_action_safety_held;
use super::moderation::require_not_held;
use super::name;
use super::parse_id;
use super::proof_kind;
use super::require_active;
use super::requirements;
use crate::schema::Account;
use crate::schema::ActionPlace;
use crate::schema::NewActionPlace;

/// The most actions one catalogue page shows.
const PAGE: usize = 50;
/// How many live actions a catalogue read looks at before filtering.
const SCAN: u64 = 500;
/// Nearby search looks this far from the coarsened point.
const NEARBY_METERS: f64 = 25_000.0;
/// The most proofs one action asks for.
const MAX_PROOFS: usize = 5;
/// The widest circle an action's place may draw.
const MAX_RADIUS_METERS: i64 = 50_000;

/// Live, open actions, newest first; nearby search nearest first.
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
	for row in available(cx, filter, latitude, longitude).await? {
		let opportunity = store::opportunity(cx.db(), &backend.rewards, &row.action, viewer.uuid())
			.await
			.map_err(into_rpc)?;
		cards.push(card(
			&row.action,
			row.place.as_ref(),
			&row.requirements,
			&opportunity,
		));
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
	Ok(available(cx, filter, latitude, longitude)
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

struct Available {
	action: ActionRow,
	place: Option<ActionPlace>,
	requirements: Vec<ActionRequirementView>,
	cell: Option<MapCell>,
	distance: Option<f64>,
}

async fn available(
	cx: &rpc::QueryCx,
	filter: ActionFilter,
	latitude: Option<f64>,
	longitude: Option<f64>,
) -> rpc::Result<Vec<Available>> {
	let origin = match filter {
		ActionFilter::Nearby => Some(coarse_point(latitude, longitude)?),
		_ => None,
	};
	let now = Utc::now();
	let active = name(&ActionDefinitionStatus::Active);
	let actions = ActionRow::query()
		.filter(|row| row.status.eq(active))
		.order_by(|row| row.created_at.desc())
		.order_by(|row| row.id.desc())
		.limit(SCAN)
		.all(cx.db())
		.await
		.map_err(db)?;

	let mut ranked = Vec::new();
	for action in actions {
		if !is_open(&action, now) {
			continue;
		}
		if is_action_safety_held(cx.db(), &action.id.to_string()).await? {
			continue;
		}
		let requirements = requirements(&action)?;
		if !matches_filter(&filter, &requirements) {
			continue;
		}
		let place = place_for(cx.db(), action.id).await?;
		// The cutoff and ordering are observable too. Neither may depend
		// on which side of the public cell a private place falls on.
		let cell = place
			.as_ref()
			.and_then(|p| MapCell::rounded(p.latitude?, p.longitude?));
		let distance = if let Some(origin) = origin {
			let Some(cell) = cell else { continue };
			let meters = haversine_meters(origin, cell.center());
			if !(0.0..=NEARBY_METERS).contains(&meters) {
				continue;
			}
			Some(meters)
		} else {
			None
		};
		ranked.push(Available {
			action,
			place,
			requirements,
			cell,
			distance,
		});
		if origin.is_none() && ranked.len() == PAGE {
			break;
		}
	}
	if origin.is_some() {
		ranked.sort_by(|a, b| {
			a.distance
				.unwrap_or_default()
				.total_cmp(&b.distance.unwrap_or_default())
		});
	}
	ranked.truncate(PAGE);
	Ok(ranked)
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
	if (!is_creator && action.status == name(&ActionDefinitionStatus::Draft))
		|| action.status == name(&ActionDefinitionStatus::Private)
	{
		return Err(rpc::Error::not_found("notFound"));
	}
	if !is_creator && is_action_safety_held(cx.db(), &action.id.to_string()).await? {
		return Err(rpc::Error::not_found("notFound"));
	}
	let requirements = requirements(&action)?;
	let place = place_for(cx.db(), action.id).await?;
	let opportunity = store::opportunity(cx.db(), &backend.rewards, &action, viewer.uuid())
		.await
		.map_err(into_rpc)?;
	Ok(ActionDetail {
		id: action.id.to_string(),
		title: action.title.clone(),
		summary: action.description.clone(),
		creator: action.creator_display_name.clone(),
		place_name: place
			.as_ref()
			.map(|place| place.place_name.clone())
			.unwrap_or_default(),
		radius_meters: place.as_ref().map_or(0, |place| place.radius_meters),
		proofs: requirements
			.iter()
			.map(|requirement| {
				let kind = proof_kind(requirement.kind);
				ProofNeed {
					id: requirement.id.to_string(),
					kind,
					title: requirement.title.clone(),
					live: kind.needs_live_capture(),
				}
			})
			.collect(),
		reward_label: reward_label(&opportunity),
		rewarded: opportunity.reward.is_some(),
		funded: escrow_funded(&opportunity),
		paused: action.status == name(&ActionDefinitionStatus::Paused),
		payouts_remaining: opportunity
			.reward
			.as_ref()
			.filter(|reward| reward.status == RewardPoolStatus::Funded)
			.map(|reward| reward.payouts_remaining),
	})
}

/// Loads one of the creator's own actions into an editable [`DraftInput`].
pub async fn get_draft(cx: &rpc::QueryCx, action_id: String) -> rpc::Result<DraftInput> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	let action = owned_action(cx.db(), creator, parse_id(&action_id)?).await?;
	let reqs = requirements(&action)?;
	let place = place_for(cx.db(), action.id).await?;
	let opportunity = store::opportunity(cx.db(), &backend.rewards, &action, creator.uuid())
		.await
		.map_err(into_rpc)?;
	let reward_amount = opportunity
		.reward
		.as_ref()
		.map(|r| format_atoms_plain(r.amount_per_payout, r.decimals))
		.unwrap_or_default();
	Ok(DraftInput {
		id: Some(action.id.to_string()),
		title: action.title,
		summary: action.description,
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
	let mut rows = Vec::with_capacity(actions.len());
	for action in actions {
		let opportunity = store::opportunity(cx.db(), &backend.rewards, &action, creator.uuid())
			.await
			.map_err(into_rpc)?;
		rows.push(DraftRow {
			id: action.id.to_string(),
			title: action.title.clone(),
			rewarded: opportunity.reward.is_some(),
			funded: escrow_funded(&opportunity),
			live: action.status == name(&ActionDefinitionStatus::Active),
			paused: action.status == name(&ActionDefinitionStatus::Paused),
		});
	}
	Ok(rows)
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
	}
	action.status = if paused { paused_str } else { active_str };
	action.updated_at = Utc::now();
	action.save(cx.tx()).await.map_err(db)?;
	let opportunity = store::opportunity(cx.tx(), &backend.rewards, &action, creator.uuid())
		.await
		.map_err(into_rpc)?;
	Ok(DraftRow {
		id: action.id.to_string(),
		title: action.title,
		rewarded: opportunity.reward.is_some(),
		funded: escrow_funded(&opportunity),
		live: action.status == name(&ActionDefinitionStatus::Active),
		paused: action.status == name(&ActionDefinitionStatus::Paused),
	})
}

/// Saves a new draft, or replaces one of the creator's own. Saving never
/// funds anything: a reward becomes a draft pool that still has to be
/// escrowed and read back from chain state.
pub async fn save_action(cx: &rpc::MutationCx, draft: DraftInput) -> rpc::Result<DraftSaved> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let existing = match draft
		.id
		.as_deref()
		.map(str::trim)
		.filter(|id| !id.is_empty())
	{
		Some(id) => Some(owned_action(cx.tx(), creator, parse_id(id)?).await?),
		None => None,
	};
	let previous = existing
		.as_ref()
		.map(requirements)
		.transpose()?
		.unwrap_or_default();
	let content = DraftContent::parse(&draft, backend.rewards.decimals, &previous)?;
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
			store::create_action(
				cx.tx(),
				&backend.rewards,
				creator.uuid(),
				&display_name,
				&request,
			)
			.await
			.map_err(into_rpc)?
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

	let action_id = Id::<ActionRow>::from_uuid(saved.id);
	let location = content
		.latitude
		.zip(content.longitude)
		.map(|(lat, lon)| Geography(Point::new(lon, lat)));
	match place_for(cx.tx(), action_id).await? {
		Some(mut place) => {
			place.place_name = content.place_name;
			place.radius_meters = content.radius_meters;
			// Only a rules-aware editor can explicitly clear an optional pin.
			if content.latitude.is_some() || !draft.proof_rules.is_empty() {
				place.latitude = content.latitude;
				place.longitude = content.longitude;
				place.location = location;
			}
			place.save(cx.tx()).await.map_err(db)?;
		}
		None => {
			NewActionPlace {
				action_id,
				place_name: content.place_name,
				radius_meters: content.radius_meters,
				latitude: content.latitude,
				longitude: content.longitude,
				location,
			}
			.insert(cx.tx())
			.await
			.map_err(db)?;
		}
	}
	Ok(DraftSaved {
		id: saved.id.to_string(),
	})
}

/// Publishes one of the creator's drafts. A rewarded draft publishes only
/// once `verily_rewards` has read its escrow from chain state; until then the
/// answer is "not published, not funded", and nothing changes.
pub async fn publish_action(
	cx: &rpc::MutationCx,
	action_id: String,
) -> rpc::Result<PublishOutcome> {
	let creator = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), creator).await?;
	let action = owned_action(cx.tx(), creator, parse_id(&action_id)?).await?;
	require_not_held(cx.tx(), action.id).await?;
	proof_rules::authorize_stored(cx.tx(), creator, &action).await?;
	match store::publish_action(
		cx.tx(),
		&backend.rewards,
		creator.uuid(),
		action.id.uuid(),
		action.revision,
	)
	.await
	{
		Ok(published) => Ok(PublishOutcome {
			published: published.status == ActionDefinitionStatus::Active,
			rewarded: published.reward.is_some(),
			funded: escrow_funded(&published),
		}),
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

/// A key the creator never sees: the title's letters and a random suffix.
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

async fn display_name(
	connection: &impl Connection,
	account: Id<AuthAccount>,
) -> Result<String, rpc::Error> {
	Ok(Account::query()
		.filter(|row| row.id.eq(account))
		.first(connection)
		.await
		.map_err(db)?
		.map_or_else(
			|| "Verily member".to_owned(),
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
	action.status == name(&ActionDefinitionStatus::Active) && within_limits(action, now)
}

/// Whether an attempt that already began may still send proof. The action
/// behind an App's request takes proof only this way, so nobody else joins it.
pub(super) fn accepts_proof(action: &ActionRow, now: chrono::DateTime<Utc>) -> bool {
	is_open(action, now)
		|| (action.status == name(&ActionDefinitionStatus::Private) && within_limits(action, now))
}

fn within_limits(action: &ActionRow, now: chrono::DateTime<Utc>) -> bool {
	action.opens_at.is_none_or(|opens| opens <= now)
		&& action.closes_at.is_none_or(|closes| closes > now)
		&& action
			.max_verified_completions
			.is_none_or(|limit| action.verified_completions < limit)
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
		ActionFilter::Movement => has(ActionRequirementKind::Motion),
		ActionFilter::VenueCode => has(ActionRequirementKind::QrCode),
		ActionFilter::Apps => has(ActionRequirementKind::ExternalApp),
	}
}

fn card(
	action: &ActionRow,
	place: Option<&ActionPlace>,
	requirements: &[ActionRequirementView],
	opportunity: &ActionOpportunity,
) -> ActionCard {
	ActionCard {
		id: action.id.to_string(),
		title: action.title.clone(),
		creator: action.creator_display_name.clone(),
		place_name: place
			.map(|place| place.place_name.clone())
			.unwrap_or_default(),
		radius_meters: place.map_or(0, |place| place.radius_meters),
		proof_count: i64::try_from(requirements.len()).unwrap_or(i64::MAX),
		reward_label: reward_label(opportunity),
	}
}

/// The reward a viewer may see, or nothing: a pool that is not funded from
/// chain state is shown only to its creator, and is not advertised here.
fn reward_label(opportunity: &ActionOpportunity) -> String {
	opportunity
		.reward
		.as_ref()
		.filter(|reward| reward.status == RewardPoolStatus::Funded)
		.map(|reward| {
			amount_label(
				reward.amount_per_payout,
				reward.decimals,
				&reward.token_symbol,
			)
		})
		.unwrap_or_default()
}

/// Whether the action's reward sits in an escrow the server read from chain
/// state. An action without a reward has no escrow and is not "funded".
fn escrow_funded(opportunity: &ActionOpportunity) -> bool {
	opportunity
		.reward
		.as_ref()
		.is_some_and(|reward| reward.status == RewardPoolStatus::Funded)
}

/// Snap even a custom client's search to the public grid.
fn coarse_point(latitude: Option<f64>, longitude: Option<f64>) -> Result<(f64, f64), rpc::Error> {
	let (Some(latitude), Some(longitude)) = (latitude, longitude) else {
		return Err(rpc::Error::invalid("locationNeeded"));
	};
	MapCell::rounded(latitude, longitude)
		.map(MapCell::center)
		.ok_or_else(|| rpc::Error::invalid("invalidRequest"))
}

/// Great-circle distance in metres on a sphere the size of the Earth.
pub(super) fn haversine_meters(from: (f64, f64), to: (f64, f64)) -> f64 {
	const EARTH_RADIUS_METERS: f64 = 6_371_008.8;
	let (lat1, lon1) = (from.0.to_radians(), from.1.to_radians());
	let (lat2, lon2) = (to.0.to_radians(), to.1.to_radians());
	let a = ((lat2 - lat1) / 2.0).sin().powi(2)
		+ lat1.cos() * lat2.cos() * ((lon2 - lon1) / 2.0).sin().powi(2);
	2.0 * EARTH_RADIUS_METERS * a.sqrt().asin()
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
		assert_eq!(
			coarse_point(Some(51.507_44), Some(-0.127_76)).unwrap(),
			(51.505, -0.13)
		);
		assert!(coarse_point(None, Some(1.0)).is_err());
		assert!(coarse_point(Some(91.0), Some(0.0)).is_err());
		assert!(coarse_point(Some(f64::NAN), Some(0.0)).is_err());
	}

	#[test]
	fn distances_are_great_circle_metres() {
		let london = (51.5074, -0.1278);
		let greenwich = (51.4769, -0.0005);
		let meters = haversine_meters(london, greenwich);
		assert!((9_000.0..10_000.0).contains(&meters), "{meters}");
		assert!(haversine_meters(london, london) < 1e-6);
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
