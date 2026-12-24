//! Phones for tests: they hold a real key and produce the same bytes an
//! iPhone or an Android phone does, under roots only the tests trust.

#![allow(dead_code, reason = "each test binary uses its own part")]

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use chrono::Utc;
use leptoskit_auth::Account;
use leptoskit_db::Db;
use leptoskit_db::Id;
use p256::ecdsa::Signature;
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::Signer as _;
use rand::rngs::OsRng;
use sha2::Digest as _;
use sha2::Sha256;
use verily_api::AgentConfirmation;
use verily_api::PhoneApproval;
use verily_backend::schema::NewAppAttestKeyRow;
use verily_shared::agent_approval_key_challenge;
use verily_shared::agent_approval_manifest;
use verily_verification::ProviderFuture;
use verily_verification::app_attest::AppAttestEnvironment;
use verily_verification::app_attest::AppAttestPolicy;
use verily_verification::app_attest::AppAttestVerifier;
use verily_verification::asn1::X509Certificate;
use verily_verification::key_attestation::AndroidKeyAttestationVerifier;
use verily_verification::key_attestation::AttestationStatusList;
use verily_verification::key_attestation::AttestationStatusSource;
use verily_verification::key_attestation::AttestationStatusUnavailable;
use verily_verification::key_attestation::KeyAttestationPolicy;

const TEAM: &str = "TESTTEAM00";
const BUNDLE: &str = "fun.verily.app";

/// What a phone signs for `confirmation`.
pub fn manifest(confirmation: &AgentConfirmation) -> Vec<u8> {
	agent_approval_manifest(
		&confirmation.request_id,
		&confirmation.challenge,
		&confirmation.change_json,
	)
	.unwrap()
}

/// An iPhone whose App Attest key is registered to one account.
pub struct IPhone {
	key: SigningKey,
	key_id: Vec<u8>,
	counter: u32,
}

impl IPhone {
	pub fn verifier() -> Arc<AppAttestVerifier> {
		Arc::new(AppAttestVerifier::new(AppAttestPolicy::with_environment(
			TEAM,
			BUNDLE,
			AppAttestEnvironment::Development,
		)))
	}

	/// A phone nobody has registered.
	pub fn unregistered() -> Self {
		let key = SigningKey::random(&mut OsRng);
		let key_id = Sha256::digest(public(&key)).to_vec();
		Self {
			key,
			key_id,
			counter: 0,
		}
	}

	pub async fn registered(db: &Db, account: Id<Account>) -> Self {
		let phone = Self::unregistered();
		NewAppAttestKeyRow {
			account_id: account,
			key_id_hash: verily_shared::sha256_hex(&phone.key_id),
			public_key_b64: STANDARD.encode(public(&phone.key)),
			sign_count: 0,
			receipt_b64: None,
			receipt_not_before: None,
			receipt_refresh_after: None,
			receipt_expires_at: None,
			risk_metric: None,
			revoked_at: None,
		}
		.insert(&db.system("register a test iPhone"))
		.await
		.unwrap();
		phone
	}

	pub fn confirm(&mut self, confirmation: &AgentConfirmation) -> PhoneApproval {
		self.sign(&manifest(confirmation))
	}

	/// Signs any bytes, as the phone would for something else entirely.
	pub fn sign(&mut self, client_data: &[u8]) -> PhoneApproval {
		self.counter += 1;
		let mut authenticator = Sha256::digest(format!("{TEAM}.{BUNDLE}")).to_vec();
		authenticator.push(0);
		authenticator.extend(self.counter.to_be_bytes());
		let mut nonce = Sha256::new();
		nonce.update(&authenticator);
		nonce.update(Sha256::digest(client_data));
		let signature: Signature = self.key.sign(&nonce.finalize());
		// A CBOR map of two text keys to byte strings.
		let mut assertion = vec![0xa2];
		cbor_entry(&mut assertion, "signature", signature.to_der().as_bytes());
		cbor_entry(&mut assertion, "authenticatorData", &authenticator);
		PhoneApproval::Ios {
			key_id: STANDARD.encode(&self.key_id),
			assertion: STANDARD.encode(assertion),
		}
	}
}

