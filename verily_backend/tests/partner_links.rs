//! Partner account links through the consent RPCs and the real HTTP router.

mod support;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::response::Response;
use leptoskit_db::Connection as _;
use leptoskit_db::Id;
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
use support::world;
use tower::ServiceExt as _;
use verily_api::ActionAvailability;
use verily_api::AppProofPhase;
use verily_api::AttemptOpened;
use verily_api::AttemptStatus;
use verily_api::ProofKind;
use verily_api::VerilyAppCreated;
use verily_app::ops::AddAppRedirectUri;
use verily_app::ops::AppProofStatus;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::CreateApp;
use verily_app::ops::DecideAppLink;
use verily_app::ops::DescribeAppLink;
use verily_app::ops::GetAction;
use verily_app::ops::ListMyApps;
use verily_app::ops::ListReviewQueue;
use verily_app::ops::RemoveAppRedirectUri;
use verily_app::ops::RequestAppVerification;
use verily_app::ops::ReviewAttempt;
use verily_app::ops::RevokeAppKey;
use verily_app::ops::RotateAppKey;
use verily_app::ops::RotateAppWebhookSecret;
use verily_app::ops::UpdateApp;
use verily_app::ops::{
	CancelVerificationRequest, GetVerificationRequest, ReturnVerificationRequest,
	StartVerificationRequest,
};
use verily_backend::partner_http::ReceiptSigner;
use verily_backend::partner_http::router;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::Evidence;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::NewAccountClosureRow;
use verily_backend::schema::NewEvidence;
use verily_backend::schema::NewVerificationRequestRow;
use verily_backend::schema::NewVerilyAppLinkRow;
use verily_backend::schema::VerificationRequestRow;
use verily_backend::schema::VerilyAppConfirmationReceiptRow;
use verily_backend::schema::VerilyAppConfirmationRow;
use verily_backend::schema::VerilyAppLinkCodeRow;
use verily_backend::schema::VerilyAppLinkRow;
use verily_backend::schema::VerilyAppPullCheckRow;
use verily_backend::schema::VerilyAppRedirectUriRow;
use verily_backend::schema::VerilyAppRow;
use verily_backend::schema::{NewAttempt, NewVerilyAppRedirectUriRow};
use verily_backend::serve::AbuseGate;

const URI: &str = "https://Partner.example:443/link?keep=%2f";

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
	post(world, app, "/api/v1/links/exchange", body).await
}

