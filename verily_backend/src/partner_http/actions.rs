//! Apps write their creator's actions: create or edit a draft, publish it, and
//! pause it, under the same rules as the app's own editor. They read them back
//! in the same shape, which changes nothing.
//!
//! An App only ever touches an action bound to itself. A key its creator uses
//! for anything else is taken, and reading, publishing or pausing anything else
//! is not found, exactly like an action that does not exist. Every refusal is a
//! stable code and a message for the App's developer that never repeats what
//! they sent. `docs/platform.md` is the contract.

use std::sync::Arc;

use chrono::Datelike as _;
use chrono::SecondsFormat;
use chrono::Utc;
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Path;
use leptoskit_axum::axum::extract::Query;
use leptoskit_axum::axum::extract::State;
use leptoskit_axum::axum::extract::rejection::PathRejection;
use leptoskit_axum::axum::extract::rejection::QueryRejection;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::HeaderValue;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::response::IntoResponse;
use leptoskit_axum::axum::response::Response;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Tx;
use leptoskit_rpc as rpc;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::json;
use uuid::Uuid;
use verily_api::DraftFunding;
use verily_api::DraftSchedule;
use verily_rewards::Rewards;
use verily_rewards::RewardsError;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::store;
use verily_shared::ActionAuthoringProblem;
use verily_shared::ActionDefinitionStatus;
use verily_shared::ActionRecurrence;
use verily_shared::ActionRequirementDraft;
use verily_shared::ActionRequirementKind;
use verily_shared::AppVerificationMode;
use verily_shared::CreateActionDefinitionRequest;
use verily_shared::RewardPoolStatus;
use verily_shared::RewardTermsDraft;
use verily_shared::Timestamp;
use verily_verification::model_input;
use verily_verification::model_input::ModelInputError;

use super::ANSWER_WAIT;
use super::ATTEMPTS;
use super::HttpState;
use super::authenticate_app;
use super::begin_until;
use super::confirmation;
use super::confirmation::Budget;
use super::confirmation::problem;
use super::in_time;
use super::wait_for_winner;
use crate::schema::VerilyAppRow;
use crate::serve::active_owner;
use crate::serve::catalogue::display_name;
use crate::serve::catalogue::proof_rules;
use crate::serve::catalogue::schedule;
use crate::serve::external::bound_rule;
use crate::serve::is_action_safety_held;
use crate::serve::name;

/// `POST /api/v1/actions`: a draft under a new key, or an edit of the App's
/// own draft under a key it already used.
pub(super) async fn create(
	State(state): State<Arc<HttpState>>,
	headers: HeaderMap,
	body: Body,
) -> Response {
	answer(state, headers, body, |body| {
		Ok(Command::Save(Box::new(Draft::parse(body)?)))
	})
	.await
}

/// `POST /api/v1/actions/{id}/publish`: a draft or a paused action goes live.
pub(super) async fn publish(
	State(state): State<Arc<HttpState>>,
	id: Result<Path<Uuid>, PathRejection>,
	headers: HeaderMap,
	body: Body,
) -> Response {
	answer(state, headers, body, |body| {
		Ok(Command::Publish(Target::parse(id, body)?))
	})
	.await
}

/// `POST /api/v1/actions/{id}/pause`: a live action stops taking attempts.
pub(super) async fn pause(
	State(state): State<Arc<HttpState>>,
	id: Result<Path<Uuid>, PathRejection>,
	headers: HeaderMap,
	body: Body,
) -> Response {
	answer(state, headers, body, |body| {
		Ok(Command::Pause(Target::parse(id, body)?))
	})
	.await
}

/// `GET /api/v1/actions/{id}`: one of the App's own actions as it stands.
pub(super) async fn read(
	State(state): State<Arc<HttpState>>,
	id: Result<Path<Uuid>, PathRejection>,
	headers: HeaderMap,
) -> Response {
	answer_read(state, headers, || {
		let Path(id) = id.map_err(|_| not_found())?;
		Ok(Command::Read(id))
	})
	.await
}

