//! What an App's owner sees of its keys and its signing secret: when each key
//! was made, last used and revoked, and until when an old secret still signs.

mod support;

use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::response::Response;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::Read as _;
use leptoskit_db::Statement;
use leptoskit_rpc as rpc;
use support::Person;
use support::World;
use support::assert_conflict;
use support::eventually;
use support::world;
use support::world_on;
use tokio::task::JoinSet;
use tower::ServiceExt as _;
use verily_api::SigningSecretState;
use verily_api::VerilyAppKey;
use verily_api::VerilyAppRow as App;
use verily_api::VerilyAppSecretRotated;
use verily_app::ops::CreateApp;
use verily_app::ops::ListMyApps;
use verily_app::ops::RevokeAppKey;
use verily_app::ops::RotateAppKey;
use verily_app::ops::RotateAppWebhookSecret;
use verily_app::ops::UpdateApp;
use verily_backend::partner_http::router;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::NewModerationCaseRow;
use verily_backend::schema::VerilyAppKeyRow;
use verily_backend::schema::VerilyAppRow;

/// Every partner route that takes a key. No App has the id in these paths.
const ROUTES: [(&str, &str); 9] = [
	("POST", "/api/v1/confirmations"),
	("POST", "/api/v1/actions"),
	("GET", "/api/v1/actions?actionKey=daily-walk"),
	(
		"GET",
		"/api/v1/actions/0198bc26-4be5-7ca0-94d2-000000000a01",
	),
	(
		"POST",
		"/api/v1/actions/0198bc26-4be5-7ca0-94d2-000000000a01/publish",
	),
	(
		"POST",
		"/api/v1/actions/0198bc26-4be5-7ca0-94d2-000000000a01/pause",
	),
	("POST", "/api/v1/links/exchange"),
	("POST", "/api/v1/verification-requests"),
	(
		"POST",
		"/api/v1/verification-requests/0198bc26-4be5-7ca0-94d2-000000000a01/receipt",
	),
];
const FIND: (&str, &str) = ROUTES[2];

/// The version of an App's secret, the key it's made with, when it was made,
/// the old secret from before there were versions, and when the App was last
/// written.
type Stored = (
	i64,
	Option<String>,
	Option<DateTime<Utc>>,
	Option<String>,
	DateTime<Utc>,
);

/// An App with two working keys, `old` and `new`, and its owner.
struct Scene {
	world: World,
	owner: Person,
	app: String,
	old: Key,
	new: Key,
}

struct Key {
	id: String,
	secret: String,
}

impl Scene {
	async fn on(world: World) -> Self {
		let owner = world.person("owner@example.test").await;
		let create = CreateApp {
			name: "Hiker".into(),
			slug: "hiker".into(),
			webhook_url: None,
		};
		let created = world.call(&owner.identity, create).await.unwrap();
		let app = created.app.id;
		let rotate = RotateAppKey {
			app_id: app.clone(),
		};
		let next = world.call(&owner.identity, rotate).await.unwrap();
		Self {
			owner,
			app,
			old: Key {
				id: created.app.keys[0].id.clone(),
				secret: created.api_key_once,
			},
			new: Key {
				id: next.key_id,
				secret: next.api_key_once,
			},
			world,
		}
	}

	async fn new() -> Self {
		Self::on(world().await).await
	}

	fn db(&self) -> Db {
		self.world.db.system("app key test")
	}

	/// What the owner's page is told.
	async fn page(&self) -> App {
		let list = ListMyApps {};
		let mut apps = self.world.call(&self.owner.identity, list).await.unwrap();
		assert_eq!(apps.len(), 1);
		apps.remove(0)
	}

	async fn shown(&self, key: &Key) -> VerilyAppKey {
		let mut keys = self.page().await.keys.into_iter();
		keys.find(|row| row.id == key.id).unwrap()
	}

	async fn used(&self, key: &Key) -> Option<DateTime<Utc>> {
		let id = Id::from_uuid(key.id.parse().unwrap());
		let row = VerilyAppKeyRow::get(&self.db(), id).await.unwrap();
		row.last_used_at
	}

	async fn set_used(&self, key: &Key, at: Option<DateTime<Utc>>) {
		VerilyAppKeyRow::update()
			.filter(|row| row.id.eq(Id::from_uuid(key.id.parse().unwrap())))
			.set(|row| row.last_used_at, at)
			.run(&self.db())
			.await
			.unwrap();
	}

