//! Verily live capture bridge plugin (`"verily-capture"`).
//!
//! Captures fresh photo, video (with concurrent MediaPipe frame streaming),
//! audio, QR venue codes, bounded motion traces, and GPS location observations
//! directly from device sensors. Captured media is hashed on the host and
//! streamed directly to a server-issued upload reservation URL so multi-MB
//! recordings never enter Wasm linear memory.
//!
//! This plugin deliberately exposes **no** gallery, photo library, or document
//! picker methods.

use leptoskit_bridge::codec::{Decoder, Encoder};
use leptoskit_bridge::{Bytes, Error, MethodId};

/// Runtime plugin name in `leptoskit.toml`.
pub const NAME: &str = "verily-capture";

pub const CAPTURE_PHOTO: MethodId = MethodId(0);
pub const START_VIDEO: MethodId = MethodId(1);
pub const STOP_VIDEO: MethodId = MethodId(2);
pub const START_AUDIO: MethodId = MethodId(3);
pub const STOP_AUDIO: MethodId = MethodId(4);
pub const SCAN_QR: MethodId = MethodId(5);
pub const CAPTURE_MOTION: MethodId = MethodId(6);
pub const CAPTURE_LOCATION: MethodId = MethodId(7);
pub const UPLOAD_CAPTURED_FILE: MethodId = MethodId(8);
pub const DISCARD_CAPTURED_FILE: MethodId = MethodId(9);
pub const PREVIEW_CAPTURED_FILE: MethodId = MethodId(10);
pub const INSPECT_REVIEW_MEDIA: MethodId = MethodId(11);
pub const POLL_MOVEMENT: MethodId = MethodId(12);
pub const SOUND_LEVEL: MethodId = MethodId(13);

pub const METHODS: &[MethodId] = &[
	CAPTURE_PHOTO,
	START_VIDEO,
	STOP_VIDEO,
	START_AUDIO,
	STOP_AUDIO,
	SCAN_QR,
	CAPTURE_MOTION,
	CAPTURE_LOCATION,
	UPLOAD_CAPTURED_FILE,
	DISCARD_CAPTURED_FILE,
	PREVIEW_CAPTURED_FILE,
	INSPECT_REVIEW_MEDIA,
	POLL_MOVEMENT,
	SOUND_LEVEL,
];

/// Wire tags shared with the mobile players.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum MediaKind {
	Photo = 0,
	Video = 1,
	Audio = 2,
}

#[cfg(any(test, all(feature = "guest", target_arch = "wasm32")))]
mod playback {
	use super::*;

	pub(super) fn preview(id: &str) -> Result<Bytes, Error> {
		if id.is_empty()
			|| !id
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
		{
			return Err(Error::InvalidArgument);
		}
		let mut enc = Encoder::with_capacity(40);
		enc.bytes(id.as_bytes())?;
		Ok(enc.finish())
	}

	pub(super) fn inspect(url: &str, kind: MediaKind, deadline_ms: u64) -> Result<Bytes, Error> {
		// Only the host parses and authorizes the destination. Require a single
		// version pin here too, and pass the signed bytes through unchanged.
		let (base, query) = url.split_once('?').ok_or(Error::InvalidArgument)?;
		let mut versions = query
			.split('&')
			.filter_map(|pair| pair.strip_prefix("versionId="));
		if deadline_ms == 0
			|| !(base.starts_with("https://") || base.starts_with("http://"))
			|| base.contains('@')
			|| url.contains(['#', '\\'])
			|| url.chars().any(|c| c.is_control() || c.is_whitespace())
			|| versions.next().is_none_or(str::is_empty)
			|| versions.next().is_some()
		{
			return Err(Error::InvalidArgument);
		}
		let mut enc = Encoder::with_capacity(256);
		enc.bytes(url.as_bytes())?;
		enc.u32(kind as u32);
		let [a, b, c, d, e, f, g, h] = deadline_ms.to_le_bytes();
		enc.u32(u32::from_le_bytes([a, b, c, d]));
		enc.u32(u32::from_le_bytes([e, f, g, h]));
		Ok(enc.finish())
	}

