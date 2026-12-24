//! One vector tile as `GeoJSON`.
//!
//! The source's tiles follow the [`OpenMapTiles`
//! schema](https://openmaptiles.org/schema/). Everything the map does not draw
//! is left out, and shapes too small to see are thinned, so a square of a city
//! is a fraction of its tile.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fmt::Write;

use geo::Area;
use geo::Coord;
use geo::Geometry;
use geo::LineString;
use geo::MapCoords;
use geo::Polygon;
use geo::Simplify;
use mvt_reader::Reader;
use mvt_reader::feature::Value;

use super::LandError;

/// The closest squares there are. A closer map draws these larger.
pub const MAX_ZOOM: u8 = 14;
/// How many steps a square is measured in, each way.
const EXTENT: f64 = 4096.0;
/// The most names worth sending for one square.
const MOST_NAMES: usize = 40;
/// The longest name worth a map's room, in characters. Wales has one of 58.
const LONGEST_NAME: usize = 80;

/// One square of the world: a quarter of the one a zoom further out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tile {
	pub(super) zoom: u8,
	pub(super) x: u32,
	pub(super) y: u32,
}

impl Tile {
	/// The square `x` from the west and `y` from the north, or `None` when the
	/// world has no such square.
	#[must_use]
	pub fn new(zoom: u8, x: u32, y: u32) -> Option<Self> {
		let across = 1_u32.checked_shl(zoom.into())?;
		(zoom <= MAX_ZOOM && x < across && y < across).then_some(Self { zoom, x, y })
	}

	/// The least a point must move a line to be worth keeping. A step is an
	/// eighth of a pixel, and more when a closer map draws the closest squares
	/// larger.
	fn seen(self) -> f64 {
		if self.zoom == MAX_ZOOM { 1.0 } else { 3.0 }
	}

	/// The longitude and latitude `x` and `y` of the way across this square.
	fn place(self, x: f64, y: f64) -> (f64, f64) {
		let across = f64::from(1_u32 << self.zoom);
		let lng = (f64::from(self.x) + x) / across * 360.0 - 180.0;
		let north = PI * (1.0 - 2.0 * (f64::from(self.y) + y) / across);
		(lng, north.sinh().atan().to_degrees())
	}
}

/// What the map draws of a square, by kind.
#[derive(Default)]
struct Land {
	areas: BTreeMap<&'static str, Vec<Polygon>>,
	lines: BTreeMap<&'static str, Vec<LineString>>,
	/// The rank, the name, and where it is.
	names: Vec<(i64, String, Coord)>,
}

/// The `GeoJSON` of the vector tile `data`.
pub(super) fn geojson(tile: Tile, data: Vec<u8>) -> Result<String, LandError> {
	let unreadable = |_| LandError::Source("an unreadable tile");
	let reader = Reader::new(data).map_err(unreadable)?;
	let mut land = Land::default();
	for layer in reader.get_layer_metadata().map_err(unreadable)? {
		if !matches!(
			layer.name.as_str(),
			"water"
				| "waterway"
				| "landcover"
				| "landuse"
				| "park"
				| "transportation"
				| "building"
				| "place"
		) {
			continue;
		}
		let step = EXTENT / f64::from(layer.extent.max(1));
		let features = reader
			.get_features_as::<f64>(layer.layer_index)
			.map_err(unreadable)?;
		for feature in features {
			let about = About(feature.properties.unwrap_or_default());
			let geometry = feature.geometry.map_coords(|at| at * step);
			match geometry {
				Geometry::Point(point) if layer.name == "place" => {
					land.name(&about, point.0);
				}
				Geometry::MultiPoint(points) if layer.name == "place" => {
					for point in points {
						land.name(&about, point.0);
					}
				}
				Geometry::Polygon(area) => land.area(&layer.name, &about, tile, [area]),
				Geometry::MultiPolygon(areas) => land.area(&layer.name, &about, tile, areas),
				Geometry::LineString(line) => land.line(&layer.name, &about, tile, [line]),
				Geometry::MultiLineString(lines) => land.line(&layer.name, &about, tile, lines),
				_ => {}
			}
		}
	}
	Ok(land.write(tile))
}

/// What a tile says about a feature.
struct About(HashMap<String, Value>);

impl About {
	fn text(&self, key: &str) -> Option<&str> {
		match self.0.get(key)? {
			Value::String(text) => Some(text.trim()).filter(|text| !text.is_empty()),
			_ => None,
		}
	}

	fn number(&self, key: &str) -> Option<i64> {
		match self.0.get(key)? {
			Value::Int(number) | Value::SInt(number) => Some(*number),
			Value::UInt(number) => i64::try_from(*number).ok(),
			_ => None,
		}
	}
}

fn area_kind(layer: &str, about: &About) -> Option<&'static str> {
	let class = about.text("class").unwrap_or_default();
	match layer {
		"water" if about.text("brunnel") != Some("tunnel") => Some("water"),
		"building" => Some("building"),
		"landcover" if matches!(class, "grass" | "wood") => Some("park"),
		"landuse" if matches!(class, "cemetery" | "park" | "pitch" | "playground" | "zoo") => {
			Some("park")
		}
		// The others are borders on paper, some of them round half a city.
		"park" if matches!(class, "national_park" | "nature_reserve") => Some("park"),
		_ => None,
	}
}

