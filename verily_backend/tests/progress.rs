//! What an action's page tells people about their own attempt.

mod support;

use chrono::DateTime;
use chrono::Duration;
use chrono::Utc;
use leptoskit_rpc as rpc;
use support::*;
use verily_api::ActionDetail;
use verily_api::AppealStatus;
use verily_api::AttemptOutcome;
use verily_api::AttemptRow;
use verily_api::AttemptStatus;
use verily_api::DraftInput;
use verily_api::DraftRecurrence;
use verily_api::DraftSchedule;
use verily_api::PlaceCheck;
use verily_api::ProofKind;
use verily_api::ProofReason;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::GetAction;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::PublishAction;
use verily_app::ops::SaveAction;
use verily_app::ops::SubmitLiveProof;
use verily_app::ops::SubmitLocationProof;
use verily_backend::schema::EvidenceDecision;
use verily_backend::schema::NewAppeal;
use verily_backend::schema::NewAttempt;
use verily_backend::schema::NewEvidence;
use verily_backend::schema::NewEvidenceDecision;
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
	let action_id = saved.unwrap().id;
	let publish = PublishAction {
		action_id: action_id.clone(),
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
	assert_eq!(mine.reason, None);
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

/// The proofs of [`attempted`]'s actions, in order. The first is optional.
const PHOTO: usize = 0;
const PLACE: usize = 1;
const VIDEO: usize = 2;

/// A decision's status, its reason and the second it was made in.
type Decided = (&'static str, &'static str, i64);

const INSIDE: Decided = ("accepted", "inside_geofence", 1);
const OUTSIDE_AREA: Decided = ("rejected", "outside_geofence", 1);
const LENGTH: Decided = ("rejected", "media_duration_out_of_range", 1);
const NO_WORD: Decided = ("rejected", "spoken_challenge_not_heard", 1);
const TRAVEL: Decided = ("manual_review", "location_travel_needs_review", 1);
const PAYOUT: Decided = ("manual_review", "high_value_payout_review", 1);

const fn at(second: i64, (status, reason, _): Decided) -> Decided {
	(status, reason, second)
}

/// An attempt at an action of its own, and what its row says.
struct Case {
	title: &'static str,
	status: &'static str,
	/// Of two decisions on a proof, the second has the higher id.
	proofs: &'static [(usize, &'static [Decided])],
	appeal: Option<&'static str>,
	says: (AppealStatus, Option<ProofReason>),
}

const CASES: [Case; 11] = [
	Case {
		title: "only the second proof was refused",
		status: "rejected",
		proofs: &[(PLACE, &[INSIDE]), (VIDEO, &[LENGTH])],
		appeal: None,
		says: (AppealStatus::Available, Some(ProofReason::RecordingLength)),
	},
	Case {
		title: "both were refused, the second one last",
		status: "rejected",
		proofs: &[(VIDEO, &[at(9, LENGTH)]), (PLACE, &[OUTSIDE_AREA])],
		appeal: Some("open"),
		says: (AppealStatus::Pending, Some(ProofReason::OutsideArea)),
	},
	Case {
		title: "two decisions at the same moment, and no check-in",
		status: "rejected",
		proofs: &[(VIDEO, &[NO_WORD, LENGTH])],
		appeal: Some("upheld"),
		says: (AppealStatus::Rejected, Some(ProofReason::RecordingLength)),
	},
	Case {
		title: "the newest decision has the lower id",
		status: "rejected",
		proofs: &[(VIDEO, &[at(9, NO_WORD), INSIDE])],
		appeal: Some("overturned"),
		says: (AppealStatus::Accepted, Some(ProofReason::WordNotHeard)),
	},
	Case {
		title: "an optional proof was refused too",
		status: "rejected",
		proofs: &[(PHOTO, &[at(9, LENGTH)]), (VIDEO, &[NO_WORD])],
		appeal: None,
		says: (AppealStatus::Available, Some(ProofReason::WordNotHeard)),
	},
	Case {
		title: "only an optional proof was refused",
		status: "rejected",
		proofs: &[(PHOTO, &[LENGTH]), (PLACE, &[INSIDE])],
		appeal: None,
		says: (AppealStatus::Available, None),
	},
	Case {
		title: "refused without proof",
		status: "rejected",
		proofs: &[],
		appeal: None,
		says: (AppealStatus::Available, None),
	},
	Case {
		title: "a person checks a large reward",
		status: "pending_review",
		proofs: &[(PLACE, &[INSIDE]), (VIDEO, &[PAYOUT])],
		appeal: None,
		says: (AppealStatus::Unavailable, Some(ProofReason::PayoutReview)),
	},
	Case {
		title: "a person checks the journey first",
		status: "pending_review",
		proofs: &[(PLACE, &[TRAVEL]), (VIDEO, &[PAYOUT])],
		appeal: None,
		says: (AppealStatus::Unavailable, None),
	},
	Case {
		title: "accepted in the end",
		status: "verified",
		proofs: &[(PLACE, &[OUTSIDE_AREA, at(9, INSIDE)]), (VIDEO, &[LENGTH])],
		appeal: Some("overturned"),
		says: (AppealStatus::Accepted, None),
	},
	Case {
		title: "still going",
		status: "collecting_evidence",
		proofs: &[(PLACE, &[INSIDE])],
		appeal: None,
		says: (AppealStatus::Unavailable, None),
	},
];

