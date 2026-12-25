//! What external AI checks may cost.
//!
//! The costs are approved by whoever deploys the server: for each pinned
//! model, the most one call can cost with the media and output limits in
//! force. What a provider reports afterwards is kept for audit and never
//! gives a call back or raises a limit.

use std::collections::BTreeMap;
use std::collections::HashMap;

use crate::config::ConfigError;
use crate::config::setting;

/// The most any deployment may approve for one attempt, in millionths of a
/// US dollar. Raising it is a reviewed change, not a setting.
pub const MAX_MICROS_PER_ATTEMPT: i64 = 50_000;
/// The most calls any deployment may approve for one attempt, counting every
/// proof, council member, and retry.
pub const MAX_CALLS_PER_ATTEMPT: i64 = 12;
/// What all checks in 24 hours may cost unless the deployment says otherwise.
pub const DEFAULT_MICROS_PER_DAY: i64 = 25_000_000;
const MAX_MICROS_PER_DAY: i64 = 10_000_000_000;

/// Why a model was not called. The proof goes to a person instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BudgetError {
	/// Nobody approved a cost for this model.
	#[error("no cost is approved for this model")]
	Unapproved,
	/// The call would pass a limit.
	#[error("the budget for AI checks is used")]
	Exhausted,
	/// The budget could not be read or written.
	#[error("the budget for AI checks is unavailable")]
	Unavailable,
}

impl BudgetError {
	/// The code kept on the failed vote.
	#[must_use]
	pub const fn code(self) -> &'static str {
		match self {
			Self::Unapproved => "verification_budget_unapproved",
			Self::Exhausted => "verification_budget_exhausted",
			Self::Unavailable => "verification_budget_unavailable",
		}
	}

	/// The refusal that a stored code names.
	#[must_use]
	pub fn from_code(code: &str) -> Option<Self> {
		[Self::Unapproved, Self::Exhausted, Self::Unavailable]
			.into_iter()
			.find(|refusal| refusal.code() == code)
	}
}

/// What was already reserved when one more call is asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reserved {
	pub attempt_calls: i64,
	pub attempt_micros: i64,
	pub day_micros: i64,
}

/// The approved limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostPolicy {
	version: String,
	model_max_cost_micros: BTreeMap<String, i64>,
	max_calls_per_attempt: i64,
	max_micros_per_attempt: i64,
	max_micros_per_day: i64,
}

impl CostPolicy {
	/// Reads the policy for exactly the models this server may ask.
	///
	/// # Errors
	///
	/// When a value is missing, malformed, or past what any deployment may
	/// approve, or when a council could not finish within the limits.
	pub fn from_env(
		environment: &HashMap<String, String>,
		primary: &str,
		council: &[String],
	) -> Result<Self, ConfigError> {
		let version = setting(environment, "VERILY_AI_COST_POLICY_VERSION")
			.filter(|version| is_identifier(version))
			.ok_or(ConfigError::Invalid(
				"VERILY_AI_COST_POLICY_VERSION must name the approved cost policy in 8 to 80 characters",
			))?;
		let model_max_cost_micros =
			setting(environment, "VERILY_AI_MODEL_MAX_COST_MICROS").and_then(costs);
		let model_max_cost_micros = model_max_cost_micros.ok_or(ConfigError::Invalid(
			"VERILY_AI_MODEL_MAX_COST_MICROS must list model=micros pairs, each from 1 to 50000",
		))?;
		let max_calls_per_attempt = bounded(
			setting(environment, "VERILY_AI_MAX_CALLS_PER_ATTEMPT"),
			MAX_CALLS_PER_ATTEMPT,
		)
		.ok_or(ConfigError::Invalid(
			"VERILY_AI_MAX_CALLS_PER_ATTEMPT must be from 1 to 12",
		))?;
		let max_micros_per_attempt = bounded(
			setting(environment, "VERILY_AI_MAX_MICROS_PER_ATTEMPT"),
			MAX_MICROS_PER_ATTEMPT,
		)
		.ok_or(ConfigError::Invalid(
			"VERILY_AI_MAX_MICROS_PER_ATTEMPT must be from 1 to 50000",
		))?;
		let max_micros_per_day = match setting(environment, "VERILY_AI_MAX_MICROS_PER_DAY") {
			None => Some(DEFAULT_MICROS_PER_DAY),
			value => bounded(value, MAX_MICROS_PER_DAY),
		}
		.ok_or(ConfigError::Invalid(
			"VERILY_AI_MAX_MICROS_PER_DAY must be from 1 to 10000000000",
		))?;

		let named = |model: &str| primary == model || council.iter().any(|id| id == model);
		if !model_max_cost_micros.keys().all(|model| named(model))
			|| !council
				.iter()
				.map(String::as_str)
				.chain([primary])
				.all(|model| model_max_cost_micros.contains_key(model))
		{
			return Err(ConfigError::Invalid(
				"VERILY_AI_MODEL_MAX_COST_MICROS must price every pinned model and no other",
			));
		}
		let council_cost: i64 = council
			.iter()
			.map(|model| model_max_cost_micros[model.as_str()])
			.sum();
		if council_cost.max(model_max_cost_micros[primary]) > max_micros_per_attempt
			|| i64::try_from(council.len()).unwrap_or(i64::MAX) > max_calls_per_attempt
			|| max_micros_per_attempt > max_micros_per_day
		{
			return Err(ConfigError::Invalid(
				"the AI cost policy is too small for one check by the council",
			));
		}
		Ok(Self {
			version: version.to_owned(),
			model_max_cost_micros,
			max_calls_per_attempt,
			max_micros_per_attempt,
			max_micros_per_day,
		})
	}

