//! Reserves the approved cost of a model call before the call is sent.

use chrono::Duration;
use chrono::Utc;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Tx;
use leptoskit_db::Value;
use verily_verification::cost::BudgetError;
use verily_verification::cost::CostPolicy;
use verily_verification::cost::Reserved;
use verily_verification::openrouter::Budget;

use crate::schema::Attempt;
use crate::schema::NewInferenceReservationRow;

/// Charges each model call to the attempt whose proof it checks.
///
/// The checks run on a blocking thread, so a reservation waits there for the
/// runtime it was made on.
pub struct AttemptBudget {
	db: Db,
	runtime: tokio::runtime::Handle,
	policy: Option<CostPolicy>,
	attempt: Id<Attempt>,
	/// The job and its try, so that every call has a reference of its own.
	job: String,
	calls: u32,
}

impl AttemptBudget {
	/// Without a `policy`, no model may be called. `job` must name one try at
	/// checking one proof.
	///
	/// # Panics
	///
	/// Outside a Tokio runtime.
	#[must_use]
	pub fn new(db: Db, policy: Option<CostPolicy>, attempt: Id<Attempt>, job: String) -> Self {
		Self {
			db,
			runtime: tokio::runtime::Handle::current(),
			policy,
			attempt,
			job,
			calls: 0,
		}
	}
}

impl Budget for AttemptBudget {
	fn reserve(&mut self, model_id: &str) -> Result<(), BudgetError> {
		let policy = self.policy.as_ref().ok_or(BudgetError::Unapproved)?;
		let reference = format!("{}:{}", self.job, self.calls);
		self.calls += 1;
		self.runtime.block_on(reserve_call(
			&self.db,
			policy,
			self.attempt,
			reference,
			model_id,
		))
	}
}

/// Commits a reservation for one call to `model`.
///
/// It is never given back. A call whose outcome is unknown stays charged, so
/// that a retry cannot get checks for free.
async fn reserve_call(
	db: &Db,
	policy: &CostPolicy,
	attempt: Id<Attempt>,
	reference: String,
	model: &str,
) -> Result<(), BudgetError> {
	db.transaction(async |tx| {
		alone(tx, "inference").await?;
		let (attempt_calls, attempt_micros) =
			reserved(tx, "attempt_id = $1", Value::Uuid(attempt.uuid())).await?;
		let (_, day_micros) = reserved(
			tx,
			"created_at > $1",
			Value::Timestamp(Utc::now() - Duration::hours(24)),
		)
		.await?;
		let cost = match policy.approve(
			model,
			Reserved {
				attempt_calls,
				attempt_micros,
				day_micros,
			},
		) {
			Ok(cost) => cost,
			Err(refused) => return Ok(Err(refused)),
		};
		NewInferenceReservationRow {
			attempt_id: Some(attempt),
			call_reference: reference,
			model_id: model.to_owned(),
			policy_version: policy.version().to_owned(),
			reserved_micros: cost,
		}
		.insert(tx)
		.await?;
		Ok(Ok(()))
	})
	.await
	.unwrap_or_else(|error: DbError| {
		tracing::warn!(%error, "A model call could not be reserved");
		Err(BudgetError::Unavailable)
	})
}

/// How many calls match, and what was reserved for them.
async fn reserved(tx: &Tx, matching: &str, value: Value) -> Result<(i64, i64), DbError> {
	let rows = tx
		.fetch(Statement {
			sql: format!(
				"SELECT CAST(count(*) AS bigint), CAST(coalesce(sum(reserved_micros), 0) AS bigint)
				 FROM inference_cost_reservations WHERE {matching}"
			),
			args: vec![value],
		})
		.await?;
	Ok(match rows.first().map(Vec::as_slice) {
		Some([Value::Int(calls), Value::Int(micros)]) => (*calls, *micros),
		// A total that cannot be read counts as spent.
		_ => (i64::MAX, i64::MAX),
	})
}

/// Keeps every other transaction that asks for the same name out until this
/// one ends. `SQLite` takes its only write lock when a transaction begins.
pub(crate) async fn alone(tx: &Tx, name: &str) -> Result<(), DbError> {
	if tx.dialect() == Dialect::Postgres {
		tx.execute(Statement {
			sql: "SELECT pg_advisory_xact_lock(hashtextextended('verily:' || $1::text, 0))".into(),
			args: vec![Value::Text(name.to_owned())],
		})
		.await?;
	}
	Ok(())
}
