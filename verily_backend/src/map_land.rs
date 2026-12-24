//! The land under Verily's map: water, parks, streets, and place names.
//!
//! `GET /api/map/{zoom}/{x}/{y}` answers one square of the world as `GeoJSON`,
//! in the kinds `leptoskit_skribble::maps::geojson::basemap` draws. This server
//! fetches the square as a vector tile and keeps the answer, so a phone never
//! tells a map company where its owner is looking. A square at the closest zoom
//! is wider than a [`verily_api::MapCell`], so asking for one says no more than
//! a Nearby search does.
//!
//! The land is public and the same for everyone, so its route takes no
//! session and any cache may keep its answers.

mod tile;

use std::collections::HashMap;
use std::io::Read;
use std::io::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;
use std::time::Instant;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use leptoskit_axum::axum::Router;
use leptoskit_axum::axum::body::Bytes;
use leptoskit_axum::axum::extract::Path;
use leptoskit_axum::axum::extract::State;
use leptoskit_axum::axum::http::HeaderMap;
use leptoskit_axum::axum::http::StatusCode;
use leptoskit_axum::axum::http::header;
use leptoskit_axum::axum::response::IntoResponse;
use leptoskit_axum::axum::response::Response;
use leptoskit_axum::axum::routing::get;
use reqwest::redirect;
use tokio::sync::OnceCell;
use tokio::sync::Semaphore;
use url::Host;
use url::Url;

pub use tile::MAX_ZOOM;
pub use tile::Tile;

/// Names the `TileJSON` that says where the squares come from. `off` turns the
/// land off.
pub const SOURCE_ENV: &str = "VERILY_MAP_TILEJSON";

/// Free for any use, without a key, and without a promise to stay up.
const OPEN_FREE_MAP: &str = "https://tiles.openfreemap.org/planet";

/// Squares fetched at once. The rest wait their turn.
const FETCHES: usize = 8;
/// The most one answer of the source may hold, unpacked.
const MOST_BYTES: usize = 6 * 1024 * 1024;
/// The most kept in memory.
const MOST_KEPT: usize = 48 * 1024 * 1024;
/// The source publishes a new planet about once a week.
const FRESH: Duration = Duration::from_hours(24);

/// Why there is no land to answer with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LandError {
	/// `VERILY_MAP_TILEJSON` is `off`.
	#[error("the map's land is turned off")]
	Off,
	/// The source did not answer with a tile. Holds what went wrong, without
	/// the place that was asked for.
	#[error("the map's land source failed: {0}")]
	Source(&'static str),
}

/// The configured source cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{SOURCE_ENV} must be `off` or an https address")]
pub struct SourceError;

struct Kept {
	/// `GeoJSON`, gzipped.
	land: Arc<OnceCell<Bytes>>,
	since: Instant,
	used: u64,
}

#[derive(Default)]
struct Shelf {
	squares: HashMap<Tile, Kept>,
	turn: u64,
}

/// Where the land comes from, and what has been fetched of it.
pub struct MapLand {
	source: Option<Url>,
	http: reqwest::Client,
	/// The source's current address for a square, and since when.
	address: tokio::sync::Mutex<Option<(String, Instant)>>,
	shelf: Mutex<Shelf>,
	fetches: Semaphore,
}

impl MapLand {
	/// Reads [`SOURCE_ENV`], which defaults to `OpenFreeMap`.
	///
	/// # Errors
	///
	/// When the address is neither https nor on this machine.
	///
	/// # Panics
	///
	/// When the operating system has no working TLS set up.
	pub fn from_env(env: &HashMap<String, String>) -> Result<Self, SourceError> {
		let source = match env.get(SOURCE_ENV).map(|value| value.trim()) {
			Some("off") => None,
			None | Some("") => Some(OPEN_FREE_MAP),
			Some(address) => Some(address),
		};
		let source = source
			.map(|address| Url::parse(address).ok().filter(trusted).ok_or(SourceError))
			.transpose()?;
		let http = reqwest::Client::builder()
			.connect_timeout(Duration::from_secs(3))
			.timeout(Duration::from_secs(10))
			.redirect(redirect::Policy::none())
			.build()
			.expect("an HTTP client with timeouts builds");
		Ok(Self {
			source,
			http,
			address: tokio::sync::Mutex::new(None),
			shelf: Mutex::default(),
			fetches: Semaphore::new(FETCHES),
		})
	}

