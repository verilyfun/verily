//! Device attestation binds one capture signature to the evidence the server
//! stored. A chain the server cannot verify, and a signature it cannot check,
//! leave the proof at `basic`; provenance is raised only after both pass.

mod support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use support::*;
use verily_api::ActionDetail;
use verily_api::ActionFilter;
use verily_api::ProofKind;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::GetAction;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::SubmitDeviceAttestation;
use verily_app::ops::SubmitLiveProof;
use verily_backend::Evidence;

/// The seeded action whose title contains `needle`, and its proofs.
async fn seeded(world: &World, who: &Person, needle: &str) -> ActionDetail {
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
		.find(|card| card.title.contains(needle))
		.unwrap();
	world
		.call(&who.identity, GetAction { action_id: card.id })
		.await
		.unwrap()
}

fn proof_of(detail: &ActionDetail, kind: ProofKind) -> String {
	detail
		.proofs
		.iter()
		.find(|proof| proof.kind == kind)
		.unwrap()
		.id
		.clone()
}

/// The canonical manifest the app signs for `digest` in this window.
fn app_manifest(
	attempt_id: &str,
	requirement_id: &str,
	challenge: &str,
	digest_hex: &str,
) -> Vec<u8> {
	let request = verily_shared::capture_integrity_request_hash(
		attempt_id,
		requirement_id,
		challenge,
		digest_hex,
	)
	.unwrap();
	verily_shared::capture_provenance_manifest(attempt_id, requirement_id, &request, digest_hex)
		.unwrap()
}

async fn stored_evidence(world: &World, digest_hex: &str) -> Evidence {
	let system = world.db.system("read evidence provenance in a test");
	Evidence::query()
		.filter(|row| row.sha256_digest.eq(Some(digest_hex.to_owned())))
		.first(&system)
		.await
		.unwrap()
		.unwrap()
}

#[tokio::test]
async fn an_android_signature_without_a_trusted_chain_never_raises_provenance() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let attempt_id = opened.attempt_id.clone();
	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
			},
		)
		.await
		.unwrap();
	let pinned = digest(1);
	world
		.call(
			&ada.identity,
			SubmitLiveProof {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
				digest_hex: pinned.clone(),
			},
		)
		.await
		.unwrap();

	let manifest = app_manifest(&attempt_id, &photo, &window.challenge, &pinned);
	let receipt = world
		.call(
			&ada.identity,
			SubmitDeviceAttestation {
				attempt_id,
				requirement_id: photo,
				challenge: window.challenge,
				digest_hex: pinned.clone(),
				platform: "android".to_owned(),
				payload_b64: STANDARD.encode(br#"["MIIB"]"#),
				manifest_b64: Some(STANDARD.encode(&manifest)),
				signature_b64: Some(STANDARD.encode([7_u8; 64])),
				key_id_b64: None,
				integrity_token: None,
				device_check_token: None,
			},
		)
		.await
		.unwrap();
	assert!(!receipt.bound);

	let evidence = stored_evidence(&world, &pinned).await;
	assert_eq!(evidence.provenance_level, "basic");
	assert!(evidence.capture_manifest.is_none());
	assert!(evidence.capture_signature.is_none());
	assert!(evidence.capture_public_key.is_none());
	assert!(evidence.capture_key_id.is_none());
	assert!(evidence.capture_key_storage.is_none());
}

#[tokio::test]
async fn another_participants_digest_is_not_attested_through_this_attempt() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let eve = world.person("eve@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let attempt_id = opened.attempt_id.clone();
	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
			},
		)
		.await
		.unwrap();
	let pinned = digest(2);
	world
		.call(
			&ada.identity,
			SubmitLiveProof {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
				digest_hex: pinned.clone(),
			},
		)
		.await
		.unwrap();

	let manifest = app_manifest(&attempt_id, &photo, &window.challenge, &pinned);
	let receipt = world
		.call(
			&eve.identity,
			SubmitDeviceAttestation {
				attempt_id,
				requirement_id: photo,
				challenge: window.challenge,
				digest_hex: pinned.clone(),
				platform: "android".to_owned(),
				payload_b64: STANDARD.encode(br#"["MIIB"]"#),
				manifest_b64: Some(STANDARD.encode(&manifest)),
				signature_b64: Some(STANDARD.encode([7_u8; 64])),
				key_id_b64: None,
				integrity_token: None,
				device_check_token: None,
			},
		)
		.await;
	assert_not_found(receipt);

	let evidence = stored_evidence(&world, &pinned).await;
	assert_eq!(evidence.provenance_level, "basic");
	assert!(evidence.capture_signature.is_none());
}

