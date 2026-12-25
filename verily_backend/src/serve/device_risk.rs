//! What Apple and Google say about a phone, after its capture signature has
//! verified.
//!
//! A phone they rule out has its proof refused. A phone they flag, or one
//! Apple gives no usable answer for, has its proof held for a person. No
//! finding here ever accepts proof: the content checks still decide that.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use chrono::Duration;
use chrono::SubsecRound;
use chrono::Utc;
use leptoskit_db::Connection;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_rpc as rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::RewardPoolRow;
use verily_shared::EvidenceDecisionStatus;
use verily_shared::RewardPoolStatus;
use verily_verification::app_attest::AppAttestReceipt;
use verily_verification::play_integrity::APPLE_DEVICE_REVIEW_CODE;
use verily_verification::play_integrity::APPLE_DEVICE_RISK_UNAVAILABLE_REVIEW_CODE;
use verily_verification::play_integrity::DEVICE_ACTIVITY_RISK_REVIEW_CODE;
use verily_verification::play_integrity::DeviceIntegrityVerdict;
use verily_verification::play_integrity::GooglePlayIntegrityVerifier;

use super::Backend;
use super::attempts::latest_decision;
use super::attempts::record_decision;
use super::db;
use super::name;
use crate::schema::AppAttestKeyRow;
use crate::schema::Attempt;
use crate::schema::CaptureWindowRow;
use crate::schema::Evidence;

/// The verifier a decision about an iPhone names.
const APPLE_PROVIDER: &str = "apple-app-attest";
/// Apple's bit 0: an operator banned this phone for abuse.
const DEVICE_BANNED: &str = "capture_device_banned";
/// Ten attested keys on one phone in 30 days sends its proof to a person. It
/// is a starting point to tune against real reinstalls, never a ban.
const RISK_METRIC_REVIEW: i64 = 10;
/// How long a receipt Apple would not refresh waits for another try.
const RECEIPT_RETRY_HOURS: i64 = 1;

/// What a phone's platform says about it, beyond the signature being genuine.
pub(super) struct DeviceFinding {
	/// Who said so; the decision names it as its verifier.
	provider: &'static str,
	reason: &'static str,
	/// Refused outright, which an appeal cannot waive. Otherwise a person
	/// decides, whatever the automatic checks say.
	refused: bool,
}

const fn apple_hold(reason: &'static str) -> DeviceFinding {
	DeviceFinding {
		provider: APPLE_PROVIDER,
		reason,
		refused: false,
	}
}

/// Writes `finding` as the newest decision on `evidence`.
///
/// A hold replaces an acceptance and stops a queued automatic check, but it
/// never reopens proof that was already refused. A refusal is always written,
/// so an appeal over the content cannot step around it.
pub(super) async fn record_finding(
	connection: &impl Connection,
	evidence: Id<Evidence>,
	finding: DeviceFinding,
) -> rpc::Result<()> {
	let (status, summary) = if finding.refused {
		(
			EvidenceDecisionStatus::Rejected,
			"This phone could not verify the capture.",
		)
	} else {
		if latest_decision(connection, evidence).await? == Some(EvidenceDecisionStatus::Rejected) {
			return Ok(());
		}
		(
			EvidenceDecisionStatus::ManualReview,
			"A person will check this proof.",
		)
	};
	record_decision(
		connection,
		evidence,
		status,
		finding.provider,
		finding.reason,
		None,
		summary,
	)
	.await
}

