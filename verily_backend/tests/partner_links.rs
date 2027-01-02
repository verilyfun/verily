//! Partner account links through the consent RPCs and the real HTTP router.

mod support;

use std::task::Poll;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use futures_util::stream;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::HeaderName;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::response::Response;
use leptoskit_db::Connection as _;
use leptoskit_db::Db;
use leptoskit_db::Id;
use leptoskit_db::PoolOptions;
use leptoskit_db::Read as _;
use leptoskit_db::Statement;
use serde_json::Value;
use serde_json::json;
use support::Person;
use support::World;
use support::assert_conflict;
use support::assert_forbidden;
use support::assert_invalid;
use support::assert_not_found;
use support::assert_unauthorized;
use support::openapi;
use support::router;
use support::save_draft;
use support::world;
use tokio::task::JoinSet;
use tower::ServiceExt as _;
use verily_api::ActionAvailability;
use verily_api::AppProofPhase;
use verily_api::AttemptOpened;
use verily_api::AttemptStatus;
use verily_api::DraftInput;
use verily_api::DraftRow;
use verily_api::ProofKind;
use verily_api::ProofMeasurement;
use verily_api::VerilyAppConfirmation;
use verily_api::VerilyAppCreated;
use verily_api::VerilyAppDeliveryRow;
use verily_app::ops::AddAppRedirectUri;
use verily_app::ops::AppLinkCode;
use verily_app::ops::AppProofStatus;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::CreateApp;
use verily_app::ops::DecideAppLink;
use verily_app::ops::DescribeAppLink;
use verily_app::ops::GetAction;
use verily_app::ops::ListAppConfirmations;
use verily_app::ops::ListAppDeliveries;
use verily_app::ops::ListAppProofRequests;
use verily_app::ops::ListMyActions;
use verily_app::ops::ListMyApps;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::ListReviewQueue;
use verily_app::ops::PauseAction;
use verily_app::ops::PublishAction;
use verily_app::ops::RemoveAppRedirectUri;
use verily_app::ops::RequestAppVerification;
use verily_app::ops::ReviewAttempt;
use verily_app::ops::RevokeAppKey;
use verily_app::ops::RevokeAppLink;
use verily_app::ops::RotateAppKey;
use verily_app::ops::RotateAppWebhookSecret;
use verily_app::ops::UpdateApp;
use verily_backend::schema::Account;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::Evidence;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::NewAttempt;
use verily_backend::schema::NewEvidence;
use verily_backend::schema::NewModerationCaseRow;
use verily_backend::schema::NewVerilyAppConfirmationReceiptRow;
use verily_backend::schema::NewVerilyAppConfirmationRow;
use verily_backend::schema::NewVerilyAppLinkRow;
use verily_backend::schema::NewVerilyAppPullCheckRow;
use verily_backend::schema::NewVerilyAppWebhookDeliveryRow;
use verily_backend::schema::VerificationRequestRow;
use verily_backend::schema::VerilyAppConfirmationReceiptRow;
use verily_backend::schema::VerilyAppConfirmationRow;
use verily_backend::schema::VerilyAppKeyRow;
use verily_backend::schema::VerilyAppLinkCodeRow;
use verily_backend::schema::VerilyAppLinkRow;
use verily_backend::schema::VerilyAppPullCheckRow;
use verily_backend::schema::VerilyAppRedirectUriRow;
use verily_backend::schema::VerilyAppRow;
use verily_backend::schema::VerilyAppWebhookDeliveryRow;
use verily_backend::serve::AbuseGate;
use verily_verification::binding::sha256_hex;

const URI: &str = "https://Partner.example:443/link?keep=%2f";
const EXCHANGE: &str = "/api/v1/links/exchange";

async fn register(world: &World, owner: &Person, slug: &str) -> VerilyAppCreated {
	let app = world
		.call(
			&owner.identity,
			CreateApp {
				name: slug.into(),
				slug: slug.into(),
				webhook_url: None,
			},
		)
		.await
		.unwrap();
	world
		.call(
			&owner.identity,
			AddAppRedirectUri {
				app_id: app.app.id.clone(),
				uri: URI.into(),
			},
		)
		.await
		.unwrap();
	app
}

async fn grant(world: &World, person: &Person, app: &VerilyAppCreated) -> Value {
	grant_for(world, person, app, URI).await
}

async fn grant_for(world: &World, person: &Person, app: &VerilyAppCreated, uri: &str) -> Value {
	let request = world
		.call(
			&person.identity,
			DescribeAppLink {
				app: app.app.id.clone(),
				redirect_uri: uri.into(),
				state: None,
			},
		)
		.await
		.unwrap();
	let reply = world
		.call(
			&person.identity,
			DecideAppLink {
				request,
				approve: true,
			},
		)
		.await
		.unwrap();
	let url = url::Url::parse(&reply.redirect_to).unwrap();
	let code = url.query_pairs().find(|(key, _)| key == "code").unwrap().1;
	json!({"code":code,"redirectUri":uri})
}

async fn exchange(world: &World, app: &VerilyAppCreated, body: &Value) -> Response {
	post(world, app, EXCHANGE, body).await
}

async fn post(world: &World, app: &VerilyAppCreated, path: &str, body: &Value) -> Response {
	post_at(world, app, Some(Utc::now().timestamp()), path, body).await
}

async fn post_at(
	world: &World,
	app: &VerilyAppCreated,
	timestamp: Option<i64>,
	path: &str,
	body: &Value,
) -> Response {
	let mut request = Request::post(path);
	if let Some(timestamp) = timestamp {
		request = request.header("verily-timestamp", timestamp);
	}
	router(world.db.clone(), world.backend.clone())
		.oneshot(
			request
				.header("authorization", format!("Bearer {}", app.api_key_once))
				.header("content-type", "application/json")
				.body(Body::from(body.to_string()))
				.unwrap(),
		)
		.await
		.unwrap()
}

async fn read(response: Response, expected: StatusCode) -> Value {
	assert_eq!(response.status(), expected);
	serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap()
}

async fn invalid(response: Response) {
	let message = refusal(response, StatusCode::BAD_REQUEST, "invalid_grant", None).await;
	assert_eq!(message, "The code is wrong, used or expired.");
}

/// Reads a refusal, which is JSON of exactly this shape on every route, and
/// returns its message.
async fn refusal(
	response: Response,
	status: StatusCode,
	code: &str,
	field: Option<&str>,
) -> String {
	assert_eq!(response.headers()["content-type"], "application/json");
	let body = read(response, status).await;
	let message = body["message"].as_str().unwrap().to_owned();
	let mut expected = json!({"error": code, "message": message});
	if let Some(field) = field {
		expected["field"] = json!(field);
	}
	assert_eq!(body, expected);
	assert!(message.ends_with('.'), "{message}");
	message
}

#[tokio::test]
async fn an_exchange_needs_a_current_clock_and_a_stale_one_keeps_the_code() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "clock").await;
	let body = grant(&world, &owner, &app).await;
	let now = Utc::now().timestamp();
	for at in [None, Some(now - 310), Some(now + 310)] {
		let answer = read(
			post_at(&world, &app, at, EXCHANGE, &body).await,
			StatusCode::UNAUTHORIZED,
		)
		.await;
		assert_eq!(answer["error"], "invalid_timestamp");
	}
	read(exchange(&world, &app, &body).await, StatusCode::OK).await;
}

#[tokio::test]
async fn removing_a_callback_permanently_invalidates_only_its_outstanding_codes() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let user = world.person("reader@example.test").await;
	let app = register(&world, &owner, "first").await;
	let other = register(&world, &owner, "second").await;
	let alternate = URI.replace("%2f", "%2F");
	let add = |uri: &str| AddAppRedirectUri {
		app_id: app.app.id.clone(),
		uri: uri.into(),
	};
	assert_conflict(
		world.call(&owner.identity, add(URI)).await,
		"duplicateRedirectUri",
	);
	world.call(&owner.identity, add(&alternate)).await.unwrap();
	let stale = grant(&world, &user, &app).await;
	let stale_owner = grant(&world, &owner, &app).await;
	let keep = grant_for(&world, &user, &app, &alternate).await;
	let elsewhere = grant(&world, &user, &other).await;
	let remove = RemoveAppRedirectUri {
		app_id: app.app.id.clone(),
		uri: URI.into(),
	};
	assert_not_found(world.call(&user.identity, remove.clone()).await);
	world.call(&owner.identity, remove).await.unwrap();
	invalid(exchange(&world, &app, &stale).await).await;
	support::assert_invalid(
		world
			.call(
				&user.identity,
				DescribeAppLink {
					app: app.app.id.clone(),
					redirect_uri: URI.into(),
					state: None,
				},
			)
			.await,
		"redirectUriNotAllowed",
	);
	world.call(&owner.identity, add(URI)).await.unwrap();
	invalid(exchange(&world, &app, &stale).await).await;
	invalid(exchange(&world, &app, &stale_owner).await).await;
	assert_eq!(exchange(&world, &app, &keep).await.status(), StatusCode::OK);
	assert_eq!(
		exchange(&world, &other, &elsewhere).await.status(),
		StatusCode::OK
	);
	let fresh = grant(&world, &user, &app).await;
	assert_eq!(
		exchange(&world, &app, &fresh).await.status(),
		StatusCode::OK
	);
}

#[tokio::test]
async fn individual_key_revocation_and_signing_secret_rotation_are_independent() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let user = world.person("reader@example.test").await;
	let mut app = register(&world, &owner, "first").await;
	let other = register(&world, &owner, "second").await;
	let id = app.app.id.clone();
	let revoke = RevokeAppKey {
		app_id: id.clone(),
		key_id: app.app.keys[0].id.clone(),
	};
	let rotate = RotateAppWebhookSecret {
		app_id: id.clone(),
		seen_version: None,
	};
	support::assert_unauthorized(world.call(&world.anonymous(), rotate.clone()).await);
	assert_not_found(world.call(&user.identity, rotate.clone()).await);
	assert_not_found(world.call(&user.identity, revoke.clone()).await);
	assert_not_found(
		world
			.call(
				&owner.identity,
				RevokeAppKey {
					app_id: other.app.id,
					..revoke.clone()
				},
			)
			.await,
	);
	let extra = world
		.call(&owner.identity, RotateAppKey { app_id: id.clone() })
		.await
		.unwrap();
	assert_conflict(
		world
			.call(&owner.identity, RotateAppKey { app_id: id.clone() })
			.await,
		"keyLimit",
	);
	let next = world.call(&owner.identity, rotate).await.unwrap();
	assert!(next.webhook_secret_once.starts_with("whsec_"));
	let secret_changed = app.webhook_secret_once != next.webhook_secret_once;
	assert!(secret_changed, "rotation must issue a new webhook secret");
	assert!(!format!("{next:?}").contains(&next.webhook_secret_once));
	let record = VerilyAppRow::get(&world.db, Id::from_uuid(id.parse().unwrap()))
		.await
		.unwrap();
	assert!(record.legacy_webhook_secret.is_none());
	assert_eq!(record.webhook_secret_version, 2);
	assert!(record.webhook_secret_rotated_at.is_some());
	assert!(record.webhook_key_id.is_some());
	world.call(&owner.identity, revoke.clone()).await.unwrap();
	let apps = world.call(&owner.identity, ListMyApps {}).await.unwrap();
	let json = serde_json::to_string(&apps).unwrap();
	for private in [
		&next.webhook_secret_once,
		&app.api_key_once,
		&extra.api_key_once,
	] {
		assert!(!json.contains(private));
	}
	assert!(!json.contains("key_hash") && !json.contains("webhook_secret"));
	let row = apps.iter().find(|r| r.id == id).unwrap();
	assert!(row.keys.iter().any(|k| k.id == revoke.key_id && k.revoked));
	assert!(row.keys.iter().any(|k| k.id == extra.key_id && !k.revoked));
	let code = grant(&world, &user, &app).await;
	assert_eq!(
		exchange(&world, &app, &code).await.status(),
		StatusCode::UNAUTHORIZED
	);
	app.api_key_once = extra.api_key_once;
	assert_eq!(exchange(&world, &app, &code).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn upgraded_secret_is_retained_only_for_the_first_rotation_overlap() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let sys = world.db.system("observe credential upgrade");
	for repeat in [true, false] {
		let row = verily_backend::schema::NewVerilyAppRow {
			owner_id: owner.account(),
			name: "Existing".into(),
			slug: format!("existing-{repeat}"),
			webhook_url: None,
			legacy_webhook_secret: Some("whsec_old".into()),
			webhook_secret_version: 0,
			webhook_secret_rotated_at: None,
			webhook_key_id: None,
			active: true,
			rate_window_started_at: None,
			rate_window_count: 0,
		}
		.insert(&sys)
		.await
		.unwrap();
		let rotate = RotateAppWebhookSecret {
			app_id: row.id.to_string(),
			seen_version: None,
		};
		let first = world.call(&owner.identity, rotate.clone()).await.unwrap();
		assert_ne!(first.webhook_secret_once, "whsec_old");
		verily_backend::jobs::run_cleanup_sweeps(&world.db)
			.await
			.unwrap();
		let current = VerilyAppRow::get(&sys, row.id).await.unwrap();
		assert_eq!(current.webhook_secret_version, 1);
		assert_eq!(current.legacy_webhook_secret.as_deref(), Some("whsec_old"));
		if repeat {
			let second = world.call(&owner.identity, rotate).await.unwrap();
			assert_ne!(second.webhook_secret_once, first.webhook_secret_once);
		} else {
			VerilyAppRow::update()
				.filter(|r| r.id.eq(row.id))
				.set(
					|r| r.webhook_secret_rotated_at,
					Some(Utc::now() - chrono::Duration::hours(25)),
				)
				.run(&sys)
				.await
				.unwrap();
			verily_backend::jobs::run_cleanup_sweeps(&world.db)
				.await
				.unwrap();
		}
		let retired = VerilyAppRow::get(&sys, row.id).await.unwrap();
		assert!(retired.legacy_webhook_secret.is_none());
		assert_eq!(retired.webhook_secret_version, if repeat { 2 } else { 1 });
	}
}

#[tokio::test]
async fn revoked_apps_are_read_only_even_for_a_stale_editor() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let stranger = world.person("reader@example.test").await;
	let app = register(&world, &owner, "first").await;
	let app_id = app.app.id;
	let mut edit = UpdateApp {
		app_id: app_id.clone(),
		name: "Stale".into(),
		webhook_url: None,
		active: false,
	};
	assert_not_found(world.call(&stranger.identity, edit.clone()).await);
	let disabled = world.call(&owner.identity, edit.clone()).await.unwrap();
	assert!(!disabled.active && disabled.keys.iter().all(|key| key.revoked));
	edit.active = true;
	assert_forbidden(world.call(&owner.identity, edit).await, "appInactive");
	assert_forbidden(
		world
			.call(
				&owner.identity,
				RotateAppKey {
					app_id: app_id.clone(),
				},
			)
			.await,
		"appInactive",
	);
	assert_forbidden(
		world
			.call(
				&owner.identity,
				RotateAppWebhookSecret {
					app_id: app_id.clone(),
					seen_version: None,
				},
			)
			.await,
		"appInactive",
	);
	assert_forbidden(
		world
			.call(
				&owner.identity,
				AddAppRedirectUri {
					app_id,
					uri: URI.into(),
				},
			)
			.await,
		"appInactive",
	);
	let apps = world.call(&owner.identity, ListMyApps {}).await.unwrap();
	assert!(!apps[0].active && apps[0].name == "first");
}

#[tokio::test]
async fn disabled_or_closed_owner_cannot_manage_apps_with_a_stale_identity() {
	for closed in [false, true] {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let app = register(&world, &owner, "first").await;
		let app_id = app.app.id;
		let reason = if closed {
			NewAccountClosureRow {
				account_id: owner.account(),
			}
			.insert(&world.db)
			.await
			.unwrap();
			"accountClosed"
		} else {
			world
				.auth
				.disable(owner.account(), &leptoskit_auth::RequestInfo::default())
				.await
				.unwrap();
			"accountUnavailable"
		};
		let who = &owner.identity;
		assert_forbidden(world.call(who, ListMyApps {}).await, reason);
		assert_forbidden(
			world
				.call(
					who,
					RotateAppWebhookSecret {
						app_id: app_id.clone(),
						seen_version: None,
					},
				)
				.await,
			reason,
		);
		assert_forbidden(
			world
				.call(
					who,
					RevokeAppKey {
						app_id: app_id.clone(),
						key_id: app.app.keys[0].id.clone(),
					},
				)
				.await,
			reason,
		);
		assert_forbidden(
			world
				.call(
					who,
					RemoveAppRedirectUri {
						app_id: app_id.clone(),
						uri: URI.into(),
					},
				)
				.await,
			reason,
		);
		assert_forbidden(
			world
				.call(
					who,
					UpdateApp {
						app_id,
						name: "first".into(),
						webhook_url: None,
						active: false,
					},
				)
				.await,
			reason,
		);
	}
}

#[tokio::test]
async fn concurrent_redeemers_get_one_success_and_pairwise_subjects_survive_new_grants() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("reader@example.test").await;
	let app = register(&world, &owner, "first").await;
	let other = register(&world, &owner, "second").await;
	let body = grant(&world, &person, &app).await;
	invalid(exchange(&world, &other, &body).await).await;
	for (field, value) in [
		("redirectUri", json!(format!("{URI} "))),
		("redirectUri", json!(URI.replace("%2f", "%2F"))),
		(
			"code",
			json!(format!(" {}", body["code"].as_str().unwrap())),
		),
	] {
		let mut wrong = body.clone();
		wrong[field] = value;
		invalid(exchange(&world, &app, &wrong).await).await;
	}
	for (field, value) in [
		("externalUserId", Value::Null),
		("externalUserId", json!("  ")),
		("externalUserId", json!("a".repeat(129))),
		("unexpected", json!(true)),
	] {
		let mut wrong = body.clone();
		wrong[field] = value;
		let answer = exchange(&world, &app, &wrong).await;
		refusal(
			answer,
			StatusCode::UNPROCESSABLE_ENTITY,
			"invalid_field",
			None,
		)
		.await;
	}
	let (a, b) = tokio::join!(exchange(&world, &app, &body), exchange(&world, &app, &body));
	let (good, bad) = if a.status() == StatusCode::OK {
		(a, b)
	} else {
		(b, a)
	};
	invalid(bad).await;
	let answer = read(good, StatusCode::OK).await;
	let subject = answer["subject"].as_str().unwrap();
	assert_eq!(answer, json!({"subject":subject}));
	let bytes = URL_SAFE_NO_PAD
		.decode(subject.strip_prefix("vls_").unwrap())
		.unwrap();
	assert_eq!(bytes.len(), 16);
	assert_ne!(bytes.as_slice(), person.account().uuid().as_bytes());
	for (user, partner, same) in [
		(&person, &app, true),
		(&person, &other, false),
		(&owner, &app, false),
	] {
		let next = grant(&world, user, partner).await;
		let reply = read(exchange(&world, partner, &next).await, StatusCode::OK).await;
		assert_eq!(reply["subject"] == subject, same);
		assert!(!reply.to_string().contains(&user.account().to_string()));
	}
	assert_eq!(VerilyAppLinkRow::query().count(&world.db).await.unwrap(), 3);
}

#[tokio::test]
async fn legacy_partner_id_is_never_the_subject_and_a_failed_rebind_rolls_back() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let supplied = "vls_AAAAAAAAAAAAAAAAAAAAAA";
	let old = NewVerilyAppLinkRow {
		app_id: Id::from_uuid(app.app.id.parse().unwrap()),
		account_id: owner.account(),
		external_user_id: supplied.into(),
		subject: None,
	}
	.insert(&world.db)
	.await
	.unwrap();
	let mut body = grant(&world, &owner, &app).await;
	body["externalUserId"] = json!("different");
	invalid(exchange(&world, &app, &body).await).await;
	body["externalUserId"] = json!(supplied);
	let reply = read(exchange(&world, &app, &body).await, StatusCode::OK).await;
	assert_eq!(reply["externalUserId"], supplied);
	assert_eq!(reply["linkId"], old.id.to_string());
	assert_ne!(reply["subject"], supplied);
	assert!(reply.get("accountId").is_none());
	let next = grant(&world, &owner, &app).await;
	let again = read(exchange(&world, &app, &next).await, StatusCode::OK).await;
	assert_eq!(again, json!({"subject":reply["subject"]}));
	let saved = VerilyAppLinkRow::get(&world.db, old.id).await.unwrap();
	assert_eq!(saved.external_user_id, supplied);
	assert_eq!(saved.subject.as_deref(), reply["subject"].as_str());

	let pending = grant(&world, &owner, &app).await;
	world
		.call(
			&owner.identity,
			verily_app::ops::RevokeAppLink {
				app_id: app.app.id.clone(),
			},
		)
		.await
		.unwrap();
	invalid(exchange(&world, &app, &pending).await).await;
	let fresh = grant(&world, &owner, &app).await;
	let relinked = read(exchange(&world, &app, &fresh).await, StatusCode::OK).await;
	assert_ne!(relinked["subject"], reply["subject"]);
}

#[tokio::test]
async fn someone_may_ask_one_app_for_twenty_link_codes_an_hour() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("reader@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let ask = DescribeAppLink {
		app: app.app.id.clone(),
		redirect_uri: URI.into(),
		state: None,
	};
	let view = world.call(&person.identity, ask.clone()).await.unwrap();
	assert!(!view.already_linked);
	let answer = |approve| DecideAppLink {
		request: view.clone(),
		approve,
	};
	let codes = async || {
		VerilyAppLinkCodeRow::query()
			.filter(|row| row.account_id.eq(person.account()))
			.count(&world.db)
			.await
			.unwrap()
	};
	let used = grant(&world, &person, &app).await;
	read(exchange(&world, &app, &used).await, StatusCode::OK).await;
	for _ in 1..20 {
		world.call(&person.identity, answer(true)).await.unwrap();
	}
	assert_conflict(
		world.call(&person.identity, answer(true)).await,
		"tooManyLinks",
	);
	assert_eq!(codes().await, 20);
	// Turning the App down needs no code, and nobody else is held up.
	world.call(&person.identity, answer(false)).await.unwrap();
	grant(&world, &owner, &app).await;

	// An hour on, the old codes are gone and the link is still known.
	VerilyAppLinkCodeRow::update()
		.filter(|row| row.account_id.eq(person.account()))
		.set(
			|row| row.expires_at,
			Utc::now() - chrono::Duration::minutes(56),
		)
		.run(&world.db)
		.await
		.unwrap();
	let view = world.call(&person.identity, ask).await.unwrap();
	assert!(view.already_linked);
	grant(&world, &person, &app).await;
	assert_eq!(codes().await, 1);
}

#[tokio::test]
async fn exchange_rechecks_expiry_registration_app_and_both_accounts() {
	for reason in ["expired", "removed", "inactive", "closed", "disabled"] {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let person = world.person("reader@example.test").await;
		let app = register(&world, &owner, "hiker").await;
		let body = grant(&world, &person, &app).await;
		let mut code = VerilyAppLinkCodeRow::query()
			.first(&world.db)
			.await
			.unwrap()
			.unwrap();
		let status = match reason {
			"expired" => {
				code.expires_at = Utc::now();
				code.save(&world.db).await.unwrap();
				StatusCode::BAD_REQUEST
			}
			"removed" => {
				VerilyAppRedirectUriRow::query()
					.first(&world.db)
					.await
					.unwrap()
					.unwrap()
					.delete(&world.db)
					.await
					.unwrap();
				StatusCode::BAD_REQUEST
			}
			"inactive" => {
				world
					.call(
						&owner.identity,
						verily_app::ops::UpdateApp {
							app_id: app.app.id.clone(),
							name: "hiker".into(),
							webhook_url: None,
							active: false,
						},
					)
					.await
					.unwrap();
				StatusCode::UNAUTHORIZED
			}
			"closed" => {
				world
					.call(
						&owner.identity,
						verily_app::ops::CloseAccount {
							confirmation: "DELETE".into(),
						},
					)
					.await
					.unwrap();
				StatusCode::UNAUTHORIZED
			}
			_ => {
				world
					.auth
					.disable(person.account(), &leptoskit_auth::RequestInfo::default())
					.await
					.unwrap();
				StatusCode::BAD_REQUEST
			}
		};
		assert_eq!(
			exchange(&world, &app, &body).await.status(),
			status,
			"{reason}"
		);
		assert!(
			VerilyAppLinkCodeRow::get(&world.db, code.id)
				.await
				.unwrap()
				.exchanged_at
				.is_none()
		);
		assert!(!VerilyAppLinkRow::query().exists(&world.db).await.unwrap());
	}
}

#[tokio::test]
async fn an_app_name_may_be_as_long_in_every_script() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	// One, three, and four bytes each.
	for (slug, letter) in [("one", "a"), ("three", "腹"), ("four", "𠮷")] {
		let create = |length| CreateApp {
			name: letter.repeat(length),
			slug: slug.into(),
			webhook_url: None,
		};
		let refused = world.call(&owner.identity, create(81)).await;
		assert_invalid(refused, "nameTooLong");
		let app = world.call(&owner.identity, create(80)).await.unwrap().app;
		assert_eq!(app.name, letter.repeat(80));

		let rename = |length| UpdateApp {
			app_id: app.id.clone(),
			name: letter.repeat(length),
			webhook_url: None,
			active: true,
		};
		let refused = world.call(&owner.identity, rename(81)).await;
		assert_invalid(refused, "nameTooLong");
		let renamed = world.call(&owner.identity, rename(79)).await.unwrap();
		assert_eq!(renamed.name, letter.repeat(79));
	}
}

async fn partner_link(world: &World, owner: &Person, uri: &str) -> DescribeAppLink {
	let create = CreateApp {
		name: "Hiker".into(),
		slug: "hiker".into(),
		webhook_url: None,
	};
	let app = world.call(&owner.identity, create).await.unwrap().app;
	let add = AddAppRedirectUri {
		app_id: app.id.clone(),
		uri: uri.into(),
	};
	world.call(&owner.identity, add).await.unwrap();
	DescribeAppLink {
		app: app.id,
		redirect_uri: uri.into(),
		state: None,
	}
}

#[tokio::test]
async fn link_denial_preserves_the_registered_query_and_never_mints_a_code() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let reader = world.person("reader@example.test").await;
	let who = &reader.identity;
	let uri = "https://Partner.example:443/path?keep=%2f&next=a%2Bb";
	let mut input = partner_link(&world, &owner, uri).await;
	assert_unauthorized(world.call(&world.anonymous(), input.clone()).await);
	let view = world.call(who, input.clone()).await.unwrap();
	assert_eq!(view.app_id, input.app);
	assert_eq!(view.app_name, "Hiker");
	assert_eq!(view.redirect_uri, uri);
	let deny = DecideAppLink {
		request: view.clone(),
		approve: false,
	};
	let answer = world.call(who, deny).await.unwrap();
	assert_eq!(answer.redirect_to, format!("{uri}&error=access_denied"));

	input.app = "hiker".into();
	input.state = Some(" +&=% ".into());
	let request = world.call(who, input.clone()).await.unwrap();
	assert_eq!(request.app_id, view.app_id);
	let deny = DecideAppLink {
		request,
		approve: false,
	};
	let answer = world.call(who, deny).await.unwrap();
	assert_eq!(
		answer.redirect_to,
		format!("{uri}&error=access_denied&state=+%2B%26%3D%25+")
	);
	for state in [
		String::new(),
		"a".repeat(257),
		"a\n".into(),
		"a\\b".into(),
		"☀".into(),
	] {
		let bad = DescribeAppLink {
			state: Some(state),
			..input.clone()
		};
		assert_invalid(world.call(who, bad).await, "invalidRequest");
	}
	for bad in [
		"https://partner.example/path?keep=%2F&next=a%2Bb",
		"https://other.example/path",
		" https://Partner.example:443/path?keep=%2f&next=a%2Bb",
	] {
		let changed = DescribeAppLink {
			redirect_uri: bad.into(),
			..input.clone()
		};
		assert!(world.call(who, changed).await.is_err());
		for approve in [true, false] {
			let mut request = view.clone();
			request.redirect_uri = bad.into();
			assert!(
				world
					.call(who, DecideAppLink { request, approve })
					.await
					.is_err()
			);
		}
	}
	let decision = |approve| DecideAppLink {
		request: view.clone(),
		approve,
	};
	for approve in [true, false] {
		assert_forbidden(
			world.call(&owner.identity, decision(approve)).await,
			"sessionChanged",
		);
	}
	let mut update = verily_app::ops::UpdateApp {
		app_id: view.app_id.clone(),
		name: "Changed".into(),
		webhook_url: None,
		active: true,
	};
	world.call(&owner.identity, update.clone()).await.unwrap();
	assert_conflict(world.call(who, decision(true)).await, "appChanged");
	update.active = false;
	world.call(&owner.identity, update).await.unwrap();
	assert_forbidden(world.call(who, input).await, "appInactive");
	for approve in [true, false] {
		assert_forbidden(world.call(who, decision(approve)).await, "appInactive");
	}
	assert!(
		!verily_backend::schema::VerilyAppLinkCodeRow::query()
			.exists(&world.db)
			.await
			.unwrap()
	);
}

