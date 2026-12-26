//! Private uploads of video, photo and audio proof.
//!
//! The server names the object, signs one short-lived upload for the exact
//! type and size, then reads what was stored end to end before it can become
//! proof. A confirmed recording is pinned to the version that was read.

use std::time::Duration as StdDuration;

use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Tx;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_api::MediaUploadConfirmed;
use verily_api::MediaUploadPlan;
use verily_api::UPLOAD_ADDRESS_SECONDS;
use verily_shared::ActionRequirementKind;
use verily_shared::MediaEvidenceKind;
use verily_verification::binding::normalize_sha256;
use verily_verification::evidence::Expectation;
use verily_verification::evidence::Seal;
use verily_verification::evidence::max_bytes;
use verily_verification::evidence::media_type;
use verily_verification::evidence::stored_for;
use verily_verification::storage::StorageError;

use super::Backend;
use super::attempts::evidence_for;
use super::attempts::live_word;
use super::attempts::open_attempt;
use super::attempts::unused_window;
use super::backend;
use super::db;
use super::me;
use super::parse_id;
use super::require_active;
use crate::jobs::STANDARD_EVIDENCE_RETENTION_DAYS;
use crate::schema::Attempt;
use crate::schema::EvidenceUploadReservationRow;
use crate::schema::NewEvidenceUploadReservationRow;

const RECORDINGS_PER_DAY: usize = 12;
const BYTES_PER_DAY: i64 = 500 * 1024 * 1024;
/// Enough for a long recording on a poor connection, where a try may take
/// longer than its URL lasts.
const URLS_PER_PROOF: i64 = 10;
const CHECKS_PER_PROOF: i64 = 5;
/// How long a check that stopped halfway blocks the next one.
const CHECK_LEASE_MINUTES: i64 = 10;
/// Ends a slow read before its lease could pass to another check.
const CHECK_LIMIT: StdDuration = StdDuration::from_mins(8);

/// Reserves a private object for one recording and returns a short-lived URL
/// that takes exactly its type and size.
///
/// Asking again for the same recording signs the same object again.
pub async fn request_media_upload(
	cx: &rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	mime_type: String,
	byte_length: i64,
) -> rpc::Result<MediaUploadPlan> {
	let participant = me(cx.context())?;
	let backend = backend(cx.context())?;
	require_active(cx.tx(), participant).await?;
	let (attempt, _action, requirement) =
		open_attempt(cx.tx(), participant, &attempt_id, &requirement_id).await?;
	let kind = media_kind(requirement.kind).ok_or_else(|| rpc::Error::invalid("invalidRequest"))?;
	let media = media_type(&mime_type)
		.filter(|media| media.kind == kind)
		.ok_or_else(|| rpc::Error::invalid("unsupportedMimeType"))?;
	let size = u64::try_from(byte_length)
		.ok()
		.filter(|size| (1..=max_bytes(kind)).contains(size))
		.ok_or_else(|| rpc::Error::invalid("invalidByteLength"))?;
	if evidence_for(cx.tx(), &attempt, &requirement)
		.await?
		.is_some()
	{
		return Err(rpc::Error::conflict("proofAlreadySubmitted"));
	}

	let now = Utc::now();
	let requirement_key = requirement.id.to_string();
	let window = unused_window(cx.tx(), &attempt, &requirement_key, now).await?;
	let same = same_recording(
		recordings(cx.tx(), attempt.id, &requirement_key).await?,
		media.content_type,
		byte_length,
		window.map(|window| window.opened_at),
		now,
	)?;
	// Proof without the live word is refused later, so refuse it before the
	// phone sends the whole recording. One that was reserved in time still
	// counts when it's sent again after the word ran out.
	if same.is_none()
		&& requirement.spoken_challenge_required
		&& live_word(cx.tx(), &attempt, &requirement_key, now)
			.await?
			.is_none()
	{
		return Err(rpc::Error::invalid("spokenChallengeMissing"));
	}
	let object_key = if let Some(row) = &same {
		row.object_key.clone()
	} else {
		require_daily_room(cx.tx(), participant, byte_length, now).await?;
		Expectation::new(
			&attempt.id.to_string(),
			&requirement_key,
			&Uuid::new_v4().to_string(),
			media.content_type,
			size,
		)
		.map_err(|_| rpc::Error::invalid("invalidRequest"))?
		.storage_path
	};
	let signed = backend
		.evidence_store
		.presign_put(
			&object_key,
			media.content_type,
			size,
			now,
			UPLOAD_ADDRESS_SECONDS,
		)
		.map_err(|_| rpc::Error::retry("storageUnavailable"))?;
	let row = if let Some(mut row) = same {
		row.url_count += 1;
		row.expires_at = signed.expires_at;
		row.check_started_at = None;
		row.save(cx.tx()).await.map_err(db)?;
		row
	} else {
		NewEvidenceUploadReservationRow {
			attempt_id: attempt.id,
			participant_id: participant,
			requirement_id: requirement_key,
			object_key,
			mime_type: media.content_type.to_owned(),
			max_byte_length: byte_length,
			expires_at: signed.expires_at,
			confirmed_at: None,
			version_id: None,
			sha256_digest: None,
			byte_length: None,
			url_count: 1,
			check_count: 0,
			check_started_at: None,
		}
		.insert(cx.tx())
		.await
		.map_err(db)?
	};

	Ok(MediaUploadPlan {
		reservation_id: row.id.to_string(),
		object_key: signed.object_key,
		upload_url: signed.upload_url,
		headers: signed.headers.into_iter().collect(),
		expires_at_unix: signed.expires_at.timestamp(),
	})
}

