//! Verily's process entry.
//!
//! The server is [`verily_backend`]. It serves the built client from `dist/`,
//! which renders [`verily_app::App`] in the browser, and the operations the
//! app declares, at `/rpc/<name>`. Start
//! this process with `lk dev`.

use leptoskit::server::GracefulShutdown;
use leptoskit::server::Readiness;
use leptoskit::server::tokio;
// Link the app's RPC registrations into the server.
use verily_app as _;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
	let (mut config, _) = leptoskit::config::LeptoskitConfig::load()?;
	let origin = match std::env::var("VERILY_AUTH_ORIGIN") {
		Ok(value) => Some(value),
		Err(std::env::VarError::NotPresent) => None,
		Err(std::env::VarError::NotUnicode(_)) => {
			return Err("VERILY_AUTH_ORIGIN must be UTF-8".into());
		}
	};
	verily_backend::configure_auth_origin(&mut config, origin.as_deref())?;
	let secrets = verily_backend::load_host_secrets()?;
	let database_url = secrets.database_url()?;
	let db = leptoskit::db::Db::connect(database_url).await?;
	if database_url.starts_with("sqlite:") {
		db.migrate(verily_backend::MIGRATIONS).await?;
	} else {
		db.migrate(verily_backend::POSTGRES_MIGRATIONS).await?;
	}
	let auth = verily_backend::build_auth(&db, &secrets, Some(&config))?;
	// Use LeptosKit's development mailbox and its debug-only route. The
	// backend's in-memory test mailer alone has no page to read codes from.
	#[cfg(debug_assertions)]
	let auth = auth.dev_mailbox().dev_sign_in();
	// Install the SPA fallback inside the host's IdP layer. Replacing it
	// afterwards would send discovery and token requests to static files.
	let site_root = std::env::var_os("LEPTOS_SITE_ROOT").map_or_else(
		|| std::path::PathBuf::from("dist"),
		std::path::PathBuf::from,
	);
	let options = verily_backend::Options {
		site_root: Some(site_root),
		demo_mail: false,
		..verily_backend::Options::new(&db)
	};
	let host = verily_backend::start(&db, auth, Some(&config), options)?;
	let _jobs = verily_backend::jobs::start_worker(db.clone(), host.backend.clone());
	// A debug build puts a few live actions in the Do catalogue, once.
	#[cfg(debug_assertions)]
	verily_backend::seed_development(&db, &host.rewards.0).await?;

	let readiness = Readiness::new();
	let app = host.router.merge(readiness.routes());
	let bind_host = std::env::var("VERILY_BIND_ADDRESS")
		.ok()
		.filter(|v| !v.trim().is_empty())
		.unwrap_or_else(|| config.serve.address.clone());
	let bind_port: u16 = std::env::var("VERILY_PORT")
		.ok()
		.and_then(|v| v.parse().ok())
		.unwrap_or(config.serve.port);
	let address: std::net::SocketAddr = format!("{bind_host}:{bind_port}").parse()?;
	let listener = tokio::net::TcpListener::bind(address).await?;

	println!("listening on http://{address}");
	let shutdown = GracefulShutdown::new().readiness(&readiness);
	leptoskit::server::serve_listener_with(listener, app, shutdown).await?;
	Ok(())
}