async fn post(world: &World, app: &VerilyAppCreated, path: &str, body: &Value) -> Response {
	router(world.db.clone(), world.backend.clone())
		.oneshot(
			Request::post(path)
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
	assert_eq!(
		read(response, StatusCode::BAD_REQUEST).await,
		json!({"error":"invalid_grant"})
	);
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
	let rotate = RotateAppWebhookSecret { app_id: id.clone() };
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
		("externalUserId", Value::Null),
		("externalUserId", json!("  ")),
		("externalUserId", json!("a".repeat(129))),
		("unexpected", json!(true)),
	] {
		let mut wrong = body.clone();
		wrong[field] = value;
		invalid(exchange(&world, &app, &wrong).await).await;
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
				StatusCode::FORBIDDEN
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
				StatusCode::BAD_REQUEST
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
async fn signed_receipts_use_the_link_or_explicit_subject_and_withhold_legacy_account_ids() {
	let world = world().await;
	world.seed().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "receipt").await;
	let other = register(&world, &owner, "elsewhere").await;
	let body = grant(&world, &owner, &app).await;
	let linked = read(exchange(&world, &app, &body).await, StatusCode::OK).await;
	let action = ActionRow::query().first(&world.db).await.unwrap().unwrap();
	let legacy = ReceiptSigner::development().sign_jws(&json!({"sub":owner.account().to_string()}));
	for (partner, external, cached, expected) in [
		(&app, None, None, Some(linked["subject"].as_str().unwrap())),
		(&other, None, None, None),
		(&app, Some("member_99"), None, Some("member_99")),
		(&app, None, Some(legacy.clone()), None),
	] {
		let request = NewVerificationRequestRow {
			app_id: Id::from_uuid(partner.app.id.parse().unwrap()),
			action_id: action.id,
			participant_id: Some(owner.account()),
			attempt_id: None,
			external_subject: external.map(str::to_owned),
			callback_url: None,
			status: "verified".into(),
			receipt_jws: cached.clone(),
			expires_at: Utc::now() + chrono::Duration::minutes(5),
		}
		.insert(&world.db)
		.await
		.unwrap();
		let fetch = || {
			router(world.db.clone(), world.backend.clone()).oneshot(
				Request::get(format!(
					"/api/v1/verification-requests/{}/receipt",
					request.id
				))
				.header("authorization", format!("Bearer {}", partner.api_key_once))
				.body(Body::empty())
				.unwrap(),
			)
		};
		let response = fetch().await.unwrap();
		if cached.is_some() {
			assert_eq!(response.status(), StatusCode::CONFLICT);
			assert_eq!(
				VerificationRequestRow::get(&world.db, request.id)
					.await
					.unwrap()
					.receipt_jws,
				cached
			);
			continue;
		}
		let reply = read(response, StatusCode::OK).await;
		let payload = reply["receipt"]
			.as_str()
			.unwrap()
			.split('.')
			.nth(1)
			.unwrap();
		let claims: Value =
			serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
		assert_eq!(claims.get("sub"), expected.map(Value::from).as_ref());
		assert!(!claims.to_string().contains(&owner.account().to_string()));
		assert_eq!(read(fetch().await.unwrap(), StatusCode::OK).await, reply);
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
	for state in [String::new(), "a".repeat(257), "a\n".into(), "☀".into()] {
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

async fn open_request(world: &World, owner: &Person) -> VerificationRequestRow {
	world.seed().await;
	let app = register(world, owner, "request").await;
	let action = ActionRow::query().first(&world.db).await.unwrap().unwrap();
	NewVerificationRequestRow {
		app_id: Id::from_uuid(app.app.id.parse().unwrap()),
		action_id: action.id,
		participant_id: None,
		attempt_id: None,
		external_subject: None,
		callback_url: Some(URI.into()),
		status: "open".into(),
		receipt_jws: None,
		expires_at: Utc::now() + chrono::Duration::minutes(5),
	}
	.insert(&world.db)
	.await
	.unwrap()
}

#[tokio::test]
async fn an_open_link_grants_a_preview_and_one_claim_only() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let first = world.person("first@example.test").await;
	let second = world.person("second@example.test").await;
	let request = open_request(&world, &owner).await;
	let get = || GetVerificationRequest {
		request_id: request.id.to_string(),
	};
	let start = || StartVerificationRequest {
		request_id: request.id.to_string(),
	};
	let cancel = || CancelVerificationRequest {
		request_id: request.id.to_string(),
	};
	assert_unauthorized(world.call(&world.anonymous(), get()).await);
	assert_unauthorized(world.call(&world.anonymous(), start()).await);
	assert_unauthorized(world.call(&world.anonymous(), cancel()).await);
	assert_invalid(
		world
			.call(
				&first.identity,
				GetVerificationRequest {
					request_id: "invalid".into(),
				},
			)
			.await,
		"invalidRequest",
	);
	let preview = world.call(&first.identity, get()).await.unwrap();
	assert_eq!(preview.app_name, "request");
	assert_eq!(preview.action_id, request.action_id.to_string());
	assert!(preview.callback_url.is_none());
	assert!(preview.receipt_jws.is_none());
	assert!(!preview.is_participant);
	assert!(preview.can_return);
	assert_ne!(preview.proofs.len(), 0);
	assert_ne!(preview.place_name.len(), 0);
	assert_forbidden(world.call(&first.identity, cancel()).await, "forbidden");
	let decline = || ReturnVerificationRequest {
		request_id: request.id.to_string(),
		declined: true,
	};
	assert_unauthorized(world.call(&world.anonymous(), decline()).await);
	let reply = world.call(&first.identity, decline()).await.unwrap();
	assert_eq!(reply.redirect_to, format!("{URI}&status=declined"));
	assert_eq!(world.call(&second.identity, get()).await.unwrap(), preview);

	let (a, b) = tokio::join!(
		world.call(&first.identity, start()),
		world.call(&second.identity, start())
	);
	let (winner, other) = match (a, b) {
		(Ok(_), Err(_)) => (first, second),
		(Err(_), Ok(_)) => (second, first),
		results => panic!("expected one claim: {results:?}"),
	};
	assert_conflict(
		world.call(&other.identity, start()).await,
		"requestUnavailable",
	);
	assert_not_found(world.call(&other.identity, get()).await);
	assert_conflict(
		world.call(&other.identity, decline()).await,
		"requestUnavailable",
	);
	let resumed = world.call(&winner.identity, start()).await.unwrap();
	assert!(resumed.is_participant && resumed.can_return);
	assert_eq!(resumed.status, "in_progress");
	assert_forbidden(world.call(&other.identity, cancel()).await, "forbidden");
	assert_not_found(world.call(&owner.identity, get()).await);
	assert_forbidden(world.call(&owner.identity, cancel()).await, "forbidden");
	let view = world.call(&winner.identity, get()).await.unwrap();
	assert_eq!(view, resumed);
	assert_eq!(view.callback_url, request.callback_url);
	assert!(!format!("{view:?}").contains(URI));
	assert_eq!(
		world.call(&winner.identity, cancel()).await.unwrap().status,
		"cancelled"
	);
	assert_conflict(
		world.call(&winner.identity, start()).await,
		"requestUnavailable",
	);
	assert_forbidden(world.call(&owner.identity, cancel()).await, "forbidden");
	assert_not_found(world.call(&other.identity, get()).await);
	let back = ReturnVerificationRequest {
		request_id: request.id.to_string(),
		declined: false,
	};
	assert_eq!(
		world
			.call(&winner.identity, back)
			.await
			.unwrap()
			.redirect_to,
		format!("{URI}&status=cancelled")
	);
}

#[tokio::test]
async fn request_creation_requires_exact_safe_registration_for_the_calling_app() {
	let world = world().await;
	world.seed().await;
	let owner = world.person("owner@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let other = register(&world, &owner, "other").await;
	let action = ActionRow::query().first(&world.db).await.unwrap().unwrap();
	let post = |uri: &str| {
		router(world.db.clone(), world.backend.clone()).oneshot(
			Request::post("/api/v1/verification-requests")
				.header("authorization", format!("Bearer {}", app.api_key_once))
				.header("content-type", "application/json")
				.body(Body::from(
					json!({"actionId": action.id.to_string(), "callbackUrl": uri}).to_string(),
				))
				.unwrap(),
		)
	};
	for (partner, uri) in [
		(&other, "https://elsewhere.example/cb"),
		(&app, "https://partner.example/cb?%73tatus=verified"),
		(&app, "https://partner.example/cb#here"),
		(&app, "https://127.0.0.1/cb"),
		(&app, "javascript:alert(1)"),
		(&app, "com.example.app://return"),
		(&app, "https://partner.example/cb?request_id=other"),
		(&app, "https://partner.example:8443/cb"),
		(&app, "https://verily.fun/r/other"),
	] {
		// Even a legacy registration must pass the current return policy.
		NewVerilyAppRedirectUriRow {
			app_id: Id::from_uuid(partner.app.id.parse().unwrap()),
			uri: uri.into(),
		}
		.insert(&world.db)
		.await
		.unwrap();
		assert_eq!(post(uri).await.unwrap().status(), StatusCode::BAD_REQUEST);
	}
	assert_eq!(
		post(&URI.replace("%2f", "%2F")).await.unwrap().status(),
		StatusCode::BAD_REQUEST
	);
	assert!(
		!VerificationRequestRow::query()
			.exists(&world.db)
			.await
			.unwrap()
	);
	assert_eq!(post(URI).await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn pending_submission_is_visible_only_to_the_claimant_and_returns_no_receipt() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let participant = world.person("participant@example.test").await;
	let request = open_request(&world, &owner).await;
	let get = || GetVerificationRequest {
		request_id: request.id.to_string(),
	};
	world
		.call(
			&participant.identity,
			StartVerificationRequest {
				request_id: request.id.to_string(),
			},
		)
		.await
		.unwrap();
	NewAttempt {
		action_id: request.action_id,
		participant_id: participant.account(),
		period_key: "once".into(),
		idempotency_key: "awaiting-review".into(),
		status: "pending_review".into(),
		verification_score: None,
		rejection_code: None,
		reward_outcome: None,
		submitted_at: Some(Utc::now()),
		verified_at: None,
	}
	.insert(&world.db.system("seed pending partner submission"))
	.await
	.unwrap();
	let waiting = world.call(&participant.identity, get()).await.unwrap();
	assert_eq!(waiting.status, "pending_review");
	assert!(waiting.receipt_jws.is_none());
	assert_not_found(world.call(&owner.identity, get()).await);
	assert_conflict(
		world
			.call(
				&participant.identity,
				CancelVerificationRequest {
					request_id: request.id.to_string(),
				},
			)
			.await,
		"requestUnavailable",
	);
	let reply = world
		.call(
			&participant.identity,
			ReturnVerificationRequest {
				request_id: request.id.to_string(),
				declined: false,
			},
		)
		.await
		.unwrap();
	assert_eq!(reply.redirect_to, format!("{URI}&status=pending"));
}

#[tokio::test]
async fn participant_return_rechecks_registration_and_never_carries_a_receipt_or_subject() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let participant = world.person("participant@example.test").await;
	let other = world.person("other@example.test").await;
	let mut request = open_request(&world, &owner).await;
	let id = request.id.to_string();
	let back = || ReturnVerificationRequest {
		request_id: id.clone(),
		declined: false,
	};
	request.participant_id = Some(participant.account());
	request.status = "in_progress".into();
	request.external_subject = Some("private-subject".into());
	request.save(&world.db).await.unwrap();
	assert_conflict(
		world.call(&participant.identity, back()).await,
		"requestUnavailable",
	);
	request.status = "verified".into();
	request.receipt_jws =
		Some(ReceiptSigner::development().sign_jws(&json!({"status":"verified"})));
	request.save(&world.db).await.unwrap();
	for bystander in [&owner, &other] {
		assert_conflict(
			world.call(&bystander.identity, back()).await,
			"requestUnavailable",
		);
	}
	let reply = world.call(&participant.identity, back()).await.unwrap();
	assert_eq!(reply.redirect_to, format!("{URI}&status=verified"));
	assert!(!format!("{reply:?}").contains(URI));
	VerilyAppRedirectUriRow::query()
		.first(&world.db)
		.await
		.unwrap()
		.unwrap()
		.delete(&world.db)
		.await
		.unwrap();
	support::assert_invalid(
		world.call(&participant.identity, back()).await,
		"redirectUriNotAllowed",
	);
	let view = world
		.call(
			&participant.identity,
			GetVerificationRequest { request_id: id },
		)
		.await
		.unwrap();
	assert!(!view.can_return);
	assert!(view.callback_url.is_none());
	assert_eq!(view.receipt_jws, request.receipt_jws);
}

#[tokio::test]
async fn disabled_callers_and_expired_links_cannot_claim_a_request() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let mut request = open_request(&world, &owner).await;
	let id = request.id;
	let get = || GetVerificationRequest {
		request_id: id.to_string(),
	};
	let start = || StartVerificationRequest {
		request_id: id.to_string(),
	};
	world
		.auth
		.disable(person.account(), &leptoskit_auth::RequestInfo::default())
		.await
		.unwrap();
	assert_forbidden(
		world.call(&person.identity, get()).await,
		"accountUnavailable",
	);
	assert_forbidden(
		world.call(&person.identity, start()).await,
		"accountUnavailable",
	);
	request.expires_at = Utc::now() - chrono::Duration::seconds(1);
	request.save(&world.db).await.unwrap();
	let stranger = world.person("stranger@example.test").await;
	assert_invalid(
		world
			.call(
				&stranger.identity,
				ReturnVerificationRequest {
					request_id: id.to_string(),
					declined: true,
				},
			)
			.await,
		"requestExpired",
	);
	assert_not_found(world.call(&stranger.identity, get()).await);
	support::assert_invalid(
		world.call(&stranger.identity, start()).await,
		"requestExpired",
	);
	assert!(
		VerificationRequestRow::get(&world.db, id)
			.await
			.unwrap()
			.participant_id
			.is_none()
	);
}

#[tokio::test]
async fn settled_requests_and_receipts_are_private_and_cannot_be_reopened() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let stranger = world.person("stranger@example.test").await;
	let mut request = open_request(&world, &owner).await;
	let id = request.id;
	let get = || GetVerificationRequest {
		request_id: id.to_string(),
	};
	request.receipt_jws =
		Some(ReceiptSigner::development().sign_jws(&json!({"status":"verified"})));
	request.save(&world.db).await.unwrap();
	assert_not_found(world.call(&stranger.identity, get()).await);
	request.participant_id = Some(person.account());
	request.status = "verified".into();
	request.save(&world.db).await.unwrap();
	assert_not_found(world.call(&stranger.identity, get()).await);
	assert_not_found(world.call(&owner.identity, get()).await);
	let view = world.call(&person.identity, get()).await.unwrap();
	assert_eq!(view.receipt_jws, request.receipt_jws);
	let start = || StartVerificationRequest {
		request_id: request.id.to_string(),
	};
	let cancel = || CancelVerificationRequest {
		request_id: request.id.to_string(),
	};
	assert_conflict(
		world.call(&person.identity, start()).await,
		"requestUnavailable",
	);
	assert_forbidden(world.call(&owner.identity, cancel()).await, "forbidden");
	assert_conflict(
		world.call(&person.identity, cancel()).await,
		"requestUnavailable",
	);
	let stored = VerificationRequestRow::get(&world.db, request.id)
		.await
		.unwrap();
	assert_eq!(stored.status, "verified");
	assert_eq!(stored.receipt_jws, request.receipt_jws);
	NewAccountClosureRow {
		account_id: person.account(),
	}
	.insert(&world.db)
	.await
	.unwrap();
	assert_forbidden(world.call(&person.identity, get()).await, "accountClosed");
	assert_forbidden(world.call(&person.identity, start()).await, "accountClosed");
	assert_forbidden(
		world.call(&person.identity, cancel()).await,
		"accountClosed",
	);
}

#[tokio::test]
async fn expired_claim_does_not_resume_or_disclose_a_callback() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let mut row = open_request(&world, &owner).await;
	row.participant_id = Some(person.account());
	row.status = "in_progress".into();
	row.expires_at = Utc::now() - chrono::Duration::seconds(1);
	row.save(&world.db).await.unwrap();
	let id = row.id.to_string();
	let view = world
		.call(
			&person.identity,
			GetVerificationRequest {
				request_id: id.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(view.status, "expired");
	assert!(!view.can_return && view.callback_url.is_none() && view.receipt_jws.is_none());
	assert_invalid(
		world
			.call(
				&person.identity,
				StartVerificationRequest {
					request_id: id.clone(),
				},
			)
			.await,
		"requestExpired",
	);
	assert_invalid(
		world
			.call(
				&person.identity,
				ReturnVerificationRequest {
					request_id: id,
					declined: false,
				},
			)
			.await,
		"requestExpired",
	);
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

fn confirmation(action: &str, user: &str, key: &str, verified: bool) -> Value {
	json!({"actionId":action, "externalUserId":user, "idempotencyKey":key, "verified":verified})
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
	let body = confirmation(&action, "member", "walk-1", true);
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	link(&world, &walker, &app, "member").await;
	link(&world, &walker, &sibling, "member").await;
	assert_eq!(
		post(&world, &sibling, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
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
	link(&world, &walker, &app, "member").await;
	link(&world, &other, &app, "someone-else").await;
	let body = confirmation(&action, "member", "walk-1", true);
	let sys = world.db.system("check partner proof");
	let complete = || CompleteAttempt {
		attempt_id: opened.attempt_id.clone(),
	};
	let first = read(post(&world, &app, CONFIRM, &body).await, StatusCode::OK).await;
	let retry = read(post(&world, &app, CONFIRM, &body).await, StatusCode::OK).await;
	assert_eq!(first, retry);
	assert_eq!(first["recorded"], true);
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
	for changed in [
		confirmation(&action, "member", "walk-1", false),
		confirmation(&action, "someone-else", "walk-1", true),
		confirmation(&action, "member", "walk-2", true),
	] {
		assert_eq!(
			post(&world, &app, CONFIRM, &changed).await.status(),
			StatusCode::CONFLICT
		);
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
	let rejection = confirmation(&action, "someone-else", "other-1", false);
	read(
		post(&world, &app, CONFIRM, &rejection).await,
		StatusCode::OK,
	)
	.await;
	assert_eq!(
		world.call(&other.identity, status(&second)).await.unwrap(),
		Some((
			"hiker".into(),
			AppProofPhase::Outcome(AttemptStatus::Rejected)
		))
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
		link(&world, &walker, &app, "member").await;
		busy(&world, &walker, &action).await;
		let body = confirmation(&action, "member", "walk-1", true);
		read(post(&world, &app, CONFIRM, &body).await, StatusCode::OK).await;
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
async fn blocked_settlement_rolls_back_the_receipt_and_proof_so_the_partner_can_retry() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	link(&world, &person, &app, "member").await;
	let body = confirmation(&action, "member", "event", true);
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	let opened = begin(&world, &person, &action).await;
	let sys = world.db.system("simulate held partner proof");
	let mut hold = verily_backend::schema::NewModerationCaseRow {
		reporter_id: owner.account(),
		owner_id: None,
		target_kind: "attempt".into(),
		target_id: opened.attempt_id,
		reason: "unsafe_location".into(),
		holds_on_report: false,
		status: "held".into(),
		notes: None,
		assigned_moderator_id: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::CONFLICT
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	assert!(!EvidenceDecision::query().exists(&sys).await.unwrap());
	assert!(
		!VerilyAppConfirmationRow::query()
			.exists(&sys)
			.await
			.unwrap()
	);
	hold.status = "cleared".into();
	hold.save(&sys).await.unwrap();
	read(post(&world, &app, CONFIRM, &body).await, StatusCode::OK).await;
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
async fn ambiguous_or_disabled_accounts_cannot_supply_partner_proof() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let person = world.person("person@example.test").await;
	let other = world.person("other@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish(&world, &app).await;
	link(&world, &person, &app, "member").await;
	let opened = begin(&world, &person, &action).await;
	let body = confirmation(&action, "member", "event", true);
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
		assert_eq!(
			post(&world, &app, CONFIRM, &body).await.status(),
			StatusCode::NOT_FOUND
		);
		extra.delete(&world.db).await.unwrap();
	}
	world
		.auth
		.disable(person.account(), &leptoskit_auth::RequestInfo::default())
		.await
		.unwrap();
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::FORBIDDEN
	);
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
	link(&world, &person, &app, "member").await;
	begin(&world, &person, &action).await;
	let body = confirmation(&action, "member", "event", true);
	read(post(&world, &app, CONFIRM, &body).await, StatusCode::OK).await;
	world
		.call(
			&person.identity,
			verily_app::ops::RevokeAppLink {
				app_id: app.app.id.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	link(&world, &successor, &app, "member").await;
	let opened = begin(&world, &successor, &action).await;
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::CONFLICT
	);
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
	let fresh = confirmation(&action, "member", "new-event", true);
	assert_eq!(
		post(&world, &app, CONFIRM, &fresh).await.status(),
		StatusCode::FORBIDDEN
	);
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
	let start = BeginAttempt { action_id: action };
	let refused = world.call(&walker.identity, start).await.unwrap_err();
	assert!(matches!(refused, leptoskit_rpc::Error::NotFound(_)));
	assert_eq!(refused.message(), "appProofUnavailable");
}

/// Without an answer about the App, the page mustn't promise that it's open.
#[tokio::test]
async fn an_app_check_that_fails_is_an_error() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = publish_as(&world, &app, "stroll").await;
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
	link(&world, &walker, &app, "member").await;
	let mut body = confirmation(&action, "member", "old", true);
	body["attempt"] = json!(opened.attempt_id);
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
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
	let mut body = confirmation(&action, subject, "answer", true);
	world.call(&walker.identity, ask(&opened)).await.unwrap();
	let sys = world.db.system("simulate partner pending without network");
	body["attempt"] = json!(opened.attempt_id);
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	let mut check = VerilyAppPullCheckRow::query().one(&sys).await.unwrap();
	check.attempts = 1;
	check.save(&sys).await.unwrap();
	assert_eq!(
		post(&world, &sibling, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	assert_eq!(
		post(
			&world,
			&app,
			CONFIRM,
			&confirmation(&action, subject, "answer", true)
		)
		.await
		.status(),
		StatusCode::NOT_FOUND
	);
	body["attempt"] = json!(uuid::Uuid::new_v4());
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
	assert!(!Evidence::query().exists(&sys).await.unwrap());
	body["attempt"] = json!(opened.attempt_id);
	for _ in 0..2 {
		read(post(&world, &app, CONFIRM, &body).await, StatusCode::OK).await;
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

#[tokio::test]
async fn expired_pull_rejects_late_confirmation_and_settles_once_without_a_call() {
	let world = world().await;
	let owner = world.person("owner@example.test").await;
	let walker = world.person("walker@example.test").await;
	let app = register(&world, &owner, "hiker").await;
	let action = pull_action(&world, &owner, &app).await;
	let opened = begin(&world, &walker, &action).await;
	link(&world, &walker, &app, "member").await;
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
	let mut body = confirmation(&action, "member", "late", true);
	body["attempt"] = json!(opened.attempt_id);
	assert_eq!(
		post(&world, &app, CONFIRM, &body).await.status(),
		StatusCode::NOT_FOUND
	);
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
async fn event_replay_binds_normalized_time_and_cannot_cross_contracts_or_settle_twice() {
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
	let verdict = confirmation(&action, "member", "evt:walk-1", true);
	assert_eq!(
		post(&world, &app, CONFIRM, &verdict).await.status(),
		StatusCode::CONFLICT
	);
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
		post(&world, &app, CONFIRM, &body).await.status(),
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
	assert!(!deliver(&world, &app, &body).await.status().is_success());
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
	assert!(
		VerilyAppConfirmationRow::query()
			.one(&sys)
			.await
			.unwrap()
			.payload_digest
			.is_some()
	);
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
	assert_eq!(
		deliver(&world, &app, &body).await.status(),
		StatusCode::CONFLICT
	);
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
