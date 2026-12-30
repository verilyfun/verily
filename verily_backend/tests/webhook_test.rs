//! An App's owner sends a test event to see whether their server gets calls.

mod support;

use chrono::Duration;
use chrono::Utc;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_rpc as rpc;
use leptoskit_rpc::server::jobs::JobRow;
use leptoskit_rpc::server::jobs::JobState;
use leptoskit_rpc::testing::TestJobs;
use support::Person;
use support::World;
use support::assert_conflict;
use support::assert_forbidden;
use support::assert_not_found;
use support::assert_unauthorized;
use support::eventually;
use support::world;
use verily_api::SigningSecretState;
use verily_api::VerilyAppDeliveryRow;
use verily_app::ops::CreateApp;
use verily_app::ops::ListAppDeliveries;
use verily_app::ops::ListMyApps;
use verily_app::ops::ListMyModerationCases;
use verily_app::ops::SendWebhookTest;
use verily_app::ops::UpdateApp;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::NewModerationCaseRow;
use verily_backend::schema::NewVerilyAppWebhookDeliveryRow;
use verily_backend::schema::VerilyAppRow;
use verily_backend::schema::VerilyAppWebhookDeliveryRow;

/// An owner whose App has an address that Verily refuses to call, so no test
/// reaches the network.
struct Scene {
	world: World,
	owner: Person,
	app: String,
}

impl Scene {
	async fn new() -> Self {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let app = register(&world, &owner, "first").await;
		Self { world, owner, app }
	}

	fn db(&self) -> Db {
		self.world.db.system("webhook test")
	}

	async fn send(&self) -> rpc::Result<String> {
		send(&self.world, &self.owner, &self.app).await
	}

	async fn calls(&self) -> Vec<VerilyAppDeliveryRow> {
		let list = ListAppDeliveries {
			app_id: self.app.clone(),
		};
		self.world.call(&self.owner.identity, list).await.unwrap()
	}

	async fn change(&self, edit: impl FnOnce(&mut VerilyAppRow)) {
		let id = Id::from_uuid(self.app.parse().unwrap());
		let mut app = VerilyAppRow::get(&self.db(), id).await.unwrap();
		edit(&mut app);
		app.save(&self.db()).await.unwrap();
	}

	/// Gives the queued call another name. No worker takes one it doesn't know.
	async fn rename_call(&self, from: &str, to: &str) {
		let rename = format!("UPDATE rpc_jobs SET name = '{to}' WHERE name = '{from}'");
		self.db().run_script(&rename).await.unwrap();
	}

	async fn queued(&self) -> u64 {
		let jobs = JobRow::query().filter(|job| job.name.eq("deliver_event"));
		jobs.count(&self.db()).await.unwrap()
	}
}

async fn register(world: &World, owner: &Person, name: &str) -> String {
	let create = CreateApp {
		name: name.into(),
		slug: name.into(),
		webhook_url: Some("https://partner.example/hook".into()),
	};
	let app = world.call(&owner.identity, create).await.unwrap().app.id;
	VerilyAppRow::update()
		.filter(|row| row.id.eq(Id::from_uuid(app.parse().unwrap())))
		.set(
			|row| row.webhook_url,
			Some("https://127.0.0.1/hook".to_owned()),
		)
		.run(&world.db.system("webhook test"))
		.await
		.unwrap();
	app
}

async fn send(world: &World, who: &Person, app: &str) -> rpc::Result<String> {
	let send = SendWebhookTest { app_id: app.into() };
	world.call(&who.identity, send).await
}

