//! The creator's name, payouts, the payout wallet, signing out, and closing the
//! account.

use chrono::Utc;
use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::Auth;
use leptoskit_auth::EmailAddress;
use leptoskit_auth::Identity as SignInIdentity;
use leptoskit_auth::Passkey;
use leptoskit_auth::Password;
use leptoskit_auth::ProviderToken;
use leptoskit_auth::RecoveryCode;
use leptoskit_auth::RequestInfo;
use leptoskit_auth::TotpSecret;
use leptoskit_auth::Wallet;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Read;
use leptoskit_db::Tx;
use leptoskit_rpc as rpc;
use unicode_normalization::UnicodeNormalization;
use unicode_properties::GeneralCategory;
use unicode_properties::UnicodeGeneralCategory;
use verily_api::CreatorName;
use verily_api::PayoutRow;
use verily_api::PayoutStatus;
use verily_api::WalletChallenge;
use verily_api::WalletLink;
use verily_rewards::ops::into_rpc;
use verily_rewards::schema::ActionRow;
use verily_rewards::schema::PayoutWalletRow;
use verily_rewards::schema::RewardPoolRow;
use verily_rewards::schema::WalletLinkChallengeRow;
use verily_shared::ActionDefinitionStatus;
use verily_shared::RewardPayoutStatus;
use verily_shared::RewardPoolStatus;

use super::CLOSE_ACCOUNT_ANYWAY;
use super::CLOSE_ACCOUNT_CONFIRMATION;
use super::amount_label;
use super::apps;
use super::backend;
use super::catalogue::display_name;
use super::db;
use super::me;
use super::name;
use super::require_active;
use super::signed_in;
use crate::schema::Account;
use crate::schema::AccountClosureRow;
use crate::schema::NewAccountClosureRow;
use crate::schema::PLACEHOLDER_NAME;

/// What a closed account and its actions show instead of the person's name.
const CLOSED_ACCOUNT_NAME: &str = "Closed account";

/// The name other people see on the signed-in person's actions.
pub async fn get_creator_name(cx: &rpc::QueryCx) -> rpc::Result<CreatorName> {
	let name = display_name(cx.db(), me(cx.context())?).await?;
	Ok(CreatorName {
		placeholder: name == PLACEHOLDER_NAME,
		name,
	})
}

/// Changes the name other people see on the signed-in person's actions, those
/// they already posted included. No action's revision moves, because its terms
/// stay the same.
pub async fn set_creator_name(cx: &rpc::MutationCx, name: String) -> rpc::Result<CreatorName> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	let name = check_creator_name(&name).map_err(rpc::Error::invalid)?;
	// Actions before the profile, as in `close_account`, so neither waits for
	// what the other holds.
	name_actions(cx.tx(), account, &name).await?;
	let changed = Account::update()
		.filter(|row| row.id.eq(account))
		.set(|row| row.display_name, name.clone())
		.run(cx.tx())
		.await
		.map_err(db)?;
	if changed != 1 {
		return Err(rpc::Error::not_found("notFound"));
	}
	Ok(CreatorName {
		name,
		placeholder: false,
	})
}

/// Puts `name` on everything `creator` posted. A private action carries its
/// App's name.
async fn name_actions(tx: &Tx, creator: Id<AuthAccount>, name: &str) -> rpc::Result<()> {
	let private = super::name(&ActionDefinitionStatus::Private);
	ActionRow::update()
		.filter(|row| row.creator_id.eq(creator.uuid()) & row.status.ne(private))
		.set(|row| row.creator_display_name, name.to_owned())
		.run(tx)
		.await
		.map_err(db)?;
	Ok(())
}

/// `name` as other people will see it, or the code for why nobody can have it.
pub(crate) fn check_creator_name(name: &str) -> Result<String, &'static str> {
	let name = apps::check_name(name)?;
	if reads_as_verily(&name) {
		return Err("nameReserved");
	}
	Ok(name)
}

