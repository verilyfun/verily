//! What happens to a photo or recording that didn't reach the server.
//!
//! It stays on the phone and can be sent again, because a lost connection is no
//! reason to do the action twice. Only a capture that the server can't take has
//! to be made again.

use leptoskit::rpc::FnError;

use crate::l10n::L10n;
use crate::ops::{ConfirmMediaUpload, SubmitMediaProof};

/// Where sending goes on. The server answers a repeated step as it did the
/// first time, so nothing that arrived is sent twice.
#[derive(Clone)]
pub(crate) enum NextStep {
	Upload,
	Confirm(ConfirmMediaUpload),
	Submit(SubmitMediaProof),
}

/// Why the server can't take a capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unsuitable {
	Format,
	TooLarge,
	/// The live word wasn't the one shown while it was recorded.
	Word,
	/// The attempt, its window or its uploads are over.
	Closed,
}

impl Unsuitable {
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
		| "uploadNotFound" => Ok(NextStep::Upload),
		"notFound" | "proofAlreadySubmitted" | "uploadDailyLimit" | "uploadLimit" => {
			Err(Unsuitable::Closed)
		}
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
			assert!(matches!(next, Ok(NextStep::Upload)), "{code}");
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
			(FnError::Server("uploadLimit".into()), Unsuitable::Closed),
		] {
			assert_eq!(after(&error, step()).err(), Some(expected), "{error:?}");
		}
	}
}
