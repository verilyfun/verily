//! The actions an App confirms, as their owner finds them on the App's page.

mod support;

use chrono::Duration;
use chrono::SecondsFormat;
use chrono::Utc;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_db::Id;
use serde_json::Value;
use serde_json::json;
use support::Person;
use support::World;
use support::assert_not_found;
use support::assert_unauthorized;
use support::save_draft;
use support::world;
use tower::ServiceExt as _;
use verily_api::ActionAvailability;
use verily_api::ConfirmationMode;
use verily_api::DraftInput;
use verily_api::ProofCheck;
use verily_api::ProofKind;
use verily_api::ProofRule;
use verily_api::VerilyAppAction;
use verily_api::VerilyAppCreated;
use verily_app::ops::AppLinkCode;
use verily_app::ops::BeginAttempt;
use verily_app::ops::CreateApp;
use verily_app::ops::ListAppActions;
use verily_app::ops::PauseAction;
use verily_app::ops::PublishAction;
use verily_app::ops::UpdateApp;
use verily_backend::partner_http::router;
use verily_backend::schema::ActionRow;
use verily_backend::schema::NewModerationCaseRow;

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
	use ActionAvailability::{Closed, Draft, Full, Held, NotYetOpen, Open, Paused};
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
			Held => {
				let held = NewModerationCaseRow {
					reporter_id: reporter.account(),
					owner_id: None,
					target_kind: "action".into(),
					target_id: id,
					reason: "unsafe_location".into(),
					status: "held".into(),
					holds_on_report: false,
					notes: None,
					assigned_moderator_id: None,
				};
				held.insert(&world.db).await.unwrap();
			}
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
	// Nobody can do them now, but the live ones still have to be paused.
	revoke(&world, &owner, &app).await;
	assert_eq!(stands(&list(&world, &owner, &app).await), wanted);
}

#[tokio::test]
async fn the_newest_fifty_among_the_owners_newest_two_hundred_are_listed() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "club").await;
	let push = Some((&app, ConfirmationMode::Push));
	save(&world, &owner, "The first", push).await;
	for number in 1..=199 {
		save(&world, &owner, &format!("Photo {number}"), None).await;
	}
	assert_eq!(titles(&list(&world, &owner, &app).await), ["The first"]);
	save(&world, &owner, "Photo 200", None).await;
	assert_eq!(list(&world, &owner, &app).await, []);

	for number in 1..=51 {
		save(&world, &owner, &format!("Walk {number}"), push).await;
	}
	let newest: Vec<_> = (2..=51)
		.rev()
		.map(|number| format!("Walk {number}"))
		.collect();
	assert_eq!(titles(&list(&world, &owner, &app).await), newest);
}
