//! The app's RPC routes accept a native bearer or a same-origin browser cookie.

#![allow(
	clippy::assert_is_empty,
	clippy::too_many_lines,
	clippy::similar_names,
	reason = "tests read best as one story per scenario"
)]

use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_auth::RequestInfo;
use leptoskit_auth::Transport;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use tower::ServiceExt as _;
use verily_app as _;

const LIST: &str = "/rpc/list_available_actions";
const ARGUMENTS: &str = r#"{"filter":"all","latitude":null,"longitude":null}"#;

/// A same-origin `fetch` from the page, as the browser sends it.
fn post(path: &str, body: &str, cookie: Option<&str>) -> Request<Body> {
	let mut request = Request::post(path)
		.header(header::CONTENT_TYPE, "application/json")
		.header(header::HOST, "localhost:8184")
		.header(header::ORIGIN, "http://localhost:8184");
	if let Some(cookie) = cookie {
		request = request.header(header::COOKIE, cookie);
	}
	request.body(Body::from(body.to_owned())).unwrap()
}

async fn body(response: leptoskit_axum::axum::response::Response) -> String {
	let bytes = leptoskit_axum::axum::body::to_bytes(response.into_body(), 1 << 20)
		.await
		.unwrap();
	String::from_utf8(bytes.to_vec()).unwrap()
}

async fn seeded_host() -> verily_backend::Host {
	let db = leptoskit_db::testing::sqlite().await;
	let auth = Auth::builder(&db, Keys::single("test", [7; 32]));
	let host = verily_backend::start(&db, auth, None, verily_backend::Options::new(&db)).unwrap();
	verily_backend::seed_development(&db, &host.rewards.0)
		.await
		.unwrap();
	host
}

#[tokio::test]
async fn native_catalogue_requires_the_app_bearer() {
	let host = seeded_host().await;
	let tokens = host
		.auth
		.dev_sign_in(
			"native@example.com",
			&RequestInfo {
				transport: Transport::Bearer,
				..RequestInfo::default()
			},
		)
		.await
		.unwrap()
		.tokens()
		.unwrap();
	// Native RPC sends neither a browser origin nor a session cookie.
	let request = || Request::post(LIST).header(header::CONTENT_TYPE, "application/json");
	let anonymous = host
		.router
		.clone()
		.oneshot(request().body(Body::from(ARGUMENTS)).unwrap())
		.await
		.unwrap();
	assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

	let signed = request()
		.header(
			header::AUTHORIZATION,
			format!("Bearer {}", tokens.access_token),
		)
		.body(Body::from(ARGUMENTS))
		.unwrap();
	let listed = host.router.oneshot(signed).await.unwrap();
	assert_eq!(listed.status(), StatusCode::OK);
	let cards: Vec<verily_api::ActionCard> = serde_json::from_str(&body(listed).await).unwrap();
	assert_eq!(cards.len(), 4);
}

#[tokio::test]
async fn browser_sessions_work_on_app_and_legacy_routes() {
	let host = seeded_host().await;
	let app = host.router;

	let health = app
		.clone()
		.oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(health.status(), StatusCode::OK);
	assert_eq!(body(health).await, "ok");

	// A square outside the world, so nothing is fetched to answer.
	let square = app
		.clone()
		.oneshot(Request::get("/api/map/15/0/0").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(square.status(), StatusCode::NOT_FOUND);
	assert!(!square.headers().contains_key(header::SET_COOKIE));
	assert_eq!(body(square).await, "no such square");

	let signed_in = app
		.clone()
		.oneshot(post(
			"/auth/dev/sign-in",
			r#"{"email":"ada@example.com"}"#,
			None,
		))
		.await
		.unwrap();
	assert!(signed_in.status().is_success(), "{}", signed_in.status());
	let cookie = signed_in
		.headers()
		.get_all(header::SET_COOKIE)
		.iter()
		.filter_map(|value| value.to_str().ok())
		.map(|value| value.split(';').next().unwrap_or_default().to_owned())
		.collect::<Vec<_>>()
		.join("; ");
	assert!(!cookie.is_empty());

	for path in [
		LIST,
		"/api/list_available_actions",
		"/_leptoskit/services/verily-backend/rpc/list_available_actions",
		"/_leptoskit/services/verily-backend/api/list_available_actions",
	] {
		let anonymous = app
			.clone()
			.oneshot(post(path, ARGUMENTS, None))
			.await
			.unwrap();
		assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED, "{path}");
		let listed = app
			.clone()
			.oneshot(post(path, ARGUMENTS, Some(&cookie)))
			.await
			.unwrap();
		let status = listed.status();
		let text = body(listed).await;
		assert_eq!(status, StatusCode::OK, "{path}: {text}");
		let cards: Vec<verily_api::ActionCard> = serde_json::from_str(&text).unwrap();
		assert_eq!(cards.len(), 4);

		// Another site's page cannot spend the cookie.
		let mut forged = post(path, ARGUMENTS, Some(&cookie));
		forged
			.headers_mut()
			.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
		let forged = app.clone().oneshot(forged).await.unwrap();
		assert_eq!(forged.status(), StatusCode::FORBIDDEN, "{path}");
	}

	// An older client still asks for a service token before sending its cookie.
	let token = app
		.clone()
		.oneshot(post(
			"/api/rpc.service_token",
			r#"{"service":"verily-backend"}"#,
			Some(&cookie),
		))
		.await
		.unwrap();
	assert_eq!(token.status(), StatusCode::OK);
	assert_eq!(body(token).await, "null");

	// The rewards crate has its own list_templates with a different contract.
	for path in [
		"/rpc/verily.list_templates",
		"/_leptoskit/services/verily-backend/rpc/list_templates",
	] {
		let listed = app
			.clone()
			.oneshot(post(path, "{}", Some(&cookie)))
			.await
			.unwrap();
		assert_eq!(listed.status(), StatusCode::OK, "{path}");
		let templates: Vec<verily_api::ActionTemplateItem> =
			serde_json::from_str(&body(listed).await).unwrap();
		assert_eq!(templates.len(), 12);
	}

	// Arguments that are not the operation's are refused, not guessed at.
	let garbage = app
		.oneshot(post(LIST, r#"{"filter":"everything"}"#, Some(&cookie)))
		.await
		.unwrap();
	assert_eq!(garbage.status(), StatusCode::BAD_REQUEST);
}