#[tokio::test]
async fn a_test_is_called_at_once_and_only_once() {
	let scene = Scene::new().await;
	let id = scene.send().await.unwrap();
	let calls = scene.calls().await;
	let [call] = calls.as_slice() else {
		panic!("one call, not {}", calls.len());
	};
	assert_eq!((&call.id, call.event_type.as_str()), (&id, "webhook.test"));
	assert_eq!((call.status.as_str(), call.attempts), ("pending", 0));

	// The press queued the call itself.
	let jobs = JobRow::query().all(&scene.db()).await.unwrap();
	assert_eq!(jobs.len(), 1);
	assert_eq!(
		(jobs[0].name.as_str(), jobs[0].queue.as_str()),
		("deliver_event", "webhooks")
	);
	verily_backend::jobs::link_jobs();

	// A sweep that finds the event while its call still waits queues no other.
	scene.rename_call("deliver_event", "held").await;
	let sweeps = TestJobs::new(&scene.world.db);
	sweeps.advance(std::time::Duration::from_mins(1)).await;
	sweeps.run_jobs_until_idle().await;
	let sweep = JobRow::query()
		.filter(|job| job.name.eq("send_events"))
		.one(&scene.db())
		.await
		.unwrap();
	assert_eq!(sweep.state, JobState::Done);
	assert_eq!(scene.calls().await[0].status, "pending");
	assert_eq!(scene.queued().await, 0);
	scene.rename_call("held", "deliver_event").await;

	let worker =
		verily_backend::jobs::start_worker(scene.world.db.clone(), scene.world.backend.clone());
	assert!(eventually(async || scene.calls().await[0].status == "failed").await);
	drop(worker);
	// Nor does one that comes after it.
	sweeps.advance(std::time::Duration::from_mins(1)).await;
	sweeps.run_jobs_until_idle().await;
	let call = scene.calls().await.remove(0);
	assert_eq!((call.attempts, call.last_status_code), (1, None));
	assert_eq!(call.failure.as_deref(), Some("host_not_public"));
	assert_eq!((scene.queued().await, scene.calls().await.len()), (1, 1));
}

