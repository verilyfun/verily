//! Links the participant's payout wallet, and has a creator's wallet sign what
//! happens to a reward.
//!
//! Android hands the association to a wallet app on the phone, through Mobile
//! Wallet Adapter. In a browser, [`browser`] asks a wallet that is in the page.
//! To link, either one signs the server's challenge. That signature does not fund
//! an escrow and does not release a payout. To fund a reward, either one signs the
//! transaction that the server prepared, and sends it. So far, only a wallet on
//! Android does the same to end a reward or take back what is left. Verily never
//! sends one for anybody. Other platforms have no wallet to ask.

#[cfg(any(test, all(feature = "csr", target_arch = "wasm32")))]
pub(crate) mod browser;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use leptoskit::rpc::FnError;
use serde_json::Map;
use serde_json::Value;
use solana_kit_core::Address;
use solana_kit_core::Signature;
#[cfg(any(test, all(feature = "android", target_arch = "wasm32")))]
use solana_kit_wallet::mwa::ProtocolError;

/// Why linking did not finish. The screen maps this to product copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFault {
	/// This build cannot open a mobile wallet.
	#[cfg_attr(all(feature = "android", target_arch = "wasm32"), allow(dead_code))]
	Unsupported,
	/// No wallet app answered.
	#[cfg_attr(
		not(all(feature = "android", target_arch = "wasm32")),
		allow(dead_code)
	)]
	Unavailable,
	/// The person declined in the wallet.
	#[cfg_attr(
		not(all(feature = "android", target_arch = "wasm32")),
		allow(dead_code)
	)]
	Cancelled,
	/// The wallet did not answer in time. Android's session does not invent this
	/// from a native failure; a wallet in a browser is given only so long.
	#[allow(dead_code)]
	TimedOut,
	/// The wallet's bytes were not a signature of the challenge.
	#[cfg_attr(
		not(all(feature = "android", target_arch = "wasm32")),
		allow(dead_code)
	)]
	Invalid,
	/// The signature was not from the authorized account.
	#[cfg_attr(
		not(all(feature = "android", target_arch = "wasm32")),
		allow(dead_code)
	)]
	WrongAccount,
	/// Linking did not finish.
	#[cfg_attr(
		not(all(feature = "android", target_arch = "wasm32")),
		allow(dead_code)
	)]
	Failed,
}

/// Address and signature the server can check. No secret.
#[cfg_attr(
	not(all(feature = "android", target_arch = "wasm32")),
	allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoutLinkProof {
	/// Base58 account the wallet authorized.
	pub address: String,
	/// Base58 signature of the server's challenge.
	pub signature: String,
}

impl PayoutLinkProof {
	/// What the server gets, once the signature is known to be the account's own
	/// over exactly this text.
	#[cfg_attr(
		not(all(any(feature = "android", feature = "csr"), target_arch = "wasm32")),
		allow(dead_code)
	)]
	fn checked(address: &Address, text: &[u8], signature: &Signature) -> Result<Self, LinkFault> {
		solana_kit_core::crypto::verify(address, text, signature)
			.map_err(|_| LinkFault::WrongAccount)?;
		Ok(Self {
			address: address.to_string(),
			signature: signature.to_string(),
		})
	}
}

#[cfg_attr(
	not(all(feature = "android", target_arch = "wasm32")),
	allow(dead_code)
)]
const SIGNATURE_LEN: usize = 64;

/// Devnet is the cluster a reward is funded on until mainnet is reviewed.
/// The payout address is the same on every cluster. Linking submits nothing.
/// `fundingAsks` in `en.arb` names it to people.
#[cfg(any(
	test,
	all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
))]
const PAYOUT_CHAIN: &str = "solana:devnet";

/// Android can hand off to a Mobile Wallet Adapter app.
#[must_use]
pub const fn mobile_link_supported() -> bool {
	cfg!(all(feature = "android", target_arch = "wasm32"))
}

/// The account an authorize result names, in the wallet's encoding and as base58.
#[cfg_attr(
	not(all(feature = "android", target_arch = "wasm32")),
	allow(dead_code)
)]
fn authorized_account(authorize: &Map<String, Value>) -> Result<(String, Address), LinkFault> {
	let encoded = authorize
		.get("accounts")
		.and_then(Value::as_array)
		.and_then(|accounts| accounts.first())
		.and_then(|account| account.get("address"))
		.and_then(Value::as_str)
		.ok_or(LinkFault::Invalid)?;
	let bytes = STANDARD.decode(encoded).map_err(|_| LinkFault::Invalid)?;
	let address = Address::try_from(bytes.as_slice()).map_err(|_| LinkFault::Invalid)?;
	Ok((encoded.to_owned(), address))
}

