//! What a wallet's client needs from the page around it: its wallets, and the
//! server.
//!
//! This speaks the Wallet Standard itself. `solana_kit_browser` 0.2.3 would do
//! that, but it drops a wallet when any of its features has no version, and the
//! standard lets a wallet have such features of its own.
//!
//! Whatever a wallet says can be missing, be something else, or throw. All of it
//! is read through [`read`] and [`list`], and judged by the parent module.

use js_sys::Array;
use js_sys::Function;
use js_sys::Object;
use js_sys::Promise;
use js_sys::Reflect;
use js_sys::Uint8Array;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::call;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen_futures::JsFuture;

use super::AccountSays;
use super::SIGN_AND_SEND;
use super::SIGN_MESSAGE;
use super::Signed;
use super::WalletSays;
use crate::ops::CreateWalletLinkChallenge;
use crate::ops::LinkPayoutWallet;
use crate::wallet::LinkFault;
use crate::wallet::PAYOUT_CHAIN;
use crate::wallet::PayoutLinkProof;
pub(super) use crate::wallet::prepare_funding;

/// A feature of a wallet, and the function in it.
type Feature = (&'static str, &'static str);

const CONNECT: Feature = ("standard:connect", "connect");
const SIGN: Feature = (SIGN_MESSAGE, "signMessage");
const SEND: Feature = (SIGN_AND_SEND, "signAndSendTransaction");

// The wallets that are there register during the second event, and later ones
// bring the first.
//
// A wallet can throw when it's called, and while its answer is read. Either is an
// answer like any other after `askWallet`, which never throws itself.
#[wasm_bindgen(inline_js = r#"
export function hearWallets(changed) {
    const wallets = new Set();
    const register = (...added) => {
        added = added.filter(wallet => !wallets.has(wallet));
        if (!added.length) return () => {};
        for (const wallet of added) wallets.add(wallet);
        changed([...wallets]);
        return () => {
            for (const wallet of added) wallets.delete(wallet);
            changed([...wallets]);
        };
    };
    const detail = Object.freeze({register});
    addEventListener("wallet-standard:register-wallet", event => event.detail(detail));
    dispatchEvent(new CustomEvent("wallet-standard:app-ready", {detail}));
}
export async function askWallet(call, on, given) {
    return Reflect.apply(call, on, given);
}
"#)]
extern "C" {
	#[wasm_bindgen(js_name = hearWallets)]
	fn listen(changed: JsValue);
	#[wasm_bindgen(js_name = askWallet)]
	fn ask_wallet(call: &Function, on: &JsValue, given: &Array) -> Promise;
}

/// Asks the page for its wallets, and has `changed` hear all of them whenever one
/// comes or goes, until the page closes. Those that are there come before this
/// returns.
pub(super) fn hear_wallets(changed: impl Fn(Vec<PageWallet>) + 'static) {
	let changed = move |wallets: Array| changed(wallets.iter().map(PageWallet).collect());
	listen(Closure::<dyn Fn(Array)>::new(changed).into_js_value());
}

/// One wallet of the page.
#[derive(Clone)]
pub(super) struct PageWallet(JsValue);

/// One account of a wallet.
pub(super) struct PageAccount(JsValue);

impl PageWallet {
	/// Only what matters here is read, so nothing else can be in its way.
	pub(super) fn says(&self) -> Option<WalletSays> {
		let version = |feature| read(&self.feature(feature)?.0, "version")?.as_string();
		let transactions = || {
			let (send, _) = self.feature(SEND)?;
			let versions = list(&read(&send, "supportedTransactionVersions")?)?;
			// The oldest version has a name instead of a number.
			Some(versions.iter().filter_map(JsValue::as_f64).collect())
		};
		Some(WalletSays {
			name: read(&self.0, "name")?.as_string()?,
			chains: texts(&self.0, "chains")?,
			connects: version(CONNECT),
			signs: version(SIGN),
			sends: version(SEND),
			transactions: transactions().unwrap_or_default(),
		})
	}

	/// Has the wallet ask the person which accounts Verily may see.
	pub(super) async fn connect(&self) -> Result<Vec<PageAccount>, LinkFault> {
		self.ask(CONNECT, &Array::new(), super::fault)
			.await
			.map(|answer| accounts(&answer))
	}

	/// The accounts that Verily may see right now.
	pub(super) fn accounts(&self) -> Vec<PageAccount> {
		accounts(&self.0)
	}

