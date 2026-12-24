//! What the server's replay of a local check means for one proof.

use std::time::Duration;

use leptoskit_db::Id;
use verily_shared::ActionLocalCheck;
use verily_verification::local_check;
use verily_verification::local_check::LocalCheckReplay;
use verily_verification::local_check::model_pin_for;

use crate::schema::Evidence;
use crate::schema::NewEvidenceDecision;
use crate::schema::NewEvidenceVerificationVoteRow;

/// One finished replay, with the rule it answers.
pub(super) struct Replayed {
	pub(super) check: ActionLocalCheck,
	pub(super) replay: LocalCheckReplay,
	pub(super) took: Duration,
}

impl Replayed {
	/// The decision, for a rule that asks for nothing but its local check.
	/// `None` when the replay could not run.
	pub(super) fn decision(&self, evidence: Id<Evidence>) -> Option<NewEvidenceDecision> {
		let (status, reason_code, summary) = if self.replay.matched(&self.check)? {
			(
				"accepted",
				local_check::MATCHED,
				"Proof matched the required check.",
			)
		} else {
			(
				"rejected",
				local_check::NOT_MATCHED,
				"Proof did not match the required visual or audio check.",
			)
		};
		Some(NewEvidenceDecision {
			evidence_id: evidence,
			status: status.to_owned(),
			verifier_type: local_check::VERIFIER.to_owned(),
			reason_code: reason_code.to_owned(),
			summary: summary.to_owned(),
			reviewed_by: None,
		})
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
			LocalCheckReplay::Unavailable(reason) => Some(reason.code().to_owned()),
			LocalCheckReplay::Scored(_) => None,
		};
		NewEvidenceVerificationVoteRow {
			evidence_id: evidence,
			model_id: pin.id,
			verdict: verdict.to_owned(),
			confidence: self.replay.confidence(),
			prompt_injection_detected: false,
			latency_ms: i64::try_from(self.took.as_millis()).unwrap_or(i64::MAX),
			error_code,
			resolved_model_id: Some(pin.sha256),
			provider_name: Some(local_check::VERIFIER.to_owned()),
			response_id: None,
			spoken_challenge: None,
			input_tokens: None,
			output_tokens: None,
			cost_credits: None,
		}
	}

	/// Holds the AI policy's decision against the replay. `asked` is whether
	/// any model voted.
	pub(super) fn weigh(
		&self,
		mut decision: NewEvidenceDecision,
		asked: bool,
	) -> NewEvidenceDecision {
		match self.replay.matched(&self.check) {
			// Both have to be satisfied. When they disagree, a person looks.
			Some(false) if decision.status == "accepted" => NewEvidenceDecision {
				status: "manual_review".to_owned(),
				verifier_type: local_check::VERIFIER.to_owned(),
				reason_code: local_check::NOT_MATCHED.to_owned(),
				summary: "A person will check this proof.".to_owned(),
				..decision
			},
			None if decision.status == "manual_review" && !asked => {
				local_check::REPLAY_UNAVAILABLE.clone_into(&mut decision.reason_code);
				decision
			}
			_ => decision,
		}
	}
}

#[cfg(test)]
mod tests {
	use verily_shared::LocalCheckTask;
	use verily_verification::local_check::Unavailable;

	use super::*;

	fn replayed(replay: LocalCheckReplay) -> Replayed {
		Replayed {
			check: ActionLocalCheck {
				task: LocalCheckTask::Gesture,
				label: "Thumb_Up".into(),
				min_score: 0.6,
				min_frames: 1,
			},
			replay,
			took: Duration::from_millis(12),
		}
	}

	fn models(status: &str) -> NewEvidenceDecision {
		NewEvidenceDecision {
			evidence_id: Id::from_uuid(uuid::Uuid::nil()),
			status: status.into(),
			verifier_type: "openrouter-single-model".into(),
			reason_code: "from_the_models".into(),
			summary: String::new(),
			reviewed_by: None,
		}
	}

	#[test]
	fn a_model_cannot_accept_what_the_replay_did_not_find() {
		let missed = replayed(LocalCheckReplay::Scored(vec![0.2]));
		let decision = missed.weigh(models("accepted"), true);
		assert_eq!(decision.status, "manual_review");
		assert_eq!(decision.verifier_type, "mediapipe-local-check");
		assert_eq!(decision.reason_code, "local_check_not_matched");
		for status in ["rejected", "manual_review"] {
			let kept = missed.weigh(models(status), true);
			assert_eq!(
				(kept.status.as_str(), kept.reason_code.as_str()),
				(status, "from_the_models")
			);
		}
	}

	#[test]
	fn a_match_never_turns_the_models_answer_into_an_acceptance() {
		let found = replayed(LocalCheckReplay::Scored(vec![0.9]));
		for status in ["accepted", "rejected", "manual_review"] {
			assert_eq!(found.weigh(models(status), true).status, status);
		}
	}

	#[test]
	fn the_models_decide_when_the_replay_could_not_run() {
		let silent = replayed(LocalCheckReplay::Unavailable(Unavailable::MediaDecode));
		assert!(silent.decision(models("accepted").evidence_id).is_none());
		let kept = silent.weigh(models("accepted"), true);
		assert_eq!(kept.status, "accepted");
		// Only when nobody was asked is the missing replay the reason.
		let unsure = silent.weigh(models("manual_review"), true);
		assert_eq!(unsure.reason_code, "from_the_models");
		let nobody = silent.weigh(models("manual_review"), false);
		assert_eq!(nobody.reason_code, "mp_replay_unavailable");
	}
}
