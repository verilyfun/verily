//! Live capture, `/capture/:attempt/:requirement`.
//!
//! The frame is night paper with sketched corner brackets: no face boxes,
//! no grids, no scores. The camera surface itself arrives with the capture
//! plugin. The sensor opens only after `beginCapture` returns, through the
//! shell plugin, after `verily-attest` prepares the per-window attested key.
//! Photo, video, and audio captures stay on host storage and stream directly
//! to the server's presigned upload reservation before binding and attestation.
//! A missing plugin shows the integrity failure. It NEVER opens a gallery or
//! a file picker.

use std::cell::Cell;

use leptoskit::component;
use leptoskit::native::Live;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryScope;
use leptoskit::query::Retry;
use leptoskit::query::now_ms;
use leptoskit::query::use_query;
use leptoskit::query::use_query_client;
use leptoskit::query::use_query_with;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::action_scope;
#[cfg(not(test))]
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;
use verily_shared::ActionMovementKind;

use crate::attempt;
use crate::chrome;
#[cfg(test)]
use crate::editor::mutation_scope;
use crate::emails;
use crate::handoff;
use crate::host;
use crate::host::Access;
use crate::host::CapturedMediaInfo;
use crate::host::HostFault;
use crate::host::PlaceFault;
use crate::host::SigningFault;
use crate::host::StopFault;
use crate::host::coaching::{self, Counter, Target};
use crate::host::loudness;
use crate::host::measuring::{self, COUNTDOWN_SECONDS, Miss, STEP_BACK_SECONDS, Stage};
use crate::host::recording::{self, Clock, Length};
use crate::l10n::use_l10n;
use crate::location::LocationFault;
use crate::model::AttemptOutcome;
use crate::model::AttemptRow;
use crate::model::AttemptStatus;
use crate::model::CaptureWindow;
use crate::model::PlaceCheck;
use crate::model::PlaceRetry;
use crate::model::ProofKind;
use crate::model::ProofReceipt;
use crate::model::RecordingLimits;
use crate::model::SpokenWord;
use crate::model::StoredProof;
use crate::movement::{MovementCue, is_ball_skill};
use crate::ops::BeginCapture;
use crate::ops::CompleteAttempt;
use crate::ops::ConfirmMediaUpload;
use crate::ops::GetAction;
use crate::ops::IssueSpokenChallenge;
use crate::ops::ListAvailableActions;
use crate::ops::ListMyAttempts;
use crate::ops::RequestMediaUpload;
use crate::ops::SubmitDeviceAttestation;
use crate::ops::SubmitLocationProof;
use crate::ops::SubmitMediaProof;
use crate::ops::SubmitMotionProof;
use crate::ops::SubmitQrProof;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::routes::r::request::{self, Journey};
use crate::sending::{self, Address, NextStep, Unsuitable};
use crate::state::query_scope;
use crate::state::{mutation, remember, visit_options};
use crate::step;
use crate::theme;
use crate::theme::Role;

#[derive(leptoskit_router::Route, Clone, Debug, PartialEq)]
pub struct Capture {
	pub attempt: String,
	pub requirement: String,
}

/// What the capture screen is waiting on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
	Ready,
	Working,
	Recording,
	/// The phone counts down to a movement, or measures it.
	Moving,
	/// Time to step back before a counted exercise is filmed.
	SteppingBack,
	/// The movement can't count, so the phone didn't send it.
	Missed(Miss),
	Review,
	Previewing,
	PreviewFailed,
	PluginMissing,
	/// The person keeps Verily from using the camera or the microphone.
	AccessOff(Access),
	/// A place check has no position to send.
	NoLocation(LocationFault),
	/// The place check didn't count, and there may be another.
	CheckAgain(PlaceRetry),
	/// The recording ended when the person left the app or its screen, and
	/// nothing is left of it.
	Interrupted,
	Failed,
	/// The server can't take this proof.
	Refused(Unsuitable),
	/// The server stored the proof, but it is not signed and finished yet.
	/// Nothing replaces stored proof and only its window can sign it, so the
	/// one way on is to send it again.
	Unsent(SigningFault),
	Finished(AttemptOutcome),
}

impl Phase {
	fn can_start(&self) -> bool {
		match self {
			Self::Ready
			| Self::Failed
			| Self::NoLocation(_)
			| Self::CheckAgain(_)
			| Self::Interrupted
			| Self::Missed(_)
			| Self::AccessOff(_)
			| Self::PluginMissing => true,
			Self::Refused(reason) => reason.can_retry(),
			_ => false,
		}
	}

	/// Whether it can be over by the next visit, without anything done here.
	fn ends_with_the_visit(&self) -> bool {
		matches!(
			self,
			Self::Refused(Unsuitable::ActionClosed | Unsuitable::Pause)
		)
	}

	fn can_review(&self) -> bool {
		matches!(self, Self::Review | Self::PreviewFailed)
	}

	/// Whether the phone's settings hold the way on.
	fn needs_settings(&self) -> bool {
		match self {
			Self::AccessOff(_) => true,
			Self::NoLocation(fault) => fault.needs_settings(),
			_ => false,
		}
	}
}

impl From<HostFault> for Phase {
	fn from(fault: HostFault) -> Self {
		match fault {
			HostFault::PluginMissing => Self::PluginMissing,
			HostFault::AccessOff(access) => Self::AccessOff(access),
			HostFault::Rejected => Self::Failed,
		}
	}
}

fn preview_finished(
	phase: RwSignal<Phase>,
	captured: RwSignal<Option<CapturedMediaInfo>>,
	file_id: &str,
	result: Result<bool, HostFault>,
) {
	if phase.try_get() == Some(Phase::Previewing)
		&& captured
			.try_get()
			.flatten()
			.is_some_and(|media| media.capture_file_id == file_id)
	{
		// Preview is optional. A close or a player failure never consumes proof.
		phase.set(match result {
			Ok(_) => Phase::Review,
			Err(_) => Phase::PreviewFailed,
		});
	}
}

/// The digest the server gives a fix.
fn location_digest(fix: &SubmitLocationProof) -> Option<String> {
	let observation = verily_shared::LocationObservation {
		latitude: fix.latitude,
		longitude: fix.longitude,
		accuracy_meters: fix.accuracy_meters,
		captured_at_ms: fix.captured_at_ms,
	};
	let canonical = observation.canonical_json().ok()?;
	Some(verily_shared::sha256_hex(canonical.as_bytes()))
}

fn discard(captured: RwSignal<Option<CapturedMediaInfo>>) {
	if let Some(media) = captured.try_get().flatten() {
		captured.set(None);
		Executor::spawn_local(async move {
			host::discard_captured_file(&media.capture_file_id).await;
		});
	}
}

async fn bind_capture(
	window: &CaptureWindow,
	digest_hex: &str,
	client: &QueryClient,
) -> Result<(), SigningFault> {
	use leptoskit::rpc::client::call;
	let session = client
		.get_query_data(&leptoskit::auth::client::session(), &())
		.flatten()
		.ok_or(SigningFault::Unreachable)?;
	let bundle =
		host::attest_captured_digest(window, digest_hex, &session.account_id.to_string()).await?;
	let receipt = call(SubmitDeviceAttestation {
		attempt_id: window.attempt_id.clone(),
		requirement_id: window.requirement_id.clone(),
		challenge: window.challenge.clone(),
		digest_hex: digest_hex.to_owned(),
		platform: bundle.platform.to_owned(),
		payload_b64: bundle.payload_b64,
		manifest_b64: bundle.manifest_b64,
		signature_b64: bundle.signature_b64,
		key_id_b64: bundle.key_id_b64,
		integrity_token: bundle.integrity_token,
		device_check_token: bundle.device_check_token,
	})
	.await
	// Without an answer the proof is still waiting, or already signed. Sending
	// it again settles both.
	.map_err(|_| SigningFault::Unreachable)?;
	if receipt.bound {
		Ok(())
	} else {
		Err(HostFault::Rejected.into())
	}
}

fn binding_finished(
	phase: RwSignal<Phase>,
	active_window: RwSignal<Option<CaptureWindow>>,
	window: CaptureWindow,
	binding: Result<(), SigningFault>,
	finish: impl FnOnce(CompleteAttempt),
) {
	if phase.try_get() != Some(Phase::Working)
		|| active_window.try_get().flatten().as_ref() != Some(&window)
	{
		return;
	}
	match binding {
		Ok(()) => finish(CompleteAttempt {
			attempt_id: window.attempt_id,
		}),
		Err(fault) => phase.set(Phase::Unsent(fault)),
	}
}

/// The server used up the window of a check that didn't count.
fn check_again(
	phase: RwSignal<Phase>,
	active_window: RwSignal<Option<CaptureWindow>>,
	retry: PlaceRetry,
) {
	if phase.try_get() == Some(Phase::Working) {
		active_window.set(None);
		phase.set(Phase::CheckAgain(retry));
	}
}

/// Why a place check didn't count, and what to do about it.
#[component]
fn CheckAgainNote(retry: PlaceRetry) -> Element {
	let l10n = use_l10n();
	let (reason, left) = match retry {
		PlaceRetry::OutsideArea { checks_left } => (
			l10n.proof_reason_outside_area(),
			Some(l10n.capture_checks_left(i64::from(checks_left))),
		),
		PlaceRetry::NotPrecise => (l10n.proof_reason_location_not_precise(), None),
		PlaceRetry::TooOld => (l10n.proof_reason_location_too_old(), None),
		PlaceRetry::PhoneClock => (l10n.proof_reason_phone_clock(), None),
	};
	View()
		.class(theme::STACK)
		.child(chrome::Body(reason).aria_live(Live::Polite))
		.children(left.map(chrome::Muted))
}

/// The countdown to a movement and what to do until then, and how much of its
/// time has passed.
#[component]
fn MovingPanel(stage: RwSignal<Stage>, prepare: String) -> Element {
	let l10n = use_l10n();
	let ink = verily_ink::tone_class("text", verily_ink::CHALK);
	View()
		.class(format!(
			"items-center rounded-xl {}",
			verily_ink::tone_class("bg", verily_ink::NIGHT)
		))
		.child(
			View()
				.class("relative w-64 min-h-32 justify-center px-8 py-6")
				.child(sketches::viewfinder(256.0, 128.0, 71))
				.child(
					Element::text_from(move || match stage.get() {
						Stage::Countdown(left) => l10n.capture_motion_countdown(i64::from(left)),
						Stage::Measuring(_) => l10n.capture_motion_recording().to_owned(),
					})
					.class(format!("text-center {} {ink}", theme::HEADLINE))
					.aria_live(Live::Assertive),
				)
				.child(
					Element::text_from(move || match stage.get() {
						Stage::Countdown(_) => prepare.clone(),
						Stage::Measuring(percent) => {
							l10n.capture_motion_progress(i64::from(percent))
						}
					})
					.class(format!("text-center {} {ink}", theme::LABEL)),
				),
		)
}

/// How loud the sound is: marks that light up from the left. The recording's
/// clock says the rest to somebody who can't see them.
#[component]
fn SoundMeter(level: RwSignal<u8>) -> Element {
	let marks = (1..=loudness::MARKS).map(|mark| {
		View()
			.test_id("sound-mark")
			.class(format!(
				"w-2 h-5 rounded-full {}",
				verily_ink::tone_class("bg", verily_ink::CHALK)
			))
			.bind_opacity(move || if level.get() >= mark { 1.0 } else { 0.25 })
	});
	View()
		.test_id("sound-level")
		.aria_hidden(true)
		.class("flex-row items-center justify-center gap-1 pt-3")
		.children(marks)
}

/// Why a movement wasn't sent, and what to do differently.
#[component]
fn MissNote(miss: Miss) -> Element {
	let l10n = use_l10n();
	let (title, body) = match miss {
		Miss::NoSensors => (
			l10n.capture_motion_no_sensor(),
			l10n.capture_motion_no_sensor_body(),
		),
		Miss::Interrupted => (
			l10n.capture_motion_interrupted(),
			l10n.capture_motion_interrupted_body(),
		),
		Miss::NotMatched(reason) => (
			l10n.capture_motion_not_matched(),
			match reason {
				"motion_rotation_too_fast" => l10n.capture_motion_failure_too_fast(),
				"motion_rotation_wrong_axis" => l10n.capture_motion_failure_wrong_axis(),
				"motion_rotation_too_slow" => l10n.capture_motion_failure_too_slow(),
				"motion_rotation_count_not_met" | "motion_shake_count_not_met" => {
					l10n.capture_motion_failure_count()
				}
				"motion_toss_impact_too_high" | "motion_shake_force_too_high" => {
					l10n.capture_motion_failure_impact()
				}
				"motion_toss_air_time_not_met" => l10n.capture_motion_failure_air_time(),
				"motion_toss_impulses_not_detected" => l10n.capture_motion_failure_toss(),
				"motion_not_steady" => l10n.capture_motion_failure_stillness(),
				"motion_duration_out_of_range" => l10n.capture_motion_failure_duration(),
				_ => l10n.capture_motion_failure_generic(),
			},
		),
	};
	View()
		.class(theme::STACK)
		.child(chrome::Title(title))
		.child(chrome::Body(body).aria_live(Live::Polite))
}

/// Which access is off, and why this proof needs it.
#[component]
fn AccessOffNote(access: Access) -> Element {
	let l10n = use_l10n();
	let (title, body) = match access {
		Access::Camera => (
			l10n.capture_camera_permission_title(),
			l10n.capture_camera_permission_body(),
		),
		Access::Microphone => (
			l10n.capture_microphone_permission_title(),
			l10n.capture_microphone_permission_body(),
		),
	};
	View()
		.class(theme::STACK)
		.child(chrome::Title(title))
		.child(chrome::Body(body).aria_live(Live::Polite))
}

/// Whether this phone may finish proof an earlier capture stored. A signature
/// says this phone captured the proof, so no other phone may add one.
async fn can_finish(window: &CaptureWindow, stored: &StoredProof) -> bool {
	!stored.needs_signature || host::sent_from_here(window, &stored.digest_hex).await
}

/// The screen that `window` belongs to.
fn capture_route(window: &CaptureWindow) -> Route {
	Route::Capture(Capture {
		attempt: window.attempt_id.clone(),
		requirement: window.requirement_id.clone(),
	})
}

/// How long a movement may be tried again in one capture window. The server
/// closes it after 30 minutes, and the last try still has to be sent.
const REUSE_WINDOW_MS: u64 = 25 * 60 * 1_000;

