//! Calls the shell's native live-capture, attestation, and MediaPipe plugins
//! (`verily-capture`, `verily-attest`, `mediapipe`), and reads positions through
//! [`crate::location`].
//!
//! `beginCapture` must have already succeeded before any capture function runs.
//! On Android, the key attestation challenge (`SHA-256(captureChallenge || attemptId)`)
//! is always prepared on `verily-attest` BEFORE any camera, microphone, sensor,
//! or QR scanner opens. On iOS, a single account-bound Secure Enclave App Attest
//! key is registered on first use and reused for assertions. This module NEVER
//! opens an image picker, document picker, or photo gallery.

use crate::live;
use crate::location::{Fix, LocationFault};
use crate::model::CaptureWindow;
use crate::model::ProofKind;

pub(crate) mod coaching;

#[cfg(any(
	all(test, feature = "android"),
	all(feature = "native", target_arch = "wasm32")
))]
const VIDEO_RECORD_AUDIO: bool = true;

/// What the screen does after `beginCapture` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureStep {
	/// The shell plugin may open. This is the only success.
	OpenPlugin,
	/// The shell has no capture plugin. The screen shows the failure copy.
	PluginMissing,
}

/// Live capture continues only when the shell plugin is installed.
#[must_use]
pub const fn next_capture_step(plugin_ready: bool) -> CaptureStep {
	if plugin_ready {
		CaptureStep::OpenPlugin
	} else {
		CaptureStep::PluginMissing
	}
}

/// Why a live capture, upload, or attestation did not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFault {
	/// The shell did not register the plugin. Not a reason to pick a file.
	PluginMissing,
	/// Access was refused or cancelled, or capture did not yield valid live proof.
	Rejected,
}

/// Metadata and host handle for one captured photo, video, or audio file.
///
/// The raw bytes remain in host storage and are streamed directly to the
/// server's upload reservation URL so large media never enters Wasm RAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedMediaInfo {
	pub capture_file_id: String,
	pub sha256_hex: String,
	pub byte_length: u64,
	pub mime_type: String,
	pub duration_ms: u32,
}

/// Signed attestation bundle produced by `verily-attest` after capture.
///
/// On Android `payload_b64` is the certificate chain (base64 JSON array) and
/// `manifest_b64`/`signature_b64` are the canonical capture manifest and the
/// window key's IEEE P1363 signature over it. iOS keeps its assertion in
/// `payload_b64`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAttestationPayload {
	pub platform: &'static str,
	pub payload_b64: String,
	pub manifest_b64: Option<String>,
	pub signature_b64: Option<String>,
	pub key_id_b64: Option<String>,
	pub integrity_token: Option<String>,
}

fn ensure_capture_policy(
	window: &CaptureWindow,
	kinds: &[ProofKind],
) -> Result<[u8; 32], HostFault> {
	if !kinds.contains(&window.kind)
		|| !live::plugin_allowed(live::CAMERA)
		|| !live::plugin_allowed(live::APP_INTEGRITY)
		|| !live::plugin_allowed(live::PERMISSIONS)
		|| live::plugin_allowed(live::IMAGE_PICKER)
		|| live::plugin_allowed(live::DOCUMENT_PICKER)
	{
		return Err(HostFault::Rejected);
	}
	let challenge = live::key_challenge(window).map_err(|_| HostFault::Rejected)?;
	if next_capture_step(capture_ready()) != CaptureStep::OpenPlugin {
		return Err(HostFault::PluginMissing);
	}
	Ok(challenge)
}

/// Prepares the per-window attested hardware key and captures one live photo.
///
/// Never falls back to a photo library or file picker.
pub async fn capture_photo(window: &CaptureWindow) -> Result<CapturedMediaInfo, HostFault> {
	let challenge = ensure_capture_policy(window, &[ProofKind::Photo])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::capture_photo(window, &challenge).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = challenge;
		Err(HostFault::PluginMissing)
	}
}