/// Reads the authorized account and the signature over `message`.
///
/// `authorize` is the Mobile Wallet Adapter authorize result. `signed` is the
/// sign-messages result. The signed payload is the message bytes followed by
/// one 64-byte signature.
#[cfg_attr(
	not(all(feature = "android", target_arch = "wasm32")),
	allow(dead_code)
)]
pub fn proof_from_wallet(
	authorize: &Map<String, Value>,
	signed: &Map<String, Value>,
	message: &str,
) -> Result<PayoutLinkProof, LinkFault> {
	let (_, address) = authorized_account(authorize)?;
	let payload = one_payload(signed)?;
	let text = message.as_bytes();
	if payload.len() != text.len() + SIGNATURE_LEN || !payload.starts_with(text) {
		return Err(LinkFault::Invalid);
	}
	let signature = Signature::try_from(&payload[text.len()..]).map_err(|_| LinkFault::Invalid)?;
	PayoutLinkProof::checked(&address, text, &signature)
}

#[cfg_attr(
	not(all(feature = "android", target_arch = "wasm32")),
	allow(dead_code)
)]
fn one_payload(signed: &Map<String, Value>) -> Result<Vec<u8>, LinkFault> {
	let payloads = signed
		.get("signed_payloads")
		.and_then(Value::as_array)
		.ok_or(LinkFault::Invalid)?;
	if payloads.len() != 1 {
		return Err(LinkFault::Invalid);
	}
	let encoded = payloads[0].as_str().ok_or(LinkFault::Invalid)?;
	STANDARD.decode(encoded).map_err(|_| LinkFault::Invalid)
}

/// What somebody needs a wallet in this browser for. Some can do only one of
/// these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
	/// To be paid: it signs the server's text.
	Link,
	/// To fund a reward: it signs a transaction and sends it.
	Pay,
}

/// A wallet in this browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserWallet {
	/// What the wallet calls itself. Only one in a page has this name.
	pub id: String,
	/// That name as people may see it, if anything of it can be read.
	pub name: Option<String>,
}

/// The wallets in this browser that can do what somebody needs one for. A wallet
/// can come after the page was drawn, and whatever reads this is drawn again then.
///
/// The first call asks the page for its wallets, and nothing asks before that.
/// Other builds have none.
#[must_use]
pub fn browser_wallets(purpose: Purpose) -> Vec<BrowserWallet> {
	#[cfg(any(test, all(feature = "csr", target_arch = "wasm32")))]
	{
		browser::wallets(purpose)
	}
	#[cfg(not(any(test, all(feature = "csr", target_arch = "wasm32"))))]
	{
		let _ = purpose;
		Vec::new()
	}
}

/// Asks a wallet to authorize and sign, then stores the link.
///
/// In a browser that is the `chosen` one of its [`browser_wallets`]. On Android
/// the phone asks which wallet app, so there `chosen` is nothing. On builds
/// without either the callback hears [`LinkFault::Unsupported`].
///
/// A wallet can take minutes, and the server links it to whoever is signed in by
/// then. `same_session` says whether that's still the person who asked. Once it
/// isn't, neither the wallet nor the server is asked anything more.
pub fn begin_link(
	chosen: Option<BrowserWallet>,
	same_session: impl Fn() -> bool + 'static,
	done: impl FnOnce(Result<(), LinkFault>) + 'static,
) {
	#[cfg(all(feature = "android", target_arch = "wasm32"))]
	{
		let _ = chosen;
		session::start_link(same_session, done);
	}
	#[cfg(any(test, all(feature = "csr", target_arch = "wasm32")))]
	match chosen {
		Some(wallet) => browser::start_link(wallet, same_session, done),
		None => done(Err(LinkFault::Unsupported)),
	}
	#[cfg(not(any(
		test,
		all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
	)))]
	{
		let _ = (chosen, same_session);
		done(Err(LinkFault::Unsupported));
	}
}

/// Ends what somebody asked a wallet for once they have signed out. Comes right
/// before every question that follows a wait.
#[cfg(any(
	test,
	all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
))]
fn only_in(same_session: &impl Fn() -> bool) -> Result<(), LinkFault> {
	same_session().then_some(()).ok_or(LinkFault::Failed)
}

