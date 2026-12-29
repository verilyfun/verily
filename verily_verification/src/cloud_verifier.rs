//! A verification service that the deployment runs or has approved, behind one
//! fixed contract: `docs/video-verifier-contract.md`.
//!
//! The service gets the creator's words, a short-lived link to one stored
//! version and its digest, and answers with a verdict. Its answer is untrusted.
//! It counts only when it names the same digest, and its words are never kept.

use std::time::Instant;

use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::Utc;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use verily_shared::ActionVerificationPolicy;

use crate::config::VerifierConfig;
use crate::config::VerifierMode;
use crate::council;
use crate::council::MediaDecision;
use crate::council::ModelVote;
use crate::council::SpokenVerdict;
use crate::council::Verdict;
use crate::model_input;
use crate::openrouter::Assessment;
use crate::openrouter::Budget;
use crate::openrouter::CheckedVote;
use crate::openrouter::MediaKind;
use crate::openrouter::MediaProof;
use crate::openrouter::Outcome;
use crate::openrouter::Provider;
use crate::openrouter::ProviderRequest;
use crate::openrouter::ProviderResponse;
use crate::openrouter::bounded_string;
use crate::openrouter::failed;
use crate::openrouter::finite_unit;
use crate::openrouter::input_policy_decision;
use crate::openrouter::screen_without_model;

pub const CONTRACT_VERSION: &str = "verily.video-verification.v1";
/// The name one call is priced under in `VERILY_AI_MODEL_MAX_COST_MICROS`. The
/// price covers every model the service asks for one proof.
pub const COST_ID: &str = "cloud-media-contract-v1";
const VERIFIER_TYPE: &str = "cloud-ai-media";
const MAX_RESPONSE_BYTES: usize = 32 * 1024;

/// The stored bytes that the service has to judge.
#[derive(Debug, Clone, Copy)]
pub struct StoredMedia<'a> {
	/// SHA-256 of the bytes, as 64 lowercase hex characters.
	pub sha256: &'a str,
	pub byte_length: u64,
	pub submitted_at: DateTime<Utc>,
}

/// Asks the service about one proof.
///
/// Unsafe creator text, a missing link and a missing budget leave the proof to
/// a person without a call. A service that doesn't answer, or breaks the
/// contract, is [`Outcome::Unanswered`], so that the caller can ask again.
pub fn verify(
	config: &VerifierConfig,
	proof: &MediaProof<'_>,
	stored: &StoredMedia<'_>,
	provider: &mut impl Provider,
	budget: &mut impl Budget,
) -> Outcome {
	let (VerifierMode::Cloud, Some(endpoint), Some(token), Some(prompt), Some(media)) = (
		config.mode,
		config.endpoint.as_deref(),
		config.token.as_ref(),
		proof.verification_prompt,
		proof.media,
	) else {
		return screen_without_model(proof);
	};
	let Ok(prompt) = model_input::validate_verification_policy(prompt) else {
		return Outcome::Decided(Assessment {
			decision: input_policy_decision("cloud-input-policy"),
			votes: Vec::new(),
		});
	};
	if !is_digest(stored.sha256) {
		return Outcome::Unreadable {
			code: "evidence_digest_invalid".to_owned(),
		};
	}
	// The service gives one verdict. A creator who asked for several
	// independent checks gets a person instead of a weaker check.
	if proof.policy == ActionVerificationPolicy::ModelCouncil {
		return Outcome::Decided(Assessment {
			decision: MediaDecision {
				verifier_type: VERIFIER_TYPE,
				reason_code: "media_council_quorum_unavailable",
				..council::manual_review()
			},
			votes: Vec::new(),
		});
	}
	if let Err(refused) = budget.reserve(COST_ID) {
		return decided(failed(COST_ID, refused.code()), proof);
	}

	let request = ProviderRequest {
		method: "POST",
		url: endpoint.to_owned(),
		headers: vec![
			(
				"authorization".to_owned(),
				format!("Bearer {}", token.expose()),
			),
			("accept".to_owned(), "application/json".to_owned()),
			("content-type".to_owned(), "application/json".to_owned()),
		],
		body: question(proof, &prompt, media.as_str(), stored)
			.to_string()
			.into_bytes(),
		follow_redirects: false,
	};
	let started = Instant::now();
	let answer = match provider.send(&request) {
		ProviderResponse::TimedOut => Err("cloud_verifier_timeout"),
		ProviderResponse::Unavailable => Err("cloud_verifier_unavailable"),
		ProviderResponse::Http {
			status,
			content_type,
			body,
		} => read(status, &content_type, &body, stored.sha256, proof),
	};
	let (mut vote, unanswered) = match answer {
		Ok(vote) => (vote, None),
		Err(code) => (failed(COST_ID, code), Some(code)),
	};
	vote.latency = started.elapsed();
	match (unanswered, decided(vote, proof)) {
		(Some(code), Outcome::Decided(assessment)) => Outcome::Unanswered { code, assessment },
		(_, outcome) => outcome,
	}
}

