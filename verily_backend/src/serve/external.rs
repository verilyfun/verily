//! A participant can read the status of app proof. Only the partner bound
//! to the published requirement can supply a decision.

use std::collections::HashMap;
use std::collections::HashSet;

use chrono::{DateTime, Duration, Offset, TimeZone, Utc};
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Tx;
use leptoskit_db::{Statement, Value};
use leptoskit_rpc as rpc;
use leptoskit_rpc::server::jobs::{JobRow, JobState};
use verily_api::ActionAvailability;
use verily_api::AppProofPhase;
use verily_api::AttemptStatus;
use verily_api::ProofMeasurement;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionRecurrence;
use verily_shared::ActionRequirementKind;
use verily_shared::ActionRequirementView;
use verily_shared::AppVerificationMode;
use verily_shared::EvidenceDecisionStatus;
use verily_shared::text::unsafe_display_char;
use verily_verification::binding::sha256_hex;

use super::Backend;
use super::apps::check_accounts;
use super::apps::in_use;
use super::attempts::owned_attempt;
use super::attempts::status_of;
use super::catalogue::availability;
use super::catalogue::is_open;
use super::catalogue::within_dates;
use super::me;
use super::measurement;
use super::parse_id;
use super::progress::period_key;
use super::record_decision;
use super::require_active;
use super::requirements;
use super::settle;
use super::verification_requests::pairwise_subject;
use crate::partner_http::ConfirmationBody;
use crate::partner_http::confirmation::receipt;
use crate::partner_http::confirmation::receipt::Rejection;
use crate::schema::Attempt;
use crate::schema::Evidence;
use crate::schema::NewEvidence;
use crate::schema::NewVerilyAppConfirmationRow;
use crate::schema::NewVerilyAppLinkRow;
use crate::schema::NewVerilyAppPullCheckRow;
use crate::schema::VerilyAppConfirmationRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppPullCheckRow;
use crate::schema::VerilyAppRow;

fn unavailable() -> rpc::Error {
	rpc::Error::not_found("appProofUnavailable")
}

pub(super) fn requirement(rules: &[ActionRequirementView]) -> rpc::Result<&ActionRequirementView> {
	match rules {
		[rule]
			if rule.kind == ActionRequirementKind::ExternalApp
				&& rule.is_required
				&& rule.app_id.is_some() =>
		{
			Ok(rule)
		}
		_ => Err(unavailable()),
	}
}

pub(crate) fn bound_rule(
	action: &ActionRow,
	app: &VerilyAppRow,
) -> rpc::Result<ActionRequirementView> {
	let rules = requirements(action)?;
	let rule = requirement(&rules)?;
	if !app.active || action.creator_id != app.owner_id.uuid() || rule.app_id != Some(app.id.uuid())
	{
		return Err(unavailable());
	}
	Ok(rule.clone())
}

async fn external_link(
	db: &impl Read,
	app: &VerilyAppRow,
	external_id: &str,
) -> rpc::Result<Option<VerilyAppLinkRow>> {
	if external_id.trim().is_empty()
		|| external_id.trim() != external_id
		|| external_id.chars().any(char::is_control)
	{
		return Ok(None);
	}
	let mut links = VerilyAppLinkRow::query()
		.filter(|l| l.app_id.eq(app.id) & l.external_user_id.eq(external_id.to_owned()))
		.limit(2)
		.all(db)
		.await?;
	Ok(if links.len() == 1 { links.pop() } else { None })
}

/// Nobody confirms their own attempt, and both accounts have to be in use.
async fn check_parties(db: &impl Read, app: &VerilyAppRow, attempt: &Attempt) -> rpc::Result<()> {
	if app.owner_id == attempt.participant_id {
		return Err(unavailable());
	}
	require_active(db, app.owner_id).await?;
	require_active(db, attempt.participant_id).await?;
	check_accounts(db, attempt.participant_id, app.owner_id).await
}

/// Both directions must be unambiguous, including for legacy mappings.
async fn eligible_link(
	db: &impl Read,
	app: &VerilyAppRow,
	attempt: &Attempt,
) -> rpc::Result<Option<VerilyAppLinkRow>> {
	check_parties(db, app, attempt).await?;
	let Some(link) = crate::jobs::creator_link(db, app, attempt).await? else {
		return Ok(None);
	};
	Ok(external_link(db, app, &link.external_user_id)
		.await?
		.filter(|other| other.id == link.id))
}