	async fn revoke(&self, key: &Key) {
		let revoke = RevokeAppKey {
			app_id: self.app.clone(),
			key_id: key.id.clone(),
		};
		self.world.call(&self.owner.identity, revoke).await.unwrap();
	}

	async fn rotate_secret(&self) {
		self.rotate_from(None).await.unwrap();
	}

	/// Asks for the next secret as a page that showed this version of it.
	async fn rotate_from(&self, seen_version: Option<i64>) -> rpc::Result<VerilyAppSecretRotated> {
		let rotate = RotateAppWebhookSecret {
			app_id: self.app.clone(),
			seen_version,
		};
		self.world.call(&self.owner.identity, rotate).await
	}

	/// Leaves the App as one that never had a secret.
	async fn take_secret(&self) {
		self.change_app(|app| {
			app.webhook_secret_version = 0;
			app.webhook_key_id = None;
			app.webhook_secret_rotated_at = None;
			app.legacy_webhook_secret = None;
		})
		.await;
	}

	async fn stored(&self) -> Stored {
		let id = Id::from_uuid(self.app.parse().unwrap());
		let app = VerilyAppRow::get(&self.db(), id).await.unwrap();
		(
			app.webhook_secret_version,
			app.webhook_key_id,
			app.webhook_secret_rotated_at,
			app.legacy_webhook_secret,
			app.updated_at,
		)
	}

	async fn change_app(&self, edit: impl FnOnce(&mut VerilyAppRow)) {
		let id = Id::from_uuid(self.app.parse().unwrap());
		let mut app = VerilyAppRow::get(&self.db(), id).await.unwrap();
		edit(&mut app);
		app.save(&self.db()).await.unwrap();
	}

	/// The version of the signing secret, and until when the last one signs.
	async fn secret(&self) -> (bool, Option<i64>, Option<i64>) {
		let app = self.page().await;
		(
			app.webhook_signed,
			app.signing_secret_version,
			app.previous_secret_until_unix,
		)
	}
}

/// Sends a request, waits for its answer, and then for what the server does
/// after it.
async fn send(world: &World, key: &str, route: (&str, &str)) -> Response {
	let response = send_at(world, key, route, Utc::now().timestamp()).await;
	settled().await;
	response
}

async fn send_at(world: &World, key: &str, (method, path): (&str, &str), at: i64) -> Response {
	let request = Request::builder()
		.method(method)
		.uri(path)
		.header("authorization", format!("Bearer {key}"))
		.header("verily-timestamp", at)
		.header("content-type", "application/json")
		.body(Body::from("{}"))
		.unwrap();
	router(world.db.clone(), world.backend.clone())
		.oneshot(request)
		.await
		.unwrap()
}

/// Waits until the server does nothing more. Only for the tests on `SQLite`: a
/// Postgres connection is a task that goes on.
async fn settled() {
	let tasks = tokio::runtime::Handle::current().metrics();
	let ended = eventually(|| std::future::ready(tasks.num_alive_tasks() == 0)).await;
	assert!(ended, "the server still works on something");
}

async fn recorded(scene: &Scene, key: &Key) -> bool {
	eventually(async || is_now(scene.used(key).await)).await
}

fn is_now(at: Option<DateTime<Utc>>) -> bool {
	at.is_some_and(|at| (Utc::now() - at).abs() < Duration::seconds(30))
}

#[tokio::test]
async fn every_route_records_the_use_of_the_key_that_made_the_request() {
	let scene = Scene::new().await;
	assert_eq!(scene.used(&scene.old).await, None);
	assert_eq!(scene.used(&scene.new).await, None);
	for route in ROUTES {
		for (key, other) in [(&scene.new, &scene.old), (&scene.old, &scene.new)] {
			scene.set_used(key, None).await;
			scene.set_used(other, None).await;
			// Most of these ask for nothing that exists. The key worked anyway.
			let status = send(&scene.world, &key.secret, route).await.status();
			assert_ne!(status, StatusCode::UNAUTHORIZED, "{route:?}");
			assert!(!status.is_server_error(), "{route:?} {status}");
			assert!(is_now(scene.used(key).await), "{route:?}");
			assert_eq!(scene.used(other).await, None, "{route:?}");
		}
	}
}

