//! Holds everything that a test sends through the App API, and everything that
//! comes back, against `src/partner_http/openapi.json`. So a route can't change
//! without the document, and the document can't say what no route does.
//!
//! The crate's own unit tests include this file too, for the calls that Verily
//! makes. So it names nothing of the crate.

#![allow(dead_code, reason = "each test binary checks a part of the document")]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use boon::Compiler;
use boon::SchemaIndex;
use boon::Schemas;
use http_body_util::BodyExt as _;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Request;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::Method;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::Uri;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::middleware::Next;
use leptoskit_axum::axum::middleware::from_fn;
use leptoskit_axum::axum::response::Response;
use serde_json::Value;
use serde_json::json;
use url::form_urlencoded;

/// What a check finds wrong, for the person who reads the failed test.
pub type Problem = String;

/// One way to answer an operation: its `operationId`, the status, and the code of
/// a refusal, or nothing.
pub type Answer = (String, String, String);

thread_local! {
	/// Every answer that a route gave to this test. Another one runs on a thread
	/// of its own.
	static GIVEN: RefCell<BTreeSet<Answer>> = const { RefCell::new(BTreeSet::new()) };
}

/// The paths of the router that aren't an App's to call, so the document leaves
/// them out: the ones that catch a mistyped path, the one that serves the
/// document, and two for whoever runs the server.
pub const NOT_FOR_APPS: [&str; 6] = [
	"/api/v1",
	"/api/v1/",
	"/api/v1/{*path}",
	"/api/v1/openapi.json",
	"/api/v1/health",
	"/_verily/local-evidence/{*path}",
];

/// Rules that the document only says in words, because a schema can't: how the
/// refusal begins, and what in the request breaks the rule.
const ONLY_IN_WORDS: [(&str, &str); 11] = [
	("actionKey and before can't be sent together", "&"),
	("before must be the id of one of this app's actions", ""),
	("closesAt must be after opensAt", "opensAt"),
	("closesAt must be an RFC 3339 date-time", "9999-12-31"),
	("code must be a receipt code", "\u{e9}"),
	("expectedRevision must be a whole number", "1.0"),
	("externalUserId must be 1 to 128 characters", "\" "),
	("opensAt must be an RFC 3339 date-time", "0000-01-01"),
	("redirectUri must be a registered URI", "\u{e9}"),
	("state must be 1 to 256 bytes", "\u{e9}"),
	("timeZone must be an IANA time zone", ""),
];

/// The codes that say nothing about the form of the request, or that it's wrong.
/// Any other one means that the route understood it.
const NOT_UNDERSTOOD: [&str; 12] = [
	"internal_error",
	"invalid_credentials",
	"invalid_field",
	"invalid_json",
	"invalid_timestamp",
	"not_found",
	"payload_too_large",
	"rate_limited",
	"timed_out",
	"unavailable",
	"unsafe_text",
	"unsupported_media_type",
];

/// The headers that an answer has only if the document lists them.
const LISTED_HEADERS: [header::HeaderName; 4] = [
	header::ACCESS_CONTROL_ALLOW_ORIGIN,
	header::ALLOW,
	header::CACHE_CONTROL,
	header::RETRY_AFTER,
];

/// Where the schemas are that others refer to.
const NAMED_SCHEMAS: &str = "/components/schemas";

/// Headers of a call that say again what the documented ones say. No App is told
/// about them.
const OLDER_NAMES: [&str; 3] = [
	"x-verily-event",
	"x-verily-signature-256",
	"x-verily-timestamp",
];

/// The names that JSON Schema gives to a list of other schemas.
const BRANCHES: [&str; 3] = ["allOf", "anyOf", "oneOf"];

pub static DOCUMENT: LazyLock<Document> = LazyLock::new(|| {
	let text = include_str!("../../src/partner_http/openapi.json");
	Document::read(serde_json::from_str(text).unwrap())
});

