//! What `LeptosKit` Cloud tells a process it runs.
//!
//! The cloud sets a few variables of its own on every process, under names an
//! app can't set itself. This module turns them into the host's settings, so
//! a cloud deployment needs none of them configured by hand. Elsewhere it
//! changes nothing: the names are read only when `LEPTOSKIT_DEPLOYMENT` has a
//! value, which says that the cloud started the process.

use leptoskit_config::LeptoskitConfig;
use leptoskit_db::PoolOptions;

/// Set by the cloud alone, to the deployment's number.
const DEPLOYMENT: &str = "LEPTOSKIT_DEPLOYMENT";
/// The address people reach the app at: its first verified domain, or the
/// hostname the cloud gave it.
const PUBLIC_ORIGIN: &str = "LEPTOSKIT_PUBLIC_ORIGIN";
/// How many connections one process may hold to the managed database.
const DB_MAX_CONNECTIONS: &str = "LEPTOSKIT_DB_MAX_CONNECTIONS";
/// Verily's own setting for the public origin, which wins over the cloud's.
const AUTH_ORIGIN: &str = "VERILY_AUTH_ORIGIN";
/// Every request reaches a cloud app through Cloudflare, which always
/// overwrites this header.
const CLIENT_IP_HEADER: &str = "cf-connecting-ip";

/// A hosting variable that can't be used.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostingError {
	/// The value isn't UTF-8.
	#[error("{0} must be UTF-8")]
	NotUnicode(&'static str),
	/// The connection limit isn't a whole number above zero.
	#[error("{DB_MAX_CONNECTIONS} must be a whole number above zero")]
	Connections,
}

/// The host's settings that depend on where it runs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Hosting {
	/// The public origin for sign-in, the identity provider and MCP.
	pub origin: Option<String>,
	cloud: bool,
	max_connections: Option<usize>,
}

impl Hosting {
	/// Reads the process environment.
	///
	/// # Errors
	///
	/// When a variable that applies here can't be used.
	pub fn from_env() -> Result<Self, HostingError> {
		Self::read(|name| match std::env::var(name) {
			Ok(value) => Ok(Some(value)),
			Err(std::env::VarError::NotPresent) => Ok(None),
			Err(std::env::VarError::NotUnicode(_)) => Err(HostingError::NotUnicode(name)),
		})
	}

	fn read(
		var: impl Fn(&'static str) -> Result<Option<String>, HostingError>,
	) -> Result<Self, HostingError> {
		let origin = var(AUTH_ORIGIN)?;
		if var(DEPLOYMENT)?.is_none_or(|deployment| deployment.is_empty()) {
			return Ok(Self {
				origin,
				..Self::default()
			});
		}
		let max_connections = var(DB_MAX_CONNECTIONS)?
			.map(|value| {
				value
					.parse()
					.ok()
					.filter(|limit| *limit > 0)
					.ok_or(HostingError::Connections)
			})
			.transpose()?;
		Ok(Self {
			origin: match origin {
				Some(origin) => Some(origin),
				None => var(PUBLIC_ORIGIN)?,
			},
			cloud: true,
			max_connections,
		})
	}

	/// The database pool this process may open.
	#[must_use]
	pub fn pool_options(&self) -> PoolOptions {
		self.max_connections
			.map_or_else(PoolOptions::default, |max_connections| PoolOptions {
				max_connections,
			})
	}

	/// Takes each client's address from the cloud's edge, unless `[auth]`
	/// names a header already. Without it every client would share the
	/// proxy's address, and so one sign-in rate limit.
	pub fn trust_edge(&self, config: &mut LeptoskitConfig) {
		if self.cloud
			&& let Some(auth) = &mut config.auth
		{
			auth.client_ip_header
				.get_or_insert_with(|| CLIENT_IP_HEADER.to_owned());
		}
	}
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::*;

	fn hosting(vars: &[(&'static str, &str)]) -> Result<Hosting, HostingError> {
		Hosting::read(|name| {
			Ok(vars
				.iter()
				.find(|(known, _)| *known == name)
				.map(|(_, value)| (*value).to_owned()))
		})
	}

	fn config(auth: &str) -> LeptoskitConfig {
		LeptoskitConfig::from_toml(
			&format!("[app]\nname = \"verily_kit\"\n\n{auth}"),
			Path::new("."),
		)
		.unwrap()
	}

	#[test]
	fn the_cloud_supplies_the_origin_the_pool_and_the_client_address() {
		let hosting = hosting(&[
			(DEPLOYMENT, "7"),
			(PUBLIC_ORIGIN, "https://verily-ifiok.leptoskit.dev"),
			(DB_MAX_CONNECTIONS, "4"),
		])
		.unwrap();
		assert_eq!(
			hosting.origin.as_deref(),
			Some("https://verily-ifiok.leptoskit.dev")
		);
		assert_eq!(hosting.pool_options().max_connections, 4);

		let mut config = config("[auth]\n");
		hosting.trust_edge(&mut config);
		assert_eq!(
			config.auth.unwrap().client_ip_header.as_deref(),
			Some(CLIENT_IP_HEADER)
		);
	}

	#[test]
	fn verilys_own_origin_and_header_win_over_the_clouds() {
		let hosting = hosting(&[
			(DEPLOYMENT, "7"),
			(PUBLIC_ORIGIN, "https://verily-ifiok.leptoskit.dev"),
			(AUTH_ORIGIN, "https://app.verily.fun"),
		])
		.unwrap();
		assert_eq!(hosting.origin.as_deref(), Some("https://app.verily.fun"));

		let mut config = config("[auth]\nclient_ip_header = \"fly-client-ip\"\n");
		hosting.trust_edge(&mut config);
		assert_eq!(
			config.auth.unwrap().client_ip_header.as_deref(),
			Some("fly-client-ip")
		);
	}

	#[test]
	fn off_the_cloud_its_variables_and_the_edge_header_are_ignored() {
		let hosting = hosting(&[
			(PUBLIC_ORIGIN, "http://127.0.0.1:8184"),
			(DB_MAX_CONNECTIONS, "1"),
		])
		.unwrap();
		assert_eq!(hosting, Hosting::default());
		assert_eq!(
			hosting.pool_options().max_connections,
			PoolOptions::default().max_connections
		);

		let mut config = config("[auth]\n");
		hosting.trust_edge(&mut config);
		assert_eq!(config.auth.unwrap().client_ip_header, None);
	}

	#[test]
	fn an_empty_deployment_is_not_the_cloud() {
		let hosting = hosting(&[(DEPLOYMENT, ""), (DB_MAX_CONNECTIONS, "1")]).unwrap();
		assert_eq!(hosting, Hosting::default());

		let mut config = config("[auth]\n");
		hosting.trust_edge(&mut config);
		assert_eq!(config.auth.unwrap().client_ip_header, None);
	}

	#[test]
	fn a_connection_limit_that_is_no_number_stops_startup() {
		for invalid in ["", "0", "-1", "many"] {
			assert_eq!(
				hosting(&[(DEPLOYMENT, "7"), (DB_MAX_CONNECTIONS, invalid)]),
				Err(HostingError::Connections),
				"{invalid:?}"
			);
		}
	}
}
