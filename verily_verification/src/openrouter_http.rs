//! Live HTTP transport for `OpenRouter` proof verification, and what a
//! production server must confirm before it may use it.
//!
//! No redirects are followed, and a vote is read up to 64 KiB.

use std::collections::HashMap;
use std::time::Duration;

use crate::config::OPENROUTER_URL;
use crate::config::VerifierConfig;
use crate::config::VerifierMode;
use crate::config::setting;
use crate::openrouter::Provider;
use crate::openrouter::ProviderRequest;
use crate::openrouter::ProviderResponse;

const MAX_VERIFICATION_HTTP_BYTES: usize = 64 * 1024;
const MAX_AUDIO_DOWNLOAD_BYTES: usize = 50 * 1024 * 1024;

/// Live blocking HTTP [`Provider`] for [`crate::openrouter::verify`], safe to
/// invoke inside `tokio::task::spawn_blocking`.
pub struct ReqwestOpenRouterProvider {
	timeout: Duration,
}

impl ReqwestOpenRouterProvider {
	pub fn new(timeout: Duration) -> Self {
		Self { timeout }
	}
}

impl Provider for ReqwestOpenRouterProvider {
	fn send(&mut self, request: &ProviderRequest) -> ProviderResponse {
		let client = match reqwest::Client::builder()
			.timeout(self.timeout)
			.redirect(reqwest::redirect::Policy::none())
			.build()
		{
			Ok(c) => c,
			Err(_) => return ProviderResponse::Unavailable,
		};

		let cap = if request.method == "GET" {
			MAX_AUDIO_DOWNLOAD_BYTES
		} else {
			MAX_VERIFICATION_HTTP_BYTES
		};
		let method = request.method;
		let url = request.url.clone();
		let headers = request.headers.clone();
		let body = request.body.clone();

		let run = async move {
			let mut builder = match method {
				"GET" => client.get(&url),
				"POST" => client.post(&url),
				_ => return ProviderResponse::Unavailable,
			};
			for (name, value) in &headers {
				builder = builder.header(name, value);
			}
			if !body.is_empty() {
				builder = builder.body(body);
			}
			let response = match builder.send().await {
				Ok(r) => r,
				Err(err) if err.is_timeout() => return ProviderResponse::TimedOut,
				Err(_) => return ProviderResponse::Unavailable,
			};
			let status = response.status().as_u16();
			let content_type = response
				.headers()
				.get(reqwest::header::CONTENT_TYPE)
				.and_then(|v| v.to_str().ok())
				.unwrap_or("")
				.to_string();
			let bytes = match response.bytes().await {
				Ok(b) => b,
				Err(err) if err.is_timeout() => return ProviderResponse::TimedOut,
				Err(_) => return ProviderResponse::Unavailable,
			};
			let body = if bytes.len() > cap + 1 {
				bytes[..cap + 1].to_vec()
			} else {
				bytes.to_vec()
			};
			ProviderResponse::Http {
				status,
				content_type,
				body,
			}
		};

		match tokio_handle_or_runtime(run) {
			Some(resp) => resp,
			None => ProviderResponse::Unavailable,
		}
	}
}

fn tokio_handle_or_runtime<F: std::future::Future<Output = ProviderResponse>>(
	future: F,
) -> Option<ProviderResponse> {
	if let Ok(handle) = tokio::runtime::Handle::try_current() {
		match handle.runtime_flavor() {
			tokio::runtime::RuntimeFlavor::MultiThread => {
				Some(tokio::task::block_in_place(|| handle.block_on(future)))
			}
			_ => Some(handle.block_on(future)),
		}
	} else {
		let rt = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.ok()?;
		Some(rt.block_on(future))
	}
}

/// Whether the deployment says that its key's guardrail blocks prompt
/// injection. No production key may be used before it does.
#[must_use]
pub fn guardrail_confirmed(environment: &HashMap<String, String>) -> bool {
	let is = |name, value: &str| {
		setting(environment, name).is_some_and(|found| found.eq_ignore_ascii_case(value))
	};
	is("VERILY_OPENROUTER_PROMPT_INJECTION_GUARD", "block")
		&& is("VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED", "true")
}

/// Production AI deployment preflight check.
///
/// Production mode fails closed unless OpenRouter has ZDR enabled and
/// `VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED=true` is explicitly set
/// (or verifier mode is `manual-review`).
pub fn check_production_ai_deployment(
	config: &VerifierConfig,
	environment: &HashMap<String, String>,
	is_production: bool,
) -> Result<(), String> {
	if !is_production {
		return Ok(());
	}
	match config.mode {
		VerifierMode::ManualReview => Ok(()),
		VerifierMode::OpenRouter => {
			if !guardrail_confirmed(environment) {
				return Err(
					"Production OpenRouter mode requires VERILY_OPENROUTER_PROMPT_INJECTION_GUARD=block and VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED=true."
						.to_string(),
				);
			}
			if !config.require_zero_data_retention {
				return Err("Production OpenRouter mode requires zero data retention.".to_string());
			}
			if config.endpoint.as_deref() != Some(OPENROUTER_URL) {
				return Err(
					"Production OpenRouter mode requires the pinned OpenRouter address."
						.to_string(),
				);
			}
			Ok(())
		}
		VerifierMode::Cloud => {
			if config.endpoint.is_none() || config.token.is_none() {
				return Err("Cloud verifier mode requires endpoint and token.".to_string());
			}
			Ok(())
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn production_ai_preflight_fails_closed_without_guardrail() {
		let mut env = crate::cost::tests::approved();
		env.insert("VERILY_MEDIA_VERIFIER_MODE".into(), "openrouter".into());
		assert!(VerifierConfig::from_resolved(&env, None, Some("sk-or-test")).is_err());

		env.insert(
			"VERILY_OPENROUTER_PROMPT_INJECTION_GUARD".into(),
			"block".into(),
		);
		env.insert("VERILY_OPENROUTER_REQUIRE_ZDR".into(), "false".into());
		let no_zdr = VerifierConfig::from_resolved(&env, None, Some("sk-or-test")).unwrap();
		assert!(check_production_ai_deployment(&no_zdr, &env, true).is_err());

		env.insert("VERILY_OPENROUTER_REQUIRE_ZDR".into(), "true".into());
		let unconfirmed = VerifierConfig::from_resolved(&env, None, Some("sk-or-test")).unwrap();
		assert!(check_production_ai_deployment(&unconfirmed, &env, true).is_err());
		assert!(check_production_ai_deployment(&unconfirmed, &env, false).is_ok());

		env.insert(
			"VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED".into(),
			"true".into(),
		);
		let guarded = VerifierConfig::from_resolved(&env, None, Some("sk-or-test")).unwrap();
		assert!(check_production_ai_deployment(&guarded, &env, true).is_ok());

		env.insert(
			"VERILY_OPENROUTER_URL".into(),
			"https://openrouter.ai.example/api/v1/chat/completions".into(),
		);
		let elsewhere = VerifierConfig::from_resolved(&env, None, Some("sk-or-test")).unwrap();
		assert!(check_production_ai_deployment(&elsewhere, &env, true).is_err());
	}
}
