//! The binary's own Axum stack on SQLite, and an OAuth client that connects
//! to its MCP server the way an agent does.

#![allow(dead_code, reason = "each test binary uses its own part")]

use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_axum::Readiness;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::response::Response;
use leptoskit_config::LeptoskitConfig;
use leptoskit_db::Db;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use tower::ServiceExt as _;
use url::Url;
use url::form_urlencoded::Serializer;
use verily_app as _;
use verily_backend::Host;
use verily_backend::Options;

pub const ORIGIN: &str = "https://verily.example";
pub const RESOURCE: &str = "https://verily.example/mcp";
pub const CALLBACK: &str = "https://client.example/callback";
pub const VERIFIER: &str = "test-only-pkce-verifier-long-enough-for-the-authorization-code";
pub const CATALOGUE: &str = "verily:catalogue";
pub const PROGRESS: &str = "verily:progress";
pub const CREATE: &str = "verily:create";
pub const BOTH: &str = "verily:catalogue verily:progress";
pub const ACTIONS: &str = "list_open_actions";
pub const DETAILS: &str = "get_open_action";
pub const STATUSES: &str = "list_my_attempt_statuses";

pub struct App {
	pub host: Host,
	pub db: Db,
}

pub fn config() -> LeptoskitConfig {
	LeptoskitConfig::from_toml(include_str!("../../../leptoskit.toml"), Path::new("..")).unwrap()
}

pub fn post(path: &str, body: &Value) -> Request<Body> {
	Request::post(path)
		.header(header::CONTENT_TYPE, "application/json")
		.body(Body::from(body.to_string()))
		.unwrap()
}

pub fn browser(mut request: Request<Body>, cookie: &str) -> Request<Body> {
	let headers = request.headers_mut();
	headers.insert(header::ORIGIN, ORIGIN.parse().unwrap());
	headers.insert(header::COOKIE, cookie.parse().unwrap());
	request
}

pub fn bearer(mut request: Request<Body>, token: &str) -> Request<Body> {
	request.headers_mut().insert(
		header::AUTHORIZATION,
		format!("Bearer {token}").parse().unwrap(),
	);
	request
}

pub fn get(path: &str) -> Request<Body> {
	Request::get(path).body(Body::empty()).unwrap()
}

pub fn rpc(method: &str, params: Value) -> Request<Body> {
	let mut request = json!({"jsonrpc":"2.0", "id":1, "method":method});
	request["params"] = params;
	post("/mcp", &request)
}

pub fn query(url: &Url, key: &str) -> String {
	url.query_pairs()
		.find(|(k, _)| k == key)
		.unwrap()
		.1
		.into_owned()
}

pub fn authorize(client: &str, scope: Option<&str>, resource: &str) -> String {
	let mut form = Serializer::new(String::new());
	form.append_pair("response_type", "code")
		.append_pair("client_id", client)
		.append_pair("redirect_uri", CALLBACK)
		.append_pair("state", "test-state")
		.append_pair("prompt", "consent")
		.append_pair("code_challenge_method", "S256")
		.append_pair(
			"code_challenge",
			&URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER)),
		)
		.append_pair("resource", resource);
	if let Some(scope) = scope {
		form.append_pair("scope", scope);
	}
	format!("/oauth/authorize?{}", form.finish())
}

pub fn exchange(client: &str, code: &str, verifier: &str, resource: &str) -> Request<Body> {
	let form = Serializer::new(String::new())
		.append_pair("grant_type", "authorization_code")
		.append_pair("client_id", client)
		.append_pair("redirect_uri", CALLBACK)
		.append_pair("code", code)
		.append_pair("code_verifier", verifier)
		.append_pair("resource", resource)
		.finish();
	Request::post("/oauth/token")
		.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
		.body(Body::from(form))
		.unwrap()
}

impl App {
	pub async fn start(config: &LeptoskitConfig) -> Self {
		let db = Db::connect("sqlite::memory:").await.unwrap();
		db.migrate(verily_backend::MIGRATIONS).await.unwrap();
		let auth = Auth::builder(&db, Keys::single("test", [7; 32])).origin(ORIGIN);
		let options = Options {
			site_root: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../web")),
			demo_mail: true,
			..Options::new(&db)
		};
		let mut host = verily_backend::start(&db, auth, Some(config), options).unwrap();
		host.router = host.router.merge(Readiness::new().routes());
		Self { host, db }
	}

