//! Correlates one proof with a day of others, to find the same recording
//! handed in twice and groups of accounts working as one.
//!
//! The rules are fixed and do not depend on the order of the history. They
//! never decide that an action happened. They let the usual checks carry on,
//! ask for a person, or refuse a recording that was already used.

use std::collections::HashSet;

use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use uuid::Uuid;

/// Stored with every assessment. Change it whenever a rule or weight changes.
pub const POLICY_VERSION: &str = "verily-abuse-v2";
/// Other proof is compared when it came in this long before or after.
pub const HISTORY_WINDOW: TimeDelta = TimeDelta::hours(24);
/// Readers ask for one row more than this, so a cut-off history is noticed.
pub const HISTORY_LIMIT: usize = 2000;
/// Captures this close together count as the same moment.
pub const SAME_MOMENT: TimeDelta = TimeDelta::minutes(2);

const VELOCITY_WINDOW: TimeDelta = TimeDelta::minutes(10);
const MAXIMUM_CAPTURE_AGE: TimeDelta = TimeDelta::hours(24);
const FUTURE_TOLERANCE: TimeDelta = TimeDelta::minutes(5);

const VELOCITY_ATTEMPTS: usize = 5;
const ACCOUNTS_ON_ONE_DEVICE: usize = 3;
const DEVICES_ON_ONE_ACCOUNT: usize = 4;
const ACCOUNTS_AT_ONE_PLACE: usize = 8;

const REVIEW_SCORE: u32 = 35;
const HIGHEST_SCORE: u32 = 100;

/// Why a proof was held or refused. These are for staff and never name anyone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Signal {
	HistoryLimitExceeded,
	EvidenceReplay,
	CaptureClockAnomaly,
	StaleCapture,
	UntrustedCapture,
	ImmutableEvidenceMissing,
	AccountVelocity,
	DeviceAccountConcentration,
	AccountDeviceChurn,
	LocationTimeConcentration,
	CoordinatedCluster,
}

impl Signal {
	#[must_use]
	pub const fn code(self) -> &'static str {
		match self {
			Self::HistoryLimitExceeded => "history_limit_exceeded",
			Self::EvidenceReplay => "evidence_replay",
			Self::CaptureClockAnomaly => "capture_clock_anomaly",
			Self::StaleCapture => "stale_capture",
			Self::UntrustedCapture => "untrusted_capture",
			Self::ImmutableEvidenceMissing => "immutable_evidence_missing",
			Self::AccountVelocity => "account_velocity",
			Self::DeviceAccountConcentration => "device_account_concentration",
			Self::AccountDeviceChurn => "account_device_churn",
			Self::LocationTimeConcentration => "location_time_concentration",
			Self::CoordinatedCluster => "coordinated_cluster",
		}
	}

	const fn weight(self) -> u32 {
		match self {
			Self::HistoryLimitExceeded | Self::EvidenceReplay => HIGHEST_SCORE,
			Self::CaptureClockAnomaly => 70,
			Self::DeviceAccountConcentration => 55,
			Self::UntrustedCapture | Self::ImmutableEvidenceMissing => 45,
			Self::AccountVelocity => 40,
			Self::StaleCapture | Self::AccountDeviceChurn | Self::LocationTimeConcentration => 35,
			Self::CoordinatedCluster => 30,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
	/// The usual checks decide.
	Allow,
	ManualReview,
	Reject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
	pub disposition: Disposition,
	/// 0 to 100.
	pub score: u32,
	/// In [`Signal`] order.
	pub signals: Vec<Signal>,
}

/// What one stored proof says about who handed it in, where and when.
///
/// It is not `Debug`, so these facts cannot end up in a log line.
#[derive(Clone)]
pub struct Observation {
	pub attempt: Uuid,
	pub account: Uuid,
	pub action: Uuid,
	/// Hardware that signed the capture. `None` when the platform does not
	/// identify the phone, as on an iPhone.
	pub device: Option<String>,
	pub cell: Option<PlaceCell>,
	pub captured_at: DateTime<Utc>,
	pub submitted_at: DateTime<Utc>,
}

/// The proof being assessed.
pub struct Candidate {
	pub observation: Observation,
	/// The same bytes already came in with another attempt.
	pub replayed: bool,
	/// The capture is trusted, or its signature may still arrive.
	pub capture_trusted: bool,
	/// Its bytes are pinned by a digest, and by a stored version for media.
	pub evidence_sealed: bool,
}

/// A hundredth of a degree each way, about a kilometre north to south. Only
/// good for noticing a crowd: it is no geofence.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PlaceCell(i32, i32);

impl PlaceCell {
	#[must_use]
	#[expect(
		clippy::cast_possible_truncation,
		reason = "the range check keeps both cells under 36,000"
	)]
	pub fn containing(latitude: f64, longitude: f64) -> Option<Self> {
		((-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude)).then(|| {
			Self(
				(latitude * 100.0).floor() as i32,
				(longitude * 100.0).floor() as i32,
			)
		})
	}
}