/// The capture screen for one requirement.
#[component]
pub fn Page(route: &Capture, navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let attempt_id = route.attempt.clone();
	let requirement_id = route.requirement.clone();
	let key = format!("capture.{attempt_id}.{requirement_id}");
	let phase = remember(&format!("{key}.phase"), || Phase::Ready);
	remember_keyed(&key, || {
		if phase.get_untracked().ends_with_the_visit() {
			phase.set(Phase::Ready);
		}
	});
	if let Phase::Finished(outcome) = phase.get() {
		return outcome_page(route, navigation, latest_outcome(&attempt_id, outcome));
	}
	if let Some(page) = crate::external::page(route, navigation) {
		return page;
	}
	if !handoff::captures() {
		return handoff::capture_page(&attempt_id, navigation).unwrap_or_else(|sent| {
			outcome_page(route, navigation, latest_outcome(&attempt_id, sent))
		});
	}
	let captured = remember(&format!("{key}.media"), || None::<CapturedMediaInfo>);
	// Set while a capture that should have been sent is still on this phone.
	let unsent = remember(&format!("{key}.unsent"), || None::<NextStep>);
	let active_window = remember(&format!("{key}.window"), || None::<CaptureWindow>);
	let counter = remember(&format!("{key}.counter"), || Counter::Loading);
	// Changes a few times a second, so only the text that shows it reads it.
	let stage = remember(&format!("{key}.stage"), || {
		Stage::Countdown(COUNTDOWN_SECONDS)
	});
	// Changes even more often.
	let sound_level = remember(&format!("{key}.sound_level"), || 0_u8);
	let opened_ms = remember(&format!("{key}.opened"), || 0_u64);
	let camera = remember(&format!("{key}.camera"), || None::<host::Camera>);
	let clock = Clock {
		seconds: remember(&format!("{key}.seconds"), || 0),
		length: remember(&format!("{key}.length"), || Length::TooShort),
	};
	let qr_code = remember(&format!("{key}.qr_code"), String::new);
	let spoken = use_query(spoken_word(), {
		let attempt_id = attempt_id.clone();
		let requirement_id = requirement_id.clone();
		move || {
			Args::new(IssueSpokenChallenge {
				attempt_id: attempt_id.clone(),
				requirement_id: requirement_id.clone(),
			})
		}
	});
	if phase.get() == Phase::Ready && spoken.error().is_some_and(|error| is_closed(&error)) {
		return outcome_page(
			route,
			navigation,
			latest_outcome(&attempt_id, sent_before()),
		);
	}

	// A phase or window write can tear down this render synchronously. The
	// buttons and every subsequent callback need the same session-owned handles.
	let finish = mutation(
		&format!("{key}.finish"),
		mutation_scope::<CompleteAttempt>()
			.with_on_success_async(move |args| async move {
				discard(captured);
				unsent.set(None);
				active_window.set(None);
				qr_code.set(String::new());
				phase.set(Phase::Finished(args.data));
				args.client.invalidate_scope(&request::requests()).await;
				args.client
					.invalidate_scope(&query_scope::<GetAction>())
					.await;
				args.client
					.invalidate_scope(&query_scope::<ListAvailableActions>())
					.await;
				args.client
					.invalidate_scope(&query_scope::<ListMyAttempts>())
					.await;
			})
			.with_on_error(move |_| phase.set(Phase::Unsent(SigningFault::Unreachable))),
	);

	let send_stored = move |window: CaptureWindow, client: QueryClient| async move {
		let binding = match &window.stored {
			Some(stored) if stored.needs_signature => {
				bind_capture(&window, &stored.digest_hex, &client).await
			}
			Some(_) => Ok(()),
			None => Err(HostFault::Rejected.into()),
		};
		binding_finished(phase, active_window, window, binding, |input| {
			finish.mutate(input);
		});
	};
	// Only the digest returned by the server for this live proof is signed.
	let attest_stored = move |receipt: ProofReceipt, client| async move {
		if phase.try_get() != Some(Phase::Working) {
			return;
		}
		let Some(mut window) = active_window.try_get().flatten().filter(|_| receipt.stored) else {
			phase.set(Phase::Failed);
			return;
		};
		if matches!(
			window.kind,
			ProofKind::Photo | ProofKind::Video | ProofKind::Audio
		) && !captured
			.try_get()
			.flatten()
			.is_some_and(|media| media.sha256_hex.eq_ignore_ascii_case(&receipt.digest_hex))
		{
			phase.set(Phase::Failed);
			return;
		}
		window.stored = Some(StoredProof {
			digest_hex: receipt.digest_hex,
			needs_signature: true,
		});
		active_window.set(Some(window.clone()));
		send_stored(window, client).await;
	};
	// Every submission waits for this, because the app may close at any point
	// after the server has the proof.
	let remember_sent = move |digest_hex: Option<String>| async move {
		if let (Some(digest_hex), Some(window)) = (digest_hex, active_window.try_get().flatten()) {
			host::remember_sent(&window, &digest_hex).await;
		}
	};
	let refused = move |reason: Unsuitable, client: &QueryClient| {
		if reason == Unsuitable::ActionClosed {
			// Its page and Me may still offer to go on.
			drop(client.invalidate_scope(&query_scope::<GetAction>()));
			drop(client.invalidate_scope(&query_scope::<ListMyAttempts>()));
		}
		phase.set(Phase::Refused(reason));
	};
	let turned_down = move |error: &FnError, client: &QueryClient| match Unsuitable::said_by(error)
	{
		Some(reason) => refused(reason, client),
		None => phase.set(Phase::Failed),
	};
	let not_sent = move |error: &FnError, step: NextStep, client: &QueryClient| match sending::after(
		error, step,
	) {
		Ok(next) => {
			unsent.set(Some(next));
			phase.set(Phase::Review);
		}
		Err(reason) => {
			if !reason.can_retry() {
				discard(captured);
				unsent.set(None);
			}
			refused(reason, client);
		}
	};
	let submit_media = mutation(
		&format!("{key}.submit_media"),
		mutation_scope::<SubmitMediaProof>()
			.with_on_mutate(move |_| {
				remember_sent(captured.try_get().flatten().map(|media| media.sha256_hex))
			})
			.with_on_success_async(move |args| attest_stored(args.data, args.client))
			.with_on_error(move |args| {
				not_sent(&args.error, NextStep::Submit(args.variables), &args.client)
			}),
	);

	let attempt_for_confirm = attempt_id.clone();
	let requirement_for_confirm = requirement_id.clone();
	let confirm_upload = mutation(
		&format!("{key}.confirm_upload"),
		action_scope::<ConfirmMediaUpload>()
			.with_on_success(move |args| {
				if args.data.reservation_id != args.variables.reservation_id
					|| !args
						.data
						.sha256_hex
						.eq_ignore_ascii_case(&args.variables.expected_sha256_hex)
				{
					phase.set(Phase::Failed);
					return;
				}
				submit_media.mutate(SubmitMediaProof {
					attempt_id: attempt_for_confirm.clone(),
					requirement_id: requirement_for_confirm.clone(),
					reservation_id: args.data.reservation_id,
				});
			})
			.with_on_error(move |args| {
				not_sent(&args.error, NextStep::Confirm(args.variables), &args.client)
			}),
	);

	let upload = mutation(
		&format!("{key}.upload"),
		MutationScope::new(
			|(media, address): (CapturedMediaInfo, Address)| async move {
				host::upload_captured_file(
					&media.capture_file_id,
					&address.plan.upload_url,
					&media.mime_type,
					&media.sha256_hex,
				)
				.await
			},
		)
		.with_on_success(move |args| {
			let (media, address) = args.variables;
			confirm_upload.mutate(ConfirmMediaUpload {
				reservation_id: address.plan.reservation_id,
				version_id: args.data,
				expected_sha256_hex: media.sha256_hex,
			});
		})
		.with_on_error(move |args| match args.error {
			HostFault::PluginMissing => phase.set(Phase::PluginMissing),
			HostFault::AccessOff(_) | HostFault::Rejected => {
				unsent.set(Some(NextStep::Upload(Some(args.variables.1))));
				phase.set(Phase::Review);
			}
		}),
	);

	let request_upload = mutation(
		&format!("{key}.request_upload"),
		mutation_scope::<RequestMediaUpload>()
			.with_on_success(move |args| match captured.try_get().flatten() {
				Some(media) => upload.mutate((media, Address::new(args.data))),
				None => phase.set(Phase::Failed),
			})
			.with_on_error(move |args| not_sent(&args.error, NextStep::Upload(None), &args.client)),
	);

	let stop_rec = mutation(
		&format!("{key}.stop"),
		MutationScope::new(
			|window: CaptureWindow| async move { host::stop_recording(&window).await },
		)
		.with_on_success(move |args| {
			captured.set(Some(args.data));
			phase.set(Phase::Review);
		})
		.with_on_error(move |args| match args.error {
			StopFault::Interrupted => phase.set(Phase::Interrupted),
			StopFault::Host(fault) => phase.set(fault.into()),
		}),
	);
	let stop_recording = move || {
		if phase.try_get() == Some(Phase::Recording)
			&& !stop_rec.is_pending()
			&& let Some(window) = active_window.try_get().flatten()
		{
			phase.set(Phase::Working);
			stop_rec.mutate(window);
		}
	};

	let submit_qr = mutation(
		&format!("{key}.submit_qr"),
		mutation_scope::<SubmitQrProof>()
			.with_on_mutate(move |args| {
				let code = args.variables.code.trim();
				remember_sent(Some(verily_shared::sha256_hex(code.as_bytes())))
			})
			.with_on_success_async(move |args| attest_stored(args.data, args.client))
			.with_on_error(move |args| turned_down(&args.error, &args.client)),
	);

	let submit_motion = mutation(
		&format!("{key}.submit_motion"),
		mutation_scope::<SubmitMotionProof>()
			.with_on_mutate(move |args| {
				remember_sent(verily_shared::motion_trace_digest(
					&args.variables.trace_json,
				))
			})
			.with_on_success_async(move |args| attest_stored(args.data, args.client))
			.with_on_error(move |args| turned_down(&args.error, &args.client)),
	);

	// The screen changes before the countdown is on its way, so that a second
	// tap finds nothing to press.
	let measure_movement = move |window: CaptureWindow, navigation: Navigation| {
		let expected = capture_route(&window);
		stage.set(Stage::Countdown(COUNTDOWN_SECONDS));
		phase.set(Phase::Moving);
		async move {
			let here =
				|| phase.try_get() == Some(Phase::Moving) && navigation.current() == expected;
			let show = move |next| stage.set(next);
			match measuring::run(&window, here, show, host::capture_motion_trace).await {
				Some(Ok(trace_json)) => {
					phase.set(Phase::Working);
					submit_motion.mutate(SubmitMotionProof {
						attempt_id: window.attempt_id,
						requirement_id: window.requirement_id,
						trace_json,
					});
				}
				Some(Err(miss)) => phase.set(Phase::Missed(miss)),
				None => phase.set(Phase::Ready),
			}
		}
	};

	let submit_location = mutation(
		&format!("{key}.submit_location"),
		mutation_scope::<SubmitLocationProof>()
			.with_on_mutate(move |args| remember_sent(location_digest(&args.variables)))
			.with_on_success_async(move |args| async move {
				match args.data {
					PlaceCheck::Stored(receipt) => attest_stored(receipt, args.client).await,
					PlaceCheck::Again(retry) => check_again(phase, active_window, retry),
				}
			})
			.with_on_error(move |args| turned_down(&args.error, &args.client)),
	);

	let camera_for = move |target| {
		let chosen = camera.try_get().flatten();
		chosen.unwrap_or(crate::camera::usual(target))
	};
	let retry_navigation = navigation.clone();
	let capture_navigation = navigation.clone();
	let begin = mutation(
		&format!("{key}.begin"),
		mutation_scope::<BeginCapture>()
			.with_on_success_async(move |args| {
				let phase = phase;
				let captured = captured;
				let active_window = active_window;
				let submit_qr = submit_qr;
				let submit_location = submit_location;
				let navigation = capture_navigation.clone();
				let client = args.client;
				let window = args.data;
				async move {
					if phase.try_get() != Some(Phase::Working) {
						return;
					}
					if window.attempt_id != args.variables.attempt_id
						|| window.requirement_id != args.variables.requirement_id
					{
						phase.set(Phase::Failed);
						return;
					}
					let open = {
						let (navigation, screen) = (navigation.clone(), capture_route(&window));
						move || navigation.current() == screen
					};
					if !open() {
						phase.set(Phase::Ready);
						return;
					}
					opened_ms.set(now_ms());
					active_window.set(Some(window.clone()));
					// The server already holds this proof, so no sensor opens again.
					if let Some(stored) = &window.stored {
						if can_finish(&window, stored).await {
							send_stored(window, client).await;
						} else {
							active_window.set(None);
							phase.set(Phase::PluginMissing);
						}
						return;
					}
					if matches!(
						window.kind,
						ProofKind::Photo
							| ProofKind::Video
							| ProofKind::Audio
							| ProofKind::VenueCode
							| ProofKind::Movement
					) {
						if let Err(fault) = host::prepare_capture(&window).await {
							phase.set(fault.into());
							return;
						}
						// Nothing opens the camera or the microphone after the
						// person left.
						if !open() {
							phase.set(Phase::Ready);
							return;
						}
					}
					match window.kind {
						ProofKind::VenueCode => match host::scan_venue_qr(&window).await {
							Ok(code) => {
								submit_qr.mutate(SubmitQrProof {
									attempt_id: window.attempt_id,
									requirement_id: window.requirement_id,
									code,
								});
							}
							Err(fault) => phase.set(fault.into()),
						},
						ProofKind::Movement => measure_movement(window, navigation).await,
						ProofKind::Presence => match host::capture_location_fix(&window).await {
							Ok(fix) => {
								submit_location.mutate(SubmitLocationProof {
									attempt_id: window.attempt_id,
									requirement_id: window.requirement_id,
									latitude: fix.latitude,
									longitude: fix.longitude,
									accuracy_meters: fix.accuracy_meters,
									captured_at_ms: fix.captured_at_ms,
									is_mock: false,
								});
							}
							Err(PlaceFault::Host(fault)) => phase.set(fault.into()),
							Err(PlaceFault::Location(fault)) => phase.set(Phase::NoLocation(fault)),
						},
						ProofKind::Video | ProofKind::Audio => {
							let target = Target::from_window(&window);
							if target.is_some() {
								stage.set(Stage::Countdown(STEP_BACK_SECONDS));
								phase.set(Phase::SteppingBack);
								let here =
									|| phase.try_get() == Some(Phase::SteppingBack) && open();
								let show = |next| stage.set(next);
								if !measuring::count_down(STEP_BACK_SECONDS, &here, &show).await {
									phase.set(Phase::Ready);
									return;
								}
								phase.set(Phase::Working);
							}
							match host::start_recording(&window, camera_for(target)).await {
								Ok(()) => {
									counter.set(Counter::Loading);
									phase.set(Phase::Recording);
									let limits = recording::limits(&window);
									let recording = {
										let challenge = window.challenge.clone();
										move || {
											phase.try_get() == Some(Phase::Recording)
												&& active_window
													.try_get()
													.flatten()
													.is_some_and(|w| w.challenge == challenge)
										}
									};
									clock.start(limits, recording.clone(), stop_recording);
									host::stop_when_back(
										window.kind,
										recording.clone(),
										stop_recording,
									);
									if window.kind == ProofKind::Audio {
										Executor::spawn_local(loudness::watch(
											recording.clone(),
											move |level| sound_level.set(level),
											host::sound_level,
										));
									}
									if let Some(target) = target {
										let reached = Cell::new(false);
										let current = recording.clone();
										coaching::start(
											target,
											{
												let open = open.clone();
												move || current() && open()
											},
											{
												let recording = recording.clone();
												move |next| {
													counter.set(next);
													if next.reached(target)
														&& !reached.replace(true)
													{
														clock.finish(
															recording.clone(),
															stop_recording,
														);
													}
												}
											},
										);
									}
									recording::watch_screen(recording, open, move || {
										// Someone who comes back meanwhile waits for the
										// phone to be done with it.
										active_window.set(None);
										phase.set(Phase::Working);
										Executor::spawn_local(async move {
											host::drop_recording(&window).await;
											if phase.try_get() == Some(Phase::Working) {
												phase.set(Phase::Interrupted);
											}
										});
									});
								}
								Err(fault) => phase.set(fault.into()),
							}
						}
						ProofKind::Photo => {
							match host::capture_photo(&window, camera_for(None)).await {
								Ok(media) => {
									captured.set(Some(media));
									phase.set(Phase::Review);
								}
								Err(fault) => phase.set(fault.into()),
							}
						}
						ProofKind::Note | ProofKind::App => phase.set(Phase::Failed),
					}
				}
			})
			.with_on_error(move |args| {
				if is_closed(&args.error) {
					phase.set(Phase::Finished(sent_before()));
				} else {
					turned_down(&args.error, &args.client);
				}
			}),
	);

	let window = active_window.get();
	let motion = window.as_ref().and_then(|w| w.motion);
	let coaching = window
		.as_ref()
		.filter(|_| phase.get() == Phase::Recording)
		.and_then(Target::from_window)
		.map(|target| coaching_panel(target, counter.get()));
	let limits = window.as_ref().map(recording::limits);
	let is_venue_code = window
		.as_ref()
		.is_some_and(|w| w.kind == ProofKind::VenueCode);
	let upload_pending = move || {
		request_upload.is_pending()
			|| upload.is_pending()
			|| confirm_upload.is_pending()
			|| submit_media.is_pending()
	};
	let can_send_code = move || {
		phase.try_get().is_some_and(|p| p.can_start())
			&& !begin.is_pending()
			&& !submit_qr.is_pending()
			&& !qr_code.get().is_empty()
	};
	let word = match phase.get() {
		Phase::Ready => spoken.data().flatten().map(|item| item.word),
		Phase::Recording | Phase::Review | Phase::PreviewFailed => {
			active_window.get().and_then(|window| window.spoken_word)
		}
		_ => None,
	};
	let start_label = match phase.get() {
		Phase::PluginMissing
		| Phase::AccessOff(_)
		| Phase::NoLocation(_)
		| Phase::CheckAgain(_)
		| Phase::Interrupted
		| Phase::Missed(_)
		| Phase::Failed
		| Phase::Refused(_) => l10n.dialog_retry(),
		_ if word.is_some() => l10n.capture_record_start(),
		_ => l10n.action_start(),
	};
	let filming = phase.get() == Phase::Recording
		&& window
			.as_ref()
			.is_some_and(|window| window.kind == ProofKind::Video);
	let top = match phase.get() {
		Phase::Working => chrome::Loading(if stop_rec.is_pending() {
			l10n.review_media_loading()
		} else if window.as_ref().is_some_and(|w| w.stored.is_some()) {
			l10n.capture_sending()
		} else if window.is_none() {
			l10n.capture_window_loading()
		} else if submit_motion.is_pending() {
			l10n.capture_motion_sending()
		} else if begin.is_pending() {
			l10n.attempt_status_collecting_evidence()
		} else {
			l10n.capture_sending()
		}),
		Phase::Recording => LivePanel(filming, clock, limits, sound_level),
		Phase::Moving => MovingPanel(stage, l10n.capture_motion_countdown_body().to_owned()),
		Phase::SteppingBack => MovingPanel(stage, l10n.movement_capture_step_back().to_owned()),
		Phase::Review | Phase::PreviewFailed | Phase::Previewing => {
			chrome::Heading(l10n.capture_review_title(), None)
		}
		Phase::Finished(outcome) => return outcome_page(route, navigation, outcome),
		Phase::Ready
		| Phase::PluginMissing
		| Phase::AccessOff(_)
		| Phase::NoLocation(_)
		| Phase::CheckAgain(_)
		| Phase::Interrupted
		| Phase::Missed(_)
		| Phase::Failed
		| Phase::Refused(_)
		| Phase::Unsent(_) => chrome::Heading(l10n.action_your_proof(), None),
	};
	let recording_bar = (phase.get() == Phase::Recording).then(|| {
		let stop = chrome::Primary::builder()
			.label(l10n.capture_record_stop())
			.disabled(stop_rec.is_pending())
			.on_press(stop_recording)
			.seed(817)
			.build();
		RecordingBar(word.clone(), stop)
	});
	let (beside, top) = if filming {
		(Some(top), None)
	} else {
		(None, Some(top))
	};
	let page = chrome::Page::builder()
		.children(
			Fragment::new()
				.with(top)
				.with(phase.get().can_start().then(|| {
					step::Step(
						route.attempt.clone(),
						route.requirement.clone(),
						word.is_some(),
						camera,
					)
				}))
				.with(coaching)
				// The step above says it before a try, and after one that failed.
				.with(
					motion
						.filter(|_| !phase.get().can_start())
						.map(|target| chrome::Title(crate::live::motion_target(target))),
				)
				.with(word.filter(|_| recording_bar.is_none()).map(|word| {
					if phase.get().can_review() {
						chrome::Body(l10n.capture_review_word_check(&word))
					} else {
						View()
							.class(format!(
								"w-full min-w-0 rounded-3xl px-4 py-5 gap-2 {}",
								verily_ink::tone_class("bg", Role::Review.wash())
							))
							.child(Text(l10n.capture_challenge_intro()).class(format!(
								"{} text-center {}",
								theme::LABEL,
								theme::ink()
							)))
							.child(
								View()
									.class("items-center")
									.child(Text(l10n.capture_challenge_say(&word)).class(format!(
										"{} text-center {}",
										theme::HEADLINE,
										theme::ink()
									)))
									.child(sketches::underline(112.0, 75, Role::Review.tone())),
							)
					}
				}))
				.with((is_venue_code && phase.get().can_start()).then(|| {
					chrome::Card(
						811,
						Fragment::new()
							.with(chrome::Title(l10n.action_scan_title()))
							.with(chrome::Muted(l10n.action_scan_hint()))
							.with(
								chrome::Field::builder()
									.label(l10n.venue_code_title())
									.value(qr_code.get())
									.on_change(move |next| qr_code.set(next.trim().to_owned()))
									.seed(813)
									.build(),
							)
							.with(
								chrome::Quiet::builder()
									.label(l10n.capture_review_send())
									.disabled(!can_send_code())
									.on_press(move || {
										if !can_send_code() {
											return;
										}
										let Some(window) = active_window
											.get()
											.filter(|w| w.kind == ProofKind::VenueCode)
										else {
											return;
										};
										let code = qr_code.get();
										phase.set(Phase::Working);
										submit_qr.mutate(SubmitQrProof {
											attempt_id: window.attempt_id,
											requirement_id: window.requirement_id,
											code,
										});
									})
									.seed(815)
									.build(),
							),
					)
				}))
				.with(
					limits
						.filter(|_| {
							phase.get() == Phase::Recording
								&& clock.length.get() == Length::TooShort
						})
						.map(|limits| {
							chrome::Muted(l10n.capture_minimum_hint(limits.min_seconds.into()))
						}),
				)
				.with((phase.get() == Phase::PluginMissing).then(|| {
					chrome::Card(
						801,
						Fragment::new()
							.with(chrome::Title(l10n.capture_integrity_title()))
							.with(chrome::Body(l10n.capture_integrity_body())),
					)
				}))
				.with(
					matches!(
						phase.get(),
						Phase::Failed
							| Phase::Interrupted
							| Phase::NoLocation(_)
							| Phase::CheckAgain(_)
					)
					.then(|| chrome::Title(l10n.capture_problem_title())),
				)
				.with(match phase.get() {
					Phase::NoLocation(fault) => {
						Some(chrome::Body(fault.message(&l10n)).aria_live(Live::Polite))
					}
					Phase::AccessOff(access) => Some(AccessOffNote(access)),
					Phase::CheckAgain(retry) => Some(CheckAgainNote(retry)),
					Phase::Moving => Some(chrome::Muted(l10n.capture_motion_privacy())),
					Phase::Missed(miss) => Some(MissNote(miss)),
					Phase::Interrupted => {
						Some(chrome::Body(l10n.capture_interrupted()).aria_live(Live::Polite))
					}
					Phase::Refused(reason) => {
						let (title, body) = reason.words(l10n);
						Some(
							View()
								.class(theme::STACK)
								.child(chrome::Title(title))
								.children(
									body.map(|body| chrome::Body(body).aria_live(Live::Polite)),
								),
						)
					}
					Phase::Unsent(fault) => {
						let client = use_query_client();
						let (title, body, label) = match fault {
							SigningFault::Unreachable => (
								l10n.capture_send_failed_title(),
								l10n.capture_send_failed_body(),
								l10n.capture_send_again(),
							),
							SigningFault::Failed(_) => (
								l10n.capture_integrity_title(),
								l10n.capture_integrity_body(),
								l10n.dialog_retry(),
							),
						};
						Some(
							View()
								.class(theme::STACK)
								.child(chrome::Card(
									801,
									Fragment::new()
										.with(chrome::Title(title))
										.with(chrome::Body(body)),
								))
								.child(
									chrome::Primary::builder()
										.label(label)
										.on_press(move || {
											if matches!(phase.try_get(), Some(Phase::Unsent(_)))
												&& let Some(window) =
													active_window.try_get().flatten()
											{
												phase.set(Phase::Working);
												Executor::spawn_local(send_stored(
													window,
													client.clone(),
												));
											}
										})
										.seed(823)
										.build(),
								),
						)
					}
					_ => None,
				})
				.with(
					phase
						.get()
						.needs_settings()
						.then(|| chrome::OpenSettings(825)),
				)
				.with(
					(phase.get() == Phase::Previewing)
						.then(|| chrome::Loading(l10n.review_media_loading())),
				)
				.with(phase.get().can_review().then(|| {
					let attempt_id = attempt_id.clone();
					let requirement_id = requirement_id.clone();
					let media = captured.get();
					// A photo has no length.
					let recorded = media
						.as_ref()
						.filter(|media| media.duration_ms > 0)
						.map(|media| recording::whole_seconds(media.duration_ms));
					let duration_note =
						recorded.map(|seconds| l10n.capture_review_duration(seconds.into()));
					let misfit = recorded.zip(limits).and_then(|(seconds, limits)| {
						if seconds < limits.min_seconds {
							Some(l10n.capture_minimum_hint(limits.min_seconds.into()))
						} else if seconds > limits.max_seconds {
							let limit = recording::clock_label(limits.max_seconds);
							Some(l10n.capture_review_too_long(&limit))
						} else {
							None
						}
					});
					let fits = misfit.is_none();
					let limit_note = limits
						.filter(|_| recorded.is_some() && clock.length.get() == Length::AtLimit)
						.map(|limits| {
							l10n.capture_limit_reached(&recording::clock_label(limits.max_seconds))
						});
					let send_label = if unsent.get().is_some() {
						l10n.capture_send_again()
					} else {
						l10n.capture_review_send()
					};
					let send_failed = unsent.get().map(|step| step.note(l10n));
					// Another one couldn't be sent either.
					let can_retake = !matches!(unsent.get(), Some(NextStep::UploadLater));
					View()
						.class(theme::STACK)
						.children(send_failed)
						.children((host::MOBILE_VIEWER && media.is_some()).then(|| {
							chrome::Quiet::builder()
								.label(l10n.capture_review_preview())
								.on_press(move || {
									if !phase.get().can_review() {
										return;
									}
									if let Some(media) = captured.get() {
										phase.set(Phase::Previewing);
										Executor::spawn_local(async move {
											let result = host::preview_capture(&media).await;
											preview_finished(
												phase,
												captured,
												&media.capture_file_id,
												result,
											);
										});
									}
								})
								.seed(821)
								.build()
						}))
						.children(
							(!host::MOBILE_VIEWER || phase.get() == Phase::PreviewFailed)
								.then(|| chrome::Muted(l10n.capture_review_preview_unavailable())),
						)
						.children(duration_note.map(|text| {
							Text(text).class(format!(
								"text-base font-[var(--mono)] font-semibold {}",
								theme::muted()
							))
						}))
						.children(limit_note.map(chrome::Muted))
						.children(misfit.map(|text| chrome::Body(text).aria_live(Live::Polite)))
						.child(
							chrome::Primary::builder()
								.label(send_label)
								.disabled(media.is_none() || !fits || upload_pending())
								.on_press(move || {
									if fits
										&& phase.try_get().is_some_and(|p| p.can_review())
										&& !upload_pending()
										&& let Some(media) = captured.get()
									{
										let byte_length =
											i64::try_from(media.byte_length).unwrap_or(i64::MAX);
										phase.set(Phase::Working);
										match unsent.try_get().flatten() {
											Some(NextStep::Confirm(input)) => {
												confirm_upload.mutate(input);
											}
											Some(NextStep::Submit(input)) => {
												submit_media.mutate(input);
											}
											Some(NextStep::Upload(Some(address)))
												if address.is_usable() =>
											{
												upload.mutate((media, address));
											}
											Some(NextStep::Upload(_) | NextStep::UploadLater)
											| None => {
												request_upload.mutate(RequestMediaUpload {
													attempt_id: attempt_id.clone(),
													requirement_id: requirement_id.clone(),
													mime_type: media.mime_type,
													byte_length,
												});
											}
										}
									}
								})
								.seed(803)
								.build(),
						)
						.children(can_retake.then(|| {
							chrome::Quiet::builder()
								.label(l10n.capture_review_retake())
								.on_press(move || {
									if phase.get().can_review() {
										discard(captured);
										unsent.set(None);
										active_window.set(None);
										phase.set(Phase::Ready);
									}
								})
								.seed(805)
								.build()
						}))
				}))
				.with(
					(phase.get() == Phase::Ready)
						.then(|| chrome::Muted(l10n.capture_review_privacy())),
				)
				.with(phase.get().can_start().then(|| {
					chrome::Primary::builder()
						.label(start_label)
						.disabled(begin.is_pending())
						.on_press(move || {
							if !phase.try_get().is_some_and(|p| p.can_start()) || begin.is_pending()
							{
								return;
							}
							// A movement that was never sent leaves its window open, so
							// trying again doesn't use up another one.
							if let Some(window) = active_window.try_get().flatten()
								&& matches!(phase.try_get(), Some(Phase::Missed(_)))
								&& opened_ms
									.try_get()
									.is_some_and(|at| now_ms().saturating_sub(at) < REUSE_WINDOW_MS)
							{
								Executor::spawn_local(measure_movement(
									window,
									retry_navigation.clone(),
								));
								return;
							}
							phase.set(Phase::Working);
							// A retry opens a new window, including after a failed scan.
							discard(captured);
							unsent.set(None);
							active_window.set(None);
							qr_code.set(String::new());
							begin.mutate(BeginCapture {
								attempt_id: attempt_id.clone(),
								requirement_id: requirement_id.clone(),
							});
						})
						.seed(809)
						.build()
				})),
		)
		.build();
	match recording_bar {
		Some(bar) => while_recording(beside, page, bar),
		None => page,
	}
}

