//! Capture windows and device signatures.
//!
//! `begin_capture` is the server opening a window. This crate does not open a
//! camera, microphone, sensor, or scanner, and it has no gallery or file picker.
//! A signature is accepted only when it verifies over the manifest the server
//! rebuilt from the evidence it stored. Android attestation that this process
//! cannot check fails closed: there is no substitute success.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::DateTime;
use chrono::Utc;
use p256::ecdsa::Signature;
use p256::ecdsa::VerifyingKey;
use p256::ecdsa::signature::Verifier;

use crate::asn1::constant_time_eq;
use crate::binding;
use verily_shared::EvidenceProvenanceLevel;

pub const WINDOW: Duration = Duration::from_secs(30 * 60);
pub const CLOCK_TOLERANCE: Duration = Duration::from_secs(2 * 60);

/// Where an attested Android key lives. Only the chain may say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStorage {
	StrongBox,
	TrustedEnvironment,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CaptureError {
	#[error("the capture was refused")]
	Refused,
	#[error("attestation is not available")]
	Unavailable,
	#[error("the assertion was replayed")]
	Replayed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureWindow {
	pub attempt_id: String,
	pub requirement_id: String,
	/// 32 random bytes, unpadded base64url.
	pub capture_challenge: String,
	pub opened_at: DateTime<Utc>,
	pub expires_at: DateTime<Utc>,
}

pub fn begin_capture(
	attempt_id: &str,
	requirement_id: &str,
	now: DateTime<Utc>,
) -> Result<CaptureWindow, CaptureError> {
	let attempt_id =
		binding::canonical_identifier(attempt_id).map_err(|_| CaptureError::Refused)?;
	let requirement_id =
		binding::canonical_identifier(requirement_id).map_err(|_| CaptureError::Refused)?;
	let mut nonce = [0_u8; 32];
	fill_nonce(&mut nonce)?;
	Ok(CaptureWindow {
		attempt_id,
		requirement_id,
		capture_challenge: URL_SAFE_NO_PAD.encode(nonce),
		opened_at: now,
		expires_at: now + WINDOW,
	})
}

fn fill_nonce(nonce: &mut [u8; 32]) -> Result<(), CaptureError> {
	#[cfg(test)]
	{
		test_entropy(nonce)
	}
	#[cfg(not(test))]
	{
		getrandom::getrandom(nonce).map_err(random_unavailable)
	}
}

fn random_unavailable(_error: getrandom::Error) -> CaptureError {
	CaptureError::Unavailable
}

#[cfg(test)]
fn test_entropy(nonce: &mut [u8; 32]) -> Result<(), CaptureError> {
	if FAIL_NONCE.with(|flag| flag.get()) {
		return Err(CaptureError::Unavailable);
	}
	nonce.fill(7);
	Ok(())
}

#[cfg(test)]
std::thread_local! {
	static FAIL_NONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn captured_before_window(captured_at: DateTime<Utc>, opened_at: DateTime<Utc>) -> bool {
	// The phone chose `captured_at`, and adding to a time near the end of the
	// calendar panics. The time between two of them always fits.
	opened_at
		.signed_duration_since(captured_at)
		.to_std()
		.is_ok_and(|early| early > CLOCK_TOLERANCE)
}

/// A parsed Android leaf. `trusted` is true only after a chain verifier says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAndroidKey {
	pub public_sec1: Vec<u8>,
	pub trusted: bool,
	pub storage: Option<KeyStorage>,
	pub reason: &'static str,
}

pub trait AndroidAttestation {
	fn parse(
		&self,
		chain_der: &[&[u8]],
		expected_challenge: &[u8; 32],
	) -> Result<ParsedAndroidKey, CaptureError>;
}

/// Production default until a chain verifier pinned to Google's roots is installed.
#[derive(Debug, Default, Clone, Copy)]
pub struct AttestationUnavailable;

impl AndroidAttestation for AttestationUnavailable {
	fn parse(
		&self,
		_chain_der: &[&[u8]],
		_expected_challenge: &[u8; 32],
	) -> Result<ParsedAndroidKey, CaptureError> {
		Err(CaptureError::Unavailable)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureMode {
	Optional,
	Required,
}

pub fn signature_mode(value: Option<&str>) -> Result<SignatureMode, CaptureError> {
	match value.map(str::trim).filter(|value| !value.is_empty()) {
		None | Some("optional") => Ok(SignatureMode::Optional),
		Some("required") => Ok(SignatureMode::Required),
		Some(_) => Err(CaptureError::Refused),
	}
}

/// Verifies the signature with the leaf the attestation parser returned.
///
/// Hardware provenance requires `trusted`. Optional mode may record
/// `DeviceSigned` when the signature verifies and the chain does not.
/// Missing attestation never becomes a success.
pub fn verify_android_capture(
	attestation: &dyn AndroidAttestation,
	chain_der: &[&[u8]],
	capture_challenge: &str,
	attempt_id: &str,
	manifest: &[u8],
	signature_p1363: &[u8],
	mode: SignatureMode,
) -> Result<EvidenceProvenanceLevel, CaptureError> {
	let challenge = binding::android_attestation_challenge(capture_challenge, attempt_id)
		.map_err(|_| CaptureError::Refused)?;
	let parsed = attestation.parse(chain_der, &challenge)?;
	verify_p256(manifest, signature_p1363, &parsed.public_sec1)?;
	if parsed.trusted {
		return match parsed.storage {
			Some(KeyStorage::StrongBox | KeyStorage::TrustedEnvironment) => {
				Ok(EvidenceProvenanceLevel::HardwareAttested)
			}
			None => Err(CaptureError::Refused),
		};
	}
	match mode {
		SignatureMode::Required => Err(CaptureError::Refused),
		SignatureMode::Optional => Ok(EvidenceProvenanceLevel::DeviceSigned),
	}
}

pub fn verify_p256(
	message: &[u8],
	signature_p1363: &[u8],
	public_sec1: &[u8],
) -> Result<(), CaptureError> {
	let key = VerifyingKey::from_sec1_bytes(public_sec1).map_err(|_| CaptureError::Refused)?;
	let signature = Signature::from_slice(signature_p1363).map_err(|_| CaptureError::Refused)?;
	key.verify(message, &signature)
		.map_err(|_| CaptureError::Refused)
}

/// A device signature the server checked against the manifest it rebuilt.
///
/// Only [`verify_capture_manifest`] constructs one, and its fields read back
/// exactly what verified, so a caller cannot hand itself a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundCapture {
	manifest: Vec<u8>,
	signature_p1363: Vec<u8>,
	public_key_sec1: Vec<u8>,
}

impl BoundCapture {
	/// The canonical manifest bytes (`verily-capture-manifest-v1`) that verified.
	#[must_use]
	pub fn manifest(&self) -> &[u8] {
		&self.manifest
	}

	/// IEEE P1363 `r ‖ s` signature over [`Self::manifest`].
	#[must_use]
	pub fn signature_p1363(&self) -> &[u8] {
		&self.signature_p1363
	}

	/// `0x04 ‖ X ‖ Y` point from the attested leaf certificate.
	#[must_use]
	pub fn public_key_sec1(&self) -> &[u8] {
		&self.public_key_sec1
	}
}

/// Rebuilds the manifest from facts the server owns and verifies the device
/// signature over it with the key the attestation chain vouched for.
///
/// `evidence_binding_hash` is the SHA-256 of the exact evidence bytes the
/// server accepted, never one the phone reports for other bytes. The submitted
/// manifest must equal the rebuilt one byte for byte, so a signature for one
/// attempt, requirement, or file cannot vouch for another. `public_key_sec1`
/// comes from [`ParsedAndroidKey`] or a trusted attestation verdict, never
/// from the request.
pub fn verify_capture_manifest(
	attempt_id: &str,
	requirement_id: &str,
	capture_challenge: &str,
	evidence_binding_hash: &str,
	submitted_manifest: &[u8],
	signature_p1363: &[u8],
	public_key_sec1: &[u8],
) -> Result<BoundCapture, CaptureError> {
	let request_hash = verily_shared::capture_integrity_request_hash(
		attempt_id,
		requirement_id,
		capture_challenge,
		evidence_binding_hash,
	)
	.map_err(|_| CaptureError::Refused)?;
	let manifest = verily_shared::capture_provenance_manifest(
		attempt_id,
		requirement_id,
		&request_hash,
		evidence_binding_hash,
	)
	.map_err(|_| CaptureError::Refused)?;
	if !constant_time_eq(submitted_manifest, &manifest) {
		return Err(CaptureError::Refused);
	}
	verify_p256(&manifest, signature_p1363, public_key_sec1)?;
	Ok(BoundCapture {
		manifest,
		signature_p1363: signature_p1363.to_vec(),
		public_key_sec1: public_key_sec1.to_vec(),
	})
}

/// App Attest judgement. A passing assertion is `SecureEnclaveAttested` and
/// never a verified-boot claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppAttestAssertion {
	pub signature_verifies: bool,
	pub rp_id_matches: bool,
	pub counter: u32,
	pub last_accepted_counter: u32,
}

pub fn judge_app_attest(
	assertion: AppAttestAssertion,
) -> Result<EvidenceProvenanceLevel, CaptureError> {
	if !assertion.signature_verifies || !assertion.rp_id_matches {
		return Err(CaptureError::Refused);
	}
	if assertion.counter <= assertion.last_accepted_counter {
		return Err(CaptureError::Replayed);
	}
	Ok(EvidenceProvenanceLevel::SecureEnclaveAttested)
}

#[cfg(test)]
mod tests {
	use super::*;
	use p256::ecdsa::SigningKey;
	use p256::ecdsa::signature::Signer;

	struct Scripted {
		key: ParsedAndroidKey,
	}

	impl AndroidAttestation for Scripted {
		fn parse(
			&self,
			_chain_der: &[&[u8]],
			expected: &[u8; 32],
		) -> Result<ParsedAndroidKey, CaptureError> {
			let challenge = binding::android_attestation_challenge(
				"ERERERERERERERERERERERERERERERERERERERERERE",
				"attempt-1",
			)
			.unwrap();
			if expected == &challenge {
				Ok(self.key.clone())
			} else {
				Err(CaptureError::Refused)
			}
		}
	}

	fn keypair() -> (SigningKey, Vec<u8>) {
		let mut scalar = [0_u8; 32];
		scalar[31] = 1;
		let signing = SigningKey::from_slice(&scalar).unwrap();
		let public = signing
			.verifying_key()
			.to_encoded_point(true)
			.as_bytes()
			.to_vec();
		(signing, public)
	}

	#[test]
	fn a_trusted_chain_and_a_real_signature_are_hardware_attested() {
		let (signing, public) = keypair();
		let manifest = b"verily-capture-manifest-v1\nattempt";
		let signature: Signature = signing.sign(manifest);
		let attestation = Scripted {
			key: ParsedAndroidKey {
				public_sec1: public,
				trusted: true,
				storage: Some(KeyStorage::StrongBox),
				reason: "ok",
			},
		};
		let provenance = verify_android_capture(
			&attestation,
			&[&[1, 2, 3]],
			"ERERERERERERERERERERERERERERERERERERERERERE",
			"attempt-1",
			manifest,
			&signature.to_bytes(),
			SignatureMode::Required,
		)
		.unwrap();
		assert_eq!(provenance, EvidenceProvenanceLevel::HardwareAttested);
	}

	#[test]
	fn unavailable_attestation_does_not_become_device_signed() {
		let error = verify_android_capture(
			&AttestationUnavailable,
			&[&[1]],
			"ERERERERERERERERERERERERERERERERERERERERERE",
			"attempt-1",
			b"manifest",
			&[0; 64],
			SignatureMode::Optional,
		);
		assert_eq!(error, Err(CaptureError::Unavailable));
	}

	#[test]
	fn an_untrusted_signature_is_device_signed_only_when_optional() {
		let (signing, public) = keypair();
		let manifest = b"manifest";
		let signature: Signature = signing.sign(manifest);
		let attestation = Scripted {
			key: ParsedAndroidKey {
				public_sec1: public,
				trusted: false,
				storage: None,
				reason: "debug",
			},
		};
		assert_eq!(
			verify_android_capture(
				&attestation,
				&[&[1]],
				"ERERERERERERERERERERERERERERERERERERERERERE",
				"attempt-1",
				manifest,
				&signature.to_bytes(),
				SignatureMode::Optional,
			)
			.unwrap(),
			EvidenceProvenanceLevel::DeviceSigned
		);
		assert_eq!(
			verify_android_capture(
				&attestation,
				&[&[1]],
				"ERERERERERERERERERERERERERERERERERERERERERE",
				"attempt-1",
				manifest,
				&signature.to_bytes(),
				SignatureMode::Required,
			),
			Err(CaptureError::Refused)
		);
	}

	#[test]
	fn app_attest_never_claims_a_verified_boot() {
		let provenance = judge_app_attest(AppAttestAssertion {
			signature_verifies: true,
			rp_id_matches: true,
			counter: 4,
			last_accepted_counter: 3,
		})
		.unwrap();
		assert_eq!(provenance, EvidenceProvenanceLevel::SecureEnclaveAttested);
		assert_ne!(provenance, EvidenceProvenanceLevel::HardwareAttested);
		assert_eq!(
			judge_app_attest(AppAttestAssertion {
				signature_verifies: true,
				rp_id_matches: true,
				counter: 3,
				last_accepted_counter: 3,
			}),
			Err(CaptureError::Replayed)
		);
	}

	#[test]
	fn capture_before_the_window_is_refused() {
		let opened = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
		let early = opened - Duration::from_secs(121);
		assert!(captured_before_window(early, opened));
		assert!(!captured_before_window(opened - CLOCK_TOLERANCE, opened));
		assert!(captured_before_window(DateTime::<Utc>::MIN_UTC, opened));
		assert!(!captured_before_window(DateTime::<Utc>::MAX_UTC, opened));
	}

	#[test]
	fn random_and_signature_failures_are_refused() {
		assert_eq!(
			random_unavailable(getrandom::Error::UNSUPPORTED),
			CaptureError::Unavailable
		);
		FAIL_NONCE.with(|flag| flag.set(true));
		assert_eq!(
			begin_capture(
				"attempt-1",
				"requirement-1",
				DateTime::from_timestamp(1, 0).unwrap()
			),
			Err(CaptureError::Unavailable)
		);
		FAIL_NONCE.with(|flag| flag.set(false));
		let (signing, public) = keypair();
		assert!(verify_p256(b"msg", &[0; 64], &[0; 33]).is_err());
		assert!(verify_p256(b"msg", &[0; 16], &public).is_err());
		let signature: Signature = signing.sign(b"other");
		assert!(verify_p256(b"msg", &signature.to_bytes(), &public).is_err());
		let attestation = Scripted {
			key: ParsedAndroidKey {
				public_sec1: public,
				trusted: false,
				storage: None,
				reason: "debug",
			},
		};
		assert_eq!(
			verify_android_capture(
				&attestation,
				&[&[1]],
				"ERERERERERERERERERERERERERERERERERERERERERE",
				"attempt-1",
				b"msg",
				&signature.to_bytes(),
				SignatureMode::Optional,
			),
			Err(CaptureError::Refused)
		);
	}

	#[test]
	fn a_mismatched_attestation_challenge_is_refused() {
		let (signing, public) = keypair();
		let manifest = b"manifest";
		let signature: Signature = signing.sign(manifest);
		let attestation = Scripted {
			key: ParsedAndroidKey {
				public_sec1: public,
				trusted: true,
				storage: Some(KeyStorage::StrongBox),
				reason: "ok",
			},
		};
		assert_eq!(
			verify_android_capture(
				&attestation,
				&[&[1]],
				"ERERERERERERERERERERERERERERERERERERERERERE",
				"other-attempt",
				manifest,
				&signature.to_bytes(),
				SignatureMode::Optional,
			),
			Err(CaptureError::Refused)
		);
	}

	const CHALLENGE: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
	const ATTEMPT: &str = "11111111-1111-4111-8111-111111111111";
	const REQUIREMENT: &str = "22222222-2222-4222-8222-222222222222";
	const DIGEST: &str = "1a656a301805a7df373828a001d069b7da8442a1428e756de4f8226a821f81ae";

	fn app_keypair() -> (SigningKey, Vec<u8>) {
		let mut scalar = [0_u8; 32];
		scalar[31] = 9;
		let signing = SigningKey::from_slice(&scalar).unwrap();
		let public = signing
			.verifying_key()
			.to_encoded_point(false)
			.as_bytes()
			.to_vec();
		(signing, public)
	}

	fn app_manifest(digest: &str) -> Vec<u8> {
		let request =
			verily_shared::capture_integrity_request_hash(ATTEMPT, REQUIREMENT, CHALLENGE, digest)
				.unwrap();
		verily_shared::capture_provenance_manifest(ATTEMPT, REQUIREMENT, &request, digest).unwrap()
	}

	#[test]
	fn a_signed_manifest_the_server_rebuilds_is_bound() {
		let (signing, public) = app_keypair();
		let manifest = app_manifest(DIGEST);
		assert_eq!(
			std::str::from_utf8(&manifest).unwrap(),
			format!(
				"verily-capture-manifest-v1\nattemptId={ATTEMPT}\nrequirementId={REQUIREMENT}\nrequestHash={}\nevidenceBindingHash={DIGEST}",
				verily_shared::capture_integrity_request_hash(
					ATTEMPT,
					REQUIREMENT,
					CHALLENGE,
					DIGEST
				)
				.unwrap()
			)
		);
		let signature: Signature = signing.sign(&manifest);
		let bound = verify_capture_manifest(
			ATTEMPT,
			REQUIREMENT,
			CHALLENGE,
			DIGEST,
			&manifest,
			&signature.to_bytes(),
			&public,
		)
		.unwrap();
		assert_eq!(bound.manifest(), manifest.as_slice());
		assert_eq!(bound.signature_p1363(), signature.to_bytes().as_slice());
		assert_eq!(bound.public_key_sec1(), public.as_slice());
	}

	#[test]
	fn a_manifest_for_another_file_or_attempt_is_refused() {
		let (signing, public) = app_keypair();
		let signature: Signature = signing.sign(&app_manifest(DIGEST));
		let other_digest = "bb".repeat(32);
		assert_eq!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				CHALLENGE,
				&other_digest,
				&app_manifest(&other_digest),
				&signature.to_bytes(),
				&public,
			),
			Err(CaptureError::Refused)
		);
		// The signature must be over the bytes the server rebuilt, not a
		// self-consistent manifest the phone made up.
		assert_eq!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				CHALLENGE,
				DIGEST,
				&app_manifest(&other_digest),
				&signature.to_bytes(),
				&public,
			),
			Err(CaptureError::Refused)
		);
		assert_eq!(
			verify_capture_manifest(
				"other-attempt",
				REQUIREMENT,
				CHALLENGE,
				DIGEST,
				&app_manifest(DIGEST),
				&signature.to_bytes(),
				&public,
			),
			Err(CaptureError::Refused)
		);
	}

	#[test]
	fn another_key_a_short_signature_and_a_bad_point_are_refused() {
		let (signing, public) = app_keypair();
		let manifest = app_manifest(DIGEST);
		let signature: Signature = signing.sign(&manifest);
		let other_public = keypair().1;
		assert_eq!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				CHALLENGE,
				DIGEST,
				&manifest,
				&signature.to_bytes(),
				&other_public,
			),
			Err(CaptureError::Refused)
		);
		assert_eq!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				CHALLENGE,
				DIGEST,
				&manifest,
				&signature.to_bytes()[..63],
				&public,
			),
			Err(CaptureError::Refused)
		);
		assert_eq!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				CHALLENGE,
				DIGEST,
				&manifest,
				&signature.to_bytes(),
				&[4; 65],
			),
			Err(CaptureError::Refused)
		);
	}

	#[test]
	fn malformed_binding_and_challenge_inputs_are_refused() {
		let (signing, public) = app_keypair();
		let manifest = app_manifest(DIGEST);
		let signature: Signature = signing.sign(&manifest);
		assert!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				CHALLENGE,
				"not-a-digest",
				&manifest,
				&signature.to_bytes(),
				&public,
			)
			.is_err()
		);
		assert!(
			verify_capture_manifest(
				ATTEMPT,
				REQUIREMENT,
				"short",
				DIGEST,
				&manifest,
				&signature.to_bytes(),
				&public,
			)
			.is_err()
		);
	}

	#[test]
	fn the_shared_and_port_manifest_builders_agree() {
		let request =
			verily_shared::capture_integrity_request_hash(ATTEMPT, REQUIREMENT, CHALLENGE, DIGEST)
				.unwrap();
		assert_eq!(
			binding::capture_manifest(ATTEMPT, REQUIREMENT, &request, DIGEST).unwrap(),
			verily_shared::capture_provenance_manifest(ATTEMPT, REQUIREMENT, &request, DIGEST)
				.unwrap()
		);
	}
}
