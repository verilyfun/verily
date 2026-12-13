//! Sign-in and identity-provider builders for the Axum host.
//!
//! Encryption keys come from Monosecret-resolved environment values (see
//! [`crate::secrets`]). Call [`crate::load_host_secrets`] first so missing
//! names fail closed once — never retry. A debug build without
//! `AUTH_ENCRYPTION_KEYS` uses a fixed development key; release builds refuse
//! to start without keys.

use std::time::Duration;

use leptoskit_auth::Auth;
use leptoskit_auth::AuthBuilder;
use leptoskit_auth::AuthError;
use leptoskit_auth::Keys;
use leptoskit_auth::SessionLifetimes;
use leptoskit_config::LeptoskitConfig;
use leptoskit_db::Db;
use leptoskit_idp::Idp;
use leptoskit_idp::IdpBuilder;
use leptoskit_idp::IdpError;
use leptoskit_idp::Registration;

use crate::secrets::HostSecrets;
use crate::secrets::SecretsError;

/// Default environment name for auth encryption keys (leptoskit default).
pub const AUTH_KEYS_ENV: &str = "AUTH_ENCRYPTION_KEYS";

const DAY: u64 = 24 * 60 * 60;

/// Errors while building auth or the identity provider from secrets / config.
#[derive(Debug, thiserror::Error)]
pub enum AuthSetup {
	/// Monosecret snapshot failed.
	#[error(transparent)]
	Secrets(#[from] SecretsError),
	/// `leptoskit_auth` refused the configuration or keys.
	#[error(transparent)]
	Auth(#[from] AuthError),
	/// `leptoskit_idp` refused the configuration.
	#[error(transparent)]
	Idp(#[from] IdpError),
}

/// Apply the public `VERILY_AUTH_ORIGIN` setting before building auth and the `IdP`.
///
/// # Errors
///
/// Reject a missing release origin, an unsafe origin or conflicting settings.
pub fn configure_auth_origin(
	config: &mut LeptoskitConfig,
	env_origin: Option<&str>,
) -> Result<(), AuthSetup> {
	let origin = resolve_auth_origin(config, env_origin, cfg!(debug_assertions))?;
	let auth = config
		.auth
		.as_mut()
		.ok_or_else(|| AuthError::Config("add an [auth] table to leptoskit.toml".into()))?;
	auth.origin = Some(origin);
	Ok(())
}

fn resolve_auth_origin(
	config: &LeptoskitConfig,
	supplied: Option<&str>,
	debug: bool,
) -> Result<String, AuthSetup> {
	let origin = supplied
		.or_else(|| config.auth.as_ref()?.origin.as_deref())
		.map(str::to_owned)
		.or_else(|| debug.then(|| localhost_origin(config)))
		.ok_or_else(|| AuthError::Config("set VERILY_AUTH_ORIGIN or auth.origin".into()))?;
	validate_auth_origin(config, &origin, debug)?;
	Ok(origin)
}

fn validate_auth_origin(
	config: &LeptoskitConfig,
	origin: &str,
	debug: bool,
) -> Result<(), AuthSetup> {
	// The IdP compares the issuer verbatim. A round trip also rejects userinfo,
	// paths (including a trailing slash), queries and explicit default ports.
	if !url::Url::parse(origin).is_ok_and(|url| {
		url.origin().ascii_serialization() == origin
			&& (url.scheme() == "https"
				|| (debug && url.scheme() == "http" && url.host_str() == Some("localhost")))
	}) {
		return Err(AuthError::Config("expected a canonical HTTPS auth origin".into()).into());
	}
	let Some(auth) = &config.auth else {
		return Ok(());
	};
	let differs = |value: &str| value != origin;
	if auth.origin.as_deref().is_some_and(differs) {
		return Err(
			AuthError::Config("the supplied origin conflicts with auth.origin".into()).into(),
		);
	}
	let mcp_enabled = config.mcp.as_ref().is_some_and(|mcp| mcp.enabled);
	if let Some(idp) = &auth.idp
		&& (idp.issuer.as_deref().is_some_and(differs)
			|| (mcp_enabled && idp.audience.as_deref().is_some_and(differs)))
	{
		return Err(IdpError::Config(
			"the issuer and MCP API audience must match the auth origin".into(),
		)
		.into());
	}
	Ok(())
}

/// Build sign-in from a Monosecret host snapshot and optional `leptoskit.toml`.
///
/// When `config` has an `[auth]` table, session lifetimes and origin come from
/// it. Keys always come from the Monosecret snapshot (or the debug development
/// key), never from the toml file. Full `Auth::from_config` (mailers, OAuth
/// providers) is used when that path succeeds; otherwise the snapshot builder
/// still starts the host.
///
/// # Errors
///
/// When keys are missing in release, invalid, or `[auth]` cannot be applied.
pub fn build_auth(
	db: &Db,
	secrets: &HostSecrets,
	config: Option<&LeptoskitConfig>,
) -> Result<AuthBuilder, AuthSetup> {
	let keys = match secrets.auth_encryption_keys() {
		Ok(value) => Keys::parse(value)?,
		#[cfg(debug_assertions)]
		Err(_) => Keys::single("development", [7; 32]),
		#[cfg(not(debug_assertions))]
		Err(error) => return Err(error.into()),
	};

	if let Some(config) = config.filter(|config| config.auth.is_some()) {
		if let Ok(builder) = Auth::from_config(db, config) {
			let builder = attach_env_integrations(builder);
			return Ok(match development_origin(config) {
				Some(origin) => builder.origin(origin),
				None => builder,
			});
		}

		let auth = config
			.auth
			.as_ref()
			.ok_or_else(|| AuthError::Config("add an [auth] table to leptoskit.toml".into()))?;
		let mut builder = Auth::builder(db, keys).app_name(
			auth.app_name
				.clone()
				.unwrap_or_else(|| config.app.name.clone()),
		);
		builder = builder.sessions(SessionLifetimes {
			idle: Duration::from_secs(u64::from(auth.idle_days) * DAY),
			absolute: Duration::from_secs(u64::from(auth.absolute_days) * DAY),
			access: Duration::from_secs(u64::from(auth.access_minutes) * 60),
		});
		if let Some(origin) = auth.origin.clone().or_else(|| development_origin(config)) {
			builder = builder.origin(origin);
		}
		if let Some(header) = &auth.client_ip_header {
			builder = builder.client_ip_header(header.clone());
		}
		return Ok(attach_env_integrations(builder));
	}

	Ok(attach_env_integrations(
		Auth::builder(db, keys).app_name("Verily"),
	))
}

fn attach_env_integrations(mut builder: AuthBuilder) -> AuthBuilder {
	if let Some(mailer) = crate::mail::ResendMailer::from_env() {
		builder = builder.mailer(mailer);
	}
	if let (Ok(client_id), Ok(client_secret)) = (
		std::env::var("VERILY_GOOGLE_CLIENT_ID"),
		std::env::var("VERILY_GOOGLE_CLIENT_SECRET"),
	) {
		let client_id = client_id.trim();
		let client_secret = client_secret.trim();
		if !client_id.is_empty() && !client_secret.is_empty() {
			builder = builder.provider(leptoskit_auth::Provider::google(client_id, client_secret));
		}
	}
	builder
}

/// The origin a debug build serves on when `[auth] origin` is unset:
/// `http://localhost` on the `[serve]` port, which `lk dev` and the iOS
/// Simulator reach. Release builds never guess, so a missing origin still
/// refuses to start the identity provider.
#[must_use]
pub fn development_origin(config: &LeptoskitConfig) -> Option<String> {
	let configured = config.auth.as_ref().and_then(|auth| auth.origin.as_ref());
	(cfg!(debug_assertions) && configured.is_none()).then(|| localhost_origin(config))
}

fn localhost_origin(config: &LeptoskitConfig) -> String {
	match config.serve.port {
		80 => "http://localhost".into(),
		port => format!("http://localhost:{port}"),
	}
}

/// Build the identity provider beside `auth` when `[auth.idp]` is present.
///
/// Returns `Ok(None)` when the config has no idp table, so the host can run
/// first-party sign-in alone until OAuth clients are needed.
///
/// # Errors
///
/// When `[auth.idp]` is present but invalid.
pub fn build_idp(
	db: &Db,
	auth: &Auth,
	config: Option<&LeptoskitConfig>,
) -> Result<Option<IdpBuilder>, AuthSetup> {
	let Some(config) = config else {
		return Ok(None);
	};
	let Some(auth_config) = &config.auth else {
		return Ok(None);
	};
	let Some(provider) = &auth_config.idp else {
		return Ok(None);
	};
	if !config.mcp.as_ref().is_some_and(|mcp| mcp.enabled) {
		return Ok(Some(Idp::from_config(db, auth, config)?));
	}

	let origin = auth
		.origin()
		.ok_or_else(|| IdpError::Config("MCP needs an auth origin".into()))?;
	validate_auth_origin(config, origin, cfg!(debug_assertions))?;
	if provider.registration_token_env.is_some()
		|| provider.client_documents
		|| provider.developer_portal
	{
		return Err(IdpError::Config("MCP requires public registration only".into()).into());
	}
	// from_config registers the enabled [mcp] path as a separate resource.
	// Keep the default audience distinct so /api cannot spend its tokens.
	Ok(Some(
		Idp::from_config(db, auth, config)?
			.issuer(origin)
			.audience(origin)
			.scopes::<crate::serve::mcp::Access>()
			.consent_page("/consent")
			.dynamic_registration(Registration::default())
			.oauth_rate_limits(true),
	))
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::*;

	fn config(auth: &str) -> LeptoskitConfig {
		let raw = format!("[app]\nname = \"verily_kit\"\n\n[serve]\nport = 8184\n\n{auth}");
		LeptoskitConfig::from_toml(&raw, Path::new(".")).unwrap()
	}

	fn bundled_config() -> LeptoskitConfig {
		LeptoskitConfig::from_toml(include_str!("../../leptoskit.toml"), Path::new("..")).unwrap()
	}

	#[test]
	fn a_debug_build_serves_sign_in_on_localhost_when_no_origin_is_set() {
		let origin = development_origin(&config("[auth]\napp_name = \"Verily\"\n"));
		if cfg!(debug_assertions) {
			assert_eq!(origin.as_deref(), Some("http://localhost:8184"));
		} else {
			assert_eq!(origin, None);
		}
	}

	#[test]
	fn a_configured_origin_is_never_replaced() {
		let config = config("[auth]\norigin = \"https://app.verily.fun\"\n");
		assert_eq!(development_origin(&config), None);
	}

	#[test]
	fn release_needs_an_explicit_origin_but_debug_defaults_to_localhost() {
		let mut config = bundled_config();
		assert!(resolve_auth_origin(&config, None, false).is_err());
		let local = "http://localhost:8184";
		assert_eq!(resolve_auth_origin(&config, None, true).unwrap(), local);
		assert_eq!(
			resolve_auth_origin(&config, Some(local), true).unwrap(),
			local
		);
		assert!(resolve_auth_origin(&config, Some(local), false).is_err());
		assert!(resolve_auth_origin(&config, Some("http://app.example.com"), true).is_err());
		config.serve.port = 80;
		assert_eq!(
			resolve_auth_origin(&config, None, true).unwrap(),
			"http://localhost"
		);
	}

	#[test]
	fn release_accepts_a_canonical_origin_from_either_source_or_both() {
		let mut config = bundled_config();
		let origin = "https://app.example.com:8443";
		assert_eq!(
			resolve_auth_origin(&config, Some(origin), false).unwrap(),
			origin
		);
		configure_auth_origin(&mut config, Some(origin)).unwrap();
		assert_eq!(
			config.auth.as_ref().unwrap().origin.as_deref(),
			Some(origin)
		);
		assert_eq!(resolve_auth_origin(&config, None, false).unwrap(), origin);
		assert_eq!(
			resolve_auth_origin(&config, Some(origin), false).unwrap(),
			origin
		);
	}

	#[test]
	fn invalid_origins_are_rejected_without_normalization() {
		let mut config = config("[auth]");
		for invalid in [
			"",
			"not a URL",
			"https://",
			"https://app.example.com:99999",
			"http://app.example.com",
			"ftp://app.example.com",
			"wss://app.example.com",
			"https://user:pass@app.example.com",
			"https://app.example.com/",
			"https://app.example.com/mcp",
			"https://app.example.com?query",
			"https://app.example.com#fragment",
			"https://APP.example.com",
			"https://app.example.com:443",
			" https://app.example.com",
		] {
			assert!(
				resolve_auth_origin(&config, Some(invalid), false).is_err(),
				"{invalid:?}"
			);
			config.auth.as_mut().unwrap().origin = Some(invalid.into());
			assert!(
				resolve_auth_origin(&config, None, false).is_err(),
				"{invalid:?}"
			);
			config.auth.as_mut().unwrap().origin = None;
		}
	}

	#[test]
	fn an_override_cannot_replace_a_different_origin_issuer_or_mcp_audience() {
		let mut config = bundled_config();
		let supplied = Some("https://app.example.com");
		let other = "https://other.example.com";
		config.auth.as_mut().unwrap().origin = Some(other.into());
		assert!(resolve_auth_origin(&config, supplied, false).is_err());
		config.auth.as_mut().unwrap().origin = None;
		config.auth.as_mut().unwrap().idp.as_mut().unwrap().issuer = Some(other.into());
		assert!(resolve_auth_origin(&config, supplied, false).is_err());
		let idp = config.auth.as_mut().unwrap().idp.as_mut().unwrap();
		idp.issuer = None;
		idp.audience = Some(other.into());
		assert!(resolve_auth_origin(&config, supplied, false).is_err());
	}
}
