//! Changes an agent prepared, and the phone that confirms them.
//!
//! An agent connected over MCP can propose a change and take it back. Only
//! the person it was prepared for can make it happen, on a phone Apple or
//! Google vouches for: the phone signs the exact change it showed, bound to
//! a challenge the server never gives the agent. A signed-in browser can
//! read or decline a request, not confirm it, so an agent driving that
//! browser can't either.
//!
//! A confirmed change runs the same functions the app's own screens call.
//! There is no second set of rules for agents, and no way to confirm without
//! a configured phone check, in development included.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Context;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_rpc as rpc;
use rand::RngCore;
use serde::Deserialize;
use serde::Serialize;
use verily_api::AgentChange;
use verily_api::AgentConfirmation;
use verily_api::AgentRequestOutcome;
use verily_api::AgentRequestStatus;
use verily_api::AgentRequestView;
use verily_api::DraftFunding;
use verily_api::DraftInput;
use verily_api::PhoneApproval;
use verily_api::PublishOutcome;
use verily_rewards::Rewards;
use verily_rewards::schema::RewardPoolRow;
use verily_shared::ActionDefinitionStatus;
use verily_shared::RewardPoolStatus;
use verily_verification::play_integrity::DeviceIntegrityVerdict;

use super::Backend;
use super::attempts::refresh_revoked_keys;
use super::attest::IphoneCaptureInput;
use super::attest::verify_registered_app_attest_assertion;
use super::backend;
use super::catalogue;
use super::catalogue::owned_action;
use super::db;
use super::device_risk::phone_check_unavailable;
use super::me;
use super::name;
use super::parse_id;
use super::require_active;
use crate::schema::ActionRow;
use crate::schema::AgentRequestRow;
use crate::schema::NewAgentRequestRow;
use crate::schema::VerilyAppRow;

/// How long a person has to confirm. They are often away from the agent.
const REQUEST_HOURS: i64 = 24;
/// How long the phone has once the person opens the request on it.
const CHALLENGE_MINUTES: i64 = 10;
/// Requests one agent may leave waiting. More would train people to tap
/// through a queue.
const MAX_WAITING_PER_AGENT: u64 = 5;
/// Requests every agent of one person may make in an hour, together.
const MAX_PER_HOUR: u64 = 20;
/// The most finished requests a list returns.
const PAGE: u64 = 50;

const WAITING: &str = "waiting";
const CONFIRMED: &str = "confirmed";
const DECLINED: &str = "declined";
const WITHDRAWN: &str = "withdrawn";
const OUTDATED: &str = "outdated";

// --- The person's side: operations the app calls ---

/// The person's requests, waiting ones first, then newest first.
pub async fn list_agent_requests(cx: &rpc::QueryCx) -> rpc::Result<Vec<AgentRequestView>> {
	let account = me(cx.context())?;
	list(cx.db(), account, None, PAGE).await
}

/// One of the person's own requests.
pub async fn get_agent_request(
	cx: &rpc::QueryCx,
	request_id: String,
) -> rpc::Result<AgentRequestView> {
	let account = me(cx.context())?;
	let rewards = &backend(cx.context())?.rewards;
	let row = owned_request(cx.db(), account, &request_id).await?;
	full_view(cx.db(), rewards, account, &row, Utc::now()).await
}

/// Issues the challenge the phone signs. Opening a request again replaces
/// the challenge, so an earlier one stops working.
pub async fn begin_agent_confirmation(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<AgentConfirmation> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	let row = owned_request(cx.tx(), account, &request_id).await?;
	let now = Utc::now();
	require_waiting(&row, now)?;
	let mut bytes = [0_u8; 32];
	rand::rngs::OsRng.fill_bytes(&mut bytes);
	let challenge = URL_SAFE_NO_PAD.encode(bytes);
	let updated = AgentRequestRow::update()
		.filter(|request| request.id.eq(row.id) & request.status.eq(WAITING))
		.set(|request| request.challenge, Some(challenge.clone()))
		.set(
			|request| request.challenge_expires_at,
			Some(now + Duration::minutes(CHALLENGE_MINUTES)),
		)
		.run(cx.tx())
		.await
		.map_err(db)?;
	if updated != 1 {
		return Err(rpc::Error::conflict("requestClosed"));
	}
	Ok(AgentConfirmation {
		request_id: row.id.to_string(),
		challenge,
		change_json: row.change_json,
	})
}

