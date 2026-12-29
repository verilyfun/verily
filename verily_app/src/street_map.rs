//! A map with streets, for every screen that shows a place.
//!
//! Skribble draws it. The streets, water, parks and names come from Verily's
//! own server, one square at a time, so no map company learns who looks
//! where. A map without them is plain paper with its pins, so nothing on a
//! screen waits for them.

use std::f64::consts::PI;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use leptoskit::component;
use leptoskit::native::LinkTarget;
use leptoskit::native::Role;
use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::query::QueryScope;
use leptoskit::query::try_sleep;
use leptoskit::query::use_queries;
use leptoskit::reactive::Executor;
use leptoskit::yoga::Dimension;
use leptoskit_skribble::FillStyle;
use leptoskit_skribble::Shape;
use leptoskit_skribble::Sketch;
use leptoskit_skribble::maps::Basemap;
use leptoskit_skribble::maps::Camera;
use leptoskit_skribble::maps::MapStyle;
use leptoskit_skribble::maps::OnCamera;
use leptoskit_skribble::maps::TILE_SIZE;
use leptoskit_skribble::maps::WiredMap;
use leptoskit_skribble::maps::WiredMapPanControls;
use leptoskit_skribble::maps::WiredMapZoomControls;
use leptoskit_skribble::maps::geojson;

use crate::l10n::use_l10n;
use crate::state::remember;
use crate::theme;

/// The smallest squares the server answers with. Closer maps enlarge them.
const DEEPEST: f64 = 14.0;
/// The server's own cache keeps a square this long.
const FRESH: Duration = Duration::from_hours(24);
/// Metres around the Earth.
pub(crate) const EQUATOR: f64 = 40_075_016.7;
/// Room for the zoom buttons at a map's right edge.
pub(crate) const CONTROLS: f32 = 56.0;
/// Room for the credit at a map's lower edge.
pub(crate) const CREDIT: f32 = 18.0;

/// Width and height, in points.
pub(crate) type Size = (f32, f32);

/// How often a frame is moved until it hears its size, and how long it waits
/// each time.
const NUDGES: u32 = 20;
const NUDGE_EVERY: Duration = Duration::from_millis(100);

/// The room a map has on its screen, known once it is laid out.
///
/// LeptosKit's phone apps can lose the first layout of a screen that someone
/// opened with a button that is gone from the new screen. This was seen with
/// 0.5.1, and nobody has looked on a phone since. The host lays the screen out
/// a second time to let go of the button, and forgets what changed the first
/// time. Only a frame that changes again is reported, so a frame nobody
/// measured moves by a point until its size arrives.
#[derive(Clone, Copy)]
pub(crate) struct Room {
	size: RwSignal<Option<Size>>,
	nudged: RwSignal<bool>,
	nudging: RwSignal<bool>,
}

impl Room {
	pub(crate) fn new(key: &str) -> Self {
		Self {
			size: remember(&format!("{key}.room"), || None),
			nudged: remember(&format!("{key}.nudged"), || false),
			nudging: remember(&format!("{key}.nudging"), || false),
		}
	}

	pub(crate) fn size(self) -> Option<Size> {
		self.size.get()
	}

	/// `frame`, which tells this room its size.
	pub(crate) fn measure(self, frame: Element) -> Element {
		let frame = frame.on_layout(move |rect| {
			if rect.width > 0.0 && rect.height > 0.0 {
				self.set((rect.width, rect.height));
			}
		});
		if !cfg!(all(target_arch = "wasm32", feature = "native")) || self.size.get().is_some() {
			return frame;
		}
		if !self.nudging.get_untracked() {
			self.nudging.set(true);
			Executor::spawn_local(self.nudge(|| try_sleep(NUDGE_EVERY)));
		}
		if self.nudged.get() {
			frame.class("mt-px")
		} else {
			frame
		}
	}

