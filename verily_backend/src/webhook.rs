//! Partner webhook credentials. The database holds a version and a public
//! key fingerprint so a misconfigured worker cannot silently change secrets.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use chrono::Duration;
use hmac::Hmac;
use hmac::Mac;
use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use sha2::Digest;
use sha2::Sha256;
use verily_api::SigningSecretState;
use verily_verification::asn1::hex_lower;

use crate::schema::VerilyAppRow;

pub(crate) const OVERLAP: Duration = Duration::hours(24);

#[derive(PartialEq, Eq)]
pub(crate) enum WebhookIdentity<'a> {
	Legacy(&'a str),
	Derived { key_id: &'a str, version: i64 },
}

impl VerilyAppRow {
	/// The predecessor may be cleaned up during a call. Only the current
	/// credential identifies the App that received the request.
	pub(crate) fn webhook_identity(&self) -> Option<WebhookIdentity<'_>> {
		match (self.webhook_secret_version, self.webhook_key_id.as_deref()) {
			(0, None) if self.webhook_secret_rotated_at.is_none() => self
				.legacy_webhook_secret
				.as_deref()
				.filter(|key| !key.trim().is_empty())
				.map(WebhookIdentity::Legacy),
			(version, Some(key_id)) if version > 0 && !key_id.is_empty() => {
				Some(WebhookIdentity::Derived { key_id, version })
			}
			_ => None,
		}
	}

	pub(crate) fn same_webhook_target(&self, sent: &Self) -> bool {
		self.active
			&& self.id == sent.id
			&& self.owner_id == sent.owner_id
			&& self.webhook_url.is_some()
			&& self.webhook_url == sent.webhook_url
			&& self
				.webhook_identity()
				.is_some_and(|current| Some(current) == sent.webhook_identity())
	}
}

pub(crate) struct WebhookMaster {
	bytes: Vec<u8>,
	pub id: String,
}

impl WebhookMaster {
	pub const ENV: &'static str = "VERILY_WEBHOOK_SIGNING_MASTER_KEY";
	const DEVELOPMENT_KEY: &'static [u8] = b"verily-local-only-webhook-master";
	// Decoded public default from [profiles.test] in monosecret.toml.
	const TEST_KEY: &'static [u8] = b"public-test-only-webhook-key-000";

	pub fn configured(value: Option<&str>, production: bool) -> Result<Self, &'static str> {
		let Some(value) = value else {
			return if production {
				Err("missing VERILY_WEBHOOK_SIGNING_MASTER_KEY")
			} else {
				Ok(Self::development())
			};
		};
		let bytes = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
			.iter()
			.find_map(|engine| engine.decode(value.trim()).ok())
			.filter(|key| key.len() >= 32)
			.ok_or("VERILY_WEBHOOK_SIGNING_MASTER_KEY must encode at least 32 bytes in base64")?;
		if production && (bytes == Self::DEVELOPMENT_KEY || bytes == Self::TEST_KEY) {
			return Err("VERILY_WEBHOOK_SIGNING_MASTER_KEY must not use a public default");
		}
		Ok(Self::new(bytes))
	}

	pub fn development() -> Self {
		Self::new(Self::DEVELOPMENT_KEY.to_vec())
	}

	fn new(bytes: Vec<u8>) -> Self {
		let id = hex_lower(&Sha256::digest(&bytes));
		Self { bytes, id }
	}

	pub fn derive(&self, app: Id<VerilyAppRow>, version: i64) -> String {
		let mut mac =
			Hmac::<Sha256>::new_from_slice(&self.bytes).expect("HMAC accepts any key size");
		mac.update(format!("verily-webhook-secret-v1|{app}|{version}").as_bytes());
		format!(
			"whsec_{}",
			URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
		)
	}

	/// What the App's page offers and what a rotation allows both follow this.
	pub fn secret_state(&self, app: &VerilyAppRow) -> SigningSecretState {
		// An App gets its first secret only if nothing says that it had one before.
		let first = app.webhook_secret_version == 0
			&& app.webhook_key_id.is_none()
			&& app.webhook_secret_rotated_at.is_none()
			&& app.legacy_webhook_secret.is_none();
		if first {
			SigningSecretState::NotIssued
		} else if self.keys(app).is_ok() {
			SigningSecretState::Signs
		} else {
			SigningSecretState::Unavailable
		}
	}

	pub fn keys(&self, app: &VerilyAppRow) -> Result<WebhookKeys, &'static str> {
		let version = match app.webhook_identity() {
			Some(WebhookIdentity::Legacy(key)) => return Ok(WebhookKeys::single(key)),
			Some(WebhookIdentity::Derived { key_id, version }) if key_id == self.id => version,
			Some(WebhookIdentity::Derived { .. }) => return Err("webhook_key_mismatch"),
			None => return Err("webhook_secret_missing"),
		};

		// The only predecessor of version one is an upgraded stored secret.
		// Cleanup can remove it once the overlap has expired.
		let previous = app.webhook_secret_rotated_at.and_then(|rotated| {
			let key = if version == 1 {
				app.legacy_webhook_secret
					.as_ref()
					.filter(|key| !key.trim().is_empty())?
					.clone()
			} else {
				self.derive(app.id, version - 1)
			};
			Some((key, rotated))
		});
		Ok(WebhookKeys {
			current: self.derive(app.id, version),
			previous,
		})
	}
}

