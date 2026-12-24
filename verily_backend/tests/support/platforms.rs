//! Stand-ins for Apple and Google: certificate authorities that issue what a
//! phone would send, and services that answer as Apple's and Google's do.
//!
//! Nothing here is trusted by default. A test installs these roots and fakes
//! on its own backend, and everything between them and the database is the
//! code production runs.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::DateTime;
use chrono::Datelike;
use chrono::Duration;
use chrono::SecondsFormat;
use chrono::Utc;
use ciborium::Value as Cbor;
use p256::ecdsa::Signature;
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::Signer;
use serde_json::json;
use verily_shared::sha256_bytes;
use verily_verification::ProviderFuture;
use verily_verification::app_attest::APP_ATTEST_NONCE_EXTENSION_OID;
use verily_verification::app_attest::AppAttestPolicy;
use verily_verification::app_attest::AppAttestReceiptVerifier;
use verily_verification::app_attest::AppAttestVerifier;
use verily_verification::app_attest::AppleDeviceBits;
use verily_verification::app_attest::AppleDeviceService;
use verily_verification::app_attest::AppleDeviceUnavailable;
use verily_verification::app_attest::VERILY_IOS_BUNDLE_ID;
use verily_verification::asn1::X509Certificate;
use verily_verification::asn1::hex_lower;
use verily_verification::asn1::oid;
use verily_verification::asn1::parse_der;
use verily_verification::key_attestation::AndroidKeyAttestationVerifier;
use verily_verification::key_attestation::AttestationStatusList;
use verily_verification::key_attestation::AttestationStatusSource;
use verily_verification::key_attestation::AttestationStatusUnavailable;
use verily_verification::key_attestation::KEY_ATTESTATION_EXTENSION_OID;
use verily_verification::key_attestation::KeyAttestationPolicy;
use verily_verification::key_attestation::VERILY_ANDROID_PACKAGE_NAME;
use verily_verification::play_integrity::GooglePlayIntegrityVerifier;
use verily_verification::play_integrity::IntegrityDecodeError;
use verily_verification::play_integrity::IntegrityDecoder;

const TEAM: &str = "TESTTEAM01";
const RECEIPT_SIGNER_OID: &str = "1.2.840.113635.100.12.15";
const SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
const DATA: &str = "1.2.840.113549.1.7.1";
const SHA256: &str = "2.16.840.1.101.3.4.2.1";
/// The release certificate the Android policy under test trusts.
const RELEASE_CERTIFICATE: [u8; 32] = [0xab; 32];

// A minimal DER writer: only what these certificates and receipts need.

fn tlv(tag: &[u8], value: &[u8]) -> Vec<u8> {
	let mut out = tag.to_vec();
	if value.len() < 0x80 {
		out.push(u8::try_from(value.len()).unwrap());
	} else {
		let length = value.len().to_be_bytes();
		let length = &length[length.iter().position(|b| *b != 0).unwrap()..];
		out.push(0x80 | u8::try_from(length.len()).unwrap());
		out.extend_from_slice(length);
	}
	out.extend_from_slice(value);
	out
}

fn sequence(items: &[Vec<u8>]) -> Vec<u8> {
	tlv(&[0x30], &items.concat())
}

fn set(items: &[Vec<u8>]) -> Vec<u8> {
	tlv(&[0x31], &items.concat())
}

fn octets(value: &[u8]) -> Vec<u8> {
	tlv(&[0x04], value)
}

fn integer(value: u32) -> Vec<u8> {
	let bytes = value.to_be_bytes();
	let start = bytes.iter().position(|b| *b != 0).unwrap_or(3);
	let mut body = bytes[start..].to_vec();
	if body[0] & 0x80 != 0 {
		body.insert(0, 0);
	}
	tlv(&[0x02], &body)
}

fn enumerated(value: u8) -> Vec<u8> {
	tlv(&[0x0a], &[value])
}