	/// Has the wallet ask the person to sign `text` with `account`.
	pub(super) async fn sign(
		&self,
		account: &PageAccount,
		text: &str,
	) -> Result<Signed, LinkFault> {
		let message = Uint8Array::from(text.as_bytes());
		let input = input(&[("account", &account.0), ("message", &message)])?;
		let answer = self.ask(SIGN, &input, super::fault).await?;
		signed(&answer).ok_or(LinkFault::Invalid)
	}

	/// Has the wallet ask the person to sign `transaction` with `account`, and send
	/// it. The answer is what the wallet calls its signature, if it gives one.
	pub(super) async fn send(
		&self,
		account: &PageAccount,
		transaction: &[u8],
	) -> Result<Option<Vec<u8>>, LinkFault> {
		let input = input(&[
			("account", &account.0),
			("transaction", &Uint8Array::from(transaction)),
			("chain", &PAYOUT_CHAIN.into()),
		])?;
		let answers = self.ask(SEND, &input, super::send_fault).await?;
		let sent = list(&answers).and_then(|answers| answers.into_iter().next());
		Ok(sent.and_then(|sent| bytes(&sent, "signature")))
	}

	fn feature(&self, (name, function): Feature) -> Option<(JsValue, Function)> {
		let feature = read(&read(&self.0, "features")?, name)?;
		let function = read(&feature, function)?.dyn_into().ok()?;
		Some((feature, function))
	}

	/// What the wallet answers, whether it takes its time or not. `judge` says what
	/// it means when it throws something with a code and words.
	async fn ask(
		&self,
		feature: Feature,
		with: &Array,
		judge: fn(Option<f64>, &str) -> LinkFault,
	) -> Result<JsValue, LinkFault> {
		let (feature, function) = self.feature(feature).ok_or(LinkFault::Unavailable)?;
		JsFuture::from(ask_wallet(&function, &feature, with))
			.await
			.map_err(|thrown| {
				let code = read(&thrown, "code").and_then(|code| code.as_f64());
				let said = read(&thrown, "message")
					.and_then(|message| message.as_string())
					.or_else(|| thrown.as_string());
				judge(code, &said.unwrap_or_default())
			})
	}
}

impl PageAccount {
	pub(super) fn says(&self) -> Option<AccountSays> {
		Some(AccountSays {
			address: read(&self.0, "address")?.as_string()?,
			chains: texts(&self.0, "chains")?,
			features: texts(&self.0, "features")?,
		})
	}
}

/// What a wallet is given for one answer. Without it, no wallet was asked.
fn input(of: &[(&str, &JsValue)]) -> Result<Array, LinkFault> {
	let input = Object::new();
	for (key, value) in of {
		Reflect::set(&input, &(*key).into(), value).map_err(|_| LinkFault::Unavailable)?;
	}
	Ok(Array::of1(&input))
}

/// What `from` has under `key`, unless it throws or is no object.
fn read(from: &JsValue, key: &str) -> Option<JsValue> {
	Reflect::get(from, &key.into()).ok()
}

/// Everything in a list, unless it throws or is none.
fn list(of: &JsValue) -> Option<Vec<JsValue>> {
	js_sys::try_iter(of).ok()??.collect::<Result<_, _>>().ok()
}

fn texts(from: &JsValue, key: &str) -> Option<Vec<String>> {
	let list = list(&read(from, key)?)?;
	Some(list.iter().filter_map(JsValue::as_string).collect())
}

fn bytes(from: &JsValue, key: &str) -> Option<Vec<u8>> {
	let bytes = read(from, key)?.dyn_into::<Uint8Array>().ok()?;
	Some(bytes.to_vec())
}

fn accounts(of: &JsValue) -> Vec<PageAccount> {
	let accounts = read(of, "accounts").and_then(|accounts| list(&accounts));
	let accounts = accounts.unwrap_or_default().into_iter();
	accounts.map(PageAccount).collect()
}

/// One answer for each text, and Verily asks for one.
fn signed(answers: &JsValue) -> Option<Signed> {
	let answer = list(answers)?.into_iter().next()?;
	Some(Signed {
		text: bytes(&answer, "signedMessage")?,
		signature: bytes(&answer, "signature")?,
	})
}

/// The server's text that `account` has to sign.
pub(super) async fn challenge(account: String) -> Result<String, FnError> {
	call(CreateWalletLinkChallenge {
		wallet_address: account,
	})
	.await
	.map(|challenge| challenge.message)
}

/// Has payouts go to the account from now on.
pub(super) async fn store(proof: PayoutLinkProof) -> Result<(), FnError> {
	call(LinkPayoutWallet {
		wallet_address: proof.address,
		signature: proof.signature,
	})
	.await
	.map(drop)
}
