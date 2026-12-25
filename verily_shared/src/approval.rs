//! What a phone signs when a person confirms a change their agent prepared.
//!
//! An agent can prepare a change to someone's Verily account, never make one.
//! The phone signs the exact text it showed, so the server can tell a
//! person's confirmation from anything an agent could send by itself.
//!
//! These bytes have their own domain. A signature made while capturing proof
//! can never confirm a change, and a confirmation can never stand in for
//! proof.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::Digest;
use sha2::Sha256;
use uuid::Uuid;

use crate::evidence::EvidenceError;
use crate::evidence::normalize_capture_challenge;
use crate::evidence::sha256_hex;

/// Domain of the bytes a phone signs to confirm one request.
pub const AGENT_APPROVAL_DOMAIN: &str = "verily-agent-approval-v1";

/// Domain of the challenge an Android approval key is attested with.
pub const AGENT_APPROVAL_KEY_DOMAIN: &str = "verily-agent-approval-key-v1";

/// The canonical bytes a phone signs to confirm one agent request.
///
/// `change_json` is the text exactly as the server sent it. The phone shows
/// what it parsed from that text, so the signature covers what was shown.
///
/// # Errors
///
/// When the request id is not a UUID, the challenge is not one the server
/// issues, or there is no change to sign.
///
/// # Examples
///
/// ```
/// use verily_shared::agent_approval_manifest;
///
/// let request = "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
/// let challenge = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
/// let one = agent_approval_manifest(request, challenge, r#"{"kind":"pause"}"#).unwrap();
/// let other = agent_approval_manifest(request, challenge, r#"{"kind":"resume"}"#).unwrap();
/// assert_ne!(one, other);
/// ```
pub fn agent_approval_manifest(
	request_id: &str,
	challenge: &str,
	change_json: &str,
) -> Result<Vec<u8>, EvidenceError> {
	let request = request_uuid(request_id)?;
	let challenge = normalize_capture_challenge(challenge)?;
	if change_json.trim().is_empty() {
		return Err(EvidenceError {
			parameter: "change",
			message: "Must not be empty.",
		});
	}
	let digest = sha256_hex(change_json.as_bytes());
	Ok(format!("{AGENT_APPROVAL_DOMAIN}|{request}|{challenge}|{digest}").into_bytes())
}

/// The challenge a fresh Android key is attested with for one confirmation,
/// so the key cannot have been made before the person opened the request.
///
/// # Errors
///
/// When the request id is not a UUID or the challenge is not one the server
/// issues.
pub fn agent_approval_key_challenge(
	request_id: &str,
	challenge: &str,
) -> Result<[u8; 32], EvidenceError> {
	let request = request_uuid(request_id)?;
	let challenge = normalize_capture_challenge(challenge)?;
	Ok(Sha256::digest(format!("{AGENT_APPROVAL_KEY_DOMAIN}|{request}|{challenge}")).into())
}

/// The Play Integrity request hash for one confirmation.
#[must_use]
pub fn agent_approval_integrity_hash(manifest: &[u8]) -> String {
	URL_SAFE_NO_PAD.encode(Sha256::digest(manifest))
}

/// One spelling per request, so both sides build the same bytes.
fn request_uuid(value: &str) -> Result<Uuid, EvidenceError> {
	value.trim().parse().map_err(|_| EvidenceError {
		parameter: "requestId",
		message: "Must be a UUID.",
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	const REQUEST: &str = "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
	const CHALLENGE: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

	#[test]
	fn the_manifest_is_fixed_bytes_over_every_input() {
		let manifest = agent_approval_manifest(REQUEST, CHALLENGE, "{}").unwrap();
		assert_eq!(
			String::from_utf8(manifest.clone()).unwrap(),
			format!(
				"verily-agent-approval-v1|{REQUEST}|{CHALLENGE}|{}",
				sha256_hex(b"{}")
			)
		);
		let other_request = "7f9619ff-8b86-4d01-b42d-00cf4fc964ff";
		let other_challenge = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
		for other in [
			agent_approval_manifest(other_request, CHALLENGE, "{}").unwrap(),
			agent_approval_manifest(REQUEST, other_challenge, "{}").unwrap(),
			agent_approval_manifest(REQUEST, CHALLENGE, "{ }").unwrap(),
		] {
			assert_ne!(manifest, other);
		}
	}

	#[test]
	fn both_sides_agree_on_the_request_id_however_it_is_spelled() {
		assert_eq!(
			agent_approval_manifest(&REQUEST.to_uppercase(), CHALLENGE, "{}").unwrap(),
			agent_approval_manifest(REQUEST, CHALLENGE, "{}").unwrap()
		);
	}

	#[test]
	fn separators_and_foreign_challenges_are_refused() {
		for request in ["", "request", "6f9619ff|8b86", "a=b"] {
			assert!(agent_approval_manifest(request, CHALLENGE, "{}").is_err());
			assert!(agent_approval_key_challenge(request, CHALLENGE).is_err());
		}
		assert!(agent_approval_manifest(REQUEST, "short", "{}").is_err());
		assert!(agent_approval_key_challenge(REQUEST, "short").is_err());
		assert!(agent_approval_manifest(REQUEST, CHALLENGE, " ").is_err());
	}

	#[test]
	fn a_capture_key_can_never_be_an_approval_key() {
		assert_ne!(
			agent_approval_key_challenge(REQUEST, CHALLENGE).unwrap(),
			crate::capture_key_attestation_challenge(CHALLENGE, REQUEST).unwrap()
		);
	}
}
