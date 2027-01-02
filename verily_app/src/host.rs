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
use crate::model::AgentConfirmation;
use crate::model::CaptureWindow;
use crate::model::PhoneApproval;
use crate::model::ProofKind;

#[cfg(any(test, all(feature = "native", target_arch = "wasm32")))]
mod app_attest;
pub(crate) mod coaching;
#[cfg(all(feature = "native", any(test, target_arch = "wasm32")))]
mod leaving;
pub(crate) mod loudness;
pub(crate) mod measuring;
pub(crate) mod recording;
mod sent;

pub use sent::{remember_sent, sent_from_here};

#[cfg(any(
	all(test, any(feature = "android", feature = "ios")),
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

/// One of the phone's two cameras.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Camera {
	Back,
	Front,
}

/// What a person can keep the app from using.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
	not(any(test, all(feature = "native", target_arch = "wasm32"))),
	allow(dead_code, reason = "only a phone asks for access")
)]
pub enum Access {
	Camera,
	Microphone,
}

/// Why a live capture, upload, or attestation did not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
	not(any(test, all(feature = "native", target_arch = "wasm32"))),
	allow(dead_code, reason = "only a phone asks for access")
)]
pub enum HostFault {
	/// The shell did not register the plugin. Not a reason to pick a file.
	PluginMissing,
	/// The person said no. Asking again shows nothing, so only the phone's
	/// settings can change it.
	AccessOff(Access),
	/// A prompt was dismissed, or capture did not yield valid live proof.
	Rejected,
}

/// Why proof the server already stored is not signed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningFault {
	/// Apple, Google, or Verily could not be reached, or failed for now. The
	/// same window can still sign the proof.
	Unreachable,
	/// The phone cannot sign it. Only a new capture can help.
	Failed(HostFault),
}

impl From<HostFault> for SigningFault {
	fn from(fault: HostFault) -> Self {
		Self::Failed(fault)
	}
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
/// `payload_b64`, and `device_check_token` is the token that assertion signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAttestationPayload {
	pub platform: &'static str,
	pub payload_b64: String,
	pub manifest_b64: Option<String>,
	pub signature_b64: Option<String>,
	pub key_id_b64: Option<String>,
	pub integrity_token: Option<String>,
	pub device_check_token: Option<String>,
}

/// What an iPhone's assertion signs: the manifest, bound to the DeviceCheck
/// token when the phone could make one.
#[cfg_attr(
	not(all(feature = "native", target_arch = "wasm32")),
	allow(dead_code, reason = "only the native guest signs captures")
)]
fn app_attest_client_data(manifest: &[u8], device_check_token: Option<&str>) -> Vec<u8> {
	device_check_token.map_or_else(
		|| manifest.to_vec(),
		|token| verily_shared::app_attest_device_client_data(manifest, token),
	)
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

/// Captures one live photo. [`prepare_capture`] has to come first.
///
/// Never falls back to a photo library or file picker.
pub async fn capture_photo(
	window: &CaptureWindow,
	camera: Camera,
) -> Result<CapturedMediaInfo, HostFault> {
	ensure_capture_policy(window, &[ProofKind::Photo])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::capture_photo(camera).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = camera;
		Err(HostFault::PluginMissing)
	}
}

/// Starts continuous video or audio recording. [`prepare_capture`] has to come
/// first. Call [`stop_recording`] when the participant finishes.
pub async fn start_recording(window: &CaptureWindow, camera: Camera) -> Result<(), HostFault> {
	ensure_capture_policy(window, &[ProofKind::Video, ProofKind::Audio])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::start_recording(window, camera).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = camera;
		Err(HostFault::PluginMissing)
	}
}

/// Ends a recording that nobody will look at, and deletes it.
pub async fn drop_recording(window: &CaptureWindow) {
	if let Ok(media) = stop_recording(window).await {
		discard_captured_file(&media.capture_file_id).await;
	}
}