	pub(super) fn viewed(reply: &[u8]) -> Result<bool, Error> {
		match reply {
			[1] => Ok(true),
			[0] => Ok(false),
			_ => Err(Error::InvalidArgument),
		}
	}
}

/// Camera lens facing for photo/video capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum CameraFacing {
	Back = 0,
	Front = 1,
}

impl CameraFacing {
	#[must_use]
	pub const fn from_code(code: u32) -> Option<Self> {
		match code {
			0 => Some(Self::Back),
			1 => Some(Self::Front),
			_ => None,
		}
	}
}

/// Host handle and verified digest of one live media capture (photo, video, or audio).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedMedia {
	/// Opaque host-owned temporary capture identifier (never a user-supplied path).
	pub capture_file_id: String,
	/// Lowercase 64-character hex SHA-256 of the exact captured file bytes.
	pub sha256_hex: String,
	/// Exact byte length of the captured file.
	pub byte_length: u64,
	/// Canonical MIME type (`image/jpeg`, `video/mp4`, `audio/mp4`, etc.).
	pub mime_type: String,
	/// Probed media duration in milliseconds (`0` for still photos).
	pub duration_ms: u32,
}

impl CapturedMedia {
	pub fn encode(&self) -> Result<Bytes, Error> {
		if self.capture_file_id.is_empty()
			|| self.sha256_hex.len() != 64
			|| self.byte_length == 0
			|| self.mime_type.is_empty()
		{
			return Err(Error::InvalidArgument);
		}
		let mut enc = Encoder::with_capacity(128);
		enc.bytes(self.capture_file_id.as_bytes())?;
		enc.bytes(self.sha256_hex.as_bytes())?;
		let len = self.byte_length.to_le_bytes();
		enc.u32(u32::from_le_bytes([len[0], len[1], len[2], len[3]]));
		enc.u32(u32::from_le_bytes([len[4], len[5], len[6], len[7]]));
		enc.bytes(self.mime_type.as_bytes())?;
		enc.u32(self.duration_ms);
		Ok(enc.finish())
	}

	pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
		let mut dec = Decoder::new(bytes);
		let capture_file_id = dec.string()?.to_owned();
		let sha256_hex = dec.string()?.to_owned();
		let lo = dec.u32()?.to_le_bytes();
		let hi = dec.u32()?.to_le_bytes();
		let byte_length =
			u64::from_le_bytes([lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]]);
		let mime_type = dec.string()?.to_owned();
		let duration_ms = dec.u32()?;
		dec.finish()?;
		if capture_file_id.is_empty()
			|| sha256_hex.len() != 64
			|| byte_length == 0
			|| mime_type.is_empty()
		{
			return Err(Error::InvalidArgument);
		}
		Ok(Self {
			capture_file_id,
			sha256_hex,
			byte_length,
			mime_type,
			duration_ms,
		})
	}
}

/// Request to start video recording with optional MediaPipe camera session binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartVideoRequest {
	pub facing: CameraFacing,
	pub max_duration_seconds: u32,
	/// 0 records only, 1 requests pose, 2 requests pose and ball.
	pub camera_session_id: u32,
	pub record_audio: bool,
}

impl StartVideoRequest {
	pub fn encode(&self) -> Bytes {
		let mut enc = Encoder::with_capacity(16);
		enc.u32(self.facing as u32);
		enc.u32(self.max_duration_seconds);
		enc.u32(self.camera_session_id);
		enc.u32(u32::from(self.record_audio));
		enc.finish()
	}

	pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
		let mut dec = Decoder::new(bytes);
		let facing = CameraFacing::from_code(dec.u32()?).ok_or(Error::InvalidArgument)?;
		let max_duration_seconds = dec.u32()?;
		let camera_session_id = dec.u32()?;
		let record_audio = match dec.u32()? {
			0 => false,
			1 => true,
			_ => return Err(Error::InvalidArgument),
		};
		dec.finish()?;
		Ok(Self {
			facing,
			max_duration_seconds,
			camera_session_id,
			record_audio,
		})
	}
}