#[tokio::test]
async fn identical_digests_cannot_cross_requirements_or_capture_windows() {
	use verily_app::ops::SubmitAttestation;

	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let location = proof_of(&river, ProofKind::Presence);
	let attempt = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id,
			},
		)
		.await
		.unwrap();
	let open = |key: &str| BeginCapture {
		attempt_id: attempt.attempt_id.clone(),
		requirement_id: key.into(),
	};
	let check = |key: &str, challenge: &str| SubmitAttestation {
		attempt_id: attempt.attempt_id.clone(),
		requirement_id: key.into(),
		challenge: challenge.into(),
		digest_hex: digest(3),
	};
	let unused = world.call(&ada.identity, open(&photo)).await.unwrap();
	let mut windows = Vec::new();
	for key in [&photo, &location] {
		let window = world.call(&ada.identity, open(key)).await.unwrap();
		world
			.call(
				&ada.identity,
				SubmitLiveProof {
					attempt_id: attempt.attempt_id.clone(),
					requirement_id: key.clone(),
					digest_hex: digest(3),
				},
			)
			.await
			.unwrap();
		assert!(
			world
				.call(&ada.identity, check(key, &window.challenge))
				.await
				.unwrap()
				.bound
		);
		windows.push(window);
	}
	for challenge in [&windows[1].challenge, &unused.challenge] {
		assert!(
			!world
				.call(&ada.identity, check(&photo, challenge))
				.await
				.unwrap()
				.bound
		);
	}
	assert!(
		!world
			.call(
				&world.requiring_signatures(&ada),
				check(&photo, &windows[0].challenge)
			)
			.await
			.unwrap()
			.bound
	);
	assert_eq!(
		stored_evidence(&world, &digest(3)).await.provenance_level,
		"basic"
	);
}

#[tokio::test]
async fn the_newest_of_two_windows_opened_in_one_millisecond_is_used() {
	use verily_app::ops::SubmitAttestation;
	use verily_backend::schema::CaptureWindowRow;

	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let begin = BeginAttempt {
		action_id: river.id,
	};
	let attempt_id = world.call(&ada.identity, begin).await.unwrap().attempt_id;
	let mut newest = String::new();
	for _ in 0..2 {
		let open = BeginCapture {
			attempt_id: attempt_id.clone(),
			requirement_id: photo.clone(),
		};
		newest = world.call(&ada.identity, open).await.unwrap().challenge;
	}
	let sys = world.db.system("open both windows at once in a test");
	let mut windows = CaptureWindowRow::query().all(&sys).await.unwrap();
	assert_eq!(windows.len(), 2);
	let opened_at = windows[0].opened_at;
	for window in &mut windows {
		window.opened_at = opened_at;
		window.save(&sys).await.unwrap();
	}

	let submit = SubmitLiveProof {
		attempt_id: attempt_id.clone(),
		requirement_id: photo.clone(),
		digest_hex: digest(3),
	};
	world.call(&ada.identity, submit).await.unwrap();
	let check = SubmitAttestation {
		attempt_id,
		requirement_id: photo,
		challenge: newest,
		digest_hex: digest(3),
	};
	assert!(world.call(&ada.identity, check).await.unwrap().bound);
}

