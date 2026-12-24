//! What Apple and Google say about a phone decides whether its proof is
//! refused, waits for a person, or goes on to the ordinary checks.
//!
//! Every test goes through the operations the app calls. Only Apple's and
//! Google's own answers are faked.

#[path = "support/platforms.rs"]
mod platforms;
mod support;

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::Duration;
use chrono::Utc;
use leptoskit_db::Db;
use platforms::AndroidAuthority;
use platforms::FakeApple;
use platforms::FakeGoogle;
use platforms::Iphone;
use platforms::Outage;
use platforms::ReceiptFault;
use support::*;
use verily_api::ActionFilter;
use verily_api::AttemptOutcome;
use verily_api::AttemptStatus;
use verily_api::AttestationReceipt;
use verily_api::CaptureWindow;
use verily_api::StoredProof;
use verily_app::ops::BeginAppAttestRegistration;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::GetAction;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::RegisterAppAttestKey;
use verily_app::ops::ResolveAppeal;
use verily_app::ops::ReviewAttempt;
use verily_app::ops::SubmitAppeal;
use verily_app::ops::SubmitDeviceAttestation;
use verily_backend::Attempt;
use verily_backend::Evidence;
use verily_backend::jobs::run_app_attest_receipt_refresh_sweep;
use verily_backend::jobs::run_cleanup_sweeps;
use verily_backend::jobs::run_evidence_verification_sweep;
use verily_backend::schema::AppAttestChallengeRow;
use verily_backend::schema::AppAttestKeyRow;
use verily_backend::schema::CaptureWindowRow;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::NewEvidenceDecision;
use verily_rewards::schema::RewardPayoutRow;
use verily_verification::app_attest::AppleDeviceBits;

/// The seeded actions with one recorded proof each.
const REWARDED: (&str, &str) = ("book market", "audio/mp4");
const UNREWARDED: (&str, &str) = ("Speakers' Corner", "video/mp4");
/// What the rewarded one pays, in atoms.
const PAYOUT: i64 = 1_000_000;
/// A `DeviceCheck` token as the app sends it.
const TOKEN: &str = "ZGV2aWNlLXRva2Vu";

/// One proof the server has stored and is waiting to see signed.
struct Capture {
	who: Person,
	attempt: String,
	requirement: String,
	challenge: String,
	digest: String,
	evidence: Evidence,
}

impl Capture {
	async fn new(world: &World, who: &Person, (title, mime): (&str, &str)) -> Self {
		let cards = world
			.call(
				&who.identity,
				ListAvailableActions {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				},
			)
			.await
			.unwrap();
		let card = cards
			.into_iter()
			.find(|card| card.title.contains(title))
			.unwrap();
		let action = world
			.call(&who.identity, GetAction { action_id: card.id })
			.await
			.unwrap();
		let requirement = action.proofs[0].id.clone();
		let attempt = world
			.call(
				&who.identity,
				BeginAttempt {
					action_id: action.id,
				},
			)
			.await
			.unwrap()
			.attempt_id;
		let window = world
			.call(
				&who.identity,
				BeginCapture {
					attempt_id: attempt.clone(),
					requirement_id: requirement.clone(),
				},
			)
			.await
			.unwrap();
		world
			.submit_review_media(who, &attempt, &requirement, mime)
			.await;
		let evidence = Evidence::query()
			.filter(|row| row.requirement_key.eq(requirement.as_str()))
			.order_by(|row| row.id.desc())
			.first(&system(world))
			.await
			.unwrap()
			.unwrap();
		assert_eq!(evidence.attempt_id.to_string(), attempt);
		Self {
			who: who.clone(),
			attempt,
			requirement,
			challenge: window.challenge,
			digest: evidence.sha256_digest.clone().unwrap(),
			evidence,
		}
	}

	fn request_hash(&self) -> String {
		verily_shared::capture_integrity_request_hash(
			&self.attempt,
			&self.requirement,
			&self.challenge,
			&self.digest,
		)
		.unwrap()
	}

	fn manifest(&self) -> Vec<u8> {
		verily_shared::capture_provenance_manifest(
			&self.attempt,
			&self.requirement,
			&self.request_hash(),
			&self.digest,
		)
		.unwrap()
	}

	fn submission(&self, platform: &str, payload_b64: String) -> SubmitDeviceAttestation {
		SubmitDeviceAttestation {
			attempt_id: self.attempt.clone(),
			requirement_id: self.requirement.clone(),
			challenge: self.challenge.clone(),
			digest_hex: self.digest.clone(),
			platform: platform.to_owned(),
			payload_b64,
			manifest_b64: None,
			signature_b64: None,
			key_id_b64: None,
			integrity_token: None,
			device_check_token: None,
		}
	}