/// Prepares the per-window attested hardware key and starts continuous video or
/// audio recording. Call [`stop_recording`] when the participant finishes.
pub async fn start_recording(window: &CaptureWindow) -> Result<(), HostFault> {
	let challenge = ensure_capture_policy(window, &[ProofKind::Video, ProofKind::Audio])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::start_recording(window, &challenge).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = challenge;
		Err(HostFault::PluginMissing)
	}
}

/// Stops an active video or audio recording and returns its verified digest and
/// host capture file handle.
pub async fn stop_recording(window: &CaptureWindow) -> Result<CapturedMediaInfo, HostFault> {
	if next_capture_step(capture_ready()) != CaptureStep::OpenPlugin {
		return Err(HostFault::PluginMissing);
	}
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::stop_recording(window).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = window;
		Err(HostFault::PluginMissing)
	}
}

/// Only mobile guests have a native media viewer.
pub(crate) const MOBILE_VIEWER: bool = cfg!(all(
	target_arch = "wasm32",
	any(feature = "android", feature = "ios"),
	not(feature = "web")
));

/// Preview uses the same opaque handle as upload and discard. The file stays
/// with the host even when the participant closes the player early.
pub(crate) async fn preview_capture(media: &CapturedMediaInfo) -> Result<bool, HostFault> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin
			.preview_captured_file(&media.capture_file_id)
			.await
			.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = media;
		Err(HostFault::PluginMissing)
	}
}

/// Pass the private link and its original expiry straight to the mobile viewer.
/// Only a positive playback response counts as inspection.
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub(crate) async fn inspect_review_media(
	url: &str,
	kind: ProofKind,
	deadline_ms: u64,
) -> Result<bool, HostFault> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		use verily_capture::MediaKind;

		if !MOBILE_VIEWER {
			return Err(HostFault::PluginMissing);
		}
		let kind = match kind {
			ProofKind::Photo => MediaKind::Photo,
			ProofKind::Video => MediaKind::Video,
			ProofKind::Audio => MediaKind::Audio,
			_ => return Err(HostFault::Rejected),
		};
		let now = leptoskit::query::now_ms();
		if now == 0 || now >= deadline_ms {
			return Err(HostFault::Rejected);
		}
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin
			.inspect_review_media(url, kind, deadline_ms)
			.await
			.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = (url, kind, deadline_ms);
		Err(HostFault::PluginMissing)
	}
}

/// Streams a host-owned captured media file directly to a server-issued
/// presigned PUT URL. A missing immutable version cannot be confirmed.
pub async fn upload_captured_file(
	capture_file_id: &str,
	upload_url: &str,
	mime_type: &str,
	expected_sha256_hex: &str,
) -> Result<String, HostFault> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		let version_id = plugin
			.upload_captured_file(&verily_capture::UploadCapturedFileRequest {
				capture_file_id: capture_file_id.to_owned(),
				upload_url: upload_url.to_owned(),
				mime_type: mime_type.to_owned(),
				expected_sha256_hex: expected_sha256_hex.to_owned(),
			})
			.await
			.map_err(|_| HostFault::Rejected)?;
		version_id
			.filter(|id| !id.trim().is_empty() && !id.trim().eq_ignore_ascii_case("null"))
			.ok_or(HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = (capture_file_id, upload_url, mime_type, expected_sha256_hex);
		Err(HostFault::PluginMissing)
	}
}

/// Deletes a temporary host-owned capture file after upload or retake.
pub async fn discard_captured_file(capture_file_id: &str) {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		if !capture_file_id.is_empty()
			&& let Ok(plugin) = verily_capture::guest::VerilyCapture::new()
		{
			let _ = plugin.discard_captured_file(capture_file_id).await;
		}
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = capture_file_id;
	}
}