#[tokio::test]
async fn a_configured_verifier_cannot_be_bypassed_in_optional_mode() {
	use std::sync::Arc;
	use verily_app::ops::{CompleteAttempt, SubmitAttestation};
	use verily_verification::app_attest::{AppAttestPolicy, AppAttestVerifier};

	let mut world = world().await;
	Arc::get_mut(&mut world.backend.0).unwrap().app_attest = Some(Arc::new(
		AppAttestVerifier::new(AppAttestPolicy::new("TESTTEAM01", "fun.verily.app")),
	));
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let action = seeded(&world, &ada, "book market").await;
	let requirement_id = proof_of(&action, ProofKind::Audio);
	let attempt_id = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: action.id,
			},
		)
		.await
		.unwrap()
		.attempt_id;
	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: attempt_id.clone(),
				requirement_id: requirement_id.clone(),
			},
		)
		.await
		.unwrap();
	let digest_hex = verily_shared::sha256_hex(&media_fixture("audio/mp4"));
	assert_invalid(
		world
			.call(
				&ada.identity,
				SubmitLiveProof {
					attempt_id: attempt_id.clone(),
					requirement_id: requirement_id.clone(),
					digest_hex: digest_hex.clone(),
				},
			)
			.await,
		"invalidRequest",
	);
	world
		.submit_review_media(&ada, &attempt_id, &requirement_id, "audio/mp4")
		.await;
	assert!(
		!world
			.call(
				&ada.identity,
				SubmitAttestation {
					attempt_id: attempt_id.clone(),
					requirement_id,
					challenge: window.challenge,
					digest_hex
				}
			)
			.await
			.unwrap()
			.bound
	);
	assert_conflict(
		world
			.call(&ada.identity, CompleteAttempt { attempt_id })
			.await,
		"reviewClosed",
	);
}

