//! Private media uploads: what may be sent, how often, and what is kept.

mod support;

use chrono::Duration;
use chrono::Utc;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Statement;
use leptoskit_db::Value;
use support::*;
use verily_api::ActionFilter;
use verily_api::MediaUploadConfirmed;
use verily_api::MediaUploadPlan;
use verily_api::ProofKind;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::ConfirmMediaUpload;
use verily_app::ops::GetAction;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::RequestMediaUpload;
use verily_app::ops::SubmitMediaProof;
use verily_backend::jobs::run_cleanup_sweeps;
use verily_backend::jobs::run_upload_cleanup_sweep;
use verily_backend::schema::EvidenceUploadReservationRow as Reservation;
use verily_backend::schema::SpokenChallengeRow;
use verily_verification::storage::EvidenceStore;
use verily_verification::storage::LocalEvidenceStorage;

const MIB: i64 = 1024 * 1024;

/// One person part-way through one media proof.
struct Scene {
	world: World,
	ada: Person,
	attempt: String,
	proof: String,
}

impl Scene {
	/// A photo proof, with the camera opened.
	async fn photo() -> Self {
		Self::new("Westminster", ProofKind::Photo).await
	}

	async fn new(title: &str, kind: ProofKind) -> Self {
		let scene = Self::before_capture(title, kind).await;
		scene.open_capture().await;
		scene
	}

	async fn before_capture(title: &str, kind: ProofKind) -> Self {
		Self::on(world().await, title, kind).await
	}

	async fn on(world: World, title: &str, kind: ProofKind) -> Self {
		world.seed().await;
		let ada = world.person("ada@example.com").await;
		let (attempt, proof) = begin(&world, &ada, title, kind).await;
		Self {
			world,
			ada,
			attempt,
			proof,
		}
	}

	async fn open_capture(&self) {
		self.world
			.call(
				&self.ada.identity,
				BeginCapture {
					attempt_id: self.attempt.clone(),
					requirement_id: self.proof.clone(),
				},
			)
			.await
			.unwrap();
	}

	async fn request(
		&self,
		mime: &str,
		byte_length: i64,
	) -> leptoskit_rpc::Result<MediaUploadPlan> {
		self.request_as(&self.ada, mime, byte_length).await
	}

	async fn request_as(
		&self,
		who: &Person,
		mime: &str,
		byte_length: i64,
	) -> leptoskit_rpc::Result<MediaUploadPlan> {
		self.world
			.call(
				&who.identity,
				RequestMediaUpload {
					attempt_id: self.attempt.clone(),
					requirement_id: self.proof.clone(),
					mime_type: mime.to_owned(),
					byte_length,
				},
			)
			.await
	}

	async fn confirm(
		&self,
		plan: &MediaUploadPlan,
		version: &str,
		digest: &str,
	) -> leptoskit_rpc::Result<MediaUploadConfirmed> {
		self.confirm_as(&self.ada, plan, version, digest).await
	}

	async fn confirm_as(
		&self,
		who: &Person,
		plan: &MediaUploadPlan,
		version: &str,
		digest: &str,
	) -> leptoskit_rpc::Result<MediaUploadConfirmed> {
		self.world
			.call(
				&who.identity,
				ConfirmMediaUpload {
					reservation_id: plan.reservation_id.clone(),
					version_id: version.to_owned(),
					expected_sha256_hex: digest.to_owned(),
				},
			)
			.await
	}

	async fn submit(&self, plan: &MediaUploadPlan) -> leptoskit_rpc::Result<()> {
		self.world
			.call(
				&self.ada.identity,
				SubmitMediaProof {
					attempt_id: self.attempt.clone(),
					requirement_id: self.proof.clone(),
					reservation_id: plan.reservation_id.clone(),
				},
			)
			.await
			.map(|_| ())
	}

	fn store(&self) -> &LocalEvidenceStorage {
		let EvidenceStore::Local(store) = self.world.backend.0.evidence_store.as_ref() else {
			panic!("tests store evidence locally");
		};
		store
	}

	/// Stores `bytes` where the plan says, as the phone does. Returns the
	/// version and digest.
	fn put(&self, plan: &MediaUploadPlan, mime: &str, bytes: &[u8]) -> (String, String) {
		let (version, inspection) = self
			.store()
			.put_bytes(&plan.object_key, mime, bytes)
			.unwrap();
		(version, inspection.sha256_digest)
	}