#[tokio::test]
async fn a_request_with_a_wrong_clock_or_over_the_limit_used_its_key_too() {
	let scene = Scene::new().await;
	for route in ROUTES {
		scene.set_used(&scene.new, None).await;
		let late = Utc::now().timestamp() - 600;
		let answer = send_at(&scene.world, &scene.new.secret, route, late).await;
		settled().await;
		assert!(answer.status().is_client_error(), "{route:?}");
		assert!(is_now(scene.used(&scene.new).await), "{route:?}");
	}

	scene
		.change_app(|app| {
			app.rate_window_started_at = Some(Utc::now());
			app.rate_window_count = 120;
		})
		.await;
	scene.set_used(&scene.new, None).await;
	let answer = send(&scene.world, &scene.new.secret, FIND).await;
	assert_eq!(answer.status(), StatusCode::TOO_MANY_REQUESTS);
	assert!(is_now(scene.used(&scene.new).await));
}

#[tokio::test]
async fn a_request_that_no_working_key_made_is_no_use() {
	for stopped in ["wrong", "revoked", "held", "off", "disabled", "closed"] {
		let scene = Scene::new().await;
		let mut secret = scene.new.secret.clone();
		match stopped {
			"wrong" => secret.push('x'),
			"revoked" => scene.revoke(&scene.new).await,
			"held" => {
				NewModerationCaseRow {
					reporter_id: scene.owner.account(),
					owner_id: Some(scene.owner.account()),
					target_kind: "app".into(),
					target_id: scene.app.clone(),
					reason: "fraud".into(),
					holds_on_report: false,
					status: "held".into(),
					assigned_moderator_id: None,
					notes: None,
				}
				.insert(&scene.db())
				.await
				.unwrap();
			}
			"off" => scene.change_app(|app| app.active = false).await,
			"disabled" => {
				let info = leptoskit_auth::RequestInfo::default();
				let account = scene.owner.account();
				scene.world.auth.disable(account, &info).await.unwrap();
			}
			_ => {
				NewAccountClosureRow {
					account_id: scene.owner.account(),
				}
				.insert(&scene.db())
				.await
				.unwrap();
			}
		}
		for route in ROUTES {
			let status = send(&scene.world, &secret, route).await.status();
			assert!(
				[StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN].contains(&status),
				"{stopped} {route:?} {status}"
			);
			for key in [&scene.old, &scene.new] {
				assert_eq!(scene.used(key).await, None, "{stopped} {route:?}");
			}
		}
	}
}

/// Counts what is written to a key's last use from now on.
async fn count_writes(db: &Db) {
	db.run_script(
		"CREATE TABLE writes (n INTEGER);
		 CREATE TRIGGER count_writes AFTER UPDATE OF last_used_at ON verily_app_keys
		 BEGIN INSERT INTO writes VALUES (1); END;",
	)
	.await
	.unwrap();
}

async fn writes(db: &Db) -> usize {
	let all = Statement::new("SELECT n FROM writes", vec![]);
	db.fetch(all).await.unwrap().len()
}

#[tokio::test]
async fn a_busy_key_is_written_about_once_a_minute() {
	let scene = Scene::new().await;
	let key = &scene.new;
	count_writes(&scene.db()).await;
	for _ in 0..3 {
		send(&scene.world, &key.secret, FIND).await;
	}
	assert_eq!(writes(&scene.db()).await, 1);

	// The clock of another server can be a little ahead of this one's.
	for (age, again) in [(-20, false), (0, false), (50, false), (61, true)] {
		let before = Utc::now() - Duration::seconds(age);
		scene.set_used(key, Some(before)).await;
		let stored = scene.used(key).await;
		let count = writes(&scene.db()).await;
		send(&scene.world, &key.secret, FIND).await;
		let now = scene.used(key).await;
		assert_eq!(now != stored, again, "{age}");
		assert_eq!(writes(&scene.db()).await, count + usize::from(again));
		assert!(is_now(now) || !again);
	}
}