	/// What the app sends for an iPhone that signed `token` with the proof.
	fn iphone_submission(
		&self,
		phone: &Iphone,
		counter: u32,
		token: Option<&str>,
	) -> SubmitDeviceAttestation {
		let manifest = self.manifest();
		let signed = token.map_or_else(
			|| manifest.clone(),
			|token| verily_shared::app_attest_device_client_data(&manifest, token),
		);
		SubmitDeviceAttestation {
			key_id_b64: Some(phone.key_id_b64.clone()),
			device_check_token: token.map(str::to_owned),
			..self.submission("ios", phone.assertion(&signed, counter))
		}
	}

	/// What the app sends for an Android phone that Play gave `token`.
	fn android_submission(&self, token: Option<String>) -> SubmitDeviceAttestation {
		let challenge =
			verily_shared::capture_key_attestation_challenge(&self.challenge, &self.attempt)
				.unwrap();
		let manifest = self.manifest();
		let capture = AndroidAuthority::new().sign(&challenge, &manifest);
		SubmitDeviceAttestation {
			manifest_b64: Some(STANDARD.encode(manifest)),
			signature_b64: Some(capture.signature_b64),
			integrity_token: token,
			..self.submission("android", capture.payload_b64)
		}
	}

	/// Google cannot be asked, so the app is told to send the same proof again.
	async fn assert_phone_check_unavailable(&self, world: &World, token: Option<String>) {
		let answer = world
			.call(&self.who.identity, self.android_submission(token))
			.await;
		assert!(
			matches!(&answer, Err(leptoskit_rpc::Error::Retry(code)) if code == "phoneCheckUnavailable"),
			"{answer:?}"
		);
	}

	async fn send(&self, world: &World, submission: SubmitDeviceAttestation) -> bool {
		let AttestationReceipt { bound } =
			world.call(&self.who.identity, submission).await.unwrap();
		bound
	}

	/// Records what an automatic content check decided.
	async fn content(&self, world: &World, status: &str) {
		NewEvidenceDecision {
			evidence_id: self.evidence.id,
			status: status.to_owned(),
			verifier_type: "openrouter-single-model".to_owned(),
			reason_code: match status {
				"accepted" => "media_requirements_met",
				_ => "media_requirements_not_met",
			}
			.to_owned(),
			summary: "Content checked.".to_owned(),
			reviewed_by: None,
		}
		.insert(&system(world))
		.await
		.unwrap();
	}

	async fn decisions(&self, world: &World) -> Vec<(String, String, String)> {
		EvidenceDecision::query()
			.filter(|row| row.evidence_id.eq(self.evidence.id))
			.order_by(|row| row.created_at.desc())
			.order_by(|row| row.id.desc())
			.all(&system(world))
			.await
			.unwrap()
			.into_iter()
			.map(|row| (row.status, row.verifier_type, row.reason_code))
			.collect()
	}

	async fn assert_decided(&self, world: &World, status: &str, verifier: &str, reason: &str) {
		assert_eq!(
			self.decisions(world).await[0],
			(status.to_owned(), verifier.to_owned(), reason.to_owned())
		);
	}

	async fn provenance(&self, world: &World) -> String {
		Evidence::get(&system(world), self.evidence.id)
			.await
			.unwrap()
			.provenance_level
	}

	async fn outcome(&self, world: &World) -> AttemptOutcome {
		world
			.call(
				&self.who.identity,
				CompleteAttempt {
					attempt_id: self.attempt.clone(),
				},
			)
			.await
			.unwrap()
	}

	async fn complete(&self, world: &World) -> AttemptStatus {
		self.outcome(world).await.status
	}

	/// What `who` gets for starting this capture again.
	async fn begin(
		&self,
		world: &World,
		who: &Person,
	) -> Result<CaptureWindow, leptoskit_rpc::Error> {
		world
			.call(
				&who.identity,
				BeginCapture {
					attempt_id: self.attempt.clone(),
					requirement_id: self.requirement.clone(),
				},
			)
			.await
	}

	/// The proof the action leads back to when the person opens it again.
	async fn reopen(&self, world: &World) -> String {
		let attempt = Attempt::get(&system(world), self.evidence.attempt_id)
			.await
			.unwrap();
		let opened = world
			.call(
				&self.who.identity,
				BeginAttempt {
					action_id: attempt.action_id.to_string(),
				},
			)
			.await
			.unwrap();
		assert_eq!(opened.attempt_id, self.attempt);
		opened.requirement_id
	}
}