/// Extracts the base58 Solana transaction signature returned by MWA `sign_and_send_transactions`.
#[cfg_attr(
	not(all(feature = "android", target_arch = "wasm32")),
	allow(dead_code)
)]
pub fn funding_signature_from_wallet(signed: &Map<String, Value>) -> Result<String, LinkFault> {
	let sigs = signed
		.get("signatures")
		.and_then(Value::as_array)
		.ok_or(LinkFault::Invalid)?;
	if sigs.len() != 1 {
		return Err(LinkFault::Invalid);
	}
	let encoded = sigs[0].as_str().ok_or(LinkFault::Invalid)?;
	let bytes = STANDARD.decode(encoded).map_err(|_| LinkFault::Invalid)?;
	let sig = Signature::try_from(bytes.as_slice()).map_err(|_| LinkFault::Invalid)?;
	Ok(sig.to_string())
}

/// Asks the creator's wallet to sign and send the `OpenEscrow` transaction the
/// server prepares for its account. The server prepares none if the draft has
/// changed since `revision`.
///
/// In a browser that is the `chosen` one of its [`browser_wallets`]. On Android
/// the phone asks which wallet app, so there `chosen` is nothing.
///
/// `Ok` means that the wallet sent it, or may have, with the transaction's
/// signature if the wallet gave one. It doesn't mean that anything is in
/// escrow: only the server can say that, from the chain.
///
/// `same_session` is as in [`begin_link`].
pub fn begin_fund_escrow(
	chosen: Option<BrowserWallet>,
	action_id: String,
	revision: i64,
	same_session: impl Fn() -> bool + 'static,
	done: impl FnOnce(Result<Option<String>, StepFault>) + 'static,
) {
	#[cfg(all(feature = "android", target_arch = "wasm32"))]
	{
		let _ = chosen;
		session::start_fund(action_id, revision, same_session, done);
	}
	#[cfg(any(test, all(feature = "csr", target_arch = "wasm32")))]
	match chosen {
		Some(wallet) => browser::start_fund(wallet, action_id, revision, same_session, done),
		#[cfg(test)]
		None => FUNDING.with_borrow_mut(|open| *open = Some((action_id, revision, Box::new(done)))),
		#[cfg(not(test))]
		None => done(Err(StepFault::Unsent(LinkFault::Unsupported))),
	}
	#[cfg(not(any(
		test,
		all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
	)))]
	{
		let _ = (chosen, action_id, revision, same_session);
		done(Err(StepFault::Unsent(LinkFault::Unsupported)));
	}
}

/// What the account `creator_wallet` has to sign to fund the reward as `revision`
/// of the draft has it.
#[cfg(all(any(feature = "android", feature = "csr"), target_arch = "wasm32"))]
async fn prepare_funding(
	action_id: String,
	revision: i64,
	creator_wallet: String,
) -> Result<String, FnError> {
	leptoskit::rpc::client::call(crate::ops::PrepareRewardFunding {
		action_id,
		creator_wallet,
		revision,
	})
	.await
	.map(|plan| plan.unsigned_transaction)
}

/// The action and version a test is funding on a phone, and how to answer for its
/// wallet.
#[cfg(test)]
pub(crate) type OpenFunding = (
	String,
	i64,
	Box<dyn FnOnce(Result<Option<String>, StepFault>)>,
);

#[cfg(test)]
thread_local! {
	pub(crate) static FUNDING: std::cell::RefCell<Option<OpenFunding>> =
		const { std::cell::RefCell::new(None) };
}

/// A step on a funded escrow that only the wallet that funded it can sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscrowStep {
	/// End the reward before its date.
	End,
	/// End an escrow that can't fund its reward. The server refuses it for every
	/// other one, so it never ends a reward.
	EndMismatched,
	/// Close the escrow and take back what is left.
	TakeBack,
}

/// Why funding a reward or an escrow step stopped. Either way, the wallet sent
/// nothing.
#[derive(Clone, Debug)]
pub enum StepFault {
	/// The wallet, or the way to it.
	Unsent(LinkFault),
	/// The server gave no transaction to sign, or its answer was lost.
	#[cfg_attr(
		not(any(
			test,
			all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
		)),
		allow(dead_code)
	)]
	Refused(FnError),
}

/// Asks the wallet that funded an escrow to sign and send `step`.
///
/// `Ok` means that the wallet sent it, or may have: only the chain can say.
/// Read it again before asking for another signature.
///
/// # Errors
///
/// [`StepFault`] when nothing was sent.
pub async fn sign_escrow_step(
	step: EscrowStep,
	action_id: &str,
	funded_by: &str,
) -> Result<(), StepFault> {
	#[cfg(all(feature = "android", target_arch = "wasm32"))]
	{
		session::sign_step(step, action_id, funded_by).await
	}
	#[cfg(not(all(feature = "android", target_arch = "wasm32")))]
	{
		let _ = (step, action_id, funded_by);
		Err(StepFault::Unsent(LinkFault::Unsupported))
	}
}