#[tokio::test]
async fn a_use_that_cannot_be_recorded_changes_no_answer() {
	let scene = Scene::new().await;
	let mut answers = Vec::new();
	for route in ROUTES {
		answers.push(send(&scene.world, &scene.new.secret, route).await.status());
	}
	scene.set_used(&scene.new, None).await;
	scene
		.db()
		.run_script(
			"CREATE TRIGGER fail BEFORE UPDATE OF last_used_at ON verily_app_keys
			 BEGIN SELECT RAISE(ABORT, 'no'); END;",
		)
		.await
		.unwrap();
	for (route, answer) in ROUTES.into_iter().zip(answers) {
		let again = send(&scene.world, &scene.new.secret, route).await.status();
		assert_eq!(again, answer, "{route:?}");
	}
	assert_eq!(scene.used(&scene.new).await, None);
}

/// Sends this many requests with a key that nobody used for five minutes, at
/// once. Each has the same answer as one that comes alone.
async fn all_at_once(scene: &Scene, key: &Key, route: (&str, &str), count: usize) {
	let world = &scene.world;
	let mut requests = JoinSet::new();
	let alone = send_at(world, &key.secret, route, Utc::now().timestamp()).await;
	assert!(recorded(scene, key).await, "{route:?}");
	let before = Utc::now() - Duration::minutes(5);
	scene.set_used(key, Some(before)).await;
	for _ in 0..count {
		let world = World {
			db: world.db.clone(),
			auth: world.auth.clone(),
			rewards: world.rewards.clone(),
			backend: world.backend.clone(),
		};
		let (key, (method, path)) = (key.secret.clone(), route);
		let (method, path) = (method.to_owned(), path.to_owned());
		requests.spawn(async move {
			let now = Utc::now().timestamp();
			let response = send_at(&world, &key, (&method, &path), now).await;
			response.status()
		});
	}
	for status in requests.join_all().await {
		assert_eq!(status, alone.status(), "{route:?}");
	}
}

#[tokio::test]
async fn many_requests_at_once_record_one_use() {
	let scene = Scene::new().await;
	count_writes(&scene.db()).await;
	let mut expected = 0;
	for route in [FIND, ("POST", "/api/v1/links/exchange")] {
		scene.set_used(&scene.new, None).await;
		all_at_once(&scene, &scene.new, route, 20).await;
		settled().await;
		assert!(is_now(scene.used(&scene.new).await));
		// The test's own two, the request that came alone, and one of the 20.
		expected += 4;
		assert_eq!(writes(&scene.db()).await, expected, "{route:?}");
	}
	assert_eq!(scene.used(&scene.old).await, None);
}

/// A request never waits for its key's row. Here somebody holds it, as the
/// owner does while they revoke the key.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_keys_test with PostGIS"]
async fn postgres_requests_are_answered_while_their_key_is_locked() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), "/verily_app_keys_test");
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let scene = Scene::on(world_on(db)).await;
	let key = Id::<VerilyAppKeyRow>::from_uuid(scene.new.id.parse().unwrap());

	for route in ROUTES {
		scene.set_used(&scene.new, None).await;
		let holder = scene.db().begin().await.unwrap();
		VerilyAppKeyRow::update()
			.filter(|row| row.id.eq(key))
			.set(|row| row.revoked_at, None::<DateTime<Utc>>)
			.run(&holder)
			.await
			.unwrap();
		let now = Utc::now().timestamp();
		let answer = tokio::time::timeout(
			std::time::Duration::from_secs(10),
			send_at(&scene.world, &scene.new.secret, route, now),
		)
		.await
		.unwrap_or_else(|_| panic!("{route:?} waits for its key"));
		assert!(!answer.status().is_server_error(), "{route:?}");
		assert_ne!(answer.status(), StatusCode::UNAUTHORIZED, "{route:?}");
		holder.commit().await.unwrap();
		assert!(recorded(&scene, &scene.new).await, "{route:?}");
	}

	for route in [FIND, ("POST", "/api/v1/links/exchange")] {
		scene.set_used(&scene.new, None).await;
		all_at_once(&scene, &scene.new, route, 6).await;
		assert!(recorded(&scene, &scene.new).await, "{route:?}");
	}

	// The owner revokes a key while its server goes on sending.
	scene.revoke(&scene.new).await;
	for _ in 0..5 {
		let rotate = RotateAppKey {
			app_id: scene.app.clone(),
		};
		let next = scene.world.call(&scene.owner.identity, rotate).await;
		let next = next.unwrap();
		let key = Key {
			id: next.key_id,
			secret: next.api_key_once,
		};
		let now = Utc::now().timestamp();
		let request = || send_at(&scene.world, &key.secret, FIND, now);
		let (a, b, c, ()) = tokio::join!(request(), request(), request(), scene.revoke(&key));
		for answer in [a, b, c] {
			assert!(!answer.status().is_server_error(), "{}", answer.status());
		}
		assert!(scene.shown(&key).await.revoked_at_unix.is_some());
	}
}

