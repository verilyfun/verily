//! Where an action happens.
//!
//! The name and radius are what people see. The exact point is private: it
//! decides place checks and never leaves the server. Nearby and the map search
//! by the centre of its public grid cell instead.

use leptoskit_db::Id;
use leptoskit_db::Timestamp;
use leptoskit_db::geo::Geography;
use leptoskit_db::geo::Point;
use leptoskit_db::table;
use verily_api::MapCell;
use verily_rewards::schema::ActionRow;

/// One action's place.
#[table(name = "action_places", unique(action_id))]
pub struct ActionPlace {
	pub id: Id<ActionPlace>,
	#[db(on_delete = cascade)]
	pub action_id: Id<ActionRow>,
	#[db(min_len = 1, max_len = 128)]
	pub place_name: String,
	/// Metres. Zero means the action is not tied to a circle on a map.
	#[db(min = 0, max = 50000)]
	pub radius_meters: i64,
	#[db(private)]
	pub latitude: Option<f64>,
	#[db(private)]
	pub longitude: Option<f64>,
	/// The centre of the point's public grid cell, from [`search_point`]. It is
	/// all that discovery may filter or order by, so no search can narrow down
	/// the exact point. A `PostGIS` geography (SRID 4326) with a `GiST` index on
	/// Postgres, and a `GeoPackage` point with an R*Tree on `SQLite`.
	#[db(geo(index), private)]
	pub search_point: Option<Geography<Point>>,
	#[db(created_at)]
	pub created_at: Timestamp,
	#[db(updated_at)]
	pub updated_at: Timestamp,
}

impl ActionPlace {
	/// How near to its pin people have to be, in metres. Zero without a pin,
	/// even though the creator's form keeps the number.
	#[must_use]
	pub fn pin_radius(&self) -> i64 {
		if self.latitude.is_some() && self.longitude.is_some() {
			self.radius_meters
		} else {
			0
		}
	}
}

/// Where discovery may say a place is: the centre of its public grid cell.
#[must_use]
pub fn search_point(cell: MapCell) -> Geography<Point> {
	let (latitude, longitude) = cell.center();
	Geography(Point::new(longitude, latitude))
}
