//! What the server's replay of a local check means for one proof.

use std::time::Duration;

use leptoskit_db::Id;
use verily_api::ProofMeasurement;
use verily_api::QuickTask;
use verily_shared::ActionLocalCheck;
use verily_shared::LocalCheckTask;
use verily_verification::cost::BudgetError;
use verily_verification::local_check;
use verily_verification::local_check::LocalCheckReplay;
use verily_verification::local_check::model_pin_for;

use crate::schema::Evidence;
use crate::schema::NewEvidenceDecision;
use crate::schema::NewEvidenceVerificationVoteRow;

/// What a phone's own timer can differ from the length measured here.
const LENGTH_LEEWAY: Duration = Duration::from_secs(1);
const WRONG_LENGTH: &str = "media_duration_out_of_range";
/// The reason when no model was there to ask.
const NO_VERIFIER: &str = "media_verifier_unavailable";

/// One finished replay, with the rule it answers.
pub(super) struct Replayed {
	pub(super) check: ActionLocalCheck,
	/// The shortest and longest recording the rule allows, in seconds.
	pub(super) allowed: (Option<u32>, Option<u32>),
	pub(super) replay: LocalCheckReplay,
	pub(super) took: Duration,
}

impl Replayed {
	/// The decision, for a rule that asks for nothing but its local check.
	pub(super) fn decision(&self, evidence: Id<Evidence>) -> NewEvidenceDecision {
		let (status, reason_code, summary) = match self.objection() {
			None => (
				"accepted",
				local_check::MATCHED,
				"Proof matched the required check.",
			),
			Some(local_check::NOT_MATCHED) => (
				"rejected",
				local_check::NOT_MATCHED,
				"Proof did not match the required visual or audio check.",
			),
			Some(reason_code) => return self.for_a_person(evidence, reason_code),
		};
		NewEvidenceDecision {
			evidence_id: evidence,
			status: status.to_owned(),
			verifier_type: local_check::VERIFIER.to_owned(),
			reason_code: reason_code.to_owned(),
			summary: summary.to_owned(),
			reviewed_by: None,
		}
	}

