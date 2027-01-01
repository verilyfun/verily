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
use crate::serve::Backend;
use crate::serve::BackendHandle;
use crate::serve::emails;
use crate::serve::emails::APART;
use crate::serve::emails::GATHER;
use crate::serve::moderation::count_for_creator;
use crate::serve::name;

/// An email that goes out sooner than this may have counted without the appeal
/// that is being sent now.
const CLOSE: Duration = Duration::minutes(1);

/// Queues the email about an appeal that is being sent, unless one is queued that
/// will count it. Both are stored with the appeal or not at all, and two appeals
/// at once can't both queue one, because a mutation's transaction is serializable.
pub(crate) async fn queue_email(cx: &rpc::MutationCx, action: Id<ActionRow>) -> rpc::Result<()> {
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
	cx.enqueue(EmailAboutAppeals { creator }).at(at).await?;
	Ok(())
}

/// Emails a creator whom appeals wait for. The tries go on for a few hours.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m))]
pub(crate) async fn email_about_appeals(
	cx: &rpc::JobCx,
	creator: Id<AuthAccount>,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	tell_creator(cx.db(), &backend.0, creator, leptoskit_db::now()).await
}

/// What the job does at `now`.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub async fn tell_creator(
	db: &Db,
	backend: &Backend,
	creator: Id<AuthAccount>,
	now: Timestamp,
) -> rpc::Result<()> {
	let db = &db.system("email a creator about appeals");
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
	// Without one that they can answer, the rest are for Verily's reviewers.
	let waiting = count_for_creator(db, backend, creator).await?;
	if waiting == 0 {
		return Ok(false);
	}
	emails::send(
		db,
		backend,
		creator,
		now,
		|profile| profile.emails_about_appeals,
		|to, origin| email(to, waiting, origin),
	)
	.await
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