fn line_kind(layer: &str, about: &About) -> Option<&'static str> {
	let class = about.text("class").unwrap_or_default();
	let hidden = about.text("brunnel") == Some("tunnel") || about.number("indoor") == Some(1);
	match (layer, class) {
		("waterway", _) if !hidden => Some("river"),
		("transportation", "motorway" | "trunk" | "primary") => Some("major_road"),
		("transportation", "secondary" | "tertiary" | "minor") => Some("minor_road"),
		("transportation", "service" | "track" | "path") if !hidden => Some("path"),
		("transportation", "rail" | "transit") if !hidden => Some("rail"),
		_ => None,
	}
}

impl Land {
	fn name(&mut self, about: &About, at: Coord) {
		// The next square has the ones past the edge.
		let inside = |value: f64| (0.0..EXTENT).contains(&value);
		let name = about
			.text("name_en")
			.or_else(|| about.text("name:latin"))
			.or_else(|| about.text("name"))
			.filter(|name| name.chars().nth(LONGEST_NAME).is_none());
		if let Some(name) = name
			&& inside(at.x)
			&& inside(at.y)
		{
			let rank = about.number("rank").unwrap_or(i64::from(u8::MAX));
			// Islands are ranked among themselves, so an islet would come before
			// the town beside it.
			let least = if about.text("class") == Some("island") {
				12
			} else {
				0
			};
			self.names.push((rank.max(least), name.to_owned(), at));
		}
	}

	fn area(
		&mut self,
		layer: &str,
		about: &About,
		tile: Tile,
		areas: impl IntoIterator<Item = Polygon>,
	) {
		let Some(kind) = area_kind(layer, about) else {
			return;
		};
		// About 30 square metres in London, or one pixel further out.
		let least = if tile.zoom == MAX_ZOOM { 200.0 } else { 64.0 };
		let seen = |ring: &LineString| {
			ring.0.len() >= 4 && Polygon::new(ring.clone(), Vec::new()).unsigned_area() >= least
		};
		for area in areas {
			let (outside, mut holes) = area.simplify(tile.seen()).into_inner();
			if seen(&outside) {
				holes.retain(seen);
				let area = Polygon::new(outside, holes);
				self.areas.entry(kind).or_default().push(area);
			}
		}
	}

	fn line(
		&mut self,
		layer: &str,
		about: &About,
		tile: Tile,
		lines: impl IntoIterator<Item = LineString>,
	) {
		let Some(kind) = line_kind(layer, about) else {
			return;
		};
		let lines = lines
			.into_iter()
			.map(|line| line.simplify(tile.seen()))
			.filter(|line| line.0.len() >= 2);
		self.lines.entry(kind).or_default().extend(lines);
	}

	fn write(mut self, tile: Tile) -> String {
		let mut features = Vec::new();
		// A millionth of a degree is a tenth of a metre.
		let precision = if tile.zoom < 12 { 1e5 } else { 1e6 };
		let place = |at: &Coord| {
			let (lng, lat) = tile.place(at.x / EXTENT, at.y / EXTENT);
			let round = |degrees: f64| (degrees * precision).round() / precision;
			format!("[{},{}]", round(lng), round(lat))
		};
		let path = |line: &LineString| list(line.0.iter().map(place));
		for (kind, areas) in &self.areas {
			let rings = |area: &Polygon| {
				list(
					std::iter::once(area.exterior())
						.chain(area.interiors())
						.map(path),
				)
			};
			let areas = list(areas.iter().map(rings));
			features.push(feature(
				&serde_json::json!({ "kind": kind }),
				"MultiPolygon",
				&areas,
			));
		}
		for (kind, lines) in &self.lines {
			let lines = list(lines.iter().map(path));
			features.push(feature(
				&serde_json::json!({ "kind": kind }),
				"MultiLineString",
				&lines,
			));
		}
		self.names.sort_by_key(|(rank, ..)| *rank);
		for (rank, name, at) in self.names.iter().take(MOST_NAMES) {
			let about = serde_json::json!({ "kind": "place", "name": name, "rank": rank });
			features.push(feature(&about, "Point", &place(at)));
		}
		format!(
			r#"{{"type":"FeatureCollection","features":{}}}"#,
			list(features.into_iter())
		)
	}
}

fn feature(about: &serde_json::Value, shape: &str, coordinates: &str) -> String {
	format!(
		r#"{{"type":"Feature","properties":{about},"geometry":{{"type":"{shape}","coordinates":{coordinates}}}}}"#
	)
}

fn list(items: impl Iterator<Item = String>) -> String {
	let mut out = String::from("[");
	for (index, item) in items.enumerate() {
		let comma = if index == 0 { "" } else { "," };
		let _ = write!(out, "{comma}{item}");
	}
	out.push(']');
	out
}