fn system(world: &World) -> Db {
	world.db.system("read and set up device risk in a test")
}

async fn iphone_world() -> (World, Arc<FakeApple>) {
	let apple = FakeApple::new();
	let mut world = world().await;
	let backend = Arc::get_mut(&mut world.backend.0).unwrap();
	backend.app_attest = Some(apple.authority().verifier());
	backend.app_attest_receipts = apple.authority().receipt_verifier();
	backend.apple_device_client = Some(apple.clone());
	world.seed().await;
	(world, apple)
}

/// Registers the phone `seed` names to `who`, as the app does before a first
/// capture. `None` when the server refused it.
async fn register(
	world: &World,
	apple: &FakeApple,
	who: &Person,
	seed: &str,
	fault: Option<ReceiptFault>,
) -> Option<Iphone> {
	let challenge = world
		.call(&who.identity, BeginAppAttestRegistration {})
		.await
		.unwrap();
	let phone = apple.authority().attest(seed, &challenge.nonce, fault);
	let attempt = || RegisterAppAttestKey {
		challenge_id: challenge.challenge_id.clone(),
		key_id_b64: phone.key_id_b64.clone(),
		attestation_object_b64: phone.attestation_b64.clone(),
	};
	let registered = world
		.call(&who.identity, attempt())
		.await
		.unwrap()
		.registered;
	// Whatever the answer was, the challenge is spent.
	assert_invalid(
		world.call(&who.identity, attempt()).await,
		"challengeExpired",
	);
	registered.then_some(phone)
}

async fn iphone_capture(world: &World, apple: &FakeApple) -> (Capture, Iphone) {
	let ada = world.person("ada@example.com").await;
	let phone = register(world, apple, &ada, "ada's iphone", None)
		.await
		.unwrap();
	(Capture::new(world, &ada, REWARDED).await, phone)
}

async fn stored_key(world: &World) -> AppAttestKeyRow {
	AppAttestKeyRow::query().one(&system(world)).await.unwrap()
}

#[tokio::test]
async fn a_banned_iphone_is_refused_and_an_appeal_cannot_waive_it() {
	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	capture.content(&world, "accepted").await;
	// The ban wins over the review flag beside it.
	apple.set(|state| {
		state.bits = AppleDeviceBits {
			banned: true,
			review_required: true,
		};
	});

	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
			.await
	);
	capture
		.assert_decided(
			&world,
			"rejected",
			"apple-app-attest",
			"capture_device_banned",
		)
		.await;
	assert_eq!(capture.complete(&world).await, AttemptStatus::Rejected);
	assert_eq!(
		RewardPayoutRow::query()
			.count(&system(&world))
			.await
			.unwrap(),
		0
	);

	let appeal = world
		.call(
			&capture.who.identity,
			SubmitAppeal {
				attempt_id: capture.attempt.clone(),
				reason: "I said hello at the market.".into(),
			},
		)
		.await
		.unwrap();
	let reviewer = world.person("reviewer@example.com").await;
	world.grant_reviewer(&reviewer).await;
	assert_conflict(
		world
			.call(
				&reviewer.identity,
				ResolveAppeal {
					appeal_id: appeal.id,
					overturn: true,
					note: "The recording looks fine.".into(),
				},
			)
			.await,
		"reviewClosed",
	);
}

#[tokio::test]
async fn an_iphone_apple_flags_or_cannot_vouch_for_waits_for_a_person() {
	type Change = fn(&mut platforms::AppleState);
	let cases: [(&str, Change); 10] = [
		("apple_device_review", |s| s.bits.review_required = true),
		("device_activity_risk", |s| s.metric = 10),
		("apple_device_risk_unavailable", |s| {
			s.bits_unavailable = true;
		}),
		("apple_device_risk_unavailable", |s| {
			s.receipt_unavailable = true;
		}),
		("apple_device_risk_unavailable", |s| {
			s.receipt_fault = Some(ReceiptFault::WrongSigner);
		}),
		("apple_device_risk_unavailable", |s| {
			s.receipt_fault = Some(ReceiptFault::WrongApp);
		}),
		("apple_device_risk_unavailable", |s| {
			s.receipt_fault = Some(ReceiptFault::WrongKey);
		}),
		("apple_device_risk_unavailable", |s| {
			s.receipt_fault = Some(ReceiptFault::NoWindow);
		}),
		("apple_device_risk_unavailable", |s| {
			s.receipt_fault = Some(ReceiptFault::Garbage);
		}),
		// The operator's flag still names the reason when the receipt fails too.
		("apple_device_review", |s| {
			s.bits.review_required = true;
			s.receipt_unavailable = true;
		}),
	];
	for (reason, change) in cases {
		let (world, apple) = iphone_world().await;
		let (capture, phone) = iphone_capture(&world, &apple).await;
		capture.content(&world, "accepted").await;
		apple.set(change);

		assert!(
			capture
				.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
				.await
		);
		capture
			.assert_decided(&world, "manual_review", "apple-app-attest", reason)
			.await;
		assert_eq!(
			capture.provenance(&world).await,
			"secure_enclave_attested",
			"{reason}"
		);
		assert_eq!(
			capture.complete(&world).await,
			AttemptStatus::PendingReview,
			"{reason}"
		);

		let reviewer = world.person("reviewer@example.com").await;
		world.grant_reviewer(&reviewer).await;
		world
			.call(
				&reviewer.identity,
				ReviewAttempt {
					review_id: capture.evidence.id.to_string(),
					accept: true,
					note: "Heard the word at the market.".into(),
				},
			)
			.await
			.unwrap();
		assert_eq!(capture.complete(&world).await, AttemptStatus::Verified);
	}
}

