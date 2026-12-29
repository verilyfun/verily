//! What an App sends to confirm that someone did its action, the App-wide
//! budget that is charged for it, and the answers.

pub(crate) mod receipt;

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::http::{HeaderMap, StatusCode};
use leptoskit_axum::axum::response::{IntoResponse, Response};
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read as _;
use leptoskit_db::Statement;
use leptoskit_db::Table as _;
use leptoskit_db::Tx;
use leptoskit_db::Value as DbValue;
use leptoskit_rpc as rpc;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;
use verily_verification::binding::sha256_hex;

use super::refusal;
use super::refusal::Refusal;
use super::turns::Turns;
use crate::schema::VerilyAppRow;
use crate::serve::external::ConfirmationReceipt;
use receipt::StoredRejection;

/// Requests about confirmations and actions that one App may make in
/// [`RATE_WINDOW`], together, shared by every key it holds.
const RATE_LIMIT: i64 = 120;

/// The fixed window an App's budget is measured over.
const RATE_WINDOW: Duration = Duration::minutes(1);

/// How long a request waits for its App's row, and as long again if others were
/// waiting before it. That is less than [`BUDGET_WAIT`], so while somebody holds
/// the row, more than one request gets its turn to find it free.
const LOCK_WAIT: &str = "2s";

/// How long charging the budget may take in all, with the wait for a free
/// connection, before the App is told to try again. A route without a budget has
/// as long to check the key.
pub(super) const BUDGET_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What one authenticated request may do with its App's budget.
pub(super) enum Budget {
	/// A slot of this App was taken, so the request may proceed.
	Charged(Id<VerilyAppRow>),
	/// The App has used its window, and may try again in this many seconds.
	Limited(u32),
}

const EVENT_ID_RULE: &str =
	"must be 1 to 128 letters, digits, dots, underscores, colons or hyphens";
pub(super) const ACTION_KEY_RULE: &str = "must be 3 to 64 lowercase letters, digits, or hyphens, and start and end with a letter or digit";
const SUBJECT_RULE: &str = "must be vls_ and 22 letters, digits, underscores or hyphens";
pub(super) const TIME_RULE: &str = "must be an RFC 3339 date-time with an offset and at most six digits after the second, such as 2026-10-21T09:00:00Z";
const ATTEMPT_RULE: &str = "must be an attempt's id in lowercase, or be left out";

/// Something that happened in the App: this person did this action then.
pub(crate) struct ConfirmationBody {
	pub event_id: String,
	pub action: String,
	pub subject: String,
	pub occurred_at: DateTime<Utc>,
	pub attempt: Option<Uuid>,
}

/// The fields of `POST /api/v1/confirmations`, as they came.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfirmationFields {
	event_id: Option<Value>,
	action: Option<Value>,
	subject: Option<Value>,
	occurred_at: Option<Value>,
	#[serde(default, deserialize_with = "refusal::sent")]
	attempt: Option<Value>,
}

/// The attempt that a lowercase, hyphenated UUID names.
fn attempt_id(value: &Value) -> Option<Uuid> {
	let value = value.as_str()?;
	let id = Uuid::parse_str(value).ok()?;
	(id.to_string() == value).then_some(id)
}

/// The time that follows [`TIME_RULE`].
pub(super) fn event_time(value: &Value) -> Option<DateTime<Utc>> {
	let value = value.as_str()?;
	// Chrono also accepts a space, lowercase separators, leap seconds and
	// arbitrary fractions. Reject those before normalizing to UTC microseconds.
	let parsed = DateTime::parse_from_rfc3339(value).ok()?;
	let zone_len = if value.ends_with('Z') { 1 } else { 6 };
	if !value.is_ascii()
		|| value.as_bytes().get(10) != Some(&b'T')
		|| parsed.timestamp_subsec_nanos() >= 1_000_000_000
		|| !matches!(value.len() - zone_len, 19 | 21..=26)
		|| (zone_len == 6 && !matches!(value.as_bytes()[value.len() - 6], b'+' | b'-'))
	{
		return None;
	}
	Some(parsed.to_utc())
}