/// Play's judgment of the app and phone behind an integrity token.
///
/// `None` means the proof came without a token made for it, and an error that
/// Google could not be asked or did not judge the app. Neither says anything
/// against the phone, so nothing is recorded and the same proof can be bound
/// with another token.
pub(super) async fn play_verdict(
	connection: &impl Read,
	backend: &Backend,
	play: &GooglePlayIntegrityVerifier,
	window: &CaptureWindowRow,
	token: Option<&str>,
	request_hash: &str,
) -> rpc::Result<Option<DeviceIntegrityVerdict>> {
	let Some(token) = token else {
		return Ok(None);
	};
	let attempt = Attempt::get(connection, window.attempt_id)
		.await
		.map_err(db)?;
	let strong = requires_strong_integrity(connection, backend, attempt.action_id).await?;
	let verdict = play.verify(token, request_hash, Utc::now(), strong).await;
	if verdict.trusted || verdict.refuses_device() {
		return Ok(Some(verdict));
	}
	tracing::warn!(
		reason = verdict.reason_code,
		"Play Integrity gave no verdict"
	);
	if verdict.is_undecided() {
		return Err(phone_check_unavailable());
	}
	Ok(None)
}

/// Google could not be asked about a phone, or had no answer. The app keeps the
/// proof's window and sends the signature again.
pub(super) fn phone_check_unavailable() -> rpc::Error {
	rpc::Error::retry("phoneCheckUnavailable")
}

/// What Play's `verdict` means for the proof.
pub(super) fn play_finding(verdict: &DeviceIntegrityVerdict) -> Option<DeviceFinding> {
	let reason = if verdict.trusted {
		verdict.review_reason_code?
	} else {
		verdict.reason_code
	};
	Some(DeviceFinding {
		provider: verdict.provider,
		reason,
		refused: !verdict.trusted,
	})
}

/// Proof toward a payout above the review threshold has to come from a phone
/// that meets Play's strong integrity.
async fn requires_strong_integrity(
	connection: &impl Read,
	backend: &Backend,
	action: Id<ActionRow>,
) -> rpc::Result<bool> {
	let funded = name(&RewardPoolStatus::Funded);
	let Some(pool) = RewardPoolRow::query()
		.filter(|row| row.action_id.eq(action) & row.status.eq(funded))
		.first(connection)
		.await
		.map_err(db)?
	else {
		return Ok(false);
	};
	// An amount or threshold that cannot be compared counts as large.
	Ok(verily_shared::payout_needs_person(
		pool.amount_per_payout,
		Some(backend.rewards.review_threshold_atoms),
	) != Some(false))
}

/// Asks Apple about the iPhone whose registered `key` just signed a capture.
///
/// The ban wins over everything else. Without a token, a configured client, or
/// a usable answer from Apple, a person decides.
pub(super) async fn assess_iphone(
	connection: &impl Connection,
	backend: &Backend,
	mut key: AppAttestKeyRow,
	device_check_token: Option<&str>,
) -> rpc::Result<Option<DeviceFinding>> {
	const UNAVAILABLE: Option<DeviceFinding> =
		Some(apple_hold(APPLE_DEVICE_RISK_UNAVAILABLE_REVIEW_CODE));
	let (Some(apple), Some(token)) = (&backend.apple_device_client, device_check_token) else {
		return Ok(UNAVAILABLE);
	};
	let transaction = uuid::Uuid::new_v4().to_string();
	let Ok(bits) = apple.query_bits(token, &transaction, Utc::now()).await else {
		tracing::warn!("Apple DeviceCheck gave no answer; a person will check this proof");
		return Ok(UNAVAILABLE);
	};
	if bits.banned {
		return Ok(Some(DeviceFinding {
			provider: APPLE_PROVIDER,
			reason: DEVICE_BANNED,
			refused: true,
		}));
	}
	refresh_due_receipt(connection, backend, &mut key)
		.await
		.map_err(db)?;
	if bits.review_required {
		return Ok(Some(apple_hold(APPLE_DEVICE_REVIEW_CODE)));
	}
	Ok(match current_risk_metric(&key, Utc::now()) {
		None => UNAVAILABLE,
		Some(metric) if metric >= RISK_METRIC_REVIEW => {
			Some(apple_hold(DEVICE_ACTIVITY_RISK_REVIEW_CODE))
		}
		Some(_) => None,
	})
}