/// The App that has to confirm this action, or `appProofUnavailable` when it
/// can't. Any other error means that nobody knows.
pub(super) async fn confirming_app(
	db: &impl Read,
	action: &ActionRow,
	rules: &[ActionRequirementView],
) -> rpc::Result<VerilyAppRow> {
	let rule = requirement(rules)?;
	let app_id = rule.app_id.ok_or_else(unavailable)?;
	let app = VerilyAppRow::find(db, Id::from_uuid(app_id))
		.await?
		.ok_or_else(unavailable)?;
	if !in_use(db, &app).await? || !may_confirm(&app, action, rule) {
		return Err(unavailable());
	}
	Ok(app)
}

/// Whether an App that is in use can confirm this action.
fn may_confirm(app: &VerilyAppRow, action: &ActionRow, rule: &ActionRequirementView) -> bool {
	action.creator_id == app.owner_id.uuid() && can_confirm(app, rule.app_verification_mode)
}

/// Whether an App that is in use can confirm its owner's actions in this way.
/// Saving, funding, publishing and resuming go by this too.
pub(super) fn can_confirm(app: &VerilyAppRow, mode: Option<AppVerificationMode>) -> bool {
	!app.name.chars().any(unsafe_display_char)
		&& (mode != Some(AppVerificationMode::Pull) || can_pull(app))
}

/// Which of these actions need an App that can't confirm them, by the same rule
/// as [`confirming_app`]. It reads each App once, and none when no action here
/// needs one.
pub(super) async fn unconfirmable(
	db: &impl Read,
	actions: impl IntoIterator<Item = &ActionRow>,
) -> rpc::Result<HashSet<Id<ActionRow>>> {
	let mut asking = Vec::new();
	for action in actions {
		let rules = requirements(action)?;
		if rules
			.iter()
			.any(|rule| rule.kind == ActionRequirementKind::ExternalApp)
		{
			asking.push((action, requirement(&rules).ok().cloned()));
		}
	}
	if asking.is_empty() {
		return Ok(HashSet::new());
	}
	let named: HashSet<_> = asking
		.iter()
		.filter_map(|(_, rule)| rule.as_ref()?.app_id)
		.collect();
	let named = VerilyAppRow::query()
		.filter(|app| app.id.in_list(named.into_iter().map(Id::from_uuid)))
		.all(db)
		.await?;
	let mut apps = HashMap::new();
	for app in named {
		if in_use(db, &app).await? {
			apps.insert(app.id.uuid(), app);
		}
	}
	let confirmable = |action: &ActionRow, rule: &ActionRequirementView| {
		let app = rule.app_id.and_then(|id| apps.get(&id));
		app.is_some_and(|app| may_confirm(app, action, rule))
	};
	Ok(asking
		.into_iter()
		.filter(|(action, rule)| !rule.as_ref().is_some_and(|rule| confirmable(action, rule)))
		.map(|(action, _)| action.id)
		.collect())
}

fn can_pull(app: &VerilyAppRow) -> bool {
	app.webhook_identity().is_some()
		&& app
			.webhook_url
			.as_deref()
			.is_some_and(|url| crate::partner_http::validate_outbound_url(url).is_ok())
}

/// Whether the attempt still takes new proof: its action is open and its period
/// still runs.
fn is_running(action: &ActionRow, attempt: &Attempt, now: DateTime<Utc>) -> bool {
	is_open(action, now) && period_key(action, now) == attempt.period_key
}

/// Whether nobody can ask the App about this attempt again, because its period or
/// its action is over. A paused action can open again.
pub(crate) async fn is_over(db: &impl Read, attempt: &Attempt) -> rpc::Result<bool> {
	let action = ActionRow::get(db, attempt.action_id).await?;
	let now = Utc::now();
	Ok(period_key(&action, now) != attempt.period_key
		|| !matches!(
			availability(&action, now),
			ActionAvailability::Open | ActionAvailability::Paused
		))
}

/// How long an App has to answer after it was asked. What it answers in that time
/// counts, also once the attempt takes no new proof.
pub(crate) const PULL_LIFETIME: Duration = Duration::hours(24);

// A link can be revoked and recreated within the same timestamp tick.
// Bind the durable job to the original link, including its partner mapping.
fn pull_key(check: &VerilyAppPullCheckRow, link: &VerilyAppLinkRow) -> String {
	let binding = format!(
		"{}:{}:{}:{}:{}:{}",
		check.id,
		check.attempt_id,
		check.requirement_id,
		check.app_id,
		link.id,
		link.external_user_id
	);
	format!("verily:pull:{}", sha256_hex(binding.as_bytes()))
}

async fn current_job(
	db: &impl Read,
	check: &VerilyAppPullCheckRow,
	link: &VerilyAppLinkRow,
) -> rpc::Result<bool> {
	let key = pull_key(check, link);
	Ok(JobRow::query()
		.filter(|job| {
			job.key.eq(key) & job.state.ne(JobState::Failed) & job.state.ne(JobState::Cancelled)
		})
		.exists(db)
		.await?)
}

