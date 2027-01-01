//! Verily Apps partner management and account linking on the app's RPC server.

use std::cmp::Reverse;
use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Duration;
use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Timestamp;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;
use rand::RngCore;
use sha2::Digest;
use sha2::Sha256;
use unicode_properties::GeneralCategoryGroup as Group;
use unicode_properties::UnicodeGeneralCategory;
use verily_api::AppLinkRedirect;
use verily_api::AppLinkView;
use verily_api::ConfirmationMode;
use verily_api::SigningSecretState;
use verily_api::VerilyAppAction;
use verily_api::VerilyAppConfirmation;
use verily_api::VerilyAppCreated;
use verily_api::VerilyAppDeliveryRow as VerilyAppDeliveryDto;
use verily_api::VerilyAppKey;
use verily_api::VerilyAppKeyRotated;
use verily_api::VerilyAppRow as VerilyAppDto;
use verily_api::VerilyAppSecretRotated;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionDefinitionStatus;
use verily_shared::AppVerificationMode;
use verily_verification::asn1::hex_lower;

use super::backend;
use super::catalogue::standings;
use super::db;
use super::external::requirement;
use super::me;
use super::moderation::held_targets;
use super::name;
use super::parse_id;
use super::require_active;
use super::requirements;
use super::signed_in;
use crate::events;
use crate::jobs;
use crate::partner_http::validate_outbound_url;
use crate::schema::AccountClosureRow;
use crate::schema::NewVerilyAppKeyRow;
use crate::schema::NewVerilyAppLinkCodeRow;
use crate::schema::NewVerilyAppRedirectUriRow;
use crate::schema::NewVerilyAppRow;
use crate::schema::VerificationRequestRow;
use crate::schema::VerilyAppConfirmationReceiptRow;
use crate::schema::VerilyAppConfirmationRow;
use crate::schema::VerilyAppKeyRow;
use crate::schema::VerilyAppLinkCodeRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppPullCheckRow;
use crate::schema::VerilyAppRedirectUriRow;
use crate::schema::VerilyAppRow;
use crate::schema::VerilyAppWebhookDeliveryRow;
use crate::webhook::WebhookMaster;

/// How long an App has to exchange a link code.
const LINK_CODE_LIFETIME: Duration = Duration::minutes(5);

/// How many link codes one person may ask for from one App in an hour.
const LINK_CODES_PER_HOUR: u64 = 20;

/// How many tests an App's server can get in [`WEBHOOK_TEST_WINDOW`], so the
/// button can't flood one.
const WEBHOOK_TESTS: u64 = 10;
const WEBHOOK_TEST_WINDOW: Duration = Duration::minutes(10);

/// How many calls, confirmations, actions and requests for a proof of an App its
/// owner can see, of each.
pub(super) const LISTED: u8 = 50;

/// The longest name of an App or a creator, as their tables limit it.
const NAME_LENGTH: usize = 80;

/// The longest webhook address, as the table limits it.
const WEBHOOK_LENGTH: usize = 512;

/// The longest slug, as the table limits it.
const SLUG_LENGTH: usize = 64;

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
	let master = &backend(cx.context())?.webhook_master;
	let mut out = Vec::with_capacity(rows.len());
	for row in rows {
		out.push(app_dto(cx.db(), master, row).await?);
	}
	Ok(out)
}