/// Whether `name` says "Verily" at the start of one of its words. The case, the
/// accents and the style of the letters don't matter, and neither does what
/// stands between them, seen or not, so "V.E.R.I.L.Y support" and "Ｖｅｒíｌｙ"
/// count, and "Beverily" doesn't. A space only joins two letters that stand
/// alone on either side of it: "V e r i l y-support" counts, and "Veri Lynn"
/// doesn't.
fn reads_as_verily(name: &str) -> bool {
	// NFKD leaves white on black letters and those of flags as they are, so they
	// get a style that it knows. Like "⒱", each letter of a flag stands apart.
	let name = restyled(&restyled(name, '🅐', 'Ⓐ'), '🅰', 'Ⓐ');
	let flags_as_letters = restyled(&name, '🇦', '🄐');
	let sign = |c: char| !c.is_alphanumeric() && !c.is_whitespace() && !is_accent(c);
	// "⒱" is "(v)" in NFKD and can be the word's "V". "™" is "TM" and only stands
	// between its letters.
	let no_letter = |c: char| sign(c) && plain(&c.to_string()).trim_matches(['(', ')']).len() != 1;
	// "⒳" and "🇬🇧" can stand between them, too.
	says_verily(&name.replace(sign, "-"))
		|| says_verily(&name.replace(no_letter, "-"))
		|| says_verily(&flags_as_letters.replace(no_letter, "-"))
}

/// `name` with the alphabet that begins at `from` replaced by the one at `to`.
fn restyled(name: &str, from: char, to: char) -> String {
	let restyle = |c| {
		let mut letters = (from..).zip(to..).take(26);
		letters.find(|(old, _)| *old == c).map_or(c, |(_, new)| new)
	};
	name.chars().map(restyle).collect()
}

fn says_verily(name: &str) -> bool {
	// Rust takes some characters that show nothing for letters.
	let between = |c: char| !c.is_alphanumeric() || apps::shows_nothing(c);
	// Any other white space can be too thin to tell two words apart. `plain`
	// makes ordinary spaces of it, so the name is split before that.
	let words: Vec<_> = name.split([' ', '\u{a0}', '\u{3000}']).map(plain).collect();
	let words: Vec<Vec<_>> = words
		.iter()
		.map(|word| {
			word.split(between)
				.filter(|part| !part.is_empty())
				.collect()
		})
		.collect();
	let alone = |part: Option<&&str>| part.is_none_or(|part| part.chars().count() < 2);
	words
		.chunk_by(|left, right| alone(left.last()) && alone(right.first()))
		.any(|joined| {
			let parts = joined.concat();
			(0..parts.len()).any(|start| parts[start..].concat().starts_with("verily"))
		})
}

/// `word` in ordinary small letters, without their accents.
fn plain(word: &str) -> String {
	word.nfkd()
		// Left in, an accent would part the letters around it: "Béverily".
		.filter(|c| !is_accent(*c))
		.collect::<String>()
		// Only now, because "𝐕" has no small letter before it's a "V".
		.to_lowercase()
}

fn is_accent(c: char) -> bool {
	c.general_category() == GeneralCategory::NonspacingMark
}

/// The signed-in person's payouts, newest first. A payout is only ever
/// shown released when `verily_rewards` read the release from chain state.
pub async fn list_my_payouts(cx: &rpc::QueryCx) -> rpc::Result<Vec<PayoutRow>> {
	let account = me(cx.context())?;
	let payouts = verily_rewards::store::list_payouts(cx.db(), account.uuid())
		.await
		.map_err(into_rpc)?;
	Ok(payouts
		.into_iter()
		.map(|payout| PayoutRow {
			link_wallet_by: (payout.status == RewardPayoutStatus::AwaitingWallet)
				.then(|| payout.payable_until.to_rfc3339()),
			attempt_id: Some(payout.attempt_id.to_string()),
			id: payout.id.to_string(),
			action_title: payout.action_title,
			amount_label: amount_label(payout.amount, payout.decimals, &payout.token_symbol),
			status: payout_status(payout.status),
		})
		.collect())
}