// The Android plugin accepts only lowercase UUID-shaped aliases and reuses an
// existing key for an alias. A new challenge must always select a new key.
#[cfg(any(test, all(feature = "native", target_arch = "wasm32")))]
fn capture_key_alias(window: &CaptureWindow) -> String {
	let hash = verily_shared::sha256_hex(window.challenge.as_bytes());
	format!(
		"{}-{}-{}-{}-{}",
		&hash[..8],
		&hash[8..12],
		&hash[12..16],
		&hash[16..20],
		&hash[20..32]
	)
}

/// Signs and attests `digest_hex` using `verily-attest` on native targets.
///
/// The signed bytes are the canonical capture manifest for this window, not
/// the digest text. On iOS, automatically registers the account's Secure
/// Enclave App Attest key with the backend on first use before generating the
/// assertion.
pub async fn attest_captured_digest(
	window: &CaptureWindow,
	digest_hex: &str,
	account_id: &str,
) -> Result<DeviceAttestationPayload, HostFault> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::attest_digest(window, digest_hex, account_id).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = (window, digest_hex, account_id);
		Err(HostFault::PluginMissing)
	}
}

/// Prepares the per-window attested key (on Android) and scans a rotating venue
/// QR code through `verily-capture` on native mobile.
pub async fn scan_venue_qr(window: &CaptureWindow) -> Result<String, HostFault> {
	let challenge = ensure_capture_policy(window, &[ProofKind::VenueCode])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::prepare_capture(window, &challenge).await?;
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin.scan_qr().await.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = challenge;
		Err(HostFault::PluginMissing)
	}
}

/// Prepares the per-window attested key (on Android) and captures a bounded
/// canonical device motion trace JSON via `verily-capture`.
pub async fn capture_motion_trace(
	window: &CaptureWindow,
	duration_ms: u32,
) -> Result<String, HostFault> {
	let challenge = ensure_capture_policy(window, &[ProofKind::Movement])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::prepare_capture(window, &challenge).await?;
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin
			.capture_motion(duration_ms.clamp(1_000, 30_000))
			.await
			.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = (challenge, duration_ms);
		Err(HostFault::PluginMissing)
	}
}

/// Why a place check has no position to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceFault {
	Host(HostFault),
	Location(LocationFault),
}

impl From<HostFault> for PlaceFault {
	fn from(fault: HostFault) -> Self {
		Self::Host(fault)
	}
}

impl From<LocationFault> for PlaceFault {
	fn from(fault: LocationFault) -> Self {
		Self::Location(fault)
	}
}

/// Prepares the per-window attested key (on Android) and reads one live
/// position for a place check. Refuses a position that software supplied, or
/// that the platform can't vouch for.
pub async fn capture_location_fix(window: &CaptureWindow) -> Result<Fix, PlaceFault> {
	let challenge = ensure_capture_policy(window, &[ProofKind::Presence])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::prepare_capture(window, &challenge).await?;
		let fix = crate::location::place().await?;
		match fix.simulated {
			Some(false) => Ok(fix),
			Some(true) => Err(LocationFault::Simulated.into()),
			None => Err(LocationFault::Unavailable.into()),
		}
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = challenge;
		Err(HostFault::PluginMissing.into())
	}
}

fn capture_ready() -> bool {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		verily_capture::guest::VerilyCapture::new().is_ok()
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		false
	}
}

// The Apple camera and recorder ask for their own access.
#[cfg(all(feature = "android", any(test, target_arch = "wasm32")))]
mod android_permissions {
	use leptoskit_bridge::Error;
	use leptoskit_plugin_permissions::Authorization;
	use leptoskit_plugin_permissions::Permission;
	use leptoskit_plugin_permissions::Status;

	use super::HostFault;
	use super::ProofKind;