#[tokio::test]
async fn an_iphone_without_a_token_waits_for_a_person_and_apple_is_not_asked() {
	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	capture.content(&world, "accepted").await;
	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, None))
			.await
	);
	capture
		.assert_decided(
			&world,
			"manual_review",
			"apple-app-attest",
			"apple_device_risk_unavailable",
		)
		.await;
	assert_eq!(capture.complete(&world).await, AttemptStatus::PendingReview);
	assert_eq!(
		apple.state.lock().unwrap().queried_tokens,
		Vec::<String>::new()
	);
}

#[tokio::test]
async fn a_server_without_an_apple_key_holds_every_iphone_proof() {
	let (mut world, apple) = iphone_world().await;
	Arc::get_mut(&mut world.backend.0)
		.unwrap()
		.apple_device_client = None;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	capture.content(&world, "accepted").await;
	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
			.await
	);
	assert_eq!(capture.complete(&world).await, AttemptStatus::PendingReview);
	assert_eq!(
		run_app_attest_receipt_refresh_sweep(&world.db, &world.backend)
			.await
			.unwrap(),
		0
	);
}

#[tokio::test]
async fn a_clear_iphone_leaves_the_decision_to_the_ordinary_checks() {
	let (world, apple) = iphone_world().await;
	apple.set(|state| state.metric = 9);
	let (capture, phone) = iphone_capture(&world, &apple).await;
	capture.content(&world, "accepted").await;
	let before = capture.decisions(&world).await;

	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
			.await
	);
	assert_eq!(capture.decisions(&world).await, before);
	assert_eq!(capture.complete(&world).await, AttemptStatus::Verified);
	{
		let state = apple.state.lock().unwrap();
		assert_eq!(state.queried_tokens, [TOKEN]);
		assert_eq!(state.refreshes, 1);
	}
	let key = stored_key(&world).await;
	assert_eq!(key.sign_count, 1);
	assert_eq!(key.risk_metric, Some(9));
	assert_eq!(key.receipt_refresh_after, key.receipt_not_before);
	assert!(key.receipt_not_before.is_some_and(|at| at > Utc::now()));

	// The receipt is not due again, so the next capture relies on it.
	let next = Capture::new(&world, &capture.who, UNREWARDED).await;
	assert!(
		next.send(&world, next.iphone_submission(&phone, 2, Some(TOKEN)))
			.await
	);
	assert_eq!(apple.state.lock().unwrap().refreshes, 1);
	assert_eq!(next.decisions(&world).await.len(), 1);
}

#[tokio::test]
async fn a_token_the_iphone_did_not_sign_is_refused_before_apple_is_asked() {
	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	let signed = || capture.iphone_submission(&phone, 1, Some(TOKEN));
	for token in [
		None,
		Some("YW5vdGhlciBwaG9uZQ=="),
		Some(""),
		Some("not base64!"),
	] {
		let swapped = SubmitDeviceAttestation {
			device_check_token: token.map(str::to_owned),
			..signed()
		};
		assert!(!capture.send(&world, swapped).await, "{token:?}");
	}
	// Signing over a malformed token does not make it one.
	let malformed = capture.iphone_submission(&phone, 1, Some("not base64!"));
	assert!(!capture.send(&world, malformed).await);
	assert_eq!(
		apple.state.lock().unwrap().queried_tokens,
		Vec::<String>::new()
	);
	assert_eq!(capture.provenance(&world).await, "basic");
	assert_eq!(stored_key(&world).await.sign_count, 0);

	assert!(capture.send(&world, signed()).await);
}