#[tokio::test]
async fn the_owner_sees_when_each_key_was_made_used_and_revoked_but_never_its_hash() {
	let scene = Scene::new().await;
	let made = scene.shown(&scene.old).await;
	let made_at = made.created_at_unix.unwrap();
	assert!((Utc::now().timestamp() - made_at).abs() < 30);
	assert_eq!((made.last_used_at_unix, made.revoked_at_unix), (None, None));

	send(&scene.world, &scene.old.secret, FIND).await;
	let used = scene.shown(&scene.old).await.last_used_at_unix;
	let stored = scene.used(&scene.old).await.unwrap();
	assert_eq!(used, Some(stored.timestamp()));
	assert_eq!(scene.shown(&scene.new).await.last_used_at_unix, None);

	scene.revoke(&scene.old).await;
	let old = scene.shown(&scene.old).await;
	assert!(old.revoked);
	assert!((Utc::now().timestamp() - old.revoked_at_unix.unwrap()).abs() < 30);
	assert_eq!(
		(old.created_at_unix, old.last_used_at_unix),
		(Some(made_at), used)
	);
	// Revoking it again keeps the first date.
	scene.revoke(&scene.old).await;
	assert_eq!(scene.shown(&scene.old).await, old);
	let new = scene.shown(&scene.new).await;
	assert_eq!((new.revoked, new.revoked_at_unix), (false, None));

	let page = serde_json::to_string(&scene.page().await).unwrap();
	for key in [&scene.old, &scene.new] {
		let id = Id::from_uuid(key.id.parse().unwrap());
		let row = VerilyAppKeyRow::get(&scene.db(), id).await.unwrap();
		assert!(!page.contains(&row.key_hash), "the page has a key's hash");
		assert!(!page.contains(&key.secret), "the page has a key");
	}

	// Turning the App off stops a key without revoking it by itself.
	let off = UpdateApp {
		app_id: scene.app.clone(),
		name: "Hiker".into(),
		webhook_url: None,
		active: false,
	};
	let app = scene.world.call(&scene.owner.identity, off).await.unwrap();
	let new = app.keys.iter().find(|key| key.id == scene.new.id).unwrap();
	assert_eq!((new.revoked, new.revoked_at_unix), (true, None));
	assert!(new.created_at_unix.is_some());
}

#[tokio::test]
async fn the_owner_sees_which_secret_signs_and_until_when_the_last_one_does() {
	let day = Duration::hours(24);
	let ends = |rotated: DateTime<Utc>| Some((rotated + day).timestamp());
	let rotated = async |scene: &Scene| {
		let id = Id::from_uuid(scene.app.parse().unwrap());
		let app = VerilyAppRow::get(&scene.db(), id).await.unwrap();
		app.webhook_secret_rotated_at.unwrap()
	};

	// A new App has its first secret, which has nothing before it.
	let scene = Scene::new().await;
	assert_eq!(scene.secret().await, (true, Some(1), None));
	scene.rotate_secret().await;
	let first = rotated(&scene).await;
	assert_eq!(scene.secret().await, (true, Some(2), ends(first)));
	// Two in a row can fall into the same millisecond, and SQLite keeps no less.
	let first = first - Duration::hours(1);
	scene
		.change_app(|app| app.webhook_secret_rotated_at = Some(first))
		.await;
	scene.rotate_secret().await;
	let second = rotated(&scene).await;
	assert!(second > first);
	assert_eq!(scene.secret().await, (true, Some(3), ends(second)));
	let almost = Utc::now() - day + Duration::minutes(1);
	scene
		.change_app(|app| app.webhook_secret_rotated_at = Some(almost))
		.await;
	assert_eq!(scene.secret().await, (true, Some(3), ends(almost)));
	scene
		.change_app(|app| app.webhook_secret_rotated_at = Some(Utc::now() - day))
		.await;
	assert_eq!(scene.secret().await, (true, Some(3), None));

	// A secret from before there were versions signs on until its overlap ends.
	let scene = Scene::new().await;
	scene
		.change_app(|app| {
			app.webhook_secret_version = 0;
			app.webhook_key_id = None;
			app.legacy_webhook_secret = Some("whsec_old".into());
		})
		.await;
	assert_eq!(scene.secret().await, (true, Some(0), None));
	scene.rotate_secret().await;
	let first = rotated(&scene).await;
	assert_eq!(scene.secret().await, (true, Some(1), ends(first)));
	scene
		.change_app(|app| app.webhook_secret_rotated_at = Some(Utc::now() - day))
		.await;
	assert_eq!(scene.secret().await, (true, Some(1), None));
	verily_backend::jobs::run_cleanup_sweeps(&scene.world.db)
		.await
		.unwrap();
	assert_eq!(scene.secret().await, (true, Some(1), None));
}