/// The text the payout wallet signs. The record is that text, not an address
/// field and not a key. Signing does not fund an escrow or move tokens.
pub async fn create_wallet_link_challenge(
	cx: &rpc::MutationCx,
	wallet_address: String,
) -> rpc::Result<WalletChallenge> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	let challenge =
		verily_rewards::store::create_wallet_challenge(cx.tx(), account.uuid(), &wallet_address)
			.await
			.map_err(into_rpc)?;
	Ok(WalletChallenge {
		message: challenge.message,
	})
}

/// Stores the payout wallet when the signature matches the stored challenge.
/// A successful link does not release a payout.
pub async fn link_payout_wallet(
	cx: &rpc::MutationCx,
	wallet_address: String,
	signature: String,
) -> rpc::Result<WalletLink> {
	let account = me(cx.context())?;
	require_active(cx.tx(), account).await?;
	verily_rewards::store::link_payout_wallet(cx.tx(), account.uuid(), &wallet_address, &signature)
		.await
		.map_err(into_rpc)?;
	Ok(WalletLink { linked: true })
}

/// Whether the signed-in person linked a payout wallet. No address.
pub async fn wallet_status(cx: &rpc::QueryCx) -> rpc::Result<WalletLink> {
	let account = me(cx.context())?;
	let linked = PayoutWalletRow::query()
		.filter(|row| row.account_id.eq(account.uuid()))
		.exists(cx.db())
		.await
		.map_err(db)?;
	Ok(WalletLink { linked })
}

/// Ends the session this request came with.
pub async fn sign_out(cx: &rpc::MutationCx) -> rpc::Result<()> {
	let me = signed_in(cx.context())?.clone();
	let auth = auth(cx)?;
	// Sessions live in their own tables, written by `leptoskit_auth`; it ends
	// this one once nothing else in the call can roll back.
	cx.after_commit(async move {
		if let Err(error) = auth.revoke(&me, me.session, &RequestInfo::default()).await {
			tracing::warn!(%error, "a session did not end at sign-out");
		}
	});
	Ok(())
}

/// Closes the signed-in account once the person typed the phrase the screen
/// asked for.
///
/// The payout wallet goes, live actions pause so nobody starts work nobody
/// will answer, and the name goes from the profile and from every action that
/// shows it, because it can be the person's real one. Attempts, proof, and payouts
/// stay for audit. Then sign-in methods are removed and every session ends.
/// Asking again finishes any of that a failure left undone.
///
/// An account whose reward is in escrow, or may be, stays open until the person
/// types [`CLOSE_ACCOUNT_ANYWAY`]: see [`check_escrows`]. That gives up the
/// creator's money and nobody else's, because payouts people earned are still
/// released without the creator.
pub async fn close_account(cx: &rpc::MutationCx, confirmation: String) -> rpc::Result<()> {
	let anyway = match confirmation.trim() {
		CLOSE_ACCOUNT_CONFIRMATION => false,
		CLOSE_ACCOUNT_ANYWAY => true,
		_ => return Err(rpc::Error::invalid("confirmationMismatch")),
	};
	let account = me(cx.context())?;
	let auth = auth(cx)?;
	let system = backend(cx.context())?
		.db
		.clone()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))?;

	let closed = AccountClosureRow::query()
		.filter(|row| row.account_id.eq(account))
		.exists(cx.tx())
		.await
		.map_err(db)?;
	if !closed {
		if !anyway {
			check_escrows(cx.tx(), account).await?;
		}
		PayoutWalletRow::query()
			.filter(|row| row.account_id.eq(account.uuid()))
			.delete(cx.tx())
			.await
			.map_err(db)?;
		WalletLinkChallengeRow::query()
			.filter(|row| row.account_id.eq(account.uuid()))
			.delete(cx.tx())
			.await
			.map_err(db)?;
		name_actions(cx.tx(), account, CLOSED_ACCOUNT_NAME).await?;
		let now = Utc::now();
		let active = name(&ActionDefinitionStatus::Active);
		let live = ActionRow::query()
			.filter(|row| row.creator_id.eq(account.uuid()) & row.status.eq(active))
			.all(cx.tx())
			.await
			.map_err(db)?;
		for mut action in live {
			action.status = name(&ActionDefinitionStatus::Paused);
			action.updated_at = now;
			action.save(cx.tx()).await.map_err(db)?;
		}
		if let Some(mut profile) = Account::query()
			.filter(|row| row.id.eq(account))
			.first(cx.tx())
			.await
			.map_err(db)?
		{
			CLOSED_ACCOUNT_NAME.clone_into(&mut profile.display_name);
			profile.save(cx.tx()).await.map_err(db)?;
		}
		NewAccountClosureRow {
			account_id: account,
		}
		.insert(cx.tx())
		.await
		.map_err(db)?;
	}

	cx.after_commit(async move {
		if let Err(error) = purge_sign_in(&system, account).await {
			tracing::warn!(%error, "sign-in methods were not removed at account closure");
		}
		if let Err(error) = auth.disable(account, &RequestInfo::default()).await {
			tracing::warn!(%error, "an account was not disabled at closure");
		}
	});
	Ok(())
}