/// What an escrow step needs from a connected wallet.
#[cfg(any(
	test,
	all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
))]
trait StepWallet {
	/// The account the person lets Verily use, as base58.
	async fn account(&mut self) -> Result<String, LinkFault>;
	/// Asks for a signature and sends the transaction. `Ok` as in
	/// [`begin_fund_escrow`].
	async fn sign_and_send(&mut self, transaction: String) -> Result<Option<String>, LinkFault>;
}

/// Has the wallet sign and send what `prepare` gives for its account.
///
/// Once a wallet has funded the escrow, it's the only one that can sign:
/// `funded_by`. That is checked before `prepare` is called, because asking the
/// server to end a reward ends it, whoever signs.
///
/// `same_session` is as in [`begin_link`].
#[cfg(any(
	test,
	all(any(feature = "android", feature = "csr"), target_arch = "wasm32")
))]
async fn take_step(
	wallet: &mut impl StepWallet,
	funded_by: Option<&str>,
	same_session: &impl Fn() -> bool,
	prepare: impl AsyncFnOnce(String) -> Result<String, FnError>,
) -> Result<Option<String>, StepFault> {
	let go_on = || only_in(same_session).map_err(StepFault::Unsent);
	// Opening the wallet takes a while on a phone.
	go_on()?;
	let account = wallet.account().await.map_err(StepFault::Unsent)?;
	go_on()?;
	if funded_by.is_some_and(|funded_by| account != funded_by) {
		return Err(StepFault::Unsent(LinkFault::WrongAccount));
	}
	let transaction = prepare(account).await.map_err(StepFault::Refused)?;
	go_on()?;
	if transaction.is_empty() {
		return Err(StepFault::Unsent(LinkFault::Invalid));
	}
	wallet
		.sign_and_send(transaction)
		.await
		.map_err(StepFault::Unsent)
}

/// What a wallet's refusal to sign and send means, when it says for certain
/// that nothing was sent. Every other code leaves that open.
#[cfg(any(test, all(feature = "android", target_arch = "wasm32")))]
fn unsent(error: &ProtocolError) -> Option<LinkFault> {
	match error.code {
		ProtocolError::AUTHORIZATION_FAILED | ProtocolError::NOT_SIGNED => {
			Some(LinkFault::Cancelled)
		}
		ProtocolError::INVALID_PAYLOADS | ProtocolError::TOO_MANY_PAYLOADS => {
			Some(LinkFault::Failed)
		}
		_ => None,
	}
}

#[cfg(all(feature = "android", target_arch = "wasm32"))]
mod session {
	use std::cell::Cell;
	use std::cell::RefCell;
	use std::collections::VecDeque;

	use base64::Engine;
	use base64::engine::general_purpose::STANDARD;
	use leptoskit::rpc::FnError;
	use leptoskit_bridge::Event;
	use leptoskit_bridge::guest::Events;
	use solana_kit_leptoskit::GuestMobileWallet;
	use solana_kit_leptoskit::WalletPlatformError;
	use solana_kit_leptoskit::WalletSessionError;
	use solana_kit_wallet::mwa::Method;
	use solana_kit_wallet::mwa::ProtocolError;

	use super::EscrowStep;
	use super::LinkFault;
	use super::PAYOUT_CHAIN;
	use super::StepFault;
	use super::StepWallet;
	use super::authorized_account;
	use super::funding_signature_from_wallet;
	use super::only_in;
	use super::prepare_funding;
	use super::proof_from_wallet;
	use super::take_step;
	use super::unsent;
	use crate::ops::CreateWalletLinkChallenge;
	use crate::ops::EndMismatchedEscrow;
	use crate::ops::EndRewardEarly;
	use crate::ops::LinkPayoutWallet;
	use crate::ops::PrepareRewardClose;

	const WALLET_NAME: &str = "Verily";
	const UNRELATED_LIMIT: usize = 64;

	thread_local! {
		static EVENTS: RefCell<Option<Events>> = const { RefCell::new(None) };
		static BUSY: Cell<bool> = const { Cell::new(false) };
	}

	pub(super) fn start_link(
		same_session: impl Fn() -> bool + 'static,
		done: impl FnOnce(Result<(), LinkFault>) + 'static,
	) {
		if BUSY.replace(true) {
			done(Err(LinkFault::Failed));
			return;
		}
		leptoskit::guest::spawn(async move {
			let result = link(&same_session).await;
			BUSY.set(false);
			done(result);
		});
	}

