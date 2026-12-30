//! Verily Apps partner integrations: API keys, redirect URIs, account links,
//! external confirmations, pull checks, signed receipts, webhook deliveries,
//! and partner-initiated verification requests.

use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_db::table;
use verily_rewards::schema::ActionRow;

use crate::schema::Attempt;

/// A partner application registered by a creator.
#[table(name = "verily_apps", unique(slug), index(owner_id))]
pub struct VerilyAppRow {
	pub id: Id<VerilyAppRow>,
	#[db(on_delete = cascade)]
	pub owner_id: Id<AuthAccount>,
	#[db(min_len = 1, max_len = 80)]
	pub name: String,
	#[db(min_len = 1, max_len = 64)]
	pub slug: String,
	#[db(max_len = 512)]
	pub webhook_url: Option<String>,
	/// Pre-derivation credential, retained only through its first rotation overlap.
	#[db(private, min_len = 1, max_len = 128)]
	pub legacy_webhook_secret: Option<String>,
	/// Zero only on upgraded rows. Derived versions advance by one per rotation.
	pub webhook_secret_version: i64,
	pub webhook_secret_rotated_at: Option<Timestamp>,
	/// Fingerprint of the master that issued this version.
	#[db(private, min_len = 64, max_len = 64)]
	pub webhook_key_id: Option<String>,
	pub active: bool,
	/// Start of the fixed window that bounds confirmation deliveries, advanced
	/// only while the counter it was read with still holds.
	pub rate_window_started_at: Option<Timestamp>,
	/// Authenticated deliveries counted in the current window, shared by
	/// every key the App holds. Only ever advanced while it is below the
	/// limit, so it cannot grow past one window's allowance.
	#[db(default = 0)]
	pub rate_window_count: i64,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

/// Hashed partner API key (`vly_...`). Only the prefix and SHA-256 hash are stored.
#[table(name = "verily_app_keys", unique(key_hash), index(app_id))]
pub struct VerilyAppKeyRow {
	pub id: Id<VerilyAppKeyRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(min_len = 1, max_len = 24)]
	pub key_prefix: String,
	#[db(private, min_len = 1, max_len = 64)]
	pub key_hash: String,
	pub revoked_at: Option<Timestamp>,
	/// When the last request that it authenticated came in, to about a minute.
	/// A key from before this was kept has none until its next use.
	pub last_used_at: Option<Timestamp>,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Allowlisted OAuth/deep-link redirect URI for a partner app.
#[table(name = "verily_app_redirect_uris", index(app_id))]
pub struct VerilyAppRedirectUriRow {
	pub id: Id<VerilyAppRedirectUriRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(min_len = 1, max_len = 512)]
	pub uri: String,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Durable link between a Verily account and an external partner user id.
#[table(
	name = "verily_app_links",
	index(app_id, external_user_id),
	index(account_id),
	unique(subject)
)]
pub struct VerilyAppLinkRow {
	pub id: Id<VerilyAppLinkRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(on_delete = cascade)]
	pub account_id: Id<AuthAccount>,
	#[db(min_len = 1, max_len = 128)]
	pub external_user_id: String,
	/// Server-issued pairwise identifier. Legacy links acquire one on exchange.
	#[db(min_len = 26, max_len = 26)]
	pub subject: Option<String>,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Single-use short-lived code exchanged at `POST /api/v1/links/exchange`.
#[table(name = "verily_app_link_codes", unique(code_hash), index(app_id))]
pub struct VerilyAppLinkCodeRow {
	pub id: Id<VerilyAppLinkCodeRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(on_delete = cascade)]
	pub account_id: Id<AuthAccount>,
	#[db(private, min_len = 1, max_len = 64)]
	pub code_hash: String,
	#[db(min_len = 1, max_len = 512)]
	pub redirect_uri: String,
	pub expires_at: Timestamp,
	pub exchanged_at: Option<Timestamp>,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Partner-posted confirmation that an external requirement was met.
#[table(
	name = "verily_app_confirmations",
	index(app_id, created_at),
	index(app_id, idempotency_key),
	index(action_id)
)]
pub struct VerilyAppConfirmationRow {
	pub id: Id<VerilyAppConfirmationRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(on_delete = cascade)]
	pub action_id: Id<ActionRow>,
	#[db(min_len = 1, max_len = 128)]
	pub external_user_id: String,
	/// The App's event id. In rows of the request form that is gone, the key
	/// that form had for a retry.
	#[db(min_len = 1, max_len = 128)]
	pub idempotency_key: String,
	/// Always true now. Only the request form that is gone could store a no.
	pub verified: bool,
	/// Fingerprint of the event fields this event id first carried. Empty in
	/// rows of the request form that is gone, and in events from before it was
	/// kept.
	#[db(private, max_len = 64)]
	pub payload_digest: Option<String>,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Committed business-rule rejection for one App event id.
///
/// A rejection is recorded only when it was decided from committed state
/// before the delivery wrote anything, so a retry reproduces it exactly. The
/// row keeps the decision and a digest of the normalized event fields; the
/// subject, action, occurrence time, attempt, and body never reach it.
#[table(
	name = "verily_app_confirmation_receipts",
	index(app_id, created_at),
	unique(app_id, event_id)
)]
pub struct VerilyAppConfirmationReceiptRow {
	pub id: Id<VerilyAppConfirmationReceiptRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(min_len = 1, max_len = 128)]
	pub event_id: String,
	#[db(private, max_len = 64)]
	pub payload_digest: String,
	#[db(one_of(
		"action_unavailable",
		"no_open_pull_check",
		"occurred_at_out_of_range",
		"occurred_outside_period",
		"occurred_outside_window",
		"pull_requires_attempt",
		"unknown_action",
		"unknown_attempt",
		"unknown_subject"
	))]
	pub rejection_code: String,
	#[db(created_at)]
	pub created_at: Timestamp,
}