/// `GET /api/v1/actions?actionKey=…`: the App's own action under that key, in
/// a list that is empty when it has none.
pub(super) async fn find(
	State(state): State<Arc<HttpState>>,
	query: Result<Query<FindFields>, QueryRejection>,
	headers: HeaderMap,
) -> Response {
	answer_read(state, headers, || {
		let Query(fields) = query.map_err(|_| {
			invalid("The query takes each of these parameters once, and only: actionKey.")
		})?;
		Ok(Command::Find(slug("actionKey", fields.action_key)?))
	})
	.await
}

/// One request, checked and ready to run.
enum Command {
	Save(Box<Draft>),
	Publish(Target),
	Pause(Target),
	Read(Uuid),
	Find(String),
}

/// Why a request was not carried out.
enum Failure {
	/// An answer the App can act on.
	Refused(Box<Response>),
	/// Another request was in the way, and the same request can succeed.
	Contended,
	/// A fault of the server's own, which belongs in its log.
	Unexpected(rpc::Error),
}

fn refused(status: StatusCode, code: &str, message: &str) -> Failure {
	Failure::Refused(Box::new(problem(status, code, message)))
}

fn unprocessable(code: &str, message: &str) -> Failure {
	refused(StatusCode::UNPROCESSABLE_ENTITY, code, message)
}

fn invalid(message: &str) -> Failure {
	unprocessable("invalid_request", message)
}

/// Names a wrong field and the rule it breaks, never its value.
fn wrong(field: &str, rule: &str) -> Failure {
	invalid(&format!("{field} {rule}."))
}

fn not_found() -> Failure {
	refused(
		StatusCode::NOT_FOUND,
		"not_found",
		"No action with that id belongs to this app.",
	)
}

fn revision_conflict() -> Failure {
	refused(
		StatusCode::CONFLICT,
		"revision_conflict",
		"expectedRevision is not the action's current revision.",
	)
}

impl From<rpc::Error> for Failure {
	/// The editor's rules and the rewards store refuse with the codes the
	/// app's own screens translate. An App hears the documented ones.
	fn from(error: rpc::Error) -> Self {
		if error.is_contended() {
			return Self::Contended;
		}
		match error.message() {
			// The key stopped working with the account.
			"accountClosed" | "accountUnavailable" => StatusCode::UNAUTHORIZED.into(),
			"appUnavailable" => unprocessable(
				"app_unavailable",
				"Pull verification needs an https webhook URL on this app. Add one in the Verily app, or use push.",
			),
			"rewardNotFunded" => unprocessable(
				"reward_not_funded",
				"This action's reward is not funded. Its creator funds it in the Verily app before it can go live.",
			),
			"rewardEndsBeforeOpening" => unprocessable(
				"reward_ends_before_opening",
				"This draft's reward has to end at least an hour after the action opens. Send an earlier opensAt, or ask its creator to change or end the reward in the Verily app.",
			),
			"rewardAfterClosing" => unprocessable(
				"reward_after_closing",
				"This action has already closed, so nobody can earn its reward. Send a later closesAt. Once the reward is funded that date is fixed: ask its creator to end the reward in the Verily app, and use a new actionKey.",
			),
			"rewardTermsLocked" => unprocessable(
				"reward_terms_locked",
				"Funding this draft's reward has started, so it can't be updated. If no money was locked, it unlocks by itself after a while, or sooner if its creator opens the draft in Verily a few minutes later. Otherwise publish it, or use a new actionKey.",
			),
			"invalidTimeZone" => wrong(
				"timeZone",
				"must be an IANA time zone, such as Europe/London",
			),
			"invalidActionWindow" => wrong("closesAt", "must be after opensAt"),
			_ => Self::Unexpected(error),
		}
	}
}

