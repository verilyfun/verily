//! Signed proofs from outside Verily: Reclaim claims and DKIM email receipts.
//!
//! A valid proof authenticates what a source asserted. It says nothing about a
//! camera, a phone, or whether the event happened. Trust anchors and expected
//! content come from server-owned templates, never from the participant.
//!
//! Nothing in Verily calls this module yet, and passing it is not enough to
//! accept a proof. A source adapter still has to bind the source's identity to
//! the signed-in participant and use up the source event in the transaction
//! that settles the attempt. `docs/third-party-proofs.md` lists what has to
//! exist before participants can submit one.

use std::collections::HashMap;
use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use chrono::Utc;
use k256::ecdsa::signature::hazmat::PrehashVerifier;
use rsa::RsaPublicKey;
use rsa::signature::Verifier;
use rsa::traits::PublicKeyParts;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use sha3::Keccak256;

use crate::asn1::hex_lower;

/// Largest proof either verifier reads.
pub const MAX_PROOF_BYTES: usize = 256 * 1024;

const RECLAIM_MAX_AGE_SECONDS: i64 = 600;
const RECEIPT_MAX_AGE_SECONDS: i64 = 86_400;
const MAX_CLOCK_SKEW_SECONDS: i64 = 60;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 998;
const PINNED_RSA_BITS: std::ops::RangeInclusive<usize> = 2048..=4096;
const DKIM_TAGS: [&str; 11] = ["v", "a", "c", "d", "s", "h", "bh", "b", "t", "x", "q"];
const REQUIRED_SIGNED_HEADERS: [&str; 8] = [
	"from",
	"to",
	"date",
	"message-id",
	"subject",
	"mime-version",
	"content-type",
	"content-transfer-encoding",
];

/// Why a proof was refused. For logs and tests, not for participants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SourceProofError {
	#[error("the proof is malformed or outside the supported subset")]
	Unsupported,
	#[error("the proof does not carry the content the template expects")]
	Mismatch,
	#[error("the proof is expired, too old, or dated in the future")]
	NotCurrent,
	#[error("the signature does not verify with the pinned key")]
	Signature,
	#[error("the pinned key is not usable")]
	PinnedKey,
}

/// What a reviewed source adapter expects a Reclaim claim to say.
#[derive(Debug, Clone, Copy)]
pub struct ReclaimTemplate<'a> {
	/// Compared byte for byte. It must pin the source identity and the event
	/// fields, because a signature over parameters someone else chose proves
	/// nothing.
	pub parameters: &'a str,
	/// The attestor's uncompressed secp256k1 key: `0x04`, then x and y.
	pub attestor_public_key: &'a [u8],
}

/// What a reviewed source adapter expects a DKIM-signed receipt to say.
#[derive(Debug, Clone, Copy)]
pub struct ReceiptTemplate<'a> {
	pub domain: &'a str,
	pub selector: &'a str,
	pub sender: &'a str,
	pub recipient: &'a str,
	pub body: &'a str,
	/// Obtained and reviewed by an operator. Nothing here resolves DNS.
	pub public_key: &'a RsaPublicKey,
}