	fn is_stored(&self, plan: &MediaUploadPlan, version: &str) -> bool {
		self.store().read_bytes(&plan.object_key, version).is_ok()
	}

	async fn reservation(&self, plan: &MediaUploadPlan) -> Option<Reservation> {
		let id = Id::from_uuid(plan.reservation_id.parse().unwrap());
		Reservation::query()
			.filter(|row| row.id.eq(id))
			.first(&self.world.db.system("read a reservation in a test"))
			.await
			.unwrap()
	}

	/// `created_at` is the table's own, so `save` leaves it alone.
	async fn age(&self, plan: &MediaUploadPlan, by: Duration) {
		let row = self.reservation(plan).await.unwrap();
		self.world
			.db
			.system("age a reservation in a test")
			.execute(Statement::new(
				"UPDATE evidence_upload_reservations SET created_at = $1 WHERE id = $2",
				vec![
					Value::Timestamp(row.created_at - by),
					Value::Uuid(row.id.uuid()),
				],
			))
			.await
			.unwrap();
	}

	async fn edit(&self, plan: &MediaUploadPlan, change: impl FnOnce(&mut Reservation)) {
		let mut row = self.reservation(plan).await.unwrap();
		change(&mut row);
		row.save(&self.world.db.system("change a reservation in a test"))
			.await
			.unwrap();
	}
}

async fn begin(world: &World, who: &Person, title: &str, kind: ProofKind) -> (String, String) {
	let card = world
		.call(
			&who.identity,
			ListAvailableActions {
				filter: ActionFilter::All,
				latitude: None,
				longitude: None,
			},
		)
		.await
		.unwrap()
		.into_iter()
		.find(|card| card.title.contains(title))
		.unwrap();
	let detail = world
		.call(
			&who.identity,
			GetAction {
				action_id: card.id.clone(),
			},
		)
		.await
		.unwrap();
	let opened = world
		.call(&who.identity, BeginAttempt { action_id: card.id })
		.await
		.unwrap();
	let proof = detail
		.proofs
		.into_iter()
		.find(|proof| proof.kind == kind)
		.unwrap();
	(opened.attempt_id, proof.id)
}

fn length(bytes: &[u8]) -> i64 {
	i64::try_from(bytes.len()).unwrap()
}

#[tokio::test]
async fn a_confirmed_upload_pins_the_measured_version_and_becomes_proof() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request(" IMAGE/JPEG ", length(&bytes)).await.unwrap();
	let folder = format!(
		"action-evidence/recordings/{}/{}/",
		scene.attempt, scene.proof
	);
	assert!(plan.object_key.starts_with(&folder), "{}", plan.object_key);
	assert_eq!(plan.headers, [("content-type".into(), "image/jpeg".into())]);
	let lifetime = plan.expires_at_unix - Utc::now().timestamp();
	assert!((290..=300).contains(&lifetime), "{lifetime}");

	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	let confirmed = scene.confirm(&plan, &version, &digest).await.unwrap();
	assert_eq!(confirmed.version_id, version);
	assert_eq!(confirmed.sha256_hex, digest);
	assert_eq!(confirmed.byte_length, bytes.len() as u64);
	// A lost answer may be asked for again; another version may not.
	assert_eq!(
		scene.confirm(&plan, &version, &digest).await.unwrap(),
		confirmed
	);
	let (newer, newer_digest) = scene.put(&plan, "image/jpeg", b"\xff\xd8\xffnewer");
	assert_conflict(
		scene.confirm(&plan, &newer, &newer_digest).await,
		"uploadAlreadyConfirmed",
	);

	scene.submit(&plan).await.unwrap();
	assert_conflict(
		scene.request("image/jpeg", length(&bytes)).await,
		"proofAlreadySubmitted",
	);
}

