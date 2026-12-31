//! AI action drafts, within the daily limits of each account and of the server.

use std::collections::HashMap;

use chrono::Duration;
use chrono::NaiveTime;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_rpc as rpc;
use verily_api::ActionDraftSuggestion;
use verily_api::DraftInput;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_api::PhoneMotion;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;
use verily_verification::drafting::DraftError;
use verily_verification::drafting::DraftedAction;
use verily_verification::drafting::DraftedCheck;
use verily_verification::drafting::MediaProof;
use verily_verification::drafting::MotionProof;
use verily_verification::drafting::check_idea;
use verily_verification::openrouter_http::guardrail_confirmed;

use super::BackendHandle;
use super::db;
use super::me;
use super::require_active;
use crate::budget::alone;
use crate::schema::AiUsageRow;
use crate::schema::NewAiUsageRow;

const FEATURE: &str = "action_draft";
/// Drafts one account may have running at once.
const MOST_RUNNING: usize = 2;
/// A draft that never reported back stops counting as running after this.
const RUNNING_FOR: Duration = Duration::minutes(15);

/// Whether AI drafting is on, and how many drafts there are each day. Both
/// counts start again at midnight UTC, and a draft that failed still counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DraftAllowance {
	pub enabled: bool,
	/// For one account.
	pub per_day: usize,
	/// For all accounts together, so that many of them can't run up a bill.
	pub shared_per_day: usize,
}

impl Default for DraftAllowance {
	fn default() -> Self {
		Self {
			enabled: true,
			per_day: 20,
			shared_per_day: 500,
		}
	}
}

impl DraftAllowance {
	/// Reads `VERILY_AI_ENABLED`, `VERILY_AI_ACTION_DRAFT_DAILY_UNITS` and
	/// `VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS`. Production leaves drafting off until it is turned on, and turning it on
	/// needs the guardrail that every production model key needs.
	pub(super) fn configured(
		env: &HashMap<String, String>,
		is_production: bool,
	) -> Result<Self, &'static str> {
		let value = |name: &str| env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty());
		let enabled = match value("VERILY_AI_ENABLED")
			.map(str::to_ascii_lowercase)
			.as_deref()
		{
			None => !is_production,
			Some("true" | "1" | "yes") => true,
			Some("false" | "0" | "no") => false,
			Some(_) => return Err("VERILY_AI_ENABLED must be true or false"),
		};
		if is_production && enabled && !guardrail_confirmed(env) {
			return Err(
				"VERILY_AI_ENABLED=true in production needs VERILY_OPENROUTER_PROMPT_INJECTION_GUARD=block and VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED=true",
			);
		}
		let units = |name: &str, default: usize, most: usize| match value(name) {
			None => Some(default),
			Some(units) => units
				.parse()
				.ok()
				.filter(|units| (1..=most).contains(units)),
		};
		let default = Self::default();
		Ok(Self {
			enabled,
			per_day: units("VERILY_AI_ACTION_DRAFT_DAILY_UNITS", default.per_day, 1000)
				.ok_or("VERILY_AI_ACTION_DRAFT_DAILY_UNITS must be from 1 to 1000")?,
			shared_per_day: units(
				"VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS",
				default.shared_per_day,
				100_000,
			)
			.ok_or("VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS must be from 1 to 100000")?,
		})
	}
}

/// Drafts an editable action from a creator's idea.
///
/// An action, because the model takes seconds to answer and must not hold a
/// transaction open, and because a draft that fails must still count.
pub async fn draft_action_from_prompt(
	cx: &rpc::ActionCx,
	prompt: String,
) -> rpc::Result<ActionDraftSuggestion> {
	let creator = me(cx.context())?;
	let backend = cx
		.context()
		.get::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	let system = backend
		.0
		.db
		.as_ref()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?
		.system("count an AI draft");
	require_active(&system, creator).await?;
	let idea = check_idea(&prompt).map_err(|_| rpc::Error::invalid("promptRefused"))?;
	let allowance = backend.0.draft_allowance;
	if !allowance.enabled {
		return Err(rpc::Error::conflict("draftingPaused"));
	}
	let generator = backend.0.draft_generator.clone();
	if !generator.is_available() {
		return Err(rpc::Error::conflict("draftingUnavailable"));
	}

	let draft = reserve(&system, creator, allowance).await.map_err(db)??;
	// A creator who leaves must not leave the draft counted as running, so it
	// runs to its end on its own.
	let drafted = tokio::spawn(async move {
		let drafted = generator.generate(&idea).await;
		if let Err(error) = finish(&system, draft, drafted.is_ok()).await {
			tracing::warn!(%error, "An AI draft's outcome was not recorded");
		}
		drafted
	})
	.await
	.unwrap_or(Err(DraftError::Failed));
	drafted.map(suggestion).map_err(|error| match error {
		DraftError::Refused => rpc::Error::invalid("promptRefused"),
		DraftError::Unavailable => rpc::Error::conflict("draftingUnavailable"),
		DraftError::Failed => rpc::Error::conflict("draftFailed"),
	})
}