fn base128(mut value: u32) -> Vec<u8> {
	let mut out = vec![u8::try_from(value & 0x7f).unwrap()];
	value >>= 7;
	while value > 0 {
		out.insert(0, 0x80 | u8::try_from(value & 0x7f).unwrap());
		value >>= 7;
	}
	out
}

fn object(dotted: &str) -> Vec<u8> {
	let arcs: Vec<u32> = dotted.split('.').map(|arc| arc.parse().unwrap()).collect();
	let mut body = base128(40 * arcs[0] + arcs[1]);
	for arc in &arcs[2..] {
		body.extend(base128(*arc));
	}
	tlv(&[0x06], &body)
}

/// A context-specific constructed tag, in high-tag-number form above 30.
fn explicit(tag: u32, inner: &[u8]) -> Vec<u8> {
	let mut head = vec![0xa0 | u8::try_from(tag.min(31)).unwrap()];
	if tag > 30 {
		head.extend(base128(tag));
	}
	tlv(&head, inner)
}

fn bits(value: &[u8]) -> Vec<u8> {
	tlv(&[0x03], &[&[0], value].concat())
}

fn name(attributes: &[(&str, &str)]) -> Vec<u8> {
	let attributes: Vec<_> = attributes
		.iter()
		.map(|(id, value)| set(&[sequence(&[object(id), tlv(&[0x0c], value.as_bytes())])]))
		.collect();
	sequence(&attributes)
}

/// A P-256 key derived from a seed.
struct Key(SigningKey);

impl Key {
	fn new(seed: &str) -> Self {
		Self(SigningKey::from_slice(&sha256_bytes(seed.as_bytes())).unwrap())
	}

	/// `0x04 ‖ X ‖ Y`.
	fn public(&self) -> Vec<u8> {
		self.0
			.verifying_key()
			.to_encoded_point(false)
			.as_bytes()
			.to_vec()
	}

	fn sign(&self, message: &[u8]) -> Signature {
		self.0.sign(message)
	}

	fn sign_der(&self, message: &[u8]) -> Vec<u8> {
		self.sign(message).to_der().as_bytes().to_vec()
	}
}

struct Certificate<'a> {
	serial: u32,
	issuer: &'a [u8],
	subject: &'a [u8],
	key: &'a Key,
	signer: &'a Key,
	extensions: Vec<(&'a str, Vec<u8>)>,
}

impl Certificate<'_> {
	fn der(&self) -> Vec<u8> {
		let algorithm = sequence(&[object(oid::ECDSA_WITH_SHA256)]);
		let mut fields = vec![
			explicit(0, &integer(2)),
			integer(self.serial),
			algorithm.clone(),
			self.issuer.to_vec(),
			sequence(&[
				tlv(&[0x18], b"20200101000000Z"),
				tlv(&[0x18], b"20991231235959Z"),
			]),
			self.subject.to_vec(),
			sequence(&[
				sequence(&[object(oid::EC_PUBLIC_KEY), object(oid::SECP256R1)]),
				bits(&self.key.public()),
			]),
		];
		if !self.extensions.is_empty() {
			let extensions: Vec<_> = self
				.extensions
				.iter()
				.map(|(id, value)| sequence(&[object(id), octets(value)]))
				.collect();
			fields.push(explicit(3, &sequence(&extensions)));
		}
		let tbs = sequence(&fields);
		let signature = bits(&self.signer.sign_der(&tbs));
		sequence(&[tbs, algorithm, signature])
	}
}

fn self_signed(subject: &[u8], key: &Key) -> Vec<u8> {
	Certificate {
		serial: 1,
		issuer: subject,
		subject,
		key,
		signer: key,
		extensions: Vec::new(),
	}
	.der()
}

fn cbor(value: &Cbor) -> Vec<u8> {
	let mut out = Vec::new();
	ciborium::into_writer(value, &mut out).unwrap();
	out
}

fn text(value: &str) -> Cbor {
	Cbor::Text(value.to_owned())
}

