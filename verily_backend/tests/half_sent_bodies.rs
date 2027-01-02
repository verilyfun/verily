//! Clients that stop halfway through a request, on real sockets and the server
//! that the binary runs.

#[path = "support/agent.rs"]
mod agent;
#[path = "support/openapi.rs"]
mod openapi;

use std::fmt::Write as _;
use std::task::Poll;
use std::time::Duration;

use agent::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt as _;
use futures_util::stream;
use leptoskit_axum::GracefulShutdown;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Request;
use leptoskit_axum::axum::http::Method;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::middleware::map_request;
use leptoskit_axum::serve_listener_with;
use openapi::DOCUMENT;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncReadExt as _;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::watch;

/// The server ends a request after 30 seconds of silence.
const TOO_LONG: Duration = Duration::from_secs(31);
/// Four of these are too long together. Each leaves 10 seconds for a machine that
/// is busy, because the clock runs while the server answers.
const SHORT_ENOUGH: Duration = Duration::from_secs(20);

/// For what the server does at once.
const PATIENCE: Duration = Duration::from_secs(10);

/// One connection to a server of its own.
struct Client {
	stream: TcpStream,
	/// How much of the body the server had each time it waited for more.
	waiting: watch::Receiver<usize>,
	sent: usize,
}

impl Client {
	async fn connect(app: &App) -> Self {
		let (tell, waiting) = watch::channel(0);
		let watched = map_request(move |request: Request| {
			let tell = tell.clone();
			async move { request.map(|body| watch_body(body, tell)) }
		});
		let router: Router = app.host.router.clone().layer(watched);
		let router = openapi::checked(router);
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		tokio::spawn(serve_listener_with(
			listener,
			router,
			GracefulShutdown::new(),
		));
		Self {
			stream: TcpStream::connect(address).await.unwrap(),
			waiting,
			sent: 0,
		}
	}

	async fn send(&mut self, bytes: &[u8]) {
		self.stream.write_all(bytes).await.unwrap();
	}

	/// Sends some of the body, and returns when the server waits for more.
	async fn send_piece(&mut self, piece: &[u8]) {
		self.send(piece).await;
		self.sent += piece.len();
		let arrived = self.waiting.wait_for(|received| *received == self.sent);
		tokio::time::timeout(PATIENCE, arrived)
			.await
			.expect("the server reads the body")
			.unwrap();
	}

	/// The head of the answer, which can come in pieces.
	async fn head(&mut self) -> String {
		let mut head = Vec::new();
		let whole = async {
			while !head.ends_with(b"\r\n\r\n") {
				head.push(self.stream.read_u8().await.unwrap());
			}
		};
		tokio::time::timeout(PATIENCE, whole)
			.await
			.expect("the server answers");
		String::from_utf8(head).unwrap()
	}

	/// All that the server still sends until it closes the connection.
	async fn rest(mut self) -> String {
		let mut answer = String::new();
		tokio::time::timeout(PATIENCE, self.stream.read_to_string(&mut answer))
			.await
			.expect("the server closes the connection")
			.unwrap();
		answer
	}
}

fn watch_body(body: Body, tell: watch::Sender<usize>) -> Body {
	let mut pieces = body.into_data_stream();
	let mut received = 0;
	Body::from_stream(stream::poll_fn(move |cx| {
		let next = pieces.poll_next_unpin(cx);
		match &next {
			Poll::Ready(Some(Ok(piece))) => received += piece.len(),
			Poll::Pending => drop(tell.send(received)),
			Poll::Ready(_) => {}
		}
		next
	}))
}

/// Lets `time` pass at once. The clock runs again afterwards, because the
/// database's own timeouts would all pass too while it answers.
async fn pass(time: Duration) {
	tokio::time::pause();
	tokio::time::advance(time).await;
	tokio::time::resume();
}