/// Writes the attempt of `case`. The page of its own action shows what it says
/// by itself. Returns the action.
async fn attempted(world: &World, who: &Person, case: &Case) -> ActionRow {
	let sys = world.db.system("write an attempt in a test");
	let kinds = vec![ProofKind::Photo, ProofKind::Presence, ProofKind::Video];
	let action = live(world, kinds, DraftRecurrence::Once).await;
	let mut action = ActionRow::get(&sys, action.parse().unwrap()).await.unwrap();
	let mut rules: serde_json::Value = serde_json::from_str(&action.requirements_json).unwrap();
	rules[PHOTO]["draft"]["isRequired"] = false.into();
	action.requirements_json = rules.to_string();
	action.title = case.title.to_owned();
	action.save(&sys).await.unwrap();

	let attempt = NewAttempt {
		action_id: action.id,
		participant_id: who.account(),
		period_key: "once".into(),
		idempotency_key: case.title.to_owned(),
		status: case.status.to_owned(),
		verification_score: None,
		rejection_code: None,
		reward_outcome: None,
		submitted_at: None,
		verified_at: None,
	}
	.insert(&sys)
	.await
	.unwrap();
	for (rule, decided) in case.proofs {
		let proof = NewEvidence {
			attempt_id: attempt.id,
			requirement_key: rules[rule]["id"].as_str().unwrap().to_owned(),
			kind: rules[rule]["draft"]["kind"].as_str().unwrap().to_owned(),
			storage_path: None,
			storage_version_id: None,
			mime_type: None,
			sha256_digest: None,
			byte_length: None,
			provenance_level: "basic".into(),
			capture_manifest: None,
			capture_signature: None,
			capture_public_key: None,
			capture_key_id: None,
			capture_key_storage: None,
			measurement: None,
			captured_at: attempt.started_at,
		}
		.insert(&sys)
		.await
		.unwrap();
		let mut decisions = Vec::new();
		for (status, reason, _) in *decided {
			let decision = NewEvidenceDecision {
				evidence_id: proof.id,
				status: (*status).to_owned(),
				verifier_type: "test".into(),
				reason_code: (*reason).to_owned(),
				summary: String::new(),
				reviewed_by: None,
			};
			decisions.push(decision.insert(&sys).await.unwrap());
		}
		decisions.sort_by_key(|decision| decision.id.uuid());
		for (decision, (status, reason, second)) in decisions.iter().zip(*decided) {
			let made = attempt.started_at + Duration::seconds(*second);
			EvidenceDecision::update()
				.filter(|row| row.id.eq(decision.id))
				.set(|row| row.status, (*status).to_owned())
				.set(|row| row.reason_code, (*reason).to_owned())
				.set(|row| row.created_at, made)
				.run(&sys)
				.await
				.unwrap();
		}
	}
	if let Some(status) = case.appeal {
		NewAppeal {
			attempt_id: attempt.id,
			participant_id: who.account(),
			reason: "Please look again".into(),
			status: status.to_owned(),
		}
		.insert(&sys)
		.await
		.unwrap();
	}
	action
}

/// The attempts `who` is shown, by title.
async fn listed(world: &World, who: &Person) -> Vec<AttemptRow> {
	let mut rows = world.call(&who.identity, ListMyAttempts {}).await.unwrap();
	rows.sort_by(|a, b| a.action_title.cmp(&b.action_title));
	rows
}

#[tokio::test]
async fn a_list_of_attempts_says_what_each_attempt_says_by_itself() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let bea = world.person("bea@example.com").await;
	attempted(&world, &bea, &CASES[0]).await;
	let mut cases = CASES;
	cases.sort_by_key(|case| case.title);
	let mut actions = Vec::new();
	for case in &cases {
		actions.push(attempted(&world, &ada, case).await);
	}

	let mut rows = listed(&world, &ada).await;
	assert_eq!(rows.len(), cases.len());
	for ((row, case), action) in rows.iter().zip(&cases).zip(&actions) {
		assert_eq!(row.action_title, case.title);
		assert_eq!((row.appeal, row.reason), case.says, "{}", case.title);
		let page = page(&world, &ada, &action.id.to_string()).await;
		assert_eq!(Some(row), page.mine.as_ref());
	}

	// A private action has a title and no page to open.
	let mut private = actions.remove(0);
	private.status = "private".into();
	let sys = world.db.system("make an action private in a test");
	private.save(&sys).await.unwrap();
	rows[0].action_id = None;
	assert_eq!(listed(&world, &ada).await, rows);
}

#[tokio::test]
async fn a_longer_list_of_attempts_takes_no_more_reads() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let reads = async || {
		let db = world.db.with_context(ada.identity.context.clone());
		let cx = rpc::QueryCx::new(db, ada.identity.clone());
		let listed = verily_backend::serve::list_my_attempts(&cx).await.unwrap();
		(listed.len(), cx.reads().len())
	};
	attempted(&world, &ada, &CASES[0]).await;
	let (listed, short) = reads().await;
	assert_eq!(listed, 1);
	for case in &CASES[1..] {
		attempted(&world, &ada, case).await;
	}
	assert_eq!(reads().await, (CASES.len(), short));
}

#[tokio::test]
async fn a_daily_action_says_when_it_can_be_done_again() {
	let world = world().await;
	let ada = world.person("ada@example.com").await;
	let action = live(&world, vec![ProofKind::Presence], DraftRecurrence::Daily).await;
	let sys = world.db.system("set an action's time zone in a test");
	let mut row = ActionRow::query().one(&sys).await.unwrap();
	// The day there began about twelve hours ago, so it ends during no test.
	let hours = i64::from(chrono::Timelike::hour(&Utc::now())) - 12;
	row.time_zone = match hours {
		0 => "UTC".into(),
		ahead if ahead > 0 => format!("Etc/GMT+{ahead}"),
		behind => format!("Etc/GMT-{}", -behind),
	};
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
