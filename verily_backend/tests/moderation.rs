//! Reports, safety holds and their appeals, through the operations the app calls.

mod support;

use leptoskit_db::Id;
use support::*;
use verily_api::ActionAvailability;
use verily_api::ActionFilter;
use verily_api::DraftInput;
use verily_api::ModerationCaseDetail;
use verily_api::ModerationCaseRow;
use verily_api::ProofKind;
use verily_api::ReportCategory;
use verily_app::ops::AppealModeration;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CloseAccount;
use verily_app::ops::CreateApp;
use verily_app::ops::GetAction;
use verily_app::ops::GetModerationCase;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::ListModerationQueue;
use verily_app::ops::ListMyModerationCases;
use verily_app::ops::PauseAction;
use verily_app::ops::PublishAction;
use verily_app::ops::ReportContent;
use verily_app::ops::ReviewModerationCase;
use verily_app::ops::SaveAction;
use verily_app::ops::SetCreatorName;
use verily_app::ops::UpdateApp;
use verily_backend::schema::ModerationCaseRow as StoredCase;
use verily_backend::schema::NewModerationCaseRow;

const DETAILS: &str = "The crossing beside the mural has no signal.";
const REASON: &str = "The council reopened this crossing last week.";

struct Scene {
	world: World,
	creator: Person,
	reporter: Person,
	staff: Person,
	other_staff: Person,
	action: String,
}

impl Scene {
	async fn new() -> Self {
		let world = world().await;
		let creator = world.person("creator@example.com").await;
		let reporter = world.person("reporter@example.com").await;
		let staff = world.person("staff@example.com").await;
		let other_staff = world.person("other-staff@example.com").await;
		world.grant_reviewer(&staff).await;
		world.grant_reviewer(&other_staff).await;
		let action = draft(&world, &creator, "Mural crossing").await;
		publish(&world, &creator, &action).await.unwrap();
		Self {
			world,
			creator,
			reporter,
			staff,
			other_staff,
			action,
		}
	}

	async fn report(&self, category: ReportCategory) -> ModerationCaseRow {
		report(
			&self.world,
			&self.reporter,
			"action",
			&self.action,
			category,
		)
		.await
		.unwrap()
	}

	/// Decides a case as it is now.
	async fn review(
		&self,
		who: &Person,
		case: &str,
		status: &str,
	) -> leptoskit_rpc::Result<ModerationCaseRow> {
		let system = self.world.db.system("read a case in a test");
		let now = StoredCase::get(&system, Id::from_uuid(case.parse().unwrap()))
			.await
			.unwrap();
		self.review_seen(who, case, &now.status, status).await
	}

	/// Decides a case whose status was `seen` when `who` opened it.
	async fn review_seen(
		&self,
		who: &Person,
		case: &str,
		seen: &str,
		status: &str,
	) -> leptoskit_rpc::Result<ModerationCaseRow> {
		self.world
			.call(
				&who.identity,
				ReviewModerationCase {
					case_id: case.to_owned(),
					seen_status: seen.to_owned(),
					new_status: status.to_owned(),
					note: "Checked against the street view.".into(),
				},
			)
			.await
	}

	async fn appeal(&self, who: &Person, case: &str) -> leptoskit_rpc::Result<ModerationCaseRow> {
		self.world
			.call(
				&who.identity,
				AppealModeration {
					case_id: case.to_owned(),
					reason: REASON.into(),
				},
			)
			.await
	}

	async fn listed(&self) -> bool {
		self.world
			.call(
				&self.reporter.identity,
				ListAvailableActions {
					filter: ActionFilter::All,
					latitude: None,
					longitude: None,
				},
			)
			.await
			.unwrap()
			.iter()
			.any(|card| card.id == self.action)
	}

	/// What the action's page tells `who` about starting it.
	async fn availability(&self, who: &Person) -> leptoskit_rpc::Result<ActionAvailability> {
		let read = GetAction {
			action_id: self.action.clone(),
		};
		let detail = self.world.call(&who.identity, read).await?;
		Ok(detail.availability.unwrap())
	}

	async fn detail(&self, who: &Person, case: &str) -> ModerationCaseDetail {
		let case_id = case.to_owned();
		self.world
			.call(&who.identity, GetModerationCase { case_id })
			.await
			.unwrap()
	}

