//! Signed events for a partner App's webhook.
//!
//! An event is written in the transaction that settles what it reports, so it
//! exists exactly when that commits. [`send_events`] then hands each new one to
//! [`deliver_event`], which calls the App until it answers. A test that the App's
//! owner asks for goes the same way, at once and only once. See
//! `docs/platform.md` for what an App receives.

use chrono::Duration;
use chrono::SecondsFormat;
use chrono::Utc;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Timestamp;
use leptoskit_rpc as rpc;
use serde_json::Value;
use serde_json::json;
use uuid::Uuid;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPayoutRow;
use verily_rewards::schema::RewardPoolRow;
use verily_shared::ActionRequirementKind;
use verily_shared::RewardPayoutStatus;

use crate::jobs::creator_link;
use crate::partner_http::WebhookEvent;
use crate::partner_http::post_signed;
use crate::partner_http::webhook_event_id;
use crate::schema::Attempt;
use crate::schema::NewVerilyAppWebhookDeliveryRow;
use crate::schema::VerificationRequestRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppRow;
use crate::schema::VerilyAppWebhookDeliveryRow;
use crate::serve::BackendHandle;
use crate::serve::keys_work;
use crate::serve::name;
use crate::serve::requirements;
use crate::webhook::WebhookKeys;
use crate::webhook::WebhookMaster;

pub(crate) const ATTEMPT_VERIFIED: &str = "attempt.verified";
pub(crate) const ATTEMPT_REJECTED: &str = "attempt.rejected";
pub(crate) const PAYOUT_RELEASED: &str = "payout.released";
pub(crate) const REQUEST_COMPLETED: &str = "verification_request.completed";
/// Reports nothing. An App's owner asks for one to see whether their server
/// gets its calls.
pub(crate) const WEBHOOK_TEST: &str = "webhook.test";

/// The queue events are delivered on, apart from Verily's own work, so an App
/// that hangs holds up only other Apps.
pub(crate) const QUEUE: &str = "webhooks";

/// Calls to Apps under way at once. Every queue shares one pool of workers, so
/// this stays well below [`crate::jobs::WORKERS`].
pub(crate) const CONCURRENCY: usize = 8;

/// Below every other job. A worker looks for its next job among the few that
/// come first, so a long line of events must stand behind the rest, or free
/// workers would see only events they may not start yet.
pub(crate) const PRIORITY: i32 = -2;

/// Calls an event gets before Verily gives up. The waits between them double
/// from 30 seconds to two hours, about eight hours in all.
const MAX_CALLS: i64 = 12;

/// Every call is over well before this. An event still pending then lost its
/// job, for example to a worker that died during the last call.
const ABANDONED_AFTER: Duration = Duration::hours(24);