/// Presses `stop` once the person is back in the app, when leaving it ended
/// the recording.
pub fn stop_when_back(
	kind: ProofKind,
	recording: impl Fn() -> bool + 'static,
	stop: impl FnOnce() + 'static,
) {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		leptoskit::guest::spawn(leaving::stop_when_back(
			kind,
			recording,
			stop,
			leptoskit_bridge::guest::app_state_change,
		));
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = (kind, recording, stop);
	}
}

/// How many decibels the sound being recorded is below the loudest one that
/// the phone can record.
pub async fn sound_level() -> Result<u32, HostFault> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin.sound_level().await.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		Err(HostFault::PluginMissing)
	}
}

/// Why there is no recording to look at after Stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
	not(all(target_arch = "wasm32", any(feature = "android", feature = "ios"))),
	allow(dead_code, reason = "only a phone can report these")
)]
pub enum StopFault {
	Host(HostFault),
	/// The person left the app, or something took the camera or microphone.
	/// The phone deleted what it had, because it's no longer one recording.
	Interrupted,
}

impl From<HostFault> for StopFault {
	fn from(fault: HostFault) -> Self {
		Self::Host(fault)
	}
}

/// Stops an active video or audio recording and returns its verified digest and
/// host capture file handle.
pub async fn stop_recording(window: &CaptureWindow) -> Result<CapturedMediaInfo, StopFault> {
	if next_capture_step(capture_ready()) != CaptureStep::OpenPlugin {
		return Err(HostFault::PluginMissing.into());
	}
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::stop_recording(window).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = window;
		Err(HostFault::PluginMissing.into())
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
		#[cfg(test)]
		if leptoskit::query::now_ms() < deadline_ms {
			return viewer::show(url, deadline_ms).await;
		}
		Err(HostFault::PluginMissing)
	}
}

/// The viewer in a test. They look at whatever it opens, and close it at once,
/// unless the test says otherwise.
#[cfg(test)]
pub(crate) mod viewer {
	use std::cell::Cell;
	use std::cell::RefCell;
	use std::time::Duration;

	use super::HostFault;

	thread_local! {
		static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
		static STAYS_OPEN: Cell<Option<Duration>> = const { Cell::new(None) };
	}

	/// Leaves the next one open until its own timer closes it, which is this long
	/// before the link ends.
	pub(crate) fn close_before_the_end(early: Duration) {
		STAYS_OPEN.set(Some(early));
	}

	/// The links that this thread opened since the last time it asked.
	pub(crate) fn opened() -> Vec<String> {
		OPENED.take()
	}

	pub(super) async fn show(url: &str, deadline_ms: u64) -> Result<bool, HostFault> {
		OPENED.with_borrow_mut(|opened| opened.push(url.to_owned()));
		let Some(early) = STAYS_OPEN.take() else {
			return Ok(true);
		};
		let left = Duration::from_millis(deadline_ms - leptoskit::query::now_ms());
		leptoskit::query::sleep(left.saturating_sub(early)).await;
		Err(HostFault::Rejected)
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
		#[cfg(test)]
		if broken_uploads::next() {
			return Err(HostFault::Rejected);
		}
		Err(HostFault::PluginMissing)
	}
}

/// Uploads that break off in a test, as on a phone that loses its connection.
#[cfg(test)]
pub(crate) mod broken_uploads {
	use std::cell::Cell;

	thread_local! {
		static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
	}

	/// Breaks off every upload from this thread from now on.
	pub(crate) fn start() {
		COUNT.set(Some(0));
	}

	pub(crate) fn count() -> usize {
		COUNT.get().unwrap_or_default()
	}

	/// Whether the upload that starts now breaks off.
	pub(super) fn next() -> bool {
		COUNT.set(COUNT.get().map(|count| count + 1));
		COUNT.get().is_some()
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
	key_alias(&window.challenge)
}

/// The plugin names a key by a UUID. One per challenge keeps each key fresh.
#[cfg(any(test, all(feature = "native", target_arch = "wasm32")))]
fn key_alias(challenge: &str) -> String {
	let hash = verily_shared::sha256_hex(challenge.as_bytes());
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
) -> Result<DeviceAttestationPayload, SigningFault> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::attest_digest(window, digest_hex, account_id).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = (window, digest_hex, account_id);
		Err(HostFault::PluginMissing.into())
	}
}

