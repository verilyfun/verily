//! A Verily backend on an in-memory database, and people to call it as.

#![allow(
	dead_code,
	clippy::needless_pass_by_value,
	reason = "each test binary uses part of the support, and assertions take results whole"
)]

pub mod openapi;

use std::sync::Arc;
use std::time::Duration;

use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_auth::RequestInfo;
use leptoskit_auth::SignedIn;
use leptoskit_axum::axum::Router;
use leptoskit_db::Context;
use leptoskit_db::Db;
use leptoskit_rpc as rpc;
use leptoskit_rpc::Identity;
use verily_api::DraftInput;
use verily_app::ops::SaveAction;
use verily_backend::Backend;
use verily_backend::BackendHandle;
use verily_backend::partner_http;
use verily_backend::schema::Account;
use verily_rewards::PlantedGateway;
use verily_rewards::Rewards;
use verily_rewards::RewardsHandle;
use verily_rewards::RunMode;

/// What an App calls. Each request and its answer are held against the document
/// that describes them.
pub fn router(db: Db, backend: BackendHandle) -> Router {
	openapi::checked(partner_http::router(db, backend))
}

/// The backend's pieces on a fresh in-memory database.
pub struct World {
	pub db: Db,
	pub auth: Auth,
	pub rewards: Arc<Rewards>,
	pub backend: BackendHandle,
}

/// One signed-in person.
#[derive(Clone)]
pub struct Person {
	pub signed_in: SignedIn,
	pub identity: Identity,
}

impl Person {
	pub fn account(&self) -> leptoskit_db::Id<leptoskit_auth::Account> {
		self.signed_in.account
	}
}

/// Rewards on the planted test gateway: funding is read back from accounts
/// a test plants, and nothing else.
pub fn planted_rewards() -> Rewards {
	let secrets = verily_rewards::config::secrets_from_pairs(std::iter::empty::<(&str, &str)>());
	Rewards::from_secrets(&secrets, RunMode::Test)
		.unwrap()
		.with_arbiter(solana_kit_core::Address::from_bytes([0xa1; 32]))
		.with_planted(PlantedGateway::new())
		.unwrap()
}

pub async fn world() -> World {
	let db = leptoskit_db::testing::sqlite().await;
	world_on(db)
}

pub async fn world_with(rewards: Rewards) -> World {
	let db = leptoskit_db::testing::sqlite().await;
	build_world(db, rewards)
}

/// The usual planted rewards on a caller's database, such as a migrated
/// Postgres one.
pub fn world_on(db: Db) -> World {
	build_world(db, planted_rewards())
}

pub fn build_world(db: Db, rewards: Rewards) -> World {
	let auth = Auth::builder(&db, Keys::single("test", [7; 32]))
		.mailer(leptoskit_auth::Mailbox::new())
		.dev_sign_in()
		.on_sign_up::<Account>()
		.build()
		.unwrap();
	let rewards = Arc::new(rewards);
	let backend = BackendHandle::new(Backend::for_test(
		rewards.clone(),
		Arc::new(verily_verification::Verification::closed().unwrap()),
		Some(auth.clone()),
		Some(db.clone()),
	));
	World {
		db,
		auth,
		rewards,
		backend,
	}
}

impl World {
	/// Signs `email` in, as the development sign-in does.
	pub async fn person(&self, email: &str) -> Person {
		let sign_in = self
			.auth
			.dev_sign_in(email, &RequestInfo::default())
			.await
			.unwrap();
		let signed_in = sign_in.signed_in();
		let identity =
			Identity::new(self.context(leptoskit_auth::context(Some(signed_in.clone()))))
				.with_caller(signed_in.session.to_string());
		Person {
			signed_in,
			identity,
		}
	}

	/// Same actor and storage, with the server's signature requirement enabled.
	pub fn requiring_signatures(&self, person: &Person) -> Identity {
		let config = [(
			"VERILY_CAPTURE_SIGNATURE_MODE".to_owned(),
			"required".to_owned(),
		)]
		.into();
		let verifier = verily_verification::Verification::from_env(&config, false).unwrap();
		let mut backend = Backend::for_test(
			self.rewards.clone(),
			Arc::new(verifier),
			Some(self.auth.clone()),
			Some(self.db.clone()),
		);
		backend.evidence_store = self.backend.0.evidence_store.clone();
		Identity::new(
			leptoskit_auth::context(Some(person.signed_in.clone()))
				.with(RewardsHandle(self.rewards.clone()))
				.with(BackendHandle::new(backend)),
		)
		.with_caller(person.signed_in.session.to_string())
	}

	/// Nobody signed in, with the backend on the context as the host puts it.
	pub fn anonymous(&self) -> Identity {
		Identity::new(self.context(leptoskit_auth::context(None)))
	}

	fn context(&self, context: Context) -> Context {
		context
			.with(RewardsHandle(self.rewards.clone()))
			.with(self.backend.clone())
	}

