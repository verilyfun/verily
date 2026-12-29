//! Hash-pinned evidence. Originals are identified and never rewritten.
//!
//! Paths come from authenticated ids. A review link is not part of the seal
//! and is not proof.
//!
//! [`MEDIA_TYPES`] is the only allow-list: a type absent from it is never
//! reserved, confirmed, verified, or reviewed.

use sha2::Digest;
use sha2::Sha256;
use verily_shared::MediaEvidenceKind;

pub const CONTRACT: &str = "verily.evidence-integrity.v1";
pub const OBJECT_PREFIX: &str = "action-evidence/";
/// The first folder below the prefix. It once was the account's id, which a
/// signed link would tell the App or the model provider that opens it.
const FOLDER: &str = "recordings";
pub const MAX_BYTES: u64 = 150 * 1024 * 1024;
/// How many leading bytes [`container_types`] reads. The whole object is
/// still hashed.
pub const SIGNATURE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaType {
	pub content_type: &'static str,
	pub extension: &'static str,
	pub kind: MediaEvidenceKind,
}

const MEDIA_TYPES: &[MediaType] = &[
	MediaType {
		content_type: "video/mp4",
		extension: "mp4",
		kind: MediaEvidenceKind::Video,
	},
	MediaType {
		content_type: "video/quicktime",
		extension: "mov",
		kind: MediaEvidenceKind::Video,
	},
	MediaType {
		content_type: "video/webm",
		extension: "webm",
		kind: MediaEvidenceKind::Video,
	},
	MediaType {
		content_type: "image/jpeg",
		extension: "jpg",
		kind: MediaEvidenceKind::Photo,
	},
	MediaType {
		content_type: "image/png",
		extension: "png",
		kind: MediaEvidenceKind::Photo,
	},
	MediaType {
		content_type: "image/heic",
		extension: "heic",
		kind: MediaEvidenceKind::Photo,
	},
	MediaType {
		content_type: "audio/mp4",
		extension: "m4a",
		kind: MediaEvidenceKind::Audio,
	},
	MediaType {
		content_type: "audio/webm",
		extension: "webm",
		kind: MediaEvidenceKind::Audio,
	},
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EvidenceError {
	#[error("evidence identity was refused")]
	Refused,
	#[error("the sealed evidence no longer matches the stored object")]
	Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expectation {
	pub attempt_id: String,
	pub requirement_id: String,
	pub media: MediaType,
	pub byte_length: u64,
	pub storage_path: String,
}

impl Expectation {
	/// `recording_id` is the server's id for this one recording, so a second
	/// take never shares an object with the first.
	pub fn new(
		attempt_id: &str,
		requirement_id: &str,
		recording_id: &str,
		content_type: &str,
		byte_length: u64,
	) -> Result<Self, EvidenceError> {
		let media = media_type(content_type).ok_or(EvidenceError::Refused)?;
		if byte_length == 0 || byte_length > max_bytes(media.kind) {
			return Err(EvidenceError::Refused);
		}
		let attempt_id = uuid(attempt_id)?;
		let requirement_id = uuid(requirement_id)?;
		let storage_path = format!(
			"{OBJECT_PREFIX}{FOLDER}/{attempt_id}/{requirement_id}/{}.{}",
			uuid(recording_id)?,
			media.extension
		);
		Ok(Self {
			attempt_id,
			requirement_id,
			media,
			byte_length,
			storage_path,
		})
	}
}

/// Whether `storage_path` is a recording made for this one proof.
#[must_use]
pub fn stored_for(storage_path: &str, attempt_id: &str, requirement_id: &str) -> bool {
	storage_path
		.strip_prefix(OBJECT_PREFIX)
		.and_then(|path| path.split_once('/'))
		.and_then(|(_folder, path)| path.strip_prefix(attempt_id)?.strip_prefix('/'))
		.and_then(|path| path.strip_prefix(requirement_id)?.strip_prefix('/'))
		.is_some_and(|file| !file.is_empty() && !file.contains('/'))
}

/// What storage reported after reading the object the server reserved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
	pub version_id: String,
	pub sha256_digest: String,
	pub byte_length: u64,
	pub content_type: String,
	/// The types the stored bytes can be, from [`container_types`].
	pub container_types: &'static [&'static str],
}

/// A version-pinned identity. It holds no media bytes and no review URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seal {
	pub storage_path: String,
	pub storage_version_id: String,
	pub sha256_digest: String,
	pub byte_length: u64,
	pub content_type: String,
	/// Digest of the canonical identity. It does not replace the media hash.
	pub binding_digest: String,
}