	async fn mine(&self, who: &Person) -> Vec<ModerationCaseRow> {
		self.world
			.call(&who.identity, ListMyModerationCases { about: None })
			.await
			.unwrap()
	}

	/// What the page of one action asks for.
	async fn about(&self, who: &Person, target: &str) -> Vec<ModerationCaseRow> {
		let about = Some(target.to_owned());
		self.world
			.call(&who.identity, ListMyModerationCases { about })
			.await
			.unwrap()
	}
}

async fn draft(world: &World, creator: &Person, title: &str) -> String {
	world
		.call(
			&creator.identity,
			SaveAction {
				draft: DraftInput {
					id: None,
					title: title.into(),
					summary: "Take a photo of the mural.".into(),
					place_name: "Mill Lane".into(),
					radius_meters: 100,
					reward_amount: String::new(),
					proofs: vec![ProofKind::Photo],
					proof_rules: Vec::new(),
					schedule: None,
					motion: None,
					latitude: None,
					longitude: None,
					..DraftInput::blank()
				},
				new_id: None,
			},
		)
		.await
		.unwrap()
		.id
}

async fn publish(
	world: &World,
	creator: &Person,
	action: &str,
) -> leptoskit_rpc::Result<verily_api::PublishOutcome> {
	world
		.call(
			&creator.identity,
			PublishAction {
				action_id: action.to_owned(),
				revision: 1,
				with_reward: false,
			},
		)
		.await
}

async fn report(
	world: &World,
	who: &Person,
	kind: &str,
	id: &str,
	category: ReportCategory,
) -> leptoskit_rpc::Result<ModerationCaseRow> {
	world
		.call(
			&who.identity,
			ReportContent {
				target_kind: kind.to_owned(),
				target_id: id.to_owned(),
				category,
				details: DETAILS.into(),
			},
		)
		.await
}

#[tokio::test]
async fn an_ordinary_report_waits_for_a_person_without_holding_the_action() {
	let scene = Scene::new().await;
	let case = scene.report(ReportCategory::Spam).await;
	assert_eq!(case.status, "open");
	assert!(!case.held);
	assert!(scene.listed().await);
}

#[tokio::test]
async fn a_high_risk_report_holds_the_action_until_a_person_decides() {
	let scene = Scene::new().await;
	let attempt = scene
		.world
		.call(
			&scene.reporter.identity,
			BeginAttempt {
				action_id: scene.action.clone(),
			},
		)
		.await
		.unwrap();
	let second = draft(&scene.world, &scene.creator, "Second mural").await;
	publish(&scene.world, &scene.creator, &second)
		.await
		.unwrap();

	let case = scene.report(ReportCategory::DangerousActivity).await;
	assert_eq!(case.status, "open");
	assert!(case.held);
	assert!(!scene.listed().await);

	// Neither a new attempt nor one already under way can go on, and the
	// answer is the one a closed action gives.
	assert_invalid(
		scene
			.world
			.call(
				&scene.staff.identity,
				BeginAttempt {
					action_id: scene.action.clone(),
				},
			)
			.await,
		"actionUnavailable",
	);
	assert_invalid(
		scene
			.world
			.call(
				&scene.reporter.identity,
				BeginCapture {
					attempt_id: attempt.attempt_id.clone(),
					requirement_id: attempt.requirement_id.clone(),
				},
			)
			.await,
		"actionUnavailable",
	);
	// The creator's other action is untouched.
	scene
		.world
		.call(&scene.reporter.identity, BeginAttempt { action_id: second })
		.await
		.unwrap();

	// Pausing is always allowed; putting it back in use is not.
	let pause = |paused| PauseAction {
		action_id: scene.action.clone(),
		paused,
	};
	scene
		.world
		.call(&scene.creator.identity, pause(true))
		.await
		.unwrap();
	assert_conflict(
		scene
			.world
			.call(&scene.creator.identity, pause(false))
			.await,
		"safetyHold",
	);

	let cleared = scene
		.review(&scene.staff, &case.id, "cleared")
		.await
		.unwrap();
	assert!(!cleared.held);
	scene
		.world
		.call(&scene.creator.identity, pause(false))
		.await
		.unwrap();
	assert!(scene.listed().await);
	scene
		.world
		.call(
			&scene.reporter.identity,
			BeginCapture {
				attempt_id: attempt.attempt_id,
				requirement_id: attempt.requirement_id,
			},
		)
		.await
		.unwrap();
}