	pub fn call<O: rpc::Operation>(
		&self,
		who: &Identity,
		op: O,
	) -> impl Future<Output = rpc::Result<O::Output>> + Send {
		let db = self.db.clone();
		let who = who.clone();
		// Dispatch grew past clippy's large-future limit on this pin.
		Box::pin(async move { rpc::server::call_as(&db, who, None, op).await })
	}

	/// Puts the development seed's actions in the catalogue.
	pub async fn seed(&self) -> usize {
		verily_backend::seed_development(&self.db, &self.rewards)
			.await
			.unwrap()
	}

	pub async fn grant_reviewer(&self, person: &Person) {
		verily_backend::serve::grant_reviewer(
			&self.db.system("grant review in a test"),
			person.account(),
		)
		.await
		.unwrap();
	}

	/// Submit a pinned storage version through the actual reservation and
	/// confirmation operations. The caller has already opened capture.
	pub async fn submit_review_media(
		&self,
		who: &Person,
		attempt: &str,
		requirement: &str,
		mime: &str,
	) {
		use verily_app::ops::ConfirmMediaUpload;
		use verily_app::ops::RequestMediaUpload;
		use verily_app::ops::SubmitMediaProof;
		use verily_verification::storage::EvidenceStore;

		let bytes = &media_fixture(mime);
		let plan = self
			.call(
				&who.identity,
				RequestMediaUpload {
					attempt_id: attempt.to_owned(),
					requirement_id: requirement.to_owned(),
					mime_type: mime.to_owned(),
					byte_length: i64::try_from(bytes.len()).unwrap(),
				},
			)
			.await
			.unwrap();
		let EvidenceStore::Local(store) = self.backend.0.evidence_store.as_ref() else {
			panic!("tests require local evidence");
		};
		let (version_id, inspection) = store.put_bytes(&plan.object_key, mime, bytes).unwrap();
		self.call(
			&who.identity,
			ConfirmMediaUpload {
				reservation_id: plan.reservation_id.clone(),
				version_id,
				expected_sha256_hex: inspection.sha256_digest,
			},
		)
		.await
		.unwrap();
		self.call(
			&who.identity,
			SubmitMediaProof {
				attempt_id: attempt.to_owned(),
				requirement_id: requirement.to_owned(),
				reservation_id: plan.reservation_id,
			},
		)
		.await
		.unwrap();
	}
}

/// The shortest file whose container is `mime`, as storage sniffs it.
pub fn media_fixture(mime: &str) -> Vec<u8> {
	let start: &[u8] = match mime {
		"image/jpeg" => &[0xff, 0xd8, 0xff, 0xe0],
		"image/png" => b"\x89PNG\r\n\x1a\n",
		"audio/mp4" => b"\0\0\0\x14ftypM4A \0\0\0\0isom",
		"video/mp4" => b"\0\0\0\x14ftypmp42\0\0\0\0isom",
		_ => panic!("no fixture for {mime}"),
	};
	[start, b"review fixture"].concat()
}

/// Waits up to two seconds for `check` to hold: work a mutation runs after
/// it commits.
pub async fn eventually<F, Fut>(mut check: F) -> bool
where
	F: FnMut() -> Fut,
	Fut: Future<Output = bool>,
{
	for _ in 0..200 {
		if check().await {
			return true;
		}
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
	false
}

pub fn assert_unauthorized<T: std::fmt::Debug>(result: rpc::Result<T>) {
	assert!(
		matches!(result, Err(rpc::Error::Unauthorized(_))),
		"expected Unauthorized, got {result:?}"
	);
}

pub fn assert_not_found<T: std::fmt::Debug>(result: rpc::Result<T>) {
	assert!(
		matches!(result, Err(rpc::Error::NotFound(_))),
		"expected NotFound, got {result:?}"
	);
}

pub fn assert_invalid<T: std::fmt::Debug>(result: rpc::Result<T>, code: &str) {
	match result {
		Err(rpc::Error::Invalid(message)) => assert_eq!(message, code),
		other => panic!("expected Invalid({code}), got {other:?}"),
	}
}

pub fn assert_conflict<T: std::fmt::Debug>(result: rpc::Result<T>, code: &str) {
	match result {
		Err(rpc::Error::Conflict(message)) => assert_eq!(message, code),
		other => panic!("expected Conflict({code}), got {other:?}"),
	}
}

pub fn assert_forbidden<T: std::fmt::Debug>(result: rpc::Result<T>, code: &str) {
	match result {
		Err(rpc::Error::Forbidden(message)) => assert_eq!(message, code),
		other => panic!("expected Forbidden({code}), got {other:?}"),
	}
}

/// A save of `draft` that chooses no id for a new one.
pub fn save_draft(draft: DraftInput) -> SaveAction {
	SaveAction {
		draft,
		new_id: None,
	}
}

/// A SHA-256 hex digest that looks like one the capture plugin reports.
pub fn digest(byte: u8) -> String {
	format!("{byte:02x}").repeat(32)
}