/// While a video records, the phone lays the camera's picture over the app: at
/// the top right, 42% of the width and 38% of the height inside the safe area
/// (`CameraViewfinder.kt` and `CameraPreview.swift`). So `beside` stays to its
/// left, and the `page` scrolls below it. The margin at the bottom is as wide
/// as the picture's gap at the top. A sound has no picture. The `bar` stays
/// below the page, in reach also on a small phone or one held sideways.
fn while_recording(beside: Option<Element>, page: Element, bar: Element) -> Element {
	View()
		.class(theme::PANE)
		.children(beside.map(|beside| {
			View()
				.class(format!("{} shrink-0 min-h-[38%] pt-3 mb-3", theme::COLUMN))
				.child(View().class("w-1/2").child(beside))
		}))
		.child(page.test_id("capture-below-picture"))
		.child(bar)
}

/// The word to say and Stop, side by side where there is room. The word only
/// counts while the phone records, so it never scrolls out of sight then. It
/// gets most of the row, because Stop can take two lines and a word can't.
#[component]
fn RecordingBar(word: Option<String>, stop: Element) -> Element {
	let l10n = use_l10n();
	View()
		.test_id("capture-bar")
		.class(format!(
			"{} shrink-0 flex-row flex-wrap items-center gap-2 py-3",
			theme::COLUMN
		))
		.children(word.map(|word| {
			View()
				.test_id("capture-word")
				.class(format!(
					"grow shrink basis-80 min-w-0 items-center rounded-3xl px-3 py-2 {}",
					verily_ink::tone_class("bg", Role::Review.wash())
				))
				.child(Text(l10n.capture_challenge_say(&word)).class(format!(
					"{} text-center {}",
					theme::HEADLINE,
					theme::ink()
				)))
		}))
		.child(View().class("grow shrink basis-44 min-w-0").child(stop))
}

/// Says that the phone is recording, and for how long. The camera's picture
/// takes the place of the drawn viewfinder while `filming`.
#[component]
fn LivePanel(
	filming: bool,
	clock: Clock,
	limits: Option<RecordingLimits>,
	sound_level: RwSignal<u8>,
) -> Element {
	let l10n = use_l10n();
	let chalk = verily_ink::tone_class("text", verily_ink::CHALK);
	View()
		.test_id("capture-live")
		.class(format!(
			"items-center rounded-xl {}",
			verily_ink::tone_class("bg", verily_ink::NIGHT)
		))
		.child(
			View()
				.class(if filming {
					"w-full px-3 py-4"
				} else {
					"relative w-64 min-h-32 justify-center px-8 py-6"
				})
				.children((!filming).then(|| sketches::viewfinder(256.0, 128.0, 71)))
				.child(
					Text(l10n.capture_live())
						.class(format!("text-center {} {chalk}", theme::HEADLINE,)),
				)
				.children(limits.map(|limits| {
					let limit = recording::clock_label(limits.max_seconds);
					Element::text_from(move || {
						l10n.capture_elapsed(&recording::clock_label(clock.seconds.get()), &limit)
					})
					.class(format!(
						"text-center font-[var(--mono)] {} {chalk}",
						theme::LABEL,
					))
				}))
				.children((!filming).then(|| SoundMeter(sound_level))),
		)
}

/// What to do for one more repetition.
fn perform_cue(kind: ActionMovementKind) -> &'static str {
	use ActionMovementKind::*;
	let l10n = use_l10n();
	match kind {
		Squats => l10n.movement_cue_squats(),
		PressUps => l10n.movement_cue_press_ups(),
		SitUps => l10n.movement_cue_sit_ups(),
		Lunges => l10n.movement_cue_lunges(),
		StarJumps => l10n.movement_cue_star_jumps(),
		Burpees => l10n.movement_cue_burpees(),
		HighKnees => l10n.movement_cue_high_knees(),
		LateralRaises => l10n.movement_cue_lateral_raises(),
		BicepsCurls => l10n.movement_cue_biceps_curls(),
		SideBends => l10n.movement_cue_side_bends(),
		FootballKickUps => l10n.movement_cue_football_kick_ups(),
		TableTennisBounces => l10n.movement_cue_table_tennis_bounces(),
	}
}

