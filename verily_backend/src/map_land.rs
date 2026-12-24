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
/// The longest a square waits for its turn.
const QUEUE: Duration = Duration::from_secs(10);
/// The most squares that are fetched or wait for it.
const LINE: usize = 256;
/// The most one answer of the source may hold, unpacked.
const MOST_BYTES: usize = 6 * 1024 * 1024;
/// The most kept in memory.
const MOST_KEPT: usize = 48 * 1024 * 1024;
/// The most squares kept, however small they are.
const MOST_SQUARES: usize = 4096;
/// How long a source that failed is left alone.
const PAUSE: Duration = Duration::from_secs(5);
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
	/// No square can be had: the source doesn't answer, says that it can't right
	/// now, or doesn't say where its squares are. Holds which.
	#[error("the map's land source is down: {0}")]
	Down(&'static str),
	/// Too many other squares are being fetched.
	#[error("too many squares of the map's land were asked for at once")]
	Busy,
}

/// The configured source cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{SOURCE_ENV} must be `off` or an https address")]
pub struct SourceError;

/// Gzipped `GeoJSON`, or why there is none and since when.
type Answer = Result<Bytes, (LandError, Instant)>;

struct Kept {
	land: Arc<OnceCell<Answer>>,
	since: Instant,
	used: u64,
}

#[derive(Default)]
struct Shelf {
	squares: HashMap<Tile, Kept>,
	turn: u64,
}

/// A request that waits for a square. It tidies up when it ends, also when the
/// phone hangs up before there is an answer.
struct Waiting<'a> {
	land: &'a MapLand,
	square: Arc<OnceCell<Answer>>,
}

impl Drop for Waiting<'_> {
	fn drop(&mut self) {
		// Tidying keeps a square that someone still waits for.
		drop(std::mem::take(&mut self.square));
		self.land.tidy();
	}
}

