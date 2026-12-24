//! Delegated tools for a person's own agents. Explicit registration keeps
//! these off the first-party RPC, service and live-query dispatch tables.
//!
//! An agent can read, and can prepare changes. It can't make one: that takes
//! the person's phone, in [`agent_requests`](super::agent_requests).

mod creation;
mod guide;
mod qr;
mod refusals;
mod shapes;

use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Query;
use leptoskit_axum::axum::extract::Request;
use leptoskit_axum::axum::extract::State;
use leptoskit_axum::axum::http::Method;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::middleware;
use leptoskit_axum::axum::middleware::Next;
use leptoskit_axum::axum::response::IntoResponse;
use leptoskit_axum::axum::response::Response;
use leptoskit_config::McpAuthMode;
use leptoskit_config::McpConfig;
use leptoskit_config::McpExpose;
use leptoskit_config::McpScopeVisibility;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_idp::AccessToken;
use leptoskit_idp::AuthorizeRequest;
use leptoskit_idp::ClientMetadata;
use leptoskit_idp::Idp;
use leptoskit_mcp::AccessLevels;
use leptoskit_mcp::CallToolResult;
use leptoskit_mcp::DynamicTool;
use leptoskit_mcp::McpError;
use leptoskit_mcp::Result;
use leptoskit_mcp::Server;
use serde_json::Value;
use serde_json::json;
use verily_shared::ActionDefinitionStatus;

use super::attempts::status_of;
use super::catalogue::is_open;
use super::moderation::held_targets;
use super::name;
use super::proof_kind;
use super::require_active;
use super::requirements;
use crate::BackendHandle;
use crate::schema::ActionRow;
use crate::schema::Attempt;

leptoskit_mcp::levels! {
	#[default_cap = Catalogue]
	pub(crate) enum Access {
		/// Browse open actions and the kinds of proof they need.
		#[title = "Open actions"]
		Catalogue = "verily:catalogue",
		/// Browse open actions and see the status of your own recent attempts.
		#[title = "Open actions and my progress"]
		Progress = "verily:progress",
		/// Prepare actions for you to confirm on your phone, and read your own actions.
		#[title = "Prepare my actions"]
		Create = "verily:create",
	}
}

const PATH: &str = "/mcp";
const PAGE: usize = 20;

pub(crate) fn router(
	db: &Db,
	idp: &Idp,
	config: &McpConfig,
	backend: &BackendHandle,
) -> Result<Router> {
	if config.path != PATH
		|| config.auth != McpAuthMode::Idp
		|| config.expose != McpExpose::Annotated
		|| config.scope_visibility != McpScopeVisibility::Filtered
		|| config.apps
		|| config.tasks
		|| config.events
		|| !idp.resources().contains(&format!("{}{PATH}", idp.issuer()))
	{
		return Err(McpError::Config("Verily requires filtered, annotated IdP tools at /mcp with apps, tasks and events disabled".into()));
	}
	let creation = creation::Tools {
		db: db.clone(),
		backend: backend.clone(),
		origin: idp.issuer().to_owned(),
	};
	let mut server = Server::builder()
		.mcp_config(config)?
		.site_url(idp.issuer())
		.idp(idp)
		// No RPC bridge, inventory or server DB. In 0.5 a server DB
		// would also mount personal access token management routes.
		.collect_inventory(false)
		.levels::<Access>()
		.guide(guide::guide())
		.tool(open_actions_tool(db))
		.tool(attempt_statuses_tool(db));
	for tool in creation.all() {
		server = server.tool(tool);
	}
	Ok(server
		.build()?
		.router()
		.route_layer(middleware::from_fn_with_state(db.clone(), active_account)))
}

