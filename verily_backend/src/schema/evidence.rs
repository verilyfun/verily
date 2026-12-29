//! Private proof facts bound to one attempt. Originals are hash-pinned and
//! never modified; watermarks are lookup keys, not proof.

use leptoskit_auth::AuthContext as _;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_db::policy;
use leptoskit_db::table;

use crate::schema::Attempt;
use crate::schema::Reviewer;

/// Private evidence for one requirement on one attempt.
///
/// Almost every column is private: evidence originals stay off public feeds.
/// The participant reads and adds proof for their own attempt; a Verily
/// reviewer reads proof on someone else's. Nobody changes a row once written,
/// except that the retention sweep forgets where a deleted file was, and sets
/// aside the proof of an unfinished attempt.
#[table(
	name = "evidence",
	index(attempt_id),
	index(sha256_digest),
	index(submitted_at),
	unique(attempt_id, requirement_key)
)]
#[policy(select, |evidence, cx| {
	cx.signed_in(|me| {
		cx.exists(Attempt::query().filter(|attempt| {
			attempt.id.eq(evidence.attempt_id) & attempt.participant_id.eq(me.account)
		})) | (cx.exists(Reviewer::query().filter(|reviewer| reviewer.account_id.eq(me.account)))
			& cx.exists(Attempt::query().filter(|attempt| {
				attempt.id.eq(evidence.attempt_id) & attempt.participant_id.ne(me.account)
			})))
	})
})]
#[policy(insert, |evidence, cx| {
	cx.signed_in(|me| {
		cx.exists(Attempt::query().filter(|attempt| {
			attempt.id.eq(evidence.attempt_id) & attempt.participant_id.eq(me.account)
		}))
	})
})]
pub struct Evidence {
	pub id: Id<Evidence>,
	#[db(on_delete = cascade)]
	pub attempt_id: Id<Attempt>,
	/// Stable key of the requirement this proof satisfies.
	#[db(min_len = 1, max_len = 64)]
	pub requirement_key: String,
	/// Requirement kind: `photo`, `video`, `location`, `motion`, `qr`,
	/// `spoken`, `external`, …
	#[db(min_len = 1, max_len = 32)]
	pub kind: String,
	#[db(private, max_len = 1024)]
	pub storage_path: Option<String>,
	#[db(private, max_len = 128)]
	pub storage_version_id: Option<String>,
	#[db(private, max_len = 128)]
	pub mime_type: Option<String>,
	/// SHA-256 hex of the exact evidence bytes the server accepted.
	#[db(private, max_len = 64)]
	pub sha256_digest: Option<String>,
	#[db(private, min = 0)]
	pub byte_length: Option<i64>,
	/// Capture integrity / provenance level label (for example `basic`).
	#[db(max_len = 32, default = "basic")]
	pub provenance_level: String,
	#[db(private)]
	pub capture_manifest: Option<String>,
	#[db(private)]
	pub capture_signature: Option<String>,
	#[db(private, max_len = 256)]
	pub capture_public_key: Option<String>,
	#[db(private, max_len = 128)]
	pub capture_key_id: Option<String>,
	/// `strongBox`, `trustedEnvironment`, or `secureEnclave` when attested.
	#[db(private, max_len = 64)]
	pub capture_key_storage: Option<String>,
	/// JSON of the [`verily_api::ProofMeasurement`] a reviewer is shown.
	#[db(private)]
	pub measurement: Option<String>,
	pub captured_at: Timestamp,
	#[db(created_at)]
	pub submitted_at: Timestamp,
}

/// Between a requirement's key and the second its proof was set aside. A
/// requirement's own key is a UUID, so it never has one.
const SET_ASIDE: char = '~';

impl Evidence {
	/// Whether this proof no longer counts for its attempt: the person took too
	/// long to finish, so its file was deleted and they are asked for it again.
	pub(crate) fn is_set_aside(&self) -> bool {
		self.requirement_key.contains(SET_ASIDE)
	}

	/// The key this proof gets once it is set aside.
	pub(crate) fn set_aside_key(&self, now: Timestamp) -> String {
		format!("{}{SET_ASIDE}{}", self.requirement_key, now.timestamp())
	}
}