/// Makes the change, once a phone has proved the person confirmed it.
///
/// Everything happens in one transaction: a change that fails leaves the
/// request waiting, and a request that is not waiting changes nothing.
pub async fn confirm_agent_request(
	cx: &rpc::MutationCx,
	request_id: String,
	challenge: String,
	approval: PhoneApproval,
) -> rpc::Result<AgentRequestView> {
	let account = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), account).await?;
	let mut row = owned_request(cx.tx(), account, &request_id).await?;
	let now = Utc::now();
	require_waiting(&row, now)?;
	if row.challenge.as_deref() != Some(challenge.trim())
		|| row
			.challenge_expires_at
			.is_none_or(|expires_at| expires_at <= now)
	{
		return Err(rpc::Error::invalid("challengeExpired"));
	}
	let phone = verify_phone(cx, backend, account, &row, &challenge, &approval, now).await?;

	let change = change(&row)?;
	if !change.is_complete() {
		return Err(rpc::Error::invalid("incompleteChange"));
	}
	if is_outdated(cx, account, &change).await? || is_locked(cx.tx(), &change).await? {
		close(cx, &row, OUTDATED, now).await?;
		OUTDATED.clone_into(&mut row.status);
		return full_view(cx.tx(), &backend.rewards, account, &row, now).await;
	}
	// Claim the request before changing anything, so two confirmations that
	// race can't both make the change.
	close(cx, &row, CONFIRMED, now).await?;
	let applied = apply(cx, change).await?;
	let action_id = Id::<ActionRow>::from_uuid(parse_id(&applied.action_id)?);
	let outcome = name(&applied.outcome);
	AgentRequestRow::update()
		.filter(|request| request.id.eq(row.id))
		.set(|request| request.action_id, Some(action_id))
		.set(|request| request.outcome, Some(outcome.clone()))
		.set(
			|request| request.confirmed_platform,
			Some(phone.platform.to_owned()),
		)
		.set(|request| request.confirmed_key_id, phone.key_id)
		.run(cx.tx())
		.await
		.map_err(db)?;
	CONFIRMED.clone_into(&mut row.status);
	row.action_id = Some(action_id);
	row.outcome = Some(outcome);
	view(&row, now)
}

/// Turns a request down. Refusing is always safe, so any signed-in screen may.
pub async fn decline_agent_request(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<AgentRequestView> {
	let account = me(cx.context())?;
	let mut row = owned_request(cx.tx(), account, &request_id).await?;
	let now = Utc::now();
	require_waiting(&row, now)?;
	close(cx, &row, DECLINED, now).await?;
	DECLINED.clone_into(&mut row.status);
	view(&row, now)
}

// --- The agent's side: called by the MCP tools only ---

/// Which agent is asking, as its access token says.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Agent {
	pub client_id: String,
	pub name: String,
}

/// Checks that confirming `change` would work right now, without doing it.
///
/// It runs the change for real in a transaction that is always rolled back,
/// so the answer comes from the same rules as the confirmation itself.
pub(crate) async fn rehearse(
	db: &Db,
	context: Context,
	change: AgentChange,
) -> rpc::Result<AgentRequestOutcome> {
	let rehearsal = Box::pin(rpc::server::call_as(
		db,
		rpc::Identity::new(context),
		None,
		Rehearse { change },
	))
	.await;
	match rehearsal {
		Err(rpc::Error::Conflict(message)) => match message.strip_prefix(REHEARSED) {
			Some(outcome) => serde_json::from_value(outcome.into())
				.map_err(|_| rpc::Error::server("the rehearsal has no outcome")),
			None => Err(rpc::Error::Conflict(message)),
		},
		Err(error) => Err(error),
		// Reaching here would mean the change was committed without a phone.
		Ok(never) => match never {},
	}
}

