//! Changes a person's agent prepared, waiting for that person's phone.

use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::AuthContext as _;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_db::policy;
use leptoskit_db::table;
use verily_rewards::schema::ActionRow;

/// One change an agent asked for. It does nothing until the person confirms
/// it on their phone, and it can be confirmed once.
#[table(
	name = "agent_requests",
	index(account_id, created_at),
	index(expires_at)
)]
#[policy(select, insert, update, delete, |request, cx| {
	cx.signed_in(|me| request.account_id.eq(me.account))
})]
pub struct AgentRequestRow {
	pub id: Id<AgentRequestRow>,
	#[db(on_delete = cascade)]
	pub account_id: Id<AuthAccount>,
	/// The OAuth client that asked. Another agent can't see or withdraw it.
	#[db(min_len = 1, max_len = 2048)]
	pub client_id: String,
	/// The agent's name when it asked, as the consent screen showed it.
	#[db(min_len = 1, max_len = 100)]
	pub agent_name: String,
	/// The action it changes, or the one it made once confirmed.
	#[db(on_delete = cascade)]
	pub action_id: Option<Id<ActionRow>>,
	/// The exact text the phone shows and signs. It can hold a precise place.
	#[db(private, min_len = 2, max_len = 64000)]
	pub change_json: String,
	#[db(
		one_of("waiting", "confirmed", "declined", "withdrawn", "outdated"),
		default = "waiting"
	)]
	pub status: String,
	/// What confirming it did.
	#[db(one_of("saved", "published", "needs_funding", "paused", "resumed"))]
	pub outcome: Option<String>,
	/// Issued to the phone when the person opens the request, never to the agent.
	#[db(private, max_len = 64)]
	pub challenge: Option<String>,
	pub challenge_expires_at: Option<Timestamp>,
	pub expires_at: Timestamp,
	pub decided_at: Option<Timestamp>,
	/// `android` or `ios`, set only by a verified confirmation.
	#[db(one_of("android", "ios"))]
	pub confirmed_platform: Option<String>,
	/// The hardware key that signed the confirmation.
	#[db(private, max_len = 128)]
	pub confirmed_key_id: Option<String>,
	#[db(created_at)]
	pub created_at: Timestamp,
}