#[tokio::test]
async fn both_accounts_must_still_be_eligible_at_the_link_decision() {
	for close_owner in [true, false] {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let person = world.person("reader@example.test").await;
		let input = partner_link(&world, &owner, "com.example.hiker://callback").await;
		let view = world.call(&person.identity, input.clone()).await.unwrap();
		let reason = if close_owner {
			let close = verily_app::ops::CloseAccount {
				confirmation: "DELETE".into(),
			};
			world.call(&owner.identity, close).await.unwrap();
			"accountClosed"
		} else {
			world
				.auth
				.disable(person.account(), &leptoskit_auth::RequestInfo::default())
				.await
				.unwrap();
			"accountUnavailable"
		};
		assert_forbidden(world.call(&person.identity, input).await, reason);
		for approve in [true, false] {
			let decision = DecideAppLink {
				request: view.clone(),
				approve,
			};
			assert_forbidden(world.call(&person.identity, decision).await, reason);
		}
		assert!(
			!verily_backend::schema::VerilyAppLinkCodeRow::query()
				.exists(&world.db)
				.await
				.unwrap()
		);
	}
}

const CONFIRM: &str = "/api/v1/confirmations";

/// Sends one signed action write and reads its answer.
async fn write_action(
	world: &World,
	app: &VerilyAppCreated,
	path: &str,
	body: &Value,
	expected: StatusCode,
) -> Value {
	let request = Request::post(path)
		.header("authorization", format!("Bearer {}", app.api_key_once))
		.header("content-type", "application/json")
		.header("Verily-Timestamp", Utc::now().timestamp())
		.body(Body::from(body.to_string()))
		.unwrap();
	let response = router(world.db.clone(), world.backend.clone())
		.oneshot(request)
		.await
		.unwrap();
	read(response, expected).await
}

async fn draft(world: &World, app: &VerilyAppCreated) -> String {
	draft_as(world, app, "walk").await
}

async fn draft_as(world: &World, app: &VerilyAppCreated, key: &str) -> String {
	let body = json!({
		"actionKey": key,
		"title": "Take a walk",
		"description": "Log your walk.",
		"recurrence": "once",
		"timeZone": "UTC",
		"requirements": [{
			"requirementKey": "walk",
			"title": "Log your walk",
			"instructions": "Log your walk in the app.",
		}],
	});
	let draft = write_action(world, app, "/api/v1/actions", &body, StatusCode::CREATED).await;
	draft["action"]["id"].as_str().unwrap().to_owned()
}

async fn publish(world: &World, app: &VerilyAppCreated) -> String {
	publish_as(world, app, "walk").await
}

async fn publish_as(world: &World, app: &VerilyAppCreated, key: &str) -> String {
	let id = draft_as(world, app, key).await;
	let path = format!("/api/v1/actions/{id}/publish");
	let live = write_action(
		world,
		app,
		&path,
		&json!({"expectedRevision": 1}),
		StatusCode::OK,
	)
	.await;
	assert_eq!(live["action"]["status"], "active");
	id
}

#[tokio::test]
async fn a_partner_pauses_a_live_action_and_nothing_else() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let id = draft(&world, &app).await;
	let write = async |verb: &str, revision: i64, expected| {
		let path = format!("/api/v1/actions/{id}/{verb}");
		let body = json!({"expectedRevision": revision});
		write_action(&world, &app, &path, &body, expected).await
	};
	let stored = async || {
		ActionRow::get(&world.db, Id::from_uuid(id.parse().unwrap()))
			.await
			.unwrap()
	};

	// A paused draft could be resumed, which would skip publishing.
	let refused = write("pause", 1, StatusCode::CONFLICT).await;
	assert_eq!(refused["error"], "not_live");
	assert_eq!(stored().await.status, "draft");

	write("publish", 1, StatusCode::OK).await;
	let paused = write("pause", 2, StatusCode::OK).await;
	assert_eq!(paused["action"]["id"], id);
	assert_eq!(paused["action"]["status"], "paused");
	assert_eq!(stored().await.status, "paused");

	for status in ["paused", "completed"] {
		let mut action = stored().await;
		action.status = status.to_owned();
		action.save(&world.db).await.unwrap();
		let refused = write("pause", 2, StatusCode::CONFLICT).await;
		assert_eq!(refused["error"], "not_live");
		assert_eq!(stored().await.status, status);
	}
}

async fn begin(world: &World, person: &Person, action: &str) -> AttemptOpened {
	world
		.call(
			&person.identity,
			BeginAttempt {
				action_id: action.into(),
			},
		)
		.await
		.unwrap()
}

fn status(opened: &AttemptOpened) -> AppProofStatus {
	AppProofStatus {
		attempt_id: opened.attempt_id.clone(),
		requirement_id: opened.requirement_id.clone(),
	}
}

async fn link(world: &World, person: &Person, app: &VerilyAppCreated, user: &str) -> String {
	let mut body = grant(world, person, app).await;
	body["externalUserId"] = json!(user);
	let linked = read(exchange(world, app, &body).await, StatusCode::OK).await;
	linked["subject"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn app_proof_requires_the_bound_partner_and_cannot_be_captured_or_self_reported() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sibling = register(&world, &owner, "sibling").await;
	let action = publish(&world, &app).await;
	let opened = begin(&world, &walker, &action).await;
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::LinkFirst))
	);
	// The App knows nobody by this subject.
	let stranger = event("vls_ABCDEFGHIJKLMNOPQRSTUV");
	let refused = read(
		deliver(&world, &app, &stranger).await,
		StatusCode::NOT_FOUND,
	)
	.await;
	assert_eq!(refused["error"], "unknown_subject");
	link(&world, &walker, &app, "member").await;
	// The sibling knows the walker too, but the action isn't its own.
	let subject = link(&world, &walker, &sibling, "member").await;
	undecided(
		deliver(&world, &sibling, &event(&subject)).await,
		StatusCode::NOT_FOUND,
	)
	.await;
	support::assert_invalid(
		world
			.call(
				&walker.identity,
				BeginCapture {
					attempt_id: opened.attempt_id.clone(),
					requirement_id: opened.requirement_id.clone(),
				},
			)
			.await,
		"externalProof",
	);
	support::assert_invalid(
		world
			.call(
				&walker.identity,
				verily_app::ops::SubmitLiveProof {
					attempt_id: opened.attempt_id.clone(),
					requirement_id: opened.requirement_id.clone(),
					digest_hex: support::digest(1),
				},
			)
			.await,
		"externalProof",
	);
	assert_eq!(
		world
			.call(
				&walker.identity,
				CompleteAttempt {
					attempt_id: opened.attempt_id.clone()
				}
			)
			.await
			.unwrap()
			.status,
		AttemptStatus::CollectingEvidence
	);
	for _ in 0..2 {
		assert_eq!(
			world.call(&walker.identity, status(&opened)).await.unwrap(),
			Some(("hiker".into(), AppProofPhase::AwaitPush))
		);
	}
	let sys = world.db.system("check partner proof");
	assert!(!Evidence::query().exists(&sys).await.unwrap());
}

#[tokio::test]
async fn a_link_code_lets_an_app_confirm_someone_it_never_linked() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let opened = begin(&world, &walker, &action).await;
	let code = |opened: &AttemptOpened| AppLinkCode {
		attempt_id: opened.attempt_id.clone(),
		requirement_id: opened.requirement_id.clone(),
	};
	assert_not_found(world.call(&other.identity, code(&opened)).await);
	assert_unauthorized(world.call(&world.anonymous(), code(&opened)).await);
	let sys = world.db.system("read the links in a test");
	assert_eq!(VerilyAppLinkRow::query().count(&sys).await.unwrap(), 0);

	let first = world.call(&walker.identity, code(&opened)).await.unwrap();
	assert!(first.starts_with("vls_") && first.len() == 26, "{first}");
	assert!(!first.contains(&walker.account().to_string()));
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::AwaitPush))
	);
	// It stays the same, also when the App links the account by itself.
	let again = world.call(&walker.identity, code(&opened)).await.unwrap();
	assert_eq!(again, first);
	assert_eq!(link(&world, &walker, &app, "member").await, first);
	assert_eq!(VerilyAppLinkRow::query().count(&sys).await.unwrap(), 1);

	// Someone else's is another one.
	let second = begin(&world, &other, &action).await;
	let others = world.call(&other.identity, code(&second)).await.unwrap();
	assert_ne!(others, first);

	// Whoever revokes the link is unknown to the App until they give it a new
	// code, and the old one stays dead.
	let revoke = RevokeAppLink {
		app_id: app.app.id.clone(),
	};
	world.call(&other.identity, revoke).await.unwrap();
	let fresh = world.call(&other.identity, code(&second)).await.unwrap();
	assert_ne!(fresh, others);
	let refused = read(
		deliver(&world, &app, &event(&others)).await,
		StatusCode::NOT_FOUND,
	)
	.await;
	assert_eq!(refused["error"], "unknown_subject");

	let mut done = event(&first);
	done["eventId"] = json!("evt:first");
	read(deliver(&world, &app, &done).await, StatusCode::ACCEPTED).await;
	let complete = CompleteAttempt {
		attempt_id: opened.attempt_id.clone(),
	};
	let outcome = world.call(&walker.identity, complete).await.unwrap();
	assert_eq!(outcome.status, AttemptStatus::Verified);
	// There is nothing left for the App to confirm.
	assert_not_found(world.call(&walker.identity, code(&opened)).await);
	assert_eq!(
		world.call(&other.identity, status(&second)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::AwaitPush))
	);
}

#[tokio::test]
async fn confirmations_are_idempotent_and_never_transfer_to_another_participant() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let opened = begin(&world, &walker, &action).await;
	let second = begin(&world, &other, &action).await;
	assert_not_found(world.call(&other.identity, status(&opened)).await);
	let body = event(&link(&world, &walker, &app, "member").await);
	let others = event(&link(&world, &other, &app, "someone-else").await);
	let sys = world.db.system("check partner proof");
	let complete = || CompleteAttempt {
		attempt_id: opened.attempt_id.clone(),
	};
	for status in ["accepted", "duplicate"] {
		assert_eq!(
			read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await,
			json!({"eventId":"evt:walk-1","status":status,"attemptStatus":"verified"})
		);
	}
	assert_eq!(
		world
			.call(&walker.identity, complete())
			.await
			.unwrap()
			.status,
		AttemptStatus::Verified
	);
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some((
			"hiker".into(),
			AppProofPhase::Outcome(AttemptStatus::Verified)
		))
	);
	let mut again = body.clone();
	again["eventId"] = json!("evt:walk-2");
	for (changed, error) in [(&others, "event_conflict"), (&again, "action_unavailable")] {
		let refused = read(deliver(&world, &app, changed).await, StatusCode::CONFLICT).await;
		assert_eq!(refused["error"], error);
	}
	assert_eq!(
		world.call(&other.identity, status(&second)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::AwaitPush))
	);
	assert_eq!(
		VerilyAppConfirmationRow::query().count(&sys).await.unwrap(),
		1
	);
	assert_eq!(
		Evidence::query()
			.one(&sys)
			.await
			.unwrap()
			.attempt_id
			.to_string(),
		opened.attempt_id
	);
	assert_eq!(
		EvidenceDecision::query()
			.one(&sys)
			.await
			.unwrap()
			.verifier_type,
		"verily-app"
	);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
}

/// Proof this person already sent, one attempt a period, all just now.
async fn busy(world: &World, person: &Person, action: &str) {
	let db = world.db.system("make someone busy");
	for period in 0..5 {
		let attempt = NewAttempt {
			action_id: Id::from_uuid(action.parse().unwrap()),
			participant_id: person.account(),
			period_key: format!("earlier-{period}"),
			idempotency_key: format!("busy-{period}"),
			status: "verified".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: Some(Utc::now()),
			verified_at: Some(Utc::now()),
		}
		.insert(&db)
		.await
		.unwrap();
		NewEvidence {
			attempt_id: attempt.id,
			requirement_key: "earlier".into(),
			kind: "external_app".into(),
			storage_path: None,
			storage_version_id: None,
			mime_type: None,
			sha256_digest: None,
			byte_length: None,
			provenance_level: "basic".into(),
			capture_manifest: None,
			capture_signature: None,
			capture_public_key: None,
			capture_key_id: None,
			capture_key_storage: None,
			measurement: None,
			captured_at: Utc::now(),
		}
		.insert(&db)
		.await
		.unwrap();
	}
}

#[tokio::test]
async fn a_confirmation_the_abuse_gate_holds_reaches_a_reviewer() {
	for accept in [true, false] {
		let mut world = world().await;
		std::sync::Arc::get_mut(&mut world.backend.0)
			.unwrap()
			.abuse_gate = Some(AbuseGate::new("a test secret for the abuse gate"));
		let owner = world.person("owner@example.test").await;
		let walker = world.person("walker@example.test").await;
		let staff = world.person("staff@example.test").await;
		world.grant_reviewer(&staff).await;
		let app = register(&world, &owner, "hiker").await;
		let action = publish(&world, &app).await;
		let opened = begin(&world, &walker, &action).await;
		let body = event(&link(&world, &walker, &app, "member").await);
		busy(&world, &walker, &action).await;
		let held = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
		assert_eq!(held["attemptStatus"], "pendingReview");
		let attempt = async || {
			Attempt::get(
				&world.db.system("read the held attempt"),
				Id::from_uuid(opened.attempt_id.parse().unwrap()),
			)
			.await
			.unwrap()
			.status
		};
		assert_eq!(attempt().await, "pending_review");

		let queue = world
			.call(&staff.identity, ListReviewQueue {})
			.await
			.unwrap();
		assert_eq!(queue.len(), 1);
		assert_eq!(queue[0].kind, ProofKind::App);
		assert_eq!(
			queue[0].measured,
			Some(ProofMeasurement::App { confirmed: true })
		);
		assert_eq!(queue[0].media_review_url, None);
		world
			.call(
				&staff.identity,
				ReviewAttempt {
					review_id: queue[0].id.clone(),
					accept,
					note: "Asked the partner.".into(),
				},
			)
			.await
			.unwrap();
		assert_eq!(
			attempt().await,
			if accept { "verified" } else { "rejected" }
		);
	}
}

#[tokio::test]
async fn ambiguous_or_disabled_accounts_cannot_supply_partner_proof() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let opened = begin(&world, &person, &action).await;
	let body = event(&subject);
	for (account_id, external) in [(other.account(), "member"), (person.account(), "duplicate")] {
		let mut extra = NewVerilyAppLinkRow {
			app_id: Id::from_uuid(app.app.id.parse().unwrap()),
			account_id,
			external_user_id: external.into(),
			subject: None,
		}
		.insert(&world.db)
		.await
		.unwrap();
		assert_eq!(
			world.call(&person.identity, status(&opened)).await.unwrap(),
			Some(("hiker".into(), AppProofPhase::LinkFirst))
		);
		undecided(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
		extra.delete(&world.db).await.unwrap();
	}
	world
		.auth
		.disable(person.account(), &leptoskit_auth::RequestInfo::default())
		.await
		.unwrap();
	undecided(deliver(&world, &app, &body).await, StatusCode::FORBIDDEN).await;
	assert!(
		!VerilyAppConfirmationRow::query()
			.exists(&world.db)
			.await
			.unwrap()
	);
}

#[tokio::test]
async fn a_replacement_link_cannot_replay_an_old_confirmation() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let successor = world.person("successor@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject);
	read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	world
		.call(
			&person.identity,
			verily_app::ops::RevokeAppLink {
				app_id: app.app.id.clone(),
			},
		)
		.await
		.unwrap();
	let unknown = read(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
	assert_eq!(unknown["error"], "unknown_subject");
	let inherited = link(&world, &successor, &app, "member").await;
	assert_ne!(inherited, subject);
	let opened = begin(&world, &successor, &action).await;
	let unknown = read(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
	assert_eq!(unknown["error"], "unknown_subject");
	let conflict = read(
		deliver(&world, &app, &event(&inherited)).await,
		StatusCode::CONFLICT,
	)
	.await;
	assert_eq!(conflict["error"], "event_conflict");
	assert_eq!(
		world
			.call(&successor.identity, status(&opened))
			.await
			.unwrap(),
		Some(("hiker".into(), AppProofPhase::AwaitPush))
	);
	world
		.call(
			&owner.identity,
			verily_app::ops::UpdateApp {
				app_id: app.app.id.clone(),
				name: "hiker".into(),
				webhook_url: None,
				active: false,
			},
		)
		.await
		.unwrap();
	let mut fresh = event(&inherited);
	fresh["eventId"] = json!("evt:walk-2");
	undecided(
		deliver(&world, &app, &fresh).await,
		StatusCode::UNAUTHORIZED,
	)
	.await;
	assert_not_found(world.call(&successor.identity, status(&opened)).await);
}

async fn pull_action(world: &World, owner: &Person, app: &VerilyAppCreated) -> String {
	use verily_shared::{
		ActionRecurrence, ActionRequirementDraft, ActionRequirementKind, AppVerificationMode,
		CreateActionDefinitionRequest,
	};

	world
		.call(
			&owner.identity,
			verily_app::ops::UpdateApp {
				app_id: app.app.id.clone(),
				name: "hiker".into(),
				webhook_url: Some("https://partner.example/verify".into()),
				active: true,
			},
		)
		.await
		.unwrap();
	let mut rule = ActionRequirementDraft::new(
		"app-proof",
		ActionRequirementKind::ExternalApp,
		"Partner verification",
		"Log your walk",
		true,
	);
	rule.app_id = Some(app.app.id.parse().unwrap());
	rule.app_verification_mode = Some(AppVerificationMode::Pull);
	let sys = world.db.system("publish unpaid pull fixture");
	let draft = verily_rewards::store::create_action(
		&sys,
		&world.rewards,
		owner.account().uuid(),
		"Hiker",
		&CreateActionDefinitionRequest {
			action_key: "pull-walk".into(),
			title: "Take a walk".into(),
			description: "Log your walk.".into(),
			recurrence: ActionRecurrence::Once,
			time_zone: "UTC".into(),
			max_verified_completions: None,
			opens_at: None,
			closes_at: None,
			requirements: vec![rule],
			reward: None,
		},
	)
	.await
	.unwrap();
	verily_rewards::store::publish_action(
		&sys,
		&world.rewards,
		owner.account().uuid(),
		draft.id,
		draft.revision,
	)
	.await
	.unwrap();
	draft.id.to_string()
}

/// The page explains a refusal before it happens, so both read one rule.
#[tokio::test]
async fn an_action_says_when_its_app_cannot_confirm_it() {
	use ActionAvailability::{AppUnavailable, Draft, Open};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let unpublished = draft(&world, &app).await;
	let push = publish_as(&world, &app, "stroll").await;
	let pull = pull_action(&world, &owner, &app).await;
	let availability = async |person: &Person, action_id: &str| {
		let read = GetAction {
			action_id: action_id.to_owned(),
		};
		let detail = world.call(&person.identity, read).await.unwrap();
		detail.availability.unwrap()
	};
	// Verily only calls the App for a pull. A push comes from the App itself.
	let hook = Some("https://partner.example/verify");
	for (webhook_url, active, pushed, pulled) in [
		(hook, true, Open, Open),
		(None, true, Open, AppUnavailable),
		(hook, false, AppUnavailable, AppUnavailable),
	] {
		let change = UpdateApp {
			app_id: app.app.id.clone(),
			name: "hiker".into(),
			webhook_url: webhook_url.map(Into::into),
			active,
		};
		// Turning an App off is final, so that comes last.
		world.call(&owner.identity, change).await.unwrap();
		for (action, expected) in [(&push, pushed), (&pull, pulled)] {
			for person in [&owner, &walker] {
				assert_eq!(availability(person, action).await, expected);
			}
			let start = BeginAttempt {
				action_id: action.clone(),
			};
			let started = world.call(&walker.identity, start).await;
			assert_eq!(started.is_ok(), expected == Open, "{started:?}");
			// Nor can they go on with what they started while it was open.
			let read = GetAction {
				action_id: action.clone(),
			};
			let page = world.call(&walker.identity, read).await.unwrap();
			assert_eq!(page.mine.unwrap().can_continue, expected == Open);
		}
		// Nobody can start a draft anyway, and that is the first thing to change.
		assert_eq!(availability(&owner, &unpublished).await, Draft);
	}
}

/// An App can disappear from under an action, whose rules only name it.
#[tokio::test]
async fn an_action_says_when_its_app_is_gone() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish_as(&world, &app, "stroll").await;
	let system = world.db.system("delete an App in a test");
	let id = Id::from_uuid(app.app.id.parse().unwrap());
	let mut row = VerilyAppRow::get(&system, id).await.unwrap();
	row.delete(&system).await.unwrap();

	for person in [&owner, &walker] {
		let read = GetAction {
			action_id: action.clone(),
		};
		let detail = world.call(&person.identity, read).await.unwrap();
		assert_eq!(
			detail.availability,
			Some(ActionAvailability::AppUnavailable)
		);
	}
	let stands = listed(&world, &owner, &action).await;
	assert_eq!(stands, ActionAvailability::AppUnavailable);
	let start = BeginAttempt { action_id: action };
	let refused = world.call(&walker.identity, start).await.unwrap_err();
	assert!(matches!(refused, leptoskit_rpc::Error::NotFound(_)));
	assert_eq!(refused.message(), "appProofUnavailable");
}

/// The page and the list never trust more than starting does: only an App of the
/// action's own creator, named by a rule that starting accepts.
#[tokio::test]
async fn an_action_needs_its_creators_own_app_and_a_rule_that_works() {
	use ActionAvailability::{AppUnavailable, Open};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let other = world.person("other@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action_id = publish(&world, &app).await;
	let system = world.db.system("change an App and a rule in a test");
	let app_id = Id::from_uuid(app.app.id.parse().unwrap());
	let id = Id::<ActionRow>::from_uuid(action_id.parse().unwrap());
	for (app_owner, required, stands) in [
		(&other, true, AppUnavailable),
		(&owner, false, AppUnavailable),
		(&owner, true, Open),
	] {
		let mut row = VerilyAppRow::get(&system, app_id).await.unwrap();
		row.owner_id = app_owner.account();
		row.save(&system).await.unwrap();
		let mut row = ActionRow::get(&system, id).await.unwrap();
		let mut rules: Value = serde_json::from_str(&row.requirements_json).unwrap();
		rules[0]["draft"]["isRequired"] = json!(required);
		row.requirements_json = rules.to_string();
		row.save(&system).await.unwrap();

		assert_eq!(listed(&world, &owner, &action_id).await, stands);
		let start = BeginAttempt {
			action_id: action_id.clone(),
		};
		let started = world.call(&walker.identity, start).await;
		assert_eq!(started.is_ok(), stands == Open, "{started:?}");
	}
}

/// Without an answer about the App, neither the page nor the list may promise
/// that it's open. Nobody asks about Apps for actions without one.
#[tokio::test]
async fn an_app_check_that_fails_is_an_error() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish_as(&world, &app, "stroll").await;
	let photo = photo_action(&world, &walker).await;
	world
		.db
		.system("break the Apps table in a test")
		.execute(Statement::new(
			"ALTER TABLE verily_apps RENAME TO broken_apps",
			Vec::new(),
		))
		.await
		.unwrap();

	let read = GetAction {
		action_id: action.clone(),
	};
	let start = BeginAttempt { action_id: action };
	for person in [&owner, &walker] {
		let failed = world.call(&person.identity, read.clone()).await;
		assert!(
			matches!(failed, Err(leptoskit_rpc::Error::Server(_))),
			"{failed:?}"
		);
	}
	let failed = world.call(&walker.identity, start).await;
	assert!(
		matches!(failed, Err(leptoskit_rpc::Error::Server(_))),
		"{failed:?}"
	);
	let failed = world.call(&owner.identity, ListMyActions {}).await;
	assert!(
		matches!(failed, Err(leptoskit_rpc::Error::Server(_))),
		"{failed:?}"
	);
	let stands = listed(&world, &walker, &photo).await;
	assert_eq!(stands, ActionAvailability::Open);
}

/// A live action that asks for a photo, so no App has a say in it.
async fn photo_action(world: &World, owner: &Person) -> String {
	let draft = DraftInput {
		title: "Photograph the oak".into(),
		summary: "Take a photo of the oak by the gate.".into(),
		place_name: "The old oak".into(),
		proofs: vec![ProofKind::Photo],
		..DraftInput::blank()
	};
	let saved = world.call(&owner.identity, save_draft(draft)).await;
	let live = PublishAction {
		action_id: saved.unwrap().id,
		revision: 1,
		with_reward: false,
	};
	world.call(&owner.identity, live.clone()).await.unwrap();
	live.action_id
}

/// The creator's list, which has to say what the page of each action says.
async fn my_list(world: &World, owner: &Person) -> Vec<DraftRow> {
	let rows = world.call(&owner.identity, ListMyActions {}).await.unwrap();
	for row in &rows {
		let read = GetAction {
			action_id: row.id.clone(),
		};
		let page = world.call(&owner.identity, read).await.unwrap();
		assert_eq!(row.availability, page.availability, "{}", row.title);
	}
	rows
}

/// Where the creator's list says that `action` stands.
async fn listed(world: &World, owner: &Person, action: &str) -> ActionAvailability {
	let rows = my_list(world, owner).await;
	let row = rows.into_iter().find(|row| row.id == action).unwrap();
	row.availability.unwrap()
}

async fn hold(world: &World, reporter: &Person, kind: &str, id: &str) {
	NewModerationCaseRow {
		reporter_id: reporter.account(),
		owner_id: None,
		target_kind: kind.into(),
		target_id: id.into(),
		reason: "unsafe_location".into(),
		status: "held".into(),
		holds_on_report: false,
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&world.db)
	.await
	.unwrap();
}

/// One App that can't confirm says nothing about the actions of another, or
/// about those that need no App.
#[tokio::test]
async fn a_creators_list_says_which_actions_their_app_cannot_confirm() {
	use ActionAvailability::{AppUnavailable, Draft, Open};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let reporter = world.person("reporter@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let other = register(&world, &owner, "climber").await;
	let unpublished = draft(&world, &app).await;
	let push = publish_as(&world, &app, "stroll").await;
	let pull = pull_action(&world, &owner, &app).await;
	let climb = publish_as(&world, &other, "climb").await;
	let photo = photo_action(&world, &owner).await;

	let hook = Some("https://partner.example/verify");
	for (webhook_url, active, pushed, pulled) in [
		(hook, true, Open, Open),
		(None, true, Open, AppUnavailable),
		(hook, false, AppUnavailable, AppUnavailable),
	] {
		let change = UpdateApp {
			app_id: app.app.id.clone(),
			name: "hiker".into(),
			webhook_url: webhook_url.map(Into::into),
			active,
		};
		world.call(&owner.identity, change).await.unwrap();
		for (action, stands) in [
			(&unpublished, Draft),
			(&push, pushed),
			(&pull, pulled),
			(&climb, Open),
			(&photo, Open),
		] {
			let case = format!("{webhook_url:?}, {active}");
			assert_eq!(listed(&world, &owner, action).await, stands, "{case}");
		}
	}

	hold(&world, &reporter, "app", &other.app.id).await;
	assert_eq!(listed(&world, &owner, &climb).await, AppUnavailable);
	assert_eq!(listed(&world, &owner, &photo).await, Open);
}

/// Whatever else keeps people out comes first, because the App alone wouldn't
/// let them back in.
#[tokio::test]
async fn an_app_is_only_the_reason_when_nothing_else_is() {
	use ActionAvailability::{AppUnavailable, Closed, Completed, Full, Held, NotYetOpen, Paused};
	use chrono::Duration;

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let reporter = world.person("reporter@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let revoke = UpdateApp {
		app_id: app.app.id.clone(),
		name: "hiker".into(),
		webhook_url: None,
		active: false,
	};
	world.call(&owner.identity, revoke).await.unwrap();
	assert_eq!(listed(&world, &owner, &action).await, AppUnavailable);

	let before = Some(Utc::now() - Duration::days(1));
	let after = Some(Utc::now() + Duration::days(1));
	let id = Id::<ActionRow>::from_uuid(action.parse().unwrap());
	for (status, opens_at, closes_at, limit, stands) in [
		("active", after, None, None, NotYetOpen),
		("active", None, before, None, Closed),
		("active", None, None, Some(0), Full),
		("paused", None, None, None, Paused),
		("completed", None, None, None, Completed),
		("active", before, after, Some(1), AppUnavailable),
	] {
		let mut row = ActionRow::get(&world.db, id).await.unwrap();
		status.clone_into(&mut row.status);
		row.opens_at = opens_at;
		row.closes_at = closes_at;
		row.max_verified_completions = limit;
		row.save(&world.db).await.unwrap();
		assert_eq!(listed(&world, &owner, &action).await, stands, "{status}");
	}
	hold(&world, &reporter, "action", &action).await;
	assert_eq!(listed(&world, &owner, &action).await, Held);
}

/// An App's name can be older than the rule about names, and then it can't
/// confirm anyone. Resuming is refused for that, as it is once the App is off.
#[tokio::test]
async fn pausing_and_resuming_answer_with_what_the_list_says() {
	use ActionAvailability::{Open, Paused};

	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let change = async |paused: bool| {
		let action_id = action.clone();
		world
			.call(&owner.identity, PauseAction { action_id, paused })
			.await
	};
	let agrees = async |mut answer: DraftRow, stands: ActionAvailability| {
		assert_eq!(answer.availability, Some(stands));
		let rows = my_list(&world, &owner).await;
		// Only the list counts who took it up.
		answer.uptake = rows[0].uptake;
		assert_eq!(rows, [answer]);
	};
	agrees(change(true).await.unwrap(), Paused).await;
	agrees(change(false).await.unwrap(), Open).await;

	let system = world.db.system("name an App in a test");
	let id = Id::from_uuid(app.app.id.parse().unwrap());
	let mut row = VerilyAppRow::get(&system, id).await.unwrap();
	row.name.push('\u{202e}');
	row.save(&system).await.unwrap();
	let paused = change(true).await.unwrap();
	support::assert_invalid(change(false).await, "appUnavailable");
	agrees(paused, Paused).await;
}

fn ask(opened: &AttemptOpened) -> RequestAppVerification {
	RequestAppVerification {
		attempt_id: opened.attempt_id.clone(),
		requirement_id: opened.requirement_id.clone(),
		reference: Some("  order-123  ".into()),
	}
}

#[tokio::test]
async fn pull_requires_the_active_linked_participant_and_queues_once_without_a_decision() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = pull_action(&world, &owner, &app).await;
	let opened = begin(&world, &walker, &action).await;
	support::assert_unauthorized(world.call(&world.anonymous(), ask(&opened)).await);
	let own = begin(&world, &owner, &action).await;
	link(&world, &owner, &app, "owner").await;
	assert_not_found(world.call(&owner.identity, ask(&own)).await);
	assert_not_found(world.call(&other.identity, ask(&opened)).await);
	assert_not_found(world.call(&walker.identity, ask(&opened)).await);
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::LinkFirst))
	);
	link(&world, &walker, &app, "member").await;
	let push = publish(&world, &app).await;
	let wrong = begin(&world, &walker, &push).await;
	assert_not_found(world.call(&walker.identity, ask(&wrong)).await);
	assert_not_found(
		world
			.call(
				&walker.identity,
				RequestAppVerification {
					requirement_id: wrong.requirement_id,
					..ask(&opened)
				},
			)
			.await,
	);
	for reference in ["a".repeat(121), "line\nbreak".into(), "bad?".into()] {
		support::assert_invalid(
			world
				.call(
					&walker.identity,
					RequestAppVerification {
						reference: Some(reference),
						..ask(&opened)
					},
				)
				.await,
			"invalidReference",
		);
	}
	let sys = world.db.system("inspect pull request");
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::Ready))
	);
	assert!(!VerilyAppPullCheckRow::query().exists(&sys).await.unwrap());
	for _ in 0..2 {
		world.call(&walker.identity, ask(&opened)).await.unwrap();
		assert_eq!(
			world.call(&walker.identity, status(&opened)).await.unwrap(),
			Some(("hiker".into(), AppProofPhase::Checking))
		);
	}
	let mut check = VerilyAppPullCheckRow::query().one(&sys).await.unwrap();
	assert_eq!(check.attempt_id.to_string(), opened.attempt_id);
	assert_eq!(check.requirement_id, opened.requirement_id);
	assert_eq!(check.app_id.to_string(), app.app.id);
	assert_eq!(check.attempts, 0);
	let jobs = leptoskit_rpc::server::jobs::JobRow::query()
		.filter(|j| j.name.eq("ask_partner"))
		.all(&sys)
		.await
		.unwrap();
	assert_eq!(jobs.len(), 1);
	assert_eq!(jobs[0].arguments.0["reference"], "order-123");
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	check.status = "failed".into();
	check.save(&sys).await.unwrap();
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::Retry))
	);
	world.call(&walker.identity, ask(&opened)).await.unwrap();
	assert_eq!(
		VerilyAppPullCheckRow::query()
			.filter(|c| c.status.eq("pending"))
			.count(&sys)
			.await
			.unwrap(),
		1
	);
	world
		.auth
		.disable(walker.account(), &leptoskit_auth::RequestInfo::default())
		.await
		.unwrap();
	assert_forbidden(
		world.call(&walker.identity, ask(&opened)).await,
		"accountUnavailable",
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
}

