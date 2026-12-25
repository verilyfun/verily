//! Place checks that don't count, and the checks after them.

mod support;

use leptoskit_db::Db;
use support::*;
use verily_api::AppealStatus;
use verily_api::AttemptOutcome;
use verily_api::AttemptStatus;
use verily_api::DraftInput;
use verily_api::PlaceCheck;
use verily_api::PlaceRetry;
use verily_api::ProofKind;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::PublishAction;
use verily_app::ops::ResolveAppeal;
use verily_app::ops::SaveAction;
use verily_app::ops::SubmitAppeal;
use verily_app::ops::SubmitLocationProof;
use verily_backend::schema::NewCaptureWindowRow;

const LONDON: (f64, f64) = (51.5074, -0.1278);
/// 220 m north of the middle of London's 150 m area.
const LONDON_OUTSIDE: (f64, f64) = (51.5094, -0.1278);
const NEW_YORK: (f64, f64) = (40.7128, -74.0060);
const NEW_YORK_OUTSIDE: (f64, f64) = (40.7148, -74.0060);

/// A published action that asks people to be within 150 m of `place`.
async fn action_at(world: &World, place: (f64, f64)) -> String {
	action_with(world, place, vec![ProofKind::Presence]).await
}

async fn action_with(
	world: &World,
	(latitude, longitude): (f64, f64),
	proofs: Vec<ProofKind>,
) -> String {
	let creator = world.person("creator@example.com").await;
	let draft = DraftInput {
		id: None,
		title: "Check in".into(),
		summary: "Confirm that you are at this place.".into(),
		place_name: "The square".into(),
		radius_meters: 150,
		reward_amount: String::new(),
		proofs,
		proof_rules: Vec::new(),
		schedule: None,
		motion: None,
		latitude: Some(latitude),
		longitude: Some(longitude),
		..DraftInput::blank()
	};
	let saved = world
		.call(&creator.identity, SaveAction { draft })
		.await
		.unwrap();
	let action_id = saved.id;
	let publish = PublishAction {
		action_id: action_id.clone(),
		revision: saved.revision,
		with_reward: false,
	};
	world.call(&creator.identity, publish).await.unwrap();
	action_id
}

/// One person's attempt at one place.
struct Visit<'a> {
	world: &'a World,
	person: Person,
	attempt_id: String,
	requirement_id: String,
}

impl<'a> Visit<'a> {
	async fn begin(world: &'a World, person: &Person, action_id: &str) -> Self {
		let begun = BeginAttempt {
			action_id: action_id.to_owned(),
		};
		let begun = world.call(&person.identity, begun).await.unwrap();
		Self {
			world,
			person: person.clone(),
			attempt_id: begun.attempt_id,
			requirement_id: begun.requirement_id,
		}
	}

	async fn open_window(&self) {
		let window = BeginCapture {
			attempt_id: self.attempt_id.clone(),
			requirement_id: self.requirement_id.clone(),
		};
		let window = self.world.call(&self.person.identity, window).await;
		// A check that didn't count stored nothing to pick up again.
		assert_eq!(window.unwrap().stored, None);
	}

	fn fix(&self, (latitude, longitude): (f64, f64), accuracy_meters: f64) -> SubmitLocationProof {
		SubmitLocationProof {
			attempt_id: self.attempt_id.clone(),
			requirement_id: self.requirement_id.clone(),
			latitude,
			longitude,
			accuracy_meters,
			captured_at_ms: chrono::Utc::now().timestamp_millis(),
			is_mock: false,
		}
	}

	async fn submit(&self, fix: SubmitLocationProof) -> leptoskit_rpc::Result<PlaceCheck> {
		self.world.call(&self.person.identity, fix).await
	}

	/// Checks in at `place` in a window of its own.
	async fn check(&self, place: (f64, f64)) -> PlaceCheck {
		self.open_window().await;
		self.submit(self.fix(place, 12.0)).await.unwrap()
	}

	async fn complete(&self) -> AttemptOutcome {
		let complete = CompleteAttempt {
			attempt_id: self.attempt_id.clone(),
		};
		self.world
			.call(&self.person.identity, complete)
			.await
			.unwrap()
	}
}

const fn outside(checks_left: u32) -> PlaceCheck {
	PlaceCheck::Again(PlaceRetry::OutsideArea { checks_left })
}

async fn a_check_outside_the_place_can_be_taken_again(world: &World) {
	let action = action_at(world, LONDON).await;
	let ada = world.person("ada@example.com").await;
	let visit = Visit::begin(world, &ada, &action).await;

	visit.open_window().await;
	let missed = visit.fix(LONDON_OUTSIDE, 12.0);
	assert_eq!(visit.submit(missed.clone()).await.unwrap(), outside(4));
	// The same check sent twice, after a lost answer, is one check.
	assert_eq!(visit.submit(missed).await.unwrap(), outside(4));
	// Its window is used up, so the next check needs its own.
	assert_invalid(
		visit.submit(visit.fix(LONDON, 12.0)).await,
		"captureWindowClosed",
	);

	let outcome = visit.complete().await;
	assert_eq!(outcome.status, AttemptStatus::CollectingEvidence);
	assert_eq!(
		outcome.next_requirement_id.as_ref(),
		Some(&visit.requirement_id)
	);

	assert!(matches!(visit.check(LONDON).await, PlaceCheck::Stored(_)));
	assert_eq!(visit.complete().await.status, AttemptStatus::Verified);
}