pub struct Document {
	pub json: Value,
	schemas: Schemas,
	/// Every schema in the document, by its JSON pointer.
	written: HashMap<String, SchemaIndex>,
	/// The same, but nothing may come back that the document doesn't name.
	closed: HashMap<String, SchemaIndex>,
}

/// One part of the document, with the pointer that leads there.
#[derive(Clone)]
pub struct Part<'a> {
	pub at: String,
	pub json: &'a Value,
}

impl<'a> Part<'a> {
	pub fn get(&self, name: &str) -> Option<Self> {
		let json = self.json.get(name)?;
		let name = name.replace('~', "~0").replace('/', "~1");
		Some(Self {
			at: format!("{}/{name}", self.at),
			json,
		})
	}

	/// What is in this object or list, by its name or number.
	pub fn each(&self) -> Vec<(String, Self)> {
		let names: Vec<String> = match self.json {
			Value::Object(fields) => fields.keys().cloned().collect(),
			Value::Array(items) => (0..items.len()).map(|at| at.to_string()).collect(),
			_ => Vec::new(),
		};
		let part = |name: &String| match self.json {
			Value::Array(items) => Self {
				at: format!("{}/{name}", self.at),
				json: &items[name.parse::<usize>().unwrap()],
			},
			_ => self.get(name).unwrap(),
		};
		names
			.iter()
			.map(|name| (name.clone(), part(name)))
			.collect()
	}

	pub fn text(&self, name: &str) -> &'a str {
		self.json[name].as_str().unwrap_or_default()
	}
}

/// One method of one path, or one call that Verily makes.
#[derive(Clone)]
pub struct Operation<'a> {
	pub method: Method,
	pub path: String,
	pub part: Part<'a>,
	/// The path's own, then the operation's.
	pub parameters: Vec<Part<'a>>,
}

impl Operation<'_> {
	pub fn id(&self) -> &str {
		self.part.text("operationId")
	}
}

impl Document {
	pub fn read(json: Value) -> Self {
		let mut document = Self {
			json,
			schemas: Schemas::new(),
			written: HashMap::new(),
			closed: HashMap::new(),
		};
		let mut pointers = Vec::new();
		schemas_in(&document.root(), &mut pointers);
		let mut closed = document.json.clone();
		for pointer in &pointers {
			let named = pointer.rsplit_once('/').unwrap().0 == NAMED_SCHEMAS;
			close(closed.pointer_mut(pointer).unwrap(), !named);
		}
		let mut compiler = Compiler::new();
		compiler.enable_format_assertions();
		for (name, json) in [("written", &document.json), ("closed", &closed)] {
			let url = format!("https://verily.test/{name}.json");
			compiler.add_resource(&url, json.clone()).unwrap();
			for pointer in &pointers {
				let index = compiler
					.compile(&format!("{url}#{pointer}"), &mut document.schemas)
					.unwrap_or_else(|error| panic!("{pointer}: {error:#}"));
				let all = match name {
					"written" => &mut document.written,
					_ => &mut document.closed,
				};
				all.insert(pointer.clone(), index);
			}
		}
		document
	}