	/// Moves the frame there and back until its size is known, or until it
	/// clearly isn't on the screen.
	async fn nudge<F: Future>(self, wait: impl Fn() -> F) {
		for _ in 0..NUDGES {
			wait().await;
			if self.size.try_get_untracked() != Some(None) {
				break;
			}
			let Some(nudged) = self.nudged.try_get_untracked() else {
				break;
			};
			self.nudged.set(!nudged);
		}
		if self.nudging.try_get_untracked().is_some() {
			self.nudging.set(false);
		}
	}

	pub(crate) fn set(self, size: Size) {
		if self
			.size
			.try_get_untracked()
			.is_some_and(|known| known != Some(size))
		{
			self.size.set(Some(size));
		}
	}
}

/// Metres on the ground for each point of the map, at its centre.
pub(crate) fn metres(camera: Camera) -> f64 {
	EQUATOR * camera.center.lat.to_radians().cos() / camera.world_size()
}

/// A hatched circle on a map, both measured in the map's points.
pub(crate) fn area((x, y): (f32, f32), radius: f32) -> Element {
	let side = 2.0 * radius + 4.0;
	let middle = f64::from(side) / 2.0;
	Sketch::builder()
		.width(side)
		.height(side)
		.shapes(vec![Shape::circle(middle, middle, f64::from(2.0 * radius))])
		.theme(theme::Role::Place.pen())
		.stroke(theme::Role::Place.tone())
		.fill(theme::Role::Place.tone())
		.fill_style(FillStyle::Hachure)
		.seed(133)
		.class("absolute opacity-60")
		.build()
		.test_id("map-area")
		.with_style(|style| {
			style.inset.left = Dimension::Points(x - side / 2.0);
			style.inset.top = Dimension::Points(y - side / 2.0);
		})
}

/// Where the tip of [`filled_pin`] is, from its top left corner.
pub(crate) const PIN_TIP: (f32, f32) = (22.0, 40.0);

/// A pin filled with place green, 44 points square.
pub(crate) fn filled_pin(seed: i64) -> Element {
	let part = |shape, tone, seed| {
		Sketch::builder()
			.width(44.0)
			.height(44.0)
			.shapes(vec![shape])
			.theme(theme::Role::Place.pen())
			.stroke(tone)
			.fill(tone)
			.fill_style(FillStyle::Solid)
			.seed(seed)
			.class("absolute left-0 top-0")
			.build()
	};
	let body = Shape::polygon([
		(22.0, 40.0),
		(10.0, 24.0),
		(8.0, 16.0),
		(12.0, 8.0),
		(22.0, 4.0),
		(32.0, 8.0),
		(36.0, 16.0),
		(34.0, 24.0),
	]);
	let hole = Shape::circle(22.0, 17.0, 9.0);
	View()
		.class("absolute left-0 top-0 w-11 h-11")
		.aria_hidden(true)
		.child(part(body, theme::Role::Place.tone(), seed))
		.child(part(hole, verily_ink::PAPER, seed + 1))
}

/// One square of the web's usual map grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Square {
	zoom: u32,
	x: u32,
	y: u32,
}

impl Square {
	/// The squares under a map that shows `camera`: at most four on a phone.
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "a square's place in a grid of at most 16,384 by 16,384"
	)]
	fn under(camera: Camera, (width, height): Size) -> Vec<Self> {
		let zoom = camera.zoom.clamp(0.0, DEEPEST).floor();
		let grid = 2f64.powf(zoom);
		let side = TILE_SIZE * 2f64.powf(camera.zoom - zoom);
		let latitude = camera.center.lat.to_radians();
		let east = (camera.center.lng / 360.0 + 0.5) * grid;
		let south = (0.5 - latitude.tan().asinh() / (2.0 * PI)) * grid;
		let reach_x = (f64::from(width) / side / 2.0).min(grid / 2.0);
		let reach_y = f64::from(height) / side / 2.0;
		let first = |edge: f64| edge.floor().max(0.0) as u32;
		let last = |edge: f64| (edge.ceil() - 1.0).clamp(0.0, grid - 1.0) as u32;

		let columns = (east + reach_x).ceil() - (east - reach_x).floor();
		let columns = columns.min(grid) as u32;
		// Past the date line comes the other side of the world.
		let west = (east - reach_x).floor().rem_euclid(grid) as u32;
		let rows = first(south - reach_y)..=last(south + reach_y);
		rows.flat_map(|y| {
			(0..columns).map(move |column| Self {
				zoom: zoom as u32,
				x: (west + column) % grid as u32,
				y,
			})
		})
		.collect()
	}
}