/// Checks a Reclaim attestor's claim signature against a pinned key.
///
/// The context must be empty: it can carry whatever the requesting application
/// put there, so it is not evidence of who owns the source account.
pub fn verify_reclaim_claim(
	proof: &str,
	expected: &ReclaimTemplate<'_>,
	now: DateTime<Utc>,
) -> Result<(), SourceProofError> {
	use SourceProofError::Mismatch;
	use SourceProofError::NotCurrent;
	use SourceProofError::PinnedKey;
	use SourceProofError::Signature;
	use SourceProofError::Unsupported;

	if proof.len() > MAX_PROOF_BYTES {
		return Err(Unsupported);
	}
	let Ok(Value::Object(envelope)) = serde_json::from_str(proof) else {
		return Err(Unsupported);
	};
	let (Some(Value::Object(claim)), Some(Value::String(signature))) =
		(envelope.get("claimData"), envelope.get("signature"))
	else {
		return Err(Unsupported);
	};
	if envelope.len() != 2 || claim.len() != 7 {
		return Err(Unsupported);
	}
	let text = |name: &str| claim.get(name).and_then(Value::as_str).ok_or(Unsupported);
	let owner = text("owner")?;
	let epoch = claim
		.get("epoch")
		.and_then(Value::as_u64)
		.and_then(|epoch| u32::try_from(epoch).ok())
		.ok_or(Unsupported)?;
	let timestamp = claim
		.get("timestampS")
		.and_then(Value::as_i64)
		.ok_or(Unsupported)?;
	if text("provider")? != "http"
		|| !text("context")?.is_empty()
		|| fixed_hex::<20>(owner).is_none()
	{
		return Err(Unsupported);
	}

	let identifier = format!(
		"0x{}",
		hex_lower(&Keccak256::digest(format!(
			"http\n{}\n",
			expected.parameters
		)))
	);
	if text("parameters")? != expected.parameters || text("identifier")? != identifier {
		return Err(Mismatch);
	}
	if !is_current(timestamp, now, RECLAIM_MAX_AGE_SECONDS) {
		return Err(NotCurrent);
	}

	let signature = fixed_hex::<65>(signature).ok_or(Unsupported)?;
	if !matches!(signature[64], 0 | 1 | 27 | 28) {
		return Err(Unsupported);
	}
	let key = Some(expected.attestor_public_key)
		.filter(|key| key.len() == 65 && key[0] == 0x04)
		.and_then(|key| k256::ecdsa::VerifyingKey::from_sec1_bytes(key).ok())
		.ok_or(PinnedKey)?;
	let signature = k256::ecdsa::Signature::from_slice(&signature[..64]).map_err(|_| Signature)?;
	// Anyone can derive the high-S twin of a valid signature, so refuse it.
	if signature.normalize_s().is_some() {
		return Err(Signature);
	}

	let message = format!(
		"{identifier}\n{}\n{timestamp}\n{epoch}",
		owner.to_ascii_lowercase()
	);
	let digest = Keccak256::new()
		.chain_update(format!("\u{19}Ethereum Signed Message:\n{}", message.len()))
		.chain_update(message)
		.finalize();
	key.verify_prehash(&digest, &signature)
		.map_err(|_| Signature)
}