#[tokio::test]
async fn an_app_without_a_secret_gets_its_first_with_nothing_before_it() {
	let scene = Scene::new().await;
	scene.take_secret().await;
	assert_eq!(scene.secret().await, (false, Some(0), None));
	scene.rotate_secret().await;
	assert_eq!(scene.secret().await, (true, Some(1), None));
}

/// Two tabs show an App without a secret, and both offer its first.
#[tokio::test]
async fn a_page_from_before_the_first_secret_cannot_replace_it() {
	let scene = Scene::new().await;
	scene.take_secret().await;
	let (_, shown, _) = scene.secret().await;
	assert_eq!(shown, Some(0));

	scene.rotate_from(shown).await.unwrap();
	let first = scene.stored().await;
	assert_eq!(scene.secret().await, (true, Some(1), None));
	assert_conflict(scene.rotate_from(shown).await, "secretChanged");
	// The first still signs, and alone.
	assert_eq!(scene.secret().await, (true, Some(1), None));
	assert_eq!(scene.stored().await, first);
}

/// A second rotation would stop the secret that the App's server still uses.
#[tokio::test]
async fn a_page_from_before_a_rotation_cannot_rotate_again() {
	let scene = Scene::new().await;
	let (_, shown, _) = scene.secret().await;
	assert_eq!(shown, Some(1));
	scene.rotate_from(shown).await.unwrap();
	let (rotated, secret) = (scene.stored().await, scene.secret().await);
	assert!(matches!(secret, (true, Some(2), Some(_))));

	assert_conflict(scene.rotate_from(shown).await, "secretChanged");
	assert_eq!(scene.secret().await, secret);
	assert_eq!(scene.stored().await, rotated);

	// The page reads the App again, and then its owner can.
	scene.rotate_from(secret.1).await.unwrap();
	assert_eq!(scene.secret().await.1, Some(3));
}

#[tokio::test]
async fn two_presses_at_once_make_one_secret() {
	let scene = Scene::new().await;
	scene.take_secret().await;
	let (a, b) = tokio::join!(scene.rotate_from(Some(0)), scene.rotate_from(Some(0)));
	assert_eq!([&a, &b].iter().filter(|made| made.is_ok()).count(), 1);
	assert_eq!(scene.secret().await, (true, Some(1), None));
}

/// Its version is 0 too, but it has a secret that goes on signing.
#[tokio::test]
async fn a_secret_from_before_there_were_versions_is_rotated_once() {
	let scene = Scene::new().await;
	scene
		.change_app(|app| {
			app.webhook_secret_version = 0;
			app.webhook_key_id = None;
			app.legacy_webhook_secret = Some("whsec_old".into());
		})
		.await;
	scene.rotate_from(Some(0)).await.unwrap();
	let secret = scene.secret().await;
	assert!(matches!(secret, (true, Some(1), Some(_))));
	assert_conflict(scene.rotate_from(Some(0)).await, "secretChanged");
	assert_eq!(scene.secret().await, secret);
	let (_, _, _, old, _) = scene.stored().await;
	assert_eq!(old.as_deref(), Some("whsec_old"));
}

/// Verily can't tell what signs for such an App, so it changes nothing.
#[tokio::test]
async fn a_version_without_its_key_is_never_rotated() {
	let scene = Scene::new().await;
	scene.change_app(|app| app.webhook_key_id = None).await;
	assert_eq!(scene.secret().await, (false, Some(1), None));
	let before = scene.stored().await;
	for seen in [None, Some(0), Some(1)] {
		let refused = scene.rotate_from(seen).await.unwrap_err();
		assert_eq!(refused.message(), "webhooksUnavailable", "{seen:?}");
	}
	assert_eq!(scene.stored().await, before);
}

