//! The Do map: public grid cells on real streets. It never shows an exact
//! place or the person's own position.

use std::collections::BTreeSet;
use std::sync::Arc;

use leptoskit::native::{Live, Role as AriaRole};
use leptoskit::prelude::{Element, Get, Pressable, Set, Text, View};
use leptoskit::yoga::Dimension;
use leptoskit_skribble::maps::{Camera, LatLng, LatLngBounds, OnCamera};
use leptoskit_skribble::{FillStyle, Shape, Sketch};
use verily_ink::sketches;

use super::CatalogueCard;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::{ActionCard, ActionMapPin, MapCell};
use crate::routes::Navigation;
use crate::state::remember;
use crate::street_map::{self, Room, Size, StreetMap};
use crate::theme::{self, Role};

/// Until the map is laid out, group as on the smallest phone.
const SMALLEST: Size = (280.0, 224.0);
/// Half a pin and its halo, so no pin starts at an edge.
const INSET: f32 = 28.0;
/// Half the side of a pin's target.
const REACH: f32 = 22.0;
/// How close the map opens: enough streets to know the area by.
const OPENING_ZOOM: f64 = 13.5;
/// Places are rounded to about half a kilometre, so closer streets would
/// promise an exact spot.
const CLOSEST: f64 = 15.0;

#[derive(Debug)]
struct Marker {
	x: f32,
	y: f32,
	indices: Vec<usize>,
}

fn center(cell: MapCell) -> LatLng {
	let (latitude, longitude) = cell.center();
	LatLng::new(latitude, longitude)
}

/// The camera that shows every cell beside the zoom buttons and above the
/// credit.
///
/// It cuts the longitude circle in its largest empty gap, so neighbouring
/// cells across the date line stay together.
fn fit(cells: &[MapCell], (width, height): Size) -> Camera {
	const WORLD: i32 = 360 * MapCell::PER_DEGREE;
	let mut east: Vec<_> = cells.iter().map(|cell| cell.east).collect();
	east.sort_unstable();
	let north = cells.iter().map(|cell| cell.north);
	let (Some(&first), Some(south), Some(north)) = (east.first(), north.clone().min(), north.max())
	else {
		return Camera::default();
	};
	east.push(first + WORLD);
	let (last, west) = east
		.windows(2)
		.map(|pair| (pair[0], pair[1]))
		.max_by_key(|(from, to)| to - from)
		.unwrap_or((first, first));
	// The same cell a full turn further east would round to another longitude,
	// and a single place could then span the whole world.
	let west = if west == first + WORLD { first } else { west };
	let bounds = LatLngBounds::new(
		center(MapCell {
			north: south,
			east: west,
		})
		.wrapped(),
		center(MapCell { north, east: last }).wrapped(),
	);
	let (right, bottom) = (street_map::CONTROLS, street_map::CREDIT);
	let camera = Camera::fit(bounds, width - right, height - bottom, INSET);
	Camera::new(camera.center, camera.zoom.min(OPENING_ZOOM)).dragged(-right / 2.0, -bottom / 2.0)
}

/// Pins whose targets would overlap share one. Moving the map keeps the
/// groups, and zooming in splits them.
fn group(cells: &[MapCell], camera: Camera, (width, height): Size) -> Vec<Marker> {
	let mut markers: Vec<Marker> = Vec::new();
	for (index, cell) in cells.iter().enumerate() {
		let (x, y) = camera.project(center(*cell), width, height);
		// Keep each group anchored at its first actual cell. Moving an
		// anchor after a merge could cover another button.
		if let Some(marker) = markers
			.iter_mut()
			.find(|m| (m.x - x).abs() < 48.0 && (m.y - y).abs() < 48.0)
		{
			marker.indices.push(index);
		} else {
			markers.push(Marker {
				x,
				y,
				indices: vec![index],
			});
		}
	}
	markers
}

/// Each cell once, wherever the actions in it are in the list.
fn distinct(cells: impl Iterator<Item = MapCell>) -> impl Iterator<Item = MapCell> {
	let cells: BTreeSet<_> = cells.map(|cell| (cell.north, cell.east)).collect();
	cells
		.into_iter()
		.map(|(north, east)| MapCell { north, east })
}

/// Metres on the ground for each point of the map, at its centre.
fn metres(camera: Camera) -> f64 {
	40_075_016.7 * camera.center.lat.to_radians().cos() / camera.world_size()
}

