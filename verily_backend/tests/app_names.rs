//! Registering an App: every allowed name works, and one creator has each
//! name once.

mod support;

use std::collections::BTreeSet;

use leptoskit_db::Db;
use leptoskit_db::Read as _;
use leptoskit_db::Statement;
use leptoskit_rpc as rpc;
use support::Person;
use support::World;
use support::assert_conflict;
use support::assert_invalid;
use support::world;
use support::world_on;
use verily_api::VerilyAppRow as App;
use verily_app::ops::AddAppRedirectUri;
use verily_app::ops::CreateApp;
use verily_app::ops::DescribeAppLink;
use verily_app::ops::ListMyApps;
use verily_app::ops::UpdateApp;
use verily_backend::schema::NewVerilyAppRow;

async fn create(world: &World, owner: &Person, name: &str, slug: &str) -> rpc::Result<App> {
	let create = CreateApp {
		name: name.into(),
		slug: slug.into(),
		webhook_url: None,
	};
	let created = world.call(&owner.identity, create).await?;
	Ok(created.app)
}

async fn apps(world: &World, owner: &Person) -> Vec<App> {
	world.call(&owner.identity, ListMyApps {}).await.unwrap()
}

/// The slug is `stem`, a dash, and eight random characters.
fn assert_suffixed(slug: &str, stem: &str) {
	let suffix = slug
		.strip_prefix(stem)
		.and_then(|rest| rest.strip_prefix('-'));
	assert!(
		suffix.is_some_and(|suffix| {
			suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
		}),
		"{slug} isn't {stem} and a suffix"
	);
}

#[tokio::test]
async fn a_name_without_a_latin_letter_registers() {
	const URI: &str = "com.example.nihongo://linked";
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let reader = world.person("reader@example.test").await;
	// The form sends an empty slug for such a name.
	for (name, slug) in [("日本語", ""), ("Клуб", "  ")] {
		let app = create(&world, &owner, name, slug).await.unwrap();
		assert_eq!(app.name, name);
		assert_suffixed(&app.slug, "app");

		let listed = apps(&world, &owner).await;
		let listed = listed.iter().find(|row| row.id == app.id).unwrap();
		assert_eq!(
			(listed.name.as_str(), listed.active),
			(name, true),
			"what the App's page shows"
		);

		let add = AddAppRedirectUri {
			app_id: app.id.clone(),
			uri: URI.into(),
		};
		world.call(&owner.identity, add).await.unwrap();
		let link = DescribeAppLink {
			app: app.slug,
			redirect_uri: URI.into(),
			state: None,
		};
		let view = world.call(&reader.identity, link).await.unwrap();
		assert_eq!((view.app_id, view.app_name.as_str()), (app.id, name));
	}
}

#[tokio::test]
async fn two_creators_may_use_one_name() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let bea = world.person("bea@example.test").await;
	let first = create(&world, &ada, "Walking Club", "walking-club").await;
	assert_eq!(first.unwrap().slug, "walking-club");
	let second = create(&world, &bea, "Walking Club", "walking-club").await;
	let second = second.unwrap();
	assert_eq!(second.name, "Walking Club");
	assert_suffixed(&second.slug, "walking-club");
}

#[tokio::test]
async fn a_creator_registers_a_name_once_until_that_app_is_turned_off() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let first = create(&world, &owner, "Walking Club", "walking-club")
		.await
		.unwrap();
	for (name, slug) in [
		("Walking Club", "walking-club"),
		(" Walking Club ", "another"),
		("Walking Club", ""),
	] {
		let again = create(&world, &owner, name, slug).await;
		assert_conflict(again, "duplicateAppName");
	}
	assert_eq!(apps(&world, &owner).await.len(), 1);
	// Names are compared exactly.
	create(&world, &owner, "Walking club", "walking-club")
		.await
		.unwrap();

	let turn_off = UpdateApp {
		app_id: first.id.clone(),
		name: first.name,
		webhook_url: None,
		active: false,
	};
	world.call(&owner.identity, turn_off).await.unwrap();
	let next = create(&world, &owner, "Walking Club", "walking-club")
		.await
		.unwrap();
	assert_ne!(next.id, first.id);
	assert!(next.active);
	// The first App keeps its slug, so a link to it never opens this one.
	assert_suffixed(&next.slug, "walking-club");
}

