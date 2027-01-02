//! Verification requests: an App asks one person to prove something with
//! Verily, and gets a signed receipt. See `docs/platform.md`.
//!
//! Accepting a request opens a private, single-use action with one attempt, so
//! capture, upload, provenance and verification run exactly as they do for
//! every other action. It is in no feed and pays no reward.

use std::collections::HashMap;

use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Table as _;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use serde_json::json;
use sha2::Digest as _;
use sha2::Sha256;
use uuid::Uuid;
use verily_api::AttemptStatus;
use verily_api::VerificationRequestAnswer;
use verily_api::VerificationRequestCapture;
use verily_api::VerificationRequestKind;
use verily_api::VerificationRequestState;
use verily_api::VerificationRequestView;
use verily_api::VerilyAppProofRequest;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionRecurrence;
use verily_shared::ActionRequirementDraft;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::ActionVerificationPolicy;
use verily_shared::CreateActionDefinitionRequest;
use verily_shared::text::unsafe_display_char;
use verily_verification::asn1::hex_lower;

use super::Backend;
use super::apps::ACCOUNT_CHECK;
use super::apps::LISTED;
use super::apps::check_accounts;
use super::apps::in_use;
use super::apps::keys_work;
use super::apps::random_token;
use super::apps::readable_app;
use super::apps::registered_return;
use super::apps::return_registered;
use super::attempts::decision_history;
use super::attempts::evidence_for;
use super::attempts::settle;
use super::attempts::status_name;
use super::attempts::status_of;
use super::backend;
use super::db;
use super::me;
use super::moderation::held_attempts;
use super::moderation::held_targets;
use super::moderation::is_attempt_held;
use super::parse_id;
use super::receipts;
use super::require_active;
use super::requirements;
use crate::events;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::NewAttempt;
use crate::schema::VerificationRequestRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppRow;

/// Requests one person may accept from one App in an hour.
const ACCEPTANCES_PER_HOUR: u64 = 20;

/// Requests the expiry sweep reads at once.
const EXPIRY_PAGE: u32 = 200;

/// How long the code in an App's return link works.
const CODE_LIFETIME: Duration = Duration::minutes(5);

/// The server's own rule for a request that checks only the capture.
const CAPTURE_ONLY_RULE: &str = "Verify only that this is a genuine, continuous live capture of a \
                                 real scene: not a screen, a photo of a photo, an edit, or a blank \
                                 or covered lens. Do not judge what it shows.";

/// The rule for a request that checks the content. The App's words follow a
/// sentence the server wrote, so the verifier reads them as what to look for.
pub(crate) fn content_rule(instructions: &str) -> String {
	format!("Verify that this live capture shows: {instructions}")
}

/// What an App asked for, who is asking, and what will be shared.
pub async fn get_verification_request(
	cx: &rpc::QueryCx,
	request_id: String,
) -> rpc::Result<VerificationRequestView> {
	let viewer = me(cx.context())?;
	let system = cx.db().connection().system(ACCOUNT_CHECK);
	let (request, app) = load(cx.db(), &system, viewer, &request_id).await?;
	view(cx.db(), &request, &app, viewer).await
}

