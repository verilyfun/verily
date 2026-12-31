//! A change an agent prepared, in full. The person confirms what they read
//! here, so every term of the change has to be on it.

use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::View;
use leptoskit::query::now_ms;
use verily_ink::sketches;
use verily_shared::Timestamp;

use crate::chrome;
use crate::editor::movement_name;
use crate::editor::quick_name;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AgentChange;
use crate::model::ConfirmationMode;
use crate::model::DraftFunding;
use crate::model::DraftInput;
use crate::model::DraftRecurrence;
use crate::model::DraftSchedule;
use crate::model::PhoneMotion;
use crate::model::ProofCheck;
use crate::model::ProofKind;
use crate::model::ProofRule;
use crate::theme;
use crate::theme::Role;
use crate::zone;

/// Everything `change` does, ending with what confirming it leads to.
pub(crate) fn details(change: &AgentChange) -> Element {
	let l10n = use_l10n();
	let title = change.title();
	let seed = chrome::seed_for(title);
	let heading = View()
		.class("gap-1")
		.child(chrome::Label(what(change, &l10n)))
		.child(chrome::Title(title))
		.children(replaces(change).map(|draft| chrome::Body(l10n.approve_replaces(draft))))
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
		.child(proofs(draft, change.app_name(), seed + 2))
		.children(
			draft
				.schedule
				.as_ref()
				.map(|schedule| timing(schedule, seed + 3)),
		)
		.child(reward(draft, seed + 4))
}

/// Whether [`details`] puts every term of `change` on the page. Nobody can
/// confirm one that it leaves out.
pub(crate) fn says_everything(change: &AgentChange) -> bool {
	change.is_complete()
		&& change.draft().is_none_or(|draft| {
			let amount = draft.reward_amount.trim();
			amount.is_empty()
				|| draft
					.schedule
					.as_ref()
					.is_some_and(|schedule| total(amount, schedule.max_payouts).is_some())
		})
}

/// What the draft an edit replaces is called now. Its new title says nothing
/// about which draft that is.
fn replaces(change: &AgentChange) -> Option<&str> {
	match change {
		AgentChange::Edit { current_title, .. } => current_title.as_deref(),
		_ => None,
	}
}

fn what(change: &AgentChange, l10n: &L10n) -> &'static str {
	match change {
		AgentChange::Create { .. } if goes_live(change) => l10n.approve_create(),
		AgentChange::Create { .. } => l10n.approve_create_draft(),
		AgentChange::Edit { .. } if goes_live(change) => l10n.approve_edit(),
		AgentChange::Edit { .. } => l10n.approve_edit_draft(),
		AgentChange::Publish { .. } => l10n.approve_publish(),
		AgentChange::Pause { .. } => l10n.approve_pause(),
		AgentChange::Resume { .. } => l10n.approve_resume(),
	}
}

fn effect(change: &AgentChange, l10n: &L10n) -> String {
	match change {
		AgentChange::Pause { .. } => l10n.approve_pause_effect(),
		AgentChange::Resume { .. } => l10n.approve_resume_effect(),
		_ if goes_live(change) => match opens_later(change) {
			Some(date) => return l10n.approve_opens_effect(&date),
			None => l10n.approve_live_effect(),
		},
		AgentChange::Create { publish: false, .. } | AgentChange::Edit { publish: false, .. } => {
			l10n.approve_draft_effect()
		}
		_ => l10n.approve_fund_effect(),
	}
	.to_owned()
}

/// When people can start the action, if that is still to come.
pub(crate) fn opens_later(change: &AgentChange) -> Option<String> {
	let opens = change.draft()?.schedule.as_ref()?.opens_at.as_deref()?;
	let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
	opens
		.parse::<Timestamp>()
		.is_ok_and(|at| at.timestamp_millis() > now)
		.then(|| date(opens))
}

/// Whether confirming it puts the action in front of everyone. A reward has to
/// be funded first, and only a saved draft can be. Publishing is a step of its
/// own after that.
fn goes_live(change: &AgentChange) -> bool {
	let unpaid = |draft: &DraftInput| draft.reward_amount.trim().is_empty();
	match change {
		AgentChange::Create { draft, publish, .. } | AgentChange::Edit { draft, publish, .. } => {
			*publish && unpaid(draft)
		}
		AgentChange::Publish { draft, .. } => {
			unpaid(draft)
				|| draft
					.schedule
					.as_ref()
					.is_some_and(|schedule| schedule.funding == DraftFunding::Locked)
		}
		AgentChange::Pause { .. } | AgentChange::Resume { .. } => false,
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
					.child(View().class("flex-1 min-w-0").child(chrome::Title(
						match draft.place_name.trim() {
							"" => l10n.approve_no_place().to_owned(),
							name => name.to_owned(),
						},
					))),
			)
			// A draft keeps its distance for when it gets a pin.
			.with(
				(pin.is_some() && draft.radius_meters > 0)
					.then(|| chrome::Body(l10n.action_place_radius(draft.radius_meters))),
			)
			.with(pin.map(chrome::Body)),
	)
}