/// Request to upload a host-owned captured file to a server-issued presigned PUT URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadCapturedFileRequest {
	pub capture_file_id: String,
	pub upload_url: String,
	pub mime_type: String,
	pub expected_sha256_hex: String,
}

impl UploadCapturedFileRequest {
	pub fn encode(&self) -> Result<Bytes, Error> {
		if self.capture_file_id.is_empty()
			|| self.upload_url.is_empty()
			|| self.mime_type.is_empty()
			|| self.expected_sha256_hex.len() != 64
		{
			return Err(Error::InvalidArgument);
		}
		let mut enc = Encoder::with_capacity(256);
		enc.bytes(self.capture_file_id.as_bytes())?;
		enc.bytes(self.upload_url.as_bytes())?;
		enc.bytes(self.mime_type.as_bytes())?;
		enc.bytes(self.expected_sha256_hex.as_bytes())?;
		Ok(enc.finish())
	}

	pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
		let mut dec = Decoder::new(bytes);
		let capture_file_id = dec.string()?.to_owned();
		let upload_url = dec.string()?.to_owned();
		let mime_type = dec.string()?.to_owned();
		let expected_sha256_hex = dec.string()?.to_owned();
		dec.finish()?;
		if capture_file_id.is_empty()
			|| upload_url.is_empty()
			|| mime_type.is_empty()
			|| expected_sha256_hex.len() != 64
		{
			return Err(Error::InvalidArgument);
		}
		Ok(Self {
			capture_file_id,
			upload_url,
			mime_type,
			expected_sha256_hex,
		})
	}
}

/// How accurate a live position has to be, and how long to listen for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocationGoal {
	/// Take a position this accurate at once.
	pub good_meters: u32,
	/// Settle for a position this accurate once `settle_ms` has passed.
	pub usable_meters: u32,
	pub settle_ms: u32,
	pub timeout_ms: u32,
}

impl LocationGoal {
	#[must_use]
	pub fn encode(&self) -> Bytes {
		let mut enc = Encoder::with_capacity(16);
		for value in [
			self.good_meters,
			self.usable_meters,
			self.settle_ms,
			self.timeout_ms,
		] {
			enc.u32(value);
		}
		enc.finish()
	}
}

/// Captured live location fix with OS-reported mock/simulation flag.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedLocation {
	pub latitude: f64,
	pub longitude: f64,
	pub accuracy_meters: f64,
	pub captured_at_ms: i64,
	pub is_mock: bool,
}

impl CapturedLocation {
	pub fn encode(&self) -> Bytes {
		let mut enc = Encoder::with_capacity(36);
		for value in [self.latitude, self.longitude, self.accuracy_meters] {
			let b = value.to_le_bytes();
			enc.u32(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
			enc.u32(u32::from_le_bytes([b[4], b[5], b[6], b[7]]));
		}
		let ts = self.captured_at_ms.to_le_bytes();
		enc.u32(u32::from_le_bytes([ts[0], ts[1], ts[2], ts[3]]));
		enc.u32(u32::from_le_bytes([ts[4], ts[5], ts[6], ts[7]]));
		enc.u32(u32::from(self.is_mock));
		enc.finish()
	}

	pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
		let mut dec = Decoder::new(bytes);
		let mut read_f64 = || -> Result<f64, Error> {
			let lo = dec.u32()?.to_le_bytes();
			let hi = dec.u32()?.to_le_bytes();
			let v = f64::from_le_bytes([lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]]);
			if !v.is_finite() {
				return Err(Error::InvalidArgument);
			}
			Ok(v)
		};
		let latitude = read_f64()?;
		let longitude = read_f64()?;
		let accuracy_meters = read_f64()?;
		let ts_lo = dec.u32()?.to_le_bytes();
		let ts_hi = dec.u32()?.to_le_bytes();
		let captured_at_ms = i64::from_le_bytes([
			ts_lo[0], ts_lo[1], ts_lo[2], ts_lo[3], ts_hi[0], ts_hi[1], ts_hi[2], ts_hi[3],
		]);
		let is_mock = match dec.u32()? {
			0 => false,
			1 => true,
			_ => return Err(Error::InvalidArgument),
		};
		dec.finish()?;
		Ok(Self {
			latitude,
			longitude,
			accuracy_meters,
			captured_at_ms,
			is_mock,
		})
	}
}