async fn latest_check(
	db: &impl Read,
	app: &VerilyAppRow,
	attempt: &Attempt,
	rule: &ActionRequirementView,
) -> rpc::Result<Option<VerilyAppPullCheckRow>> {
	Ok(VerilyAppPullCheckRow::query()
		.filter(|r| {
			r.attempt_id.eq(attempt.id)
				& r.app_id.eq(app.id)
				& r.requirement_id.eq(rule.id.to_string())
		})
		.order_by(|r| r.created_at.desc())
		.order_by(|r| r.id.desc())
		.first(db)
		.await?)
}

/// The name of the App that they asked about this attempt, while its answer still
/// counts. That's also once the attempt takes no new proof, but not once the App's
/// time is up and only the sweep has yet to say so.
pub(super) async fn asked_app(db: &impl Read, attempt: &Attempt) -> rpc::Result<Option<String>> {
	let pending = VerilyAppPullCheckRow::query()
		.filter(|row| row.attempt_id.eq(attempt.id) & row.status.eq("pending"))
		.filter(|row| row.created_at.gt(Utc::now() - PULL_LIFETIME))
		.order_by(|row| row.created_at.desc())
		.order_by(|row| row.id.desc())
		.first(db)
		.await?;
	let Some(check) = pending else {
		return Ok(None);
	};
	match pull_target(db, &check).await {
		Ok((_, app, _)) => Ok(Some(app.name)),
		Err(error) if error.status() >= 500 || error.is_contended() => Err(error),
		Err(_) => Ok(None),
	}
}

/// Phone proof returns None. For app proof the name is public, but an
/// unlinked participant gets no status until they connect their account.
///
/// Once the attempt takes no new proof, all there is to say is that the App they
/// asked in time can still answer.
pub async fn app_proof_status(
	cx: &rpc::QueryCx,
	attempt_id: String,
	requirement_id: String,
) -> rpc::Result<Option<(String, AppProofPhase)>> {
	let participant = me(cx.context())?;
	let attempt = owned_attempt(cx.db(), participant, &attempt_id).await?;
	let action = ActionRow::get(cx.db(), attempt.action_id).await?;
	let rules = requirements(&action)?;
	let id = parse_id(&requirement_id)?;
	let rule = rules
		.iter()
		.find(|rule| rule.id == id)
		.ok_or_else(unavailable)?;
	if rule.kind != ActionRequirementKind::ExternalApp {
		return Ok(None);
	}
	let app = confirming_app(cx.db(), &action, &rules).await?;
	let status = status_of(&attempt.status);
	let over =
		status == AttemptStatus::CollectingEvidence && !is_running(&action, &attempt, Utc::now());
	// Account eligibility needs an elevated read only after checking ownership.
	let system = cx
		.db()
		.connection()
		.system("check linked participant and partner eligibility");
	let link = match eligible_link(&system, &app, &attempt).await {
		// Somebody's account can't be used now, so the App can't answer either.
		Err(error) if over && error.status() < 500 && !error.is_contended() => None,
		link => link?,
	};
	let Some(link) = link else {
		if over {
			return Err(unavailable());
		}
		return Ok(Some((app.name, AppProofPhase::LinkFirst)));
	};
	let phase = if status != AttemptStatus::CollectingEvidence {
		if status == AttemptStatus::Rejected
			&& let Some(evidence) = super::attempts::evidence_for(cx.db(), &attempt, rule).await?
			&& super::attempts::decision_history(evidence.id)
				.first(cx.db())
				.await?
				.is_some_and(|d| d.reason_code == "app_verification_expired")
		{
			AppProofPhase::Expired
		} else {
			AppProofPhase::Outcome(status)
		}
	} else if rule.app_verification_mode == Some(AppVerificationMode::Pull) {
		match latest_check(cx.db(), &app, &attempt, rule).await? {
			None => AppProofPhase::Ready,
			Some(row) if row.status == "pending" && current_job(&system, &row, &link).await? => {
				AppProofPhase::Checking
			}
			Some(row) if matches!(row.status.as_str(), "pending" | "failed") => {
				AppProofPhase::Retry
			}
			_ => return Err(unavailable()),
		}
	} else {
		AppProofPhase::AwaitPush
	};
	if over && phase != AppProofPhase::Checking {
		return Err(unavailable());
	}
	Ok(Some((app.name, phase)))
}