/// Compares `candidate` with other proof handed in within [`HISTORY_WINDOW`] of
/// it. Every window is measured from when proof came in, so waiting for a slow
/// check or an appeal never makes a burst look old.
#[must_use]
pub fn assess(candidate: &Candidate, history: &[Observation]) -> Assessment {
	if candidate.replayed {
		return Assessment {
			disposition: Disposition::Reject,
			score: HIGHEST_SCORE,
			signals: vec![Signal::EvidenceReplay],
		};
	}
	if history.len() > HISTORY_LIMIT {
		return scored(vec![Signal::HistoryLimitExceeded]);
	}
	let mut signals = capture_signals(candidate);
	let recent: Vec<_> = history
		.iter()
		.filter(|other| {
			(other.submitted_at - candidate.observation.submitted_at).abs() <= HISTORY_WINDOW
		})
		.collect();
	signals.extend(correlated_signals(&candidate.observation, &recent));
	scored(signals)
}

fn capture_signals(candidate: &Candidate) -> Vec<Signal> {
	let delay = candidate.observation.submitted_at - candidate.observation.captured_at;
	[
		(delay < -FUTURE_TOLERANCE, Signal::CaptureClockAnomaly),
		(delay > MAXIMUM_CAPTURE_AGE, Signal::StaleCapture),
		(!candidate.capture_trusted, Signal::UntrustedCapture),
		(!candidate.evidence_sealed, Signal::ImmutableEvidenceMissing),
	]
	.into_iter()
	.filter_map(|(found, signal)| found.then_some(signal))
	.collect()
}

/// The most attempts this account handed in proof for during any
/// [`VELOCITY_WINDOW`] that includes `proof`.
fn busiest_window(proof: &Observation, recent: &[&Observation]) -> usize {
	let own: Vec<_> = recent
		.iter()
		.filter(|other| other.account == proof.account)
		.map(|other| (other.submitted_at, other.attempt))
		.chain([(proof.submitted_at, proof.attempt)])
		.collect();
	let within =
		|from: DateTime<Utc>, to: DateTime<Utc>| from <= to && to - from <= VELOCITY_WINDOW;
	own.iter()
		.filter(|(start, _)| within(*start, proof.submitted_at))
		.map(|(start, _)| {
			own.iter()
				.filter(|(at, _)| within(*start, *at))
				.map(|(_, attempt)| attempt)
				.collect::<HashSet<_>>()
				.len()
		})
		.max()
		.unwrap_or_default()
}

fn correlated_signals(proof: &Observation, recent: &[&Observation]) -> Vec<Signal> {
	let mut devices: HashSet<&str> = proof.device.as_deref().into_iter().collect();
	let mut on_device = HashSet::from([proof.account]);
	let mut at_place = HashSet::from([proof.account]);
	for other in recent {
		if other.account == proof.account {
			devices.extend(other.device.as_deref());
		}
		if proof.device.is_some() && other.device == proof.device {
			on_device.insert(other.account);
		}
		if proof.cell.is_some()
			&& other.cell == proof.cell
			&& other.action == proof.action
			&& (other.captured_at - proof.captured_at).abs() <= SAME_MOMENT
		{
			at_place.insert(other.account);
		}
	}
	let shared_device = on_device.len() >= ACCOUNTS_ON_ONE_DEVICE;
	let crowded = at_place.len() >= ACCOUNTS_AT_ONE_PLACE;
	[
		(
			busiest_window(proof, recent) >= VELOCITY_ATTEMPTS,
			Signal::AccountVelocity,
		),
		(shared_device, Signal::DeviceAccountConcentration),
		(
			devices.len() >= DEVICES_ON_ONE_ACCOUNT,
			Signal::AccountDeviceChurn,
		),
		(crowded, Signal::LocationTimeConcentration),
		(shared_device && crowded, Signal::CoordinatedCluster),
	]
	.into_iter()
	.filter_map(|(found, signal)| found.then_some(signal))
	.collect()
}

