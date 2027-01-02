//! The document that describes the App API, and `docs/platform.md`, which says
//! the same in words. What the routes answer is checked where they are tested,
//! because `support::router` holds all of it against the document.

mod support;

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use leptoskit_auth::Auth;
use leptoskit_auth::Keys;
use leptoskit_auth::Mailbox;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::HeaderName;
use leptoskit_axum::axum::http::Method;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::request::Builder;
use leptoskit_db::Db;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use support::World;
use support::openapi;
use support::openapi::Asked;
use support::openapi::DOCUMENT;
use support::openapi::Operation;
use support::openapi::Part;
use support::world;
use tower::ServiceExt as _;
use url::form_urlencoded;
use verily_api::VerilyAppCreated;
use verily_app::ops::AddAppRedirectUri;
use verily_app::ops::CreateApp;
use verily_backend::Backend;
use verily_backend::BackendHandle;
use verily_backend::partner_http;

const ACTIONS: &str = "/api/v1/actions";
const REQUESTS: &str = "/api/v1/verification-requests";
const DOCS: &str = include_str!("../../docs/platform.md");

/// The objects of `OpenAPI` 3.1 and their fields. One with `!` has to be there.
/// After the colon is what a field has: an object, a list of them, or a map.
const OBJECTS: [(&str, &str); 13] = [
	(
		"document",
		"openapi! info!:info externalDocs:link servers:[server] security tags \
		 paths:{path} webhooks:{path} components:components",
	),
	(
		"info",
		"title! version! summary description contact license",
	),
	("link", "url! description"),
	("server", "url! description variables"),
	(
		"path",
		"summary description parameters:[parameter] get:operation put:operation \
		 post:operation delete:operation patch:operation",
	),
	(
		"operation",
		"operationId! summary! description tags externalDocs parameters:[parameter] \
		 requestBody:body responses!:{response} security deprecated",
	),
	(
		"parameter",
		"name! in! schema! description required deprecated example",
	),
	("body", "content!:{media} description required"),
	("media", "schema! example"),
	("response", "description! headers:{header} content:{media}"),
	("header", "schema! description required deprecated example"),
	(
		"components",
		"schemas responses:{response} parameters:{parameter} requestBodies:{body} \
		 headers:{header} securitySchemes:{scheme}",
	),
	("scheme", "type! scheme! description bearerFormat"),
];

/// What the router has, which it only says to somebody who debugs it.
fn paths(router: &Router) -> BTreeSet<String> {
	let router = format!("{router:?}");
	let quoted = router.split('"').skip(1).step_by(2);
	// The router keeps what it does without a route under names like these, too.
	let own = |path: &&str| path.len() > 1 && !path.contains("__private__");
	let paths = quoted.filter(|text| text.starts_with('/')).filter(own);
	paths.map(str::to_owned).collect()
}

/// A path without the names of its parameters, which only the document tells
/// anybody.
fn unnamed(path: &str) -> String {
	let parts = path.split('/');
	let parts = parts.map(|part| if part.starts_with('{') { "{}" } else { part });
	parts.collect::<Vec<_>>().join("/")
}

#[tokio::test]
async fn the_document_has_every_route_of_the_router_and_no_other() {
	let world = world().await;
	let router = partner_http::router(world.db.clone(), world.backend.clone());
	let mut paths = paths(&router);
	for other in openapi::NOT_FOR_APPS {
		assert!(paths.remove(other), "the router doesn't have {other}");
	}
	let mut served = BTreeMap::new();
	for path in paths {
		// No route takes this method, so the answer lists the ones that it takes.
		let request = Request::builder().method(Method::TRACE).uri(&path);
		let request = request.body(Body::empty()).unwrap();
		let answer = router.clone().oneshot(request).await.unwrap();
		assert_eq!(answer.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
		served.insert(unnamed(&path), openapi::allowed(answer.headers()));
	}
	let mut described = BTreeMap::new();
	for operation in DOCUMENT.operations("paths") {
		let here = DOCUMENT.at(&operation.path);
		described.insert(unnamed(&operation.path), openapi::methods(&here));
	}
	assert_eq!(served, described);
}

/// What an App calls, and what it's called with.
fn operations() -> Vec<Operation<'static>> {
	let mut operations = DOCUMENT.operations("paths");
	operations.append(&mut DOCUMENT.operations("webhooks"));
	operations
}

