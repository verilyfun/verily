//! The map's land, fetched from a source that each test runs itself.

use std::collections::HashMap;
use std::io::Read;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use leptoskit_axum::axum;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Body;
use leptoskit_axum::axum::body::to_bytes;
use leptoskit_axum::axum::extract::Path;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::Request;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::routing::get;
use serde_json::Value;
use serde_json::json;
use tower::ServiceExt;
use verily_backend::map_land::MapLand;
use verily_backend::map_land::SOURCE_ENV;
use verily_backend::map_land::router;

/// A vector tile, written by hand from the
/// [specification](https://github.com/mapbox/vector-tile-spec).
#[derive(Default)]
struct TileWriter(Vec<u8>);

type Rings<'a> = &'a [&'a [(i32, i32)]];

enum Shape<'a> {
	Point(i32, i32),
	Lines(Rings<'a>),
	Area(Rings<'a>),
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
	while value > 0x7f {
		out.push(value.to_le_bytes()[0] | 0x80);
		value >>= 7;
	}
	out.push(value.to_le_bytes()[0]);
}

fn number(out: &mut Vec<u8>, field: u64, value: u64) {
	varint(out, field << 3);
	varint(out, value);
}

fn bytes(out: &mut Vec<u8>, field: u64, value: &[u8]) {
	varint(out, field << 3 | 2);
	varint(out, value.len() as u64);
	out.extend_from_slice(value);
}

fn commands(shape: &Shape) -> (u64, Vec<u8>) {
	let mut out = Vec::new();
	let mut at = (0, 0);
	let mut go = |out: &mut Vec<u8>, to: (i32, i32)| {
		for step in [to.0 - at.0, to.1 - at.1] {
			varint(out, u64::from(((step << 1) ^ (step >> 31)).cast_unsigned()));
		}
		at = to;
	};
	let (kind, rings, close) = match shape {
		Shape::Point(x, y) => {
			varint(&mut out, 1 << 3 | 1);
			go(&mut out, (*x, *y));
			return (1, out);
		}
		Shape::Lines(lines) => (2, lines, false),
		Shape::Area(rings) => (3, rings, true),
	};
	for ring in *rings {
		varint(&mut out, 1 << 3 | 1);
		go(&mut out, ring[0]);
		varint(&mut out, (ring.len() as u64 - 1) << 3 | 2);
		for to in &ring[1..] {
			go(&mut out, *to);
		}
		if close {
			varint(&mut out, 1 << 3 | 7);
		}
	}
	(kind, out)
}

impl TileWriter {
	/// Adds a layer that measures its square in `extent` steps.
	fn layer(mut self, name: &str, extent: u64, features: &[(Value, Shape)]) -> Self {
		let (mut keys, mut values, mut written) = (Vec::new(), Vec::new(), Vec::new());
		for (about, shape) in features {
			let mut tags = Vec::new();
			for (key, value) in about.as_object().expect("properties") {
				varint(&mut tags, keys.len() as u64);
				varint(&mut tags, values.len() as u64);
				keys.push(key.clone());
				let mut packed = Vec::new();
				match value {
					Value::String(text) => bytes(&mut packed, 1, text.as_bytes()),
					other => number(&mut packed, 4, other.as_u64().expect("a whole number")),
				}
				values.push(packed);
			}
			let (kind, geometry) = commands(shape);
			let mut feature = Vec::new();
			bytes(&mut feature, 2, &tags);
			number(&mut feature, 3, kind);
			bytes(&mut feature, 4, &geometry);
			written.push(feature);
		}
		let mut layer = Vec::new();
		number(&mut layer, 15, 2);
		bytes(&mut layer, 1, name.as_bytes());
		for feature in &written {
			bytes(&mut layer, 2, feature);
		}
		for key in &keys {
			bytes(&mut layer, 3, key.as_bytes());
		}
		for value in &values {
			bytes(&mut layer, 4, value);
		}
		number(&mut layer, 5, extent);
		bytes(&mut self.0, 3, &layer);
		self
	}
}

/// A map data service on this machine.
struct Source {
	origin: String,
	fetches: Arc<AtomicUsize>,
	broken: Arc<AtomicBool>,
}

async fn source(tile: Vec<u8>) -> Source {
	labelled_source(tile, None).await
}

/// A source whose tiles carry a `Content-Encoding`.
async fn labelled_source(tile: Vec<u8>, coding: Option<&'static str>) -> Source {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let origin = format!("http://{}", listener.local_addr().unwrap());
	let fetches = Arc::new(AtomicUsize::new(0));
	let broken = Arc::new(AtomicBool::new(false));
	let about = json!({ "tiles": [format!("{origin}/tiles/{{z}}/{{x}}/{{y}}.pbf")] }).to_string();
	let (counted, refuses) = (fetches.clone(), broken.clone());
	let app = Router::new()
		.route("/planet", get(|| async { about }))
		.route(
			"/tiles/{z}/{x}/{y}",
			get(move |Path(_): Path<(u8, u32, String)>| async move {
				counted.fetch_add(1, SeqCst);
				// Long enough for people to ask at the same time.
				tokio::time::sleep(Duration::from_millis(50)).await;
				if refuses.load(SeqCst) {
					Err(StatusCode::BAD_GATEWAY)
				} else {
					let coding = coding.map(|coding| [(header::CONTENT_ENCODING, coding)]);
					Ok((coding, tile))
				}
			}),
		);
	tokio::spawn(async move { axum::serve(listener, app).await });
	Source {
		origin,
		fetches,
		broken,
	}
}

fn land_from(address: &str) -> Router {
	router(Arc::new(land(address)))
}

fn land(address: &str) -> MapLand {
	let env = HashMap::from([(SOURCE_ENV.to_owned(), address.to_owned())]);
	MapLand::from_env(&env).unwrap()
}

async fn ask(app: &Router, path: &str, accepts: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
	let request = Request::get(path)
		.header(header::ACCEPT_ENCODING, accepts)
		.body(Body::empty())
		.unwrap();
	let response = app.clone().oneshot(request).await.unwrap();
	let (parts, body) = response.into_parts();
	let body = to_bytes(body, usize::MAX).await.unwrap();
	(parts.status, parts.headers, body.to_vec())
}

/// The properties and the geometry of each feature in an answer.
fn features(land: &[u8]) -> Vec<(Value, Value)> {
	let land: Value = serde_json::from_slice(land).unwrap();
	assert_eq!(land["type"], "FeatureCollection");
	let features = land["features"].as_array().unwrap();
	features
		.iter()
		.map(|feature| (feature["properties"].clone(), feature["geometry"].clone()))
		.collect()
}

const SQUARE: &[(i32, i32)] = &[(0, 0), (2048, 0), (2048, 2048), (0, 2048)];

/// A square with one of everything, and things that the map leaves out.
fn busy_square() -> Vec<u8> {
	let island: &[(i32, i32)] = &[(512, 512), (512, 1024), (1024, 1024), (1024, 512)];
	let speck: &[(i32, i32)] = &[(100, 100), (104, 100), (104, 104), (100, 104)];
	let line: Rings = &[&[(0, 0), (2048, 1), (4096, 0)]];
	let tile = TileWriter::default()
		.layer(
			"water",
			4096,
			&[
				(json!({ "class": "lake" }), Shape::Area(&[SQUARE, island])),
				(json!({ "class": "pond" }), Shape::Area(&[speck])),
			],
		)
		.layer(
			"park",
			4096,
			&[(
				json!({ "class": "world_heritage_convention" }),
				Shape::Area(&[SQUARE]),
			)],
		)
		.layer(
			"transportation",
			4096,
			&[
				(json!({ "class": "primary" }), Shape::Lines(line)),
				(
					json!({ "class": "minor", "brunnel": "tunnel" }),
					Shape::Lines(line),
				),
				(
					json!({ "class": "rail", "brunnel": "tunnel" }),
					Shape::Lines(line),
				),
				(json!({ "class": "path", "indoor": 1 }), Shape::Lines(line)),
				(json!({ "class": "ferry" }), Shape::Lines(line)),
			],
		)
		// Another layer may measure the square in other steps.
		.layer(
			"place",
			256,
			&[
				(
					json!({ "class": "suburb", "name": "佃 \"島\"", "name_en": "Tsukuda", "rank": 16 }),
					Shape::Point(128, 128),
				),
				(
					json!({ "class": "island", "name": "An islet", "rank": 1 }),
					Shape::Point(1, 1),
				),
				(
					json!({ "class": "city", "name": "Tokyo", "rank": 1 }),
					Shape::Point(64, 128),
				),
				(
					json!({ "class": "city", "name": "Next door", "rank": 1 }),
					Shape::Point(260, 9),
				),
				(json!({ "class": "city", "rank": 1 }), Shape::Point(9, 9)),
				(
					json!({ "class": "city", "name": "La".repeat(41), "rank": 1 }),
					Shape::Point(9, 9),
				),
			],
		)
		.layer(
			"poi",
			4096,
			&[(json!({ "name": "A shop" }), Shape::Point(9, 9))],
		);
	tile.0
}

#[tokio::test]
async fn a_square_holds_what_the_map_draws_and_where() {
	let source = source(busy_square()).await;
	let app = land_from(&format!("{}/planet", source.origin));

	// One of the four quarters of the world: north and east of 0, 0.
	let (status, headers, land) = ask(&app, "/api/map/1/1/0", "identity").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(headers[header::CONTENT_TYPE], "application/geo+json");
	let found = features(&land);
	let kinds: Vec<_> = found
		.iter()
		.map(|(about, _)| about["kind"].as_str().unwrap())
		.collect();
	assert_eq!(
		kinds,
		[
			"water",
			"major_road",
			"minor_road",
			"place",
			"place",
			"place"
		]
	);

	let water = &found[0].1;
	assert_eq!(water["type"], "MultiPolygon");
	let lakes = water["coordinates"].as_array().unwrap();
	assert_eq!(lakes.len(), 1, "the speck is too small to see");
	assert_eq!(lakes[0].as_array().unwrap().len(), 2, "an island in a lake");
	assert_eq!(lakes[0][0][0], json!([0, 85.05113]));
	let ring = lakes[0][0].as_array().unwrap();
	assert_eq!(ring.first(), ring.last());

	let road = &found[1].1;
	assert_eq!(road["type"], "MultiLineString");
	assert_eq!(
		road["coordinates"],
		json!([[[0, 85.05113], [180, 85.05113]]]),
		"a bend too slight to see is straightened"
	);

	let places: Vec<_> = found[3..]
		.iter()
		.map(|(about, at)| (about["name"].as_str().unwrap(), at["coordinates"].clone()))
		.collect();
	assert_eq!(places[0], ("Tokyo", json!([45, 66.51326])));
	assert_eq!(places[1].0, "An islet");
	assert_eq!(places[2], ("Tsukuda", json!([90, 66.51326])));
}

#[tokio::test]
async fn people_who_ask_for_one_square_share_one_fetch() {
	let tile = TileWriter::default().layer("water", 4096, &[(json!({}), Shape::Area(&[SQUARE]))]);
	let source = source(tile.0).await;
	let app = land_from(&format!("{}/planet", source.origin));
	let path = "/api/map/14/8186/5448";

	let together = tokio::join!(
		ask(&app, path, "gzip, br"),
		ask(&app, path, "br;q=1.0, gzip;q=0.8"),
		ask(&app, path, "gzip;q=0.000, identity"),
	);
	let (_, headers, packed) = &together.0;
	assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
	assert_eq!(headers[header::VARY], "accept-encoding");
	let kept = headers[header::CACHE_CONTROL].to_str().unwrap();
	assert!(kept.starts_with("public, max-age="), "{kept}");
	assert_eq!(together.1.2, *packed);

	let (_, headers, plain) = &together.2;
	assert!(!headers.contains_key(header::CONTENT_ENCODING));
	let mut unpacked = Vec::new();
	GzDecoder::new(&packed[..])
		.read_to_end(&mut unpacked)
		.unwrap();
	assert_eq!(unpacked, *plain);
	assert_eq!(features(plain).len(), 1);

	ask(&app, path, "gzip").await;
	assert_eq!(source.fetches.load(SeqCst), 1);
	ask(&app, "/api/map/14/8187/5448", "gzip").await;
	assert_eq!(source.fetches.load(SeqCst), 2);
}

#[tokio::test]
async fn a_source_that_fails_is_asked_again() {
	let source = source(Vec::new()).await;
	source.broken.store(true, SeqCst);
	let land = land(&format!("{}/planet", source.origin));
	let app = router(Arc::new(land.with_pause(Duration::ZERO)));
	let (status, headers, body) = ask(&app, "/api/map/3/4/2", "gzip").await;
	assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(headers[header::CACHE_CONTROL], "no-store");
	assert_eq!(headers[header::RETRY_AFTER], "30");
	assert_eq!(body, b"map unavailable");

	source.broken.store(false, SeqCst);
	let (status, _, land) = ask(&app, "/api/map/3/4/2", "identity").await;
	assert_eq!(status, StatusCode::OK);
	assert!(features(&land).is_empty(), "a square with nothing in it");
}

#[tokio::test]
async fn a_source_that_failed_is_left_alone_for_a_while() {
	let source = source(Vec::new()).await;
	source.broken.store(true, SeqCst);
	let app = land_from(&format!("{}/planet", source.origin));
	let path = "/api/map/3/4/2";
	let together = tokio::join!(
		ask(&app, path, "gzip"),
		ask(&app, path, "gzip"),
		ask(&app, path, "gzip"),
	);
	let later = ask(&app, path, "gzip").await;
	for (status, ..) in [together.0, together.1, together.2, later] {
		assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	}
	assert_eq!(source.fetches.load(SeqCst), 1);
	// Nor is it asked for another square.
	let (status, ..) = ask(&app, "/api/map/3/5/2", "gzip").await;
	assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(source.fetches.load(SeqCst), 1);

	// Without its TileJSON no square has an address, so one try is enough for
	// all of them. That is so for one that is gone, broken, or names squares on
	// another host too.
	let elsewhere = r#"{"tiles":["https://tiles.example/{z}/{x}/{y}"]}"#;
	let nowhere = r#"{"tiles":["{z}/{x}/{y}"]}"#;
	// On the right host for the square 0/0/0 alone.
	let elsewhere_mostly = r#"{"tiles":["http://127.0.0.1:{z}{x}{y}PORT/"]}"#;
	for (answer, about) in [
		(StatusCode::BAD_GATEWAY, "sorry"),
		(StatusCode::NOT_FOUND, "sorry"),
		(StatusCode::OK, "sorry"),
		(StatusCode::OK, elsewhere),
		(StatusCode::OK, nowhere),
		(StatusCode::OK, elsewhere_mostly),
	] {
		let asked = Arc::new(AtomicUsize::new(0));
		let counted = asked.clone();
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let port = listener.local_addr().unwrap().port();
		let about = about.replace("PORT", &port.to_string());
		let says = about.clone();
		let app = land_from(&format!("http://127.0.0.1:{port}/"));
		let down = Router::new().fallback(move || async move {
			counted.fetch_add(1, SeqCst);
			(answer, says)
		});
		tokio::spawn(async move { axum::serve(listener, down).await });
		for x in 0..4 {
			let (status, ..) = ask(&app, &format!("/api/map/3/{x}/2"), "gzip").await;
			assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
		}
		assert_eq!(asked.load(SeqCst), 1, "{answer} {about}");
	}
}

/// Those who wait for a turn hear that the source is down from those who had
/// theirs.
#[tokio::test]
async fn a_crowd_does_not_ask_a_source_that_is_down_one_by_one() {
	let source = source(Vec::new()).await;
	source.broken.store(true, SeqCst);
	let app = land_from(&format!("{}/planet", source.origin));
	let mut crowd = tokio::task::JoinSet::new();
	for x in 0..40 {
		let app = app.clone();
		crowd.spawn(async move { ask(&app, &format!("/api/map/8/{x}/2"), "gzip").await.0 });
	}
	for status in crowd.join_all().await {
		assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	}
	assert_eq!(source.fetches.load(SeqCst), 8);
}

#[tokio::test]
async fn an_answer_that_is_not_a_tile_is_refused() {
	for nonsense in [
		b"<html>sorry</html>".to_vec(),
		// Would fill the server's memory.
		vec![0; 7 * 1024 * 1024],
	] {
		let source = source(nonsense).await;
		let app = land_from(&format!("{}/planet", source.origin));
		let (status, ..) = ask(&app, "/api/map/3/4/2", "gzip").await;
		assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	}
}

#[tokio::test]
async fn a_compressed_tile_is_unpacked_as_far_as_it_may_be() {
	let pack = |data: &[u8]| {
		let mut packed = GzEncoder::new(Vec::new(), Compression::default());
		packed.write_all(data).unwrap();
		packed.finish().unwrap()
	};
	let water = TileWriter::default().layer("water", 4096, &[(json!({}), Shape::Area(&[SQUARE]))]);
	for (tile, coding, expected) in [
		(pack(&water.0), "gzip", StatusCode::OK),
		// A few kilobytes that would fill the server's memory.
		(
			pack(&vec![0; 7 * 1024 * 1024]),
			"gzip",
			StatusCode::SERVICE_UNAVAILABLE,
		),
		(water.0.clone(), "gzip", StatusCode::SERVICE_UNAVAILABLE),
		(water.0.clone(), "br", StatusCode::SERVICE_UNAVAILABLE),
	] {
		let source = labelled_source(tile, Some(coding)).await;
		let app = land_from(&format!("{}/planet", source.origin));
		let (status, _, land) = ask(&app, "/api/map/3/4/2", "identity").await;
		assert_eq!(status, expected, "{coding}");
		if status == StatusCode::OK {
			assert_eq!(features(&land).len(), 1);
		}
	}
}

#[tokio::test]
async fn squares_outside_the_world_are_not_found() {
	let source = source(Vec::new()).await;
	let app = land_from(&format!("{}/planet", source.origin));
	for path in [
		"/api/map/15/0/0",
		"/api/map/1/2/0",
		"/api/map/1/0/2",
		"/api/map/255/0/0",
	] {
		assert_eq!(ask(&app, path, "gzip").await.0, StatusCode::NOT_FOUND);
	}
	assert_eq!(source.fetches.load(SeqCst), 0);

	let off = land_from("off");
	assert_eq!(
		ask(&off, "/api/map/1/1/1", "gzip").await.0,
		StatusCode::NOT_FOUND
	);
}

#[tokio::test]
async fn the_source_stays_where_it_was_configured() {
	for address in ["http://example.com/planet", "file:///etc/passwd", "planet"] {
		let env = HashMap::from([(SOURCE_ENV.to_owned(), address.to_owned())]);
		assert!(MapLand::from_env(&env).is_err(), "{address}");
	}
	assert!(MapLand::from_env(&HashMap::new()).is_ok());

	// A source that sends the server to another address inside its network.
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let origin = format!("http://{}", listener.local_addr().unwrap());
	let about = json!({ "tiles": ["http://169.254.169.254/{z}/{x}/{y}"] }).to_string();
	let elsewhere = Router::new().route("/planet", get(|| async { about }));
	tokio::spawn(async move { axum::serve(listener, elsewhere).await });
	let app = land_from(&format!("{origin}/planet"));
	assert_eq!(
		ask(&app, "/api/map/1/1/1", "gzip").await.0,
		StatusCode::SERVICE_UNAVAILABLE
	);
}