/// What is wrong with a receipt Apple's stand-in issues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptFault {
	/// Signed by a certificate Apple's receipt root did not issue.
	WrongSigner,
	/// Issued for another team's app.
	WrongApp,
	/// Issued for another phone's key.
	WrongKey,
	/// Not refreshable later, so it opens no new window.
	NoWindow,
	/// Not a receipt at all.
	Garbage,
}

/// Issues App Attest keys and fraud receipts the way Apple does.
pub struct AppleAuthority {
	attestation_root: Key,
	receipt_root: Key,
	receipt_signer: Key,
}

impl AppleAuthority {
	pub fn new() -> Self {
		Self {
			attestation_root: Key::new("apple attestation root"),
			receipt_root: Key::new("apple receipt root"),
			receipt_signer: Key::new("apple receipt signer"),
		}
	}

	fn attestation_name() -> Vec<u8> {
		name(&[(oid::COMMON_NAME, "Test App Attestation Root CA")])
	}

	fn receipt_name() -> Vec<u8> {
		name(&[(oid::COMMON_NAME, "Test Receipt Root")])
	}

	pub fn verifier(&self) -> Arc<AppAttestVerifier> {
		let root = self_signed(&Self::attestation_name(), &self.attestation_root);
		Arc::new(
			AppAttestVerifier::new(AppAttestPolicy::new(TEAM, VERILY_IOS_BUNDLE_ID))
				.with_trust_anchors(vec![X509Certificate::parse(&root).unwrap()]),
		)
	}

	pub fn receipt_verifier(&self) -> AppAttestReceiptVerifier {
		let root = self_signed(&Self::receipt_name(), &self.receipt_root);
		AppAttestReceiptVerifier {
			root: X509Certificate::parse(&root).unwrap(),
		}
	}

	fn credential(key: &Key, nonce: &[u8]) -> Vec<u8> {
		Certificate {
			serial: 3,
			issuer: &name(&[(oid::COMMON_NAME, "Test App Attestation CA 1")]),
			subject: &name(&[(oid::COMMON_NAME, "credential")]),
			key,
			signer: &Key::new("apple attestation ca"),
			extensions: vec![(
				APP_ATTEST_NONCE_EXTENSION_OID,
				sequence(&[explicit(1, &octets(nonce))]),
			)],
		}
		.der()
	}