/// A request as it goes over the wire: its head, then its body.
async fn wire(request: Request) -> (String, Vec<u8>) {
	let (parts, body) = request.into_parts();
	let body = to_bytes(body, 1 << 20).await.unwrap();
	let mut head = format!("{} {} HTTP/1.1\r\n", parts.method, parts.uri);
	write!(
		head,
		"host: verily.example\r\ncontent-length: {}\r\n",
		body.len()
	)
	.unwrap();
	for (name, value) in &parts.headers {
		write!(head, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
	}
	(head + "\r\n", body.to_vec())
}

fn exchange_link() -> Request {
	let body = json!({"code":"vlc_unknown", "redirectUri":"https://client.example/linked"});
	post("/api/v1/links/exchange", &body)
}

fn list_actions(cookie: &str) -> Request {
	let arguments = json!({"filter":"all", "latitude":null, "longitude":null});
	browser(post("/rpc/list_available_actions", &arguments), cookie)
}

async fn list_tools(app: &App, cookie: &str) -> Request {
	let client = app.register(None).await;
	let token = app.token(cookie, &client, None, CATALOGUE, RESOURCE).await;
	bearer(rpc("tools/list", json!({})), &token)
}

#[tokio::test]
async fn a_request_that_stops_halfway_ends_on_every_route() {
	let app = App::start(&config()).await;
	let cookie = app.sign_in("reader@example.com").await;
	let hiker = json!({"name":"Hiker", "slug":"hiker", "webhook_url":null});
	let created = browser(post("/rpc/create_app", &hiker), &cookie);
	let key = app.json(created, StatusCode::OK).await["api_key_once"].clone();
	// Every route that reads a body from an App. Most look at its key first.
	let mut operations = DOCUMENT.operations("paths");
	operations.retain(|operation| operation.method == Method::POST);
	let partner = operations.iter().map(|operation| {
		let request = post(&operation.path, &json!({"eventId":"evt_123"}));
		let mut request = bearer(request, key.as_str().unwrap());
		let now = chrono::Utc::now().timestamp().into();
		request.headers_mut().insert("verily-timestamp", now);
		request
	});
	let others = [
		list_actions(&cookie),
		list_tools(&app, &cookie).await,
		browser(
			post("/auth/email/send", &json!({"email":"a@b.example"})),
			"",
		),
		post("/oauth/register", &json!({"redirect_uris":[CALLBACK]})),
	];
	for request in partner.chain(others) {
		let path = request.uri().path().to_owned();
		let (head, body) = wire(request).await;
		let mut client = Client::connect(&app).await;
		client.send(head.as_bytes()).await;
		client.send_piece(&body[..body.len() / 2]).await;
		pass(TOO_LONG).await;
		let answer = client.rest().await;
		let (head, body) = answer.split_once("\r\n\r\n").unwrap();
		assert!(
			head.starts_with("HTTP/1.1 408 Request Timeout\r\n"),
			"{path}: {answer}"
		);
		if path.starts_with("/api/v1/") {
			let refusal: Value = serde_json::from_str(body).unwrap();
			assert_eq!(
				refusal,
				json!({
					"error": "timed_out",
					"message": "The rest of the body didn't arrive. Send the whole request again.",
				})
			);
		} else {
			assert_eq!(
				body, "the rest of the request didn't arrive; send it again",
				"{path}"
			);
		}
	}
	openapi::every_answer_is_given_by(&[]);
}

#[tokio::test]
async fn a_slow_request_may_take_any_time() {
	let app = App::start(&config()).await;
	let cookie = app.sign_in("reader@example.com").await;
	for (mut request, status) in [
		// No App sent it, which the route says once it has the whole body.
		(exchange_link(), "401 Unauthorized"),
		(list_actions(&cookie), "200 OK"),
		(list_tools(&app, &cookie).await, "200 OK"),
	] {
		let path = request.uri().path().to_owned();
		request
			.headers_mut()
			.insert(header::CONNECTION, "close".parse().unwrap());
		let (head, body) = wire(request).await;
		let mut client = Client::connect(&app).await;
		client.send(head.as_bytes()).await;
		let (last, pieces) = body.split_last().unwrap();
		for piece in pieces.chunks(pieces.len().div_ceil(4)) {
			client.send_piece(piece).await;
			pass(SHORT_ENOUGH).await;
		}
		client.send(&[*last]).await;
		let answer = client.rest().await;
		assert!(
			answer.starts_with(&format!("HTTP/1.1 {status}\r\n")),
			"{path}: {answer}"
		);
	}
}

#[tokio::test]
async fn a_live_connection_stays_open() {
	let app = App::start(&config()).await;
	let upgrade = Request::get("/live")
		.header(header::CONNECTION, "upgrade")
		.header(header::UPGRADE, "websocket")
		.header(header::SEC_WEBSOCKET_VERSION, "13")
		.header(header::SEC_WEBSOCKET_KEY, STANDARD.encode([0; 16]))
		.body(Body::empty())
		.unwrap();
	for (request, status) in [
		(upgrade, "101 Switching Protocols"),
		(get("/live/events"), "200 OK"),
	] {
		let path = request.uri().path().to_owned();
		let (head, _) = wire(request).await;
		let mut client = Client::connect(&app).await;
		client.send(head.as_bytes()).await;
		let head = client.head().await;
		assert!(
			head.starts_with(&format!("HTTP/1.1 {status}\r\n")),
			"{path}: {head}"
		);
		pass(TOO_LONG).await;
		let rest = tokio::time::timeout(Duration::from_secs(1), client.rest()).await;
		assert!(rest.is_err(), "{path}: {rest:?}");
	}
}