// Require a person even for discovery of tools. The outer IdP layer checks
// issuer, audience, expiry, revocation and disabled accounts. Closure is a
// separate Verily policy. Keep public metadata and preflight available.
async fn active_account(State(db): State<Db>, request: Request, next: Next) -> Response {
	if request.uri().path() == PATH && request.method() != Method::OPTIONS {
		let Some(person) = request
			.extensions()
			.get::<AccessToken>()
			.and_then(AccessToken::signed_in)
		else {
			return StatusCode::UNAUTHORIZED.into_response();
		};
		let account = person.account;
		let db = db.with_context(leptoskit_auth::context(Some(person)));
		match require_active(&db, account).await {
			Ok(()) => {}
			Err(leptoskit_rpc::Error::Forbidden(_)) => {
				return StatusCode::FORBIDDEN.into_response();
			}
			Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
		}
	}
	next.run(request).await
}

// The IdP layer itself serves registration, even on live-only hosts.
pub(crate) fn protect(app: Router, idp: &Idp) -> Router {
	app.layer(idp.layer())
		.layer(middleware::from_fn_with_state(idp.clone(), oauth_policy))
}

async fn oauth_policy(State(idp): State<Idp>, mut request: Request, next: Next) -> Response {
	let path = request.uri().path();
	if (request.method() == Method::POST && path == "/oauth/register")
		|| (request.method() == Method::PUT && path.starts_with("/oauth/register/"))
	{
		return register_public_client(request, next).await;
	}
	// IdP userinfo normally accepts *any* audience with openid. Require
	// the first-party audience here even for pre-existing OIDC clients.
	if path == "/oauth/userinfo"
		&& request.method() != Method::OPTIONS
		&& let Some((_, token)) = request
			.headers()
			.get(header::AUTHORIZATION)
			.and_then(|value| value.to_str().ok())
			.and_then(|value| value.split_once(' '))
	{
		match idp.verify_access_token(token.trim()).await {
			Ok(Some(_)) => {}
			Ok(None) => return StatusCode::UNAUTHORIZED.into_response(),
			Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
		}
	}
	// The provider requires a nonempty scope. Only default it for an
	// explicit MCP resource, never for another API or a pushed request.
	if path == "/oauth/authorize"
		&& request.method() == Method::GET
		&& let Ok(Query(query)) = Query::<AuthorizeRequest>::try_from_uri(request.uri())
		&& query.request_uri.is_none()
		&& query.scope.is_none()
		&& query.resource == Some(format!("{}{PATH}", idp.issuer()))
	{
		let Ok(uri) = format!("{}&scope={}", request.uri(), Access::Catalogue.as_str()).parse()
		else {
			return StatusCode::BAD_REQUEST.into_response();
		};
		*request.uri_mut() = uri;
	}
	next.run(request).await
}

// The generic provider defaults to a confidential client with profile and
// email access. Restrict both creation and RFC 7592 replacement before the
// IdP performs its normal validation, rate limiting and token management.
async fn register_public_client(request: Request, next: Next) -> Response {
	let (mut parts, body) = request.into_parts();
	let Ok(bytes) = to_bytes(body, 64 * 1024).await else {
		return StatusCode::PAYLOAD_TOO_LARGE.into_response();
	};
	let invalid = || {
		(
			StatusCode::BAD_REQUEST,
			Json(json!({"error":"invalid_client_metadata"})),
		)
			.into_response()
	};
	let Ok(mut client) = serde_json::from_slice::<ClientMetadata>(&bytes) else {
		return invalid();
	};
	let method = client
		.token_endpoint_auth_method
		.get_or_insert_with(|| "none".into());
	let scope = client
		.scope
		.get_or_insert_with(|| Access::Catalogue.as_str().into());
	if method != "none"
		|| scope
			.split(' ')
			.any(|name| Access::from_scope(name).is_none())
		|| client.client_secret.is_some()
		|| client.jwks.is_some()
		|| client.jwks_uri.is_some()
		|| client
			.grant_types
			.iter()
			.flatten()
			.any(|grant| !matches!(grant.as_str(), "authorization_code" | "refresh_token"))
	{
		return invalid();
	}
	let Ok(data) = serde_json::to_vec(&client) else {
		return StatusCode::INTERNAL_SERVER_ERROR.into_response();
	};
	parts.headers.remove(header::CONTENT_LENGTH);
	next.run(Request::from_parts(parts, Body::from(data))).await
}

