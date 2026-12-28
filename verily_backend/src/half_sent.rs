//! Ends a request whose client stops halfway through its body.
//!
//! `LeptosKit`'s server limits only how long the headers take, so without this
//! each such client would keep a connection and a task for as long as it likes.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use http_body_util::BodyExt as _;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::extract::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::middleware::Next;
use leptoskit_axum::axum::response::IntoResponse as _;
use leptoskit_axum::axum::response::Response;
use leptoskit_axum::tower_http::timeout::TimeoutBody;
use leptoskit_axum::tower_http::timeout::TimeoutError;

use crate::partner_http;

/// How long a client may send nothing while the server waits for more of the
/// body. All of it together may take any time.
const SILENCE: Duration = Duration::from_secs(30);

/// Answers 408 when the client went silent, whatever the route made of it: most
/// take every body that they can't read for one that is too large.
///
/// Hyper closes the connection then, because the rest of the body is missing.
pub(crate) async fn end(request: Request, next: Next) -> Response {
	let answer = if request.uri().path().starts_with("/api/v1/") {
		partner_http::half_sent
	} else {
		half_sent
	};
	let silent = Arc::new(AtomicBool::new(false));
	let noticed = silent.clone();
	let request = request.map(|body| {
		Body::new(TimeoutBody::new(SILENCE, body).map_err(move |error| {
			if error.is::<TimeoutError>() {
				noticed.store(true, Ordering::Relaxed);
			}
			error
		}))
	});
	let response = next.run(request).await;
	if silent.load(Ordering::Relaxed) {
		answer()
	} else {
		response
	}
}

fn half_sent() -> Response {
	(
		StatusCode::REQUEST_TIMEOUT,
		"the rest of the request didn't arrive; send it again",
	)
		.into_response()
}

#[cfg(test)]
mod tests {
	use std::io;

	use futures_util::StreamExt as _;
	use futures_util::stream;
	use leptoskit_axum::axum::Router;
	use leptoskit_axum::axum::middleware::from_fn;
	use leptoskit_axum::axum::routing::post;
	use tokio::time::sleep;
	use tower::ServiceExt as _;

	use super::*;

	#[tokio::test(start_paused = true)]
	async fn only_the_wait_for_the_client_counts() {
		let work = async |body: Body| {
			let mut pieces = body.into_data_stream();
			while let Some(piece) = pieces.next().await {
				piece.unwrap();
				sleep(SILENCE * 2).await;
			}
			"done"
		};
		let app = Router::new().route("/", post(work)).layer(from_fn(end));
		let pieces = stream::iter(["one", "two", "three"]).then(async |piece| {
			sleep(SILENCE / 2).await;
			Ok::<_, io::Error>(piece)
		});
		let request = Request::post("/").body(Body::from_stream(pieces)).unwrap();
		let response = app.oneshot(request).await.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
	}

	#[tokio::test]
	async fn a_broken_body_is_left_to_its_route() {
		let read = async |body: Body| match body.collect().await {
			Ok(_) => StatusCode::OK,
			Err(_) => StatusCode::BAD_REQUEST,
		};
		let app = Router::new().route("/", post(read)).layer(from_fn(end));
		let broken = stream::iter([Ok("half"), Err(io::Error::other("a wrong chunk"))]);
		let request = Request::post("/").body(Body::from_stream(broken)).unwrap();
		let response = app.oneshot(request).await.unwrap();
		assert_eq!(response.status(), StatusCode::BAD_REQUEST);
	}
}