/// Scans a rotating venue QR code through `verily-capture` on native mobile.
/// [`prepare_capture`] has to come first.
pub async fn scan_venue_qr(window: &CaptureWindow) -> Result<String, HostFault> {
	ensure_capture_policy(window, &[ProofKind::VenueCode])?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin.scan_qr().await.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		Err(HostFault::PluginMissing)
	}
}

/// Reads one QR code that is not proof, such as the one an agent shows.
#[cfg(any(feature = "android", feature = "ios"))]
pub async fn scan_code() -> Result<String, HostFault> {
	#[cfg(target_arch = "wasm32")]
	{
		access::require(ProofKind::VenueCode).await?;
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		plugin.scan_qr().await.map_err(|_| HostFault::Rejected)
	}
	#[cfg(not(target_arch = "wasm32"))]
	{
		Err(HostFault::PluginMissing)
	}
}

/// Why a phone did not sign a confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
	not(all(target_arch = "wasm32", any(feature = "android", feature = "ios"))),
	allow(dead_code, reason = "only a phone can report these")
)]
pub enum ApprovalFault {
	/// The person closed the fingerprint, face or passcode prompt.
	Cancelled,
	/// The phone has no screen lock, so nothing can tell who is holding it.
	NoScreenLock,
	/// This device has no way to confirm.
	Unsupported,
	Failed,
}

/// Asks for a fingerprint, face or passcode, then signs `confirmation` with
/// a key Apple or Google vouches for. `reason` is shown in the prompt.
///
/// The signature covers `change_json` itself, so pass on exactly the text
/// that the person was shown.
pub async fn approve_change(
	confirmation: &AgentConfirmation,
	account_id: &str,
	reason: &str,
) -> Result<PhoneApproval, ApprovalFault> {
	#[cfg(all(target_arch = "wasm32", any(feature = "android", feature = "ios")))]
	{
		native_approval::approve(confirmation, account_id, reason).await
	}
	#[cfg(not(all(target_arch = "wasm32", any(feature = "android", feature = "ios"))))]
	{
		let _ = (confirmation, account_id, reason);
		Err(ApprovalFault::Unsupported)
	}
}

/// Prepares the per-window attested key (on Android) and asks for the access
/// that the camera, the microphone or a movement needs. It can take a while,
/// so the screen checks that the person is still there before it goes on.
pub async fn prepare_capture(window: &CaptureWindow) -> Result<(), HostFault> {
	let challenge = ensure_capture_policy(
		window,
		&[
			ProofKind::Photo,
			ProofKind::Video,
			ProofKind::Audio,
			ProofKind::VenueCode,
			ProofKind::Movement,
		],
	)?;
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		native_capture::prepare_capture(window, &challenge).await
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = challenge;
		Err(HostFault::PluginMissing)
	}
}

/// Captures a bounded canonical device motion trace JSON via
/// `verily-capture`. [`prepare_capture`] has to come first.
pub async fn capture_motion_trace(duration_ms: u32) -> Result<String, measuring::Miss> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	{
		let plugin =
			verily_capture::guest::VerilyCapture::new().map_err(|_| measuring::Miss::NoSensors)?;
		plugin
			.capture_motion(duration_ms.clamp(1_000, 30_000))
			.await
			.map_err(|error| match error {
				leptoskit_bridge::Error::Unavailable => measuring::Miss::NoSensors,
				_ => measuring::Miss::Interrupted,
			})
	}
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	{
		let _ = duration_ms;
		Err(measuring::Miss::NoSensors)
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

/// Whether this device has a page of settings for Verily that the app can open.
/// A browser keeps its permissions to itself.
pub const HAS_SETTINGS: bool = cfg!(any(feature = "android", feature = "ios"));

/// Opens Verily's page in the phone's settings. A phone that can't leaves the
/// person where they are, next to the words that say what to change.
pub async fn open_settings() {
	#[cfg(all(target_arch = "wasm32", any(feature = "android", feature = "ios")))]
	if let Ok(linking) = leptoskit_plugin_linking::guest::Linking::new() {
		let _ = linking.open_settings().await;
	}
}

/// Asks for the camera and the microphone before either opens, so that the
/// app knows which of them was refused.
#[cfg(any(
	all(test, any(feature = "android", feature = "ios")),
	all(target_arch = "wasm32", any(feature = "android", feature = "ios"))
))]
mod access {
	use leptoskit_bridge::Error;
	use leptoskit_plugin_permissions::Authorization;
	use leptoskit_plugin_permissions::Permission;
	use leptoskit_plugin_permissions::Status;