/// Registers a new Verily App, generating a one-time API key (`vly_...`) and
/// webhook HMAC secret. Only hashes are persisted for the API key.
///
/// `slug` is a wish that the caller derives from the name. One that is empty
/// or taken never stops a registration.
pub async fn create_app(
	cx: &rpc::MutationCx,
	name: String,
	slug: String,
	webhook_url: Option<String>,
) -> rpc::Result<VerilyAppCreated> {
	let owner = me(cx.context())?;
	active_owner(cx.tx(), owner).await?;
	let name = check_name(&name).map_err(rpc::Error::invalid)?;
	let slug = slug.trim().to_ascii_lowercase();
	if slug.len() > SLUG_LENGTH {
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
		check_webhook(url).map_err(rpc::Error::invalid)?;
	}

	// Without this, a second press or a request sent again after a lost answer
	// would make another App.
	name_is_free(cx.tx(), owner, &name).await?;
	let slug = free_slug(cx.tx(), slug).await?;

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
	.map_err(|error| match error {
		// Another registration took the slug since the look. Running again
		// finds it taken and picks another.
		DbError::Conflict { .. } => rpc::Error::Contended,
		error => db(error),
	})?;

	let webhook_secret = master.derive(app_row.id, app_row.webhook_secret_version);
	let (api_key_once, key_prefix, key_hash) = generate_api_key();
	NewVerilyAppKeyRow {
		app_id: app_row.id,
		key_prefix,
		key_hash,
		revoked_at: None,
		last_used_at: None,
	}
	.insert(cx.tx())
	.await
	.map_err(db)?;

	let dto = app_dto(cx.tx(), master, app_row).await?;
	Ok(VerilyAppCreated {
		app: dto,
		api_key_once,
		webhook_secret_once: webhook_secret,
	})
}

/// Refuses a name that an active App of `owner` has. The transaction is
/// serializable, so two requests at once can't both pass.
async fn name_is_free(
	connection: &impl Read,
	owner: Id<AuthAccount>,
	name: &str,
) -> rpc::Result<()> {
	let taken = VerilyAppRow::query()
		.filter(|r| r.owner_id.eq(owner) & r.name.eq(name.to_owned()) & r.active.eq(true))
		.exists(connection)
		.await
		.map_err(db)?;
	if taken {
		return Err(rpc::Error::conflict("duplicateAppName"));
	}
	Ok(())
}

