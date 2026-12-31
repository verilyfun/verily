//! The map a creator places a pin on.
//!
//! The pin stays in the middle and the map moves under it. A finger never
//! covers the place that way, and the arrow and zoom buttons do everything a
//! drag does, for a keyboard and for the phone apps, which can't drag a map yet.

use std::sync::Arc;

use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::{Element, Fragment, Get, RwSignal, Set, Text, View};
use leptoskit::yoga::Dimension;
use leptoskit_skribble::maps::{Camera, LatLng, MAX_LATITUDE, OnCamera};
use verily_ink::sketches;

use super::place::Point;
use super::problems::{Problems, Spot};
use crate::chrome;
use crate::l10n::use_l10n;
use crate::street_map::{self, Room, Size, StreetMap};
use crate::theme;
use crate::zone;

const KEY: &str = "editor.pin";
/// Close enough to tell one door from the next.
const CLOSEST: f64 = 18.0;
/// From here the streets around the middle can be told apart.
const STREETS: f64 = 12.0;
/// What a small phone gives the map.
const SMALLEST: Size = (280.0, 224.0);
/// Everywhere people live, for a pin that isn't anywhere yet.
const WORLD: Camera = Camera {
	center: LatLng::new(25.0, 10.0),
	zoom: 0.0,
};
/// About 1,400 km across on a small phone at the equator, and 850 km in London.
/// The map draws no borders, so the coast and the names have to say which
/// country it is.
const REGION: f64 = 4.0;

/// How close the map starts, with the area of proof across half of it.
fn zoom_for(radius: i64, latitude: f64, (width, height): Size) -> f64 {
	let across = 2.0 * radius.max(10) as f64;
	let points = f64::from(width.min(height)) / 2.0;
	let around = street_map::EQUATOR * latitude.to_radians().cos().max(0.01);
	let world = around / across * points;
	(world / Camera::new(LatLng::new(0.0, 0.0), 0.0).world_size())
		.log2()
		.clamp(0.0, CLOSEST)
}

/// The region of the creator's own city, as far as their time zone says.
fn near_you() -> Option<Camera> {
	let (latitude, longitude) = zone::city()?;
	Some(Camera::new(LatLng::new(latitude, longitude), REGION))
}

/// Where the map looks. A pin is always in its middle.
fn camera(point: Option<Point>, view: Option<Camera>, radius: i64, size: Size) -> Camera {
	match point {
		Some((latitude, longitude)) => Camera::new(
			LatLng::new(latitude, longitude),
			view.map_or_else(|| zoom_for(radius, latitude, size), |view| view.zoom),
		),
		None => view.or_else(near_you).unwrap_or(WORLD),
	}
}

/// Whether the map can show a pin there. It ends before the poles, and a pin
/// beyond keeps what was typed. One moved to the very edge was rounded to six
/// decimals, maybe upwards.
pub(super) fn can_show((latitude, _): Point) -> bool {
	latitude.abs() <= MAX_LATITUDE + 1e-6
}