	pub fn root(&self) -> Part<'_> {
		Part {
			at: String::new(),
			json: &self.json,
		}
	}

	pub fn part(&self, pointer: &str) -> Part<'_> {
		let json = self.json.pointer(pointer);
		Part {
			at: pointer.to_owned(),
			json: json.unwrap_or_else(|| panic!("the document has no {pointer}")),
		}
	}

	/// The part itself, or the one that it only refers to.
	pub fn resolve<'a>(&'a self, part: Part<'a>) -> Part<'a> {
		match part.json["$ref"].as_str() {
			Some(target) => self.part(target.strip_prefix('#').unwrap()),
			None => part,
		}
	}

	/// The JSON that a request or an answer has, if it has any.
	pub fn media<'a>(&'a self, body: Part<'a>) -> Option<Part<'a>> {
		self.resolve(body).get("content")?.get("application/json")
	}

	/// Every operation under `paths` or `webhooks`.
	pub fn operations(&self, section: &str) -> Vec<Operation<'_>> {
		let mut operations = Vec::new();
		for (path, item) in self.root().get(section).unwrap().each() {
			let shared = item.get("parameters").map(|all| all.each());
			for (method, part) in item.each() {
				if method == "parameters" {
					continue;
				}
				let own = part.get("parameters").map(|all| all.each());
				let parameters = shared.iter().chain(&own).flatten();
				operations.push(Operation {
					method: method.to_uppercase().parse().unwrap(),
					path: path.clone(),
					parameters: parameters
						.map(|(_, parameter)| self.resolve(parameter.clone()))
						.collect(),
					part,
				});
			}
		}
		operations
	}

	/// Whether `value` fits the schema there, as anybody reads it.
	pub fn fits(&self, schema: &Part<'_>, value: &Value) -> Result<(), Problem> {
		self.validate(&self.written, schema, value)
	}

	/// Whether `value` fits the schema there and has nothing that it doesn't name.
	/// The document itself leaves that open for the answers, so that Verily can
	/// add a field without breaking anybody.
	pub fn fits_exactly(&self, schema: &Part<'_>, value: &Value) -> Result<(), Problem> {
		self.validate(&self.closed, schema, value)
	}

	/// [`Self::fits_exactly`] for what Verily really sent, with what its receipt says.
	fn sent_fits(&self, schema: &Part<'_>, sent: &Value) -> Result<(), Problem> {
		self.fits_exactly(schema, sent)?;
		let receipts = [&sent["receipt"], &sent["data"]["receipt"]];
		let mut signed = receipts.iter().filter_map(|receipt| receipt.as_str());
		signed.try_for_each(|receipt| self.receipt(receipt))
	}

	fn validate(
		&self,
		schemas: &HashMap<String, SchemaIndex>,
		schema: &Part<'_>,
		value: &Value,
	) -> Result<(), Problem> {
		let valid = self.schemas.validate(value, schemas[&schema.at]);
		valid.map_err(|error| format!("{error}\n{value}"))
	}

	/// Whether a receipt is a JWS that says what the document promises. Whose
	/// signature it has isn't for this check.
	fn receipt(&self, receipt: &str) -> Result<(), Problem> {
		let parts: Vec<&str> = receipt.split('.').collect();
		let [header, claims, _] = parts[..] else {
			return Err(format!("no JWS: {receipt}"));
		};
		let read = |part: &str| -> Option<Value> {
			serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
		};
		let header = read(header).ok_or("a receipt has no header")?;
		let claims = read(claims).ok_or("a receipt has no claims")?;
		let expected = json!({"alg": "EdDSA", "typ": "JWT", "kid": header["kid"]});
		if header != expected || !header["kid"].is_string() {
			return Err(format!("a receipt has the header {header}"));
		}
		let receipt = self.part("/components/schemas/Receipt");
		// The reference says which claims these are, so follow it.
		let schema = receipt.get("contentSchema").unwrap();
		self.validate(&self.closed, &schema, &claims)
	}

	/// The documented operations of the path that an address belongs to.
	pub fn at(&self, address: &str) -> Vec<Operation<'_>> {
		let fits = |template: &str| {
			let (template, given) = (template.split('/'), address.split('/'));
			template.clone().count() == given.clone().count()
				&& template.zip(given).all(|(name, given)| {
					name == given || (name.starts_with('{') && !given.is_empty())
				})
		};
		let mut here = self.operations("paths");
		// A path without a parameter goes first, as in the router.
		let exact = here.iter().any(|one| one.path == address);
		here.retain(|one| {
			if exact {
				one.path == address
			} else {
				fits(&one.path)
			}
		});
		here
	}

	/// Every answer that the document lists.
	pub fn answers(&self) -> BTreeSet<Answer> {
		let mut answers = BTreeSet::new();
		for operation in self.operations("paths") {
			for (status, listed) in operation.part.get("responses").unwrap().each() {
				let mut codes = Vec::new();
				if !status.starts_with('2') {
					let media = self.media(listed).unwrap();
					self.codes_in(media.get("schema").unwrap(), &mut codes);
				}
				if codes.is_empty() {
					codes.push("");
				}
				let answer = |code: &str| (operation.id().into(), status.clone(), code.into());
				answers.extend(codes.into_iter().map(answer));
			}
		}
		answers
	}

	/// Collects the codes that a refusal with this schema can have.
	fn codes_in<'a>(&'a self, schema: Part<'a>, codes: &mut Vec<&'a str>) {
		let schema = self.resolve(schema);
		let listed = schema.json["properties"]["error"]["enum"].as_array();
		codes.extend(listed.into_iter().flatten().filter_map(Value::as_str));
		for branches in BRANCHES.iter().filter_map(|branch| schema.get(branch)) {
			for (_, branch) in branches.each() {
				self.codes_in(branch, codes);
			}
		}
	}

	/// Checks the answer to one request, and the request too if it was good.
	fn check(&self, asked: &Asked, answered: &Answered) -> Result<Option<Answer>, Problem> {
		let general = self.part("/components/responses");
		let here = self.at(asked.uri.path());
		if here.is_empty() {
			if answered.status != StatusCode::NOT_FOUND {
				return Err("the document doesn't have this path".to_owned());
			}
			self.check_answer(&general.get("UnknownPath").unwrap(), asked, answered)?;
			return Ok(None);
		}
		let method = match asked.method {
			Method::HEAD => &Method::GET,
			ref method => method,
		};
		let Some(operation) = here.iter().find(|one| one.method == *method) else {
			if answered.status != StatusCode::METHOD_NOT_ALLOWED {
				return Err("the document doesn't have this method".to_owned());
			}
			if allowed(&answered.headers) != methods(&here) {
				return Err(format!("the document has only {:?}", methods(&here)));
			}
			// The keys aren't under `/api/v1/`, where a refusal is JSON.
			if asked.uri.path().starts_with("/api/v1/") {
				self.check_answer(&general.get("MethodNotAllowed").unwrap(), asked, answered)?;
			}
			return Ok(None);
		};
		let status = answered.status.as_str();
		let listed = operation.part.get("responses").unwrap().get(status);
		let listed = listed.ok_or("the document doesn't list this status")?;
		self.check_answer(&self.resolve(listed), asked, answered)?;
		let described = self.check_request(operation, asked);
		let answer = |code: &str| (operation.id().into(), status.into(), code.into());
		if answered.status.is_success() {
			return described.map(|()| Some(answer("")));
		}
		let refusal = json(&answered.body).unwrap_or_default();
		let code = refusal["error"].as_str().unwrap_or_default();
		if code == "invalid_field" && described.is_ok() && !only_in_words(&refusal, asked) {
			return Err("the document would let this request through".to_owned());
		}
		if !NOT_UNDERSTOOD.contains(&code) {
			described?;
		}
		Ok(Some(answer(code)))
	}

	fn check_answer(
		&self,
		listed: &Part<'_>,
		asked: &Asked,
		answered: &Answered,
	) -> Result<(), Problem> {
		let headers = listed.get("headers");
		let headers = headers.map_or_else(Vec::new, |headers| headers.each());
		for (name, header) in &headers {
			let value = answered.headers.get(name);
			let value = value.and_then(|value| value.to_str().ok());
			let value = value.ok_or_else(|| format!("the answer has no {name}"))?;
			self.check_text(&self.resolve(header.clone()), value)?;
		}
		// Every refusal of a read has `no-store`, which its operation says in words.
		let read = [Method::GET, Method::HEAD].contains(&asked.method);
		let said = read && !answered.status.is_success();
		for name in LISTED_HEADERS {
			let listed = headers
				.iter()
				.any(|(listed, _)| name == *listed.to_lowercase())
				|| (said && name == header::CACHE_CONTROL);
			if answered.headers.contains_key(&name) && !listed {
				return Err(format!("the document doesn't say that there is a {name}"));
			}
		}
		if asked.method == Method::HEAD {
			return Ok(());
		}
		let content = listed
			.get("content")
			.ok_or("the document has no body here")?;
		let kind = answered.headers.get(header::CONTENT_TYPE);
		let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
		let media = content
			.get(kind)
			.ok_or_else(|| format!("the answer is {kind:?}"))?;
		let body = json(&answered.body).ok_or("the answer is no JSON")?;
		self.sent_fits(&media.get("schema").unwrap(), &body)
	}

	/// Whether the document describes this request as a good one.
	pub fn check_request(&self, operation: &Operation<'_>, asked: &Asked) -> Result<(), Problem> {
		let query = asked.uri.query().unwrap_or_default();
		let query: Vec<_> = form_urlencoded::parse(query.as_bytes()).collect();
		let mut known = BTreeSet::new();
		for parameter in &operation.parameters {
			let name = parameter.text("name");
			let values: Vec<String> = match parameter.text("in") {
				"query" => {
					known.insert(name);
					let named = query.iter().filter(|(given, _)| given == name);
					named.map(|(_, value)| value.to_string()).collect()
				}
				"header" => {
					let values = asked.headers.get_all(name).iter();
					let text = values.map(|value| value.to_str().unwrap_or_default());
					text.map(str::to_owned).collect()
				}
				"path" => {
					let braces = format!("{{{name}}}");
					let at = operation.path.split('/').position(|part| part == braces);
					let at = at.ok_or_else(|| format!("the path has no {braces}"))?;
					let given = asked.uri.path().split('/').nth(at);
					given.map(str::to_owned).into_iter().collect()
				}
				other => return Err(format!("a parameter in {other}")),
			};
			if values.len() > 1 || (values.is_empty() && parameter.json["required"] == true) {
				return Err(format!("the request has {} {name}", values.len()));
			}
			values
				.iter()
				.try_for_each(|value| self.check_text(parameter, value))?;
		}
		// Only a route that takes some looks at the query at all.
		if !known.is_empty()
			&& let Some((name, _)) = query.iter().find(|(name, _)| !known.contains(&**name))
		{
			return Err(format!("the document has no parameter {name}"));
		}
		let Some(body) = operation.part.get("requestBody") else {
			return Ok(());
		};
		let schema = self.media(body).unwrap().get("schema").unwrap();
		let sent = json(&asked.body).ok_or("the request has no JSON")?;
		// A parsed body doesn't show any more that a field came twice.
		let fields = |text: &str| text.matches("\":").count();
		if fields(&String::from_utf8_lossy(&asked.body)) > fields(&sent.to_string()) {
			return Err("the request has a field twice".to_owned());
		}
		self.fits(&schema, &sent)
	}

	/// A header or a parameter, which is always written as text.
	pub fn check_text(&self, part: &Part<'_>, value: &str) -> Result<(), Problem> {
		let schema = part.get("schema").unwrap();
		let value = match self.resolve(schema.clone()).text("type") {
			"integer" => value
				.parse::<i64>()
				.map_or_else(|_| json!(value), Value::from),
			_ => json!(value),
		};
		self.fits(&schema, &value)
	}

	fn check_call(&self, kind: &str, body: &Value) -> Result<(), Problem> {
		let call = self.call(kind)?;
		let media = self.media(call.part.get("requestBody").unwrap()).unwrap();
		self.sent_fits(&media.get("schema").unwrap(), body)
	}

	fn check_call_headers(&self, kind: &str, headers: &HeaderMap) -> Result<(), Problem> {
		let call = self.call(kind)?;
		let mut names = BTreeSet::new();
		for parameter in &call.parameters {
			let name = parameter.text("name");
			names.insert(name.to_lowercase());
			let value = headers.get(name).and_then(|value| value.to_str().ok());
			let value = value.ok_or_else(|| format!("{kind} has no {name}"))?;
			self.check_text(parameter, value)?;
		}
		let sent = headers.keys().map(header::HeaderName::as_str);
		let ours = sent.filter(|name| name.contains("verily-") && !OLDER_NAMES.contains(name));
		let mut new = ours.filter(|name| !names.contains(*name));
		new.next()
			.map_or(Ok(()), |name| Err(format!("the document has no {name}")))
	}

	fn call(&self, kind: &str) -> Result<Operation<'_>, Problem> {
		let mut calls = self.operations("webhooks").into_iter();
		let call = calls.find(|call| call.path == kind);
		call.ok_or_else(|| format!("the document has no {kind}"))
	}
}