fn coaching_panel(target: Target, counter: Counter) -> Element {
	let l10n = use_l10n();
	let n = i64::from(target.repetitions);
	let mut count_label = None;
	let mut best_label = None;
	let mut reached = false;
	let cue = match counter {
		Counter::Loading => l10n.movement_capture_coach_loading(),
		Counter::Unavailable => l10n.movement_capture_coach_unavailable(),
		Counter::Counting { count, best, cue } => {
			count_label = Some(l10n.movement_capture_count_semantics(i64::from(count), n));
			if is_ball_skill(target.kind) {
				best_label = Some(l10n.movement_capture_best(i64::from(best)));
			}
			reached = counter.reached(target);
			match cue {
				_ if reached => l10n.movement_capture_target_reached(),
				MovementCue::StepIntoFrame => l10n.movement_cue_step_into_frame(),
				MovementCue::GetIntoPosition => l10n.movement_cue_get_into_position(),
				MovementCue::Perform => perform_cue(target.kind),
				MovementCue::ReturnToStart => l10n.movement_cue_return_to_start(),
				MovementCue::Crouch => l10n.movement_cue_crouch(),
				MovementCue::Plank => l10n.movement_cue_plank(),
				MovementCue::FeetForward => l10n.movement_cue_feet_forward(),
				MovementCue::Jump => l10n.movement_cue_jump(),
				MovementCue::Land => l10n.movement_cue_land(),
				MovementCue::ShowBall => l10n.movement_cue_show_ball(),
				MovementCue::Dropped => l10n.movement_cue_dropped(),
			}
		}
	};
	// Until a repetition can count, where the phone stands is what helps.
	let placement = matches!(
		counter,
		Counter::Loading
			| Counter::Counting {
				cue: MovementCue::StepIntoFrame | MovementCue::GetIntoPosition,
				..
			}
	)
	.then(|| step::placement(target.kind))
	.filter(|_| !reached);
	let (paper, ink) = if reached {
		(verily_ink::CHALK, verily_ink::CHALK_INK)
	} else {
		(verily_ink::DUSK, verily_ink::CHALK)
	};
	let text = verily_ink::tone_class("text", ink);
	let label = format!("{} {text}", theme::LABEL);
	View()
		.test_id("movement-coach")
		.class(format!(
			"w-full min-w-0 flex flex-col gap-1 p-3 rounded-xl {}",
			verily_ink::tone_class("bg", paper)
		))
		.child(Text(step::goal(target)).class(label.clone()))
		.children(count_label.map(|count| Text(count).class(format!("{} {text}", theme::TITLE))))
		.children(best_label.map(|best| Text(best).class(label.clone())))
		.child(Text(cue).class(label.clone()))
		.children(placement.map(|line| Text(line).class(label)))
}

/// A successful request can still leave proof outstanding or with a reviewer.
#[component]
fn ResultCard(route: Capture, outcome: AttemptOutcome) -> Element {
	let l10n = use_l10n();
	let status = outcome.status;
	let why = attempt::why(status, outcome.reason, outcome.no_reward, &l10n);
	let emailed = emails::later_result(matches!(
		status,
		AttemptStatus::Verifying | AttemptStatus::PendingReview
	));
	let (title, body) = match status {
		AttemptStatus::Verified => (l10n.action_verified_title(), l10n.action_verified_body()),
		AttemptStatus::PendingReview => {
			return chrome::RoleCard(
				Role::Review,
				807,
				Fragment::new()
					.with(chrome::Title(l10n.attempt_status_pending_review()))
					.with(chrome::Body(
						why.unwrap_or(l10n.action_proof_with_reviewer()),
					))
					.with(emailed.map(chrome::Body)),
			);
		}
		AttemptStatus::CollectingEvidence => (
			l10n.attempt_status_collecting_evidence(),
			l10n.proof_reason_missing(),
		),
		AttemptStatus::Verifying => (l10n.attempt_status_verifying(), l10n.action_checking_body()),
		AttemptStatus::Rejected => (
			l10n.attempt_status_rejected(),
			why.unwrap_or(l10n.action_rejected_body()),
		),
		AttemptStatus::CapacityReached => (
			l10n.attempt_status_capacity_reached(),
			l10n.action_capacity_body(),
		),
	};
	// What it won, or why it won nothing.
	let payout = (status == AttemptStatus::Verified).then(|| {
		let won = attempt::won(&route.attempt);
		match (won, why) {
			(Some(won), _) => attempt::payout(&won, 811),
			(None, why) => Fragment::new().with(why.map(chrome::Body)),
		}
	});
	chrome::Card(
		807,
		Fragment::new()
			.with((status == AttemptStatus::Verified).then(|| {
				View()
					.test_id("verified-stamp")
					.class("items-center -rotate-[8deg]")
					.child(sketches::slammed_stamp(132.0, 41, 0, false))
			}))
			.with(chrome::Title(title))
			.with(chrome::Body(body))
			.with(emailed.map(chrome::Body))
			.with(payout),
	)
}

/// The word to say, if the proof asks for one. A refusal is an answer, so
/// asking again would only delay what it means for the page.
fn spoken_word() -> QueryScope<Args<IssueSpokenChallenge>, Option<SpokenWord>, FnError> {
	query_scope::<IssueSpokenChallenge>().with_retry(Retry::decide(|failures, error: &FnError| {
		failures < 3 && !matches!(error, FnError::Invalid(_))
	}))
}

/// Whether the attempt takes no more proof, because all of it was sent.
fn is_closed(error: &FnError) -> bool {
	error.message() == "attemptClosed"
}

/// The outcome of an attempt that was already closed when its capture screen
/// opened, for example from an old link. The list of attempts knows more.
fn sent_before() -> AttemptOutcome {
	AttemptOutcome {
		status: AttemptStatus::Verifying,
		next_requirement_id: None,
		reason: None,
		no_reward: None,
	}
}

/// Follows an automatic check to its answer, so that a person who waits on
/// this page sees it arrive.
fn latest_outcome(attempt_id: &str, outcome: AttemptOutcome) -> AttemptOutcome {
	if outcome.status != AttemptStatus::Verifying {
		return outcome;
	}
	let scope = query_scope::<ListMyAttempts>();
	let args = Args::new(ListMyAttempts {});
	// A list from before the last proof was sent still says that it is missing.
	let row_in = |rows: Vec<AttemptRow>| {
		rows.into_iter()
			.find(|row| row.id == attempt_id)
			.filter(|row| row.status != AttemptStatus::CollectingEvidence)
	};
	let known = use_query_client()
		.get_query_data(&scope, &args)
		.and_then(row_in);
	let mut options = visit_options(&scope, &args);
	if known.is_none_or(|row| row.status == AttemptStatus::Verifying) {
		options = options.with_refetch_interval(std::time::Duration::from_secs(3));
	}
	let attempts = use_query_with(scope, move || args.clone(), options);
	match attempts.data().and_then(row_in) {
		Some(row) => AttemptOutcome {
			status: row.status,
			reason: row.reason,
			no_reward: row.no_reward,
			..outcome
		},
		None => outcome,
	}
}