/// The code a person gives the App, so that it knows whom to confirm. It is
/// their subject for this App, the same one the App gets when it links accounts
/// by itself. The link is made the first time they ask for it.
pub async fn app_link_code(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
) -> rpc::Result<String> {
	let participant = me(cx.context())?;
	let attempt = owned_attempt(cx.tx(), participant, &attempt_id).await?;
	let action = ActionRow::get(cx.tx(), attempt.action_id).await?;
	let rules = requirements(&action)?;
	let rule = requirement(&rules)?;
	if rule.id != parse_id(&requirement_id)?
		|| status_of(&attempt.status) != AttemptStatus::CollectingEvidence
		|| !is_running(&action, &attempt, Utc::now())
	{
		return Err(unavailable());
	}
	let app = confirming_app(cx.tx(), &action, &rules).await?;
	let system = cx
		.tx()
		.system("check the accounts behind a person's link code")?;
	check_parties(&system, &app, &attempt).await?;
	let mut links = VerilyAppLinkRow::query()
		.filter(|l| l.app_id.eq(app.id) & l.account_id.eq(participant))
		.limit(2)
		.all(cx.tx())
		.await?;
	if links.len() > 1 {
		// Nobody can tell which of the App's users this person is.
		return Err(unavailable());
	}
	let subject = pairwise_subject(cx.tx(), app.id, participant).await?;
	match links.pop() {
		Some(link) if link.subject.is_some() => {}
		Some(mut link) => {
			link.subject = Some(subject.clone());
			link.save(cx.tx()).await?;
		}
		None => {
			NewVerilyAppLinkRow {
				app_id: app.id,
				account_id: participant,
				external_user_id: subject.clone(),
				subject: Some(subject.clone()),
			}
			.insert(cx.tx())
			.await?;
		}
	}
	Ok(subject)
}

/// The serializable mutation deduplicates the check and enqueues its first
/// call atomically. No participant-supplied address or verdict crosses here.
///
/// A check is only stored while the attempt takes new proof. So a stored one
/// means that they asked in time, and nothing that reads it asks that again.
pub async fn request_app_verification(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	reference: Option<String>,
) -> rpc::Result<()> {
	let participant = me(cx.context())?;
	let attempt = owned_attempt(cx.tx(), participant, &attempt_id).await?;
	let action = ActionRow::get(cx.tx(), attempt.action_id).await?;
	let rules = requirements(&action)?;
	let rule = requirement(&rules)?;
	let app = confirming_app(cx.tx(), &action, &rules).await?;
	let system = cx
		.tx()
		.system("check eligibility for the participant's app proof")?;
	if !is_running(&action, &attempt, Utc::now()) {
		return Err(unavailable());
	}
	check_pull(&system, &attempt, rule, &requirement_id).await?;
	let link = eligible_link(&system, &app, &attempt)
		.await?
		.ok_or_else(unavailable)?;
	let note = reference.as_deref().unwrap_or_default();
	if !verily_api::valid_pull_reference(note) {
		return Err(rpc::Error::invalid("invalidReference"));
	}
	if let Some(mut row) = latest_check(cx.tx(), &app, &attempt, rule).await? {
		match row.status.as_str() {
			"pending" if current_job(&system, &row, &link).await? => return Ok(()),
			"pending" => {
				// A replacement link cannot inherit the original request.
				"failed".clone_into(&mut row.status);
				if crate::jobs::never_asked(&row) {
					row.failure = Some("withheld".to_owned());
				}
				row.save(cx.tx()).await?;
			}
			"failed" => {}
			_ => return Err(unavailable()),
		}
	}
	// Limit across actions, including old attempts and replacement links.
	let over_limit = Statement::new(
		"SELECT c.id FROM verily_app_pull_checks c JOIN attempts a ON a.id = c.attempt_id
			WHERE a.participant_id = $1 AND c.app_id = $2 AND c.created_at >= $3
			LIMIT 1 OFFSET 19",
		vec![
			Value::Uuid(participant.uuid()),
			Value::Uuid(app.id.uuid()),
			Value::Timestamp(Utc::now() - Duration::hours(1)),
		],
	)
	.reads::<Attempt>()
	.reads::<VerilyAppPullCheckRow>()
	.fetch(&system)
	.await?;
	if !over_limit.is_empty() {
		return Err(rpc::Error::conflict("rateLimited"));
	}
	let row = NewVerilyAppPullCheckRow {
		app_id: app.id,
		attempt_id: attempt.id,
		requirement_id: rule.id.to_string(),
		status: "pending".to_owned(),
		attempts: 0,
		calls: 0,
		last_status_code: None,
		failure: None,
		answer: None,
	}
	.insert(cx.tx())
	.await?;
	cx.enqueue(crate::jobs::AskPartner {
		check_id: row.id,
		reference: (!note.trim().is_empty()).then(|| note.trim().to_owned()),
	})
	.key(pull_key(&row, &link))
	.await?;
	Ok(())
}