impl From<DbError> for Failure {
	fn from(error: DbError) -> Self {
		rpc::Error::from(error).into()
	}
}

impl From<RewardsError> for Failure {
	fn from(error: RewardsError) -> Self {
		into_rpc(error).into()
	}
}

impl From<StatusCode> for Failure {
	/// Authentication and the budget answer with a bare status. A key that is
	/// missing, wrong, revoked, or an inactive App's gets the same answer.
	fn from(status: StatusCode) -> Self {
		match status {
			StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => refused(
				StatusCode::UNAUTHORIZED,
				"invalid_credentials",
				"Send a valid, active app key as a Bearer token.",
			),
			StatusCode::SERVICE_UNAVAILABLE => Self::Contended,
			_ => Self::Unexpected(rpc::Error::server("the app could not be authenticated")),
		}
	}
}

impl IntoResponse for Failure {
	fn into_response(self) -> Response {
		match self {
			Self::Refused(response) => *response,
			Self::Contended => problem(
				StatusCode::SERVICE_UNAVAILABLE,
				"unavailable",
				"Verily is busy. Retry the same request.",
			),
			Self::Unexpected(error) => {
				tracing::error!(?error, "a partner action request failed");
				problem(
					StatusCode::INTERNAL_SERVER_ERROR,
					"internal_error",
					"The request was not completed. Retry it.",
				)
			}
		}
	}
}

/// Charges the App and checks its clock, before anything else it sent.
///
/// The slot is spent first, so a request the App gets wrong still counts, and
/// outside the loop in [`run`], so a retried one never charges a second.
async fn admit(
	state: &HttpState,
	db: &Db,
	headers: &HeaderMap,
) -> Result<Id<VerilyAppRow>, Failure> {
	let refusal = match confirmation::consume(db, &state.charging, headers).await? {
		Budget::Limited(retry_after) => confirmation::rate_limited(retry_after),
		Budget::Charged(_) if !confirmation::fresh_timestamp(headers) => {
			confirmation::invalid_timestamp()
		}
		Budget::Charged(app) => return Ok(app),
	};
	Err(Failure::Refused(Box::new(refusal)))
}

/// Answers a write, whose body is read only once the App is admitted.
async fn answer(
	state: Arc<HttpState>,
	headers: HeaderMap,
	body: Body,
	parse: impl FnOnce(&[u8]) -> Result<Command, Failure>,
) -> Response {
	let db = state.db.system("write an action for its creator's app");
	let app = match admit(&state, &db, &headers).await {
		Ok(app) => app,
		Err(failure) => return failure.into_response(),
	};
	if !confirmation::json_content_type(&headers) {
		return problem(
			StatusCode::UNSUPPORTED_MEDIA_TYPE,
			"unsupported_media_type",
			"Send the body as application/json.",
		);
	}
	let Ok(bytes) = to_bytes(body, confirmation::MAX_BODY_BYTES).await else {
		return confirmation::payload_too_large();
	};
	match parse(&bytes) {
		Ok(command) => run(state, db, headers, app, command).await,
		Err(failure) => failure.into_response(),
	}
}