/// The wished slug, or one with a random ending if it is empty or taken.
async fn free_slug(connection: &impl Read, wish: String) -> rpc::Result<String> {
	if !wish.is_empty()
		&& !VerilyAppRow::query()
			.filter(|r| r.slug.eq(wish.clone()))
			.exists(connection)
			.await
			.map_err(db)?
	{
		return Ok(wish);
	}
	let ending = hex_lower(&rand::random::<[u8; 4]>());
	let room = SLUG_LENGTH - ending.len() - 1;
	let stem = wish.get(..room).unwrap_or(&wish).trim_matches('-');
	let stem = if stem.is_empty() { "app" } else { stem };
	Ok(format!("{stem}-{ending}"))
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
		let name = check_name(&name).map_err(rpc::Error::invalid)?;
		// Apps from before this rule can share a name, and keep it when their
		// other settings change.
		if name != row.name {
			name_is_free(cx.tx(), row.owner_id, &name).await?;
		}
		row.name = name;
		row.webhook_url = webhook_url
			.map(|u| u.trim().to_owned())
			.filter(|u| !u.is_empty());
		if let Some(url) = &row.webhook_url {
			check_webhook(url).map_err(rpc::Error::invalid)?;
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
	app_dto(cx.tx(), &backend(cx.context())?.webhook_master, row).await
}

/// Advance exactly one version. A second rotation retires the older predecessor.
///
/// `seen_version` is the one that the owner's page showed. An older app sends
/// none.
pub async fn rotate_app_webhook_secret(
	cx: &rpc::MutationCx,
	app_id: String,
	seen_version: Option<i64>,
) -> rpc::Result<VerilyAppSecretRotated> {
	let app = editable_app(cx, &app_id).await?;
	let master = &backend(cx.context())?.webhook_master;
	if master.secret_state(&app) == SigningSecretState::Unavailable {
		return Err(rpc::Error::retry("webhooksUnavailable"));
	}
	// Another tab or device made a secret since. Nobody asked to replace that one.
	if seen_version.is_some_and(|seen| seen != app.webhook_secret_version) {
		return Err(rpc::Error::conflict("secretChanged"));
	}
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

/// Sends one `webhook.test` event to the App's saved address right away, and
/// returns the id it has in [`list_app_deliveries`].
pub async fn send_webhook_test(cx: &rpc::MutationCx, app_id: String) -> rpc::Result<String> {
	let app = editable_app(cx, &app_id).await?;
	// The owner is active and so is the App, so only a hold is left.
	if !in_use(cx.tx(), &app).await.map_err(db)? {
		return Err(rpc::Error::conflict("safetyHold"));
	}
	if app.webhook_url.is_none() {
		return Err(rpc::Error::conflict("webhookMissing"));
	}
	if app.webhook_identity().is_none() {
		return Err(rpc::Error::conflict("webhookSecretMissing"));
	}
	backend(cx.context())?
		.webhook_master
		.keys(&app)
		.map_err(|_| rpc::Error::retry("webhooksUnavailable"))?;
	// The transaction is serializable, so two presses at once can't both take
	// the last place.
	let counted = Utc::now() - WEBHOOK_TEST_WINDOW;
	let sent = VerilyAppWebhookDeliveryRow::query()
		.filter(|row| {
			row.app_id.eq(app.id)
				& row.event_type.eq(events::WEBHOOK_TEST)
				& row.created_at.gt(counted)
		})
		.count(cx.tx())
		.await
		.map_err(db)?;
	if sent >= WEBHOOK_TESTS {
		return Err(rpc::Error::conflict("tooManyTests"));
	}
	Ok(events::send_test(cx, &app).await?.to_string())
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
		last_used_at: None,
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
	// Nobody would ever come back to an address that phones don't open.
	if !safe_callback(&uri) || !verily_shared::return_address::phones_open(&uri) {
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
	app_dto(cx.tx(), &backend(cx.context())?.webhook_master, app).await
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

/// The signed-in person's own App, also once it's revoked, so that they can
/// still read what it did.
pub(super) async fn readable_app(cx: &rpc::QueryCx, app_id: &str) -> rpc::Result<VerilyAppRow> {
	let owner = me(cx.context())?;
	active_owner(cx.db(), owner).await?;
	let id = Id::<VerilyAppRow>::from_uuid(parse_id(app_id)?);
	VerilyAppRow::query()
		.filter(|r| r.id.eq(id) & r.owner_id.eq(owner))
		.first(cx.db())
		.await
		.map_err(db)?
		.ok_or_else(|| rpc::Error::not_found("notFound"))
}

/// Lists the newest calls to a partner App's webhook: the events sent to it,
/// and the questions about people's proof. It never says whom one was about.
pub async fn list_app_deliveries(
	cx: &rpc::QueryCx,
	app_id: String,
) -> rpc::Result<Vec<VerilyAppDeliveryDto>> {
	let app = readable_app(cx, &app_id).await?;
	let events = VerilyAppWebhookDeliveryRow::query()
		.filter(|r| r.app_id.eq(app.id))
		.order_by(|r| r.created_at.desc())
		.order_by(|r| r.id.desc())
		.limit(LISTED.into())
		.all(cx.db())
		.await
		.map_err(db)?;
	// Nothing is known of a question that ended before its calls were kept. While
	// a deploy switches over, the server from then can still go on with one. Its
	// own calls aren't kept either, so nobody can say why it ended without a yes.
	let questions = VerilyAppPullCheckRow::query()
		.filter(|r| {
			let kept = r.calls.gt(0) | r.failure.is_not_null();
			let clear = r.status.eq("verified") | r.attempts.lte(r.calls);
			r.app_id.eq(app.id) & (r.status.eq("pending") | (kept & clear))
		})
		.order_by(|r| r.created_at.desc())
		.order_by(|r| r.id.desc())
		.limit(LISTED.into())
		.all(cx.db())
		.await
		.map_err(db)?;
	let mut calls: Vec<_> = events
		.into_iter()
		.map(|r| {
			let key = (r.created_at, r.id.uuid());
			let row = VerilyAppDeliveryDto {
				id: r.id.to_string(),
				event_type: r.event_type,
				status: r.status,
				attempts: r.attempts,
				last_status_code: r.last_status_code,
				failure: r.failure,
				answer: None,
				created_at_unix: Some(r.created_at.timestamp()),
			};
			(key, row)
		})
		.chain(questions.into_iter().map(question))
		.collect();
	calls.sort_by_key(|(key, _)| Reverse(*key));
	calls.truncate(LISTED.into());
	Ok(calls.into_iter().map(|(_, row)| row).collect())
}

/// A pull check as a call in the App's list, with what orders it there.
fn question(check: VerilyAppPullCheckRow) -> ((Timestamp, uuid::Uuid), VerilyAppDeliveryDto) {
	// The server from before answers were kept says only this much. What else is
	// kept is about an older call then.
	let settled = match check.status.as_str() {
		"verified" => Some("accepted"),
		"pending" if check.attempts > 0 => Some("pending"),
		_ => None,
	};
	let kept = check.answer.is_some() || settled.is_none();
	let said = check.answer.or_else(|| settled.map(str::to_owned));
	let again = check.attempts == 0 && check.calls < jobs::PULL_CALLS;
	let status = if check.status == "pending" && again {
		"pending"
	} else if said.is_some() {
		"delivered"
	} else {
		"failed"
	};
	// What became of a check that the App said it was still looking at.
	let answer = said.map(|said| match (said.as_str(), check.status.as_str()) {
		("pending", "verified") => "confirmed".to_owned(),
		("pending", "rejected") => "expired".to_owned(),
		("pending", "failed") => "closed".to_owned(),
		_ => said,
	});
	let row = VerilyAppDeliveryDto {
		id: check.id.to_string(),
		event_type: "attempt.verify".to_owned(),
		status: status.to_owned(),
		attempts: check.calls.max(check.attempts),
		last_status_code: check.last_status_code.filter(|_| kept),
		failure: check.failure.filter(|_| kept),
		answer,
		created_at_unix: Some(check.created_at.timestamp()),
	};
	((check.created_at, check.id.uuid()), row)
}

/// The owner's actions that name `app` in a requirement, newest first: at most
/// `limit`, and only those that come after `before` in that order. Private
/// actions are left out.
///
/// An action names its App only inside its requirements' JSON. JSON escapes
/// every quote in the text a person writes, so no such text matches. The caller
/// still checks that the App is the one that confirms each action.
pub(crate) async fn actions_confirmed_by(
	db: &impl Read,
	app: &VerilyAppRow,
	before: Option<&ActionRow>,
	limit: u64,
) -> Result<Vec<ActionRow>, DbError> {
	let private = name(&ActionDefinitionStatus::Private);
	let named = format!(r#""appId":"{}""#, app.id.uuid());
	let mut actions = ActionRow::query()
		.filter(|r| r.creator_id.eq(app.owner_id.uuid()) & r.status.ne(private))
		.filter(|r| r.requirements_json.contains(named.as_str()));
	if let Some(before) = before {
		actions = actions.filter(|r| {
			r.created_at.lt(before.created_at)
				| (r.created_at.eq(before.created_at) & r.id.lt(before.id))
		});
	}
	actions
		.order_by(|r| r.created_at.desc())
		.order_by(|r| r.id.desc())
		.limit(limit)
		.all(db)
		.await
}

/// Lists the newest of the owner's actions that this App confirms, also once
/// it's revoked, because the live ones still have to be paused.
pub async fn list_app_actions(
	cx: &rpc::QueryCx,
	app_id: String,
) -> rpc::Result<Vec<VerilyAppAction>> {
	let app = readable_app(cx, &app_id).await?;
	let actions = actions_confirmed_by(cx.db(), &app, None, LISTED.into())
		.await
		.map_err(db)?;
	let mut bound = Vec::new();
	for action in actions {
		let rules = requirements(&action)?;
		let rule = requirement(&rules).ok();
		let Some(rule) = rule.filter(|rule| rule.app_id == Some(app.id.uuid())) else {
			continue;
		};
		let mode = if rule.app_verification_mode == Some(AppVerificationMode::Pull) {
			ConfirmationMode::Pull
		} else {
			ConfirmationMode::Push
		};
		bound.push((action, mode));
	}
	let actions = bound.iter().map(|(action, _)| action);
	let standings = standings(cx.db(), actions, Utc::now()).await?;
	Ok(bound
		.into_iter()
		.map(|(action, mode)| VerilyAppAction {
			id: action.id.to_string(),
			action_key: action.action_key,
			title: action.title,
			availability: standings[&action.id],
			opens_at_unix: action.opens_at.map(|opens| opens.timestamp()),
			mode,
		})
		.collect())
}

/// Lists what became of the newest events an App sent to confirm someone.
/// Verily keeps the refused ones in a table of their own.
///
/// It never says whom an event was about. The event's id is the App's own, so
/// the App can look that up.
pub async fn list_app_confirmations(
	cx: &rpc::QueryCx,
	app_id: String,
) -> rpc::Result<Vec<VerilyAppConfirmation>> {
	let app = readable_app(cx, &app_id).await?;
	let confirmations = VerilyAppConfirmationRow::query()
		.filter(|r| r.app_id.eq(app.id))
		.order_by(|r| r.created_at.desc())
		.order_by(|r| r.id.desc())
		.limit(LISTED.into())
		.all(cx.db())
		.await
		.map_err(db)?;
	let refusals = VerilyAppConfirmationReceiptRow::query()
		.filter(|r| r.app_id.eq(app.id))
		.order_by(|r| r.created_at.desc())
		.order_by(|r| r.id.desc())
		.limit(LISTED.into())
		.all(cx.db())
		.await
		.map_err(db)?;
	let titles: HashMap<_, _> = ActionRow::query()
		.filter(|r| r.id.in_list(confirmations.iter().map(|row| row.action_id)))
		.all(cx.db())
		.await
		.map_err(db)?
		.into_iter()
		.map(|action| (action.id, action.title))
		.collect();
	let confirmations = confirmations.into_iter().map(|row| {
		// Only the request form from before the events could say that someone
		// didn't do it, and its answer had no code.
		let title = titles.get(&row.action_id).filter(|_| row.verified);
		let entry = VerilyAppConfirmation {
			id: row.id.to_string(),
			event_id: row.idempotency_key,
			accepted: row.verified,
			code: row.verified.then(|| "accepted".to_owned()),
			action_title: title.cloned(),
			received_at_unix: row.created_at.timestamp(),
		};
		((row.created_at, row.id.uuid()), entry)
	});
	let refusals = refusals.into_iter().map(|row| {
		let entry = VerilyAppConfirmation {
			id: row.id.to_string(),
			event_id: row.event_id,
			accepted: false,
			code: Some(row.rejection_code),
			action_title: None,
			received_at_unix: row.created_at.timestamp(),
		};
		((row.created_at, row.id.uuid()), entry)
	});
	let mut newest: Vec<_> = confirmations.chain(refusals).collect();
	newest.sort_unstable_by_key(|(received, _)| Reverse(*received));
	Ok(newest
		.into_iter()
		.take(LISTED.into())
		.map(|(_, entry)| entry)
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
	let already_linked = VerilyAppLinkRow::query()
		.filter(|row| row.app_id.eq(app.id) & row.account_id.eq(person.account))
		.exists(cx.db())
		.await
		.map_err(db)?;
	Ok(AppLinkView {
		already_linked,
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
		limit_link_codes(cx.tx(), app.id, person.account).await?;
		let code = format!("vlc_{}", random_token(24));
		NewVerilyAppLinkCodeRow {
			app_id: app.id,
			account_id: person.account,
			code_hash: hex_lower(&Sha256::digest(code.as_bytes())),
			redirect_uri: request.redirect_uri.clone(),
			expires_at: Utc::now() + LINK_CODE_LIFETIME,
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

/// Refuses another code to someone who asked for many, and forgets the codes
/// that no longer count.
async fn limit_link_codes(
	tx: &leptoskit_db::Tx,
	app: Id<VerilyAppRow>,
	person: Id<AuthAccount>,
) -> rpc::Result<()> {
	// A code from the last hour expires no earlier than this.
	let counted = Utc::now() + LINK_CODE_LIFETIME - Duration::hours(1);
	let theirs = || {
		VerilyAppLinkCodeRow::query()
			.filter(move |row| row.app_id.eq(app) & row.account_id.eq(person))
	};
	theirs()
		.filter(|row| row.expires_at.lt(counted))
		.delete(tx)
		.await
		.map_err(db)?;
	if theirs().count(tx).await.map_err(db)? >= LINK_CODES_PER_HOUR {
		return Err(rpc::Error::conflict("tooManyLinks"));
	}
	Ok(())
}

// Serializing a parsed URL would normalize the registered spelling.
pub(super) fn registered_return(mut redirect_to: String, params: &str) -> AppLinkRedirect {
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
pub(super) const ACCOUNT_CHECK: &str = "check account status for a registered app link";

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

/// Whether an App is in use: its owner has not revoked it or closed their
/// account, and staff are not holding it.
pub(crate) async fn in_use(connection: &impl Read, app: &VerilyAppRow) -> Result<bool, DbError> {
	Ok(app.active
		&& !AccountClosureRow::query()
			.filter(|row| row.account_id.eq(app.owner_id))
			.exists(connection)
			.await?
		&& held_targets(connection, "app", [app.id.to_string()])
			.await?
			.is_empty())
}

/// Whether an App's keys still speak for it, which ends when Verily disables
/// its owner's account too. No one is signed in when an App calls, so the
/// account table's own rule would hide the owner.
pub(crate) async fn keys_work(connection: &impl Read, app: &VerilyAppRow) -> Result<bool, DbError> {
	let enabled = connection
		.fetch(Statement::new(
			format!(
				"SELECT 1 FROM {} WHERE id = $1 AND (disabled_at IS NULL OR disabled_until <= $2)",
				super::accounts_table(connection.dialect())
			),
			vec![
				Value::Uuid(app.owner_id.uuid()),
				Value::Timestamp(Utc::now()),
			],
		))
		.await?;
	Ok(!enabled.is_empty() && in_use(connection, app).await?)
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
	// The phones refuse to open an address with an encoded backslash.
	if !safe_callback(uri)
		|| state.is_some_and(|value| {
			!(1..=256).contains(&value.len())
				|| !value
					.bytes()
					.all(|b| matches!(b, b' '..=b'~') && b != b'\\')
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
	require_active(connection, app.owner_id).await?;
	if !in_use(connection, &app).await? || app.name.chars().any(unsafe_display_char) {
		return Err(rpc::Error::forbidden("appInactive"));
	}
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

/// `name` without the space around it, or the code for why other people can't be
/// shown it.
pub(super) fn check_name(name: &str) -> Result<String, &'static str> {
	let name = name.trim();
	if name.chars().all(shows_nothing) {
		Err("nameRequired")
	} else if name.chars().count() > NAME_LENGTH {
		Err("nameTooLong")
	} else if name.chars().any(unsafe_display_char) {
		Err("nameUnsafe")
	} else {
		Ok(name.to_owned())
	}
}

/// The code for why Verily can't call the webhook address `url`, if it can't.
fn check_webhook(url: &str) -> Result<(), &'static str> {
	if url.chars().count() > WEBHOOK_LENGTH {
		return Err("webhookUrlTooLong");
	}
	validate_outbound_url(url)
		.map(drop)
		.map_err(|_| "invalidWebhookUrl")
}

/// Whether nobody can see `c` by itself: all that Unicode takes for neither a
/// letter, a number, punctuation nor a symbol, and the few empty ones that it
/// does. Some words and emoji need such characters between others, so they're
/// only refused when a name has nothing else.
pub(super) fn shows_nothing(c: char) -> bool {
	!matches!(
		c.general_category_group(),
		Group::Letter | Group::Number | Group::Punctuation | Group::Symbol
	) || matches!(
		c,
		'\u{115f}'
			| '\u{1160}'
			| '\u{2800}'
			| '\u{3164}'
			| '\u{ffa0}'
			| '\u{fffc}'
			| '\u{13441}'
			| '\u{13442}'
			| '\u{1d159}'
	)
}

/// Whether `c` breaks a line or changes how the text around it is read.
pub(super) fn unsafe_display_char(c: char) -> bool {
	c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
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
	// A later request must not let the App recognise this person again.
	VerificationRequestRow::update()
		.filter(|r| r.app_id.eq(aid) & r.participant_id.eq(Some(account)))
		.set(|r| r.subject, None::<String>)
		.run(cx.tx())
		.await
		.map_err(db)?;
	Ok(true)
}

/// Whether a verification request may return to this address: one the App
/// registered, that the phone can open, and whose own query can't be mistaken
/// for what Verily adds.
pub(crate) async fn return_registered(
	connection: &impl Read,
	app: Id<VerilyAppRow>,
	uri: &str,
) -> Result<bool, leptoskit_db::DbError> {
	if !returnable(uri) {
		return Ok(false);
	}
	VerilyAppRedirectUriRow::query()
		.filter(|r| r.app_id.eq(app) & r.uri.eq(uri.to_owned()))
		.exists(connection)
		.await
}

fn returnable(uri: &str) -> bool {
	safe_callback(uri)
		&& verily_shared::return_address::phones_open(uri)
		&& url::Url::parse(uri).is_ok_and(|parsed| {
			!parsed.query_pairs().any(|(key, _)| {
				matches!(
					key.trim().to_ascii_lowercase().as_str(),
					"status" | "request_id"
				)
			})
		})
}

async fn app_dto(
	connection: &impl Read,
	master: &WebhookMaster,
	row: VerilyAppRow,
) -> Result<VerilyAppDto, rpc::Error> {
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
			created_at_unix: Some(k.created_at.timestamp()),
			last_used_at_unix: k.last_used_at.map(|used| used.timestamp()),
			revoked_at_unix: k.revoked_at.map(|revoked| revoked.timestamp()),
		})
		.collect();
	let key_prefix = keys
		.iter()
		.find(|k| !k.revoked)
		.map(|k| k.prefix.clone())
		.unwrap_or_default();
	let uris = VerilyAppRedirectUriRow::query()
		.filter(|u| u.app_id.eq(row.id))
		.order_by(|u| u.created_at.asc())
		.order_by(|u| u.id.asc())
		.all(connection)
		.await
		.map_err(db)?
		.into_iter()
		.map(|u| u.uri)
		.collect();
	// What signs a call decides this. A secret that the server can't make now
	// signs none.
	let previous_until = master
		.keys(&row)
		.ok()
		.and_then(|keys| keys.previous_until(Utc::now()));
	let stopped = !held_targets(connection, "app", [row.id.to_string()])
		.await
		.map_err(db)?
		.is_empty();
	Ok(VerilyAppDto {
		id: row.id.to_string(),
		webhook_signed: row.webhook_identity().is_some(),
		signing_secret_state: Some(master.secret_state(&row)),
		signing_secret_version: Some(row.webhook_secret_version),
		previous_secret_until_unix: previous_until.map(|until| until.timestamp()),
		name: row.name,
		slug: row.slug,
		webhook_url: row.webhook_url,
		active: row.active,
		stopped,
		key_prefix,
		keys,
		redirect_uris: uris,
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

pub(super) fn random_token(bytes_len: usize) -> String {
	let mut buf = vec![0u8; bytes_len];
	rand::thread_rng().fill_bytes(&mut buf);
	URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(test)]
mod tests {
	use super::returnable;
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
	#[test]
	fn a_request_returns_only_where_the_answer_cannot_be_confused() {
		for uri in [
			"https://example.test/done?order=7",
			"com.example.app://verified",
			"com.example.app:/return",
		] {
			assert!(returnable(uri), "{uri}");
		}
		for uri in [
			"https://verily.fun/done",
			"https://localhost/done",
			"https://10.0.0.1/done",
			"https://example.test:8443/done",
			"https://example.test./done",
			"https://exämple.test/done",
			"https://example.test/done?status=verified",
			"https://example.test/done?x=1&Request_ID=7",
			"com.example.app://verified?status=declined",
			"hiker://verified",
			"com.apple.hiker://verified",
			"com.example.app://verified:8080",
			"com.example.app:verified",
		] {
			assert!(!returnable(uri), "{uri}");
		}
	}
}