// Synthetic P-256 assertion over the app's canonical manifest for the fixed
// IDs below, SHA-256 of `media_fixture("audio/mp4")`, TESTTEAM01.fun.verily.app, counter 1.
// Only the public point and assertion are retained. No Apple service is used.
#[tokio::test]
#[allow(
	clippy::too_many_lines,
	reason = "one assertion fixture exercises verification, counter replay and settlement"
)]
async fn app_attest_requires_the_consumed_window_and_cannot_be_replayed() {
	use leptoskit_db::{Connection, Id, Statement, Value};
	use std::sync::Arc;
	use verily_api::AttemptStatus;
	use verily_app::ops::CompleteAttempt;
	use verily_backend::schema::{ActionRow, CaptureWindowRow, NewAppAttestKeyRow};
	use verily_verification::app_attest::{AppAttestPolicy, AppAttestVerifier};

	const ATTEMPT: &str = "00000000-0000-4000-8000-000000000001";
	const PROOF: &str = "00000000-0000-4000-8000-000000000002";
	const CHALLENGE: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
	const PUBLIC: &str =
		"BDBXSRNMBZu9ERVP4dCiFAvQ/LiiuRHQWldMxHIZUXd4EvWB0ZLzi6jgPg972lA0FAD6wCet4s4Tp0xJ7VlONR4=";
	const ASSERTION: &str = "omlzaWduYXR1cmVYSDBGAiEArq7VGb+0U/1v1+wcTlEV+xbLVxug56YUI6TnTzLBNBECIQCvhq4Iv9rfTYejF0ny94sLKqWj24d+0sJFGG+9nhDDD3FhdXRoZW50aWNhdG9yRGF0YVgl7x4VVlT2/cJZzqinCEAvUbpDBABTiYpWYjUG+3sa270AAAAAAQ==";

	let mut world = world().await;
	let backend = Arc::get_mut(&mut world.backend.0).unwrap();
	backend.app_attest = Some(Arc::new(AppAttestVerifier::new(AppAttestPolicy::new(
		"TESTTEAM01",
		"fun.verily.app",
	))));
	backend.verification = Arc::new(
		verily_verification::Verification::from_env(
			&[("VERILY_CAPTURE_SIGNATURE_MODE".into(), "required".into())].into(),
			false,
		)
		.unwrap(),
	);
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let action = seeded(&world, &ada, "book market").await;
	let sys = world.db.system("install public assertion fixture");
	let mut row = ActionRow::get(&sys, Id::from_uuid(action.id.parse().unwrap()))
		.await
		.unwrap();
	row.requirements_json = row
		.requirements_json
		.replace(&proof_of(&action, ProofKind::Audio), PROOF);
	row.save(&sys).await.unwrap();
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: action.id,
			},
		)
		.await
		.unwrap();
	sys.execute(Statement::new(
		"UPDATE attempts SET id = $1 WHERE id = $2",
		vec![
			Value::Uuid(ATTEMPT.parse().unwrap()),
			Value::Uuid(opened.attempt_id.parse().unwrap()),
		],
	))
	.await
	.unwrap();
	let current = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: ATTEMPT.into(),
				requirement_id: PROOF.into(),
			},
		)
		.await
		.unwrap();
	world
		.submit_review_media(&ada, ATTEMPT, PROOF, "audio/mp4")
		.await;
	let key_id = verily_shared::sha256_bytes(&STANDARD.decode(PUBLIC).unwrap());
	NewAppAttestKeyRow {
		account_id: ada.account(),
		key_id_hash: verily_shared::sha256_hex(&key_id),
		public_key_b64: PUBLIC.into(),
		sign_count: 0,
		receipt_b64: None,
		receipt_not_before: None,
		receipt_refresh_after: None,
		receipt_expires_at: None,
		risk_metric: None,
		revoked_at: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	let digest = verily_shared::sha256_hex(&media_fixture("audio/mp4"));
	let sign = |challenge: &str| SubmitDeviceAttestation {
		attempt_id: ATTEMPT.into(),
		requirement_id: PROOF.into(),
		challenge: challenge.into(),
		digest_hex: digest.clone(),
		platform: "ios".into(),
		payload_b64: ASSERTION.into(),
		manifest_b64: None,
		signature_b64: None,
		key_id_b64: Some(STANDARD.encode(key_id)),
		integrity_token: None,
		device_check_token: None,
	};
	let complete = || CompleteAttempt {
		attempt_id: ATTEMPT.into(),
	};
	assert!(
		!world
			.call(&ada.identity, sign(&current.challenge))
			.await
			.unwrap()
			.bound
	);
	assert_conflict(world.call(&ada.identity, complete()).await, "reviewClosed");

	let mut window = CaptureWindowRow::query().one(&sys).await.unwrap();
	window.challenge = CHALLENGE.into();
	let other = world.person("other@example.com").await;
	window.participant_id = other.account();
	window.save(&sys).await.unwrap();
	assert!(
		!world
			.call(&ada.identity, sign(CHALLENGE))
			.await
			.unwrap()
			.bound
	);
	window.participant_id = ada.account();
	window.save(&sys).await.unwrap();

	// Force a zero-row update after the real signature passes verification.
	sys.run_script(
		"CREATE TRIGGER skip_counter BEFORE UPDATE OF sign_count ON app_attest_keys
		 BEGIN SELECT RAISE(IGNORE); END;",
	)
	.await
	.unwrap();
	assert!(
		!world
			.call(&ada.identity, sign(CHALLENGE))
			.await
			.unwrap()
			.bound
	);
	assert_eq!(
		stored_evidence(&world, &digest).await.provenance_level,
		"basic"
	);
	sys.run_script("DROP TRIGGER skip_counter").await.unwrap();

	assert!(
		world
			.call(&ada.identity, sign(CHALLENGE))
			.await
			.unwrap()
			.bound
	);
	let evidence = stored_evidence(&world, &digest).await;
	assert_eq!(evidence.provenance_level, "secure_enclave_attested");
	assert_eq!(
		evidence.capture_manifest,
		Some(STANDARD.encode(app_manifest(ATTEMPT, PROOF, CHALLENGE, &digest)))
	);
	assert!(
		!world
			.call(&ada.identity, sign(CHALLENGE))
			.await
			.unwrap()
			.bound
	);

	window.challenge = current.challenge;
	window.save(&sys).await.unwrap();
	assert_conflict(world.call(&ada.identity, complete()).await, "reviewClosed");
	window.challenge = CHALLENGE.into();
	window.save(&sys).await.unwrap();
	assert_eq!(
		world.call(&ada.identity, complete()).await.unwrap().status,
		AttemptStatus::PendingReview
	);
}
