//! What an action's page tells people about their own attempt.

mod support;

use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use support::*;
use verily_api::ActionDetail;
use verily_api::AttemptOutcome;
use verily_api::AttemptStatus;
use verily_api::DraftInput;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_api::PlaceCheck;
use verily_api::ProofKind;
use verily_api::ProofReason;
use verily_api::ReportCategory;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::GetAction;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::PublishAction;
use verily_app::ops::ReportContent;
use verily_app::ops::SaveAction;
use verily_app::ops::SubmitLiveProof;
use verily_app::ops::SubmitLocationProof;
use verily_rewards::schema::ActionRow;

const LONDON: (f64, f64) = (51.5074, -0.1278);
/// 220 m north of the middle of London's 150 m area.
const OUTSIDE: (f64, f64) = (51.5094, -0.1278);

/// A live action at London that asks for `proofs`.
async fn live(world: &World, proofs: Vec<ProofKind>, recurrence: DraftRecurrence) -> String {
	let creator = world.person("creator@example.com").await;
	let draft = DraftInput {
		title: "Check in".into(),
		summary: "Confirm that you are at this place.".into(),
		place_name: "The square".into(),
		radius_meters: 150,
		proofs,
		schedule: Some(DraftSchedule {
			recurrence,
			..DraftSchedule::default()
		}),
		latitude: Some(LONDON.0),
		longitude: Some(LONDON.1),
		..DraftInput::blank()
	};
	let saved = world.call(&creator.identity, SaveAction { draft }).await;
	let saved = saved.unwrap();
	let action_id = saved.id;
	let publish = PublishAction {
		action_id: action_id.clone(),
		revision: saved.revision,
		with_reward: false,
	};
	world.call(&creator.identity, publish).await.unwrap();
	action_id
}

async fn page(world: &World, who: &Person, action_id: &str) -> ActionDetail {
	let read = GetAction {
		action_id: action_id.to_owned(),
	};
	world.call(&who.identity, read).await.unwrap()
}

fn sent(page: &ActionDetail) -> Vec<bool> {
	page.proofs.iter().map(|proof| proof.sent).collect()
}

async fn begin(world: &World, who: &Person, action_id: &str) -> String {
	let begin = BeginAttempt {
		action_id: action_id.to_owned(),
	};
	world.call(&who.identity, begin).await.unwrap().attempt_id
}

async fn open_window(world: &World, who: &Person, attempt_id: &str, requirement_id: &str) {
	let window = BeginCapture {
		attempt_id: attempt_id.to_owned(),
		requirement_id: requirement_id.to_owned(),
	};
	world.call(&who.identity, window).await.unwrap();
}

async fn check_in(
	world: &World,
	who: &Person,
	attempt_id: &str,
	requirement_id: &str,
	(latitude, longitude): (f64, f64),
) -> PlaceCheck {
	open_window(world, who, attempt_id, requirement_id).await;
	let fix = SubmitLocationProof {
		attempt_id: attempt_id.to_owned(),
		requirement_id: requirement_id.to_owned(),
		latitude,
		longitude,
		accuracy_meters: 12.0,
		captured_at_ms: Utc::now().timestamp_millis(),
		is_mock: false,
	};
	world.call(&who.identity, fix).await.unwrap()
}

async fn complete(world: &World, who: &Person, attempt_id: &str) -> AttemptOutcome {
	let complete = CompleteAttempt {
		attempt_id: attempt_id.to_owned(),
	};
	world.call(&who.identity, complete).await.unwrap()
}