/// Stores `change` for the person's phone. Call [`rehearse`] first.
pub(crate) async fn propose(
	db: &Db,
	context: Context,
	agent: Agent,
	change: AgentChange,
) -> rpc::Result<AgentRequestView> {
	Box::pin(rpc::server::call_as(
		db,
		rpc::Identity::new(context),
		None,
		Propose { agent, change },
	))
	.await
}

/// Takes back one of this agent's own waiting requests.
pub(crate) async fn withdraw(
	db: &Db,
	context: Context,
	agent: Agent,
	request_id: String,
) -> rpc::Result<AgentRequestView> {
	Box::pin(rpc::server::call_as(
		db,
		rpc::Identity::new(context),
		None,
		Withdraw { agent, request_id },
	))
	.await
}

/// This agent's own requests for the person, in the same order. What the
/// person's other agents asked for is none of its business.
pub(crate) async fn list_for_agent(
	connection: &impl Read,
	account: Id<AuthAccount>,
	client_id: &str,
) -> rpc::Result<Vec<AgentRequestView>> {
	list(connection, account, Some(client_id), 20).await
}

/// One of this agent's own requests.
pub(crate) async fn get_for_agent(
	connection: &impl Read,
	account: Id<AuthAccount>,
	client_id: &str,
	request_id: &str,
) -> rpc::Result<AgentRequestView> {
	let row = owned_request(connection, account, request_id).await?;
	if row.client_id != client_id {
		return Err(rpc::Error::not_found("notFound"));
	}
	view(&row, Utc::now())
}

/// Marks a rehearsal that got to the end. The change is rolled back because
/// the operation fails, so success has to travel as an error.
const REHEARSED: &str = "rehearsed:";

/// Uninhabited, so a rehearsal can't return success and commit.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Never {}

// These run on the RPC machinery for its transactions and retries. They are
// written out instead of declared with `#[rpc::mutation]` so that they are
// never registered, and no route, socket or server function can reach them.

#[derive(Clone, Serialize, Deserialize)]
struct Rehearse {
	change: AgentChange,
}

impl rpc::Operation for Rehearse {
	type Context = rpc::MutationCx;
	type Output = Never;

	const KIND: rpc::Kind = rpc::Kind::Mutation;
	const NAME: &'static str = "verily.internal.rehearse_agent_change";

	async fn run(self, cx: &rpc::MutationCx) -> rpc::Result<Never> {
		let account = me(cx.context())?;
		if !self.change.has_every_term() {
			return Err(rpc::Error::invalid("incompleteChange"));
		}
		if is_outdated(cx, account, &self.change).await? {
			return Err(rpc::Error::conflict("revisionConflict"));
		}
		let applied = apply(cx, self.change).await?;
		Err(rpc::Error::conflict(format!(
			"{REHEARSED}{}",
			name(&applied.outcome)
		)))
	}
}

#[derive(Clone, Serialize, Deserialize)]
struct Propose {
	agent: Agent,
	change: AgentChange,
}

impl rpc::Operation for Propose {
	type Context = rpc::MutationCx;
	type Output = AgentRequestView;

	const KIND: rpc::Kind = rpc::Kind::Mutation;
	const NAME: &'static str = "verily.internal.propose_agent_change";

