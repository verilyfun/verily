//! The captures this phone sent, so that it can still sign them after the app
//! closes.
//!
//! A signature says that this app captured the proof on this phone. The server
//! hands a stored proof's window back to the person who opened it, on whichever
//! phone they hold, so the phone checks its own record before it signs. An
//! iPhone needs that most: any of the account's phones could make the signature.

use serde::Deserialize;
use serde::Serialize;

/// Older captures make way, which keeps the record within one secure entry.
const KEPT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Sent {
	challenge: String,
	digest_hex: String,
}

/// Newest last.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SentCaptures(Vec<Sent>);

impl SentCaptures {
	/// A record that does not read back vouches for nothing.
	fn decode(bytes: &[u8]) -> Self {
		serde_json::from_slice(bytes).unwrap_or_default()
	}

	fn add(&mut self, challenge: &str, digest_hex: &str) {
		self.0.retain(|sent| sent.challenge != challenge);
		self.0.push(Sent {
			challenge: challenge.to_owned(),
			digest_hex: digest_hex.to_owned(),
		});
		let extra = self.0.len().saturating_sub(KEPT);
		self.0.drain(..extra);
	}

	fn contains(&self, challenge: &str, digest_hex: &str) -> bool {
		self.0.iter().any(|sent| {
			sent.challenge == challenge && sent.digest_hex.eq_ignore_ascii_case(digest_hex)
		})
	}
}

#[cfg(all(feature = "native", target_arch = "wasm32"))]
mod store {
	use leptoskit_plugin_secure_store::Key;
	use leptoskit_plugin_secure_store::guest::SecureStore;

	use super::SentCaptures;
	use crate::model::CaptureWindow;

	fn key() -> Option<Key<'static>> {
		Key::new("verily", "sent-captures").ok()
	}

	async fn read(store: SecureStore, key: Key<'_>) -> SentCaptures {
		let stored = store.get(key).await.ok().flatten();
		stored.map_or_else(SentCaptures::default, |bytes| SentCaptures::decode(&bytes))
	}

	/// A phone that cannot keep the record can still sign until the app closes.
	pub(in crate::host) async fn remember(window: &CaptureWindow, digest_hex: &str) {
		let (Ok(store), Some(key)) = (SecureStore::new(), key()) else {
			return;
		};
		let mut captures = read(store, key).await;
		captures.add(&window.challenge, digest_hex);
		if let Ok(bytes) = serde_json::to_vec(&captures) {
			let _ = store.set(key, &bytes).await;
		}
	}

	pub(in crate::host) async fn contains(window: &CaptureWindow, digest_hex: &str) -> bool {
		let (Ok(store), Some(key)) = (SecureStore::new(), key()) else {
			return false;
		};
		read(store, key)
			.await
			.contains(&window.challenge, digest_hex)
	}
}

#[cfg(all(feature = "native", target_arch = "wasm32"))]
pub(super) use store::contains;
#[cfg(all(feature = "native", target_arch = "wasm32"))]
pub(super) use store::remember;

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_the_exact_capture_this_phone_sent_is_recognised() {
		let mut captures = SentCaptures::default();
		captures.add("window-a", "aa11");
		captures.add("window-b", "bb22");
		assert!(captures.contains("window-a", "AA11"));
		// Another phone's proof in this phone's window, or the reverse.
		assert!(!captures.contains("window-a", "bb22"));
		assert!(!captures.contains("window-c", "aa11"));

		// Sending again in the same window replaces what it sent before.
		captures.add("window-a", "cc33");
		assert!(!captures.contains("window-a", "aa11"));
		assert!(captures.contains("window-a", "cc33"));
	}

	#[test]
	fn the_record_stays_within_one_secure_entry() {
		let mut captures = SentCaptures::default();
		let challenge = |index: usize| format!("{index:043}");
		for index in 0..20 {
			captures.add(&challenge(index), &"a".repeat(64));
		}
		let bytes = serde_json::to_vec(&captures).unwrap();
		assert!(bytes.len() <= 2048, "{}", bytes.len());
		let read = SentCaptures::decode(&bytes);
		assert_eq!(read, captures);
		assert!(!read.contains(&challenge(11), &"a".repeat(64)));
		assert!(read.contains(&challenge(12), &"a".repeat(64)));
		assert_eq!(SentCaptures::decode(b"not json"), SentCaptures::default());
	}
}