/// How far from the middle of `cell` its place can be, in points of the map.
fn doubt(cell: MapCell, camera: Camera) -> f32 {
	let (latitude, _) = cell.center();
	let half = 0.5 / f64::from(MapCell::PER_DEGREE);
	// Reaches the corners of the cell.
	let degrees = half.hypot(half * latitude.to_radians().cos());
	(degrees * 40_075_016.7 / 360.0 / metres(camera)) as f32
}

/// The hatched circle that the place under a pin is somewhere inside of. It
/// appears once it is larger than the pin.
fn surroundings(cell: MapCell, camera: Camera, (width, height): Size) -> Option<Element> {
	let radius = doubt(cell, camera);
	if radius < REACH * 1.5 {
		return None;
	}
	let (x, y) = camera.project(center(cell), width, height);
	let side = 2.0 * radius + 4.0;
	let middle = f64::from(side) / 2.0;
	Some(
		Sketch::builder()
			.width(side)
			.height(side)
			.shapes(vec![Shape::circle(middle, middle, f64::from(2.0 * radius))])
			.theme(Role::Place.pen())
			.stroke(Role::Place.tone())
			.fill(Role::Place.tone())
			.fill_style(FillStyle::Hachure)
			.seed(133)
			.class("absolute opacity-60")
			.build()
			.with_style(|style| {
				style.inset.left = Dimension::Points(x - side / 2.0);
				style.inset.top = Dimension::Points(y - side / 2.0);
			}),
	)
}

pub(super) fn actions(
	navigation: Navigation,
	cards: Vec<ActionCard>,
	pins: Vec<ActionMapPin>,
) -> Element {
	let l = use_l10n();
	// Responses can refresh independently. A pin can only open a card that
	// is still in the filtered list, and unplaced cards remain in List.
	let placed: Vec<_> = cards
		.into_iter()
		.filter_map(|card| {
			let pin = pins.iter().find(|pin| pin.action_id == card.id)?;
			Some((card, pin))
		})
		.collect();
	if placed.is_empty() {
		return chrome::Empty(
			l.do_map_empty_title(),
			l.do_map_empty_body(),
			Some(sketches::pin(44.0, 124)),
		);
	}
	let cells: Vec<_> = placed.iter().map(|(_, pin)| pin.cell).collect();
	let room = Room::new("do.map");
	let size = room.size().unwrap_or(SMALLEST);
	// Where someone moved the map to, for as long as it shows these places.
	let moved = remember("do.map.camera", || None::<(Vec<MapCell>, Camera)>);
	let held = moved
		.get()
		.filter(|(places, _)| *places == cells)
		.map(|(_, camera)| camera);
	let camera = held.unwrap_or_else(|| fit(&cells, size));
	let move_to: OnCamera = {
		let cells = cells.clone();
		Arc::new(move |camera| moved.set(Some((cells.clone(), camera))))
	};
	let markers = group(&cells, camera, size);
	let selection = remember("do.map.selection", String::new);
	let selected = selection.get();
	let chosen = placed
		.iter()
		.position(|(card, _)| card.id == selected)
		.unwrap_or(0);
	let active = markers
		.iter()
		.position(|marker| marker.indices.contains(&chosen))
		.unwrap_or(0);

	let mut frame = View()
		.class(
			"relative w-full max-[360px]:max-w-[280px] aspect-[5/4] sm:aspect-[16/9] self-center \
			 shrink-0 rounded-3xl",
		)
		.class(verily_ink::tone_class("bg", verily_ink::LAND))
		.role(AriaRole::Group)
		.test_id("do-map")
		.aria_label(l.do_map_label());
	if room.size().is_some() {
		// Every place of the open group could be anywhere in its own circle.
		let open = markers[active].indices.iter().map(|&i| cells[i]);
		let mut marks: Vec<_> = distinct(open)
			.filter_map(|cell| surroundings(cell, camera, size))
			.collect();
		let pins = markers
			.iter()
			.enumerate()
			.filter(|(_, marker)| {
				(-REACH..size.0 + REACH).contains(&marker.x)
					&& (-REACH..size.1 + REACH).contains(&marker.y)
			})
			.map(|(index, marker)| {
				let card = &placed[marker.indices[0]].0;
				let count = marker.indices.len();
				let label = if count == 1 {
					l.do_map_pin(&card.title)
				} else {
					l.do_map_cluster(count as i64, &card.title)
				};
				let id = card.id.clone();
				let halo = format!("do-pin-halo-{id}");
				let (left, top) = (marker.x - REACH, marker.y - REACH);
				let symbol = symbol(count, index == active, chrome::seed_for(&id), &halo);
				Pressable(label)
					.test_id(format!("do-pin-{id}"))
					.aria_pressed(index == active)
					.class("absolute w-11 h-11 items-center justify-center")
					.class(theme::PRESS)
					.on_press(move || selection.set(id.clone()))
					.child(symbol)
					.with_style(move |style| {
						style.inset.left = Dimension::Points(left);
						style.inset.top = Dimension::Points(top);
					})
			});
		marks.extend(pins);
		frame = frame.child(
			StreetMap::builder()
				.key("do.map")
				.size(size)
				.camera(camera)
				.on_camera(Arc::clone(&move_to))
				.closest(CLOSEST)
				// Its own place, because a shared pin stands at another one.
				.held(camera.project(center(cells[chosen]), size.0, size.1))
				.marks(marks)
				.build(),
		);
	}

	let km = (f64::from(size.0) * metres(camera) / 1000.0)
		.round()
		.max(1.0) as i64;
	let entries = markers[active]
		.indices
		.iter()
		.map(|&i| {
			let (card, pin) = &placed[i];
			CatalogueCard(navigation.clone(), card.clone(), pin.distance_meters, true)
		})
		.collect::<Vec<_>>();
	View()
		.class("gap-1 md:gap-3")
		.child(Text(l.do_map_hint()).class(format!("{} {}", theme::LABEL, theme::muted())))
		.child(room.measure(frame))
		.child(chrome::Label(l.do_map_scale(km)).class("self-center text-center"))
		// Everything is in view until someone moves the map.
		.children(held.map(|_| {
			View()
				.class("flex-row flex-wrap items-center justify-center gap-3 py-1")
				.child(street_map::moves(camera, move_to))
				.child(
					chrome::Quiet::builder()
						.label(l.do_map_show_all())
						.on_press(move || moved.set(None))
						.seed(131)
						.build(),
				)
		}))
		.child(
			View()
				.class("min-w-0 gap-3 pt-1")
				.aria_live(Live::Polite)
				.children(entries),
		)
}