	pub(super) fn start_fund(
		action_id: String,
		revision: i64,
		same_session: impl Fn() -> bool + 'static,
		done: impl FnOnce(Result<Option<String>, StepFault>) + 'static,
	) {
		leptoskit::guest::spawn(async move {
			let result = sign(None, &same_session, async |creator_wallet| {
				prepare_funding(action_id, revision, creator_wallet).await
			})
			.await;
			done(result);
		});
	}

	async fn link(same_session: &impl Fn() -> bool) -> Result<(), LinkFault> {
		let mut events = take_events()?;
		let result = connect_and_sign(&mut events, same_session).await;
		EVENTS.with(|slot| *slot.borrow_mut() = Some(events));
		result
	}

	fn take_events() -> Result<Events, LinkFault> {
		EVENTS.with(|slot| {
			if let Some(events) = slot.borrow_mut().take() {
				return Ok(events);
			}
			Events::take().map_err(map_bridge)
		})
	}

	async fn connect_and_sign(
		events: &mut Events,
		same_session: &impl Fn() -> bool,
	) -> Result<(), LinkFault> {
		let mut unrelated = VecDeque::new();
		let mut wallet = GuestMobileWallet::connect_android(events, |event: Event| {
			if unrelated.len() == UNRELATED_LIMIT {
				return Err(leptoskit_bridge::Error::Busy);
			}
			unrelated.push_back(event);
			Ok(())
		})
		.await
		.map_err(map_session)?;
		let outcome = sign_challenge(&mut wallet, same_session).await;
		let _closed = wallet.close().await;
		outcome
	}

	async fn sign_challenge(
		wallet: &mut GuestMobileWallet,
		same_session: &impl Fn() -> bool,
	) -> Result<(), LinkFault> {
		only_in(same_session)?;
		let authorize = wallet
			.call(Method::Authorize, authorize_params()?)
			.await
			.map_err(map_session)?;
		let (encoded, address) = authorized_account(&authorize)?;
		only_in(same_session)?;
		let challenge = leptoskit::rpc::client::call(CreateWalletLinkChallenge {
			wallet_address: address.to_string(),
		})
		.await
		.map_err(|_| LinkFault::Failed)?;
		only_in(same_session)?;
		let signed = wallet
			.call(
				Method::SignMessages,
				sign_params(&encoded, &challenge.message)?,
			)
			.await
			.map_err(map_session)?;
		let proof = proof_from_wallet(&authorize, &signed, &challenge.message)?;
		only_in(same_session)?;
		leptoskit::rpc::client::call(LinkPayoutWallet {
			wallet_address: proof.address,
			signature: proof.signature,
		})
		.await
		.map_err(|_| LinkFault::Failed)?;
		Ok(())
	}

	pub(super) async fn sign_step(
		step: EscrowStep,
		action_id: &str,
		funded_by: &str,
	) -> Result<(), StepFault> {
		let action_id = action_id.to_owned();
		sign(Some(funded_by), &|| true, async |_| match step {
			EscrowStep::End => leptoskit::rpc::client::call(EndRewardEarly { action_id })
				.await
				.map(|plan| plan.unsigned_transaction),
			EscrowStep::EndMismatched => {
				leptoskit::rpc::client::call(EndMismatchedEscrow { action_id })
					.await
					.map(|plan| plan.unsigned_transaction)
			}
			EscrowStep::TakeBack => leptoskit::rpc::client::call(PrepareRewardClose { action_id })
				.await
				.map(|plan| plan.unsigned_transaction),
		})
		.await
		.map(drop)
	}

	/// Opens the wallet for one [`take_step`].
	async fn sign(
		funded_by: Option<&str>,
		same_session: &impl Fn() -> bool,
		prepare: impl AsyncFnOnce(String) -> Result<String, FnError>,
	) -> Result<Option<String>, StepFault> {
		if BUSY.replace(true) {
			return Err(StepFault::Unsent(LinkFault::Failed));
		}
		let result = connect_and_step(funded_by, same_session, prepare).await;
		BUSY.set(false);
		result
	}

	async fn connect_and_step(
		funded_by: Option<&str>,
		same_session: &impl Fn() -> bool,
		prepare: impl AsyncFnOnce(String) -> Result<String, FnError>,
	) -> Result<Option<String>, StepFault> {
		let mut events = take_events().map_err(StepFault::Unsent)?;
		let mut unrelated = 0;
		let connected = GuestMobileWallet::connect_android(&mut events, |_: Event| {
			if unrelated == UNRELATED_LIMIT {
				return Err(leptoskit_bridge::Error::Busy);
			}
			unrelated += 1;
			Ok(())
		})
		.await;
		let outcome = match connected {
			Ok(mut wallet) => {
				let outcome = take_step(&mut wallet, funded_by, same_session, prepare).await;
				let _closed = wallet.close().await;
				outcome
			}
			Err(error) => Err(StepFault::Unsent(map_session(error))),
		};
		EVENTS.with(|slot| *slot.borrow_mut() = Some(events));
		outcome
	}