#[tokio::test]
async fn only_the_proofs_own_media_within_its_size_is_reserved() {
	let scene = Scene::photo().await;
	for mime in [
		"video/mp4",
		"audio/mp4",
		"image/webp",
		"application/json",
		"text/html",
		"",
	] {
		assert_invalid(scene.request(mime, 12).await, "unsupportedMimeType");
	}
	for size in [i64::MIN, 0, 20 * MIB + 1] {
		assert_invalid(scene.request("image/jpeg", size).await, "invalidByteLength");
	}
	let eve = scene.world.person("eve@example.com").await;
	assert_not_found(scene.request_as(&eve, "image/jpeg", 12).await);
	scene.request("image/jpeg", 20 * MIB).await.unwrap();

	// A place proof has nothing to upload.
	let place = Scene::new("Westminster", ProofKind::Presence).await;
	assert_invalid(place.request("image/jpeg", 12).await, "invalidRequest");
}

#[tokio::test]
async fn one_proof_gets_ten_upload_urls() {
	let scene = Scene::photo().await;
	let first = scene.request("image/jpeg", 100).await.unwrap();
	// The same recording again is the same object; a retake is another.
	let again = scene.request("image/jpeg", 100).await.unwrap();
	assert_eq!(again.reservation_id, first.reservation_id);
	assert_eq!(again.object_key, first.object_key);
	let retake = scene.request("image/jpeg", 101).await.unwrap();
	assert_ne!(retake.object_key, first.object_key);
	for _ in 3..10 {
		scene.request("image/jpeg", 100).await.unwrap();
	}
	for size in [100, 102] {
		assert_conflict(scene.request("image/jpeg", size).await, "uploadLimit");
	}
}

#[tokio::test]
async fn a_day_of_uploads_is_capped_by_count_and_by_size() {
	let scene = Scene::photo().await;
	let plan = scene.request("image/jpeg", 100).await.unwrap();
	let system = scene.world.db.system("fill a day of uploads in a test");
	let row = scene.reservation(&plan).await.unwrap();
	let used = |index: i64, bytes: i64| verily_backend::schema::NewEvidenceUploadReservationRow {
		attempt_id: row.attempt_id,
		participant_id: row.participant_id,
		requirement_id: format!("another-proof-{index}"),
		object_key: format!("action-evidence/test/{index}"),
		mime_type: "image/jpeg".into(),
		max_byte_length: bytes,
		expires_at: Utc::now(),
		confirmed_at: None,
		version_id: None,
		sha256_digest: None,
		byte_length: None,
		url_count: 1,
		check_count: 0,
		check_started_at: None,
	};
	let large = used(0, 500 * MIB - 150).insert(&system).await.unwrap();
	assert_conflict(scene.request("image/jpeg", 51).await, "uploadDailyLimit");
	scene.request("image/jpeg", 50).await.unwrap();
	Reservation::query()
		.filter(|row| row.id.eq(large.id))
		.delete(&system)
		.await
		.unwrap();

	for index in 1..=10 {
		used(index, 1).insert(&system).await.unwrap();
	}
	assert_conflict(scene.request("image/jpeg", 7).await, "uploadDailyLimit");
	// Signing the same recording again reserves nothing new.
	scene.request("image/jpeg", 100).await.unwrap();
}

#[tokio::test]
async fn a_recording_that_needs_a_word_is_not_reserved_without_one() {
	let scene = Scene::before_capture("squats", ProofKind::Video).await;
	assert_invalid(
		scene.request("video/mp4", 100).await,
		"spokenChallengeMissing",
	);
	scene.open_capture().await;
	let bytes = media_fixture("video/mp4");
	let plan = scene.request("video/mp4", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&plan, "video/mp4", &bytes);
	scene.confirm(&plan, &version, &digest).await.unwrap();

	// The word ran out during the upload. It was live when the recording was
	// handed over, so it still counts.
	let system = scene.world.db.system("expire a word in a test");
	let mut word = SpokenChallengeRow::query().one(&system).await.unwrap();
	word.expires_at =
		scene.reservation(&plan).await.unwrap().created_at + Duration::milliseconds(2);
	word.save(&system).await.unwrap();
	// Cleaning up while the file is still sending must not forget the word.
	run_cleanup_sweeps(&scene.world.db).await.unwrap();
	scene.submit(&plan).await.unwrap();
	let word = SpokenChallengeRow::query().one(&system).await.unwrap();
	assert!(word.bound_at.is_some());
}

