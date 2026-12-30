//! The actions an App confirms, as their owner finds them on the App's page and
//! other people under Do.

mod support;

use std::collections::BTreeSet;

use chrono::DateTime;
use chrono::Duration;
use chrono::SecondsFormat;
use chrono::Utc;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_db::Connection as _;
use leptoskit_db::Id;
use leptoskit_db::Statement;
use leptoskit_rpc as rpc;
use serde_json::Value;
use serde_json::json;
use support::Person;
use support::World;
use support::assert_invalid;
use support::assert_not_found;
use support::assert_unauthorized;
use support::save_draft;
use support::world;
use tower::ServiceExt as _;
use verily_api::ActionAvailability;
use verily_api::ActionFilter;
use verily_api::CATALOGUE_PAGE;
use verily_api::ConfirmationMode;
use verily_api::DraftBlock;
use verily_api::DraftInput;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;
use verily_api::VerilyAppAction;
use verily_api::VerilyAppCreated;
use verily_app::ops::AppLinkCode;
use verily_app::ops::BeginAttempt;
use verily_app::ops::CreateApp;
use verily_app::ops::GetAction;
use verily_app::ops::ListActionMap;
use verily_app::ops::ListAppActions;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::ListMyActions;
use verily_app::ops::PauseAction;
use verily_app::ops::PublishAction;
use verily_app::ops::UpdateApp;
use verily_backend::partner_http::router;
use verily_backend::schema::ActionRow;
use verily_backend::schema::NewModerationCaseRow;
use verily_rewards::schema::NewActionRow;

/// Where every action here is, so that a search nearby finds them all.
const PIN: (f64, f64) = (51.5074, -0.1278);

async fn register(world: &World, owner: &Person, name: &str) -> VerilyAppCreated {
	let app = CreateApp {
		name: name.into(),
		slug: name.into(),
		webhook_url: Some("https://partner.example/verify".into()),
	};
	world.call(&owner.identity, app).await.unwrap()
}

/// Saves a draft the way the editor does. Without an App its proof is a photo.
async fn save(
	world: &World,
	owner: &Person,
	title: &str,
	app: Option<(&VerilyAppCreated, ConfirmationMode)>,
) -> String {
	let mut draft = DraftInput {
		title: title.into(),
		summary: "Come on one of our walks.".into(),
		place_name: "The old oak".into(),
		radius_meters: 50,
		latitude: Some(PIN.0),
		longitude: Some(PIN.1),
		proofs: vec![ProofKind::Photo],
		..DraftInput::blank()
	};
	if let Some((app, mode)) = app {
		let mut rule = ProofRule::new(ProofKind::App, "Come along", "Tell the walk leader.");
		rule.check = ProofCheck::Partner {
			app_id: app.app.id.clone(),
			mode,
		};
		draft.proofs = vec![ProofKind::App];
		draft.proof_rules = vec![rule];
	}
	let saved = world.call(&owner.identity, save_draft(draft)).await;
	saved.unwrap().id
}

async fn publish(world: &World, owner: &Person, action_id: &str) {
	let live = PublishAction {
		action_id: action_id.into(),
		revision: 1,
		with_reward: false,
	};
	let live = world.call(&owner.identity, live).await.unwrap();
	assert!(live.published);
}

async fn change(world: &World, action_id: &str, change: impl FnOnce(&mut ActionRow)) {
	let sys = world.db.system("change an action for a test");
	let id = Id::<ActionRow>::from_uuid(action_id.parse().unwrap());
	let mut action = ActionRow::get(&sys, id).await.unwrap();
	change(&mut action);
	action.save(&sys).await.unwrap();
}

async fn revoke(world: &World, owner: &Person, app: &VerilyAppCreated) {
	let revoked = UpdateApp {
		app_id: app.app.id.clone(),
		name: app.app.name.clone(),
		webhook_url: None,
		active: false,
	};
	world.call(&owner.identity, revoked).await.unwrap();
}

async fn hold(world: &World, reporter: &Person, kind: &str, id: &str) {
	let held = NewModerationCaseRow {
		reporter_id: reporter.account(),
		owner_id: None,
		target_kind: kind.into(),
		target_id: id.into(),
		reason: "unsafe_location".into(),
		status: "held".into(),
		holds_on_report: false,
		notes: None,
		assigned_moderator_id: None,
	};
	held.insert(&world.db).await.unwrap();
}