	use super::Access;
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

	fn refused(permission: Permission) -> HostFault {
		HostFault::AccessOff(match permission {
			Permission::Camera => Access::Camera,
			Permission::Microphone => Access::Microphone,
		})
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
				return Err(refused(permission));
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
			let off = HostFault::AccessOff(Access::Camera);
			for (result, expected) in [
				(Ok(DENIED), off),
				(Ok(FRESH), off),
				(Err(Error::Cancelled), HostFault::Rejected),
			] {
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
				assert_eq!(outcome, Err(expected));
				assert_eq!(prompts, [Camera]);
			}
		}

		#[test]
		fn video_requests_missing_grants_in_order_and_requires_both() {
			for (camera, microphone, expected, outcome) in [
				(FRESH, GRANTED, &[Camera, Microphone][..], Ok(())),
				(GRANTED, GRANTED, &[Microphone], Ok(())),
				(
					GRANTED,
					DENIED,
					&[Microphone],
					Err(HostFault::AccessOff(Access::Microphone)),
				),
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
				(Ok(DENIED), HostFault::AccessOff(Access::Camera)),
				(
					Ok(Authorization {
						can_prompt: Some(false),
						..FRESH
					}),
					HostFault::AccessOff(Access::Camera),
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

	use super::Camera;
	use super::CapturedMediaInfo;
	use super::DeviceAttestationPayload;
	use super::HostFault;
	use super::SigningFault;
	use super::StopFault;
	use super::app_attest;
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
		#[cfg(any(feature = "android", feature = "ios"))]
		super::access::require(window.kind).await?;
		Ok(())
	}

	impl From<Camera> for verily_capture::CameraFacing {
		fn from(camera: Camera) -> Self {
			match camera {
				Camera::Back => Self::Back,
				Camera::Front => Self::Front,
			}
		}
	}

	pub(super) async fn capture_photo(camera: Camera) -> Result<CapturedMediaInfo, HostFault> {
		let capture =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		let media = capture
			.capture_photo(camera.into())
			.await
			.map_err(|_| HostFault::Rejected)?;
		Ok(media_info(media))
	}

	pub(super) async fn start_recording(
		window: &CaptureWindow,
		camera: Camera,
	) -> Result<(), HostFault> {
		let capture =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		// The screen stops the recording. The phone does it when the screen can't.
		let max_duration_seconds = super::recording::limits(window).max_seconds;
		match window.kind {
			ProofKind::Video => capture
				.start_video(verily_capture::StartVideoRequest {
					facing: camera.into(),
					max_duration_seconds,
					camera_session_id: super::coaching::camera_session_id(window),
					record_audio: super::VIDEO_RECORD_AUDIO,
				})
				.await
				.map_err(|_| HostFault::Rejected),
			ProofKind::Audio => capture
				.start_audio(max_duration_seconds)
				.await
				.map_err(|_| HostFault::Rejected),
			_ => Err(HostFault::Rejected),
		}
	}

	pub(super) async fn stop_recording(
		window: &CaptureWindow,
	) -> Result<CapturedMediaInfo, StopFault> {
		let capture =
			verily_capture::guest::VerilyCapture::new().map_err(|_| HostFault::PluginMissing)?;
		let stopped = match window.kind {
			ProofKind::Video => capture.stop_video().await,
			ProofKind::Audio => capture.stop_audio().await,
			_ => return Err(HostFault::Rejected.into()),
		};
		stopped.map(media_info).map_err(|error| match error {
			leptoskit_bridge::Error::Cancelled => StopFault::Interrupted,
			_ => HostFault::Rejected.into(),
		})
	}

	/// `None` when this build has no Play Integrity project to ask.
	pub(super) async fn play_integrity(
		attest: verily_attest::guest::VerilyAttest,
		request_hash: String,
	) -> Result<Option<String>, SigningFault> {
		let cloud_project_number = option_env!("VERILY_PLAY_INTEGRITY_CLOUD_PROJECT_NUMBER")
			.and_then(|s| s.parse::<u64>().ok())
			.unwrap_or(0);
		if cloud_project_number == 0 {
			return Ok(None);
		}
		attest
			.request_play_integrity(&verily_attest::PlayIntegrityRequest {
				request_hash,
				cloud_project_number,
			})
			.await
			.map(Some)
			.map_err(unreachable)
	}

	/// The iPhone's App Attest plugin and Verily's registration, for one account.
	pub(super) struct IphoneKeys<'a> {
		pub plugin: verily_attest::guest::VerilyAttest,
		pub account_id: &'a str,
	}

	// A plugin or server failure says nothing about the key, so it stays.
	fn unreachable<E>(_: E) -> SigningFault {
		SigningFault::Unreachable
	}

	impl app_attest::AppAttest for IphoneKeys<'_> {
		async fn supported(&self) -> Result<bool, SigningFault> {
			self.plugin
				.app_attest_supported()
				.await
				.map_err(unreachable)
		}

		async fn stored(&self) -> Result<Option<app_attest::StoredKey>, SigningFault> {
			let stored = self
				.plugin
				.read_app_attest_key(self.account_id)
				.await
				.map_err(unreachable)?;
			Ok(stored.map(|key| app_attest::StoredKey {
				key_id: key.key_id,
				registered: key.registered,
			}))
		}

		async fn generate(&self) -> Result<String, SigningFault> {
			self.plugin
				.generate_app_attest_key(self.account_id)
				.await
				.map_err(unreachable)
		}

		async fn attest(
			&self,
			key_id: &str,
			client_data_hash: [u8; 32],
		) -> Result<Option<Vec<u8>>, SigningFault> {
			self.plugin
				.attest_app_attest_key(&verily_attest::KeyHashRequest {
					key_id: key_id.to_owned(),
					client_data_hash,
				})
				.await
				.map(|used| used.0)
				.map_err(unreachable)
		}

		async fn assert(
			&self,
			key_id: &str,
			client_data_hash: [u8; 32],
		) -> Result<Option<Vec<u8>>, SigningFault> {
			self.plugin
				.generate_app_attest_assertion(&verily_attest::KeyHashRequest {
					key_id: key_id.to_owned(),
					client_data_hash,
				})
				.await
				.map(|used| used.0)
				.map_err(unreachable)
		}

		async fn mark_registered(&self, key_id: &str) -> Result<(), SigningFault> {
			self.plugin
				.mark_app_attest_registered(self.account_id, key_id)
				.await
				.map_err(unreachable)
		}

		async fn discard(&self) -> Result<(), SigningFault> {
			self.plugin
				.discard_app_attest_key(self.account_id)
				.await
				.map_err(unreachable)
		}

		async fn challenge(&self) -> Result<verily_api::AppAttestChallengeView, SigningFault> {
			leptoskit::rpc::client::call(BeginAppAttestRegistration {})
				.await
				.map_err(unreachable)
		}

		async fn register(
			&self,
			challenge_id: String,
			key_id: &str,
			attestation: &[u8],
		) -> Result<bool, SigningFault> {
			leptoskit::rpc::client::call(RegisterAppAttestKey {
				challenge_id,
				key_id_b64: key_id.to_owned(),
				attestation_object_b64: STANDARD.encode(attestation),
			})
			.await
			.map(|answer| answer.registered)
			.map_err(unreachable)
		}
	}