#[tokio::test]
async fn only_the_owner_of_an_app_in_use_can_send_one() {
	let scene = Scene::new().await;
	let stranger = scene.world.person("reader@example.test").await;
	register(&scene.world, &stranger, "second").await;
	let op = SendWebhookTest {
		app_id: scene.app.clone(),
	};
	assert_unauthorized(scene.world.call(&scene.world.anonymous(), op).await);
	assert_not_found(send(&scene.world, &stranger, &scene.app).await);

	let mut hold = NewModerationCaseRow {
		reporter_id: stranger.account(),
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
	assert_conflict(scene.send().await, "safetyHold");
	hold.status = "cleared".into();
	hold.save(&scene.db()).await.unwrap();

	let revoke = UpdateApp {
		app_id: scene.app.clone(),
		name: "first".into(),
		webhook_url: None,
		active: false,
	};
	let who = &scene.owner.identity;
	scene.world.call(who, revoke).await.unwrap();
	assert_forbidden(scene.send().await, "appInactive");
	NewAccountClosureRow {
		account_id: scene.owner.account(),
	}
	.insert(&scene.db())
	.await
	.unwrap();
	assert_forbidden(scene.send().await, "accountClosed");
	assert_eq!(scene.queued().await, 0);
}

#[tokio::test]
async fn the_owner_is_told_that_an_app_is_stopped_for_safety_and_why() {
	let scene = Scene::new().await;
	let reporter = scene.world.person("reader@example.test").await;
	let other = register(&scene.world, &scene.owner, "second").await;
	let stopped = async || {
		let apps = scene.world.call(&scene.owner.identity, ListMyApps {}).await;
		let mut apps: Vec<_> = apps
			.unwrap()
			.into_iter()
			.map(|app| (app.id, app.stopped))
			.collect();
		apps.sort();
		apps
	};
	let expected = |first: bool| {
		let mut apps = vec![(scene.app.clone(), first), (other.clone(), false)];
		apps.sort();
		apps
	};
	let cases = async |who: &Person| {
		let about = Some(scene.app.clone());
		let list = ListMyModerationCases { about };
		scene.world.call(&who.identity, list).await.unwrap()
	};
	assert_eq!(stopped().await, expected(false));

	let mut hold = NewModerationCaseRow {
		reporter_id: reporter.account(),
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
	assert_eq!(stopped().await, expected(true));
	let found = cases(&scene.owner).await;
	assert_eq!(found.len(), 1);
	assert_eq!(found[0].target_id, scene.app);
	assert!(found[0].owned && found[0].held);
	// Not even whoever reported it is told.
	assert_eq!(cases(&reporter).await, []);

	hold.status = "cleared".into();
	hold.save(&scene.db()).await.unwrap();
	assert_eq!(stopped().await, expected(false));
	assert_eq!(cases(&scene.owner).await, []);
}

#[tokio::test]
async fn a_test_needs_an_address_and_a_secret() {
	let scene = Scene::new().await;
	let secret = async || {
		let list = ListMyApps {};
		let apps = scene.world.call(&scene.owner.identity, list).await.unwrap();
		(
			apps[0].webhook_signed,
			apps[0].signing_secret_state.unwrap(),
		)
	};
	assert_eq!(secret().await, (true, SigningSecretState::Signs));
	scene.change(|app| app.webhook_url = None).await;
	assert_conflict(scene.send().await, "webhookMissing");

	// Its secret comes from a key that this server doesn't have.
	scene
		.change(|app| {
			app.webhook_url = Some("https://127.0.0.1/hook".into());
			app.webhook_key_id = Some("b".repeat(64));
		})
		.await;
	assert_eq!(secret().await, (true, SigningSecretState::Unavailable));
	match scene.send().await {
		Err(rpc::Error::Retry(code)) => assert_eq!(code, "webhooksUnavailable"),
		other => panic!("{other:?}"),
	}

	scene
		.change(|app| {
			app.webhook_secret_version = 0;
			app.webhook_key_id = None;
		})
		.await;
	assert_eq!(secret().await, (false, SigningSecretState::NotIssued));
	assert_conflict(scene.send().await, "webhookSecretMissing");
	assert_eq!(scene.queued().await, 0);
}

#[tokio::test]
async fn an_app_gets_at_most_ten_tests_in_ten_minutes() {
	let scene = Scene::new().await;
	let other = register(&scene.world, &scene.owner, "second").await;
	for _ in 0..10 {
		scene.send().await.unwrap();
	}
	assert_conflict(scene.send().await, "tooManyTests");
	assert_eq!((scene.queued().await, scene.calls().await.len()), (10, 10));
	send(&scene.world, &scene.owner, &other).await.unwrap();

	// One of them is ten minutes old now, so there's room for one more.
	let app = Id::<VerilyAppRow>::from_uuid(scene.app.parse().unwrap());
	let first = VerilyAppWebhookDeliveryRow::query()
		.filter(|row| row.app_id.eq(app))
		.first(&scene.db())
		.await
		.unwrap()
		.unwrap();
	VerilyAppWebhookDeliveryRow::update()
		.filter(|row| row.id.eq(first.id))
		.set(|row| row.created_at, Utc::now() - Duration::minutes(10))
		.run(&scene.db())
		.await
		.unwrap();
	scene.send().await.unwrap();
	assert_conflict(scene.send().await, "tooManyTests");
}

/// Calls that were queued at the same moment keep their places.
#[tokio::test]
async fn calls_of_one_moment_are_listed_in_the_order_of_their_ids() {
	let scene = Scene::new().await;
	let moment = Utc::now();
	let mut ids = (0..60).map(|_| Id::new()).collect::<Vec<_>>();
	ids.sort_unstable();
	// The newest id is stored first, so the order they came in is another one.
	for id in ids.iter().rev() {
		let call = NewVerilyAppWebhookDeliveryRow {
			app_id: Id::from_uuid(scene.app.parse().unwrap()),
			event_type: "webhook.test".into(),
			dedupe_key: None,
			payload_json: "{}".into(),
			status: "delivered".into(),
			attempts: 1,
			last_status_code: Some(200),
			failure: None,
		};
		let stored = call.insert(&scene.db()).await.unwrap().id;
		VerilyAppWebhookDeliveryRow::update()
			.filter(|row| row.id.eq(stored))
			.set(|row| row.id, *id)
			.set(|row| row.created_at, moment)
			.run(&scene.db())
			.await
			.unwrap();
	}
	let newest = ids.iter().rev().take(50).map(ToString::to_string);
	let calls = scene.calls().await.into_iter().map(|call| call.id);
	assert_eq!(calls.collect::<Vec<_>>(), newest.collect::<Vec<_>>());
}