#[tokio::test]
async fn a_check_outside_the_place_can_be_taken_again_on_sqlite() {
	a_check_outside_the_place_can_be_taken_again(&world().await).await;
}

#[tokio::test]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_place_checks_test with PostGIS"]
async fn postgres_lets_a_check_outside_the_place_be_taken_again() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	let parsed = url::Url::parse(&url).unwrap();
	assert_eq!(parsed.path(), "/verily_place_checks_test");
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(
		db.applied_migrations().await.unwrap(),
		Vec::<String>::new(),
		"use a fresh test database"
	);
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	a_check_outside_the_place_can_be_taken_again(&world_on(db)).await;
}

#[tokio::test]
async fn the_fifth_check_outside_the_place_is_final() {
	let world = world().await;
	let action = action_at(&world, LONDON).await;
	let ada = world.person("ada@example.com").await;
	let visit = Visit::begin(&world, &ada, &action).await;

	for left in [4, 3] {
		assert_eq!(visit.check(LONDON_OUTSIDE).await, outside(left));
	}
	// A position too vague to judge says nothing about the place, so it
	// doesn't count towards the limit.
	visit.open_window().await;
	assert_eq!(
		visit
			.submit(visit.fix(LONDON_OUTSIDE, 400.0))
			.await
			.unwrap(),
		PlaceCheck::Again(PlaceRetry::NotPrecise)
	);
	for left in [2, 1] {
		assert_eq!(visit.check(LONDON_OUTSIDE).await, outside(left));
	}
	assert!(matches!(
		visit.check(LONDON_OUTSIDE).await,
		PlaceCheck::Stored(_)
	));
	assert_eq!(visit.complete().await.status, AttemptStatus::Rejected);
}

/// A photo can't help once the place was refused for good, so nobody is asked
/// for one. A reviewer can still close the person's appeal.
#[tokio::test]
async fn a_final_refusal_ends_the_attempt_before_the_other_proof() {
	let world = world().await;
	let proofs = vec![ProofKind::Presence, ProofKind::Photo];
	let action = action_with(&world, LONDON, proofs).await;
	let ada = world.person("ada@example.com").await;
	let visit = Visit::begin(&world, &ada, &action).await;

	for left in [4, 3, 2, 1] {
		assert_eq!(visit.check(LONDON_OUTSIDE).await, outside(left));
	}
	assert_eq!(
		visit.complete().await.status,
		AttemptStatus::CollectingEvidence
	);
	assert!(matches!(
		visit.check(LONDON_OUTSIDE).await,
		PlaceCheck::Stored(_)
	));
	let outcome = visit.complete().await;
	assert_eq!(outcome.status, AttemptStatus::Rejected);
	assert_eq!(outcome.next_requirement_id, None);

	let appeal = SubmitAppeal {
		attempt_id: visit.attempt_id.clone(),
		reason: "I was standing at the door of the place.".into(),
	};
	let appeal = world.call(&ada.identity, appeal).await.unwrap();
	let creator = world.person("creator@example.com").await;
	let resolve = |overturn| ResolveAppeal {
		appeal_id: appeal.id.clone(),
		overturn,
		note: "All five checks were outside the area.".into(),
	};
	assert_conflict(
		world.call(&creator.identity, resolve(true)).await,
		"reviewClosed",
	);
	let closed = world.call(&creator.identity, resolve(false)).await.unwrap();
	assert_eq!(closed.status, AppealStatus::Rejected);
}

/// The place proof inside the area doesn't end anything by itself.
#[tokio::test]
async fn an_accepted_place_still_waits_for_the_other_proof() {
	let world = world().await;
	let proofs = vec![ProofKind::Presence, ProofKind::Photo];
	let action = action_with(&world, LONDON, proofs).await;
	let ada = world.person("ada@example.com").await;
	let visit = Visit::begin(&world, &ada, &action).await;

	assert!(matches!(visit.check(LONDON).await, PlaceCheck::Stored(_)));
	let outcome = visit.complete().await;
	assert_eq!(outcome.status, AttemptStatus::CollectingEvidence);
	assert!(outcome.next_requirement_id.is_some());
}