#[tokio::test]
async fn the_page_shows_a_persons_own_attempt_and_what_is_already_sent() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let proofs = vec![ProofKind::Presence, ProofKind::Photo];
	let action = live(&world, proofs, DraftRecurrence::Once).await;

	let before = page(&world, &ada, &action).await;
	assert_eq!(before.mine, None);
	assert_eq!(sent(&before), [false, false]);
	assert_eq!((before.win_limit, before.again_at), (None, None));

	let attempt = begin(&world, &ada, &action).await;
	let place = &before.proofs[0].id;
	let photo = &before.proofs[1].id;
	assert!(matches!(
		check_in(&world, &ada, &attempt, place, LONDON).await,
		PlaceCheck::Stored(_)
	));
	let halfway = page(&world, &ada, &action).await;
	assert_eq!(sent(&halfway), [true, false]);
	let mine = halfway.mine.unwrap();
	assert_eq!(mine.id, attempt);
	assert_eq!(mine.status, AttemptStatus::CollectingEvidence);
	assert_eq!(mine.action_id.as_deref(), Some(action.as_str()));
	assert!(mine.can_continue);

	open_window(&world, &ada, &attempt, photo).await;
	let proof = SubmitLiveProof {
		attempt_id: attempt.clone(),
		requirement_id: photo.clone(),
		digest_hex: digest(7),
	};
	world.call(&ada.identity, proof).await.unwrap();
	let outcome = complete(&world, &ada, &attempt).await;
	// Why a person has to look at it would say what the server looks out for.
	assert_eq!(outcome.status, AttemptStatus::PendingReview);
	assert_eq!(outcome.reason, None);
	let after = page(&world, &ada, &action).await;
	assert_eq!(sent(&after), [true, true]);
	let mine = after.mine.unwrap();
	assert_eq!(mine.status, AttemptStatus::PendingReview);
	assert_eq!((mine.reason, mine.can_continue), (None, false));
	assert_eq!(after.again_at, None, "it can be done once");

	// None of it is anybody else's business, not even its creator's.
	let creator = world.person("creator@example.com").await;
	for other in [&bea, &creator] {
		let page = page(&world, other, &action).await;
		assert_eq!(page.mine, None);
		assert_eq!(sent(&page), [false, false]);
	}
}

#[tokio::test]
async fn a_refused_attempt_says_why_on_every_screen() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let action = live(&world, vec![ProofKind::Presence], DraftRecurrence::Once).await;
	let place = page(&world, &ada, &action).await.proofs[0].id.clone();
	let attempt = begin(&world, &ada, &action).await;
	for _ in 0..4 {
		assert!(matches!(
			check_in(&world, &ada, &attempt, &place, OUTSIDE).await,
			PlaceCheck::Again(_)
		));
	}
	assert!(matches!(
		check_in(&world, &ada, &attempt, &place, OUTSIDE).await,
		PlaceCheck::Stored(_)
	));
	let outcome = complete(&world, &ada, &attempt).await;
	assert_eq!(outcome.status, AttemptStatus::Rejected);
	assert_eq!(outcome.reason, Some(ProofReason::OutsideArea));
	let mine = page(&world, &ada, &action).await.mine.unwrap();
	assert_eq!(mine.reason, Some(ProofReason::OutsideArea));
	let listed = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(listed, [mine]);
}

/// A time zone whose day began about twelve hours ago, so it ends during no
/// test.
fn midday_zone() -> String {
	match i64::from(chrono::Timelike::hour(&Utc::now())) - 12 {
		0 => "UTC".into(),
		ahead if ahead > 0 => format!("Etc/GMT+{ahead}"),
		behind => format!("Etc/GMT-{}", -behind),
	}
}

#[tokio::test]
async fn a_daily_action_says_when_it_can_be_done_again() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let action = live(&world, vec![ProofKind::Presence], DraftRecurrence::Daily).await;
	let sys = world.db.system("set an action's time zone in a test");
	let mut row = ActionRow::query().one(&sys).await.unwrap();
	row.time_zone = midday_zone();
	row.save(&sys).await.unwrap();

	let place = page(&world, &ada, &action).await.proofs[0].id.clone();
	let attempt = begin(&world, &ada, &action).await;
	assert_eq!(page(&world, &ada, &action).await.again_at, None);
	check_in(&world, &ada, &attempt, &place, LONDON).await;
	let outcome = complete(&world, &ada, &attempt).await;
	assert_eq!(outcome.status, AttemptStatus::Verified);
	assert_eq!((outcome.reason, outcome.no_reward), (None, None));

	let done = page(&world, &ada, &action).await;
	let again: DateTime<Utc> = done.again_at.unwrap().parse().unwrap();
	let wait = again - Utc::now();
	assert!(
		wait > Duration::hours(10) && wait < Duration::hours(13),
		"{wait}"
	);

	// Yesterday's attempt isn't today's.
	let mut yesterday = verily_backend::schema::Attempt::query()
		.one(&sys)
		.await
		.unwrap();
	yesterday.period_key = "2026-12-01".into();
	yesterday.save(&sys).await.unwrap();
	let fresh = page(&world, &ada, &action).await;
	assert_eq!((fresh.mine, fresh.again_at), (None, None));

	// There is no next time once the action is over by then.
	yesterday.period_key = Utc::now()
		.with_timezone(&row.time_zone.parse::<chrono_tz::Tz>().unwrap())
		.format("%Y-%m-%d")
		.to_string();
	yesterday.save(&sys).await.unwrap();
	assert!(page(&world, &ada, &action).await.again_at.is_some());
	row.closes_at = Some(again);
	row.save(&sys).await.unwrap();
	let last = page(&world, &ada, &action).await;
	assert_eq!(last.again_at, None);
	assert!(last.mine.is_some());
}