fn cbor_entry(out: &mut Vec<u8>, key: &str, value: &[u8]) {
	assert!(key.len() < 24 && (24..256).contains(&value.len()));
	out.push(0x60 | u8::try_from(key.len()).unwrap());
	out.extend(key.as_bytes());
	out.extend([0x58, u8::try_from(value.len()).unwrap()]);
	out.extend(value);
}

/// The maker of test Android phones: a root and the batch key it certified.
pub struct AndroidMaker {
	root: SigningKey,
	batch: SigningKey,
	pub revoked: Arc<RevokedKeys>,
}

/// The maker's list of revoked keys. Like Google's, a server that has just
/// started doesn't have it yet, and verifying a phone never fetches it.
#[derive(Default)]
pub struct RevokedKeys {
	pub unreachable: AtomicBool,
	fetched: Mutex<Option<AttestationStatusList>>,
}

impl AttestationStatusSource for RevokedKeys {
	fn status_at(
		&self,
		_now: DateTime<Utc>,
	) -> Result<AttestationStatusList, AttestationStatusUnavailable> {
		let fetched = self.fetched.lock().unwrap();
		fetched
			.clone()
			.ok_or_else(|| AttestationStatusUnavailable("not fetched".to_owned()))
	}

	fn refresh(&self, _now: DateTime<Utc>) -> ProviderFuture<'_, ()> {
		let reachable = !self.unreachable.load(Ordering::Relaxed);
		*self.fetched.lock().unwrap() = reachable.then(AttestationStatusList::default);
		Box::pin(std::future::ready(()))
	}
}

/// What an Android phone says about itself in a key's certificate.
#[derive(Clone, Copy)]
pub struct AndroidPhone {
	/// A bootloader that was never unlocked.
	pub locked: bool,
	/// Signed with Verily's release key.
	pub genuine_app: bool,
}

impl AndroidPhone {
	pub const TRUSTED: Self = Self {
		locked: true,
		genuine_app: true,
	};
}

const RELEASE_DIGEST: [u8; 32] = [0x5a; 32];

impl AndroidMaker {
	pub fn new() -> Self {
		Self {
			root: SigningKey::random(&mut OsRng),
			batch: SigningKey::random(&mut OsRng),
			revoked: Arc::default(),
		}
	}

	pub fn verifier(&self) -> Arc<AndroidKeyAttestationVerifier> {
		let root = X509Certificate::parse(&self.root_certificate()).unwrap();
		let digests = HashSet::from(["5a".repeat(RELEASE_DIGEST.len())]);
		Arc::new(
			AndroidKeyAttestationVerifier::new(
				KeyAttestationPolicy::new(digests),
				self.revoked.clone(),
			)
			.with_trust_anchors(vec![root]),
		)
	}

	pub fn confirm(&self, phone: AndroidPhone, confirmation: &AgentConfirmation) -> PhoneApproval {
		let challenge =
			agent_approval_key_challenge(&confirmation.request_id, &confirmation.challenge)
				.unwrap();
		self.sign(phone, &challenge, &manifest(confirmation))
	}

	/// Makes a fresh key attested with `challenge` and signs `message` with it.
	pub fn sign(&self, phone: AndroidPhone, challenge: &[u8], message: &[u8]) -> PhoneApproval {
		let key = SigningKey::random(&mut OsRng);
		let extension = key_description(phone, challenge);
		let leaf = certificate("Verily key", &key, "Batch", &self.batch, Some(&extension));
		let signature: Signature = key.sign(message);
		PhoneApproval::Android {
			certificate_chain: [leaf, self.batch_certificate(), self.root_certificate()]
				.iter()
				.map(|certificate| STANDARD.encode(certificate))
				.collect(),
			signature: STANDARD.encode(signature.to_bytes()),
			integrity_token: None,
		}
	}

	fn root_certificate(&self) -> Vec<u8> {
		certificate("Test root", &self.root, "Test root", &self.root, None)
	}

	fn batch_certificate(&self) -> Vec<u8> {
		certificate("Batch", &self.batch, "Test root", &self.root, None)
	}
}

fn public(key: &SigningKey) -> Vec<u8> {
	key.verifying_key()
		.to_encoded_point(false)
		.as_bytes()
		.to_vec()
}

// --- Just enough DER to write a certificate ---

const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTETS: u8 = 0x04;
const OID: u8 = 0x06;
const ENUMERATED: u8 = 0x0a;
const UTF8: u8 = 0x0c;
const TIME: u8 = 0x18;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;

