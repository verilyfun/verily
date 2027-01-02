//! The email that reminds somebody to link a wallet before a reward they earned
//! can't be paid any more.
//!
//! It goes out in the last four days of a reward, and again two days later if they
//! still have no wallet. It's about every reward of theirs that waits for one. It
//! says when the first of them ends and nothing else about them, because others may
//! read it.

use chrono::Duration;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::Mail;
use leptoskit_db::Column;
use leptoskit_db::Db;
use leptoskit_db::DbError;
use leptoskit_db::DecodeError;
use leptoskit_db::Dialect;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Statement;
use leptoskit_db::Timestamp;
use leptoskit_db::Value;
use leptoskit_rpc as rpc;

use crate::schema::Account;
use crate::serve::Backend;
use crate::serve::BackendHandle;
use crate::serve::emails;
use crate::serve::moderation::DECIDED_AGAINST;

/// How long somebody who earned a reward has to link a wallet by themselves.
const UNPROMPTED: Duration = Duration::hours(24);
/// How long before a reward ends the first reminder goes out.
const AHEAD: Duration = Duration::days(4);
/// How long after one reminder the next one goes out.
const AGAIN: Duration = Duration::days(2);

/// Somebody who is due a reminder.
struct Due {
	account: Id<AuthAccount>,
	/// When the first of their rewards ends.
	ends: Timestamp,
	/// When their account last changed, as it does when they turn the emails on.
	changed: Timestamp,
}

/// Who is due a reminder at `now`. With an `account`, whether that one is.
async fn due(
	db: &Db,
	account: Option<Id<AuthAccount>>,
	now: Timestamp,
) -> Result<Vec<Due>, DbError> {
	let sqlite = matches!(db.dialect(), Dialect::Sqlite);
	let bind = if sqlite { "?" } else { "$" };
	// A case names its target in text, and SQLite keeps an id in bytes.
	let about = |id: &str| {
		if sqlite {
			format!("REPLACE(staff.target_id, '-', '') = LOWER(HEX({id}))")
		} else {
			format!("staff.target_id = CAST({id} AS text)")
		}
	};
	let (winner, attempt) = (about("p.account_id"), about("p.attempt_id"));
	let against = DECIDED_AGAINST.join("', '");
	let mut args = vec![
		Value::Timestamp(now),
		Value::Timestamp(now + AHEAD),
		Value::Timestamp(now - AGAIN),
		Value::Timestamp(now - UNPROMPTED),
	];
	let mut only = String::new();
	if let Some(account) = account {
		only = format!("AND p.account_id = {bind}5");
		args.push(Value::Uuid(account.uuid()));
	}
	// A creator who ends a reward early brings its refund date forward, and the
	// payout keeps the old one. One that was earned just now brings no reminder, but
	// it can be the first to end. One that `StaffDecisions` keeps needs no wallet.
	let rows = db
		.fetch(Statement {
			sql: format!(
				"SELECT p.account_id, MIN(p.payable_until), MIN(pool.refund_after),
			 MAX(a.updated_at)
			 FROM reward_payouts p
			 JOIN reward_pools pool ON pool.id = p.pool_id
			 JOIN accounts a ON a.id = p.account_id
			 WHERE a.emails_about_results
			   AND p.status = 'awaitingWallet' AND p.recipient_wallet IS NULL
			   AND pool.status IN ('funded', 'ended')
			   AND p.payable_until > {bind}1 AND pool.refund_after > {bind}1
			   AND (p.payable_until <= {bind}2 OR pool.refund_after <= {bind}2)
			   AND (a.wallet_reminded_at IS NULL OR a.wallet_reminded_at <= {bind}3)
			   AND NOT EXISTS (SELECT 1 FROM payout_wallets w WHERE w.account_id = p.account_id)
			   AND NOT EXISTS (
			     SELECT 1 FROM moderation_cases staff
			     WHERE staff.status IN ('{against}')
			       AND ((staff.target_kind = 'account' AND {winner})
			         OR (staff.target_kind = 'attempt' AND {attempt})))
			   {only}
			 GROUP BY p.account_id HAVING MIN(p.created_at) <= {bind}4"
			),
			args,
		})
		.await?;
	rows.into_iter()
		.map(|row| {
			let [account, payable_until, refund_after, changed] = <[Value; 4]>::try_from(row)
				.map_err(|_| DecodeError::custom("expected an account and three dates"))?;
			let ends = Timestamp::from_value(payable_until)?;
			Ok(Due {
				account: Id::from_value(account)?,
				ends: ends.min(Timestamp::from_value(refund_after)?),
				changed: Timestamp::from_value(changed)?,
			})
		})
		.collect()
}