fn scored(signals: Vec<Signal>) -> Assessment {
	let total: u32 = signals.iter().map(|signal| signal.weight()).sum();
	let score = total.min(HIGHEST_SCORE);
	Assessment {
		disposition: if score >= REVIEW_SCORE {
			Disposition::ManualReview
		} else {
			Disposition::Allow
		},
		score,
		signals,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn now() -> DateTime<Utc> {
		DateTime::from_timestamp(1_798_000_000, 0).unwrap()
	}

	/// Somebody else's proof for the same action, from a minute ago.
	fn other() -> Observation {
		Observation {
			attempt: Uuid::new_v4(),
			account: Uuid::new_v4(),
			action: Uuid::from_u128(1),
			device: None,
			cell: None,
			captured_at: now() - TimeDelta::minutes(1),
			submitted_at: now() - TimeDelta::minutes(1),
		}
	}

	fn candidate() -> Candidate {
		Candidate {
			observation: Observation {
				device: Some("phone".to_owned()),
				cell: PlaceCell::containing(51.5007, -0.1246),
				..other()
			},
			replayed: false,
			capture_trusted: true,
			evidence_sealed: true,
		}
	}

	fn signals(candidate: &Candidate, history: &[Observation]) -> Vec<Signal> {
		assess(candidate, history).signals
	}

	/// `count` proofs, each one changed by `with` from someone else's.
	fn others(count: usize, with: impl Fn(&mut Observation)) -> Vec<Observation> {
		(0..count)
			.map(|_| {
				let mut one = other();
				with(&mut one);
				one
			})
			.collect()
	}

	#[test]
	fn clean_proof_is_left_to_the_usual_checks() {
		let clean = assess(&candidate(), &others(20, |_| {}));
		assert_eq!(clean.disposition, Disposition::Allow);
		assert_eq!((clean.score, clean.signals), (0, vec![]));
	}

	#[test]
	fn a_replay_is_refused_whatever_else_is_true() {
		let mut replay = candidate();
		replay.replayed = true;
		replay.capture_trusted = false;
		let refused = assess(&replay, &others(HISTORY_LIMIT + 1, |_| {}));
		assert_eq!(refused.disposition, Disposition::Reject);
		assert_eq!(refused.signals, [Signal::EvidenceReplay]);
	}

	#[test]
	fn a_history_that_was_cut_off_needs_a_person() {
		let whole = assess(&candidate(), &others(HISTORY_LIMIT, |_| {}));
		assert_eq!(whole.disposition, Disposition::Allow);
		let cut = assess(&candidate(), &others(HISTORY_LIMIT + 1, |_| {}));
		assert_eq!(cut.disposition, Disposition::ManualReview);
		assert_eq!(
			(cut.score, cut.signals),
			(100, vec![Signal::HistoryLimitExceeded])
		);
	}

	#[test]
	fn a_fifth_attempt_in_ten_minutes_needs_a_person() {
		let mine = candidate();
		let account = mine.observation.account;
		let earlier = |count| others(count, |one| one.account = account);
		assert_eq!(signals(&mine, &earlier(3)), []);
		assert_eq!(signals(&mine, &earlier(4)), [Signal::AccountVelocity]);

		// Several proofs of one attempt are one attempt, and older ones are not
		// a burst.
		let attempt = Uuid::new_v4();
		let one_attempt = others(9, |one| (one.account, one.attempt) = (account, attempt));
		assert_eq!(signals(&mine, &one_attempt), []);
		let spread_out = others(9, |one| {
			one.account = account;
			one.submitted_at = now() - TimeDelta::minutes(12);
		});
		assert_eq!(signals(&mine, &spread_out), []);
	}

	#[test]
	fn a_burst_is_noticed_wherever_in_it_the_proof_came_in() {
		let mine = candidate();
		let sent = |minutes: [i64; 4]| {
			minutes
				.map(|minutes| Observation {
					account: mine.observation.account,
					submitted_at: mine.observation.submitted_at + TimeDelta::minutes(minutes),
					..other()
				})
				.to_vec()
		};
		for burst in [[-9, -6, -4, -1], [-5, -1, 1, 5], [1, 2, 3, 10]] {
			assert_eq!(signals(&mine, &sent(burst)), [Signal::AccountVelocity]);
		}
		// Five in twenty minutes, and never five in ten.
		assert_eq!(signals(&mine, &sent([-9, -8, 8, 9])), []);
	}

	#[test]
	fn a_third_account_on_one_phone_needs_a_person() {
		let mine = candidate();
		let same_phone =
			|count| others(count, |one| one.device.clone_from(&mine.observation.device));
		assert_eq!(signals(&mine, &same_phone(1)), []);
		assert_eq!(
			signals(&mine, &same_phone(2)),
			[Signal::DeviceAccountConcentration]
		);

		// Two phones nobody could identify are not the same phone.
		let mut unknown = candidate();
		unknown.observation.device = None;
		assert_eq!(signals(&unknown, &others(5, |_| {})), []);
	}

	#[test]
	fn a_fourth_phone_on_one_account_needs_a_person() {
		let mine = candidate();
		let phones = |count: usize| {
			(0..count)
				.map(|index| Observation {
					account: mine.observation.account,
					attempt: mine.observation.attempt,
					device: Some(format!("phone {index}")),
					..other()
				})
				.collect::<Vec<_>>()
		};
		assert_eq!(signals(&mine, &phones(2)), []);
		assert_eq!(signals(&mine, &phones(3)), [Signal::AccountDeviceChurn]);
	}

	#[test]
	fn an_eighth_account_in_one_place_at_one_moment_needs_a_person() {
		let mine = candidate();
		let here = |count| others(count, |one| one.cell = mine.observation.cell);
		assert_eq!(signals(&mine, &here(6)), []);
		assert_eq!(
			signals(&mine, &here(7)),
			[Signal::LocationTimeConcentration]
		);

		for elsewhere in [
			others(9, |one| {
				one.cell = mine.observation.cell;
				one.action = Uuid::from_u128(2);
			}),
			others(9, |one| {
				one.cell = mine.observation.cell;
				one.captured_at -= TimeDelta::minutes(3);
			}),
			others(9, |one| one.cell = PlaceCell::containing(48.8584, 2.2945)),
			others(9, |_| {}),
		] {
			assert_eq!(signals(&mine, &elsewhere), []);
		}
	}

	#[test]
	fn a_crowd_on_one_phone_is_a_cluster_in_any_order() {
		let mine = candidate();
		let mut ring = others(7, |one| {
			one.cell = mine.observation.cell;
			one.device.clone_from(&mine.observation.device);
		});
		ring.extend(others(5, |_| {}));
		let forwards = assess(&mine, &ring);
		assert_eq!(
			forwards.signals,
			[
				Signal::DeviceAccountConcentration,
				Signal::LocationTimeConcentration,
				Signal::CoordinatedCluster,
			]
		);
		assert_eq!(forwards.score, 100);
		ring.reverse();
		assert_eq!(assess(&mine, &ring), forwards);
	}

	#[test]
	fn an_untrusted_unsealed_or_badly_timed_capture_needs_a_person() {
		type Change = fn(&mut Candidate);
		let cases: [(Change, Signal); 4] = [
			(|one| one.capture_trusted = false, Signal::UntrustedCapture),
			(
				|one| one.evidence_sealed = false,
				Signal::ImmutableEvidenceMissing,
			),
			(
				|one| one.observation.captured_at += TimeDelta::minutes(6),
				Signal::CaptureClockAnomaly,
			),
			(
				|one| one.observation.captured_at -= TimeDelta::hours(25),
				Signal::StaleCapture,
			),
		];
		for (change, signal) in cases {
			let mut proof = candidate();
			change(&mut proof);
			let held = assess(&proof, &[]);
			assert_eq!(held.signals, [signal]);
			assert_eq!(held.disposition, Disposition::ManualReview, "{signal:?}");
		}
	}

	#[test]
	fn yesterdays_proof_is_forgotten() {
		let mine = candidate();
		let old = others(9, |one| {
			one.cell = mine.observation.cell;
			one.device.clone_from(&mine.observation.device);
			one.submitted_at = now() - TimeDelta::hours(25);
		});
		assert_eq!(signals(&mine, &old), []);
	}

	#[test]
	fn a_place_is_kept_only_as_a_coarse_cell() {
		let cell = PlaceCell::containing;
		assert!(cell(51.5007, -0.1246) == cell(51.5093, -0.1201));
		assert!(cell(51.5007, -0.1246) != cell(51.5107, -0.1246));
		assert!(cell(0.005, 0.005) != cell(-0.005, 0.005));
		assert!(cell(90.0, 180.0).is_some());
		for (latitude, longitude) in [(90.1, 0.0), (0.0, -180.1), (f64::NAN, 0.0)] {
			assert!(cell(latitude, longitude).is_none());
		}
	}
}