fn outcome_page(route: &Capture, navigation: &Navigation, outcome: AttemptOutcome) -> Element {
	let l10n = use_l10n();
	let current = Route::Capture(route.clone());
	let journey = Journey::current();
	let result = ResultCard(route.clone(), outcome.clone());
	let (label, next) = match (
		outcome.status,
		outcome.next_requirement_id,
		journey.request(&current),
	) {
		// An App's request says what the App will hear, and what comes next.
		(_, _, Some(request)) => (l10n.do_nearby_continue(), Route::VerifyRequest(request)),
		(AttemptStatus::CollectingEvidence, Some(requirement), None)
			if !requirement.trim().is_empty() && requirement != route.requirement =>
		{
			(
				l10n.do_nearby_continue(),
				Route::Capture(Capture {
					attempt: route.attempt.clone(),
					requirement,
				}),
			)
		}
		(AttemptStatus::CollectingEvidence | AttemptStatus::CapacityReached, _, None) => {
			(l10n.navigation_find_actions(), Route::Do)
		}
		_ => (l10n.me_attempts_title(), Route::Me),
	};
	let navigation = navigation.clone();
	chrome::Page::builder()
		.children(
			Fragment::new().with(result).with(
				chrome::Primary::builder()
					.label(label)
					.on_press(move || {
						if navigation.current() == current {
							navigation.replace(next.clone());
						}
					})
					.seed(819)
					.build(),
			),
		)
		.build()
}

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::native::{ApproxTextMeasurer, HeadlessBackend, TextMeasurer, TextStyle};
	use leptoskit::reactive::{Owner, provide_context};
	use leptoskit::yoga::{AvailableSpace, Size};
	use leptoskit_testing::{Finder, WidgetTester};
	use std::sync::atomic::Ordering;
	use std::sync::{Arc, Mutex};

	use crate::editor::server_answers;
	use crate::emails::tests::assert_tells_who_waits;
	use crate::handoff::Device;
	use crate::handoff::Phone;
	use crate::model::NoReward;
	use crate::model::PayoutRow;
	use crate::model::PayoutStatus;
	use crate::model::ProofNeed;
	use crate::model::ProofReason;
	use crate::ops::GetProofStep;
	use crate::ops::ListMyPayouts;
	use crate::partner_test::{Visit, tester, unreachable};

	fn seed_phone_proof(client: &QueryClient, route: &Capture) {
		client.set_query_data(
			&query_scope::<crate::ops::AppProofStatus>(),
			crate::ops::AppProofStatus {
				attempt_id: route.attempt.clone(),
				requirement_id: route.requirement.clone(),
			}
			.into(),
			None,
		);
	}

	fn photo_window() -> CaptureWindow {
		CaptureWindow {
			recording: None,
			stored: None,
			attempt_id: "attempt".into(),
			requirement_id: "photo".into(),
			challenge: "challenge".into(),
			spoken_word: None,
			kind: ProofKind::Photo,
			motion: None,
			motion_duration_ms: None,
			motion_rule: None,
			movement_kind: None,
			target_repetitions: None,
		}
	}

	#[test]
	fn an_unsigned_capture_cannot_finish_and_keeps_its_window() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let window = photo_window();
			let phase = RwSignal::new(Phase::Working);
			let active_window = RwSignal::new(Some(window.clone()));
			let finished = |window: &CaptureWindow, binding| {
				binding_finished(phase, active_window, window.clone(), binding, |_| {
					panic!("stale or unsigned capture")
				});
				assert_eq!(active_window.get().as_ref(), Some(&photo_window()));
			};
			let mut stale = window.clone();
			stale.challenge = "previous".into();
			for binding in [Ok(()), Err(SigningFault::Unreachable)] {
				finished(&stale, binding);
				assert_eq!(phase.get(), Phase::Working);
			}
			for fault in [
				SigningFault::Unreachable,
				SigningFault::Failed(HostFault::Rejected),
				SigningFault::Failed(HostFault::PluginMissing),
			] {
				phase.set(Phase::Working);
				finished(&window, Err(fault));
				assert_eq!(phase.get(), Phase::Unsent(fault));
			}
		});
	}

	fn stored_window(needs_signature: bool) -> CaptureWindow {
		CaptureWindow {
			stored: Some(StoredProof {
				digest_hex: "a".repeat(64),
				needs_signature,
			}),
			..photo_window()
		}
	}

	#[test]
	fn stored_proof_can_only_be_sent_again() {
		let window = stored_window(true);
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let (mut tester, _) = render_capture(
			&store,
			&client,
			Phase::Unsent(SigningFault::Unreachable),
			"photo",
			Some(window.clone()),
			None,
		);
		let phase = store.signal("capture.attempt.photo.phase", || Phase::Ready);
		let active_window = store.signal("capture.attempt.photo.window", || None::<CaptureWindow>);
		let mut send = |title: &str, label: &str, expected: SigningFault| {
			assert!(tester.find(&Finder::text(title)).is_ok());
			// The server never replaces stored proof, so nothing offers another.
			for other in ["Start", "Capture again", "Retake"] {
				let button = Finder::aria_role(AriaRole::Button, other);
				assert!(tester.find_all(&button).is_empty());
			}
			tester
				.tap(&Finder::aria_role(AriaRole::Button, label))
				.unwrap();
			assert_eq!(phase.get_untracked(), Phase::Working);
			crate::test_runtime::settle();
			tester.pump();
			assert_eq!(phase.get_untracked(), Phase::Unsent(expected));
			assert_eq!(active_window.get_untracked().as_ref(), Some(&window));
		};
		// Nothing answers for the account yet.
		send(
			"Your proof didn't send",
			"Send again",
			SigningFault::Unreachable,
		);
		// This time the phone is asked, and a test host cannot sign.
		client.set_query_data(
			&leptoskit::auth::client::session(),
			(),
			Some(crate::session_tests::signed_in(
				"00000000-0000-4000-8000-000000000001",
			)),
		);
		let missing = SigningFault::Failed(HostFault::PluginMissing);
		send("Your proof didn't send", "Send again", missing);
		send(
			"This phone couldn't vouch for the capture",
			"Try again",
			missing,
		);
		assert!(
			client
				.mutation_states(&mutation_scope::<BeginCapture>())
				.is_empty()
		);
	}

	#[test]
	fn proof_that_is_already_signed_only_has_to_be_finished() {
		let client = QueryClient::new();
		let (mut tester, _) = render_capture(
			&crate::state::Store::default(),
			&client,
			Phase::Unsent(SigningFault::Unreachable),
			"photo",
			Some(stored_window(false)),
			None,
		);
		// No session is known, so signing would have failed before this call.
		tester
			.tap(&Finder::aria_role(AriaRole::Button, "Send again"))
			.unwrap();
		crate::test_runtime::settle();
		let calls = client.mutation_states(&mutation_scope::<CompleteAttempt>());
		assert_eq!(calls.len(), 1);
		assert_eq!(calls[0].variables.as_ref().unwrap().attempt_id, "attempt");
	}

	fn finishes(window: CaptureWindow) -> bool {
		crate::test_runtime::install();
		let answer = Arc::new(Mutex::new(None));
		let told = Arc::clone(&answer);
		Executor::spawn_local(async move {
			let stored = window.stored.as_ref().unwrap();
			let can = can_finish(&window, stored).await;
			*told.lock().unwrap() = Some(can);
		});
		crate::test_runtime::settle();
		answer.lock().unwrap().unwrap()
	}

	#[test]
	fn a_phone_that_did_not_capture_the_proof_never_signs_it() {
		assert!(!finishes(stored_window(true)));
		assert!(finishes(stored_window(false)));
	}

	#[test]
	fn a_venue_code_is_noted_before_it_is_sent() {
		let (_, client) = press_twice(
			Phase::PluginMissing,
			Some(ProofKind::VenueCode),
			"Send proof",
		);
		let scope = mutation_scope::<SubmitQrProof>();
		assert!(client.mutation_states(&scope)[0].error.is_none());
		// No server answers, so the code may or may not have been stored. The
		// phone can still finish it, in the window it was typed for.
		crate::test_runtime::settle();
		assert!(client.mutation_states(&scope)[0].error.is_some());
		let mut window = stored_window(true);
		window.stored.as_mut().unwrap().digest_hex = verily_shared::sha256_hex(b"venue-code");
		assert!(finishes(window.clone()));
		window.challenge = "another window".into();
		assert!(!finishes(window));
	}

	// Keep the committed controls but dispose their render, as a synchronous
	// phase write does on the web. Deliver both presses before the next frame.
	fn press_twice(
		phase: Phase,
		kind: Option<ProofKind>,
		label: &str,
	) -> (WidgetTester, QueryClient) {
		crate::test_runtime::install();
		let shared = crate::Shared::new();
		let owner = Owner::new();
		let route = Capture {
			attempt: "attempt1".into(),
			requirement: "milestone2".into(),
		};
		let nav = Navigation::new(route.clone());
		let client = owner.with(|| {
			shared.provide();
			let client = use_query_client();
			seed_phone_proof(&client, &route);
			client.set_query_data(
				&query_scope::<IssueSpokenChallenge>(),
				IssueSpokenChallenge {
					attempt_id: "attempt1".into(),
					requirement_id: "milestone2".into(),
				}
				.into(),
				Some(SpokenWord {
					word: "pebble".into(),
				}),
			);
			let key = "capture.attempt1.milestone2";
			if phase.can_review() {
				remember(&format!("{key}.media"), || {
					Some(CapturedMediaInfo {
						capture_file_id: "cap-1".into(),
						sha256_hex: "a".repeat(64),
						byte_length: 200,
						mime_type: "video/mp4".into(),
						duration_ms: 1000,
					})
				});
			}
			remember(&format!("{key}.phase"), || phase);
			remember(&format!("{key}.window"), || {
				kind.map(|kind| CaptureWindow {
					recording: None,
					stored: None,
					attempt_id: "attempt1".into(),
					requirement_id: "milestone2".into(),
					challenge: "challenge".into(),
					spoken_word: None,
					kind,
					motion: None,
					motion_duration_ms: None,
					motion_rule: None,
					movement_kind: None,
					target_repetitions: None,
				})
			});
			remember(&format!("{key}.qr_code"), || "venue-code".to_owned());
			client
		});
		let render = owner.clone();
		let mut tester = WidgetTester::new(
			move || {
				render.cleanup();
				render.with(|| crate::route(&shared, &nav))
			},
			390.0,
			1200.0,
		)
		.unwrap();
		if kind.is_none() {
			assert!(tester.find(&Finder::text("Say “pebble”")).is_ok());
		}
		let button = Finder::aria_role(AriaRole::Button, label);
		let frame = tester.find(&button).unwrap().frame;
		let surface = tester.surface();
		let target = surface
			.hit_test(frame.x + frame.width / 2.0, frame.y + frame.height / 2.0)
			.unwrap();
		owner.cleanup();
		for _ in 0..2 {
			surface.dispatch_event(target, &leptoskit::native::NativeEvent::Press);
		}
		tester.pump();
		assert_eq!(client.mutating_count(), 1);
		assert!(tester.find_all(&button).is_empty());
		(tester, client)
	}

	#[test]
	fn start_survives_render_cleanup_and_opens_one_window() {
		let (tester, client) = press_twice(Phase::Ready, None, "Start recording");
		assert!(tester.tree().contains("Getting ready to capture"));
		let calls = client.mutation_states(&mutation_scope::<BeginCapture>());
		let input = calls[0].variables.as_ref().unwrap();
		assert_eq!(input.attempt_id, "attempt1");
		assert_eq!(input.requirement_id, "milestone2");
	}

	#[test]
	fn stop_survives_render_cleanup_and_missing_plugin_allows_retry() {
		let (mut tester, client) =
			press_twice(Phase::Recording, Some(ProofKind::Video), "Stop recording");
		crate::test_runtime::settle();
		tester.pump();
		assert_eq!(client.mutating_count(), 0);
		assert_ready_to_start(&tester, "Try again");
		tester
			.tap(&Finder::aria_role(AriaRole::Button, "Try again"))
			.unwrap();
		assert_eq!(
			client
				.mutation_states(&mutation_scope::<BeginCapture>())
				.len(),
			1
		);
	}

	#[test]
	fn a_check_that_did_not_count_closes_its_window_and_offers_another() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let retry = PlaceRetry::OutsideArea { checks_left: 4 };
			let window = RwSignal::new(Some(CaptureWindow {
				recording: None,
				attempt_id: "attempt1".into(),
				requirement_id: "milestone2".into(),
				challenge: "challenge".into(),
				stored: None,
				spoken_word: None,
				kind: ProofKind::Presence,
				motion: None,
				motion_duration_ms: None,
				motion_rule: None,
				movement_kind: None,
				target_repetitions: None,
			}));
			let phase = RwSignal::new(Phase::Working);
			check_again(phase, window, retry);
			assert_eq!(phase.get(), Phase::CheckAgain(retry));
			assert_eq!(window.get(), None);
			// A late answer doesn't disturb what the screen shows by then.
			phase.set(Phase::Ready);
			check_again(phase, window, retry);
			assert_eq!(phase.get(), Phase::Ready);
		});

		let outside = "Your phone puts you outside this action's area. Move closer to the pin, \
		               into the open if you can, then try again.";
		for (retry, reason, left) in [
			(
				PlaceRetry::OutsideArea { checks_left: 4 },
				outside,
				Some("You can check in 4 more times."),
			),
			(
				PlaceRetry::OutsideArea { checks_left: 1 },
				outside,
				Some("You can check in 1 more time."),
			),
			(
				PlaceRetry::NotPrecise,
				"Your location wasn't precise enough. Step outside or near a window and try again.",
				None,
			),
		] {
			let owner = Owner::new();
			let note = WidgetTester::new(
				move || {
					owner.with(|| {
						crate::l10n::L10n::new(&[]).provide();
						CheckAgainNote(retry)
					})
				},
				320.0,
				600.0,
			)
			.unwrap();
			assert!(note.find(&Finder::text(reason)).is_ok(), "{retry:?}");
			assert_eq!(note.tree().contains("more time"), left.is_some());
			assert!(left.is_none_or(|left| note.find(&Finder::text(left)).is_ok()));
		}

		let (_, client) = press_twice(
			Phase::CheckAgain(PlaceRetry::NotPrecise),
			Some(ProofKind::Presence),
			"Try again",
		);
		assert_eq!(
			client
				.mutation_states(&mutation_scope::<BeginCapture>())
				.len(),
			1
		);
	}

	#[test]
	fn media_and_venue_send_survive_render_cleanup_without_duplicate_submissions() {
		let (_, client) = press_twice(Phase::PreviewFailed, Some(ProofKind::Video), "Send proof");
		let uploads = client.mutation_states(&mutation_scope::<RequestMediaUpload>());
		let input = uploads[0].variables.as_ref().unwrap();
		assert_eq!(input.mime_type, "video/mp4");
		assert_eq!(input.byte_length, 200);

		let (tester, client) = press_twice(
			Phase::PluginMissing,
			Some(ProofKind::VenueCode),
			"Send proof",
		);
		let codes = client.mutation_states(&mutation_scope::<SubmitQrProof>());
		assert_eq!(codes[0].variables.as_ref().unwrap().code, "venue-code");
		assert!(
			tester
				.find_all(&Finder::aria_role(AriaRole::Button, "Try again"))
				.is_empty()
		);
	}

	#[test]
	fn preview_never_consumes_or_replaces_the_capture() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let media = CapturedMediaInfo {
				capture_file_id: "cap-1".into(),
				sha256_hex: "a".repeat(64),
				byte_length: 200,
				mime_type: "video/mp4".into(),
				duration_ms: 1000,
			};
			let captured = RwSignal::new(Some(media.clone()));
			let phase = RwSignal::new(Phase::Review);
			for (reply, expected) in [
				(Ok(true), Phase::Review),
				(Ok(false), Phase::Review),
				(Err(HostFault::Rejected), Phase::PreviewFailed),
				(Err(HostFault::PluginMissing), Phase::PreviewFailed),
			] {
				phase.set(Phase::Previewing);
				assert!(!phase.get().can_review());
				preview_finished(phase, captured, "cap-1", reply);
				assert_eq!(phase.get(), expected);
				assert!(phase.get().can_review());
				assert_eq!(captured.get().as_ref(), Some(&media));
			}
			phase.set(Phase::Previewing);
			preview_finished(phase, captured, "old-capture", Ok(true));
			assert_eq!(phase.get(), Phase::Previewing);
			phase.set(Phase::Working);
			preview_finished(phase, captured, "cap-1", Ok(true));
			assert_eq!(phase.get(), Phase::Working);
			discard(captured);
			assert_eq!(captured.get(), None);
			crate::test_runtime::settle();
		});
	}

	#[test]
	fn preview_in_progress_blocks_send_and_retake_but_failure_allows_a_retake() {
		let (tester, _) = screen(Phase::Previewing);
		for label in ["Send proof", "Retake", "Start"] {
			assert!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, label))
					.is_empty()
			);
		}
		let (mut tester, _) = screen(Phase::PreviewFailed);
		tester
			.tap(&Finder::aria_role(AriaRole::Button, "Retake"))
			.unwrap();
		tester.pump();
		assert_ready_to_start(&tester, "Start");
	}

	fn result(status: AttemptStatus, next: Option<&str>) -> (WidgetTester, Navigation) {
		screen(Phase::Finished(AttemptOutcome {
			status,
			next_requirement_id: next.map(str::to_owned),
			reason: None,
			no_reward: None,
		}))
	}

	fn screen(phase: Phase) -> (WidgetTester, Navigation) {
		capture_screen(phase, "photo", None, None)
	}

	fn capture_screen(
		phase: Phase,
		requirement: &str,
		window: Option<CaptureWindow>,
		preview: Option<&str>,
	) -> (WidgetTester, Navigation) {
		render_capture(
			&crate::state::Store::default(),
			&QueryClient::new(),
			phase,
			requirement,
			window,
			preview,
		)
	}

	fn render_capture(
		store: &crate::state::Store,
		client: &QueryClient,
		phase: Phase,
		requirement: &str,
		window: Option<CaptureWindow>,
		preview: Option<&str>,
	) -> (WidgetTester, Navigation) {
		crate::test_runtime::install();
		let owner = Owner::new();
		let (store, client) = (store.clone(), client.clone());
		if let Some(word) = preview {
			client.set_query_data(
				&query_scope::<IssueSpokenChallenge>(),
				IssueSpokenChallenge {
					attempt_id: "attempt".into(),
					requirement_id: requirement.into(),
				}
				.into(),
				Some(SpokenWord { word: word.into() }),
			);
		}
		let route = Capture {
			attempt: "attempt".into(),
			requirement: requirement.into(),
		};
		seed_phone_proof(&client, &route);
		if let Phase::Finished(AttemptOutcome {
			next_requirement_id: Some(next),
			..
		}) = &phase
		{
			seed_phone_proof(
				&client,
				&Capture {
					attempt: route.attempt.clone(),
					requirement: next.clone(),
				},
			);
		}
		let navigation = Navigation::new(route);
		let nav = navigation.clone();
		store.signal(&format!("capture.attempt.{requirement}.phase"), || phase);
		store.signal(&format!("capture.attempt.{requirement}.window"), || window);
		let tester = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					provide_context(store.clone());
					crate::l10n::L10n::new(&[]).provide();
					client.provide();
					nav.render()
				})
			},
			390.0,
			844.0,
		)
		.unwrap();
		(tester, navigation)
	}

	#[test]
	fn only_verified_proof_gets_the_stamp() {
		for (status, title) in [
			(AttemptStatus::Verifying, "Checking your proof"),
			(AttemptStatus::PendingReview, "With a reviewer"),
			(AttemptStatus::Verified, "Verified"),
			(AttemptStatus::Rejected, "Not accepted"),
			(AttemptStatus::CapacityReached, "This action is full"),
		] {
			// A stale continuation must never override the server's status.
			let (mut tester, navigation) = result(status, Some("location"));
			assert!(tester.find(&Finder::text(title)).is_ok());
			let verified = status == AttemptStatus::Verified;
			assert_eq!(
				tester.find_all(&Finder::test_id("verified-stamp")).len(),
				usize::from(verified)
			);
			assert_eq!(
				tester.find_all(&Finder::text("Verified")).len(),
				usize::from(verified)
			);
			assert!(tester.find_all(&Finder::text("Live")).is_empty());
			let (label, destination) = if status == AttemptStatus::CapacityReached {
				("Find actions", Route::Do)
			} else {
				("Your attempts", Route::Me)
			};
			tester
				.tap(&Finder::aria_role(AriaRole::Button, label))
				.unwrap();
			assert_eq!(navigation.current(), destination);
		}
	}

	/// The capture screen of an attempt that a server answers with `code` for.
	/// The person's own list says that a reviewer has it.
	fn refused(code: &'static str) -> WidgetTester {
		crate::test_runtime::set_clock(1_000);
		crate::test_runtime::install();
		// As in the app, so that opening the page doesn't ask the real server.
		let client = QueryClient::new()
			.with_defaults(leptoskit::query::QueryDefaults::new().with_retry_on_mount(false));
		client.set_query_data(
			&query_scope::<ListMyAttempts>(),
			ListMyAttempts {}.into(),
			vec![AttemptRow {
				id: "attempt".into(),
				action_title: "Clap".into(),
				status: AttemptStatus::PendingReview,
				appeal: crate::model::AppealStatus::Unavailable,
				appeal_until: None,
				appeal_proof_gone: false,
				appeal_answer: None,
				action_id: None,
				started_at: None,
				reason: None,
				no_reward: None,
				can_continue: false,
				waiting_for: None,
			}],
		);
		let answer = move |_: Args<IssueSpokenChallenge>| {
			std::future::ready(Err::<Option<SpokenWord>, _>(FnError::Invalid(code.into())))
		};
		let server = QueryScope::new(answer)
			.with_name(spoken_word().name())
			.with_options(spoken_word().options().clone());
		let asked = client.clone();
		Executor::spawn_local(async move {
			let read = IssueSpokenChallenge {
				attempt_id: "attempt".into(),
				requirement_id: "photo".into(),
			};
			asked.prefetch_query(&server, read.into()).await;
		});
		crate::test_runtime::settle();
		let store = crate::state::Store::default();
		let (mut ui, _) = render_capture(&store, &client, Phase::Ready, "photo", None, None);
		crate::test_runtime::settle();
		ui.pump();
		ui
	}

	#[test]
	fn proof_that_was_already_sent_shows_where_it_stands() {
		let start = Finder::aria_role(AriaRole::Button, "Start");
		let ui = refused("attemptClosed");
		assert!(
			ui.find(&Finder::text("With a reviewer")).is_ok(),
			"{}",
			ui.tree()
		);
		assert!(ui.find_all(&start).is_empty());
		// Any other refusal says nothing about the attempt.
		let ui = refused("actionUnavailable");
		assert!(ui.find(&start).is_ok(), "{}", ui.tree());
	}

	fn attempt(status: AttemptStatus) -> AttemptRow {
		AttemptRow {
			id: "attempt".into(),
			action_title: "Clap".into(),
			status,
			appeal: crate::model::AppealStatus::Unavailable,
			appeal_until: None,
			appeal_proof_gone: false,
			appeal_answer: None,
			action_id: None,
			started_at: None,
			reason: None,
			no_reward: None,
			can_continue: status == AttemptStatus::CollectingEvidence,
			waiting_for: None,
		}
	}

	#[test]
	fn a_page_left_open_shows_the_answer_of_the_check() {
		let owner = Owner::new();
		for (known, expected) in [
			// This list is older than the proof that was just sent.
			(AttemptStatus::CollectingEvidence, AttemptStatus::Verifying),
			(AttemptStatus::Verifying, AttemptStatus::Verifying),
			(AttemptStatus::Verified, AttemptStatus::Verified),
			(AttemptStatus::Rejected, AttemptStatus::Rejected),
			(AttemptStatus::PendingReview, AttemptStatus::PendingReview),
		] {
			crate::test_runtime::install();
			owner.with(|| {
				let client = QueryClient::new();
				client.set_query_data(
					&query_scope::<ListMyAttempts>(),
					ListMyAttempts {}.into(),
					vec![attempt(known)],
				);
				client.provide();
				let shown = latest_outcome(
					"attempt",
					AttemptOutcome {
						status: AttemptStatus::Verifying,
						next_requirement_id: None,
						reason: None,
						no_reward: None,
					},
				);
				assert_eq!(shown.status, expected, "{known:?}");
				let decided = AttemptOutcome {
					status: AttemptStatus::CapacityReached,
					next_requirement_id: None,
					reason: None,
					no_reward: None,
				};
				assert_eq!(latest_outcome("attempt", decided.clone()), decided);
			});
			owner.cleanup();
		}
	}

	/// A refused appeal calls the attempts out of date, and then the connection
	/// is gone. A check that isn't done yet is asked about every three seconds.
	#[test]
	fn an_answer_that_cannot_be_read_again_is_asked_for_in_its_own_time() {
		for (known, expected) in [(AttemptStatus::Verified, 4), (AttemptStatus::Verifying, 12)] {
			crate::test_runtime::set_clock(1_800_000_000_000);
			let (server, asked) = unreachable::<ListMyAttempts>();
			let client = QueryClient::new();
			client.set_query_data(&server, ListMyAttempts {}.into(), vec![attempt(known)]);
			let shown = client.clone();
			let mut ui = tester(move || {
				shown.provide();
				Text(format!(
					"{:?}",
					latest_outcome("attempt", sent_before()).status
				))
			});
			drop(client.invalidate_scope(&server));
			for _ in 0..5 {
				crate::test_runtime::advance(std::time::Duration::from_secs(5));
				ui.pump();
			}
			assert_eq!(asked.load(Ordering::SeqCst), expected, "{known:?}");
			assert!(ui.find(&Finder::text(format!("{known:?}"))).is_ok());
		}
	}

	#[test]
	fn continuing_opens_the_next_capture_on_the_same_attempt() {
		let (mut tester, navigation) = result(AttemptStatus::CollectingEvidence, Some("location"));
		assert!(tester.find(&Finder::text("In progress")).is_ok());
		assert!(
			tester
				.find_all(&Finder::test_id("verified-stamp"))
				.is_empty()
		);
		assert!(tester.find_all(&Finder::text("Verified")).is_empty());
		tester
			.tap(&Finder::aria_role(AriaRole::Button, "Continue"))
			.unwrap();
		assert_eq!(
			navigation.current(),
			Route::Capture(Capture {
				attempt: "attempt".into(),
				requirement: "location".into(),
			})
		);
		tester.pump();
		assert!(tester.find(&Finder::text("Your proof")).is_ok());
		assert!(
			tester
				.find_all(&Finder::text("When you record, say this word clearly"))
				.is_empty()
		);
		assert_ready_to_start(&tester, "Start");
	}

	#[test]
	fn after_a_check_in_from_outside_the_request_says_so_before_the_proof() {
		crate::test_runtime::install();
		let step = |requirement: &str| {
			Route::Capture(Capture {
				attempt: "attempt-1".into(),
				requirement: requirement.into(),
			})
		};
		let request = crate::VerifyRequest {
			request: "request-7".into(),
		};
		let shared = crate::Shared::new();
		let client = {
			let cache = shared.cache.lock().unwrap();
			cache.state.signal("capture.attempt-1.place-1.phase", || {
				Phase::Finished(AttemptOutcome {
					status: AttemptStatus::CollectingEvidence,
					next_requirement_id: Some("proof-1".into()),
					reason: None,
					no_reward: None,
				})
			});
			cache.state.signal("request.journey", || {
				Some((step("place-1"), request.clone()))
			});
			cache.query.clone()
		};
		let navigation = Navigation::new(step("place-1"));
		let router = navigation.clone();
		let owner = Owner::new();
		let state = owner.with(leptoskit::remember::ScreenState::new);
		let mut ui = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					state.provide();
					state.build(|| crate::route(&shared, &router))
				})
			},
			390.0,
			1000.0,
		)
		.unwrap();
		ui.tap(&Finder::aria_role(AriaRole::Button, "Continue"))
			.unwrap();
		assert_eq!(navigation.current(), Route::VerifyRequest(request.clone()));
		ui.pump();
		let answer = serde_json::json!({
			"id": request.request, "app_name": "Hiker", "kind": "photo",
			"instructions": null, "checks_content": true, "checks_place": true,
			"spoken_word": false, "shares_media": false, "state": "accepted",
			"capture": {
				"attempt_id": "attempt-1", "place": null, "outside_place": true,
				"proof": "proof-1",
			},
			"expires_at_unix": 4_070_908_800_i64,
		});
		client.set_query_data(
			&request::requests(),
			request.request,
			serde_json::from_value(answer).unwrap(),
		);
		ui.pump();
		let told = "Verily couldn't confirm you're inside their place. Hiker will see that.";
		assert!(ui.find(&Finder::text(told)).is_ok(), "{}", ui.tree());
		ui.tap(&Finder::aria_role(AriaRole::Button, "Open the camera"))
			.unwrap();
		assert_eq!(navigation.current(), step("proof-1"));
	}

	fn assert_ready_to_start(tester: &WidgetTester, label: &str) {
		assert!(
			tester
				.find(&Finder::aria_role(AriaRole::Button, label))
				.is_ok()
		);
		for label in ["Start recording", "Stop recording"] {
			assert!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, label))
					.is_empty()
			);
		}
		assert!(tester.find_all(&Finder::text("Live")).is_empty());
	}

	#[test]
	fn only_a_started_recording_is_live() {
		for phase in [
			Phase::Ready,
			Phase::Interrupted,
			Phase::Failed,
			Phase::PluginMissing,
		] {
			let told = phase == Phase::Interrupted;
			let label = if phase == Phase::Ready {
				"Start"
			} else {
				"Try again"
			};
			let (tester, _) = screen(phase);
			assert_ready_to_start(&tester, label);
			let why = crate::l10n::L10n::new(&[]).capture_interrupted();
			assert_eq!(tester.find_all(&Finder::text(why)).len(), usize::from(told));
		}
		for phase in [Phase::Working, Phase::Recording, Phase::Review] {
			let recording = phase == Phase::Recording;
			let (tester, _) = screen(phase);
			assert_eq!(
				tester.find_all(&Finder::text("Live")).len(),
				usize::from(recording)
			);
			assert_eq!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, "Stop recording"))
					.len(),
				usize::from(recording)
			);
			for label in ["Start", "Start recording"] {
				assert!(
					tester
						.find_all(&Finder::aria_role(AriaRole::Button, label))
						.is_empty()
				);
			}
			assert!(
				tester
					.find_all(&Finder::test_id("verified-stamp"))
					.is_empty()
			);
		}
	}

	#[test]
	fn access_that_is_off_is_named_and_leads_to_the_settings() {
		let l10n = crate::l10n::L10n::new(&[]);
		for (phase, title, settings) in [
			(
				Phase::AccessOff(Access::Camera),
				l10n.capture_camera_permission_title(),
				true,
			),
			(
				Phase::AccessOff(Access::Microphone),
				l10n.capture_microphone_permission_title(),
				true,
			),
			(
				Phase::NoLocation(LocationFault::Denied),
				l10n.location_denied(),
				true,
			),
			(
				Phase::NoLocation(LocationFault::Approximate),
				l10n.location_approximate(),
				true,
			),
			// Nothing in the settings helps with these.
			(
				Phase::NoLocation(LocationFault::NotFound),
				l10n.location_not_found(),
				false,
			),
			(Phase::Failed, l10n.capture_problem_title(), false),
		] {
			let access = matches!(phase, Phase::AccessOff(_));
			let (tester, _) = screen(phase);
			assert!(tester.find(&Finder::text(title)).is_ok(), "{title}");
			assert_eq!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, "Open settings"))
					.len(),
				usize::from(settings),
				"{title}"
			);
			// The person is told what is wrong, not that something is.
			let vague = tester.find_all(&Finder::text(l10n.capture_problem_title()));
			assert_eq!(vague.is_empty(), access, "{title}");
			assert_ready_to_start(&tester, "Try again");
		}
	}

	#[test]
	fn a_refused_sensor_is_not_a_failed_capture() {
		for (fault, phase) in [
			(HostFault::PluginMissing, Phase::PluginMissing),
			(
				HostFault::AccessOff(Access::Microphone),
				Phase::AccessOff(Access::Microphone),
			),
			(HostFault::Rejected, Phase::Failed),
		] {
			assert_eq!(Phase::from(fault), phase);
		}
	}

	#[test]
	fn a_movement_counts_down_and_nothing_can_start_meanwhile() {
		let l10n = crate::l10n::L10n::new(&[]);
		let (tester, _) = screen(Phase::Moving);
		for text in [
			l10n.capture_motion_countdown(3).as_str(),
			l10n.capture_motion_countdown_body(),
			l10n.capture_motion_privacy(),
		] {
			assert!(tester.find(&Finder::text(text)).is_ok(), "{text}");
		}
		for label in ["Start", "Try again"] {
			assert!(
				tester
					.find_all(&Finder::aria_role(AriaRole::Button, label))
					.is_empty()
			);
		}
	}

	#[test]
	fn a_counted_exercise_leaves_time_to_step_back() {
		let l10n = crate::l10n::L10n::new(&[]);
		let (tester, _) = screen(Phase::SteppingBack);
		for text in [
			l10n.capture_motion_countdown(3).as_str(),
			l10n.movement_capture_step_back(),
		] {
			assert!(tester.find(&Finder::text(text)).is_ok(), "{text}");
		}
		// Only a phone movement is measured without the camera.
		assert!(
			tester
				.find_all(&Finder::text(l10n.capture_motion_privacy()))
				.is_empty()
		);
	}

	#[test]
	fn a_missed_movement_is_measured_again_in_its_open_window() {
		use std::time::Duration;
		const OPENED_MS: i64 = 1_000_000;
		let mut window = stored_window(false);
		window.stored = None;
		window.kind = ProofKind::Movement;
		window.requirement_id = "spin".into();
		for (minutes, reused) in [(24, true), (25, false)] {
			crate::test_runtime::set_clock(OPENED_MS + minutes * 60_000);
			let store = crate::state::Store::default();
			let client = QueryClient::new();
			let phase = Phase::Missed(Miss::Interrupted);
			let window = Some(window.clone());
			let (mut tester, _) = render_capture(&store, &client, phase, "spin", window, None);
			let phase = store.signal("capture.attempt.spin.phase", || Phase::Ready);
			store
				.signal("capture.attempt.spin.opened", || 0_u64)
				.set(OPENED_MS.unsigned_abs());
			tester
				.tap(&Finder::aria_role(AriaRole::Button, "Try again"))
				.unwrap();
			assert_eq!(
				phase.get_untracked() == Phase::Moving,
				reused,
				"a second tap must not start another countdown"
			);
			crate::test_runtime::advance(Duration::ZERO);
			let opened = client.mutation_states(&mutation_scope::<BeginCapture>());
			assert_eq!(opened.is_empty(), reused, "after {minutes} minutes");
			assert_eq!(phase.get_untracked() == Phase::Moving, reused);
			if reused {
				// A test host has no sensors, and says so after the countdown.
				crate::test_runtime::advance(Duration::from_secs(3));
				assert_eq!(phase.get_untracked(), Phase::Missed(Miss::NoSensors));
			}
		}
	}

	#[test]
	fn a_movement_that_cannot_count_says_what_to_do_differently() {
		let l10n = crate::l10n::L10n::new(&[]);
		for (miss, title, body) in [
			(
				Miss::NotMatched("motion_not_steady"),
				l10n.capture_motion_not_matched(),
				l10n.capture_motion_failure_stillness(),
			),
			(
				Miss::NotMatched("motion_shake_count_not_met"),
				l10n.capture_motion_not_matched(),
				l10n.capture_motion_failure_count(),
			),
			(
				Miss::NotMatched("a reason this app doesn't know"),
				l10n.capture_motion_not_matched(),
				l10n.capture_motion_failure_generic(),
			),
			(
				Miss::Interrupted,
				l10n.capture_motion_interrupted(),
				l10n.capture_motion_interrupted_body(),
			),
			(
				Miss::NoSensors,
				l10n.capture_motion_no_sensor(),
				l10n.capture_motion_no_sensor_body(),
			),
		] {
			let (tester, _) = screen(Phase::Missed(miss));
			assert!(tester.find(&Finder::text(title)).is_ok(), "{title}");
			assert!(tester.find(&Finder::text(body)).is_ok(), "{body}");
			assert_ready_to_start(&tester, "Try again");
		}
	}

	#[test]
	fn phone_motion_shows_the_hold_target_without_the_sensor_margin() {
		let window = CaptureWindow {
			recording: None,
			stored: None,
			movement_kind: None,
			target_repetitions: None,
			attempt_id: "attempt".into(),
			requirement_id: "movement".into(),
			challenge: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into(),
			spoken_word: None,
			kind: ProofKind::Movement,
			motion: Some(crate::model::PhoneMotion::Stillness { seconds: 20 }),
			motion_duration_ms: Some(20_500),
			motion_rule: None,
		};
		let (tester, _) = capture_screen(Phase::Working, "movement", Some(window), None);
		assert!(
			tester
				.find(&Finder::text("Hold the phone steady for 20 seconds"))
				.is_ok()
		);
	}

	#[test]
	fn coaching_is_only_visible_while_recording_the_movement_video() {
		let window = CaptureWindow {
			recording: None,
			stored: None,
			attempt_id: "attempt".into(),
			requirement_id: "video".into(),
			challenge: "challenge".into(),
			spoken_word: Some("anchor".into()),
			kind: ProofKind::Video,
			motion: None,
			motion_duration_ms: None,
			motion_rule: None,
			movement_kind: Some("footballKickUps".into()),
			target_repetitions: Some(7),
		};
		for phase in [Phase::Ready, Phase::Working, Phase::Failed, Phase::Review] {
			let (tester, _) = capture_screen(phase, "video", Some(window.clone()), None);
			assert!(
				tester
					.find_all(&Finder::test_id("movement-coach"))
					.is_empty()
			);
		}
		let (tester, _) = capture_screen(Phase::Recording, "video", Some(window), None);
		for text in [
			"7 kick-ups",
			"Getting your live counter ready…",
			"Say “anchor”",
		] {
			assert!(
				tester.find(&Finder::text(text)).is_ok(),
				"{}",
				tester.tree()
			);
		}
		assert!(
			tester
				.find(&Finder::aria_role(AriaRole::Button, "Stop recording"))
				.is_ok()
		);
	}

	/// Verily's page said what to do, but the person may have come from an
	/// App, or put the phone down in between.
	#[test]
	fn the_step_is_said_before_capturing_and_goes_once_it_starts() {
		const A_WORD: &str = "Verily gives you a word to say while you record";
		crate::test_runtime::install();
		let step = |phase: Phase, movement: Option<&str>, word: Option<&str>| {
			let client = QueryClient::new();
			client.set_query_data(
				&query_scope::<GetProofStep>(),
				GetProofStep {
					attempt_id: "attempt".into(),
					requirement_id: "video".into(),
				}
				.into(),
				ProofNeed {
					id: "video".into(),
					kind: ProofKind::Video,
					title: "Down by the river".into(),
					live: true,
					instructions: Some("Wear a hat.\n\nFace the bridge.".into()),
					sent: false,
					movement_kind: movement.map(ToOwned::to_owned),
					target_repetitions: movement.map(|_| 10),
					motion: None,
					quick_check: None,
					recording: Some(RecordingLimits {
						min_seconds: 20,
						max_seconds: 60,
					}),
					spoken_word: true,
				},
			);
			let store = crate::state::Store::default();
			render_capture(&store, &client, phase, "video", None, word).0
		};
		let always = [
			"Down by the river",
			"Wear a hat.",
			"Face the bridge.",
			"Record 20 to 60 seconds",
			A_WORD,
		];
		let counted = [
			"10 squats",
			"Side view · keep your hips, knees and ankles in frame",
		];
		for phase in [Phase::Ready, Phase::Failed] {
			let ui = step(phase.clone(), Some("squats"), None);
			for text in always.iter().chain(&counted) {
				assert!(ui.find(&Finder::text(*text)).is_ok(), "{}", ui.tree());
			}
			// One that this build doesn't know is still a video to record.
			let ui = step(phase, Some("cartwheels"), None);
			for text in always {
				assert!(ui.find(&Finder::text(text)).is_ok(), "{}", ui.tree());
			}
			assert!(!ui.tree().contains("Side view"));
		}
		// The word itself says it better, where it's shown.
		for (phase, shown) in [(Phase::Ready, true), (Phase::Failed, false)] {
			let ui = step(phase, None, Some("anchor"));
			assert_eq!(ui.tree().contains("Say “anchor”"), shown, "{}", ui.tree());
			assert_eq!(ui.tree().contains(A_WORD), !shown, "{}", ui.tree());
		}
		let ui = step(Phase::Working, Some("squats"), None);
		assert!(ui.find_all(&Finder::test_id("proof-step")).is_empty());
		// Without an answer, Start is still there.
		let (ui, _) = capture_screen(Phase::Ready, "video", None, None);
		assert!(ui.find_all(&Finder::test_id("proof-step")).is_empty());
		assert!(
			ui.find(&Finder::aria_role(AriaRole::Button, "Start"))
				.is_ok()
		);
	}

	#[test]
	fn the_person_picks_the_camera_before_a_photo_or_video() {
		use host::Camera;
		crate::test_runtime::install();
		for (kind, movement, usual) in [
			(ProofKind::Photo, None, Some("Back camera")),
			(ProofKind::Video, None, Some("Back camera")),
			(ProofKind::Video, Some("squats"), Some("Front camera")),
			(ProofKind::Audio, None, None),
			(ProofKind::Movement, None, None),
		] {
			let client = QueryClient::new();
			client.set_query_data(
				&query_scope::<GetProofStep>(),
				GetProofStep {
					attempt_id: "attempt".into(),
					requirement_id: "step".into(),
				}
				.into(),
				ProofNeed {
					id: "step".into(),
					kind,
					title: "Down by the river".into(),
					live: true,
					instructions: None,
					sent: false,
					movement_kind: movement.map(ToOwned::to_owned),
					target_repetitions: movement.map(|_| 10),
					motion: None,
					quick_check: None,
					recording: None,
					spoken_word: false,
				},
			);
			let store = crate::state::Store::default();
			let (mut ui, _) = render_capture(&store, &client, Phase::Ready, "step", None, None);
			let chosen = |ui: &WidgetTester| {
				let lines = ui.semantics();
				["Back camera", "Front camera"]
					.into_iter()
					.filter(|label| {
						lines
							.lines()
							.any(|line| line.contains(label) && line.contains("[pressed=true]"))
					})
					.collect::<Vec<_>>()
			};
			assert_eq!(chosen(&ui), Vec::from_iter(usual), "{kind:?} {movement:?}");
			let Some(usual) = usual else { continue };
			let (other, camera) = if usual == "Back camera" {
				("Front camera", Camera::Front)
			} else {
				("Back camera", Camera::Back)
			};
			ui.tap(&Finder::aria_role(AriaRole::Button, other)).unwrap();
			assert_eq!(chosen(&ui), [other]);
			let picked = store.signal("capture.attempt.step.camera", || None::<Camera>);
			assert_eq!(picked.get_untracked(), Some(camera));
		}
	}

	#[test]
	fn the_coach_says_where_the_phone_goes_until_a_repetition_can_count() {
		let counting = |cue| Counter::Counting {
			count: 0,
			best: 0,
			cue,
		};
		for (counter, helps) in [
			(Counter::Loading, true),
			(counting(MovementCue::StepIntoFrame), true),
			(counting(MovementCue::GetIntoPosition), true),
			(counting(MovementCue::Perform), false),
			(Counter::Unavailable, false),
		] {
			let ui = crate::partner_test::tester(move || {
				coaching_panel(
					Target {
						kind: ActionMovementKind::PressUps,
						repetitions: 5,
					},
					counter,
				)
			});
			assert_eq!(
				ui.tree()
					.contains("Side view · set the phone low, near the floor"),
				helps,
				"{counter:?}"
			);
		}
	}

	#[test]
	fn the_camera_picture_covers_nothing_while_a_video_records() {
		let mut window = stored_window(false);
		window.stored = None;
		window.kind = ProofKind::Video;
		window.spoken_word = Some("anchor".into());
		window.movement_kind = Some("squats".into());
		window.target_repetitions = Some(10);
		window.recording = Some(RecordingLimits {
			min_seconds: 60,
			max_seconds: 300,
		});
		let (mut tester, _) = capture_screen(Phase::Recording, "video", Some(window), None);
		let clock = Finder::text("0:00 of 5:00");
		for (width, height) in [(320.0, 568.0), (390.0, 844.0), (1024.0, 1366.0)] {
			tester.resize(width, height).unwrap();
			tester.pump();
			// Where both phones put the picture.
			let left = width * 0.58 - 16.0;
			let bottom = 12.0 + height * 0.38;
			for shown in [
				Finder::test_id("capture-live"),
				clock.clone(),
				Finder::test_id("movement-coach"),
				Finder::text("Say “anchor”"),
				Finder::aria_role(AriaRole::Button, "Stop recording"),
			] {
				let frame = tester.find(&shown).unwrap().frame;
				assert!(frame.width > 0.0 && frame.height > 0.0, "{frame:?}");
				assert!(
					frame.x + frame.width <= left || frame.y >= bottom,
					"{shown:?} at {frame:?} on {width} × {height}"
				);
			}
			// Nothing scrolls up behind it either.
			let page = tester
				.find(&Finder::test_id("capture-below-picture"))
				.unwrap();
			assert!(page.frame.y >= bottom - 0.1, "{:?}", page.frame);
			let (live, line) = (
				tester.find(&Finder::test_id("capture-live")).unwrap().frame,
				tester.find(&clock).unwrap().frame,
			);
			assert!(line.x >= live.x && line.x + line.width <= live.x + live.width);
		}
	}

	#[test]
	fn the_word_and_stop_stay_in_sight_while_recording() {
		let mut video = stored_window(false);
		video.stored = None;
		video.kind = ProofKind::Video;
		video.spoken_word = Some("lighthouse".into());
		video.movement_kind = Some("squats".into());
		video.target_repetitions = Some(10);
		let mut sound = sound_window();
		sound.spoken_word = Some("lighthouse".into());
		for (window, picture) in [(video, 0.38), (sound, 0.0)] {
			let requirement = window.requirement_id.clone();
			let (mut tester, _) =
				capture_screen(Phase::Recording, &requirement, Some(window), None);
			// Held sideways there is little room. The narrow one stands for a
			// small phone with large text.
			for (width, height) in [
				(320.0, 568.0),
				(568.0, 320.0),
				(844.0, 390.0),
				(228.0, 406.0),
			] {
				tester.resize(width, height).unwrap();
				tester.pump();
				for shown in [
					Finder::text("Say “lighthouse”"),
					Finder::aria_role(AriaRole::Button, "Stop recording"),
				] {
					let frame = tester.find(&shown).unwrap().frame;
					let at = format!("{shown:?} at {frame:?} on {width} × {height}");
					assert!(frame.y >= height * picture, "{at}");
					assert!(frame.y + frame.height <= height, "{at}");
					assert!(frame.x >= 0.0 && frame.x + frame.width <= width, "{at}");
				}
				let page = tester
					.find(&Finder::test_id("capture-below-picture"))
					.unwrap();
				assert!(page.frame.height >= 72.0, "{:?}", page.frame);
			}
		}
	}

	/// Text as Android's largest setting draws a headline: 38.2 dp for 28.
	struct LargestText;

	impl LargestText {
		const SCALE: f32 = 38.2 / 28.0;
	}

	impl TextMeasurer for LargestText {
		fn measure(
			&self,
			text: &str,
			style: TextStyle,
			available: Size<AvailableSpace>,
		) -> Size<f32> {
			let style = TextStyle {
				font_size: style.font_size * Self::SCALE,
				line_height: style.line_height.map(|height| height * Self::SCALE),
				..style
			};
			ApproxTextMeasurer::new().measure(text, style, available)
		}
	}

	/// "hummingbird" is the widest word on the server's list, 278 dp with its
	/// quotes in the app's font at this size. The measurer gives it 284.
	#[test]
	fn the_widest_word_stays_whole_beside_stop_with_the_largest_text() {
		crate::test_runtime::install();
		let owner = Owner::new();
		// A small phone held sideways, without the system's bars.
		let tester = WidgetTester::with_backend(
			HeadlessBackend::new().with_text_measurer(Arc::new(LargestText)),
			move || {
				owner.with(|| {
					crate::l10n::L10n::new(&[]).provide();
					let stop = chrome::Primary::builder()
						.label("Stop recording")
						.on_press(|| ())
						.seed(817)
						.build();
					RecordingBar(Some("hummingbird".into()), stop)
				})
			},
			555.0,
			332.0,
		)
		.unwrap();
		let frame = |finder| tester.find(&finder).unwrap().frame;
		let word = frame(Finder::text("Say “hummingbird”"));
		let stop = frame(Finder::aria_role(AriaRole::Button, "Stop recording"));
		// A word that doesn't fit is cut to the width there is.
		assert!(word.width >= 278.0, "{word:?}");
		assert!(stop.x >= word.x + word.width, "{word:?} {stop:?}");
		// "Say" and the word take two lines, and that is all the bar needs.
		let bar = frame(Finder::test_id("capture-bar"));
		assert!(bar.height <= 332.0 / 2.0, "{bar:?}");
		for part in [word, stop] {
			assert!(part.y >= bar.y && part.y + part.height <= bar.y + bar.height);
		}
	}

	#[test]
	fn best_run_reaches_the_target_without_a_verification_stamp() {
		let owner = Owner::new();
		let tester = WidgetTester::new(
			move || {
				owner.with(|| {
					crate::l10n::L10n::new(&[]).provide();
					coaching_panel(
						Target {
							kind: verily_shared::ActionMovementKind::FootballKickUps,
							repetitions: 7,
						},
						Counter::Counting {
							count: 0,
							best: 7,
							cue: MovementCue::Dropped,
						},
					)
				})
			},
			390.0,
			844.0,
		)
		.unwrap();
		for text in ["0 of 7 counted", "Best run: 7", "Target reached!"] {
			assert!(
				tester.find(&Finder::text(text)).is_ok(),
				"{}",
				tester.tree()
			);
		}
		assert!(
			tester
				.find_all(&Finder::test_id("verified-stamp"))
				.is_empty()
		);
	}

	#[test]
	fn spoken_challenge_is_visible_before_capture() {
		let (tester, _) = capture_screen(Phase::Ready, "video", None, Some("acorn"));
		assert!(
			tester.find(&Finder::text("Say “acorn”")).is_ok(),
			"{}",
			tester.tree()
		);
	}

	fn recording(word: Option<&str>, preview: Option<&str>) -> WidgetTester {
		let window = CaptureWindow {
			recording: None,
			stored: None,
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			motion_duration_ms: None,
			motion_rule: None,
			attempt_id: "attempt".into(),
			requirement_id: "video".into(),
			challenge: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into(),
			spoken_word: word.map(str::to_owned),
			kind: ProofKind::Video,
		};
		capture_screen(Phase::Recording, "video", Some(window), preview).0
	}

	fn sound_window() -> CaptureWindow {
		CaptureWindow {
			requirement_id: "sound".into(),
			kind: ProofKind::Audio,
			recording: Some(crate::model::RecordingLimits {
				min_seconds: 8,
				max_seconds: 90,
			}),
			..photo_window()
		}
	}

	#[test]
	fn a_recording_shows_its_time_its_limit_and_the_shortest_length() {
		let store = crate::state::Store::default();
		let window = Some(sound_window());
		let (mut tester, _) = render_capture(
			&store,
			&QueryClient::new(),
			Phase::Recording,
			"sound",
			window,
			None,
		);
		let hint = Finder::text("Record at least 8 seconds");
		assert!(tester.find(&Finder::text("0:00 of 1:30")).is_ok());
		assert!(tester.find(&hint).is_ok());
		// Someone who gives up on a take can stop it at any time.
		let stop = Finder::aria_role(AriaRole::Button, "Stop recording");
		assert!(tester.find(&stop).is_ok());

		store
			.signal("capture.attempt.sound.seconds", || 0_u32)
			.set(65);
		store
			.signal("capture.attempt.sound.length", || Length::TooShort)
			.set(Length::LongEnough);
		tester.pump();
		assert!(tester.find(&Finder::text("1:05 of 1:30")).is_ok());
		assert!(tester.find_all(&hint).is_empty());
	}

	#[test]
	fn a_sound_recording_shows_that_the_phone_hears_it() {
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let window = sound_window();
		let level = store.signal("capture.attempt.sound.sound_level", || 0_u8);
		let (mut tester, _) = render_capture(
			&store,
			&client,
			Phase::Recording,
			"sound",
			Some(window),
			None,
		);
		let lit = |tester: &WidgetTester| {
			let marks = tester.find_all(&Finder::test_id("sound-mark"));
			assert_eq!(marks.len(), usize::from(loudness::MARKS));
			let lit = |mark: &leptoskit_testing::Widget| mark.props.opacity == Some(1.0);
			assert!(marks.is_sorted_by_key(|mark| !lit(mark)));
			marks.into_iter().filter(lit).count()
		};
		assert_eq!(lit(&tester), 0);
		for loud in [7, loudness::MARKS, 0] {
			level.set(loud);
			tester.pump();
			assert_eq!(lit(&tester), usize::from(loud));
		}
		// A video shows the scene itself.
		let mut window = sound_window();
		window.kind = ProofKind::Video;
		window.requirement_id = "video".into();
		let (tester, _) = capture_screen(Phase::Recording, "video", Some(window), None);
		assert!(tester.find_all(&Finder::test_id("sound-level")).is_empty());
	}

	#[test]
	fn only_a_recording_of_a_fitting_length_can_be_sent() {
		for (duration_ms, length, note, sends) in [
			(
				7_400,
				"7 seconds recorded",
				Some("Record at least 8 seconds"),
				false,
			),
			(7_600, "8 seconds recorded", None, true),
			(90_400, "90 seconds recorded", None, true),
			(
				90_600,
				"91 seconds recorded",
				Some("This recording runs past the 1:30 limit. Retake a shorter one."),
				false,
			),
		] {
			let store = crate::state::Store::default();
			let client = QueryClient::new();
			store.signal("capture.attempt.sound.media", || {
				Some(CapturedMediaInfo {
					capture_file_id: "cap-1".into(),
					sha256_hex: "a".repeat(64),
					byte_length: 200,
					mime_type: "audio/mp4".into(),
					duration_ms,
				})
			});
			let window = Some(sound_window());
			let (mut tester, _) =
				render_capture(&store, &client, Phase::Review, "sound", window, None);
			assert!(tester.find(&Finder::text(length)).is_ok());
			for text in [
				"Record at least 8 seconds",
				"This recording runs past the 1:30 limit. Retake a shorter one.",
			] {
				let shown = !tester.find_all(&Finder::text(text)).is_empty();
				assert_eq!(shown, note == Some(text), "{duration_ms} ms: {text}");
			}
			assert!(
				tester
					.find(&Finder::aria_role(AriaRole::Button, "Retake"))
					.is_ok()
			);
			let _ = tester.tap(&Finder::aria_role(AriaRole::Button, "Send proof"));
			let sent = client.mutation_states(&mutation_scope::<RequestMediaUpload>());
			assert_eq!(sent.len(), usize::from(sends), "{duration_ms} ms");
		}
	}

	/// The review of a recording that didn't reach the server.
	fn kept(store: &crate::state::Store, client: &QueryClient, next: NextStep) -> WidgetTester {
		store.signal("capture.attempt.sound.media", || {
			Some(CapturedMediaInfo {
				capture_file_id: "cap-1".into(),
				sha256_hex: "a".repeat(64),
				byte_length: 200,
				mime_type: "audio/mp4".into(),
				duration_ms: 30_000,
			})
		});
		store.signal("capture.attempt.sound.unsent", || Some(next));
		let window = Some(sound_window());
		render_capture(store, client, Phase::Review, "sound", window, None).0
	}

	fn submission() -> SubmitMediaProof {
		SubmitMediaProof {
			attempt_id: "attempt".into(),
			requirement_id: "sound".into(),
			reservation_id: "reservation".into(),
		}
	}

	#[test]
	fn a_recording_that_did_not_send_is_kept_and_sent_again() {
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let mut tester = kept(&store, &client, NextStep::Upload(None));
		let again = Finder::aria_role(AriaRole::Button, "Send again");
		let requests = || {
			client
				.mutation_states(&mutation_scope::<RequestMediaUpload>())
				.len()
		};
		for sent in 1..=2 {
			assert!(tester.find(&Finder::text("Your proof didn't send")).is_ok());
			tester.tap(&again).unwrap();
			assert_eq!(requests(), sent);
			// No server answers in a test, as without a connection.
			crate::test_runtime::settle();
			tester.pump();
		}
		let media = store.signal("capture.attempt.sound.media", || None::<CapturedMediaInfo>);
		assert!(media.get_untracked().is_some());

		// Another take starts without the message.
		tester
			.tap(&Finder::aria_role(AriaRole::Button, "Retake"))
			.unwrap();
		tester.pump();
		assert!(media.get_untracked().is_none());
		assert!(
			store
				.signal("capture.attempt.sound.unsent", || None::<NextStep>)
				.get_untracked()
				.is_none()
		);
		assert_ready_to_start(&tester, "Start");
	}

	fn address() -> Address {
		Address::new(verily_api::MediaUploadPlan {
			reservation_id: "reservation".into(),
			object_key: "recording.m4a".into(),
			upload_url: "https://storage.example/recording.m4a".into(),
			headers: Vec::new(),
			expires_at_unix: 0,
		})
	}

	#[test]
	fn a_broken_upload_starts_again_on_the_same_address_while_it_lasts() {
		crate::test_runtime::set_clock(1_800_000_000_000);
		host::broken_uploads::start();
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let mut tester = kept(&store, &client, NextStep::Upload(Some(address())));
		let again = Finder::aria_role(AriaRole::Button, "Send again");
		let requests = || {
			client
				.mutation_states(&mutation_scope::<RequestMediaUpload>())
				.len()
		};
		for broken in 1..=3 {
			tester.tap(&again).unwrap();
			crate::test_runtime::settle();
			tester.pump();
			assert_eq!(host::broken_uploads::count(), broken);
		}
		assert_eq!(requests(), 0, "the server gives out only a few addresses");

		crate::test_runtime::advance(std::time::Duration::from_mins(5));
		tester.tap(&again).unwrap();
		assert_eq!(requests(), 1);
		assert_eq!(host::broken_uploads::count(), 3);
	}

	#[test]
	fn a_recording_waits_when_the_uploads_of_a_day_are_used_up() {
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let tester = kept(&store, &client, NextStep::UploadLater);
		let title = Finder::text("You've reached today's limit");
		assert!(tester.find(&title).is_ok());
		let button = |label| Finder::aria_role(AriaRole::Button, label);
		assert!(tester.find(&button("Send again")).is_ok());
		// The server would refuse another one, too.
		assert!(tester.find(&button("Retake")).is_err());
	}

	#[test]
	fn a_proof_that_takes_no_more_uploads_offers_no_new_recording() {
		let (tester, _) = screen(Phase::Refused(Unsuitable::Limit));
		for words in [
			"That's too many tries",
			"Verily can't take any more uploads for this proof.",
		] {
			assert!(tester.find(&Finder::text(words)).is_ok(), "{words}");
		}
		for label in ["Start", "Try again", "Send again"] {
			let button = Finder::aria_role(AriaRole::Button, label);
			assert!(tester.find(&button).is_err(), "{label}");
		}
	}

	#[test]
	fn sending_again_goes_on_where_it_stopped() {
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		let mut tester = kept(&store, &client, NextStep::Submit(submission()));
		tester
			.tap(&Finder::aria_role(AriaRole::Button, "Send again"))
			.unwrap();
		crate::test_runtime::settle();
		let calls = client.mutation_states(&mutation_scope::<SubmitMediaProof>());
		assert_eq!(calls.len(), 1);
		let input = calls[0].variables.as_ref().unwrap();
		assert_eq!(input.reservation_id, "reservation");
		// What arrived isn't uploaded or checked again.
		let uploads = client.mutation_states(&mutation_scope::<RequestMediaUpload>());
		assert!(uploads.is_empty());
		let next = store.signal("capture.attempt.sound.unsent", || None::<NextStep>);
		assert!(matches!(next.get_untracked(), Some(NextStep::Submit(_))));
	}

	#[test]
	fn a_capture_the_server_cannot_take_has_to_be_made_again() {
		for (reason, title, body) in [
			(
				Unsuitable::TooLarge,
				"That capture is too large",
				Some("Nothing was sent. Record a shorter clip and try again."),
			),
			(Unsuitable::Closed, "That didn't work", None),
		] {
			let (tester, _) = screen(Phase::Refused(reason));
			assert_eq!(tester.find_all(&Finder::text(title)).len(), 1);
			if let Some(body) = body {
				assert!(tester.find(&Finder::text(body)).is_ok());
			}
			assert_ready_to_start(&tester, "Try again");
		}
	}

	/// The page of a proof that wasn't started yet.
	fn unstarted() -> Visit {
		let route = Capture {
			attempt: "attempt".into(),
			requirement: "photo".into(),
		};
		Visit::open(Route::Capture(route), |client| {
			let route = Capture {
				attempt: "attempt".into(),
				requirement: "photo".into(),
			};
			seed_phone_proof(client, &route);
			client.set_query_data(
				&query_scope::<GetAction>(),
				river().into(),
				crate::partner_test::any_action(),
			);
		})
	}

	fn river() -> GetAction {
		GetAction {
			action_id: "river".into(),
		}
	}

	const CLOSED: &str = "This action isn't taking proof right now";
	const TRIES: &str = "That's too many tries";
	const PROBLEM: &str = "That didn't work";

	#[test]
	fn a_proof_that_cannot_begin_says_why_until_the_next_visit() {
		for (code, title, body, again, later) in [
			(
				"actionUnavailable",
				CLOSED,
				Some("It may be paused, full or over. You can check again later."),
				1,
				0,
			),
			(
				"tooManyCaptures",
				TRIES,
				Some("Wait up to an hour, then try again."),
				1,
				0,
			),
			(
				"challengesUsed",
				TRIES,
				Some("Verily can't give you another word for this proof."),
				0,
				1,
			),
			("verificationUnavailable", PROBLEM, None, 1, 1),
		] {
			let mut page = unstarted();
			server_answers::<BeginCapture>(Err(FnError::Server(code.into())));
			page.press("Start", 0);
			page.answer();
			let titles = [CLOSED, TRIES, PROBLEM].map(|title| page.shows(title));
			let only = [CLOSED, TRIES, PROBLEM].map(|shown| usize::from(shown == title));
			assert_eq!(titles, only, "{code}");
			assert!(body.is_none_or(|body| page.shows(body) == 1), "{code}");
			assert_eq!(page.state("Try again").len(), again, "{code}");
			let action = page
				.client
				.get_query_state(&query_scope::<GetAction>(), &river().into());
			let asks_again = action.unwrap().meta.is_invalidated;
			assert_eq!(asks_again, title == CLOSED, "{code}");

			page.leave();
			page.enter();
			assert_eq!(page.shows(title), later, "{code}: the next visit");
		}
	}

	#[test]
	fn a_venue_code_that_does_not_count_says_which_one_to_scan() {
		const WRONG: &str =
			"That code isn't for this action. Scan the one that's shown at the venue.";
		const OLD: &str =
			"That code can't be used any more. Ask for a new one at the venue, then scan it.";
		for (code, said) in [
			("invalidVenueCode", [1, 0]),
			("venueCodeUsed", [0, 1]),
			("venueCodeExpired", [0, 1]),
			("captureWindowClosed", [0, 0]),
		] {
			let mut page = unstarted();
			server_answers::<BeginCapture>(Ok(CaptureWindow {
				kind: ProofKind::VenueCode,
				..photo_window()
			}));
			page.press("Start", 0);
			page.answer();
			page.write("Venue code", 0, "verily:river");
			server_answers::<SubmitQrProof>(Err(FnError::Invalid(code.into())));
			page.press("Send proof", 0);
			page.answer();
			assert_eq!([WRONG, OLD].map(|words| page.shows(words)), said, "{code}");
			assert_eq!(page.state("Try again").len(), 1, "{code}");
		}
	}

	#[test]
	fn a_recording_that_stopped_by_itself_says_so() {
		for length in [Length::LongEnough, Length::AtLimit] {
			let store = crate::state::Store::default();
			store.signal("capture.attempt.sound.length", || length);
			store.signal("capture.attempt.sound.media", || {
				Some(CapturedMediaInfo {
					capture_file_id: "cap-1".into(),
					sha256_hex: "a".repeat(64),
					byte_length: 200,
					mime_type: "audio/mp4".into(),
					duration_ms: 89_350,
				})
			});
			let window = Some(sound_window());
			let client = QueryClient::new();
			let (tester, _) = render_capture(&store, &client, Phase::Review, "sound", window, None);
			let note = tester.find_all(&Finder::text("Stopped at the 1:30 limit"));
			assert_eq!(note.len(), usize::from(length == Length::AtLimit));
		}
	}

	#[test]
	fn recording_shows_the_spoken_challenge_from_the_current_window() {
		for preview in [Some("acorn"), None] {
			let tester = recording(Some("anchor"), preview);
			assert!(tester.find(&Finder::text("Live")).is_ok());
			assert!(
				tester.find(&Finder::text("Say “anchor”")).is_ok(),
				"preview {preview:?}: {}",
				tester.tree()
			);
			assert!(tester.find_all(&Finder::text("Say “acorn”")).is_empty());
		}
	}

	#[test]
	fn recording_without_a_spoken_challenge_hides_the_preview() {
		let tester = recording(None, Some("acorn"));
		assert!(tester.find_all(&Finder::text("Say “acorn”")).is_empty());
		assert!(
			tester
				.find_all(&Finder::text("When you record, say this word clearly"))
				.is_empty()
		);
	}

	#[test]
	fn the_result_says_why_and_what_was_won() {
		let outcome = |status, reason, no_reward| AttemptOutcome {
			status,
			next_requirement_id: None,
			reason,
			no_reward,
		};
		for (outcome, words, never) in [
			(
				outcome(
					AttemptStatus::Rejected,
					Some(ProofReason::RecordingLength),
					None,
				),
				crate::l10n::L10n::new(&[]).proof_reason_recording_length(),
				"reward",
			),
			(
				outcome(
					AttemptStatus::PendingReview,
					Some(ProofReason::PayoutReview),
					None,
				),
				"Bigger rewards get a quick look from a person before they're sent.",
				"Not accepted",
			),
			(
				outcome(AttemptStatus::Verified, None, Some(NoReward::AllTaken)),
				"Every reward for this action has been claimed",
				"wallet",
			),
		] {
			let (mut ui, _) = screen(Phase::Finished(outcome));
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			assert!(ui.tree().contains(words), "{words}: {}", ui.tree());
			assert!(!ui.tree().contains(never), "{never}");
		}
	}

	#[test]
	fn a_result_that_waits_says_that_an_email_comes() {
		let l10n = crate::l10n::L10n::new(&[]);
		for (status, wait) in [
			(AttemptStatus::Verifying, Some(l10n.action_checking_body())),
			(
				AttemptStatus::PendingReview,
				Some(l10n.action_proof_with_reviewer()),
			),
			(AttemptStatus::CollectingEvidence, None),
			(AttemptStatus::Verified, None),
			(AttemptStatus::Rejected, None),
			(AttemptStatus::CapacityReached, None),
		] {
			assert_tells_who_waits(wait, |client| {
				let phase = Phase::Finished(AttemptOutcome {
					status,
					next_requirement_id: None,
					reason: None,
					no_reward: None,
				});
				let store = crate::state::Store::default();
				render_capture(&store, client, phase, "photo", None, None).0
			});
		}
	}

	#[test]
	fn a_win_is_shown_with_the_result() {
		crate::test_runtime::install();
		let client = QueryClient::new();
		client.set_query_data(
			&query_scope::<ListMyPayouts>(),
			ListMyPayouts {}.into(),
			vec![PayoutRow {
				id: "payout".into(),
				action_title: "Visit the market".into(),
				amount_label: "5 USDC".into(),
				status: PayoutStatus::OnItsWay,
				attempt_id: Some("attempt".into()),
				link_wallet_by: None,
			}],
		);
		let shown = |status| {
			let phase = Phase::Finished(AttemptOutcome {
				status,
				next_requirement_id: None,
				reason: None,
				no_reward: None,
			});
			let store = crate::state::Store::default();
			let (mut ui, _) = render_capture(&store, &client, phase, "photo", None, None);
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			ui.tree().contains("5 USDC")
		};
		assert!(shown(AttemptStatus::Verified));
		assert!(!shown(AttemptStatus::PendingReview));
	}

	#[test]
	fn collecting_without_a_new_requirement_never_guesses_one() {
		for next in [None, Some(""), Some("photo")] {
			let (mut tester, navigation) = result(AttemptStatus::CollectingEvidence, next);
			assert!(tester.find_all(&Finder::text("Continue")).is_empty());
			tester
				.tap(&Finder::aria_role(AriaRole::Button, "Find actions"))
				.unwrap();
			assert_eq!(navigation.current(), Route::Do);
		}
	}

	/// The person's attempt at an action that is still open.
	fn attempt_row(status: AttemptStatus) -> AttemptRow {
		AttemptRow {
			id: "attempt".into(),
			action_title: "Clap".into(),
			status,
			appeal: crate::model::AppealStatus::Unavailable,
			action_id: Some("the-action".into()),
			started_at: None,
			reason: None,
			no_reward: None,
			can_continue: status == AttemptStatus::CollectingEvidence,
			waiting_for: None,
			appeal_until: None,
			appeal_proof_gone: false,
			appeal_answer: None,
		}
	}

	/// The screen in a browser, for an attempt that the server says is `known`.
	fn in_a_browser(phase: Phase, known: AttemptRow) -> (WidgetTester, Navigation) {
		let client = QueryClient::new();
		client.set_query_data(
			&query_scope::<ListMyAttempts>(),
			ListMyAttempts {}.into(),
			vec![known],
		);
		let store = crate::state::Store::default();
		render_capture(&store, &client, phase, "photo", None, None)
	}

	const LIVE_IN_THE_APP: &str = "You take the proof live, in the Verily app on your phone.";

	/// Whether the screen shows these words, and nothing that captures here.
	fn says(ui: &WidgetTester, words: &str) -> bool {
		for label in ["Start", "Try again", "Carry on"] {
			let button = Finder::aria_role(AriaRole::Button, label);
			assert!(ui.find_all(&button).is_empty(), "{label}: {}", ui.tree());
		}
		assert!(!ui.tree().contains("vouch"));
		ui.find(&Finder::text(words)).is_ok()
	}

	#[test]
	fn a_browser_leads_to_the_app_and_offers_no_capture() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		for phase in [Phase::Ready, Phase::PluginMissing] {
			let row = attempt_row(AttemptStatus::CollectingEvidence);
			let (mut ui, navigation) = in_a_browser(phase, row);
			let here = navigation.current();
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 844.0).unwrap();
				ui.pump();
				for words in ["Your proof", "Clap", LIVE_IN_THE_APP] {
					assert!(says(&ui, words), "{}", ui.tree());
				}
				let app = Finder::aria_role(AriaRole::Button, "Open the Verily app");
				ui.tap(&app).unwrap();
				assert_eq!(navigation.current(), here);
			}
		}
	}

	#[test]
	fn a_browser_says_that_an_attempt_which_cannot_go_on_is_not_finished() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		let app = Finder::aria_role(AriaRole::Button, "Open the Verily app");
		let stuck = AttemptRow {
			can_continue: false,
			..attempt_row(AttemptStatus::CollectingEvidence)
		};
		let (mut ui, navigation) = in_a_browser(Phase::Ready, stuck.clone());
		assert!(says(&ui, "Not finished"), "{}", ui.tree());
		assert!(!says(&ui, LIVE_IN_THE_APP));
		assert!(ui.find_all(&app).is_empty());
		// The action's page says why.
		ui.tap(&Finder::aria_role(AriaRole::Button, "Clap"))
			.unwrap();
		let page = Route::from(crate::routes::Action {
			action: "the-action".into(),
		});
		assert_eq!(navigation.current(), page);

		// What an App asked for has no page, whether it's over or not.
		for (can_continue, standing) in [(true, "In progress"), (false, "Not finished")] {
			let asked = AttemptRow {
				action_id: None,
				can_continue,
				..stuck.clone()
			};
			let (ui, _) = in_a_browser(Phase::Ready, asked);
			for words in ["Clap", standing] {
				assert!(says(&ui, words), "{}", ui.tree());
			}
			assert_eq!(says(&ui, LIVE_IN_THE_APP), can_continue);
			assert!(ui.find_all(&app).is_empty());
		}
	}

	#[test]
	fn a_browser_still_shows_how_a_finished_attempt_went() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		for (status, title) in [
			(AttemptStatus::Verifying, "Checking your proof"),
			(AttemptStatus::PendingReview, "With a reviewer"),
			(AttemptStatus::Verified, "Verified"),
			(AttemptStatus::Rejected, "Not accepted"),
			(AttemptStatus::CapacityReached, "This action is full"),
		] {
			let finished = Phase::Finished(AttemptOutcome {
				status,
				next_requirement_id: None,
				reason: None,
				no_reward: None,
			});
			// It ended here, or on the phone while this page was closed.
			for phase in [finished, Phase::Ready] {
				let (ui, _) = in_a_browser(phase, attempt_row(status));
				assert!(says(&ui, title), "{}", ui.tree());
				assert!(!ui.tree().contains("in the Verily app"));
			}
		}
		let refused = AttemptRow {
			reason: Some(ProofReason::OutsideArea),
			..attempt_row(AttemptStatus::Rejected)
		};
		let (ui, _) = in_a_browser(Phase::Ready, refused);
		assert!(says(&ui, "Your phone put you outside this action's area."));
		let unpaid = AttemptRow {
			no_reward: Some(NoReward::AllTaken),
			..attempt_row(AttemptStatus::Verified)
		};
		let (ui, _) = in_a_browser(Phase::Ready, unpaid);
		assert!(says(&ui, "Every reward for this action has been claimed"));
	}
}
