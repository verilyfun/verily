//! What Verily measured in a proof, in words for the person who reviews it.

use crate::l10n::use_l10n;
use crate::model::ProofKind;
use crate::model::ProofMeasurement;

/// One sentence for each thing that was measured. A photo or recording can have
/// none, because the reviewer opens it instead.
pub(crate) fn sentences(kind: ProofKind, measured: Option<&ProofMeasurement>) -> Vec<String> {
	let l10n = use_l10n();
	let Some(measured) = measured else {
		return match kind {
			ProofKind::Photo | ProofKind::Video | ProofKind::Audio => Vec::new(),
			ProofKind::VenueCode
			| ProofKind::App
			| ProofKind::Presence
			| ProofKind::Movement
			| ProofKind::Note => vec![l10n.review_measured_nothing().to_owned()],
		};
	};
	match measured {
		ProofMeasurement::VenueCode => vec![l10n.review_measured_code().to_owned()],
		ProofMeasurement::App { confirmed: true } => vec![l10n.review_measured_app().to_owned()],
		ProofMeasurement::App { confirmed: false } => {
			vec![l10n.review_measured_app_refused().to_owned()]
		}
		ProofMeasurement::Place {
			distance_meters,
			radius_meters,
			accuracy_meters,
		} => vec![
			l10n.review_measured_place(&meters(*distance_meters), &meters(*radius_meters)),
			l10n.review_measured_accuracy(&meters(*accuracy_meters)),
		],
		ProofMeasurement::Repetitions {
			counted,
			wanted,
			seconds,
		} => vec![l10n.review_measured_repetitions(
			i64::from(*counted),
			i64::from(*wanted),
			i64::from(*seconds),
		)],
		ProofMeasurement::Stillness { steady, seconds } => vec![if *steady {
			l10n.review_measured_steady(i64::from(*seconds))
		} else {
			l10n.review_measured_unsteady().to_owned()
		}],
		ProofMeasurement::Media {
			seconds,
			shortest_seconds,
			longest_seconds,
			task,
			label,
			found,
		} => {
			let label = crate::editor::quick_name(*task, label);
			let mut said = vec![if *found {
				l10n.review_measured_found(&label)
			} else {
				l10n.review_measured_not_found(&label)
			}];
			if let Some(seconds) = seconds {
				said.push(match shortest_seconds.zip(*longest_seconds) {
					Some((shortest, longest)) => l10n.review_measured_length(
						i64::from(*seconds),
						i64::from(shortest),
						i64::from(longest),
					),
					None => l10n.capture_review_duration(i64::from(*seconds)),
				});
			}
			said
		}
	}
}

fn meters(meters: u32) -> String {
	let l10n = use_l10n();
	if meters < 1000 {
		l10n.unit_meters(i64::from(meters))
	} else {
		l10n.unit_kilometers(&format!("{:.1}", f64::from(meters) / 1000.0))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::QuickTask;

	fn shown(kind: ProofKind, measured: Option<&ProofMeasurement>) -> Vec<String> {
		crate::test_runtime::install();
		leptoskit::reactive::Owner::new().with(|| {
			crate::Shared::new().provide();
			sentences(kind, measured)
		})
	}

	fn said(kind: ProofKind, measured: ProofMeasurement) -> String {
		shown(kind, Some(&measured)).join(" ")
	}

	#[test]
	fn a_reviewer_reads_what_was_measured_and_what_the_action_asks() {
		assert_eq!(
			said(
				ProofKind::Presence,
				ProofMeasurement::Place {
					distance_meters: 34,
					radius_meters: 1500,
					accuracy_meters: 12,
				}
			),
			"The check-in was 34\u{a0}m from the middle of the place. The action allows \
			 1.5\u{a0}km. The phone gave its position to within 12\u{a0}m."
		);
		assert_eq!(
			said(
				ProofKind::Movement,
				ProofMeasurement::Repetitions {
					counted: 3,
					wanted: 5,
					seconds: 9,
				}
			),
			"Verily counted 3 of 5 movements in 9 seconds."
		);
		assert_eq!(
			said(
				ProofKind::Movement,
				ProofMeasurement::Stillness {
					steady: true,
					seconds: 1,
				}
			),
			"The phone was held steady for 1 second."
		);
		assert_eq!(
			said(
				ProofKind::Audio,
				ProofMeasurement::Media {
					seconds: Some(4),
					shortest_seconds: Some(8),
					longest_seconds: Some(30),
					task: QuickTask::Sound,
					label: "Clapping".into(),
					found: false,
				}
			),
			"Verily's check didn't find “Clapping”. The recording runs 4 seconds. \
			 The action asks for 8 to 30."
		);
	}

	#[test]
	fn a_photo_has_no_length() {
		let photo = ProofMeasurement::Media {
			seconds: None,
			shortest_seconds: None,
			longest_seconds: None,
			task: QuickTask::Gesture,
			label: "Thumb_Up".into(),
			found: true,
		};
		assert_eq!(
			said(ProofKind::Photo, photo),
			"Verily's check found “Thumbs up”."
		);
	}

	#[test]
	fn a_code_and_an_app_speak_only_for_what_they_answered() {
		assert_eq!(
			said(ProofKind::VenueCode, ProofMeasurement::VenueCode),
			"The venue code was right. It can't be used again."
		);
		for (confirmed, expected) in [
			(true, "The App confirmed this."),
			(false, "The App said that this wasn't done."),
		] {
			assert_eq!(
				said(ProofKind::App, ProofMeasurement::App { confirmed }),
				expected
			);
		}
	}

	#[test]
	fn proof_without_a_measurement_says_so_unless_it_can_be_opened() {
		for kind in [ProofKind::VenueCode, ProofKind::App, ProofKind::Movement] {
			assert_eq!(
				shown(kind, None),
				["Verily has no measurement for this proof."],
				"{kind:?}"
			);
		}
		assert!(shown(ProofKind::Video, None).is_empty());
	}
}