	async fn run(mut self, cx: &rpc::MutationCx) -> rpc::Result<AgentRequestView> {
		let account = me(cx.context())?;
		require_active(cx.tx(), account).await?;
		let app_name = match self.change.draft().and_then(DraftInput::app_id) {
			Some(id) => Some(own_app_name(cx.tx(), account, id).await?),
			None => None,
		};
		self.change.set_app_name(app_name);
		let action = match self.change.action_id() {
			Some(id) => Some(owned_action(cx.tx(), account, parse_id(id)?).await?),
			None => None,
		};
		if let Some(action) = &action {
			self.change
				.set_action(action.id.to_string(), action.title.clone());
		}
		if !self.change.is_complete() {
			return Err(rpc::Error::invalid("incompleteChange"));
		}
		let now = Utc::now();
		let recent = AgentRequestRow::query()
			.filter(|row| row.account_id.eq(account) & row.created_at.gt(now - Duration::hours(1)))
			.count(cx.tx())
			.await
			.map_err(db)?;
		if recent >= MAX_PER_HOUR {
			return Err(rpc::Error::invalid("tooManyRequests"));
		}
		let client_id = self.agent.client_id.as_str();
		let waiting = AgentRequestRow::query()
			.filter(|row| {
				row.account_id.eq(account)
					& row.client_id.eq(client_id)
					& row.status.eq(WAITING)
					& row.expires_at.gt(now)
			})
			.count(cx.tx())
			.await
			.map_err(db)?;
		if waiting >= MAX_WAITING_PER_AGENT {
			return Err(rpc::Error::invalid("tooManyWaiting"));
		}
		let change_json = serde_json::to_string(&self.change)
			.map_err(|_| rpc::Error::server("the change isn't JSON"))?;
		let row = NewAgentRequestRow {
			account_id: account,
			client_id: self.agent.client_id,
			agent_name: self.agent.name,
			action_id: action.map(|action| action.id),
			change_json,
			status: WAITING.to_owned(),
			outcome: None,
			challenge: None,
			challenge_expires_at: None,
			expires_at: now + Duration::hours(REQUEST_HOURS),
			decided_at: None,
			confirmed_platform: None,
			confirmed_key_id: None,
		}
		.insert(cx.tx())
		.await
		.map_err(db)?;
		view(&row, now)
	}
}

#[derive(Clone, Serialize, Deserialize)]
struct Withdraw {
	agent: Agent,
	request_id: String,
}

impl rpc::Operation for Withdraw {
	type Context = rpc::MutationCx;
	type Output = AgentRequestView;

	const KIND: rpc::Kind = rpc::Kind::Mutation;
	const NAME: &'static str = "verily.internal.withdraw_agent_change";

	async fn run(self, cx: &rpc::MutationCx) -> rpc::Result<AgentRequestView> {
		let account = me(cx.context())?;
		let mut row = owned_request(cx.tx(), account, &self.request_id).await?;
		if row.client_id != self.agent.client_id {
			return Err(rpc::Error::not_found("notFound"));
		}
		let now = Utc::now();
		require_waiting(&row, now)?;
		close(cx, &row, WITHDRAWN, now).await?;
		WITHDRAWN.clone_into(&mut row.status);
		view(&row, now)
	}
}

// --- Shared ---

struct Applied {
	action_id: String,
	outcome: AgentRequestOutcome,
}

/// Runs a change through the functions the app's own screens call.
async fn apply(cx: &rpc::MutationCx, change: AgentChange) -> rpc::Result<Applied> {
	match change {
		AgentChange::Create {
			mut draft, publish, ..
		} => {
			draft.id = None;
			draft.revision = None;
			save(cx, draft, publish).await
		}
		AgentChange::Edit {
			action_id,
			revision,
			mut draft,
			publish,
			..
		} => {
			draft.id = Some(action_id);
			draft.revision = Some(revision);
			save(cx, draft, publish).await
		}
		AgentChange::Publish {
			action_id,
			revision,
			draft,
			..
		} => {
			let funding = funding(&draft);
			// Going live without the reward it was given is for its creator to
			// decide, in the app.
			if funding == DraftFunding::Ended {
				return Err(rpc::Error::invalid("poolEnded"));
			}
			publish_draft(cx, action_id, revision, funding == DraftFunding::Locked).await
		}
		AgentChange::Pause { action_id, .. } => {
			let row = catalogue::pause_action(cx, action_id, true).await?;
			Ok(Applied {
				action_id: row.id,
				outcome: AgentRequestOutcome::Paused,
			})
		}
		AgentChange::Resume { action_id, .. } => {
			let row = catalogue::pause_action(cx, action_id, false).await?;
			Ok(Applied {
				action_id: row.id,
				outcome: AgentRequestOutcome::Resumed,
			})
		}
	}
}

/// Where a draft's reward stood when it was read.
fn funding(draft: &DraftInput) -> DraftFunding {
	draft
		.schedule
		.as_ref()
		.map(|schedule| schedule.funding)
		.unwrap_or_default()
}

async fn save(
	cx: &rpc::MutationCx,
	draft: verily_api::DraftInput,
	publish: bool,
) -> rpc::Result<Applied> {
	let saved = catalogue::save_action(cx, draft, None).await?;
	if publish {
		// Nobody can have funded the terms that were just saved.
		return publish_draft(cx, saved.id, saved.revision, false).await;
	}
	Ok(Applied {
		action_id: saved.id,
		outcome: AgentRequestOutcome::Saved,
	})
}

