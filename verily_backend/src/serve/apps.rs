//! Verily Apps partner management, account linking, and partner-initiated
//! verification request operations on the app's RPC server.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Duration;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_rpc as rpc;
use rand::RngCore;
use sha2::Digest;
use sha2::Sha256;
use verily_api::AppLinkRedirect;
use verily_api::AppLinkView;
use verily_api::ProofNeed;
use verily_api::VerificationRequestView;
use verily_api::VerilyAppCreated;
use verily_api::VerilyAppDeliveryRow as VerilyAppDeliveryDto;
use verily_api::VerilyAppKey;
use verily_api::VerilyAppKeyRotated;
use verily_api::VerilyAppRow as VerilyAppDto;
use verily_api::VerilyAppSecretRotated;
use verily_rewards::schema::ActionRow;
use verily_verification::asn1::hex_lower;

use super::backend;
use super::catalogue::{is_open, place_for};
use super::db;
use super::is_action_safety_held;
use super::me;
use super::parse_id;
use super::proof_kind;
use super::require_active;
use super::requirements;
use super::signed_in;
use crate::partner_http::validate_outbound_url;
use crate::schema::Attempt;
use crate::schema::NewVerilyAppKeyRow;
use crate::schema::NewVerilyAppLinkCodeRow;
use crate::schema::NewVerilyAppRedirectUriRow;
use crate::schema::NewVerilyAppRow;
use crate::schema::VerificationRequestRow;
use crate::schema::VerilyAppKeyRow;
use crate::schema::VerilyAppLinkCodeRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppRedirectUriRow;
use crate::schema::VerilyAppRow;
use crate::schema::VerilyAppWebhookDeliveryRow;

pub(crate) async fn active_owner(
	connection: &impl Read,
	owner: Id<AuthAccount>,
) -> rpc::Result<()> {
	require_active(connection, owner).await?;
	check_accounts(connection, owner, owner).await
}

/// All owner changes run in the same serializable transaction as this check.
async fn editable_app(cx: &rpc::MutationCx, app_id: &str) -> rpc::Result<VerilyAppRow> {
	let owner = me(cx.context())?;
	active_owner(cx.tx(), owner).await?;
	let id = Id::<VerilyAppRow>::from_uuid(parse_id(app_id)?);
	let app = VerilyAppRow::query()
		.filter(|r| r.id.eq(id) & r.owner_id.eq(owner))
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if !app.active {
		return Err(rpc::Error::forbidden("appInactive"));
	}
	Ok(app)
}

/// Lists partner apps owned by the signed-in creator.
pub async fn list_my_apps(cx: &rpc::QueryCx) -> rpc::Result<Vec<VerilyAppDto>> {
	let owner = me(cx.context())?;
	active_owner(cx.db(), owner).await?;
	let rows = VerilyAppRow::query()
		.filter(|row| row.owner_id.eq(owner))
		.order_by(|row| row.created_at.desc())
		.limit(50)
		.all(cx.db())
		.await
		.map_err(db)?;
	let mut out = Vec::with_capacity(rows.len());
	for row in rows {
		out.push(app_dto(cx.db(), row).await?);
	}
	Ok(out)
}