pub(crate) struct ConfirmationReceipt {
	pub status: String,
	pub duplicate: bool,
}

/// The answer one authenticated delivery gets.
pub(crate) enum ConfirmationOutcome {
	Accepted(ConfirmationReceipt),
	Rejected(receipt::StoredRejection),
}

/// A decided delivery, before the caller commits it.
enum Delivery {
	Confirmed(ConfirmationReceipt),
	/// A business-rule rejection decided from committed state before any
	/// write. `durable` is true when nothing is recorded for this event id
	/// yet, so the rejection becomes the App's answer for it.
	Rejected {
		rejection: Rejection,
		durable: bool,
	},
}

struct ConfirmationTarget {
	action: ActionRow,
	link: VerilyAppLinkRow,
	rule: ActionRequirementView,
	attempt: Attempt,
}

/// A late event may still count for the period it happened in, but only for two
/// hours after that period ended, so one burst of delayed deliveries cannot
/// credit several consecutive periods. The answer to a pull check has
/// [`PULL_LIFETIME`] instead.
const LATE_PERIOD_GRACE: Duration = Duration::hours(2);

/// The instant the period holding `instant` ends: the next local midnight for a
/// daily action, 23 or 25 hours away across a daylight-saving change. `once`
/// has a single period that never ends.
fn period_end(recurrence: &str, time_zone: &str, instant: DateTime<Utc>) -> Option<DateTime<Utc>> {
	let Ok(ActionRecurrence::Daily) = serde_json::from_value::<ActionRecurrence>(
		serde_json::Value::String(recurrence.to_owned()),
	) else {
		return None;
	};
	let zone = time_zone.parse::<chrono_tz::Tz>().ok()?;
	let midnight = instant
		.with_timezone(&zone)
		.date_naive()
		.succ_opt()?
		.and_hms_opt(0, 0, 0)?;
	// Take the offset in force a second before the boundary. A zone whose clock
	// skips or repeats local midnight then still ends its day at the transition.
	let offset = zone
		.offset_from_local_datetime(&(midnight - Duration::seconds(1)))
		.earliest()?
		.fix();
	offset
		.from_local_datetime(&midnight)
		.single()
		.map(|end| end.with_timezone(&Utc))
}

/// Whether `now` may still credit the period `occurred` fell in. The current
/// period always counts; a period that ended is creditable only inside
/// [`LATE_PERIOD_GRACE`], and a future one never is.
fn period_creditable(action: &ActionRow, occurred: DateTime<Utc>, now: DateTime<Utc>) -> bool {
	if period_key(action, occurred) == period_key(action, now) {
		return true;
	}
	period_end(&action.recurrence, &action.time_zone, occurred)
		.is_some_and(|end| end <= now && now <= end + LATE_PERIOD_GRACE)
}

/// The target an event resolves to, or the business rejection the App hears.
///
/// A rejection is the inner `Err` so it can be recorded; an `rpc::Error` stays
/// an outer `Err` and rolls the delivery back.
type TargetDecision = Result<ConfirmationTarget, Rejection>;