pub(super) fn fresh_timestamp(headers: &HeaderMap) -> bool {
	let mut values = headers.get_all("verily-timestamp").iter();
	let Some(raw) = values.next().and_then(|v| v.to_str().ok()).map(str::trim) else {
		return false;
	};
	values.next().is_none()
		&& (1..=12).contains(&raw.len())
		&& raw.bytes().all(|b| b.is_ascii_digit())
		&& raw
			.parse::<i64>()
			.ok()
			.and_then(|s| DateTime::from_timestamp(s, 0))
			.is_some_and(|sent| (Utc::now() - sent).abs() <= Duration::minutes(5))
}

/// The key an App names its action by, both to create it and to confirm it.
pub(super) fn valid_action_key(key: &str) -> bool {
	(3..=64).contains(&key.len())
		&& !key.starts_with('-')
		&& !key.ends_with('-')
		&& key
			.bytes()
			.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Spends one slot of the App's budget for confirmations and actions.
///
/// The budget belongs to the App, never the key: every key it holds shares
/// one window, so rotating keys cannot buy more requests. The slot commits
/// on its own, before the body is read, so a request the App gets wrong still
/// counts and the caller's own retry loop cannot charge it twice.
///
/// # Errors
///
/// Returns the status to answer with when the key cannot be authenticated or
/// the budget cannot be read and written, or not within [`BUDGET_WAIT`]. An
/// uncounted request is never let in.
pub(super) async fn consume(
	db: &Db,
	turns: &Arc<Turns>,
	headers: &HeaderMap,
) -> Result<Budget, StatusCode> {
	let (db, turns, headers) = (db.clone(), turns.clone(), headers.clone());
	let charged = super::in_time(BUDGET_WAIT, |end| charge(db, turns, headers, end));
	charged.await.unwrap_or_else(|_| {
		tracing::warn!("an app's budget was not charged in time");
		Err(StatusCode::SERVICE_UNAVAILABLE)
	})
}

/// Charges one request in a transaction at the database's default level.
///
/// A counter needs no more than its row's lock: requests that come together
/// take turns, for as long as one of these transactions lasts. Serializable ones
/// would make each other start over, and can do the same to a transaction that
/// settles, which reads the same row.
///
/// Before that, its App's others are waited for in `turns`, where a request
/// holds no connection. So however many an App sends, and whoever holds its row,
/// they keep one connection of this server between them.
///
/// An App that goes on after its window is used up costs a few reads, and
/// nobody waits for it. That needs no lock: the count of an open window only
/// rises, so one that was read as full is full.
async fn charge(
	db: Db,
	turns: Arc<Turns>,
	headers: HeaderMap,
	end: Instant,
) -> Result<Budget, StatusCode> {
	let unavailable = |error: DbError| {
		tracing::warn!(%error, "an app's budget could not be charged");
		StatusCode::SERVICE_UNAVAILABLE
	};
	let key = super::working_key(&db, &headers).await?;
	let seen = VerilyAppRow::query()
		.filter(|app| app.id.eq(key.app_id))
		.first(&db)
		.await
		.map_err(|error| super::database_status(&error))?;
	if let Some(retry_after) = seen.as_ref().and_then(|app| used_up(app, Utc::now())) {
		super::working_app(&db, seen).await?;
		super::record_use(&db, &key);
		return Ok(Budget::Limited(retry_after));
	}
	let Some(_turn) = turns.next(key.app_id, end).await else {
		return Err(StatusCode::SERVICE_UNAVAILABLE);
	};
	let tx = db.begin().await.map_err(unavailable)?;
	let tx = super::unless_over(tx, end).await.map_err(unavailable)?;
	let Some(tx) = tx else {
		return Err(StatusCode::SERVICE_UNAVAILABLE);
	};
	let app = lock_app(&tx, key.app_id, end).await.map_err(unavailable)?;
	let app = match super::working_app(&tx, app).await {
		Ok(app) => app,
		Err(status) => {
			// Dropped, it would close its connection.
			tx.rollback().await.map_err(unavailable)?;
			return Err(status);
		}
	};
	super::record_use(&db, &key);
	let budget = spend(&tx, app)
		.await
		.map_err(|error| super::database_status(&error))?;
	tx.commit().await.map_err(unavailable)?;
	Ok(budget)
}

/// Reads the App's row as it is once nobody else changes it, and locks it until
/// the transaction ends. Fails when that takes longer than [`LOCK_WAIT`].
///
/// It is the lock that an update takes anyway. `FOR UPDATE` would also wait for
/// every transaction that stores something of the App's, because a foreign key
/// locks the row it points to. `SQLite` has one writer at a time, from the start
/// of its transaction.
async fn lock_app(
	tx: &Tx,
	app: Id<VerilyAppRow>,
	end: Instant,
) -> Result<Option<VerilyAppRow>, DbError> {
	let columns = VerilyAppRow::COLUMNS.join(", a.");
	let id = DbValue::Uuid(app.uuid());
	let lock = match tx.dialect() {
		// The join sets the limits before the row is locked, in the same trip.
		Dialect::Postgres => Statement::new(
			format!(
				"SELECT a.{columns} FROM verily_apps a, \
				 set_config('lock_timeout', '{LOCK_WAIT}', true) one_wait, \
				 set_config('transaction_timeout', $2, true) all_of_it \
				 WHERE a.id = $1 FOR NO KEY UPDATE OF a"
			),
			vec![id, super::time_left(end)],
		),
		Dialect::Sqlite => Statement::new(
			format!("SELECT a.{columns} FROM verily_apps a WHERE a.id = ?1"),
			vec![id],
		),
	};
	let rows = tx.fetch(lock).await?;
	let row = rows.into_iter().next();
	Ok(row.map(VerilyAppRow::from_values).transpose()?)
}

/// Takes one slot of the App, whose row the transaction has locked.
async fn spend(tx: &Tx, stored: VerilyAppRow) -> Result<Budget, DbError> {
	let now = Utc::now();
	if let Some(retry_after) = used_up(&stored, now) {
		return Ok(Budget::Limited(retry_after));
	}
	let open = open_window(&stored, now);
	let count = open.map_or(0, |_| stored.rate_window_count);
	VerilyAppRow::update()
		.filter(|row| row.id.eq(stored.id))
		.set(|row| row.rate_window_started_at, Some(open.unwrap_or(now)))
		.set(|row| row.rate_window_count, count + 1)
		.run(tx)
		.await?;
	Ok(Budget::Charged(stored.id))
}

/// When the App's window began, unless it's over.
fn open_window(app: &VerilyAppRow, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
	// A clock that reads before the stored start, from another server or a
	// step back, stays in the window that is already open.
	app.rate_window_started_at
		.filter(|started| now - *started < RATE_WINDOW)
}

/// In how many seconds an App that has used its window may try again.
fn used_up(app: &VerilyAppRow, now: DateTime<Utc>) -> Option<u32> {
	open_window(app, now)
		.filter(|_| app.rate_window_count >= RATE_LIMIT)
		.map(|started| wait_seconds(started, now))
}

/// Whole seconds until the open window closes, never zero: a `Retry-After` of
/// zero invites a retry the window still refuses.
fn wait_seconds(started: DateTime<Utc>, now: DateTime<Utc>) -> u32 {
	let remaining = (started + RATE_WINDOW - now).num_seconds();
	let whole = u32::try_from(remaining).unwrap_or_default();
	if whole < 1 {
		1
	} else {
		whole.saturating_add(1)
	}
}

/// The refusal for an App that has used its window.
pub(super) fn rate_limited(retry_after: u32) -> Refusal {
	Refusal::rate_limited("Too many requests for this app. Retry later.", retry_after)
}

/// Reads a body whose fields all have the right type. [`ConfirmationBody::validate`]
/// checks what the text in them has to look like.
pub(super) fn parse(body: &[u8]) -> Result<ConfirmationBody, Refusal> {
	let fields: ConfirmationFields =
		refusal::fields(body, "eventId, action, subject, occurredAt, attempt")?;
	let occurred_at = refusal::required("occurredAt", fields.occurred_at)?;
	let attempt = fields
		.attempt
		.map(|id| attempt_id(&id).ok_or_else(|| Refusal::wrong("attempt", ATTEMPT_RULE)));
	Ok(ConfirmationBody {
		event_id: refusal::string("eventId", fields.event_id, EVENT_ID_RULE)?,
		action: refusal::string("action", fields.action, ACTION_KEY_RULE)?,
		subject: refusal::string("subject", fields.subject, SUBJECT_RULE)?,
		occurred_at: event_time(&occurred_at)
			.ok_or_else(|| Refusal::wrong("occurredAt", TIME_RULE))?,
		attempt: attempt.transpose()?,
	})
}

impl ConfirmationBody {
	/// Binds every normalized field of the event to its proof. The binding
	/// already includes the resolved attempt id, so distinguish naming that
	/// attempt from omitting it. Only the final event id may itself contain
	/// colons.
	pub(crate) fn evidence_digest(&self, binding: &str) -> String {
		sha256_hex(
			format!(
				"{binding}:event:{}:{}:{}:{}:{}",
				self.action,
				self.subject,
				self.occurred_at.timestamp_micros(),
				self.attempt.is_some(),
				self.event_id
			)
			.as_bytes(),
		)
	}

	pub(super) fn validate(&self, headers: &HeaderMap) -> Result<(), Refusal> {
		if !fresh_timestamp(headers) {
			return Err(Refusal::invalid_timestamp());
		}
		if !(1..=128).contains(&self.event_id.len())
			|| !self
				.event_id
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
		{
			return Err(Refusal::wrong("eventId", EVENT_ID_RULE));
		}
		if !valid_action_key(&self.action) {
			return Err(Refusal::wrong("action", ACTION_KEY_RULE));
		}
		if !self.subject.strip_prefix("vls_").is_some_and(|s| {
			s.len() == 22
				&& s.bytes()
					.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
		}) {
			return Err(Refusal::wrong("subject", SUBJECT_RULE));
		}
		Ok(())
	}

	pub(super) fn accepted(&self, receipt: &ConfirmationReceipt) -> Response {
		(
			StatusCode::ACCEPTED,
			Json(json!({
				"status": if receipt.duplicate { "duplicate" } else { "accepted" },
				"eventId": self.event_id,
				"attemptStatus": match receipt.status.as_str() {
					"collecting_evidence" => "collectingEvidence",
					"pending_review" => "pendingReview",
					"capacity_reached" => "capacityReached",
					status => status,
				},
			})),
		)
			.into_response()
	}

	/// A decided business rejection, freshly recorded or replayed from its
	/// receipt. The answer is identical either way but for `duplicate`.
	pub(super) fn rejected(&self, rejected: &StoredRejection) -> Response {
		let rejection = rejected.rejection;
		(
			StatusCode::from_u16(rejection.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
			Json(json!({
				"status": "rejected",
				"eventId": self.event_id,
				"error": rejection.code(),
				"message": rejection.message(),
				"duplicate": rejected.duplicate,
			})),
		)
			.into_response()
	}

	/// A delivery that reached no decision, so nothing of it is stored. An event
	/// id already bound to different fields is the one conflict that no retry of
	/// the same event can end.
	pub(super) fn failed(&self, error: &rpc::Error) -> Response {
		if error.message() != "confirmationConflict" {
			return undecided(error).into_response();
		}
		(
			StatusCode::CONFLICT,
			Json(json!({
				"status": "rejected",
				"eventId": self.event_id,
				"error": "event_conflict",
				"message": "This eventId was already used with different fields.",
			})),
		)
			.into_response()
	}
}

/// Why an event was not decided. Each can be over later, and then the same
/// event is.
fn undecided(error: &rpc::Error) -> Refusal {
	match error.status() {
		403 => Refusal::new(
			StatusCode::FORBIDDEN,
			"account_unavailable",
			"An account that this event needs can't be used now. Nothing was stored.",
		),
		404 => Refusal::new(
			StatusCode::NOT_FOUND,
			"not_found",
			"This App can't confirm this action for this person now. Nothing was stored.",
		),
		409 => Refusal::new(
			StatusCode::CONFLICT,
			"not_ready",
			"This event can't be decided yet. Nothing was stored, so send it again later.",
		),
		_ => Refusal::failed(error),
	}
}
