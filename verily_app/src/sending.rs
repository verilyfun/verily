//! What happens to a photo or recording that didn't reach the server.
//!
//! It stays on the phone and can be sent again, because a lost connection is no
//! reason to do the action twice. Only a capture that the server can't take has
//! to be made again.

use leptoskit::native::Live;
use leptoskit::prelude::*;
use leptoskit::query::now_ms;
use leptoskit::rpc::FnError;
use verily_api::{MediaUploadPlan, UPLOAD_ADDRESS_SECONDS};

use crate::chrome;
use crate::l10n::L10n;
use crate::ops::{ConfirmMediaUpload, SubmitMediaProof};

/// Where sending goes on. The server answers a repeated step as it did the
/// first time, so nothing that arrived is sent twice.
#[derive(Clone)]
pub(crate) enum NextStep {
	/// The server gives out few addresses for one proof, so a broken upload
	/// starts again on the one it had.
	Upload(Option<Address>),
	/// The person's uploads for one day are used up.
	UploadLater,
	Confirm(ConfirmMediaUpload),
	Submit(SubmitMediaProof),
}

impl NextStep {
	/// Why the capture is still on this phone.
	pub(crate) fn note(&self, l10n: L10n) -> Element {
		let (title, body) = match self {
			Self::UploadLater => (
				l10n.capture_daily_limit_title(),
				l10n.capture_daily_limit_body(),
			),
			_ => (
				l10n.capture_send_failed_title(),
				l10n.capture_send_failed_body(),
			),
		};
		chrome::Card(
			801,
			Fragment::new()
				.with(chrome::Title(title))
				.with(chrome::Body(body).aria_live(Live::Polite)),
		)
	}
}

/// Where the server takes one capture, for a short time.
#[derive(Clone)]
pub(crate) struct Address {
	pub(crate) plan: MediaUploadPlan,
	received_ms: u64,
}

impl Address {
	/// How long an upload may start on it, less the time its answer may have
	/// been on the way.
	const USABLE_MS: u64 = (UPLOAD_ADDRESS_SECONDS as u64 - 30) * 1_000;

	pub(crate) fn new(plan: MediaUploadPlan) -> Self {
		Self {
			plan,
			received_ms: now_ms(),
		}
	}

	/// It counts from the answer, because the phone's clock may be wrong.
	pub(crate) fn is_usable(&self) -> bool {
		now_ms()
			.checked_sub(self.received_ms)
			.is_some_and(|age| age < Self::USABLE_MS)
	}
}

/// Why the server can't take a capture, or won't let one begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unsuitable {
	Format,
	TooLarge,
	/// The live word wasn't the one shown while it was recorded.
	Word,
	/// The attempt, its window or the account is closed.
	Closed,
	/// The action was paused, filled up or ended since the attempt began.
	ActionClosed,
	/// The proof was started too often within an hour.
	Pause,
	/// The proof was uploaded as often as Verily allows.
	Limit,
	/// Its word was changed as often as Verily allows.
	NoMoreWords,
	/// It isn't a venue code of this action.
	WrongCode,
	/// The venue code ran out, or somebody used it.
	OldCode,
}

impl Unsuitable {
	/// Whether making the capture again can help.
	pub(crate) fn can_retry(self) -> bool {
		!matches!(self, Self::Limit | Self::NoMoreWords)
	}

	/// What happened, and what to do about it.
	pub(crate) fn words(self, l10n: L10n) -> (&'static str, Option<&'static str>) {
		match self {
			Self::Format => (
				l10n.capture_unsupported_format_title(),
				Some(l10n.capture_unsupported_format_body()),
			),
			Self::TooLarge => (
				l10n.capture_too_large_title(),
				Some(l10n.capture_too_large_body()),
			),
			Self::Word => (
				l10n.capture_problem_title(),
				Some(l10n.proof_reason_challenge_word_missing()),
			),
			Self::Closed => (l10n.capture_problem_title(), None),
			Self::ActionClosed => (
				l10n.capture_action_closed_title(),
				Some(l10n.capture_action_closed_body()),
			),
			Self::Pause => (
				l10n.capture_send_limit_title(),
				Some(l10n.capture_start_limit_body()),
			),
			Self::Limit => (
				l10n.capture_send_limit_title(),
				Some(l10n.capture_send_limit_body()),
			),
			Self::NoMoreWords => (
				l10n.capture_send_limit_title(),
				Some(l10n.capture_word_limit_body()),
			),
			Self::WrongCode => (
				l10n.capture_problem_title(),
				Some(l10n.capture_code_wrong()),
			),
			Self::OldCode => (l10n.capture_problem_title(), Some(l10n.capture_code_over())),
		}
	}