pub fn seal_inspection(
	expectation: &Expectation,
	storage_path: &str,
	inspection: &Inspection,
) -> Result<Seal, EvidenceError> {
	if storage_path != expectation.storage_path
		|| inspection.byte_length != expectation.byte_length
		|| !content_type_matches(&inspection.content_type, expectation.media.content_type)
		|| !inspection
			.container_types
			.contains(&expectation.media.content_type)
	{
		return Err(EvidenceError::Refused);
	}
	seal(
		storage_path,
		&inspection.version_id,
		&inspection.sha256_digest,
		inspection.byte_length,
		expectation.media.content_type,
	)
}

pub fn validate_persisted(
	expectation: &Expectation,
	storage_path: &str,
	storage_version_id: &str,
	sha256_digest: &str,
	byte_length: u64,
	content_type: &str,
) -> Result<Seal, EvidenceError> {
	if storage_path != expectation.storage_path
		|| byte_length != expectation.byte_length
		|| content_type != expectation.media.content_type
	{
		return Err(EvidenceError::Refused);
	}
	seal(
		storage_path,
		storage_version_id,
		sha256_digest,
		byte_length,
		content_type,
	)
}

pub fn assert_unchanged(sealed: &Seal, inspection: &Inspection) -> Result<(), EvidenceError> {
	if !content_type_matches(&inspection.content_type, &sealed.content_type) {
		return Err(EvidenceError::Changed);
	}
	let again = seal(
		&sealed.storage_path,
		&inspection.version_id,
		&inspection.sha256_digest,
		inspection.byte_length,
		&sealed.content_type,
	)?;
	if again.binding_digest == sealed.binding_digest {
		Ok(())
	} else {
		Err(EvidenceError::Changed)
	}
}

/// Digest of bytes the server read. Callers pass those bytes, not a phone digest.
pub fn digest_stored_bytes(bytes: &[u8]) -> String {
	crate::binding::sha256_hex(bytes)
}

#[cfg(test)]
pub(crate) fn seal_for_test(
	storage_path: &str,
	storage_version_id: &str,
	sha256_digest: &str,
	byte_length: u64,
	content_type: &str,
) -> Result<Seal, EvidenceError> {
	seal(
		storage_path,
		storage_version_id,
		sha256_digest,
		byte_length,
		content_type,
	)
}

fn seal(
	storage_path: &str,
	storage_version_id: &str,
	sha256_digest: &str,
	byte_length: u64,
	content_type: &str,
) -> Result<Seal, EvidenceError> {
	let version = validate_version(storage_version_id)?;
	let digest =
		crate::binding::normalize_sha256(sha256_digest).map_err(|_| EvidenceError::Refused)?;
	let content_type = content_type.trim().to_ascii_lowercase();
	if media_type(&content_type).is_none() || byte_length == 0 || byte_length > MAX_BYTES {
		return Err(EvidenceError::Refused);
	}
	let canonical = [
		CONTRACT,
		storage_path,
		version.as_str(),
		digest.as_str(),
		&byte_length.to_string(),
		content_type.as_str(),
	]
	.join("\n");
	let binding_digest = encode_hex(&Sha256::digest(canonical.as_bytes()));
	Ok(Seal {
		storage_path: storage_path.to_string(),
		storage_version_id: version,
		sha256_digest: digest,
		byte_length,
		content_type,
		binding_digest,
	})
}

/// The accepted encoding named by `content_type`, if there is one.
#[must_use]
pub fn media_type(content_type: &str) -> Option<MediaType> {
	let normalized = content_type.trim().to_ascii_lowercase();
	MEDIA_TYPES
		.iter()
		.copied()
		.find(|media| media.content_type == normalized)
}

/// The largest upload for one proof of `kind`.
#[must_use]
pub const fn max_bytes(kind: MediaEvidenceKind) -> u64 {
	match kind {
		MediaEvidenceKind::Video => 150 * 1024 * 1024,
		MediaEvidenceKind::Photo => 20 * 1024 * 1024,
		MediaEvidenceKind::Audio => 50 * 1024 * 1024,
	}
}

/// Storage may add parameters, such as `video/mp4; codecs=avc1`.
fn content_type_matches(reported: &str, expected: &str) -> bool {
	reported
		.split(';')
		.next()
		.is_some_and(|reported| reported.trim().eq_ignore_ascii_case(expected))
}

