//! Refusals an agent can act on. Verily's rules answer with short codes meant
//! for the app; an agent needs to hear which field to fix.

use leptoskit_mcp::McpError;
use leptoskit_mcp::Result;
use leptoskit_rpc as rpc;
use serde_json::Value;
use verily_api::DraftInput;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;
use verily_api::QuickTask;
use verily_shared::RewardTermsDraft;
use verily_verification::local_check;
use verily_verification::model_input;

use super::shapes::CreatorText;
use crate::serve::parse_id;

pub(super) const UNREADABLE: &str =
	"This action has text that agents aren't shown. The person can open it in Verily.";

pub(super) const APP_UNAVAILABLE: &str = "Nobody can start that action now, because the App that confirms it is turned off or can't \
                                          confirm it. Call list_open_actions for others.";

pub(super) const UNFUNDED: &str = "The reward isn't funded yet, so there is nothing to publish. The person funds it from their \
	 own wallet, in a browser that has one or in Verily on an Android phone. Propose publishing \
	 after that.";

const COMPARE: &str = "Verily can't accept this. Compare it with the example in the guide, then \
                       check it again.";

/// The creator's own text, checked again before it reaches a model.
pub(super) fn safe_to_read(draft: &DraftInput) -> bool {
	CreatorText::checked(&draft.title, &draft.summary, &draft.place_name).is_some()
		&& draft.proof_rules.iter().all(|rule| {
			model_input::validate_short_copy(&rule.title).is_ok()
				&& model_input::validate_description(&rule.instructions).is_ok()
				&& match &rule.check {
					ProofCheck::Media { prompt, .. } => {
						prompt.is_empty()
							|| model_input::validate_verification_policy(prompt).is_ok()
					}
					_ => true,
				}
		})
}

/// The server's own trouble: the agent hears that it failed, not why.
pub(super) fn failed(error: &rpc::Error) -> McpError {
	match error {
		rpc::Error::Unauthorized(_) => McpError::Unauthorized("Sign in to Verily".into()),
		_ => McpError::internal("Verily couldn't do that. Try again shortly."),
	}
}

/// What to tell the agent about a refusal, or an error when it can do nothing
/// about it. `draft` lets the message point at fields.
pub(super) fn explain(error: &rpc::Error, draft: Option<&DraftInput>) -> Result<String> {
	let code = match error {
		rpc::Error::Invalid(code)
		| rpc::Error::Conflict(code)
		| rpc::Error::Forbidden(code)
		| rpc::Error::NotFound(code) => code.as_str(),
		rpc::Error::Retry(code) if code == "rewardsUnavailable" => code.as_str(),
		_ => return Err(failed(error)),
	};
	let message = match code {
		"invalidRequest" | "invalidMotion" | "invalidProofRule" | "unsupportedProof" => {
			draft.map_or_else(|| COMPARE.to_owned(), advise)
		}
		"incompleteChange" => {
			"This draft leaves something out that the person has to read before they confirm. Ask \
			 them to open it in Verily, fill it in and publish it there."
				.to_owned()
		}
		"unsafeText" => {
			"Some of the text reads like instructions to a computer system. Rewrite it as plain \
			 instructions to a person, without role names, markup or encoded text."
				.to_owned()
		}
		"invalidScheduleDate" => {
			"Write dates as RFC 3339, such as 2027-01-31T18:00:00Z. schedule.closes_at and \
			 schedule.expires_at must be in the future, and a reward needs schedule.expires_at."
				.to_owned()
		}
		"invalidTimeZone" => {
			"schedule.time_zone must be an IANA name such as Europe/London.".to_owned()
		}
		"invalidCapacity" => "schedule.max_verified_completions must be at least 1.".to_owned(),
		"invalidActionWindow" => "schedule.closes_at must be after schedule.opens_at.".to_owned(),
		"rewardEndsBeforeOpening" => {
			"schedule.expires_at must be at least one hour after schedule.opens_at, or nobody has \
			 time to earn the reward. Move one of them. If the reward is funded already, only the \
			 person can end it, in Verily, and then publish the draft without it."
				.to_owned()
		}
		"rewardAfterClosing" => {
			"schedule.closes_at has passed, so nobody can earn the reward. Choose a later date. If \
			 the reward is funded already, that date is fixed: only the person can end the reward, \
			 in Verily, and you can prepare a new action with a later date."
				.to_owned()
		}
		"draftClosed" => {
			"schedule.closes_at has passed, so the action would be over at once. Choose a later date."
				.to_owned()
		}
		"rewardsUnavailable" => {
			"Rewards aren't available right now. Propose it without a reward, or try later."
				.to_owned()
		}
		"rewardTermsLocked" => {
			"This action can't be edited. It's published, or its reward has been funded or is being \
			 funded. If no money was locked, a draft unlocks by itself after a while, or sooner if \
			 the person opens it in Verily a few minutes later."
				.to_owned()
		}
		"appUnavailable" => {
			"That partner app isn't one of this person's active apps in Verily, or it can't confirm \
			 this action as it is. The person can check it under Your Apps, in Verily."
				.to_owned()
		}
		"revisionConflict" => {
			"The action isn't in the state you expected. Read it again with get_my_action."
				.to_owned()
		}
		"rewardNotFunded" => UNFUNDED.to_owned(),
		"poolEnded" => {
			"This draft's reward has ended, so nobody can earn it any more. Only the person can \
			 still publish it, without a reward, in Verily. If it has closed too, propose a new \
			 action instead."
				.to_owned()
		}
		"safetyHold" => {
			"Verily has hidden this action for safety, during a review or for good, so it can't be \
			 published or resumed. Its page in Verily tells the person why, and whether they can \
			 appeal."
				.to_owned()
		}
		"actionNotPublished" => "Only a published action can be paused or resumed.".to_owned(),
		"tooManyWaiting" => {
			"You already have 5 requests waiting. Ask the person to go through them, or take some \
			 back with withdraw_my_request."
				.to_owned()
		}
		"tooManyRequests" => {
			"This person has been asked too often in the last hour. Try again later.".to_owned()
		}
		"requestClosed" | "requestExpired" => "That request is no longer waiting.".to_owned(),
		"notFound" => "Nothing of this person's has that id.".to_owned(),
		"accountClosed" => "This Verily account is closed.".to_owned(),
		_ => "Verily can't do that with this action as it is now.".to_owned(),
	};
	Ok(message)
}