fn open_actions_tool(db: &Db) -> DynamicTool {
	read_tool(
		db,
		Access::Catalogue,
		"list_open_actions",
		"Browse up to 20 open actions by proof type. Call get_open_action for what one asks for.",
		|db, _| async move { open_actions(&db).await },
	)
}

fn attempt_statuses_tool(db: &Db) -> DynamicTool {
	read_tool(
		db,
		Access::Progress,
		"list_my_attempt_statuses",
		"See the status of up to 20 of your own most recent attempts.",
		|db, account| async move { my_attempt_statuses(&db, account).await },
	)
}

fn read_tool<F, Fut>(db: &Db, level: Access, name: &str, description: &str, read: F) -> DynamicTool
where
	F: Fn(Db, Id<AuthAccount>) -> Fut + Clone + Send + Sync + 'static,
	Fut: Future<Output = Result<Value>> + Send + 'static,
{
	let db = db.clone();
	DynamicTool::new(
		name,
		description,
		json!({"type":"object","properties":{},"additionalProperties":false}),
		move |cx, arguments| {
			let db = db.clone();
			let read = read.clone();
			async move {
				if !arguments.as_object().is_some_and(serde_json::Map::is_empty) {
					return Err(McpError::invalid_params("This tool accepts no arguments"));
				}
				let person = cx
					.signed_in()
					.ok_or_else(|| McpError::Unauthorized("Sign in to Verily".into()))?;
				let account = person.account;
				let db = db.with_context(leptoskit_auth::context(Some(person)));
				Ok(CallToolResult::structured(read(db, account).await?))
			}
		},
	)
	.title(level.title())
	.read_only()
	.scope(level.as_str())
}

async fn open_actions(db: &Db) -> Result<Value> {
	let actions = ActionRow::query()
		.filter(|row| row.status.eq(name(&ActionDefinitionStatus::Active)))
		.order_by(|row| row.created_at.desc())
		.limit(100)
		.all(db)
		.await?;
	let held = held_targets(db, "action", actions.iter().map(|row| row.id.to_string())).await?;
	let now = Utc::now();
	let mut catalogue = Vec::new();
	for action in actions
		.iter()
		.filter(|row| is_open(row, now) && !held.contains(&row.id.to_string()))
		.take(PAGE)
	{
		// Titles, places and instructions can contain both PII and injected
		// instructions. Only server-defined enums and typed fields cross over.
		let proofs = requirements(action)
			.map_err(|_| McpError::internal("Invalid action"))?
			.into_iter()
			.map(|proof| proof_kind(proof.kind))
			.collect::<Vec<_>>();
		catalogue.push(json!({
			"action_path": format!("/actions/{}", action.id),
			"proof_kinds": proofs,
			"closes_at": action.closes_at,
		}));
	}
	Ok(json!({ "actions": catalogue }))
}

async fn my_attempt_statuses(db: &Db, account: Id<AuthAccount>) -> Result<Value> {
	// A reviewer may read others' rows under the app policy. Never rely on
	// that policy alone to define "my".
	let attempts = Attempt::query()
		.filter(|row| row.participant_id.eq(account))
		.order_by(|row| row.started_at.desc())
		.limit(100)
		.all(db)
		.await?;
	let actions = held_targets(
		db,
		"action",
		attempts.iter().map(|row| row.action_id.to_string()),
	)
	.await?;
	let held = held_targets(db, "attempt", attempts.iter().map(|row| row.id.to_string())).await?;
	let statuses = attempts
		.iter()
		.filter(|row| {
			!actions.contains(&row.action_id.to_string()) && !held.contains(&row.id.to_string())
		})
		.take(PAGE)
		.map(|row| {
			json!({
				"action_path": format!("/actions/{}", row.action_id),
				"status": status_of(&row.status),
			})
		})
		.collect::<Vec<_>>();
	Ok(json!({ "attempts": statuses }))
}