/// The content types whose container matches the first bytes of a file.
///
/// It names the container and does not parse tracks: an MP4 fits both
/// `video/mp4` and `audio/mp4`, and the verifier still judges what it shows.
#[must_use]
pub fn container_types(prefix: &[u8]) -> &'static [&'static str] {
	let prefix = &prefix[..prefix.len().min(SIGNATURE_BYTES)];
	if prefix.starts_with(&[0xff, 0xd8, 0xff]) {
		return &["image/jpeg"];
	}
	if prefix.starts_with(b"\x89PNG\r\n\x1a\n") {
		return &["image/png"];
	}
	if ebml_doc_type(prefix) == Some(b"webm") {
		return &["video/webm", "audio/webm"];
	}
	let Some((major, brands)) = iso_brands(prefix) else {
		return &[];
	};
	if matches!(
		&major,
		b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
	) {
		return &["image/heic"];
	}
	if brands.contains(b"qt  ") {
		return &["video/quicktime"];
	}
	if matches!(&major, b"M4A " | b"M4B " | b"M4P ") {
		return &["audio/mp4"];
	}
	if brands.iter().any(is_mp4_brand) {
		return &["video/mp4", "audio/mp4"];
	}
	&[]
}

/// The `DocType` in the header that opens a Matroska or `WebM` file.
/// ([RFC 8794](https://www.rfc-editor.org/rfc/rfc8794.html#name-ebml-header))
fn ebml_doc_type(bytes: &[u8]) -> Option<&[u8]> {
	let (size, rest) = ebml_size(bytes.strip_prefix(&[0x1a, 0x45, 0xdf, 0xa3])?)?;
	let mut header = &rest[..rest.len().min(size)];
	loop {
		let id = header.get(..header.first()?.leading_zeros() as usize + 1)?;
		let (size, rest) = ebml_size(&header[id.len()..])?;
		let (value, rest) = rest.split_at_checked(size)?;
		if id == [0x42, 0x82] {
			// Writers may pad a text with zeros.
			return value.split(|byte| *byte == 0).next();
		}
		header = rest;
	}
}

/// An element's size, and what follows it. The zeros in front of its first set
/// bit count the bytes that come after the first one.
fn ebml_size(bytes: &[u8]) -> Option<(usize, &[u8])> {
	let first = *bytes.first()?;
	let (size, rest) = bytes.split_at_checked(first.leading_zeros() as usize + 1)?;
	let marker = 0x80_u8.checked_shr(first.leading_zeros())?;
	let size = size[1..]
		.iter()
		.fold(u64::from(first ^ marker), |size, byte| {
			size << 8 | u64::from(*byte)
		});
	Some((usize::try_from(size).ok()?, rest))
}

fn is_mp4_brand(brand: &[u8; 4]) -> bool {
	brand.starts_with(b"3g")
		|| matches!(
			brand,
			b"isom"
				| b"iso2"
				| b"iso3"
				| b"iso4"
				| b"iso5"
				| b"iso6"
				| b"mp41"
				| b"mp42"
				| b"avc1"
				| b"dash"
				| b"cmfc"
				| b"cmfs"
				| b"M4V "
				| b"M4VH"
				| b"M4VP"
				| b"F4V "
				| b"MSNV"
		)
}

/// The major brand, and every brand the opening `ftyp` box names. `None` when
/// the bytes do not open with one.
fn iso_brands(bytes: &[u8]) -> Option<([u8; 4], Vec<[u8; 4]>)> {
	let declared = u32::from_be_bytes(*bytes.first_chunk()?);
	if bytes.get(4..8)? != b"ftyp" || declared < 16 || bytes.len() < 16 {
		return None;
	}
	let end = usize::try_from(declared).ok()?.min(bytes.len());
	let major: [u8; 4] = *bytes[8..].first_chunk()?;
	let mut brands = vec![major];
	// Four bytes of minor version sit between the major and compatible brands.
	brands.extend(bytes[16..end].as_chunks().0);
	Some((major, brands))
}

fn uuid(value: &str) -> Result<String, EvidenceError> {
	let bytes = value.as_bytes();
	if bytes.len() != 36 {
		return Err(EvidenceError::Refused);
	}
	for (index, byte) in bytes.iter().enumerate() {
		let ok = if matches!(index, 8 | 13 | 18 | 23) {
			*byte == b'-'
		} else {
			byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
		};
		if !ok {
			return Err(EvidenceError::Refused);
		}
	}
	Ok(value.to_string())
}