/// Fails if this isn't an object of this kind, or something in it isn't.
fn follows(part: &Part<'_>, kind: &str) {
	let at = &part.at;
	if part.json.get("$ref").is_some() {
		assert_eq!(part.each().len(), 1, "{at} has more than a reference");
		return follows(&DOCUMENT.resolve(part.clone()), kind);
	}
	let (_, rules) = OBJECTS.iter().find(|(name, _)| *name == kind).unwrap();
	let rules = rules.split_whitespace().map(|rule| {
		let (name, inner) = rule.split_once(':').unwrap_or((rule, ""));
		(name.trim_end_matches('!'), (name.ends_with('!'), inner))
	});
	let rules: BTreeMap<_, _> = rules.collect();
	for (name, (required, _)) in &rules {
		let missing = *required && part.get(name).is_none();
		assert!(!missing, "{at} is no {kind} without {name}");
	}
	for (name, field) in part.each() {
		let Some((_, inner)) = rules.get(&*name) else {
			panic!("{at} is a {kind}, which has no {name}");
		};
		let kind = inner.trim_matches(['[', ']', '{', '}']);
		if kind == *inner {
			if !kind.is_empty() {
				follows(&field, kind);
			}
			continue;
		}
		assert_eq!(field.json.is_array(), inner.starts_with('['), "{at} {name}");
		for (_, one) in field.each() {
			follows(&one, kind);
		}
	}
}

/// There is no validator for `OpenAPI` itself here. The schemas are checked against
/// JSON Schema when they're compiled, which the first look at `DOCUMENT` does.
#[test]
fn the_document_follows_the_rules_of_openapi() {
	let root = DOCUMENT.root();
	assert_eq!(root.text("openapi"), "3.1.0");
	follows(&root, "document");

	let mut names = BTreeSet::new();
	let schemes = &root.json["components"]["securitySchemes"];
	for operation in operations() {
		let name = operation.id();
		assert!(names.insert(name.to_owned()), "two operations are {name}");
		let own = operation.part.json.get("security");
		for scheme in own.unwrap_or(&root.json["security"]).as_array().unwrap() {
			let known = scheme
				.as_object()
				.unwrap()
				.keys()
				.all(|name| schemes.get(name).is_some());
			assert!(known, "{name}: {scheme}");
		}
		let mut parameters = BTreeSet::new();
		for parameter in &operation.parameters {
			let (place, name) = (parameter.text("in"), parameter.text("name"));
			assert!(parameters.insert((place, name)), "{name} is there twice");
			assert!(["path", "query", "header"].contains(&place), "{place}");
			assert!(
				place != "path" || parameter.json["required"] == true,
				"{name}"
			);
		}
		let in_path = parameters.iter().filter(|(place, _)| *place == "path");
		let in_path: BTreeSet<_> = in_path.map(|(_, name)| format!("{{{name}}}")).collect();
		let parts = operation
			.path
			.split('/')
			.filter(|part| part.starts_with('{'));
		assert_eq!(in_path, parts.map(str::to_owned).collect(), "{name}");
		let statuses = operation.part.get("responses").unwrap().each();
		for (status, _) in &statuses {
			let number = status.replace("XX", "00").parse::<u16>();
			assert!(
				number.is_ok_and(|number| (200..600).contains(&number)),
				"{name} {status}"
			);
		}
		assert!(
			statuses[0].0.starts_with('2'),
			"{name} can't be answered well"
		);
	}

	// The description of the API explains these two, which belong to no route.
	let mut unused = BTreeSet::from(["UnknownPath", "MethodNotAllowed"]);
	let text = root.json.to_string();
	for section in [
		"schemas",
		"responses",
		"parameters",
		"requestBodies",
		"headers",
	] {
		for (name, part) in root.get("components").unwrap().get(section).unwrap().each() {
			let used = text.contains(&format!(r##""$ref":"#{}""##, part.at));
			assert!(used || unused.remove(&*name), "nothing uses {name}");
		}
	}
	assert!(unused.is_empty(), "{unused:?}");
}

/// Every schema with an example beside it.
fn examples_in<'a>(part: &Part<'a>, found: &mut Vec<(Part<'a>, Part<'a>)>) {
	if let (Some(schema), Some(example)) = (part.get("schema"), part.get("example")) {
		found.push((schema, example));
	}
	for (_, inner) in part.each() {
		examples_in(&inner, found);
	}
}

#[test]
fn every_example_in_the_document_fits() {
	let mut examples = Vec::new();
	examples_in(&DOCUMENT.root(), &mut examples);
	for (schema, example) in &examples {
		let fits = DOCUMENT.fits_exactly(schema, example.json);
		fits.unwrap_or_else(|problem| panic!("{}: {problem}", example.at));
	}
	// Each operation shows what goes in, and one good answer.
	for operation in operations() {
		let shown = |body: Part<'_>| {
			let media = DOCUMENT.media(body);
			media.is_none_or(|media| media.get("example").is_some())
		};
		let name = operation.id();
		let mut answers = operation.part.get("responses").unwrap().each();
		answers.retain(|(status, _)| status.starts_with('2'));
		let answered = answers.into_iter().any(|(_, answer)| shown(answer));
		assert!(answered, "{name} shows no answer");
		let asked = operation.part.get("requestBody").is_none_or(shown);
		assert!(asked, "{name} shows no request");
	}
}