fn proofs(draft: &DraftInput, app_name: Option<&str>, seed: i64) -> Element {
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
			.map(|rule| proof(rule, draft.motion, app_name, seed))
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

fn proof(
	rule: &ProofRule,
	motion: Option<PhoneMotion>,
	app_name: Option<&str>,
	seed: i64,
) -> Element {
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
			if let Some(check) = local_check {
				lines.push(l10n.approve_looks_for(&quick_name(check.task, &check.label)));
				lines.push(l10n.approve_score(&percent(check.min_score)));
				if rule.kind != ProofKind::Photo {
					lines.push(l10n.editor_quick_check_frames(check.min_frames));
				}
			}
		}
		ProofCheck::Repetitions {
			movement,
			repetitions,
		} => lines.push(l10n.approve_reps(movement_name(*movement), i64::from(*repetitions))),
		ProofCheck::Partner { mode, .. } => {
			// A change that doesn't name its App is not complete, so a phone
			// never offers to confirm it.
			lines.extend(app_name.map(|name| l10n.approve_app(name)));
			lines.push(
				match mode {
					ConfirmationMode::Push => l10n.editor_app_mode_push(),
					ConfirmationMode::Pull => l10n.editor_app_mode_pull(),
				}
				.to_owned(),
			);
		}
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

/// A share of one as a percentage, with the decimals it has. The person signs
/// the limit itself, so it isn't rounded. Ten decimals only hide what the
/// multiplication adds.
fn percent(share: f64) -> String {
	format!("{:.10}", share * 100.0)
		.trim_end_matches('0')
		.trim_end_matches('.')
		.to_owned()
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
	// An agent can have named the same moment in another time zone.
	let zone = (opens.is_some() || closes.is_some() || schedule.expires_at.is_some())
		.then(zone::current)
		.flatten();
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(l10n.editor_timing_heading()))
			.with(zone.map(|zone| chrome::Muted(l10n.editor_times_here(zone.name()))))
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
				.with(total(amount, schedule.max_payouts).map(|total| {
					let total = usdc(&total);
					chrome::Body(if schedule.funding == DraftFunding::Locked {
						l10n.approve_locked_already(&total)
					} else {
						l10n.editor_reward_budget(&total)
					})
				}))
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
					l10n.approve_refund(schedule.refund_delay_days),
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

/// One instant in the person's own time, or in UTC while that isn't known. The
/// editor has no seconds, but an agent can send some, and then they are part of
/// the terms. Text that is not a date is shown as it is instead of hiding a
/// term.
///
/// Clocks that go back show an hour twice. The second time is in UTC, so that no
/// two moments ever read the same.
fn date(text: &str) -> String {
	text.parse::<Timestamp>().map_or_else(
		|_| text.to_owned(),
		|date| {
			let whole_minute = date.timestamp() % 60 == 0 && date.timestamp_subsec_nanos() == 0;
			let here = zone::current().and_then(|zone| {
				let local = zone.local(date);
				(zone.instant(local) == Some(date)).then_some(local)
			});
			let format = match (whole_minute, here.is_some()) {
				(true, true) => "%Y-%m-%d %H:%M",
				(true, false) => "%Y-%m-%d %H:%M UTC",
				(false, true) => "%Y-%m-%d %H:%M:%S%.f",
				(false, false) => "%Y-%m-%d %H:%M:%S%.f UTC",
			};
			here.unwrap_or_else(|| date.naive_utc())
				.format(format)
				.to_string()
		},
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
			app_name: None,
		};
		assert!(change.is_complete());
		let ui = tester(move || details(&change));
		let tree = ui.tree();
		for term in [
			"Save a new draft",
			"Fill a bag of litter",
			"Only you can see it until you fund the reward from your wallet and then publish it.",
			"Collect litter along the canal path.",
			"Lock 7",
			"120 m",
			"Pin: 51.536250, -0.062500",
			"Be at Lock 7",
			"Share where you are.",
			"The full bag",
			"How it’s checked: A tied bag of litter beside the canal",
			"The phone looks for: Backpack",
			"How sure: 55%",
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
			"Unused funds stay in escrow until 7 days after it ends",
		] {
			assert!(tree.contains(term), "{term} is missing from {tree}");
		}
	}

	#[test]
	fn a_place_without_a_pin_shows_its_name_and_no_distance() {
		for (longitude, near) in [(Some(-0.062_5), true), (None, false)] {
			let change = AgentChange::Create {
				draft: DraftInput {
					longitude,
					..fixture::draft()
				},
				publish: true,
				app_name: None,
			};
			let tree = tester(move || details(&change)).tree();
			assert!(tree.contains("\"Lock 7\""), "{tree}");
			for words in ["Be within 120 m of the pin", "Pin: "] {
				assert_eq!(tree.contains(words), near, "{words} in {tree}");
			}
			assert_eq!(tree.contains("Be within"), near, "{tree}");
		}
	}

	#[test]
	fn each_change_says_what_it_does_and_what_follows() {
		let mut free = fixture::draft();
		free.reward_amount = String::new();
		let mut later = free.clone();
		let opens = |draft: &mut DraftInput, at: Option<&str>| {
			draft.schedule.as_mut().unwrap().opens_at = at.map(str::to_owned);
		};
		opens(&mut free, None);
		opens(&mut later, Some("2999-06-01T09:00:00Z"));
		let id = || "act".to_owned();
		for (change, what, effect) in [
			(
				AgentChange::Create {
					draft: free.clone(),
					publish: false,
					app_name: None,
				},
				"Save a new draft",
				"Only you can see a draft.",
			),
			(
				AgentChange::Edit {
					action_id: id(),
					revision: 2,
					current_title: Some("First words".into()),
					draft: free.clone(),
					publish: true,
					app_name: None,
				},
				"Change your draft and publish it",
				"It goes live for everyone right away.",
			),
			(
				AgentChange::Publish {
					action_id: id(),
					revision: 2,
					draft: free.clone(),
					app_name: None,
				},
				"Publish your draft",
				"It goes live for everyone right away.",
			),
			(
				AgentChange::Create {
					draft: later.clone(),
					publish: true,
					app_name: None,
				},
				"Publish a new action",
				"people can start it from 2999-06-01 09:00 UTC.",
			),
			(
				AgentChange::Create {
					draft: later,
					publish: false,
					app_name: None,
				},
				"Save a new draft",
				"Only you can see a draft.",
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
				"People can start it again whenever it’s open.",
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
	fn an_edit_names_the_draft_it_replaces() {
		let mut edit = AgentChange::Edit {
			action_id: "act".into(),
			revision: 2,
			current_title: None,
			draft: fixture::draft(),
			publish: false,
			app_name: None,
		};
		assert!(!edit.is_complete(), "a phone could not name the draft");
		edit.set_action("act".into(), "First words".into());
		assert!(edit.is_complete());
		let ui = tester(move || details(&edit));
		let tree = ui.tree();
		assert!(tree.contains("Replaces your draft “First words”"));
		assert!(tree.contains("Fill a bag of litter"));
	}

	#[test]
	fn an_action_without_a_place_name_says_so() {
		let mut draft = fixture::draft();
		draft.place_name = String::new();
		let publish = AgentChange::Publish {
			action_id: "act".into(),
			revision: 2,
			draft,
			app_name: None,
		};
		let ui = tester(move || details(&publish));
		assert!(ui.tree().contains("No place named"));
	}

	#[test]
	fn a_change_with_a_term_missing_does_not_say_everything() {
		let create = |spoil: fn(&mut DraftInput)| {
			let mut draft = fixture::draft();
			spoil(&mut draft);
			AgentChange::Create {
				draft,
				publish: true,
				app_name: None,
			}
		};
		assert!(says_everything(&create(|_| {})));
		assert!(says_everything(&create(|draft| draft
			.reward_amount
			.clear())));
		for spoil in [
			(|draft| draft.schedule = None) as fn(&mut DraftInput),
			|draft| draft.reward_amount = "about 2".into(),
			|draft| draft.reward_amount = "0.0000001".into(),
			|draft| draft.revision = Some(2),
			|draft| draft.schedule.as_mut().unwrap().funding = DraftFunding::Locked,
		] {
			assert!(!says_everything(&create(spoil)));
		}
	}

	#[test]
	fn a_score_limit_is_shown_as_it_is() {
		for (share, shown) in [
			(0.3, "30"),
			(0.55, "55"),
			(0.554, "55.4"),
			(0.5555, "55.55"),
			(0.99, "99"),
			(1.0, "100"),
		] {
			assert_eq!(percent(share), shown);
		}
	}

	#[test]
	fn a_reward_goes_live_only_when_a_funded_draft_is_published() {
		let publish = |funding| {
			let mut draft = fixture::draft();
			if let Some(schedule) = &mut draft.schedule {
				schedule.funding = funding;
				schedule.opens_at = Some("2020-06-01T09:00:00Z".into());
			}
			AgentChange::Publish {
				action_id: "act".into(),
				revision: 2,
				draft,
				app_name: None,
			}
		};
		let edit = AgentChange::Edit {
			action_id: "act".into(),
			revision: 2,
			current_title: Some("First words".into()),
			draft: fixture::draft(),
			publish: true,
			app_name: None,
		};
		for (change, live) in [
			(publish(DraftFunding::Locked), true),
			(publish(DraftFunding::AwaitingFunding), false),
			(edit, false),
		] {
			let ui = tester(move || details(&change));
			let tree = ui.tree();
			assert_eq!(tree.contains("It goes live for everyone right away."), live);
			assert_eq!(tree.contains("and then publish it."), !live);
			// Confirming takes no money twice.
			assert_eq!(tree.contains("50 USDC is already locked in escrow"), live);
			assert_eq!(tree.contains("You lock 50 USDC in escrow"), !live);
		}
	}

	#[test]
	fn an_app_is_named_with_the_way_it_confirms() {
		let mut draft = fixture::draft();
		let mut rule = ProofRule::new(ProofKind::App, "A finished walk", "Finish a walk.");
		rule.check = ProofCheck::Partner {
			app_id: "6f9619ff-8b86-4d01-b42d-00cf4fc964ff".into(),
			mode: ConfirmationMode::Pull,
		};
		draft.proofs = vec![ProofKind::App];
		draft.proof_rules = vec![rule];
		draft.motion = None;
		let mut change = AgentChange::Create {
			draft,
			publish: false,
			app_name: None,
		};
		assert!(!change.is_complete(), "a phone could not name the App");
		change.set_app_name(Some("StepClub".into()));
		assert!(change.is_complete());
		let ui = tester(move || details(&change));
		let tree = ui.tree();
		assert!(tree.contains("Confirmed by your App “StepClub”"));
		assert!(tree.contains("Verily asks it"));
		assert!(!tree.contains("6f9619ff"));
	}

	#[test]
	fn a_time_is_shown_to_the_second_when_it_has_one() {
		for (text, shown) in [
			("2027-01-31T23:59:00Z", "2027-01-31 23:59 UTC"),
			("2027-01-31T23:59:59Z", "2027-01-31 23:59:59 UTC"),
			("2027-01-31T23:59:00.5Z", "2027-01-31 23:59:00.500 UTC"),
			("2027-01-31T23:59:00+02:00", "2027-01-31 21:59 UTC"),
			("soon", "soon"),
		] {
			assert_eq!(date(text), shown);
		}
	}

	#[test]
	fn a_time_is_in_the_persons_own_zone_with_the_same_precision() {
		crate::test_runtime::install();
		let _here = crate::zone::somewhere::set_zone("Asia/Kolkata");
		for (text, shown) in [
			("2027-01-31T23:59:00Z", "2027-02-01 05:29"),
			("2027-01-31T23:59:59Z", "2027-02-01 05:29:59"),
			("2027-01-31T23:59:00.5Z", "2027-02-01 05:29:00.500"),
			("soon", "soon"),
		] {
			assert_eq!(date(text), shown);
		}
	}

	#[test]
	fn two_moments_never_read_the_same_when_the_clocks_go_back() {
		crate::test_runtime::install();
		let _here = crate::zone::somewhere::set_zone("Europe/London");
		for (text, shown) in [
			("2027-10-30T23:59:59Z", "2027-10-31 00:59:59"),
			("2027-10-31T00:30:00Z", "2027-10-31 01:30"),
			("2027-10-31T01:30:00Z", "2027-10-31 01:30 UTC"),
			("2027-10-31T01:59:59Z", "2027-10-31 01:59:59 UTC"),
			("2027-10-31T02:00:00Z", "2027-10-31 02:00"),
			// None is shown twice when they go forward.
			("2027-03-28T00:59:59Z", "2027-03-28 00:59:59"),
			("2027-03-28T01:00:00Z", "2027-03-28 02:00"),
		] {
			assert_eq!(date(text), shown);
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
