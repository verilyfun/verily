//! A change an agent prepared, in full. The person confirms what they read
//! here, so every term of the change has to be on it.

use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::View;
use verily_ink::sketches;
use verily_shared::Timestamp;

use crate::chrome;
use crate::editor::movement_name;
use crate::editor::quick_name;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AgentChange;
use crate::model::DraftInput;
use crate::model::DraftRecurrence;
use crate::model::DraftSchedule;
use crate::model::PhoneMotion;
use crate::model::ProofCheck;
use crate::model::ProofKind;
use crate::model::ProofRule;
use crate::theme;
use crate::theme::Role;

/// Everything `change` does, ending with what confirming it leads to.
pub(crate) fn details(change: &AgentChange) -> Element {
	let l10n = use_l10n();
	let title = change.title();
	let seed = chrome::seed_for(title);
	let heading = View()
		.class("gap-1")
		.child(chrome::Label(what(change, &l10n)))
		.child(chrome::Title(title))
		.child(chrome::Muted(effect(change, &l10n)));
	let Some(draft) = change.draft() else {
		return chrome::Card(seed, Fragment::new().with(heading));
	};
	let summary = draft.summary.trim();
	View()
		.class(theme::STACK)
		.child(chrome::Card(
			seed,
			Fragment::new()
				.with(heading)
				.with((!summary.is_empty()).then(|| chrome::Body(summary))),
		))
		.child(place(draft, seed + 1))
		.child(proofs(draft, seed + 2))
		.children(
			draft
				.schedule
				.as_ref()
				.map(|schedule| timing(schedule, seed + 3)),
		)
		.child(reward(draft, seed + 4))
}

fn what(change: &AgentChange, l10n: &L10n) -> &'static str {
	match change {
		AgentChange::Create { publish: false, .. } => l10n.approve_create_draft(),
		AgentChange::Create { publish: true, .. } => l10n.approve_create(),
		AgentChange::Edit { publish: false, .. } => l10n.approve_edit_draft(),
		AgentChange::Edit { publish: true, .. } => l10n.approve_edit(),
		AgentChange::Publish { .. } => l10n.approve_publish(),
		AgentChange::Pause { .. } => l10n.approve_pause(),
		AgentChange::Resume { .. } => l10n.approve_resume(),
	}
}

fn effect(change: &AgentChange, l10n: &L10n) -> &'static str {
	match change {
		AgentChange::Pause { .. } => l10n.approve_pause_effect(),
		AgentChange::Resume { .. } => l10n.approve_resume_effect(),
		AgentChange::Create { publish: false, .. } | AgentChange::Edit { publish: false, .. } => {
			l10n.approve_draft_effect()
		}
		AgentChange::Create { draft, .. }
		| AgentChange::Edit { draft, .. }
		| AgentChange::Publish { draft, .. } => {
			if draft.reward_amount.trim().is_empty() {
				l10n.approve_live_effect()
			} else {
				l10n.approve_fund_effect()
			}
		}
	}
}

fn place(draft: &DraftInput, seed: i64) -> Element {
	let l10n = use_l10n();
	let pin = draft.latitude.zip(draft.longitude).map(|(lat, lon)| {
		// The creator's own pin. Six decimals is about ten centimetres.
		l10n.approve_coordinates(&format!("{lat:.6}"), &format!("{lon:.6}"))
	});
	chrome::RoleCard(
		Role::Place,
		seed,
		Fragment::new()
			.with(
				View()
					.class("flex flex-row items-center gap-2")
					.child(sketches::pin(24.0, seed))
					.child(
						View()
							.class("flex-1 min-w-0")
							.child(chrome::Title(draft.place_name.clone())),
					),
			)
			.with(
				(draft.radius_meters > 0)
					.then(|| chrome::Body(l10n.action_place_radius(draft.radius_meters))),
			)
			.with(pin.map(chrome::Body)),
	)
}

fn proofs(draft: &DraftInput, seed: i64) -> Element {
	let l10n = use_l10n();
	let rows = if draft.proof_rules.is_empty() {
		// A draft saved before proofs had rules of their own.
		draft
			.proofs
			.iter()
			.map(|kind| row(kind_name(*kind, &l10n), Vec::new(), seed))
			.collect::<Vec<_>>()
	} else {
		draft
			.proof_rules
			.iter()
			.map(|rule| proof(rule, draft.motion, seed))
			.collect()
	};
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(l10n.editor_proof_heading()))
			.with(
				View()
					.role(AriaRole::List)
					.class(theme::STACK)
					.children(rows),
			),
	)
}

