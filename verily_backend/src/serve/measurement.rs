//! What Verily measured in a proof, kept for the person who reviews it.
//!
//! A check-in, a venue code and a movement leave nothing to look at, so a
//! reviewer who only sees the action and the reason can do no more than guess.

use verily_api::ProofMeasurement;
use verily_verification::motion::MotionActionType;
use verily_verification::motion::MotionAnalysis;
use verily_verification::motion::MotionRule;

/// The form the evidence row keeps.
pub(crate) fn to_stored(measured: &ProofMeasurement) -> Option<String> {
	serde_json::to_string(measured).ok()
}

/// A row that holds nothing readable was never measured, as far as a reviewer
/// can tell.
pub(super) fn from_stored(stored: Option<&str>) -> Option<ProofMeasurement> {
	serde_json::from_str(stored?).ok()
}

/// Rounded so that a check-in reads as inside the place exactly when it was.
pub(super) fn place(distance: f64, radius: f64, accuracy: f64) -> ProofMeasurement {
	let allowed = radius.ceil();
	let away = if distance > radius {
		distance.ceil().max(allowed + 1.0)
	} else {
		distance.ceil()
	};
	ProofMeasurement::Place {
		distance_meters: whole(away),
		radius_meters: whole(allowed),
		accuracy_meters: whole(accuracy.ceil()),
	}
}

pub(super) fn motion(rule: &MotionRule, analysis: &MotionAnalysis) -> ProofMeasurement {
	let seconds = (analysis.duration_milliseconds + 500) / 1000;
	match rule.kind {
		MotionActionType::Stillness => ProofMeasurement::Stillness {
			steady: analysis.accepted,
			seconds,
		},
		MotionActionType::PhoneToss | MotionActionType::Rotation | MotionActionType::Shake => {
			ProofMeasurement::Repetitions {
				counted: analysis.repetition_count,
				wanted: rule.target_repetitions,
				seconds,
			}
		}
	}
}

#[allow(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "checked distances are finite and not negative, and the cast saturates"
)]
fn whole(meters: f64) -> u32 {
	meters as u32
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_check_in_reads_as_inside_exactly_when_it_was() {
		for (distance, radius, distance_meters, radius_meters) in [
			(100.2, 100.9, 101, 101),
			(100.9, 100.9, 101, 101),
			(100.95, 100.9, 102, 101),
			(100.2, 100.0, 101, 100),
			(100.0, 100.0, 100, 100),
			(0.0, 25.0, 0, 25),
		] {
			assert_eq!(
				place(distance, radius, 7.1),
				ProofMeasurement::Place {
					distance_meters,
					radius_meters,
					accuracy_meters: 8,
				},
				"{distance} of {radius}"
			);
		}
	}

	#[test]
	fn a_measurement_survives_its_row_and_an_unknown_one_is_no_measurement() {
		let measured = ProofMeasurement::Stillness {
			steady: true,
			seconds: 6,
		};
		let stored = to_stored(&measured);
		assert_eq!(from_stored(stored.as_deref()), Some(measured));
		for unknown in [None, Some(""), Some("{\"kind\":\"heartbeat\"}")] {
			assert_eq!(from_stored(unknown), None);
		}
	}
}