/// The square could not be fetched.
#[derive(Clone, Copy, Debug)]
struct Unavailable;

fn land() -> QueryScope<Square, Arc<Basemap>, Unavailable> {
	QueryScope::new(|Square { zoom, x, y }: Square| async move {
		match get(format!("/api/map/{zoom}/{x}/{y}")).await {
			Some((200, text)) => geojson::basemap(&text)
				.map(Arc::new)
				.map_err(|_| Unavailable),
			// This server has no streets.
			Some((404, _)) => Ok(Arc::default()),
			_ => Err(Unavailable),
		}
	})
	.with_name("map.land")
	.with_stale_time(FRESH)
}

/// The status and the text of an answer from Verily's server.
#[cfg(all(target_arch = "wasm32", feature = "web"))]
fn get(path: String) -> impl Future<Output = Option<(u16, String)>> + Send {
	use wasm_bindgen::JsCast as _;
	use wasm_bindgen_futures::JsFuture;

	// The browser runs one thread, so its futures needn't be `Send`.
	send_wrapper::SendWrapper::new(async move {
		let asked = web_sys::window()?.fetch_with_str(&path);
		let answer: web_sys::Response = JsFuture::from(asked).await.ok()?.dyn_into().ok()?;
		let text = JsFuture::from(answer.text().ok()?).await.ok()?;
		Some((answer.status(), text.as_string()?))
	})
}

/// The status and the text of an answer from Verily's server.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
async fn get(path: String) -> Option<(u16, String)> {
	use std::io::Read as _;

	use leptoskit_plugin_http::Header;
	use leptoskit_plugin_http::Request;
	use leptoskit_plugin_http::guest::HttpClient;

	let mut request = Request::get(format!("{}{path}", crate::native_origin()?));
	// A quarter of the bytes on a phone's connection. The plugin hands over
	// what arrived, still packed.
	request.headers.push(Header {
		name: "accept-encoding".to_owned(),
		value: b"gzip".to_vec(),
	});
	let answer = HttpClient::connect().ok()?.execute(request).await.ok()?;
	let packed = answer.headers.iter().any(|header| {
		header.name.eq_ignore_ascii_case("content-encoding") && header.value == b"gzip"
	});
	let text = if packed {
		let mut text = String::new();
		flate2::read::GzDecoder::new(&answer.body[..])
			.read_to_string(&mut text)
			.ok()?;
		text
	} else {
		String::from_utf8(answer.body).ok()?
	};
	Some((answer.status, text))
}

/// Nothing fetches streets on the server or in a test.
#[cfg(not(all(target_arch = "wasm32", any(feature = "web", feature = "native"))))]
async fn get(_: String) -> Option<(u16, String)> {
	None
}

/// The land a map drew last.
#[derive(Default)]
struct Shown {
	squares: Vec<Square>,
	/// What each square held, so that a refreshed one is drawn again.
	lands: Vec<Arc<Basemap>>,
	land: Arc<Basemap>,
}

/// The land under a map, from whichever of its squares have arrived.
///
/// A new zoom needs new squares. The old ones stay until all of those are
/// here, so the map never blinks.
fn land_under(key: &str, camera: Camera, size: Size) -> Arc<Basemap> {
	let wanted = Square::under(camera, size);
	let asked = wanted.clone();
	let answers = use_queries(land(), move || asked.clone()).handles();
	let settled = answers.iter().all(|answer| !answer.is_pending());
	let (squares, lands): (Vec<_>, Vec<_>) = wanted
		.iter()
		.zip(&answers)
		.filter_map(|(square, answer)| Some((*square, answer.data()?)))
		.unzip();

	let shown = remember(&format!("{key}.land"), || {
		Arc::new(Mutex::new(Shown::default()))
	});
	let shown = shown.get_untracked();
	let mut shown = shown.lock().unwrap_or_else(PoisonError::into_inner);
	let same_zoom = shown
		.squares
		.first()
		.zip(squares.first())
		.is_none_or(|(old, new)| old.zoom == new.zoom);
	let same = squares == shown.squares
		&& lands
			.iter()
			.zip(&shown.lands)
			.all(|(new, old)| Arc::ptr_eq(new, old));
	if !squares.is_empty() && !same && (settled || same_zoom) {
		let land = lands
			.iter()
			.fold(Basemap::default(), |land, square| land.join(square));
		*shown = Shown {
			squares,
			lands,
			land: Arc::new(land),
		};
	}
	Arc::clone(&shown.land)
}