fn listing(app: &VerilyAppCreated) -> ListAppActions {
	ListAppActions {
		app_id: app.app.id.clone(),
	}
}

async fn list(world: &World, owner: &Person, app: &VerilyAppCreated) -> Vec<VerilyAppAction> {
	world.call(&owner.identity, listing(app)).await.unwrap()
}

fn titles(actions: &[VerilyAppAction]) -> Vec<&str> {
	actions.iter().map(|action| action.title.as_str()).collect()
}

/// One request of an App's server, with its answer.
async fn send(
	world: &World,
	app: &VerilyAppCreated,
	request: leptoskit_axum::axum::http::request::Builder,
	body: Body,
) -> (StatusCode, Value) {
	let request = request
		.header("authorization", format!("Bearer {}", app.api_key_once))
		.header("content-type", "application/json")
		.header("verily-timestamp", Utc::now().timestamp())
		.body(body)
		.unwrap();
	let answer = router(world.db.clone(), world.backend.clone())
		.oneshot(request)
		.await
		.unwrap();
	let status = answer.status();
	let bytes = to_bytes(answer.into_body(), 8192).await.unwrap();
	(status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn an_action_made_in_the_app_is_confirmed_by_the_key_its_owner_finds() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "club").await;
	let push = Some((&app, ConfirmationMode::Push));
	let id = save(&world, &owner, "Join a guided walk", push).await;
	publish(&world, &owner, &id).await;

	let found = list(&world, &owner, &app).await;
	let [action] = found.as_slice() else {
		panic!("the owner finds one action: {found:?}");
	};
	assert_eq!(
		(action.id.as_str(), action.title.as_str()),
		(id.as_str(), "Join a guided walk")
	);
	// The docs say that the App can read the same key by the action's id.
	let read = Request::get(format!("/api/v1/actions/{id}"));
	let (status, answer) = send(&world, &app, read, Body::empty()).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(answer["action"]["actionKey"], action.action_key);

	let begin = BeginAttempt { action_id: id };
	let opened = world.call(&walker.identity, begin).await.unwrap();
	let code = AppLinkCode {
		attempt_id: opened.attempt_id,
		requirement_id: opened.requirement_id,
	};
	let subject = world.call(&walker.identity, code).await.unwrap();
	let event = json!({
		"eventId": "walk-1",
		"action": action.action_key,
		"subject": subject,
		"occurredAt": Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true),
	});
	let confirm = Request::post("/api/v1/confirmations");
	let (status, answer) = send(&world, &app, confirm, Body::from(event.to_string())).await;
	assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
	assert_eq!(
		answer,
		json!({"status": "accepted", "eventId": "walk-1", "attemptStatus": "verified"})
	);
}

#[tokio::test]
async fn only_the_owners_own_actions_that_name_the_app_are_listed() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "club").await;
	let sibling = register(&world, &owner, "sibling").await;
	let theirs = register(&world, &other, "track").await;
	assert_eq!(list(&world, &owner, &app).await, []);

	let push = |app| Some((app, ConfirmationMode::Push));
	save(&world, &owner, "Take a photo", None).await;
	save(&world, &owner, "Swim", push(&sibling)).await;
	let run = save(&world, &other, "Run", push(&theirs)).await;
	let walk = save(&world, &owner, "Walk", push(&app)).await;
	let secret = save(&world, &owner, "Verification for club", push(&app)).await;
	change(&world, &secret, |action| action.status = "private".into()).await;
	// No editor makes this: another creator's action that names the App.
	let sys = world.db.system("read an action for a test");
	let walk = ActionRow::get(&sys, Id::from_uuid(walk.parse().unwrap()));
	let names_the_app = walk.await.unwrap().requirements_json;
	change(&world, &run, |action| {
		action.requirements_json = names_the_app;
	})
	.await;
	let api = json!({
		"actionKey": "daily-stretch",
		"title": "Stretch",
		"description": "Stretch, every day.",
		"recurrence": "daily",
		"timeZone": "UTC",
		"requirements": [{
			"requirementKey": "stretch",
			"title": "Stretch",
			"instructions": "Log it in the app.",
			"verification": "pull",
		}],
	});
	let create = Request::post("/api/v1/actions");
	let (status, _) = send(&world, &app, create, Body::from(api.to_string())).await;
	assert_eq!(status, StatusCode::CREATED);

	let mine = list(&world, &owner, &app).await;
	assert_eq!(titles(&mine), ["Stretch", "Walk"]);
	assert_eq!(mine[0].action_key, "daily-stretch");
	assert_eq!(titles(&list(&world, &owner, &sibling).await), ["Swim"]);
	assert_eq!(list(&world, &other, &theirs).await, []);
	assert_unauthorized(world.call(&world.anonymous(), listing(&app)).await);
	assert_not_found(world.call(&other.identity, listing(&app)).await);
}