/// Something real in each place where the docs only say what belongs there.
fn filled(text: &str) -> String {
	let person = "vls_ABCDEFGHIJKLMNOPQRSTUV";
	let event = "vev_ABCDEFGHIJKLMNOPQRSTUV";
	let digest = r#"<hex HMAC-SHA256(secret, t + "." + body)>"#;
	text.replace("vls_…", person)
		.replace("vev_…", event)
		.replace("vev_example", event)
		.replace("<attempt id>", "01a0b2c3-4444-7555-8666-777788889999")
		.replace(digest, &"0a".repeat(32))
}

/// The blocks of code in `docs/platform.md` in this language.
fn blocks(language: &str) -> Vec<String> {
	let mut blocks = Vec::new();
	let mut lines = DOCS.lines();
	while let Some(line) = lines.next() {
		let Some((indent, found)) = line.split_once("```") else {
			continue;
		};
		let inside = lines
			.by_ref()
			.take_while(|line| !line.trim_start().starts_with("```"));
		let inside = inside.map(|line| line.strip_prefix(indent).unwrap_or(line));
		let block = inside.collect::<Vec<_>>().join("\n");
		if found == language {
			blocks.push(filled(&block));
		}
	}
	blocks
}

/// A request in the docs: one to a route, or one that an App gets.
fn check_documented(request: &str) {
	let (head, body) = request.split_once("\n\n").unwrap();
	let mut lines = head.lines().peekable();
	let address = lines.next_if(|line| line.starts_with("POST "));
	let headers: HeaderMap = lines
		.map(|line| {
			let (name, value) = line.split_once(": ").unwrap();
			(name.parse::<HeaderName>().unwrap(), value.parse().unwrap())
		})
		.collect();
	let Some(path) = address.and_then(|line| line.strip_prefix("POST /")) else {
		let call: Value = serde_json::from_str(body).unwrap();
		let kind = call["type"].as_str().unwrap();
		openapi::check_call(kind, body.as_bytes());
		if address.is_some() {
			openapi::check_call_headers(kind, &headers);
		}
		return;
	};
	assert_eq!(headers["authorization"], "Bearer <App key>");
	let asked = Asked {
		method: Method::POST,
		uri: format!("/{path}").parse().unwrap(),
		headers,
		body: body.into(),
	};
	let mut here = DOCUMENT.at(asked.uri.path());
	here.retain(|operation| operation.method == asked.method);
	let fits = DOCUMENT.check_request(&here[0], &asked);
	fits.unwrap_or_else(|problem| panic!("{path}: {problem}"));
}