/// The recording this request sends again, if it is one, while the proof still
/// has a URL left.
///
/// A new recording can have the size of one that was given up in an earlier
/// window. That one's reservation is too old to become proof, so only what was
/// reserved since the window `opened` counts. The server set both times, so
/// they need no tolerance for the phone's clock.
fn same_recording(
	recordings: Vec<EvidenceUploadReservationRow>,
	content_type: &str,
	byte_length: i64,
	opened: Option<DateTime<Utc>>,
	now: DateTime<Utc>,
) -> rpc::Result<Option<EvidenceUploadReservationRow>> {
	if recordings.iter().any(|row| is_being_checked(row, now)) {
		return Err(rpc::Error::conflict("uploadBeingChecked"));
	}
	if recordings.iter().map(|row| row.url_count).sum::<i64>() >= URLS_PER_PROOF {
		return Err(rpc::Error::conflict("uploadLimit"));
	}
	Ok(recordings.into_iter().find(|row| {
		row.confirmed_at.is_none()
			&& row.mime_type == content_type
			&& row.max_byte_length == byte_length
			&& opened.is_none_or(|opened| row.created_at >= opened)
			&& !is_expired(row, now)
	}))
}

/// Reads the uploaded version end to end, checks it is the file that was
/// reserved, and pins it.
///
/// An action, because a failed check must still count and a large read cannot
/// hold a transaction open. Bytes that can never become proof are deleted.
pub async fn confirm_media_upload(
	cx: &rpc::ActionCx,
	reservation_id: String,
	version_id: String,
	expected_sha256_hex: String,
) -> rpc::Result<MediaUploadConfirmed> {
	let participant = me(cx.context())?;
	let handle = cx
		.context()
		.get::<super::BackendHandle>()
		.cloned()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	let id = Id::<EvidenceUploadReservationRow>::from_uuid(parse_id(&reservation_id)?);
	let digest =
		normalize_sha256(&expected_sha256_hex).map_err(|_| rpc::Error::invalid("invalidDigest"))?;
	let version = version_id.trim().to_owned();
	let system = handle
		.0
		.db
		.as_ref()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?
		.system("check an uploaded recording");

	let row = match claim(&system, participant, id, &digest, &version).await? {
		Claim::Confirmed(confirmed) => return Ok(confirmed),
		Claim::Check(row) => row,
	};
	// A phone that hangs up must not leave the check claimed, so it runs to
	// its end on its own.
	tokio::spawn(async move { check(&system, &handle.0, &row, &digest, &version).await })
		.await
		.map_err(|_| rpc::Error::retry("storageUnavailable"))?
}

enum Claim {
	/// This exact version was pinned before; asking again changes nothing.
	Confirmed(MediaUploadConfirmed),
	Check(EvidenceUploadReservationRow),
}

async fn claim(
	system: &Db,
	participant: Id<AuthAccount>,
	id: Id<EvidenceUploadReservationRow>,
	digest: &str,
	version: &str,
) -> rpc::Result<Claim> {
	system
		.transaction(async |tx| {
			require_active(tx, participant).await?;
			let attempt = own_reservation(tx, participant, id).await?.attempt_id;
			// The limits below cover every recording of one proof, so the
			// checks of an attempt are claimed one after another.
			lock_attempt(tx, attempt).await?;
			let row = own_reservation(tx, participant, id).await?;
			claim_locked(tx, row, digest, version).await
		})
		.await
}