#[tokio::test]
async fn only_the_creator_is_told_that_their_action_is_held() {
	use ActionAvailability::{Held, Open, Paused};

	let scene = Scene::new().await;
	assert_eq!(scene.availability(&scene.creator).await.unwrap(), Open);
	let case = scene.report(ReportCategory::DangerousActivity).await;
	assert_eq!(scene.availability(&scene.creator).await.unwrap(), Held);
	for other in [&scene.reporter, &scene.staff] {
		assert_not_found(scene.availability(other).await);
	}
	let start = BeginAttempt {
		action_id: scene.action.clone(),
	};
	assert_invalid(
		scene.world.call(&scene.creator.identity, start).await,
		"actionUnavailable",
	);

	// Pausing it doesn't hide the hold, and only lifting it ends it.
	let pause = PauseAction {
		action_id: scene.action.clone(),
		paused: true,
	};
	scene
		.world
		.call(&scene.creator.identity, pause)
		.await
		.unwrap();
	assert_eq!(scene.availability(&scene.creator).await.unwrap(), Held);
	scene
		.review(&scene.staff, &case.id, "cleared")
		.await
		.unwrap();
	for person in [&scene.creator, &scene.reporter] {
		assert_eq!(scene.availability(person).await.unwrap(), Paused);
	}
}

#[tokio::test]
async fn a_held_draft_cannot_be_published() {
	let scene = Scene::new().await;
	let own = draft(&scene.world, &scene.creator, "Unpublished mural").await;
	report(
		&scene.world,
		&scene.creator,
		"action",
		&own,
		ReportCategory::Privacy,
	)
	.await
	.unwrap();
	assert_conflict(
		publish(&scene.world, &scene.creator, &own).await,
		"safetyHold",
	);
}

#[tokio::test]
async fn a_repeated_report_returns_the_same_case_once() {
	let scene = Scene::new().await;
	let first = scene.report(ReportCategory::Spam).await;
	assert_eq!(scene.report(ReportCategory::Spam).await.id, first.id);
	let detail = scene
		.world
		.call(
			&scene.staff.identity,
			GetModerationCase {
				case_id: first.id.clone(),
			},
		)
		.await
		.unwrap();
	let steps: Vec<_> = detail.audit.iter().map(|step| &step.action).collect();
	assert_eq!(steps, ["reported", "named"]);
	assert_ne!(scene.report(ReportCategory::Fraud).await.id, first.id);
}

#[tokio::test]
async fn what_the_reporter_cannot_see_is_not_found() {
	let scene = Scene::new().await;
	let hidden = draft(&scene.world, &scene.creator, "Private mural").await;
	let missing = uuid::Uuid::new_v4().to_string();
	for (kind, id) in [
		("action", hidden.as_str()),
		("action", &missing),
		("attempt", &missing),
		("account", &missing),
		("app", &missing),
	] {
		assert_not_found(
			report(
				&scene.world,
				&scene.reporter,
				kind,
				id,
				ReportCategory::Violence,
			)
			.await,
		);
	}
	// Someone else's attempt is private to them, the creator and staff.
	let attempt = scene
		.world
		.call(
			&scene.reporter.identity,
			BeginAttempt {
				action_id: scene.action.clone(),
			},
		)
		.await
		.unwrap()
		.attempt_id;
	let stranger = scene.world.person("stranger@example.com").await;
	assert_not_found(
		report(
			&scene.world,
			&stranger,
			"attempt",
			&attempt,
			ReportCategory::Fraud,
		)
		.await,
	);
	report(
		&scene.world,
		&scene.creator,
		"attempt",
		&attempt,
		ReportCategory::Fraud,
	)
	.await
	.unwrap();
}