#[tokio::test]
async fn each_action_says_where_it_stands_and_who_asks_whom() {
	use ActionAvailability::{AppUnavailable, Closed, Draft, Full, Held, NotYetOpen, Open, Paused};
	use ConfirmationMode::{Pull, Push};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let reporter = world.person("reporter@example.test").await;
	let app = register(&world, &owner, "club").await;
	let mut wanted = Vec::new();
	for (state, mode) in [
		(Draft, Push),
		(Open, Push),
		(Open, Pull),
		(Paused, Pull),
		(NotYetOpen, Push),
		(Closed, Push),
		(Full, Push),
		(Held, Push),
	] {
		let id = save(&world, &owner, &format!("{state:?}"), Some((&app, mode))).await;
		wanted.insert(0, (id.clone(), state, mode));
		if state == Draft {
			continue;
		}
		publish(&world, &owner, &id).await;
		let hour = Duration::hours(1);
		match state {
			Paused => {
				let pause = PauseAction {
					action_id: id,
					paused: true,
				};
				world.call(&owner.identity, pause).await.unwrap();
			}
			NotYetOpen => {
				change(&world, &id, |row| row.opens_at = Some(Utc::now() + hour)).await;
			}
			Closed => {
				change(&world, &id, |row| row.closes_at = Some(Utc::now() - hour)).await;
			}
			Full => {
				change(&world, &id, |row| {
					row.max_verified_completions = Some(3);
					row.verified_completions = 3;
				})
				.await;
			}
			Held => hold(&world, &reporter, "action", &id).await,
			_ => {}
		}
	}

	let stands = |actions: &[VerilyAppAction]| -> Vec<_> {
		actions
			.iter()
			.map(|action| (action.id.clone(), action.availability, action.mode))
			.collect()
	};
	let mine = list(&world, &owner, &app).await;
	assert_eq!(stands(&mine), wanted);
	for action in &mine {
		let opens_later = action
			.opens_at_unix
			.is_some_and(|opens| opens > Utc::now().timestamp());
		assert_eq!(opens_later, action.availability == NotYetOpen, "{action:?}");
	}
	// Nobody can do them now, and only for the live ones that's because of the App.
	revoke(&world, &owner, &app).await;
	for (_, state, _) in &mut wanted {
		if *state == Open {
			*state = AppUnavailable;
		}
	}
	assert_eq!(stands(&list(&world, &owner, &app).await), wanted);
}

fn everywhere() -> ListAvailableActions {
	ListAvailableActions {
		filter: ActionFilter::All,
		latitude: None,
		longitude: None,
	}
}

/// The ids of what `person` finds under Do. Nearby and both maps have to offer
/// the same.
async fn offered(world: &World, person: &Person) -> BTreeSet<String> {
	let nearby = ListAvailableActions {
		filter: ActionFilter::Nearby,
		latitude: Some(PIN.0),
		longitude: Some(PIN.1),
	};
	let mut found = Vec::new();
	for list in [everywhere(), nearby] {
		let map = ListActionMap {
			filter: list.filter.clone(),
			latitude: list.latitude,
			longitude: list.longitude,
		};
		let cards = world.call(&person.identity, list).await.unwrap();
		let pins = world.call(&person.identity, map).await.unwrap();
		found.push(cards.into_iter().map(|card| card.id).collect());
		found.push(pins.into_iter().map(|pin| pin.action_id).collect());
	}
	let offered: BTreeSet<_> = found.pop().unwrap();
	assert!(found.iter().all(|other| *other == offered), "{found:?}");
	offered
}