/// Nothing signs for such an App either, but something says that it had a
/// secret, so it doesn't get a first one.
#[tokio::test]
async fn a_damaged_app_without_a_version_gets_no_first_secret() {
	type Damage = fn(&mut VerilyAppRow);
	let damages: [(&str, Damage); 4] = [
		("a key", |app| app.webhook_key_id = Some("a".repeat(64))),
		("a date", |app| {
			app.webhook_secret_rotated_at = Some(Utc::now());
		}),
		("a date and an old secret", |app| {
			app.webhook_secret_rotated_at = Some(Utc::now());
			app.legacy_webhook_secret = Some("whsec_old".into());
		}),
		("a blank old secret", |app| {
			app.legacy_webhook_secret = Some("   ".into());
		}),
	];
	let scene = Scene::new().await;
	for (damage, apply) in damages {
		scene.take_secret().await;
		scene.change_app(apply).await;
		assert_eq!(scene.secret().await, (false, Some(0), None), "{damage}");
		let before = scene.stored().await;
		for seen in [None, Some(0)] {
			let refused = scene.rotate_from(seen).await.unwrap_err();
			assert_eq!(refused.message(), "webhooksUnavailable", "{damage}");
		}
		assert_eq!(scene.stored().await, before, "{damage}");
	}
}

/// The page offers what the server says here, so both have to agree however
/// an App's row looks.
#[tokio::test]
async fn an_app_is_offered_a_secret_exactly_when_the_server_makes_one() {
	let scene = Scene::new().await;
	let (_, own, ..) = scene.stored().await;
	assert!(own.is_some());
	for version in 0..3 {
		for key in [None, own.clone(), Some("a".repeat(64))] {
			for date in [None, Some(Utc::now())] {
				for old in [None, Some("   "), Some("whsec_old")] {
					let state = match (version, &key, date, old) {
						// Only an App with no trace of a secret gets a first one.
						(0, None, None, None) => SigningSecretState::NotIssued,
						(0, None, None, Some("whsec_old")) => SigningSecretState::Signs,
						(1.., key, ..) if *key == own => SigningSecretState::Signs,
						_ => SigningSecretState::Unavailable,
					};
					let case = format!("{version} {key:?} {date:?} {old:?}");
					scene
						.change_app(|app| {
							app.webhook_secret_version = version;
							app.webhook_key_id.clone_from(&key);
							app.webhook_secret_rotated_at = date;
							app.legacy_webhook_secret = old.map(Into::into);
						})
						.await;
					let shown = scene.page().await;
					assert_eq!(shown.signing_secret_state, Some(state), "{case}");
					let sent = serde_json::to_string(&shown).unwrap();
					for private in [key.as_deref(), old].into_iter().flatten() {
						assert!(!sent.contains(private), "{case}");
					}

					let before = scene.stored().await;
					let made = scene.rotate_from(shown.signing_secret_version).await;
					if state == SigningSecretState::Unavailable {
						let refused = made.unwrap_err();
						assert_eq!(refused.message(), "webhooksUnavailable", "{case}");
						assert_eq!(scene.stored().await, before, "{case}");
					} else {
						assert!(made.is_ok(), "{case}");
						let shown = scene.page().await;
						let signs = Some(SigningSecretState::Signs);
						assert_eq!(shown.signing_secret_state, signs, "{case}");
						assert_eq!(shown.signing_secret_version, Some(version + 1), "{case}");
					}
				}
			}
		}
	}
}

/// The app and the server are updated apart. An older app names no version,
/// and an older server ignores the one it gets, as this one ignores
/// what it doesn't know.
#[tokio::test]
async fn an_app_that_names_no_version_rotates_as_before() {
	let sent = serde_json::json!({ "app_id": "first", "later": "than this" });
	let call: RotateAppWebhookSecret = serde_json::from_value(sent).unwrap();
	assert_eq!((call.app_id.as_str(), call.seen_version), ("first", None));

	let scene = Scene::new().await;
	for version in 2..4 {
		scene.rotate_from(None).await.unwrap();
		assert_eq!(scene.secret().await.1, Some(version));
	}
}
