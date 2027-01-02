//! Verily account profiles, keyed by `leptoskit_auth::Account`.

use leptoskit_auth::Account as AuthAccount;
use leptoskit_auth::AuthContext as _;
use leptoskit_auth::OnSignUp;
use leptoskit_auth::Profile;
use leptoskit_auth::Result as AuthResult;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_db::Tx;
use leptoskit_db::policy;
use leptoskit_db::table;

use crate::serve::check_creator_name;

/// The name of an account whose owner never chose one. Nobody can choose it.
pub const PLACEHOLDER_NAME: &str = "Verily member";

/// Someone on Verily. Shares its primary key with `auth.accounts`, so deleting
/// the signed-in account removes this profile.
#[table(
	name = "accounts",
	public,
	live,
	index(results_email_at),
	on_account_merge = keep_survivor
)]
#[policy(select, |account, cx| cx.signed_in(|me| account.id.eq(me.account)))]
// For the server's own operations. A client only reaches those, so it has no
// other way to change its row, and `serve::set_creator_name` checks the name.
#[policy(update, |account, cx| cx.signed_in(|me| account.id.eq(me.account)))]
pub struct Account {
	#[db(on_delete = cascade)]
	pub id: Id<AuthAccount>,
	/// Display name shown on public action and attempt surfaces.
	#[db(min_len = 1, max_len = 100)]
	pub display_name: String,
	/// Whether Verily emails them about appeals that wait for their answer.
	#[db(private, live = skip, default = true)]
	pub emails_about_appeals: bool,
	/// When the last of these emails goes out, or went out.
	#[db(private, live = skip)]
	pub appeals_email_at: Option<Timestamp>,
	/// Whether Verily emails them about a result that comes later, and about a
	/// reward that waits for a wallet.
	#[db(private, live = skip, default = true)]
	pub emails_about_results: bool,
	/// When the next email about a result is due, if one is.
	#[db(private, live = skip)]
	pub results_email_at: Option<Timestamp>,
	/// When the last of these emails went out.
	#[db(private, live = skip)]
	pub results_emailed_at: Option<Timestamp>,
	/// When they were last reminded to link a wallet.
	#[db(private, live = skip)]
	pub wallet_reminded_at: Option<Timestamp>,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

impl OnSignUp for Account {
	async fn on_sign_up(tx: &Tx, account: Id<AuthAccount>, profile: &Profile) -> AuthResult<()> {
		// Whoever signs up picks the name that the provider sends, so it follows
		// the same rules as one they type here.
		let display_name = profile
			.name
			.as_deref()
			.and_then(|name| check_creator_name(name).ok())
			.unwrap_or_else(|| PLACEHOLDER_NAME.to_owned());
		NewAccount {
			id: account,
			display_name,
			emails_about_appeals: true,
			appeals_email_at: None,
			emails_about_results: true,
			results_email_at: None,
			results_emailed_at: None,
			wallet_reminded_at: None,
		}
		.insert(tx)
		.await?;
		Ok(())
	}
}

/// A closed account. Sign-in stays blocked; the verification and payout
/// history it produced stays for audit.
///
/// A merge never moves a closure onto the surviving account.
#[table(name = "account_closures", unique(account_id), on_account_merge = keep_survivor)]
pub struct AccountClosureRow {
	pub id: Id<AccountClosureRow>,
	#[db(on_delete = cascade)]
	pub account_id: Id<AuthAccount>,
	#[db(created_at)]
	pub closed_at: Timestamp,
}