#[tokio::test]
async fn a_malformed_report_is_refused() {
	let scene = Scene::new().await;
	for (kind, details) in [
		("action", "too short".to_owned()),
		("action", "x".repeat(1001)),
		("mural", DETAILS.to_owned()),
	] {
		assert_invalid(
			scene
				.world
				.call(
					&scene.reporter.identity,
					ReportContent {
						target_kind: kind.into(),
						target_id: scene.action.clone(),
						category: ReportCategory::Other,
						details,
					},
				)
				.await,
			"invalidRequest",
		);
	}
}

#[tokio::test]
async fn reports_against_one_account_are_limited_each_day() {
	let scene = Scene::new().await;
	for count in 0..20 {
		scene
			.world
			.call(
				&scene.reporter.identity,
				ReportContent {
					target_kind: "action".into(),
					target_id: scene.action.clone(),
					category: ReportCategory::Spam,
					details: format!("{DETAILS} Report {count}."),
				},
			)
			.await
			.unwrap();
	}
	assert_conflict(
		report(
			&scene.world,
			&scene.reporter,
			"account",
			&scene.creator.account().to_string(),
			ReportCategory::Spam,
		)
		.await,
		"rateLimited",
	);
	report(
		&scene.world,
		&scene.reporter,
		"account",
		&scene.staff.account().to_string(),
		ReportCategory::Spam,
	)
	.await
	.unwrap();
}

#[tokio::test]
async fn only_the_reporter_and_the_owner_see_a_case() {
	let scene = Scene::new().await;
	let case = scene.report(ReportCategory::Fraud).await;
	let reported = scene.mine(&scene.reporter).await;
	assert_eq!(reported.len(), 1);
	assert_eq!(reported[0].notes.as_deref(), Some(DETAILS));
	assert!(!reported[0].owned);
	assert_eq!(reported[0].title, None);
	let owned = scene.mine(&scene.creator).await;
	assert_eq!(owned.len(), 1);
	assert!(owned[0].held);
	assert_eq!(owned[0].notes, None);
	assert!(owned[0].owned);
	assert_eq!(owned[0].title.as_deref(), Some("Mural crossing"));
	assert_eq!(scene.mine(&scene.other_staff).await, []);

	for person in [&scene.creator, &scene.reporter] {
		assert_forbidden(
			scene
				.world
				.call(
					&person.identity,
					GetModerationCase {
						case_id: case.id.clone(),
					},
				)
				.await,
			"notReviewer",
		);
		let queue = scene
			.world
			.call(&person.identity, ListModerationQueue {})
			.await
			.unwrap();
		assert_eq!(queue, []);
	}
	let queue = scene
		.world
		.call(&scene.staff.identity, ListModerationQueue {})
		.await
		.unwrap();
	assert_eq!(queue.len(), 1);
	assert_eq!(queue[0].notes.as_deref(), Some(DETAILS));
}

#[tokio::test]
async fn nobody_reviews_a_case_they_are_part_of() {
	let scene = Scene::new().await;
	scene.world.grant_reviewer(&scene.creator).await;
	scene.world.grant_reviewer(&scene.reporter).await;
	let case = scene.report(ReportCategory::Fraud).await;
	for person in [&scene.creator, &scene.reporter] {
		assert_forbidden(
			scene.review(person, &case.id, "cleared").await,
			"independentReviewer",
		);
	}
	assert_invalid(
		scene.review(&scene.staff, &case.id, "deleted").await,
		"invalidRequest",
	);
	scene
		.review(&scene.staff, &case.id, "cleared")
		.await
		.unwrap();
	assert_conflict(
		scene.review(&scene.staff, &case.id, "held").await,
		"alreadyResolved",
	);
	assert_conflict(scene.appeal(&scene.creator, &case.id).await, "cannotAppeal");
}

#[tokio::test]
async fn clearing_a_report_ends_that_persons_power_to_hold_the_action() {
	let scene = Scene::new().await;
	let first = scene.report(ReportCategory::Fraud).await;
	assert!(first.held);
	scene
		.review(&scene.staff, &first.id, "cleared")
		.await
		.unwrap();

	// The same words again are the report staff already decided.
	let again = scene.report(ReportCategory::Fraud).await;
	assert_eq!(again.id, first.id);
	assert_eq!(again.status, "cleared");
	assert!(scene.listed().await);

	// Another reason gets another look, and the action stays up meanwhile.
	let other = scene.report(ReportCategory::Violence).await;
	assert_eq!(other.status, "open");
	assert!(!other.held);
	assert!(scene.listed().await);

	// Somebody else has not been answered yet, so their report still holds.
	let bystander = scene.world.person("bystander@example.com").await;
	let theirs = report(
		&scene.world,
		&bystander,
		"action",
		&scene.action,
		ReportCategory::Fraud,
	)
	.await
	.unwrap();
	assert!(theirs.held);
	assert!(!scene.listed().await);
}

