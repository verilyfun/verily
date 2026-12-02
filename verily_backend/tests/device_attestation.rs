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
				digest_hex: pinned.clone(),
				platform: "android".to_owned(),
				payload_b64: STANDARD.encode(br#"["MIIB"]"#),
				manifest_b64: Some(STANDARD.encode(&manifest)),
				signature_b64: Some(STANDARD.encode([7_u8; 64])),
				key_id_b64: None,
				integrity_token: None,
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
				digest_hex: pinned.clone(),
				platform: "android".to_owned(),
				payload_b64: STANDARD.encode(br#"["MIIB"]"#),
				manifest_b64: Some(STANDARD.encode(&manifest)),
				signature_b64: Some(STANDARD.encode([7_u8; 64])),
				key_id_b64: None,
				integrity_token: None,
			},
		)
		.await;
	assert_not_found(receipt);

	let evidence = stored_evidence(&world, &pinned).await;
	assert_eq!(evidence.provenance_level, "basic");
	assert!(evidence.capture_signature.is_none());
}