#[tokio::test]
async fn nobody_is_sent_to_an_action_that_its_app_cannot_confirm() {
	use ConfirmationMode::{Pull, Push};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "club").await;
	let other = register(&world, &owner, "track").await;
	let mut actions = Vec::new();
	for (title, confirms) in [
		("Photo", None),
		("Push", Some((&app, Push))),
		("Pull", Some((&app, Pull))),
		("Run", Some((&other, Push))),
	] {
		let id = save(&world, &owner, title, confirms).await;
		publish(&world, &owner, &id).await;
		actions.push((title, id));
	}
	// The list offers what its page says is open, and nothing else.
	let finds = async |wanted: &[&str]| {
		let offered = offered(&world, &walker).await;
		for (title, id) in &actions {
			let page = GetAction {
				action_id: id.clone(),
			};
			let page = world.call(&walker.identity, page).await.unwrap();
			let open = page.availability == Some(ActionAvailability::Open);
			assert_eq!(open, wanted.contains(title), "{title}");
			assert_eq!(offered.contains(id), open, "{title}");
		}
	};
	finds(&["Photo", "Push", "Pull", "Run"]).await;
	// Verily only calls the App for a pull. A push comes from the App itself.
	let without_address = UpdateApp {
		app_id: app.app.id.clone(),
		name: app.app.name.clone(),
		webhook_url: None,
		active: true,
	};
	world.call(&owner.identity, without_address).await.unwrap();
	finds(&["Photo", "Push", "Run"]).await;
	revoke(&world, &owner, &app).await;
	finds(&["Photo", "Run"]).await;
	hold(&world, &walker, "app", &other.app.id).await;
	finds(&["Photo"]).await;
}

#[tokio::test]
async fn a_creators_list_says_which_drafts_wait_for_their_app() {
	use ConfirmationMode::{Pull, Push};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let reporter = world.person("reporter@example.test").await;
	let app = register(&world, &owner, "club").await;
	let other = register(&world, &owner, "track").await;
	let live = save(&world, &owner, "Live", Some((&app, Pull))).await;
	publish(&world, &owner, &live).await;
	let mut drafts = Vec::new();
	for (title, confirms) in [
		("Photo", None),
		("Push", Some((&app, Push))),
		("Pull", Some((&app, Pull))),
		("Run", Some((&other, Push))),
	] {
		drafts.push((title, save(&world, &owner, title, confirms).await));
	}
	// What the list names can't be published, and nothing but a draft is named.
	let waits = async |wanted: &[&str]| {
		let rows = world.call(&owner.identity, ListMyActions {}).await.unwrap();
		assert_eq!(rows.len(), drafts.len() + 1);
		for row in rows {
			let waits = wanted.contains(&row.title.as_str());
			let block = waits.then_some(DraftBlock::AppUnavailable);
			assert_eq!(row.blocked_by, block, "{}", row.title);
			if waits {
				let publish = PublishAction {
					action_id: row.id,
					revision: 1,
					with_reward: false,
				};
				let refused = world.call(&owner.identity, publish).await;
				assert_invalid(refused, "appUnavailable");
			}
		}
	};
	let address = |webhook_url: Option<&str>| UpdateApp {
		app_id: app.app.id.clone(),
		name: app.app.name.clone(),
		webhook_url: webhook_url.map(Into::into),
		active: true,
	};
	waits(&[]).await;
	world.call(&owner.identity, address(None)).await.unwrap();
	waits(&["Pull"]).await;
	let working = address(Some("https://partner.example/verify"));
	world.call(&owner.identity, working).await.unwrap();
	waits(&[]).await;
	revoke(&world, &owner, &app).await;
	hold(&world, &reporter, "app", &other.app.id).await;
	waits(&["Push", "Pull", "Run"]).await;

	// A closed one needs another date first, and one under review can only wait.
	let closed = Some(Utc::now() - Duration::hours(1));
	change(&world, &drafts[1].1, |row| row.closes_at = closed).await;
	hold(&world, &reporter, "action", &drafts[2].1).await;
	let rows = world.call(&owner.identity, ListMyActions {}).await.unwrap();
	for (title, block) in [
		("Live", None),
		("Photo", None),
		("Push", Some(DraftBlock::Closed)),
		("Pull", None),
		("Run", Some(DraftBlock::AppUnavailable)),
	] {
		let row = rows.iter().find(|row| row.title == title).unwrap();
		assert_eq!(row.blocked_by, block, "{title}");
	}
	// What works is published as before.
	publish(&world, &owner, &drafts[0].1).await;
}