#[test]
fn the_examples_in_the_docs_fit_the_document() {
	let requests = blocks("http");
	assert_eq!(requests.len(), 8);
	for request in &requests {
		check_documented(request);
	}

	let answer = |operation: &str, status: &str| {
		let mut all = DOCUMENT.operations("paths").into_iter();
		let found = all.find(|one| one.id() == operation).unwrap();
		let answer = found.part.get("responses").unwrap().get(status).unwrap();
		DOCUMENT.media(answer).unwrap().get("schema").unwrap()
	};
	let named = |name: &str| DOCUMENT.part(&format!("/components/schemas/{name}"));
	let [request, receipt] = blocks("json").try_into().unwrap();
	let in_words = [
		(r#"{"error": "<code>", "message": "…"}"#, named("Refusal")),
		(r#"{"subject":"vls_…"}"#, answer("exchangeLinkCode", "200")),
		(r#"{"code":"…"}"#, named("ReceiptQuestion")),
	];
	let in_words = in_words.map(|(text, schema)| {
		assert!(DOCS.contains(&format!("`{text}`")), "{text}");
		(filled(text), schema)
	});
	for (text, schema) in in_words.into_iter().chain([
		(request, answer("createVerificationRequest", "201")),
		(receipt, named("ReceiptClaims")),
	]) {
		let value = serde_json::from_str(&text).unwrap();
		let fits = DOCUMENT.fits_exactly(&schema, &value);
		fits.unwrap_or_else(|problem| panic!("{problem}"));
	}
}

#[test]
fn the_docs_explain_every_code_in_the_document() {
	for (operation, _, code) in DOCUMENT.answers() {
		assert!(DOCS.contains(&format!("`{code}`")), "{operation}: {code}");
	}
}

async fn ask(router: &Router, method: Method, path: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
	let request = Request::builder()
		.method(method)
		.uri(path)
		.header("origin", "https://tool.example")
		.body(Body::empty())
		.unwrap();
	let (head, body) = router.clone().oneshot(request).await.unwrap().into_parts();
	let body = to_bytes(body, usize::MAX).await.unwrap();
	(head.status, head.headers, body.to_vec())
}

#[tokio::test]
async fn anybody_reads_the_document_from_the_server_that_it_names() {
	const PATH: &str = "/api/v1/openapi.json";
	const ORIGIN: &str = "https://app.verily.example";
	let world = world().await;
	// Nothing can be looked up in a database without tables: no key, no budget.
	let empty = Db::connect("sqlite::memory:").await.unwrap();
	let auth = Auth::builder(&world.db, Keys::single("test", [7; 32]))
		.mailer(Mailbox::new())
		.origin(ORIGIN)
		.build()
		.unwrap();
	let verifier = verily_verification::Verification::closed().unwrap();
	let there = BackendHandle::new(Backend::for_test(
		world.rewards.clone(),
		verifier.into(),
		Some(auth),
		None,
	));
	for (backend, server) in [
		(world.backend.clone(), "https://verily.fun"),
		(there, ORIGIN),
	] {
		let router = partner_http::router(empty.clone(), backend);
		let (status, headers, body) = ask(&router, Method::GET, PATH).await;
		assert_eq!(status, StatusCode::OK);
		assert_eq!(headers["content-type"], "application/json");
		assert_eq!(headers["cache-control"], "public, max-age=300");
		assert_eq!(headers["access-control-allow-origin"], "*");
		let mut served: Value = serde_json::from_slice(&body).unwrap();
		assert_eq!(served["servers"], json!([{"url": server}]));
		served["servers"] = DOCUMENT.json["servers"].clone();
		assert_eq!(served, DOCUMENT.json);

		let (status, headers, body) = ask(&router, Method::POST, PATH).await;
		assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
		assert_eq!(headers["allow"], "GET,HEAD");
		assert!(!headers.contains_key("access-control-allow-origin"));
		let refusal: Value = serde_json::from_slice(&body).unwrap();
		assert_eq!(refusal["error"], "method_not_allowed");
	}
}

/// Texts to try in every field, because a pattern doesn't say what is just
/// outside of it: lengths, characters, ids and times.
const TEXTS: [&str; 27] = [
	"",
	" ",
	"1",
	"a b",
	"a-b",
	"-ab",
	"ab-",
	"a_b",
	"a.b:c",
	"aBc",
	"a\u{e9}b",
	"a\\b",
	"a\u{7}b",
	"01A0B2C3-4444-7555-8666-777788889999",
	"01a0b2c3444475558666777788889999",
	"{01a0b2c3-4444-7555-8666-777788889999}",
	"2026-10-12T08:30:00Z",
	"2026-10-12T08:30:00+05:30",
	"2026-10-12T08:30:00.123456Z",
	"2026-10-12T08:30:00.1234567Z",
	"2026-10-12T08:30:00",
	"2026-10-12T08:30Z",
	"2026-10-12t08:30:00z",
	"2026-10-12 08:30:00Z",
	"2026-10-12T08:30:60Z",
	"2026-10-12T24:00:00Z",
	"2026-02-30T08:30:00Z",
];

/// Values just inside and just outside of what this schema takes, and some that
/// have nothing to do with it.
fn values_around(schema: &Value) -> Vec<Value> {
	let mut values = TEXTS.map(Value::from).to_vec();
	// The keys, ids and codes have a pattern with a length in it.
	let lengths = [2, 3, 4, 63, 64, 65, 127, 128, 129];
	values.extend(lengths.map(|length| json!("a".repeat(length))));
	values.extend([21, 22, 23].map(|length| json!(format!("vls_{}", "a".repeat(length)))));
	values.extend([json!(null), json!(true), json!(false), json!(1), json!(1.5)]);
	values.extend([json!([]), json!({}), json!([{}, {}])]);
	values.extend(schema["enum"].as_array().into_iter().flatten().cloned());
	if let Some(longest) = schema["maxLength"].as_u64() {
		let longest = usize::try_from(longest).unwrap();
		// A character of two bytes shows which of them count.
		for text in ["a", "\u{e9}"] {
			values.extend([longest, longest + 1].map(|length| json!(text.repeat(length))));
		}
	}
	for limit in ["minimum", "maximum"].map(|name| schema[name].as_i64()) {
		values.extend(
			limit
				.into_iter()
				.flat_map(|limit| limit - 1..=limit + 1)
				.map(Value::from),
		);
	}
	values
}

/// Where each field of this schema is in a body, and its own schema.
fn fields(schema: &Part<'static>, at: &str, found: &mut Vec<(String, Part<'static>)>) {
	let schema = DOCUMENT.resolve(schema.clone());
	for (name, field) in schema
		.get("properties")
		.map_or_else(Vec::new, |all| all.each())
	{
		let (at, field) = (format!("{at}/{name}"), DOCUMENT.resolve(field));
		fields(&field, &at, found);
		if let Some(items) = field.get("items") {
			fields(&items, &format!("{at}/0"), found);
		}
		found.push((at, field));
	}
}

/// An App that can call every route.
struct Partner {
	world: World,
	router: Router,
	app: VerilyAppCreated,
}

impl Partner {
	async fn new() -> Self {
		let world = world().await;
		let owner = world.person("owner@example.test").await;
		let create = CreateApp {
			name: "Hiker".into(),
			slug: "hiker".into(),
			webhook_url: Some("https://partner.example/hook".into()),
		};
		let app = world.call(&owner.identity, create).await.unwrap();
		let uri = AddAppRedirectUri {
			app_id: app.app.id.clone(),
			uri: "com.example.bakery://verily".into(),
		};
		world.call(&owner.identity, uri).await.unwrap();
		let router = support::router(world.db.clone(), world.backend.clone());
		Self { world, router, app }
	}

	async fn send(&self, path: &str, body: &Value) -> Value {
		let request = Request::post(path).header("content-type", "application/json");
		self.call(request, body.to_string().into()).await
	}

	async fn call(&self, request: Builder, body: Body) -> Value {
		// Neither budget is what this is about.
		let sql = "UPDATE verily_apps SET rate_window_count = 0; \
		           UPDATE verification_requests SET created_at = '2026-01-01 00:00:00'";
		self.world.db.run_script(sql).await.unwrap();
		let request = request
			.header("authorization", format!("Bearer {}", self.app.api_key_once))
			.header("verily-timestamp", chrono::Utc::now().timestamp())
			.body(body)
			.unwrap();
		let answer = self.router.clone().oneshot(request).await.unwrap();
		let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
		serde_json::from_slice(&body).unwrap()
	}
}

/// The schema of what an operation takes, and the example beside it.
fn taken(path: &str) -> (Part<'static>, Value) {
	let operation = DOCUMENT.part(&format!("/paths/{}/post", path.replace('/', "~1")));
	let media = DOCUMENT
		.media(operation.get("requestBody").unwrap())
		.unwrap();
	(media.get("schema").unwrap(), media.json["example"].clone())
}

/// `support::router` fails for a request that goes through without fitting the
/// document, and for one that fits and is refused for its form.
#[tokio::test]
async fn every_field_takes_what_the_document_says() {
	let partner = Partner::new().await;
	let action = partner.send(ACTIONS, &taken(ACTIONS).1).await;
	let action = action["action"]["id"].as_str().unwrap();
	let proof = partner.send(REQUESTS, &taken(REQUESTS).1).await;
	let proof = proof["requestId"].as_str().unwrap();
	let mut operations = DOCUMENT.operations("paths");
	operations.retain(|operation| operation.method == Method::POST);
	for operation in operations {
		let (schema, mut good) = taken(&operation.path);
		if operation.path == REQUESTS {
			good["place"] = json!({"latitude": 51.5, "longitude": -0.1, "radiusMeters": 50});
		}
		let path = operation.path.replace("{actionId}", action);
		let path = path.replace("{requestId}", proof);
		let mut all = Vec::new();
		fields(&schema, "", &mut all);
		for (at, field) in all {
			let (parent, name) = at.rsplit_once('/').unwrap();
			let changed = |change: &dyn Fn(&mut Map<String, Value>)| {
				let mut body = good.clone();
				change(body.pointer_mut(parent).unwrap().as_object_mut().unwrap());
				body
			};
			let mut bodies = vec![
				changed(&|fields| drop(fields.remove(name))),
				changed(&|fields| drop(fields.insert("zebra".to_owned(), 1.into()))),
			];
			bodies.extend(values_around(field.json).iter().map(|value| {
				changed(&|fields| drop(fields.insert(name.to_owned(), value.clone())))
			}));
			for body in &bodies {
				partner.send(&path, body).await;
			}
		}
	}
}

/// What one field of a verification request asks for limits the others.
#[tokio::test]
async fn every_combination_goes_through_as_the_document_says() {
	let partner = Partner::new().await;
	let mut bodies = vec![taken(REQUESTS).1];
	let place = json!({"latitude": 51.5, "longitude": -0.1, "radiusMeters": 50});
	for (name, values) in [
		(
			"kind",
			vec![
				json!("video"),
				json!("photo"),
				json!("audio"),
				json!("location"),
			],
		),
		("check", vec![json!("captureOnly"), json!("content")]),
		("shareEvidence", vec![json!(true), json!(false)]),
		(
			"instructions",
			vec![json!("Show your finished sourdough."), Value::Null],
		),
		("place", vec![place, Value::Null]),
		(
			"liveChallenge",
			vec![json!("spokenWord"), json!("none"), Value::Null],
		),
	] {
		let each = bodies
			.iter()
			.flat_map(|body| values.iter().map(move |value| (body, value)));
		let each = each.map(|(body, value)| {
			let mut body = body.clone();
			let fields = body.as_object_mut().unwrap();
			match value {
				Value::Null => drop(fields.remove(name)),
				value => drop(fields.insert(name.to_owned(), value.clone())),
			}
			body
		});
		bodies = each.collect();
	}
	assert_eq!(bodies.len(), 192);
	let mut opened = 0;
	for body in &bodies {
		opened += usize::from(partner.send(REQUESTS, body).await["status"] == "open");
	}
	assert!((1..bodies.len()).contains(&opened), "{opened}");
}

#[tokio::test]
async fn every_query_parameter_takes_what_the_document_says() {
	let partner = Partner::new().await;
	partner.send(ACTIONS, &taken(ACTIONS).1).await;
	for operation in DOCUMENT.operations("paths") {
		let parameters = operation.parameters.iter();
		for parameter in parameters.filter(|parameter| parameter.text("in") == "query") {
			let schema = DOCUMENT.resolve(parameter.get("schema").unwrap());
			for value in values_around(schema.json).iter().filter_map(Value::as_str) {
				let mut query = form_urlencoded::Serializer::new(String::new());
				query.append_pair(parameter.text("name"), value);
				let address = format!("{}?{}", operation.path, query.finish());
				partner.call(Request::get(address), Body::empty()).await;
			}
		}
	}
}