/// The metric from a verified receipt that is not yet due for replacement. An
/// older one says nothing, even when it was low.
fn current_risk_metric(key: &AppAttestKeyRow, now: DateTime<Utc>) -> Option<i64> {
	let live = |at: Option<DateTime<Utc>>| at.is_some_and(|at| now < at);
	key.risk_metric
		.filter(|_| live(key.receipt_not_before) && live(key.receipt_expires_at))
}

/// Refreshes `key`'s receipt with Apple when it is due, and says whether a new
/// one was stored. Anything else leaves the last verified receipt and its
/// metric in place.
///
/// The hour's wait for the next try is written before Apple is asked, so a
/// failure cannot turn into a request on every capture. Captures and the
/// background sweep share this, and only one of them claims each refresh.
pub(crate) async fn refresh_due_receipt(
	connection: &impl Connection,
	backend: &Backend,
	key: &mut AppAttestKeyRow,
) -> Result<bool, DbError> {
	// Match the milliseconds the database keeps, so the claim compares equal.
	let now = Utc::now().trunc_subsecs(3);
	let due = key.receipt_refresh_after.is_none_or(|at| at <= now)
		&& key.receipt_expires_at.is_none_or(|at| now < at);
	if !due
		|| key.receipt_b64.is_none()
		|| backend.app_attest.is_none()
		|| backend.apple_device_client.is_none()
	{
		return Ok(false);
	}
	let retry_at = Some(now + Duration::hours(RECEIPT_RETRY_HOURS));
	let claimed = AppAttestKeyRow::update()
		.filter(|r| {
			r.id.eq(key.id)
				& r.revoked_at.is_null()
				& r.receipt_b64.eq(&key.receipt_b64)
				& r.receipt_refresh_after.eq(key.receipt_refresh_after)
		})
		.set(|r| r.receipt_refresh_after, retry_at)
		.run(connection)
		.await?;
	if claimed != 1 {
		return Ok(false);
	}
	key.receipt_refresh_after = retry_at;
	match fetch_receipt(backend, key).await {
		Some((next, receipt)) => store_refreshed_receipt(connection, key, next, &receipt).await,
		None => Ok(false),
	}
}

/// Apple's next receipt for `key`, only once it verifies: signed under Apple's
/// pinned root, for this app and this key, fresh, and good for some time.
async fn fetch_receipt(
	backend: &Backend,
	key: &AppAttestKeyRow,
) -> Option<(String, AppAttestReceipt)> {
	let app_id = backend.app_attest.as_ref()?.policy.app_id();
	let apple = backend.apple_device_client.as_ref()?;
	let latest = key.receipt_b64.as_deref()?;
	let Ok(next) = apple.refresh_receipt(latest, Utc::now()).await else {
		tracing::warn!("Apple did not refresh an App Attest receipt");
		return None;
	};
	let now = Utc::now();
	let receipt = STANDARD
		.decode(&next)
		.ok()
		.zip(STANDARD.decode(&key.public_key_b64).ok())
		.and_then(|(der, public_key)| {
			backend
				.app_attest_receipts
				.verify(&der, &app_id, &public_key, now, true)
				.ok()
		})
		.filter(|receipt| receipt.not_before > now);
	if receipt.is_none() {
		tracing::warn!("Apple's refreshed App Attest receipt did not verify");
	}
	receipt.map(|receipt| (next, receipt))
}