/// Checks the event that an App gets with this `data`.
#[track_caller]
pub fn check_event(kind: &str, data: &Value) {
	let body = json!({
		"id": "vev_ABCDEFGHIJKLMNOPQRSTUV",
		"type": kind,
		"createdAt": "2026-10-12T08:31:40Z",
		"data": data,
	});
	check_call(kind, body.to_string().as_bytes());
}

/// Checks the body of a call that an App gets.
#[track_caller]
pub fn check_call(kind: &str, body: &[u8]) {
	let body = json(body).expect("the call has JSON");
	if let Err(problem) = DOCUMENT.check_call(kind, &body) {
		panic!("{kind}: {problem}");
	}
}

/// Checks the headers of a call that an App gets.
#[track_caller]
pub fn check_call_headers(kind: &str, headers: &HeaderMap) {
	if let Err(problem) = DOCUMENT.check_call_headers(kind, headers) {
		panic!("{kind}: {problem}");
	}
}

/// What came in.
pub struct Asked {
	pub method: Method,
	pub uri: Uri,
	pub headers: HeaderMap,
	/// As much of it as the route read.
	pub body: Vec<u8>,
}

/// What went out.
struct Answered {
	status: StatusCode,
	headers: HeaderMap,
	body: Vec<u8>,
}