	/// The name kept with every reservation made under this policy.
	#[must_use]
	pub fn version(&self) -> &str {
		&self.version
	}

	/// The cost to reserve for one more call to `model`.
	///
	/// # Errors
	///
	/// When the model has no approved cost, or the call would pass a limit.
	pub fn approve(&self, model: &str, reserved: Reserved) -> Result<i64, BudgetError> {
		let cost = *self
			.model_max_cost_micros
			.get(model)
			.ok_or(BudgetError::Unapproved)?;
		let fits =
			|used: i64, limit: i64| used >= 0 && used.checked_add(cost).is_some_and(|n| n <= limit);
		if (0..self.max_calls_per_attempt).contains(&reserved.attempt_calls)
			&& fits(reserved.attempt_micros, self.max_micros_per_attempt)
			&& fits(reserved.day_micros, self.max_micros_per_day)
		{
			Ok(cost)
		} else {
			Err(BudgetError::Exhausted)
		}
	}
}

fn is_identifier(value: &str) -> bool {
	(8..=80).contains(&value.len())
		&& value.starts_with(|first: char| first.is_ascii_alphanumeric())
		&& value
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

fn bounded(value: Option<&str>, maximum: i64) -> Option<i64> {
	value?
		.parse()
		.ok()
		.filter(|value| (1..=maximum).contains(value))
}

fn costs(value: &str) -> Option<BTreeMap<String, i64>> {
	let mut costs = BTreeMap::new();
	for entry in value.split(',').map(str::trim).filter(|e| !e.is_empty()) {
		let (model, cost) = entry.rsplit_once('=')?;
		let model = model.trim();
		let cost = bounded(Some(cost.trim()), MAX_MICROS_PER_ATTEMPT)?;
		if model.is_empty() || costs.insert(model.to_owned(), cost).is_some() {
			return None;
		}
	}
	(!costs.is_empty()).then_some(costs)
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;
	use crate::config::GEMINI_FLASH;
	use crate::config::GEMINI_FLASH_LITE;
	use crate::config::GEMMA;
	use crate::config::GLM_FLASH;

	/// Settings that approve the default models, for any test that needs a
	/// server that may call one.
	pub(crate) fn approved() -> HashMap<String, String> {
		[
			("VERILY_AI_COST_POLICY_VERSION", "test-costs-1".to_owned()),
			(
				"VERILY_AI_MODEL_MAX_COST_MICROS",
				format!("{GEMINI_FLASH_LITE}=2000,{GEMMA}=3000, {GLM_FLASH} = 4000"),
			),
			("VERILY_AI_MAX_CALLS_PER_ATTEMPT", "6".to_owned()),
			("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "18000".to_owned()),
		]
		.map(|(name, value)| (name.to_owned(), value))
		.into()
	}

	/// Settings for a deployment with a verification service of its own.
	pub(crate) fn own_service() -> HashMap<String, String> {
		[
			("VERILY_MEDIA_VERIFIER_MODE", "cloud".to_owned()),
			(
				"VERILY_MEDIA_VERIFIER_URL",
				"https://verifier.example.test/verify".to_owned(),
			),
			("VERILY_AI_COST_POLICY_VERSION", "test-costs-1".to_owned()),
			(
				"VERILY_AI_MODEL_MAX_COST_MICROS",
				format!("{}=9000", crate::cloud_verifier::COST_ID),
			),
			("VERILY_AI_MAX_CALLS_PER_ATTEMPT", "3".to_owned()),
			("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "27000".to_owned()),
		]
		.map(|(name, value)| (name.to_owned(), value))
		.into()
	}

	fn policy(change: &[(&str, &str)]) -> Result<CostPolicy, ConfigError> {
		let mut environment = approved();
		for (name, value) in change {
			environment.insert((*name).to_owned(), (*value).to_owned());
		}
		let council = [GEMINI_FLASH_LITE, GEMMA, GLM_FLASH].map(str::to_owned);
		CostPolicy::from_env(&environment, GEMINI_FLASH_LITE, &council)
	}

	#[test]
	fn a_call_is_approved_until_it_would_pass_a_limit() {
		let policy = policy(&[("VERILY_AI_MAX_MICROS_PER_DAY", "20000")]).unwrap();
		assert_eq!(policy.version(), "test-costs-1");
		let after = |attempt_calls, attempt_micros, day_micros| {
			policy.approve(
				GEMMA,
				Reserved {
					attempt_calls,
					attempt_micros,
					day_micros,
				},
			)
		};
		assert_eq!(after(0, 0, 0), Ok(3000));
		assert_eq!(after(5, 15_000, 17_000), Ok(3000));
		assert_eq!(after(6, 0, 0), Err(BudgetError::Exhausted));
		assert_eq!(after(1, 15_001, 0), Err(BudgetError::Exhausted));
		assert_eq!(after(1, 0, 17_001), Err(BudgetError::Exhausted));
		// A total that cannot be right never frees money.
		assert_eq!(after(-1, 0, 0), Err(BudgetError::Exhausted));
		assert_eq!(after(0, -1, 0), Err(BudgetError::Exhausted));
		assert_eq!(after(0, i64::MAX, 0), Err(BudgetError::Exhausted));
		assert_eq!(
			policy.approve(GEMINI_FLASH, Reserved::default()),
			Err(BudgetError::Unapproved)
		);
	}

	#[test]
	fn a_partial_or_excessive_policy_is_refused() {
		assert!(policy(&[]).is_ok());
		for name in approved().keys() {
			assert!(policy(&[(name, " ")]).is_err(), "{name} is required");
		}
		let glm_costs =
			|cost: &str| format!("{GEMINI_FLASH_LITE}=2000,{GEMMA}=3000,{GLM_FLASH}={cost}");
		for (name, value) in [
			("VERILY_AI_COST_POLICY_VERSION", "short"),
			("VERILY_AI_COST_POLICY_VERSION", "has a space"),
			("VERILY_AI_MAX_CALLS_PER_ATTEMPT", "13"),
			("VERILY_AI_MAX_CALLS_PER_ATTEMPT", "2"),
			("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "50001"),
			("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "8999"),
			("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "1.5"),
			("VERILY_AI_MAX_MICROS_PER_DAY", "0"),
			("VERILY_AI_MAX_MICROS_PER_DAY", "17999"),
			("VERILY_AI_MODEL_MAX_COST_MICROS", GEMMA),
			("VERILY_AI_MODEL_MAX_COST_MICROS", &glm_costs("0")),
			("VERILY_AI_MODEL_MAX_COST_MICROS", &glm_costs("-4")),
			(
				"VERILY_AI_MODEL_MAX_COST_MICROS",
				&glm_costs("4,vendor/other=1"),
			),
			(
				"VERILY_AI_MODEL_MAX_COST_MICROS",
				&glm_costs(&format!("4,{GEMMA}=1")),
			),
			(
				"VERILY_AI_MODEL_MAX_COST_MICROS",
				&format!("{GEMMA}=1,{GLM_FLASH}=1"),
			),
		] {
			assert!(policy(&[(name, value)]).is_err(), "{name}={value}");
		}
	}
}