#[tokio::test]
async fn staff_never_open_a_case_they_are_part_of() {
	let scene = Scene::new().await;
	scene.world.grant_reviewer(&scene.creator).await;
	scene.world.grant_reviewer(&scene.reporter).await;
	let case = scene.report(ReportCategory::Fraud).await;
	for person in [&scene.creator, &scene.reporter] {
		assert_forbidden(
			scene
				.world
				.call(
					&person.identity,
					GetModerationCase {
						case_id: case.id.clone(),
					},
				)
				.await,
			"independentReviewer",
		);
		let queue = scene
			.world
			.call(&person.identity, ListModerationQueue {})
			.await
			.unwrap();
		assert_eq!(queue, []);
	}
	let queue = scene
		.world
		.call(&scene.staff.identity, ListModerationQueue {})
		.await
		.unwrap();
	assert_eq!(queue.len(), 1);
}

#[tokio::test]
async fn only_staff_can_hold_an_app() {
	let scene = Scene::new().await;
	let app = scene
		.world
		.call(
			&scene.creator.identity,
			CreateApp {
				name: "Mural club".into(),
				slug: "mural-club".into(),
				webhook_url: None,
			},
		)
		.await
		.unwrap()
		.app
		.id;
	let case = report(
		&scene.world,
		&scene.reporter,
		"app",
		&app,
		ReportCategory::Fraud,
	)
	.await
	.unwrap();
	assert!(!case.held);
	let held = scene.review(&scene.staff, &case.id, "held").await.unwrap();
	assert!(held.held);
}

#[tokio::test]
async fn an_appeal_keeps_the_hold_until_someone_else_decides_it() {
	let scene = Scene::new().await;
	let case = scene.report(ReportCategory::DangerousActivity).await;
	// There is no decision to appeal before a person has made one.
	assert_conflict(scene.appeal(&scene.creator, &case.id).await, "cannotAppeal");
	scene.review(&scene.staff, &case.id, "held").await.unwrap();
	assert!(scene.mine(&scene.creator).await[0].can_appeal);
	assert!(!scene.mine(&scene.reporter).await[0].can_appeal);

	// Only the owner may appeal, and a stranger learns nothing.
	assert_not_found(scene.appeal(&scene.other_staff, &case.id).await);
	assert_conflict(
		scene.appeal(&scene.reporter, &case.id).await,
		"cannotAppeal",
	);
	let appealed = scene.appeal(&scene.creator, &case.id).await.unwrap();
	assert_eq!(appealed.status, "appealed");
	assert!(appealed.held);
	assert!(!appealed.can_appeal);
	assert!(!scene.listed().await);
	assert_conflict(scene.appeal(&scene.creator, &case.id).await, "cannotAppeal");

	// Both reviewers can read it, and each knows who has to answer it.
	for (who, decided) in [(&scene.staff, true), (&scene.other_staff, false)] {
		assert_eq!(scene.detail(who, &case.id).await.decided_by_viewer, decided);
	}
	assert_forbidden(
		scene.review(&scene.staff, &case.id, "cleared").await,
		"independentReviewer",
	);
	assert_invalid(
		scene
			.review(&scene.other_staff, &case.id, "under_review")
			.await,
		"invalidRequest",
	);
	let lifted = scene
		.review(&scene.other_staff, &case.id, "cleared")
		.await
		.unwrap();
	assert!(!lifted.held);
	assert!(scene.listed().await);
	let trail = scene
		.world
		.call(
			&scene.staff.identity,
			GetModerationCase { case_id: case.id },
		)
		.await
		.unwrap()
		.audit;
	assert_eq!(
		trail
			.iter()
			.map(|entry| entry.action.as_str())
			.collect::<Vec<_>>(),
		["reported", "named", "held", "appealed", "cleared"]
	);
	assert_eq!(trail[3].note, REASON);
}