#[tokio::test]
async fn a_review_flag_never_reopens_proof_that_was_already_refused() {
	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	capture.content(&world, "rejected").await;
	apple.set(|state| state.bits.review_required = true);
	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
			.await
	);
	assert_eq!(capture.decisions(&world).await[0].0, "rejected");
	assert_eq!(capture.complete(&world).await, AttemptStatus::Rejected);
}

#[tokio::test]
async fn a_held_proof_is_not_picked_up_by_the_automatic_check() {
	for flagged in [false, true] {
		let (world, apple) = iphone_world().await;
		let (capture, phone) = iphone_capture(&world, &apple).await;
		apple.set(|state| state.bits.review_required = flagged);
		assert!(
			capture
				.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
				.await
		);
		let before = capture.decisions(&world).await;
		Box::pin(run_evidence_verification_sweep(&world.db, &world.backend))
			.await
			.unwrap();
		let after = capture.decisions(&world).await;
		// The queued check answers for the clear phone, and only for that one.
		assert_eq!(after == before, flagged);
	}
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_last_receipt_and_waits_an_hour() {
	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	let original = stored_key(&world).await;
	apple.set(|state| state.receipt_fault = Some(ReceiptFault::WrongSigner));
	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
			.await
	);
	let sweep = async || {
		run_app_attest_receipt_refresh_sweep(&world.db, &world.backend)
			.await
			.unwrap()
	};
	let key = stored_key(&world).await;
	assert_eq!(key.receipt_b64, original.receipt_b64);
	assert_eq!(key.receipt_not_before, original.receipt_not_before);
	assert_eq!(key.receipt_expires_at, original.receipt_expires_at);
	assert_eq!(key.risk_metric, None);
	let wait = key.receipt_refresh_after.unwrap() - Utc::now();
	assert!(wait > Duration::minutes(59) && wait <= Duration::hours(1));
	apple.set(|state| state.receipt_fault = None);
	assert_eq!(sweep().await, 0);
	assert_eq!(apple.state.lock().unwrap().refreshes, 1);

	// An hour later the sweep asks again. It stores nothing that fails to
	// verify either, and then keeps the receipt that does.
	let hour_passes = async || {
		AppAttestKeyRow::update()
			.set(
				|row| row.receipt_refresh_after,
				Some(Utc::now() - Duration::seconds(1)),
			)
			.run(&system(&world))
			.await
			.unwrap()
	};
	hour_passes().await;
	apple.set(|state| state.receipt_fault = Some(ReceiptFault::WrongKey));
	assert_eq!(sweep().await, 0);
	assert_eq!(stored_key(&world).await.receipt_b64, original.receipt_b64);
	hour_passes().await;
	apple.set(|state| {
		state.receipt_fault = None;
		state.metric = 4;
	});
	assert_eq!(sweep().await, 1);
	let fresh = stored_key(&world).await;
	assert_ne!(fresh.receipt_b64, original.receipt_b64);
	assert_eq!(fresh.risk_metric, Some(4));
	assert_eq!(fresh.sign_count, 1);
	assert_eq!(apple.state.lock().unwrap().refreshes, 3);
	assert_eq!(sweep().await, 0);
}

#[tokio::test]
async fn the_sweep_skips_expired_and_revoked_keys_and_adopts_unverified_ones() {
	let (world, apple) = iphone_world().await;
	let ada = world.person("ada@example.com").await;
	register(&world, &apple, &ada, "ada's iphone", None)
		.await
		.unwrap();
	let set = async |expires, revoked| {
		AppAttestKeyRow::update()
			.set(|row| row.receipt_refresh_after, None)
			.set(|row| row.receipt_not_before, None)
			.set(|row| row.receipt_expires_at, expires)
			.set(|row| row.revoked_at, revoked)
			.run(&system(&world))
			.await
			.unwrap();
		run_app_attest_receipt_refresh_sweep(&world.db, &world.backend)
			.await
			.unwrap()
	};
	let past = Some(Utc::now() - Duration::days(1));
	assert_eq!(set(past, None).await, 0);
	assert_eq!(set(None, past).await, 0);
	assert_eq!(apple.state.lock().unwrap().refreshes, 0);
	// A row from before receipts were checked has none of the dates.
	assert_eq!(set(None, None).await, 1);
	assert!(stored_key(&world).await.receipt_expires_at.is_some());
}