fn row(title: &str, lines: Vec<String>, seed: i64) -> Element {
	View()
		.role(AriaRole::ListItem)
		.class("flex flex-row items-start gap-3")
		.child(sketches::open_box(seed + chrome::seed_for(title)))
		.child(
			View()
				.class("flex-1 min-w-0 gap-1")
				.child(chrome::Label(title))
				.children(lines.into_iter().map(chrome::Body)),
		)
}

fn proof(rule: &ProofRule, motion: Option<PhoneMotion>, seed: i64) -> Element {
	let l10n = use_l10n();
	let mut lines = vec![kind_name(rule.kind, &l10n).to_owned()];
	if !rule.instructions.trim().is_empty() {
		lines.push(rule.instructions.clone());
	}
	match &rule.check {
		ProofCheck::Standard {} => {
			if rule.kind == ProofKind::Movement {
				lines.extend(motion.map(|motion| motion_name(motion, &l10n)));
			}
		}
		ProofCheck::Media {
			prompt,
			local_check,
		} => {
			if !prompt.trim().is_empty() {
				lines.push(l10n.approve_checked_by(prompt));
			}
			lines.extend(
				local_check
					.as_ref()
					.map(|check| l10n.approve_looks_for(&quick_name(check.task, &check.label))),
			);
		}
		ProofCheck::Repetitions {
			movement,
			repetitions,
		} => lines.push(l10n.approve_reps(movement_name(*movement), i64::from(*repetitions))),
		ProofCheck::Partner { .. } => lines.push(l10n.approve_app().to_owned()),
	}
	if let Some(recording) = rule.recording {
		lines.push(l10n.approve_recording(
			i64::from(recording.min_seconds),
			i64::from(recording.max_seconds),
		));
		if recording.spoken_word {
			lines.push(l10n.approve_spoken_word().to_owned());
		}
	}
	row(&rule.title, lines, seed)
}

fn kind_name(kind: ProofKind, l10n: &L10n) -> &'static str {
	match kind {
		ProofKind::Photo => l10n.review_kind_photo(),
		ProofKind::Video => l10n.review_kind_video(),
		ProofKind::Audio => l10n.review_kind_audio(),
		ProofKind::Presence => l10n.review_kind_location(),
		ProofKind::Movement => l10n.review_kind_motion(),
		ProofKind::VenueCode => l10n.review_kind_qr_code(),
		ProofKind::App => l10n.review_kind_external_app(),
		ProofKind::Note => l10n.review_kind_note(),
	}
}

fn motion_name(motion: PhoneMotion, l10n: &L10n) -> String {
	match motion {
		PhoneMotion::Rotation { repetitions } => l10n
			.capture_motion_target_rotation(i64::from(repetitions), l10n.capture_motion_axis_yaw()),
		PhoneMotion::Shake { repetitions } => {
			l10n.capture_motion_target_shake(i64::from(repetitions))
		}
		PhoneMotion::Stillness { seconds } => {
			l10n.capture_motion_target_stillness(i64::from(seconds))
		}
	}
}

fn timing(schedule: &DraftSchedule, seed: i64) -> Element {
	let l10n = use_l10n();
	let opens = schedule.opens_at.as_deref().map(date);
	let closes = schedule.closes_at.as_deref().map(date);
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(l10n.editor_timing_heading()))
			.with(chrome::Body(match schedule.recurrence {
				DraftRecurrence::Once => l10n.approve_once().to_owned(),
				DraftRecurrence::Daily => l10n.approve_daily(&schedule.time_zone),
			}))
			.with(opens.map(|date| chrome::Body(l10n.approve_opens(&date))))
			.with(closes.map(|date| chrome::Body(l10n.approve_closes(&date))))
			.with(
				schedule
					.max_verified_completions
					.map(|count| chrome::Body(l10n.approve_capacity(count))),
			),
	)
}

