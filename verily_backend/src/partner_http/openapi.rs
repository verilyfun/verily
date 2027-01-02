//! The App API as an `OpenAPI` document, for a tool that writes a client, checks a
//! request or sends one. `docs/platform.md` is the contract in words.
//!
//! `openapi.json` is written by hand. The tests send everything that they send
//! to the API past it, so a schema that doesn't fit the routes fails a test. Its
//! words still have to be read.
//!
//! In one place it's stricter on purpose. The routes trim a text before they
//! count its characters, and `maxLength` counts all of them. Only a pattern could
//! say the exact rule, and many tools count an emoji as two characters there, so
//! they would refuse a good title. Like this, they refuse a text only for needless
//! spaces around it, and whoever follows the document never sends one that's too
//! long for a route.

use std::sync::Arc;

use leptoskit_axum::axum::extract::State;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::response::IntoResponse;
use serde_json::json;

use super::HttpState;
use super::origin;

const DOCUMENT: &str = include_str!("openapi.json");

/// The one place where the document names a server to call.
const SERVER: &str = r#""url": "https://verily.fun""#;

/// `GET /api/v1/openapi.json`: public, and the same for everybody who asks this
/// server. It names the server that it was read from, like the links in the
/// other answers.
///
/// It's the only route that another origin's page may read, because tools that
/// show an API run in the browser. There's nothing in it to protect.
pub(super) async fn document(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
	let server = format!(r#""url": {}"#, json!(origin(&state.backend.0)));
	let headers = [
		(header::CONTENT_TYPE, "application/json"),
		(header::CACHE_CONTROL, "public, max-age=300"),
		(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
	];
	(headers, DOCUMENT.replacen(SERVER, &server, 1))
}