	/// A receipt for `credential`. Without a `metric` it is the `ATTEST` kind a
	/// phone gets with its key; with one it is the `RECEIPT` kind Apple's
	/// server returns.
	fn receipt(
		&self,
		credential: &[u8],
		metric: Option<u32>,
		fault: Option<ReceiptFault>,
	) -> Vec<u8> {
		if fault == Some(ReceiptFault::Garbage) {
			return vec![0];
		}
		let now = Utc::now();
		let time = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Millis, true);
		let team = if fault == Some(ReceiptFault::WrongApp) {
			"OTHERTEAM1"
		} else {
			TEAM
		};
		let credential = if fault == Some(ReceiptFault::WrongKey) {
			Self::credential(&Key::new("another phone"), &[0; 32])
		} else {
			credential.to_vec()
		};
		let field = |id: u32, value: &[u8]| sequence(&[integer(id), integer(1), octets(value)]);
		let mut fields = vec![
			field(2, format!("{team}.{VERILY_IOS_BUNDLE_ID}").as_bytes()),
			field(3, &credential),
			field(
				6,
				if metric.is_some() {
					b"RECEIPT"
				} else {
					b"ATTEST"
				},
			),
			field(12, time(now).as_bytes()),
			field(21, time(now + Duration::days(90)).as_bytes()),
		];
		if let Some(metric) = metric {
			fields.push(field(17, metric.to_string().as_bytes()));
			let wait = if fault == Some(ReceiptFault::NoWindow) {
				Duration::zero()
			} else {
				Duration::days(1)
			};
			fields.push(field(19, time(now + wait).as_bytes()));
		}
		let payload = set(&fields);
		let issuer = Self::receipt_name();
		let forged = Key::new("not apple");
		let signer = Certificate {
			serial: 2,
			issuer: &issuer,
			subject: &name(&[(oid::COMMON_NAME, "Test Receipt Signer")]),
			key: &self.receipt_signer,
			signer: if fault == Some(ReceiptFault::WrongSigner) {
				&forged
			} else {
				&self.receipt_root
			},
			extensions: vec![(RECEIPT_SIGNER_OID, tlv(&[0x05], &[]))],
		};
		let digest = sequence(&[object(SHA256)]);
		let signer_info = sequence(&[
			integer(1),
			sequence(&[issuer.clone(), integer(2)]),
			digest.clone(),
			sequence(&[object(oid::ECDSA_WITH_SHA256)]),
			octets(&self.receipt_signer.sign_der(&payload)),
		]);
		sequence(&[
			object(SIGNED_DATA),
			explicit(
				0,
				&sequence(&[
					integer(1),
					set(&[digest]),
					sequence(&[object(DATA), explicit(0, &octets(&payload))]),
					tlv(&[0xa0], &signer.der()),
					set(&[signer_info]),
				]),
			),
		])
	}

	/// Attests the key of the iPhone `seed` names, over a registration nonce.
	pub fn attest(&self, seed: &str, nonce: &str, fault: Option<ReceiptFault>) -> Iphone {
		let key = Key::new(seed);
		let public = key.public();
		let key_id = sha256_bytes(&public);
		let cose = Cbor::Map(vec![
			(1.into(), 2.into()),
			(3.into(), (-7).into()),
			((-1).into(), 1.into()),
			((-2).into(), Cbor::Bytes(public[1..33].to_vec())),
			((-3).into(), Cbor::Bytes(public[33..].to_vec())),
		]);
		let mut data = authenticator_data(0x40, 0);
		data.extend_from_slice(b"appattest\0\0\0\0\0\0\0");
		data.extend_from_slice(&[0, 32]);
		data.extend_from_slice(&key_id);
		data.extend(cbor(&cose));
		let certified = sha256_bytes(&[&data[..], &sha256_bytes(nonce.as_bytes())].concat());
		let credential = Self::credential(&key, &certified);
		let ca = Certificate {
			serial: 2,
			issuer: &Self::attestation_name(),
			subject: &name(&[(oid::COMMON_NAME, "Test App Attestation CA 1")]),
			key: &Key::new("apple attestation ca"),
			signer: &self.attestation_root,
			extensions: Vec::new(),
		}
		.der();
		let object = Cbor::Map(vec![
			(text("fmt"), text("apple-appattest")),
			(
				text("attStmt"),
				Cbor::Map(vec![
					(
						text("x5c"),
						Cbor::Array(vec![Cbor::Bytes(credential.clone()), Cbor::Bytes(ca)]),
					),
					(
						text("receipt"),
						Cbor::Bytes(self.receipt(&credential, None, fault)),
					),
				]),
			),
			(text("authData"), Cbor::Bytes(data)),
		]);
		Iphone {
			key,
			key_id_b64: STANDARD.encode(key_id),
			attestation_b64: STANDARD.encode(cbor(&object)),
		}
	}
}

fn authenticator_data(flags: u8, counter: u32) -> Vec<u8> {
	let mut data = sha256_bytes(format!("{TEAM}.{VERILY_IOS_BUNDLE_ID}").as_bytes()).to_vec();
	data.push(flags);
	data.extend_from_slice(&counter.to_be_bytes());
	data
}

/// An iPhone holding a key Apple's stand-in attested.
pub struct Iphone {
	key: Key,
	pub key_id_b64: String,
	pub attestation_b64: String,
}