fn reward(draft: &DraftInput, seed: i64) -> Element {
	let l10n = use_l10n();
	let amount = draft.reward_amount.trim();
	let terms = if amount.is_empty() {
		Fragment::new().with(chrome::Body(l10n.approve_no_reward()))
	} else {
		let each = usdc(amount);
		match &draft.schedule {
			// Without terms the draft keeps the ones it already has.
			None => Fragment::new().with(chrome::Body(each)),
			Some(schedule) => Fragment::new()
				.with(chrome::Title(
					l10n.approve_reward(&each, schedule.max_payouts),
				))
				.with(
					total(amount, schedule.max_payouts)
						.map(|total| chrome::Body(l10n.editor_reward_budget(&usdc(&total)))),
				)
				.with(chrome::Body(
					l10n.approve_wins(schedule.max_wins_per_account),
				))
				.with(
					schedule
						.expires_at
						.as_deref()
						.map(|end| chrome::Body(l10n.approve_until(&date(end)))),
				)
				.with(chrome::Body(
					l10n.editor_reward_refund_delay(schedule.refund_delay_days),
				)),
		}
	};
	chrome::RoleCard(
		Role::Reward,
		seed,
		Fragment::new()
			.with(chrome::Label(l10n.editor_reward_heading()))
			.with(terms),
	)
}

fn usdc(amount: &str) -> String {
	format!("{amount} USDC")
}

/// Multiplies in whole millionths, the token's smallest unit, so the total
/// shown is exactly what the escrow asks for.
fn total(amount: &str, payouts: i64) -> Option<String> {
	const UNIT: u128 = 1_000_000;
	let (whole, part) = amount.split_once('.').unwrap_or((amount, ""));
	let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
	if whole.is_empty() || part.len() > 6 || !digits(whole) || !digits(part) {
		return None;
	}
	let units = whole
		.parse::<u128>()
		.ok()?
		.checked_mul(UNIT)?
		.checked_add(format!("{part:0<6}").parse().ok()?)?
		.checked_mul(u128::try_from(payouts).ok()?)?;
	let (whole, part) = (units / UNIT, units % UNIT);
	Some(if part == 0 {
		whole.to_string()
	} else {
		format!("{whole}.{part:06}")
			.trim_end_matches('0')
			.to_owned()
	})
}

/// One instant in UTC, as the editor writes them. Text that is not a date is
/// shown as it is instead of hiding a term.
fn date(text: &str) -> String {
	text.parse::<Timestamp>().map_or_else(
		|_| text.to_owned(),
		|date| date.format("%Y-%m-%d %H:%M UTC").to_string(),
	)
}

#[cfg(test)]
pub(crate) mod fixture {
	use super::*;
	use crate::model::CameraMovement;
	use crate::model::QuickCheck;
	use crate::model::QuickTask;
	use crate::model::RecordingRule;