/// Checks a DKIM-signed email receipt against a pinned key and expected body.
///
/// This is a narrow subset of RFC 6376, not a mail client: `relaxed/relaxed`
/// RSA-SHA256 over a complete plain ASCII body, with every header unique.
/// Anything else is refused, including valid mail.
pub fn verify_dkim_receipt(
	email: &str,
	expected: &ReceiptTemplate<'_>,
	now: DateTime<Utc>,
) -> Result<(), SourceProofError> {
	use SourceProofError::Mismatch;
	use SourceProofError::PinnedKey;
	use SourceProofError::Signature;
	use SourceProofError::Unsupported;

	if !PINNED_RSA_BITS.contains(&expected.public_key.n().bits()) {
		return Err(PinnedKey);
	}
	if email.len() > MAX_PROOF_BYTES
		|| !email
			.bytes()
			.all(|byte| matches!(byte, b'\t' | b'\r' | b'\n' | b' '..=b'~'))
		|| email.replace("\r\n", "").contains(['\r', '\n'])
	{
		return Err(Unsupported);
	}
	let (header_block, body) = email.split_once("\r\n\r\n").ok_or(Unsupported)?;
	let headers = unique_headers(header_block)?;
	let header = |name: &str| headers.get(name).map(|value| value.trim());

	if !header("content-type")
		.is_some_and(|value| value.eq_ignore_ascii_case("text/plain; charset=us-ascii"))
		|| !header("content-transfer-encoding")
			.is_some_and(|value| value.eq_ignore_ascii_case("7bit"))
		|| header("mime-version") != Some("1.0")
	{
		return Err(Unsupported);
	}
	if header("from") != Some(expected.sender)
		|| header("to") != Some(expected.recipient)
		|| !expected
			.sender
			.strip_suffix(expected.domain)
			.is_some_and(|mailbox| mailbox.ends_with('@'))
	{
		return Err(Mismatch);
	}

	let signature_header = headers.get("dkim-signature").ok_or(Unsupported)?;
	let tags = signature_tags(signature_header)?;
	let tag = |name: &str| tags.get(name).copied();
	if tag("v") != Some("1")
		|| tag("a") != Some("rsa-sha256")
		|| tag("c") != Some("relaxed/relaxed")
		|| tag("q").is_some_and(|query| query != "dns/txt")
	{
		return Err(Unsupported);
	}
	if tag("d") != Some(expected.domain) || tag("s") != Some(expected.selector) {
		return Err(Mismatch);
	}
	check_signature_dates(tag("t"), tag("x"), now)?;

	let signed_names = signed_header_names(tag("h").ok_or(Unsupported)?, &headers)?;
	let body = relaxed_body(body);
	if body != relaxed_body(expected.body) {
		return Err(Mismatch);
	}
	let body_hash = tag("bh").ok_or(Unsupported)?;
	if without_whitespace(body_hash) != STANDARD.encode(Sha256::digest(&body)) {
		return Err(Signature);
	}

	let mut signing_input = String::new();
	for name in &signed_names {
		signing_input.push_str(&relaxed_header(name, &headers[name]));
		signing_input.push_str("\r\n");
	}
	signing_input.push_str(&relaxed_header(
		"dkim-signature",
		&without_signature_value(signature_header),
	));

	let signature = STANDARD
		.decode(without_whitespace(tag("b").ok_or(Unsupported)?))
		.map_err(|_| Unsupported)?;
	if signature.len() != expected.public_key.size() {
		return Err(Signature);
	}
	let signature =
		rsa::pkcs1v15::Signature::try_from(signature.as_slice()).map_err(|_| Signature)?;
	rsa::pkcs1v15::VerifyingKey::<Sha256>::new(expected.public_key.clone())
		.verify(signing_input.as_bytes(), &signature)
		.map_err(|_| Signature)
}

/// Unfolds a header block. A repeated name is refused, because a mail client
/// could show the copy that the signature does not cover.
fn unique_headers(block: &str) -> Result<HashMap<String, String>, SourceProofError> {
	if block.len() > MAX_HEADER_BYTES {
		return Err(SourceProofError::Unsupported);
	}
	let mut unfolded: Vec<String> = Vec::new();
	for line in block.split("\r\n") {
		if line.len() > MAX_HEADER_LINE_BYTES {
			return Err(SourceProofError::Unsupported);
		}
		if line.starts_with([' ', '\t']) {
			let previous = unfolded.last_mut().ok_or(SourceProofError::Unsupported)?;
			previous.push(' ');
			previous.push_str(line.trim_start_matches([' ', '\t']));
		} else {
			unfolded.push(line.to_string());
		}
	}

	let mut headers = HashMap::new();
	for line in unfolded {
		let (name, value) = line.split_once(':').ok_or(SourceProofError::Unsupported)?;
		let name = name.to_ascii_lowercase();
		if name.is_empty()
			|| !name
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
			|| headers.insert(name, value.to_string()).is_some()
		{
			return Err(SourceProofError::Unsupported);
		}
	}
	Ok(headers)
}

/// Parses the tag list. RFC 6376 ignores unknown tags; this refuses them, so
/// `l=` (which leaves the end of the body unsigned) can never slip through.
fn signature_tags(header: &str) -> Result<HashMap<&str, &str>, SourceProofError> {
	let mut tags = HashMap::new();
	for part in header.split(';').filter(|part| !part.trim().is_empty()) {
		let (name, value) = part.split_once('=').ok_or(SourceProofError::Unsupported)?;
		let name = name.trim();
		if !DKIM_TAGS.contains(&name) || tags.insert(name, value.trim()).is_some() {
			return Err(SourceProofError::Unsupported);
		}
	}
	Ok(tags)
}