	pub(super) async fn attest_digest(
		window: &CaptureWindow,
		digest_hex: &str,
		account_id: &str,
	) -> Result<DeviceAttestationPayload, SigningFault> {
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
			let integrity_token = play_integrity(attest, request_hash).await?;
			return Ok(DeviceAttestationPayload {
				platform: "android",
				payload_b64: STANDARD.encode(chain_json),
				manifest_b64: Some(STANDARD.encode(&manifest)),
				signature_b64: Some(STANDARD.encode(&proof.signature_p1363)),
				key_id_b64: None,
				integrity_token,
				device_check_token: None,
			});
		}
		if cfg!(feature = "ios") {
			// The proof is already stored, so a phone that cannot make a token
			// (offline from Apple, say) still signs. The server then has a person
			// check it instead of losing the capture.
			let device_check_token = attest
				.generate_device_check_token()
				.await
				.ok()
				.filter(|token| !token.is_empty())
				.map(|token| STANDARD.encode(token));
			let client_data =
				super::app_attest_client_data(&manifest, device_check_token.as_deref());
			let manifest_hash = verily_shared::app_attest_assertion_client_data_hash(&client_data)
				.map_err(|_| HostFault::Rejected)?;
			let keys = IphoneKeys {
				plugin: attest,
				account_id,
			};
			let (key_id, assertion) = app_attest::sign(&keys, manifest_hash).await?;
			return Ok(DeviceAttestationPayload {
				platform: "ios",
				payload_b64: STANDARD.encode(assertion),
				manifest_b64: None,
				signature_b64: None,
				key_id_b64: Some(key_id),
				integrity_token: None,
				device_check_token,
			});
		}
		Err(HostFault::PluginMissing.into())
	}
}

