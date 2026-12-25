//! Whether the network and the keys this server was configured with are the
//! right ones.
//!
//! A Solana gateway stays closed until [`Rewards::check_solana`] has passed:
//! no reward can be funded and nothing is paid out. Otherwise a creator could
//! lock money for a reward that Verily can never release.

use crate::chain::ChainFailure;
use crate::config::Rewards;
use crate::custody::{CustodyError, CustodySigner};
use crate::gateway::Gateway;

/// Why rewards stay closed. The message never holds an address, a key or what
/// a provider answered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StartupFailure {
	/// Something didn't answer, which may pass by itself.
	#[error("{0}")]
	Unreachable(String),
	/// Something answered and isn't what this server was configured for.
	/// Someone has to correct it.
	#[error("{0}")]
	Misconfigured(String),
}

impl Rewards {
	/// Checks the signing keys, the network, the escrow program and the reward
	/// token, and opens the Solana gateway once all of them are right.
	///
	/// The other gateways have nothing to check.
	///
	/// # Errors
	///
	/// The first check that failed. The gateway stays closed.
	pub async fn check_solana(&self) -> Result<(), StartupFailure> {
		let Gateway::Solana(gateway) = &self.gateway else {
			return Ok(());
		};
		let signers = self.signers().ok_or_else(|| {
			StartupFailure::Misconfigured("no key is configured that can release a payout".into())
		})?;
		prove("arbiter", &signers.arbiter).await?;
		prove("fee payer", &signers.fee_payer).await?;
		gateway.verify_identity().await.map_err(|failure| match failure {
			ChainFailure::Identity => StartupFailure::Misconfigured(
				"the Solana endpoint serves another cluster, or the escrow program or the reward token isn't there"
					.into(),
			),
			ChainFailure::RpcInvalid => StartupFailure::Unreachable(
				"the Solana endpoint gave an answer that can't be read".into(),
			),
			ChainFailure::Unavailable | ChainFailure::RpcUnavailable => {
				StartupFailure::Unreachable("the Solana endpoint didn't answer".into())
			}
		})
	}
}

async fn prove(role: &str, signer: &CustodySigner) -> Result<(), StartupFailure> {
	signer.prove_signing_power().await.map_err(|error| {
		let message = format!("the {role}'s key: {error}");
		match error {
			CustodyError::Unavailable => StartupFailure::Unreachable(message),
			CustodyError::InvalidConfig(_) | CustodyError::InvalidSignature => {
				StartupFailure::Misconfigured(message)
			}
		}
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;
	use solana_kit_core::crypto::Keypair;

	use super::*;
	use crate::config::{
		DEVNET_GENESIS, DEVNET_USDC_MINT, ESCROW_PROGRAM_ID, MAINNET_GENESIS, RunMode,
		secrets_from_pairs,
	};

	/// What the endpoint has, next to the genesis hash it reports.
	#[derive(Clone, Copy)]
	struct Network {
		genesis: &'static str,
		program: bool,
		executable: bool,
		mint_owner: &'static str,
	}

	const DEVNET: Network = Network {
		genesis: DEVNET_GENESIS,
		program: true,
		executable: true,
		mint_owner: "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
	};

	fn answer(network: Network, request: &str) -> String {
		let request: serde_json::Value = serde_json::from_str(request).unwrap();
		let account = |owner: &str, executable: bool, data: &[u8]| {
			use base64::Engine;
			json!({
				"executable": executable,
				"lamports": 1,
				"owner": owner,
				"rentEpoch": 0,
				"space": data.len(),
				"data": [base64::engine::general_purpose::STANDARD.encode(data), "base64"],
			})
		};
		let result = if request["method"] == "getGenesisHash" {
			json!(network.genesis)
		} else {
			let value = if request["params"][0] == ESCROW_PROGRAM_ID {
				if network.program {
					account(
						"BPFLoaderUpgradeab1e11111111111111111111111",
						network.executable,
						&[0],
					)
				} else {
					json!(null)
				}
			} else {
				assert_eq!(request["params"][0], DEVNET_USDC_MINT);
				let mut mint = [0; 82];
				mint[44] = 6;
				mint[45] = 1;
				account(network.mint_owner, false, &mint)
			};
			json!({"context": {"slot": 1}, "value": value})
		};
		json!({"jsonrpc": "2.0", "id": request["id"], "result": result}).to_string()
	}

	fn rewards(endpoint: &str, with_key: bool) -> Rewards {
		let key = Keypair::from_seed(&[7; 32]);
		let arbiter = key.address().to_string();
		let mut bytes = vec![7_u8; 32];
		bytes.extend_from_slice(key.address().as_bytes());
		let keypair = serde_json::to_string(&bytes).unwrap();
		let mut pairs = vec![
			("VERILY_REWARD_ESCROW_MODE", "solana"),
			("VERILY_REWARD_CLUSTER", "devnet"),
			("VERILY_REWARD_SOLANA_RPC_URL", endpoint),
			("VERILY_REWARD_ARBITER_ADDRESS", &arbiter),
		];
		if with_key {
			pairs.push(("VERILY_REWARD_ARBITER_KEYPAIR", &keypair));
		}
		Rewards::from_secrets(&secrets_from_pairs(pairs), RunMode::Test).unwrap()
	}

	#[tokio::test]
	async fn rewards_open_once_the_network_and_the_keys_are_the_configured_ones() {
		let endpoint = crate::stub::serve(|_, body| (200, answer(DEVNET, body)));
		let rewards = rewards(&endpoint, true);
		assert!(!rewards.chain_ready());
		rewards.check_solana().await.unwrap();
		assert!(rewards.chain_ready());
	}

	#[tokio::test]
	async fn rewards_stay_closed_on_another_network_or_without_a_key() {
		for network in [
			Network {
				genesis: MAINNET_GENESIS,
				..DEVNET
			},
			Network {
				program: false,
				..DEVNET
			},
			Network {
				executable: false,
				..DEVNET
			},
			Network {
				mint_owner: "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
				..DEVNET
			},
		] {
			let endpoint = crate::stub::serve(move |_, body| (200, answer(network, body)));
			let rewards = rewards(&endpoint, true);
			assert!(matches!(
				rewards.check_solana().await,
				Err(StartupFailure::Misconfigured(_))
			));
			assert!(!rewards.chain_ready());
		}
		let endpoint = crate::stub::serve(|_, body| (200, answer(DEVNET, body)));
		let rewards = rewards(&endpoint, false);
		assert!(matches!(
			rewards.check_solana().await,
			Err(StartupFailure::Misconfigured(_))
		));
		assert!(!rewards.chain_ready());
	}

	#[tokio::test]
	async fn a_network_that_does_not_answer_is_not_called_a_wrong_setting() {
		for (status, body) in [(503, "{}"), (200, "not json"), (200, "{}")] {
			let endpoint = crate::stub::serve(move |_, _| (status, body.to_owned()));
			let rewards = rewards(&endpoint, true);
			let failure = rewards.check_solana().await.unwrap_err();
			assert!(
				matches!(failure, StartupFailure::Unreachable(_)),
				"{status} {body}: {failure}"
			);
			assert!(!failure.to_string().contains("127.0.0.1"));
			assert!(!rewards.chain_ready());
		}
	}
}