#[tokio::test]
async fn a_recording_can_be_sent_again_after_its_word_ran_out() {
	let scene = Scene::before_capture("squats", ProofKind::Video).await;
	scene.open_capture().await;
	let bytes = media_fixture("video/mp4");
	let first = scene.request("video/mp4", length(&bytes)).await.unwrap();
	let system = scene.world.db.system("expire a word in a test");
	let mut word = SpokenChallengeRow::query().one(&system).await.unwrap();
	word.expires_at =
		scene.reservation(&first).await.unwrap().created_at + Duration::milliseconds(2);
	word.save(&system).await.unwrap();

	let again = scene.request("video/mp4", length(&bytes)).await.unwrap();
	assert_eq!(again.reservation_id, first.reservation_id);
	// Another recording would have been made without a live word.
	assert_invalid(
		scene.request("video/mp4", length(&bytes) + 1).await,
		"spokenChallengeMissing",
	);
	let (version, digest) = scene.put(&again, "video/mp4", &bytes);
	scene.confirm(&again, &version, &digest).await.unwrap();
	scene.submit(&again).await.unwrap();
}

#[tokio::test]
async fn an_unused_word_is_kept_as_long_as_its_recording_could_be() {
	let scene = Scene::new("squats", ProofKind::Video).await;
	let system = scene.world.db.system("age a word in a test");
	let mut word = SpokenChallengeRow::query().one(&system).await.unwrap();
	for (days, kept) in [(6, 1), (8, 0)] {
		word.expires_at = Utc::now() - Duration::days(days);
		word.save(&system).await.unwrap();
		run_cleanup_sweeps(&scene.world.db).await.unwrap();
		assert_eq!(
			SpokenChallengeRow::query().count(&system).await.unwrap(),
			kept
		);
	}
}

#[tokio::test]
async fn a_file_that_is_not_what_was_reserved_is_refused_and_deleted() {
	let photo = media_fixture("image/jpeg");
	let png = media_fixture("image/png");
	let longer = [photo.as_slice(), b"!"].concat();
	for (stored_type, bytes, claimed) in [
		// A page that calls itself a photo.
		("image/jpeg", &b"<html>not a photo at all</html>"[..], None),
		("image/jpeg", png.as_slice(), None),
		("image/png", photo.as_slice(), None),
		("image/jpeg", longer.as_slice(), Some(photo.len())),
	] {
		let scene = Scene::photo().await;
		let size = i64::try_from(claimed.unwrap_or(bytes.len())).unwrap();
		let plan = scene.request("image/jpeg", size).await.unwrap();
		let (version, digest) = scene.put(&plan, stored_type, bytes);
		assert_invalid(
			scene.confirm(&plan, &version, &digest).await,
			"uploadMismatch",
		);
		assert!(!scene.is_stored(&plan, &version));
		assert_invalid(scene.submit(&plan).await, "uploadNotConfirmed");
	}

	// The phone hashed something else than it sent.
	let scene = Scene::photo().await;
	let plan = scene.request("image/jpeg", length(&photo)).await.unwrap();
	let (version, _) = scene.put(&plan, "image/jpeg", &photo);
	assert_invalid(
		scene.confirm(&plan, &version, &"ab".repeat(32)).await,
		"digestMismatch",
	);
	assert!(!scene.is_stored(&plan, &version));
}

#[tokio::test]
async fn failed_checks_count_and_stop_at_five() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let digest = "ab".repeat(32);
	for checks in 1..=5 {
		assert_invalid(
			scene.confirm(&plan, "v1-missing", &digest).await,
			"uploadNotFound",
		);
		let row = scene.reservation(&plan).await.unwrap();
		assert_eq!(row.check_count, checks);
		assert_eq!(row.check_started_at, None);
	}
	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	assert_conflict(scene.confirm(&plan, &version, &digest).await, "uploadLimit");
}

#[tokio::test]
async fn one_check_runs_at_a_time_and_an_abandoned_one_lapses() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	scene
		.edit(&plan, |row| {
			row.check_count = 1;
			row.check_started_at = Some(Utc::now() - Duration::minutes(9));
		})
		.await;
	assert_conflict(
		scene.confirm(&plan, &version, &digest).await,
		"uploadBeingChecked",
	);
	assert_conflict(
		scene.request("image/jpeg", length(&bytes)).await,
		"uploadBeingChecked",
	);
	scene
		.edit(&plan, |row| {
			row.check_started_at = Some(Utc::now() - Duration::minutes(11));
		})
		.await;
	scene.confirm(&plan, &version, &digest).await.unwrap();
}