/// Wasm guest client for calling `"verily-capture"`.
#[cfg(all(feature = "guest", target_arch = "wasm32"))]
pub mod guest {
	use leptoskit_bridge::Error;
	use leptoskit_bridge::codec::{Decoder, Encoder};
	use leptoskit_bridge::guest::Client;

	use super::{
		CAPTURE_LOCATION, CAPTURE_MOTION, CAPTURE_PHOTO, CameraFacing, CapturedLocation,
		CapturedMedia, DISCARD_CAPTURED_FILE, LocationGoal, SCAN_QR, START_AUDIO, START_VIDEO,
		STOP_AUDIO, STOP_VIDEO, StartVideoRequest, UPLOAD_CAPTURED_FILE, UploadCapturedFileRequest,
	};

	#[derive(Clone, Copy)]
	pub struct VerilyCapture(Client);

	impl VerilyCapture {
		pub fn new() -> Result<Self, Error> {
			Client::new(super::NAME).map(Self)
		}

		pub async fn capture_photo(self, facing: CameraFacing) -> Result<CapturedMedia, Error> {
			let mut enc = Encoder::with_capacity(4);
			enc.u32(facing as u32);
			let reply = self.0.call(CAPTURE_PHOTO, &enc.finish())?.await?;
			CapturedMedia::decode(&reply)
		}

		pub async fn start_video(self, req: StartVideoRequest) -> Result<(), Error> {
			let reply = self.0.call(START_VIDEO, &req.encode())?.await?;
			Decoder::new(&reply).finish()
		}

		pub async fn stop_video(self) -> Result<CapturedMedia, Error> {
			let reply = self.0.call(STOP_VIDEO, &[])?.await?;
			CapturedMedia::decode(&reply)
		}

		/// Raw UTF-8 JSON from the recording camera. The host rate limits
		/// empty replies and returns an error when analysis is unavailable.
		pub async fn poll_movement(self) -> Result<super::Bytes, Error> {
			self.0.call(super::POLL_MOVEMENT, &[])?.await
		}

		pub async fn start_audio(self, max_duration_seconds: u32) -> Result<(), Error> {
			let mut enc = Encoder::with_capacity(4);
			enc.u32(max_duration_seconds);
			let reply = self.0.call(START_AUDIO, &enc.finish())?.await?;
			Decoder::new(&reply).finish()
		}

		/// How many decibels the sound being recorded is below the loudest
		/// one that the phone can record, from 0 to 160.
		pub async fn sound_level(self) -> Result<u32, Error> {
			let reply = self.0.call(super::SOUND_LEVEL, &[])?.await?;
			let mut dec = Decoder::new(&reply);
			let below_loudest = dec.u32()?;
			dec.finish()?;
			Ok(below_loudest)
		}

		pub async fn stop_audio(self) -> Result<CapturedMedia, Error> {
			let reply = self.0.call(STOP_AUDIO, &[])?.await?;
			CapturedMedia::decode(&reply)
		}

		pub async fn scan_qr(self) -> Result<String, Error> {
			let reply = self.0.call(SCAN_QR, &[])?.await?;
			let mut dec = Decoder::new(&reply);
			let payload = dec.string()?.to_owned();
			dec.finish()?;
			Ok(payload)
		}

		pub async fn capture_motion(self, duration_ms: u32) -> Result<String, Error> {
			let mut enc = Encoder::with_capacity(4);
			enc.u32(duration_ms);
			let reply = self.0.call(CAPTURE_MOTION, &enc.finish())?.await?;
			let mut dec = Decoder::new(&reply);
			let canonical_json = dec.string()?.to_owned();
			dec.finish()?;
			Ok(canonical_json)
		}