	fn needs(kind: ProofKind, record_audio: bool) -> &'static [Permission] {
		use Permission::{Camera, Microphone};
		match kind {
			ProofKind::Video if record_audio => &[Camera, Microphone],
			ProofKind::Video | ProofKind::Photo | ProofKind::VenueCode => &[Camera],
			ProofKind::Audio => &[Microphone],
			// `crate::location` asks for location access itself.
			ProofKind::Presence | ProofKind::Movement | ProofKind::Note | ProofKind::App => &[],
		}
	}

	fn fault(error: Error) -> HostFault {
		match error {
			Error::Unavailable => HostFault::PluginMissing,
			_ => HostFault::Rejected,
		}
	}

	// Each call returns a future independent of the callback borrow so the
	// wasm capture handler can satisfy its Send bound.
	async fn require_media<S, R>(
		permissions: &[Permission],
		mut status: impl FnMut(Permission) -> S,
		mut request: impl FnMut(Permission) -> R,
	) -> Result<(), HostFault>
	where
		S: Future<Output = Result<Authorization, Error>>,
		R: Future<Output = Result<Authorization, Error>>,
	{
		for &permission in permissions {
			let current = status(permission).await.map_err(fault)?;
			if current.status == Status::Granted {
				continue;
			}
			// Android reports Unknown on a fresh install. Never loop on a denial
			// or ask for the microphone after the camera was refused.
			if !matches!(current.status, Status::Unknown | Status::NotDetermined)
				|| current.can_prompt == Some(false)
				|| request(permission).await.map_err(fault)?.status != Status::Granted
			{
				return Err(HostFault::Rejected);
			}
		}
		Ok(())
	}

	#[cfg(target_arch = "wasm32")]
	pub(super) async fn require(kind: ProofKind) -> Result<(), HostFault> {
		let permissions = needs(kind, super::VIDEO_RECORD_AUDIO);
		if permissions.is_empty() {
			return Ok(());
		}
		let client = leptoskit_plugin_permissions::guest::Permissions::new().map_err(fault)?;
		require_media(
			permissions,
			|permission| client.status(permission),
			|permission| client.request(permission),
		)
		.await
	}

	#[cfg(test)]
	mod tests {
		use std::future::ready;
		use std::task::{Context, Poll, Waker};

		use super::*;
		use Permission::{Camera, Microphone};

		// The fake broker answers synchronously. A pending gate is a test failure.
		fn run<T>(future: impl Future<Output = T>) -> T {
			let mut context = Context::from_waker(Waker::noop());
			match std::pin::pin!(future).poll(&mut context) {
				Poll::Ready(result) => result,
				Poll::Pending => panic!("permission check did not finish"),
			}
		}

		#[test]
		fn only_the_selected_sensor_requires_access() {
			use ProofKind::*;
			let required = |kind| needs(kind, super::super::VIDEO_RECORD_AUDIO);
			assert_eq!(required(Photo), [Camera]);
			assert_eq!(required(VenueCode), [Camera]);
			assert_eq!(required(Video), [Camera, Microphone]);
			assert_eq!(needs(Video, false), [Camera]);
			assert_eq!(required(Audio), [Microphone]);
			for kind in [Presence, Movement, Note, App] {
				assert_eq!(required(kind), []);
			}
		}

		const FRESH: Authorization = Authorization {
			status: Status::Unknown,
			can_prompt: None,
		};
		const GRANTED: Authorization = Authorization {
			status: Status::Granted,
			can_prompt: Some(false),
		};
		const DENIED: Authorization = Authorization {
			status: Status::Denied,
			can_prompt: Some(true),
		};

		#[test]
		fn video_stops_at_the_first_refusal_or_cancellation() {
			for result in [Ok(DENIED), Ok(FRESH), Err(Error::Cancelled)] {
				let mut prompts = Vec::new();
				let outcome = run(require_media(
					&[Camera, Microphone],
					async |permission| {
						assert_eq!(permission, Camera);
						Ok(FRESH)
					},
					|permission| {
						prompts.push(permission);
						ready(result)
					},
				));
				assert_eq!(outcome, Err(HostFault::Rejected));
				assert_eq!(prompts, [Camera]);
			}
		}

		#[test]
		fn video_requests_missing_grants_in_order_and_requires_both() {
			for (camera, microphone, expected, outcome) in [
				(FRESH, GRANTED, &[Camera, Microphone][..], Ok(())),
				(GRANTED, GRANTED, &[Microphone], Ok(())),
				(GRANTED, DENIED, &[Microphone], Err(HostFault::Rejected)),
			] {
				let mut prompts = Vec::new();
				let result = run(require_media(
					&[Camera, Microphone],
					async |permission| Ok(if permission == Camera { camera } else { FRESH }),
					|permission| {
						prompts.push(permission);
						ready(Ok(if permission == Camera {
							GRANTED
						} else {
							microphone
						}))
					},
				));
				assert_eq!(prompts, expected);
				assert_eq!(result, outcome);
			}
		}

		#[test]
		fn known_denials_and_missing_plugins_never_prompt() {
			for (status, expected) in [
				(Ok(DENIED), HostFault::Rejected),
				(
					Ok(Authorization {
						can_prompt: Some(false),
						..FRESH
					}),
					HostFault::Rejected,
				),
				(Err(Error::Unavailable), HostFault::PluginMissing),
			] {
				assert_eq!(
					run(require_media(
						&[Camera],
						async |_| status,
						async |_| panic!("unexpected prompt")
					)),
					Err(expected)
				);
			}
		}
	}
}