fn check_signature_dates(
	issued: Option<&str>,
	expires: Option<&str>,
	now: DateTime<Utc>,
) -> Result<(), SourceProofError> {
	let issued = issued
		.and_then(unix_seconds)
		.ok_or(SourceProofError::Unsupported)?;
	if !is_current(issued, now, RECEIPT_MAX_AGE_SECONDS) {
		return Err(SourceProofError::NotCurrent);
	}
	if let Some(expires) = expires {
		let expires = unix_seconds(expires).ok_or(SourceProofError::Unsupported)?;
		if expires <= now.timestamp() || expires <= issued {
			return Err(SourceProofError::NotCurrent);
		}
	}
	Ok(())
}

/// Every required header must be signed, and every signed header must be
/// present exactly once.
fn signed_header_names(
	tag: &str,
	headers: &HashMap<String, String>,
) -> Result<Vec<String>, SourceProofError> {
	let names: Vec<String> = tag
		.split(':')
		.map(|name| name.trim().to_ascii_lowercase())
		.collect();
	let unique: HashSet<&str> = names.iter().map(String::as_str).collect();
	if unique.len() != names.len()
		|| !REQUIRED_SIGNED_HEADERS
			.iter()
			.all(|name| unique.contains(name))
		|| names
			.iter()
			.any(|name| name == "dkim-signature" || !headers.contains_key(name))
	{
		return Err(SourceProofError::Unsupported);
	}
	Ok(names)
}

fn is_current(issued: i64, now: DateTime<Utc>, max_age_seconds: i64) -> bool {
	let now = now.timestamp();
	(now - max_age_seconds..=now + MAX_CLOCK_SKEW_SECONDS).contains(&issued)
}

fn unix_seconds(value: &str) -> Option<i64> {
	value
		.bytes()
		.all(|byte| byte.is_ascii_digit())
		.then(|| value.parse().ok())
		.flatten()
}

/// RFC 6376 section 3.7: the header is signed with the `b=` value left out and
/// every other byte kept.
fn without_signature_value(header: &str) -> String {
	header
		.split(';')
		.map(|part| match part.split_once('=') {
			Some((name, _)) if name.trim() == "b" => format!("{name}="),
			_ => part.to_string(),
		})
		.collect::<Vec<_>>()
		.join(";")
}

/// RFC 6376 section 3.4.2.
fn relaxed_header(name: &str, value: &str) -> String {
	format!("{name}:{}", collapse_whitespace(value).trim())
}

/// RFC 6376 section 3.4.4.
fn relaxed_body(body: &str) -> String {
	let collapsed = body
		.split("\r\n")
		.map(|line| collapse_whitespace(line).trim_end_matches(' ').to_string())
		.collect::<Vec<_>>()
		.join("\r\n");
	match collapsed.trim_end_matches("\r\n") {
		"" => String::new(),
		body => format!("{body}\r\n"),
	}
}

fn collapse_whitespace(value: &str) -> String {
	let mut collapsed = String::with_capacity(value.len());
	for character in value.chars() {
		if !matches!(character, ' ' | '\t') {
			collapsed.push(character);
		} else if !collapsed.ends_with(' ') {
			collapsed.push(' ');
		}
	}
	collapsed
}

fn without_whitespace(value: &str) -> String {
	value.replace([' ', '\t'], "")
}

/// Decodes `0x` and exactly `N` bytes of hexadecimal.
fn fixed_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
	let digits = value.strip_prefix("0x")?;
	if digits.len() != N * 2 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
		return None;
	}
	let mut bytes = [0; N];
	for (index, byte) in bytes.iter_mut().enumerate() {
		*byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).ok()?;
	}
	Some(bytes)
}