/// Answers a read. It has no body, so one that is sent anyway stays unread.
///
/// No cache may keep the answer. It is for one App and can change at any time,
/// and a cache may store even a 404 unless it is told not to.
async fn answer_read(
	state: Arc<HttpState>,
	headers: HeaderMap,
	parse: impl FnOnce() -> Result<Command, Failure>,
) -> Response {
	let db = state.db.system("read an action for its creator's app");
	let admitted = admit(&state, &db, &headers).await;
	let mut response = match admitted.and_then(|app| Ok((app, parse()?))) {
		Ok((app, command)) => run(state, db, headers, app, command).await,
		Err(failure) => failure.into_response(),
	};
	response
		.headers_mut()
		.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

/// Runs one admitted request from the start until it commits, when it's its turn
/// among the App's others.
async fn run(
	state: Arc<HttpState>,
	db: Db,
	headers: HeaderMap,
	app: Id<VerilyAppRow>,
	command: Command,
) -> Response {
	let answer = |end| async move {
		for attempt in 0..ATTEMPTS {
			wait_for_winner(attempt).await;
			let Some(_turn) = state.answering.next(app, end).await else {
				break;
			};
			let done = async {
				let Some(tx) = begin_until(&db, end).await? else {
					return Err(Failure::Contended);
				};
				let answer = perform(&tx, &state.backend.0.rewards, &headers, &command).await?;
				tx.commit().await?;
				Ok::<_, Failure>(answer)
			}
			.await;
			match done {
				Ok(answer) => return answer.into_response(),
				Err(Failure::Contended) => {}
				Err(failure) => return failure.into_response(),
			}
		}
		Failure::Contended.into_response()
	};
	in_time(ANSWER_WAIT, answer).await.unwrap_or_else(|_| {
		tracing::warn!("a partner action request was not answered in time");
		Failure::Contended.into_response()
	})
}

/// Performs one request and reads back the action the commit will keep. A
/// failure drops the caller's transaction, so nothing of a write survives.
async fn perform(
	tx: &Tx,
	rewards: &Rewards,
	headers: &HeaderMap,
	command: &Command,
) -> Result<(StatusCode, Json<Value>), Failure> {
	// The key could have been revoked since the budget was spent.
	let app = authenticate_app(tx, headers).await?;
	active_owner(tx, app.owner_id).await?;
	let (status, id) = match command {
		Command::Save(draft) => draft.save(tx, rewards, &app).await?,
		Command::Publish(target) => (StatusCode::OK, target.publish(tx, rewards, &app).await?),
		Command::Pause(target) => (StatusCode::OK, target.pause(tx, &app).await?),
		Command::Read(id) => (StatusCode::OK, own_action(tx, &app, *id).await?.id),
		Command::Find(key) => {
			let actions = match keyed_action(tx, &app, key).await? {
				Some(action) if bound(&action, &app)? => vec![view(&action)?],
				_ => Vec::new(),
			};
			return Ok((StatusCode::OK, Json(json!({"actions": actions}))));
		}
	};
	let action = ActionRow::get(tx, id).await?;
	Ok((status, Json(json!({"action": view(&action)?}))))
}

/// The action the App's creator keeps under `key`, whoever verifies it.
async fn keyed_action(
	tx: &Tx,
	app: &VerilyAppRow,
	key: &str,
) -> Result<Option<ActionRow>, DbError> {
	ActionRow::query()
		.filter(|row| row.creator_id.eq(app.owner_id.uuid()) & row.action_key.eq(key.to_owned()))
		.first(tx)
		.await
}

/// The App's own action, or not found: anyone else's looks like no action.
async fn own_action(tx: &Tx, app: &VerilyAppRow, id: Uuid) -> Result<ActionRow, Failure> {
	let action = ActionRow::query()
		.filter(|row| {
			row.id.eq(Id::<ActionRow>::from_uuid(id)) & row.creator_id.eq(app.owner_id.uuid())
		})
		.first(tx)
		.await?
		.ok_or_else(not_found)?;
	if !bound(&action, app)? {
		return Err(not_found());
	}
	Ok(action)
}

/// An action as an App sees it: what the App declared, and where it stands.
fn view(action: &ActionRow) -> Result<Value, RewardsError> {
	let instant =
		|at: Option<Timestamp>| at.map(|at| at.to_rfc3339_opts(SecondsFormat::AutoSi, true));
	let requirements: Vec<Value> = store::requirements(action)?
		.into_iter()
		.map(|requirement| {
			json!({
				"id": requirement.id,
				"requirementKey": requirement.requirement_key,
				"verification": requirement
					.app_verification_mode
					.unwrap_or(AppVerificationMode::Push),
			})
		})
		.collect();
	Ok(json!({
		"id": action.id.to_string(),
		"actionKey": action.action_key,
		"revision": action.revision,
		"status": action.status,
		"title": action.title,
		"recurrence": action.recurrence,
		"timeZone": action.time_zone,
		"maxVerifiedCompletions": action.max_verified_completions,
		"opensAt": instant(action.opens_at),
		"closesAt": instant(action.closes_at),
		"publishedAt": instant(action.published_at),
		"requirements": requirements,
	}))
}

/// Whether `app` is the one that verifies `action`.
fn bound(action: &ActionRow, app: &VerilyAppRow) -> rpc::Result<bool> {
	match bound_rule(action, app) {
		Ok(_) => Ok(true),
		Err(rpc::Error::NotFound(_)) => Ok(false),
		Err(error) => Err(error),
	}
}

/// The fields of `POST /api/v1/actions`. Each stays untyped until it is
/// checked, so a wrong one is answered by name instead of by a parser that
/// quotes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DraftFields {
	action_key: Option<Value>,
	title: Option<Value>,
	description: Option<Value>,
	recurrence: Option<Value>,
	time_zone: Option<Value>,
	max_verified_completions: Option<Value>,
	opens_at: Option<Value>,
	closes_at: Option<Value>,
	requirements: Option<Value>,
}