#[tokio::test]
async fn registration_refuses_a_receipt_apple_did_not_issue_for_this_key() {
	let (world, apple) = iphone_world().await;
	let ada = world.person("ada@example.com").await;
	for fault in [
		ReceiptFault::WrongSigner,
		ReceiptFault::WrongApp,
		ReceiptFault::WrongKey,
		ReceiptFault::Garbage,
	] {
		assert!(
			register(&world, &apple, &ada, "ada's iphone", Some(fault))
				.await
				.is_none(),
			"{fault:?}"
		);
	}
	let keys = AppAttestKeyRow::query()
		.count(&system(&world))
		.await
		.unwrap();
	assert_eq!(keys, 0);
}

#[tokio::test]
async fn an_iphone_key_belongs_to_one_account_and_registers_ten_times_an_hour() {
	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	assert!(
		capture
			.send(&world, capture.iphone_submission(&phone, 1, Some(TOKEN)))
			.await
	);
	// Registering it again changes nothing, least of all the counter.
	let again = register(&world, &apple, &capture.who, "ada's iphone", None).await;
	assert!(again.is_some());
	assert_eq!(stored_key(&world).await.sign_count, 1);

	let eve = world.person("eve@example.com").await;
	for _ in 0..10 {
		let taken = register(&world, &apple, &eve, "ada's iphone", None).await;
		assert!(taken.is_none());
	}
	assert_conflict(
		world
			.call(&eve.identity, BeginAppAttestRegistration {})
			.await,
		"tooManyRegistrations",
	);
	assert_eq!(
		stored_key(&world).await.account_id,
		capture.who.signed_in.account
	);
}

#[tokio::test]
async fn an_unreadable_registration_spends_its_challenge() {
	let (world, apple) = iphone_world().await;
	let ada = world.person("ada@example.com").await;
	for broken_key in [true, false] {
		let challenge = world
			.call(&ada.identity, BeginAppAttestRegistration {})
			.await
			.unwrap();
		let phone = apple
			.authority()
			.attest("ada's iphone", &challenge.nonce, None);
		let send = |key_id: &str, attestation: &str| {
			let registration = RegisterAppAttestKey {
				challenge_id: challenge.challenge_id.clone(),
				key_id_b64: key_id.to_owned(),
				attestation_object_b64: attestation.to_owned(),
			};
			world.call(&ada.identity, registration)
		};
		let (key_id, attestation) = (&phone.key_id_b64, &phone.attestation_b64);
		let answer = if broken_key {
			send("not base64!", attestation).await
		} else {
			send(key_id, "not base64!").await
		};
		assert!(!answer.unwrap().registered);
		assert_invalid(send(key_id, attestation).await, "challengeExpired");
	}
}

#[tokio::test]
async fn cleaning_up_does_not_reset_the_hourly_registration_limit() {
	let (world, _) = iphone_world().await;
	let ada = world.person("ada@example.com").await;
	let ask = || world.call(&ada.identity, BeginAppAttestRegistration {});
	for _ in 0..10 {
		ask().await.unwrap();
	}
	let sys = system(&world);
	let age = async |minutes: i64| {
		let at = Utc::now() - Duration::minutes(minutes);
		AppAttestChallengeRow::update()
			.set(|row| row.created_at, at)
			.set(|row| row.expires_at, at + Duration::minutes(5))
			.run(&sys)
			.await
			.unwrap();
		run_cleanup_sweeps(&world.db)
			.await
			.unwrap()
			.expired_app_attest_challenges
	};
	// Every challenge has expired unused, and still counts for the hour.
	assert_eq!(age(59).await, 0);
	assert_conflict(ask().await, "tooManyRegistrations");
	assert_eq!(age(61).await, 10);
	ask().await.unwrap();
}

/// An Android world whose review threshold is `threshold` atoms.
async fn android_world(threshold: i64) -> (World, Arc<FakeGoogle>) {
	let google = FakeGoogle::new();
	let mut rewards = planted_rewards();
	rewards.review_threshold_atoms = threshold;
	let mut world = world_with(rewards).await;
	let backend = Arc::get_mut(&mut world.backend.0).unwrap();
	backend.android_attestation = Some(AndroidAuthority::new().verifier(&google));
	backend.play_integrity = Some(google.verifier());
	world.seed().await;
	(world, google)
}

async fn android_capture(world: &World, action: (&str, &str)) -> Capture {
	let ada = world.person("ada@example.com").await;
	let capture = Capture::new(world, &ada, action).await;
	capture.content(world, "accepted").await;
	capture
}