	/// One square as gzipped `GeoJSON`. People who ask for the same square at
	/// once share one fetch.
	///
	/// # Errors
	///
	/// [`LandError`] when the land is off or its source failed. Nothing is
	/// kept then, so the next request tries again.
	pub async fn square(&self, tile: Tile) -> Result<Bytes, LandError> {
		let source = self.source.as_ref().ok_or(LandError::Off)?;
		let land = self.slot(tile);
		let packed = land
			.get_or_try_init(|| async {
				let _turn = self
					.fetches
					.acquire()
					.await
					.map_err(|_| LandError::Source("closed"))?;
				let data = self.fetch(source, tile).await?;
				// A tile is someone else's data, so a panic over one stays here.
				tokio::task::spawn_blocking(move || pack(&tile::geojson(tile, data)?))
					.await
					.map_err(|_| LandError::Source("an unreadable tile"))?
			})
			.await?
			.clone();
		self.tidy();
		Ok(packed)
	}

	fn slot(&self, tile: Tile) -> Arc<OnceCell<Bytes>> {
		let mut held = self.shelf.lock().unwrap_or_else(PoisonError::into_inner);
		held.turn += 1;
		let used = held.turn;
		let new = || Kept {
			land: Arc::default(),
			since: Instant::now(),
			used,
		};
		let kept = held.squares.entry(tile).or_insert_with(new);
		if kept.since.elapsed() > FRESH {
			*kept = new();
		}
		kept.used = used;
		Arc::clone(&kept.land)
	}

	/// Lets go of the squares nobody has asked for in the longest time, and of
	/// the ones that failed.
	fn tidy(&self) {
		let mut held = self.shelf.lock().unwrap_or_else(PoisonError::into_inner);
		let size = |kept: &Kept| kept.land.get().map_or(0, Bytes::len);
		held.squares
			.retain(|_, kept| kept.land.initialized() || Arc::strong_count(&kept.land) > 1);
		let mut total: usize = held.squares.values().map(size).sum();
		while total > MOST_KEPT {
			let Some(oldest) = held
				.squares
				.iter()
				.min_by_key(|(_, kept)| kept.used)
				.map(|(tile, _)| *tile)
			else {
				return;
			};
			total -= held.squares.remove(&oldest).as_ref().map_or(0, size);
		}
	}

	async fn fetch(&self, source: &Url, tile: Tile) -> Result<Vec<u8>, LandError> {
		let address = self
			.address(source)
			.await?
			.replace("{z}", &tile.zoom.to_string())
			.replace("{x}", &tile.x.to_string())
			.replace("{y}", &tile.y.to_string());
		let data = self.get(&address).await;
		if data.is_err() {
			// The planet it names may be gone.
			*self.address.lock().await = None;
		}
		data
	}

	/// The address of a square, from the source's `TileJSON`.
	async fn address(&self, source: &Url) -> Result<String, LandError> {
		let mut known = self.address.lock().await;
		if let Some((address, since)) = &*known
			&& since.elapsed() < FRESH
		{
			return Ok(address.clone());
		}
		let about = self.get(source.as_str()).await?;
		let address = template(source, &about).ok_or(LandError::Source("not a TileJSON"))?;
		*known = Some((address.clone(), Instant::now()));
		Ok(address)
	}