	impl StepWallet for GuestMobileWallet {
		async fn account(&mut self) -> Result<String, LinkFault> {
			let authorize = self
				.call(Method::Authorize, authorize_params()?)
				.await
				.map_err(map_session)?;
			let (_encoded, address) = authorized_account(&authorize)?;
			Ok(address.to_string())
		}

		async fn sign_and_send(
			&mut self,
			transaction: String,
		) -> Result<Option<String>, LinkFault> {
			let params = object(serde_json::json!({ "payloads": [transaction] }))?;
			match self.call(Method::SignAndSendTransactions, params).await {
				Ok(sent) => Ok(funding_signature_from_wallet(&sent).ok()),
				Err(WalletSessionError::Rejected(error)) => unsent(&error).map_or(Ok(None), Err),
				// A lost connection or a timeout can hide a transaction that
				// was sent, so these are for the chain to answer too.
				Err(_) => Ok(None),
			}
		}
	}

	fn authorize_params() -> Result<serde_json::Map<String, serde_json::Value>, LinkFault> {
		object(serde_json::json!({
			"chain": PAYOUT_CHAIN,
			"identity": {"name": WALLET_NAME}
		}))
	}

	fn sign_params(
		encoded: &str,
		message: &str,
	) -> Result<serde_json::Map<String, serde_json::Value>, LinkFault> {
		object(serde_json::json!({
			"addresses": [encoded],
			"payloads": [STANDARD.encode(message.as_bytes())]
		}))
	}

	fn object(
		value: serde_json::Value,
	) -> Result<serde_json::Map<String, serde_json::Value>, LinkFault> {
		value.as_object().cloned().ok_or(LinkFault::Invalid)
	}

	fn map_session(error: WalletSessionError) -> LinkFault {
		match error {
			WalletSessionError::Bridge(error) => map_bridge(error),
			WalletSessionError::Platform(WalletPlatformError::Bridge(error)) => map_bridge(error),
			WalletSessionError::Platform(_) => LinkFault::Unavailable,
			WalletSessionError::Rejected(error)
				if error.code == ProtocolError::AUTHORIZATION_FAILED
					|| error.code == ProtocolError::NOT_SIGNED =>
			{
				LinkFault::Cancelled
			}
			WalletSessionError::Rejected(_) => LinkFault::Failed,
			WalletSessionError::Malformed => LinkFault::Invalid,
			WalletSessionError::Method => LinkFault::Failed,
		}
	}

	fn map_bridge(error: leptoskit_bridge::Error) -> LinkFault {
		match error {
			leptoskit_bridge::Error::Unavailable => LinkFault::Unavailable,
			leptoskit_bridge::Error::Cancelled => LinkFault::Cancelled,
			leptoskit_bridge::Error::InvalidArgument => LinkFault::Invalid,
			leptoskit_bridge::Error::PermissionDenied
			| leptoskit_bridge::Error::Busy
			| leptoskit_bridge::Error::TooLarge
			| leptoskit_bridge::Error::Native
			| leptoskit_bridge::Error::InvalidCall
			| leptoskit_bridge::Error::Exhausted => LinkFault::Failed,
		}
	}
}

#[cfg(test)]
mod tests {
	use base64::Engine;
	use base64::engine::general_purpose::STANDARD;
	use leptoskit::rpc::FnError;
	use solana_kit_core::crypto::Keypair;
	use solana_kit_wallet::mwa::ProtocolError;

	use super::EscrowStep;
	use super::LinkFault;
	use super::StepFault;
	use super::StepWallet;
	use super::funding_signature_from_wallet;
	use super::mobile_link_supported;
	use super::proof_from_wallet;
	use super::sign_escrow_step;
	use super::take_step;
	use super::unsent;

	fn authorize(key: &Keypair) -> serde_json::Map<String, serde_json::Value> {
		let encoded = STANDARD.encode(key.address().as_bytes());
		serde_json::json!({"accounts": [{"address": encoded}]})
			.as_object()
			.cloned()
			.expect("object")
	}