/// Accepts an open request for the signed-in person. Accepting it again
/// returns the same request; anyone else is refused.
pub async fn accept_verification_request(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<VerificationRequestView> {
	let participant = me(cx.context())?;
	let tx = cx.tx();
	let system = tx.system(ACCOUNT_CHECK).map_err(db)?;
	let (request, app) = load(tx, &system, participant, &request_id).await?;
	let now = Utc::now();
	if request.participant_id == Some(participant) && request.status != "declined" {
		return view(tx, &request, &app, participant).await;
	}
	require_open(&request, now)?;
	let recent = VerificationRequestRow::query()
		.filter(|row| {
			row.app_id.eq(app.id)
				& row.participant_id.eq(Some(participant))
				& row.accepted_at.gt(Some(now - Duration::hours(1)))
		})
		.count(tx)
		.await
		.map_err(db)?;
	if recent >= ACCEPTANCES_PER_HOUR {
		return Err(rpc::Error::conflict("tooManyRequests"));
	}

	let action = private_action(tx, &request, &app).await?;
	let attempt = NewAttempt {
		action_id: action.id,
		participant_id: participant,
		period_key: "once".to_owned(),
		idempotency_key: format!("verification-request:{}", request.id),
		status: status_name(AttemptStatus::CollectingEvidence).to_owned(),
		verification_score: None,
		rejection_code: None,
		reward_outcome: None,
		submitted_at: None,
		verified_at: None,
	}
	.insert(tx)
	.await
	.map_err(db)?;
	let subject = pairwise_subject(tx, app.id, participant)
		.await
		.map_err(db)?;
	let accepted = VerificationRequestRow::update()
		.filter(|row| row.id.eq(request.id) & row.status.eq("open"))
		.set(|row| row.status, "accepted")
		.set(|row| row.participant_id, Some(participant))
		.set(|row| row.subject, Some(subject))
		.set(|row| row.action_id, Some(action.id))
		.set(|row| row.attempt_id, Some(attempt.id))
		.set(|row| row.accepted_at, Some(now))
		.run(tx)
		.await
		.map_err(db)?;
	if accepted != 1 {
		return Err(unavailable());
	}
	let request = VerificationRequestRow::get(tx, request.id)
		.await
		.map_err(db)?;
	view(tx, &request, &app, participant).await
}

/// Turns a request down, before or after accepting it, until proof is sent.
/// The App is told that it was declined, never by whom.
pub async fn decline_verification_request(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<VerificationRequestAnswer> {
	let caller = me(cx.context())?;
	let backend = backend(cx.context())?;
	let tx = cx.tx();
	let system = tx.system(ACCOUNT_CHECK).map_err(db)?;
	let (mut request, app) = load(tx, &system, caller, &request_id).await?;
	let now = Utc::now();
	let mine = request.participant_id == Some(caller);
	if !(mine && request.status == "declined") {
		if mine && request.status == "accepted" {
			let attempt = attempt_of(tx, &request).await?;
			if progress(tx, &request, attempt.as_ref(), now).await?
				!= VerificationRequestState::Accepted
			{
				return Err(unavailable());
			}
		} else {
			require_open(&request, now)?;
		}
		close_private_action(tx, &request, now).await?;
		let was = request.status.clone();
		let declined = VerificationRequestRow::update()
			.filter(|row| row.id.eq(request.id) & row.status.eq(was))
			.set(|row| row.status, "declined")
			// Kept so nobody else can answer it. The App never sees this.
			.set(|row| row.participant_id, Some(caller))
			.set(|row| row.completed_at, Some(now))
			.run(tx)
			.await
			.map_err(db)?;
		if declined != 1 {
			return Err(unavailable());
		}
		request = VerificationRequestRow::get(tx, request.id)
			.await
			.map_err(db)?;
		announce(tx, backend, &request, None, now).await?;
	}
	let redirect_to = return_registered(tx, app.id, &request.redirect_uri)
		.await
		.map_err(db)?
		.then(|| return_link(&request, "status", "declined"));
	Ok(VerificationRequestAnswer {
		view: view(tx, &request, &app, caller).await?,
		redirect_to,
	})
}

/// Sends the person back to the App with a one-time receipt code, once their
/// proof is in. Finishing again replaces the code.
pub async fn finish_verification_request(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<VerificationRequestAnswer> {
	let caller = me(cx.context())?;
	let backend = backend(cx.context())?;
	let tx = cx.tx();
	let system = tx.system(ACCOUNT_CHECK).map_err(db)?;
	let (request, app) = load(tx, &system, caller, &request_id).await?;
	if request.participant_id != Some(caller)
		|| !matches!(request.status.as_str(), "accepted" | "completed")
	{
		return Err(unavailable());
	}
	if !return_registered(tx, app.id, &request.redirect_uri)
		.await
		.map_err(db)?
	{
		return Err(rpc::Error::invalid("redirectUriNotAllowed"));
	}
	let mut attempt = attempt_of(tx, &request).await?.ok_or_else(unavailable)?;
	// A check-in needs nobody else, so its receipt can be final already.
	if status_of(&attempt.status) == AttemptStatus::CollectingEvidence {
		match settle(tx, backend, &mut attempt).await? {
			AttemptStatus::CollectingEvidence => {
				return Err(rpc::Error::invalid("proofMissing"));
			}
			AttemptStatus::Verifying => {
				cx.enqueue(crate::jobs::LineUpRecordings {}).await?;
			}
			_ => {}
		}
	}
	let code = random_token(32);
	let mut request = VerificationRequestRow::get(tx, request.id)
		.await
		.map_err(db)?;
	request.code_hash = Some(code_hash(&code));
	request.code_expires_at = Some(Utc::now() + CODE_LIFETIME);
	request.code_used_at = None;
	request.save(tx).await.map_err(db)?;
	Ok(VerificationRequestAnswer {
		view: view(tx, &request, &app, caller).await?,
		redirect_to: Some(return_link(&request, "code", &code)),
	})
}

/// Lists the newest proofs that an App asked for, each with what its receipt says
/// now, also once the App is revoked. Like a receipt that isn't ready, it doesn't
/// tell whether somebody has accepted a request.
pub async fn list_app_proof_requests(
	cx: &rpc::QueryCx,
	app_id: String,
) -> rpc::Result<Vec<VerilyAppProofRequest>> {
	let app = readable_app(cx, &app_id).await?;
	let requests = VerificationRequestRow::query()
		.filter(|row| row.app_id.eq(app.id))
		.order_by(|row| row.created_at.desc())
		.order_by(|row| row.id.desc())
		.limit(LISTED.into())
		.all(cx.db())
		.await
		.map_err(db)?;
	// Only the person who answered may read their attempt. All that leaves here is
	// the status of the receipt.
	let system = cx
		.db()
		.connection()
		.system("tell an App's owner what its receipts say");
	let attempts = Attempt::query()
		.filter(|row| {
			row.id
				.in_list(requests.iter().filter_map(|request| request.attempt_id))
		})
		.all(&system)
		.await
		.map_err(db)?;
	let held = held_attempts(&system, &attempts).await?;
	// An App that staff hold gets no receipts, so its owner learns no results here.
	// This is read last: a proof decided after the hold can't be among the attempts
	// without the hold being seen here.
	let app_held = !held_targets(&system, "app", [app.id.to_string()])
		.await
		.map_err(db)?
		.is_empty();
	let attempts: HashMap<_, _> = attempts
		.into_iter()
		.map(|attempt| (attempt.id, attempt))
		.collect();
	Ok(requests
		.into_iter()
		.map(|request| {
			let attempt = request.attempt_id.and_then(|id| attempts.get(&id));
			let held = attempt.is_some_and(|attempt| held.contains(&attempt.id));
			let waiting = app_held || receipts::is_waiting(&request, attempt, held);
			VerilyAppProofRequest {
				id: request.id.to_string(),
				kind: kind_of(&request),
				status: (!waiting).then(|| receipts::status(&request, attempt).to_owned()),
				instructions: request.instructions,
				created_at_unix: request.created_at.timestamp(),
			}
		})
		.collect())
}

/// How a receipt code is stored: only its hash.
pub(crate) fn code_hash(code: &str) -> String {
	hex_lower(&Sha256::digest(code.as_bytes()))
}

/// Finds a request and its App, for someone who may look at it. A revoked App,
/// a closed account and a wrong id are all not found or refused, the same way
/// as on every other partner screen.
async fn load(
	connection: &impl Read,
	system: &impl Read,
	caller: Id<AuthAccount>,
	request_id: &str,
) -> rpc::Result<(VerificationRequestRow, VerilyAppRow)> {
	require_active(connection, caller).await?;
	let not_found = || rpc::Error::not_found("notFound");
	let id = Id::<VerificationRequestRow>::from_uuid(parse_id(request_id)?);
	let request = VerificationRequestRow::query()
		.filter(|row| row.id.eq(id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(not_found)?;
	let app = VerilyAppRow::query()
		.filter(|row| row.id.eq(request.app_id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(not_found)?;
	check_accounts(system, caller, app.owner_id).await?;
	require_active(connection, app.owner_id).await?;
	if !in_use(connection, &app).await? || app.name.chars().any(unsafe_display_char) {
		return Err(not_found());
	}
	Ok((request, app))
}

fn unavailable() -> rpc::Error {
	rpc::Error::conflict("requestUnavailable")
}

fn require_open(request: &VerificationRequestRow, now: DateTime<Utc>) -> rpc::Result<()> {
	match request.status.as_str() {
		"open" if request.expires_at > now => Ok(()),
		"open" | "expired" => Err(rpc::Error::invalid("requestExpired")),
		_ => Err(unavailable()),
	}
}

async fn attempt_of(
	connection: &impl Read,
	request: &VerificationRequestRow,
) -> rpc::Result<Option<Attempt>> {
	let Some(id) = request.attempt_id else {
		return Ok(None);
	};
	Attempt::query()
		.filter(|row| row.id.eq(id))
		.first(connection)
		.await
		.map_err(db)
}

/// Whether the App that asked for this attempt can still fetch its result. If
/// not, nobody should be asked for any more proof.
pub(super) async fn app_still_asks(connection: &impl Read, attempt: &Attempt) -> rpc::Result<bool> {
	let Some(request) = VerificationRequestRow::query()
		.filter(|row| row.attempt_id.eq(Some(attempt.id)))
		.first(connection)
		.await
		.map_err(db)?
	else {
		return Ok(false);
	};
	let app = VerilyAppRow::get(connection, request.app_id)
		.await
		.map_err(db)?;
	keys_work(connection, &app).await.map_err(db)
}

/// The private action's rules: the proof itself, and the optional check-in.
async fn steps(
	connection: &impl Read,
	attempt: &Attempt,
) -> rpc::Result<(ActionRequirementView, Option<ActionRequirementView>)> {
	let action = ActionRow::get(connection, attempt.action_id)
		.await
		.map_err(db)?;
	let (mut required, optional): (Vec<_>, Vec<_>) = requirements(&action)?
		.into_iter()
		.partition(|rule| rule.is_required);
	let proof = required.pop().ok_or_else(unavailable)?;
	Ok((proof, optional.into_iter().next()))
}

/// Where an accepted request stands, for the person who accepted it.
async fn progress(
	connection: &impl Read,
	request: &VerificationRequestRow,
	attempt: Option<&Attempt>,
	now: DateTime<Utc>,
) -> rpc::Result<VerificationRequestState> {
	let attempt = attempt.ok_or_else(unavailable)?;
	Ok(match status_of(&attempt.status) {
		AttemptStatus::Verified => VerificationRequestState::Verified,
		AttemptStatus::Rejected | AttemptStatus::CapacityReached => {
			VerificationRequestState::Rejected
		}
		AttemptStatus::CollectingEvidence => {
			let (proof, _) = steps(connection, attempt).await?;
			if evidence_for(connection, attempt, &proof).await?.is_some() {
				VerificationRequestState::Checking
			} else if request.expires_at <= now {
				VerificationRequestState::Expired
			} else {
				VerificationRequestState::Accepted
			}
		}
		_ => VerificationRequestState::Checking,
	})
}

/// Whether a check-in came from outside the place.
async fn outside(connection: &impl Read, evidence: &Evidence) -> rpc::Result<bool> {
	let decisions = decision_history(evidence.id)
		.all(connection)
		.await
		.map_err(db)?;
	Ok(decisions
		.iter()
		.any(|decision| decision.reason_code == "outside_geofence"))
}

async fn view(
	connection: &impl Read,
	request: &VerificationRequestRow,
	app: &VerilyAppRow,
	viewer: Id<AuthAccount>,
) -> rpc::Result<VerificationRequestView> {
	let now = Utc::now();
	let mine = request.participant_id == Some(viewer);
	let mut capture = None;
	let state = match request.status.as_str() {
		"open" if request.expires_at > now => VerificationRequestState::Open,
		"open" | "expired" => VerificationRequestState::Expired,
		_ if !mine => VerificationRequestState::Taken,
		"declined" => VerificationRequestState::Declined,
		_ => {
			let attempt = attempt_of(connection, request).await?;
			let state = progress(connection, request, attempt.as_ref(), now).await?;
			if state == VerificationRequestState::Accepted
				&& let Some(attempt) = attempt
			{
				let (proof, place) = steps(connection, &attempt).await?;
				let (place, outside_place) = match place {
					Some(rule) => match evidence_for(connection, &attempt, &rule).await? {
						Some(sent) => (None, outside(connection, &sent).await?),
						None => (Some(rule.id.to_string()), false),
					},
					None => (None, false),
				};
				capture = Some(VerificationRequestCapture {
					attempt_id: attempt.id.to_string(),
					place,
					outside_place,
					proof: proof.id.to_string(),
				});
			}
			state
		}
	};
	Ok(VerificationRequestView {
		id: request.id.to_string(),
		app_name: app.name.clone(),
		kind: kind_of(request),
		// Someone else's request says only that it was answered.
		instructions: request
			.instructions
			.clone()
			.filter(|_| mine || state == VerificationRequestState::Open),
		checks_content: request.checks_content,
		checks_place: request.place().is_some(),
		spoken_word: request.spoken_challenge,
		shares_media: request.share_evidence,
		state,
		capture,
		expires_at_unix: request.expires_at.timestamp(),
	})
}

pub(crate) fn kind_of(request: &VerificationRequestRow) -> VerificationRequestKind {
	match request.kind.as_str() {
		"photo" => VerificationRequestKind::Photo,
		"audio" => VerificationRequestKind::Audio,
		"location" => VerificationRequestKind::Location,
		_ => VerificationRequestKind::Video,
	}
}

/// What an App calls this person: the same id in every receipt and link
/// between the two, and a different one for every other App.
///
/// Accepting a request does not link an account, so the id comes from an
/// earlier request when there is no link.
pub(crate) async fn pairwise_subject(
	connection: &impl Read,
	app: Id<VerilyAppRow>,
	account: Id<AuthAccount>,
) -> Result<String, leptoskit_db::DbError> {
	let linked = VerilyAppLinkRow::query()
		.filter(|row| row.app_id.eq(app) & row.account_id.eq(account) & row.subject.is_not_null())
		.first(connection)
		.await?
		.and_then(|link| link.subject);
	if let Some(subject) = linked {
		return Ok(subject);
	}
	let earlier = VerificationRequestRow::query()
		.filter(|row| {
			row.app_id.eq(app) & row.participant_id.eq(Some(account)) & row.subject.is_not_null()
		})
		.order_by(|row| row.accepted_at.desc())
		.first(connection)
		.await?
		.and_then(|request| request.subject);
	Ok(earlier.unwrap_or_else(|| format!("vls_{}", random_token(16))))
}

/// The App's exact registered address, with the request, its `state`, and one
/// more parameter.
fn return_link(request: &VerificationRequestRow, key: &str, value: &str) -> String {
	let mut fields = url::form_urlencoded::Serializer::new(String::new());
	fields.append_pair("request_id", &request.id.to_string());
	if let Some(state) = &request.state {
		fields.append_pair("state", state);
	}
	fields.append_pair(key, value);
	registered_return(request.redirect_uri.clone(), &fields.finish()).redirect_to
}

async fn private_action(
	connection: &impl Connection,
	request: &VerificationRequestRow,
	app: &VerilyAppRow,
) -> rpc::Result<ActionRow> {
	let action = CreateActionDefinitionRequest {
		action_key: format!("vr-{}", request.id.uuid().simple()),
		title: format!("Verification for {}", app.name),
		description: request
			.instructions
			.clone()
			.unwrap_or_else(|| format!("A one-time check requested by {}.", app.name)),
		recurrence: ActionRecurrence::Once,
		time_zone: "UTC".to_owned(),
		max_verified_completions: Some(1),
		opens_at: None,
		closes_at: Some(request.expires_at),
		requirements: rules(request),
		reward: None,
	};
	verily_rewards::store::create_private_action(
		connection,
		app.owner_id.uuid(),
		&app.name,
		&action,
	)
	.await
	.map_err(into_rpc)
}

/// The place comes first: once the main proof is in, the attempt can settle.
fn rules(request: &VerificationRequestRow) -> Vec<ActionRequirementDraft> {
	let kind = kind_of(request);
	let place = request.place().map(|(latitude, longitude, radius)| {
		let mut rule = ActionRequirementDraft::new(
			"place",
			ActionRequirementKind::Location,
			"Check in at the place",
			"Share your location where you were asked to be.",
			kind == VerificationRequestKind::Location,
		);
		rule.latitude = Some(latitude);
		rule.longitude = Some(longitude);
		rule.radius_meters = Some(radius);
		rule.max_accuracy_meters = Some(radius.clamp(25.0, 100.0));
		rule
	});
	let (media, title) = match kind {
		VerificationRequestKind::Location => return place.into_iter().collect(),
		VerificationRequestKind::Photo => (ActionRequirementKind::Photo, "Take a photo"),
		VerificationRequestKind::Audio => (ActionRequirementKind::Audio, "Record audio"),
		VerificationRequestKind::Video => (ActionRequirementKind::Video, "Record a video"),
	};
	let asked = request.instructions.as_deref();
	let mut capture = ActionRequirementDraft::new(
		"capture",
		media,
		title,
		asked.unwrap_or("Capture it live in Verily, in one take."),
		true,
	);
	capture.verification_prompt = Some(match asked.filter(|_| request.checks_content) {
		Some(asked) => content_rule(asked),
		None => CAPTURE_ONLY_RULE.to_owned(),
	});
	capture.verification_policy = Some(ActionVerificationPolicy::SingleModel);
	capture.min_confidence = Some(0.8);
	capture.spoken_challenge_required = Some(request.spoken_challenge);
	if media != ActionRequirementKind::Photo {
		capture.min_duration_seconds = Some(3);
		capture.max_duration_seconds = Some(120);
	}
	place.into_iter().chain([capture]).collect()
}

/// Stops any more proof for a request that ended without it.
async fn close_private_action(
	connection: &impl Connection,
	request: &VerificationRequestRow,
	now: DateTime<Utc>,
) -> rpc::Result<()> {
	if let Some(id) = request.action_id {
		let mut action = ActionRow::get(connection, id).await.map_err(db)?;
		action.closes_at = Some(action.closes_at.map_or(now, |closes| closes.min(now)));
		action.updated_at = now;
		action.save(connection).await.map_err(db)?;
	}
	Ok(())
}

/// Completes the request this attempt answers, and tells its App. False means
/// the attempt answers none, so it belongs to an ordinary action.
///
/// An appeal can settle an attempt a second time. The App hears about the new
/// outcome too. A request that was declined or expired stays as it ended.
pub(super) async fn attempt_settled(
	connection: &impl Connection,
	backend: &Backend,
	attempt: &Attempt,
) -> rpc::Result<bool> {
	let Some(mut request) = VerificationRequestRow::query()
		.filter(|row| row.attempt_id.eq(Some(attempt.id)))
		.first(connection)
		.await
		.map_err(db)?
	else {
		return Ok(false);
	};
	let now = Utc::now();
	if request.status == "accepted" {
		"completed".clone_into(&mut request.status);
		request.completed_at = Some(now);
		request.save(connection).await.map_err(db)?;
	}
	if request.status == "completed" {
		announce(connection, backend, &request, Some(attempt), now).await?;
	}
	Ok(true)
}

/// Queues `verification_request.completed`, once for each outcome.
async fn announce(
	connection: &impl Connection,
	backend: &Backend,
	request: &VerificationRequestRow,
	attempt: Option<&Attempt>,
	now: DateTime<Utc>,
) -> rpc::Result<()> {
	let app = VerilyAppRow::get(connection, request.app_id)
		.await
		.map_err(db)?;
	let status = receipts::status(request, attempt);
	let mut data = json!({
		"request": request.id.to_string(),
		"status": status,
	});
	// Without a receipt key the App can still fetch the receipt later.
	if let Some(signer) = &backend.receipt_signer {
		data["receipt"] = receipts::sign(connection, backend, signer, request, attempt, now)
			.await?
			.into();
	}
	let fact = format!("{}:{status}", request.id);
	events::record(connection, &app, events::REQUEST_COMPLETED, &fact, &data)
		.await
		.map_err(db)
}

/// Ends a request nobody answered in time, or that was accepted without any
/// proof. Proof that arrived in time settles instead. Returns the request as
/// it now stands.
pub(crate) async fn expire_if_due(
	connection: &impl Connection,
	backend: &Backend,
	request: VerificationRequestRow,
	now: DateTime<Utc>,
) -> rpc::Result<VerificationRequestRow> {
	if request.expires_at > now || !matches!(request.status.as_str(), "open" | "accepted") {
		return Ok(request);
	}
	let Some(mut attempt) = attempt_of(connection, &request).await? else {
		return expire(connection, backend, request, now).await;
	};
	let state = progress(connection, &request, Some(&attempt), now).await?;
	if state == VerificationRequestState::Expired {
		return expire(connection, backend, request, now).await;
	}
	if status_of(&attempt.status) == AttemptStatus::CollectingEvidence {
		// The proof came in time, so it is not late. It waits until staff have
		// decided, and the App is told that there is no result yet.
		if is_attempt_held(connection, &attempt).await? {
			return Ok(request);
		}
		match settle(connection, backend, &mut attempt).await {
			Ok(_) => {}
			// The proof was never tied to a phone, so it is no proof, or the
			// person has closed their account.
			Err(rpc::Error::Conflict(_) | rpc::Error::Forbidden(_)) => {
				return expire(connection, backend, request, now).await;
			}
			Err(error) => return Err(error),
		}
	}
	VerificationRequestRow::get(connection, request.id)
		.await
		.map_err(db)
}

async fn expire(
	connection: &impl Connection,
	backend: &Backend,
	mut request: VerificationRequestRow,
	now: DateTime<Utc>,
) -> rpc::Result<VerificationRequestRow> {
	close_private_action(connection, &request, now).await?;
	"expired".clone_into(&mut request.status);
	request.completed_at = Some(now);
	request.save(connection).await.map_err(db)?;
	announce(connection, backend, &request, None, now).await?;
	Ok(request)
}

/// Expires every request that is due, each in its own transaction. Returns how
/// many ended.
///
/// # Errors
///
/// Returns the database's failure to list them. One request that fails is
/// logged and tried again on the next pass.
pub(crate) async fn run_expiry_sweep(db: &Db, backend: &Backend) -> rpc::Result<usize> {
	let system = db.system("expire verification requests");
	let now = Utc::now();
	let mut ended = 0;
	let mut after = (DateTime::UNIX_EPOCH, Uuid::nil());
	// Page by page, because a request on a safety hold stays in the list and
	// would otherwise hide the later ones.
	loop {
		let page = due_requests(&system, now, after).await?;
		let Some(last) = page.last() else {
			return Ok(ended);
		};
		after = (last.expires_at, last.id.uuid());
		for request in page {
			let id = request.id;
			let outcome = async {
				let tx = system.begin_serializable().await?;
				let request = VerificationRequestRow::get(&tx, id).await?;
				let was = request.status.clone();
				let request = expire_if_due(&tx, backend, request, now).await?;
				tx.commit().await?;
				Ok::<_, rpc::Error>(request.status != was)
			}
			.await;
			match outcome {
				Ok(changed) => ended += usize::from(changed),
				Err(error) => tracing::warn!(%error, request_id = %id, "request not expired"),
			}
		}
	}
}

/// The next requests that are due, after the one with this deadline and id.
/// Proof that waits for a person is not late, so it is not listed.
async fn due_requests(
	db: &Db,
	now: DateTime<Utc>,
	(deadline, id): (DateTime<Utc>, Uuid),
) -> Result<Vec<VerificationRequestRow>, DbError> {
	Statement::new(
		format!(
			"SELECT r.{} FROM verification_requests r
			 LEFT JOIN attempts t ON t.id = r.attempt_id
			 WHERE r.expires_at <= $1
				AND (r.expires_at > $2 OR (r.expires_at = $2 AND r.id > $3))
				AND (r.status = 'open'
					OR (r.status = 'accepted' AND t.status = 'collecting_evidence'))
			 ORDER BY r.expires_at, r.id LIMIT {EXPIRY_PAGE}",
			VerificationRequestRow::COLUMNS.join(", r.")
		),
		vec![
			Value::Timestamp(now),
			Value::Timestamp(deadline),
			Value::Uuid(id),
		],
	)
	.reads::<VerificationRequestRow>()
	.reads::<Attempt>()
	.fetch(db)
	.await?
	.into_iter()
	.map(VerificationRequestRow::from_values)
	.collect::<Result<_, _>>()
	.map_err(DbError::from)
}
