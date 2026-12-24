//! Payout and wallet RPC operations `verily_backend` serves.
//!
//! Every operation declared here is public as soon as the crate is linked, so
//! it must check its caller itself. Authoring and funding are not here: the
//! app's operations check the account and the text, then call [`crate::store`].
//!
//! The caller is the actor on the database context. Reward settings are the
//! [`RewardsHandle`] the backend installs on that context.

use leptoskit_db::Context;
use leptoskit_rpc as rpc;
use uuid::Uuid;
use verily_shared::{PayoutWalletLinkChallengeView, PayoutWalletView, RewardPayoutView};

use crate::config::Rewards;
use crate::store::{self, ReleaseReport, RewardsError};

/// Reward settings for the signed-in request.
#[derive(Clone)]
pub struct RewardsHandle(pub std::sync::Arc<Rewards>);

/// Retries the caller's own payout from chain state, reusing its stored index.
#[rpc::mutation]
pub async fn release_payout(
	cx: &rpc::MutationCx,
	payout_id: String,
) -> rpc::Result<ReleaseReportWire> {
	let owner = active_caller(cx).await?;
	let rewards = rewards(cx)?;
	let report = store::release_owned_payout(cx.tx(), &rewards, owner, parse_uuid(&payout_id)?)
		.await
		.map_err(into_rpc)?;
	Ok(ReleaseReportWire::from(report))
}

/// Records a reviewer's acceptance. The reviewer cannot be the participant.
#[rpc::mutation]
pub async fn accept_payout_review(
	cx: &rpc::MutationCx,
	payout_id: String,
) -> rpc::Result<RewardPayoutView> {
	let reviewer = active_caller(cx).await?;
	store::accept_review(cx.tx(), reviewer, parse_uuid(&payout_id)?)
		.await
		.map_err(into_rpc)
}

/// The text a wallet signs. Signing does not move funds.
#[rpc::mutation]
pub async fn create_wallet_link_challenge(
	cx: &rpc::MutationCx,
	wallet_address: String,
) -> rpc::Result<PayoutWalletLinkChallengeView> {
	let account = active_caller(cx).await?;
	store::create_wallet_challenge(cx.tx(), account, &wallet_address)
		.await
		.map_err(into_rpc)
}

/// Links a wallet after the stored challenge signature verifies.
#[rpc::mutation]
pub async fn link_payout_wallet(
	cx: &rpc::MutationCx,
	wallet_address: String,
	signature: String,
) -> rpc::Result<PayoutWalletView> {
	let account = active_caller(cx).await?;
	store::link_payout_wallet(cx.tx(), account, &wallet_address, &signature)
		.await
		.map_err(into_rpc)
}

/// A release result without RPC text.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseReportWire {
	/// Payout row after the attempt.
	pub payout: RewardPayoutView,
	/// `alreadyReleased`, or a stable failure code.
	pub code: String,
	/// Whether the same index may be tried again.
	pub retryable: bool,
}

impl From<ReleaseReport> for ReleaseReportWire {
	fn from(report: ReleaseReport) -> Self {
		let (code, retryable) = match report.outcome {
			crate::ReleaseOutcome::Released { .. } => ("released".to_owned(), false),
			crate::ReleaseOutcome::AlreadyReleased => ("alreadyReleased".to_owned(), false),
			crate::ReleaseOutcome::Failed { code, retryable } => (store_code(&code), retryable),
		};
		Self {
			payout: report.payout,
			code,
			retryable,
		}
	}
}

fn store_code(code: &crate::ReleaseCode) -> String {
	serde_json::to_value(code)
		.ok()
		.and_then(|value| value.as_str().map(str::to_owned))
		.unwrap_or_else(|| "release_rejected".to_owned())
}

fn rewards(cx: &rpc::MutationCx) -> Result<std::sync::Arc<Rewards>, rpc::Error> {
	cx.get::<RewardsHandle>()
		.map(|handle| handle.0.clone())
		.ok_or_else(|| rpc::Error::retry("rewardsUnavailable"))
}

async fn active_caller(cx: &rpc::MutationCx) -> rpc::Result<Uuid> {
	let account = caller(cx.context())?;
	if !store::active_account(cx.tx(), account)
		.await
		.map_err(into_rpc)?
	{
		return Err(rpc::Error::forbidden("accountClosed"));
	}
	Ok(account)
}

fn caller(context: &Context) -> Result<Uuid, rpc::Error> {
	context
		.actor()
		.map(|actor| actor.uuid())
		.ok_or_else(|| rpc::Error::unauthorized("sign in"))
}

fn parse_uuid(value: &str) -> Result<Uuid, rpc::Error> {
	value
		.parse()
		.map_err(|_| rpc::Error::invalid("invalidRequest"))
}

/// A rewards failure as the caller hears it: a stable code, no store details.
pub fn into_rpc(error: RewardsError) -> rpc::Error {
	match error {
		RewardsError::Unauthorized => rpc::Error::unauthorized("sign in"),
		RewardsError::NotFound => rpc::Error::not_found("notFound"),
		RewardsError::Authoring(problem) => rpc::Error::invalid(enum_name(&problem)),
		RewardsError::Reward(problem) => {
			let name = enum_name(&problem);
			if name == "rewardsUnavailable" {
				rpc::Error::retry(name)
			} else {
				rpc::Error::invalid(name)
			}
		}
		RewardsError::Conflict(code) => rpc::Error::conflict(code),
		RewardsError::Contended => rpc::Error::Contended,
		RewardsError::Unavailable => rpc::Error::retry("rewardsUnavailable"),
		RewardsError::Store => rpc::Error::server("something went wrong"),
	}
}

fn enum_name<T: serde::Serialize>(value: &T) -> String {
	serde_json::to_value(value)
		.ok()
		.and_then(|value| value.as_str().map(str::to_owned))
		.unwrap_or_else(|| "invalidRequest".to_owned())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_contended_reservation_is_the_only_rewards_failure_the_caller_retries() {
		assert!(into_rpc(RewardsError::Contended).is_contended());
		assert!(!into_rpc(RewardsError::Store).is_contended());
		assert!(!into_rpc(RewardsError::Conflict("poolEmpty")).is_contended());
	}
}