#[cfg(all(target_arch = "wasm32", any(feature = "android", feature = "ios")))]
mod native_approval {
	use base64::Engine;
	use base64::engine::general_purpose::STANDARD;
	use leptoskit_plugin_local_authentication::Outcome;
	use leptoskit_plugin_local_authentication::Policy;
	use leptoskit_plugin_local_authentication::Request;
	use leptoskit_plugin_local_authentication::guest::LocalAuthentication;
	use verily_attest::guest::VerilyAttest;

	use super::ApprovalFault;
	use super::HostFault;
	use super::SigningFault;
	use super::app_attest;
	use super::native_capture::IphoneKeys;
	use super::native_capture::play_integrity;
	use crate::model::AgentConfirmation;
	use crate::model::PhoneApproval;

	pub(super) async fn approve(
		confirmation: &AgentConfirmation,
		account_id: &str,
		reason: &str,
	) -> Result<PhoneApproval, ApprovalFault> {
		// Build everything that can fail on its own before asking the person.
		let AgentConfirmation {
			request_id,
			challenge,
			change_json,
		} = confirmation;
		let manifest = verily_shared::agent_approval_manifest(request_id, challenge, change_json)
			.map_err(|_| ApprovalFault::Failed)?;
		let attest = VerilyAttest::new().map_err(|_| ApprovalFault::Unsupported)?;
		present(reason).await?;
		if cfg!(feature = "ios") {
			return sign_with_app_attest(attest, account_id, &manifest).await;
		}
		let key_challenge = verily_shared::agent_approval_key_challenge(request_id, challenge)
			.map_err(|_| ApprovalFault::Failed)?;
		sign_with_new_key(
			attest,
			super::key_alias(challenge),
			key_challenge.to_vec(),
			manifest,
		)
		.await
	}

	/// The holder of an unlocked phone still has to show it is theirs.
	async fn present(reason: &str) -> Result<(), ApprovalFault> {
		let request = Request::new(Policy::BiometricOrCredential, reason)
			.map_err(|_| ApprovalFault::Failed)?;
		let outcome = LocalAuthentication::new()
			.map_err(|_| ApprovalFault::Unsupported)?
			.authenticate(&request)
			.await
			.map_err(|_| ApprovalFault::Failed)?;
		match outcome {
			Outcome::Authenticated(_) => Ok(()),
			Outcome::UserCancelled
			| Outcome::SystemCancelled
			| Outcome::AppCancelled
			| Outcome::TimedOut => Err(ApprovalFault::Cancelled),
			Outcome::NotEnrolled | Outcome::CredentialNotSet => Err(ApprovalFault::NoScreenLock),
			Outcome::Unavailable | Outcome::SecurityUpdateRequired => {
				Err(ApprovalFault::Unsupported)
			}
			Outcome::Failed | Outcome::LockedOut => Err(ApprovalFault::Failed),
		}
	}