/// `next`, or as much of the way there as `closest` allows.
///
/// A zoom around a finger or a wheel also moves the middle of the map. Cutting
/// only the zoom would leave that move, and slide the map.
fn no_closer(camera: Camera, next: Camera, closest: f64, (width, height): Size) -> Camera {
	if next.zoom <= closest {
		return next;
	}
	if camera.zoom >= closest {
		return camera;
	}
	let moved = |zoom: f64| 1.0 - 2f64.powf(camera.zoom - zoom);
	let part = (moved(closest) / moved(next.zoom)) as f32;
	let (x, y) = camera.project(next.center, width, height);
	let (middle_x, middle_y) = (width / 2.0, height / 2.0);
	let center = camera.unproject(
		middle_x + (x - middle_x) * part,
		middle_y + (y - middle_y) * part,
		width,
		height,
	);
	Camera::new(center, closest)
}

/// Names every street map for `app.css`, which keeps the browser from
/// scrolling or zooming the page with a finger on one. `LeptosKit` has no class
/// for that.
const STREET_MAP: &str = "street-map";

/// A map that fills its frame, with zoom buttons and the credit its data asks
/// for. Fingers drag it in a browser, and not yet in the iPhone and Android
/// apps, so put [`moves`] beside it.
#[component]
pub(crate) fn StreetMap(
	/// Names what this map remembers between rebuilds.
	key: &'static str,
	/// The frame's size, from its [`Room`].
	size: Size,
	/// Where the map looks.
	camera: Camera,
	/// Receives where someone moved it to.
	on_camera: OnCamera,
	/// How close it goes.
	closest: f64,
	/// What the zoom buttons keep in its place, when it is on the map.
	#[prop(optional)]
	held: Option<(f32, f32)>,
	/// How much closer one press of a zoom button goes.
	#[prop(default = 1.0)]
	zoom_step: f64,
	/// What stands on the map, placed with [`Camera::project`]. A drag that
	/// starts on one moves the map too.
	#[prop(default = Vec::new())]
	marks: Vec<Element>,
) -> Element {
	let l = use_l10n();
	let move_to: OnCamera = Arc::new(move |next: Camera| {
		on_camera(no_closer(camera, next, closest, size));
	});
	let zoom_to = Arc::clone(&move_to);
	let held = held
		.filter(|(x, y)| (0.0..size.0).contains(x) && (0.0..size.1).contains(y))
		.unwrap_or((size.0 / 2.0, size.1 / 2.0));
	let credit = |words: &str, address: &str| {
		Pressable(words)
			.href(address)
			.target(LinkTarget::NewTab)
			.role(Role::Link)
			.child(
				Text(words)
					.class("text-[10px] leading-[1.4]")
					.class(theme::ink()),
			)
	};
	View()
		.test_id(STREET_MAP)
		.class("absolute inset-0 overflow-hidden rounded-3xl")
		.child(
			WiredMap::builder()
				.camera(camera)
				.width(size.0)
				.height(size.1)
				.basemap(land_under(key, camera, size))
				.background(MapStyle {
					graticule: Some(theme::Role::Place.wash()),
					..MapStyle::tinted(verily_ink::LAND, theme::PEN)
				})
				.marks(marks)
				.on_camera(move_to)
				.theme(verily_ink::MAP)
				.seed(125)
				.build(),
		)
		.child(
			WiredMapZoomControls::builder()
				.zoom(camera.zoom)
				.step(zoom_step)
				.on_zoom(move |zoom: f64| {
					zoom_to(camera.zoomed_at(zoom, held, size.0, size.1));
				})
				.labels([l.map_zoom_in().to_owned(), l.map_zoom_out().to_owned()])
				.theme(theme::PEN)
				.seed(127)
				.class("absolute right-1.5 top-1.5")
				.build(),
		)
		.child(
			View()
				.class("absolute left-0 bottom-0 flex-row gap-1.5 rounded-tr-xl pl-3 pr-2 py-0.5")
				.class(verily_ink::tone_class("bg", verily_ink::LAND))
				.child(credit(l.map_credit_tiles(), "https://openmaptiles.org/"))
				.child(credit(
					l.map_credit_data(),
					"https://www.openstreetmap.org/copyright",
				)),
		)
}