fn only_in_words(refusal: &Value, asked: &Asked) -> bool {
	let message = refusal["message"].as_str().unwrap_or_default();
	let sent = String::from_utf8_lossy(&asked.body);
	let address = asked.uri.to_string();
	ONLY_IN_WORDS.iter().any(|(rule, broken)| {
		message.starts_with(rule) && (sent.contains(broken) || address.contains(broken))
	})
}

fn json(body: &[u8]) -> Option<Value> {
	serde_json::from_slice(body).ok()
}

/// The methods in an answer's `Allow`.
pub fn allowed(headers: &HeaderMap) -> BTreeSet<String> {
	let allow = headers.get(header::ALLOW);
	let allow = allow
		.and_then(|allow| allow.to_str().ok())
		.unwrap_or_default();
	allow
		.split(',')
		.map(|method| method.trim().to_owned())
		.collect()
}

/// The methods that these operations stand for. A GET always answers a HEAD too.
pub fn methods(operations: &[Operation<'_>]) -> BTreeSet<String> {
	let mut methods: BTreeSet<String> = operations
		.iter()
		.map(|operation| operation.method.to_string())
		.collect();
	if methods.contains("GET") {
		methods.insert("HEAD".to_owned());
	}
	methods
}

/// Collects where the schemas of parameters, headers and bodies are, and those
/// that have a name.
fn schemas_in(part: &Part<'_>, found: &mut Vec<String>) {
	for (name, inner) in part.each() {
		if name == "schema" || name == "contentSchema" {
			found.push(inner.at);
		} else if part.at == NAMED_SCHEMAS {
			found.extend(inner.get("contentSchema").map(|claims| claims.at));
			found.push(inner.at);
		} else if name != "example" {
			schemas_in(&inner, found);
		}
	}
}

/// Makes a schema refuse what it doesn't name. Only the `whole` of a value can
/// say that: a branch, or a schema that others refer to, sees a part of it.
fn close(schema: &mut Value, whole: bool) {
	let Some(rules) = schema.as_object_mut() else {
		return;
	};
	for branch in BRANCHES {
		let branches = rules.get_mut(branch).and_then(Value::as_array_mut);
		for schema in branches.into_iter().flatten() {
			close(schema, false);
		}
	}
	let fields = rules.get_mut("properties").and_then(Value::as_object_mut);
	for schema in fields.into_iter().flat_map(|fields| fields.values_mut()) {
		close(schema, true);
	}
	if let Some(items) = rules.get_mut("items") {
		close(items, true);
	}
	let names_fields = ["$ref", "properties"].iter().chain(&BRANCHES);
	if whole
		&& names_fields
			.into_iter()
			.any(|rule| rules.contains_key(*rule))
	{
		rules.insert("unevaluatedProperties".to_owned(), false.into());
	}
}

/// The test file that gets an answer out of a route. What every route can say is
/// tested with all of them together.
fn tested_in(operation: &str, code: &str) -> &'static str {
	match (operation, code) {
		(_, "timed_out") => "half_sent_bodies",
		("listActions", "invalid_field") => "partner_actions",
		(
			_,
			"invalid_credentials"
			| "invalid_timestamp"
			| "payload_too_large"
			| "unsupported_media_type"
			| "invalid_json"
			| "invalid_field"
			| "internal_error"
			| "unavailable",
		)
		| ("confirm" | "exchangeLinkCode", _) => "partner_links",
		("saveAction" | "listActions" | "readAction" | "publishAction" | "pauseAction", _) => {
			"partner_actions"
		}
		("createVerificationRequest" | "collectReceipt", _) => "verification_requests",
		("readReceiptKeys", _) => "complete_port",
		_ => panic!("say here which test file gets {code:?} from {operation}"),
	}
}

