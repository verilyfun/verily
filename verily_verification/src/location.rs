//! Location decisions. Distance is measured by the database, not the phone.

use std::time::Duration;

use chrono::DateTime;
use chrono::Utc;

use verily_shared::EvidenceDecisionStatus;

#[derive(Debug, Clone, Copy)]
pub struct LocationPolicy {
	pub maximum_age: Duration,
	pub future_tolerance: Duration,
	pub maximum_plausible_speed_meters_per_second: f64,
	pub minimum_travel_distance_meters: f64,
}

impl Default for LocationPolicy {
	fn default() -> Self {
		Self {
			maximum_age: Duration::from_secs(5 * 60),
			future_tolerance: Duration::from_secs(60),
			maximum_plausible_speed_meters_per_second: 300.0,
			minimum_travel_distance_meters: 50_000.0,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationRisk {
	None,
	Stale,
	FromFuture,
	ImplausibleTravel,
}

#[derive(Debug, Clone, Copy)]
pub struct Observation {
	pub accuracy_meters: f64,
	pub captured_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy)]
pub struct PreviousObservation {
	pub distance_meters: f64,
	pub accuracy_meters: f64,
	pub captured_at: DateTime<Utc>,
}

impl LocationPolicy {
	/// How long a position can contradict another. Nobody needs longer to get
	/// anywhere on Earth, so older ones say nothing about the journey.
	#[must_use]
	pub fn longest_journey(self) -> Duration {
		/// Half the way around, a little generously.
		const FARTHEST_METERS: f64 = 20_050_000.0;
		Duration::from_secs_f64(FARTHEST_METERS / self.maximum_plausible_speed_meters_per_second)
	}

	/// How long ago the server can have received a position that contradicts
	/// one it receives now, with the phone's time for each as wrong as allowed.
	#[must_use]
	pub fn lookback(self) -> Duration {
		self.longest_journey() + self.maximum_age + self.future_tolerance
	}

	/// `others` are the person's other recent positions, in any order. Real
	/// travel is possible between every two of them, so one that isn't is
	/// enough. An older position can't be hidden behind a newer one.
	pub fn evaluate(
		self,
		now: DateTime<Utc>,
		current: Observation,
		others: &[PreviousObservation],
	) -> LocationRisk {
		if current.captured_at < now - self.maximum_age {
			return LocationRisk::Stale;
		}
		if current.captured_at > now + self.future_tolerance {
			return LocationRisk::FromFuture;
		}
		if others
			.iter()
			.any(|other| self.is_implausible(current, *other))
		{
			LocationRisk::ImplausibleTravel
		} else {
			LocationRisk::None
		}
	}

	fn is_implausible(self, current: Observation, other: PreviousObservation) -> bool {
		let apart = current.captured_at.signed_duration_since(other.captured_at);
		let seconds = apart.num_milliseconds().unsigned_abs() as f64 / 1000.0;
		let effective =
			(other.distance_meters - other.accuracy_meters - current.accuracy_meters).max(0.0);
		effective >= self.minimum_travel_distance_meters
			&& (seconds <= 0.0
				|| effective / seconds > self.maximum_plausible_speed_meters_per_second)
	}
}

#[derive(Debug, Clone, PartialEq)]
pub struct LocationDecision {
	pub status: EvidenceDecisionStatus,
	pub verifier_type: &'static str,
	pub reason_code: &'static str,
	pub summary: &'static str,
}

impl LocationDecision {
	/// The position is from too long before the check to say where someone is.
	#[must_use]
	pub fn too_old() -> Self {
		decision(
			EvidenceDecisionStatus::Rejected,
			"location-risk",
			"location_capture_stale",
			"Take a new location check and try again.",
		)
	}
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LocationError {
	#[error("the location input was refused")]
	Refused,
}

/// The server measures `distance_meters` and `others`. Coordinates are not returned.
pub fn decide(
	policy: LocationPolicy,
	now: DateTime<Utc>,
	current: Observation,
	max_accuracy_meters: f64,
	distance_meters: f64,
	radius_meters: f64,
	others: &[PreviousObservation],
) -> Result<LocationDecision, LocationError> {
	if !current.accuracy_meters.is_finite()
		|| current.accuracy_meters < 0.0
		|| !distance_meters.is_finite()
		|| !radius_meters.is_finite()
		|| radius_meters <= 0.0
	{
		return Err(LocationError::Refused);
	}
	let freshness = policy.evaluate(now, current, &[]);
	if freshness == LocationRisk::Stale {
		return Ok(LocationDecision::too_old());
	}
	if freshness == LocationRisk::FromFuture {
		return Ok(decision(
			EvidenceDecisionStatus::Rejected,
			"location-risk",
			"location_capture_time_invalid",
			"Check the phone clock, then take a new location check.",
		));
	}
	if current.accuracy_meters > max_accuracy_meters {
		return Ok(decision(
			EvidenceDecisionStatus::Rejected,
			"geofence",
			"location_accuracy_too_low",
			"The location was not precise enough.",
		));
	}
	let inside = distance_meters <= radius_meters;
	if inside && policy.evaluate(now, current, others) == LocationRisk::ImplausibleTravel {
		return Ok(decision(
			EvidenceDecisionStatus::ManualReview,
			"location-risk",
			"location_travel_needs_review",
			"A person will check this proof.",
		));
	}
	Ok(if inside {
		decision(
			EvidenceDecisionStatus::Accepted,
			"geofence",
			"inside_geofence",
			"Location check accepted.",
		)
	} else {
		decision(
			EvidenceDecisionStatus::Rejected,
			"geofence",
			"outside_geofence",
			"The check-in was outside the place.",
		)
	})
}

fn decision(
	status: EvidenceDecisionStatus,
	verifier_type: &'static str,
	reason_code: &'static str,
	summary: &'static str,
) -> LocationDecision {
	LocationDecision {
		status,
		verifier_type,
		reason_code,
		summary,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_database_distance_decides_the_geofence() {
		let now = DateTime::from_timestamp(1_700_000_100, 0).unwrap();
		let current = Observation {
			accuracy_meters: 8.0,
			captured_at: now,
		};
		let inside = decide(
			LocationPolicy::default(),
			now,
			current,
			50.0,
			10.0,
			100.0,
			&[],
		)
		.unwrap();
		assert_eq!(inside.reason_code, "inside_geofence");
		let outside = decide(
			LocationPolicy::default(),
			now,
			current,
			50.0,
			101.0,
			100.0,
			&[],
		)
		.unwrap();
		assert_eq!(outside.reason_code, "outside_geofence");
	}

	#[test]
	fn no_position_from_before_the_longest_journey_contradicts_another() {
		let policy = LocationPolicy::default();
		let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
		let current = Observation {
			accuracy_meters: 8.0,
			captured_at: now,
		};
		let farthest = |captured_at| PreviousObservation {
			distance_meters: 20_037_508.0,
			accuracy_meters: 8.0,
			captured_at,
		};
		let journey = policy.longest_journey();
		let hour = Duration::from_secs(60 * 60);
		let long_ago = farthest(now - journey);
		assert_eq!(
			policy.evaluate(now, current, &[long_ago]),
			LocationRisk::None
		);
		assert_eq!(
			policy.evaluate(now, current, &[long_ago, farthest(now - journey + hour)]),
			LocationRisk::ImplausibleTravel
		);
		assert!(policy.lookback() < hour * 19);
	}
}
