//! The email that tells somebody that there's a result for something they did, or
//! that a check with an App ended without one.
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

/// Somebody still has the page open for this long after the last of their proof
/// arrived, or after they last asked an App. A result that comes sooner sends no
/// email.
pub(crate) const STILL_LOOKING: Duration = Duration::minutes(10);
/// An email that was due longer ago than this gets no job any more.
const LATEST: Duration = Duration::hours(24);
/// How many emails are queued at once.
const PAGE: u64 = 500;

/// Notes that somebody gets an email about a result. It's stored with the result or
/// not at all.
///
/// One that isn't due yet will be about this result too. One whose time has passed
/// may be on its way without it, or never go out, so a new one takes its place.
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
			 WHERE id = $2 AND (results_email_at IS NULL OR results_email_at <= $3)
			 RETURNING results_emailed_at",
			vec![
				Value::Timestamp(soon),
				Value::Uuid(account.uuid()),
				Value::Timestamp(now),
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
	let db = &cx.db().system("queue emails about results");
	let mut after = None;
	// Page by page, because one whose job gave up stays due for the rest of its day
	// and must not hide the others.
	loop {
		let page = Account::query()
			.filter(|row| {
				let due = row.results_email_at.lte(now) & row.results_email_at.gte(now - LATEST);
				match after {
					Some(id) => due & row.id.gt(id),
					None => due,
				}
			})
			.order_by(|row| row.id.asc())
			.limit(PAGE)
			.all(db)
			.await?;
		let Some(last) = page.last() else {
			return Ok(());
		};
		after = Some(last.id);
		for account in page {
			let Some(at) = account.results_email_at else {
				continue;
			};
			// The key makes this a no-op for an email that has its job.
			cx.enqueue(EmailAboutResults {
				account_id: account.id,
				at,
			})
			.key(format!("result-email:{}:{}", account.id, at.to_rfc3339()))
			.await?;
		}
	}
}

/// Emails somebody that there's a result. The tries go on for a few hours.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m))]
pub(crate) async fn email_about_results(
	cx: &rpc::JobCx,
	account_id: Id<AuthAccount>,
	at: Timestamp,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	tell_participant(cx.db(), &backend.0, account_id, at, leptoskit_db::now()).await
}

/// What the job does at `now` for the email that was due `at`.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub async fn tell_participant(
	db: &Db,
	backend: &Backend,
	account: Id<AuthAccount>,
	at: Timestamp,
	now: Timestamp,
) -> rpc::Result<()> {
	let db = &db.system("email somebody about a result");
	// It went out already, or a later one took its place.
	if !Account::query()
		.filter(|row| row.id.eq(account) & row.results_email_at.eq(at))
		.exists(db)
		.await?
	{
		return Ok(());
	}
	let wanted = |profile: &Account| profile.emails_about_results;
	let sent = emails::send(db, backend, account, now, wanted, email).await?;
	if sent {
		// A result that came meanwhile has an email of its own, which now waits for
		// the end of the day after this one.
		db.execute(Statement::new(
			"UPDATE accounts SET results_emailed_at = $1,
			     results_email_at = CASE WHEN results_email_at = $2 THEN NULL
			         WHEN results_email_at < $3 THEN $3 ELSE results_email_at END
			 WHERE id = $4",
			vec![
				Value::Timestamp(now),
				Value::Timestamp(at),
				Value::Timestamp(now + APART),
				Value::Uuid(account.uuid()),
			],
		))
		.await?;
	} else {
		// Without an email, the next result has no day to wait.
		Account::update()
			.filter(|row| row.id.eq(account) & row.results_email_at.eq(at))
			.set(|row| row.results_email_at, None)
			.run(db)
			.await?;
	}
	Ok(())
}

fn email(to: String, origin: &str) -> Mail {
	let days = TIME_TO_APPEAL.num_days();
	let text = format!(
		"There's a result for something you did with Verily, or a check with an App ended \
		 without one.\n\n\
		 See how it stands: {origin}/me\n\n\
		 If it wasn't accepted, you may be able to appeal, for {days} days after the decision. \
		 If you earned a reward and haven't linked a wallet yet, link one to get it: on that \
		 page in a browser that has a Solana wallet, or in Verily on an Android phone.\n\n\
		 Verily sends this at most once a day. You can turn it off on that page.\n"
	);
	Mail::plain(to, "There's news about something you did with Verily", text)
}