/// Commits one draft against the account's day and everyone's before any model
/// is called.
async fn reserve(
	system: &Db,
	account: Id<AuthAccount>,
	allowance: DraftAllowance,
) -> Result<rpc::Result<Id<AiUsageRow>>, DbError> {
	system
		.transaction(async |tx| {
			alone(tx, "drafts").await?;
			let now = Utc::now();
			let midnight = now.date_naive().and_time(NaiveTime::MIN).and_utc();
			let running_since = now - RUNNING_FOR;
			let recent = AiUsageRow::query()
				.filter(|row| {
					row.account_id.eq(account)
						& row.feature.eq(FEATURE)
						& row.created_at.gte(midnight.min(running_since))
				})
				.all(tx)
				.await?;
			if recent.iter().filter(|r| r.created_at >= midnight).count() >= allowance.per_day {
				return Ok(Err(rpc::Error::conflict("draftAllowanceUsed")));
			}
			let running = recent
				.iter()
				.filter(|row| row.status == "reserved" && row.created_at > running_since)
				.count();
			if running >= MOST_RUNNING {
				return Ok(Err(rpc::Error::conflict("draftsRunning")));
			}
			let everyone = AiUsageRow::query()
				.filter(|row| row.feature.eq(FEATURE) & row.created_at.gte(midnight))
				.count(tx)
				.await?;
			if usize::try_from(everyone).unwrap_or(usize::MAX) >= allowance.shared_per_day {
				tracing::warn!("All AI drafts for today are used");
				return Ok(Err(rpc::Error::conflict("draftingPaused")));
			}
			let row = NewAiUsageRow {
				account_id: account,
				feature: FEATURE.to_owned(),
				status: "reserved".to_owned(),
				completed_at: None,
			}
			.insert(tx)
			.await?;
			Ok(Ok(row.id))
		})
		.await
}

async fn finish(system: &Db, draft: Id<AiUsageRow>, succeeded: bool) -> Result<(), DbError> {
	let status = if succeeded { "succeeded" } else { "failed" };
	AiUsageRow::update()
		.filter(|row| row.id.eq(draft) & row.status.eq("reserved"))
		.set(|row| row.status, status.to_owned())
		.set(|row| row.completed_at, Some(Utc::now()))
		.run(system)
		.await?;
	Ok(())
}

/// The editor's form of a draft. Money is never part of it.
fn suggestion(drafted: DraftedAction) -> ActionDraftSuggestion {
	let mut draft = DraftInput {
		title: drafted.title,
		summary: drafted.description,
		place_name: "Anywhere".to_owned(),
		radius_meters: 0,
		schedule: schedule(drafted.daily, drafted.time_zone),
		proofs: Vec::new(),
		..DraftInput::blank()
	};
	for proof in drafted.proofs {
		let rule = |kind| ProofRule::new(kind, &proof.title, &proof.instructions);
		let rule = match proof.check {
			DraftedCheck::Media {
				media,
				verification_prompt,
			} => {
				let (kind, seconds) = match media {
					MediaProof::Photo => (ProofKind::Photo, None),
					MediaProof::Video {
						min_seconds,
						max_seconds,
					} => (ProofKind::Video, Some((min_seconds, max_seconds))),
					MediaProof::Audio {
						min_seconds,
						max_seconds,
					} => (ProofKind::Audio, Some((min_seconds, max_seconds))),
				};
				let mut rule = rule(kind);
				rule.check = ProofCheck::Media {
					prompt: verification_prompt,
					local_check: None,
				};
				if let (Some(recording), Some((min, max))) = (&mut rule.recording, seconds) {
					recording.min_seconds = min;
					recording.max_seconds = max;
				}
				rule
			}
			DraftedCheck::Location {
				point,
				radius_meters,
			} => {
				"Choose a place".clone_into(&mut draft.place_name);
				#[allow(
					clippy::cast_possible_truncation,
					reason = "the draft holds a radius of 10 to 50 000 metres"
				)]
				{
					draft.radius_meters = radius_meters.round() as i64;
				}
				(draft.latitude, draft.longitude) = point.unzip();
				rule(ProofKind::Presence)
			}
			DraftedCheck::Motion(motion) => {
				draft.motion = Some(match motion {
					MotionProof::Rotation { repetitions } => PhoneMotion::Rotation { repetitions },
					MotionProof::Shake { repetitions } => PhoneMotion::Shake { repetitions },
					MotionProof::Stillness { seconds } => PhoneMotion::Stillness { seconds },
				});
				rule(ProofKind::Movement)
			}
		};
		draft.proofs.push(rule.kind);
		draft.proof_rules.push(rule);
	}
	ActionDraftSuggestion {
		draft,
		safety_notes: drafted.safety_notes,
		assumptions: drafted.assumptions,
	}
}