/// The one requirement of an action an App verifies. The App never names an
/// app id: the requirement is bound to the App that sent it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequirementFields {
	requirement_key: Option<Value>,
	title: Option<Value>,
	instructions: Option<Value>,
	is_required: Option<Value>,
	verification: Option<Value>,
}

/// The query of `GET /api/v1/actions`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FindFields {
	action_key: Option<Value>,
}

/// The fields of publish and pause.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TargetFields {
	expected_revision: Option<Value>,
}

/// Reads a body as one JSON object. A list is refused before serde can take
/// its items for the fields in order.
fn object<T: DeserializeOwned>(body: &[u8], accepted: &str) -> Result<T, Failure> {
	let malformed = || Failure::Refused(Box::new(confirmation::invalid_json()));
	if !body.trim_ascii_start().starts_with(b"{") {
		return Err(malformed());
	}
	serde_json::from_slice(body).map_err(|error| {
		if error.is_data() {
			invalid(&format!(
				"The body takes each of these fields once, and only: {accepted}."
			))
		} else {
			malformed()
		}
	})
}

fn required(field: &str, value: Option<Value>) -> Result<Value, Failure> {
	value.ok_or_else(|| wrong(field, "is required"))
}

/// Text a person or a model may read later: bounded, trimmed, and refused
/// whole when it carries an instruction for a model.
fn text(
	field: &str,
	value: Option<Value>,
	maximum: usize,
	policy: fn(&str) -> Result<String, ModelInputError>,
) -> Result<String, Failure> {
	let value = required(field, value)?;
	let text = value
		.as_str()
		.map(str::trim)
		.filter(|text| (1..=maximum).contains(&text.chars().count()))
		.ok_or_else(|| wrong(field, &format!("must be 1 to {maximum} characters of text")))?;
	safe(field, text, policy)
}

fn safe(
	field: &str,
	text: &str,
	policy: fn(&str) -> Result<String, ModelInputError>,
) -> Result<String, Failure> {
	policy(text).map_err(|error| match error {
		ModelInputError::Length => wrong(field, "has the wrong length"),
		ModelInputError::Unsafe => unprocessable(
			"unsafe_text",
			&format!("{field} has text that cannot be used. Rephrase it."),
		),
	})
}

/// A key to store. A slug can still spell an instruction.
fn key(field: &str, value: Option<Value>) -> Result<String, Failure> {
	safe(
		field,
		&slug(field, value)?,
		model_input::validate_short_copy,
	)
}