fn symbol(count: usize, active: bool, seed: i64, halo: &str) -> Element {
	let mut symbol = View()
		.class("relative w-11 h-11 items-center justify-center")
		.aria_hidden(true);
	if active {
		// The halo is the target: 44 points of wash behind the pin, so the
		// selection never paints outside the area that can be tapped.
		for (tone, style, opacity) in [
			(Role::Place.wash(), FillStyle::Solid, "opacity-100"),
			(Role::Place.tone(), FillStyle::Hachure, "opacity-25"),
		] {
			symbol = symbol.child(
				Sketch::builder()
					.width(44.0)
					.height(44.0)
					.shapes(vec![Shape::circle(22.0, 22.0, 40.0)])
					.theme(Role::Place.pen())
					.stroke(tone)
					.fill(tone)
					.fill_style(style)
					.seed(seed)
					.class(format!("absolute left-0 top-0 {opacity}"))
					.build()
					.test_id(halo),
			);
		}
	}
	let filled = |shape, tone, seed| {
		Sketch::builder()
			.width(44.0)
			.height(44.0)
			.shapes(vec![shape])
			.theme(Role::Place.pen())
			.stroke(tone)
			.fill(tone)
			.fill_style(FillStyle::Solid)
			.seed(seed)
			.class("absolute left-0 top-0")
			.build()
	};
	if count > 1 {
		symbol = symbol.child(
			Sketch::builder()
				.width(44.0)
				.height(44.0)
				.shapes(vec![Shape::circle(22.0, 22.0, 32.0)])
				.theme(Role::Place.pen())
				.fill(if active {
					Role::Place.tone()
				} else {
					verily_ink::PAPER
				})
				.fill_style(FillStyle::Solid)
				.seed(seed)
				.class("absolute left-0 top-0")
				.build(),
		);
		let ink = if active {
			verily_ink::tone_class("text", verily_ink::PAPER)
		} else {
			theme::ink()
		};
		symbol.child(Text(count.to_string()).class(format!("{} {ink}", theme::LABEL)))
	} else if active {
		let pin = Shape::polygon([
			(22.0, 40.0),
			(10.0, 24.0),
			(8.0, 16.0),
			(12.0, 8.0),
			(22.0, 4.0),
			(32.0, 8.0),
			(36.0, 16.0),
			(34.0, 24.0),
		]);
		symbol
			.child(filled(pin, Role::Place.tone(), seed + 1))
			.child(filled(
				Shape::circle(22.0, 17.0, 9.0),
				verily_ink::PAPER,
				seed + 2,
			))
	} else {
		symbol.child(sketches::pin(32.0, seed + 1))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::ActionFilter;
	use crate::ops::{ListActionMap, ListAvailableActions};
	use crate::{Action, Route, Shared};
	use leptoskit::native::Tristate;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit::rpc::client::query_scope;
	use leptoskit_testing::{Finder, WidgetTester};

	#[test]
	fn fit_crosses_the_date_line_and_groups_overlapping_targets() {
		let cells = [
			MapCell::rounded(0.0, 179.95).unwrap(),
			MapCell::rounded(0.0, 179.96).unwrap(),
			MapCell::rounded(0.1, -179.95).unwrap(),
		];
		let camera = fit(&cells, SMALLEST);
		let markers = group(&cells, camera, SMALLEST);
		assert_eq!(markers.len(), 2);
		assert_eq!(markers[0].indices, [0, 1]);
		assert!(markers[0].x < markers[1].x && markers[0].y > markers[1].y);
		for marker in markers {
			let bottom = SMALLEST.1 - street_map::CREDIT - INSET;
			assert!(
				(INSET - 1.0..=bottom + 1.0).contains(&marker.y),
				"{marker:?}"
			);
			assert!(marker.x >= INSET - 1.0);
			assert!(marker.x <= SMALLEST.0 - street_map::CONTROLS - INSET + 1.0);
		}
		let across = f64::from(SMALLEST.0) * metres(camera);
		assert!((15_000.0..25_000.0).contains(&across), "{across}");
	}

	#[test]
	fn places_on_one_longitude_open_on_their_streets_everywhere() {
		let half = 180 * MapCell::PER_DEGREE;
		for east in -half..half {
			let [south, north] = [10_300, 10_301].map(|north| MapCell { north, east });
			for cells in [&[south][..], &[south, north]] {
				let camera = fit(cells, SMALLEST);
				assert!(camera.zoom > 12.0, "{cells:?}: {camera:?}");
				let (x, _) = camera.project(center(south), SMALLEST.0, SMALLEST.1);
				let middle = (SMALLEST.0 - street_map::CONTROLS) / 2.0;
				assert!((x - middle).abs() < 0.5, "{cells:?}: {x}");
			}
		}
	}

	#[test]
	fn a_place_with_several_actions_counts_once() {
		let [here, there] = [51.5, 51.52].map(|lat| MapCell::rounded(lat, -0.12).unwrap());
		let once: Vec<_> = distinct([here, there, here].into_iter()).collect();
		assert_eq!(once, [here, there]);
	}

	#[test]
	fn places_all_over_the_world_fit_on_the_smallest_phone() {
		let world = [
			(51.5, -0.12),
			(-33.87, 151.2),
			(37.77, -122.42),
			(-34.6, -58.38),
			(64.15, -21.94),
		];
		let cells = world.map(|(lat, lng)| MapCell::rounded(lat, lng).unwrap());
		let camera = fit(&cells, SMALLEST);
		for marker in group(&cells, camera, SMALLEST) {
			let bottom = SMALLEST.1 - street_map::CREDIT - INSET;
			assert!(
				(INSET - 1.0..=bottom + 1.0).contains(&marker.y),
				"{marker:?}"
			);
			assert!(marker.x >= INSET - 1.0, "{marker:?}");
			let right = SMALLEST.0 - street_map::CONTROLS - INSET;
			assert!(marker.x <= right + 1.0, "{marker:?}");
		}
	}

	#[test]
	fn one_place_opens_on_its_streets_and_closer_shows_how_rough_it_is() {
		let place = MapCell::rounded(51.5, -0.12).unwrap();
		let camera = fit(&[place], SMALLEST);
		assert_eq!(camera.zoom, OPENING_ZOOM);
		let corner = center(place);
		let corner = LatLng::new(corner.lat + 0.002_499, corner.lng + 0.002_499);
		assert_eq!(MapCell::rounded(corner.lat, corner.lng), Some(place));
		for zoom in [camera.zoom, CLOSEST] {
			let camera = Camera::new(camera.center, zoom);
			let (width, height) = SMALLEST;
			let middle = camera.project(center(place), width, height);
			let corner = camera.project(corner, width, height);
			let away = (corner.0 - middle.0).hypot(corner.1 - middle.1);
			let radius = doubt(place, camera);
			assert!((0.98..1.02).contains(&(away / radius)), "{away} {radius}");
			assert!(surroundings(place, camera, SMALLEST).is_some());
		}
		let far = Camera::new(camera.center, 10.0);
		assert!(surroundings(place, far, SMALLEST).is_none());
	}

	/// Opens the map and tells it its size, as every host does after a layout.
	fn open_map(ui: &mut WidgetTester, room: Room) {
		ui.tap(&button("Map")).unwrap();
		lay_out(ui, room);
	}

	fn lay_out(ui: &mut WidgetTester, room: Room) {
		let frame = ui.find(&Finder::test_id("do-map")).unwrap().frame;
		room.set((frame.width, frame.height));
		ui.pump();
	}

	fn nearby(width: f32) -> (WidgetTester, Navigation, Room) {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = Shared::new();
		let nav = Navigation::new(Route::Do);
		let router = nav.clone();
		let room = owner.with(|| {
			shared.provide();
			let here = MapCell::rounded(51.5, -0.12).unwrap();
			let (lat, lon) = here.center();
			let _ = remember("do.point", || Some(here));
			let _ = remember("do.filter", || ActionFilter::Nearby);
			let mut cards = Vec::new();
			let mut pins = Vec::new();
			for (title, cell, distance) in [
				("Walk", here, 0),
				("Sing", MapCell::rounded(51.51, -0.11).unwrap(), 1500),
				("Dance", MapCell::rounded(51.51, -0.11).unwrap(), 1500),
			] {
				cards.push(ActionCard {
					id: title.into(),
					title: title.into(),
					place_name: "London".into(),
					creator: "Ada".into(),
					reward_label: String::new(),
					proof_count: 1,
					radius_meters: 100,
				});
				pins.push(ActionMapPin {
					action_id: title.into(),
					cell,
					distance_meters: Some(distance),
				});
			}
			let client = use_query_client();
			for filter in [ActionFilter::Nearby, ActionFilter::All] {
				let nearby = filter == ActionFilter::Nearby;
				let latitude = nearby.then_some(lat);
				let longitude = nearby.then_some(lon);
				client.set_query_data(
					&query_scope::<ListAvailableActions>(),
					ListAvailableActions {
						filter: filter.clone(),
						latitude,
						longitude,
					}
					.into(),
					cards.clone(),
				);
				client.set_query_data(
					&query_scope::<ListActionMap>(),
					ListActionMap {
						filter,
						latitude,
						longitude,
					}
					.into(),
					if nearby { pins.clone() } else { Vec::new() },
				);
			}
			Room::new("do.map")
		});
		let tester = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &router))
			},
			width,
			1600.0,
		)
		.unwrap();
		(tester, nav, room)
	}

	fn button(name: &str) -> Finder {
		Finder::aria_role(AriaRole::Button, name)
	}

	#[test]
	fn selected_place_and_escrow_fit_above_phone_tabs_and_survive_resize() {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = Shared::new();
		let nav = Navigation::new(Route::Do);
		let river = "Photograph the river from Westminster Bridge";
		let room = owner.with(|| {
			shared.provide();
			let client = use_query_client();
			let mut cards = Vec::new();
			let mut pins = Vec::new();
			for (id, title, place, reward, north, east) in [
				(
					"code",
					"Find the venue code at the Barbican",
					"Barbican Centre",
					"",
					10304,
					-19,
				),
				(
					"book",
					"Say hello at the Southbank book market",
					"Southbank Centre Book Market",
					"1 USDC",
					10303,
					-23,
				),
				(
					"park",
					"Ten squats at Speakers' Corner",
					"Speakers' Corner, Hyde Park",
					"",
					10302,
					-32,
				),
				("river", river, "Westminster Bridge", "2 USDC", 10300, -25),
			] {
				cards.push(ActionCard {
					id: id.into(),
					title: title.into(),
					place_name: place.into(),
					creator: "Verily Field Notes".into(),
					reward_label: reward.into(),
					proof_count: 2,
					radius_meters: 150,
				});
				pins.push(ActionMapPin {
					action_id: id.into(),
					cell: MapCell { north, east },
					distance_meters: None,
				});
			}
			client.set_query_data(
				&query_scope::<ListAvailableActions>(),
				ListAvailableActions {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				}
				.into(),
				cards,
			);
			client.set_query_data(
				&query_scope::<ListActionMap>(),
				ListActionMap {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				}
				.into(),
				pins,
			);
			Room::new("do.map")
		});
		let mut ui = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &nav))
			},
			320.0,
			700.0,
		)
		.unwrap();
		open_map(&mut ui, room);
		let pin = Finder::test_id("do-pin-river");
		assert_eq!(
			ui.find(&pin).unwrap().props.aria().pressed,
			Some(Tristate::False)
		);
		ui.tap(&pin).unwrap();
		for (width, height, km) in [(320.0, 700.0, 8), (390.0, 844.0, 7)] {
			ui.resize(width, height).unwrap();
			lay_out(&mut ui, room);
			assert_eq!(
				ui.find(&pin).unwrap().props.aria().pressed,
				Some(Tristate::True)
			);
			for label in [
				"List",
				"Map",
				"All",
				"Nearby",
				"Places",
				"Movement",
				"Venue codes",
				"Apps",
			] {
				let target = ui.find(&button(label)).unwrap().frame;
				assert!(
					target.width >= 44.0 && target.height >= 44.0,
					"{label}: {target:?}"
				);
				assert!(target.x >= 0.0 && target.x + target.width <= width);
			}
			let map = ui.find(&Finder::test_id("do-map")).unwrap().frame;
			let tabs = ui.find(&Finder::test_id("tab-navigation")).unwrap().frame;
			let card = ui.find(&button(river)).unwrap().frame;
			let hint = ui
				.find(&Finder::text("Pins show approximate places."))
				.unwrap()
				.frame;
			let scale = ui
				.find(&Finder::text(format!("↑ North · About {km} km across")))
				.unwrap()
				.frame;
			for id in ["code", "book", "park", "river"] {
				let pin = ui
					.find(&Finder::test_id(format!("do-pin-{id}")))
					.unwrap()
					.frame;
				assert!(pin.width >= 44.0 && pin.height >= 44.0);
				assert!(
					pin.x >= map.x
						&& pin.x + pin.width <= map.x + map.width
						&& pin.y >= map.y
						&& pin.y + pin.height <= map.y + map.height,
					"{id}: {pin:?} {map:?}"
				);
			}
			assert!(hint.y >= 0.0 && hint.y + hint.height <= map.y);
			assert!(map.height > 0.0 && map.y + map.height <= scale.y);
			assert!(
				scale.y + scale.height <= card.y && card.y + card.height <= tabs.y,
				"{width}: {scale:?} {card:?} {tabs:?}"
			);
			for part in [
				Finder::text(river),
				Finder::text("Westminster Bridge"),
				Finder::text("2 USDC · in escrow"),
				Finder::test_id("entry-arrow-river"),
			] {
				let frame = ui.find(&part).unwrap().frame;
				assert!(
					frame.y >= card.y && frame.y + frame.height <= tabs.y,
					"{frame:?}"
				);
				assert!(
					frame.x >= 16.0 && frame.x + frame.width <= width - 16.0,
					"{frame:?}"
				);
			}
		}
		ui.resize(1280.0, 900.0).unwrap();
		lay_out(&mut ui, room);
		let map = ui.find(&Finder::test_id("do-map")).unwrap().frame;
		let card = ui.find(&button(river)).unwrap().frame;
		assert!(map.width >= 640.0, "{map:?}");
		assert!(
			map.y + map.height <= card.y && card.y + card.height <= 900.0,
			"{map:?} {card:?}"
		);
	}

	#[test]
	fn moving_the_map_splits_groups_and_the_way_back_shows_every_place() {
		let (mut ui, _, room) = nearby(320.0);
		open_map(&mut ui, room);
		let pin = |ui: &WidgetTester| ui.find(&button("Show Walk")).unwrap().frame;
		let everything = button("Show every place");
		let start = pin(&ui);
		let zoom_in = ui.find(&button("Zoom in")).unwrap().frame;
		let map = ui.find(&Finder::test_id("do-map")).unwrap().frame;
		for id in ["Walk", "Sing"] {
			let pin = ui.find(&Finder::test_id(format!("do-pin-{id}"))).unwrap();
			assert!(
				pin.frame.x + pin.frame.width <= zoom_in.x,
				"{id} is covered"
			);
		}
		assert!(ui.find_all(&everything).is_empty(), "nothing to go back to");

		ui.tap(&button("Zoom out")).unwrap();
		ui.tap(&button("Zoom out")).unwrap();
		let all = button("Show 3 actions including Walk");
		assert!(ui.find(&all).is_ok(), "the places are now too close");
		ui.tap(&everything).unwrap();
		assert_eq!(pin(&ui), start);

		// Zooming in keeps the chosen pin where it is, and brings the arrows
		// for everyone who can't drag the map.
		ui.tap(&button("Zoom in")).unwrap();
		assert!((pin(&ui).x - start.x).abs() < 0.1 && (pin(&ui).y - start.y).abs() < 0.1);
		let group = button("Show 2 actions including Sing");
		assert!(ui.find_all(&group).is_empty(), "it left the top edge");
		ui.tap(&button("Move the map west")).unwrap();
		assert!((pin(&ui).x - start.x - 96.0).abs() < 0.1);
		ui.tap(&button("Move the map east")).unwrap();
		assert!((pin(&ui).x - start.x).abs() < 0.1);

		// A pin that leaves the map can't be pressed outside of it, and its
		// card stays.
		for _ in 0..4 {
			ui.tap(&button("Move the map north")).unwrap();
		}
		assert!(ui.find_all(&button("Show Walk")).is_empty());
		assert!(ui.find(&button("Walk")).is_ok());
		let after = ui.find(&Finder::test_id("do-map")).unwrap().frame;
		assert_eq!(after, map, "the map stays put while it moves");
		for _ in 0..9 {
			ui.tap(&button("Zoom in")).unwrap();
		}
		ui.tap(&everything).unwrap();
		assert_eq!(pin(&ui), start);
		assert!(ui.find_all(&everything).is_empty());
	}

	#[test]
	fn zooming_holds_the_chosen_place_while_it_shares_a_pin() {
		let (mut ui, _, room) = nearby(320.0);
		open_map(&mut ui, room);
		let sing = button("Show 2 actions including Sing");
		ui.tap(&sing).unwrap();
		let start = ui.find(&sing).unwrap().frame;
		for _ in 0..3 {
			ui.tap(&button("Zoom out")).unwrap();
		}
		assert!(ui.find(&button("Show 3 actions including Walk")).is_ok());
		for _ in 0..3 {
			ui.tap(&button("Zoom in")).unwrap();
		}
		let back = ui.find(&sing).unwrap().frame;
		assert!(
			(back.x - start.x).abs() < 0.1 && (back.y - start.y).abs() < 0.1,
			"{start:?} {back:?}"
		);
	}

	#[test]
	fn the_map_credits_its_data() {
		let (mut ui, _, room) = nearby(320.0);
		open_map(&mut ui, room);
		let map = ui.find(&Finder::test_id("do-map")).unwrap().frame;
		// The name that `app.css` knows it by.
		let streets = ui.find(&Finder::test_id("street-map")).unwrap().frame;
		assert_eq!((streets.width, streets.height), (map.width, map.height));
		for (words, address) in [
			("© OpenMapTiles", "https://openmaptiles.org/"),
			(
				"© OpenStreetMap contributors",
				"https://www.openstreetmap.org/copyright",
			),
		] {
			let credit = ui.find(&Finder::aria_role(AriaRole::Link, words)).unwrap();
			assert_eq!(credit.props.href(), Some(address));
			assert!(credit.frame.x + credit.frame.width <= map.x + map.width);
			assert!(credit.frame.y + credit.frame.height <= map.y + map.height);
			assert!(credit.frame.y >= map.y + map.height - street_map::CREDIT);
		}
	}

	#[test]
	fn selected_group_survives_a_round_trip_to_list() {
		let (mut ui, _, room) = nearby(320.0);
		let group = button("Show 2 actions including Sing");
		open_map(&mut ui, room);
		ui.tap(&group).unwrap();
		ui.tap(&button("List")).unwrap();
		ui.tap(&button("Map")).unwrap();
		assert_eq!(
			ui.find(&group).unwrap().props.aria().pressed,
			Some(Tristate::True)
		);
		assert_eq!(
			ui.find(&button("Show Walk")).unwrap().props.aria().pressed,
			Some(Tristate::False)
		);
		assert!(ui.find(&button("Sing")).is_ok());
		assert!(ui.find(&button("Dance")).is_ok());
		assert!(ui.find_all(&button("Walk")).is_empty());
	}

	#[test]
	fn switching_views_before_location_consent_sends_no_nearby_query() {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = Shared::new();
		let nav = Navigation::new(Route::Do);
		let client = owner.with(|| {
			shared.provide();
			let _ = remember("do.filter", || ActionFilter::Nearby);
			use_query_client()
		});
		let mut tester = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &nav))
			},
			390.0,
			844.0,
		)
		.unwrap();
		tester.tap(&button("Map")).unwrap();
		assert!(tester.find(&button("Use my location")).is_ok());
		assert!(
			client
				.get_queries_data(&query_scope::<ListAvailableActions>())
				.is_empty()
		);
		assert!(
			client
				.get_queries_data(&query_scope::<ListActionMap>())
				.is_empty()
		);
	}

	#[test]
	fn a_search_that_finds_no_location_takes_the_old_distances_away() {
		let (mut ui, ..) = nearby(390.0);
		let away = Finder::text("About 1.5 km away");
		assert!(!ui.find_all(&away).is_empty());
		// A test has no location to find.
		ui.tap(&button("Use my location")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		let notice = "This device can't share its location. Open Verily on your phone instead.";
		assert!(ui.find(&Finder::text(notice)).is_ok());
		assert!(ui.find_all(&away).is_empty());
	}

	#[test]
	fn switching_views_keeps_nearby_and_opens_either_action_under_a_pin() {
		for width in [320.0, 1280.0] {
			let (mut tester, nav, room) = nearby(width);
			assert_eq!(tester.find_all(&Finder::text("About 1.5 km away")).len(), 2);
			assert!(tester.find(&Finder::text("In your area")).is_ok());
			assert!(tester.find(&Finder::test_id("entry-arrow-Walk")).is_ok());
			open_map(&mut tester, room);
			for label in ["Map", "Nearby", "Show Walk"] {
				assert_eq!(
					tester.find(&button(label)).unwrap().props.aria().pressed,
					Some(Tristate::True)
				);
			}
			let group = button("Show 2 actions including Sing");
			let frame = tester.find(&group).unwrap().frame;
			assert!(frame.height >= 44.0 && frame.width >= 44.0);
			assert!(frame.x >= 0.0 && frame.x + frame.width <= width);
			let first = tester.find(&button("Show Walk")).unwrap().frame;
			assert!(first.x < frame.x && first.y >= frame.y + frame.height);
			assert!(tester.find_all(&button("Dance")).is_empty());
			tester.tap(&group).unwrap();
			assert!(tester.find(&button("Sing")).is_ok());
			assert!(tester.find(&Finder::test_id("entry-arrow-Dance")).is_ok());
			assert!(tester.find_all(&button("Walk")).is_empty());
			tester.tap(&button("Dance")).unwrap();
			assert_eq!(
				nav.current(),
				Route::Action(Action {
					action: "Dance".into()
				})
			);
		}
	}

	#[test]
	fn no_matching_pins_leaves_the_list_available() {
		let (mut tester, ..) = nearby(320.0);
		tester.tap(&button("Map")).unwrap();
		tester.tap(&button("All")).unwrap();
		assert!(tester.find(&Finder::text("No places to show")).is_ok());
		assert!(tester.find_all(&button("Show Walk")).is_empty());
		tester.tap(&button("List")).unwrap();
		assert!(tester.find(&button("Walk")).is_ok());
		assert!(tester.find_all(&Finder::text("In your area")).is_empty());
	}

	#[test]
	fn the_selected_pin_paints_its_halo_inside_its_own_target() {
		let (mut tester, _, room) = nearby(320.0);
		open_map(&mut tester, room);
		let target = tester.find(&button("Show Walk")).unwrap().frame;
		assert!(
			target.width >= 44.0 && target.height >= 44.0,
			"the target shrank: {target:?}"
		);
		let halos = tester.find_all(&Finder::test_id("do-pin-halo-Walk"));
		assert_eq!(halos.len(), 2, "the halo's wash and its hachure");
		for halo in halos {
			let painted = halo.frame;
			assert!(
				painted.x >= target.x
					&& painted.y >= target.y
					&& painted.x + painted.width <= target.x + target.width
					&& painted.y + painted.height <= target.y + target.height,
				"the halo paints outside the target: {painted:?} in {target:?}"
			);
		}
		assert!(
			tester
				.find_all(&Finder::test_id("do-pin-halo-Sing"))
				.is_empty(),
			"an unselected pin draws no halo"
		);
	}

	#[test]
	fn the_view_switch_is_one_row_of_equal_tabs() {
		let (tester, ..) = nearby(320.0);
		let list = tester.find(&button("List")).unwrap().frame;
		let map = tester.find(&button("Map")).unwrap().frame;
		assert!((list.height - 44.0).abs() < 0.01, "{list:?}");
		assert!((map.height - 44.0).abs() < 0.01, "{map:?}");
		assert!((list.width - map.width).abs() < 0.01, "{list:?} {map:?}");
		assert!(
			(list.y - map.y).abs() < 0.01,
			"the tabs wrapped: {list:?} {map:?}"
		);
		assert!(
			(list.x + list.width - map.x).abs() < 0.01,
			"the tabs are not a single row: {list:?} {map:?}"
		);
		let tab = tester.find(&Finder::test_id("do-view-tab")).unwrap().frame;
		assert!(
			(tab.x - list.x).abs() < 0.01 && (tab.width - list.width).abs() < 0.01,
			"the selected tab is drawn on List: {tab:?} {list:?}"
		);
	}
}