/// The owner can appeal once, so nobody may answer it by accident.
#[tokio::test]
async fn a_decision_on_a_report_never_answers_an_appeal_that_came_in_since() {
	let scene = Scene::new().await;
	let case = scene.report(ReportCategory::Other).await;
	// Both reviewers open the report. One decides it, and its owner appeals.
	scene.review(&scene.staff, &case.id, "held").await.unwrap();
	assert_conflict(
		scene
			.review_seen(&scene.other_staff, &case.id, "open", "cleared")
			.await,
		"caseChanged",
	);
	scene.appeal(&scene.creator, &case.id).await.unwrap();
	// Whoever decided it can have it open in a second tab, too.
	for late in [&scene.other_staff, &scene.staff] {
		for status in ["cleared", "removed"] {
			assert_conflict(
				scene.review_seen(late, &case.id, "open", status).await,
				"caseChanged",
			);
		}
	}
	let detail = scene.detail(&scene.other_staff, &case.id).await;
	assert_eq!(detail.case.status, "appealed");
	assert_eq!(detail.audit.len(), 4, "reported, named, held and appealed");
	let lifted = scene
		.review_seen(&scene.other_staff, &case.id, "appealed", "cleared")
		.await
		.unwrap();
	assert!(!lifted.held);
}

#[tokio::test]
async fn an_upheld_appeal_is_final() {
	let scene = Scene::new().await;
	let case = scene.report(ReportCategory::Other).await;
	scene
		.review(&scene.staff, &case.id, "removed")
		.await
		.unwrap();
	scene.appeal(&scene.creator, &case.id).await.unwrap();
	let upheld = scene
		.review(&scene.other_staff, &case.id, "removed")
		.await
		.unwrap();
	assert!(upheld.held);
	assert_conflict(scene.appeal(&scene.creator, &case.id).await, "cannotAppeal");
	assert!(!scene.listed().await);
}

#[tokio::test]
async fn lifting_one_case_leaves_another_hold_in_place() {
	let scene = Scene::new().await;
	let first = scene.report(ReportCategory::Fraud).await;
	scene.report(ReportCategory::Privacy).await;
	scene
		.review(&scene.staff, &first.id, "cleared")
		.await
		.unwrap();
	assert!(!scene.listed().await);
}

#[tokio::test]
async fn a_reviewer_reads_what_was_reported() {
	let scene = Scene::new().await;
	let app = scene
		.world
		.call(
			&scene.creator.identity,
			CreateApp {
				name: "Mural club".into(),
				slug: "mural-club".into(),
				webhook_url: None,
			},
		)
		.await
		.unwrap();
	let attempt = scene
		.world
		.call(
			&scene.reporter.identity,
			BeginAttempt {
				action_id: scene.action.clone(),
			},
		)
		.await
		.unwrap()
		.attempt_id;
	let creator = scene.creator.account().to_string();
	let mut reported = Vec::new();
	for (kind, id) in [
		("action", scene.action.as_str()),
		("attempt", &attempt),
		("app", &app.app.id),
		("account", &creator),
	] {
		let category = ReportCategory::DangerousActivity;
		let case = report(&scene.world, &scene.reporter, kind, id, category).await;
		let detail = scene.detail(&scene.staff, &case.unwrap().id).await;
		reported.push(detail.reported.unwrap());
	}
	// A held action is hidden from everyone else, but not from its reviewer.
	assert_eq!(reported[0].title, "Mural crossing");
	let shown = &reported[0].text;
	assert!(
		shown
			.iter()
			.any(|line| line == "Take a photo of the mural.")
	);
	assert!(shown.iter().any(|line| line == "Mill Lane"), "{shown:?}");
	assert_eq!(reported[1].title, "Mural crossing");
	assert_eq!(reported[2].title, "Mural club");
	assert!(!reported[3].title.contains('@'), "{:?}", reported[3]);
}

