//! What model calls may cost for one attempt and for one day.

mod support;

use std::collections::HashMap;

use chrono::Duration;
use chrono::Utc;
use leptoskit_db::Db;
use leptoskit_db::Id;
use support::*;
use verily_backend::budget::AttemptBudget;
use verily_backend::schema::ActionRow;
use verily_backend::schema::Attempt;
use verily_backend::schema::InferenceReservationRow;
use verily_backend::schema::NewAttempt;
use verily_verification::cost::BudgetError;
use verily_verification::cost::CostPolicy;
use verily_verification::openrouter::Budget;

const CHEAP: &str = "test/cheap";
const DEAR: &str = "test/dear";

/// Three calls and 9 000 micros an attempt, 20 000 micros a day.
fn policy() -> CostPolicy {
	let settings: HashMap<String, String> = [
		("VERILY_AI_COST_POLICY_VERSION", "test-costs-1"),
		(
			"VERILY_AI_MODEL_MAX_COST_MICROS",
			"test/cheap=1000,test/dear=4000",
		),
		("VERILY_AI_MAX_CALLS_PER_ATTEMPT", "3"),
		("VERILY_AI_MAX_MICROS_PER_ATTEMPT", "9000"),
		("VERILY_AI_MAX_MICROS_PER_DAY", "20000"),
	]
	.map(|(name, value)| (name.to_owned(), value.to_owned()))
	.into();
	CostPolicy::from_env(&settings, CHEAP, &[DEAR.to_owned()]).unwrap()
}

/// `count` attempts at one action, each by a person of its own.
async fn attempts(world: &World, count: usize) -> Vec<Id<Attempt>> {
	world.seed().await;
	let db = world.db.system("budget test");
	let action = ActionRow::query().first(&db).await.unwrap().unwrap();
	let mut attempts = Vec::new();
	for index in 0..count {
		let person = world.person(&format!("p{index}@example.com")).await;
		let attempt = NewAttempt {
			action_id: action.id,
			participant_id: person.account(),
			period_key: "once".into(),
			idempotency_key: "budget".into(),
			status: "verifying".into(),
			verification_score: None,
			rejection_code: None,
			reward_outcome: None,
			submitted_at: None,
			verified_at: None,
		}
		.insert(&db)
		.await
		.unwrap();
		attempts.push(attempt.id);
	}
	attempts
}

/// Asks for one call after another, as the checks do.
async fn ask(
	db: &Db,
	policy: Option<CostPolicy>,
	attempt: Id<Attempt>,
	job: &str,
	models: &'static [&'static str],
) -> Vec<Result<(), BudgetError>> {
	let mut budget = AttemptBudget::new(db.clone(), policy, attempt, job.to_owned());
	tokio::task::spawn_blocking(move || models.iter().map(|model| budget.reserve(model)).collect())
		.await
		.unwrap()
}

#[tokio::test]
async fn every_call_is_kept_with_its_attempt_model_policy_and_cost() {
	let world = world().await;
	let db = world.db.system("budget test");
	let attempt = attempts(&world, 1).await[0];
	assert_eq!(
		ask(&db, Some(policy()), attempt, "job:1", &[CHEAP, DEAR]).await,
		[Ok(()), Ok(())]
	);
	let mut kept: Vec<_> = InferenceReservationRow::query()
		.all(&db)
		.await
		.unwrap()
		.into_iter()
		.map(|row| {
			assert_eq!(row.attempt_id, Some(attempt));
			assert_eq!(row.policy_version, "test-costs-1");
			(row.call_reference, row.model_id, row.reserved_micros)
		})
		.collect();
	kept.sort();
	assert_eq!(
		kept,
		[
			("job:1:0".to_owned(), CHEAP.to_owned(), 1000),
			("job:1:1".to_owned(), DEAR.to_owned(), 4000),
		]
	);
}

