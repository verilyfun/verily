//! Signed source proofs: the cases from the original Dart verifier, and two
//! vectors signed by other implementations.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use k256::ecdsa::signature::hazmat::PrehashSigner;
use rsa::BigUint;
use rsa::RsaPrivateKey;
use rsa::RsaPublicKey;
use rsa::pkcs1v15::SigningKey;
use rsa::signature::SignatureEncoding;
use rsa::signature::Signer;
use rsa::traits::PublicKeyParts;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use sha3::Keccak256;
use verily_verification::signed_source_proof::MAX_PROOF_BYTES;
use verily_verification::signed_source_proof::ReceiptTemplate;
use verily_verification::signed_source_proof::ReclaimTemplate;
use verily_verification::signed_source_proof::SourceProofError;
use verily_verification::signed_source_proof::verify_dkim_receipt;
use verily_verification::signed_source_proof::verify_reclaim_claim;

/// 2026-11-04T12:00:00Z.
const NOW: i64 = 1_793_793_600;

const PARAMETERS: &str = r#"{"method":"GET","url":"https://source.example/receipt/123"}"#;
const SENDER: &str = "receipts@source.example";
const RECIPIENT: &str = "participant@example.net";
const BODY: &str = "Event: check-in-123\r\nOutcome: attended\r\n";
const HEADERS: [(&str, &str); 8] = [
	("from", SENDER),
	("to", RECIPIENT),
	("date", "Wed, 04 Nov 2026 12:00:00 +0000"),
	("message-id", "<check-in-123@source.example>"),
	("subject", "Attendance receipt"),
	("mime-version", "1.0"),
	("content-type", "text/plain; charset=us-ascii"),
	("content-transfer-encoding", "7bit"),
];

// Synthetic primes for a throwaway test key. No deployment uses them.
const TEST_PRIME_P: &str = "\
	fa2f85d9b55d5496163a879003ce21bb5247055cdee3d1d1643649966fa0866231d7eb095cd340e9\
	7c8bd51f310c0cd1ad0d9549e9079e78c8d58122acef491a4988567606077ddcdd9f4b4a5f2d8f2e\
	e42149473c18c5c7766f0e4f4caf72fc17caed8df3584bbbd0f7fd1108c45a65b0f40dfbe579aca1\
	0a66cbdae33b0ddb";
const TEST_PRIME_Q: &str = "\
	c83365c786368375d661bce5e534cb8592929be5b741aba7da96a4d75ab16bd63356bac507f3c577\
	6e5844c5f0bd553fc29317c6a65d29cec67ee1be14bd28854ed51b1fd3574cd89c0e033a598a42b6\
	32cf77e1dfeefc4d5d032a53253dce4e10945f2c7eec2f4cc15e4abb68e85dff0f0a22eb6f8e70a0\
	ffaac2f3cb5a8d51";

fn now() -> DateTime<Utc> {
	DateTime::from_timestamp(NOW, 0).unwrap()
}

