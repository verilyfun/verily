//! The email that tells a creator that appeals wait for their answer.
//!
//! An appeal queues it for ten minutes later, or for a day after the one before.
//! It's then about every appeal that waits, so the ones that come until then queue
//! none. It says how many there are and nothing about them, because anybody can
//! write an appeal.

use chrono::Duration;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::Mail;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_rpc as rpc;
use verily_rewards::schema::ActionRow;
use verily_shared::ActionDefinitionStatus;

use crate::schema::Account;
use crate::schema::AccountClosureRow;
use crate::schema::Appeal;
use crate::schema::Attempt;
use crate::serve::Backend;
use crate::serve::BackendHandle;
use crate::serve::appeal_emails::address;
use crate::serve::appeal_emails::sender;
use crate::serve::moderation::count_for_creator;
use crate::serve::name;

/// How long an appeal waits for others, so that several become one email.
const GATHER: Duration = Duration::minutes(10);
/// How long after one of these emails the next one goes out.
const APART: Duration = Duration::hours(24);
/// An email that goes out sooner than this may have counted without the appeal
/// that is being sent now.
const CLOSE: Duration = Duration::minutes(1);

/// Queues the email about an appeal that is being sent, unless one is queued that
/// will count it. Both are stored with the appeal or not at all, and two appeals
/// at once can't both queue one, because a mutation's transaction is serializable.
pub(crate) async fn queue_email(
	cx: &rpc::MutationCx,
	appeal: Id<Appeal>,
	action: Id<ActionRow>,
) -> rpc::Result<()> {
	let tx = &cx.tx().system("queue an email to a creator")?;
	let action = ActionRow::get(tx, action).await?;
	// What an App asked for belongs to the App's owner, but only Verily's
	// reviewers hear that somebody appealed there.
	if action.status == name(&ActionDefinitionStatus::Private) {
		return Ok(());
	}
	let creator = Id::<AuthAccount>::from_uuid(action.creator_id);
	let Some(profile) = Account::query()
		.filter(|row| row.id.eq(creator))
		.first(tx)
		.await?
	else {
		return Ok(());
	};
	let now = leptoskit_db::now();
	let at = match profile.appeals_email_at {
		Some(queued) if queued > now + CLOSE => return Ok(()),
		Some(last) => (last + APART).max(now + GATHER),
		None => now + GATHER,
	};
	Account::update()
		.filter(|row| row.id.eq(creator))
		.set(|row| row.appeals_email_at, Some(at))
		.run(tx)
		.await?;
	cx.enqueue(EmailAboutAppeal { appeal_id: appeal })
		.at(at)
		.await?;
	Ok(())
}

/// Emails the creator whom an appeal waits for. The tries go on for a few hours.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m))]
pub(crate) async fn email_about_appeal(cx: &rpc::JobCx, appeal_id: Id<Appeal>) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	tell_creator(cx.db(), &backend.0, appeal_id, leptoskit_db::now()).await
}

/// What the job does at `now`. The appeal only says who the creator is. It may be
/// answered by now while others still wait.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub async fn tell_creator(
	db: &Db,
	backend: &Backend,
	appeal_id: Id<Appeal>,
	now: Timestamp,
) -> rpc::Result<()> {
	let db = &db.system("email a creator about appeals");
	let Some(appeal) = Appeal::query()
		.filter(|row| row.id.eq(appeal_id))
		.first(db)
		.await?
	else {
		return Ok(());
	};
	let attempt = Attempt::get(db, appeal.attempt_id).await?;
	let action = ActionRow::get(db, attempt.action_id).await?;
	let creator = Id::<AuthAccount>::from_uuid(action.creator_id);
	if !send(db, backend, creator, now).await? {
		// No email went out, so the next appeal has no day to wait.
		Account::update()
			.filter(|row| row.id.eq(creator) & row.appeals_email_at.lte(now))
			.set(|row| row.appeals_email_at, None)
			.run(db)
			.await?;
	}
	Ok(())
}

/// Sends the email, or says that there's none to send.
async fn send(
	db: &Db,
	backend: &Backend,
	creator: Id<AuthAccount>,
	now: Timestamp,
) -> rpc::Result<bool> {
	let Some((mailer, origin)) = sender(backend) else {
		return Ok(false);
	};
	let closed = AccountClosureRow::query()
		.filter(|row| row.account_id.eq(creator))
		.exists(db)
		.await?;
	// An operator can disable an account without closing it. It can't sign in to
	// answer then.
	let disabled = !AuthAccount::query()
		.filter(|row| row.id.eq(creator))
		.filter(|row| row.disabled_at.is_null() | row.disabled_until.lte(now))
		.exists(db)
		.await?;
	// Without one that they can answer, the rest are for Verily's reviewers.
	let waiting = count_for_creator(db, backend, creator).await?;
	if closed || disabled || waiting == 0 {
		return Ok(false);
	}
	let Some(to) = address(db, creator).await? else {
		return Ok(false);
	};
	// Read last, and again at every try, for somebody who has just turned them off.
	let wanted = Account::query()
		.filter(|row| row.id.eq(creator) & row.emails_about_appeals.eq(true))
		.exists(db)
		.await?;
	if !wanted {
		return Ok(false);
	}
	if let Err(error) = mailer.send(email(to, waiting, origin)).await {
		// Our mailers say why in this, and never what they sent or to whom.
		tracing::warn!(%error, "an email about appeals wasn't sent");
		return Err(rpc::Error::retry("emailNotSent"));
	}
	Ok(true)
}

fn email(to: String, waiting: usize, origin: &str) -> Mail {
	let (subject, what, read) = if waiting == 1 {
		(
			"An appeal is waiting for your answer".to_owned(),
			"Someone's proof for one of your actions was rejected, and they asked you to look again.",
			"Read it and answer",
		)
	} else {
		(
			format!("{waiting} appeals are waiting for your answer"),
			"Proof for your actions was rejected, and whoever sent it asked you to look again.",
			"Read them and answer",
		)
	};
	let text = format!(
		"{what}\n\n\
		 {read}: {origin}/appeals\n\n\
		 If there's a reward, it's only paid while one is left and its refund date hasn't passed, \
		 so don't wait too long.\n\n\
		 Verily sends this at most once a day. You can turn it off on that page.\n"
	);
	Mail::plain(to, subject, text)
}
