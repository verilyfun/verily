//! The iPhone's App Attest key: when to reuse it and when to make another.
//!
//! Apple counts the keys one phone attests, and a high count sends its proof
//! to a person. So a key is replaced only once the phone can never sign with
//! it again, such as after the app was deleted. Anything that may pass, like
//! Apple being out of reach, leaves the key where it is.

use verily_api::AppAttestChallengeView;

use super::HostFault;
use super::SigningFault;

/// The key id the phone's Keychain keeps for one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoredKey {
	pub key_id: String,
	/// The server accepted its attestation.
	pub registered: bool,
}

/// The phone's App Attest service and the server's registration, for one
/// account. Where bytes are optional, `None` means the phone can never use
/// that key again.
pub(super) trait AppAttest {
	async fn supported(&self) -> Result<bool, SigningFault>;
	async fn stored(&self) -> Result<Option<StoredKey>, SigningFault>;
	async fn generate(&self) -> Result<String, SigningFault>;
	async fn attest(&self, key_id: &str, hash: [u8; 32]) -> Result<Option<Vec<u8>>, SigningFault>;
	async fn assert(&self, key_id: &str, hash: [u8; 32]) -> Result<Option<Vec<u8>>, SigningFault>;
	async fn mark_registered(&self, key_id: &str) -> Result<(), SigningFault>;
	async fn discard(&self) -> Result<(), SigningFault>;
	async fn challenge(&self) -> Result<AppAttestChallengeView, SigningFault>;
	/// Whether the server took the key.
	async fn register(
		&self,
		challenge_id: String,
		key_id: &str,
		attestation: &[u8],
	) -> Result<bool, SigningFault>;
}

/// Signs `client_data_hash`, and returns the key's id with the assertion.
///
/// Deleting the app destroys the key while the Keychain still names it, so a
/// key the phone can no longer use is replaced once, and signs the same proof.
pub(super) async fn sign(
	phone: &impl AppAttest,
	client_data_hash: [u8; 32],
) -> Result<(String, Vec<u8>), SigningFault> {
	if let Some(key) = phone.stored().await?
		&& key.registered
	{
		if let Some(assertion) = phone.assert(&key.key_id, client_data_hash).await? {
			return Ok((key.key_id, assertion));
		}
		phone.discard().await?;
	}
	let key_id = register(phone).await?;
	let assertion = phone
		.assert(&key_id, client_data_hash)
		.await?
		.ok_or(SigningFault::Failed(HostFault::Rejected))?;
	Ok((key_id, assertion))
}