#[tokio::test]
async fn two_confirmations_at_once_pin_one_version() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	let (one, two) = tokio::join!(
		scene.confirm(&plan, &version, &digest),
		scene.confirm(&plan, &version, &digest)
	);
	assert!(one.is_ok() || two.is_ok());
	for answer in [one, two] {
		if answer.is_err() {
			assert_conflict(answer, "uploadBeingChecked");
		}
	}
	let row = scene.reservation(&plan).await.unwrap();
	assert_eq!(row.version_id.as_deref(), Some(version.as_str()));
	assert_eq!(row.check_started_at, None);
}

/// Two takes of one proof share its limits, however closely they arrive.
async fn two_takes_at_once_get_one_check(scene: &Scene) {
	let bytes = media_fixture("image/jpeg");
	let retake = [bytes.as_slice(), b"!"].concat();
	let mut plans = Vec::new();
	for take in [&bytes, &retake] {
		let plan = scene.request("image/jpeg", length(take)).await.unwrap();
		let (version, digest) = scene.put(&plan, "image/jpeg", take);
		plans.push((plan, version, digest));
	}
	let confirm = |take: usize| {
		let (plan, version, digest) = &plans[take];
		scene.confirm(plan, version, digest)
	};
	// One check is left, and a single round could miss the moment both ask.
	for _ in 0..20 {
		for ((plan, ..), checks) in plans.iter().zip([4, 0]) {
			scene
				.edit(plan, |row| {
					row.check_count = checks;
					row.confirmed_at = None;
				})
				.await;
		}
		let (one, two) = tokio::join!(confirm(0), confirm(1));
		assert!(one.is_ok() ^ two.is_ok(), "{one:?} {two:?}");
	}
}

#[tokio::test]
async fn two_takes_of_one_proof_share_its_checks() {
	two_takes_at_once_get_one_check(&Scene::photo().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_uploads_test with PostGIS"]
async fn postgres_checks_one_of_two_takes_sent_at_once() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_uploads_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let scene = Scene::on(world_on(db), "Westminster", ProofKind::Photo).await;
	scene.open_capture().await;
	two_takes_at_once_get_one_check(&scene).await;
}

#[tokio::test]
async fn an_upload_outlives_its_url_but_not_its_retention_or_its_owner() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	let eve = scene.world.person("eve@example.com").await;
	assert_not_found(scene.confirm_as(&eve, &plan, &version, &digest).await);

	scene
		.edit(&plan, |row| {
			row.expires_at = Utc::now() - Duration::minutes(1);
		})
		.await;
	scene.age(&plan, Duration::days(8)).await;
	assert_invalid(
		scene.confirm(&plan, &version, &digest).await,
		"uploadExpired",
	);
	scene.age(&plan, Duration::days(-8)).await;
	scene.confirm(&plan, &version, &digest).await.unwrap();
}

/// The sweep may delete the bytes at seven days, whatever was started before.
#[tokio::test]
async fn nothing_starts_on_a_recording_that_is_about_to_be_deleted() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	let nearly = Duration::days(7) - Duration::minutes(30);
	scene.age(&plan, nearly).await;
	assert_invalid(
		scene.confirm(&plan, &version, &digest).await,
		"uploadExpired",
	);
	let again = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	assert_ne!(again.object_key, plan.object_key, "it gets a new place");

	scene.age(&plan, -nearly).await;
	scene.confirm(&plan, &version, &digest).await.unwrap();
	scene.age(&plan, nearly).await;
	assert_invalid(scene.submit(&plan).await, "uploadExpired");
	scene.age(&plan, -nearly).await;
	scene.submit(&plan).await.unwrap();
}

#[tokio::test]
async fn a_recording_from_before_its_window_opened_is_not_proof() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let plan = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&plan, "image/jpeg", &bytes);
	scene.confirm(&plan, &version, &digest).await.unwrap();
	scene.age(&plan, Duration::minutes(10)).await;
	assert_invalid(scene.submit(&plan).await, "captureWindowClosed");
	scene.age(&plan, -Duration::minutes(9)).await;
	scene.submit(&plan).await.unwrap();
}