/// The business rules that turn an event into a target, or into the rejection
/// the App hears. Resolving a target only reads. The checks that depend on
/// state a later request changes — and are therefore worth recording — answer
/// with a [`Rejection`].
///
/// An event that names its attempt answers a pull check. It can come as late as
/// that check waits, and `record_confirmation` looks whether it still does.
async fn confirmation_target(
	tx: &Tx,
	app: &VerilyAppRow,
	body: &ConfirmationBody,
	now: chrono::DateTime<Utc>,
	replay: bool,
) -> rpc::Result<TargetDecision> {
	let occurred = body.occurred_at;
	let too_old = body.attempt.is_none() && occurred < now - Duration::hours(24);
	if !replay && (too_old || occurred > now + Duration::minutes(5)) {
		return Ok(Err(Rejection::EventAge));
	}
	// The database enforces unique (creator, key) and unique subject.
	// An external user id, even one spelled like a subject, is never a match.
	let Some(action) = ActionRow::query()
		.filter(|a| a.creator_id.eq(app.owner_id.uuid()) & a.action_key.eq(body.action.clone()))
		.first(tx)
		.await?
	else {
		return Ok(Err(Rejection::UnknownAction));
	};
	// period_key has a display fallback to UTC. A malformed schedule
	// cannot authorize a completion in a guessed period.
	match action.recurrence.as_str() {
		"once" => {}
		"daily" if action.time_zone.parse::<chrono_tz::Tz>().is_ok() => {}
		_ => return Ok(Err(Rejection::UnknownAction)),
	}
	let Some(link) = VerilyAppLinkRow::query()
		.filter(|l| l.app_id.eq(app.id) & l.subject.eq(Some(body.subject.clone())))
		.first(tx)
		.await?
	else {
		return Ok(Err(Rejection::UnknownSubject));
	};
	let rule = bound_rule(&action, app)?;
	let pull = rule.app_verification_mode == Some(AppVerificationMode::Pull);
	if pull && body.attempt.is_none() {
		return Ok(Err(Rejection::PullRequiresAttempt));
	}
	let period = period_key(&action, occurred);
	if !replay && body.attempt.is_none() && !period_creditable(&action, occurred, now) {
		return Ok(Err(Rejection::EventPeriod));
	}
	let attempt = Attempt::query()
		.filter(|a| {
			let which = match body.attempt {
				Some(id) => a.id.eq(Id::from_uuid(id)),
				None => a.period_key.eq(period.clone()),
			};
			a.action_id.eq(action.id) & a.participant_id.eq(link.account_id) & which
		})
		.first(tx)
		.await?;
	let Some(attempt) = attempt else {
		return Ok(Err(Rejection::UnknownAttempt));
	};
	eligible_link(tx, app, &attempt)
		.await?
		.filter(|eligible| eligible.id == link.id)
		.ok_or_else(unavailable)?;
	if !replay {
		if !pull
			&& (body.attempt.is_some()
				|| rule.app_verification_mode != Some(AppVerificationMode::Push))
		{
			return Ok(Err(Rejection::NoOpenPullCheck));
		}
		if attempt.period_key != period {
			return Ok(Err(Rejection::EventPeriod));
		}
		// Whether it's paused or full by now says nothing about when they asked.
		let was_open = if pull {
			within_dates(&action, occurred)
		} else {
			is_open(&action, occurred)
		};
		if occurred < attempt.started_at
			|| occurred < link.created_at
			|| action
				.published_at
				.is_none_or(|published| occurred < published)
			|| !was_open
		{
			return Ok(Err(Rejection::EventWindow));
		}
	}
	Ok(Ok(ConfirmationTarget {
		action,
		link,
		rule,
		attempt,
	}))
}

/// Called inside the serializable transaction that authenticated the key.
///
/// An event id is answered once. A rejection decided from committed state is
/// recorded as a receipt in the same transaction and replayed for every retry
/// carrying the same normalized fields, so a decision cannot change because
/// time passed or a later request moved the state it looked at. A retry whose
/// fields differ is a conflict. Only these decisions commit; every other
/// failure rolls back and leaves the event id unused.
pub(crate) async fn confirm(
	tx: &Tx,
	backend: &Backend,
	app: &VerilyAppRow,
	body: &ConfirmationBody,
) -> rpc::Result<ConfirmationOutcome> {
	let now = Utc::now();
	let payload = receipt::payload_digest(body);
	if let Some(stored) = receipt::find(tx, app, &body.event_id).await? {
		let rejection = stored.rejection()?;
		return if stored.payload_digest == payload {
			Ok(ConfirmationOutcome::Rejected(
				receipt::StoredRejection::replayed(rejection),
			))
		} else {
			Err(rpc::Error::conflict("confirmationConflict"))
		};
	}
	match confirm_delivery(tx, backend, app, body, now, &payload).await? {
		Delivery::Confirmed(receipt) => Ok(ConfirmationOutcome::Accepted(receipt)),
		Delivery::Rejected { rejection, durable } => {
			if durable {
				receipt::record(tx, app, &body.event_id, &payload, rejection).await?;
			}
			Ok(ConfirmationOutcome::Rejected(
				receipt::StoredRejection::recorded(rejection),
			))
		}
	}
}