		/// The most accurate position the phone finds, or `None` when it finds
		/// none in time. Android only: Apple devices answer through
		/// `leptoskit_plugin_location`.
		pub async fn capture_location(
			self,
			goal: &LocationGoal,
		) -> Result<Option<CapturedLocation>, Error> {
			let reply = self.0.call(CAPTURE_LOCATION, &goal.encode())?.await?;
			if reply.is_empty() {
				return Ok(None);
			}
			CapturedLocation::decode(&reply).map(Some)
		}

		pub async fn upload_captured_file(
			self,
			req: &UploadCapturedFileRequest,
		) -> Result<Option<String>, Error> {
			let reply = self.0.call(UPLOAD_CAPTURED_FILE, &req.encode()?)?.await?;
			let mut dec = Decoder::new(&reply);
			let version_id = dec.string()?.to_owned();
			dec.finish()?;
			Ok((!version_id.is_empty()).then_some(version_id))
		}

		pub async fn discard_captured_file(self, capture_file_id: &str) -> Result<(), Error> {
			let mut enc = Encoder::with_capacity(40);
			enc.bytes(capture_file_id.as_bytes())?;
			let reply = self.0.call(DISCARD_CAPTURED_FILE, &enc.finish())?.await?;
			Decoder::new(&reply).finish()
		}

		/// Opens an existing host capture without consuming or modifying it.
		pub async fn preview_captured_file(self, capture_file_id: &str) -> Result<bool, Error> {
			let request = super::playback::preview(capture_file_id)?;
			let reply = self.0.call(super::PREVIEW_CAPTURED_FILE, &request)?.await?;
			super::playback::viewed(&reply)
		}