	fn signed(message: &str, key: &Keypair) -> serde_json::Map<String, serde_json::Value> {
		let mut payload = message.as_bytes().to_vec();
		payload.extend_from_slice(key.sign(message.as_bytes()).as_bytes());
		serde_json::json!({"signed_payloads": [STANDARD.encode(payload)]})
			.as_object()
			.cloned()
			.expect("object")
	}

	#[test]
	fn this_host_has_no_mobile_wallet_adapter() {
		assert!(!mobile_link_supported());
	}

	#[test]
	fn a_wallet_proof_is_the_authorized_signature() {
		let key = Keypair::from_seed(&[9; 32]);
		let message = format!(
			"Verily payout wallet\nAddress: {}\nNonce: abc\n",
			key.address()
		);
		let proof =
			proof_from_wallet(&authorize(&key), &signed(&message, &key), &message).expect("proof");
		assert_eq!(proof.address, key.address().to_string());
		assert_eq!(proof.signature, key.sign(message.as_bytes()).to_string());
	}

	#[test]
	fn a_different_message_is_not_a_proof() {
		let key = Keypair::from_seed(&[9; 32]);
		let message = "Verily payout wallet\nAddress: x\nNonce: abc\n";
		let error = proof_from_wallet(&authorize(&key), &signed(message, &key), "other")
			.expect_err("message");
		assert_eq!(error, LinkFault::Invalid);
	}

	#[test]
	fn a_different_key_is_the_wrong_account() {
		let key = Keypair::from_seed(&[9; 32]);
		let other = Keypair::from_seed(&[4; 32]);
		let message = "Verily payout wallet\nAddress: x\nNonce: abc\n";
		let error = proof_from_wallet(&authorize(&key), &signed(message, &other), message)
			.expect_err("key");
		assert_eq!(error, LinkFault::WrongAccount);
	}

	#[test]
	fn a_missing_account_is_invalid() {
		let key = Keypair::from_seed(&[9; 32]);
		let message = "Verily payout wallet\n";
		let empty = serde_json::Map::new();
		assert_eq!(
			proof_from_wallet(&empty, &signed(message, &key), message),
			Err(LinkFault::Invalid)
		);
	}

	#[test]
	fn funding_signature_decodes_base64_ed25519_signature_to_base58() {
		let key = Keypair::from_seed(&[11; 32]);
		let sig = key.sign(b"open-escrow-tx");
		let reply = serde_json::json!({
			"signatures": [STANDARD.encode(sig.as_bytes())]
		})
		.as_object()
		.cloned()
		.unwrap();
		assert_eq!(
			funding_signature_from_wallet(&reply).unwrap(),
			sig.to_string()
		);
	}

	/// A wallet that offers `account` and answers a request to send.
	struct Wallet {
		account: Result<&'static str, LinkFault>,
		answer: Result<(), LinkFault>,
		sent: Vec<String>,
	}

	impl StepWallet for Wallet {
		async fn account(&mut self) -> Result<String, LinkFault> {
			self.account.map(ToOwned::to_owned)
		}

		async fn sign_and_send(
			&mut self,
			transaction: String,
		) -> Result<Option<String>, LinkFault> {
			self.sent.push(transaction);
			self.answer.map(|()| Some("signature".to_owned()))
		}
	}

	/// Runs a step for the wallet `funder`, and says which accounts the server
	/// was asked about. Nothing here waits for anything.
	fn step(
		wallet: &mut Wallet,
		plan: Result<&str, &str>,
	) -> (Result<Option<String>, StepFault>, Vec<String>) {
		take(wallet, Some("funder"), &|| true, plan)
	}