#[tokio::test]
async fn a_replacement_mapping_cannot_inherit_a_waiting_pull_check() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = pull_action(&world, &owner, &app).await;
	let opened = begin(&world, &walker, &action).await;
	link(&world, &walker, &app, "member").await;
	world.call(&walker.identity, ask(&opened)).await.unwrap();
	let sys = world.db.system("simulate waiting pull");
	let mut check = VerilyAppPullCheckRow::query().one(&sys).await.unwrap();
	check.attempts = 1;
	check.save(&sys).await.unwrap();
	world
		.call(
			&walker.identity,
			verily_app::ops::RevokeAppLink {
				app_id: app.app.id.clone(),
			},
		)
		.await
		.unwrap();
	let mut body = event(&link(&world, &walker, &app, "member").await);
	body["action"] = json!("pull-walk");
	body["attempt"] = json!(opened.attempt_id);
	undecided(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::Retry))
	);
	world.call(&walker.identity, ask(&opened)).await.unwrap();
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	assert_eq!(
		VerilyAppPullCheckRow::get(&sys, check.id)
			.await
			.unwrap()
			.status,
		"failed"
	);
}

#[tokio::test]
async fn only_the_bound_partner_can_answer_a_waiting_pull_for_the_exact_attempt() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sibling = register(&world, &owner, "sibling").await;
	let action = pull_action(&world, &owner, &app).await;
	let opened = begin(&world, &walker, &action).await;
	let grant = grant(&world, &walker, &app).await;
	let linked = read(exchange(&world, &app, &grant).await, StatusCode::OK).await;
	let subject = linked["subject"].as_str().unwrap();
	let answer = |id: &str, subject: &str, attempt: Option<&str>| {
		let mut body = event(subject);
		body["eventId"] = json!(id);
		body["action"] = json!("pull-walk");
		if let Some(attempt) = attempt {
			body["attempt"] = json!(attempt);
		}
		body
	};
	let refused = async |body: &Value, status| {
		read(deliver(&world, &app, body).await, status).await["error"].clone()
	};
	world.call(&walker.identity, ask(&opened)).await.unwrap();
	let sys = world.db.system("simulate partner pending without network");
	let own = Some(opened.attempt_id.as_str());
	let early = answer("evt:early", subject, own);
	assert_eq!(
		refused(&early, StatusCode::CONFLICT).await,
		"no_open_pull_check"
	);
	let mut check = VerilyAppPullCheckRow::query().one(&sys).await.unwrap();
	check.attempts = 1;
	check.save(&sys).await.unwrap();
	// The sibling knows the walker too, but the check asked the other App.
	let known = link(&world, &walker, &sibling, "member").await;
	undecided(
		deliver(&world, &sibling, &answer("evt:sibling", &known, own)).await,
		StatusCode::NOT_FOUND,
	)
	.await;
	let unnamed = answer("evt:unnamed", subject, None);
	assert_eq!(
		refused(&unnamed, StatusCode::UNPROCESSABLE_ENTITY).await,
		"pull_requires_attempt"
	);
	let nobodys = uuid::Uuid::new_v4().to_string();
	let elsewhere = answer("evt:elsewhere", subject, Some(&nobodys));
	assert_eq!(
		refused(&elsewhere, StatusCode::NOT_FOUND).await,
		"unknown_attempt"
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	let body = answer("evt:answer", subject, own);
	for status in ["accepted", "duplicate"] {
		let reply = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
		assert_eq!(reply["status"], status);
	}
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some((
			"hiker".into(),
			AppProofPhase::Outcome(AttemptStatus::Verified)
		))
	);
	assert_not_found(world.call(&walker.identity, ask(&opened)).await);
	assert_eq!(Evidence::query().count(&sys).await.unwrap(), 1);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
}

/// Someone's pull check that the App said is pending, a day after that.
struct ExpiredPull {
	app: VerilyAppCreated,
	walker: Person,
	subject: String,
	opened: AttemptOpened,
}

async fn expired_pull(world: &World) -> ExpiredPull {
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(world, &owner, "hiker").await;
	let action = pull_action(world, &owner, &app).await;
	let opened = begin(world, &walker, &action).await;
	let subject = link(world, &walker, &app, "member").await;
	world.call(&walker.identity, ask(&opened)).await.unwrap();
	let sys = world.db.system("age waiting pull");
	let old = Utc::now() - chrono::Duration::hours(25);
	VerilyAppLinkRow::update()
		.filter(|l| l.account_id.eq(walker.account()))
		.set(|l| l.created_at, old)
		.run(&sys)
		.await
		.unwrap();
	VerilyAppPullCheckRow::update()
		.filter(|c| c.status.eq("pending"))
		.set(|c| c.created_at, old)
		.set(|c| c.attempts, 1)
		.run(&sys)
		.await
		.unwrap();
	ExpiredPull {
		app,
		walker,
		subject,
		opened,
	}
}

#[tokio::test]
async fn expired_pull_rejects_late_confirmation_and_settles_once_without_a_call() {
	let world = world().await;
	let ExpiredPull {
		app,
		walker,
		subject,
		opened,
	} = expired_pull(&world).await;
	let sys = world.db.system("inspect expired pull");
	let mut body = event(&subject);
	body["action"] = json!("pull-walk");
	body["attempt"] = json!(opened.attempt_id);
	let late = read(deliver(&world, &app, &body).await, StatusCode::CONFLICT).await;
	assert_eq!(late["error"], "no_open_pull_check");
	for expected in [1, 0] {
		assert_eq!(
			verily_backend::jobs::run_pull_check_sweep(&world.db, &world.backend)
				.await
				.unwrap(),
			expected
		);
	}
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::Expired))
	);
	let decision = EvidenceDecision::query().one(&sys).await.unwrap();
	assert_eq!(decision.verifier_type, "verily-app-pull");
	assert_eq!(decision.reason_code, "app_verification_expired");
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		0
	);
}