fn validate_version(value: &str) -> Result<String, EvidenceError> {
	let bytes = value.as_bytes();
	let length_ok = (8..=256).contains(&bytes.len());
	let alphabet = bytes
		.iter()
		.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'));
	if length_ok && alphabet && bytes.first().is_some_and(u8::is_ascii_alphanumeric) {
		Ok(value.to_string())
	} else {
		Err(EvidenceError::Refused)
	}
}

fn encode_hex(bytes: &[u8]) -> String {
	const HEX: &[u8; 16] = b"0123456789abcdef";
	let mut out = String::with_capacity(bytes.len() * 2);
	for byte in bytes {
		out.push(HEX[(byte >> 4) as usize] as char);
		out.push(HEX[(byte & 0x0f) as usize] as char);
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn expectation() -> Expectation {
		Expectation::new(
			"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
			"cccccccc-cccc-4ccc-8ccc-cccccccccccc",
			"dddddddd-dddd-4ddd-8ddd-dddddddddddd",
			"image/jpeg",
			12,
		)
		.unwrap()
	}

	#[test]
	fn seal_pins_the_stored_object_and_a_later_read_must_match() {
		let expectation = expectation();
		let inspection = Inspection {
			version_id: format!("local-sha256-{}", "ab".repeat(32)),
			sha256_digest: "ab".repeat(32),
			byte_length: 12,
			content_type: "image/jpeg".to_string(),
			container_types: &["image/jpeg"],
		};
		let sealed = seal_inspection(&expectation, &expectation.storage_path, &inspection).unwrap();
		assert_eq!(
			sealed.binding_digest,
			"77ae29bc9468fadf1d6ffacbd7ebd057bd13b80a0f8b870c8385023e599ead2f"
		);
		assert!(assert_unchanged(&sealed, &inspection).is_ok());
		let mut moved = inspection.clone();
		moved.sha256_digest = "cd".repeat(32);
		assert_eq!(
			assert_unchanged(&sealed, &moved),
			Err(EvidenceError::Changed)
		);
	}

	#[test]
	fn a_file_that_only_claims_its_type_is_not_sealed() {
		let expectation = expectation();
		for container_types in [&[][..], &["image/png"], &["video/mp4", "audio/mp4"]] {
			assert_eq!(
				seal_inspection(
					&expectation,
					&expectation.storage_path,
					&Inspection {
						version_id: format!("local-sha256-{}", "ab".repeat(32)),
						sha256_digest: "ab".repeat(32),
						byte_length: 12,
						content_type: "image/jpeg".to_string(),
						container_types,
					}
				),
				Err(EvidenceError::Refused)
			);
		}
	}

	#[test]
	fn containers_are_recognised_from_their_first_bytes() {
		fn ftyp(brands: &[&[u8; 4]]) -> Vec<u8> {
			let length = u32::try_from(12 + brands.len() * 4).unwrap();
			let mut bytes = length.to_be_bytes().to_vec();
			bytes.extend(b"ftyp");
			bytes.extend(brands[0]);
			bytes.extend([0, 0, 2, 0]);
			for brand in &brands[1..] {
				bytes.extend(*brand);
			}
			// The next box is not a brand, whatever it spells.
			bytes.extend(b"qt  heic");
			bytes
		}
		let mut webm = vec![0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x82, 0x84];
		webm.extend(b"webm");
		let mut matroska = webm.clone();
		matroska.truncate(8);
		matroska.extend(b"matroska");
		// The type can follow other elements, and be padded with zeros.
		let mut padded = vec![0x1a, 0x45, 0xdf, 0xa3, 0x01, 0, 0, 0, 0, 0, 0, 13];
		padded.extend([0x42, 0x86, 0x81, 1, 0x42, 0x82, 0x86]);
		padded.extend(b"webm\0\0");
		// Naming it elsewhere in the file does not make it one.
		let mut named_later = matroska.clone();
		named_later[4] = 0x8b;
		named_later.extend(b"\x42\x82\x84webm");
		let mut cut_short = webm.clone();
		cut_short.truncate(10);
		let mp4 = &["video/mp4", "audio/mp4"][..];
		for (bytes, expected) in [
			(vec![0xff, 0xd8, 0xff, 0xe0], &["image/jpeg"][..]),
			(b"\x89PNG\r\n\x1a\nIHDR".to_vec(), &["image/png"]),
			(webm, &["video/webm", "audio/webm"]),
			(padded, &["video/webm", "audio/webm"]),
			(matroska, &[]),
			(named_later, &[]),
			(cut_short, &[]),
			(vec![0x1a, 0x45, 0xdf, 0xa3, 0x00, 0x00], &[]),
			(ftyp(&[b"mp42", b"isom", b"mp42"]), mp4),
			(ftyp(&[b"XXXX", b"3gp5"]), mp4),
			(ftyp(&[b"qt  ", b"qt  "]), &["video/quicktime"]),
			(ftyp(&[b"mp42", b"qt  "]), &["video/quicktime"]),
			(ftyp(&[b"M4A ", b"mp42", b"isom"]), &["audio/mp4"]),
			(ftyp(&[b"heic", b"mif1", b"mp42"]), &["image/heic"]),
			(ftyp(&[b"XXXX", b"YYYY"]), &[]),
			(b"\x00\x00\x00\x0cftypmp42".to_vec(), &[]),
			(b"\x00\x00\x00\x08ftypmp42\x00\x00\x02\x00".to_vec(), &[]),
			(b"<html><script>webm</script>".to_vec(), &[]),
			(Vec::new(), &[]),
		] {
			assert_eq!(container_types(&bytes), expected, "{bytes:?}");
		}
	}

	#[test]
	fn a_type_with_parameters_is_the_same_type() {
		assert!(content_type_matches("Video/MP4; codecs=avc1", "video/mp4"));
		assert!(!content_type_matches("video/mp4-evil", "video/mp4"));
		assert!(!content_type_matches("", "video/mp4"));
	}

	#[test]
	fn a_recording_belongs_to_one_proof() {
		let expected = expectation();
		let path = &expected.storage_path;
		let (attempt, requirement) = (&expected.attempt_id, &expected.requirement_id);
		assert!(stored_for(path, attempt, requirement));
		assert!(!stored_for(path, requirement, attempt));
		assert!(!stored_for(path, attempt, &requirement[..35]));
		assert!(!stored_for(&path[1..], attempt, requirement));
		assert!(!stored_for(&format!("{path}/x"), attempt, requirement));
		assert!(!stored_for(
			&format!("{OBJECT_PREFIX}a/{attempt}/{requirement}/"),
			attempt,
			requirement
		));
	}

	#[test]
	fn a_client_chosen_path_or_url_is_not_an_expectation() {
		assert!(
			Expectation::new(
				"not-a-uuid",
				"cccccccc-cccc-4ccc-8ccc-cccccccccccc",
				"dddddddd-dddd-4ddd-8ddd-dddddddddddd",
				"image/jpeg",
				12
			)
			.is_err()
		);
		assert!(
			Expectation::new(
				"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
				"cccccccc-cccc-4ccc-8ccc-cccccccccccc",
				"dddddddd-dddd-4ddd-8ddd-dddddddddddd",
				"text/html",
				12
			)
			.is_err()
		);
	}

	#[test]
	fn stored_bytes_are_hashed_by_the_server() {
		assert_eq!(
			digest_stored_bytes(b"jpeg-bytes!!"),
			crate::binding::sha256_hex(b"jpeg-bytes!!")
		);
	}

	/// The phones refuse a review link they don't expect, and nothing else
	/// notices when the server starts to write different ones.
	#[test]
	fn the_phone_viewers_open_everything_the_server_accepts() {
		let mebibytes = MAX_BYTES / (1024 * 1024);
		let android = include_str!("../../verily_capture/android/EvidenceSource.kt");
		let apple = [
			include_str!("../../verily_capture/apple/EvidenceRequest.swift"),
			include_str!("../../verily_capture/apple/EvidenceDownload.swift"),
		]
		.concat();
		assert!(android.contains(&format!("MAX_BYTES = {mebibytes}L * 1024 * 1024")));
		assert!(apple.contains(&format!("byteLimit = {mebibytes} * 1024 * 1024")));
		for viewer in [android, &apple] {
			assert!(viewer.contains(&format!("/{OBJECT_PREFIX}")));
			for media in MEDIA_TYPES {
				assert!(
					viewer.contains(&format!("\"{}\"", media.content_type)),
					"{}",
					media.content_type
				);
			}
		}
		for media in MEDIA_TYPES {
			assert!(apple.contains(&format!("\"{}\"", media.extension)));
		}
	}
}