/// How events and receipts write a time: UTC, to the whole second.
pub(crate) fn timestamp(at: Timestamp) -> String {
	at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Queues one event, if the App can receive it. `fact` names what happened,
/// so recording the same fact twice queues one event.
pub(crate) async fn record(
	connection: &impl Connection,
	app: &VerilyAppRow,
	kind: &str,
	fact: &str,
	data: &Value,
) -> Result<(), DbError> {
	if !app.active || app.webhook_url.is_none() || app.webhook_identity().is_none() {
		return Ok(());
	}
	let dedupe_key = Some(format!("{kind}:{fact}"));
	let queued = VerilyAppWebhookDeliveryRow::query()
		.filter(|row| row.app_id.eq(app.id) & row.dedupe_key.eq(dedupe_key.clone()))
		.exists(connection)
		.await?;
	if !queued {
		insert(connection, app, kind, dedupe_key, data).await?;
	}
	Ok(())
}

/// Queues a `webhook.test` event, which reports nothing about anyone.
pub(crate) async fn record_test(
	connection: &impl Connection,
	app: &VerilyAppRow,
) -> Result<Id<VerilyAppWebhookDeliveryRow>, DbError> {
	insert(connection, app, WEBHOOK_TEST, None, &json!({})).await
}

async fn insert(
	connection: &impl Connection,
	app: &VerilyAppRow,
	kind: &str,
	dedupe_key: Option<String>,
	data: &Value,
) -> Result<Id<VerilyAppWebhookDeliveryRow>, DbError> {
	let row = NewVerilyAppWebhookDeliveryRow {
		app_id: app.id,
		event_type: kind.to_owned(),
		dedupe_key,
		payload_json: data.to_string(),
		status: "pending".to_owned(),
		attempts: 0,
		last_status_code: None,
		failure: None,
	}
	.insert(connection)
	.await?;
	Ok(row.id)
}

/// What an App calls this person. Links made before pairwise subjects carry
/// only the id the App chose for them.
pub(crate) fn subject(link: &VerilyAppLinkRow) -> &str {
	link.subject.as_deref().unwrap_or(&link.external_user_id)
}

/// The Apps that hear what happened to an attempt at `at`: the creator's, if
/// the participant had linked their account to it by then. Creating the action
/// alone is not permission, and a link says nothing about what came before it.
/// An action one App confirms is only that App's to hear about.
async fn audience(
	connection: &impl Read,
	action: &ActionRow,
	attempt: &Attempt,
	at: Timestamp,
) -> rpc::Result<Vec<(VerilyAppRow, VerilyAppLinkRow)>> {
	let confirming = requirements(action)?
		.into_iter()
		.find(|rule| rule.kind == ActionRequirementKind::ExternalApp);
	let apps = VerilyAppRow::query()
		.filter(|app| {
			app.owner_id.eq(Id::from_uuid(action.creator_id))
				& app.active.eq(true)
				& app.webhook_url.is_not_null()
		})
		.all(connection)
		.await?;
	let mut audience = Vec::new();
	for app in apps {
		if confirming
			.as_ref()
			.is_some_and(|rule| rule.app_id != Some(app.id.uuid()))
		{
			continue;
		}
		if let Some(link) = creator_link(connection, &app, attempt).await?
			&& link.created_at <= at
		{
			audience.push((app, link));
		}
	}
	Ok(audience)
}

/// Queues `attempt.verified` or `attempt.rejected`.
pub(crate) async fn attempt_settled(
	connection: &impl Connection,
	action: &ActionRow,
	attempt: &Attempt,
) -> rpc::Result<()> {
	let kind = if attempt.status == "verified" {
		ATTEMPT_VERIFIED
	} else {
		ATTEMPT_REJECTED
	};
	for (app, link) in audience(connection, action, attempt, Utc::now()).await? {
		let mut data = json!({
			"attempt": attempt.id.to_string(),
			"action": action.action_key,
			"revision": action.revision,
			"subject": subject(&link),
			"period": attempt.period_key,
			"status": attempt.status,
			"settledAt": timestamp(attempt.verified_at.unwrap_or_else(Utc::now)),
		});
		if kind == ATTEMPT_REJECTED {
			data["reason"] = attempt.rejection_code.clone().into();
		}
		record(connection, &app, kind, &attempt.id.to_string(), &data).await?;
	}
	Ok(())
}

/// Queues `payout.released` for payouts that reached their winner since the
/// last pass. Several paths release a payout, so the payout itself says
/// whether it was reported.
///
/// The event never names the wallet or the release signature. Either one
/// would tie the person's subject to their account on the chain.
///
/// # Errors
///
/// Returns the database's failure to list them. A payout that fails on its own
/// is logged, and the next pass tries it again.
pub async fn report_released_payouts(db: &Db) -> rpc::Result<usize> {
	let system = db.system("report released payouts to partner apps");
	let released = RewardPayoutRow::query()
		.filter(|row| {
			row.status.eq(name(&RewardPayoutStatus::Released)) & row.reported_at.is_null()
		})
		.order_by(|row| row.updated_at.asc())
		.limit(200)
		.all(&system)
		.await?;
	let mut reported = 0;
	for payout in released {
		match report_released(&system, &payout).await {
			Ok(()) => reported += 1,
			// One payout that cannot be reported must not hold up the rest.
			Err(error) => tracing::warn!(%error, payout_id = %payout.id, "payout not reported"),
		}
	}
	Ok(reported)
}

/// Marks the payout as reported in the transaction that queues its events, so
/// a pass that stops halfway neither loses one nor queues it twice.
async fn report_released(db: &Db, payout: &RewardPayoutRow) -> rpc::Result<()> {
	let tx = db.begin_serializable().await?;
	let claimed = RewardPayoutRow::update()
		.filter(|row| row.id.eq(payout.id) & row.reported_at.is_null())
		.set(|row| row.reported_at, Some(Utc::now()))
		.run(&tx)
		.await?;
	// The attempt is gone once its participant's data is deleted.
	let attempt = Attempt::query()
		.filter(|row| row.id.eq(Id::from_uuid(payout.attempt_id)))
		.first(&tx)
		.await?;
	if claimed == 1
		&& let Some(attempt) = attempt
	{
		let action = ActionRow::get(&tx, attempt.action_id).await?;
		let pool = RewardPoolRow::get(&tx, payout.pool_id).await?;
		for (app, link) in audience(&tx, &action, &attempt, payout.updated_at).await? {
			let data = json!({
				"payout": payout.id.to_string(),
				"attempt": attempt.id.to_string(),
				"action": action.action_key,
				"subject": subject(&link),
				"amountAtoms": payout.amount.to_string(),
				"mint": pool.mint,
				"releasedAt": timestamp(payout.updated_at),
			});
			let fact = payout.id.to_string();
			record(&tx, &app, PAYOUT_RELEASED, &fact, &data).await?;
		}
	}
	Ok(tx.commit().await?)
}

/// Whether an appeal has changed the outcome that this event still reports. The
/// new outcome has an event of its own, and an App that was slow to answer must
/// not hear the old one last.
fn overturned(data: &Value, attempt: &Attempt) -> bool {
	matches!(
		(data["status"].as_str(), attempt.status.as_str()),
		(Some("rejected"), "verified") | (Some("verified"), "rejected")
	)
}

/// Whether the App may still hear about this, and it still holds. Permission
/// can end while an event waits: a person unlinks their account, an App is
/// revoked, or its owner's account is closed or disabled.
async fn authorized(
	db: &impl Read,
	app: &VerilyAppRow,
	row: &VerilyAppWebhookDeliveryRow,
	data: &Value,
) -> Result<bool, DbError> {
	if !keys_work(db, app).await? {
		return Ok(false);
	}
	if row.event_type == WEBHOOK_TEST {
		return Ok(true);
	}
	let id = |field: &str| data[field].as_str()?.parse::<Uuid>().ok();
	if row.event_type == REQUEST_COMPLETED {
		let Some(request) = id("request") else {
			return Ok(false);
		};
		// Answering the request was the consent, and it needs no account link.
		let Some(request) = VerificationRequestRow::query()
			.filter(|r| {
				r.id.eq(Id::from_uuid(request))
					& r.app_id.eq(app.id)
					& (r.status.eq("completed") | r.status.eq("declined") | r.status.eq("expired"))
			})
			.first(db)
			.await?
		else {
			return Ok(false);
		};
		let Some(attempt) = request.attempt_id else {
			return Ok(true);
		};
		let attempt = Attempt::query()
			.filter(|a| a.id.eq(attempt))
			.first(db)
			.await?;
		return Ok(!attempt.is_some_and(|attempt| overturned(data, &attempt)));
	}
	let Some(attempt) = id("attempt") else {
		return Ok(false);
	};
	let Some(attempt) = Attempt::query()
		.filter(|a| a.id.eq(Id::from_uuid(attempt)))
		.first(db)
		.await?
	else {
		return Ok(false);
	};
	if overturned(data, &attempt) {
		return Ok(false);
	}
	if !ActionRow::query()
		.filter(|a| a.id.eq(attempt.action_id) & a.creator_id.eq(app.owner_id.uuid()))
		.exists(db)
		.await?
	{
		return Ok(false);
	}
	// A link made after the event does not permit what an earlier one queued.
	Ok(creator_link(db, app, &attempt).await?.is_some_and(|link| {
		Some(subject(&link)) == data["subject"].as_str() && link.created_at <= row.created_at
	}))
}

/// What came of one call to an App.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
	/// The App answered with this status.
	Answered(u16),
	/// No answer, for a reason that the event's row keeps: the name did not
	/// resolve, the address is not public, or the call failed or timed out.
	Unanswered(&'static str),
	/// The App may no longer receive this event, so it was not called.
	Withheld,
}

impl Call {
	/// The event's status after `calls` of at most `most` calls.
	const fn status(self, calls: i64, most: i64) -> &'static str {
		match self {
			Self::Answered(200..=299) => "delivered",
			Self::Withheld => "failed",
			_ if calls >= most => "failed",
			_ => "pending",
		}
	}
}