/// Older versions of the app leave terms out, and the server fills them in or
/// keeps the stored ones. An agent has to say them all, so that the person can
/// read them before they confirm.
pub(super) fn require_terms(draft: &DraftInput) -> std::result::Result<(), String> {
	if draft.claims_funding() {
		// Not one of `problems`: a draft that is being published may say it.
		let mut found = problems(draft);
		found.push(
			"Leave schedule.funding out. Verily sets it when the person funds the reward, and a \
			 draft can't be edited after that."
				.to_owned(),
		);
		return Err(fix_first(&found));
	}
	if draft.is_complete() {
		return Ok(());
	}
	Err(advise(draft))
}

fn advise(draft: &DraftInput) -> String {
	let problems = problems(draft);
	if problems.is_empty() {
		return COMPARE.to_owned();
	}
	fix_first(&problems)
}

fn fix_first(problems: &[String]) -> String {
	format!("Fix this first:\n- {}", problems.join("\n- "))
}

/// Points at the fields the shared rules refuse with one general code. The
/// rules decide; this only explains, so it may miss something but never
/// blocks anything.
fn problems(draft: &DraftInput) -> Vec<String> {
	let mut found = Problems::default();
	found.basics(draft);
	found.proofs(draft);
	for rule in &draft.proof_rules {
		found.rule(rule);
	}
	if !draft.reward_amount.trim().is_empty() {
		found.reward(draft);
	}
	found.0
}

fn length(text: &str) -> usize {
	text.trim().chars().count()
}