/// Posts an action like `action` at `created_at`.
async fn repost(world: &World, action: &ActionRow, title: String, created_at: DateTime<Utc>) {
	let copy = NewActionRow {
		creator_id: action.creator_id,
		action_key: title.to_lowercase().replace(' ', "-"),
		revision: 1,
		status: "active".into(),
		title,
		description: action.description.clone(),
		recurrence: action.recurrence.clone(),
		time_zone: action.time_zone.clone(),
		max_verified_completions: None,
		verified_completions: 0,
		opens_at: None,
		closes_at: None,
		published_at: None,
		creator_display_name: action.creator_display_name.clone(),
		requirements_json: action.requirements_json.clone(),
		created_at,
		updated_at: created_at,
	};
	let sys = world.db.system("fill the catalogue for a test");
	copy.insert(&sys).await.unwrap();
}

/// A draft with this proof, for [`repost`].
async fn pattern(
	world: &World,
	owner: &Person,
	app: Option<(&VerilyAppCreated, ConfirmationMode)>,
) -> ActionRow {
	let id = save(world, owner, "Pattern", app).await;
	let sys = world.db.system("read an action for a test");
	let row = ActionRow::get(&sys, Id::from_uuid(id.parse().unwrap()));
	row.await.unwrap()
}

#[tokio::test]
async fn what_an_app_keeps_out_makes_room_for_the_next_actions() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "club").await;
	let photo = pattern(&world, &owner, None).await;
	let walk = pattern(&world, &owner, Some((&app, ConfirmationMode::Push))).await;
	revoke(&world, &owner, &app).await;
	let now = Utc::now();
	for number in 0..100 {
		let like = if number % 3 == 0 { &walk } else { &photo };
		let title = format!("Action {number}");
		repost(&world, like, title, now - Duration::minutes(number)).await;
	}
	// The newest fifty that people can start, in the order they always had.
	let cards = world.call(&owner.identity, everywhere()).await.unwrap();
	let titles: Vec<_> = cards.into_iter().map(|card| card.title).collect();
	let newest: Vec<_> = (0..100)
		.filter(|number| number % 3 != 0)
		.take(CATALOGUE_PAGE)
		.map(|number| format!("Action {number}"))
		.collect();
	assert_eq!(titles, newest);
}

/// Without an answer about the App, nobody may be sent there. Nobody asks about
/// an App whose action comes after a full page.
#[tokio::test]
async fn only_apps_that_can_still_be_on_the_page_are_read() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "club").await;
	let photo = pattern(&world, &owner, None).await;
	let walk = pattern(&world, &owner, Some((&app, ConfirmationMode::Push))).await;
	let now = Utc::now();
	repost(&world, &walk, "Walk".into(), now - Duration::hours(2)).await;
	for number in 1..=49 {
		repost(&world, &photo, format!("Photo {number}"), now).await;
	}
	let sys = world.db.system("break the Apps table in a test");
	let broken = "ALTER TABLE verily_apps RENAME TO broken_apps";
	sys.execute(Statement::new(broken, Vec::new()))
		.await
		.unwrap();

	let failed = world.call(&owner.identity, everywhere()).await;
	assert!(matches!(failed, Err(rpc::Error::Server(_))), "{failed:?}");
	repost(&world, &photo, "Photo 50".into(), now - Duration::hours(1)).await;
	let cards = world.call(&owner.identity, everywhere()).await.unwrap();
	assert_eq!(cards.len(), CATALOGUE_PAGE);
	assert!(cards.iter().all(|card| card.title.starts_with("Photo")));
}

#[tokio::test]
async fn the_newest_fifty_that_the_app_confirms_are_listed_however_old() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "club").await;
	let push = Some((&app, ConfirmationMode::Push));
	save(&world, &owner, "The first", push).await;
	for number in 1..=199 {
		save(&world, &owner, &format!("Photo {number}"), None).await;
	}
	assert_eq!(titles(&list(&world, &owner, &app).await), ["The first"]);
	// Nothing else its owner posted since pushes it out.
	save(&world, &owner, "Photo 200", None).await;
	assert_eq!(titles(&list(&world, &owner, &app).await), ["The first"]);

	for number in 1..=51 {
		save(&world, &owner, &format!("Walk {number}"), push).await;
	}
	let newest: Vec<_> = (2..=51)
		.rev()
		.map(|number| format!("Walk {number}"))
		.collect();
	assert_eq!(titles(&list(&world, &owner, &app).await), newest);
}