/// `checked` is whether proof has to come from the place, within `radius`.
/// `view` is what the creator chose to look at, until then the map decides.
/// `place` receives the pin's new point, and `problems` can say that it's missing.
pub(super) fn pin_map(
	point: Option<Point>,
	radius: i64,
	checked: bool,
	view: RwSignal<Option<Camera>>,
	problems: Problems,
	place: impl Fn(Point) + Send + Sync + 'static,
) -> Element {
	let l = use_l10n();
	let room = Room::new(KEY);
	let size = room.size().unwrap_or(SMALLEST);
	let point = point.filter(|&point| can_show(point));
	let camera = camera(point, view.get(), radius, size);
	let reach = radius as f64 / street_map::metres(camera);
	// A circle far larger than the map is only its hatching.
	let area = (checked && point.is_some() && (4.0..4.0 * f64::from(size.0)).contains(&reach))
		.then_some(reach as f32);
	let place = Arc::new(place);
	let move_to: OnCamera = {
		let place = Arc::clone(&place);
		Arc::new(move |next: Camera| {
			view.set(Some(next));
			// Zooming leaves the pin exactly where it is, also with a wheel
			// that zooms somewhere else.
			let zoomed = (next.zoom - camera.zoom).abs() > f64::EPSILON;
			if point.is_some() && !zoomed && next.center != camera.center {
				place((next.center.lat, next.center.lng));
			}
		})
	};

	let mut frame = View()
		.class("relative w-full aspect-[5/4] shrink-0 rounded-3xl")
		.class(verily_ink::tone_class("bg", verily_ink::LAND))
		.role(AriaRole::Group)
		.test_id("editor-pin-map")
		.aria_label(l.editor_pin_map_label());
	if room.size().is_some() {
		let middle = (size.0 / 2.0, size.1 / 2.0);
		let mut marks = Vec::from_iter(area.map(|reach| street_map::area(middle, reach)));
		let (pin, tip) = if point.is_some() {
			(street_map::filled_pin(217), street_map::PIN_TIP)
		} else {
			(sketches::pin(44.0, 217), (22.0, 44.0 * sketches::PIN_TIP))
		};
		marks.push(
			View()
				.test_id("editor-pin")
				.class("absolute w-11 h-11")
				.aria_hidden(true)
				.child(pin)
				.with_style(|style| {
					style.inset.left = Dimension::Points(middle.0 - tip.0);
					style.inset.top = Dimension::Points(middle.1 - tip.1);
				}),
		);
		// A world away from the streets, single steps take too long.
		let zoom_step = if camera.zoom < STREETS - 3.0 {
			3.0
		} else {
			1.0
		};
		frame = frame.child(
			StreetMap::builder()
				.key(KEY)
				.size(size)
				.camera(camera)
				.on_camera(Arc::clone(&move_to))
				.closest(CLOSEST)
				.zoom_step(zoom_step)
				.marks(marks)
				.build(),
		);
	}

	let hint = if area.is_some() {
		l.editor_pin_map_area_hint()
	} else if point.is_some() {
		l.editor_pin_map_hint()
	} else if camera.zoom < STREETS && checked {
		l.editor_pin_map_find_checked()
	} else if camera.zoom < STREETS {
		l.editor_pin_map_find()
	} else {
		l.editor_pin_map_ready()
	};
	// Small steps for a pin, and long ones on the way to its place.
	let step = if point.is_some() { 24.0 } else { 96.0 };
	// What's wrong takes the place of the hint, which would say the same again.
	let hint = problems
		.at(Spot::Pin)
		.is_none()
		.then(|| Text(hint).class(format!("{} {}", theme::LABEL, theme::muted())));
	View().class(theme::STACK).children(
		Fragment::new()
			.with(problems.choices(Spot::Pin, room.measure(frame)))
			.with(hint)
			.with(
				View()
					// The same arrows with and without a hint, so they keep the focus.
					.key("moves")
					.class("flex-row flex-wrap items-center justify-center gap-3 py-1")
					.child(street_map::moves(camera, move_to, step))
					.children((point.is_none() && camera.zoom >= STREETS).then(|| {
						chrome::Quiet::builder()
							.label(l.editor_pin_map_place())
							.on_press(move || {
								// The search is over. Show the whole area.
								view.set(None);
								place((camera.center.lat, camera.center.lng));
								// This button goes away now, and the focus with it.
								problems.lead_to(Spot::Pin);
							})
							.seed(219)
							.build()
					})),
			),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::test_runtime::install;
	use crate::zone::somewhere::set_zone;

	#[test]
	fn the_area_of_proof_takes_half_the_map_until_it_is_as_close_as_it_goes() {
		for latitude in [0.0, 51.5, -33.9, 71.0] {
			for radius in [75, 250, 5_000, 50_000] {
				let camera = camera(Some((latitude, 10.0)), None, radius, SMALLEST);
				let across = 2.0 * radius as f64 / street_map::metres(camera);
				let half = f64::from(SMALLEST.1) / 2.0;
				assert!((across - half).abs() < 0.5, "{latitude} {radius} {across}");
			}
		}
		let door = camera(Some((0.0, 10.0)), None, 10, SMALLEST);
		assert_eq!(door.zoom, CLOSEST);
	}

	#[test]
	fn the_pin_is_the_middle_of_the_map_wherever_the_creator_looked_before() {
		let elsewhere = Camera::new(LatLng::new(40.7, -74.0), 15.0);
		let london = camera(Some((51.5, -0.12)), Some(elsewhere), 100, SMALLEST);
		assert!((london.center.lat - 51.5).abs() < 1e-9);
		assert!((london.center.lng + 0.12).abs() < 1e-9);
		assert_eq!(london.zoom, 15.0);
		assert_eq!(camera(None, Some(elsewhere), 100, SMALLEST), elsewhere);
		assert_eq!(camera(None, None, 100, SMALLEST), WORLD);
	}

	#[test]
	fn without_a_pin_the_map_starts_in_the_region_of_the_creators_city() {
		install();
		let elsewhere = Camera::new(LatLng::new(40.7, -74.0), 15.0);
		let _here = set_zone("Africa/Lagos");
		let start = camera(None, None, 100, SMALLEST);
		assert!((start.center.lat - 6.45).abs() < 1e-9, "{start:?}");
		assert!((start.center.lng - 3.4).abs() < 1e-9, "{start:?}");
		assert_eq!(start.zoom, REGION);
		// Abuja is on the smallest map too, and none of it is close enough to
		// place a pin.
		let (x, y) = start.project(LatLng::new(9.06, 7.49), SMALLEST.0, SMALLEST.1);
		assert!((0.0..SMALLEST.0).contains(&x) && (0.0..SMALLEST.1).contains(&y));
		assert!(start.zoom < STREETS);

		// Both the creator's own choice and a pin come first.
		assert_eq!(camera(None, Some(elsewhere), 100, SMALLEST), elsewhere);
		let london = Some((51.5, -0.12));
		let pinned = camera(london, None, 100, SMALLEST);
		assert!((pinned.center.lat - 51.5).abs() < 1e-9);

		// A zone without a city says nothing about where somebody is.
		let _here = set_zone("Etc/GMT+5");
		assert_eq!(camera(None, None, 100, SMALLEST), WORLD);
	}
}