#[tokio::test]
async fn a_taken_slug_leaves_room_for_its_suffix() {
	let world = world().await;
	let ada = world.person("ada@example.test").await;
	let bea = world.person("bea@example.test").await;
	let long = "a".repeat(64);
	// The cut falls right behind this dash.
	let dashed = format!("{}-{}", "b".repeat(54), "b".repeat(9));
	for (wish, stem) in [
		(long.as_str(), "a".repeat(55)),
		(dashed.as_str(), "b".repeat(54)),
		("ends-", "ends".into()),
		("--", "app".into()),
	] {
		let first = create(&world, &ada, wish, wish).await.unwrap();
		assert_eq!(first.slug, wish);
		let mut slugs = BTreeSet::new();
		for round in 0..3 {
			let next = create(&world, &bea, &format!("{round} {wish}"), wish)
				.await
				.unwrap();
			assert_suffixed(&next.slug, &stem);
			assert!(next.slug.len() <= 64);
			slugs.insert(next.slug);
		}
		assert_eq!(slugs.len(), 3);
	}
}

#[tokio::test]
async fn a_slug_with_other_characters_or_too_many_is_refused() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	for slug in ["walking club", "日本語", "a_b"] {
		let refused = create(&world, &owner, "Walking Club", slug).await;
		assert_invalid(refused, "invalidSlug");
	}
	let refused = create(&world, &owner, "Walking Club", &"a".repeat(65)).await;
	assert_invalid(refused, "invalidRequest");
	assert_eq!(apps(&world, &owner).await.len(), 0);
}

/// Two requests at once, as from a second press: one creator gets one App,
/// and two creators each get theirs.
async fn simultaneous_registrations_agree(world: &World) {
	let ada = world.person("ada@example.test").await;
	let bea = world.person("bea@example.test").await;
	for round in 0..20 {
		let name = format!("Club {round}");
		let slug = format!("club-{round}");
		// Another slug, so that only the name can tell them apart.
		let (left, right) = tokio::join!(
			create(world, &ada, &name, &slug),
			create(world, &ada, &name, ""),
		);
		let refused = match (left, right) {
			(Ok(_), refused) | (refused, Ok(_)) => refused,
			(left, right) => panic!("both were refused: {left:?}, {right:?}"),
		};
		assert_conflict(refused, "duplicateAppName");

		let slug = format!("shared-{round}");
		let (left, right) = tokio::join!(
			create(world, &ada, &slug, &slug),
			create(world, &bea, &slug, &slug),
		);
		let slugs = [left.unwrap().slug, right.unwrap().slug];
		let [taken, suffixed] = if slugs[0] == slug {
			slugs
		} else {
			let [left, right] = slugs;
			[right, left]
		};
		assert_eq!(taken, slug);
		assert_suffixed(&suffixed, &slug);
	}
	assert_eq!(apps(world, &ada).await.len(), 40);
	assert_eq!(apps(world, &bea).await.len(), 20);
}

#[tokio::test]
async fn simultaneous_registrations_make_one_app_each() {
	simultaneous_registrations_agree(&world().await).await;
}

/// The same, and a slug that another registration takes between the look and
/// the insert: the unique index refuses it, and the operation runs again.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_names_test with PostGIS"]
async fn postgres_simultaneous_registrations_make_one_app_each() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), "/verily_app_names_test");
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let world = world_on(db);
	simultaneous_registrations_agree(&world).await;

	let cal = world.person("cal@example.test").await;
	let dan = world.person("dan@example.test").await;
	let tx = world.db.begin().await.unwrap();
	NewVerilyAppRow {
		owner_id: cal.account(),
		name: "Walking Club".into(),
		slug: "walking-club".into(),
		webhook_url: None,
		legacy_webhook_secret: None,
		webhook_secret_version: 1,
		webhook_secret_rotated_at: None,
		webhook_key_id: None,
		active: true,
		rate_window_started_at: None,
		rate_window_count: 0,
	}
	.insert(&tx)
	.await
	.unwrap();
	// Commit only once Postgres has the other registration waiting for it.
	let commit = async {
		tokio::time::timeout(std::time::Duration::from_secs(30), async {
			while tx
				.fetch(Statement::new(
					"SELECT 1 FROM pg_locks WHERE NOT granted
					 AND pg_backend_pid() = ANY(pg_blocking_pids(pid)) LIMIT 1",
					vec![],
				))
				.await
				.unwrap()
				.is_empty()
			{
				tokio::task::yield_now().await;
			}
		})
		.await
		.expect("the second registration must wait for the first");
		tx.commit().await.unwrap();
	};
	let (app, ()) = tokio::join!(create(&world, &dan, "Walking Club", "walking-club"), commit);
	assert_suffixed(&app.unwrap().slug, "walking-club");
}