/// Four arrows that move a map without a drag, `step` points at a time.
pub(crate) fn moves(camera: Camera, on_camera: OnCamera, step: f32) -> Element {
	let l = use_l10n();
	WiredMapPanControls::builder()
		.camera(camera)
		.step(step)
		.on_camera(move |next| on_camera(next))
		.labels(
			[
				l.map_move_west(),
				l.map_move_north(),
				l.map_move_south(),
				l.map_move_east(),
			]
			.map(str::to_owned),
		)
		.theme(theme::PEN)
		.seed(129)
		.build()
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;
	use std::future::ready;
	use std::pin::pin;
	use std::task::Context;
	use std::task::Waker;

	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_skribble::maps::LatLng;

	use super::*;

	const PHONE: Size = (358.0, 286.0);

	fn under(latitude: f64, longitude: f64, zoom: f64, size: Size) -> Vec<(u32, u32, u32)> {
		Square::under(Camera::new(LatLng::new(latitude, longitude), zoom), size)
			.into_iter()
			.map(|square| (square.zoom, square.x, square.y))
			.collect()
	}

	#[test]
	fn a_finger_moves_the_map_and_not_the_page() {
		let ours = include_str!("../../assets/app.css");
		let rule = format!("[data-testid=\"{STREET_MAP}\"] {{\n\ttouch-action: none;\n}}");
		assert!(ours.contains(&rule), "{rule}");
	}

	#[test]
	fn a_zoom_past_the_closest_stops_there_around_the_same_point() {
		let finger = (40.0, 250.0);
		let zoomed = |camera: Camera, zoom| camera.zoomed_at(zoom, finger, PHONE.0, PHONE.1);
		let london = LatLng::new(51.507_4, -0.127_8);

		let closest = Camera::new(london, 18.0);
		let on = |next| no_closer(closest, next, 18.0, PHONE);
		assert_eq!(on(zoomed(closest, 19.0)), closest, "the map slid");
		let dragged = closest.dragged(12.0, 5.0);
		assert_eq!(on(dragged), dragged, "a drag still moves it");

		let before = Camera::new(london, 17.4);
		let stopped = no_closer(before, zoomed(before, 19.0), 18.0, PHONE);
		let exact = zoomed(before, 18.0);
		assert_eq!(stopped.zoom, 18.0);
		let (x, y) = stopped.project(exact.center, PHONE.0, PHONE.1);
		let away = (x - PHONE.0 / 2.0).hypot(y - PHONE.1 / 2.0);
		assert!(away < 0.1, "{away}");
	}

	#[test]
	fn a_frame_moves_until_its_size_arrives() {
		let owner = Owner::new();
		owner.set();
		let room = Room::new("test.map");
		let waits = Cell::new(0);
		let run = |answer_after: Option<u32>| {
			waits.set(0);
			let nudge = room.nudge(|| {
				waits.set(waits.get() + 1);
				if Some(waits.get()) == answer_after {
					room.set(PHONE);
				}
				ready(())
			});
			assert!(
				pin!(nudge)
					.poll(&mut Context::from_waker(Waker::noop()))
					.is_ready()
			);
		};

		// A map that isn't on the screen gives up, and may start again later.
		run(None);
		assert_eq!((waits.get(), room.size()), (NUDGES, None));
		assert!(!room.nudging.get_untracked());

		run(Some(3));
		assert_eq!((waits.get(), room.size()), (3, Some(PHONE)));
		assert!(!room.nudged.get_untracked() && !room.nudging.get_untracked());
		drop(owner);
	}

	#[test]
	fn a_map_asks_for_the_squares_under_it_and_no_more() {
		// Trafalgar Square, near the middle of its square.
		assert_eq!(
			under(51.508, -0.128, 14.0, (40.0, 40.0)),
			[(14, 8186, 5448)]
		);
		// Closer than the server's smallest squares.
		assert_eq!(
			under(51.508, -0.128, 16.0, (40.0, 40.0)),
			[(14, 8186, 5448)]
		);
		// Between two zooms a square is drawn larger, never smaller.
		assert_eq!(
			under(51.508, -0.128, 13.9, (40.0, 40.0)),
			[(13, 4093, 2724)]
		);
		for zoom in [2.0, 7.3, 11.5, 14.0, 15.0] {
			let squares = under(51.5, -0.12, zoom, PHONE);
			assert!((1..=4).contains(&squares.len()), "{zoom}: {squares:?}");
		}
	}

	#[test]
	fn a_map_at_the_edge_of_the_world_stays_on_the_grid() {
		// West of the date line, then what lies east of it.
		assert_eq!(
			under(10.0, 180.0, 1.0, (40.0, 40.0)),
			[(1, 1, 0), (1, 0, 0)]
		);
		assert_eq!(
			under(10.0, -180.0, 1.0, (40.0, 40.0)),
			[(1, 1, 0), (1, 0, 0)]
		);
		assert_eq!(under(0.0, 0.0, 0.0, (1200.0, 800.0)), [(0, 0, 0)]);
		assert_eq!(under(0.0, 0.0, 1.0, (4000.0, 3000.0)).len(), 4);
		for latitude in [-90.0, 90.0] {
			let squares = under(latitude, 0.0, 5.0, PHONE);
			assert!(!squares.is_empty(), "nothing at {latitude}");
			for (zoom, x, y) in squares {
				assert!(zoom == 5 && x < 32 && y < 32);
			}
		}
	}

	#[test]
	fn the_old_streets_stay_until_every_new_one_is_here() {
		crate::test_runtime::install();
		let owner = Owner::new();
		owner.with(|| {
			crate::Shared::new().provide();
			let client = use_query_client();
			let arrive = |(zoom, x, y): (u32, u32, u32)| {
				let street = format!(
					r#"{{"type": "Feature", "properties": {{"kind": "minor_road"}}, "geometry":
						{{"type": "LineString", "coordinates": [[{x}, {y}], [{x}.5, {y}]]}}}}"#,
				);
				let street = Arc::new(geojson::basemap(&street).unwrap());
				client.set_query_data(&land(), Square { zoom, x, y }, street);
			};
			let far = Camera::new(LatLng::new(0.0, 0.0), 2.0);
			let close = Camera::new(LatLng::new(0.0, 0.0), 3.0);
			let look = |camera| land_under("test", camera, PHONE);

			assert!(look(far).is_empty(), "nothing has arrived");
			arrive((2, 1, 1));
			let first = look(far);
			assert!(!first.is_empty(), "one square is better than none");
			for square in [(2, 2, 1), (2, 1, 2), (2, 2, 2)] {
				arrive(square);
			}
			let all = look(far);
			assert!(!Arc::ptr_eq(&first, &all));
			assert!(
				Arc::ptr_eq(&all, &look(far)),
				"a rebuild draws nothing again"
			);

			arrive((2, 1, 1));
			let refreshed = look(far);
			assert!(!Arc::ptr_eq(&all, &refreshed), "old streets stayed");
			let all = refreshed;

			arrive((3, 3, 3));
			assert!(Arc::ptr_eq(&all, &look(close)), "the map blinked");
			for square in [(3, 4, 3), (3, 3, 4), (3, 4, 4)] {
				arrive(square);
			}
			assert!(!Arc::ptr_eq(&all, &look(close)));
		});
	}
}