#[cfg(all(feature = "native", target_arch = "wasm32"))]
mod native_capture {
	use base64::Engine;
	use base64::engine::general_purpose::STANDARD;

	use super::CapturedMediaInfo;
	use super::DeviceAttestationPayload;
	use super::HostFault;
	use crate::model::CaptureWindow;
	use crate::model::ProofKind;
	use crate::ops::BeginAppAttestRegistration;
	use crate::ops::RegisterAppAttestKey;

	fn media_info(media: verily_capture::CapturedMedia) -> CapturedMediaInfo {
		CapturedMediaInfo {
			capture_file_id: media.capture_file_id,
			sha256_hex: media.sha256_hex,
			byte_length: media.byte_length,
			mime_type: media.mime_type,
			duration_ms: media.duration_ms,
		}
	}

	/// Prepare the Android window key, then obtain access before opening any sensor.
	pub(super) async fn prepare_capture(
		window: &CaptureWindow,
		challenge: &[u8; 32],
	) -> Result<(), HostFault> {
		let attest =
			verily_attest::guest::VerilyAttest::new().map_err(|_| HostFault::PluginMissing)?;
		if cfg!(feature = "android") {
			let capture_id = super::capture_key_alias(window);
			attest
				.prepare_capture_key(&verily_attest::PrepareCaptureKey {
					capture_id,
					attestation_challenge: challenge.to_vec(),
				})
				.await
				.map_err(|_| HostFault::Rejected)?;
		}
		#[cfg(feature = "android")]
		super::android_permissions::require(window.kind).await?;
		Ok(())
	}

	pub(super) async fn capture_photo(
		window: &CaptureWindow,
		challenge: &[u8; 32],
	) -> Result<CapturedMediaInfo, HostFault> {
		prepare_capture(window, challenge).await?;
		let capture =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		let media = capture
			.capture_photo(verily_capture::CameraFacing::Back)
			.await
			.map_err(|_| HostFault::Rejected)?;
		Ok(media_info(media))
	}

	pub(super) async fn start_recording(
		window: &CaptureWindow,
		challenge: &[u8; 32],
	) -> Result<(), HostFault> {
		prepare_capture(window, challenge).await?;
		let capture =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		match window.kind {
			ProofKind::Video => capture
				.start_video(verily_capture::StartVideoRequest {
					facing: verily_capture::CameraFacing::Back,
					max_duration_seconds: 60,
					camera_session_id: super::coaching::camera_session_id(window),
					record_audio: super::VIDEO_RECORD_AUDIO,
				})
				.await
				.map_err(|_| HostFault::Rejected),
			ProofKind::Audio => capture
				.start_audio(60)
				.await
				.map_err(|_| HostFault::Rejected),
			_ => Err(HostFault::Rejected),
		}
	}

