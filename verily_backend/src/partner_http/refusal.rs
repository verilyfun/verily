//! How the App API refuses a request, whatever the route: JSON with a stable
//! code and a sentence for the App's developer. It never repeats what they sent.

use std::borrow::Cow;

use http_body_util::LengthLimitError;
use leptoskit_axum::axum::Json;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::Bytes;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::HeaderValue;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::response::IntoResponse;
use leptoskit_axum::axum::response::Response;
use leptoskit_rpc as rpc;
use serde::Deserialize;
use serde::Deserializer;
use serde::de::DeserializeOwned;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;

/// The largest body that is read.
const MAX_BODY_BYTES: usize = 16 * 1024;

/// Why a request was not carried out.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refusal {
	pub status: StatusCode,
	pub code: &'static str,
	pub message: Cow<'static, str>,
	/// The wrong field, on the routes that name it in a property of its own.
	pub field: Option<&'static str>,
	/// In how many seconds the App may try again.
	pub retry_after: Option<u32>,
}

impl Refusal {
	pub(super) fn new(
		status: StatusCode,
		code: &'static str,
		message: impl Into<Cow<'static, str>>,
	) -> Self {
		Self {
			status,
			code,
			message: message.into(),
			field: None,
			retry_after: None,
		}
	}

	/// The key is missing, wrong or revoked, or its App's keys don't work any
	/// more. An App never hears which.
	pub(super) fn invalid_credentials() -> Self {
		Self::new(
			StatusCode::UNAUTHORIZED,
			"invalid_credentials",
			"The App's key is missing, wrong or no longer works. Send a working one as a Bearer token.",
		)
	}

	pub(super) fn invalid_timestamp() -> Self {
		Self::new(
			StatusCode::UNAUTHORIZED,
			"invalid_timestamp",
			"Send one Verily-Timestamp header with the current Unix time in seconds, at most 5 minutes off.",
		)
	}

	pub(super) fn rate_limited(message: &'static str, retry_after: u32) -> Self {
		Self {
			retry_after: Some(retry_after),
			..Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message)
		}
	}

	fn invalid_json() -> Self {
		Self::new(
			StatusCode::UNPROCESSABLE_ENTITY,
			"invalid_json",
			"The body must be one JSON object.",
		)
	}

	pub(super) fn invalid_field(message: impl Into<Cow<'static, str>>) -> Self {
		Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_field", message)
	}

	/// Names a wrong field in a property of its own too.
	pub(super) fn field(field: &'static str, message: impl Into<Cow<'static, str>>) -> Self {
		Self {
			field: Some(field),
			..Self::invalid_field(message)
		}
	}

	/// Names a wrong field and the rule it breaks.
	pub(super) fn wrong(field: &str, rule: &str) -> Self {
		Self::invalid_field(format!("{field} {rule}."))
	}

	/// Another request was in the way, or the database can't be reached.
	pub(super) fn unavailable() -> Self {
		Self::new(
			StatusCode::SERVICE_UNAVAILABLE,
			"unavailable",
			"Verily is busy. Retry the same request.",
		)
	}

	/// A fault of Verily's own. The caller has logged it. What was sent may have
	/// been stored all the same, for example when only its answer failed.
	fn internal_error() -> Self {
		Self::new(
			StatusCode::INTERNAL_SERVER_ERROR,
			"internal_error",
			"We can't tell whether this request was completed. Send the same one again.",
		)
	}

	/// An error that no rule of the API stands for.
	pub(super) fn failed(error: &rpc::Error) -> Self {
		if error.status() == StatusCode::SERVICE_UNAVAILABLE.as_u16() {
			return Self::unavailable();
		}
		tracing::error!(?error, "a partner request failed");
		Self::internal_error()
	}
}

impl From<StatusCode> for Refusal {
	/// What authentication and the budget couldn't do.
	fn from(status: StatusCode) -> Self {
		match status {
			StatusCode::UNAUTHORIZED => Self::invalid_credentials(),
			StatusCode::SERVICE_UNAVAILABLE => Self::unavailable(),
			_ => Self::internal_error(),
		}
	}
}

impl IntoResponse for Refusal {
	fn into_response(self) -> Response {
		let mut body = json!({"error": self.code, "message": self.message});
		if let Some(field) = self.field {
			body["field"] = field.into();
		}
		let mut response = (self.status, Json(body)).into_response();
		if let Some(seconds) = self.retry_after {
			response
				.headers_mut()
				.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
		}
		response
	}
}

/// Refuses a body that isn't sent as JSON.
pub(super) fn check_content_type(headers: &HeaderMap) -> Result<(), Refusal> {
	if json_content_type(headers) {
		return Ok(());
	}
	Err(Refusal::new(
		StatusCode::UNSUPPORTED_MEDIA_TYPE,
		"unsupported_media_type",
		"Send the body as application/json.",
	))
}

fn json_content_type(headers: &HeaderMap) -> bool {
	let Some(value) = headers
		.get(header::CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
	else {
		return false;
	};
	let media = value.split(';').next().unwrap_or_default().trim();
	let Some((kind, subtype)) = media.split_once('/') else {
		return false;
	};
	// A name has no slash, space or quote in it, so `a/b+json` isn't one.
	let is_name = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&byte);
	kind.eq_ignore_ascii_case("application")
		&& subtype.bytes().all(is_name)
		&& (subtype.eq_ignore_ascii_case("json")
			|| subtype
				.rsplit_once('+')
				.is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json")))
}

pub(super) async fn read_body(body: Body) -> Result<Bytes, Refusal> {
	to_bytes(body, MAX_BODY_BYTES).await.map_err(|error| {
		let error = std::error::Error::source(&error);
		if error.is_some_and(<dyn std::error::Error>::is::<LengthLimitError>) {
			return Refusal::new(
				StatusCode::PAYLOAD_TOO_LARGE,
				"payload_too_large",
				"The body exceeds 16 KiB.",
			);
		}
		// It broke off, for example at a wrong chunk. What came is no JSON object.
		Refusal::invalid_json()
	})
}

/// Reads a body as one JSON object.
pub(super) fn json_object(body: &[u8]) -> Result<Map<String, Value>, Refusal> {
	match serde_json::from_slice(body) {
		Ok(Value::Object(fields)) => Ok(fields),
		_ => Err(Refusal::invalid_json()),
	}
}

/// Reads a body as one JSON object with no more than the `accepted` fields.
///
/// `T` leaves each of them untyped until it is checked, so a wrong one is
/// answered by name instead of by a parser that quotes it.
pub(super) fn fields<T: DeserializeOwned>(body: &[u8], accepted: &str) -> Result<T, Refusal> {
	// Read to its end first, so a body that is cut off is not JSON even when a
	// field before the cut is wrong too. A list would become the fields in order.
	json_object(body)?;
	serde_json::from_slice(body).map_err(|_| {
		Refusal::invalid_field(format!(
			"The body takes each of these fields once, and only: {accepted}."
		))
	})
}

/// Keeps a `null` that was sent apart from a field that wasn't, for an optional
/// field that is left out and never `null`.
pub(super) fn sent<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Value>, D::Error> {
	Value::deserialize(de).map(Some)
}

pub(super) fn required(field: &str, value: Option<Value>) -> Result<Value, Refusal> {
	value.ok_or_else(|| Refusal::wrong(field, "is required"))
}

/// A required field that has to be text, or the `rule` it breaks.
pub(super) fn string(field: &str, value: Option<Value>, rule: &str) -> Result<String, Refusal> {
	match required(field, value)? {
		Value::String(text) => Ok(text),
		_ => Err(Refusal::wrong(field, rule)),
	}
}