/// Two photos can have exactly the same size.
#[tokio::test]
async fn a_new_photo_of_the_same_size_is_not_the_one_given_up_before() {
	for since in [Duration::seconds(1), Duration::minutes(10)] {
		let scene = Scene::photo().await;
		let bytes = media_fixture("image/jpeg");
		let given_up = scene.request("image/jpeg", length(&bytes)).await.unwrap();
		let again = scene.request("image/jpeg", length(&bytes)).await.unwrap();
		assert_eq!(again.reservation_id, given_up.reservation_id);
		scene.age(&given_up, since).await;

		scene.open_capture().await;
		let retake = scene.request("image/jpeg", length(&bytes)).await.unwrap();
		assert_ne!(retake.reservation_id, given_up.reservation_id, "{since}");
		let again = scene.request("image/jpeg", length(&bytes)).await.unwrap();
		assert_eq!(again.reservation_id, retake.reservation_id);
		let (version, digest) = scene.put(&again, "image/jpeg", &bytes);
		scene.confirm(&again, &version, &digest).await.unwrap();
		scene.submit(&again).await.unwrap();
	}
}

#[tokio::test]
async fn a_new_recording_of_the_same_size_is_checked_for_its_own_word() {
	let scene = Scene::new("squats", ProofKind::Video).await;
	let bytes = media_fixture("video/mp4");
	let given_up = scene.request("video/mp4", length(&bytes)).await.unwrap();
	let system = scene.world.db.system("expire a word in a test");
	let mut old = SpokenChallengeRow::query().one(&system).await.unwrap();
	old.expires_at =
		scene.reservation(&given_up).await.unwrap().created_at + Duration::milliseconds(1);
	old.save(&system).await.unwrap();
	tokio::time::sleep(std::time::Duration::from_millis(5)).await;

	scene.open_capture().await;
	let retake = scene.request("video/mp4", length(&bytes)).await.unwrap();
	let (version, digest) = scene.put(&retake, "video/mp4", &bytes);
	scene.confirm(&retake, &version, &digest).await.unwrap();
	scene.submit(&retake).await.unwrap();
	let bound = SpokenChallengeRow::query()
		.filter(|word| word.bound_at.is_not_null())
		.one(&system)
		.await
		.unwrap();
	assert_ne!(bound.id, old.id, "the person said the second word");
}

#[tokio::test]
async fn cleanup_deletes_the_bytes_of_every_recording_that_never_became_proof() {
	let scene = Scene::photo().await;
	let bytes = media_fixture("image/jpeg");
	let abandoned = scene.request("image/jpeg", length(&bytes)).await.unwrap();
	let (first, _) = scene.put(&abandoned, "image/jpeg", &bytes);
	let (second, _) = scene.put(&abandoned, "image/jpeg", b"\xff\xd8\xffagain");
	let longer = [bytes.as_slice(), b"!"].concat();
	let used = scene.request("image/jpeg", length(&longer)).await.unwrap();
	let (version, digest) = scene.put(&used, "image/jpeg", &longer);
	scene.confirm(&used, &version, &digest).await.unwrap();
	scene.submit(&used).await.unwrap();

	let sweep = |days: i64| {
		run_upload_cleanup_sweep(
			&scene.world.db,
			&scene.world.backend,
			Utc::now() + Duration::days(days),
		)
	};
	assert_eq!(sweep(6).await.unwrap(), 0);
	assert!(scene.is_stored(&abandoned, &first));

	assert_eq!(sweep(8).await.unwrap(), 1);
	assert!(!scene.is_stored(&abandoned, &first));
	assert!(!scene.is_stored(&abandoned, &second));
	assert!(scene.reservation(&abandoned).await.is_none());
	// Proof is kept or deleted by its own rules, which know about appeals.
	assert!(scene.is_stored(&used, &version));

	// Once they have let it go, the reservation goes too.
	let system = scene.world.db.system("let go of evidence in a test");
	system
		.execute(Statement::new(
			"UPDATE evidence SET storage_path = NULL WHERE storage_path = $1",
			vec![Value::Text(used.object_key.clone())],
		))
		.await
		.unwrap();
	assert_eq!(sweep(8).await.unwrap(), 1);
	assert!(scene.reservation(&used).await.is_none());
}