	fn take(
		wallet: &mut Wallet,
		funded_by: Option<&str>,
		same_session: &impl Fn() -> bool,
		plan: Result<&str, &str>,
	) -> (Result<Option<String>, StepFault>, Vec<String>) {
		let mut prepared = Vec::new();
		let outcome = {
			let prepare = async |account| {
				prepared.push(account);
				plan.map(ToOwned::to_owned)
					.map_err(|code| FnError::Invalid(code.into()))
			};
			let step = std::pin::pin!(take_step(wallet, funded_by, same_session, prepare));
			match step.poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
				std::task::Poll::Ready(outcome) => outcome,
				std::task::Poll::Pending => panic!("nothing to wait for"),
			}
		};
		(outcome, prepared)
	}

	#[test]
	fn the_server_ends_nothing_until_the_right_wallet_is_there() {
		// Asking the server to end a reward ends it, so a wallet that couldn't
		// sign for it must never get that far.
		for (account, fault) in [
			(Ok("somebody else"), LinkFault::WrongAccount),
			(Err(LinkFault::Cancelled), LinkFault::Cancelled),
			(Err(LinkFault::Failed), LinkFault::Failed),
		] {
			let mut wallet = Wallet {
				account,
				answer: Ok(()),
				sent: Vec::new(),
			};
			let (outcome, prepared) = step(&mut wallet, Ok("transaction"));
			assert!(
				matches!(outcome, Err(StepFault::Unsent(got)) if got == fault),
				"{outcome:?}"
			);
			assert_eq!((prepared.len(), wallet.sent.len()), (0, 0));
		}
	}

	/// A phone goes by this too. Whoever signs in next has nothing to do with it.
	#[test]
	fn a_step_asks_nothing_more_once_its_session_is_over() {
		// A wallet that is asked at all says no to the first one.
		for (account, answered, prepares) in [
			(Err(LinkFault::Cancelled), 0, 0),
			(Ok("funder"), 1, 0),
			(Ok("funder"), 2, 1),
		] {
			let mut wallet = Wallet {
				account,
				answer: Ok(()),
				sent: Vec::new(),
			};
			let asked = std::cell::Cell::new(0);
			let same_session = || asked.replace(asked.get() + 1) < answered;
			let plan = Ok("transaction");
			let (outcome, prepared) = take(&mut wallet, Some("funder"), &same_session, plan);
			assert!(
				matches!(outcome, Err(StepFault::Unsent(LinkFault::Failed))),
				"{outcome:?}"
			);
			assert_eq!((prepared.len(), wallet.sent.len()), (prepares, 0));
		}
	}

	#[test]
	fn the_wallet_sends_exactly_what_the_server_prepared() {
		let wallet = || Wallet {
			account: Ok("funder"),
			answer: Ok(()),
			sent: Vec::new(),
		};
		let mut sends = wallet();
		let (outcome, prepared) = step(&mut sends, Ok("transaction"));
		assert_eq!(outcome.unwrap().as_deref(), Some("signature"));
		assert_eq!(prepared, ["funder"]);
		assert_eq!(sends.sent, ["transaction"]);

		let mut refused = wallet();
		let (outcome, _) = step(&mut refused, Err("escrowStillOpen"));
		assert!(
			matches!(&outcome, Err(StepFault::Refused(error)) if error.message() == "escrowStillOpen")
		);
		let mut empty = wallet();
		let (outcome, _) = step(&mut empty, Ok(""));
		assert!(matches!(
			outcome,
			Err(StepFault::Unsent(LinkFault::Invalid))
		));
		assert!(refused.sent.is_empty() && empty.sent.is_empty());

		let mut declines = wallet();
		declines.answer = Err(LinkFault::Cancelled);
		let (outcome, _) = step(&mut declines, Ok("transaction"));
		assert!(matches!(
			outcome,
			Err(StepFault::Unsent(LinkFault::Cancelled))
		));
	}

	#[test]
	fn any_wallet_can_fund_and_the_server_prepares_for_its_account() {
		let mut wallet = Wallet {
			account: Ok("anybody"),
			answer: Ok(()),
			sent: Vec::new(),
		};
		let (outcome, prepared) = take(&mut wallet, None, &|| true, Ok("transaction"));
		assert!(outcome.is_ok());
		assert_eq!(prepared, ["anybody"]);
		assert_eq!(wallet.sent, ["transaction"]);
	}

	#[test]
	fn only_a_refusal_before_sending_proves_that_nothing_was_sent() {
		let said = |code| {
			unsent(&ProtocolError {
				code,
				message: String::new(),
				data: None,
			})
		};
		assert_eq!(said(ProtocolError::NOT_SIGNED), Some(LinkFault::Cancelled));
		assert_eq!(
			said(ProtocolError::AUTHORIZATION_FAILED),
			Some(LinkFault::Cancelled)
		);
		assert_eq!(
			said(ProtocolError::INVALID_PAYLOADS),
			Some(LinkFault::Failed)
		);
		assert_eq!(
			said(ProtocolError::TOO_MANY_PAYLOADS),
			Some(LinkFault::Failed)
		);
		// It was signed, and a node may have it all the same.
		assert_eq!(said(ProtocolError::NOT_SUBMITTED), None);
		assert_eq!(said(-32_603), None);
	}

	#[test]
	fn without_a_mobile_wallet_a_step_stops_before_the_server() {
		let mut step = std::pin::pin!(sign_escrow_step(EscrowStep::End, "river", "funder"));
		let outcome = step
			.as_mut()
			.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
		assert!(matches!(
			outcome,
			std::task::Poll::Ready(Err(StepFault::Unsent(LinkFault::Unsupported)))
		));
	}
}