/// A daily action needs a real time zone, because its day ends at midnight
/// there. Any other becomes UTC, and so does every other name for it. That's
/// what the model answers when the idea names no place, and the form then takes
/// the creator's own.
fn schedule(daily: bool, time_zone: String) -> Option<DraftSchedule> {
	daily.then(|| {
		let schedule = DraftSchedule {
			recurrence: DraftRecurrence::Daily,
			..DraftSchedule::default()
		};
		if super::time_zone::time_zone(&time_zone).is_ok_and(|zone| !zone.is_utc()) {
			DraftSchedule {
				time_zone,
				..schedule
			}
		} else {
			schedule
		}
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	const GUARD: (&str, &str) = ("VERILY_OPENROUTER_PROMPT_INJECTION_GUARD", "block");
	const CONFIRMED: (&str, &str) = ("VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED", "true");

	fn configured(
		settings: &[(&str, &str)],
		is_production: bool,
	) -> Result<DraftAllowance, &'static str> {
		let settings = settings
			.iter()
			.map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
			.collect();
		DraftAllowance::configured(&settings, is_production)
	}

	#[test]
	fn production_drafts_only_once_it_is_turned_on() {
		for blank in [&[][..], &[("VERILY_AI_ENABLED", " ")][..]] {
			assert!(!configured(blank, true).unwrap().enabled);
			assert!(configured(blank, false).unwrap().enabled);
		}
		for (value, enabled) in [
			("true", true),
			("YES", true),
			("1", true),
			("false", false),
			("0", false),
		] {
			let settings = [("VERILY_AI_ENABLED", value), GUARD, CONFIRMED];
			assert_eq!(configured(&settings, true).unwrap().enabled, enabled);
		}
		assert!(configured(&[("VERILY_AI_ENABLED", "maybe")], false).is_err());
	}

	#[test]
	fn production_will_not_draft_without_a_confirmed_guardrail() {
		let on = ("VERILY_AI_ENABLED", "true");
		for settings in [
			&[on][..],
			&[on, GUARD],
			&[on, CONFIRMED],
			&[
				on,
				GUARD,
				(
					"VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED",
					"false",
				),
			],
			&[
				on,
				("VERILY_OPENROUTER_PROMPT_INJECTION_GUARD", "flag"),
				CONFIRMED,
			],
		] {
			assert!(configured(settings, true).is_err(), "{settings:?}");
			assert!(configured(settings, false).unwrap().enabled);
		}
	}

	#[test]
	fn the_daily_allowances_are_twenty_and_five_hundred_unless_set() {
		let per_day = |value| {
			configured(&[("VERILY_AI_ACTION_DRAFT_DAILY_UNITS", value)], true)
				.map(|allowance| allowance.per_day)
		};
		assert_eq!(per_day(""), Ok(20));
		assert_eq!(per_day("5"), Ok(5));
		for wrong in ["0", "1001", "-1", "many"] {
			assert!(per_day(wrong).is_err(), "{wrong}");
		}
		let shared = |value| {
			configured(
				&[("VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS", value)],
				true,
			)
			.map(|allowance| allowance.shared_per_day)
		};
		assert_eq!(shared(""), Ok(500));
		assert_eq!(shared("100000"), Ok(100_000));
		for wrong in ["0", "100001", "-1", "none"] {
			assert!(shared(wrong).is_err(), "{wrong}");
		}
	}
}