	/// What the server said about the action, the code or the number of tries.
	/// Everything else may go well the next time.
	pub(crate) fn said_by(error: &FnError) -> Option<Self> {
		match error.message() {
			"actionUnavailable" => Some(Self::ActionClosed),
			"tooManyCaptures" => Some(Self::Pause),
			"challengesUsed" => Some(Self::NoMoreWords),
			"invalidVenueCode" => Some(Self::WrongCode),
			"venueCodeUsed" | "venueCodeExpired" => Some(Self::OldCode),
			_ => None,
		}
	}
}

/// What to do after `step` failed with `error`.
pub(crate) fn after(error: &FnError, step: NextStep) -> Result<NextStep, Unsuitable> {
	match error.message() {
		"unsupportedMimeType" | "uploadMismatch" => Err(Unsuitable::Format),
		"invalidByteLength" => Err(Unsuitable::TooLarge),
		"spokenChallengeMissing" => Err(Unsuitable::Word),
		// The stored file is gone or damaged, and the phone still has it.
		"digestMismatch"
		| "uploadAlreadyConfirmed"
		| "uploadExpired"
		| "uploadNotConfirmed"
		| "uploadNotFound" => Ok(NextStep::Upload(None)),
		"uploadDailyLimit" => Ok(NextStep::UploadLater),
		"uploadLimit" => Err(Unsuitable::Limit),
		"accountClosed" | "notFound" | "proofAlreadySubmitted" => Err(Unsuitable::Closed),
		"actionUnavailable" => Err(Unsuitable::ActionClosed),
		_ if matches!(error, FnError::Invalid(_)) => Err(Unsuitable::Closed),
		// No answer, or the server couldn't work just then.
		_ => Ok(step),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn step() -> NextStep {
		NextStep::Submit(SubmitMediaProof {
			attempt_id: "attempt".into(),
			requirement_id: "video".into(),
			reservation_id: "reservation".into(),
		})
	}

	#[test]
	fn a_lost_answer_repeats_only_the_step_it_was_lost_on() {
		for error in [
			FnError::Network("offline".into()),
			FnError::Decode("cut off".into()),
			FnError::Server("storageUnavailable".into()),
			FnError::Server("uploadBeingChecked".into()),
			FnError::Server("something went wrong; try again".into()),
		] {
			let next = after(&error, step());
			assert!(matches!(next, Ok(NextStep::Submit(_))), "{error:?}");
		}
	}

	#[test]
	fn a_file_the_server_no_longer_has_is_uploaded_again() {
		for code in [
			"digestMismatch",
			"uploadAlreadyConfirmed",
			"uploadExpired",
			"uploadNotConfirmed",
			"uploadNotFound",
		] {
			let next = after(&FnError::Invalid(code.into()), step());
			assert!(matches!(next, Ok(NextStep::Upload(None))), "{code}");
		}
	}

	#[test]
	fn sending_a_refused_capture_again_is_not_offered() {
		for (error, expected) in [
			(
				FnError::Invalid("unsupportedMimeType".into()),
				Unsuitable::Format,
			),
			(
				FnError::Invalid("uploadMismatch".into()),
				Unsuitable::Format,
			),
			(
				FnError::Invalid("invalidByteLength".into()),
				Unsuitable::TooLarge,
			),
			(
				FnError::Invalid("spokenChallengeMissing".into()),
				Unsuitable::Word,
			),
			(
				FnError::Invalid("captureWindowClosed".into()),
				Unsuitable::Closed,
			),
			(
				FnError::Server("proofAlreadySubmitted".into()),
				Unsuitable::Closed,
			),
			(FnError::Server("accountClosed".into()), Unsuitable::Closed),
			(FnError::Server("uploadLimit".into()), Unsuitable::Limit),
			(
				FnError::Invalid("actionUnavailable".into()),
				Unsuitable::ActionClosed,
			),
		] {
			assert_eq!(after(&error, step()).err(), Some(expected), "{error:?}");
		}
	}
}