	async fn sign_with_app_attest(
		attest: VerilyAttest,
		account_id: &str,
		manifest: &[u8],
	) -> Result<PhoneApproval, ApprovalFault> {
		let client_data_hash = verily_shared::app_attest_assertion_client_data_hash(manifest)
			.map_err(|_| ApprovalFault::Failed)?;
		let keys = IphoneKeys {
			plugin: attest,
			account_id,
		};
		let (key_id, assertion) =
			app_attest::sign(&keys, client_data_hash)
				.await
				.map_err(|fault| match fault {
					SigningFault::Failed(HostFault::PluginMissing) => ApprovalFault::Unsupported,
					SigningFault::Failed(HostFault::AccessOff(_) | HostFault::Rejected)
					| SigningFault::Unreachable => ApprovalFault::Failed,
				})?;
		Ok(PhoneApproval::Ios {
			key_id,
			assertion: STANDARD.encode(assertion),
		})
	}

	async fn sign_with_new_key(
		attest: VerilyAttest,
		capture_id: String,
		attestation_challenge: Vec<u8>,
		manifest: Vec<u8>,
	) -> Result<PhoneApproval, ApprovalFault> {
		attest
			.prepare_capture_key(&verily_attest::PrepareCaptureKey {
				capture_id: capture_id.clone(),
				attestation_challenge,
			})
			.await
			.map_err(|_| ApprovalFault::Failed)?;
		let request_hash = verily_shared::agent_approval_integrity_hash(&manifest);
		let proof = attest
			.sign_capture_manifest(&verily_attest::SignCaptureManifest {
				capture_id,
				manifest,
			})
			.await
			.map_err(|_| ApprovalFault::Failed)?;
		let integrity_token = play_integrity(attest, request_hash)
			.await
			.map_err(|_| ApprovalFault::Failed)?;
		Ok(PhoneApproval::Android {
			certificate_chain: proof
				.certificate_chain_der
				.iter()
				.map(|der| STANDARD.encode(der))
				.collect(),
			signature: STANDARD.encode(&proof.signature_p1363),
			integrity_token,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn video_analysis_requires_a_recognized_movement_and_target() {
		let mut window = CaptureWindow {
			recording: None,
			stored: None,
			attempt_id: "attempt".into(),
			requirement_id: "video".into(),
			challenge: "challenge".into(),
			spoken_word: None,
			kind: ProofKind::Video,
			motion: None,
			motion_duration_ms: None,
			motion_rule: None,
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
			recording: None,
			stored: None,
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			motion_duration_ms: None,
			motion_rule: None,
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
			recording: None,
			stored: None,
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			motion_duration_ms: None,
			motion_rule: None,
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
	fn an_iphone_signs_its_device_check_token_with_the_manifest() {
		let manifest = b"manifest";
		assert_eq!(app_attest_client_data(manifest, None), manifest);
		let bound = app_attest_client_data(manifest, Some("dG9rZW4="));
		assert_eq!(
			bound,
			verily_shared::app_attest_device_client_data(manifest, "dG9rZW4=")
		);
		assert_ne!(bound, app_attest_client_data(manifest, Some("b3RoZXI=")));
	}

	#[test]
	fn a_missing_plugin_does_not_become_a_library() {
		assert_eq!(next_capture_step(false), CaptureStep::PluginMissing);
		assert_eq!(next_capture_step(true), CaptureStep::OpenPlugin);
		assert!(!live::plugin_allowed(live::IMAGE_PICKER));
		assert!(!live::plugin_allowed(live::DOCUMENT_PICKER));
	}
}