	/// Why this proof cannot be accepted without a person, whatever a model
	/// says. A replay that could not run is one of the reasons. Otherwise a
	/// file it cannot read would be a way around the check.
	fn objection(&self) -> Option<&'static str> {
		match self.replay.matched(&self.check) {
			None => Some(local_check::REPLAY_UNAVAILABLE),
			Some(false) => Some(local_check::NOT_MATCHED),
			Some(true) if self.has_wrong_length() => Some(WRONG_LENGTH),
			Some(true) => None,
		}
	}

	/// The recording's length to the nearest second. One that passes for the
	/// leeway reads as inside the rule, because it was not refused.
	pub(super) fn seconds(&self) -> Option<u32> {
		let length = self.replay.length()? + Duration::from_millis(500);
		let seconds = u32::try_from(length.as_secs()).ok()?;
		if self.has_wrong_length() {
			return Some(seconds);
		}
		let (shortest, longest) = self.allowed;
		Some(
			seconds
				.max(shortest.unwrap_or(0))
				.min(longest.unwrap_or(u32::MAX)),
		)
	}

	fn has_wrong_length(&self) -> bool {
		let Some(length) = self.replay.length() else {
			return false;
		};
		let seconds = |limit: u32| Duration::from_secs(limit.into());
		let (shortest, longest) = self.allowed;
		shortest.is_some_and(|limit| length + LENGTH_LEEWAY < seconds(limit))
			|| longest.is_some_and(|limit| length > seconds(limit) + LENGTH_LEEWAY)
	}

	fn for_a_person(&self, evidence: Id<Evidence>, reason_code: &str) -> NewEvidenceDecision {
		let verifier_type = match self.replay {
			LocalCheckReplay::Scored { .. } => local_check::VERIFIER,
			LocalCheckReplay::Unavailable(_) => "manual-review-fallback",
		};
		NewEvidenceDecision {
			evidence_id: evidence,
			status: "manual_review".to_owned(),
			verifier_type: verifier_type.to_owned(),
			reason_code: reason_code.to_owned(),
			summary: "A person will check this proof.".to_owned(),
			reviewed_by: None,
		}
	}

	/// The replay's own vote, kept beside whatever decides the proof.
	pub(super) fn vote(&self, evidence: Id<Evidence>) -> NewEvidenceVerificationVoteRow {
		let pin = model_pin_for(self.check.task);
		let verdict = match self.replay.matched(&self.check) {
			Some(true) => "fulfilled",
			Some(false) => "not_fulfilled",
			None => "failed",
		};
		let error_code = match self.replay {
			LocalCheckReplay::Unavailable(reason) => Some(reason.code()),
			LocalCheckReplay::Scored { .. } if verdict == "failed" => {
				Some(local_check::FRAMES_MISSING)
			}
			LocalCheckReplay::Scored { .. } => None,
		};
		NewEvidenceVerificationVoteRow {
			evidence_id: evidence,
			model_id: pin.id,
			verdict: verdict.to_owned(),
			confidence: self.replay.confidence(),
			prompt_injection_detected: false,
			latency_ms: i64::try_from(self.took.as_millis()).unwrap_or(i64::MAX),
			error_code: error_code.map(str::to_owned),
			resolved_model_id: Some(pin.sha256),
			provider_name: Some(local_check::VERIFIER.to_owned()),
			response_id: None,
			spoken_challenge: None,
			input_tokens: None,
			output_tokens: None,
			cost_credits: None,
		}
	}

	/// What a reviewer is told about the recording. `None` when the replay has
	/// no answer, which the reason for the review says already.
	pub(super) fn measured(&self) -> Option<ProofMeasurement> {
		let (shortest_seconds, longest_seconds) = self.allowed;
		Some(ProofMeasurement::Media {
			seconds: self.seconds(),
			shortest_seconds,
			longest_seconds,
			task: match self.check.task {
				LocalCheckTask::Gesture => QuickTask::Gesture,
				LocalCheckTask::Object => QuickTask::Object,
				LocalCheckTask::Sound => QuickTask::Sound,
			},
			label: self.check.label.clone(),
			found: self.replay.matched(&self.check)?,
		})
	}

	/// Holds the AI policy's decision against the replay. Both have to be
	/// satisfied, so a person looks when only the models are.
	pub(super) fn weigh(&self, decision: NewEvidenceDecision) -> NewEvidenceDecision {
		let undecided = decision.status == "manual_review"
			&& (decision.reason_code == NO_VERIFIER
				|| BudgetError::from_code(&decision.reason_code).is_some());
		match self.objection() {
			// Any other reason for a review comes from the models or the input
			// policy, and the reviewer has to see it.
			Some(reason_code) if decision.status == "accepted" || undecided => {
				self.for_a_person(decision.evidence_id, reason_code)
			}
			_ => decision,
		}
	}
}

#[cfg(test)]
mod tests {
	use verily_verification::local_check::Unavailable;

	use super::*;

	fn thumbs_up(replay: LocalCheckReplay) -> Replayed {
		Replayed {
			check: ActionLocalCheck {
				task: LocalCheckTask::Gesture,
				label: "Thumb_Up".into(),
				min_score: 0.6,
				min_frames: 1,
			},
			allowed: (Some(5), Some(20)),
			replay,
			took: Duration::from_millis(12),
		}
	}

	fn scored(score: f32, millis: Option<u64>) -> Replayed {
		thumbs_up(LocalCheckReplay::Scored {
			scores: vec![score],
			missing: 0,
			length: millis.map(Duration::from_millis),
		})
	}

	fn silent() -> Replayed {
		thumbs_up(LocalCheckReplay::Unavailable(Unavailable::MediaDecode))
	}