/// A reward the wallet has not funded yet keeps the action a draft. That is
/// the next step, not a failure.
async fn publish_draft(
	cx: &rpc::MutationCx,
	action_id: String,
	revision: i64,
	with_reward: bool,
) -> rpc::Result<Applied> {
	let outcome: PublishOutcome =
		catalogue::publish_action(cx, action_id.clone(), revision, with_reward).await?;
	Ok(Applied {
		action_id,
		outcome: if outcome.is_live() {
			AgentRequestOutcome::Published
		} else {
			AgentRequestOutcome::NeedsFunding
		},
	})
}

/// Whether the action, its reward, or the App that checks its proof, moved on
/// after the agent asked. The person would otherwise confirm something other
/// than what they are being shown.
async fn is_outdated(
	cx: &rpc::MutationCx,
	account: Id<AuthAccount>,
	change: &AgentChange,
) -> rpc::Result<bool> {
	if let (Some(app), Some(shown)) = (
		change.draft().and_then(DraftInput::app_id),
		change.app_name(),
	) && own_app_name(cx.tx(), account, app).await? != shown
	{
		return Ok(true);
	}
	let (action_id, revision, expected) = match change {
		AgentChange::Create { .. } => return Ok(false),
		AgentChange::Edit {
			action_id,
			revision,
			..
		}
		| AgentChange::Publish {
			action_id,
			revision,
			..
		} => (action_id, Some(*revision), ActionDefinitionStatus::Draft),
		AgentChange::Pause { action_id, .. } => (action_id, None, ActionDefinitionStatus::Active),
		AgentChange::Resume { action_id, .. } => (action_id, None, ActionDefinitionStatus::Paused),
	};
	let action = owned_action(cx.tx(), account, parse_id(action_id)?).await?;
	if action.status != name(&expected)
		|| revision.is_some_and(|revision| action.revision != revision)
	{
		return Ok(true);
	}
	// Funding a reward changes no revision, and time alone can end one.
	let AgentChange::Publish { draft: shown, .. } = change else {
		return Ok(false);
	};
	let rewards = &backend(cx.context())?.rewards;
	let now = catalogue::stored_draft(cx.tx(), rewards, &action).await?;
	Ok(funding(&now) != funding(shown))
}

/// Whether the person began funding the draft's reward, which locks the draft
/// without giving it a new revision, until the reward is funded or can't be any
/// more. An agent that asks meanwhile is told so by the save itself.
async fn is_locked(connection: &impl Read, change: &AgentChange) -> rpc::Result<bool> {
	let AgentChange::Edit { action_id, .. } = change else {
		return Ok(false);
	};
	let action = Id::<ActionRow>::from_uuid(parse_id(action_id)?);
	let editable = name(&RewardPoolStatus::Draft);
	RewardPoolRow::query()
		.filter(|pool| pool.action_id.eq(action) & pool.status.ne(editable))
		.count(connection)
		.await
		.map(|locked| locked > 0)
		.map_err(db)
}

/// Requests that still wait come first and are never cut off: agents can make
/// only [`MAX_PER_HOUR`] and each lasts a day. Of the finished ones, the
/// newest `finished` follow.
async fn list(
	connection: &impl Read,
	account: Id<AuthAccount>,
	client_id: Option<&str>,
	finished: u64,
) -> rpc::Result<Vec<AgentRequestView>> {
	let now = Utc::now();
	let requests = || {
		let all = AgentRequestRow::query()
			.filter(|row| row.account_id.eq(account))
			.order_by(|row| row.created_at.desc());
		match client_id {
			Some(client_id) => all.filter(|row| row.client_id.eq(client_id)),
			None => all,
		}
	};
	let mut rows = requests()
		.filter(|row| row.status.eq(WAITING) & row.expires_at.gt(now))
		.all(connection)
		.await
		.map_err(db)?;
	let finished = requests()
		.filter(|row| row.status.ne(WAITING) | row.expires_at.lte(now))
		.limit(finished)
		.all(connection)
		.await
		.map_err(db)?;
	// One that was answered between the two reads is in both.
	rows.retain(|row| finished.iter().all(|other| other.id != row.id));
	rows.iter()
		.chain(&finished)
		.map(|row| view(row, now))
		.collect()
}

