//! Whether somebody gets an email when appeals wait for their answer. The job in
//! [`crate::jobs::appeal_mail`] sends it.

use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::EmailAddress;
use leptoskit_auth::Mailer;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_rpc as rpc;
use verily_api::AppealEmails;

use super::Backend;
use super::backend;
use super::db;
use super::me;
use super::require_active;
use crate::schema::Account;

/// What sends these emails, and the origin that their link starts with. A server
/// without either sends none.
pub(crate) fn sender(backend: &Backend) -> Option<(&dyn Mailer, &str)> {
	let origin = backend.auth.as_ref()?.origin()?;
	Some((backend.mailer.as_deref()?, origin))
}

/// The address that somebody's emails go to, which is the one sign-in uses.
pub(crate) async fn address(
	connection: &impl Read,
	account: Id<AuthAccount>,
) -> Result<Option<String>, DbError> {
	let primary = EmailAddress::query()
		.filter(|row| {
			row.account_id.eq(account) & row.is_primary.eq(true) & row.verified_at.is_not_null()
		})
		.first(connection)
		.await?;
	Ok(primary.map(|row| row.address.to_string()))
}

/// Whether the signed-in person gets these emails.
pub async fn get_appeal_emails(cx: &rpc::QueryCx) -> rpc::Result<AppealEmails> {
	let account = me(cx.context())?;
	require_active(cx.db(), account).await?;
	setting(cx.db(), backend(cx.context())?, account).await
}

/// Turns these emails on or off for the signed-in person.
pub async fn set_appeal_emails(cx: &rpc::MutationCx, on: bool) -> rpc::Result<AppealEmails> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	Account::update()
		.filter(|row| row.id.eq(account))
		.set(|row| row.emails_about_appeals, on)
		.run(cx.tx())
		.await
		.map_err(db)?;
	setting(cx.tx(), backend(cx.context())?, account).await
}

async fn setting(
	connection: &impl Read,
	backend: &Backend,
	account: Id<AuthAccount>,
) -> rpc::Result<AppealEmails> {
	if sender(backend).is_none() || address(connection, account).await.map_err(db)?.is_none() {
		return Ok(AppealEmails::Unavailable);
	}
	let profile = Account::query()
		.filter(|row| row.id.eq(account))
		.first(connection)
		.await
		.map_err(db)?;
	Ok(match profile {
		Some(profile) if profile.emails_about_appeals => AppealEmails::On,
		Some(_) => AppealEmails::Off,
		None => AppealEmails::Unavailable,
	})
}