	async fn get(&self, address: &str) -> Result<Vec<u8>, LandError> {
		let failed = |_| LandError::Source("no answer");
		let mut response = self.http.get(address).send().await.map_err(failed)?;
		match response.status() {
			StatusCode::OK => {}
			StatusCode::NO_CONTENT => return Ok(Vec::new()),
			_ => return Err(LandError::Source("refused")),
		}
		let mut data = Vec::new();
		while let Some(chunk) = response.chunk().await.map_err(failed)? {
			if chunk.len() > MOST_BYTES - data.len() {
				return Err(LandError::Source("too large an answer"));
			}
			data.extend_from_slice(&chunk);
		}
		Ok(data)
	}
}

/// Only https, or a server on this machine while developing.
fn trusted(address: &Url) -> bool {
	let local = match address.host() {
		Some(Host::Ipv4(ip)) => ip.is_loopback(),
		Some(Host::Ipv6(ip)) => ip.is_loopback(),
		Some(Host::Domain(name)) => name == "localhost",
		None => false,
	};
	address.scheme() == "https" || (address.scheme() == "http" && local)
}

/// The first address in a `TileJSON`, which must stay on the source's own host.
fn template(source: &Url, about: &[u8]) -> Option<String> {
	let about: serde_json::Value = serde_json::from_slice(about).ok()?;
	let address = about.get("tiles")?.get(0)?.as_str()?;
	let filled = ["{z}", "{x}", "{y}"]
		.iter()
		.try_fold(address.to_owned(), |address, part| {
			address.contains(part).then(|| address.replace(part, "0"))
		})?;
	let filled = Url::parse(&filled).ok()?;
	(filled.origin() == source.origin()).then(|| address.to_owned())
}

fn pack(land: &str) -> Result<Bytes, LandError> {
	let mut packed = GzEncoder::new(Vec::new(), Compression::default());
	packed
		.write_all(land.as_bytes())
		.and_then(|()| packed.finish())
		.map(Bytes::from)
		.map_err(|_| LandError::Source("an unpackable tile"))
}

/// Mounts `GET /api/map/{zoom}/{x}/{y}`.
pub fn router(land: Arc<MapLand>) -> Router {
	Router::new()
		.route("/api/map/{zoom}/{x}/{y}", get(get_square))
		.with_state(land)
}

async fn get_square(
	State(land): State<Arc<MapLand>>,
	Path((zoom, x, y)): Path<(u8, u32, u32)>,
	headers: HeaderMap,
) -> Response {
	let Some(tile) = Tile::new(zoom, x, y) else {
		return (StatusCode::NOT_FOUND, "no such square").into_response();
	};
	let packed = match land.square(tile).await {
		Ok(packed) => packed,
		Err(LandError::Off) => return (StatusCode::NOT_FOUND, "no map").into_response(),
		Err(error) => {
			tracing::warn!(%error, "the map's land is unavailable");
			let retry = [
				(header::RETRY_AFTER, "30"),
				(header::CACHE_CONTROL, "no-store"),
			];
			return (StatusCode::SERVICE_UNAVAILABLE, retry, "map unavailable").into_response();
		}
	};
	let about = [
		(header::CONTENT_TYPE, "application/geo+json"),
		(header::VARY, "accept-encoding"),
		(
			header::CACHE_CONTROL,
			"public, max-age=86400, stale-while-revalidate=604800",
		),
	];
	let gzip = headers
		.get_all(header::ACCEPT_ENCODING)
		.iter()
		.filter_map(|value| value.to_str().ok())
		.flat_map(|value| value.split(','))
		.map(|coding| coding.split(';').map(str::trim))
		.any(|mut coding| {
			coding.next() == Some("gzip") && !coding.any(|weight| matches!(weight, "q=0" | "q=0.0"))
		});
	if gzip {
		return (about, [(header::CONTENT_ENCODING, "gzip")], packed).into_response();
	}
	let mut plain = String::new();
	match GzDecoder::new(&*packed).read_to_string(&mut plain) {
		Ok(_) => (about, plain).into_response(),
		Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
	}
}