#[tokio::test]
async fn a_large_reward_needs_an_android_phone_with_strong_integrity() {
	for strong in [false, true] {
		let (world, google) = android_world(PAYOUT - 1).await;
		google.set(|state| state.strong = strong);
		let capture = android_capture(&world, REWARDED).await;
		let token = capture.request_hash();
		assert!(
			capture
				.send(&world, capture.android_submission(Some(token)))
				.await
		);
		if strong {
			assert_eq!(capture.provenance(&world).await, "play_integrity_verified");
			// Strong integrity does not stand in for the person a large payout needs.
			assert_eq!(capture.complete(&world).await, AttemptStatus::PendingReview);
			capture
				.assert_decided(
					&world,
					"manual_review",
					"payout-value-review",
					"high_value_payout_review",
				)
				.await;
		} else {
			capture
				.assert_decided(
					&world,
					"rejected",
					"google-play-integrity",
					"device_integrity_not_strong",
				)
				.await;
			assert_eq!(capture.provenance(&world).await, "hardware_attested");
			assert_eq!(capture.complete(&world).await, AttemptStatus::Rejected);
		}
		let payouts = RewardPayoutRow::query()
			.count(&system(&world))
			.await
			.unwrap();
		assert_eq!(payouts, 0);
	}
}

#[tokio::test]
async fn a_smaller_or_missing_reward_accepts_ordinary_device_integrity() {
	// A payout equal to the threshold is not above it.
	for (threshold, action) in [(PAYOUT, REWARDED), (0, UNREWARDED)] {
		let (world, _google) = android_world(threshold).await;
		let capture = android_capture(&world, action).await;
		let token = capture.request_hash();
		assert!(
			capture
				.send(&world, capture.android_submission(Some(token)))
				.await
		);
		assert_eq!(capture.provenance(&world).await, "play_integrity_verified");
		assert_eq!(capture.complete(&world).await, AttemptStatus::Verified);
	}
}

#[tokio::test]
async fn an_android_phone_play_flags_waits_for_a_person() {
	type Change = fn(&mut platforms::GoogleState);
	let cases: [(&str, Change); 4] = [
		("device_capture_risk", |s| {
			s.apps_detected = vec!["KNOWN_INSTALLED", "UNKNOWN_CAPTURING"];
		}),
		("device_capture_risk", |s| {
			s.apps_detected = vec!["UNKNOWN_CONTROLLING"];
			s.activity = "LEVEL_4";
		}),
		("device_activity_risk", |s| s.activity = "LEVEL_3"),
		("device_activity_risk", |s| s.activity = "LEVEL_4"),
	];
	for (reason, change) in cases {
		let (world, google) = android_world(PAYOUT).await;
		google.set(change);
		let capture = android_capture(&world, REWARDED).await;
		let token = capture.request_hash();
		assert!(
			capture
				.send(&world, capture.android_submission(Some(token)))
				.await
		);
		capture
			.assert_decided(&world, "manual_review", "google-play-integrity", reason)
			.await;
		assert_eq!(capture.complete(&world).await, AttemptStatus::PendingReview);
	}
}

#[tokio::test]
async fn an_app_play_does_not_recognise_is_refused() {
	let (world, google) = android_world(PAYOUT).await;
	google.set(|state| state.app = "UNRECOGNIZED_VERSION");
	let capture = android_capture(&world, REWARDED).await;
	let token = capture.request_hash();
	assert!(
		capture
			.send(&world, capture.android_submission(Some(token)))
			.await
	);
	capture
		.assert_decided(
			&world,
			"rejected",
			"google-play-integrity",
			"app_integrity_not_recognised",
		)
		.await;
	assert_eq!(capture.complete(&world).await, AttemptStatus::Rejected);
}

#[tokio::test]
async fn without_a_verdict_from_google_nothing_is_recorded_and_the_proof_can_be_sent_again() {
	let (world, google) = android_world(PAYOUT).await;
	let capture = android_capture(&world, REWARDED).await;
	let before = capture.decisions(&world).await;
	let token = capture.request_hash();
	for outage in [Outage::Play, Outage::RevocationList] {
		google.set(|state| state.outage = Some(outage));
		capture
			.assert_phone_check_unavailable(&world, Some(token.clone()))
			.await;
	}
	// Google answers, but could not evaluate the app.
	google.set(|state| {
		state.outage = None;
		state.app = "UNEVALUATED";
	});
	capture
		.assert_phone_check_unavailable(&world, Some(token.clone()))
		.await;
	google.set(|state| state.app = "PLAY_RECOGNIZED");
	for bad in [None, Some("a token for other evidence".to_owned())] {
		assert!(!capture.send(&world, capture.android_submission(bad)).await);
	}
	assert_eq!(capture.decisions(&world).await, before);
	assert_eq!(capture.provenance(&world).await, "basic");

	assert!(
		capture
			.send(&world, capture.android_submission(Some(token)))
			.await
	);
	assert_eq!(capture.complete(&world).await, AttemptStatus::Verified);
}