/// The most calls an event gets. Someone waits for the outcome of a test and
/// can send another, so it's never called again.
fn most_calls(kind: &str) -> i64 {
	if kind == WEBHOOK_TEST { 1 } else { MAX_CALLS }
}

/// The reason an event keeps for a call's error code. The App's owner reads
/// it, so it says no more about Verily's own servers than that webhooks are
/// down. A name that leads nowhere and one that leads to a private address
/// share a reason, or an owner could look for names inside Verily's network.
pub(crate) fn failure(code: &str) -> &'static str {
	match code {
		"timeout" => "timeout",
		"connection_failed" => "connection_failed",
		"tls_failed" => "tls_failure",
		"dns_failed" | "private_host_forbidden" | "private_ip_forbidden" => "host_not_public",
		"fragment_forbidden" | "https_required" | "invalid_url" | "missing_host"
		| "port_forbidden" | "userinfo_forbidden" => "invalid_url",
		"webhook_secret_missing" => "no_secret",
		// Only the answer to a pull check is read, so no event gets this.
		"response_too_large" => "too_large",
		"http_client_failed" | "webhook_key_mismatch" => "unavailable",
		_ => "other",
	}
}

/// The body of an event. A retry sends the same bytes, because all of it
/// comes from the stored row.
fn body(row: &VerilyAppWebhookDeliveryRow, data: &Value) -> String {
	json!({
		"id": webhook_event_id(row.id.uuid()),
		"type": row.event_type,
		"createdAt": timestamp(row.created_at),
		"data": data,
	})
	.to_string()
}