/// The phone's time is any number it likes to send, up to the ends of the
/// calendar.
#[tokio::test]
async fn an_impossible_time_is_an_answer_not_a_crash() {
	let world = world().await;
	let action = action_at(&world, LONDON).await;
	let ada = world.person("ada@example.com").await;
	let visit = Visit::begin(&world, &ada, &action).await;

	for (time, retry) in [
		(
			chrono::DateTime::<chrono::Utc>::MAX_UTC,
			PlaceRetry::PhoneClock,
		),
		(chrono::DateTime::<chrono::Utc>::MIN_UTC, PlaceRetry::TooOld),
	] {
		visit.open_window().await;
		let mut fix = visit.fix(LONDON, 12.0);
		fix.captured_at_ms = time.timestamp_millis();
		assert_eq!(visit.submit(fix).await.unwrap(), PlaceCheck::Again(retry));
	}
	assert!(matches!(visit.check(LONDON).await, PlaceCheck::Stored(_)));
}

/// A phone may answer with a position it already had. The person hears why it
/// didn't count, and the check doesn't use up one of the five.
#[tokio::test]
async fn a_position_from_before_the_check_is_too_old() {
	let world = world().await;
	let action = action_at(&world, LONDON).await;
	let ada = world.person("ada@example.com").await;
	let visit = Visit::begin(&world, &ada, &action).await;

	for minutes in [3, 30] {
		visit.open_window().await;
		let mut fix = visit.fix(LONDON, 12.0);
		fix.captured_at_ms -= minutes * 60_000;
		assert_eq!(
			visit.submit(fix).await.unwrap(),
			PlaceCheck::Again(PlaceRetry::TooOld)
		);
	}
	assert_eq!(visit.check(LONDON_OUTSIDE).await, outside(4));
	assert!(matches!(visit.check(LONDON).await, PlaceCheck::Stored(_)));
	assert_eq!(visit.complete().await.status, AttemptStatus::Verified);
}

#[tokio::test]
async fn a_person_looks_after_a_hundred_checks() {
	for (earlier, status) in [
		(99, AttemptStatus::Verified),
		(100, AttemptStatus::PendingReview),
	] {
		let world = world().await;
		let action = action_at(&world, LONDON).await;
		let elsewhere = action_at(&world, LONDON).await;
		let ada = world.person("ada@example.com").await;
		let others = Visit::begin(&world, &ada, &elsewhere).await;
		let sys = world.db.system("record many earlier place checks");
		let now = chrono::Utc::now();
		for check in 0..earlier {
			let at = now - chrono::Duration::minutes(1 + check);
			NewCaptureWindowRow {
				attempt_id: others.attempt_id.parse().unwrap(),
				participant_id: ada.account(),
				requirement_id: others.requirement_id.clone(),
				challenge: format!("earlier-{check}"),
				opened_at: at,
				expires_at: at + chrono::Duration::minutes(10),
				consumed_at: Some(at),
				sha256_digest: Some(format!("{check:064}")),
				place_observation: Some(format!(
					r#"{{"latitude":{},"longitude":{},"accuracy_meters":12.0,"captured_at_ms":{}}}"#,
					LONDON_OUTSIDE.0,
					LONDON_OUTSIDE.1,
					at.timestamp_millis()
				)),
				place_reason: Some("outside_geofence".into()),
			}
			.insert(&sys)
			.await
			.unwrap();
		}

		let visit = Visit::begin(&world, &ada, &action).await;
		assert!(matches!(visit.check(LONDON).await, PlaceCheck::Stored(_)));
		assert_eq!(visit.complete().await.status, status, "after {earlier}");
	}
}

/// The journey is found however many attempts were opened since.
#[tokio::test]
async fn empty_attempts_never_push_a_position_out_of_view() {
	let world = world().await;
	let london = action_at(&world, LONDON).await;
	let new_york = action_at(&world, NEW_YORK).await;
	let ada = world.person("ada@example.com").await;

	let visit = Visit::begin(&world, &ada, &london).await;
	assert!(matches!(visit.check(LONDON).await, PlaceCheck::Stored(_)));
	assert_eq!(visit.complete().await.status, AttemptStatus::Verified);
	for _ in 0..30 {
		let elsewhere = action_at(&world, LONDON).await;
		Visit::begin(&world, &ada, &elsewhere).await;
	}

	let visit = Visit::begin(&world, &ada, &new_york).await;
	assert!(matches!(visit.check(NEW_YORK).await, PlaceCheck::Stored(_)));
	assert_eq!(visit.complete().await.status, AttemptStatus::PendingReview);
}

/// Without this, a made-up check just outside New York would make the next
/// one inside it look like a short walk.
#[tokio::test]
async fn a_check_that_did_not_count_never_hides_an_impossible_journey() {
	let world = world().await;
	let london = action_at(&world, LONDON).await;
	let new_york = action_at(&world, NEW_YORK).await;
	let ada = world.person("ada@example.com").await;

	let visit = Visit::begin(&world, &ada, &london).await;
	assert_eq!(visit.check(LONDON_OUTSIDE).await, outside(4));

	let visit = Visit::begin(&world, &ada, &new_york).await;
	assert_eq!(visit.check(NEW_YORK_OUTSIDE).await, outside(4));
	assert!(matches!(visit.check(NEW_YORK).await, PlaceCheck::Stored(_)));
	assert_eq!(visit.complete().await.status, AttemptStatus::PendingReview);
}
