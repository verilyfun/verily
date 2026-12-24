//! The captures this phone sent, so that it can still sign them after the app
//! closes.
//!
//! A signature says that this app captured the proof on this phone. The server
//! hands a stored proof's window back to the person who opened it, on whichever
//! phone they hold, so the phone checks its own record before it signs. An
//! iPhone needs that most: any of the account's phones could make the signature.

use serde::Deserialize;
use serde::Serialize;

use crate::model::CaptureWindow;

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

	/// One window can have several: a code typed again after a lost answer, say.
	/// Only the server knows which of them it stored.
	fn add(&mut self, challenge: &str, digest_hex: &str) {
		let sent = Sent {
			challenge: challenge.to_owned(),
			digest_hex: digest_hex.to_ascii_lowercase(),
		};
		self.0.retain(|earlier| *earlier != sent);
		self.0.push(sent);
		let extra = self.0.len().saturating_sub(KEPT);
		self.0.drain(..extra);
	}

	fn contains(&self, challenge: &str, digest_hex: &str) -> bool {
		self.0.iter().any(|sent| {
			sent.challenge == challenge && sent.digest_hex.eq_ignore_ascii_case(digest_hex)
		})
	}
}

/// Notes that this phone is sending `digest_hex` as its capture in `window`.
/// Finish this before sending: the app may close at any point after that. A
/// phone that cannot keep the note can still sign until then.
pub async fn remember_sent(window: &CaptureWindow, digest_hex: &str) {
	let mut captures = store::read().await;
	captures.add(&window.challenge, digest_hex);
	store::write(&captures).await;
}

/// Whether this phone captured `digest_hex` in `window`.
pub async fn sent_from_here(window: &CaptureWindow, digest_hex: &str) -> bool {
	store::read().await.contains(&window.challenge, digest_hex)
}

/// The phone's secure storage.
#[cfg(all(feature = "native", target_arch = "wasm32"))]
mod store {
	use leptoskit_plugin_secure_store::Key;
	use leptoskit_plugin_secure_store::guest::SecureStore;

	use super::SentCaptures;

	fn entry() -> Option<(SecureStore, Key<'static>)> {
		let key = Key::new("verily", "sent-captures").ok()?;
		Some((SecureStore::new().ok()?, key))
	}

	pub(super) async fn read() -> SentCaptures {
		let Some((store, key)) = entry() else {
			return SentCaptures::default();
		};
		let stored = store.get(key).await.ok().flatten();
		stored.map_or_else(SentCaptures::default, |bytes| SentCaptures::decode(&bytes))
	}

	pub(super) async fn write(captures: &SentCaptures) {
		if let Some((store, key)) = entry()
			&& let Ok(bytes) = serde_json::to_vec(captures)
		{
			let _ = store.set(key, &bytes).await;
		}
	}
}

/// Only a phone can sign, so nothing here has to outlive the page.
#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
mod store {
	use std::cell::RefCell;
	use std::future::ready;

	use super::SentCaptures;

	thread_local! {
		static SENT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
	}

	pub(super) fn read() -> impl Future<Output = SentCaptures> + Send {
		ready(SENT.with_borrow(|bytes| SentCaptures::decode(bytes)))
	}

	pub(super) fn write(captures: &SentCaptures) -> impl Future<Output = ()> + Send {
		SENT.set(serde_json::to_vec(captures).unwrap_or_default());
		ready(())
	}
}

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

		// The server may have stored either of two sent in one window.
		captures.add("window-a", "cc33");
		assert!(captures.contains("window-a", "aa11"));
		assert!(captures.contains("window-a", "cc33"));
		// Sending the same one again takes no more room.
		captures.add("window-a", "AA11");
		assert_eq!(captures.0.len(), 3);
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
