//! The emails about appeals, results and rewards: who can get them, and whether
//! somebody wants them. The jobs in [`crate::jobs::appeal_mail`],
//! [`crate::jobs::result_mail`] and [`crate::jobs::wallet_mail`] send them.

use chrono::Duration;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::EmailAddress;
use leptoskit_auth::Mail;
use leptoskit_auth::Mailer;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Timestamp;
use leptoskit_rpc as rpc;
use verily_api::EmailSetting;

use super::Backend;
use super::backend;
use super::db;
use super::me;
use super::require_active;
use crate::schema::Account;
use crate::schema::AccountClosureRow;

/// How long an email waits for more to say, so that several become one.
pub(crate) const GATHER: Duration = Duration::minutes(10);
/// How long after one of these emails the next one goes out.
pub(crate) const APART: Duration = Duration::hours(24);

/// What sends these emails, and the origin that their link starts with. A server
/// without either sends none.
fn sender(backend: &Backend) -> Option<(&dyn Mailer, &str)> {
	let origin = backend.auth.as_ref()?.origin()?;
	Some((backend.mailer.as_deref()?, origin))
}

/// The address that somebody's emails go to, which is the one sign-in uses.
async fn address(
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

/// Sends somebody the `email` that is made from their address and our origin, or
/// says that they get none. `wanted` reads their setting.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub(crate) async fn send(
	db: &Db,
	backend: &Backend,
	account: Id<AuthAccount>,
	now: Timestamp,
	wanted: fn(&Account) -> bool,
	email: impl FnOnce(String, &str) -> Mail,
) -> rpc::Result<bool> {
	let Some((mailer, origin)) = sender(backend) else {
		return Ok(false);
	};
	let closed = AccountClosureRow::query()
		.filter(|row| row.account_id.eq(account))
		.exists(db)
		.await?;
	// An operator can disable an account without closing it. It can't sign in to
	// see what the email is about then.
	let disabled = !AuthAccount::query()
		.filter(|row| row.id.eq(account))
		.filter(|row| row.disabled_at.is_null() | row.disabled_until.lte(now))
		.exists(db)
		.await?;
	if closed || disabled {
		return Ok(false);
	}
	let Some(to) = address(db, account).await? else {
		return Ok(false);
	};
	// Read last, and again at every try, for somebody who has just turned them off.
	let profile = Account::query()
		.filter(|row| row.id.eq(account))
		.first(db)
		.await?;
	if !profile.as_ref().is_some_and(wanted) {
		return Ok(false);
	}
	if let Err(error) = mailer.send(email(to, origin)).await {
		// Our mailers say why in this, and never what they sent or to whom.
		tracing::warn!(%error, "an email wasn't sent");
		return Err(rpc::Error::retry("emailNotSent"));
	}
	Ok(true)
}

/// Whether the signed-in person gets emails about appeals that wait for them.
pub async fn get_appeal_emails(cx: &rpc::QueryCx) -> rpc::Result<EmailSetting> {
	let account = me(cx.context())?;
	require_active(cx.db(), account).await?;
	let backend = backend(cx.context())?;
	setting(cx.db(), backend, account, |profile| {
		profile.emails_about_appeals
	})
	.await
}

/// Turns the emails about appeals on or off for the signed-in person.
pub async fn set_appeal_emails(cx: &rpc::MutationCx, on: bool) -> rpc::Result<EmailSetting> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	Account::update()
		.filter(|row| row.id.eq(account))
		.set(|row| row.emails_about_appeals, on)
		.run(cx.tx())
		.await
		.map_err(db)?;
	let backend = backend(cx.context())?;
	setting(cx.tx(), backend, account, |profile| {
		profile.emails_about_appeals
	})
	.await
}

/// Whether the signed-in person gets emails about results that come later, and
/// about rewards that wait for a wallet.
pub async fn get_result_emails(cx: &rpc::QueryCx) -> rpc::Result<EmailSetting> {
	let account = me(cx.context())?;
	require_active(cx.db(), account).await?;
	let backend = backend(cx.context())?;
	setting(cx.db(), backend, account, |profile| {
		profile.emails_about_results
	})
	.await
}

/// Turns the emails about results and rewards on or off for the signed-in person.
pub async fn set_result_emails(cx: &rpc::MutationCx, on: bool) -> rpc::Result<EmailSetting> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	Account::update()
		.filter(|row| row.id.eq(account))
		.set(|row| row.emails_about_results, on)
		.run(cx.tx())
		.await
		.map_err(db)?;
	let backend = backend(cx.context())?;
	setting(cx.tx(), backend, account, |profile| {
		profile.emails_about_results
	})
	.await
}

async fn setting(
	connection: &impl Read,
	backend: &Backend,
	account: Id<AuthAccount>,
	wanted: fn(&Account) -> bool,
) -> rpc::Result<EmailSetting> {
	if sender(backend).is_none() || address(connection, account).await.map_err(db)?.is_none() {
		return Ok(EmailSetting::Unavailable);
	}
	let profile = Account::query()
		.filter(|row| row.id.eq(account))
		.first(connection)
		.await
		.map_err(db)?;
	Ok(match profile {
		Some(profile) if wanted(&profile) => EmailSetting::On,
		Some(_) => EmailSetting::Off,
		None => EmailSetting::Unavailable,
	})
}