impl Iphone {
	/// The assertion the phone makes over `client_data`, in base64.
	pub fn assertion(&self, client_data: &[u8], counter: u32) -> String {
		let data = authenticator_data(0x40, counter);
		let nonce = sha256_bytes(&[&data[..], &sha256_bytes(client_data)].concat());
		STANDARD.encode(cbor(&Cbor::Map(vec![
			(text("signature"), Cbor::Bytes(self.key.sign_der(&nonce))),
			(text("authenticatorData"), Cbor::Bytes(data)),
		])))
	}
}

/// What Apple's stand-in answers next, and what it has been asked.
pub struct AppleState {
	pub bits: AppleDeviceBits,
	pub bits_unavailable: bool,
	pub metric: u32,
	pub receipt_unavailable: bool,
	pub receipt_fault: Option<ReceiptFault>,
	pub queried_tokens: Vec<String>,
	pub refreshes: usize,
}

/// Apple's `DeviceCheck` and receipt services, answering from [`AppleState`].
pub struct FakeApple {
	authority: AppleAuthority,
	pub state: Mutex<AppleState>,
}

impl FakeApple {
	pub fn new() -> Arc<Self> {
		Arc::new(Self {
			authority: AppleAuthority::new(),
			state: Mutex::new(AppleState {
				bits: AppleDeviceBits {
					banned: false,
					review_required: false,
				},
				bits_unavailable: false,
				metric: 2,
				receipt_unavailable: false,
				receipt_fault: None,
				queried_tokens: Vec::new(),
				refreshes: 0,
			}),
		})
	}

	pub fn authority(&self) -> &AppleAuthority {
		&self.authority
	}

	pub fn set(&self, change: impl FnOnce(&mut AppleState)) {
		change(&mut self.state.lock().unwrap());
	}
}

impl AppleDeviceService for FakeApple {
	fn refresh_receipt<'a>(
		&'a self,
		receipt_b64: &'a str,
		_now: DateTime<Utc>,
	) -> ProviderFuture<'a, Result<String, AppleDeviceUnavailable>> {
		Box::pin(async move {
			let (metric, fault) = {
				let mut state = self.state.lock().unwrap();
				state.refreshes += 1;
				if state.receipt_unavailable {
					return Err(AppleDeviceUnavailable);
				}
				(state.metric, state.receipt_fault)
			};
			let credential = credential_of(&STANDARD.decode(receipt_b64).unwrap());
			Ok(STANDARD.encode(self.authority.receipt(&credential, Some(metric), fault)))
		})
	}

	fn query_bits<'a>(
		&'a self,
		device_token: &'a str,
		_transaction_id: &'a str,
		_now: DateTime<Utc>,
	) -> ProviderFuture<'a, Result<AppleDeviceBits, AppleDeviceUnavailable>> {
		Box::pin(async move {
			let mut state = self.state.lock().unwrap();
			state.queried_tokens.push(device_token.to_owned());
			if state.bits_unavailable {
				return Err(AppleDeviceUnavailable);
			}
			Ok(state.bits)
		})
	}

	fn update_bits<'a>(
		&'a self,
		_device_token: &'a str,
		_transaction_id: &'a str,
		bits: AppleDeviceBits,
		_now: DateTime<Utc>,
	) -> ProviderFuture<'a, Result<(), AppleDeviceUnavailable>> {
		Box::pin(async move {
			self.set(|state| state.bits = bits);
			Ok(())
		})
	}
}

/// Field 3 of a receipt: the certificate of the key it is about.
fn credential_of(receipt: &[u8]) -> Vec<u8> {
	let content = parse_der(receipt).unwrap().sequence().unwrap();
	let signed = content[1].explicit().unwrap().sequence().unwrap();
	let payload = signed[2].sequence().unwrap()[1]
		.explicit()
		.unwrap()
		.octets()
		.unwrap();
	parse_der(payload)
		.unwrap()
		.set()
		.unwrap()
		.into_iter()
		.map(|entry| entry.sequence().unwrap())
		.find(|parts| parts[0].small_int().unwrap() == 3)
		.unwrap()[2]
		.octets()
		.unwrap()
		.to_vec()
}