#[tokio::test]
async fn an_attempt_stops_at_its_calls_and_its_cost_across_retries() {
	let world = world().await;
	let db = world.db.system("budget test");
	let people = attempts(&world, 3).await;
	assert_eq!(
		ask(&db, Some(policy()), people[0], "job:1", &[CHEAP, CHEAP]).await,
		[Ok(()), Ok(())]
	);
	assert_eq!(
		ask(&db, Some(policy()), people[0], "job:2", &[CHEAP, CHEAP]).await,
		[Ok(()), Err(BudgetError::Exhausted)],
		"a retry starts from what the first try used"
	);
	assert_eq!(
		ask(
			&db,
			Some(policy()),
			people[1],
			"other:1",
			&[DEAR, DEAR, DEAR]
		)
		.await,
		[Ok(()), Ok(()), Err(BudgetError::Exhausted)],
		"a third dear call would cost 12 000 of 9 000"
	);
	assert_eq!(
		ask(&db, Some(policy()), people[2], "third:1", &[CHEAP]).await,
		[Ok(())],
		"one person's limit is not another's"
	);
}

#[tokio::test]
async fn all_attempts_share_one_day() {
	let world = world().await;
	let db = world.db.system("budget test");
	let people = attempts(&world, 4).await;
	for (index, person) in people.iter().take(2).enumerate() {
		let job = format!("job{index}:1");
		assert_eq!(
			ask(&db, Some(policy()), *person, &job, &[DEAR, DEAR]).await,
			[Ok(()), Ok(())]
		);
	}
	assert_eq!(
		ask(&db, Some(policy()), people[2], "job2:1", &[DEAR, CHEAP]).await,
		[Ok(()), Err(BudgetError::Exhausted)],
		"20 000 of 20 000 is used"
	);
	InferenceReservationRow::update()
		.filter(|row| row.attempt_id.eq(Some(people[0])))
		.set(|row| row.created_at, Utc::now() - Duration::hours(25))
		.run(&db)
		.await
		.unwrap();
	assert_eq!(
		ask(&db, Some(policy()), people[3], "job3:1", &[DEAR]).await,
		[Ok(())],
		"yesterday's calls no longer count"
	);
}

#[tokio::test]
async fn nothing_is_called_without_an_approved_cost_or_a_kept_reservation() {
	let world = world().await;
	let db = world.db.system("budget test");
	let attempt = attempts(&world, 1).await[0];
	assert_eq!(
		ask(&db, None, attempt, "job:1", &[CHEAP]).await,
		[Err(BudgetError::Unapproved)]
	);
	assert_eq!(
		ask(&db, Some(policy()), attempt, "job:1", &["test/new"]).await,
		[Err(BudgetError::Unapproved)]
	);
	assert_eq!(
		InferenceReservationRow::query().count(&db).await.unwrap(),
		0
	);
	assert_eq!(
		ask(&db, Some(policy()), attempt, "job:1", &[CHEAP]).await,
		[Ok(())]
	);
	assert_eq!(
		ask(&db, Some(policy()), attempt, "job:1", &[CHEAP]).await,
		[Err(BudgetError::Unavailable)],
		"one reservation never covers two calls"
	);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires VERILY_TEST_POSTGRES_URL pointing to an empty verily_budget_test with PostGIS"]
async fn postgres_holds_the_day_when_calls_race() {
	let url = std::env::var("VERILY_TEST_POSTGRES_URL").unwrap();
	assert!(url.ends_with("/verily_budget_test"));
	let db = Db::connect(&url).await.unwrap();
	assert_eq!(db.applied_migrations().await.unwrap(), Vec::<String>::new());
	db.migrate(verily_backend::POSTGRES_MIGRATIONS)
		.await
		.unwrap();
	let world = world_on(db);
	let db = world.db.system("budget test");
	let mut racing = tokio::task::JoinSet::new();
	for (index, attempt) in attempts(&world, 8).await.into_iter().enumerate() {
		let db = db.clone();
		racing.spawn(async move {
			let job = format!("job{index}:1");
			ask(&db, Some(policy()), attempt, &job, &[DEAR]).await[0]
		});
	}
	let answers = racing.join_all().await;
	let count = |wanted| answers.iter().filter(|one| **one == wanted).count();
	assert_eq!(
		(count(Ok(())), count(Err(BudgetError::Exhausted))),
		(5, 3),
		"{answers:?}"
	);
}