fn hex(bytes: &[u8]) -> String {
	bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(value: &str) -> Vec<u8> {
	(0..value.len())
		.step_by(2)
		.map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
		.collect()
}

mod reclaim {
	use super::*;

	/// The secp256k1 key whose secret is this small number.
	fn attestor(secret: u8) -> k256::ecdsa::SigningKey {
		let mut bytes = [0; 32];
		bytes[31] = secret;
		k256::ecdsa::SigningKey::from_slice(&bytes).unwrap()
	}

	fn public_key(key: &k256::ecdsa::SigningKey) -> Vec<u8> {
		key.verifying_key()
			.to_encoded_point(false)
			.as_bytes()
			.to_vec()
	}

	fn claim(issued: i64) -> Value {
		let identifier = format!(
			"0x{}",
			hex(&Keccak256::digest(format!("http\n{PARAMETERS}\n")))
		);
		let owner = format!("0x{}", "ab".repeat(20));
		let message = format!("{identifier}\n{owner}\n{issued}\n1");
		let digest = Keccak256::digest(format!(
			"\u{19}Ethereum Signed Message:\n{}{message}",
			message.len()
		));
		let signature: k256::ecdsa::Signature = attestor(1).sign_prehash(&digest).unwrap();
		let signature = signature.normalize_s().unwrap_or(signature);
		json!({
			"claimData": {
				"provider": "http",
				"parameters": PARAMETERS,
				"context": "",
				"identifier": identifier,
				"owner": owner,
				"timestampS": issued,
				"epoch": 1,
			},
			"signature": format!("0x{}1b", hex(&signature.to_bytes())),
		})
	}

	fn verify_with(proof: &str, key: &[u8]) -> Result<(), SourceProofError> {
		let expected = ReclaimTemplate {
			parameters: PARAMETERS,
			attestor_public_key: key,
		};
		verify_reclaim_claim(proof, &expected, now())
	}

	fn verify(proof: &Value) -> Result<(), SourceProofError> {
		verify_with(&proof.to_string(), &public_key(&attestor(1)))
	}

	fn with_signature(signature: String) -> Value {
		let mut proof = claim(NOW);
		proof["signature"] = json!(signature);
		proof
	}

	#[test]
	fn accepts_an_eth_signed_claim() {
		assert_eq!(verify(&claim(NOW)), Ok(()));
	}

	/// Signed by `eth-account` 0.14 `sign_message` with a random key. The
	/// owner is mixed case, which Reclaim lowercases before signing.
	#[test]
	fn accepts_a_claim_signed_by_another_implementation() {
		let key = unhex(
			"04691a4ebe6249d6c516ad2ef01b3f48d2be7139d3656662d28739514b23cf843f1b7e2da8581d54\
	b52c209eed6082ec55dc41f0eab44bc9dbc9880baea5b43747",
		);
		let proof = json!({
			"claimData": {
				"provider": "http",
				"parameters": PARAMETERS,
				"context": "",
				"identifier": "0xcf757329ae697d685b0015f62cdb158de970897398a0a9b4284433c3579764f6",
				"owner": format!("0x{}", "aB".repeat(20)),
				"timestampS": NOW,
				"epoch": 1,
			},
			"signature": "0xdb4776076783a6a85849e50e0920c9e23282b649ddd04227ccf8ff22625c830a7adeb5ff7f0ed4\
		be54d44c987ee40dedfcc7501fdee5a4238e48e0c985277f711b",
		});
		assert_eq!(verify_with(&proof.to_string(), &key), Ok(()));
	}

	#[test]
	fn refuses_a_claim_with_any_field_modified() {
		use SourceProofError::Mismatch;
		use SourceProofError::Signature;
		use SourceProofError::Unsupported;
		for (field, value, refusal) in [
			("provider", json!("other"), Unsupported),
			("parameters", json!(format!("{PARAMETERS} ")), Mismatch),
			("context", json!(r#"{"subject":"victim"}"#), Unsupported),
			(
				"identifier",
				json!(format!("0x{}", "00".repeat(32))),
				Mismatch,
			),
			("owner", json!(format!("0x{}", "cd".repeat(20))), Signature),
			("epoch", json!(2), Signature),
			("timestampS", json!(NOW + 1), Signature),
		] {
			let mut proof = claim(NOW);
			proof["claimData"][field] = value;
			assert_eq!(verify(&proof), Err(refusal), "{field}");
		}
	}

	#[test]
	fn refuses_another_attestor_and_an_unusable_pinned_key() {
		let proof = claim(NOW).to_string();
		assert_eq!(
			verify_with(&proof, &public_key(&attestor(2))),
			Err(SourceProofError::Signature)
		);
		let mut off_curve = public_key(&attestor(1));
		off_curve[64] ^= 1;
		let compressed = attestor(1).verifying_key().to_encoded_point(true);
		for key in [off_curve.as_slice(), compressed.as_bytes(), &[]] {
			assert_eq!(verify_with(&proof, key), Err(SourceProofError::PinnedKey));
		}
	}

	#[test]
	fn refuses_signature_corruption_and_invalid_recovery_bytes() {
		let proof = claim(NOW);
		let signature = proof["signature"].as_str().unwrap();
		for (corrupted, refusal) in [
			(
				format!("0x{}{}", "00".repeat(32), &signature[66..]),
				SourceProofError::Signature,
			),
			(
				format!("{}ff", &signature[..130]),
				SourceProofError::Unsupported,
			),
			("not-hex".to_string(), SourceProofError::Unsupported),
		] {
			assert_eq!(verify(&with_signature(corrupted)), Err(refusal));
		}
	}

	#[test]
	fn refuses_the_high_s_twin_of_a_valid_signature() {
		let proof = claim(NOW);
		let bytes = unhex(&proof["signature"].as_str().unwrap()[2..130]);
		let signature = k256::ecdsa::Signature::from_slice(&bytes).unwrap();
		let (r, s) = signature.split_scalars();
		let twin = k256::ecdsa::Signature::from_scalars(r, -s).unwrap();
		assert_eq!(
			verify(&with_signature(format!("0x{}1c", hex(&twin.to_bytes())))),
			Err(SourceProofError::Signature)
		);
	}

	#[test]
	fn refuses_stale_and_future_claims_even_with_valid_signatures() {
		for issued in [NOW - 600, NOW + 60] {
			assert_eq!(verify(&claim(issued)), Ok(()), "{issued}");
		}
		for issued in [NOW - 601, NOW + 61] {
			assert_eq!(
				verify(&claim(issued)),
				Err(SourceProofError::NotCurrent),
				"{issued}"
			);
		}
	}

	#[test]
	fn refuses_malformed_envelopes_and_oversized_input() {
		let mut with_witnesses = claim(NOW);
		with_witnesses["witnesses"] = json!(["untrusted"]);
		let mut with_extra_claim_field = claim(NOW);
		with_extra_claim_field["claimData"]["providerHash"] = json!("0x00");
		let mut with_wide_epoch = claim(NOW);
		with_wide_epoch["claimData"]["epoch"] = json!(1_u64 << 32);
		for proof in [
			json!({ "claimData": "wrong", "signature": "0x00" }),
			with_witnesses,
			with_extra_claim_field,
			with_wide_epoch,
		] {
			assert_eq!(verify(&proof), Err(SourceProofError::Unsupported));
		}

		let key = public_key(&attestor(1));
		let padding = " ".repeat(MAX_PROOF_BYTES);
		for proof in [padding.clone(), format!("{}{padding}", claim(NOW))] {
			assert_eq!(
				verify_with(&proof, &key),
				Err(SourceProofError::Unsupported)
			);
		}
	}
}

mod dkim {
	use super::*;

	fn private_key() -> RsaPrivateKey {
		let prime = |digits: &str| BigUint::from_bytes_be(&unhex(digits));
		RsaPrivateKey::from_p_q(
			prime(TEST_PRIME_P),
			prime(TEST_PRIME_Q),
			BigUint::from(65_537_u32),
		)
		.unwrap()
	}

	/// A signed message. Its headers and body are already in relaxed form, so
	/// this signs them without the verifier's canonicalization.
	struct Mail {
		extra_tags: String,
		signed: Vec<&'static str>,
		headers: Vec<(&'static str, &'static str)>,
		body: &'static str,
	}

	impl Default for Mail {
		fn default() -> Self {
			Self {
				extra_tags: String::new(),
				signed: HEADERS.iter().map(|(name, _)| *name).collect(),
				headers: HEADERS.to_vec(),
				body: BODY,
			}
		}
	}

	impl Mail {
		fn without_signing(name: &str) -> Self {
			let mut mail = Self::default();
			mail.signed.retain(|signed| *signed != name);
			mail
		}

		fn with_header(name: &str, value: &'static str) -> Self {
			let mut mail = Self::default();
			for header in &mut mail.headers {
				if header.0 == name {
					header.1 = value;
				}
			}
			mail
		}

		fn with_tags(extra_tags: impl Into<String>) -> Self {
			Self {
				extra_tags: extra_tags.into(),
				..Self::default()
			}
		}

		fn sign(&self) -> String {
			let tags = format!(
				"v=1; a=rsa-sha256; c=relaxed/relaxed; d=source.example; s=receipts; t={NOW}; \
				 h={}; bh={}; {}b=",
				self.signed.join(":"),
				STANDARD.encode(Sha256::digest(self.body)),
				self.extra_tags,
			);
			let mut input = String::new();
			for name in &self.signed {
				let (_, value) = self
					.headers
					.iter()
					.find(|(header, _)| header == name)
					.unwrap();
				input.push_str(&format!("{name}:{value}\r\n"));
			}
			input.push_str(&format!("dkim-signature:{tags}"));
			let signature = SigningKey::<Sha256>::new(private_key()).sign(input.as_bytes());

			let mut mail = String::new();
			for (name, value) in &self.headers {
				mail.push_str(&format!("{name}: {value}\r\n"));
			}
			format!(
				"{mail}DKIM-Signature: {tags}{}\r\n\r\n{}",
				STANDARD.encode(signature.to_bytes()),
				self.body
			)
		}
	}

	fn verify_with(
		email: &str,
		public_key: &RsaPublicKey,
		at: DateTime<Utc>,
	) -> Result<(), SourceProofError> {
		let expected = ReceiptTemplate {
			domain: "source.example",
			selector: "receipts",
			sender: SENDER,
			recipient: RECIPIENT,
			body: BODY,
			public_key,
		};
		verify_dkim_receipt(email, &expected, at)
	}

	fn verify(email: &str) -> Result<(), SourceProofError> {
		verify_with(email, &private_key().to_public_key(), now())
	}

	#[test]
	fn accepts_a_complete_rsa_signed_receipt() {
		assert_eq!(verify(&Mail::default().sign()), Ok(()));
	}

	/// Signed with a random key over `dkimpy` 1.1.8's relaxed forms, and
	/// accepted by that library's own `dkim.verify`.
	#[test]
	fn accepts_a_receipt_another_implementation_verified() {
		let modulus = unhex(
			"e7baa4ffd65db1b6c6588e89e47d797a0308385be4a7b29c2e6e25a7dab7476b7c2a1f19e593d632\
	e87ac00c7388be835e830e8db64b3f5ba33c2cf2cf1da4318031b9b265fbcd08fbe9f8d8f8bac77a\
	b87c64498b0e81600e36400394e88b76823872314a349650a2f3c5345d26d7341de6b558e6e7199e\
	714225a4da44ee38aff48b4b74778e119665f3682cdb2c89af154585b8f65f0dbaf1753d9e923a0e\
	3e53fd39686ae64bbbd8367e800fc7fc934f02f1e0bfd5e5a100705bbbd02a7b7aa60ea1a5dd2d54\
	377ea06602d2f97453166dd935f4c7d94ccbd3ed6cf017fcaba22f7a04de5dbba8caae543bf9847b\
	4058101c52b0269cf75d662dfc2763bb",
		);
		let key =
			RsaPublicKey::new(BigUint::from_bytes_be(&modulus), BigUint::from(65_537_u32)).unwrap();
		let email = concat!(
			"From: receipts@source.example\r\n",
			"To: participant@example.net\r\n",
			"Date: Wed, 04 Nov 2026 12:00:00 +0000\r\n",
			"Message-ID: <check-in-123@source.example>\r\n",
			"Subject: Attendance\r\n",
			"\t receipt  for   you \r\n",
			"MIME-Version: 1.0\r\n",
			"Content-Type: text/plain; charset=us-ascii\r\n",
			"Content-Transfer-Encoding: 7bit\r\n",
			"DKIM-Signature: v=1; a=rsa-sha256; c=relaxed/relaxed; d=source.example;\r\n",
			"\ts=receipts; t=1793793600;\r\n",
			"\th=from:to:date:message-id:subject:mime-version:content-type:\r\n",
			"\t content-transfer-encoding;\r\n",
			"\tbh=T5ph4r9fc+Jb1L3DAsctnQOI5ZstrJlAtWFxEfYZWiU=;\r\n",
			"\tb=KP/0PlAISs54sUOg49Smh9mMOn4/P+hVOaw6KlyAq0ODyoP40nz7IMthoKS8uYyi\r\n",
			"\t 6jwD6ozmQW/xxAbSF4o8JkeeAivSYcPfnTS89o8DuKT/SYVKdvm97KxT/olBE4zp\r\n",
			"\t p+ByyYs0GNoJfprtZr2WNZDZVf4rtQG0KJWHhI8Ri7mIqczaumO3/+LwhuQYGA9I\r\n",
			"\t Ia8lwOzH9tMIZR9p/w5IH0gs25SbacxyqSkZYyiLu7qF+4sc5Y78haBKXp5o05BV\r\n",
			"\t uF+E9/zaFml8xQABKMMDcz4buNb3ZmUaS3wEm9miO4uZ653S6Myx8Z0yFaASpjyH\r\n",
			"\t FrhNDJMK82AfBr69IDP6wg==\r\n",
			"\r\n",
			"Event:   check-in-123 \r\n",
			"Outcome:\tattended\r\n",
			"\r\n",
			"\r\n",
		);
		assert_eq!(verify_with(email, &key, now()), Ok(()));
	}

	#[test]
	fn accepts_rfc_relaxed_whitespace_and_folded_headers() {
		let email = Mail::default()
			.sign()
			.replacen("Outcome: attended", "Outcome:  attended \t", 1)
			.replacen(
				"subject: Attendance receipt",
				"Subject: Attendance\r\n\treceipt",
				1,
			)
			.replacen("text/plain; charset", "text/plain;\r\n\tcharset", 1);
		assert_eq!(verify(&email), Ok(()));
		assert_eq!(verify(&format!("{email}\r\n \r\n")), Ok(()));
	}

	#[test]
	fn refuses_another_pinned_key_and_signature_corruption() {
		let email = Mail::default().sign();
		let start = email.find("; b=").unwrap() + 4;
		let mut corrupted = email.clone();
		corrupted.replace_range(start..start + 4, "AAAA");
		assert_eq!(verify(&corrupted), Err(SourceProofError::Signature));

		let modulus = private_key().n().clone();
		let other = RsaPublicKey::new(modulus, BigUint::from(3_u32)).unwrap();
		assert_eq!(
			verify_with(&email, &other, now()),
			Err(SourceProofError::Signature)
		);
	}

	#[test]
	fn refuses_a_pinned_key_that_is_too_short() {
		let short = (BigUint::from(1_u32) << 1023) + BigUint::from(1_u32);
		let short = RsaPublicKey::new(short, BigUint::from(65_537_u32)).unwrap();
		assert_eq!(
			verify_with(&Mail::default().sign(), &short, now()),
			Err(SourceProofError::PinnedKey)
		);
	}

	#[test]
	fn refuses_a_modified_body_and_headers() {
		let email = Mail::default().sign();
		assert_eq!(
			verify(&email.replacen("Outcome: attended", "Outcome: absent", 1)),
			Err(SourceProofError::Mismatch)
		);
		assert_eq!(
			verify(&email.replacen("Attendance receipt", "Changed subject", 1)),
			Err(SourceProofError::Signature)
		);
	}

	#[test]
	fn refuses_a_correctly_signed_different_event() {
		let mail = Mail {
			body: "Event: other\r\nOutcome: attended\r\n",
			..Mail::default()
		};
		assert_eq!(verify(&mail.sign()), Err(SourceProofError::Mismatch));
	}

	#[test]
	fn refuses_a_body_hash_that_does_not_cover_the_expected_body() {
		let other = Mail {
			body: "Event: other\r\nOutcome: attended\r\n",
			..Mail::default()
		};
		let swapped = other.sign().replacen(other.body, BODY, 1);
		assert_eq!(verify(&swapped), Err(SourceProofError::Signature));
	}

	#[test]
	fn refuses_signed_receipts_for_another_recipient_or_sender() {
		for mail in [
			Mail::with_header("to", "other@example.net"),
			Mail::with_header("from", "self@source.example"),
		] {
			assert_eq!(verify(&mail.sign()), Err(SourceProofError::Mismatch));
		}
	}

	#[test]
	fn refuses_unsigned_required_headers_and_duplicate_headers() {
		for name in ["to", "content-type"] {
			assert_eq!(
				verify(&Mail::without_signing(name).sign()),
				Err(SourceProofError::Unsupported),
				"{name}"
			);
		}
		assert_eq!(
			verify(&format!(
				"To: victim@example.net\r\n{}",
				Mail::default().sign()
			)),
			Err(SourceProofError::Unsupported)
		);
	}

	#[test]
	fn refuses_partial_body_duplicate_tag_and_expired_signatures() {
		for tags in ["l=0; ", "d=other.example; "] {
			assert_eq!(
				verify(&Mail::with_tags(tags).sign()),
				Err(SourceProofError::Unsupported),
				"{tags}"
			);
		}
		assert_eq!(
			verify(&Mail::with_tags(format!("x={}; ", NOW + 1)).sign()),
			Ok(())
		);
		assert_eq!(
			verify(&Mail::with_tags(format!("x={}; ", NOW - 1)).sign()),
			Err(SourceProofError::NotCurrent)
		);

		let email = Mail::default().sign();
		let key = private_key().to_public_key();
		for at in [now() + Duration::days(2), now() - Duration::minutes(2)] {
			assert_eq!(
				verify_with(&email, &key, at),
				Err(SourceProofError::NotCurrent),
				"{at}"
			);
		}
	}

	#[test]
	fn refuses_oversigning_and_unknown_canonicalization() {
		let mut oversigned = Mail::default();
		oversigned.signed.push("to");
		assert_eq!(
			verify(&oversigned.sign()),
			Err(SourceProofError::Unsupported)
		);
		assert_eq!(
			verify(
				&Mail::default()
					.sign()
					.replacen("relaxed/relaxed", "simple/simple", 1)
			),
			Err(SourceProofError::Unsupported)
		);
	}

	#[test]
	fn refuses_ambiguous_line_endings_controls_non_ascii_and_oversized_mail() {
		let email = Mail::default().sign();
		for refused in [
			email.replace("\r\n", "\n"),
			format!("\u{1}{email}"),
			format!("é{email}"),
			format!("{email}{}", " ".repeat(MAX_PROOF_BYTES)),
		] {
			assert_eq!(verify(&refused), Err(SourceProofError::Unsupported));
		}
	}
}
