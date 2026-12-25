//! Content moderation cases, audit history, abuse assessments, AI drafting
//! usage rate limits, and inference budget reservations.

use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_db::table;
use verily_rewards::schema::ActionRow;

use crate::schema::Appeal;
use crate::schema::Attempt;

/// Appeal resolution note recorded when a reviewer decides an appeal.
#[table(name = "appeal_resolutions", unique(appeal_id))]
pub struct AppealResolutionRow {
	pub id: Id<AppealResolutionRow>,
	#[db(on_delete = cascade)]
	pub appeal_id: Id<Appeal>,
	pub resolved_by: Id<AuthAccount>,
	#[db(one_of("upheld", "overturned"))]
	pub decision: String,
	#[db(private, max_len = 500)]
	pub note: String,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Moderation report / safety hold case for an action, attempt, or account.
#[table(
	name = "moderation_cases",
	index(target_id),
	index(status),
	index(owner_id),
	index(reporter_id)
)]
pub struct ModerationCaseRow {
	pub id: Id<ModerationCaseRow>,
	pub reporter_id: Id<AuthAccount>,
	/// The account answerable for the target, and the only one that may appeal.
	pub owner_id: Option<Id<AuthAccount>>,
	#[db(one_of("action", "attempt", "account", "app"))]
	pub target_kind: String,
	#[db(min_len = 1, max_len = 64)]
	pub target_id: String,
	/// A `ReportCategory` name.
	#[db(min_len = 1, max_len = 128)]
	pub reason: String,
	/// Whether the report alone keeps its target out of use until a person has
	/// decided it. Set once, when the report arrives.
	#[db(default = false)]
	pub holds_on_report: bool,
	#[db(
		one_of("open", "under_review", "held", "cleared", "removed", "appealed"),
		default = "open"
	)]
	pub status: String,
	/// What the reporter wrote. Only the reporter and staff may read it.
	#[db(private, max_len = 1000)]
	pub notes: Option<String>,
	pub assigned_moderator_id: Option<Id<AuthAccount>>,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

/// Append-only audit trail for moderation case transitions.
#[table(name = "moderation_audit_entries", index(case_id))]
pub struct ModerationAuditRow {
	pub id: Id<ModerationAuditRow>,
	#[db(on_delete = cascade)]
	pub case_id: Id<ModerationCaseRow>,
	pub actor_id: Id<AuthAccount>,
	#[db(min_len = 1, max_len = 64)]
	pub action: String,
	#[db(private, max_len = 500)]
	pub note: String,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// One answer from the abuse gate. A row is never changed or removed, and
/// names no account, attempt or phone.
#[table(
	name = "abuse_risk_assessments",
	index(action_id, created_at),
	unique(assessment_key)
)]
pub struct AbuseAssessmentRow {
	pub id: Id<AbuseAssessmentRow>,
	/// Kept so staff can see which actions attract abuse.
	#[db(on_delete = restrict)]
	pub action_id: Id<ActionRow>,
	/// A keyed hash of the policy, the phase and the proof.
	#[db(min_len = 64, max_len = 64)]
	pub assessment_key: String,
	#[db(one_of("evidence_submission", "value_authorization"))]
	pub phase: String,
	#[db(min_len = 1, max_len = 64)]
	pub policy_version: String,
	#[db(one_of("allow", "manual_review", "reject"))]
	pub disposition: String,
	#[db(min = 0, max = 100)]
	pub score: i64,
	/// The signals behind the score, separated by commas.
	#[db(max_len = 512)]
	pub signals: String,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// One piece of AI work an account asked for. It counts against the day
/// whether or not it worked.
#[table(
	name = "ai_usage_requests",
	index(account_id, created_at),
	index(created_at)
)]
pub struct AiUsageRow {
	pub id: Id<AiUsageRow>,
	#[db(on_delete = cascade)]
	pub account_id: Id<AuthAccount>,
	#[db(min_len = 1, max_len = 64)]
	pub feature: String,
	#[db(one_of("reserved", "succeeded", "failed"), default = "reserved")]
	pub status: String,
	pub completed_at: Option<Timestamp>,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// The approved cost of one model call, committed before the call is sent.
#[table(
	name = "inference_cost_reservations",
	index(attempt_id),
	index(created_at),
	unique(call_reference)
)]
pub struct InferenceReservationRow {
	pub id: Id<InferenceReservationRow>,
	/// Whose proof the call checked. Kept without it, so that the day's total
	/// stays right after an attempt is deleted.
	#[db(on_delete = set_null)]
	pub attempt_id: Option<Id<Attempt>>,
	/// The job, its try, and the call within it.
	#[db(min_len = 1, max_len = 240)]
	pub call_reference: String,
	#[db(min_len = 1, max_len = 128)]
	pub model_id: String,
	#[db(min_len = 1, max_len = 80)]
	pub policy_version: String,
	/// Millionths of a US dollar.
	#[db(min = 1)]
	pub reserved_micros: i64,
	#[db(created_at)]
	pub created_at: Timestamp,
}