	pub async fn send(&self, request: Request<Body>, status: StatusCode) -> Response {
		let response = self.host.router.clone().oneshot(request).await.unwrap();
		assert_eq!(response.status(), status);
		response
	}

	pub async fn json(&self, request: Request<Body>, status: StatusCode) -> Value {
		let response = self.send(request, status).await;
		let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
		serde_json::from_slice(&bytes).unwrap()
	}

	pub async fn redirect(&self, request: Request<Body>) -> Url {
		let response = self.send(request, StatusCode::SEE_OTHER).await;
		Url::parse(ORIGIN)
			.unwrap()
			.join(response.headers()[header::LOCATION].to_str().unwrap())
			.unwrap()
	}

	pub async fn sign_in(&self, email: &str) -> String {
		self.send(
			browser(post("/auth/email/send", &json!({"email":email})), ""),
			StatusCode::NO_CONTENT,
		)
		.await;
		let mail = self
			.host
			.mailbox
			.as_ref()
			.unwrap()
			.latest_to(email)
			.unwrap();
		let code = mail.subject.rsplit(' ').next().unwrap();
		let response = self
			.send(
				browser(
					post("/auth/email/verify", &json!({"email":email,"code":code})),
					"",
				),
				StatusCode::OK,
			)
			.await;
		response.headers()[header::SET_COOKIE]
			.to_str()
			.unwrap()
			.split(';')
			.next()
			.unwrap()
			.to_owned()
	}

	pub async fn register(&self, scope: Option<&str>) -> String {
		let mut metadata = json!({"client_name":"Test client","redirect_uris":[CALLBACK]});
		if let Some(scope) = scope {
			metadata["scope"] = json!(scope);
			metadata["token_endpoint_auth_method"] = json!("none");
		}
		let client = self
			.json(post("/oauth/register", &metadata), StatusCode::CREATED)
			.await;
		assert_eq!(client["token_endpoint_auth_method"], "none");
		assert_eq!(client["scope"], scope.unwrap_or(CATALOGUE));
		assert!(client.get("client_secret").is_none());
		client["client_id"].as_str().unwrap().to_owned()
	}

	pub async fn decide(&self, cookie: &str, handle: &str, approve: bool, scopes: &[&str]) -> Url {
		let decision = json!({"request":handle, "approve":approve, "scopes":scopes});
		let reply = self
			.json(
				browser(post("/oauth/consent", &decision), cookie),
				StatusCode::OK,
			)
			.await;
		let url = Url::parse(reply["redirect_to"].as_str().unwrap()).unwrap();
		assert_eq!(url.host_str(), Some("client.example"));
		assert_eq!(query(&url, "state"), "test-state");
		url
	}

	pub async fn token(
		&self,
		cookie: &str,
		client: &str,
		scope: Option<&str>,
		approved: &str,
		resource: &str,
	) -> String {
		let url = self
			.redirect(browser(get(&authorize(client, scope, resource)), cookie))
			.await;
		assert_eq!(url.path(), "/consent");
		let approval = self
			.decide(cookie, &query(&url, "request"), true, &[approved])
			.await;
		assert_eq!(query(&approval, "iss"), ORIGIN);
		let token = self
			.json(
				exchange(client, &query(&approval, "code"), VERIFIER, resource),
				StatusCode::OK,
			)
			.await;
		assert_eq!(token["scope"], approved);
		token["access_token"].as_str().unwrap().to_owned()
	}

	pub async fn call(&self, token: &str, name: &str, arguments: Value) -> Value {
		let request = rpc("tools/call", json!({"name":name,"arguments":arguments}));
		self.json(bearer(request, token), StatusCode::OK).await
	}

	pub async fn tools(&self, token: &str) -> Vec<String> {
		let reply = self
			.json(bearer(rpc("tools/list", json!({})), token), StatusCode::OK)
			.await;
		reply["result"]["tools"]
			.as_array()
			.unwrap()
			.iter()
			.map(|tool| {
				let name = tool["name"].as_str().unwrap();
				let asks = name.starts_with("propose_") || name.starts_with("withdraw_");
				assert_eq!(tool["annotations"]["readOnlyHint"], !asks, "{name}");
				assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
				assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
				name.to_owned()
			})
			.collect()
	}
}