/// A key as it has to be written, whether or not one like it can be stored.
fn slug(field: &str, value: Option<Value>) -> Result<String, Failure> {
	let value = required(field, value)?;
	value
		.as_str()
		.filter(|key| confirmation::valid_action_key(key))
		.map(str::to_owned)
		.ok_or_else(|| {
			wrong(
				field,
				"must be 3 to 64 lowercase letters, digits, or hyphens, and start and end with a letter or digit",
			)
		})
}

fn whole(field: &str, value: &Value, maximum: i64) -> Result<i64, Failure> {
	value
		.as_i64()
		.filter(|number| (1..=maximum).contains(number))
		.ok_or_else(|| {
			wrong(
				field,
				&format!("must be a whole number from 1 to {maximum}"),
			)
		})
}

/// An instant the editor's schedule can read back: an offset can carry the
/// first or last year out of the four digits RFC 3339 writes one in.
fn instant(field: &str, value: Option<Value>) -> Result<Option<String>, Failure> {
	value
		.map(|value| {
			confirmation::event_time(value)
				.ok()
				.filter(|at| (0..=9999).contains(&at.year()))
				.map(|at| at.to_rfc3339())
				.ok_or_else(|| {
					wrong(
						field,
						"must be an RFC 3339 date-time with an offset and at most six digits after the second, such as 2026-10-21T09:00:00Z",
					)
				})
		})
		.transpose()
}

/// A checked draft that is not bound to its App yet.
struct Draft {
	request: CreateActionDefinitionRequest,
	verification: AppVerificationMode,
}

impl Draft {
	fn parse(body: &[u8]) -> Result<Self, Failure> {
		let fields: DraftFields = object(
			body,
			"actionKey, title, description, recurrence, timeZone, maxVerifiedCompletions, opensAt, closesAt, requirements",
		)?;
		let action_key = key("actionKey", fields.action_key)?;
		let title = text("title", fields.title, 120, model_input::validate_short_copy)?;
		let description = text(
			"description",
			fields.description,
			1000,
			model_input::validate_description,
		)?;
		let recurrence = match required("recurrence", fields.recurrence)?.as_str() {
			Some("once") => ActionRecurrence::Once,
			Some("daily") => ActionRecurrence::Daily,
			_ => return Err(wrong("recurrence", "must be once or daily")),
		};
		let schedule = DraftSchedule {
			// Anything but text is no zone either, and hears the same rule.
			time_zone: required("timeZone", fields.time_zone)?
				.as_str()
				.unwrap_or_default()
				.to_owned(),
			opens_at: instant("opensAt", fields.opens_at)?,
			closes_at: instant("closesAt", fields.closes_at)?,
			max_verified_completions: fields
				.max_verified_completions
				.map(|value| whole("maxVerifiedCompletions", &value, 1_000_000))
				.transpose()?,
			..DraftSchedule::default()
		};
		let (opens_at, closes_at) = schedule::window(&schedule)?;
		let requirement = requirement(required("requirements", fields.requirements)?)?;
		Ok(Self {
			verification: requirement
				.app_verification_mode
				.unwrap_or(AppVerificationMode::Push),
			request: CreateActionDefinitionRequest {
				action_key,
				title,
				description,
				recurrence,
				time_zone: schedule.time_zone,
				max_verified_completions: schedule.max_verified_completions,
				opens_at,
				closes_at,
				requirements: vec![requirement],
				reward: None,
			},
		})
	}

	fn request(
		&self,
		app: &VerilyAppRow,
		reward: Option<RewardTermsDraft>,
	) -> CreateActionDefinitionRequest {
		let mut request = self.request.clone();
		for requirement in &mut request.requirements {
			requirement.app_id = Some(app.id.uuid());
		}
		request.reward = reward;
		request
	}