	fn evidence() -> Id<Evidence> {
		Id::from_uuid(uuid::Uuid::nil())
	}

	fn models(status: &str, reason_code: &str) -> NewEvidenceDecision {
		NewEvidenceDecision {
			evidence_id: evidence(),
			status: status.into(),
			verifier_type: "openrouter-single-model".into(),
			reason_code: reason_code.into(),
			summary: String::new(),
			reviewed_by: None,
		}
	}

	fn outcome(decision: &NewEvidenceDecision) -> (&str, &str) {
		(&decision.status, &decision.reason_code)
	}

	#[test]
	fn a_model_cannot_accept_what_the_replay_did_not_confirm() {
		for (replayed, reason) in [
			(scored(0.2, Some(9_000)), "local_check_not_matched"),
			(scored(0.9, Some(3_000)), "media_duration_out_of_range"),
			(silent(), "mp_replay_unavailable"),
		] {
			let held = replayed.weigh(models("accepted", "media_requirements_met"));
			assert_eq!(outcome(&held), ("manual_review", reason));
			// With no model to ask, the reviewer still learns what the replay saw.
			for silent in [
				"media_verifier_unavailable",
				"verification_budget_exhausted",
			] {
				let held = replayed.weigh(models("manual_review", silent));
				assert_eq!(outcome(&held), ("manual_review", reason));
			}
			// Nothing else is replaced, least of all a warning about the input.
			for (status, reason) in [
				("rejected", "media_requirements_not_met"),
				("manual_review", "media_security_review_required"),
				("manual_review", "media_verifier_uncertain"),
			] {
				let kept = replayed.weigh(models(status, reason));
				assert_eq!(outcome(&kept), (status, reason));
			}
		}
	}

	#[test]
	fn a_match_never_turns_the_models_answer_into_an_acceptance() {
		let found = scored(0.9, Some(9_000));
		for (status, reason) in [
			("accepted", "media_requirements_met"),
			("rejected", "media_requirements_not_met"),
			("manual_review", "media_verifier_unavailable"),
		] {
			let kept = found.weigh(models(status, reason));
			assert_eq!(outcome(&kept), (status, reason));
		}
	}

	#[test]
	fn a_replay_that_could_not_run_accepts_and_rejects_nothing() {
		let decision = silent().decision(evidence());
		assert_eq!(
			outcome(&decision),
			("manual_review", "mp_replay_unavailable")
		);
		assert_eq!(decision.verifier_type, "manual-review-fallback");
	}

	#[test]
	fn a_recording_of_the_wrong_length_waits_for_a_person() {
		let accepted = ("accepted", "local_check_matched");
		let held = ("manual_review", "media_duration_out_of_range");
		for (millis, expected) in [
			(Some(3_900), held),
			// A phone that stopped at exactly five seconds can write a little less.
			(Some(4_900), accepted),
			(Some(20_600), accepted),
			(Some(21_100), held),
			// A photo has no length.
			(None, accepted),
		] {
			let decision = scored(0.9, millis).decision(evidence());
			assert_eq!(outcome(&decision), expected, "{millis:?}");
		}
		for (millis, seconds) in [
			(3_900, 4),
			(4_100, 5),
			(4_900, 5),
			(12_400, 12),
			(20_600, 20),
			(21_100, 21),
			(21_600, 22),
		] {
			assert_eq!(scored(0.9, Some(millis)).seconds(), Some(seconds));
		}
		assert_eq!(scored(0.9, None).seconds(), None);
		let mut anything = scored(0.9, Some(900_000));
		anything.allowed = (None, None);
		assert_eq!(outcome(&anything.decision(evidence())), accepted);
		// What the replay did not find is refused, however long it runs.
		let missed = scored(0.2, Some(900_000)).decision(evidence());
		assert_eq!(outcome(&missed), ("rejected", "local_check_not_matched"));
	}
}
