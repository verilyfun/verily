//! What an App sends to confirm that someone did its action, the App-wide
//! budget that is charged for it, and the answers.

pub(crate) mod receipt;

use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::http::{HeaderMap, HeaderValue, StatusCode, header};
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
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;
use serde_json::json;
use uuid::Uuid;
use verily_verification::binding::sha256_hex;

use super::turns::Turns;
use crate::schema::VerilyAppRow;
use crate::serve::external::ConfirmationReceipt;
use receipt::StoredRejection;

/// The largest body accepted, read by hand after the App is charged so a
/// body the App gets wrong still spends its slot.
pub(super) const MAX_BODY_BYTES: usize = 16 * 1024;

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
/// connection, before the App is told to try again.
const BUDGET_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What one authenticated request may do with its App's budget.
pub(super) enum Budget {
	/// A slot of this App was taken, so the request may proceed.
	Charged(Id<VerilyAppRow>),
	/// The App has used its window, and may try again in this many seconds.
	Limited(u32),
}

/// Something that happened in the App: this person did this action then.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ConfirmationBody {
	pub event_id: String,
	pub action: String,
	pub subject: String,
	#[serde(deserialize_with = "event_time")]
	pub occurred_at: DateTime<Utc>,
	#[serde(default, deserialize_with = "attempt_id")]
	pub attempt: Option<Uuid>,
}

fn attempt_id<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Uuid>, D::Error> {
	let value = String::deserialize(de)?;
	let id = Uuid::parse_str(&value).map_err(de::Error::custom)?;
	if id.to_string() != value {
		return Err(de::Error::custom("expected a lowercase hyphenated UUID"));
	}
	Ok(Some(id))
}

pub(super) fn event_time<'de, D: Deserializer<'de>>(de: D) -> Result<DateTime<Utc>, D::Error> {
	let value = String::deserialize(de)?;
	// Chrono also accepts a space, lowercase separators, leap seconds and
	// arbitrary fractions. Reject those before normalizing to UTC microseconds.
	let parsed = DateTime::parse_from_rfc3339(&value).map_err(de::Error::custom)?;
	let zone_len = if value.ends_with('Z') { 1 } else { 6 };
	if !value.is_ascii()
		|| value.as_bytes().get(10) != Some(&b'T')
		|| parsed.timestamp_subsec_nanos() >= 1_000_000_000
		|| !matches!(value.len() - zone_len, 19 | 21..=26)
		|| (zone_len == 6 && !matches!(value.as_bytes()[value.len() - 6], b'+' | b'-'))
	{
		return Err(de::Error::custom("invalid occurredAt"));
	}
	Ok(parsed.to_utc())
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

/// The refusal for a request without one current `Verily-Timestamp`.
pub(super) fn invalid_timestamp() -> Response {
	problem(
		StatusCode::UNAUTHORIZED,
		"invalid_timestamp",
		"Send a current Verily-Timestamp in Unix seconds.",
	)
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

pub(super) fn problem(status: StatusCode, code: &str, message: &str) -> Response {
	(status, Json(json!({"error": code, "message": message}))).into_response()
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

/// The typed refusal for an App that has used its window.
pub(super) fn rate_limited(retry_after: u32) -> Response {
	let mut response = problem(
		StatusCode::TOO_MANY_REQUESTS,
		"rate_limited",
		"Too many requests for this app. Retry later.",
	);
	response
		.headers_mut()
		.insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
	response
}

/// The typed refusal for a body over [`MAX_BODY_BYTES`].
pub(super) fn payload_too_large() -> Response {
	problem(
		StatusCode::PAYLOAD_TOO_LARGE,
		"payload_too_large",
		"The body exceeds 16 KiB.",
	)
}

/// Why a confirmation body was refused before it could be typed.
pub(super) enum Refusal {
	/// The request does not carry a JSON media type.
	UnsupportedMediaType,
	/// The body is not JSON.
	InvalidJson,
	/// The body is JSON, but a field is invalid.
	InvalidField,
}

impl Refusal {
	/// The response the App receives for this refusal.
	pub(super) fn response(self) -> Response {
		match self {
			Self::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
			Self::InvalidJson => invalid_json(),
			Self::InvalidField => invalid_field(),
		}
	}
}

/// Parses the body under the media type and JSON contract the old extractor
/// enforced, now that the body is read by hand.
pub(super) fn parse(headers: &HeaderMap, body: &[u8]) -> Result<ConfirmationBody, Refusal> {
	if !json_content_type(headers) {
		return Err(Refusal::UnsupportedMediaType);
	}
	let refusal = |error: serde_json::Error| match error.classify() {
		serde_json::error::Category::Data => Refusal::InvalidField,
		_ => Refusal::InvalidJson,
	};
	// Read to its end before any field is checked, so a body that is cut off
	// is not JSON even when a field before the cut is wrong too.
	let whole = Value::deserialize(&mut serde_json::Deserializer::from_slice(body));
	// A list is refused before serde can take its items for the fields in order.
	if !whole.map_err(refusal)?.is_object() {
		return Err(Refusal::InvalidField);
	}
	serde_json::from_slice(body).map_err(refusal)
}

pub(super) fn json_content_type(headers: &HeaderMap) -> bool {
	let Some(value) = headers
		.get(header::CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
	else {
		return false;
	};
	let media = value.split(';').next().unwrap_or_default().trim();
	let Some((kind, subtype)) = media.split_once('/') else {
		return false;
	};
	kind.eq_ignore_ascii_case("application")
		&& (subtype.eq_ignore_ascii_case("json")
			|| subtype
				.rsplit_once('+')
				.is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json")))
}

pub(super) fn invalid_json() -> Response {
	problem(
		StatusCode::UNPROCESSABLE_ENTITY,
		"invalid_json",
		"Expected a JSON object.",
	)
}

fn invalid_field() -> Response {
	problem(
		StatusCode::UNPROCESSABLE_ENTITY,
		"invalid_field",
		"Invalid confirmation fields.",
	)
}

fn status_of(error: &rpc::Error) -> StatusCode {
	StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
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

	pub(super) fn validation_error(&self, headers: &HeaderMap) -> Option<Response> {
		if !fresh_timestamp(headers) {
			return Some(invalid_timestamp());
		}
		if !(1..=128).contains(&self.event_id.len())
			|| !self
				.event_id
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
			|| !valid_action_key(&self.action)
			|| !self.subject.strip_prefix("vls_").is_some_and(|s| {
				s.len() == 22
					&& s.bytes()
						.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
			}) {
			return Some(invalid_field());
		}
		None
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

	/// A delivery that reached no decision. An event id already bound to
	/// different fields is the one conflict the push contract names; every
	/// other failure keeps its bare status and rolls back for a retry.
	pub(super) fn failed(&self, error: &rpc::Error) -> Response {
		if error.message() != "confirmationConflict" {
			return status_of(error).into_response();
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