		/// Opens the signed-in reviewer's server-issued link. Only actual
		/// display or playback returns true. Closing before that returns false.
		pub async fn inspect_review_media(
			self,
			url: &str,
			kind: super::MediaKind,
			deadline_ms: u64,
		) -> Result<bool, Error> {
			let request = super::playback::inspect(url, kind, deadline_ms)?;
			let reply = self.0.call(super::INSPECT_REVIEW_MEDIA, &request)?.await?;
			super::playback::viewed(&reply)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// LeptosKit refuses a method that the native plugin doesn't list, even
	/// when the plugin has code for it.
	#[test]
	fn both_phones_list_every_method() {
		let listed = |source: &str, before: &str, after: char| -> Vec<MethodId> {
			let (_, list) = source.split_once(before).expect("the list of methods");
			let (list, _) = list.split_once(after).expect("the end of the list");
			list.split(',')
				.map(|id| MethodId(id.trim().parse().expect("a method's number")))
				.collect()
		};
		let android = listed(
			include_str!("../android/VerilyCapturePlugin.kt"),
			"override val methods: IntArray = intArrayOf(",
			')',
		);
		assert_eq!(android, METHODS);
		let apple = listed(
			include_str!("../apple/VerilyCapturePlugin.swift"),
			"public let methods: [UInt32] = [",
			']',
		);
		// Apple devices use LeptosKit's own location plugin.
		let expected: Vec<_> = METHODS
			.iter()
			.copied()
			.filter(|method| *method != CAPTURE_LOCATION)
			.collect();
		assert_eq!(apple, expected);
		// And this list is every method there is.
		let declared = include_str!("lib.rs")
			.lines()
			.filter(|line| line.starts_with("pub const ") && line.contains(": MethodId = "));
		assert_eq!(METHODS.len(), declared.count());
	}

	#[test]
	fn what_is_read_during_a_recording_has_its_own_registered_methods() {
		assert_eq!([POLL_MOVEMENT, SOUND_LEVEL], [MethodId(12), MethodId(13)]);
		assert!(METHODS.contains(&POLL_MOVEMENT));
		assert!(METHODS.contains(&SOUND_LEVEL));
	}

	#[test]
	fn preview_sends_only_the_capture_handle() {
		assert_eq!(PREVIEW_CAPTURED_FILE, MethodId(10));
		assert!(METHODS.contains(&PREVIEW_CAPTURED_FILE));
		assert_eq!(&playback::preview("cap-1").unwrap()[..], b"\x05\0\0\0cap-1");
		for id in ["", "../other", "/tmp/file", "file:///photo", "a\\b"] {
			assert!(playback::preview(id).is_err());
		}
	}

	#[test]
	fn inspection_preserves_the_versioned_link_and_full_deadline() {
		assert_eq!(INSPECT_REVIEW_MEDIA, MethodId(11));
		assert!(METHODS.contains(&INSPECT_REVIEW_MEDIA));
		let url = "https://storage.invalid/proof?versionId=v%2F1&X-Amz-Signature=signature";
		let deadline = 1_800_123_456_789_u64;
		for (kind, tag) in [
			(MediaKind::Photo, 0_u32),
			(MediaKind::Video, 1),
			(MediaKind::Audio, 2),
		] {
			let data = playback::inspect(url, kind, deadline).unwrap();
			let mut expected = u32::try_from(url.len()).unwrap().to_le_bytes().to_vec();
			expected.extend_from_slice(url.as_bytes());
			expected.extend_from_slice(&tag.to_le_bytes());
			expected.extend_from_slice(&deadline.to_le_bytes());
			assert_eq!(&data[..], expected.as_slice());
		}
		assert!(playback::inspect(url, MediaKind::Photo, 0).is_err());
		for invalid in [
			"",
			"file:///photo?versionId=x",
			"https://storage.invalid/?other=versionId=x",
			"https://storage.invalid/?versionId=",
			"https://storage.invalid/?versionId=v&versionId=w",
		] {
			assert!(playback::inspect(invalid, MediaKind::Photo, deadline).is_err());
		}
	}

	#[test]
	fn playback_needs_one_exact_viewing_flag() {
		assert_eq!(playback::viewed(&[1]), Ok(true));
		assert_eq!(playback::viewed(&[0]), Ok(false));
		for reply in [&[][..], &[2], &[1, 0], &[0, 1]] {
			assert_eq!(playback::viewed(reply), Err(Error::InvalidArgument));
		}
	}

	#[test]
	fn capture_codecs_round_trip() {
		let media = CapturedMedia {
			capture_file_id: "cap-001".to_owned(),
			sha256_hex: "b".repeat(64),
			byte_length: 1_234_567,
			mime_type: "video/mp4".to_owned(),
			duration_ms: 8_500,
		};
		assert_eq!(
			CapturedMedia::decode(&media.encode().unwrap()).unwrap(),
			media
		);

		let start = StartVideoRequest {
			facing: CameraFacing::Front,
			max_duration_seconds: 120,
			camera_session_id: 2,
			record_audio: true,
		};
		assert_eq!(StartVideoRequest::decode(&start.encode()).unwrap(), start);

		let upload = UploadCapturedFileRequest {
			capture_file_id: "cap-001".to_owned(),
			upload_url: "https://storage.example.com/upload?sig=1".to_owned(),
			mime_type: "video/mp4".to_owned(),
			expected_sha256_hex: "b".repeat(64),
		};
		assert_eq!(
			UploadCapturedFileRequest::decode(&upload.encode().unwrap()).unwrap(),
			upload
		);

		let loc = CapturedLocation {
			latitude: 51.5074,
			longitude: -0.1278,
			accuracy_meters: 12.5,
			captured_at_ms: 1_760_000_000_000,
			is_mock: false,
		};
		assert_eq!(CapturedLocation::decode(&loc.encode()).unwrap(), loc);
		// The four little-endian words `LiveLocation.kt` reads, in its order.
		let goal = super::LocationGoal {
			good_meters: 10,
			usable_meters: 65,
			settle_ms: 8_000,
			timeout_ms: 30_000,
		};
		assert_eq!(
			goal.encode().as_ref(),
			[10u32, 65, 8_000, 30_000].map(u32::to_le_bytes).concat()
		);
	}
}