async fn own_reservation(
	connection: &impl Read,
	participant: Id<AuthAccount>,
	id: Id<EvidenceUploadReservationRow>,
) -> rpc::Result<EvidenceUploadReservationRow> {
	EvidenceUploadReservationRow::query()
		.filter(|row| row.id.eq(id) & row.participant_id.eq(participant))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

/// SQLite holds its write lock from the start of a transaction, so only
/// Postgres has a row to lock.
async fn lock_attempt(tx: &Tx, attempt: Id<Attempt>) -> rpc::Result<()> {
	if tx.dialect() == Dialect::Postgres {
		Statement::new(
			"SELECT id FROM attempts WHERE id = $1 FOR UPDATE",
			vec![Value::Uuid(attempt.uuid())],
		)
		.reads::<Attempt>()
		.fetch(tx)
		.await
		.map_err(db)?;
	}
	Ok(())
}

async fn claim_locked(
	tx: &Tx,
	mut row: EvidenceUploadReservationRow,
	digest: &str,
	version: &str,
) -> rpc::Result<Claim> {
	if row.confirmed_at.is_some() {
		return if row.sha256_digest.as_deref() == Some(digest)
			&& row.version_id.as_deref() == Some(version)
		{
			Ok(Claim::Confirmed(confirmed(&row, version, digest)))
		} else {
			Err(rpc::Error::conflict("uploadAlreadyConfirmed"))
		};
	}
	open_attempt(
		tx,
		row.participant_id,
		&row.attempt_id.to_string(),
		&row.requirement_id,
	)
	.await?;
	let now = Utc::now();
	// The URL may have run out while the file was still sending. The stored
	// bytes count until they are deleted.
	if is_expired(&row, now) {
		return Err(rpc::Error::invalid("uploadExpired"));
	}
	let recordings = recordings(tx, row.attempt_id, &row.requirement_id).await?;
	if recordings.iter().any(|row| is_being_checked(row, now)) {
		return Err(rpc::Error::conflict("uploadBeingChecked"));
	}
	if recordings.iter().map(|row| row.check_count).sum::<i64>() >= CHECKS_PER_PROOF {
		return Err(rpc::Error::conflict("uploadLimit"));
	}
	row.check_count += 1;
	row.check_started_at = Some(now);
	row.save(tx).await.map_err(db)?;
	Ok(Claim::Check(row))
}

async fn check(
	system: &Db,
	backend: &Backend,
	row: &EvidenceUploadReservationRow,
	digest: &str,
	version: &str,
) -> rpc::Result<MediaUploadConfirmed> {
	let sealed = tokio::time::timeout(CHECK_LIMIT, inspect(backend, row, digest, version))
		.await
		.unwrap_or_else(|_| Err(rpc::Error::retry("storageUnavailable")));
	let id = row.id;
	let held = row.check_count;
	let update = EvidenceUploadReservationRow::update()
		.filter(|row| {
			row.id.eq(id)
				& row.confirmed_at.is_null()
				& row.check_count.eq(held)
				& row.check_started_at.is_not_null()
		})
		.set(|row| row.check_started_at, None::<DateTime<Utc>>);
	match sealed {
		Ok(seal) => {
			let pinned = update
				.set(|row| row.confirmed_at, Some(Utc::now()))
				.set(|row| row.version_id, Some(seal.storage_version_id))
				.set(|row| row.sha256_digest, Some(seal.sha256_digest))
				.set(|row| row.byte_length, Some(row.max_byte_length))
				.run(system)
				.await
				.map_err(db)?;
			if pinned == 1 {
				Ok(confirmed(row, version, digest))
			} else {
				Err(rpc::Error::conflict("uploadBeingChecked"))
			}
		}
		Err(error) => {
			if let Err(error) = update.run(system).await {
				tracing::warn!(%error, "an upload check was not released; it lapses by itself");
			}
			Err(error)
		}
	}
}

async fn inspect(
	backend: &Backend,
	row: &EvidenceUploadReservationRow,
	digest: &str,
	version: &str,
) -> rpc::Result<Seal> {
	let expected = expectation(row).ok_or_else(|| rpc::Error::not_found("uploadNotFound"))?;
	let inspection = backend
		.evidence_store
		.inspect_version(&row.object_key, version)
		.await
		.map_err(|error| match error {
			StorageError::NotFound | StorageError::InvalidKey => {
				rpc::Error::invalid("uploadNotFound")
			}
			error => {
				tracing::warn!(%error, "an uploaded recording could not be read");
				rpc::Error::retry("storageUnavailable")
			}
		})?;
	let refused = if inspection.sha256_digest.eq_ignore_ascii_case(digest) {
		match backend
			.verification
			.seal_stored_evidence(&expected, &inspection)
		{
			Ok(seal) => return Ok(seal),
			Err(_) => "uploadMismatch",
		}
	} else {
		"digestMismatch"
	};
	if let Err(error) = backend
		.evidence_store
		.delete_version(&row.object_key, version)
		.await
	{
		tracing::warn!(%error, "a refused recording is left for the cleanup sweep");
	}
	Err(rpc::Error::invalid(refused))
}

/// What the stored object must be, from the reservation alone. One reserved
/// before the path lost its account folder keeps the path it was given.
fn expectation(row: &EvidenceUploadReservationRow) -> Option<Expectation> {
	let (_, file) = row.object_key.rsplit_once('/')?;
	let (recording, _) = file.split_once('.')?;
	let (attempt, requirement) = (row.attempt_id.to_string(), &row.requirement_id);
	let mut expected = Expectation::new(
		&attempt,
		requirement,
		recording,
		&row.mime_type,
		u64::try_from(row.max_byte_length).ok()?,
	)
	.ok()?;
	if !stored_for(&row.object_key, &attempt, requirement)
		|| !expected.storage_path.ends_with(&format!("/{file}"))
	{
		return None;
	}
	expected.storage_path.clone_from(&row.object_key);
	Some(expected)
}

fn confirmed(
	row: &EvidenceUploadReservationRow,
	version: &str,
	digest: &str,
) -> MediaUploadConfirmed {
	MediaUploadConfirmed {
		reservation_id: row.id.to_string(),
		version_id: version.to_owned(),
		sha256_hex: digest.to_owned(),
		byte_length: u64::try_from(row.max_byte_length).unwrap_or_default(),
	}
}

async fn recordings(
	connection: &impl Read,
	attempt: Id<Attempt>,
	requirement_key: &str,
) -> rpc::Result<Vec<EvidenceUploadReservationRow>> {
	EvidenceUploadReservationRow::query()
		.filter(|row| {
			row.attempt_id.eq(attempt) & row.requirement_id.eq(requirement_key.to_owned())
		})
		.all(connection)
		.await
		.map_err(db)
}

async fn require_daily_room(
	connection: &impl Connection,
	participant: Id<AuthAccount>,
	byte_length: i64,
	now: DateTime<Utc>,
) -> rpc::Result<()> {
	let recent = EvidenceUploadReservationRow::query()
		.filter(|row| {
			row.participant_id.eq(participant) & row.created_at.gt(now - Duration::days(1))
		})
		.all(connection)
		.await
		.map_err(db)?;
	let reserved = recent.iter().map(|row| row.max_byte_length).sum::<i64>();
	if recent.len() >= RECORDINGS_PER_DAY || reserved + byte_length > BYTES_PER_DAY {
		return Err(rpc::Error::conflict("uploadDailyLimit"));
	}
	Ok(())
}

fn is_being_checked(row: &EvidenceUploadReservationRow, now: DateTime<Utc>) -> bool {
	row.check_started_at
		.is_some_and(|started| started > now - Duration::minutes(CHECK_LEASE_MINUTES))
}

/// Whether it is too late to use a recording that never became proof. That is
/// an hour before the cleanup sweep may delete it, so an upload, a check or a
/// submission that starts in time still finds its bytes.
pub(super) fn is_expired(row: &EvidenceUploadReservationRow, now: DateTime<Utc>) -> bool {
	row.created_at + Duration::days(STANDARD_EVIDENCE_RETENTION_DAYS) - Duration::hours(1) < now
}

const fn media_kind(kind: ActionRequirementKind) -> Option<MediaEvidenceKind> {
	match kind {
		ActionRequirementKind::Video => Some(MediaEvidenceKind::Video),
		ActionRequirementKind::Photo => Some(MediaEvidenceKind::Photo),
		ActionRequirementKind::Audio => Some(MediaEvidenceKind::Audio),
		_ => None,
	}
}