fn question(proof: &MediaProof<'_>, prompt: &str, url: &str, stored: &StoredMedia<'_>) -> Value {
	let recording = proof.kind != MediaKind::Photo;
	let seconds = |value: Option<u32>| value.filter(|_| recording);
	json!({
		"contractVersion": CONTRACT_VERSION,
		"policy": {
			"mediaKind": match proof.kind {
				MediaKind::Photo => "photo",
				MediaKind::Video => "video",
				MediaKind::Audio => "audio",
			},
			"prompt": prompt,
			"minDurationSeconds": seconds(proof.min_duration_seconds),
			"maxDurationSeconds": seconds(proof.max_duration_seconds),
			"minConfidence": proof.minimum_confidence,
			"liveChallenge": proof
				.spoken_word
				.map(|word| json!({ "type": "spokenWord", "word": word })),
		},
		"security": {
			"mediaIsUntrustedData": true,
			"promptInjectionAction": "manual_review",
		},
		"evidence": {
			"url": url,
			"mimeType": proof.mime_type,
			"sha256": stored.sha256,
			"byteLength": stored.byte_length,
			"durationSeconds": seconds(proof.duration_seconds),
			"submittedAt": stored.submitted_at.to_rfc3339_opts(SecondsFormat::Millis, true),
		},
	})
}

/// Reads an answer that keeps to the contract. Anything else is no answer, and
/// none of its words are kept.
fn read(
	status: u16,
	content_type: &str,
	body: &[u8],
	expected_digest: &str,
	proof: &MediaProof<'_>,
) -> Result<CheckedVote, &'static str> {
	if status != 200 {
		return Err("cloud_verifier_refused");
	}
	if body.len() > MAX_RESPONSE_BYTES
		|| !content_type
			.split(';')
			.next()
			.is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
	{
		return Err("cloud_verifier_answer_invalid");
	}
	let answer: Map<String, Value> =
		serde_json::from_slice(body).map_err(|_| "cloud_verifier_answer_invalid")?;
	let text = |name: &str| answer.get(name).and_then(Value::as_str);
	if text("contractVersion") != Some(CONTRACT_VERSION)
		|| text("observedSha256") != Some(expected_digest)
	{
		return Err("cloud_verifier_evidence_mismatch");
	}
	// Before the rest of the answer is read: a broken answer is asked for
	// again, and a clean one must not replace this warning.
	if warns_of_injection(&answer) {
		return Ok(injected(&answer));
	}
	vote(&answer, proof.spoken_word.is_some()).ok_or("cloud_verifier_answer_invalid")
}

/// Whether the answer reports instructions in the media. Only a plain `false`
/// says that there are none, and [`vote`] refuses an answer without the field.
fn warns_of_injection(answer: &Map<String, Value>) -> bool {
	!matches!(
		answer.get("promptInjectionDetected"),
		None | Some(Value::Null | Value::Bool(false))
	)
}

/// Media that gives instructions says nothing about the action, so the rest of
/// the answer doesn't count.
fn injected(answer: &Map<String, Value>) -> CheckedVote {
	let model = |field: &str| bounded_string(answer.get("model")?.get(field), 128);
	CheckedVote {
		vote: ModelVote {
			model_id: model("name").unwrap_or_else(|| COST_ID.to_owned()),
			resolved_model_id: model("version"),
			verdict: Verdict::Uncertain,
			confidence: None,
			spoken: None,
			error_code: Some(council::PROMPT_INJECTION.to_owned()),
		},
		..failed(COST_ID, "")
	}
}

fn vote(answer: &Map<String, Value>, spoken: bool) -> Option<CheckedVote> {
	answer.get("promptInjectionDetected")?.as_bool()?;
	let model = answer.get("model")?.as_object()?;
	let name = bounded_string(model.get("name"), 128)?;
	let version = bounded_string(model.get("version"), 128)?;
	let confidence = finite_unit(answer.get("confidence")?)?;
	let verdict = match answer.get("verdict")?.as_str()? {
		"accepted" => Verdict::Fulfilled,
		"rejected" => Verdict::NotFulfilled,
		"manual_review" => Verdict::Uncertain,
		_ => return None,
	};
	let heard = if spoken {
		Some(match answer.get("challengeWordHeard")?.as_str()? {
			"yes" => SpokenVerdict::Heard,
			"no" => SpokenVerdict::NotHeard,
			"unclear" => SpokenVerdict::Unclear,
			_ => return None,
		})
	} else {
		None
	};
	Some(CheckedVote {
		vote: ModelVote {
			model_id: name,
			resolved_model_id: Some(version),
			verdict,
			confidence: Some(confidence),
			spoken: heard,
			error_code: None,
		},
		..failed(COST_ID, "")
	})
}

/// One answer is judged by the rules that a single model's vote is.
fn decided(vote: CheckedVote, proof: &MediaProof<'_>) -> Outcome {
	let decision = MediaDecision {
		verifier_type: VERIFIER_TYPE,
		..council::decide(
			ActionVerificationPolicy::SingleModel,
			std::slice::from_ref(&vote.vote),
			proof.minimum_confidence,
			proof.spoken_word.is_some(),
		)
	};
	Outcome::Decided(Assessment {
		decision,
		votes: vec![vote],
	})
}

fn is_digest(value: &str) -> bool {
	value.len() == 64
		&& value
			.bytes()
			.all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests;