/// Issues Android capture keys the way Google's remote provisioning does.
pub struct AndroidAuthority {
	root: Key,
}

impl AndroidAuthority {
	pub fn new() -> Self {
		Self {
			root: Key::new("google root"),
		}
	}

	fn root_name() -> Vec<u8> {
		name(&[(oid::COMMON_NAME, "Test Attestation Root")])
	}

	/// Trusts this root, and reads the revocation list `google` serves.
	pub fn verifier(&self, google: &Arc<FakeGoogle>) -> Arc<AndroidKeyAttestationVerifier> {
		let root = self_signed(&Self::root_name(), &self.root);
		let policy = KeyAttestationPolicy::new(HashSet::from([hex_lower(&RELEASE_CERTIFICATE)]));
		Arc::new(
			AndroidKeyAttestationVerifier::new(policy, google.clone())
				.with_trust_anchors(vec![X509Certificate::parse(&root).unwrap()]),
		)
	}

	/// The chain and signature an Android phone sends for `manifest`.
	pub fn sign(&self, challenge: &[u8], manifest: &[u8]) -> AndroidCapture {
		let intermediate_key = Key::new("google intermediate");
		let device_key = Key::new("android device");
		let capture_key = Key::new("android capture");
		let intermediate_name = name(&[
			(oid::ORGANIZATION, "Google LLC"),
			(oid::COMMON_NAME, "Droid CA2"),
		]);
		let device_name = name(&[(oid::ORGANIZATION, "TEE"), (oid::COMMON_NAME, "device")]);
		let leaf = Certificate {
			serial: 1,
			issuer: &device_name,
			subject: &name(&[(oid::COMMON_NAME, "Android Keystore Key")]),
			key: &capture_key,
			signer: &device_key,
			extensions: vec![(KEY_ATTESTATION_EXTENSION_OID, key_description(challenge))],
		};
		let device = Certificate {
			serial: 3,
			issuer: &intermediate_name,
			subject: &device_name,
			key: &device_key,
			signer: &intermediate_key,
			extensions: Vec::new(),
		};
		let intermediate = Certificate {
			serial: 2,
			issuer: &Self::root_name(),
			subject: &intermediate_name,
			key: &intermediate_key,
			signer: &self.root,
			extensions: Vec::new(),
		};
		let chain: Vec<String> = [
			leaf.der(),
			device.der(),
			intermediate.der(),
			self_signed(&Self::root_name(), &self.root),
		]
		.iter()
		.map(|der| STANDARD.encode(der))
		.collect();
		AndroidCapture {
			payload_b64: STANDARD.encode(serde_json::to_vec(&chain).unwrap()),
			signature_b64: STANDARD.encode(capture_key.sign(manifest).to_bytes()),
		}
	}
}

pub struct AndroidCapture {
	pub payload_b64: String,
	pub signature_b64: String,
}

fn key_description(challenge: &[u8]) -> Vec<u8> {
	const TEE: u8 = 1;
	let now = Utc::now();
	let patch = u32::try_from(now.year()).unwrap() * 100 + now.month();
	let application = sequence(&[
		set(&[sequence(&[
			octets(VERILY_ANDROID_PACKAGE_NAME.as_bytes()),
			integer(1),
		])]),
		set(&[octets(&RELEASE_CERTIFICATE)]),
	]);
	sequence(&[
		integer(300),
		enumerated(TEE),
		integer(300),
		enumerated(TEE),
		octets(challenge),
		octets(&[]),
		sequence(&[explicit(709, &octets(&application))]),
		sequence(&[
			explicit(1, &set(&[integer(2)])),
			explicit(2, &integer(3)),
			explicit(3, &integer(256)),
			explicit(10, &integer(1)),
			explicit(702, &integer(0)),
			explicit(
				704,
				&sequence(&[
					octets(&[7; 32]),
					tlv(&[0x01], &[0xff]),
					enumerated(0),
					octets(&[9; 32]),
				]),
			),
			explicit(706, &integer(patch)),
		]),
	])
}