/// Sends one signed event to an App's address, and says how it was answered.
pub(crate) trait Post:
	AsyncFn(&str, &WebhookKeys, WebhookEvent<'_>, &[u8]) -> Result<u16, &'static str>
{
}

impl<F> Post for F where
	F: AsyncFn(&str, &WebhookKeys, WebhookEvent<'_>, &[u8]) -> Result<u16, &'static str>
{
}

async fn call(
	db: &Db,
	master: &WebhookMaster,
	row: &VerilyAppWebhookDeliveryRow,
	calls: i64,
	post: &impl Post,
) -> rpc::Result<Call> {
	let Some(app) = VerilyAppRow::query()
		.filter(|app| app.id.eq(row.app_id))
		.first(db)
		.await?
	else {
		return Ok(Call::Withheld);
	};
	let Ok(data) = serde_json::from_str::<Value>(&row.payload_json) else {
		return Ok(Call::Withheld);
	};
	let Some(url) = app.webhook_url.as_deref() else {
		return Ok(Call::Withheld);
	};
	if !authorized(db, &app, row, &data).await? {
		return Ok(Call::Withheld);
	}
	let keys = match master.keys(&app) {
		Ok(keys) => keys,
		Err(code) => {
			// The code never includes key material.
			tracing::error!(app_id = %app.id, code, "Webhook signing unavailable");
			return Ok(Call::Unanswered(failure(code)));
		}
	};
	let event = WebhookEvent {
		kind: &row.event_type,
		id: Some(row.id.uuid()),
		attempt: Some(calls),
	};
	Ok(
		match post(url, &keys, event, body(row, &data).as_bytes()).await {
			Ok(status) => Call::Answered(status),
			Err(code) => {
				tracing::info!(app_id = %app.id, event_id = %row.id, code, "an App did not answer");
				Call::Unanswered(failure(code))
			}
		},
	)
}

/// Makes call number `calls` for an event, and records what came of it.
///
/// # Errors
///
/// Returns a temporary failure while the event has calls left, so the job
/// that runs this waits and tries again.
pub async fn call_app(
	db: &Db,
	backend: &BackendHandle,
	event_id: Id<VerilyAppWebhookDeliveryRow>,
	calls: i64,
) -> rpc::Result<()> {
	let post = async |url: &str, keys: &WebhookKeys, event: WebhookEvent<'_>, body: &[u8]| {
		let response = post_signed(url, keys, event, body).await?;
		Ok(response.status().as_u16())
	};
	deliver(db, backend, event_id, calls, &post).await
}

pub(crate) async fn deliver(
	db: &Db,
	backend: &BackendHandle,
	event_id: Id<VerilyAppWebhookDeliveryRow>,
	calls: i64,
	post: &impl Post,
) -> rpc::Result<()> {
	let db = &db.system("deliver a partner event");
	let Some(row) = VerilyAppWebhookDeliveryRow::query()
		.filter(|row| row.id.eq(event_id) & row.status.eq("pending"))
		.first(db)
		.await?
	else {
		return Ok(());
	};
	let most = most_calls(&row.event_type);
	let outcome = if calls > most {
		// The worker of the last call died before it could say how that went.
		Call::Unanswered("other")
	} else {
		call(db, &backend.0.webhook_master, &row, calls, post).await?
	};
	let status = outcome.status(calls, most);
	let (attempts, code, failure) = match outcome {
		Call::Answered(code) => (calls, Some(i64::from(code)), None),
		Call::Unanswered(why) => (calls.min(most), None, Some(why.to_owned())),
		Call::Withheld => (
			row.attempts,
			row.last_status_code,
			Some("withheld".to_owned()),
		),
	};
	VerilyAppWebhookDeliveryRow::update()
		.filter(|row| row.id.eq(event_id) & row.status.eq("pending"))
		.set(|row| row.attempts, attempts)
		.set(|row| row.last_status_code, code)
		.set(|row| row.failure, failure)
		.set(|row| row.status, status)
		.run(db)
		.await?;
	if status == "pending" {
		return Err(rpc::Error::retry("appUnreachable"));
	}
	Ok(())
}

/// Delivers one event. The queue leases it and spaces out its calls.
#[rpc::job(queue = "webhooks", retries = 11, backoff = exponential(30s, 2h))]
pub(crate) async fn deliver_event(
	cx: &rpc::JobCx,
	event_id: Id<VerilyAppWebhookDeliveryRow>,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	call_app(cx.db(), backend, event_id, i64::from(cx.attempt())).await
}

/// The key that keeps an event to one job, whoever queues it.
fn job_key(event_id: Id<VerilyAppWebhookDeliveryRow>) -> String {
	format!("partner-event:{event_id}")
}

/// Queues a test event together with its call, so it goes out as soon as this
/// commits.
pub(crate) async fn send_test(
	cx: &rpc::MutationCx,
	app: &VerilyAppRow,
) -> rpc::Result<Id<VerilyAppWebhookDeliveryRow>> {
	let event_id = record_test(cx.tx(), app).await?;
	cx.enqueue(DeliverEvent { event_id })
		.priority(PRIORITY)
		.key(job_key(event_id))
		.await?;
	Ok(event_id)
}

/// Starts delivery of every event queued since the last minute.
#[rpc::cron("* * * * *")]
#[rpc::job]
pub(crate) async fn send_events(cx: &rpc::JobCx) -> rpc::Result<()> {
	let reported = report_released_payouts(cx.db()).await;
	let db = &cx.db().system("send partner events");
	let queued = VerilyAppWebhookDeliveryRow::query()
		.filter(|row| row.status.eq("pending") & row.attempts.eq(0))
		.order_by(|row| row.created_at.asc())
		.limit(500)
		.all(db)
		.await?;
	for row in queued {
		// The key makes this a no-op for an event whose job is still waiting.
		cx.enqueue(DeliverEvent { event_id: row.id })
			.priority(PRIORITY)
			.key(job_key(row.id))
			.await?;
	}
	VerilyAppWebhookDeliveryRow::update()
		.filter(|row| row.status.eq("pending") & row.created_at.lt(Utc::now() - ABANDONED_AFTER))
		.set(|row| row.status, "failed")
		.run(db)
		.await?;
	reported.map(|_| ())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_a_2xx_answer_delivers_and_the_twelfth_call_is_the_last() {
		assert_eq!(Call::Answered(200).status(1, MAX_CALLS), "delivered");
		assert_eq!(
			Call::Answered(299).status(MAX_CALLS, MAX_CALLS),
			"delivered"
		);
		for call in [
			Call::Answered(199),
			Call::Answered(302),
			Call::Answered(500),
			Call::Unanswered("timeout"),
		] {
			assert_eq!(call.status(1, MAX_CALLS), "pending");
			assert_eq!(call.status(MAX_CALLS - 1, MAX_CALLS), "pending");
			assert_eq!(call.status(MAX_CALLS, MAX_CALLS), "failed");
		}
		assert_eq!(Call::Withheld.status(1, MAX_CALLS), "failed");
	}

	#[test]
	fn every_code_has_a_reason_that_says_nothing_about_verilys_own_servers() {
		for (reason, codes) in [
			("timeout", &["timeout"][..]),
			("connection_failed", &["connection_failed"]),
			("tls_failure", &["tls_failed"]),
			("too_large", &["response_too_large"]),
			(
				"host_not_public",
				&[
					"dns_failed",
					"private_host_forbidden",
					"private_ip_forbidden",
				],
			),
			(
				"invalid_url",
				&[
					"fragment_forbidden",
					"https_required",
					"invalid_url",
					"missing_host",
					"port_forbidden",
					"userinfo_forbidden",
				],
			),
			("no_secret", &["webhook_secret_missing"]),
			(
				"unavailable",
				&["http_client_failed", "webhook_key_mismatch"],
			),
			("other", &["delivery_failed", "a code of tomorrow"]),
		] {
			for code in codes {
				assert_eq!(failure(code), reason, "{code}");
			}
		}
	}

	#[test]
	fn every_call_sends_the_documented_envelope_with_the_same_bytes() {
		let at: Timestamp = "2026-10-12T08:31:40.123456Z".parse().unwrap();
		let mut row = VerilyAppWebhookDeliveryRow {
			id: Id::from_uuid(Uuid::from_u128(7)),
			app_id: Id::from_uuid(Uuid::from_u128(1)),
			event_type: ATTEMPT_VERIFIED.into(),
			dedupe_key: None,
			payload_json: String::new(),
			status: "pending".into(),
			attempts: 0,
			last_status_code: None,
			failure: None,
			created_at: at,
			updated_at: at,
		};
		let data = json!({"attempt": "a", "status": "verified"});
		let first = body(&row, &data);
		assert_eq!(
			serde_json::from_str::<Value>(&first).unwrap(),
			json!({
				"id": webhook_event_id(Uuid::from_u128(7)),
				"type": "attempt.verified",
				"createdAt": "2026-10-12T08:31:40Z",
				"data": {"attempt": "a", "status": "verified"},
			})
		);
		row.attempts = 3;
		row.last_status_code = Some(500);
		row.updated_at = Utc::now();
		assert_eq!(body(&row, &data), first);
	}
}