#[tokio::test]
async fn a_daily_action_has_no_next_time_while_it_is_full_or_paused() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let moe = world.person("moe@example.com").await;
	let action = live(&world, vec![ProofKind::Presence], DraftRecurrence::Daily).await;
	let sys = world.db.system("limit an action in a test");
	let mut row = ActionRow::query().one(&sys).await.unwrap();
	row.max_verified_completions = Some(2);
	row.time_zone = midday_zone();
	row.save(&sys).await.unwrap();

	let place = page(&world, &ada, &action).await.proofs[0].id.clone();
	for (who, again) in [(&ada, true), (&moe, false)] {
		let attempt = begin(&world, who, &action).await;
		check_in(&world, who, &attempt, &place, LONDON).await;
		let outcome = complete(&world, who, &attempt).await;
		assert_eq!(outcome.status, AttemptStatus::Verified);
		let done = page(&world, &ada, &action).await;
		assert!(done.mine.is_some());
		assert_eq!(done.again_at.is_some(), again);
	}

	let mut row = ActionRow::query().one(&sys).await.unwrap();
	row.max_verified_completions = None;
	for (status, again) in [("active", true), ("paused", false)] {
		row.status = status.into();
		row.save(&sys).await.unwrap();
		let done = page(&world, &ada, &action).await;
		assert_eq!(done.again_at.is_some(), again, "{status}");
	}
}

/// Whether Me offers to carry on, which has to match what Start does.
async fn carries_on(world: &World, who: &Person, action_id: &str, attempt_id: &str) -> bool {
	let listed = world.call(&who.identity, ListMyAttempts {}).await.unwrap();
	let row = listed.into_iter().find(|row| row.id == attempt_id).unwrap();
	assert_eq!(row.status, AttemptStatus::CollectingEvidence);
	let start = BeginAttempt {
		action_id: action_id.to_owned(),
	};
	let answer = world.call(&who.identity, start).await;
	let same = answer.is_ok_and(|opened| opened.attempt_id == attempt_id);
	assert_eq!(row.can_continue, same);
	same
}

#[tokio::test]
async fn an_attempt_carries_on_only_while_start_leads_back_to_it() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let action = live(&world, vec![ProofKind::Presence], DraftRecurrence::Daily).await;
	let attempt = begin(&world, &ada, &action).await;
	assert!(carries_on(&world, &ada, &action, &attempt).await);

	let sys = world.db.system("change an action in a test");
	let mut row = ActionRow::query().one(&sys).await.unwrap();
	let live_status = row.status.clone();
	row.status = "paused".into();
	row.save(&sys).await.unwrap();
	assert!(!carries_on(&world, &ada, &action, &attempt).await);
	row.status = live_status;
	row.save(&sys).await.unwrap();
	assert!(carries_on(&world, &ada, &action, &attempt).await);

	row.closes_at = Some(Utc::now() - Duration::minutes(1));
	row.save(&sys).await.unwrap();
	assert!(!carries_on(&world, &ada, &action, &attempt).await);
	row.closes_at = None;
	row.save(&sys).await.unwrap();

	// Yesterday's attempt stays unfinished, and Start begins today's.
	let mut yesterday = verily_backend::schema::Attempt::query()
		.one(&sys)
		.await
		.unwrap();
	yesterday.period_key = "2026-12-01".into();
	yesterday.save(&sys).await.unwrap();
	assert!(!carries_on(&world, &ada, &action, &attempt).await);
}

#[tokio::test]
async fn an_attempt_waits_while_its_action_is_held() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	let action = live(&world, vec![ProofKind::Presence], DraftRecurrence::Once).await;
	let attempt = begin(&world, &ada, &action).await;
	let report = ReportContent {
		target_kind: "action".into(),
		target_id: action.clone(),
		category: ReportCategory::Violence,
		details: "It sends people onto the railway.".into(),
	};
	assert!(world.call(&bea.identity, report).await.unwrap().held);
	assert!(!carries_on(&world, &ada, &action, &attempt).await);
}