/// Registers a new Verily App, generating a one-time API key (`vly_...`) and
/// webhook HMAC secret. Only hashes are persisted for the API key.
pub async fn create_app(
	cx: &rpc::MutationCx,
	name: String,
	slug: String,
	webhook_url: Option<String>,
) -> rpc::Result<VerilyAppCreated> {
	let owner = me(cx.context())?;
	active_owner(cx.tx(), owner).await?;
	let name = name.trim().to_owned();
	let slug = slug.trim().to_ascii_lowercase();
	if name.is_empty()
		|| name.len() > 80
		|| name.chars().any(unsafe_display_char)
		|| slug.is_empty()
		|| slug.len() > 64
	{
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	if !slug
		.bytes()
		.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
	{
		return Err(rpc::Error::invalid("invalidSlug"));
	}
	let webhook_url = webhook_url
		.map(|u| u.trim().to_owned())
		.filter(|u| !u.is_empty());
	if let Some(url) = &webhook_url {
		validate_outbound_url(url).map_err(|_| rpc::Error::invalid("invalidWebhookUrl"))?;
	}

	let master = &backend(cx.context())?.webhook_master;
	let app_row = NewVerilyAppRow {
		owner_id: owner,
		name,
		slug,
		webhook_url,
		legacy_webhook_secret: None,
		webhook_secret_version: 1,
		webhook_secret_rotated_at: None,
		webhook_key_id: Some(master.id.clone()),
		active: true,
		rate_window_started_at: None,
		rate_window_count: 0,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let webhook_secret = master.derive(app_row.id, app_row.webhook_secret_version);
	let (api_key_once, key_prefix, key_hash) = generate_api_key();
	NewVerilyAppKeyRow {
		app_id: app_row.id,
		key_prefix,
		key_hash,
		revoked_at: None,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let dto = app_dto(cx.tx(), app_row).await?;
	Ok(VerilyAppCreated {
		app: dto,
		api_key_once,
		webhook_secret_once: webhook_secret,
	})
}

/// Revocation is terminal. An edit can never write the active flag or signing secret.
pub async fn update_app(
	cx: &rpc::MutationCx,
	app_id: String,
	name: String,
	webhook_url: Option<String>,
	active: bool,
) -> rpc::Result<VerilyAppDto> {
	let mut row = editable_app(cx, &app_id).await?;
	let update = VerilyAppRow::update()
		.filter(|r| r.id.eq(row.id) & r.owner_id.eq(row.owner_id) & r.active.eq(true));
	let changed = if active {
		row.name = name.trim().to_owned();
		if row.name.is_empty() || row.name.len() > 80 || row.name.chars().any(unsafe_display_char) {
			return Err(rpc::Error::invalid("invalidRequest"));
		}
		row.webhook_url = webhook_url
			.map(|u| u.trim().to_owned())
			.filter(|u| !u.is_empty());
		if let Some(url) = &row.webhook_url {
			validate_outbound_url(url).map_err(|_| rpc::Error::invalid("invalidWebhookUrl"))?;
		}
		update
			.set(|r| r.name, row.name.clone())
			.set(|r| r.webhook_url, row.webhook_url.clone())
			.run(cx.tx())
			.await
	} else {
		// A stale or invalid settings form must not prevent revocation.
		row.active = false;
		update.set(|r| r.active, false).run(cx.tx()).await
	}
	.map_err(db)?;
	if changed != 1 {
		return Err(rpc::Error::conflict("appChanged"));
	}
	app_dto(cx.tx(), row).await
}

/// Advance exactly one version. A second rotation retires the older predecessor.
pub async fn rotate_app_webhook_secret(
	cx: &rpc::MutationCx,
	app_id: String,
) -> rpc::Result<VerilyAppSecretRotated> {
	let app = editable_app(cx, &app_id).await?;
	let master = &backend(cx.context())?.webhook_master;
	master
		.keys(&app)
		.map_err(|_| rpc::Error::retry("webhooksUnavailable"))?;
	let version = app
		.webhook_secret_version
		.checked_add(1)
		.ok_or_else(|| rpc::Error::conflict("appChanged"))?;
	let update = VerilyAppRow::update()
		.filter(|r| {
			r.id.eq(app.id)
				& r.owner_id.eq(app.owner_id)
				& r.active.eq(true)
				& r.webhook_secret_version.eq(app.webhook_secret_version)
		})
		.set(|r| r.webhook_secret_version, version)
		.set(|r| r.webhook_secret_rotated_at, Some(Utc::now()))
		.set(|r| r.webhook_key_id, Some(master.id.clone()));
	let update = if version == 1 {
		update
	} else {
		update.set(|r| r.legacy_webhook_secret, None::<String>)
	};
	let changed = update.run(cx.tx()).await.map_err(db)?;
	if changed != 1 {
		return Err(rpc::Error::conflict("appChanged"));
	}
	Ok(VerilyAppSecretRotated {
		webhook_secret_once: master.derive(app.id, version),
	})
}

/// Rotates a partner app's API key (issuing a fresh key without revoking old keys immediately).
pub async fn rotate_app_key(
	cx: &rpc::MutationCx,
	app_id: String,
) -> rpc::Result<VerilyAppKeyRotated> {
	let app = editable_app(cx, &app_id).await?;
	if VerilyAppKeyRow::query()
		.filter(|key| key.app_id.eq(app.id) & key.revoked_at.is_null())
		.count(cx.tx())
		.await
		.map_err(db)?
		>= 2
	{
		return Err(rpc::Error::conflict("keyLimit"));
	}

	let (api_key_once, key_prefix, key_hash) = generate_api_key();
	let row = NewVerilyAppKeyRow {
		app_id: app.id,
		key_prefix: key_prefix.clone(),
		key_hash,
		revoked_at: None,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	Ok(VerilyAppKeyRotated {
		key_id: row.id.to_string(),
		api_key_once,
		key_prefix,
	})
}

/// Revokes a partner API key.
pub async fn revoke_app_key(
	cx: &rpc::MutationCx,
	app_id: String,
	key_id: String,
) -> rpc::Result<bool> {
	let app = editable_app(cx, &app_id).await?;
	let kid = Id::<VerilyAppKeyRow>::from_uuid(parse_id(&key_id)?);
	let mut key = VerilyAppKeyRow::query()
		.filter(|r| r.id.eq(kid) & r.app_id.eq(app.id))
		.first(cx.tx())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if key.revoked_at.is_none() {
		key.revoked_at = Some(Utc::now());
		key.save(cx.tx()).await.map_err(db)?;
	}
	Ok(true)
}

/// Adds an allowlisted redirect URI for deep-link account linking.
pub async fn add_app_redirect_uri(
	cx: &rpc::MutationCx,
	app_id: String,
	uri: String,
) -> rpc::Result<VerilyAppDto> {
	let app = editable_app(cx, &app_id).await?;
	let uri = uri.trim().to_owned();
	if !safe_callback(&uri) {
		return Err(rpc::Error::invalid("invalidRedirectUri"));
	}
	if VerilyAppRedirectUriRow::query()
		.filter(|r| r.app_id.eq(app.id) & r.uri.eq(uri.clone()))
		.exists(cx.tx())
		.await
		.map_err(db)?
	{
		return Err(rpc::Error::conflict("duplicateRedirectUri"));
	}
	NewVerilyAppRedirectUriRow {
		app_id: app.id,
		uri,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;
	app_dto(cx.tx(), app).await
}

/// Remove every matching registration (older clients allowed duplicates).
/// Unused codes must stay invalid even if the address is registered again.
pub async fn remove_app_redirect_uri(
	cx: &rpc::MutationCx,
	app_id: String,
	uri: String,
) -> rpc::Result<bool> {
	let app = editable_app(cx, &app_id).await?;
	let removed = VerilyAppRedirectUriRow::query()
		.filter(|r| r.app_id.eq(app.id) & r.uri.eq(uri.clone()))
		.delete(cx.tx())
		.await
		.map_err(db)?;
	if removed == 0 {
		return Err(rpc::Error::not_found("notFound"));
	}
	VerilyAppLinkCodeRow::query()
		.filter(|r| r.app_id.eq(app.id) & r.redirect_uri.eq(uri) & r.exchanged_at.is_null())
		.delete(cx.tx())
		.await
		.map_err(db)?;
	Ok(true)
}

/// Lists recent webhook deliveries for a partner app.
pub async fn list_app_deliveries(
	cx: &rpc::QueryCx,
	app_id: String,
) -> rpc::Result<Vec<VerilyAppDeliveryDto>> {
	let owner = me(cx.context())?;
	active_owner(cx.db(), owner).await?;
	let aid = Id::<VerilyAppRow>::from_uuid(parse_id(&app_id)?);
	let Some(app) = VerilyAppRow::query()
		.filter(|r| r.id.eq(aid) & r.owner_id.eq(owner))
		.first(cx.db())
		.await
		.map_err(db)?
	else {
		return Err(rpc::Error::not_found("notFound"));
	};
	let rows = VerilyAppWebhookDeliveryRow::query()
		.filter(|r| r.app_id.eq(app.id))
		.order_by(|r| r.created_at.desc())
		.limit(50)
		.all(cx.db())
		.await
		.map_err(db)?;
	Ok(rows
		.into_iter()
		.map(|r| VerilyAppDeliveryDto {
			id: r.id.to_string(),
			event_type: r.event_type,
			status: r.status,
			attempts: r.attempts,
			last_status_code: r.last_status_code,
		})
		.collect())
}

/// Resolve the exact registration before asking the person for consent.
pub async fn describe_app_link(
	cx: &rpc::QueryCx,
	app: String,
	redirect_uri: String,
	state: Option<String>,
) -> rpc::Result<AppLinkView> {
	let person = signed_in(cx.context())?;
	let app = link_partner(
		cx.db(),
		person.account,
		&app,
		&redirect_uri,
		state.as_deref(),
	)
	.await?;
	check_accounts(
		&cx.db().connection().system(ACCOUNT_CHECK),
		person.account,
		app.owner_id,
	)
	.await?;
	Ok(AppLinkView {
		app_id: app.id.to_string(),
		app_name: app.name,
		redirect_uri,
		state,
		session_id: person.session.to_string(),
	})
}

/// Re-read the registration inside the decision transaction, even for a
/// denial. A name change or another browser session needs fresh consent.
pub async fn decide_app_link(
	cx: &rpc::MutationCx,
	request: AppLinkView,
	approve: bool,
) -> rpc::Result<AppLinkRedirect> {
	let person = signed_in(cx.context())?;
	if person.session.to_string() != request.session_id {
		return Err(rpc::Error::forbidden("sessionChanged"));
	}
	let app = link_partner(
		cx.tx(),
		person.account,
		&request.app_id,
		&request.redirect_uri,
		request.state.as_deref(),
	)
	.await?;
	if app.id.to_string() != request.app_id || app.name != request.app_name {
		return Err(rpc::Error::conflict("appChanged"));
	}
	check_accounts(
		&cx.tx().system(ACCOUNT_CHECK).map_err(db)?,
		person.account,
		app.owner_id,
	)
	.await?;

	let code = if approve {
		let code = format!("vlc_{}", random_token(24));
		NewVerilyAppLinkCodeRow {
			app_id: app.id,
			account_id: person.account,
			code_hash: hex_lower(&Sha256::digest(code.as_bytes())),
			redirect_uri: request.redirect_uri.clone(),
			expires_at: Utc::now() + Duration::minutes(5),
			exchanged_at: None,
		}
		.insert(cx.tx())
		.await
		.map_err(db)?;
		Some(code)
	} else {
		None
	};
	let mut params = url::form_urlencoded::Serializer::new(String::new());
	if let Some(code) = code {
		params.append_pair("code", &code);
	} else {
		params.append_pair("error", "access_denied");
	}
	if let Some(state) = request.state {
		params.append_pair("state", &state);
	}
	Ok(registered_return(request.redirect_uri, &params.finish()))
}

// Serializing a parsed URL would normalize the registered spelling.
fn registered_return(mut redirect_to: String, params: &str) -> AppLinkRedirect {
	match redirect_to.split_once('?') {
		None => redirect_to.push('?'),
		Some((_, "")) => {}
		Some((_, query)) if query.ends_with('&') => {}
		Some(_) => redirect_to.push('&'),
	}
	redirect_to.push_str(params);
	AppLinkRedirect { redirect_to }
}

// Auth normally exposes only the caller's own account. Read only the
// eligibility of the two accounts involved, never the partner's profile.
const ACCOUNT_CHECK: &str = "check account status for a registered app link";

pub(super) async fn check_accounts(
	system: &impl Read,
	participant: Id<AuthAccount>,
	owner: Id<AuthAccount>,
) -> rpc::Result<()> {
	let now = Utc::now();
	let eligible = AuthAccount::query()
		.filter(|row| row.id.eq(participant) | row.id.eq(owner))
		.filter(|row| row.disabled_at.is_null() | row.disabled_until.lte(now))
		.filter(|row| row.locked_until.is_null() | row.locked_until.lte(now))
		.count(system)
		.await
		.map_err(db)?;
	if eligible != 1 + u64::from(participant != owner) {
		return Err(rpc::Error::forbidden("accountUnavailable"));
	}
	Ok(())
}

/// Repeat the same checks at redemption, using only the grant's participant.
pub(crate) async fn validate_link_grant(
	tx: &leptoskit_db::Tx,
	code: &VerilyAppLinkCodeRow,
) -> rpc::Result<()> {
	let app = link_partner(
		tx,
		code.account_id,
		&code.app_id.to_string(),
		&code.redirect_uri,
		None,
	)
	.await?;
	check_accounts(&tx.system(ACCOUNT_CHECK)?, code.account_id, app.owner_id).await
}

async fn link_partner(
	connection: &impl Read,
	participant: Id<AuthAccount>,
	app: &str,
	uri: &str,
	state: Option<&str>,
) -> rpc::Result<VerilyAppRow> {
	require_active(connection, participant).await?;
	if !safe_callback(uri)
		|| state.is_some_and(|value| {
			!(1..=256).contains(&value.len()) || !value.bytes().all(|b| matches!(b, b' '..=b'~'))
		}) {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	// Documented links use the app ID. Existing partner slugs are also
	// accepted, but a UUID always names an ID and never falls back to a slug.
	let query = VerilyAppRow::query();
	let app = if let Ok(id) = uuid::Uuid::parse_str(app) {
		query.filter(|r| r.id.eq(Id::<VerilyAppRow>::from_uuid(id)))
	} else if (1..=64).contains(&app.len())
		&& app
			.bytes()
			.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
	{
		query.filter(|r| r.slug.eq(app.to_owned()))
	} else {
		return Err(rpc::Error::invalid("invalidRequest"));
	}
	.first(connection)
	.await
	.map_err(db)?
	.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if !app.active || app.name.chars().any(unsafe_display_char) {
		return Err(rpc::Error::forbidden("appInactive"));
	}
	require_active(connection, app.owner_id).await?;
	if !VerilyAppRedirectUriRow::query()
		.filter(|r| r.app_id.eq(app.id) & r.uri.eq(uri.to_owned()))
		.exists(connection)
		.await
		.map_err(db)?
	{
		return Err(rpc::Error::invalid("redirectUriNotAllowed"));
	}
	Ok(app)
}

pub(super) fn unsafe_display_char(c: char) -> bool {
	c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
}

/// Registrations can predate these checks. Never turn a parseable but
/// unsafe stored string into a navigation, even on the error path.
fn safe_callback(uri: &str) -> bool {
	if !(4..=512).contains(&uri.len())
		|| uri.contains(['*', '#', '\\'])
		|| uri
			.chars()
			.any(|c| unsafe_display_char(c) || c.is_whitespace())
	{
		return false;
	}
	let Ok(parsed) = url::Url::parse(uri) else {
		return false;
	};
	if !(2..=63).contains(&parsed.scheme().len())
		|| matches!(
			parsed.scheme(),
			"http"
				| "javascript"
				| "data"
				| "file"
				| "vbscript"
				| "about"
				| "blob"
				| "ftp"
				| "ws"
				| "wss"
				| "mailto"
				| "tel"
				| "sms"
				| "intent"
				| "content"
				| "verily"
				| "filesystem"
				| "view-source"
				| "chrome"
				| "resource"
				| "jar"
		)
		|| !parsed.username().is_empty()
		|| parsed.password().is_some()
	{
		return false;
	}
	let target = &uri[parsed.scheme().len() + 1..];
	let path = target.split('?').next().unwrap_or_default();
	if path.trim_matches('/').is_empty()
		|| path.split('/').any(|segment| {
			matches!(
				segment.to_ascii_lowercase().as_str(),
				"." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"
			)
		}) {
		return false;
	}
	if let Some(rest) = path.strip_prefix("//") {
		let authority = rest.split('/').next().unwrap_or_default();
		if authority.is_empty() || authority.contains(['@', '%']) || !parsed.has_host() {
			return false;
		}
	} else if parsed.scheme() == "https" {
		return false;
	}
	for escape in uri.split('%').skip(1) {
		let Some(byte) = escape
			.get(..2)
			.and_then(|hex| u8::from_str_radix(hex, 16).ok())
		else {
			return false;
		};
		if byte.is_ascii_control() || byte == b'\\' {
			return false;
		}
	}
	!parsed.query().is_some_and(|q| q.contains(';'))
		&& !parsed.query_pairs().any(|(key, _)| {
			key.contains(['%', '[', ']', '\u{fffd}'])
				|| matches!(
					key.trim().to_ascii_lowercase().as_str(),
					"code" | "state" | "error" | "error_description" | "error_uri"
				)
		})
}

/// Revokes a user's linked partner app connection.
pub async fn revoke_app_link(cx: &rpc::MutationCx, app_id: String) -> rpc::Result<bool> {
	let account = me(cx.context())?;
	let aid = Id::<VerilyAppRow>::from_uuid(parse_id(&app_id)?);
	// An outstanding approval must not be able to recreate a revoked link.
	VerilyAppLinkCodeRow::query()
		.filter(|r| r.app_id.eq(aid) & r.account_id.eq(account) & r.exchanged_at.is_null())
		.delete(cx.tx())
		.await
		.map_err(db)?;
	let links = VerilyAppLinkRow::query()
		.filter(|r| r.app_id.eq(aid) & r.account_id.eq(account))
		.all(cx.tx())
		.await
		.map_err(db)?;
	for mut link in links {
		link.delete(cx.tx()).await.map_err(db)?;
	}
	Ok(true)
}

/// Request returns retain the HTTPS restriction, plus the registered link
/// checks. Never let an existing query override the status Verily appends.
pub(crate) async fn request_callback_registered(
	connection: &impl Read,
	app: Id<VerilyAppRow>,
	uri: &str,
) -> Result<bool, leptoskit_db::DbError> {
	if !uri.starts_with("https://")
		|| !uri.is_ascii()
		|| !safe_callback(uri)
		|| !validate_outbound_url(uri).is_ok_and(|url| {
			url.port().is_none()
				&& url.domain().is_some_and(|host| {
					host != "verily.fun"
						&& host.contains('.')
						&& !host.ends_with(".localhost")
						&& !host.ends_with('.')
				})
				&& !url.query_pairs().any(|(key, _)| {
					matches!(
						key.trim().to_ascii_lowercase().as_str(),
						"status" | "request_id"
					)
				})
		}) {
		return Ok(false);
	}
	VerilyAppRedirectUriRow::query()
		.filter(|r| r.app_id.eq(app) & r.uri.eq(uri.to_owned()))
		.exists(connection)
		.await
}

async fn load_verification_request(
	connection: &impl Read,
	system: &impl Read,
	caller: Id<AuthAccount>,
	request_id: &str,
) -> rpc::Result<(VerificationRequestRow, VerilyAppRow, ActionRow)> {
	require_active(connection, caller).await?;
	let id = Id::<VerificationRequestRow>::from_uuid(parse_id(request_id)?);
	let mut row = VerificationRequestRow::query()
		.filter(|r| r.id.eq(id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	let app = VerilyAppRow::query()
		.filter(|a| a.id.eq(row.app_id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	check_accounts(system, caller, app.owner_id).await?;
	require_active(connection, app.owner_id).await?;
	if !app.active || app.name.chars().any(unsafe_display_char) {
		return Err(rpc::Error::not_found("notFound"));
	}
	if let Some(uri) = &row.callback_url
		&& !request_callback_registered(connection, app.id, uri)
			.await
			.map_err(db)?
	{
		row.callback_url = None;
	}
	let action = ActionRow::query()
		.filter(|a| a.id.eq(row.action_id))
		.first(connection)
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))?;
	if action.status == "draft"
		|| (unclaimed(&row) && !is_open(&action, Utc::now()))
		|| is_action_safety_held(connection, &action.id.to_string()).await?
	{
		return Err(rpc::Error::not_found("notFound"));
	}
	Ok((row, app, action))
}

fn unclaimed(row: &VerificationRequestRow) -> bool {
	row.status == "open"
		&& row.participant_id.is_none()
		&& row.attempt_id.is_none()
		&& row.receipt_jws.is_none()
}

/// A link grants a preview until someone accepts. Only the participant can
/// read private fields or reopen a claimed request.
pub async fn get_verification_request(
	cx: &rpc::QueryCx,
	request_id: String,
) -> rpc::Result<VerificationRequestView> {
	let viewer = me(cx.context())?;
	let (row, app, action) = load_verification_request(
		cx.db(),
		&cx.db().connection().system(ACCOUNT_CHECK),
		viewer,
		&request_id,
	)
	.await?;
	if row.participant_id != Some(viewer) && (!unclaimed(&row) || row.expires_at <= Utc::now()) {
		return Err(rpc::Error::not_found("notFound"));
	}
	verification_request_dto(cx.db(), row, app, action, viewer).await
}

/// Binds the signed-in participant to an open verification request.
pub async fn start_verification_request(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<VerificationRequestView> {
	let participant = me(cx.context())?;
	let (mut row, app, action) = load_verification_request(
		cx.tx(),
		&cx.tx().system(ACCOUNT_CHECK).map_err(db)?,
		participant,
		&request_id,
	)
	.await?;
	if row.receipt_jws.is_some() {
		return Err(rpc::Error::conflict("requestUnavailable"));
	}
	if row.expires_at <= Utc::now() {
		return Err(rpc::Error::invalid("requestExpired"));
	}
	if row.status == "in_progress" && row.participant_id == Some(participant) {
		return verification_request_dto(cx.tx(), row, app, action, participant).await;
	}
	if !unclaimed(&row) {
		return Err(rpc::Error::conflict("requestUnavailable"));
	}
	let claimed_at = Utc::now();
	let claimed = VerificationRequestRow::update()
		.filter(|r| {
			r.id.eq(row.id)
				& r.status.eq("open")
				& r.participant_id.is_null()
				& r.attempt_id.is_null()
				& r.receipt_jws.is_null()
				& r.expires_at.gt(Utc::now())
		})
		.set(|r| r.participant_id, Some(participant))
		.set(|r| r.status, "in_progress")
		.run(cx.tx())
		.await
		.map_err(db)?;
	if claimed != 1 {
		return Err(rpc::Error::conflict("requestUnavailable"));
	}
	"in_progress".clone_into(&mut row.status);
	row.participant_id = Some(participant);
	row.updated_at = claimed_at;
	verification_request_dto(cx.tx(), row, app, action, participant).await
}

/// Only the claimant can withdraw before submitting proof.
pub async fn cancel_verification_request(
	cx: &rpc::MutationCx,
	request_id: String,
) -> rpc::Result<VerificationRequestView> {
	let caller = me(cx.context())?;
	let (mut row, app, action) = load_verification_request(
		cx.tx(),
		&cx.tx().system(ACCOUNT_CHECK).map_err(db)?,
		caller,
		&request_id,
	)
	.await?;
	if row.participant_id != Some(caller) {
		return Err(rpc::Error::forbidden("forbidden"));
	}
	if participant_status(cx.tx(), &row, caller).await? != "in_progress" {
		return Err(rpc::Error::conflict("requestUnavailable"));
	}
	let cancelled = VerificationRequestRow::update()
		.filter(|r| {
			r.id.eq(row.id)
				& r.status.eq("in_progress")
				& r.participant_id.eq(Some(caller))
				& r.updated_at.eq(row.updated_at)
				& r.receipt_jws.is_null()
				& r.expires_at.gt(Utc::now())
		})
		.set(|r| r.status, "cancelled")
		.run(cx.tx())
		.await
		.map_err(db)?;
	if cancelled != 1 {
		return Err(rpc::Error::conflict("requestUnavailable"));
	}
	"cancelled".clone_into(&mut row.status);
	verification_request_dto(cx.tx(), row, app, action, caller).await
}

/// A personal decline leaves an unclaimed link untouched. Once claimed,
/// only its participant may return, using the outcome read here, never a
/// destination or a verdict from the phone.
pub async fn return_verification_request(
	cx: &rpc::MutationCx,
	request_id: String,
	declined: bool,
) -> rpc::Result<AppLinkRedirect> {
	let caller = me(cx.context())?;
	let (row, _, _) = load_verification_request(
		cx.tx(),
		&cx.tx().system(ACCOUNT_CHECK).map_err(db)?,
		caller,
		&request_id,
	)
	.await?;
	if row.expires_at <= Utc::now() {
		return Err(rpc::Error::invalid("requestExpired"));
	}
	let status = if declined && unclaimed(&row) {
		"declined"
	} else if !declined && row.participant_id == Some(caller) {
		match participant_status(cx.tx(), &row, caller).await? {
			"verified" => "verified",
			"rejected" => "rejected",
			"pending_review" | "verifying" => "pending",
			"cancelled" => "cancelled",
			_ => return Err(rpc::Error::conflict("requestUnavailable")),
		}
	} else {
		return Err(rpc::Error::conflict("requestUnavailable"));
	};
	let uri = row
		.callback_url
		.ok_or_else(|| rpc::Error::invalid("redirectUriNotAllowed"))?;
	Ok(registered_return(uri, &format!("status={status}")))
}

/// Settlement attaches the attempt only on a final verdict. While waiting,
/// show an in-time submission for this participant instead of restarting it.
async fn participant_status<'a>(
	connection: &impl Read,
	row: &'a VerificationRequestRow,
	viewer: Id<AuthAccount>,
) -> rpc::Result<&'a str> {
	if matches!(row.status.as_str(), "open" | "in_progress") && row.expires_at <= Utc::now() {
		return Ok("expired");
	}
	if row.status == "in_progress"
		&& row.participant_id == Some(viewer)
		&& let Some(attempt) = Attempt::query()
			.filter(|a| {
				a.action_id.eq(row.action_id)
					& a.participant_id.eq(viewer)
					& a.submitted_at.gte(row.updated_at)
					& a.submitted_at.lt(row.expires_at)
			})
			.order_by(|a| a.submitted_at.desc())
			.first(connection)
			.await
			.map_err(db)?
		&& row.attempt_id.is_none_or(|id| id == attempt.id)
	{
		match attempt.status.as_str() {
			"pending_review" => return Ok("pending_review"),
			"verifying" => return Ok("verifying"),
			"capacity_reached" => return Ok("capacity_reached"),
			_ => {}
		}
	}
	Ok(&row.status)
}

async fn app_dto(connection: &impl Read, row: VerilyAppRow) -> Result<VerilyAppDto, rpc::Error> {
	let keys = VerilyAppKeyRow::query()
		.filter(|k| k.app_id.eq(row.id))
		.order_by(|k| k.created_at.desc())
		.all(connection)
		.await
		.map_err(db)?;
	let keys: Vec<_> = keys
		.into_iter()
		.map(|k| VerilyAppKey {
			id: k.id.to_string(),
			prefix: k.key_prefix,
			revoked: !row.active || k.revoked_at.is_some(),
		})
		.collect();
	let key_prefix = keys
		.iter()
		.find(|k| !k.revoked)
		.map(|k| k.prefix.clone())
		.unwrap_or_default();
	let uris = VerilyAppRedirectUriRow::query()
		.filter(|u| u.app_id.eq(row.id))
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|u| u.uri)
		.collect();
	Ok(VerilyAppDto {
		id: row.id.to_string(),
		name: row.name,
		slug: row.slug,
		webhook_url: row.webhook_url,
		active: row.active,
		key_prefix,
		keys,
		redirect_uris: uris,
	})
}

async fn verification_request_dto(
	connection: &impl Read,
	row: VerificationRequestRow,
	app: VerilyAppRow,
	action: ActionRow,
	viewer: Id<AuthAccount>,
) -> Result<VerificationRequestView, rpc::Error> {
	let proofs = requirements(&action)?
		.into_iter()
		.filter(|step| step.is_required)
		.map(|step| {
			let kind = proof_kind(step.kind);
			ProofNeed {
				id: step.id.to_string(),
				title: step.title,
				kind,
				live: kind.needs_live_capture(),
				// The action's own page shows these.
				instructions: None,
			}
		})
		.collect();
	let is_participant = row.participant_id == Some(viewer);
	let place_name = place_for(connection, row.action_id)
		.await?
		.map(|p| p.place_name)
		.unwrap_or_default();
	let status = participant_status(connection, &row, viewer)
		.await?
		.to_owned();
	Ok(VerificationRequestView {
		id: row.id.to_string(),
		app_name: app.name,
		action_id: row.action_id.to_string(),
		action_title: action.title,
		proofs,
		place_name,
		is_participant,
		can_return: row.callback_url.is_some()
			&& row.expires_at > Utc::now()
			&& (is_participant || unclaimed(&row)),
		status,
		expires_at_unix: row.expires_at.timestamp(),
		callback_url: row
			.callback_url
			.filter(|_| is_participant && row.expires_at > Utc::now()),
		receipt_jws: row.receipt_jws.filter(|jws| {
			is_participant
				&& row.status == "verified"
				&& crate::partner_http::shareable_receipt(jws, row.external_subject.as_deref())
		}),
	})
}

/// `vly_<16 hex>.<43 base64url>`. The part before the dot names the key and is
/// safe to show; the part after it is the secret.
fn generate_api_key() -> (String, String, String) {
	let prefix = format!("vly_{}", hex_lower(&rand::random::<[u8; 8]>()));
	let raw = format!("{prefix}.{}", random_token(32));
	let hash = hex_lower(&Sha256::digest(raw.as_bytes()));
	(raw, prefix, hash)
}

fn random_token(bytes_len: usize) -> String {
	let mut buf = vec![0u8; bytes_len];
	rand::thread_rng().fill_bytes(&mut buf);
	URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(test)]
mod tests {
	use super::safe_callback;

	#[test]
	fn even_a_registered_callback_must_be_safe_and_unambiguous() {
		for uri in [
			"https://example.test",
			"https://example.test/path?q=a%20b",
			"com.example.app://callback",
			"fitquest://linked",
			"com.example.app:/return",
		] {
			assert!(safe_callback(uri), "{uri}");
		}
		for uri in [
			"",
			"/callback",
			"//example.test",
			"https:example.test",
			"https:///example.test",
			"https://@example.test",
			"https://name@example.test",
			"fitquest://a:b@host",
			"https://a\\@example.test",
			"https://example.test/*",
			"https://example.test#",
			"https://example.test/ space",
			"https://example.test/%0d",
			"https://example.test/%zz",
			"https://example.test/ok/%2e./other",
			"https://example.test/?a=1&%2563ode=old",
			"https://example.test/?state%5b%5d=old",
			"https://example.test/?error_uri=old",
			"https://example.test/?code=old",
			"https://example.test/?%73tate",
			"fitquest://linked?ok=yes&ERROR=old",
			"fitquest://linked?x=1;state=x",
			"verily://link",
			"http://example.test",
			"JaVaScRiPt:alert(1)",
			"data:text/html,x",
			"file:///tmp",
			"blob:https://example.test",
			"intent://other",
			"mailto:other",
			"x://cb",
		] {
			assert!(!safe_callback(uri), "{uri}");
		}
	}
}