/// What a stand-in for the App answers one call with.
type Said = Result<(u16, &'static str), &'static str>;

const ACCEPTED: Said = Ok((200, r#"{"verdict":"accepted"}"#));
const PENDING: Said = Ok((200, r#"{"verdict":"pending"}"#));

/// Someone who asked for a pull check that nobody has called about yet.
struct Asked {
	world: World,
	owner: Person,
	walker: Person,
	app: VerilyAppCreated,
	subject: String,
	opened: AttemptOpened,
	check: Id<VerilyAppPullCheckRow>,
}

async fn asked() -> Asked {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = pull_action(&world, &owner, &app).await;
	let opened = begin(&world, &walker, &action).await;
	let subject = link(&world, &walker, &app, "member").await;
	let request = RequestAppVerification {
		reference: Some("order-123".into()),
		..ask(&opened)
	};
	world.call(&walker.identity, request).await.unwrap();
	let sys = world.db.system("find the pull check");
	let check = VerilyAppPullCheckRow::query().one(&sys).await.unwrap().id;
	Asked {
		world,
		owner,
		walker,
		app,
		subject,
		opened,
		check,
	}
}

impl Asked {
	/// Call number `calls`, answered with `said`.
	async fn call(&self, calls: i64, said: Said) -> leptoskit_rpc::Result<()> {
		let post = async |_: &str, (): &(), _: uuid::Uuid, body: &[u8]| {
			openapi::check_call("attempt.verify", body);
			said.map(|(code, body)| (code, body.as_bytes().to_vec()))
		};
		verily_backend::jobs::ask_app(
			&self.world.db.system("ask the App"),
			&self.world.backend,
			self.check,
			None,
			calls,
			|_| Ok(()),
			&post,
		)
		.await
	}

	async fn row(&self) -> VerilyAppPullCheckRow {
		let sys = self.world.db.system("read the pull check");
		VerilyAppPullCheckRow::get(&sys, self.check).await.unwrap()
	}

	/// What the check's row says of the last call, and of the calls so far.
	async fn told(&self) -> (i64, Option<i64>, Option<String>, Option<String>) {
		let row = self.row().await;
		(row.calls, row.last_status_code, row.failure, row.answer)
	}

	/// The check's status, the calls it was settled with, the attempt's
	/// status, and why each decision was made.
	async fn decided(&self) -> (String, i64, String, Vec<String>) {
		let sys = self.world.db.system("read the decision");
		let row = self.row().await;
		let attempt = Attempt::query().one(&sys).await.unwrap();
		let decisions = EvidenceDecision::query().all(&sys).await.unwrap();
		let reasons = decisions.into_iter().map(|d| d.reason_code).collect();
		(row.status, row.attempts, attempt.status, reasons)
	}

	async fn listed(&self) -> Vec<VerilyAppDeliveryRow> {
		let list = ListAppDeliveries {
			app_id: self.app.app.id.clone(),
		};
		self.world.call(&self.owner.identity, list).await.unwrap()
	}

	/// The one question in the App's list, beside what it was told.
	async fn question(&self) -> VerilyAppDeliveryRow {
		let mut rows = self.listed().await;
		rows.retain(|row| row.event_type == "attempt.verify");
		assert_eq!(rows.len(), 1);
		rows.remove(0)
	}

	/// The listed question's status and answer.
	async fn shown(&self) -> (String, Option<String>) {
		let row = self.question().await;
		(row.status, row.answer)
	}

	async fn unlink(&self) {
		let revoke = RevokeAppLink {
			app_id: self.app.app.id.clone(),
		};
		self.world
			.call(&self.walker.identity, revoke)
			.await
			.unwrap();
	}

	/// Makes the check and the link as old as if they were made at `old`.
	async fn asked_at(&self, old: chrono::DateTime<Utc>) {
		let sys = self.world.db.system("age the pull check");
		VerilyAppLinkRow::update()
			.filter(|l| l.account_id.eq(self.walker.account()))
			.set(|l| l.created_at, old)
			.run(&sys)
			.await
			.unwrap();
		VerilyAppPullCheckRow::update()
			.filter(|c| c.id.eq(self.check))
			.set(|c| c.created_at, old)
			.run(&sys)
			.await
			.unwrap();
	}

	/// The App confirms what it said is pending.
	async fn confirm(&self) {
		let answer = self.confirmed("evt:walk-1", Utc::now()).await;
		read(answer, StatusCode::ACCEPTED).await;
	}

	/// What the App hears when it confirms that attempt and says when it happened.
	async fn confirmed(&self, event_id: &str, occurred: chrono::DateTime<Utc>) -> Response {
		let mut body = event(&self.subject);
		body["eventId"] = json!(event_id);
		body["action"] = json!("pull-walk");
		body["attempt"] = json!(self.opened.attempt_id);
		body["occurredAt"] = json!(occurred.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
		deliver(&self.world, &self.app, &body).await
	}

	/// What the page of their proof says.
	async fn page(&self) -> leptoskit_rpc::Result<Option<AppProofPhase>> {
		let status = status(&self.opened);
		let known = self.world.call(&self.walker.identity, status).await?;
		Ok(known.map(|(_, phase)| phase))
	}

	/// The App that Me says they wait for, and whether they can go on by themselves.
	async fn waits(&self) -> (Option<String>, bool) {
		let mine = ListMyAttempts {};
		let mine = self.world.call(&self.walker.identity, mine).await.unwrap();
		let mut mine = mine.into_iter();
		let mine = mine.find(|row| row.id == self.opened.attempt_id).unwrap();
		(mine.waiting_for, mine.can_continue)
	}

	/// The App that the action's own page says they wait for, and whether it says
	/// when they can do it again.
	async fn page_waits(&self) -> (Option<String>, bool) {
		let mut action_id = String::new();
		self.change_action(|action| action_id = action.id.to_string())
			.await;
		let read = GetAction { action_id };
		let page = self.world.call(&self.walker.identity, read).await.unwrap();
		let waiting_for = page.mine.and_then(|mine| mine.waiting_for);
		(waiting_for, page.again_at.is_some())
	}

	/// Changes the action's row, standing in for time or a creator.
	async fn change_action(&self, change: impl FnOnce(&mut ActionRow)) {
		let sys = self.world.db.system("change an action in a test");
		let mut action = ActionRow::query().one(&sys).await.unwrap();
		change(&mut action);
		action.save(&sys).await.unwrap();
	}

	/// They asked at `then`, an hour after they linked the App and started, and
	/// after that the attempt stopped taking new proof.
	async fn asked_before(&self, then: chrono::DateTime<Utc>, since: Since) {
		let sys = self.world.db.system("put an attempt into the past");
		let before = then - chrono::Duration::hours(1);
		let hour_later = then + chrono::Duration::hours(1);
		let mut period = "once".to_owned();
		self.asked_at(then).await;
		VerilyAppLinkRow::update()
			.filter(|l| l.account_id.eq(self.walker.account()))
			.set(|l| l.created_at, before)
			.run(&sys)
			.await
			.unwrap();
		self.change_action(|action| {
			action.published_at = Some(before);
			match since {
				Since::DayOver(hours) => {
					let now = Utc::now();
					let zone = zone_at(now, hours);
					let day = local_date(&zone, then);
					assert_eq!(Some(day), local_date(&zone, now).pred_opt());
					assert_eq!(day, local_date(&zone, before));
					period = day.to_string();
					action.recurrence = "daily".into();
					action.time_zone = zone;
				}
				Since::Closed => action.closes_at = Some(hour_later),
				Since::Completed => action.status = "completed".into(),
				Since::Paused => action.status = "paused".into(),
				Since::Full => {
					action.max_verified_completions = Some(1);
					action.verified_completions = 1;
				}
			}
		})
		.await;
		Attempt::update()
			.filter(|a| a.participant_id.eq(self.walker.account()))
			.set(|a| a.started_at, before)
			.set(|a| a.period_key, period)
			.run(&sys)
			.await
			.unwrap();
	}

	/// Whether an email about a result is due to whoever asked.
	async fn is_emailed(&self) -> bool {
		let sys = self.world.db.system("read which email is due");
		let account = Account::get(&sys, self.walker.account()).await.unwrap();
		account.results_email_at.is_some()
	}

	/// Makes the check and the link a day old, and sweeps.
	async fn a_day_later(&self) {
		self.asked_at(Utc::now() - chrono::Duration::hours(25))
			.await;
		self.sweep().await;
	}

	/// Ends what can't be answered any more, and returns how much that was.
	async fn sweep(&self) -> usize {
		verily_backend::jobs::run_pull_check_sweep(&self.world.db, &self.world.backend)
			.await
			.unwrap()
	}
}

/// Why an attempt takes no new proof any more, although its App was asked before.
#[derive(Clone, Copy, Debug)]
enum Since {
	/// The day of a daily action ended this many hours ago, and up to one more.
	DayOver(u32),
	Closed,
	Completed,
	Paused,
	Full,
}

/// Each one that leaves room for another completion. A confirmation without
/// `attempt` has two hours after the end of a day, so one day is over for longer.
const OVER: [Since; 5] = [
	Since::DayOver(0),
	Since::DayOver(3),
	Since::Closed,
	Since::Completed,
	Since::Paused,
];

fn hours_ago(hours: i64) -> chrono::DateTime<Utc> {
	Utc::now() - chrono::Duration::hours(hours)
}

fn state(
	check: &str,
	calls: i64,
	attempt: &str,
	reasons: &[&str],
) -> (String, i64, String, Vec<String>) {
	let reasons = reasons.iter().map(|&reason| reason.to_owned()).collect();
	(check.to_owned(), calls, attempt.to_owned(), reasons)
}

#[tokio::test]
async fn a_question_keeps_what_each_call_was_answered() {
	let asked = asked().await;
	// Nobody has been called yet.
	assert_eq!(asked.told().await, (0, None, None, None));
	assert_eq!(asked.shown().await, ("pending".into(), None));
	asked.call(1, Ok((500, "secret prose"))).await.unwrap_err();
	assert_eq!(asked.told().await, (1, Some(500), None, None));
	assert_eq!(asked.shown().await, ("pending".into(), None));
	asked.call(2, ACCEPTED).await.unwrap();
	assert_eq!(
		asked.told().await,
		(2, Some(200), None, Some("accepted".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("verified", 2, "verified", &["partner_verified"])
	);
	let row = asked.question().await;
	assert_eq!(
		(row.status.as_str(), row.attempts, row.last_status_code),
		("delivered", 2, Some(200))
	);
	assert_eq!((row.failure, row.answer), (None, Some("accepted".into())));
}

#[tokio::test]
async fn a_question_says_no_when_the_app_said_no() {
	let asked = asked().await;
	let said = Ok((200, r#"{"verdict":"rejected","reason":"too_slow"}"#));
	asked.call(1, said).await.unwrap();
	assert_eq!(
		asked.shown().await,
		("delivered".into(), Some("rejected".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("rejected", 1, "rejected", &["partner_rejected"])
	);
}

#[tokio::test]
async fn a_question_says_why_an_answer_did_not_count() {
	let asked = asked().await;
	for (call, (said, code, why)) in (1..).zip([
		(
			Ok((200, r#"{"verdict":"accepted","extra":1}"#)),
			Some(200),
			Some("invalid_answer"),
		),
		(Ok((204, "")), Some(204), None),
		(Err("timeout"), None, Some("timeout")),
		(Err("response_too_large"), None, Some("too_large")),
		(Err("private_ip_forbidden"), None, Some("host_not_public")),
		(Err("delivery_failed"), None, Some("other")),
		// Only HTTP 200 carries a verdict.
		(Ok((201, r#"{"verdict":"accepted"}"#)), Some(201), None),
	]) {
		asked.call(call, said).await.unwrap_err();
		assert_eq!(
			asked.told().await,
			(call, code, why.map(str::to_owned), None),
			"{said:?}"
		);
		assert_eq!(
			asked.decided().await,
			state("pending", 0, "collecting_evidence", &[])
		);
		let row = asked.question().await;
		assert_eq!(
			(row.status.as_str(), row.attempts, row.failure.as_deref()),
			("pending", call, why)
		);
	}
}

/// An App that checks its calls with the document must not refuse one because
/// of somebody's name.
#[tokio::test]
async fn what_a_person_types_reaches_the_app_in_any_script() {
	let asked = asked().await;
	for (call, typed) in (1..).zip(["José 7", "заказ 12", "注文 #٣"]) {
		assert!(verily_api::valid_pull_reference(typed), "{typed}");
		let post = async |_: &str, (): &(), _: uuid::Uuid, body: &[u8]| {
			openapi::check_call("attempt.verify", body);
			let body: serde_json::Value = serde_json::from_slice(body).unwrap();
			assert_eq!(body["reference"], typed);
			Err("timeout")
		};
		verily_backend::jobs::ask_app(
			&asked.world.db.system("ask the App"),
			&asked.world.backend,
			asked.check,
			Some(typed),
			call,
			|_| Ok(()),
			&post,
		)
		.await
		.unwrap_err();
	}
}

#[tokio::test]
async fn a_question_that_verily_cannot_sign_says_so() {
	let asked = asked().await;
	let post = async |_: &str, (): &(), _: uuid::Uuid, _: &[u8]| -> Result<_, &str> {
		panic!("nothing is sent unsigned")
	};
	// The page doesn't promise another try after the last one.
	for (call, status) in [(1, "pending"), (11, "pending"), (12, "failed")] {
		verily_backend::jobs::ask_app(
			&asked.world.db.system("ask the App"),
			&asked.world.backend,
			asked.check,
			None,
			call,
			|_| Err("webhook_key_mismatch"),
			&post,
		)
		.await
		.unwrap_err();
		assert_eq!(
			asked.told().await,
			(call, None, Some("unavailable".into()), None)
		);
		assert_eq!(asked.shown().await, (status.into(), None), "{call}");
	}
}

#[tokio::test]
async fn a_question_that_ran_out_of_calls_keeps_the_last_reason() {
	let asked = asked().await;
	for call in 1..12 {
		asked.call(call, Err("timeout")).await.unwrap_err();
	}
	asked.call(12, Err("connection_failed")).await.unwrap();
	assert_eq!(
		asked.told().await,
		(12, None, Some("connection_failed".into()), None)
	);
	assert_eq!(
		asked.decided().await,
		state("failed", 12, "collecting_evidence", &[])
	);
	assert_eq!(asked.shown().await, ("failed".into(), None));
}

#[tokio::test]
async fn a_pending_question_says_when_the_app_confirmed_it_later() {
	let asked = asked().await;
	asked.call(1, PENDING).await.unwrap();
	assert_eq!(
		asked.shown().await,
		("delivered".into(), Some("pending".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("pending", 1, "collecting_evidence", &[])
	);
	asked.confirm().await;
	assert_eq!(
		asked.told().await,
		(1, Some(200), None, Some("pending".into()))
	);
	assert_eq!(
		asked.shown().await,
		("delivered".into(), Some("confirmed".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("verified", 1, "verified", &["partner_verified"])
	);
}

#[tokio::test]
async fn a_pending_question_says_when_a_day_passed_without_an_answer() {
	let asked = asked().await;
	asked.call(1, PENDING).await.unwrap();
	asked.a_day_later().await;
	assert_eq!(
		asked.told().await,
		(1, Some(200), None, Some("pending".into()))
	);
	assert_eq!(
		asked.shown().await,
		("delivered".into(), Some("expired".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("rejected", 1, "rejected", &["app_verification_expired"])
	);
}

#[tokio::test]
async fn a_pending_question_says_when_its_attempt_ended_first() {
	let asked = asked().await;
	asked.call(1, PENDING).await.unwrap();
	asked.unlink().await;
	asked.a_day_later().await;
	assert_eq!(
		asked.told().await,
		(1, Some(200), None, Some("pending".into()))
	);
	assert_eq!(
		asked.shown().await,
		("delivered".into(), Some("closed".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("failed", 1, "collecting_evidence", &[])
	);
}

#[tokio::test]
async fn an_answer_that_came_after_the_link_was_removed_does_not_count() {
	let asked = asked().await;
	let post = async |_: &str, (): &(), _: uuid::Uuid, _: &[u8]| {
		asked.unlink().await;
		Ok((200, br#"{"verdict":"accepted"}"#.to_vec()))
	};
	verily_backend::jobs::ask_app(
		&asked.world.db.system("ask the App"),
		&asked.world.backend,
		asked.check,
		None,
		1,
		|_| Ok(()),
		&post,
	)
	.await
	.unwrap();
	assert_eq!(
		asked.told().await,
		(1, Some(200), Some("withheld".into()), None)
	);
	assert_eq!(asked.shown().await, ("failed".into(), None));
	assert_eq!(
		asked.decided().await,
		state("failed", 1, "collecting_evidence", &[])
	);
}

/// Verily gives a question up by itself while a call is on its way, and the page
/// still says what came of the last call.
#[tokio::test]
async fn a_question_given_up_during_a_call_says_what_came_of_that_call() {
	let withheld = || Some("withheld".to_owned());
	for (said, code, failure) in [
		(ACCEPTED, Some(200), withheld()),
		(PENDING, Some(200), withheld()),
		(Ok((503, "")), Some(503), None),
		(Err("timeout"), None, Some("timeout".to_owned())),
	] {
		for calls in [1, 2] {
			let asked = asked().await;
			if calls == 2 {
				asked.call(1, Ok((500, ""))).await.unwrap_err();
			}
			let sweep = async || {
				asked.unlink().await;
				let (db, backend) = (&asked.world.db, &asked.world.backend);
				let swept = verily_backend::jobs::run_pull_check_sweep(db, backend).await;
				assert_eq!(swept.unwrap(), 1);
			};
			let post = async |_: &str, (): &(), _: uuid::Uuid, _: &[u8]| {
				sweep().await;
				said.map(|(code, body)| (code, body.as_bytes().to_vec()))
			};
			let _ = verily_backend::jobs::ask_app(
				&asked.world.db.system("ask the App"),
				&asked.world.backend,
				asked.check,
				None,
				calls,
				|_| Ok(()),
				&post,
			)
			.await;
			let told = (calls, code, failure.clone(), None);
			assert_eq!(asked.told().await, told, "{said:?}");
			assert_eq!(asked.shown().await, ("failed".into(), None), "{said:?}");
			assert_eq!(
				asked.decided().await,
				state("failed", 0, "collecting_evidence", &[]),
				"{said:?}"
			);
		}
	}
}

/// Another server makes the second call when the one with the first stops
/// answering for a while. The first call can still end after the second.
#[tokio::test]
async fn a_call_that_ends_after_the_next_one_changes_nothing() {
	const FAILED: Said = Ok((500, ""));
	const REJECTED: Said = Ok((200, r#"{"verdict":"rejected"}"#));
	let timeout = || Some("timeout".to_owned());
	let answer = |said: &str| Some(said.to_owned());
	for (late, next, told, shown) in [
		(
			FAILED,
			Err("timeout"),
			(2, None, timeout(), None),
			"pending",
		),
		(
			Err("timeout"),
			FAILED,
			(2, Some(500), None, None),
			"pending",
		),
		(
			FAILED,
			PENDING,
			(2, Some(200), None, answer("pending")),
			"delivered",
		),
		(
			REJECTED,
			ACCEPTED,
			(2, Some(200), None, answer("accepted")),
			"delivered",
		),
		// What the App decided counts whenever it comes, and two calls were made.
		(
			ACCEPTED,
			FAILED,
			(2, Some(200), None, answer("accepted")),
			"delivered",
		),
	] {
		let asked = asked().await;
		let post = async |_: &str, (): &(), _: uuid::Uuid, _: &[u8]| {
			let ended = asked.call(2, next).await;
			assert_eq!(ended.is_ok(), [PENDING, ACCEPTED].contains(&next));
			late.map(|(code, body)| (code, body.as_bytes().to_vec()))
		};
		let _ = verily_backend::jobs::ask_app(
			&asked.world.db.system("ask the App"),
			&asked.world.backend,
			asked.check,
			None,
			1,
			|_| Ok(()),
			&post,
		)
		.await;
		assert_eq!(asked.told().await, told, "{late:?} after {next:?}");
		let status = asked.shown().await.0;
		assert_eq!(status, shown, "{late:?} after {next:?}");
	}
}

/// The sweep reads the checks it gives up before it closes them one by one. A
/// call about a later one can end in between.
#[tokio::test]
async fn a_question_given_up_just_after_its_first_call_says_what_came_of_that() {
	let asked = asked().await;
	let second = asked.world.person("second@example.test").await;
	let sys = asked.world.db.system("read the action");
	let action = ActionRow::query().one(&sys).await.unwrap().id.to_string();
	let opened = begin(&asked.world, &second, &action).await;
	link(&asked.world, &second, &asked.app, "second").await;
	let world = &asked.world;
	world.call(&second.identity, ask(&opened)).await.unwrap();
	for person in [&asked.walker, &second] {
		let app_id = asked.app.app.id.clone();
		let revoke = RevokeAppLink { app_id };
		world.call(&person.identity, revoke).await.unwrap();
	}
	// The other question's first call ends as soon as one is closed.
	world
		.db
		.run_script(
			"CREATE TRIGGER end_a_call AFTER UPDATE OF status ON verily_app_pull_checks
			 BEGIN UPDATE verily_app_pull_checks SET calls = 1, last_status_code = 500
			 WHERE status = 'pending'; END;",
		)
		.await
		.unwrap();
	let swept = verily_backend::jobs::run_pull_check_sweep(&world.db, &world.backend).await;
	assert_eq!(swept.unwrap(), 2);
	let checks = VerilyAppPullCheckRow::query()
		.order_by(|check| check.calls.asc())
		.all(&sys)
		.await
		.unwrap();
	let told = checks.into_iter().map(|check| {
		assert_eq!(check.status, "failed");
		(check.calls, check.last_status_code, check.failure)
	});
	assert_eq!(
		told.collect::<Vec<_>>(),
		[(0, None, Some("withheld".to_owned())), (1, Some(500), None)]
	);
}

/// Verily waits a day, and the App took a little longer.
#[tokio::test]
async fn an_answer_that_came_after_its_24_hours_does_not_count() {
	let asked = asked().await;
	let end = Utc::now() + chrono::Duration::seconds(4);
	asked.asked_at(end - chrono::Duration::hours(24)).await;
	let post = async |_: &str, (): &(), _: uuid::Uuid, _: &[u8]| {
		while Utc::now() <= end {
			tokio::time::sleep(std::time::Duration::from_millis(50)).await;
		}
		Ok((200, br#"{"verdict":"accepted"}"#.to_vec()))
	};
	verily_backend::jobs::ask_app(
		&asked.world.db.system("ask the App"),
		&asked.world.backend,
		asked.check,
		None,
		1,
		|_| Ok(()),
		&post,
	)
	.await
	.unwrap();
	assert_eq!(
		asked.told().await,
		(1, Some(200), Some("withheld".into()), None)
	);
	assert_eq!(asked.shown().await, ("failed".into(), None));
	assert_eq!(
		asked.decided().await,
		state("rejected", 1, "rejected", &["app_verification_expired"])
	);
}

/// Somebody who asks at five to twelve doesn't lose the day because their App
/// takes three hours.
#[tokio::test]
async fn what_an_app_was_asked_in_time_counts_whenever_it_answers() {
	const REJECTED: Said = Ok((200, r#"{"verdict":"rejected"}"#));
	for since in OVER {
		for (said, attempt, reason) in [
			(ACCEPTED, AttemptStatus::Verified, "partner_verified"),
			(REJECTED, AttemptStatus::Rejected, "partner_rejected"),
			(PENDING, AttemptStatus::Verified, "partner_verified"),
		] {
			let case = format!("{since:?}, {said:?}");
			let asked = asked().await;
			let then = hours_ago(5);
			asked.asked_before(then, since).await;
			let again = asked.world.call(&asked.walker.identity, ask(&asked.opened));
			assert_not_found(again.await);

			// The calls go on.
			assert_eq!(asked.sweep().await, 0, "{case}");
			asked.call(1, Ok((500, ""))).await.unwrap_err();
			assert_eq!(asked.page().await.unwrap(), Some(AppProofPhase::Checking));
			asked.call(2, said).await.unwrap();
			if said == PENDING {
				assert_eq!(asked.sweep().await, 0, "{case}");
				assert_eq!(asked.page().await.unwrap(), Some(AppProofPhase::Checking));
				for status in ["accepted", "duplicate"] {
					let answer = asked.confirmed("evt:late", then).await;
					let answer = read(answer, StatusCode::ACCEPTED).await;
					assert_eq!(answer["status"], status, "{case}");
					assert_eq!(answer["attemptStatus"], "verified", "{case}");
				}
			}
			let status = match attempt {
				AttemptStatus::Verified => "verified",
				_ => "rejected",
			};
			let decided = state(status, 2, status, &[reason]);
			assert_eq!(asked.decided().await, decided, "{case}");
			let page = asked.page().await.unwrap();
			assert_eq!(page, Some(AppProofPhase::Outcome(attempt)), "{case}");
		}
	}
}

/// Me can't say "Not finished" about what an App is still asked.
#[tokio::test]
async fn me_names_the_app_that_can_still_answer() {
	let hiker = || Some("hiker".to_owned());
	let again = asked().await;
	// Noon there, so that the day doesn't end meanwhile.
	let noon = zone_at(Utc::now(), 12);
	let today = local_date(&noon, Utc::now()).to_string();
	again
		.change_action(|action| {
			action.recurrence = "daily".into();
			action.time_zone = noon;
		})
		.await;
	Attempt::update()
		.filter(|attempt| attempt.participant_id.eq(again.walker.account()))
		.set(|attempt| attempt.period_key, today)
		.run(&again.world.db.system("make it today's attempt in a test"))
		.await
		.unwrap();
	assert_eq!(again.waits().await, (hiker(), true));
	assert_eq!(again.page_waits().await, (hiker(), true));
	// The App can't be reached, so they have to ask once more.
	again.call(12, Ok((500, ""))).await.unwrap();
	assert_eq!(again.waits().await, (None, true));
	assert_eq!(again.page_waits().await, (None, false));

	// Only a few minutes may pass before the sweep ends such a question.
	let tick = chrono::Duration::minutes(1);
	for (left, app) in [(tick, hiker()), (-tick, None)] {
		let asked = asked().await;
		asked.asked_at(hours_ago(24) + left).await;
		assert_eq!(asked.waits().await.0, app, "{left}");
	}

	for since in OVER.into_iter().chain([Since::Full]) {
		for said in [ACCEPTED, PENDING] {
			let asked = asked().await;
			let then = hours_ago(5);
			asked.asked_before(then, since).await;
			assert_eq!(asked.waits().await, (hiker(), false), "{since:?}");
			asked.call(1, said).await.unwrap();
			if said == PENDING {
				assert_eq!(asked.waits().await, (hiker(), false), "{since:?}");
				let answer = asked.confirmed("evt:late", then).await;
				read(answer, StatusCode::ACCEPTED).await;
			}
			assert_eq!(asked.waits().await, (None, false), "{since:?}");
		}
	}
}

/// Whoever can't answer any more is nobody to wait for. That says nothing about
/// another App, and doesn't take the list away.
#[tokio::test]
async fn me_waits_for_no_app_that_cannot_answer() {
	for stop in ["unlinked", "App turned off", "held", "creator locked out"] {
		let asked = asked().await;
		let world = &asked.world;
		let other = world.person("rower@example.test").await;
		let app = register(world, &other, "rower").await;
		let action = pull_action(world, &other, &app).await;
		let opened = begin(world, &asked.walker, &action).await;
		link(world, &asked.walker, &app, "member").await;
		let walker = &asked.walker.identity;
		world.call(walker, ask(&opened)).await.unwrap();
		match stop {
			"unlinked" => asked.unlink().await,
			"held" => hold(world, &asked.owner, "attempt", &asked.opened.attempt_id).await,
			"creator locked out" => {
				let sys = world.db.system("disable an account in a test");
				sys.execute(Statement::new(
					"UPDATE auth_accounts SET disabled_at = $1 WHERE id = $2",
					vec![
						leptoskit_db::Value::Timestamp(Utc::now()),
						leptoskit_db::Value::Uuid(asked.owner.account().uuid()),
					],
				))
				.await
				.unwrap();
			}
			_ => {
				let off = UpdateApp {
					app_id: asked.app.app.id.clone(),
					name: "hiker".into(),
					webhook_url: None,
					active: false,
				};
				world.call(&asked.owner.identity, off).await.unwrap();
			}
		}
		assert_eq!(asked.waits().await.0, None, "{stop}");
		let mine = world.call(walker, ListMyAttempts {}).await.unwrap();
		assert_eq!(mine.len(), 2, "{stop}");
		let other = mine.into_iter().find(|row| row.id == opened.attempt_id);
		assert!(other.unwrap().waiting_for.is_some(), "{stop}");
	}
}

/// Others took the last place while the App thought about it.
#[tokio::test]
async fn whoever_an_app_confirms_after_the_action_was_full_hears_that() {
	for said in [ACCEPTED, PENDING] {
		let asked = asked().await;
		let then = hours_ago(5);
		asked.asked_before(then, Since::Full).await;
		assert_eq!(asked.sweep().await, 0);
		assert_eq!(asked.page().await.unwrap(), Some(AppProofPhase::Checking));
		asked.call(1, said).await.unwrap();
		if said == PENDING {
			let answer = asked.confirmed("evt:late", then).await;
			let answer = read(answer, StatusCode::ACCEPTED).await;
			assert_eq!(answer["attemptStatus"], "capacityReached");
		}
		assert_eq!(
			asked.decided().await,
			state("verified", 1, "capacity_reached", &["partner_verified"]),
			"{said:?}"
		);
		let full = AppProofPhase::Outcome(AttemptStatus::CapacityReached);
		assert_eq!(asked.page().await.unwrap(), Some(full));
		asked
			.change_action(|action| assert_eq!(action.verified_completions, 1))
			.await;
	}
}

#[tokio::test]
async fn an_app_has_24_hours_from_when_it_was_asked() {
	let day = chrono::Duration::hours(24);
	let late = Some("app_verification_expired");
	for since in [Since::DayOver(3), Since::Closed, Since::Paused] {
		for (ago, refused) in [(day - chrono::Duration::minutes(1), None), (day, late)] {
			let case = format!("{since:?}, {ago}");
			let answered = asked().await;
			answered.asked_before(Utc::now() - ago, since).await;
			answered.call(1, ACCEPTED).await.unwrap();
			let decided = answered.decided().await.3;
			assert_eq!(decided, [refused.unwrap_or("partner_verified")], "{case}");

			let confirmed = asked().await;
			confirmed.call(1, PENDING).await.unwrap();
			let then = Utc::now() - ago;
			confirmed.asked_before(then, since).await;
			// It can have happened more than 24 hours ago.
			let happened = then - chrono::Duration::minutes(30);
			let answer = confirmed.confirmed("evt:late", happened).await;
			if refused.is_none() {
				read(answer, StatusCode::ACCEPTED).await;
				continue;
			}
			let answer = read(answer, StatusCode::CONFLICT).await;
			assert_eq!(answer["error"], "no_open_pull_check", "{case}");
			assert_eq!(confirmed.row().await.status, "pending", "{case}");
		}
	}
}

/// A check that nobody answered ends as it always does, so the person hears of it.
#[tokio::test]
async fn a_check_without_an_answer_expires_also_after_the_end() {
	// Nobody asked 25 hours ago on a day that only just ended.
	for since in OVER.into_iter().skip(1).chain([Since::Full]) {
		for (said, calls) in [(None, 0), (Some(Ok((500, ""))), 0), (Some(PENDING), 1)] {
			let case = format!("{since:?}, {said:?}");
			let asked = asked().await;
			if let Some(said) = said {
				assert_eq!(asked.call(1, said).await.is_ok(), said == PENDING);
			}
			asked.asked_before(hours_ago(25), since).await;
			assert_eq!(asked.sweep().await, 1, "{case}");
			let expired = state("rejected", calls, "rejected", &["app_verification_expired"]);
			assert_eq!(asked.decided().await, expired, "{case}");
			let page = asked.page().await.unwrap();
			assert_eq!(page, Some(AppProofPhase::Expired), "{case}");
			assert!(asked.is_emailed().await, "{case}");
		}
	}
}

/// Nobody can ask it again by then, so this is the result.
#[tokio::test]
async fn a_check_whose_calls_all_failed_after_the_end_expires_at_once() {
	for since in OVER.into_iter().chain([Since::Full]) {
		let asked = asked().await;
		asked.asked_before(hours_ago(5), since).await;
		asked.call(12, Ok((500, ""))).await.unwrap();
		if matches!(since, Since::Paused) {
			// It can open again, and then they can ask again.
			let failed = state("failed", 12, "collecting_evidence", &[]);
			assert_eq!(asked.decided().await, failed);
			assert!(asked.is_emailed().await);
			continue;
		}
		let expired = state("rejected", 12, "rejected", &["app_verification_expired"]);
		assert_eq!(asked.decided().await, expired, "{since:?}");
		let page = asked.page().await.unwrap();
		assert_eq!(page, Some(AppProofPhase::Expired), "{since:?}");
		assert!(asked.is_emailed().await, "{since:?}");
	}
}

/// The App has longer to answer, but the day and the action still have their ends.
#[tokio::test]
async fn an_answer_about_an_attempt_says_when_it_happened_in_that_attempts_time() {
	const WINDOW: &str = "occurred_outside_window";
	const PERIOD: &str = "occurred_outside_period";
	const RANGE: &str = "occurred_at_out_of_range";
	type Change = fn(&mut ActionRow, chrono::DateTime<Utc>);

	let tick = chrono::Duration::milliseconds(1);
	let then = hours_ago(5) - chrono::Duration::minutes(10);
	// The limit of one thing, and what is refused just outside it.
	let action: [(&str, Change, chrono::Duration); 3] = [
		("published", |row, at| row.published_at = Some(at), -tick),
		("opened", |row, at| row.opens_at = Some(at), -tick),
		("closed", |row, at| row.closes_at = Some(at), tick),
	];
	for (limit, change, outside) in action {
		for since in [Since::DayOver(3), Since::Paused, Since::Full] {
			let asked = asked().await;
			asked.call(1, PENDING).await.unwrap();
			asked.asked_before(hours_ago(5), since).await;
			asked.change_action(|row| change(row, then)).await;
			// Nobody does it in the moment that it closes.
			let at = if limit == "closed" { then } else { then - tick };
			let answer = asked.confirmed("evt:outside", at).await;
			let answer = read(answer, StatusCode::UNPROCESSABLE_ENTITY).await;
			assert_eq!(answer["error"], WINDOW, "{limit}, {since:?}");
			let answer = asked.confirmed("evt:inside", at - outside).await;
			read(answer, StatusCode::ACCEPTED).await;
		}
	}
	for limit in ["linked", "started"] {
		let asked = asked().await;
		asked.call(1, PENDING).await.unwrap();
		asked.asked_before(hours_ago(5), Since::DayOver(3)).await;
		let sys = asked.world.db.system("move one limit in a test");
		if limit == "linked" {
			let link = VerilyAppLinkRow::update();
			link.filter(|l| l.account_id.eq(asked.walker.account()))
				.set(|l| l.created_at, then)
				.run(&sys)
				.await
				.unwrap();
		} else {
			let attempt = Attempt::update();
			attempt
				.filter(|a| a.participant_id.eq(asked.walker.account()))
				.set(|a| a.started_at, then)
				.run(&sys)
				.await
				.unwrap();
		}
		let answer = asked.confirmed("evt:outside", then - tick).await;
		let answer = read(answer, StatusCode::UNPROCESSABLE_ENTITY).await;
		assert_eq!(answer["error"], WINDOW, "{limit}");
		let answer = asked.confirmed("evt:inside", then).await;
		read(answer, StatusCode::ACCEPTED).await;
	}

	let asked = asked().await;
	asked.call(1, PENDING).await.unwrap();
	asked.asked_before(hours_ago(5), Since::DayOver(3)).await;
	let mut zone = chrono_tz::UTC;
	asked
		.change_action(|action| zone = action.time_zone.parse().unwrap())
		.await;
	let today = Utc::now().with_timezone(&zone).date_naive();
	let midnight = today.and_hms_opt(0, 0, 0).unwrap();
	let midnight = midnight.and_local_timezone(zone).unwrap().to_utc();
	let day = chrono::Duration::days(1);
	for (id, at, error) in [
		("evt:today", midnight, PERIOD),
		("evt:now", Utc::now(), PERIOD),
		("evt:before", midnight - day - tick, PERIOD),
		(
			"evt:ahead",
			Utc::now() + chrono::Duration::minutes(6),
			RANGE,
		),
	] {
		let answer = asked.confirmed(id, at).await;
		let answer = read(answer, StatusCode::UNPROCESSABLE_ENTITY).await;
		assert_eq!(answer["error"], error, "{id}");
	}
	assert_eq!(asked.row().await.status, "pending");
	let answer = asked.confirmed("evt:last", midnight - tick).await;
	read(answer, StatusCode::ACCEPTED).await;
}

/// Without a check that waits, an attempt is over when its day or its action is.
#[tokio::test]
async fn nothing_new_is_taken_or_shown_after_the_end_without_an_open_check() {
	for since in OVER.into_iter().chain([Since::Full]) {
		for (check, in_time) in [
			("none", AppProofPhase::Ready),
			("failed", AppProofPhase::Retry),
			("without a link", AppProofPhase::LinkFirst),
		] {
			let case = format!("{since:?}, {check}");
			let asked = asked().await;
			asked.call(1, PENDING).await.unwrap();
			let sys = asked.world.db.system("lose a check in a test");
			let row = VerilyAppPullCheckRow::query().filter(|c| c.id.eq(asked.check));
			match check {
				"none" => drop(row.delete(&sys).await.unwrap()),
				"failed" => {
					let mut row = row.one(&sys).await.unwrap();
					row.status = "failed".into();
					row.save(&sys).await.unwrap();
				}
				_ => asked.unlink().await,
			}
			assert_eq!(asked.page().await.unwrap(), Some(in_time), "{case}");

			let then = hours_ago(5);
			asked.asked_before(then, since).await;
			assert_not_found(asked.page().await);
			let (world, walker) = (&asked.world, &asked.walker.identity);
			assert_not_found(world.call(walker, ask(&asked.opened)).await);
			let code = AppLinkCode {
				attempt_id: asked.opened.attempt_id.clone(),
				requirement_id: asked.opened.requirement_id.clone(),
			};
			assert_not_found(world.call(walker, code).await);
			let (status, error) = match check {
				"without a link" => (StatusCode::NOT_FOUND, "unknown_subject"),
				_ => (StatusCode::CONFLICT, "no_open_pull_check"),
			};
			let answer = read(asked.confirmed("evt:late", then).await, status).await;
			assert_eq!(answer["error"], error, "{case}");
			let sys = world.db.system("look for proof");
			assert!(!Evidence::query().exists(&sys).await.unwrap(), "{case}");

			// That it's over is all there is to say, also while nobody can use
			// the App because its owner is locked out.
			let sys = world.db.system("lock somebody out in a test");
			let until = Utc::now() + chrono::Duration::minutes(15);
			sys.execute(Statement::new(
				"UPDATE auth_accounts SET locked_until = $1 WHERE id = $2",
				vec![
					leptoskit_db::Value::Timestamp(until),
					leptoskit_db::Value::Uuid(asked.owner.account().uuid()),
				],
			))
			.await
			.unwrap();
			assert_not_found(asked.page().await);
		}
	}
}

/// Only the end is forgiven. What else stops an answer still does.
#[tokio::test]
async fn an_answer_after_the_end_still_needs_the_link_the_app_and_no_hold() {
	for stop in ["unlinked", "App turned off", "held"] {
		for said in [ACCEPTED, PENDING] {
			let asked = asked().await;
			if said == PENDING {
				asked.call(1, said).await.unwrap();
			}
			let then = hours_ago(5);
			asked.asked_before(then, Since::DayOver(3)).await;
			let (world, app_id) = (&asked.world, asked.app.app.id.clone());
			match stop {
				"unlinked" => asked.unlink().await,
				"held" => hold(world, &asked.owner, "attempt", &asked.opened.attempt_id).await,
				_ => {
					let off = UpdateApp {
						app_id,
						name: "hiker".into(),
						webhook_url: None,
						active: false,
					};
					world.call(&asked.owner.identity, off).await.unwrap();
				}
			}
			if said == PENDING {
				let answer = asked.confirmed("evt:late", then).await;
				assert!(answer.status().is_client_error(), "{stop}");
			} else {
				asked.call(1, said).await.unwrap();
				assert_eq!(asked.row().await.status, "failed", "{stop}");
			}
			let sys = world.db.system("look for proof");
			assert!(!Evidence::query().exists(&sys).await.unwrap(), "{stop}");
		}
	}
}

#[tokio::test]
async fn a_question_says_yes_only_once_that_is_decided() {
	let asked = asked().await;
	asked.call(1, Ok((500, ""))).await.unwrap_err();
	let sys = asked.world.db.system("break the decisions table in a test");
	let rename = async |from: &str, to: &str| {
		let rename = format!("ALTER TABLE {from} RENAME TO {to}");
		sys.execute(Statement::new(rename, Vec::new()))
			.await
			.unwrap();
	};
	rename("evidence_decisions", "broken_decisions").await;
	asked.call(2, ACCEPTED).await.unwrap_err();
	assert_eq!(asked.told().await, (1, Some(500), None, None));
	assert_eq!(asked.shown().await, ("pending".into(), None));
	rename("broken_decisions", "evidence_decisions").await;
	assert_eq!(
		asked.decided().await,
		state("pending", 0, "collecting_evidence", &[])
	);
	asked.call(3, ACCEPTED).await.unwrap();
	assert_eq!(
		asked.told().await,
		(3, Some(200), None, Some("accepted".into()))
	);
	assert_eq!(
		asked.decided().await,
		state("verified", 3, "verified", &["partner_verified"])
	);
}

/// The App's page says of each question what became of it, also when Verily never
/// got to ask it.
#[tokio::test]
async fn a_question_that_ended_before_its_first_call_is_withheld() {
	let asked = asked().await;
	asked.a_day_later().await;
	assert_eq!(asked.told().await, (0, None, Some("withheld".into()), None));
	assert_eq!(asked.shown().await, ("failed".into(), None));
	assert_eq!(
		asked.decided().await,
		state("rejected", 0, "rejected", &["app_verification_expired"])
	);
}

/// Somebody who links again asks again, and the first question can't be asked
/// for the old link any more.
#[tokio::test]
async fn a_question_that_a_new_link_replaced_says_what_became_of_it() {
	let withheld = || Some("withheld".to_owned());
	for (said, told) in [
		(None, (0, None, withheld(), None)),
		(Some(Ok((500, ""))), (1, Some(500), None, None)),
		(Some(PENDING), (1, Some(200), None, Some("pending".into()))),
	] {
		let asked = asked().await;
		if let Some(said) = said {
			let answered = asked.call(1, said).await.is_ok();
			assert_eq!(answered, said == PENDING);
		}
		asked.unlink().await;
		link(&asked.world, &asked.walker, &asked.app, "member").await;
		let again = ask(&asked.opened);
		asked
			.world
			.call(&asked.walker.identity, again)
			.await
			.unwrap();
		assert_eq!(asked.row().await.status, "failed");
		assert_eq!(asked.told().await, told, "{said:?}");
		// The list has both.
		let listed = asked.listed().await;
		let row = listed.iter().find(|row| row.id == asked.check.to_string());
		assert_eq!(row.unwrap().failure, told.2, "{said:?}");
		assert_eq!(listed.len(), 2, "{said:?}");
	}
}

#[tokio::test]
async fn a_question_given_up_between_calls_keeps_what_went_wrong() {
	let asked = asked().await;
	asked.call(1, Ok((500, ""))).await.unwrap_err();
	asked.unlink().await;
	asked.call(2, ACCEPTED).await.unwrap();
	assert_eq!(asked.told().await, (1, Some(500), None, None));
	assert_eq!(
		asked.decided().await,
		state("failed", 0, "collecting_evidence", &[])
	);
}

/// While a deploy switches over, the server from before can make a later call.
/// It keeps the status and its number of the call, and nothing else.
#[tokio::test]
async fn a_question_that_an_older_server_went_on_with_forgets_the_call_before() {
	let failed = ("failed", None, 1, Some(500));
	for (status, attempts, shown) in [
		(
			"verified",
			2,
			Some(("delivered", Some("accepted"), 2, None)),
		),
		("pending", 2, Some(("delivered", Some("pending"), 2, None))),
		// The App said no then, or it said nothing until the day was over.
		("rejected", 2, None),
		// It gave up, and nobody knows what its own calls got.
		("failed", 2, None),
		// It made no other call, so this is still what's known.
		("failed", 0, Some(failed)),
		("rejected", 0, Some(failed)),
		("pending", 0, Some(("pending", None, 1, Some(500)))),
	] {
		let asked = asked().await;
		asked.call(1, Ok((500, ""))).await.unwrap_err();
		let sys = asked.world.db.system("settle it as an older server does");
		VerilyAppPullCheckRow::update()
			.filter(|c| c.id.eq(asked.check))
			.set(|c| c.status, status)
			.set(|c| c.attempts, attempts)
			.run(&sys)
			.await
			.unwrap();
		let listed = asked.listed().await;
		let listed = listed.iter().map(|row| {
			let answer = row.answer.as_deref();
			let status = row.status.as_str();
			(status, answer, row.attempts, row.last_status_code)
		});
		let shown = Vec::from_iter(shown);
		assert_eq!(listed.collect::<Vec<_>>(), shown, "{status} {attempts}");
	}
}

#[tokio::test]
async fn an_app_sees_its_newest_events_and_questions_together() {
	let asked = asked().await;
	asked.call(1, PENDING).await.unwrap();
	let sys = asked.world.db.system("fill an App's calls");
	let first = asked.row().await;
	let app_id = first.app_id;
	let start = first.created_at;
	let at = |minute: i64| start + chrono::Duration::minutes(minute);
	let question = async |minute: i64, status: &str, attempts: i64, calls: i64| {
		let row = NewVerilyAppPullCheckRow {
			app_id,
			attempt_id: first.attempt_id,
			requirement_id: first.requirement_id.clone(),
			status: status.into(),
			attempts,
			calls,
			last_status_code: None,
			failure: None,
			answer: None,
		}
		.insert(&sys)
		.await
		.unwrap();
		VerilyAppPullCheckRow::update()
			.filter(|c| c.id.eq(row.id))
			.set(|c| c.created_at, at(minute))
			.run(&sys)
			.await
			.unwrap();
		row.id.to_string()
	};
	let event = async |minute: i64| {
		let row = NewVerilyAppWebhookDeliveryRow {
			app_id,
			event_type: "attempt.verified".into(),
			dedupe_key: None,
			payload_json: "{}".into(),
			status: "pending".into(),
			attempts: 0,
			last_status_code: None,
			failure: None,
		}
		.insert(&sys)
		.await
		.unwrap();
		VerilyAppWebhookDeliveryRow::update()
			.filter(|d| d.id.eq(row.id))
			.set(|d| d.created_at, at(minute))
			.run(&sys)
			.await
			.unwrap();
		row.id.to_string()
	};
	let mut newest = Vec::new();
	for minute in 1..=60 {
		let id = if minute % 3 == 0 {
			question(minute, "failed", 1, 1).await
		} else {
			event(minute).await
		};
		newest.insert(0, id);
	}
	// Finished before calls were kept, so nothing is known about them.
	for (minute, status) in [(70, "verified"), (71, "rejected"), (72, "failed")] {
		question(minute, status, 1, 0).await;
	}
	let listed = asked.listed().await;
	let ids: Vec<_> = listed.iter().map(|row| row.id.clone()).collect();
	assert_eq!(ids, newest[..50]);
	// One still waiting from then is one that the App called `pending`.
	let waiting = question(80, "pending", 1, 0).await;
	let row = asked.listed().await.remove(0);
	assert_eq!(row.id, waiting);
	assert_eq!(
		(row.status.as_str(), row.answer),
		("delivered", Some("pending".into()))
	);
	let sent = serde_json::to_string(&asked.listed().await).unwrap();
	for secret in [
		&asked.opened.attempt_id,
		&asked.subject,
		"order-123",
		"member",
	] {
		assert!(!sent.contains(secret), "{secret}");
	}
	let other = asked.world.person("other@example.test").await;
	let list = ListAppDeliveries {
		app_id: asked.app.app.id.clone(),
	};
	assert_not_found(asked.world.call(&other.identity, list).await);
}

fn event(subject: &str) -> Value {
	json!({
		"eventId": "evt:walk-1",
		"action": "walk",
		"subject": subject,
		"occurredAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
	})
}

async fn deliver(world: &World, app: &VerilyAppCreated, body: &Value) -> Response {
	deliver_raw(
		world,
		app,
		body.to_string(),
		&Utc::now().timestamp().to_string(),
	)
	.await
}

/// An answer that decides nothing has no receipt, and leaves the event id free.
async fn undecided(response: Response, expected: StatusCode) {
	let code = match expected {
		StatusCode::UNAUTHORIZED => "invalid_credentials",
		StatusCode::FORBIDDEN => "account_unavailable",
		StatusCode::NOT_FOUND => "not_found",
		StatusCode::CONFLICT => "not_ready",
		_ => "internal_error",
	};
	refusal(response, expected, code, None).await;
}

async fn deliver_raw(
	world: &World,
	app: &VerilyAppCreated,
	body: String,
	timestamp: &str,
) -> Response {
	router(world.db.clone(), world.backend.clone())
		.oneshot(
			Request::post(CONFIRM)
				.header("authorization", format!("Bearer {}", app.api_key_once))
				.header("content-type", "application/json")
				.header("Verily-Timestamp", timestamp)
				.body(Body::from(body))
				.unwrap(),
		)
		.await
		.unwrap()
}

#[tokio::test]
async fn what_an_app_confirms_hours_later_sends_no_email_about_a_result() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &walker, &app, "member").await;
	let opened = begin(&world, &walker, &action).await;
	let sys = world.db.system("start an attempt earlier in a test");
	let id = Id::from_uuid(opened.attempt_id.parse().unwrap());
	let mut attempt = Attempt::get(&sys, id).await.unwrap();
	attempt.started_at -= chrono::Duration::hours(5);
	attempt.save(&sys).await.unwrap();
	let answer = deliver(&world, &app, &event(&subject)).await;
	read(answer, StatusCode::ACCEPTED).await;
	attempt = Attempt::get(&sys, id).await.unwrap();
	assert_eq!(attempt.status, "verified");
	let account = Account::get(&sys, walker.account()).await.unwrap();
	assert_eq!(account.results_email_at, None);
}

/// How long ago somebody asked an App, and whether an answer now is emailed.
fn waits() -> [(chrono::Duration, bool); 2] {
	let wait = chrono::Duration::minutes(10);
	[(wait, true), (wait - chrono::Duration::minutes(3), false)]
}

#[tokio::test]
async fn what_an_app_answers_ten_minutes_after_it_was_asked_is_emailed() {
	const REJECTED: Said = Ok((200, r#"{"verdict":"rejected"}"#));
	for (ago, emailed) in waits() {
		for (said, attempt) in [
			(ACCEPTED, "verified"),
			(REJECTED, "rejected"),
			(PENDING, "verified"),
		] {
			let asked = asked().await;
			asked.asked_at(Utc::now() - ago).await;
			asked.call(1, said).await.unwrap();
			if said == PENDING {
				assert!(!asked.is_emailed().await, "nothing is decided yet");
				asked.confirm().await;
			}
			assert_eq!(asked.decided().await.2, attempt);
			assert_eq!(asked.is_emailed().await, emailed, "{said:?} after {ago}");
		}
	}
}

#[tokio::test]
async fn a_day_without_an_answer_from_the_app_is_emailed() {
	for said in [PENDING, Ok((500, ""))] {
		let asked = asked().await;
		let _ = asked.call(1, said).await;
		asked.a_day_later().await;
		assert_eq!(asked.decided().await.3, ["app_verification_expired"]);
		assert!(asked.is_emailed().await, "{said:?}");
	}
}

#[tokio::test]
async fn whoever_left_is_emailed_when_the_app_cannot_be_asked_any_more() {
	for (ago, emailed) in waits() {
		let asked = asked().await;
		asked.asked_at(Utc::now() - ago).await;
		for call in 1..12 {
			asked.call(call, Err("timeout")).await.unwrap_err();
			assert!(!asked.is_emailed().await, "it's asked again");
		}
		asked.call(12, Err("timeout")).await.unwrap();
		assert_eq!(
			asked.decided().await,
			state("failed", 12, "collecting_evidence", &[])
		);
		assert_eq!(asked.is_emailed().await, emailed, "{ago}");
	}
}

#[tokio::test]
async fn an_app_that_did_not_answer_is_no_news_once_the_attempt_is_over() {
	for (status, emailed) in [("collecting_evidence", true), ("rejected", false)] {
		let asked = asked().await;
		let sys = asked.world.db.system("end an attempt in a test");
		Attempt::update()
			.set(|attempt| attempt.status, status)
			.run(&sys)
			.await
			.unwrap();
		asked
			.asked_at(Utc::now() - chrono::Duration::hours(3))
			.await;
		asked.call(12, Err("timeout")).await.unwrap();
		assert_eq!(asked.row().await.status, "failed");
		assert_eq!(asked.is_emailed().await, emailed, "{status}");
	}
}

/// An App that never answered was asked again, and somebody else asked it later.
#[tokio::test]
async fn an_apps_answer_counts_from_when_that_person_last_asked() {
	for (ago, emailed) in waits() {
		let mut asked = asked().await;
		asked.call(12, Err("timeout")).await.unwrap();
		asked
			.asked_at(Utc::now() - chrono::Duration::hours(1))
			.await;
		let again = ask(&asked.opened);
		let world = &asked.world;
		world.call(&asked.walker.identity, again).await.unwrap();
		let sys = world.db.system("find the next pull check");
		let next = VerilyAppPullCheckRow::query()
			.filter(|check| check.status.eq("pending"))
			.one(&sys)
			.await
			.unwrap();
		let action = ActionRow::query().one(&sys).await.unwrap().id.to_string();
		let other = world.person("other@example.test").await;
		let opened = begin(world, &other, &action).await;
		link(world, &other, &asked.app, "other").await;
		world.call(&other.identity, ask(&opened)).await.unwrap();

		asked.check = next.id;
		asked.asked_at(Utc::now() - ago).await;
		asked.call(1, ACCEPTED).await.unwrap();
		assert_eq!(asked.row().await.status, "verified");
		assert_eq!(asked.is_emailed().await, emailed, "{ago}");
	}
}

#[tokio::test]
async fn event_replay_binds_normalized_time_and_cannot_settle_twice() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let opened = begin(&world, &person, &action).await;
	let subject = link(&world, &person, &app, "member").await;
	let mut body = event(&subject);
	let sys = world.db.system("check confirmation rollback and replay");
	world
		.db
		.run_script(
			"CREATE TRIGGER fail_settle BEFORE UPDATE ON attempts
		 BEGIN SELECT RAISE(ABORT, 'settlement unavailable'); END;",
		)
		.await
		.unwrap();
	assert!(!deliver(&world, &app, &body).await.status().is_success());
	assert!(
		!VerilyAppConfirmationRow::query()
			.exists(&sys)
			.await
			.unwrap()
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	assert!(!EvidenceDecision::query().exists(&sys).await.unwrap());
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		0
	);
	world
		.db
		.run_script("DROP TRIGGER fail_settle")
		.await
		.unwrap();

	let first = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(
		first,
		json!({"eventId":"evt:walk-1","status":"accepted","attemptStatus":"verified"})
	);
	let time = chrono::DateTime::parse_from_rfc3339(body["occurredAt"].as_str().unwrap()).unwrap();
	body["occurredAt"] = json!(
		time.with_timezone(&chrono::FixedOffset::east_opt(3600).unwrap())
			.to_rfc3339()
	);
	let retry = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(retry["status"], "duplicate");
	body["occurredAt"] = json!((time + chrono::Duration::microseconds(1)).to_rfc3339());
	let conflict = read(deliver(&world, &app, &body).await, StatusCode::CONFLICT).await;
	assert_eq!(conflict["error"], "event_conflict");
	body["eventId"] = json!("another");
	assert_eq!(
		deliver(&world, &app, &body).await.status(),
		StatusCode::CONFLICT
	);
	assert_eq!(
		VerilyAppConfirmationRow::query()
			.one(&sys)
			.await
			.unwrap()
			.external_user_id,
		"member"
	);
	assert_eq!(
		Evidence::query()
			.one(&sys)
			.await
			.unwrap()
			.attempt_id
			.to_string(),
		opened.attempt_id
	);
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 1);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
}

#[tokio::test]
async fn events_require_a_strict_object_and_fresh_timestamp_and_event() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	begin(&world, &person, &action).await;
	let body = event(&link(&world, &person, &app, "member").await);
	assert_eq!(
		post_at(&world, &app, None, CONFIRM, &body).await.status(),
		StatusCode::UNAUTHORIZED
	);
	let now = Utc::now();
	for header in [
		(now.timestamp() - 600).to_string(),
		(now.timestamp() + 600).to_string(),
		"9999999999999".into(),
		format!("+{}", now.timestamp()),
	] {
		let rejected = read(
			deliver_raw(&world, &app, body.to_string(), &header).await,
			StatusCode::UNAUTHORIZED,
		)
		.await;
		assert_eq!(rejected["error"], "invalid_timestamp");
	}
	for (field, value) in [
		("action", json!("Walk")),
		("action", json!("-walk")),
		("subject", json!("member")),
		("subject", json!("vls_?BCDEFGHIJKLMNOPQRSTUV")),
		("eventId", json!("x".repeat(129))),
		("eventId", json!("walk 1")),
		("verified", json!(true)),
		("attempt", Value::Null),
		("attempt", json!(uuid::Uuid::new_v4().simple().to_string())),
		("occurredAt", json!(now.timestamp())),
		("occurredAt", json!("2026-02-30T00:00:00Z")),
		("occurredAt", json!("2026-12-01T00:00:00.1234567Z")),
		("occurredAt", json!("2026-12-01T00:00:00")),
	] {
		let mut invalid = body.clone();
		invalid[field] = value;
		assert_eq!(
			deliver(&world, &app, &invalid).await.status(),
			StatusCode::UNPROCESSABLE_ENTITY,
			"{field}"
		);
	}
	let duplicate = body.to_string().replacen('{', r#"{"action":"walk","#, 1);
	let ts = now.timestamp().to_string();
	assert_eq!(
		deliver_raw(&world, &app, duplicate, &ts).await.status(),
		StatusCode::UNPROCESSABLE_ENTITY
	);
	assert_eq!(
		deliver_raw(&world, &app, " ".repeat(16 * 1024) + &body.to_string(), &ts)
			.await
			.status(),
		StatusCode::PAYLOAD_TOO_LARGE
	);
	for (delta, reason) in [
		(chrono::Duration::hours(-25), "occurred_at_out_of_range"),
		(chrono::Duration::minutes(6), "occurred_at_out_of_range"),
		(chrono::Duration::minutes(-1), "occurred_outside_window"),
	] {
		let mut invalid = body.clone();
		// Each payload is its own event: one event id is answered once, so a
		// second payload under the first id would be a conflict, not this
		// event's rejection.
		invalid["eventId"] = json!(format!("evt:{}", delta.num_minutes()));
		invalid["occurredAt"] =
			json!((now + delta).to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
		let rejected = read(
			deliver(&world, &app, &invalid).await,
			StatusCode::UNPROCESSABLE_ENTITY,
		)
		.await;
		assert_eq!(rejected["error"], reason);
	}
	assert!(
		!VerilyAppConfirmationRow::query()
			.exists(&world.db)
			.await
			.unwrap()
	);
}

#[tokio::test]
async fn an_event_is_read_from_one_whole_json_object_only() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject);
	let text = body.to_string();
	let ts = Utc::now().timestamp().to_string();
	// The right values in the right order, but no fields.
	let list = json!([
		body["eventId"],
		body["action"],
		body["subject"],
		body["occurredAt"]
	]);
	let unknown = text.replacen('{', r#"{"verified":true,"#, 1);
	for (raw, error) in [
		(list.to_string(), "invalid_json"),
		("null".to_owned(), "invalid_json"),
		(unknown.clone(), "invalid_field"),
		// Cut off, and wrong before that.
		(unknown.trim_end_matches('}').to_owned(), "invalid_json"),
		(format!("{text}x"), "invalid_json"),
		(String::new(), "invalid_json"),
	] {
		let refused = read(
			deliver_raw(&world, &app, raw.clone(), &ts).await,
			StatusCode::UNPROCESSABLE_ENTITY,
		)
		.await;
		assert_eq!(refused["error"], error, "{raw}");
	}
	assert_nothing_recorded(&world).await;
	read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
}

#[tokio::test]
async fn event_subject_and_action_are_scoped_to_the_app_and_an_existing_unambiguous_attempt() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let other = world.person("other@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sibling = register(&world, &owner, "sibling").await;
	let unrelated = register(&world, &other, "other").await;
	let unrelated_action = publish(&world, &unrelated).await;
	begin(&world, &person, &unrelated_action).await;
	let action = publish(&world, &app).await;
	let lookalike = "vls_ABCDEFGHIJKLMNOPQRSTUV";
	let subject = link(&world, &person, &app, lookalike).await;
	let sibling_subject = link(&world, &person, &sibling, "member").await;
	assert_eq!(
		deliver(&world, &app, &event(&subject)).await.status(),
		StatusCode::NOT_FOUND
	);
	let sys = world.db.system("inspect partner event targets");
	assert_eq!(
		verily_backend::Attempt::query().count(&sys).await.unwrap(),
		1
	);
	let opened = begin(&world, &person, &action).await;
	// Each payload carries its own event id, so each one is answered on its
	// own merits.
	for (sender, id, event_id) in [
		(&app, lookalike, "evt:lookalike"),
		(&app, sibling_subject.as_str(), "evt:cross-app"),
		(&sibling, sibling_subject.as_str(), "evt:sibling"),
	] {
		let mut body = event(id);
		body["eventId"] = json!(event_id);
		assert_eq!(
			deliver(&world, sender, &body).await.status(),
			StatusCode::NOT_FOUND
		);
	}
	let mut extra = NewVerilyAppLinkRow {
		app_id: Id::from_uuid(app.app.id.parse().unwrap()),
		account_id: other.account(),
		external_user_id: lookalike.into(),
		subject: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	// Two links answer the same partner id, so neither can supply the proof.
	let mut ambiguous = event(&subject);
	ambiguous["eventId"] = json!("evt:ambiguous");
	assert_eq!(
		deliver(&world, &app, &ambiguous).await.status(),
		StatusCode::NOT_FOUND
	);
	extra.delete(&sys).await.unwrap();
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	let mut accepted = event(&subject);
	accepted["eventId"] = json!("evt:walk-2");
	read(deliver(&world, &app, &accepted).await, StatusCode::ACCEPTED).await;
	assert_eq!(
		Evidence::query()
			.one(&sys)
			.await
			.unwrap()
			.attempt_id
			.to_string(),
		opened.attempt_id
	);
}

#[tokio::test]
async fn event_can_only_answer_the_linked_participants_pending_pull() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = pull_action(&world, &owner, &app).await;
	let opened = begin(&world, &person, &action).await;
	let wrong = begin(&world, &other, &action).await;
	let subject = link(&world, &person, &app, "member").await;
	world.call(&person.identity, ask(&opened)).await.unwrap();
	let mut body = event(&subject);
	body["action"] = json!("pull-walk");
	let missing = read(
		deliver(&world, &app, &body).await,
		StatusCode::UNPROCESSABLE_ENTITY,
	)
	.await;
	assert_eq!(missing["error"], "pull_requires_attempt");
	// A different payload needs its own event id: reusing this one is a
	// conflict, and the pull_requires_attempt answer already belongs to it.
	body["eventId"] = json!("evt:pull-1");
	body["attempt"] = json!(opened.attempt_id);
	let early = read(deliver(&world, &app, &body).await, StatusCode::CONFLICT).await;
	assert_eq!(early["error"], "no_open_pull_check");
	let sys = world.db.system("simulate a pending confirmation");
	let mut check = VerilyAppPullCheckRow::query().one(&sys).await.unwrap();
	check.attempts = 1;
	check.save(&sys).await.unwrap();
	body["eventId"] = json!("evt:pull-2");
	body["attempt"] = json!(wrong.attempt_id);
	assert_eq!(
		deliver(&world, &app, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	body["eventId"] = json!("evt:pull-3");
	body["attempt"] = json!(opened.attempt_id);
	for status in ["accepted", "duplicate"] {
		let reply = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
		assert_eq!(reply["status"], status);
	}
	assert_eq!(
		VerilyAppPullCheckRow::get(&sys, check.id)
			.await
			.unwrap()
			.status,
		"verified"
	);
	assert_fingerprints(&world, &body).await;
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 1);
}

#[tokio::test]
async fn a_recent_event_from_another_local_day_cannot_credit_todays_attempt() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let sys = world.db.system("configure a daily partner action");
	let mut daily = ActionRow::query().one(&sys).await.unwrap();
	let now = Utc::now();
	// Three hours past local midnight: 18 hours ago is yesterday, and that
	// period ended too long ago for the late-delivery grace to reach.
	daily.time_zone = zone_at(now, 3);
	daily.recurrence = "daily".into();
	daily.save(&sys).await.unwrap();
	begin(&world, &person, &action).await;
	let mut body = event(&subject);
	body["eventId"] = json!("evt:yesterday");
	body["occurredAt"] = json!(
		(now - chrono::Duration::hours(18)).to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
	);
	let rejected = read(
		deliver(&world, &app, &body).await,
		StatusCode::UNPROCESSABLE_ENTITY,
	)
	.await;
	assert_eq!(rejected["error"], "occurred_outside_period");
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	read(
		deliver(&world, &app, &event(&subject)).await,
		StatusCode::ACCEPTED,
	)
	.await;
}

/// A fixed-offset zone whose local clock reads `hour` right now, so a test can
/// put the local day boundary a known distance behind `now`.
fn zone_at(now: chrono::DateTime<Utc>, hour: u32) -> String {
	let offset = (i64::from(hour) - i64::from(chrono::Timelike::hour(&now))).rem_euclid(24);
	let offset = if offset > 12 { offset - 24 } else { offset };
	match offset {
		0 => "UTC".into(),
		positive if positive > 0 => format!("Etc/GMT-{positive}"),
		negative => format!("Etc/GMT+{}", negative.abs()),
	}
}

fn local_date(zone: &str, instant: chrono::DateTime<Utc>) -> chrono::NaiveDate {
	instant
		.with_timezone(&zone.parse::<chrono_tz::Tz>().unwrap())
		.date_naive()
}

/// A late event finds its action already published, its link already made, and
/// its attempt already open. A fixture built now moves the first two behind the
/// event and makes the action daily in `zone`; the attempt is seeded per test.
async fn daily_action_before(
	world: &World,
	app: &VerilyAppCreated,
	zone: &str,
	occurred: chrono::DateTime<Utc>,
) {
	let sys = world
		.db
		.system("place a partner fixture behind a late event");
	let before = occurred - chrono::Duration::hours(1);
	let mut action = ActionRow::query().one(&sys).await.unwrap();
	action.time_zone = zone.to_owned();
	action.recurrence = "daily".into();
	action.published_at = Some(before);
	action.save(&sys).await.unwrap();
	VerilyAppLinkRow::update()
		.filter(|l| l.app_id.eq(Id::from_uuid(app.app.id.parse().unwrap())))
		.set(|l| l.created_at, before)
		.run(&sys)
		.await
		.unwrap();
}

#[tokio::test]
async fn a_late_event_inside_the_grace_settles_the_period_it_happened_in() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let now = Utc::now();
	// Just past local midnight, so the period that ended is inside the grace.
	let zone = zone_at(now, 0);
	let yesterday = local_date(&zone, now).pred_opt().unwrap().to_string();
	let occurred = now - chrono::Duration::hours(20);
	daily_action_before(&world, &app, &zone, occurred).await;
	let today = begin(&world, &person, &action).await;
	let sys = world.db.system("seed the attempt a late event settles");
	NewAttempt {
		action_id: Id::from_uuid(action.parse().unwrap()),
		participant_id: person.account(),
		period_key: yesterday.clone(),
		idempotency_key: "yesterday".into(),
		status: "collecting_evidence".into(),
		verification_score: None,
		rejection_code: None,
		reward_outcome: None,
		submitted_at: None,
		verified_at: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	let late = verily_backend::Attempt::query()
		.filter(|a| a.period_key.eq(yesterday.clone()))
		.one(&sys)
		.await
		.unwrap();
	// `started_at` is the row's created_at column, so `save` never rewrites it.
	// Only an explicit update can seed an attempt that began before the event.
	verily_backend::Attempt::update()
		.filter(|a| a.id.eq(late.id))
		.set(|a| a.started_at, occurred - chrono::Duration::hours(1))
		.run(&sys)
		.await
		.unwrap();
	let mut body = event(&subject);
	body["occurredAt"] = json!(occurred.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
	let accepted = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(
		accepted,
		json!({"eventId":"evt:walk-1","status":"accepted","attemptStatus":"verified"})
	);
	assert_eq!(
		Evidence::query()
			.one(&sys)
			.await
			.unwrap()
			.attempt_id
			.to_string(),
		late.id.to_string()
	);
	assert_eq!(
		verily_backend::Attempt::query().count(&sys).await.unwrap(),
		2
	);
	assert_eq!(
		world.call(&person.identity, status(&today)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::AwaitPush))
	);
}

#[tokio::test]
async fn a_business_rejection_is_recorded_once_and_replayed_without_rechecking() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let sys = world.db.system("inspect rejection receipts");
	// No attempt exists yet, so the first delivery is rejected.
	let body = event(&subject);
	let first = read(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
	assert_eq!(first["error"], "unknown_attempt");
	assert_eq!(first["duplicate"], false);
	assert_eq!(first["eventId"], "evt:walk-1");
	// Starting the attempt would let this payload succeed, but the event id
	// already has its answer.
	let opened = begin(&world, &person, &action).await;
	let replay = read(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
	assert_eq!(replay["error"], "unknown_attempt");
	assert_eq!(replay["message"], "No matching attempt.");
	assert_eq!(replay["duplicate"], true);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	assert!(
		!VerilyAppConfirmationRow::query()
			.exists(&sys)
			.await
			.unwrap()
	);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		0
	);
	// The receipt keeps the decision and a digest of the fields, never the
	// subject, the action, the time, or the attempt.
	let receipts = VerilyAppConfirmationReceiptRow::query()
		.all(&sys)
		.await
		.unwrap();
	assert_eq!(receipts.len(), 1);
	let receipt = &receipts[0];
	assert_eq!(receipt.event_id, "evt:walk-1");
	assert_eq!(receipt.rejection_code, "unknown_attempt");
	assert_eq!(receipt.payload_digest.len(), 64);
	assert!(
		receipt
			.payload_digest
			.bytes()
			.all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
	);
	for leaked in [subject.as_str(), "walk", opened.attempt_id.as_str()] {
		assert!(!receipt.payload_digest.contains(leaked));
	}
	// The same event id with other fields is a conflict, not another answer.
	let mut changed = body.clone();
	changed["subject"] = json!("vls_ZYXWVUTSRQPONMLKJIHGFE");
	assert_eq!(
		deliver(&world, &app, &changed).await.status(),
		StatusCode::CONFLICT
	);
	let mut changed = body.clone();
	changed["attempt"] = json!(opened.attempt_id);
	assert_eq!(
		deliver(&world, &app, &changed).await.status(),
		StatusCode::CONFLICT
	);
	assert_eq!(
		VerilyAppConfirmationReceiptRow::query()
			.count(&sys)
			.await
			.unwrap(),
		1
	);
}

#[tokio::test]
async fn a_late_event_without_its_period_attempt_is_refused_and_creates_none() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let now = Utc::now();
	let zone = zone_at(now, 0);
	let occurred = now - chrono::Duration::hours(20);
	daily_action_before(&world, &app, &zone, occurred).await;
	let today = begin(&world, &person, &action).await;
	let sys = world.db.system("check a late event without its period");
	let mut body = event(&subject);
	body["occurredAt"] = json!(occurred.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
	let rejected = read(deliver(&world, &app, &body).await, StatusCode::NOT_FOUND).await;
	assert_eq!(rejected["error"], "unknown_attempt");
	assert_eq!(
		verily_backend::Attempt::query().count(&sys).await.unwrap(),
		1
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	assert_eq!(
		world.call(&person.identity, status(&today)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::AwaitPush))
	);
}

async fn confirmations(
	world: &World,
	owner: &Person,
	app: &VerilyAppCreated,
) -> Vec<VerilyAppConfirmation> {
	let list = ListAppConfirmations {
		app_id: app.app.id.clone(),
	};
	world.call(&owner.identity, list).await.unwrap()
}

/// Each event of the list with its code and the action it counted for.
fn told(list: &[VerilyAppConfirmation]) -> Vec<(&str, Option<&str>, Option<&str>)> {
	list.iter()
		.map(|row| {
			assert_eq!(row.accepted, row.action_title.is_some(), "{row:?}");
			(
				row.event_id.as_str(),
				row.code.as_deref(),
				row.action_title.as_deref(),
			)
		})
		.collect()
}

#[tokio::test]
async fn an_owner_sees_what_became_of_each_confirmation_but_not_of_whom() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let stranger = world.person("stranger@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sibling = register(&world, &owner, "sibling").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member-42").await;
	assert_eq!(confirmations(&world, &owner, &app).await, []);

	let named = |id: &str, change: &dyn Fn(&mut Value)| {
		let mut body = event(&subject);
		body["eventId"] = json!(id);
		change(&mut body);
		body
	};
	let send = async |body: &Value| {
		let answer = deliver(&world, &app, body).await;
		let status = answer.status();
		(status, read(answer, status).await)
	};
	let started = Utc::now().timestamp();
	let early = named("evt:early", &|_| {});
	assert_eq!(send(&early).await.1["error"], "unknown_attempt");
	let opened = begin(&world, &person, &action).await;
	let other_action = named("evt:action", &|body| body["action"] = json!("swim"));
	assert_eq!(send(&other_action).await.1["error"], "unknown_action");
	let nobody = "vls_ZYXWVUTSRQPONMLKJIHGFE";
	let other_subject = named("evt:subject", &|body| body["subject"] = json!(nobody));
	assert_eq!(send(&other_subject).await.1["error"], "unknown_subject");
	let done = named("evt:done", &|_| {});
	assert_eq!(send(&done).await.1["status"], "accepted");
	let again = named("evt:again", &|_| {});
	assert_eq!(send(&again).await.1["error"], "action_unavailable");

	// An event that comes again keeps its one entry. What was never decided has
	// none: an id with other fields, a wrong key, and a malformed body.
	assert_eq!(send(&done).await.1["status"], "duplicate");
	assert_eq!(send(&early).await.1["duplicate"], true);
	let conflict = named("evt:done", &|body| body["action"] = json!("swim"));
	assert_eq!(send(&conflict).await.1["error"], "event_conflict");
	let malformed = named("evt malformed", &|_| {});
	assert_eq!(send(&malformed).await.1["error"], "invalid_field");
	let mut wrong_key = app.clone();
	wrong_key.api_key_once.push('x');
	let refused = deliver(&world, &wrong_key, &named("evt:key", &|_| {})).await;
	assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

	let list = confirmations(&world, &owner, &app).await;
	assert_eq!(
		told(&list),
		[
			("evt:again", Some("action_unavailable"), None),
			("evt:done", Some("accepted"), Some("Take a walk")),
			("evt:subject", Some("unknown_subject"), None),
			("evt:action", Some("unknown_action"), None),
			("evt:early", Some("unknown_attempt"), None),
		]
	);
	let now = Utc::now().timestamp();
	assert!(
		list.iter()
			.all(|row| (started..=now).contains(&row.received_at_unix))
	);

	let answer = serde_json::to_string(&list).unwrap();
	for secret in [
		subject.as_str(),
		nobody,
		"member-42",
		"walker",
		opened.attempt_id.as_str(),
		&person.account().to_string(),
		"digest",
	] {
		assert!(!answer.contains(secret), "{secret} in {answer}");
	}

	let mine = ListAppConfirmations {
		app_id: app.app.id.clone(),
	};
	assert_unauthorized(world.call(&world.anonymous(), mine.clone()).await);
	assert_not_found(world.call(&stranger.identity, mine).await);
	assert_eq!(confirmations(&world, &owner, &sibling).await, []);

	let revoke = UpdateApp {
		app_id: app.app.id.clone(),
		name: "hiker".into(),
		webhook_url: None,
		active: false,
	};
	world.call(&owner.identity, revoke).await.unwrap();
	assert_eq!(confirmations(&world, &owner, &app).await, list);
}

#[tokio::test]
async fn the_newest_fifty_confirmations_are_listed_whichever_way_they_ended() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sibling = register(&world, &owner, "sibling").await;
	let action = Id::from_uuid(publish(&world, &app).await.parse().unwrap());
	let sys = world.db.system("fill the confirmations of an app");
	let now = Utc::now();
	let accept = async |app: &VerilyAppCreated, event_id: String, verified, minutes| {
		let row = NewVerilyAppConfirmationRow {
			app_id: partner_app(app),
			action_id: action,
			external_user_id: "member".into(),
			idempotency_key: event_id,
			verified,
			payload_digest: None,
		}
		.insert(&sys)
		.await
		.unwrap();
		VerilyAppConfirmationRow::update()
			.filter(|other| other.id.eq(row.id))
			.set(
				|row| row.created_at,
				now - chrono::Duration::minutes(minutes),
			)
			.run(&sys)
			.await
			.unwrap();
		row.id.to_string()
	};
	let refuse = async |event_id: String, minutes| {
		let row = NewVerilyAppConfirmationReceiptRow {
			app_id: partner_app(&app),
			event_id,
			payload_digest: support::digest(1),
			rejection_code: "unknown_subject".into(),
		}
		.insert(&sys)
		.await
		.unwrap();
		VerilyAppConfirmationReceiptRow::update()
			.filter(|other| other.id.eq(row.id))
			.set(
				|row| row.created_at,
				now - chrono::Duration::minutes(minutes),
			)
			.run(&sys)
			.await
			.unwrap();
		row.id.to_string()
	};
	// Every fourth event was accepted, and the newest was stored last.
	let mut expected = Vec::new();
	for minutes in (1..=60).rev() {
		let event_id = format!("evt:{minutes}");
		if minutes % 4 == 0 {
			accept(&app, event_id.clone(), true, minutes).await;
		} else {
			refuse(event_id.clone(), minutes).await;
		}
		expected.insert(0, event_id);
	}
	let ids = async || {
		let list = confirmations(&world, &owner, &app).await;
		list.into_iter().map(|row| row.event_id).collect::<Vec<_>>()
	};
	assert_eq!(ids().await, expected[..50]);

	// More accepted ones than fit, and all at the same moment as the refused
	// ones, so only their ids can order them. Another App's stay out.
	let mut same = Vec::new();
	for number in 0..60 {
		let event_id = format!("evt:same-{number}");
		let id = if number % 10 == 0 {
			refuse(event_id.clone(), 0).await
		} else {
			accept(&app, event_id.clone(), true, 0).await
		};
		same.push((id, event_id));
	}
	accept(&sibling, "evt:sibling".into(), true, 0).await;
	same.sort_unstable();
	let newest = same.into_iter().rev().take(50);
	let newest = newest.map(|(_, event_id)| event_id).collect::<Vec<_>>();
	for _ in 0..2 {
		assert_eq!(ids().await, newest);
	}

	// Only the request form from before the events could say that somebody
	// didn't do it. The App's server got no code for that.
	accept(&app, "old-1".into(), false, -1).await;
	let list = confirmations(&world, &owner, &app).await;
	assert_eq!(told(&list)[0], ("old-1", None, None));
}

/// How many rows of each kind [`fill_history`] stores.
const HISTORY: i64 = 5_000;

/// Stores everything that a busy App leaves behind, a row of each kind a minute.
async fn fill_history(world: &World, app: &str, action: &str, member: Id<leptoskit_auth::Account>) {
	let sys = world.db.system("fill an App's history");
	for (table, columns, values) in [
		(
			"verily_app_confirmations",
			"action_id, external_user_id, idempotency_key, verified, created_at",
			format!("'{action}', 'old-' || n, 'evt:old-' || n, true, at"),
		),
		(
			"verily_app_links",
			"account_id, external_user_id, subject, created_at",
			format!("'{member}', 'old-' || n, 'vls_' || lpad(n::text, 22, '0'), at"),
		),
		(
			"verily_app_webhook_deliveries",
			"event_type, payload_json, status, attempts, created_at, updated_at",
			"'webhook.test', '{}', 'delivered', 1, at, at".to_owned(),
		),
		(
			"verification_requests",
			"participant_id, subject, accepted_at, kind, checks_content, spoken_challenge, \
			 share_evidence, redirect_uri, status, expires_at, created_at, updated_at",
			format!(
				"'{member}', 'vls_old-' || n, at, 'photo', false, false, false, \
				 'https://partner.example/done', 'completed', at, at, at"
			),
		),
	] {
		let fill = format!(
			"INSERT INTO {table} (id, app_id, {columns}) SELECT gen_random_uuid(), '{app}', {values} \
			 FROM (SELECT n, now() - n * interval '1 minute' AS at FROM generate_series(1, \
			 {HISTORY}) n) old"
		);
		for sql in [fill, format!("ANALYZE {table}")] {
			sys.execute(Statement::new(sql, Vec::new())).await.unwrap();
		}
	}
}

/// The next event is answered without reading the ones before it. A lookup finds
/// one row at most and each of the owner's lists fifty, so what `PostgreSQL` counts as
/// read must stay far below what is stored. That needs no clock and no plan.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_partner_lookups_test with PostGIS"]
async fn postgres_answers_an_app_without_reading_its_history() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path(), "/verily_partner_lookups_test");
	// Names the connections whose reads count.
	let mut named = parsed;
	named
		.query_pairs_mut()
		.append_pair("application_name", "partner_lookups_test");
	let db = Db::connect(named.as_str()).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let world = support::world_on(db);
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let newcomer = world.person("newcomer@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &walker, &app, "member").await;
	begin(&world, &walker, &action).await;
	fill_history(&world, &app.app.id, &action, owner.account()).await;

	let answer = deliver(&world, &app, &event(&subject)).await;
	let answer = read(answer, StatusCode::ACCEPTED).await;
	assert_eq!(answer["status"], "accepted");
	link(&world, &newcomer, &app, "newcomer").await;
	let list = ListAppDeliveries {
		app_id: app.app.id.clone(),
	};
	let calls = world.call(&owner.identity, list).await.unwrap();
	assert_eq!(calls.len(), 50);
	let list = ListAppProofRequests {
		app_id: app.app.id.clone(),
	};
	let requests = world.call(&owner.identity, list).await.unwrap();
	assert_eq!(requests.len(), 50);

	// A connection has reported all that it read once it has ended.
	let after = Db::connect(&url).await.unwrap();
	let after = after.system("count what the requests read");
	let ended = after
		.fetch(Statement::new(
			"SELECT bool_and(pg_terminate_backend(pid, 30000)) FROM pg_stat_activity WHERE datname = \
			 current_database() AND application_name = 'partner_lookups_test'",
			Vec::new(),
		))
		.await
		.unwrap();
	assert_eq!(ended, [[leptoskit_db::Value::Bool(true)]]);
	let counts = after
		.fetch(Statement::new(
			"SELECT relname::text, n_tup_ins, seq_tup_read + idx_tup_fetch FROM pg_stat_user_tables \
			 WHERE relname IN ('verily_app_confirmations', 'verily_app_links', \
			 'verily_app_webhook_deliveries', 'verification_requests')",
			Vec::new(),
		))
		.await
		.unwrap();
	assert_eq!(counts.len(), 4);
	for row in counts {
		let [
			leptoskit_db::Value::Text(table),
			leptoskit_db::Value::Int(stored),
			leptoskit_db::Value::Int(seen),
		] = &row[..]
		else {
			panic!("{row:?}");
		};
		assert!(*stored >= HISTORY, "{table} counts {stored} stored rows");
		assert!(*seen < HISTORY / 10, "{seen} rows of {table} were read");
	}
}

/// The App's stored confirmation budget, read outside the request it bounds.
async fn budget(world: &World, app: &VerilyAppCreated) -> (Option<chrono::DateTime<Utc>>, i64) {
	let row = VerilyAppRow::get(&world.db, partner_app(app))
		.await
		.unwrap();
	(row.rate_window_started_at, row.rate_window_count)
}

fn partner_app(app: &VerilyAppCreated) -> Id<VerilyAppRow> {
	Id::from_uuid(app.app.id.parse().unwrap())
}

/// Puts the window where a test needs it, as another server or a clock step
/// would have left it.
async fn arrange_budget(
	world: &World,
	app: &VerilyAppCreated,
	started: Option<chrono::DateTime<Utc>>,
	count: i64,
) {
	let db = world.db.system("arrange the confirmation budget");
	VerilyAppRow::update()
		.filter(|r| r.id.eq(partner_app(app)))
		.set(|r| r.rate_window_started_at, started)
		.set(|r| r.rate_window_count, count)
		.run(&db)
		.await
		.unwrap();
}

fn retry_after(response: &Response) -> u64 {
	let raw = response
		.headers()
		.get("retry-after")
		.and_then(|value| value.to_str().ok())
		.expect("a refusal names how long to wait");
	raw.parse().unwrap()
}

#[tokio::test]
async fn every_key_shares_one_app_confirmation_budget() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let mut app = register(&world, &owner, "hiker").await;
	let second = world
		.call(
			&owner.identity,
			RotateAppKey {
				app_id: app.app.id.clone(),
			},
		)
		.await
		.unwrap();
	let timestamp = Utc::now().timestamp().to_string();
	// Each key spends the same budget: half the window from each fills it.
	for _ in 0..60 {
		assert_eq!(
			deliver_raw(&world, &app, "{}".to_owned(), &timestamp)
				.await
				.status(),
			StatusCode::UNPROCESSABLE_ENTITY
		);
	}
	app.api_key_once = second.api_key_once;
	for _ in 0..60 {
		assert_eq!(
			deliver_raw(&world, &app, "{}".to_owned(), &timestamp)
				.await
				.status(),
			StatusCode::UNPROCESSABLE_ENTITY
		);
	}
	assert_eq!(budget(&world, &app).await.1, 120);
	let limited = deliver_raw(&world, &app, "{}".to_owned(), &timestamp).await;
	assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
	assert!((1..=61).contains(&retry_after(&limited)));
	let refused = read(limited, StatusCode::TOO_MANY_REQUESTS).await;
	assert_eq!(refused["error"], "rate_limited");
	// The refused delivery spent nothing, so the counter still holds the
	// window the App has used.
	assert_eq!(budget(&world, &app).await.1, 120);
}

#[tokio::test]
async fn a_malformed_authenticated_delivery_still_spends_a_slot() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	assert_eq!(budget(&world, &app).await, (None, 0));
	let timestamp = Utc::now().timestamp().to_string();
	assert_eq!(
		deliver_raw(&world, &app, "{}".to_owned(), &timestamp)
			.await
			.status(),
		StatusCode::UNPROCESSABLE_ENTITY
	);
	let (started, count) = budget(&world, &app).await;
	assert!(started.is_some(), "the first delivery opens the window");
	assert_eq!(count, 1);
	// Another media type is refused too, after the App is charged.
	let wrong_type = router(world.db.clone(), world.backend.clone())
		.oneshot(
			Request::post(CONFIRM)
				.header("authorization", format!("Bearer {}", app.api_key_once))
				.header("content-type", "text/plain")
				.body(Body::from("{}"))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(wrong_type.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
	assert_eq!(budget(&world, &app).await.1, 2);
}

/// A migrated `PostgreSQL` database that no other test uses.
async fn empty_postgres(name: &str) -> Db {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert!(matches!(parsed.scheme(), "postgres" | "postgresql"));
	assert_eq!(parsed.path().trim_start_matches('/'), name);
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	db
}

/// Confirms on one server that a test shares between its requests, as an App
/// that sends several at once does.
async fn confirm_on(server: Router, key: String, body: String) -> Response {
	post_on(server, CONFIRM, key, body).await
}

async fn post_on(server: Router, path: &str, key: String, body: String) -> Response {
	let request = Request::post(path)
		.header("authorization", format!("Bearer {key}"))
		.header("content-type", "application/json")
		.header("Verily-Timestamp", Utc::now().timestamp())
		.body(Body::from(body))
		.unwrap();
	server.oneshot(request).await.unwrap()
}

/// How many connections wait for a row somebody else has locked, and how many of
/// those have already written to the confirmations.
async fn waiting(world: &World) -> (i64, i64) {
	let rows = world
		.db
		.system("see who waits for a lock")
		.fetch(Statement::new(
			"SELECT count(*), count(*) FILTER (WHERE EXISTS (SELECT 1 FROM pg_locks l WHERE l.pid = \
			 a.pid AND l.relation = 'verily_app_confirmations'::regclass AND l.mode = \
			 'RowExclusiveLock')) FROM pg_stat_activity a WHERE a.datname = current_database() AND \
			 a.wait_event_type = 'Lock'",
			Vec::new(),
		))
		.await
		.unwrap();
	let [
		leptoskit_db::Value::Int(all),
		leptoskit_db::Value::Int(wrote),
	] = rows[0][..]
	else {
		panic!("{rows:?}");
	};
	(all, wrote)
}

/// How many connections are inside a transaction, waiting or not. The one that
/// asks doesn't count.
async fn in_transaction(world: &World) -> i64 {
	let rows = world
		.db
		.system("see who is inside a transaction")
		.fetch(Statement::new(
			"SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND \
			 backend_type = 'client backend' AND xact_start IS NOT NULL AND pid <> \
			 pg_backend_pid()",
			Vec::new(),
		))
		.await
		.unwrap();
	let [leptoskit_db::Value::Int(all)] = rows[0][..] else {
		panic!("{rows:?}");
	};
	all
}

/// The most connections that wait for a row at the same time, until `done`.
async fn most_waiting(world: &World, done: impl Future<Output = ()>) -> i64 {
	let mut done = std::pin::pin!(done);
	let mut most = 0;
	loop {
		most = most.max(waiting(world).await.0);
		let pause = tokio::time::sleep(std::time::Duration::from_millis(5));
		tokio::select! {
			() = &mut done => return most,
			() = pause => {}
		}
	}
}

/// Sends `requests`, and hangs up on each before it can be answered.
async fn hang_up<F: Future>(requests: impl IntoIterator<Item = F>) {
	for request in requests {
		let _ = tokio::time::timeout(std::time::Duration::from_millis(50), request).await;
	}
}

/// A window lets exactly 120 requests in, however many come at once, whichever
/// key they carry and whatever becomes of them. The others learn when to return.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_budget_test with PostGIS"]
async fn postgres_an_app_spends_exactly_its_budget_at_once() {
	let world = support::world_on(empty_postgres("verily_app_budget_test").await);
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let rotate = RotateAppKey {
		app_id: app.app.id.clone(),
	};
	let second = world.call(&owner.identity, rotate).await.unwrap();
	let keys = [app.api_key_once.clone(), second.api_key_once];
	let server = router(world.db.clone(), world.backend.clone());

	let mut requests = JoinSet::new();
	for n in 0..200 {
		let (server, key) = (server.clone(), keys[n % 2].clone());
		requests.spawn(async move {
			// Half of them confirm nothing, and half ask about an action.
			if n % 4 < 2 {
				return confirm_on(server, key, "{}".to_owned()).await;
			}
			let request = Request::get("/api/v1/actions?actionKey=walk")
				.header("authorization", format!("Bearer {key}"))
				.header("Verily-Timestamp", Utc::now().timestamp())
				.body(Body::empty())
				.unwrap();
			server.oneshot(request).await.unwrap()
		});
	}
	let answers = requests.join_all().await;
	let (limited, admitted): (Vec<_>, Vec<_>) = answers
		.iter()
		.partition(|answer| answer.status() == StatusCode::TOO_MANY_REQUESTS);
	for answer in &admitted {
		let status = answer.status();
		assert!(
			matches!(status, StatusCode::OK | StatusCode::UNPROCESSABLE_ENTITY),
			"{status}"
		);
	}
	assert_eq!((admitted.len(), limited.len()), (120, 80));
	for answer in limited {
		assert!((1..=61).contains(&retry_after(answer)));
	}
	assert_eq!(budget(&world, &app).await.1, 120);
}

/// A request waits for its App's row, but not for ever, and then sees the App as
/// it has become. A transaction that only points to the App is not in its way, and
/// however many wait, they leave the server's other connections alone.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_budget_wait_test with PostGIS"]
async fn postgres_a_request_waits_a_bounded_time_for_its_apps_budget() {
	let world = support::world_on(empty_postgres("verily_app_budget_wait_test").await);
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sys = world.db.system("hold an App's row");
	let server = router(world.db.clone(), world.backend.clone());
	let send = || confirm_on(server.clone(), app.api_key_once.clone(), "{}".to_owned());

	// What a foreign key takes when a confirmation is stored.
	let settling = sys.begin().await.unwrap();
	settling
		.execute(Statement::new(
			"SELECT id FROM verily_apps FOR KEY SHARE",
			Vec::new(),
		))
		.await
		.unwrap();
	assert_eq!(send().await.status(), StatusCode::UNPROCESSABLE_ENTITY);
	settling.rollback().await.unwrap();
	assert_eq!(budget(&world, &app).await.1, 1);

	let turn_off = async || {
		let owner = sys.begin().await.unwrap();
		VerilyAppRow::update()
			.filter(|row| row.id.eq(partner_app(&app)))
			.set(|row| row.active, false)
			.run(&owner)
			.await
			.unwrap();
		owner
	};
	let stuck = turn_off().await;
	let answer = tokio::time::timeout(std::time::Duration::from_secs(60), send()).await;
	let answer = answer.expect("a request waits for its App's row for ever");
	assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert!(support::eventually(async || waiting(&world).await.0 == 0).await);

	// Each has an end of its own, and gets its turn when another one has gone.
	let mut burst = JoinSet::new();
	for n in 0..60 {
		let request = send();
		burst.spawn(async move {
			tokio::time::sleep(std::time::Duration::from_millis(20 * n)).await;
			assert_eq!(request.await.status(), StatusCode::SERVICE_UNAVAILABLE);
		});
	}
	let most = most_waiting(&world, async { drop(burst.join_all().await) }).await;
	assert_eq!(most, 1, "connections that wait for one App's row");
	// The last one began just before its end.
	tokio::time::sleep(std::time::Duration::from_millis(500)).await;
	assert_eq!(
		waiting(&world).await.0,
		0,
		"connections that outlast their time"
	);
	assert_eq!(budget(&world, &app).await.1, 1);
	// Neither does an App leave more behind that hangs up. What it sent counts.
	let most = most_waiting(&world, hang_up((0..12).map(|_| send()))).await;
	assert_eq!(most, 1, "connections that wait after their App hung up");
	stuck.rollback().await.unwrap();
	assert!(support::eventually(async || budget(&world, &app).await.1 == 13).await);

	// Nothing waits to tell an App that its window is used up.
	arrange_budget(&world, &app, Some(Utc::now()), 120).await;
	let stuck = turn_off().await;
	assert_eq!(send().await.status(), StatusCode::TOO_MANY_REQUESTS);
	stuck.rollback().await.unwrap();
	arrange_budget(&world, &app, Some(Utc::now()), 1).await;

	let owner = turn_off().await;
	let request = tokio::spawn(send());
	assert!(support::eventually(async || waiting(&world).await.0 == 1).await);
	owner.commit().await.unwrap();
	assert_eq!(request.await.unwrap().status(), StatusCode::UNAUTHORIZED);
	assert_eq!(budget(&world, &app).await.1, 1);
	arrange_budget(&world, &app, Some(Utc::now()), 120).await;
	assert_eq!(send().await.status(), StatusCode::UNAUTHORIZED);
}

/// Drops `request` the `waits`th time that it has to wait for something, and
/// says whether it came to that.
async fn give_up<T>(request: impl Future<Output = T>, waits: usize) -> bool {
	let mut request = std::pin::pin!(request);
	let mut waited = 0;
	std::future::poll_fn(|context| {
		if request.as_mut().poll(context).is_ready() {
			return Poll::Ready(false);
		}
		waited += 1;
		if waited == waits {
			Poll::Ready(true)
		} else {
			Poll::Pending
		}
	})
	.await
}

/// A request to a route that settles nothing for the App.
struct Ask {
	key: String,
	path: String,
	body: String,
	/// The answer when nothing is in its way.
	works: StatusCode,
}

impl Ask {
	async fn send(&self, server: Router) -> Response {
		post_on(server, &self.path, self.key.clone(), self.body.clone()).await
	}
}

/// Exchanges a code, opens a verification request and collects a receipt with
/// its code, each for an App of its own.
async fn other_asks(world: &World) -> [Ask; 3] {
	let owner = world.person("asker@example.test").await;
	let person = world.person("answerer@example.test").await;
	let sys = world.db.system("decline a verification request");
	let request = json!({
		"kind": "photo",
		"check": "captureOnly",
		"shareEvidence": false,
		"redirectUri": URI,
		"expiresInSeconds": 600,
	});
	let ask = |app: VerilyAppCreated, path: &str, body: &Value, works| Ask {
		key: app.api_key_once,
		path: path.to_owned(),
		body: body.to_string(),
		works,
	};
	let links = register(world, &owner, "links").await;
	let code = grant(world, &person, &links).await;
	let opens = register(world, &owner, "opens").await;
	let collects = register(world, &owner, "collects").await;
	let opened = post(world, &collects, REQUESTS, &request).await;
	assert_eq!(opened.status(), StatusCode::CREATED);
	let mut declined = VerificationRequestRow::query().one(&sys).await.unwrap();
	declined.status = "declined".into();
	declined.code_hash = Some(sha256_hex(b"walk"));
	declined.code_expires_at = Some(declined.expires_at);
	declined.save(&sys).await.unwrap();
	let receipt = format!("{REQUESTS}/{}/receipt", declined.id);
	[
		ask(links, EXCHANGE, &code, StatusCode::OK),
		ask(opens, REQUESTS, &request, StatusCode::CREATED),
		ask(collects, &receipt, &json!({"code": "walk"}), StatusCode::OK),
	]
}

/// How many links were made, link codes used, verification requests opened and
/// receipt codes used.
async fn kept(world: &World) -> [u64; 4] {
	let sys = world.db.system("see what an App's requests have changed");
	let links = VerilyAppLinkRow::query().count(&sys);
	let codes = VerilyAppLinkCodeRow::query()
		.filter(|row| row.exchanged_at.is_not_null())
		.count(&sys);
	let requests = VerificationRequestRow::query().count(&sys);
	let receipts = VerificationRequestRow::query()
		.filter(|row| row.code_used_at.is_not_null())
		.count(&sys);
	let (links, codes, requests, receipts) = tokio::join!(links, codes, requests, receipts);
	[links, codes, requests, receipts].map(Result::unwrap)
}

/// Locks what each of [`other_asks`] writes or points to.
async fn hold_rows(world: &World) -> leptoskit_db::Tx {
	let sys = world.db.system("hold the rows that an App's requests need");
	let tx = sys.begin().await.unwrap();
	for table in [
		"verily_app_link_codes",
		"verily_apps",
		"verification_requests",
	] {
		let sql = format!("SELECT id FROM {table} FOR UPDATE");
		tx.execute(Statement::new(sql, Vec::new())).await.unwrap();
	}
	tx
}

/// A server with one connection, so that whoever asks for that next gets
/// whatever a request left on it.
async fn one_connection(world: &World) -> (Db, Router) {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let one = PoolOptions { max_connections: 1 };
	let one = Db::connect_with(&url, one).await.unwrap();
	(one.clone(), router(one, world.backend.clone()))
}

/// A request can be given up at any moment, by its App or at a time limit, and
/// its connection isn't left in the middle of a transaction then. The next write
/// on it would report success, and be lost.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_given_up_test with PostGIS"]
async fn postgres_a_request_given_up_at_any_moment_loses_no_later_write() {
	let world = support::world_on(empty_postgres("verily_app_given_up_test").await);
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let confirm = Ask {
		key: app.api_key_once.clone(),
		path: CONFIRM.to_owned(),
		body: event(&subject).to_string(),
		works: StatusCode::ACCEPTED,
	};

	for ask in other_asks(&world).await.iter().chain([&confirm]) {
		let mut waits = 0;
		loop {
			waits += 1;
			// A new connection has prepared nothing yet, so each request waits
			// equally often.
			let (one, server) = one_connection(&world).await;
			let given_up = give_up(ask.send(server), waits).await;
			let name = format!("hiker {waits}");
			VerilyAppRow::update()
				.filter(|row| row.id.eq(partner_app(&app)))
				.set(|row| row.name, name.clone())
				.run(&one.system("write after a request was given up"))
				.await
				.unwrap();
			// Everybody else sees it.
			let saved = VerilyAppRow::get(&world.db, partner_app(&app))
				.await
				.unwrap();
			assert_eq!(saved.name, name, "lost a write after {}", ask.path);
			if !given_up {
				break;
			}
		}
		// An exchange is one step. The others were given up in both of theirs: while
		// the key was checked, or the budget charged, and while they settled.
		let steps = if ask.path == EXCHANGE { 1 } else { 2 };
		assert!(waits > steps, "{} was given up {waits} times", ask.path);
	}
	let server = router(world.db.clone(), world.backend.clone());
	let answer = read(confirm.send(server).await, confirm.works).await;
	assert_eq!(answer["status"], "duplicate");
}

/// An App hears in time that it can send its request again, and that's true:
/// nothing of the first one happens after that, and its code still works.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_in_time_test with PostGIS"]
async fn postgres_a_request_that_is_held_up_ends_in_its_time_and_changes_nothing() {
	let world = support::world_on(empty_postgres("verily_app_in_time_test").await);
	let asks = other_asks(&world).await;
	let before = kept(&world).await;
	let mut servers = Vec::new();
	for _ in &asks {
		servers.push(one_connection(&world).await);
	}
	let send = async || {
		let sent = asks
			.iter()
			.zip(&servers)
			.map(|(ask, (_, server))| ask.send(server.clone()));
		let sent = futures_util::future::join_all(sent);
		let answers = tokio::time::timeout(std::time::Duration::from_secs(20), sent).await;
		answers.expect("a request waits for the database for ever")
	};
	let held_up = async || {
		for (answer, ask) in send().await.iter().zip(&asks) {
			let status = answer.status();
			assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{}", ask.path);
		}
	};
	let nothing_changes = async || {
		for (one, _) in &servers {
			for _ in 0..5 {
				one.begin().await.unwrap().rollback().await.unwrap();
			}
		}
		assert_eq!(kept(&world).await, before);
	};

	// None gets a connection until its time is over.
	let mut held = Vec::new();
	for (one, _) in &servers {
		held.push(one.begin().await.unwrap());
	}
	held_up().await;
	for connection in held {
		connection.rollback().await.unwrap();
	}
	nothing_changes().await;

	// Each waits for a row that it writes or points to.
	let all_wait = async || {
		let all = support::eventually(async || waiting(&world).await.0 == 3).await;
		assert!(all, "requests that don't wait for a row");
	};
	let rows = hold_rows(&world).await;
	tokio::join!(held_up(), all_wait());
	let all_end = support::eventually(async || waiting(&world).await.0 == 0).await;
	assert!(all_end, "connections that outlast their time");
	rows.rollback().await.unwrap();
	nothing_changes().await;

	// Now it gets the row just before its end, and there's no time left for a
	// commit that takes longer than usual.
	let sys = world.db.system("make a commit slow");
	sys.run_script(
		"CREATE FUNCTION wait() RETURNS trigger LANGUAGE plpgsql AS
		 $$ BEGIN PERFORM pg_sleep(0.3); RETURN NULL; END $$;
		 CREATE CONSTRAINT TRIGGER wait AFTER UPDATE ON verily_app_link_codes
		 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION wait();
		 CREATE CONSTRAINT TRIGGER wait AFTER INSERT OR UPDATE ON verification_requests
		 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION wait();",
	)
	.await
	.unwrap();
	let rows = hold_rows(&world).await;
	tokio::join!(held_up(), async {
		all_wait().await;
		tokio::time::sleep(std::time::Duration::from_millis(9_800)).await;
		rows.rollback().await.unwrap();
	});
	nothing_changes().await;
	for (answer, ask) in send().await.iter().zip(&asks) {
		assert_eq!(answer.status(), ask.works, "{}", ask.path);
	}
}

/// An App can ask for several things at the same moment, on any number of
/// servers, and what loses to another one is tried again. On one server they take
/// turns, so an App that hangs up and asks again leaves one connection waiting.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_turns_test with PostGIS"]
async fn postgres_an_app_asks_at_once_and_waits_on_one_connection() {
	let world = support::world_on(empty_postgres("verily_app_turns_test").await);
	let asks = other_asks(&world).await;
	// Requests that come together would all record the use of their key, and wait
	// for each other then. Nobody records it again a moment later.
	VerilyAppKeyRow::update()
		.set(|row| row.last_used_at, Some(Utc::now()))
		.run(&world.db.system("say that every key was just used"))
		.await
		.unwrap();
	let [_, open, _] = &asks;
	let server = || router(world.db.clone(), world.backend.clone());
	let burst = futures_util::future::join_all((0..16).map(|_| open.send(server()))).await;
	for answer in burst {
		assert_eq!(answer.status(), open.works);
	}

	let rows = hold_rows(&world).await;
	for (others, ask) in (0..).zip(&asks) {
		// Two Apps can share a queue, and then they'd wait on one connection too.
		let server = server();
		let again = hang_up((0..8).map(|_| ask.send(server.clone())));
		let most = most_waiting(&world, again).await;
		assert_eq!(most, others + 1, "connections after {}", ask.path);
	}
	rows.rollback().await.unwrap();
}

/// A request doesn't wait until the use of its key is recorded. The record waits
/// for the key's row, but only for a moment, and is lost then.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_key_use_test with PostGIS"]
async fn postgres_a_keys_use_is_recorded_in_a_moment_or_not_at_all() {
	let world = support::world_on(empty_postgres("verily_app_key_use_test").await);
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sys = world.db.system("hold a key's row");
	let used = async || {
		let key = VerilyAppKeyRow::query().one(&sys).await.unwrap();
		key.last_used_at.is_some()
	};
	let wrong = json!({"code": "walk", "redirectUri": URI});

	let other = sys.begin().await.unwrap();
	other
		.execute(Statement::new(
			"SELECT id FROM verily_app_keys FOR UPDATE",
			Vec::new(),
		))
		.await
		.unwrap();
	invalid(exchange(&world, &app, &wrong).await).await;
	assert!(support::eventually(async || waiting(&world).await.0 == 1).await);
	assert!(support::eventually(async || waiting(&world).await.0 == 0).await);
	other.rollback().await.unwrap();
	assert!(!used().await);
	invalid(exchange(&world, &app, &wrong).await).await;
	assert!(support::eventually(used).await);
}

/// A pull check and somebody else's decision about the same attempt both finish,
/// because each has the attempt for itself before it stores anything that points
/// to it. Two that share it would each wait until the other lets go of it.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_pull_order_test with PostGIS"]
async fn postgres_a_pull_check_locks_its_attempt_before_it_writes() {
	let world = support::world_on(empty_postgres("verily_app_pull_order_test").await);
	let ExpiredPull { walker, opened, .. } = expired_pull(&world).await;
	let sys = world.db.system("decide about an attempt");
	let other = sys.begin().await.unwrap();
	let sql = |text: &str| Statement::new(text, Vec::new());
	// What a stored proof takes, and then what every decision does.
	let share = sql("SELECT id FROM attempts FOR KEY SHARE");
	other.execute(share).await.unwrap();
	let decide = async {
		assert!(support::eventually(async || waiting(&world).await.0 == 1).await);
		let lock = "SELECT a.id FROM attempts a JOIN actions act ON act.id = a.action_id FOR \
		            UPDATE OF a, act";
		other.execute(sql(lock)).await.unwrap();
		other.commit().await.unwrap();
	};
	let sweep = verily_backend::jobs::run_pull_check_sweep(&world.db, &world.backend);
	let (swept, ()) = tokio::join!(sweep, decide);
	assert_eq!(swept.unwrap(), 1);
	assert_eq!(
		world.call(&walker.identity, status(&opened)).await.unwrap(),
		Some(("hiker".into(), AppProofPhase::Expired))
	);
}

/// Everybody that an App confirms at once is confirmed, an event that comes
/// several times counts once, and the owner can change the App meanwhile.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_bursts_test with PostGIS"]
async fn postgres_confirms_everybody_that_an_app_sends_at_once() {
	const PEOPLE: usize = 16;
	const REPEATS: usize = 8;
	let world = support::world_on(empty_postgres("verily_app_bursts_test").await);
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let mut events = Vec::new();
	for n in 0..=PEOPLE {
		let person = world.person(&format!("walker-{n}@example.test")).await;
		let subject = link(&world, &person, &app, &format!("member-{n}")).await;
		begin(&world, &person, &action).await;
		let mut body = event(&subject);
		body["eventId"] = json!(format!("evt:walk-{n}"));
		events.push(body.to_string());
	}
	// The last one's event comes several times.
	let last = events[PEOPLE].clone();
	events.extend(vec![last; REPEATS - 1]);

	let server = router(world.db.clone(), world.backend.clone());
	let mut requests = JoinSet::new();
	for body in events {
		requests.spawn(confirm_on(server.clone(), app.api_key_once.clone(), body));
	}
	// The owner's change is refused when it loses too often to the budget, and
	// they save it again.
	let app_id = app.app.id.clone();
	let rename = async {
		let input = UpdateApp {
			app_id: app_id.clone(),
			name: "walker".into(),
			webhook_url: None,
			active: true,
		};
		while let Err(error) = world.call(&owner.identity, input.clone()).await {
			assert!(error.is_contended(), "{error:?}");
		}
	};
	let rotate = async {
		let input = RotateAppKey {
			app_id: app_id.clone(),
		};
		while let Err(error) = world.call(&owner.identity, input.clone()).await {
			assert!(error.is_contended(), "{error:?}");
		}
	};
	let (answers, (), ()) = tokio::join!(requests.join_all(), rename, rotate);
	let mut told = std::collections::BTreeMap::<String, usize>::new();
	for answer in answers {
		let status = answer.status();
		assert!(status.is_success(), "{status}");
		let answer = read(answer, status).await;
		*told
			.entry(answer["status"].as_str().unwrap().to_owned())
			.or_default() += 1;
	}
	let expected = [
		("accepted".to_owned(), PEOPLE + 1),
		("duplicate".to_owned(), REPEATS - 1),
	];
	assert_eq!(told, expected.into());
	let sys = world.db.system("count what an App confirmed");
	let stored = VerilyAppConfirmationRow::query().count(&sys).await.unwrap();
	assert_eq!(stored, (PEOPLE + 1) as u64);
	// The action's publishing spent two.
	let spent = i64::try_from(2 + PEOPLE + REPEATS).unwrap();
	assert_eq!(budget(&world, &app).await.1, spent);

	// A deadlock ends in another try, so no answer shows it. A connection has
	// reported all of its own once it has ended.
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let after = Db::connect(&url).await.unwrap();
	let after = after.system("count the deadlocks");
	for (sql, expected) in [
		(
			"SELECT bool_and(pg_terminate_backend(pid, 30000)) FROM pg_stat_activity WHERE datname = \
			 current_database() AND backend_type = 'client backend' AND pid <> pg_backend_pid()",
			leptoskit_db::Value::Bool(true),
		),
		(
			"SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
			leptoskit_db::Value::Int(0),
		),
	] {
		let rows = after.fetch(Statement::new(sql, Vec::new())).await.unwrap();
		assert_eq!(rows, [[expected]]);
	}
}

/// Two confirmations for one action can't each hold a lock that the other needs,
/// because each waits for the action before it writes anything that points to it.
/// It waits a bounded time, in the database too, and the App can then send the
/// same event again.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_lock_order_test with PostGIS"]
async fn postgres_a_confirmation_locks_its_action_before_it_writes() {
	let world = support::world_on(empty_postgres("verily_app_lock_order_test").await);
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject).to_string();
	let server = router(world.db.clone(), world.backend.clone());
	let send = || confirm_on(server.clone(), app.api_key_once.clone(), body.clone());

	let sys = world.db.system("hold an action's row");
	let other = sys.begin().await.unwrap();
	other
		.execute(Statement::new(
			"SELECT id FROM actions FOR UPDATE",
			Vec::new(),
		))
		.await
		.unwrap();
	let request = tokio::spawn(send());
	assert!(support::eventually(async || waiting(&world).await.0 == 1).await);
	assert_eq!(waiting(&world).await, (1, 0));
	// The App's other requests end the same way. This one is on another server.
	let path = format!("/api/v1/actions/{action}/pause");
	let revision = json!({"expectedRevision": 2});
	let busy = StatusCode::SERVICE_UNAVAILABLE;
	let both = async { tokio::join!(request, write_action(&world, &app, &path, &revision, busy)) };
	let answers = tokio::time::timeout(std::time::Duration::from_secs(60), both).await;
	let (answer, _) = answers.expect("a request waits for its action for ever");
	assert_eq!(answer.unwrap().status(), busy);
	// When the first one ends, the second moves up and waits again. In between, it
	// waits for nothing, and it would still pause the action if the row got free.
	assert!(support::eventually(async || in_transaction(&world).await == 1).await);
	other.rollback().await.unwrap();
	let answer = read(send().await, StatusCode::ACCEPTED).await;
	assert_eq!(answer["status"], "accepted");
}

/// A confirmation that is given up keeps its turn, so the App's others don't
/// start to wait beside it. Its transaction ends soon after its time, although
/// it waited for two rows, each for less than that.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_left_behind_test with PostGIS"]
async fn postgres_a_confirmation_that_is_given_up_ends_in_its_time() {
	let world = support::world_on(empty_postgres("verily_app_left_behind_test").await);
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject).to_string();
	let server = router(world.db.clone(), world.backend.clone());
	let send = || confirm_on(server.clone(), app.api_key_once.clone(), body.clone());

	let sys = world.db.system("hold the rows that a confirmation needs");
	let hold = async |table: &str| {
		let tx = sys.begin().await.unwrap();
		let sql = format!("SELECT id FROM {table} FOR UPDATE");
		tx.execute(Statement::new(sql, Vec::new())).await.unwrap();
		tx
	};
	let after = |seconds| tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
	// The last one that hangs up ends a second later at most.
	let (later, end) = (after(6), after(11));
	let first = hold("actions").await;
	let most = most_waiting(&world, hang_up((0..8).map(|_| send()))).await;
	assert_eq!(most, 1, "connections that wait after their App hung up");
	tokio::time::sleep_until(later).await;
	// Storing the confirmation needs the App, which nobody held before.
	let second = hold("verily_apps").await;
	first.rollback().await.unwrap();
	assert!(support::eventually(async || waiting(&world).await == (1, 1)).await);
	tokio::time::sleep_until(end).await;
	assert_eq!(
		waiting(&world).await.0,
		0,
		"connections that outlast their time"
	);
	second.rollback().await.unwrap();
	let answer = read(send().await, StatusCode::ACCEPTED).await;
	assert_eq!(answer["status"], "accepted");
}

/// Confirms on a server with one connection, and takes that away after `steps`
/// uses of it until the App has heard that nothing happened. Returns how often
/// it was charged and confirmed something by then, unless it was done before.
async fn confirm_without_a_connection(
	world: &World,
	app: &VerilyAppCreated,
	body: &str,
	steps: usize,
) -> Option<(i64, u64)> {
	let kept = async || {
		let stored = VerilyAppConfirmationRow::query()
			.filter(|row| row.app_id.eq(partner_app(app)))
			.count(&world.db.system("see what an App has confirmed"))
			.await
			.unwrap();
		(budget(world, app).await.1, stored)
	};
	let pause = || tokio::time::sleep(std::time::Duration::from_millis(50));
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let one = PoolOptions { max_connections: 1 };
	let one = Db::connect_with(&url, one).await.unwrap();
	let server = router(one.clone(), world.backend.clone());
	let mut held = one.begin().await.unwrap();
	let (charged, stored) = kept().await;
	let key = app.api_key_once.clone();
	let request = tokio::spawn(confirm_on(server, key, body.to_owned()));
	for _ in 0..steps {
		// The request waits for the connection by now, and gets it first.
		pause().await;
		let (next, given) = tokio::join!(one.begin(), held.rollback());
		given.unwrap();
		held = next.unwrap();
	}
	pause().await;
	if request.is_finished() {
		read(request.await.unwrap(), StatusCode::ACCEPTED).await;
		return None;
	}
	let before = kept().await;
	let answer = request.await.unwrap();
	assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE, "{steps}");
	held.rollback().await.unwrap();
	// Whatever still waited for the connection gets it before each of these.
	for _ in 0..5 {
		pause().await;
		one.begin().await.unwrap().rollback().await.unwrap();
	}
	assert_eq!(kept().await, before, "changed after its time, {steps}");
	Some((before.0 - charged, before.1 - stored))
}

/// A connection can come free for a request when its time is over, and then
/// nothing is charged or stored any more: its App has heard that it has to send
/// it again.
#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_app_late_connection_test with PostGIS"]
async fn postgres_a_request_that_gets_a_connection_after_its_time_changes_nothing() {
	let world = support::world_on(empty_postgres("verily_app_late_connection_test").await);
	let person = world.person("walker@example.test").await;
	let mut requests = Vec::new();
	for steps in 0..12 {
		let owner = world.person(&format!("owner-{steps}@example.test")).await;
		let app = register(&world, &owner, &format!("hiker-{steps}")).await;
		let action = publish(&world, &app).await;
		let subject = link(&world, &person, &app, "member").await;
		begin(&world, &person, &action).await;
		requests.push((steps, app, event(&subject).to_string()));
	}
	let ends = futures_util::future::join_all(
		requests
			.iter()
			.map(|(steps, app, body)| confirm_without_a_connection(&world, app, body, *steps)),
	)
	.await;
	// They lost it before they were charged, between that and settling, and never.
	for end in [Some((0, 0)), Some((1, 0)), None] {
		assert!(ends.contains(&end), "{ends:?}");
	}
}

/// A request whose key still works when its headers arrive, and not once its
/// body has.
fn revoked_meanwhile(
	world: &World,
	app: &VerilyAppCreated,
	path: &str,
	body: &Value,
) -> Request<Body> {
	let db = world.db.system("revoke a key while a body arrives");
	let text = body.to_string();
	let mut request = signed(app, "POST", path, "");
	*request.body_mut() = Body::from_stream(futures_util::stream::once(async move {
		let mut key = VerilyAppKeyRow::query().one(&db).await.unwrap();
		key.revoked_at = Some(Utc::now());
		key.save(&db).await.unwrap();
		Ok::<_, std::io::Error>(text)
	}));
	request
}

#[tokio::test]
async fn a_key_revoked_while_the_body_arrives_redeems_no_code() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let body = grant(&world, &owner, &app).await;
	let request = revoked_meanwhile(&world, &app, EXCHANGE, &body);
	undecided(send(&world, request).await, StatusCode::UNAUTHORIZED).await;
	let code = VerilyAppLinkCodeRow::query().one(&world.db).await.unwrap();
	assert_eq!(code.exchanged_at, None);
}

#[tokio::test]
async fn a_key_revoked_while_the_body_arrives_confirms_nothing_and_still_counts() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let before = budget(&world, &app).await.1;
	let request = revoked_meanwhile(&world, &app, CONFIRM, &event(&subject));
	undecided(send(&world, request).await, StatusCode::UNAUTHORIZED).await;
	assert_eq!(budget(&world, &app).await.1, before + 1);
	let sys = world.db.system("count what an App confirmed");
	let stored = VerilyAppConfirmationRow::query().count(&sys).await.unwrap();
	assert_eq!(stored, 0);
}

#[tokio::test]
async fn an_unauthenticated_delivery_cannot_spend_the_app_budget() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let mut app = register(&world, &owner, "hiker").await;
	app.api_key_once = format!("vly_{}", "A".repeat(22));
	let refused = deliver_raw(&world, &app, "{}".to_owned(), "1").await;
	assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(budget(&world, &app).await, (None, 0));
}

#[tokio::test]
async fn a_clock_that_reads_before_the_window_start_cannot_reopen_it() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	// A server whose clock stepped back sees a window that has not started.
	let ahead = Utc::now() + chrono::Duration::minutes(5);
	arrange_budget(&world, &app, Some(ahead), 120).await;
	let limited = deliver_raw(
		&world,
		&app,
		"{}".to_owned(),
		&Utc::now().timestamp().to_string(),
	)
	.await;
	assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
	// The stored start is kept, so the wait counts to it rather than to a
	// window the clock would open again.
	assert!(retry_after(&limited) > 300);
	let (started, count) = budget(&world, &app).await;
	assert_eq!(count, 120);
	assert_eq!(started.map(|at| at.timestamp()), Some(ahead.timestamp()));
}

#[tokio::test]
async fn an_expired_window_opens_a_fresh_one() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let expired = Utc::now() - chrono::Duration::seconds(61);
	arrange_budget(&world, &app, Some(expired), 120).await;
	assert_eq!(
		deliver_raw(
			&world,
			&app,
			"{}".to_owned(),
			&Utc::now().timestamp().to_string(),
		)
		.await
		.status(),
		StatusCode::UNPROCESSABLE_ENTITY
	);
	let (started, count) = budget(&world, &app).await;
	assert_eq!(count, 1);
	assert!(started.is_some_and(|at| at.timestamp() > expired.timestamp()));
}

#[tokio::test]
async fn a_settlement_the_server_must_retry_spends_exactly_one_slot() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	begin(&world, &person, &action).await;
	let body = event(&link(&world, &person, &app, "member").await);
	// Creating and publishing the action spent slots of the same budget.
	arrange_budget(&world, &app, None, 0).await;
	world
		.db
		.run_script(
			"CREATE TRIGGER fail_settle BEFORE UPDATE ON attempts
		 BEGIN SELECT RAISE(ABORT, 'settlement unavailable'); END;",
		)
		.await
		.unwrap();
	// Settlement fails and rolls back, but the slot was already committed, so
	// a retry of the same delivery cannot spend a second one.
	undecided(
		deliver(&world, &app, &body).await,
		StatusCode::INTERNAL_SERVER_ERROR,
	)
	.await;
	assert_eq!(budget(&world, &app).await.1, 1);
	world
		.db
		.run_script("DROP TRIGGER fail_settle")
		.await
		.unwrap();
	let accepted = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(accepted["status"], "accepted");
	assert_eq!(budget(&world, &app).await.1, 2);
}
#[tokio::test]
async fn a_successful_event_id_binds_its_fields_before_any_lookup() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let opened = begin(&world, &person, &action).await;
	let body = event(&subject);
	read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	let sys = world.db.system("inspect the confirmation payload binding");
	assert_fingerprints(&world, &body).await;
	// A field that would otherwise read as an unknown action is still the
	// same event id with other fields.
	let mut changed = body.clone();
	changed["action"] = json!("unknown-action");
	assert_eq!(
		deliver(&world, &app, &changed).await.status(),
		StatusCode::CONFLICT
	);
	// A rejection never replaces the success, and nothing else was recorded.
	assert_eq!(
		VerilyAppConfirmationReceiptRow::query()
			.count(&sys)
			.await
			.unwrap(),
		0
	);
	assert_eq!(
		VerilyAppConfirmationRow::query().count(&sys).await.unwrap(),
		1
	);
	assert_eq!(Evidence::query().count(&sys).await.unwrap(), 1);
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 1);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
	assert_eq!(
		verily_backend::Attempt::get(&sys, Id::from_uuid(opened.attempt_id.parse().unwrap()))
			.await
			.unwrap()
			.status,
		"verified"
	);
}

/// Checks what the one accepted event left behind to know its retry by. Rows
/// that are already stored have to match, so neither format can change.
async fn assert_fingerprints(world: &World, body: &Value) {
	let sys = world.db.system("read an event's fingerprints");
	let row = VerilyAppConfirmationRow::query().one(&sys).await.unwrap();
	let proof = Evidence::query().one(&sys).await.unwrap();
	let field = |name: &str| body[name].as_str().unwrap_or_default();
	let (id, action, subject) = (field("eventId"), field("action"), field("subject"));
	let link = VerilyAppLinkRow::query()
		.filter(|l| l.app_id.eq(row.app_id) & l.subject.eq(Some(subject.to_owned())))
		.one(&sys)
		.await
		.unwrap();
	let at = chrono::DateTime::parse_from_rfc3339(field("occurredAt"))
		.unwrap()
		.timestamp_micros();
	let attempt = field("attempt");
	assert_eq!(
		row.payload_digest.unwrap(),
		sha256_hex(
			format!("verily:confirmation-event:v1:{action}:{subject}:{at}:{attempt}:{id}")
				.as_bytes()
		)
	);
	let named = !attempt.is_empty();
	assert_eq!(
		proof.sha256_digest.unwrap(),
		sha256_hex(
			format!(
				"verily:confirmation:{}:{}:{}:{}:event:{action}:{subject}:{at}:{named}:{id}",
				row.id, link.id, proof.attempt_id, proof.requirement_key
			)
			.as_bytes()
		)
	);
}

/// Apps once had a second, undocumented way to confirm, with other fields and
/// fewer checks, that could also say no after the fact.
#[tokio::test]
async fn the_old_request_form_is_refused_and_changes_nothing() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let opened = begin(&world, &person, &action).await;
	let sys = world.db.system("inspect a refused confirmation");
	let attempt = async || {
		let id = Id::from_uuid(opened.attempt_id.parse().unwrap());
		let row = Attempt::get(&sys, id).await.unwrap();
		(row.status, row.updated_at)
	};
	let before = attempt().await;
	assert_eq!(before.0, "collecting_evidence");
	// Creating and publishing the action spent slots of the same budget.
	arrange_budget(&world, &app, None, 0).await;
	let mut spent = 0;
	for verified in [true, false] {
		for named in [None, Some(&opened.attempt_id)] {
			let mut body = json!({
				"actionId": action,
				"externalUserId": "member",
				"idempotencyKey": "walk-1",
				"verified": verified,
			});
			if let Some(id) = named {
				body["attempt"] = json!(id);
			}
			for sent in [None, Some(Utc::now().timestamp())] {
				let answer = post_at(&world, &app, sent, CONFIRM, &body).await;
				let status = StatusCode::UNPROCESSABLE_ENTITY;
				let message = refusal(answer, status, "invalid_field", None).await;
				assert!(message.contains("only: eventId, action, "), "{message}");
				spent += 1;
				assert_eq!(budget(&world, &app).await.1, spent);
			}
		}
	}
	assert_nothing_recorded(&world).await;
	assert_eq!(attempt().await, before);
	// Its key was never taken, so an event may use it.
	let mut body = event(&subject);
	body["eventId"] = json!("walk-1");
	let accepted = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(accepted["status"], "accepted");
}

/// No answer kept, no proof, no decision, and nobody counted.
async fn assert_nothing_recorded(world: &World) {
	let sys = world.db.system("look for traces of a refused confirmation");
	let confirmations = VerilyAppConfirmationRow::query().count(&sys).await.unwrap();
	let receipts = VerilyAppConfirmationReceiptRow::query()
		.count(&sys)
		.await
		.unwrap();
	let evidence = Evidence::query().count(&sys).await.unwrap();
	let decisions = EvidenceDecision::query().count(&sys).await.unwrap();
	let action = ActionRow::query().one(&sys).await.unwrap();
	assert_eq!(
		(
			confirmations,
			receipts,
			evidence,
			decisions,
			action.verified_completions
		),
		(0, 0, 0, 0, 0)
	);
}

/// A confirmation stored before its fields were fingerprinted has no
/// `payload_digest`, and neither has one that came in the old request form.
#[tokio::test]
async fn an_event_id_from_before_the_fingerprints_never_settles_twice() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject);
	read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	let sys = world.db.system("age a confirmation");
	VerilyAppConfirmationRow::update()
		.filter(|r| r.payload_digest.is_not_null())
		.set(|r| r.payload_digest, None::<String>)
		.run(&sys)
		.await
		.unwrap();
	let conflict = async |body: &Value| {
		let answer = read(deliver(&world, &app, body).await, StatusCode::CONFLICT).await;
		assert_eq!(answer["error"], "event_conflict");
	};

	// The proof of an event still tells its retry from another event.
	let replay = read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(replay["status"], "duplicate");
	let mut later = body.clone();
	later["occurredAt"] = json!(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
	conflict(&later).await;

	// The old form bound its proof to less, so no event is ever its retry,
	// whether the App had said yes or no.
	let row = VerilyAppConfirmationRow::query().one(&sys).await.unwrap();
	let link = VerilyAppLinkRow::query().one(&sys).await.unwrap();
	let proof = Evidence::query().one(&sys).await.unwrap();
	let digest = sha256_hex(
		format!(
			"verily:confirmation:{}:{}:{}:{}",
			row.id, link.id, proof.attempt_id, proof.requirement_key
		)
		.as_bytes(),
	);
	Evidence::update()
		.filter(|e| e.id.eq(proof.id))
		.set(|e| e.sha256_digest, Some(digest))
		.run(&sys)
		.await
		.unwrap();
	let mut stranger = body.clone();
	stranger["subject"] = json!("vls_ZYXWVUTSRQPONMLKJIHGFE");
	for verified in [true, false] {
		VerilyAppConfirmationRow::update()
			.filter(|r| r.id.eq(row.id))
			.set(|r| r.verified, verified)
			.run(&sys)
			.await
			.unwrap();
		conflict(&body).await;
		// The id is taken, so this answer isn't kept for it.
		for _ in 0..2 {
			let unknown = read(
				deliver(&world, &app, &stranger).await,
				StatusCode::NOT_FOUND,
			)
			.await;
			assert_eq!(unknown["error"], "unknown_subject");
			assert_eq!(unknown["duplicate"], false);
		}
	}
	assert!(
		!VerilyAppConfirmationReceiptRow::query()
			.exists(&sys)
			.await
			.unwrap()
	);
	assert_eq!(
		VerilyAppConfirmationRow::query().count(&sys).await.unwrap(),
		1
	);
	assert_eq!(Evidence::query().count(&sys).await.unwrap(), 1);
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 1);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
}

#[tokio::test]
async fn an_app_cannot_confirm_its_own_creator() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &owner, &app, "member").await;
	let opened = begin(&world, &owner, &action).await;
	undecided(
		deliver(&world, &app, &event(&subject)).await,
		StatusCode::NOT_FOUND,
	)
	.await;
	assert_nothing_recorded(&world).await;
	let sys = world.db.system("read the creator's own attempt");
	let id = Id::from_uuid(opened.attempt_id.parse().unwrap());
	assert_eq!(
		Attempt::get(&sys, id).await.unwrap().status,
		"collecting_evidence"
	);
}

#[tokio::test]
async fn a_revoked_key_cannot_confirm_and_the_next_one_can() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let mut app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject);
	let next = RotateAppKey {
		app_id: app.app.id.clone(),
	};
	let next = world.call(&owner.identity, next).await.unwrap();
	let revoke = RevokeAppKey {
		app_id: app.app.id.clone(),
		key_id: app.app.keys[0].id.clone(),
	};
	world.call(&owner.identity, revoke).await.unwrap();
	undecided(deliver(&world, &app, &body).await, StatusCode::UNAUTHORIZED).await;
	assert_nothing_recorded(&world).await;
	app.api_key_once = next.api_key_once;
	read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
}

#[tokio::test]
async fn events_that_arrive_together_complete_an_attempt_once() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = event(&subject);
	let mut other = body.clone();
	other["eventId"] = json!("evt:walk-2");
	let (first, retry, other) = tokio::join!(
		deliver(&world, &app, &body),
		deliver(&world, &app, &body),
		deliver(&world, &app, &other)
	);
	let mut accepted = 0;
	for answer in [first, retry, other] {
		let status = answer.status();
		let answer = read(answer, status).await;
		match status {
			StatusCode::ACCEPTED if answer["status"] == "accepted" => accepted += 1,
			StatusCode::ACCEPTED => assert_eq!(answer["status"], "duplicate"),
			_ => assert_eq!(answer["error"], "action_unavailable"),
		}
	}
	assert_eq!(accepted, 1);
	let sys = world.db.system("count what the events settled");
	assert_eq!(
		VerilyAppConfirmationRow::query().count(&sys).await.unwrap(),
		1
	);
	assert_eq!(Evidence::query().count(&sys).await.unwrap(), 1);
	assert_eq!(EvidenceDecision::query().count(&sys).await.unwrap(), 1);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
}

/// Only the answer to a pull check can come later.
#[tokio::test]
async fn an_event_that_nobody_asked_for_has_to_arrive_while_the_action_is_open() {
	for (end, code, error) in [
		("closed", StatusCode::CONFLICT, "action_unavailable"),
		(
			"paused",
			StatusCode::UNPROCESSABLE_ENTITY,
			"occurred_outside_window",
		),
	] {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let walker = world.person("walker@example.test").await;
		let app = register(&world, &owner, "hiker").await;
		let action = publish(&world, &app).await;
		let subject = link(&world, &walker, &app, "member").await;
		begin(&world, &walker, &action).await;
		let happened = event(&subject);
		let sys = world.db.system("end an action in a test");
		let mut row = ActionRow::query().one(&sys).await.unwrap();
		if end == "closed" {
			row.closes_at = Some(Utc::now() + chrono::Duration::milliseconds(2));
		} else {
			row.status = "paused".into();
		}
		row.save(&sys).await.unwrap();
		tokio::time::sleep(std::time::Duration::from_millis(10)).await;
		let answer = read(deliver(&world, &app, &happened).await, code).await;
		assert_eq!(answer["error"], error, "{end}");
		assert!(!Evidence::query().exists(&sys).await.unwrap(), "{end}");
	}
}

#[tokio::test]
async fn events_never_complete_an_action_more_often_than_it_allows() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let sys = world.db.system("leave room for one person");
	let mut full = ActionRow::query().one(&sys).await.unwrap();
	full.max_verified_completions = Some(1);
	full.save(&sys).await.unwrap();
	let mut events = Vec::new();
	for name in ["first", "second"] {
		let person = world.person(&format!("{name}@example.test")).await;
		let subject = link(&world, &person, &app, name).await;
		begin(&world, &person, &action).await;
		let mut body = event(&subject);
		body["eventId"] = json!(format!("evt:{name}"));
		events.push(body);
	}
	let (first, second) = tokio::join!(
		deliver(&world, &app, &events[0]),
		deliver(&world, &app, &events[1])
	);
	let (won, lost) = if first.status() == StatusCode::ACCEPTED {
		(first, second)
	} else {
		(second, first)
	};
	let won = read(won, StatusCode::ACCEPTED).await;
	assert_eq!(won["attemptStatus"], "verified");
	// The first one completed the action, so it's no longer open.
	let lost = read(lost, StatusCode::UNPROCESSABLE_ENTITY).await;
	assert_eq!(lost["error"], "occurred_outside_window");
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
	assert_eq!(
		Attempt::query()
			.filter(|a| a.status.eq("verified"))
			.count(&sys)
			.await
			.unwrap(),
		1
	);
	assert_eq!(Evidence::query().count(&sys).await.unwrap(), 1);
}

/// A proof belongs to the link that it came through. So an App that sends an old
/// event again hears nothing about a link that has changed since.
#[tokio::test]
async fn an_accepted_event_is_repeated_only_while_its_link_stays_as_it_was() {
	for links_again in [false, true] {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let person = world.person("walker@example.test").await;
		let app = register(&world, &owner, "hiker").await;
		let action = publish(&world, &app).await;
		begin(&world, &person, &action).await;
		let linked = async || {
			let code = grant(&world, &person, &app).await;
			let link = read(exchange(&world, &app, &code).await, StatusCode::OK).await;
			link["subject"].as_str().unwrap().to_owned()
		};
		let subject = linked().await;
		let event = event(&subject);
		for status in ["accepted", "duplicate"] {
			let answer = deliver(&world, &app, &event).await;
			assert_eq!(read(answer, StatusCode::ACCEPTED).await["status"], status);
		}

		if links_again {
			let revoke = RevokeAppLink {
				app_id: app.app.id.clone(),
			};
			world.call(&person.identity, revoke).await.unwrap();
			let gone = deliver(&world, &app, &event).await;
			let gone = read(gone, StatusCode::NOT_FOUND).await;
			assert_eq!(gone["error"], "unknown_subject");
			// Verily forgot the old subject.
			assert_ne!(linked().await, subject);
		} else {
			// The App gives the same link its own id for the person.
			assert_eq!(link(&world, &person, &app, "member").await, subject);
		}
		let (status, error) = if links_again {
			(StatusCode::NOT_FOUND, "unknown_subject")
		} else {
			(StatusCode::CONFLICT, "event_conflict")
		};
		let changed = deliver(&world, &app, &event).await;
		assert_eq!(read(changed, status).await["error"], error);

		let sys = world.db.system("read the attempt");
		let attempt = Attempt::query().one(&sys).await.unwrap();
		assert_eq!(attempt.status, "verified");
	}
}

#[tokio::test]
async fn concurrent_payloads_for_one_event_id_settle_on_one_durable_answer() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let opened = begin(&world, &person, &action).await;
	let subject = link(&world, &person, &app, "member").await;
	let valid = event(&subject);
	let mut unknown = valid.clone();
	unknown["subject"] = json!("vls_ZYXWVUTSRQPONMLKJIHGFE");
	// Both deliveries carry the same authenticated event id but different
	// fields, so exactly one of them may decide it.
	let (a, b) = tokio::join!(
		deliver(&world, &app, &valid),
		deliver(&world, &app, &unknown)
	);
	let (winner, loser, valid_won) = match (a.status(), b.status()) {
		(StatusCode::CONFLICT, status) if status != StatusCode::CONFLICT => (b, a, false),
		(status, StatusCode::CONFLICT) if status != StatusCode::CONFLICT => (a, b, true),
		(a, b) => panic!("one delivery must lose the race: {a} and {b}"),
	};
	assert_eq!(loser.status(), StatusCode::CONFLICT);
	let conflict = read(loser, StatusCode::CONFLICT).await;
	assert_eq!(conflict["eventId"], "evt:walk-1");
	assert_eq!(conflict["error"], "event_conflict");
	if valid_won {
		let accepted = read(winner, StatusCode::ACCEPTED).await;
		assert_eq!(accepted["status"], "accepted");
		assert_eq!(accepted["attemptStatus"], "verified");
	} else {
		let rejected = read(winner, StatusCode::NOT_FOUND).await;
		assert_eq!(rejected["error"], "unknown_subject");
		assert_eq!(rejected["duplicate"], false);
	}
	// The losing payload is a conflict every time, and the winner replays.
	let losing = if valid_won { &unknown } else { &valid };
	for _ in 0..2 {
		assert_eq!(
			deliver(&world, &app, losing).await.status(),
			StatusCode::CONFLICT
		);
	}
	let winning = if valid_won { &valid } else { &unknown };
	if valid_won {
		let replay = read(deliver(&world, &app, winning).await, StatusCode::ACCEPTED).await;
		assert_eq!(replay["status"], "duplicate");
	} else {
		let replay = read(deliver(&world, &app, winning).await, StatusCode::NOT_FOUND).await;
		assert_eq!(replay["error"], "unknown_subject");
		assert_eq!(replay["duplicate"], true);
	}
	let sys = world.db.system("inspect the concurrent event id outcome");
	let confirmation = VerilyAppConfirmationRow::query().count(&sys).await.unwrap();
	let receipt = VerilyAppConfirmationReceiptRow::query()
		.count(&sys)
		.await
		.unwrap();
	let evidence = Evidence::query().count(&sys).await.unwrap();
	let decision = EvidenceDecision::query().count(&sys).await.unwrap();
	let completions = ActionRow::query()
		.one(&sys)
		.await
		.unwrap()
		.verified_completions;
	if valid_won {
		assert_eq!(
			(confirmation, receipt, evidence, decision, completions),
			(1, 0, 1, 1, 1)
		);
		assert_eq!(
			verily_backend::Attempt::get(&sys, Id::from_uuid(opened.attempt_id.parse().unwrap()))
				.await
				.unwrap()
				.status,
			"verified"
		);
	} else {
		assert_eq!(
			(confirmation, receipt, evidence, decision, completions),
			(0, 1, 0, 0, 0)
		);
		assert_eq!(
			verily_backend::Attempt::get(&sys, Id::from_uuid(opened.attempt_id.parse().unwrap()))
				.await
				.unwrap()
				.status,
			"collecting_evidence"
		);
		assert_eq!(
			VerilyAppConfirmationReceiptRow::query()
				.one(&sys)
				.await
				.unwrap()
				.rejection_code,
			"unknown_subject"
		);
	}
}

#[tokio::test]
async fn a_safety_hold_rolls_back_the_delivery_and_the_event_id_stays_unused() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	let subject = link(&world, &person, &app, "member").await;
	let opened = begin(&world, &person, &action).await;
	let sys = world.db.system("hold the participant's partner proof");
	let mut hold = verily_backend::schema::NewModerationCaseRow {
		reporter_id: owner.account(),
		owner_id: None,
		target_kind: "attempt".into(),
		target_id: opened.attempt_id.clone(),
		reason: "unsafe_location".into(),
		holds_on_report: false,
		status: "held".into(),
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	let body = event(&subject);
	// A safety hold is not a business rejection: nothing is recorded, and the
	// App can send the same event id again.
	undecided(deliver(&world, &app, &body).await, StatusCode::CONFLICT).await;
	assert_eq!(
		VerilyAppConfirmationReceiptRow::query()
			.count(&sys)
			.await
			.unwrap(),
		0
	);
	assert!(
		!VerilyAppConfirmationRow::query()
			.exists(&sys)
			.await
			.unwrap()
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	assert!(!EvidenceDecision::query().exists(&sys).await.unwrap());
	hold.status = "cleared".into();
	hold.save(&sys).await.unwrap();
	read(deliver(&world, &app, &body).await, StatusCode::ACCEPTED).await;
	assert_eq!(
		VerilyAppConfirmationReceiptRow::query()
			.count(&sys)
			.await
			.unwrap(),
		0
	);
	assert_eq!(
		VerilyAppConfirmationRow::query().count(&sys).await.unwrap(),
		1
	);
	assert_eq!(
		ActionRow::query()
			.one(&sys)
			.await
			.unwrap()
			.verified_completions,
		1
	);
}

const ACTIONS: &str = "/api/v1/actions";
const REQUESTS: &str = "/api/v1/verification-requests";
/// No App has an action or a request with this id.
const NOBODYS: &str = "0198bc26-4be5-7ca0-94d2-000000000a01";
/// What a test sends that no answer may repeat.
const SECRET: &str = "zebra";

/// Every route that takes a key, with a body it can read. A read has none.
fn routes() -> Vec<(&'static str, String, Value)> {
	let revision = json!({"expectedRevision": 1});
	let request = json!({
		"kind": "video",
		"check": "captureOnly",
		"shareEvidence": false,
		"redirectUri": URI,
		"expiresInSeconds": 600,
	});
	vec![
		("POST", CONFIRM.into(), event("vls_ABCDEFGHIJKLMNOPQRSTUV")),
		("POST", ACTIONS.into(), json!({"actionKey": "walk"})),
		(
			"POST",
			format!("{ACTIONS}/{NOBODYS}/publish"),
			revision.clone(),
		),
		("POST", format!("{ACTIONS}/{NOBODYS}/pause"), revision),
		(
			"POST",
			EXCHANGE.into(),
			json!({"code": "walk", "redirectUri": URI}),
		),
		("POST", REQUESTS.into(), request),
		(
			"POST",
			format!("{REQUESTS}/{NOBODYS}/receipt"),
			json!({"code": "walk"}),
		),
		("GET", format!("{ACTIONS}?actionKey=walk"), Value::Null),
		("GET", format!("{ACTIONS}/{NOBODYS}"), Value::Null),
	]
}

fn signed(app: &VerilyAppCreated, method: &str, path: &str, body: &str) -> Request<Body> {
	Request::builder()
		.method(method)
		.uri(path)
		.header("authorization", format!("Bearer {}", app.api_key_once))
		.header("content-type", "application/json")
		.header("verily-timestamp", Utc::now().timestamp())
		.body(Body::from(body.to_owned()))
		.unwrap()
}

async fn send(world: &World, request: Request<Body>) -> Response {
	let server = router(world.db.clone(), world.backend.clone());
	server.oneshot(request).await.unwrap()
}

/// Three keys that worked once: one is revoked, one's App is, and one's owner
/// closed their account.
async fn dead_keys(world: &World) -> [String; 3] {
	let owner = world.person("owner@example.test").await;
	let revoked = register(world, &owner, "first").await;
	let revoke = RevokeAppKey {
		app_id: revoked.app.id.clone(),
		key_id: revoked.app.keys[0].id.clone(),
	};
	world.call(&owner.identity, revoke).await.unwrap();
	let off = register(world, &owner, "second").await;
	let turn_off = UpdateApp {
		app_id: off.app.id.clone(),
		name: "second".into(),
		webhook_url: None,
		active: false,
	};
	world.call(&owner.identity, turn_off).await.unwrap();
	let leaver = world.person("leaver@example.test").await;
	let left = register(world, &leaver, "third").await;
	let close = verily_app::ops::CloseAccount {
		confirmation: "DELETE".into(),
	};
	world.call(&leaver.identity, close).await.unwrap();
	[revoked, off, left].map(|app| format!("Bearer {}", app.api_key_once))
}

/// What is wrong with a request.
enum Fault<'a> {
	Header(&'a str, Option<&'a str>),
	Body(&'a str),
	/// The body breaks off after this, for example at a wrong chunk.
	Broken(&'a str),
}

#[tokio::test]
async fn every_route_refuses_the_same_fault_in_the_same_words() {
	use Fault::Body as Sends;
	use Fault::Broken as Breaks;
	use Fault::Header as Has;
	let world = world().await;
	let owner = world.person("maker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let [revoked_key, revoked_app, closed_owner] = dead_keys(&world).await;
	let now = Utc::now().timestamp();
	let [early, late] = [now - 310, now + 310].map(|at| at.to_string());
	let large = format!("{{}}{}", " ".repeat(16 * 1024));
	let key = (StatusCode::UNAUTHORIZED, "invalid_credentials");
	let clock = (StatusCode::UNAUTHORIZED, "invalid_timestamp");
	let media = (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type");
	let size = (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large");
	let json = (StatusCode::UNPROCESSABLE_ENTITY, "invalid_json");
	for (name, (status, code), fault) in [
		("no key", key, Has("authorization", None)),
		("wrong key", key, Has("authorization", Some("Bearer zebra"))),
		("no bearer", key, Has("authorization", Some("Basic zebra"))),
		("revoked key", key, Has("authorization", Some(&revoked_key))),
		("revoked App", key, Has("authorization", Some(&revoked_app))),
		(
			"closed owner",
			key,
			Has("authorization", Some(&closed_owner)),
		),
		("no timestamp", clock, Has("verily-timestamp", None)),
		("early", clock, Has("verily-timestamp", Some(&early))),
		("late", clock, Has("verily-timestamp", Some(&late))),
		("no time", clock, Has("verily-timestamp", Some(SECRET))),
		("no type", media, Has("content-type", None)),
		(
			"another type",
			media,
			Has("content-type", Some("text/plain")),
		),
		(
			"a type that isn't one",
			media,
			Has("content-type", Some("application/foo/bar+json")),
		),
		("too large", size, Sends(&large)),
		("empty", json, Sends("")),
		("not JSON", json, Sends(SECRET)),
		("a list", json, Sends(r#"["zebra"]"#)),
		("null", json, Sends("null")),
		("more after it", json, Sends("{}zebra")),
		("cut off", json, Sends(r#"{"zebra":1"#)),
		("broken", json, Breaks(r#"{"zebra":1"#)),
		("broken after it", json, Breaks("{}")),
		("too large and broken", size, Breaks(&large)),
	] {
		let mut words = std::collections::BTreeSet::new();
		for (method, path, body) in routes() {
			// A read takes no body, so nothing about one is wrong.
			if method == "GET" && !["authorization", "verily-timestamp"].contains(&header(&fault)) {
				continue;
			}
			let mut request = signed(&app, method, &path, &body.to_string());
			match fault {
				Has(header, None) => drop(request.headers_mut().remove(header)),
				Has(header, Some(value)) => {
					let name = header.parse::<HeaderName>().unwrap();
					request.headers_mut().insert(name, value.parse().unwrap());
				}
				Sends(body) => *request.body_mut() = Body::from(body.to_owned()),
				Breaks(body) => {
					let broken = Err(std::io::Error::other(SECRET));
					let pieces = stream::iter([Ok(body.to_owned()), broken]);
					*request.body_mut() = Body::from_stream(pieces);
				}
			}
			let response = send(&world, request).await;
			assert_eq!(response.status(), status, "{name} {method} {path}");
			words.insert(refusal(response, status, code, None).await);
		}
		assert_eq!(words.len(), 1, "{name}: {words:?}");
		assert!(!words.first().unwrap().contains(SECRET), "{words:?}");
	}
}

fn header<'a>(fault: &Fault<'a>) -> &'a str {
	match fault {
		Fault::Header(name, _) => name,
		Fault::Body(_) | Fault::Broken(_) => "",
	}
}

#[tokio::test]
async fn a_wrong_field_is_named_with_its_rule_and_never_repeated() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let status = StatusCode::UNPROCESSABLE_ENTITY;
	let refused = async |path: &str, body: &Value, field| {
		let request = signed(&app, "POST", path, &body.to_string());
		let message = refusal(send(&world, request).await, status, "invalid_field", field).await;
		assert!(!message.contains(SECRET), "{message}");
		message
	};
	let routes = routes();
	let writes = routes.iter().filter(|(method, ..)| *method == "POST");
	for (_, path, body) in writes {
		let mut body = body.clone();
		body[SECRET] = json!(SECRET);
		let message = refused(path, &body, None).await;
		for (field, _) in body.as_object().unwrap() {
			assert!(field == SECRET || message.contains(field), "{message}");
		}
	}

	let long = json!(SECRET.repeat(26));
	let receipt = format!("{REQUESTS}/{NOBODYS}/receipt");
	for (path, field, value, rule) in [
		(
			CONFIRM,
			"eventId",
			json!("zebra 1"),
			"must be 1 to 128 letters",
		),
		(CONFIRM, "eventId", json!(1), "must be 1 to 128 letters"),
		(CONFIRM, "eventId", Value::Null, "is required."),
		(
			CONFIRM,
			"action",
			json!("Zebra"),
			"must be 3 to 64 lowercase",
		),
		(
			CONFIRM,
			"subject",
			json!(SECRET),
			"must be vls_ and 22 letters",
		),
		(CONFIRM, "occurredAt", json!(SECRET), "must be an RFC 3339"),
		(CONFIRM, "attempt", json!(SECRET), "must be an attempt's id"),
		(CONFIRM, "attempt", Value::Null, "must be an attempt's id"),
		(
			ACTIONS,
			"actionKey",
			json!("Zebra"),
			"must be 3 to 64 lowercase",
		),
		(EXCHANGE, "code", json!([SECRET]), "must be text."),
		(EXCHANGE, "code", Value::Null, "is required."),
		(EXCHANGE, "redirectUri", json!(true), "must be text."),
		(
			EXCHANGE,
			"externalUserId",
			long,
			"must be 1 to 128 characters",
		),
		(
			EXCHANGE,
			"externalUserId",
			json!("zebra\n"),
			"must be 1 to 128 characters",
		),
		(
			EXCHANGE,
			"externalUserId",
			Value::Null,
			"must be 1 to 128 characters",
		),
		(REQUESTS, "kind", json!(SECRET), "must be video, photo"),
		(REQUESTS, "state", Value::Null, "is null."),
		(&receipt, "code", json!([SECRET]), "must be a receipt code."),
	] {
		let mut body = routes
			.iter()
			.find(|route| route.1 == path)
			.unwrap()
			.2
			.clone();
		body[field] = value;
		// Verification requests name the field in a property of its own too.
		let property = path.starts_with(REQUESTS).then_some(field);
		let message = refused(path, &body, property).await;
		let named = message.starts_with(&format!("{field} {rule}"));
		assert!(named, "{path} {field}: {message}");
	}
	let mut body = routes[5].2.clone();
	body.as_object_mut().unwrap().remove("kind");
	assert_eq!(
		refused(REQUESTS, &body, Some("kind")).await,
		"kind is required."
	);
}

#[tokio::test]
async fn an_id_that_cannot_be_one_is_not_found() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	for (method, path, body) in routes() {
		for id in ["walk", "%FF"] {
			if path.contains(NOBODYS) {
				let path = path.replace(NOBODYS, id);
				let request = signed(&app, method, &path, &body.to_string());
				let answer = send(&world, request).await;
				refusal(answer, StatusCode::NOT_FOUND, "not_found", None).await;
			}
		}
	}
}

#[tokio::test]
async fn only_a_body_sent_as_json_redeems_a_code() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let sent_as = |media: &str, body: &Value| {
		let mut request = signed(&app, "POST", EXCHANGE, &body.to_string());
		request
			.headers_mut()
			.insert("content-type", media.parse().unwrap());
		send(&world, request)
	};
	let body = grant(&world, &owner, &app).await;
	for media in [
		"",
		"json",
		"text/json",
		"application/",
		"application/xml",
		"application/jsonp",
		"application/foo/json",
		"application/foo/bar+json",
		"application/foo bar+json",
		"application/json, text/plain",
	] {
		let (status, code) = (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type");
		refusal(sent_as(media, &body).await, status, code, None).await;
	}
	// None of them spent it.
	read(sent_as("application/json", &body).await, StatusCode::OK).await;
	for media in [
		"Application/JSON; charset=utf-8",
		"application/vnd.example.v1+json",
	] {
		let body = grant(&world, &owner, &app).await;
		read(sent_as(media, &body).await, StatusCode::OK).await;
	}
}

/// Who holds a code that isn't theirs, or that is spent, learns nothing about it.
#[tokio::test]
async fn a_code_that_cannot_be_redeemed_never_says_why() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("reader@example.test").await;
	let left = world.person("left@example.test").await;
	let app = register(&world, &owner, "first").await;
	let other = register(&world, &owner, "second").await;
	let foreign = grant(&world, &person, &other).await;
	let gone = grant(&world, &left, &app).await;
	let info = leptoskit_auth::RequestInfo::default();
	world.auth.disable(left.account(), &info).await.unwrap();
	let used = grant(&world, &person, &app).await;
	read(exchange(&world, &app, &used).await, StatusCode::OK).await;
	let expired = grant(&world, &owner, &app).await;
	VerilyAppLinkCodeRow::update()
		.filter(|row| row.account_id.eq(owner.account()))
		.set(|row| row.expires_at, Utc::now())
		.run(&world.db)
		.await
		.unwrap();
	let good = grant(&world, &person, &app).await;
	let changed = |field: &str, value: &str| {
		let mut body = good.clone();
		body[field] = json!(value);
		body
	};
	let mut answers = Vec::new();
	for body in [
		changed("code", "wrong"),
		changed("code", ""),
		used,
		expired,
		foreign,
		gone,
		changed("redirectUri", "https://partner.example/elsewhere"),
		changed("redirectUri", ""),
	] {
		let response = exchange(&world, &app, &body).await;
		let (head, body) = response.into_parts();
		let bytes = to_bytes(body, 8192).await.unwrap();
		answers.push((head.status, head.headers, bytes));
	}
	assert_eq!(answers[0].0, StatusCode::BAD_REQUEST);
	assert!(
		answers.iter().all(|answer| *answer == answers[0]),
		"{answers:?}"
	);
	// None of them used up a code that was good.
	read(exchange(&world, &app, &good).await, StatusCode::OK).await;
}

#[tokio::test]
async fn a_fault_of_verilys_own_says_so_and_nothing_else() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let (busy, failed) = (
		StatusCode::SERVICE_UNAVAILABLE,
		StatusCode::INTERNAL_SERVER_ERROR,
	);
	let hide = async |table: &str| {
		let sql = format!("ALTER TABLE {table} RENAME TO private_{table}");
		world.db.run_script(&sql).await.unwrap();
	};
	let mut words = std::collections::BTreeSet::new();
	// The key still works, and then the request can't be answered.
	for (table, route) in [
		("verily_app_link_codes", 4),
		("verily_app_redirect_uris", 5),
		("verification_requests", 6),
		("verily_app_keys", 0),
	] {
		hide(table).await;
		let (method, path, body) = &routes()[route];
		let request = signed(&app, method, path, &body.to_string());
		let answer = send(&world, request).await;
		words.insert(refusal(answer, failed, "internal_error", None).await);
	}
	// The listener is gone after this, so a connection is refused at once.
	let port = {
		let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		free.local_addr().unwrap().port()
	};
	let nowhere = format!("postgres://127.0.0.1:{port}/verily?sslmode=disable");
	let nowhere = Db::connect(&nowhere).await.unwrap();
	let mut again = std::collections::BTreeSet::new();
	for (method, path, body) in routes() {
		let request = || signed(&app, method, &path, &body.to_string());
		let answer = send(&world, request()).await;
		words.insert(refusal(answer, failed, "internal_error", None).await);
		let server = router(nowhere.clone(), world.backend.clone());
		let limit = std::time::Duration::from_secs(20);
		let answer = tokio::time::timeout(limit, server.oneshot(request()))
			.await
			.unwrap()
			.unwrap();
		again.insert(refusal(answer, busy, "unavailable", None).await);
	}
	assert_eq!((words.len(), again.len()), (1, 1), "{words:?} {again:?}");
	assert!(!words.first().unwrap().contains("private"), "{words:?}");
}

/// The document lists no answer that these routes never give.
#[test]
fn every_answer_in_the_document_is_one_that_a_route_gives() {
	openapi::every_answer_is_given_by(&[
		every_route_refuses_the_same_fault_in_the_same_words,
		a_fault_of_verilys_own_says_so_and_nothing_else,
		a_wrong_field_is_named_with_its_rule_and_never_repeated,
		a_clock_that_reads_before_the_window_start_cannot_reopen_it,
		an_owner_sees_what_became_of_each_confirmation_but_not_of_whom,
		an_answer_about_an_attempt_says_when_it_happened_in_that_attempts_time,
		only_the_bound_partner_can_answer_a_waiting_pull_for_the_exact_attempt,
		a_code_that_cannot_be_redeemed_never_says_why,
		a_safety_hold_rolls_back_the_delivery_and_the_event_id_stays_unused,
		ambiguous_or_disabled_accounts_cannot_supply_partner_proof,
	]);
}
