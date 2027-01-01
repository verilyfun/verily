//! The email that tells somebody that there's a result for proof they sent.
//!
//! Most results come while they still look at the app, and send none. A later one
//! notes on their account that an email is due, for ten minutes later, or for a day
//! after the one before. It's then about every result that came until then. It
//! says nothing about any of them, because others may read it.

use chrono::Duration;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::Mail;
use leptoskit_db::Column;
use leptoskit_db::Connection;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::Id;
use leptoskit_db::Statement;
use leptoskit_db::Timestamp;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;

use crate::schema::Account;
use crate::serve::Backend;
use crate::serve::BackendHandle;
use crate::serve::TIME_TO_APPEAL;
use crate::serve::emails;
use crate::serve::emails::APART;
use crate::serve::emails::GATHER;

/// Whoever sent proof still has the page open for this long, so a result that
/// comes sooner sends no email.
pub(crate) const STILL_LOOKING: Duration = Duration::minutes(10);
/// The job of an email that was due longer ago than this has given up.
const GIVEN_UP: Duration = Duration::hours(24);

/// Notes that somebody gets an email about a result, unless one is due already,
/// which will be about this one too. It's stored with the result or not at all.
///
/// The condition is part of the update, so of two results at once only one notes an
/// email, whatever the isolation of their transactions.
pub(crate) async fn due(
	connection: &impl Connection,
	account: Id<AuthAccount>,
) -> Result<(), DbError> {
	let now = leptoskit_db::now();
	let soon = now + GATHER;
	// Raw SQL, because whoever decides can't change somebody else's account.
	let noted = connection
		.fetch(Statement::new(
			"UPDATE accounts SET results_email_at = $1
			 WHERE id = $2 AND (results_email_at IS NULL OR results_email_at < $3)
			 RETURNING results_emailed_at",
			vec![
				Value::Timestamp(soon),
				Value::Uuid(account.uuid()),
				Value::Timestamp(now - GIVEN_UP),
			],
		))
		.await?;
	let Some([last]) = noted.first().map(Vec::as_slice) else {
		return Ok(());
	};
	// The row is locked by now, so nothing else changes it before this commits.
	let last = Option::<Timestamp>::from_value(last.clone())?;
	if let Some(next) = last.map(|last| last + APART).filter(|next| *next > soon) {
		connection
			.execute(Statement::new(
				"UPDATE accounts SET results_email_at = $1 WHERE id = $2",
				vec![Value::Timestamp(next), Value::Uuid(account.uuid())],
			))
			.await?;
	}
	Ok(())
}

/// Queues the emails whose time has come, once each.
#[rpc::cron("* * * * *")]
#[rpc::job]
pub(crate) async fn queue_result_emails(cx: &rpc::JobCx) -> rpc::Result<()> {
	let now = leptoskit_db::now();
	// Newest first, because one whose job gave up stays due for the rest of its
	// day and must not hide the others.
	let accounts = Account::query()
		.filter(|row| row.results_email_at.lte(now) & row.results_email_at.gte(now - GIVEN_UP))
		.order_by(|row| row.results_email_at.desc())
		.limit(500)
		.all(&cx.db().system("queue emails about results"))
		.await?;
	for account in accounts {
		let Some(at) = account.results_email_at else {
			continue;
		};
		// The key makes this a no-op for an email that has its job.
		cx.enqueue(EmailAboutResults {
			account_id: account.id,
		})
		.key(format!("result-email:{}:{}", account.id, at.to_rfc3339()))
		.await?;
	}
	Ok(())
}

/// Emails somebody that there's a result. The tries go on for a few hours.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m))]
pub(crate) async fn email_about_results(
	cx: &rpc::JobCx,
	account_id: Id<AuthAccount>,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	tell_participant(cx.db(), &backend.0, account_id, leptoskit_db::now()).await
}

/// What the job does at `now`.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub async fn tell_participant(
	db: &Db,
	backend: &Backend,
	account: Id<AuthAccount>,
	now: Timestamp,
) -> rpc::Result<()> {
	let db = &db.system("email somebody about a result");
	let profile = Account::query()
		.filter(|row| row.id.eq(account) & row.results_email_at.lte(now))
		.first(db)
		.await?;
	let Some(at) = profile.and_then(|profile| profile.results_email_at) else {
		return Ok(());
	};
	let wanted = |profile: &Account| profile.emails_about_results;
	let sent = emails::send(db, backend, account, now, wanted, email).await?;
	// Without an email, the next result has no day to wait.
	let mut done = Account::update()
		.filter(|row| row.id.eq(account) & row.results_email_at.eq(at))
		.set(|row| row.results_email_at, None);
	if sent {
		done = done.set(|row| row.results_emailed_at, Some(now));
	}
	done.run(db).await?;
	Ok(())
}

fn email(to: String, origin: &str) -> Mail {
	let days = TIME_TO_APPEAL.num_days();
	let text = format!(
		"Verily or the action's creator has decided about proof you sent.\n\n\
		 See what it says: {origin}/me\n\n\
		 If it wasn't accepted, you may be able to appeal, for {days} days after the decision. \
		 If you earned a reward and haven't linked a wallet yet, link one to get it. You need \
		 Verily on an Android phone for that.\n\n\
		 Verily sends this at most once a day. You can turn it off on that page.\n"
	);
	Mail::plain(to, "There's a result for proof you sent", text)
}