	/// A rewarded action that uses every kind of term a change can carry.
	pub fn draft() -> DraftInput {
		let mut place = ProofRule::new(ProofKind::Presence, "Be at Lock 7", "Share where you are.");
		place.recording = None;
		let mut photo = ProofRule::new(ProofKind::Photo, "The full bag", "Photograph the bag.");
		photo.check = ProofCheck::Media {
			prompt: "A tied bag of litter beside the canal".into(),
			local_check: Some(QuickCheck {
				task: QuickTask::Object,
				label: "backpack".into(),
				min_score: 0.55,
				min_frames: 1,
			}),
		};
		let mut video = ProofRule::new(ProofKind::Video, "Warm up", "Do ten squats first.");
		video.check = ProofCheck::Repetitions {
			movement: CameraMovement::Squats,
			repetitions: 10,
		};
		video.recording = Some(RecordingRule {
			min_seconds: 5,
			max_seconds: 60,
			spoken_word: true,
		});
		let phone = ProofRule::new(ProofKind::Movement, "Wave the phone", "Shake it.");
		DraftInput {
			title: "Fill a bag of litter".into(),
			summary: "Collect litter along the canal path.".into(),
			place_name: "Lock 7".into(),
			radius_meters: 120,
			reward_amount: "2.5".into(),
			schedule: Some(DraftSchedule {
				recurrence: DraftRecurrence::Daily,
				time_zone: "Europe/London".into(),
				opens_at: Some("2030-06-01T09:00:00Z".into()),
				closes_at: Some("2030-06-30T18:00:00+01:00".into()),
				max_verified_completions: Some(40),
				max_payouts: 20,
				max_wins_per_account: 3,
				expires_at: Some("2030-07-01T23:59:00Z".into()),
				refund_delay_days: 7,
				..DraftSchedule::default()
			}),
			proofs: vec![
				ProofKind::Presence,
				ProofKind::Photo,
				ProofKind::Video,
				ProofKind::Movement,
			],
			proof_rules: vec![place, photo, video, phone],
			motion: Some(PhoneMotion::Shake { repetitions: 4 }),
			latitude: Some(51.536_25),
			longitude: Some(-0.062_5),
			..DraftInput::blank()
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::partner_test::tester;

	#[test]
	fn every_term_of_a_rewarded_action_is_on_the_page() {
		let change = AgentChange::Create {
			draft: fixture::draft(),
			publish: true,
		};
		let ui = tester(move || details(&change));
		let tree = ui.tree();
		for term in [
			"Publish a new action",
			"Fill a bag of litter",
			"It goes live once you’ve funded the reward from your wallet.",
			"Collect litter along the canal path.",
			"Lock 7",
			"120 m",
			"Pin: 51.536250, -0.062500",
			"Be at Lock 7",
			"Share where you are.",
			"The full bag",
			"How it’s checked: A tied bag of litter beside the canal",
			"The phone looks for: Backpack",
			"Squats: 10",
			"5 to 60 seconds long",
			"People say a word Verily gives them",
			"Shake the phone side to side 4 times",
			"Each person can do it every day (Europe/London time)",
			"Opens 2030-06-01 09:00 UTC",
			"Closes 2030-06-30 17:00 UTC",
			"Closes after 40 completions",
			"2.5 USDC each, for up to 20 payouts",
			"You lock 50 USDC in escrow",
			"Each person can be paid up to 3 times",
			"Payouts end 2030-07-01 23:59 UTC",
			"Unused funds come back 7 days after it ends",
		] {
			assert!(tree.contains(term), "{term} is missing from {tree}");
		}
	}

	#[test]
	fn each_change_says_what_it_does_and_what_follows() {
		let mut free = fixture::draft();
		free.reward_amount = String::new();
		let id = || "act".to_owned();
		for (change, what, effect) in [
			(
				AgentChange::Create {
					draft: free.clone(),
					publish: false,
				},
				"Save a new draft",
				"Only you can see a draft.",
			),
			(
				AgentChange::Edit {
					action_id: id(),
					revision: 2,
					draft: free.clone(),
					publish: true,
				},
				"Change your draft and publish it",
				"It goes live for everyone right away.",
			),
			(
				AgentChange::Publish {
					action_id: id(),
					revision: 2,
					draft: free.clone(),
				},
				"Publish your draft",
				"It goes live for everyone right away.",
			),
			(
				AgentChange::Pause {
					action_id: id(),
					title: "Fill a bag of litter".into(),
				},
				"Pause your action",
				"Nobody can start it until you resume it.",
			),
			(
				AgentChange::Resume {
					action_id: id(),
					title: "Fill a bag of litter".into(),
				},
				"Resume your action",
				"People can start it again right away.",
			),
		] {
			let rewardless = change.draft().is_some();
			let ui = tester(move || details(&change));
			let tree = ui.tree();
			assert!(tree.contains(what) && tree.contains(effect), "{what}");
			assert!(tree.contains("Fill a bag of litter"));
			assert_eq!(tree.contains("No reward"), rewardless);
			assert!(!tree.contains("in escrow"));
		}
	}

	#[test]
	fn the_total_is_exact_or_missing() {
		for (amount, payouts, expected) in [
			("2.5", 20, Some("50")),
			("0.000001", 3, Some("0.000003")),
			("0.1", 3, Some("0.3")),
			("1000000", 2048, Some("2048000000")),
			("1.10", 1, Some("1.1")),
			("1.1234567", 1, None),
			("-1", 1, None),
			("1e3", 1, None),
			(".5", 1, None),
			("1", -1, None),
		] {
			assert_eq!(total(amount, payouts).as_deref(), expected, "{amount}");
		}
	}
}