/// Where the land comes from, and what has been fetched of it.
pub struct MapLand {
	source: Option<Url>,
	http: reqwest::Client,
	/// The source's current address for a square, and since when.
	address: tokio::sync::Mutex<Option<(String, Instant)>>,
	/// Why the source was last found to be down, and when.
	down: Mutex<Option<(&'static str, Instant)>>,
	shelf: Mutex<Shelf>,
	line: Semaphore,
	fetches: Semaphore,
	queue: Duration,
	pause: Duration,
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
			down: Mutex::default(),
			shelf: Mutex::default(),
			line: Semaphore::new(LINE),
			fetches: Semaphore::new(FETCHES),
			queue: QUEUE,
			pause: PAUSE,
		})
	}

	/// The same land, whose source is asked again `pause` after it failed.
	#[must_use]
	pub fn with_pause(mut self, pause: Duration) -> Self {
		self.pause = pause;
		self
	}

	/// One square as gzipped `GeoJSON`. People who ask for the same square at
	/// once share one fetch.
	///
	/// # Errors
	///
	/// [`LandError`] when the land is off or its source failed. Everyone who
	/// asks in the next few seconds gets the same error at once.
	pub async fn square(&self, tile: Tile) -> Result<Bytes, LandError> {
		let source = self.source.as_ref().ok_or(LandError::Off)?;
		let waiting = Waiting {
			land: self,
			square: self.slot(tile),
		};
		// Counted from here, also for a request that takes over the fetch of
		// one that hung up.
		let by = tokio::time::Instant::now() + self.queue;
		waiting
			.square
			.get_or_init(|| async {
				let drawn = self.draw(source, tile, by).await;
				drawn.map_err(|error| (error, Instant::now()))
			})
			.await
			.clone()
			.map_err(|(error, _)| error)
	}

	async fn draw(
		&self,
		source: &Url,
		tile: Tile,
		by: tokio::time::Instant,
	) -> Result<Bytes, LandError> {
		self.up()?;
		let _place = self.line.try_acquire().map_err(|_| LandError::Busy)?;
		let _turn = tokio::time::timeout_at(by, self.fetches.acquire())
			.await
			.map_err(|_| LandError::Busy)?
			.map_err(|_| LandError::Source("closed"))?;
		// Whoever had the turn before may have found the source down.
		self.up()?;
		let data = self.fetch(source, tile).await?;
		// A tile is someone else's data, so a panic over one stays here.
		tokio::task::spawn_blocking(move || pack(&tile::geojson(tile, data)?))
			.await
			.map_err(|_| LandError::Source("an unreadable tile"))?
	}

	/// Fails while the source is left alone because it was down.
	fn up(&self) -> Result<(), LandError> {
		let down = self.down.lock().unwrap_or_else(PoisonError::into_inner);
		match *down {
			Some((why, since)) if since.elapsed() < self.pause => Err(LandError::Down(why)),
			_ => Ok(()),
		}
	}

	/// Whether `kept` still answers for its square. Only what is wrong with the
	/// square itself is remembered here. A source that is down has its own
	/// pause, and a line that was too long may be gone by now.
	fn lasts(&self, kept: &Kept) -> bool {
		match kept.land.get() {
			Some(Err((LandError::Source(_), failed))) => failed.elapsed() < self.pause,
			Some(Err(_)) => false,
			_ => kept.since.elapsed() <= FRESH,
		}
	}

	fn slot(&self, tile: Tile) -> Arc<OnceCell<Answer>> {
		let mut held = self.shelf.lock().unwrap_or_else(PoisonError::into_inner);
		held.turn += 1;
		let used = held.turn;
		let new = || Kept {
			land: Arc::default(),
			since: Instant::now(),
			used,
		};
		let kept = held.squares.entry(tile).or_insert_with(new);
		if !self.lasts(kept) {
			*kept = new();
		}
		kept.used = used;
		Arc::clone(&kept.land)
	}

	/// Lets go of the squares nobody has asked for in the longest time, and of
	/// failures that no longer count.
	fn tidy(&self) {
		let mut held = self.shelf.lock().unwrap_or_else(PoisonError::into_inner);
		let size = |kept: &Kept| match kept.land.get() {
			Some(Ok(land)) => land.len(),
			_ => 0,
		};
		held.squares.retain(|_, kept| match kept.land.get() {
			Some(Ok(_)) => true,
			Some(Err(_)) => self.lasts(kept),
			None => Arc::strong_count(&kept.land) > 1,
		});
		let mut total: usize = held.squares.values().map(size).sum();
		while total > MOST_KEPT || held.squares.len() > MOST_SQUARES {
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
		let address = self.address(source).await?;
		let data = match filled(source, &address, tile) {
			Some(address) => self.get(address).await,
			None => Err(LandError::Source("an address elsewhere")),
		};
		if data.is_err() {
			// The planet it names may be gone. Someone else may have found that
			// out, and more, in the meantime.
			let mut known = self.address.lock().await;
			if matches!(&*known, Some((current, _)) if *current == address) {
				*known = None;
			}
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
		// Whoever asked for it before may have found the source down.
		self.up()?;
		let about = self.get(source.clone()).await;
		let address = about.and_then(|about| {
			let address = template(&about).ok_or(LandError::Source("not a TileJSON"))?;
			let world = Tile {
				zoom: 0,
				x: 0,
				y: 0,
			};
			filled(source, &address, world)
				.map(|_| address)
				.ok_or(LandError::Source("a TileJSON for elsewhere"))
		});
		// Without it there is no square to be had at all.
		let address = address.map_err(|error| match error {
			LandError::Source(why) => self.found_down(why),
			error => error,
		});
		*known = address
			.as_ref()
			.ok()
			.map(|address| (address.clone(), Instant::now()));
		address
	}

	/// Leaves the source alone for a while.
	fn found_down(&self, why: &'static str) -> LandError {
		let mut down = self.down.lock().unwrap_or_else(PoisonError::into_inner);
		*down = Some((why, Instant::now()));
		LandError::Down(why)
	}

	/// An answer of the source. Notes when it is down.
	async fn get(&self, address: Url) -> Result<Vec<u8>, LandError> {
		self.ask(address).await.map_err(|error| match error {
			LandError::Down(why) => self.found_down(why),
			error => error,
		})
	}

	/// Unpacks the answer here. `reqwest` could do it, but that feature turns
	/// itself on for every client of this server, and the one that reads
	/// evidence must see the bytes as they are stored.
	async fn ask(&self, address: Url) -> Result<Vec<u8>, LandError> {
		let failed = |_| LandError::Down("no answer");
		let asked = self
			.http
			.get(address)
			.header(header::ACCEPT_ENCODING, "gzip");
		let mut response = asked.send().await.map_err(failed)?;
		match response.status() {
			StatusCode::OK => {}
			StatusCode::NO_CONTENT => return Ok(Vec::new()),
			StatusCode::TOO_MANY_REQUESTS => return Err(LandError::Down("too many requests")),
			status if status.is_server_error() => return Err(LandError::Down("a server error")),
			_ => return Err(LandError::Source("refused")),
		}
		let mut data = Vec::new();
		while let Some(chunk) = response.chunk().await.map_err(failed)? {
			if chunk.len() > MOST_BYTES - data.len() {
				return Err(LandError::Source("too large an answer"));
			}
			data.extend_from_slice(&chunk);
		}
		match response.headers().get(header::CONTENT_ENCODING) {
			None => Ok(data),
			Some(coding) if coding == "gzip" => unpack(&data),
			Some(_) => Err(LandError::Source("an unknown encoding")),
		}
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

/// The first address in a `TileJSON`, with room for a square in it. `None` for
/// one that counts its squares from the south, which would come out upside
/// down.
fn template(about: &[u8]) -> Option<String> {
	let about: serde_json::Value = serde_json::from_slice(about).ok()?;
	if about.get("scheme").is_some_and(|scheme| scheme != "xyz") {
		return None;
	}
	let address = about.get("tiles")?.get(0)?.as_str()?;
	["{z}", "{x}", "{y}"]
		.iter()
		.all(|part| address.contains(part))
		.then(|| address.to_owned())
}

/// The address of `tile`, which must be on the source's own host.
fn filled(source: &Url, template: &str, tile: Tile) -> Option<Url> {
	let address = template
		.replace("{z}", &tile.zoom.to_string())
		.replace("{x}", &tile.x.to_string())
		.replace("{y}", &tile.y.to_string());
	Url::parse(&address)
		.ok()
		.filter(|address| address.origin() == source.origin())
}

fn unpack(packed: &[u8]) -> Result<Vec<u8>, LandError> {
	let mut data = Vec::new();
	GzDecoder::new(packed)
		.take(MOST_BYTES as u64 + 1)
		.read_to_end(&mut data)
		.map_err(|_| LandError::Source("an unreadable answer"))?;
	if data.len() > MOST_BYTES {
		return Err(LandError::Source("too large an answer"));
	}
	Ok(data)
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
			let refused = |weight: &str| {
				let weight = weight.strip_prefix("q=").map(str::parse::<f32>);
				matches!(weight, Some(Ok(weight)) if weight <= 0.0)
			};
			coding.next() == Some("gzip") && !coding.any(refused)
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

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn a_square_that_failed_takes_no_room() {
		// Nothing listens here.
		let source = HashMap::from([(SOURCE_ENV.to_owned(), "http://127.0.0.1:1/".to_owned())]);
		let land = MapLand::from_env(&source)
			.unwrap()
			.with_pause(Duration::ZERO);
		for x in 0..4 {
			let square = Tile::new(3, x, 0).unwrap();
			assert!(land.square(square).await.is_err());
		}
		assert!(land.shelf.lock().unwrap().squares.is_empty());
	}

	#[tokio::test]
	async fn a_square_does_not_wait_forever_for_its_turn() {
		let mut land = MapLand::from_env(&HashMap::new()).unwrap();
		land.queue = Duration::from_millis(20);
		let all = u32::try_from(FETCHES).unwrap();
		let slow = land.fetches.acquire_many(all).await.unwrap();
		let square = Tile::new(3, 1, 2).unwrap();
		assert_eq!(land.square(square).await, Err(LandError::Busy));
		// Nor is it refused once there is a turn for it.
		drop(slow);
		*land.down.lock().unwrap() = Some(("a test", Instant::now()));
		assert_eq!(land.square(square).await, Err(LandError::Down("a test")));
	}

	#[tokio::test]
	async fn a_line_that_is_too_long_takes_nobody_else() {
		let land = MapLand::from_env(&HashMap::new()).unwrap();
		let all = u32::try_from(LINE).unwrap();
		let _others = land.line.acquire_many(all).await.unwrap();
		let start = Instant::now();
		let square = Tile::new(3, 1, 2).unwrap();
		assert_eq!(land.square(square).await, Err(LandError::Busy));
		assert!(start.elapsed() < QUEUE / 2, "it hears so at once");
		assert!(land.shelf.lock().unwrap().squares.is_empty());
	}

	#[tokio::test(start_paused = true)]
	async fn taking_over_from_someone_who_hung_up_does_not_start_the_wait_again() {
		let land = MapLand::from_env(&HashMap::new()).unwrap();
		let all = u32::try_from(FETCHES).unwrap();
		let _slow = land.fetches.acquire_many(all).await.unwrap();
		let square = Tile::new(3, 1, 2).unwrap();
		let nearly = Duration::from_secs(9);
		let start = tokio::time::Instant::now();
		let (first, second) = tokio::join!(
			tokio::time::timeout(nearly, land.square(square)),
			land.square(square),
		);
		assert!(first.is_err(), "hung up");
		assert_eq!(second, Err(LandError::Busy));
		let waited = start.elapsed();
		assert!(waited < QUEUE + Duration::from_secs(1), "{waited:?}");
	}

	#[tokio::test]
	async fn a_square_is_asked_for_again_as_soon_as_the_source_is() {
		// Nothing listens here, so the source's own address can't be read.
		let source = HashMap::from([(SOURCE_ENV.to_owned(), "http://127.0.0.1:1/".to_owned())]);
		let land = MapLand::from_env(&source).unwrap();
		let down = Err(LandError::Down("no answer"));
		for x in 0..2 {
			let square = Tile::new(3, x, 0).unwrap();
			assert_eq!(land.square(square).await, down);
		}
		// Only the source has a pause, and the squares have none of their own.
		assert_eq!(land.up().map(|()| Bytes::new()), down);
		assert!(land.shelf.lock().unwrap().squares.is_empty());
	}

	#[tokio::test]
	async fn a_late_answer_does_not_forget_a_newer_address() {
		use tokio::io::AsyncReadExt as _;
		use tokio::io::AsyncWriteExt as _;

		let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let host = format!("http://{}", slow.local_addr().unwrap());
		let source = Url::parse(&host).unwrap();
		let land = MapLand::from_env(&HashMap::new()).unwrap();
		let address = |planet| Some((format!("{host}/{planet}/{{z}}/{{x}}/{{y}}"), Instant::now()));
		*land.address.lock().await = address("old");
		let square = Tile::new(3, 1, 2).unwrap();
		let answer = async {
			let (mut call, _) = slow.accept().await.unwrap();
			let _ = call.read(&mut [0; 1024]).await.unwrap();
			*land.address.lock().await = address("new");
			let gone = b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n";
			call.write_all(gone).await.unwrap();
		};
		let (missing, ()) = tokio::join!(land.fetch(&source, square), answer);
		assert_eq!(missing, Err(LandError::Source("refused")));
		assert!(land.address.lock().await.is_some());

		let (missing, ()) = tokio::join!(land.fetch(&source, square), async {
			let (mut call, _) = slow.accept().await.unwrap();
			let _ = call.read(&mut [0; 1024]).await.unwrap();
			let gone = b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n";
			call.write_all(gone).await.unwrap();
		});
		assert_eq!(missing, Err(LandError::Source("refused")));
		assert!(land.address.lock().await.is_none(), "it was this one");
	}

	#[test]
	fn squares_with_nothing_in_them_do_not_pile_up() {
		let land = MapLand::from_env(&HashMap::new()).unwrap();
		let many = u32::try_from(MOST_SQUARES).unwrap() + 3;
		let squares = (0..many).map(|x| Tile::new(MAX_ZOOM, x, 0).unwrap());
		for (used, tile) in (0..).zip(squares.clone()) {
			let kept = Kept {
				land: Arc::new(OnceCell::new_with(Some(Ok(Bytes::new())))),
				since: Instant::now(),
				used,
			};
			land.shelf.lock().unwrap().squares.insert(tile, kept);
		}
		land.tidy();
		let held = land.shelf.lock().unwrap();
		assert_eq!(held.squares.len(), MOST_SQUARES);
		let dropped = squares.filter(|tile| !held.squares.contains_key(tile));
		assert_eq!(dropped.map(|tile| tile.x).collect::<Vec<_>>(), [0, 1, 2]);
	}

	#[test]
	fn a_source_that_counts_from_the_south_is_refused() {
		let about = |scheme: &str| {
			let tiles = r#""tiles":["https://tiles.example/{z}/{x}/{y}"]"#;
			template(format!("{{{scheme}{tiles}}}").as_bytes())
		};
		assert!(about("").is_some());
		assert!(about(r#""scheme":"xyz","#).is_some());
		assert!(about(r#""scheme":"tms","#).is_none());
	}

	#[tokio::test]
	async fn a_square_nobody_waits_for_any_more_takes_no_room() {
		// This one takes the call and never says a word.
		let quiet = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = format!("http://{}/", quiet.local_addr().unwrap());
		let land = MapLand::from_env(&HashMap::from([(SOURCE_ENV.to_owned(), address)])).unwrap();
		let square = Tile::new(3, 1, 2).unwrap();
		let hang_up = Duration::from_millis(50);
		let (first, second) = tokio::join!(
			tokio::time::timeout(hang_up, land.square(square)),
			tokio::time::timeout(hang_up, land.square(square)),
		);
		assert!(first.is_err() && second.is_err(), "nobody got an answer");
		assert!(land.shelf.lock().unwrap().squares.is_empty());
	}

	#[test]
	fn no_square_has_an_address_away_from_the_source() {
		let source = Url::parse("https://tiles.example/planet").unwrap();
		let square = |zoom| Tile::new(zoom, 0, 0).unwrap();
		let at = |template, zoom| filled(&source, template, square(zoom));
		let own = at("https://tiles.example/{z}/{x}/{y}.pbf", 3).unwrap();
		assert_eq!(own.as_str(), "https://tiles.example/3/0/0.pbf");
		// Port 0443 is the source's own, and port 1443 is not.
		let port = "https://tiles.example:{z}443/{x}/{y}";
		assert!(at(port, 0).is_some());
		assert!(at(port, 1).is_none());
		assert!(at("https://tiles.example.{x}.example/{z}/{y}", 0).is_none());
	}
}
