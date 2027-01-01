//! The email that tells a creator that appeals wait for their answer.
//!
//! Each appeal has one job. Whichever comes first sends an email about all that
//! wait, and the others find that it did. The email says how many there are and
//! nothing about them, because anybody can write an appeal.

use std::time::Duration as StdDuration;

use chrono::Duration;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::Mail;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_rpc as rpc;
use verily_rewards::schema::ActionRow;

use crate::schema::Account;
use crate::schema::AccountClosureRow;
use crate::schema::Appeal;
use crate::schema::Attempt;
use crate::serve::Backend;
use crate::serve::BackendHandle;
use crate::serve::appeal_emails::address;
use crate::serve::appeal_emails::sender;
use crate::serve::moderation::count_for_creator;

/// How long an appeal waits for others, so that several become one email.
pub(crate) const GATHER: StdDuration = StdDuration::from_mins(10);
/// A creator gets at most one of these emails in this time.
const APART: Duration = Duration::hours(24);

/// Emails the creator whom an appeal waits for. The tries go on for a few hours.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m))]
pub(crate) async fn email_about_appeal(cx: &rpc::JobCx, appeal_id: Id<Appeal>) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	tell_creator(cx, &backend.0, appeal_id, leptoskit_db::now()).await
}

/// What the job does at `now`.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub async fn tell_creator(
	cx: &rpc::JobCx,
	backend: &Backend,
	appeal_id: Id<Appeal>,
	now: Timestamp,
) -> rpc::Result<()> {
	let Some((mailer, origin)) = sender(backend) else {
		return Ok(());
	};
	let db = &cx.db().system("email a creator about appeals");
	let Some(appeal) = Appeal::query()
		.filter(|row| row.id.eq(appeal_id) & row.status.eq("open"))
		.first(db)
		.await?
	else {
		return Ok(());
	};
	let attempt = Attempt::get(db, appeal.attempt_id).await?;
	let action = ActionRow::get(db, attempt.action_id).await?;
	let creator = Id::<AuthAccount>::from_uuid(action.creator_id);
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
	let Some(profile) = Account::query()
		.filter(|row| row.id.eq(creator) & row.emails_about_appeals.eq(true))
		.first(db)
		.await?
		.filter(|_| !closed && !disabled)
	else {
		return Ok(());
	};
	let Some(to) = address(db, creator).await? else {
		return Ok(());
	};

	let last = profile.appeals_emailed_at;
	if let Some(last) = last {
		if last > appeal.created_at {
			// That email counted this one.
			return Ok(());
		}
		if last + APART > now {
			cx.enqueue(EmailAboutAppeal { appeal_id })
				.at(last + APART)
				.await?;
			return Ok(());
		}
	}
	let waiting = count_for_creator(db, backend, creator).await?;
	if waiting == 0 {
		// Only Verily's reviewers can accept what is left.
		return Ok(());
	}

	// Claimed before it's sent, so a crash in between loses this one email. The
	// other way round it would send two.
	let claimed = Account::update()
		.filter(|row| {
			row.id.eq(creator)
				& match last {
					Some(last) => row.appeals_emailed_at.eq(last),
					None => row.appeals_emailed_at.is_null(),
				}
		})
		.set(|row| row.appeals_emailed_at, Some(now))
		.run(db)
		.await?;
	if claimed == 0 {
		return Ok(());
	}
	if let Err(error) = mailer.send(email(to, waiting, origin)).await {
		Account::update()
			.filter(|row| row.id.eq(creator) & row.appeals_emailed_at.eq(now))
			.set(|row| row.appeals_emailed_at, last)
			.run(db)
			.await?;
		// Our mailers say why in this, and never what they sent or to whom.
		tracing::warn!(%error, "an email about appeals wasn't sent");
		return Err(rpc::Error::retry("emailNotSent"));
	}
	Ok(())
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