const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const EC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
/// 1.3.6.1.4.1.11129.2.1.17
const KEY_DESCRIPTION: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0xd6, 0x79, 0x02, 0x01, 0x11];

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
	let mut out = vec![tag];
	length(&mut out, content.len());
	out.extend(content);
	out
}

fn length(out: &mut Vec<u8>, length: usize) {
	if let Ok(short @ 0..=0x7f) = u8::try_from(length) {
		out.push(short);
	} else {
		out.push(0x82);
		out.extend(u16::try_from(length).unwrap().to_be_bytes());
	}
}

fn sequence(parts: &[Vec<u8>]) -> Vec<u8> {
	der(SEQUENCE, &parts.concat())
}

/// An explicit context tag, in the long form above 30.
fn tagged(tag: u16, content: &[u8]) -> Vec<u8> {
	let mut out = if tag <= 30 {
		vec![0xa0 | u8::try_from(tag).unwrap()]
	} else {
		vec![
			0xbf,
			0x80 | u8::try_from(tag >> 7).unwrap(),
			u8::try_from(tag & 0x7f).unwrap(),
		]
	};
	length(&mut out, content.len());
	out.extend(content);
	out
}

fn bits(content: &[u8]) -> Vec<u8> {
	der(BIT_STRING, &[&[0], content].concat())
}

fn certificate(
	subject: &str,
	key: &SigningKey,
	issuer: &str,
	issuer_key: &SigningKey,
	extension: Option<&[u8]>,
) -> Vec<u8> {
	let named = |name: &str| {
		let attribute = sequence(&[der(OID, COMMON_NAME), der(UTF8, name.as_bytes())]);
		sequence(&[der(SET, &attribute)])
	};
	let algorithm = sequence(&[der(OID, ECDSA_SHA256)]);
	let mut fields = vec![
		tagged(0, &der(INTEGER, &[2])),
		der(INTEGER, &[1]),
		algorithm.clone(),
		named(issuer),
		sequence(&[der(TIME, b"20200101000000Z"), der(TIME, b"20990101000000Z")]),
		named(subject),
		sequence(&[
			sequence(&[der(OID, EC_KEY), der(OID, P256)]),
			bits(&public(key)),
		]),
	];
	if let Some(extension) = extension {
		let extension = sequence(&[der(OID, KEY_DESCRIPTION), der(OCTETS, extension)]);
		fields.push(tagged(3, &sequence(&[extension])));
	}
	let body = sequence(&fields);
	let signature: Signature = issuer_key.sign(&body);
	sequence(&[body, algorithm, bits(signature.to_der().as_bytes())])
}

fn key_description(phone: AndroidPhone, challenge: &[u8]) -> Vec<u8> {
	let digest = if phone.genuine_app {
		RELEASE_DIGEST
	} else {
		[0x11; 32]
	};
	let package = sequence(&[der(OCTETS, BUNDLE.as_bytes()), der(INTEGER, &[1])]);
	let application = sequence(&[der(SET, &package), der(SET, &der(OCTETS, &digest))]);
	let patch = chrono::Utc::now().format("%Y%m").to_string();
	let patch: u32 = patch.parse().unwrap();
	let boot = sequence(&[
		der(OCTETS, &[0; 32]),
		der(0x01, &[if phone.locked { 0xff } else { 0 }]),
		der(ENUMERATED, &[if phone.locked { 0 } else { 2 }]),
	]);
	sequence(&[
		der(INTEGER, &[4]),
		der(ENUMERATED, &[1]),
		der(INTEGER, &[4]),
		der(ENUMERATED, &[1]),
		der(OCTETS, challenge),
		der(OCTETS, &[]),
		sequence(&[tagged(709, &der(OCTETS, &application))]),
		sequence(&[
			tagged(1, &der(SET, &der(INTEGER, &[2]))),
			tagged(2, &der(INTEGER, &[3])),
			tagged(3, &der(INTEGER, &[1, 0])),
			tagged(10, &der(INTEGER, &[1])),
			tagged(702, &der(INTEGER, &[0])),
			tagged(704, &boot),
			tagged(706, &der(INTEGER, &patch.to_be_bytes())),
		]),
	])
}