pub(crate) struct WebhookKeys {
	pub current: String,
	previous: Option<(String, Timestamp)>,
}

impl WebhookKeys {
	pub fn single(secret: &str) -> Self {
		Self {
			current: secret.to_owned(),
			previous: None,
		}
	}

	/// Evaluate the deadline at signing time, after DNS resolution.
	pub fn previous_at(&self, now: Timestamp) -> Option<&str> {
		let (key, rotated) = self.previous.as_ref()?;
		((Duration::zero()..OVERLAP).contains(&(now - *rotated))).then_some(key)
	}

	/// When the previous secret stops signing, while it still does.
	pub fn previous_until(&self, now: Timestamp) -> Option<Timestamp> {
		self.previous_at(now)?;
		self.previous
			.as_ref()
			.map(|(_, rotated)| *rotated + OVERLAP)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn public_defaults_are_only_allowed_outside_production() {
		let development = WebhookMaster::development();
		for key in [development.bytes.as_slice(), WebhookMaster::TEST_KEY] {
			for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
				let encoded = format!(" {}\n", engine.encode(key));
				assert!(WebhookMaster::configured(Some(&encoded), true).is_err());
				let master = WebhookMaster::configured(Some(&encoded), false).unwrap();
				assert!(master.bytes == key);
			}
		}
	}

	#[test]
	fn production_accepts_non_default_keys_in_all_supported_encodings() {
		let key = [0xfb; 32];
		for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
			let encoded = engine.encode(key);
			let master = WebhookMaster::configured(Some(&encoded), true).unwrap();
			assert!(master.bytes == key);
		}
	}

	#[test]
	fn in_flight_pull_is_bound_to_the_endpoint_and_current_credential() {
		let now = chrono::Utc::now();
		let app = || VerilyAppRow {
			id: Id::from_uuid(uuid::Uuid::from_u128(1)),
			owner_id: Id::from_uuid(uuid::Uuid::from_u128(2)),
			name: "Partner".into(),
			slug: "partner".into(),
			webhook_url: Some("https://partner.example/check".into()),
			legacy_webhook_secret: Some("whsec_old".into()),
			webhook_secret_version: 0,
			webhook_secret_rotated_at: None,
			webhook_key_id: None,
			active: true,
			rate_window_started_at: None,
			rate_window_count: 0,
			created_at: now,
			updated_at: now,
		};
		let mut sent = app();
		let mut current = app();
		assert!(current.same_webhook_target(&sent));
		current.legacy_webhook_secret = Some("whsec_changed".into());
		assert!(!current.same_webhook_target(&sent));

		current.legacy_webhook_secret = None;
		for row in [&mut sent, &mut current] {
			row.webhook_secret_version = 1;
			row.webhook_key_id = Some("a".repeat(64));
			row.webhook_secret_rotated_at = Some(now - OVERLAP);
		}
		// Expired predecessor cleanup does not change the current signer.
		assert!(current.same_webhook_target(&sent));
		current.webhook_secret_version = 2;
		assert!(!current.same_webhook_target(&sent));
		current.webhook_secret_version = 1;
		current.webhook_key_id = Some("b".repeat(64));
		assert!(!current.same_webhook_target(&sent));
		current.webhook_key_id.clone_from(&sent.webhook_key_id);
		current.webhook_url = Some("https://partner.example/replaced".into());
		assert!(!current.same_webhook_target(&sent));
	}
}
