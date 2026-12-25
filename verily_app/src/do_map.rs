//! A north-up plot of public cells. No tiles, geocoding or device location.

use leptoskit::native::{Live, Role as AriaRole};
use leptoskit::prelude::{Element, Get, Pressable, Set, Text, View};
use leptoskit::yoga::Dimension;
use leptoskit_skribble::{FillStyle, Shape, Sketch};
use verily_ink::sketches;

use super::CatalogueCard;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::{ActionCard, ActionMapPin, MapCell};
use crate::routes::Navigation;
use crate::state::remember;
use crate::theme::{self, Role};

// Group at the smallest plot size. The same 5:4 extent grows with the
// notebook, so resizing never separates a group or changes the scale label.
const WIDTH: f64 = 280.0;
const HEIGHT: f64 = 224.0;
const INSET: f64 = 26.0;

#[derive(Debug)]
struct Marker {
	x: i32,
	y: i32,
	indices: Vec<usize>,
}

/// Fit a local equirectangular projection, with one scale for both axes.
/// Cut the longitude circle in its largest empty gap so neighbouring cells
/// across the date line stay together.
fn project(cells: &[MapCell]) -> (Vec<Marker>, i64) {
	const WORLD: i32 = 360 * MapCell::PER_DEGREE;
	let mut east: Vec<_> = cells.iter().map(|c| c.east).collect();
	east.sort_unstable();
	let Some(&first) = east.first() else {
		return (Vec::new(), 0);
	};
	east.push(first + WORLD);
	let west = east.windows(2).max_by_key(|w| w[1] - w[0]).unwrap()[1];
	let across = |c: &MapCell| f64::from((c.east - west).rem_euclid(WORLD));
	let span = cells.iter().map(across).fold(0.0, f64::max);
	let north = f64::from(cells.iter().map(|c| c.north).max().unwrap());
	let south = f64::from(cells.iter().map(|c| c.north).min().unwrap());
	let middle = (north + south) / 2.0;
	let degree = f64::from(MapCell::PER_DEGREE);
	let aspect = (middle / degree).to_radians().cos();
	let scale = ((WIDTH - 2.0 * INSET) / (span * aspect).max(2.0))
		.min((HEIGHT - 2.0 * INSET) / (north - south).max(2.0));
	let mut markers: Vec<Marker> = Vec::new();
	for (index, cell) in cells.iter().enumerate() {
		let x = (WIDTH / 2.0 + (across(cell) - span / 2.0) * aspect * scale).round() as i32;
		let y = (HEIGHT / 2.0 + (middle - f64::from(cell.north)) * scale).round() as i32;
		// Keep each group anchored at its first actual cell. Moving an
		// anchor after a merge could cover another button.
		if let Some(marker) = markers
			.iter_mut()
			.find(|m| (m.x - x).abs() < 48 && (m.y - y).abs() < 48)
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
	let km_across = (WIDTH / scale * 111.2 / degree).round() as i64;
	(markers, km_across)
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
	let (markers, km) = project(&cells);
	let selection = remember("do.map.selection", String::new);
	let selected = selection.get();
	let active = markers
		.iter()
		.position(|marker| marker.indices.iter().any(|&i| placed[i].0.id == selected))
		.unwrap_or(0);
	let mut plot = View()
		.class(format!(
			"relative w-full aspect-[5/4] shrink-0 rounded-3xl {}",
			theme::RAISED
		))
		.role(AriaRole::Group)
		.test_id("do-map")
		.aria_label(l.do_map_label())
		.child(grid());
	for (index, marker) in markers.iter().enumerate() {
		let card = &placed[marker.indices[0]].0;
		let count = marker.indices.len();
		let label = if count == 1 {
			l.do_map_pin(&card.title)
		} else {
			l.do_map_cluster(count as i64, &card.title)
		};
		let id = card.id.clone();
		let halo = format!("do-pin-halo-{}", card.id);
		let seed = chrome::seed_for(&id);
		plot = plot.child(
			Pressable(label)
				.test_id(format!("do-pin-{id}"))
				.aria_pressed(index == active)
				.class(format!(
					"absolute w-11 h-11 items-center justify-center {}",
					theme::PRESS
				))
				.class(format!(
					"left-[{:.3}%] top-[{:.3}%] -ml-[22px] -mt-[22px]",
					100.0 * f64::from(marker.x) / WIDTH,
					100.0 * f64::from(marker.y) / HEIGHT,
				))
				.on_press(move || selection.set(id.clone()))
				.child(symbol(count, index == active, seed, &halo)),
		);
	}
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
		.child(
			View()
				.class("gap-2 max-[360px]:gap-1 md:flex-row md:gap-6")
				.child(
					View()
						.class("w-full max-w-[408px] max-[360px]:max-w-[280px] self-center gap-1 shrink-0 md:w-[408px] md:self-start")
						.child(plot)
						.child(
							View()
								.class("flex-row items-center justify-between gap-1")
								.child(chrome::Label(l.do_map_west()))
								.child(chrome::Label(l.do_map_scale(km)).class("shrink min-w-0 text-center"))
								.child(chrome::Label(l.do_map_east())),
						),
				)
				.child(
					View()
						.class("min-w-0 md:flex-1 gap-3")
						.aria_live(Live::Polite)
						.children(entries),
				),
		)
}

fn grid() -> Element {
	let mut lines = Vec::new();
	// Equal spacing in both directions on the north-up projection.
	let step = WIDTH / 5.0;
	for tick in 1..5 {
		let x = step * f64::from(tick);
		lines.push(Shape::line((x, 6.0), (x, HEIGHT - 6.0)));
	}
	for tick in 1..4 {
		let y = step * f64::from(tick);
		lines.push(Shape::line((6.0, y), (WIDTH - 6.0, y)));
	}
	Sketch::builder()
		.width(WIDTH as f32)
		.height(HEIGHT as f32)
		.shapes(lines)
		.stroke(Role::Place.wash())
		.theme(theme::PEN)
		.seed(125)
		.class("absolute left-0 top-0")
		.build()
		.with_style(|style| {
			style.width = Dimension::Percent(1.0);
			style.height = Dimension::Percent(1.0);
		})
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
		let (markers, km) = project(&cells);
		assert_eq!(markers.len(), 2);
		assert_eq!(markers[0].indices, [0, 1]);
		assert!(markers[0].x < markers[1].x && markers[0].y > markers[1].y);
		assert!((15..=18).contains(&km));
	}

	fn nearby(width: f32) -> (WidgetTester, Navigation) {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = Shared::new();
		let nav = Navigation::new(Route::Do);
		let router = nav.clone();
		owner.with(|| {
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
		(tester, nav)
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
		owner.with(|| {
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
		ui.tap(&button("Map")).unwrap();
		let pin = Finder::test_id("do-pin-river");
		assert_eq!(
			ui.find(&pin).unwrap().props.aria().pressed,
			Some(Tristate::False)
		);
		ui.tap(&pin).unwrap();
		for (width, height) in [(320.0, 700.0), (390.0, 844.0)] {
			ui.resize(width, height).unwrap();
			ui.pump();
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
				.find(&Finder::text("↑ North · About 6 km across"))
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
		ui.pump();
		let map = ui.find(&Finder::test_id("do-map")).unwrap().frame;
		let card = ui.find(&button(river)).unwrap().frame;
		assert!(
			map.width >= 400.0 && map.x + map.width <= card.x,
			"{map:?} {card:?}"
		);
	}

	#[test]
	fn selected_group_survives_a_round_trip_to_list() {
		let (mut ui, _) = nearby(320.0);
		let group = button("Show 2 actions including Sing");
		ui.tap(&button("Map")).unwrap();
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
		let (mut ui, _) = nearby(390.0);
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
	fn location_that_is_off_leads_to_the_settings_on_a_phone() {
		use crate::location::LocationFault;
		let l10n = crate::l10n::L10n::new(&[]);
		for (fault, settings) in [
			(LocationFault::Denied, true),
			(LocationFault::NotFound, false),
			(LocationFault::Off, false),
		] {
			crate::test_runtime::install();
			let owner = Owner::new();
			let shared = Shared::new();
			let nav = Navigation::new(Route::Do);
			owner.with(|| {
				shared.provide();
				let _ = remember("do.filter", || ActionFilter::Nearby);
				let _ = remember("do.location_fault", || Some(fault));
			});
			let ui = WidgetTester::new(
				move || {
					owner.cleanup();
					owner.with(|| crate::route(&shared, &nav))
				},
				320.0,
				844.0,
			)
			.unwrap();
			assert!(ui.find(&Finder::text(fault.message(&l10n))).is_ok());
			assert!(ui.find(&button("Use my location")).is_ok());
			assert_eq!(
				ui.find_all(&button("Open settings")).len(),
				usize::from(settings && crate::host::HAS_SETTINGS)
			);
		}
	}

	#[test]
	fn switching_views_keeps_nearby_and_opens_either_action_under_a_pin() {
		for width in [320.0, 1280.0] {
			let (mut tester, nav) = nearby(width);
			assert_eq!(tester.find_all(&Finder::text("About 1.5 km away")).len(), 2);
			assert!(tester.find(&Finder::text("In your area")).is_ok());
			assert!(tester.find(&Finder::test_id("entry-arrow-Walk")).is_ok());
			tester.tap(&button("Map")).unwrap();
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
		let (mut tester, _) = nearby(320.0);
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
		let (mut tester, _) = nearby(320.0);
		tester.tap(&button("Map")).unwrap();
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
		let (tester, _) = nearby(320.0);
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