/// The receipt key is app-wide. An exact retry must also match the evidence
/// pinned to this link and attempt, never a later period or a replacement link.
async fn confirm_delivery(
	tx: &Tx,
	backend: &Backend,
	app: &VerilyAppRow,
	body: &ConfirmationBody,
	now: chrono::DateTime<Utc>,
	payload: &str,
) -> rpc::Result<Delivery> {
	let previous = VerilyAppConfirmationRow::query()
		.filter(|r| r.app_id.eq(app.id) & r.idempotency_key.eq(body.event_id.clone()))
		.limit(2)
		.all(tx)
		.await?;
	// An event id is bound to the fields that first carried it, whichever
	// outcome it got. A different payload can never reach the confirmation
	// path under the same id. A row without a digest is told apart below, by
	// the proof it left.
	if previous
		.iter()
		.filter_map(|row| row.payload_digest.as_deref())
		.any(|stored| stored != payload)
	{
		return Err(rpc::Error::conflict("confirmationConflict"));
	}
	let ConfirmationTarget {
		action,
		link,
		rule,
		attempt,
	} = match confirmation_target(tx, app, body, now, !previous.is_empty()).await? {
		Ok(target) => target,
		Err(rejection) => {
			return Ok(Delivery::Rejected {
				rejection,
				durable: previous.is_empty(),
			});
		}
	};
	let evidence = |id: Id<VerilyAppConfirmationRow>| {
		body.evidence_digest(&format!(
			"verily:confirmation:{id}:{}:{}:{}",
			link.id, attempt.id, rule.id
		))
	};
	if !previous.is_empty() {
		if let [row] = previous.as_slice()
			&& row.action_id == action.id
			&& row.external_user_id == link.external_user_id
			&& row.verified
			&& Evidence::query()
				.filter(|e| {
					e.attempt_id.eq(attempt.id)
						& e.requirement_key.eq(rule.id.to_string())
						& e.sha256_digest.eq(Some(evidence(row.id)))
				})
				.exists(tx)
				.await?
		{
			return Ok(Delivery::Confirmed(ConfirmationReceipt {
				status: attempt.status,
				duplicate: true,
			}));
		}
		return Err(rpc::Error::conflict("confirmationConflict"));
	}
	let pull = rule.app_verification_mode == Some(AppVerificationMode::Pull);
	if attempt.status != "collecting_evidence" || (!pull && !is_open(&action, now)) {
		return Ok(Delivery::Rejected {
			rejection: Rejection::AttemptClosed,
			durable: true,
		});
	}
	if !pull {
		super::moderation::check_safety(tx, &attempt).await?;
	}
	record_confirmation(
		tx,
		backend,
		FreshConfirmation {
			body,
			app,
			action,
			link,
			rule,
			attempt,
			payload,
		},
	)
	.await
}

/// A first-time confirmation that passed every check: the state it needs to
/// write.
struct FreshConfirmation<'a> {
	body: &'a ConfirmationBody,
	app: &'a VerilyAppRow,
	action: ActionRow,
	link: VerilyAppLinkRow,
	rule: ActionRequirementView,
	attempt: Attempt,
	payload: &'a str,
}

/// Answers the pull check the event names, appends the receipt, records the
/// decision, and settles it, all in the caller's transaction.
async fn record_confirmation(
	tx: &Tx,
	backend: &Backend,
	fresh: FreshConfirmation<'_>,
) -> rpc::Result<Delivery> {
	let FreshConfirmation {
		body,
		app,
		action,
		link,
		rule,
		mut attempt,
		payload,
	} = fresh;
	if rule.app_verification_mode == Some(AppVerificationMode::Pull) {
		// Only a partner that returned pending can follow up for this attempt.
		let check = latest_check(tx, app, &attempt, &rule)
			.await?
			.filter(|check| {
				check.status == "pending"
					&& check.attempts > 0
					&& check.created_at + PULL_LIFETIME > Utc::now()
			});
		let Some(mut check) = check else {
			return Ok(Delivery::Rejected {
				rejection: Rejection::NoOpenPullCheck,
				durable: true,
			});
		};
		pull_target(tx, &check).await?;
		"verified".clone_into(&mut check.status);
		check.save(tx).await?;
	}
	super::lock_attempt_and_action(tx, &attempt).await?;
	let row = NewVerilyAppConfirmationRow {
		app_id: app.id,
		action_id: action.id,
		external_user_id: link.external_user_id,
		idempotency_key: body.event_id.clone(),
		verified: true,
		payload_digest: Some(payload.to_owned()),
	}
	.insert(tx)
	.await?;
	let hash = body.evidence_digest(&format!(
		"verily:confirmation:{}:{}:{}:{}",
		row.id, link.id, attempt.id, rule.id
	));
	decide(
		tx,
		backend,
		&mut attempt,
		&rule.id.to_string(),
		AppDecision::Accepted,
		Some(hash),
	)
	.await?;
	Ok(Delivery::Confirmed(ConfirmationReceipt {
		status: attempt.status,
		duplicate: false,
	}))
}

#[derive(Clone, Copy)]
pub(crate) enum AppDecision {
	Accepted,
	Rejected,
	Expired,
}