	async fn save(
		&self,
		tx: &Tx,
		rewards: &Rewards,
		app: &VerilyAppRow,
	) -> Result<(StatusCode, Id<ActionRow>), Failure> {
		let owner = app.owner_id.uuid();
		let existing = keyed_action(tx, app, &self.request.action_key).await?;
		if let Some(action) = &existing {
			if !bound(action, app)? {
				return Err(refused(
					StatusCode::CONFLICT,
					"action_key_taken",
					"The app's creator already uses this actionKey for another action.",
				));
			}
			if action.status != name(&ActionDefinitionStatus::Draft) {
				return Err(refused(
					StatusCode::CONFLICT,
					"invalid_state",
					"This action was already published, so its terms are fixed. Use a new actionKey.",
				));
			}
		}
		proof_rules::authorize_app(
			tx,
			app.owner_id,
			Some(app.id.uuid()),
			Some(self.verification),
		)
		.await?;
		if let Some(action) = existing {
			self.update(tx, rewards, app, &action).await?;
			return Ok((StatusCode::OK, action.id));
		}
		let creator = display_name(tx, app.owner_id).await?;
		let created = store::create_action(tx, rewards, owner, &creator, &self.request(app, None))
			.await
			.map_err(|error| match error {
				// Another request took the key since it was read. Running
				// again finds its action and updates it or says so.
				RewardsError::Conflict(_) => Failure::Contended,
				error => error.into(),
			})?;
		Ok((StatusCode::CREATED, Id::from_uuid(created.id)))
	}

	/// Saving without reward terms removes the draft's reward. The API cannot
	/// carry one, so the terms the creator chose in the app are sent back.
	async fn update(
		&self,
		tx: &Tx,
		rewards: &Rewards,
		app: &VerilyAppRow,
		action: &ActionRow,
	) -> Result<(), Failure> {
		let owner = app.owner_id.uuid();
		let reward = store::opportunity(tx, rewards, action, owner).await?.reward;
		if reward
			.as_ref()
			.is_some_and(|reward| reward.status != RewardPoolStatus::Draft)
		{
			let locked = RewardsError::Authoring(ActionAuthoringProblem::RewardTermsLocked);
			return Err(locked.into());
		}
		let kept = reward.map(|reward| RewardTermsDraft {
			amount_per_payout: reward.amount_per_payout,
			max_payouts: reward.max_payouts,
			max_wins_per_account: reward.max_wins_per_account,
			expires_at: reward.expires_at,
			refund_delay_days: reward.refund_delay_days,
		});
		let rewarded = kept.is_some();
		store::save_action(
			tx,
			rewards,
			owner,
			action.id.uuid(),
			action.revision,
			&self.request(app, kept),
		)
		.await
		.map_err(|error| match error {
			// The App's own fields already passed tighter limits than the
			// store's, so only the kept terms can be wrong: they ran out.
			RewardsError::Authoring(ActionAuthoringProblem::InvalidRequest) if rewarded => invalid(
				"The reward on this draft ends too soon to save. Its creator changes the end date in the Verily app.",
			),
			error => error.into(),
		})?;
		Ok(())
	}
}

fn requirement(value: Value) -> Result<ActionRequirementDraft, Failure> {
	let fields = match value {
		Value::Array(mut items) if items.len() == 1 => items.pop(),
		_ => None,
	}
	.ok_or_else(|| wrong("requirements", "must be a list of exactly one requirement"))?;
	if !fields.is_object() {
		return Err(wrong("requirements[0]", "must be a JSON object"));
	}
	let fields: RequirementFields = serde_json::from_value(fields).map_err(|_| {
		wrong(
			"requirements[0]",
			"takes only: requirementKey, title, instructions, isRequired, verification",
		)
	})?;
	// Completion checks required proof only, so an action whose one proof is
	// optional would have nothing to verify.
	if fields
		.is_required
		.is_some_and(|value| value != Value::Bool(true))
	{
		return Err(wrong(
			"requirements[0].isRequired",
			"must be true, because an action needs a required proof",
		));
	}
	let verification = match fields.verification {
		None => AppVerificationMode::Push,
		Some(value) => match value.as_str() {
			Some("push") => AppVerificationMode::Push,
			Some("pull") => AppVerificationMode::Pull,
			_ => {
				return Err(wrong(
					"requirements[0].verification",
					"must be push or pull",
				));
			}
		},
	};
	let mut requirement = ActionRequirementDraft::new(
		key("requirements[0].requirementKey", fields.requirement_key)?,
		ActionRequirementKind::ExternalApp,
		text(
			"requirements[0].title",
			fields.title,
			120,
			model_input::validate_short_copy,
		)?,
		text(
			"requirements[0].instructions",
			fields.instructions,
			1000,
			model_input::validate_description,
		)?,
		true,
	);
	requirement.app_verification_mode = Some(verification);
	Ok(requirement)
}