/// Refuses while a reward `creator` funded is in escrow, or may be.
///
/// The server gives the transaction that returns the money only to a creator
/// who can sign in, so they hear about it first. It is a warning and not a
/// lock: someone who lost the wallet they paid with never gets the money back,
/// and can still leave. The stored statuses decide, in the transaction that
/// closes the account:
///
/// - Nothing a `draft` was given can open an escrow any more, and `closed` is
///   only ever stored once the chain no longer has the escrow.
/// - `funded` and `ended` have an escrow until then. One that paid everybody
///   still holds its creator's SOL deposit, and can be closed at once. A status
///   this server can't read counts as one of these.
/// - `awaitingFunding` means that the creator got the transaction, and no row
///   says whether they sent it, so the message differs.
async fn check_escrows(connection: &impl Read, creator: Id<AuthAccount>) -> rpc::Result<()> {
	let no_escrow = [RewardPoolStatus::Draft, RewardPoolStatus::Closed].map(|status| name(&status));
	let unsure = name(&RewardPoolStatus::AwaitingFunding);
	let pools = RewardPoolRow::query()
		.filter(|row| row.creator_id.eq(creator.uuid()))
		.all(connection)
		.await
		.map_err(db)?;
	let mut may_be_paid = false;
	for pool in pools {
		if pool.status == unsure {
			may_be_paid = true;
		} else if !no_escrow.contains(&pool.status) {
			return Err(rpc::Error::conflict("rewardInEscrow"));
		}
	}
	if may_be_paid {
		return Err(rpc::Error::conflict("rewardMayBeInEscrow"));
	}
	Ok(())
}

/// Removes every way `account` signs in. The account row stays, disabled,
/// so the history that names it stays too.
async fn purge_sign_in(db: &Db, account: Id<AuthAccount>) -> Result<(), leptoskit_db::DbError> {
	let system = db.system("close an account: remove its sign-in methods");
	let tx = system.begin().await?;
	EmailAddress::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	SignInIdentity::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	Passkey::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	Password::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	TotpSecret::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	RecoveryCode::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	ProviderToken::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	Wallet::query()
		.filter(|row| row.account_id.eq(account))
		.delete(&tx)
		.await?;
	tx.commit().await
}

fn auth(cx: &rpc::MutationCx) -> Result<Auth, rpc::Error> {
	backend(cx.context())?
		.auth
		.clone()
		.ok_or_else(|| rpc::Error::retry("backendUnavailable"))
}

/// What the Me screen says about a payout. Reserved and releasing are both
/// "on its way": neither is a release.
const fn payout_status(status: RewardPayoutStatus) -> PayoutStatus {
	match status {
		RewardPayoutStatus::Reserved | RewardPayoutStatus::Releasing => PayoutStatus::OnItsWay,
		RewardPayoutStatus::AwaitingWallet => PayoutStatus::AwaitingWallet,
		RewardPayoutStatus::HeldForReview => PayoutStatus::HeldForReview,
		RewardPayoutStatus::Released => PayoutStatus::Released,
		RewardPayoutStatus::Failed => PayoutStatus::Failed,
		RewardPayoutStatus::Expired => PayoutStatus::Expired,
	}
}