async fn register(phone: &impl AppAttest) -> Result<String, SigningFault> {
	if !phone.supported().await? {
		return Err(SigningFault::Failed(HostFault::PluginMissing));
	}
	let challenge = phone.challenge().await?;
	let hash = verily_shared::sha256_bytes(challenge.nonce.as_bytes());
	// Apple asks for the same key again when it could not answer last time.
	let mut unfinished = phone.stored().await?.map(|key| key.key_id);
	let (key_id, attestation) = loop {
		let reused = unfinished.take();
		let is_new = reused.is_none();
		let key_id = match reused {
			Some(key_id) => key_id,
			None => phone.generate().await?,
		};
		if let Some(attestation) = phone.attest(&key_id, hash).await? {
			break (key_id, attestation);
		}
		phone.discard().await?;
		if is_new {
			// Sending the proof again starts from another key.
			return Err(SigningFault::Unreachable);
		}
	};
	if !phone
		.register(challenge.challenge_id, &key_id, &attestation)
		.await?
	{
		phone.discard().await?;
		return Err(SigningFault::Failed(HostFault::Rejected));
	}
	phone.mark_registered(&key_id).await?;
	Ok(key_id)
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::cell::RefCell;
	use std::pin::pin;
	use std::task::Context;
	use std::task::Poll;
	use std::task::Waker;

	use super::*;

	/// What the phone does when asked to use a key.
	#[derive(Clone, Copy, PartialEq, Eq)]
	enum Use {
		Works,
		/// The phone no longer has the key.
		Gone,
		/// Apple, or the phone's own service, failed for now.
		Unreachable,
	}

	struct FakePhone {
		stored: RefCell<Option<StoredKey>>,
		made: Cell<usize>,
		challenges: Cell<usize>,
		/// How the key the phone starts with behaves. Keys it makes work.
		old_key: Cell<Use>,
		attesting: Cell<Use>,
		server_takes_it: Cell<bool>,
	}

	impl FakePhone {
		fn new(stored: Option<bool>) -> Self {
			Self {
				stored: RefCell::new(stored.map(|registered| StoredKey {
					key_id: "old".into(),
					registered,
				})),
				made: Cell::new(0),
				challenges: Cell::new(0),
				old_key: Cell::new(Use::Works),
				attesting: Cell::new(Use::Works),
				server_takes_it: Cell::new(true),
			}
		}

		fn sign(&self) -> Result<String, SigningFault> {
			let Poll::Ready(signed) =
				pin!(sign(self, [7; 32])).poll(&mut Context::from_waker(Waker::noop()))
			else {
				panic!("the fake phone answers at once");
			};
			signed.map(|(key_id, _)| key_id)
		}

		fn key(&self) -> Option<StoredKey> {
			self.stored.borrow().clone()
		}

		fn answer(how: Use) -> Result<Option<Vec<u8>>, SigningFault> {
			match how {
				Use::Works => Ok(Some(b"signed".to_vec())),
				Use::Gone => Ok(None),
				Use::Unreachable => Err(SigningFault::Unreachable),
			}
		}

		fn behaviour(&self, key_id: &str) -> Use {
			if key_id == "old" {
				self.old_key.get()
			} else {
				Use::Works
			}
		}
	}

	impl AppAttest for FakePhone {
		async fn supported(&self) -> Result<bool, SigningFault> {
			Ok(true)
		}

		async fn stored(&self) -> Result<Option<StoredKey>, SigningFault> {
			Ok(self.key())
		}

		async fn generate(&self) -> Result<String, SigningFault> {
			self.made.set(self.made.get() + 1);
			let key_id = format!("new{}", self.made.get());
			*self.stored.borrow_mut() = Some(StoredKey {
				key_id: key_id.clone(),
				registered: false,
			});
			Ok(key_id)
		}

		async fn attest(
			&self,
			key_id: &str,
			_hash: [u8; 32],
		) -> Result<Option<Vec<u8>>, SigningFault> {
			match self.attesting.get() {
				Use::Works => Self::answer(self.behaviour(key_id)),
				failing => Self::answer(failing),
			}
		}

		async fn assert(
			&self,
			key_id: &str,
			_hash: [u8; 32],
		) -> Result<Option<Vec<u8>>, SigningFault> {
			Self::answer(self.behaviour(key_id))
		}

		async fn mark_registered(&self, key_id: &str) -> Result<(), SigningFault> {
			*self.stored.borrow_mut() = Some(StoredKey {
				key_id: key_id.to_owned(),
				registered: true,
			});
			Ok(())
		}

		async fn discard(&self) -> Result<(), SigningFault> {
			*self.stored.borrow_mut() = None;
			Ok(())
		}

		async fn challenge(&self) -> Result<AppAttestChallengeView, SigningFault> {
			self.challenges.set(self.challenges.get() + 1);
			Ok(AppAttestChallengeView {
				challenge_id: "challenge".into(),
				nonce: "nonce".into(),
			})
		}

		async fn register(
			&self,
			_challenge_id: String,
			_key_id: &str,
			_attestation: &[u8],
		) -> Result<bool, SigningFault> {
			Ok(self.server_takes_it.get())
		}
	}

	#[test]
	fn one_key_signs_every_capture() {
		let phone = FakePhone::new(None);
		for _ in 0..3 {
			assert_eq!(phone.sign().unwrap(), "new1");
		}
		assert_eq!((phone.made.get(), phone.challenges.get()), (1, 1));
	}

	#[test]
	fn a_passing_failure_keeps_the_key() {
		let phone = FakePhone::new(Some(true));
		phone.old_key.set(Use::Unreachable);
		assert_eq!(phone.sign(), Err(SigningFault::Unreachable));
		assert_eq!((phone.made.get(), phone.challenges.get()), (0, 0));

		phone.old_key.set(Use::Works);
		assert_eq!(phone.sign().unwrap(), "old");
	}

	#[test]
	fn a_key_the_phone_lost_is_replaced_and_signs_the_same_proof() {
		let phone = FakePhone::new(Some(true));
		phone.old_key.set(Use::Gone);
		assert_eq!(phone.sign().unwrap(), "new1");
		assert!(phone.key().unwrap().registered);
		assert_eq!((phone.made.get(), phone.challenges.get()), (1, 1));
	}

	#[test]
	fn a_key_apple_could_not_attest_yet_is_tried_again() {
		let phone = FakePhone::new(None);
		phone.attesting.set(Use::Unreachable);
		for _ in 0..3 {
			assert_eq!(phone.sign(), Err(SigningFault::Unreachable));
		}
		phone.attesting.set(Use::Works);
		assert_eq!(phone.sign().unwrap(), "new1");
		assert_eq!(phone.made.get(), 1);

		// One Apple already attested, or refuses, makes way for a new key.
		let phone = FakePhone::new(Some(false));
		phone.old_key.set(Use::Gone);
		assert_eq!(phone.sign().unwrap(), "new1");
	}

	#[test]
	fn a_refused_new_key_is_dropped_without_making_another() {
		// Apple refused it, so the same proof can wait for another key.
		let phone = FakePhone::new(None);
		phone.attesting.set(Use::Gone);
		assert_eq!(phone.sign(), Err(SigningFault::Unreachable));
		assert_eq!((phone.key(), phone.made.get()), (None, 1));

		// Verily refused it, and would refuse the next one too.
		let phone = FakePhone::new(None);
		phone.server_takes_it.set(false);
		assert_eq!(phone.sign(), Err(SigningFault::Failed(HostFault::Rejected)));
		assert_eq!((phone.key(), phone.made.get()), (None, 1));
	}
}