/// The part of Google that cannot be reached.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outage {
	/// Play decodes no token.
	Play,
	/// The list of revoked keys cannot be fetched.
	RevocationList,
}

/// What Google's stand-in answers next.
pub struct GoogleState {
	pub strong: bool,
	/// Play's `appRecognitionVerdict`.
	pub app: &'static str,
	pub apps_detected: Vec<&'static str>,
	pub activity: &'static str,
	pub outage: Option<Outage>,
	/// The empty list, once a server has fetched it.
	list: Option<AttestationStatusList>,
}

/// Google's token decoder and revocation list. A token here is the request hash it was made for,
/// so a token made for other evidence decodes to the wrong hash, as a real
/// one does.
pub struct FakeGoogle(pub Mutex<GoogleState>);

impl FakeGoogle {
	pub fn new() -> Arc<Self> {
		Arc::new(Self(Mutex::new(GoogleState {
			strong: false,
			app: "PLAY_RECOGNIZED",
			apps_detected: Vec::new(),
			activity: "LEVEL_1",
			outage: None,
			list: None,
		})))
	}

	pub fn verifier(self: &Arc<Self>) -> Arc<GooglePlayIntegrityVerifier> {
		Arc::new(GooglePlayIntegrityVerifier::with_decoder(
			self.clone(),
			HashSet::from([hex_lower(&RELEASE_CERTIFICATE)]),
		))
	}

	pub fn set(&self, change: impl FnOnce(&mut GoogleState)) {
		change(&mut self.0.lock().unwrap());
	}
}

impl AttestationStatusSource for FakeGoogle {
	fn status_at(
		&self,
		_now: DateTime<Utc>,
	) -> Result<AttestationStatusList, AttestationStatusUnavailable> {
		let state = self.0.lock().unwrap();
		state
			.list
			.clone()
			.ok_or_else(|| AttestationStatusUnavailable("not fetched".to_owned()))
	}

	fn refresh(&self, _now: DateTime<Utc>) -> ProviderFuture<'_, ()> {
		Box::pin(async {
			self.set(|state| {
				state.list = (state.outage != Some(Outage::RevocationList))
					.then(AttestationStatusList::default);
			});
		})
	}
}

impl IntegrityDecoder for FakeGoogle {
	fn decode<'a>(
		&'a self,
		token: &'a str,
		now: DateTime<Utc>,
	) -> ProviderFuture<'a, Result<serde_json::Value, IntegrityDecodeError>> {
		Box::pin(async move {
			let state = self.0.lock().unwrap();
			if state.outage == Some(Outage::Play) {
				return Err(IntegrityDecodeError::Unavailable);
			}
			let mut labels = vec!["MEETS_BASIC_INTEGRITY", "MEETS_DEVICE_INTEGRITY"];
			if state.strong {
				labels.push("MEETS_STRONG_INTEGRITY");
			}
			let mut app = json!({ "appRecognitionVerdict": state.app });
			if state.app != "UNEVALUATED" {
				app["certificateSha256Digest"] =
					json!([URL_SAFE_NO_PAD.encode(RELEASE_CERTIFICATE)]);
			}
			Ok(json!({
				"requestDetails": {
					"requestPackageName": VERILY_ANDROID_PACKAGE_NAME,
					"requestHash": token,
					"timestampMillis": (now - Duration::seconds(1)).timestamp_millis().to_string(),
				},
				"appIntegrity": app,
				"deviceIntegrity": {
					"deviceRecognitionVerdict": labels,
					"recentDeviceActivity": { "deviceActivityLevel": state.activity },
				},
				"environmentDetails": {
					"appAccessRiskVerdict": { "appsDetected": state.apps_detected },
				},
			}))
		})
	}
}