#[tokio::test]
async fn a_signature_sent_again_after_a_lost_answer_changes_nothing() {
	let (world, google) = android_world(PAYOUT).await;
	google.set(|state| state.activity = "LEVEL_4");
	let capture = android_capture(&world, REWARDED).await;
	let token = Some(capture.request_hash());
	assert!(
		capture
			.send(&world, capture.android_submission(token.clone()))
			.await
	);
	let held = capture.decisions(&world).await;
	assert_eq!(held[0].0, "manual_review");
	// Google is not asked twice, and a better answer cannot lift the hold.
	google.set(|state| {
		state.activity = "LEVEL_1";
		state.outage = Some(Outage::Play);
	});
	assert!(
		capture
			.send(&world, capture.android_submission(token))
			.await
	);
	assert_eq!(capture.decisions(&world).await, held);

	let (world, apple) = iphone_world().await;
	let (capture, phone) = iphone_capture(&world, &apple).await;
	capture.content(&world, "accepted").await;
	let send = async |counter| {
		capture
			.send(
				&world,
				capture.iphone_submission(&phone, counter, Some(TOKEN)),
			)
			.await
	};
	assert!(send(1).await);
	let decided = capture.decisions(&world).await;
	// The phone signs again with its next counter; a copy of the old one fails.
	assert!(send(2).await);
	assert!(!send(2).await);
	assert_eq!(capture.decisions(&world).await, decided);
	assert_eq!(stored_key(&world).await.sign_count, 2);
	assert_eq!(capture.complete(&world).await, AttemptStatus::Verified);
}

/// A proof of two, so that finishing the first leaves one to capture.
const TWO_PROOFS: (&str, &str) = ("Westminster", "image/jpeg");

#[tokio::test]
async fn proof_left_unsigned_is_handed_back_to_the_same_person_to_finish() {
	let (world, _google) = android_world(PAYOUT).await;
	let ada = world.person("ada@example.com").await;
	let capture = Capture::new(&world, &ada, TWO_PROOFS).await;
	let stored = |needs_signature| {
		Some(StoredProof {
			digest_hex: capture.digest.clone(),
			needs_signature,
		})
	};

	// Opening the action again leads back to it.
	assert_eq!(capture.reopen(&world).await, capture.requirement);

	// It is always the window the proof was captured in, never another one, so
	// asking often is not rationed either.
	for _ in 0..12 {
		let window = capture.begin(&world, &ada).await.unwrap();
		assert_eq!(window.challenge, capture.challenge);
		assert_eq!(window.stored, stored(true));
	}
	let windows = CaptureWindowRow::query();
	assert_eq!(windows.count(&system(&world)).await.unwrap(), 1);
	let eve = world.person("eve@example.com").await;
	assert_not_found(capture.begin(&world, &eve).await);

	let token = capture.request_hash();
	assert!(
		capture
			.send(&world, capture.android_submission(Some(token)))
			.await
	);
	assert_eq!(
		capture.begin(&world, &ada).await.unwrap().stored,
		stored(false)
	);
	let next = capture.outcome(&world).await.next_requirement_id.unwrap();
	assert_ne!(next, capture.requirement);
	assert_eq!(capture.reopen(&world).await, next);
}

#[tokio::test]
async fn unsigned_proof_is_handed_back_only_until_its_window_closes() {
	let (world, _google) = android_world(PAYOUT).await;
	let capture = android_capture(&world, REWARDED).await;
	let mut window = CaptureWindowRow::query()
		.one(&system(&world))
		.await
		.unwrap();
	let shift = window.expires_at - Utc::now();
	window.opened_at -= shift;
	window.consumed_at = window.consumed_at.map(|time| time - shift);
	window.expires_at -= shift;
	window.save(&system(&world)).await.unwrap();
	assert_conflict(
		capture.begin(&world, &capture.who).await,
		"proofAlreadySubmitted",
	);

	// An app that stayed open can still sign what it captured in time. After
	// that nothing is left for the window to allow.
	let token = capture.request_hash();
	assert!(
		capture
			.send(&world, capture.android_submission(Some(token)))
			.await
	);
	let window = capture.begin(&world, &capture.who).await.unwrap();
	assert!(!window.stored.unwrap().needs_signature);
	assert_eq!(capture.complete(&world).await, AttemptStatus::Verified);
}