	pub(super) async fn stop_recording(
		window: &CaptureWindow,
	) -> Result<CapturedMediaInfo, HostFault> {
		let capture =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		let media = match window.kind {
			ProofKind::Video => capture
				.stop_video()
				.await
				.map_err(|_| HostFault::Rejected)?,
			ProofKind::Audio => capture
				.stop_audio()
				.await
				.map_err(|_| HostFault::Rejected)?,
			_ => return Err(HostFault::Rejected),
		};
		Ok(media_info(media))
	}

	async fn ensure_ios_app_attest_key(
		attest: verily_attest::guest::VerilyAttest,
		account_id: &str,
	) -> Result<String, HostFault> {
		if let Some(stored) = attest
			.read_app_attest_key(account_id)
			.await
			.map_err(|_| HostFault::Rejected)?
			&& stored.registered
		{
			return Ok(stored.key_id);
		}
		if !attest
			.app_attest_supported()
			.await
			.map_err(|_| HostFault::Rejected)?
		{
			return Err(HostFault::PluginMissing);
		}
		let challenge = leptoskit::rpc::client::call(BeginAppAttestRegistration {})
			.await
			.map_err(|_| HostFault::Rejected)?;
		let key_id = attest
			.generate_app_attest_key(account_id)
			.await
			.map_err(|_| HostFault::Rejected)?;
		let client_data_hash = verily_shared::sha256_bytes(challenge.nonce.as_bytes());
		let attestation_object = attest
			.attest_app_attest_key(&verily_attest::KeyHashRequest {
				key_id: key_id.clone(),
				client_data_hash,
			})
			.await
			.map_err(|_| HostFault::Rejected)?;
		let registered = leptoskit::rpc::client::call(RegisterAppAttestKey {
			challenge_id: challenge.challenge_id,
			key_id_b64: key_id.clone(),
			attestation_object_b64: STANDARD.encode(&attestation_object),
		})
		.await
		.map_err(|_| HostFault::Rejected)?;
		if !registered.registered {
			return Err(HostFault::Rejected);
		}
		attest
			.mark_app_attest_registered(account_id, &key_id)
			.await
			.map_err(|_| HostFault::Rejected)?;
		Ok(key_id)
	}

