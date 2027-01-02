//! Verily's `LeptosKit` Axum host.
//!
//! This crate wires the database, sign-in, identity provider, and RPC server,
//! then mounts [`verily_verification::Verification`] and
//! [`verily_rewards::Rewards`]. Domain logic stays in those crates — this
//! host only mounts them (fail closed via `::closed()`).
//!
//! Secrets are resolved only through Monosecret (see [`secrets`]): the root
//! `monosecret.toml`, Development vault item `"Verily"`, and an ignored `.env`
//! with mode `0600`. This crate never calls `op` and never retries secret
//! access in a loop. Production uses injected environment values only.
//!
//! Solana / chain access is not owned here: `verily_rewards` owns the gateway
//! (via `pina-rs/solana_kit`). This host only mounts what rewards exports and
//! installs [`verily_rewards::RewardsHandle`] on each RPC identity.

// The RPC job's Send check traverses the pull-check, settlement and database futures.
#![recursion_limit = "256"]

mod auth;
pub mod budget;
pub mod events;
mod half_sent;
mod hosting;
pub mod jobs;
pub mod mail;
pub mod map_land;
mod mounts;
pub mod partner_http;
pub mod schema;
mod secrets;
#[cfg(debug_assertions)]
mod seed;
pub mod serve;
mod webhook;

use std::path::PathBuf;
use std::sync::Arc;

use leptoskit_auth::Auth;
use leptoskit_auth::AuthBuilder;
use leptoskit_auth::AuthError;
use leptoskit_auth::Mailbox;
use leptoskit_auth::Mailer;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::extract::Request;
use leptoskit_axum::axum::http::Uri;
use leptoskit_axum::axum::middleware::from_fn;
use leptoskit_axum::axum::middleware::map_request;
use leptoskit_axum::axum::routing::get;
use leptoskit_axum::axum::routing::post_service;
use leptoskit_config::LeptoskitConfig;
use leptoskit_config::McpConfig;
use leptoskit_db::Db;
use leptoskit_idp::Idp;
use leptoskit_idp::IdpError;
use leptoskit_rpc::server::Live;
use leptoskit_rpc::server::Roles;
use leptoskit_rpc::server::Server;

pub use auth::AUTH_KEYS_ENV;
pub use auth::AuthSetup;
pub use auth::build_auth;
pub use auth::build_idp;
pub use auth::configure_auth_origin;
pub use hosting::Hosting;
pub use hosting::HostingError;
pub use map_land::MapLand;
pub use mounts::DomainMount;
pub use mounts::HostIdentify;
pub use mounts::identify;
pub use mounts::rewards;
pub use mounts::rewards::Mounted as MountedRewards;
pub use mounts::verification;
pub use mounts::verification::Mounted as MountedVerification;
pub use schema::Account;
pub use schema::ActionRow;
pub use schema::Attempt;
pub use schema::Evidence;
pub use schema::MIGRATIONS;
pub use schema::POSTGRES_MIGRATIONS;
pub use schema::RewardPoolRow;
pub use secrets::HOST_SECRET_NAMES;
pub use secrets::HostSecrets;
pub use secrets::SecretsError;
pub use secrets::load_host_secrets;
#[cfg(debug_assertions)]
pub use seed::DEFAULT_LOCATION;
#[cfg(debug_assertions)]
pub use seed::SeedError;
#[cfg(debug_assertions)]
pub use seed::plant_funded_escrow;
#[cfg(debug_assertions)]
pub use seed::seed_development;
pub use serve::Backend;
pub use serve::BackendHandle;

/// How to start the Verily Axum host.
#[derive(Debug, Clone)]
pub struct Options {
	/// Site origin for cookies and the live socket origin check.
	pub origin: Option<String>,
	/// Built web client root (`dist/`). `None` serves no static files.
	pub site_root: Option<PathBuf>,
	/// Which process roles to run. Defaults to every role.
	pub roles: Roles,
	/// Keep development mail in an in-app mailbox (debug / local only).
	pub demo_mail: bool,
}

impl Options {
	/// Defaults for a migrated `db`: every role, no origin, no static files.
	#[must_use]
	pub fn new(_db: &Db) -> Self {
		Self {
			origin: None,
			site_root: None,
			roles: Roles::ALL,
			demo_mail: cfg!(debug_assertions),
		}
	}
}

/// A running Verily host: its router and the pieces the binary shuts down.
pub struct Host {
	/// Everything this process serves.
	pub router: Router,
	/// The live socket server; start it before serving when `roles.live()`.
	pub live: Live,
	/// Sign-in service.
	pub auth: Auth,
	/// Optional OAuth / OIDC provider built beside auth.
	pub idp: Option<Idp>,
	/// Fail-closed verification ops from `verily_verification`.
	pub verification: Arc<MountedVerification>,
	/// Rewards handle from `verily_rewards` (also on RPC context): closed in
	/// a release build, the planted development gateway in a debug one.
	pub rewards: verily_rewards::RewardsHandle,
	/// What the app's operations in [`serve`] reach (also on RPC context).
	pub backend: BackendHandle,
	/// Roles this process runs.
	pub roles: Roles,
	/// Development mailbox when [`Options::demo_mail`] is on.
	pub mailbox: Option<Mailbox>,
}