/// For an account the name is all there is to see, and whoever is reported can
/// change it before anyone looks.
#[tokio::test]
async fn a_new_name_never_hides_the_one_that_was_reported() {
	let scene = Scene::new().await;
	let world = &scene.world;
	let rename = async |name: &str| {
		let rename = SetCreatorName { name: name.into() };
		let renamed = world.call(&scene.creator.identity, rename).await;
		renamed.unwrap();
	};
	rename("Mural Fan").await;
	let app = CreateApp {
		name: "Mural club".into(),
		slug: "mural-club".into(),
		webhook_url: None,
	};
	let app = world.call(&scene.creator.identity, app).await.unwrap().app;
	let creator = scene.creator.account().to_string();
	let targets = [
		("action", scene.action.as_str(), "Mural Fan"),
		("account", &creator, "Mural Fan"),
		("app", &app.id, "Mural club"),
	];
	let category = ReportCategory::Harassment;
	let mut cases = Vec::new();
	for (kind, id, name) in targets {
		let case = report(world, &scene.reporter, kind, id, category).await;
		cases.push((case.unwrap().id, kind, name));
	}

	rename("Ada").await;
	let other = UpdateApp {
		app_id: app.id.clone(),
		name: "Reading club".into(),
		webhook_url: None,
		active: true,
	};
	world.call(&scene.creator.identity, other).await.unwrap();
	// The same report again is still about the name that was seen then.
	for (kind, id, _) in targets {
		let again = report(world, &scene.reporter, kind, id, category).await;
		assert!(
			cases
				.iter()
				.any(|(case, ..)| *case == again.as_ref().unwrap().id)
		);
	}
	let named = async |case: &str| {
		let steps = scene.detail(&scene.staff, case).await.audit;
		let named = steps.into_iter().filter(|step| step.action == "named");
		named.map(|step| step.note).collect::<Vec<_>>()
	};
	for (case, kind, name) in &cases {
		assert_eq!(named(case).await, [*name], "{kind}");
	}
	let now = async |case: usize| {
		let detail = scene.detail(&scene.staff, &cases[case].0).await;
		detail.reported.unwrap().title
	};
	assert_eq!([now(1).await, now(2).await], ["Ada", "Reading club"]);

	// Neither side of a case learns what its trail says.
	for who in [&scene.creator, &scene.reporter] {
		let told = serde_json::to_string(&scene.mine(who).await).unwrap();
		assert!(!told.contains("Mural Fan") && !told.contains("Mural club"));
		let read = GetModerationCase {
			case_id: cases[1].0.clone(),
		};
		assert_forbidden(world.call(&who.identity, read).await, "notReviewer");
	}

	// Closing the account ends no case, so the trail keeps the name as well.
	let close = CloseAccount {
		confirmation: "DELETE".into(),
	};
	world.call(&scene.creator.identity, close).await.unwrap();
	assert_eq!(now(1).await, "Closed account");
	assert_eq!(named(&cases[1].0).await, ["Mural Fan"]);
}

/// It's about whoever makes the attempt, and an attempt shows nobody their name.
/// The creator's is somebody else's, maybe that of whoever sent the report.
#[tokio::test]
async fn a_report_about_an_attempt_names_nobody() {
	let scene = Scene::new().await;
	let world = &scene.world;
	for (who, name) in [
		(&scene.creator, "Mural Fan"),
		(&scene.reporter, "River Walker"),
	] {
		let rename = SetCreatorName { name: name.into() };
		world.call(&who.identity, rename).await.unwrap();
	}
	let attempt = BeginAttempt {
		action_id: scene.action.clone(),
	};
	let attempt = world.call(&scene.reporter.identity, attempt).await.unwrap();
	for who in [&scene.creator, &scene.reporter] {
		let category = ReportCategory::Harassment;
		let case = report(world, who, "attempt", &attempt.attempt_id, category).await;
		let trail = scene.detail(&scene.staff, &case.unwrap().id).await.audit;
		let steps: Vec<_> = trail.iter().map(|step| step.action.as_str()).collect();
		assert_eq!(steps, ["reported"]);
	}
}