/// Queues the reminders that are due.
#[rpc::cron("*/5 * * * *")]
#[rpc::job]
pub(crate) async fn start_wallet_reminders(cx: &rpc::JobCx) -> rpc::Result<()> {
	queue_wallet_reminders(cx.db(), leptoskit_db::now()).await
}

/// Queues the reminders that are due at `now`, for each person once.
///
/// # Errors
///
/// When the database fails.
pub async fn queue_wallet_reminders(db: &Db, now: Timestamp) -> rpc::Result<()> {
	let db = &db.system("queue reminders to link a wallet");
	for one in due(db, None, now).await? {
		// Somebody who can't be emailed stays due, and so does one whose job gave up.
		// With the days that are left in the key, each gets one job a day. A job that
		// ran while they had the emails turned off doesn't use up that day.
		let (account_id, days) = (one.account, (one.ends - now).num_days());
		rpc::server::jobs::enqueue(
			db,
			RemindToLinkWallet {
				account_id,
				at: now,
			},
		)
		.key(format!(
			"wallet-reminder:{account_id}:{}:{days}:{}",
			one.ends.to_rfc3339(),
			one.changed.to_rfc3339()
		))
		.await?;
	}
	Ok(())
}

/// Reminds somebody to link a wallet. The tries go on for a few hours, so the next
/// day's job can come meanwhile, and waits for this one.
#[rpc::job(retries = 11, backoff = exponential(30s, 60m), serialize_by = account_id)]
pub(crate) async fn remind_to_link_wallet(
	cx: &rpc::JobCx,
	account_id: Id<AuthAccount>,
	at: Timestamp,
) -> rpc::Result<()> {
	let backend = cx
		.state::<BackendHandle>()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;
	// By the clock of the server that queued this, if the one here is behind. Else
	// the reminder isn't due yet, and the next job comes a day later.
	let now = leptoskit_db::now().max(at);
	tell_winner(cx.db(), &backend.0, account_id, now).await
}

/// What the job does at `now`.
///
/// # Errors
///
/// When the database or the mailer fails, so that the job tries again.
pub async fn tell_winner(
	db: &Db,
	backend: &Backend,
	account: Id<AuthAccount>,
	now: Timestamp,
) -> rpc::Result<()> {
	let db = &db.system("remind somebody to link a wallet");
	// They may have linked one since this was queued, or turned these emails off.
	let Some(Due { ends, .. }) = due(db, Some(account), now).await?.pop() else {
		return Ok(());
	};
	let wanted = |profile: &Account| profile.emails_about_results;
	let sent = emails::send(db, backend, account, now, wanted, |to, origin| {
		email(to, ends, origin)
	})
	.await?;
	if sent {
		Account::update()
			.filter(|row| row.id.eq(account))
			.set(|row| row.wallet_reminded_at, Some(now))
			.run(db)
			.await?;
	}
	Ok(())
}

fn email(to: String, ends: Timestamp, origin: &str) -> Mail {
	let ends = ends.format("%-d %B %Y, %H:%M UTC");
	let text = format!(
		"You earned a reward with Verily, and it's waiting for a wallet.\n\n\
		 Link one before {ends}. After that, the reward can't be paid any more.\n\n\
		 To link one, open {origin}/me in a browser that has a Solana wallet. Or open Verily \
		 on an Android phone with a Solana wallet app, and go to Me.\n\n\
		 Verily never asks for your wallet's secret words.\n\n\
		 You can turn these emails off here: {origin}/me\n"
	);
	Mail::plain(to, "Link a wallet to get your reward", text)
}