/// Runs `tests`, which are tests of this file, and then fails if the document
/// lists an answer that none of them got from a route.
#[track_caller]
pub fn every_answer_is_given_by(tests: &[fn()]) {
	for test in tests {
		test();
	}
	let mut listed = DOCUMENT.answers();
	listed.retain(|(operation, _, code)| tested_in(operation, code) == env!("CARGO_CRATE_NAME"));
	assert!(!listed.is_empty());
	let given = GIVEN.take();
	let invented: Vec<_> = listed.difference(&given).collect();
	assert!(invented.is_empty(), "no test gets these: {invented:#?}");
}

/// The same router, with everything that goes through it checked. A request that
/// doesn't fit the document fails the test that sent it.
pub fn checked(router: Router) -> Router {
	// Around the whole router, which adds `Allow` after its own layers.
	Router::new().fallback_service(router).layer(from_fn(pass))
}

async fn pass(request: Request, next: Next) -> Response {
	let path = request.uri().path();
	if !(path.starts_with("/api/v1") || path.starts_with("/.well-known/jwks"))
		|| NOT_FOR_APPS[3..].contains(&path)
	{
		return next.run(request).await;
	}
	let read = Arc::new(Mutex::new(Vec::new()));
	let (head, body) = request.into_parts();
	let mut asked = Asked {
		method: head.method.clone(),
		uri: head.uri.clone(),
		headers: head.headers.clone(),
		body: Vec::new(),
	};
	// Some tests send a body that never ends, so it's copied as it's read.
	let copy = read.clone();
	let body = Body::new(body.map_frame(move |frame| {
		if let Some(piece) = frame.data_ref() {
			copy.lock().unwrap().extend_from_slice(piece);
		}
		frame
	}));
	let response = next.run(Request::from_parts(head, body)).await;
	asked.body = std::mem::take(&mut *read.lock().unwrap());
	let (head, body) = response.into_parts();
	let body = to_bytes(body, usize::MAX).await.unwrap();
	let answered = Answered {
		status: head.status,
		headers: head.headers.clone(),
		body: body.to_vec(),
	};
	let answer = DOCUMENT.check(&asked, &answered).unwrap_or_else(|problem| {
		panic!(
			"{} {} answered {} {}, and {problem}\nSent: {}",
			asked.method,
			asked.uri,
			head.status,
			String::from_utf8_lossy(&answered.body),
			String::from_utf8_lossy(&asked.body),
		)
	});
	GIVEN.with_borrow_mut(|given| given.extend(answer));
	Response::from_parts(head, Body::from(body))
}