/// Evidence, decision, settlement and the partner receipt or job update
/// commit together. A duplicate must never append another decision.
pub(crate) async fn decide(
	tx: &Tx,
	backend: &Backend,
	attempt: &mut Attempt,
	requirement_key: &str,
	outcome: AppDecision,
	confirmation_digest: Option<String>,
) -> rpc::Result<()> {
	let verifier = if confirmation_digest.is_some() {
		"verily-app"
	} else {
		"verily-app-pull"
	};
	let answered = match outcome {
		AppDecision::Accepted => Some(ProofMeasurement::App { confirmed: true }),
		AppDecision::Rejected => Some(ProofMeasurement::App { confirmed: false }),
		AppDecision::Expired => None,
	};
	let evidence = NewEvidence {
		attempt_id: attempt.id,
		requirement_key: requirement_key.to_owned(),
		kind: "external_app".to_owned(),
		storage_path: None,
		storage_version_id: None,
		mime_type: None,
		sha256_digest: confirmation_digest,
		byte_length: None,
		provenance_level: "basic".to_owned(),
		capture_manifest: None,
		capture_signature: None,
		capture_public_key: None,
		capture_key_id: None,
		capture_key_storage: None,
		measurement: answered.as_ref().and_then(measurement::to_stored),
		captured_at: Utc::now(),
	}
	.insert(tx)
	.await?;
	let (decision, reason, summary) = match outcome {
		AppDecision::Accepted => (
			EvidenceDecisionStatus::Accepted,
			"partner_verified",
			"Confirmed by partner app.",
		),
		AppDecision::Rejected => (
			EvidenceDecisionStatus::Rejected,
			"partner_rejected",
			"Rejected by partner app.",
		),
		AppDecision::Expired => (
			EvidenceDecisionStatus::Rejected,
			"app_verification_expired",
			"Partner app did not answer in time.",
		),
	};
	record_decision(tx, evidence.id, decision, verifier, reason, None, summary).await?;
	settle(tx, backend, attempt).await?;
	Ok(())
}

/// Validate a queued pull before disclosing a link and again after the
/// network round trip. A stale check must never answer a push requirement.
///
/// Whether the action is still open, or the attempt's period still runs, doesn't
/// matter here. Both held when they asked, or there would be no check.
pub(crate) async fn pull_target(
	db: &impl Read,
	row: &VerilyAppPullCheckRow,
) -> rpc::Result<(Attempt, VerilyAppRow, VerilyAppLinkRow)> {
	let app = VerilyAppRow::get(db, row.app_id).await?;
	let attempt = Attempt::get(db, row.attempt_id).await?;
	let action = ActionRow::get(db, attempt.action_id).await?;
	let rule = bound_rule(&action, &app)?;
	if !can_pull(&app) || !in_use(db, &app).await? || row.status != "pending" {
		return Err(unavailable());
	}
	check_pull(db, &attempt, &rule, &row.requirement_id).await?;
	let link = eligible_link(db, &app, &attempt)
		.await?
		.filter(|link| link.created_at <= row.created_at)
		.ok_or_else(unavailable)?;
	if !current_job(db, row, &link).await? {
		return Err(unavailable());
	}
	Ok((attempt, app, link))
}

async fn check_pull(
	db: &impl Read,
	attempt: &Attempt,
	rule: &ActionRequirementView,
	requirement_id: &str,
) -> rpc::Result<()> {
	if rule.id.to_string() != requirement_id
		|| rule.app_verification_mode != Some(AppVerificationMode::Pull)
		|| attempt.status != "collecting_evidence"
	{
		return Err(unavailable());
	}
	super::moderation::check_safety(db, attempt).await
}

#[cfg(test)]
mod tests {
	use super::period_end;

	fn utc(value: &str) -> chrono::DateTime<chrono::Utc> {
		chrono::DateTime::parse_from_rfc3339(value)
			.unwrap()
			.to_utc()
	}

	#[test]
	fn a_daily_period_ends_at_the_next_local_midnight() {
		assert_eq!(
			period_end("daily", "UTC", utc("2026-10-12T23:59:00Z")),
			Some(utc("2026-10-13T00:00:00Z"))
		);
		assert_eq!(
			period_end("daily", "Asia/Tokyo", utc("2026-10-12T12:00:00Z")),
			Some(utc("2026-10-12T15:00:00Z"))
		);
	}

	#[test]
	fn a_daily_period_follows_a_twenty_three_or_twenty_five_hour_day() {
		// Europe/London: 29 March 2026 has 23 hours, 25 October 2026 has 25.
		assert_eq!(
			period_end("daily", "Europe/London", utc("2026-03-29T00:30:00Z")),
			Some(utc("2026-03-29T23:00:00Z"))
		);
		assert_eq!(
			period_end("daily", "Europe/London", utc("2026-10-24T23:30:00Z")),
			Some(utc("2026-10-26T00:00:00Z"))
		);
	}

	#[test]
	fn only_a_daily_action_has_a_period_end() {
		assert_eq!(period_end("once", "UTC", utc("2026-01-01T00:00:00Z")), None);
		assert_eq!(
			period_end("daily", "Mars/Olympus_Mons", utc("2026-01-01T00:00:00Z")),
			None
		);
	}
}