/// The action a publish or pause names, at the revision the App last read.
struct Target {
	id: Uuid,
	expected_revision: i64,
}

impl Target {
	fn parse(id: Result<Path<Uuid>, PathRejection>, body: &[u8]) -> Result<Self, Failure> {
		let Path(id) = id.map_err(|_| not_found())?;
		let fields: TargetFields = object(body, "expectedRevision")?;
		let revision = required("expectedRevision", fields.expected_revision)?;
		Ok(Self {
			id,
			expected_revision: whole("expectedRevision", &revision, 1 << 31)?,
		})
	}

	async fn publish(
		&self,
		tx: &Tx,
		rewards: &Rewards,
		app: &VerilyAppRow,
	) -> Result<Id<ActionRow>, Failure> {
		let action = own_action(tx, app, self.id).await?;
		let live = action.status == name(&ActionDefinitionStatus::Active);
		// Publishing raises the revision, so an App that never heard the first
		// answer repeats the revision before the live one.
		let repeated = live && action.revision == self.expected_revision + 1;
		if action.revision != self.expected_revision && !repeated {
			return Err(revision_conflict());
		}
		if action.status == name(&ActionDefinitionStatus::Completed) {
			return Err(refused(
				StatusCode::CONFLICT,
				"revision_completed",
				"This action is complete and cannot go live again. Use a new actionKey.",
			));
		}
		if is_action_safety_held(tx, &action.id.to_string()).await? {
			return Err(refused(
				StatusCode::CONFLICT,
				"invalid_state",
				"Verily has hidden this action for safety, so it cannot go live. Its page in Verily tells its creator why.",
			));
		}
		if !live {
			proof_rules::authorize_stored(tx, app.owner_id, &action).await?;
			let published = store::publish_action(
				tx,
				rewards,
				app.owner_id.uuid(),
				action.id.uuid(),
				action.revision,
			)
			.await?;
			// A published action can't get a new reward, so its creator decides
			// this in the app. The refusal rolls the publishing back.
			if action.status == name(&ActionDefinitionStatus::Draft)
				&& schedule::read(&published).funding == DraftFunding::Ended
			{
				return Err(unprocessable(
					"reward_ended",
					"This action's reward has ended, so it would go live without one. Its creator can still publish it in the Verily app, unless it has closed. Then post a new action.",
				));
			}
		}
		Ok(action.id)
	}

	async fn pause(&self, tx: &Tx, app: &VerilyAppRow) -> Result<Id<ActionRow>, Failure> {
		let mut action = own_action(tx, app, self.id).await?;
		if action.revision != self.expected_revision {
			return Err(revision_conflict());
		}
		// A paused draft could be resumed, which would skip publishing.
		if action.status != name(&ActionDefinitionStatus::Active) {
			return Err(refused(
				StatusCode::CONFLICT,
				"not_live",
				"Only a live action can be paused.",
			));
		}
		action.status = name(&ActionDefinitionStatus::Paused);
		action.updated_at = Utc::now();
		action.save(tx).await?;
		Ok(action.id)
	}
}