/// Outbound pull-check job querying a partner endpoint for an attempt requirement.
#[table(
	name = "verily_app_pull_checks",
	index(attempt_id),
	index(status),
	index(app_id, created_at)
)]
pub struct VerilyAppPullCheckRow {
	pub id: Id<VerilyAppPullCheckRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(on_delete = cascade)]
	pub attempt_id: Id<Attempt>,
	#[db(min_len = 1, max_len = 64)]
	pub requirement_id: String,
	#[db(
		one_of("pending", "verified", "rejected", "failed"),
		default = "pending"
	)]
	pub status: String,
	/// The calls it took to be answered. Zero until Verily has acted on an
	/// answer or given up.
	pub attempts: i64,
	/// How many times Verily has called about it.
	#[db(default = 0)]
	pub calls: i64,
	/// What the last call was answered with, if it was.
	pub last_status_code: Option<i64>,
	/// Why the last answer didn't count, or why there was none. Null otherwise.
	#[db(one_of(
		"timeout",
		"connection_failed",
		"tls_failure",
		"host_not_public",
		"invalid_url",
		"no_secret",
		"unavailable",
		"withheld",
		"other",
		"too_large",
		"invalid_answer"
	))]
	pub failure: Option<String>,
	/// The verdict in the App's own answer.
	#[db(one_of("accepted", "rejected", "pending"))]
	pub answer: Option<String>,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

/// Partner webhook event and delivery attempt tracking.
#[table(
	name = "verily_app_webhook_deliveries",
	index(app_id, created_at),
	index(status),
	unique(app_id, dedupe_key)
)]
pub struct VerilyAppWebhookDeliveryRow {
	pub id: Id<VerilyAppWebhookDeliveryRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(min_len = 1, max_len = 64)]
	pub event_type: String,
	/// What the event reports, so the same fact is queued once. Null on tests,
	/// which report nothing, and on rows from before events had one.
	#[db(max_len = 160)]
	pub dedupe_key: Option<String>,
	/// The event's `data`. The rest of the body comes from the other columns.
	#[db(private)]
	pub payload_json: String,
	#[db(one_of("pending", "delivered", "failed"), default = "pending")]
	pub status: String,
	pub attempts: i64,
	pub last_status_code: Option<i64>,
	/// Why the last call got no answer, or why Verily made none. Null when the
	/// App answered, and on rows from before this was kept.
	#[db(one_of(
		"timeout",
		"connection_failed",
		"tls_failure",
		"host_not_public",
		"invalid_url",
		"no_secret",
		"unavailable",
		"withheld",
		"other"
	))]
	pub failure: Option<String>,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

/// One App's request that one person proves something. See `docs/platform.md`.
///
/// `accepted` means someone answered and their proof may be on its way.
/// `completed` means Verily decided it; the attempt says how.
#[table(
	name = "verification_requests",
	index(app_id, created_at),
	index(app_id, participant_id, accepted_at),
	index(status, expires_at),
	index(attempt_id),
	unique(code_hash)
)]
pub struct VerificationRequestRow {
	pub id: Id<VerificationRequestRow>,
	#[db(on_delete = cascade)]
	pub app_id: Id<VerilyAppRow>,
	#[db(one_of("video", "photo", "audio", "location"))]
	pub kind: String,
	/// Whether Verily checks the instructions were met, or only the capture.
	pub checks_content: bool,
	/// The App's words, shown to the person.
	#[db(max_len = 280)]
	pub instructions: Option<String>,
	#[db(private)]
	pub place_latitude: Option<f64>,
	#[db(private)]
	pub place_longitude: Option<f64>,
	#[db(private)]
	pub place_radius_meters: Option<f64>,
	/// Whether the person says a word Verily picks while recording.
	pub spoken_challenge: bool,
	/// Whether the App may download the capture.
	pub share_evidence: bool,
	#[db(max_len = 512)]
	pub redirect_uri: String,
	/// The App's own value, returned unchanged.
	#[db(max_len = 256)]
	pub state: Option<String>,
	#[db(
		one_of("open", "accepted", "completed", "declined", "expired"),
		default = "open"
	)]
	pub status: String,
	/// Who answered. The App only ever learns `subject`.
	#[db(on_delete = set_null)]
	pub participant_id: Option<Id<AuthAccount>>,
	#[db(max_len = 64)]
	pub subject: Option<String>,
	/// The private action and attempt that carry the proof.
	#[db(on_delete = set_null)]
	pub action_id: Option<Id<ActionRow>>,
	#[db(on_delete = set_null)]
	pub attempt_id: Option<Id<Attempt>>,
	pub accepted_at: Option<Timestamp>,
	/// SHA-256 of the newest receipt code.
	#[db(private, max_len = 64)]
	pub code_hash: Option<String>,
	pub code_expires_at: Option<Timestamp>,
	pub code_used_at: Option<Timestamp>,
	pub completed_at: Option<Timestamp>,
	pub expires_at: Timestamp,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

impl VerificationRequestRow {
	/// Latitude, longitude and radius in metres, when a place was asked for.
	pub(crate) fn place(&self) -> Option<(f64, f64, f64)> {
		Some((
			self.place_latitude?,
			self.place_longitude?,
			self.place_radius_meters?,
		))
	}
}