	pub(super) async fn attest_digest(
		window: &CaptureWindow,
		digest_hex: &str,
		account_id: &str,
	) -> Result<DeviceAttestationPayload, HostFault> {
		let attest =
			verily_attest::guest::VerilyAttest::new().map_err(|_| HostFault::PluginMissing)?;
		let request_hash = verily_shared::capture_integrity_request_hash(
			&window.attempt_id,
			&window.requirement_id,
			&window.challenge,
			digest_hex,
		)
		.map_err(|_| HostFault::Rejected)?;
		let manifest = verily_shared::capture_provenance_manifest(
			&window.attempt_id,
			&window.requirement_id,
			&request_hash,
			digest_hex,
		)
		.map_err(|_| HostFault::Rejected)?;
		if cfg!(feature = "android") {
			let capture_id = super::capture_key_alias(window);
			let proof = attest
				.sign_capture_manifest(&verily_attest::SignCaptureManifest {
					capture_id,
					manifest: manifest.clone(),
				})
				.await
				.map_err(|_| HostFault::Rejected)?;
			let chain_b64: Vec<String> = proof
				.certificate_chain_der
				.iter()
				.map(|der| STANDARD.encode(der))
				.collect();
			let chain_json = serde_json::to_vec(&chain_b64).map_err(|_| HostFault::Rejected)?;
			let cloud_project = option_env!("VERILY_PLAY_INTEGRITY_CLOUD_PROJECT_NUMBER")
				.and_then(|s| s.parse::<u64>().ok())
				.unwrap_or(0);
			let integrity_token = if cloud_project > 0 {
				Some(
					attest
						.request_play_integrity(&verily_attest::PlayIntegrityRequest {
							request_hash,
							cloud_project_number: cloud_project,
						})
						.await
						.map_err(|_| HostFault::Rejected)?,
				)
			} else {
				None
			};
			return Ok(DeviceAttestationPayload {
				platform: "android",
				payload_b64: STANDARD.encode(chain_json),
				manifest_b64: Some(STANDARD.encode(&manifest)),
				signature_b64: Some(STANDARD.encode(&proof.signature_p1363)),
				key_id_b64: None,
				integrity_token,
			});
		}
		if cfg!(feature = "ios") {
			let key_id = ensure_ios_app_attest_key(attest, account_id).await?;
			let manifest_hash = verily_shared::app_attest_assertion_client_data_hash(&manifest)
				.map_err(|_| HostFault::Rejected)?;
			let assertion = attest
				.generate_app_attest_assertion(&verily_attest::KeyHashRequest {
					key_id: key_id.clone(),
					client_data_hash: manifest_hash,
				})
				.await
				.map_err(|_| HostFault::Rejected)?;
			return Ok(DeviceAttestationPayload {
				platform: "ios",
				payload_b64: STANDARD.encode(assertion),
				manifest_b64: None,
				signature_b64: None,
				key_id_b64: Some(key_id),
				integrity_token: None,
			});
		}
		Err(HostFault::PluginMissing)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn video_analysis_requires_a_recognized_movement_and_target() {
		let mut window = CaptureWindow {
			attempt_id: "attempt".into(),
			requirement_id: "video".into(),
			challenge: "challenge".into(),
			spoken_word: None,
			kind: ProofKind::Video,
			motion: None,
			motion_duration_ms: None,
			movement_kind: None,
			target_repetitions: Some(10),
		};
		assert_eq!(coaching::camera_session_id(&window), 0);
		for (kind, mode) in [
			("squats", 1),
			("burpees", 1),
			("footballKickUps", 2),
			("tableTennisBounces", 2),
			("unknown", 0),
		] {
			window.movement_kind = Some(kind.into());
			assert_eq!(coaching::camera_session_id(&window), mode);
		}
		window.movement_kind = Some("squats".into());
		window.kind = ProofKind::Audio;
		assert_eq!(coaching::camera_session_id(&window), 0);
		window.kind = ProofKind::Video;
		for invalid in [None, Some(0), Some(1001)] {
			window.target_repetitions = invalid;
			assert_eq!(coaching::camera_session_id(&window), 0);
		}
	}

	#[test]
	fn a_different_sensor_cannot_borrow_the_window_for_a_prompt() {
		let window = CaptureWindow {
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			motion_duration_ms: None,
			attempt_id: "attempt".into(),
			requirement_id: "requirement".into(),
			challenge: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into(),
			spoken_word: None,
			kind: ProofKind::Photo,
		};
		assert_eq!(
			ensure_capture_policy(&window, &[ProofKind::Audio, ProofKind::Video]),
			Err(HostFault::Rejected)
		);
	}

	#[test]
	fn android_key_alias_is_stable_only_within_one_window() {
		let mut window = CaptureWindow {
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			motion_duration_ms: None,
			attempt_id: "attempt".into(),
			requirement_id: "requirement".into(),
			challenge: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into(),
			spoken_word: None,
			kind: ProofKind::Movement,
		};
		let alias = capture_key_alias(&window);
		assert_eq!(alias, capture_key_alias(&window));
		assert_eq!(
			alias.split('-').map(str::len).collect::<Vec<_>>(),
			[8, 4, 4, 4, 12]
		);
		assert!(
			alias
				.bytes()
				.all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
		);
		window.challenge = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
		assert_ne!(alias, capture_key_alias(&window));
	}

	#[test]
	fn a_missing_plugin_does_not_become_a_library() {
		assert_eq!(next_capture_step(false), CaptureStep::PluginMissing);
		assert_eq!(next_capture_step(true), CaptureStep::OpenPlugin);
		assert!(!live::plugin_allowed(live::IMAGE_PICKER));
		assert!(!live::plugin_allowed(live::DOCUMENT_PICKER));
	}
}