#[tokio::test]
async fn newer_reports_never_hide_a_decision_from_its_owner() {
	for (category, listed, held) in [
		(ReportCategory::Spam, 52, 2),
		// Each of these holds the action, and 50 of them are listed.
		(ReportCategory::Violence, 51, 51),
	] {
		let scene = Scene::new().await;
		let case = scene.report(ReportCategory::DangerousActivity).await;
		scene.review(&scene.staff, &case.id, "held").await.unwrap();
		let waiting = scene.report(ReportCategory::Violence).await;
		for index in 0..3 {
			let who = scene.world.person(&format!("fan{index}@example.com")).await;
			for count in 0..20 {
				scene
					.world
					.call(
						&who.identity,
						ReportContent {
							target_kind: "action".into(),
							target_id: scene.action.clone(),
							category,
							details: format!("{DETAILS} Report {count}."),
						},
					)
					.await
					.unwrap();
			}
		}
		let mine = scene.mine(&scene.creator).await;
		assert_eq!(mine.len(), listed);
		assert_eq!(mine[0].id, case.id);
		assert!(mine[0].can_appeal);
		assert_eq!(mine.iter().filter(|row| row.held).count(), held);
		if category == ReportCategory::Spam {
			assert_eq!(mine[1].id, waiting.id);
		}
	}
}

#[tokio::test]
async fn the_page_of_one_action_finds_its_decision_among_many() {
	const MANY: u128 = 60;
	let scene = Scene::new().await;
	let decided = scene.report(ReportCategory::DangerousActivity).await;
	scene
		.review(&scene.staff, &decided.id, "held")
		.await
		.unwrap();
	let waiting = scene.report(ReportCategory::Violence).await;
	let cleared = scene.report(ReportCategory::Spam).await;
	scene
		.review(&scene.staff, &cleared.id, "cleared")
		.await
		.unwrap();
	let db = scene.world.db.system("report many other things in a test");
	for index in 0..MANY {
		for (status, holds_on_report) in [("held", false), ("open", true)] {
			NewModerationCaseRow {
				reporter_id: scene.reporter.account(),
				owner_id: Some(scene.creator.account()),
				target_kind: "action".into(),
				target_id: uuid::Uuid::from_u128(index).to_string(),
				reason: "privacy".into(),
				holds_on_report,
				status: status.into(),
				notes: Some(DETAILS.into()),
				assigned_moderator_id: None,
			}
			.insert(&db)
			.await
			.unwrap();
		}
	}
	let ids = |cases: &[ModerationCaseRow]| cases.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
	let all = ids(&scene.mine(&scene.creator).await);
	assert!(!all.contains(&decided.id) && !all.contains(&waiting.id));

	let about = scene.about(&scene.creator, &scene.action).await;
	assert_eq!(ids(&about), [decided.id.as_str(), waiting.id.as_str()]);
	for case in &about {
		assert!(case.owned && case.held);
		assert_eq!(case.notes, None, "what the report says stays with staff");
		assert_eq!(case.title.as_deref(), Some("Mural crossing"));
	}
	assert!(about[0].can_appeal);
	// Only its owner can ask, not even whoever reported it.
	for who in [&scene.reporter, &scene.staff] {
		assert_eq!(scene.about(who, &scene.action).await, []);
	}
	assert_eq!(scene.about(&scene.creator, "nothing").await, []);
	// An older app asks for all of them, as before.
	let older: ListMyModerationCases = serde_json::from_value(serde_json::json!({})).unwrap();
	assert_eq!(older.about, None);
}

#[tokio::test]
async fn an_owner_reads_the_name_of_what_was_reported() {
	let scene = Scene::new().await;
	let attempt = scene
		.world
		.call(
			&scene.reporter.identity,
			BeginAttempt {
				action_id: scene.action.clone(),
			},
		)
		.await
		.unwrap()
		.attempt_id;
	let participant = scene.reporter.account().to_string();
	for (kind, id) in [("attempt", attempt), ("account", participant)] {
		report(
			&scene.world,
			&scene.creator,
			kind,
			&id,
			ReportCategory::Fraud,
		)
		.await
		.unwrap();
	}
	let mine = scene.mine(&scene.reporter).await;
	assert_eq!(mine.len(), 2);
	for case in mine {
		assert!(case.owned && case.held);
		assert_eq!(case.notes, None);
		let title = case.title.unwrap();
		match case.target_kind.as_str() {
			"attempt" => assert_eq!(title, "Mural crossing"),
			_ => assert!(!title.trim().is_empty() && !title.contains('@'), "{title}"),
		}
	}
}