// The registration and receipt must still match the request sent to Apple.
// Assertions can advance the counter independently while that request is in flight.
async fn store_refreshed_receipt(
	connection: &impl Connection,
	key: &mut AppAttestKeyRow,
	next: String,
	receipt: &AppAttestReceipt,
) -> Result<bool, DbError> {
	let metric = receipt.risk_metric.map(i64::from);
	let changed = AppAttestKeyRow::update()
		.filter(|r| {
			r.id.eq(key.id)
				& r.account_id.eq(key.account_id)
				& r.key_id_hash.eq(key.key_id_hash.as_str())
				& r.public_key_b64.eq(key.public_key_b64.as_str())
				& r.revoked_at.is_null()
				& r.receipt_b64.eq(&key.receipt_b64)
				& r.receipt_refresh_after.eq(key.receipt_refresh_after)
		})
		.set(|r| r.receipt_b64, next.as_str())
		.set(|r| r.receipt_not_before, Some(receipt.not_before))
		.set(|r| r.receipt_refresh_after, Some(receipt.not_before))
		.set(|r| r.receipt_expires_at, Some(receipt.expires_at))
		.set(|r| r.risk_metric, metric)
		.run(connection)
		.await?;
	if changed != 1 {
		return Ok(false);
	}
	key.receipt_b64 = Some(next);
	key.receipt_not_before = Some(receipt.not_before);
	key.receipt_refresh_after = Some(receipt.not_before);
	key.receipt_expires_at = Some(receipt.expires_at);
	key.risk_metric = metric;
	Ok(true)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::schema::NewAppAttestKeyRow;

	#[tokio::test]
	async fn a_refreshed_receipt_keeps_the_counter_and_discards_stale_answers() {
		let db = leptoskit_db::testing::sqlite()
			.await
			.system("test App Attest receipt refresh");
		let email = leptoskit_db::Email::parse("attest@example.com").unwrap();
		let account_id = leptoskit_auth::ensure_verified_email_account(&db, &email)
			.await
			.unwrap();
		let original = NewAppAttestKeyRow {
			account_id,
			key_id_hash: "key-id".into(),
			public_key_b64: "cHVibGlj".into(),
			sign_count: 0,
			receipt_b64: Some("original".into()),
			receipt_not_before: None,
			receipt_refresh_after: None,
			receipt_expires_at: None,
			risk_metric: None,
			revoked_at: None,
		}
		.insert(&db)
		.await
		.unwrap();
		let id = original.id;
		let now = Utc::now().trunc_subsecs(3);
		let answer = AppAttestReceipt {
			created_at: now,
			not_before: now + Duration::days(1),
			expires_at: now + Duration::days(30),
			risk_metric: Some(12),
		};
		let update = || AppAttestKeyRow::update().filter(|r| r.id.eq(id));
		let read = async || AppAttestKeyRow::get(&db, id).await.unwrap();
		let store = async |mut key: AppAttestKeyRow, receipt: &str| {
			store_refreshed_receipt(&db, &mut key, receipt.into(), &answer)
				.await
				.unwrap()
		};

		// An assertion finished while Apple was responding.
		let stale = read().await;
		update().set(|r| r.sign_count, 7).run(&db).await.unwrap();
		assert!(store(original, "fresh").await);
		let fresh = read().await;
		assert_eq!(fresh.receipt_b64.as_deref(), Some("fresh"));
		assert_eq!(fresh.receipt_not_before, Some(answer.not_before));
		assert_eq!(fresh.receipt_refresh_after, Some(answer.not_before));
		assert_eq!(fresh.receipt_expires_at, Some(answer.expires_at));
		assert_eq!(fresh.risk_metric, Some(12));
		assert_eq!(fresh.sign_count, 7);
		assert!(!store(stale, "late").await);

		// Change one input at a time so each stale answer has a single reason to fail.
		update()
			.set(|r| r.receipt_b64, "newer")
			.run(&db)
			.await
			.unwrap();
		assert!(!store(fresh, "late").await);
		let newer = read().await;
		update()
			.set(|r| r.receipt_refresh_after, None)
			.run(&db)
			.await
			.unwrap();
		assert!(!store(newer, "late").await);
		let unclaimed = read().await;
		update()
			.set(|r| r.public_key_b64, "cmVwbGFjZWQ=")
			.run(&db)
			.await
			.unwrap();
		assert!(!store(unclaimed, "late").await);
		let replaced = read().await;
		update()
			.set(|r| r.revoked_at, Some(now))
			.run(&db)
			.await
			.unwrap();
		assert!(!store(replaced, "late").await);
		let revoked = read().await;
		assert_eq!(revoked.receipt_b64.as_deref(), Some("newer"));
		assert_eq!(revoked.receipt_refresh_after, None);
		assert_eq!(revoked.sign_count, 7);
	}
}