impl std::fmt::Debug for Host {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Host")
			.field("roles", &self.roles)
			.field("has_idp", &self.idp.is_some())
			.field("verification_mounted", &true)
			.field("rewards_mounted", &true)
			.finish_non_exhaustive()
	}
}

/// Errors while assembling the host.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
	/// Sign-in could not be built.
	#[error(transparent)]
	Auth(#[from] AuthError),
	/// The identity provider could not be built.
	#[error(transparent)]
	Idp(#[from] IdpError),
	/// The configured MCP service could not be mounted safely.
	#[error(transparent)]
	Mcp(#[from] leptoskit_mcp::McpError),
	/// Auth / `IdP` setup from secrets or config failed.
	#[error(transparent)]
	Setup(#[from] AuthSetup),
	/// Verification mount refused to start (fail closed).
	#[error(transparent)]
	Verification(#[from] verily_verification::config::ConfigError),
	/// Evidence storage configuration failed closed (e.g. local storage in production).
	#[error(transparent)]
	Storage(#[from] verily_verification::storage::StorageError),
	/// Rewards mount refused to start (fail closed).
	#[error(transparent)]
	Rewards(#[from] verily_rewards::ConfigError),
	/// The map's land has a source it cannot trust.
	#[error(transparent)]
	MapLand(#[from] map_land::SourceError),
}

/// The app's queries and mutations on `db`, with domain ops mounted.
///
/// Call [`Server::identify`] with the built [`Auth`] so operations run as the
/// signed-in person.
#[must_use]
pub fn operations(db: Db) -> Server {
	let server = Server::new(db);
	let server = verification::mount_ops(server);
	rewards::mount_ops(server)
}

/// Older guests post to the service prefix. Only alias app operations, since
/// some old names identify different reward contracts on the root router.
/// Reuse the RPC router so auth, limits and mutation request IDs are identical.
fn legacy_app_routes(rpc: &Router) -> Router {
	let mut aliases = Router::new();
	for op in leptoskit_rpc::server::registrations_in(None).expect("unique RPC registrations") {
		if op.module_path != "verily_app::ops" {
			continue;
		}
		let name = op.name.strip_prefix("verily.").unwrap_or(op.name);
		let target = format!("/rpc/{}", op.name)
			.parse::<Uri>()
			.expect("valid RPC name");
		let route = post_service(rpc.clone()).layer(map_request(move |mut request: Request| {
			*request.uri_mut() = target.clone();
			std::future::ready(request)
		}));
		aliases = aliases
			.route(&format!("/rpc/{name}"), route.clone())
			.route(&format!("/api/{name}"), route);
	}
	aliases
}

/// Installs `POST /rpc/<name>` and legacy JSON routes, plus the host's
/// own health route and domain mounts.
pub fn router<S>(operations: &Server) -> Router<S>
where
	S: Clone + Send + Sync + 'static,
{
	let rpc = operations.router();
	let aliases = legacy_app_routes(&rpc);
	let mut app = rpc
		.nest(&leptoskit_rpc::service_prefix(serve::SERVICE), aliases)
		.with_state(())
		.route("/api/health", get(|| async { "ok" }));
	app = verification::mount_router(app);
	app = rewards::mount_router(app);
	app
}

/// What sends the emails that aren't about signing in: the development mailbox
/// where there is one, and the provider otherwise, if its key is set.
fn mailer(mailbox: Option<&Mailbox>) -> Option<Arc<dyn Mailer>> {
	match mailbox {
		Some(mailbox) => Some(Arc::new(mailbox.clone())),
		// A debug server keeps its sign-in codes in LeptosKit's own mailbox, also
		// with a key. These reach nobody either.
		None if cfg!(debug_assertions) => Some(Arc::new(Mailbox::new())),
		None => Some(Arc::new(mail::ResendMailer::from_env()?)),
	}
}

/// Builds Verily on a migrated `db`, with sign-in from `auth`.
///
/// When `config` includes `[auth.idp]`, the identity provider is built and
/// mounted. Verification is mounted fail-closed (`Verification::closed`).
/// Rewards are `Rewards::closed` (or live Solana when explicitly configured
/// with valid custody & RPC settings) in a release build and the planted
/// development gateway in a debug one. The app's operations answer at
/// `/rpc/<name>` as the signed-in person, with aliases for older clients.
///
/// # Errors
///
/// When sign-in, the identity provider, verification, or rewards cannot be
/// built.
#[allow(
	clippy::too_many_lines,
	reason = "builds every part of the host once, in the order they need each other"
)]
pub fn start(
	db: &Db,
	mut auth: AuthBuilder,
	config: Option<&LeptoskitConfig>,
	options: Options,
) -> Result<Host, StartError> {
	let Options {
		origin,
		site_root,
		roles,
		demo_mail,
	} = options;
	let mailbox = demo_mail.then(Mailbox::new);
	if let Some(mailbox) = &mailbox {
		auth = auth.mailer(mailbox.clone());
		#[cfg(debug_assertions)]
		{
			auth = auth.dev_sign_in();
		}
	}
	if let Some(origin) = &origin {
		auth = auth.origin(origin.clone());
	}
	// Each new auth account gets a Verily `accounts` profile row.
	let auth = auth.on_sign_up::<Account>().build()?;

	let idp = match build_idp(db, &auth, config)? {
		Some(builder) => Some(builder.build()?),
		None => None,
	};
	let mcp = config
		.and_then(|config| config.mcp.as_ref())
		.filter(|mcp| mcp.enabled);
	if mcp.is_some() && idp.is_none() {
		return Err(IdpError::Config("MCP requires [auth.idp]".into()).into());
	}

	let verification = Arc::new(verification::mount_from_env(!cfg!(debug_assertions))?);
	#[cfg(debug_assertions)]
	let rewards = rewards::handle(rewards::mount_development()?);
	#[cfg(not(debug_assertions))]
	let rewards = {
		let env_vec: Vec<(String, String)> = std::env::vars().collect();
		let pairs: Vec<(&str, &str)> = env_vec
			.iter()
			.map(|(k, v)| (k.as_str(), v.as_str()))
			.collect();
		let has_solana_mode = env_vec
			.iter()
			.any(|(k, v)| k == "VERILY_REWARD_ESCROW_MODE" && v.eq_ignore_ascii_case("solana"));
		let mounted = if has_solana_mode {
			let secrets = verily_rewards::config::secrets_from_pairs(pairs);
			verily_rewards::Rewards::from_secrets(&secrets, verily_rewards::RunMode::Production)?
		} else {
			rewards::mount()?
		};
		rewards::handle(mounted)
	};
	rewards::open(&rewards);

	let mut backend = Backend::from_env_checked(
		rewards.0.clone(),
		verification.clone(),
		Some(auth.clone()),
		Some(db.clone()),
		!cfg!(debug_assertions),
	)?;
	backend.mailer = mailer(mailbox.as_ref());
	let backend = BackendHandle::new(backend);

	let identify = identify(auth.clone(), rewards.clone(), backend.clone());
	let rpc = operations(db.clone()).identify(identify);
	let mut live = match auth.origin() {
		Some(origin) => rpc.live().origin(origin),
		None => rpc.live(),
	};
	if let Some(origin) = &origin {
		live = live.origin(origin);
	}

	let mut app = Router::new();
	if roles.web() {
		app = app
			.merge(router(&rpc))
			.merge(partner_http::router(db.clone(), backend.clone()))
			.merge(auth.router());
		if let Some(idp) = &idp {
			app = app.merge(idp.router());
		}
	}
	if roles.live() {
		app = app.merge(live.router());
	}

	// Session layer wraps application routes; IdP layer wraps outside it.
	let mut app = app.layer(auth.layer());
	if roles.web()
		&& let Some(root) = &site_root
	{
		// Between the two: anyone may have these files, so serving one reads no
		// session, and the IdP still answers discovery and tokens itself.
		app = app.fallback_service(leptoskit_axum::static_files(root));
	}
	let mut app = layer_idp(app, db, idp.as_ref(), mcp, &backend, roles)?;
	if roles.web() {
		// Outside the sessions, so a shared cache never holds someone's cookie.
		let land = MapLand::from_env(&std::env::vars().collect())?;
		app = app.merge(map_land::router(Arc::new(land)));
	}
	// Around everything, because the IdP's layers read bodies too.
	let app = app.layer(from_fn(half_sent::end));

	Ok(Host {
		router: app,
		live,
		auth,
		idp,
		verification,
		rewards,
		backend,
		roles,
		mailbox,
	})
}

fn layer_idp(
	app: Router,
	db: &Db,
	idp: Option<&Idp>,
	mcp: Option<&McpConfig>,
	backend: &BackendHandle,
	roles: Roles,
) -> Result<Router, leptoskit_mcp::McpError> {
	Ok(match (idp, mcp) {
		(Some(idp), Some(config)) => {
			// Auth consumes Delegation. MCP needs it directly from the IdP.
			let app = if roles.web() {
				app.merge(serve::mcp::router(db, idp, config, backend)?)
			} else {
				app
			};
			serve::mcp::protect(app, idp)
		}
		(Some(idp), _) => app.layer(idp.layer()),
		(None, _) => app,
	})
}