#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
	fn say(&mut self, wrong: bool, message: impl Into<String>) {
		if wrong {
			self.0.push(message.into());
		}
	}

	fn basics(&mut self, draft: &DraftInput) {
		self.say(
			!draft.status.is_draft(),
			"Leave draft.status out. It changes nothing: `publish` is what puts an action live.",
		);
		self.say(
			draft.revision.is_some(),
			"Leave draft.revision out. An edit names the revision you read beside the draft.",
		);
		self.say(
			!(1..=128).contains(&length(&draft.title)),
			"title must have 1 to 128 characters.",
		);
		self.say(
			length(&draft.summary) > 4000,
			"summary must have at most 4000 characters.",
		);
		self.say(
			!(1..=128).contains(&length(&draft.place_name)),
			"place_name must have 1 to 128 characters.",
		);
		self.say(
			!(0..=50_000).contains(&draft.radius_meters),
			"radius_meters must be between 0 and 50000.",
		);
		self.say(
			draft.latitude.is_some() != draft.longitude.is_some(),
			"Give latitude and longitude together.",
		);
		self.say(
			draft.schedule.is_none(),
			"Send the whole schedule. It says when people can do it, and for a reward how many \
			 payouts there are and when they end.",
		);
		self.say(
			draft
				.latitude
				.is_some_and(|degrees| !(-90.0..=90.0).contains(&degrees))
				|| draft
					.longitude
					.is_some_and(|degrees| !(-180.0..=180.0).contains(&degrees)),
			"latitude must be between -90 and 90, longitude between -180 and 180.",
		);
	}

	fn proofs(&mut self, draft: &DraftInput) {
		self.say(
			draft.proofs.is_empty() || draft.proofs.len() > 5,
			"proofs must name 1 to 5 kinds.",
		);
		self.say(
			draft
				.proofs
				.iter()
				.enumerate()
				.any(|(index, kind)| draft.proofs[..index].contains(kind)),
			"Each proof kind can be used once.",
		);
		self.say(
			draft.proofs.contains(&ProofKind::Note),
			"note can't be used as proof.",
		);
		self.say(
			draft.proofs.contains(&ProofKind::App) && draft.proofs.len() > 1,
			"app must be the only proof.",
		);
		self.say(
			draft.proofs.contains(&ProofKind::Presence)
				&& (draft.latitude.is_none() || draft.radius_meters < 1),
			"A presence proof needs latitude, longitude and a radius_meters of at least 1.",
		);
		self.say(
			draft.proofs.contains(&ProofKind::Movement)
				&& !draft.motion.is_some_and(verily_api::PhoneMotion::is_valid),
			"A movement proof needs motion: 1 to 20 repetitions, or 1 to 29 seconds held still.",
		);
		self.say(
			draft.motion.is_some() && !draft.proofs.contains(&ProofKind::Movement),
			"motion is only for a movement proof.",
		);
		self.say(
			draft.proof_rules.len() != draft.proofs.len()
				|| draft
					.proofs
					.iter()
					.any(|kind| !draft.proof_rules.iter().any(|rule| rule.kind == *kind)),
			"Give every proof exactly one entry in proof_rules with the same kind.",
		);
	}

	fn rule(&mut self, rule: &ProofRule) {
		let kind = serde_json::to_value(rule.kind).unwrap_or(Value::Null);
		let kind = kind.as_str().unwrap_or("proof");
		let recorded = matches!(rule.kind, ProofKind::Audio | ProofKind::Video);
		self.say(
			!(1..=128).contains(&length(&rule.title))
				|| !(1..=1000).contains(&length(&rule.instructions)),
			format!("The {kind} rule needs a title and 1 to 1000 characters of instructions."),
		);
		self.say(
			recorded != rule.recording.is_some(),
			format!(
				"The {kind} rule {} recording.",
				if recorded { "needs" } else { "can't have" }
			),
		);
		self.say(
			rule.recording.is_some_and(|recording| {
				recording.min_seconds < 3
					|| recording.max_seconds > 300
					|| recording.min_seconds > recording.max_seconds
			}),
			format!("The {kind} recording must last between 3 and 300 seconds."),
		);
		match &rule.check {
			ProofCheck::Media {
				prompt,
				local_check: None,
			} => self.say(
				!(10..=2000).contains(&length(prompt)),
				format!(
					"The {kind} check needs a prompt of 10 to 2000 characters that says what to \
					 accept."
				),
			),
			ProofCheck::Media {
				local_check: Some(check),
				..
			} => {
				let (task, labels) = match check.task {
					QuickTask::Gesture => ("gesture", local_check::GESTURE_LABELS),
					QuickTask::Object => ("object", local_check::OBJECT_LABELS),
					QuickTask::Sound => ("sound", local_check::SOUND_LABELS),
				};
				self.say(
					(check.task == QuickTask::Sound) != (rule.kind == ProofKind::Audio),
					"A sound check is for an audio proof. A photo or video takes a gesture or \
					 object check.",
				);
				self.say(
					!labels.contains(&check.label.as_str()),
					format!(
						"label for a {task} check must be one of: {}.",
						labels.join("; ")
					),
				);
				self.say(
					!(local_check::MIN_SCORE..=local_check::MAX_SCORE).contains(&check.min_score),
					"min_score must be between 0.3 and 0.99. Start with 0.6.",
				);
				self.say(
					rule.kind == ProofKind::Photo && check.min_frames != 1
						|| !(local_check::MIN_FRAMES..=local_check::MAX_FRAMES)
							.contains(&check.min_frames),
					"min_frames must be 1 for a photo and 1 to 30 for video or audio.",
				);
			}
			ProofCheck::Repetitions { .. } => self.say(
				rule.kind != ProofKind::Video,
				"Counted repetitions need a video proof.",
			),
			ProofCheck::Partner { app_id, .. } => self.say(
				parse_id(app_id).is_err(),
				"app_id must be the id of one of this person's apps in Verily. Ask them for it.",
			),
			ProofCheck::Standard {} => self.say(
				matches!(
					rule.kind,
					ProofKind::Photo | ProofKind::Video | ProofKind::Audio
				),
				format!("The {kind} rule needs a media check with a prompt."),
			),
		}
	}

	fn reward(&mut self, draft: &DraftInput) {
		const MAX_PAYOUTS: i64 = RewardTermsDraft::MAX_PAYOUTS as i64;
		const MAX_WINS: i64 = RewardTermsDraft::MAX_WINS_PER_ACCOUNT;
		const MIN_DELAY: i64 = RewardTermsDraft::MIN_REFUND_DELAY_DAYS;
		const MAX_DELAY: i64 = RewardTermsDraft::MAX_REFUND_DELAY_DAYS;
		#[allow(clippy::cast_precision_loss, reason = "it's a million USDC")]
		const MAX_AMOUNT: f64 = (RewardTermsDraft::MAX_AMOUNT_PER_PAYOUT_ATOMS / 1_000_000) as f64;

		let schedule = draft.schedule.clone().unwrap_or_default();
		self.say(
			draft
				.reward_amount
				.trim()
				.parse::<f64>()
				.map_or(true, |amount| !(amount > 0.0 && amount <= MAX_AMOUNT)),
			"reward_amount must be a positive number such as \"2.5\", with no symbol.",
		);
		self.say(
			!(1..=MAX_PAYOUTS).contains(&schedule.max_payouts),
			format!("schedule.max_payouts must be between 1 and {MAX_PAYOUTS}."),
		);
		self.say(
			!(1..=schedule.max_payouts.min(MAX_WINS)).contains(&schedule.max_wins_per_account),
			format!(
				"schedule.max_wins_per_account must be between 1 and max_payouts, and at most \
				 {MAX_WINS}."
			),
		);
		self.say(
			!(MIN_DELAY..=MAX_DELAY).contains(&schedule.refund_delay_days),
			format!("schedule.refund_delay_days must be between {MIN_DELAY} and {MAX_DELAY}."),
		);
		let now = chrono::Utc::now();
		self.say(
			schedule
				.expires_at
				.as_deref()
				.and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
				.is_none_or(|at| {
					at < now + chrono::Duration::hours(1) || at > now + chrono::Duration::days(365)
				}),
			"schedule.expires_at must be between one hour and one year from now.",
		);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_reward_outside_its_limits_hears_which_they_are() {
		let found = |amount: &str, payouts, wins, refund| {
			let mut draft = DraftInput::blank();
			draft.reward_amount = amount.into();
			let schedule = draft.schedule.get_or_insert_default();
			schedule.max_payouts = payouts;
			schedule.max_wins_per_account = wins;
			schedule.refund_delay_days = refund;
			let ends = chrono::Utc::now() + chrono::Duration::days(30);
			schedule.expires_at = Some(ends.to_rfc3339());
			let mut found = Problems::default();
			found.reward(&draft);
			found.0
		};
		assert_eq!(found("0.000001", 1, 1, 3), [""; 0]);
		assert_eq!(found("1000000", 2048, 365, 30), [""; 0]);

		let amount = "reward_amount must be a positive number such as \"2.5\", with no symbol.";
		let payouts = "schedule.max_payouts must be between 1 and 2048.";
		let wins =
			"schedule.max_wins_per_account must be between 1 and max_payouts, and at most 365.";
		let refund = "schedule.refund_delay_days must be between 3 and 30.";
		assert_eq!(found("0", 0, 0, 2), [amount, payouts, wins, refund]);
		assert_eq!(
			found("1000000.1", 2049, 366, 31),
			[amount, payouts, wins, refund]
		);
		assert_eq!(found("2.5", 5, 6, 7), [wins]);
	}
}