async fn own_app_name(
	connection: &impl Read,
	account: Id<AuthAccount>,
	app_id: &str,
) -> rpc::Result<String> {
	let id = Id::<VerilyAppRow>::from_uuid(parse_id(app_id)?);
	VerilyAppRow::query()
		.filter(|row| row.id.eq(id) & row.owner_id.eq(account))
		.first(connection)
		.await
		.map_err(db)?
		.map(|app| app.name)
		.ok_or_else(|| rpc::Error::invalid("appUnavailable"))
}

async fn owned_request(
	connection: &impl Read,
	account: Id<AuthAccount>,
	request_id: &str,
) -> rpc::Result<AgentRequestRow> {
	let id = Id::<AgentRequestRow>::from_uuid(parse_id(request_id)?);
	AgentRequestRow::query()
		.filter(|row| row.id.eq(id) & row.account_id.eq(account))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

fn require_waiting(row: &AgentRequestRow, now: DateTime<Utc>) -> rpc::Result<()> {
	if row.status != WAITING {
		return Err(rpc::Error::conflict("requestClosed"));
	}
	if row.expires_at <= now {
		return Err(rpc::Error::invalid("requestExpired"));
	}
	Ok(())
}

/// Moves a waiting request to its one final status, and forgets the
/// challenge. Only one caller can win.
async fn close(
	cx: &rpc::MutationCx,
	row: &AgentRequestRow,
	status: &str,
	now: DateTime<Utc>,
) -> rpc::Result<()> {
	let updated = AgentRequestRow::update()
		.filter(|request| request.id.eq(row.id) & request.status.eq(WAITING))
		.set(|request| request.status, status.to_owned())
		.set(|request| request.challenge, None::<String>)
		.set(
			|request| request.challenge_expires_at,
			None::<DateTime<Utc>>,
		)
		.set(|request| request.decided_at, Some(now))
		.run(cx.tx())
		.await
		.map_err(db)?;
	if updated != 1 {
		return Err(rpc::Error::conflict("requestClosed"));
	}
	Ok(())
}

fn change(row: &AgentRequestRow) -> rpc::Result<AgentChange> {
	AgentChange::from_json(&row.change_json)
		.map_err(|_| rpc::Error::server("a stored agent request can't be read"))
}

/// One request with the reason it is outdated, when that is its reward.
async fn full_view(
	connection: &impl Read,
	rewards: &Rewards,
	account: Id<AuthAccount>,
	row: &AgentRequestRow,
	now: DateTime<Utc>,
) -> rpc::Result<AgentRequestView> {
	let mut view = view(row, now)?;
	if view.status == AgentRequestStatus::Outdated
		&& let Some(change) = &view.change
	{
		view.reward_ended = lost_its_reward(connection, rewards, account, change).await?;
	}
	Ok(view)
}

/// Whether `change` would publish a draft with a reward that has ended since,
/// and the draft still waits for its creator to publish it without one.
async fn lost_its_reward(
	connection: &impl Read,
	rewards: &Rewards,
	account: Id<AuthAccount>,
	change: &AgentChange,
) -> rpc::Result<bool> {
	let AgentChange::Publish {
		action_id, draft, ..
	} = change
	else {
		return Ok(false);
	};
	if funding(draft) != DraftFunding::Locked {
		return Ok(false);
	}
	let action = match owned_action(connection, account, parse_id(action_id)?).await {
		Ok(action) => action,
		Err(rpc::Error::NotFound(_)) => return Ok(false),
		Err(error) => return Err(error),
	};
	if action.status != name(&ActionDefinitionStatus::Draft) {
		return Ok(false);
	}
	let now = catalogue::stored_draft(connection, rewards, &action).await?;
	Ok(funding(&now) == DraftFunding::Ended)
}

fn view(row: &AgentRequestRow, now: DateTime<Utc>) -> rpc::Result<AgentRequestView> {
	let status = match row.status.as_str() {
		WAITING if row.expires_at <= now => AgentRequestStatus::Expired,
		WAITING => AgentRequestStatus::Waiting,
		CONFIRMED => AgentRequestStatus::Confirmed,
		DECLINED => AgentRequestStatus::Declined,
		WITHDRAWN => AgentRequestStatus::Withdrawn,
		_ => AgentRequestStatus::Outdated,
	};
	let change = change(row)?;
	Ok(AgentRequestView {
		id: row.id.to_string(),
		agent_name: row.agent_name.clone(),
		status,
		title: change.title().to_owned(),
		change: Some(change),
		action_id: row.action_id.map(|id| id.to_string()),
		outcome: row
			.outcome
			.as_deref()
			.and_then(|outcome| serde_json::from_value(outcome.into()).ok()),
		reward_ended: false,
		created_at_unix: row.created_at.timestamp(),
		expires_at_unix: row.expires_at.timestamp(),
	})
}

struct ConfirmedPhone {
	platform: &'static str,
	key_id: Option<String>,
}

/// Checks that a real phone running Verily signed this exact request.
///
/// Every refusal is the same `phoneNotConfirmed`, so a caller learns nothing
/// about which part failed.
async fn verify_phone(
	cx: &rpc::MutationCx,
	backend: &Backend,
	account: Id<AuthAccount>,
	row: &AgentRequestRow,
	challenge: &str,
	approval: &PhoneApproval,
	now: DateTime<Utc>,
) -> rpc::Result<ConfirmedPhone> {
	let refused = || rpc::Error::invalid("phoneNotConfirmed");
	let request_id = row.id.to_string();
	let manifest = verily_shared::agent_approval_manifest(&request_id, challenge, &row.change_json)
		.map_err(|_| refused())?;
	match approval {
		PhoneApproval::Android {
			certificate_chain,
			signature,
			integrity_token,
		} => {
			let Some(verifier) = &backend.android_attestation else {
				return Err(phone_check_unavailable());
			};
			refresh_revoked_keys(verifier, now).await?;
			let expected = verily_shared::agent_approval_key_challenge(&request_id, challenge)
				.map_err(|_| refused())?;
			let chain = certificate_chain
				.iter()
				.map(|certificate| STANDARD.decode(certificate.trim()))
				.collect::<Result<Vec<_>, _>>()
				.map_err(|_| refused())?;
			let chain = chain.iter().map(Vec::as_slice).collect::<Vec<_>>();
			let verdict = verifier.verify(&chain, &expected, now);
			let key = verdict
				.public_key
				.as_deref()
				.filter(|_| verdict.trusted)
				.ok_or_else(refused)?;
			let signature = STANDARD.decode(signature.trim()).map_err(|_| refused())?;
			verily_verification::capture::verify_p256(&manifest, &signature, key)
				.map_err(|_| refused())?;
			if let Some(play_integrity) = &backend.play_integrity {
				let token = integrity_token.as_deref().ok_or_else(refused)?;
				let hash = verily_shared::agent_approval_integrity_hash(&manifest);
				let verdict = play_integrity.verify(token, &hash, now, false).await;
				if verdict == DeviceIntegrityVerdict::unavailable() {
					return Err(phone_check_unavailable());
				}
				if !verdict.trusted || verdict.review_reason_code.is_some() {
					return Err(refused());
				}
			}
			Ok(ConfirmedPhone {
				platform: "android",
				key_id: verdict.device_key_id,
			})
		}
		PhoneApproval::Ios { key_id, assertion } => {
			if backend.app_attest.is_none() {
				return Err(phone_check_unavailable());
			}
			let signed = IphoneCaptureInput {
				account,
				key_id_b64: key_id,
				assertion_b64: assertion,
				manifest: &manifest,
				device_check_token: None,
			};
			verify_registered_app_attest_assertion(cx.tx(), backend, &signed)
				.await?
				.ok_or_else(refused)?;
			Ok(ConfirmedPhone {
				platform: "ios",
				key_id: STANDARD
					.decode(key_id.trim())
					.ok()
					.map(|key| verily_shared::sha256_hex(&key)),
			})
		}
	}
}
