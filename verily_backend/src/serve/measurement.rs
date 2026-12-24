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

/// Rounded so that a check-in just outside the place never reads as inside.
pub(super) fn place(distance: f64, radius: f64, accuracy: f64) -> ProofMeasurement {
	ProofMeasurement::Place {
		distance_meters: whole(distance.ceil()),
		radius_meters: whole(radius.floor()),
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
	fn a_check_in_just_outside_never_reads_as_inside() {
		assert_eq!(
			place(100.2, 100.9, 7.1),
			ProofMeasurement::Place {
				distance_meters: 101,
				radius_meters: 100,
				accuracy_meters: 8,
			}
		);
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
