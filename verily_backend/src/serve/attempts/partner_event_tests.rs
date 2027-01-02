//! What a partner App hears about an attempt, and when it stops hearing.

use leptoskit_auth::Auth;
use leptoskit_auth::RequestInfo;
use leptoskit_db::Db;
use leptoskit_rpc::testing::TestJobs;
use serde_json::Value as Json;
use serde_json::json;

use super::settlement_tests::accepted;
use super::settlement_tests::fixture;
use super::*;
use crate::events;
use crate::partner_http::WebhookEvent;
use crate::schema::Account;
use crate::schema::NewAccountClosureRow;
use crate::schema::NewModerationCaseRow;
use crate::schema::NewVerificationRequestRow;
use crate::schema::NewVerilyAppLinkRow;
use crate::schema::NewVerilyAppRow;
use crate::schema::RewardPayoutRow;
use crate::schema::VerilyAppLinkRow;
use crate::schema::VerilyAppRow;
use crate::schema::VerilyAppWebhookDeliveryRow;
use crate::serve::BackendHandle;
use crate::webhook::WebhookKeys;

const SUBJECT: &str = "vls_AAAAAAAAAAAAAAAAAAAAAA";

/// A creator's action and App. Nothing answers at the App's address, and the
/// address is private, so no test reaches the network.
struct Partner {
	db: Db,
	backend: BackendHandle,
	auth: Auth,
	action: ActionRow,
	app: VerilyAppRow,
}

impl Partner {
	async fn new() -> Self {
		let db = leptoskit_db::testing::sqlite()
			.await
			.system("partner event test");
		let (backend, mut action, auth) = fixture(&db, 5).await;
		let creator = auth
			.dev_sign_in("creator@example.com", &RequestInfo::default())
			.await
			.unwrap()
			.signed_in()
			.account;
		action.creator_id = creator.uuid();
		action.save(&db).await.unwrap();
		let app = NewVerilyAppRow {
			owner_id: creator,
			name: "Partner".into(),
			slug: "partner".into(),
			webhook_url: Some("https://127.0.0.1/hook".into()),
			legacy_webhook_secret: Some("test".into()),
			webhook_secret_version: 0,
			webhook_secret_rotated_at: None,
			webhook_key_id: None,
			active: true,
			rate_window_started_at: None,
			rate_window_count: 0,
		}
		.insert(&db)
		.await
		.unwrap();
		Self {
			db,
			backend: BackendHandle::new(backend),
			auth,
			action,
			app,
		}
	}

	async fn attempt(&self, email: &str) -> Attempt {
		accepted(&self.db, &self.auth, &self.action, email).await
	}

	async fn link(&self, attempt: &Attempt) -> VerilyAppLinkRow {
		NewVerilyAppLinkRow {
			app_id: self.app.id,
			account_id: attempt.participant_id,
			external_user_id: "member-1".into(),
			subject: Some(SUBJECT.into()),
		}
		.insert(&self.db)
		.await
		.unwrap()
	}

	async fn settle(&self, attempt: &mut Attempt) -> AttemptStatus {
		settle(&self.db, &self.backend.0, attempt).await.unwrap()
	}

	async fn events(&self) -> Vec<VerilyAppWebhookDeliveryRow> {
		let events = VerilyAppWebhookDeliveryRow::query()
			.order_by(|row| row.id.asc())
			.all(&self.db)
			.await
			.unwrap();
		for event in &events {
			crate::openapi::check_event(&event.event_type, &data(event));
		}
		events
	}

	async fn call(&self, event: &VerilyAppWebhookDeliveryRow, number: i64) -> rpc::Result<()> {
		events::call_app(&self.db, &self.backend, event.id, number).await
	}

	/// A call to a server that gives this answer, and what it was sent.
	async fn answered(
		&self,
		event: &VerilyAppWebhookDeliveryRow,
		number: i64,
		answer: Result<u16, &'static str>,
	) -> (rpc::Result<()>, Vec<String>) {
		let sent = std::sync::Mutex::new(Vec::new());
		let post = async |url: &str, keys: &WebhookKeys, event: WebhookEvent<'_>, body: &[u8]| {
			assert_eq!(url, "https://127.0.0.1/hook");
			assert_eq!(keys.current, "test");
			assert_eq!(event.attempt, Some(number));
			crate::openapi::check_call(event.kind, body);
			let body = String::from_utf8(body.to_vec()).unwrap();
			sent.lock().unwrap().push(format!("{} {body}", event.kind));
			answer
		};
		let result = events::deliver(&self.db, &self.backend, event.id, number, &post).await;
		(result, sent.into_inner().unwrap())
	}

	/// The status, calls, answer and reason of the only event.
	async fn stands(&self) -> (String, i64, Option<i64>, Option<String>) {
		let row = self.events().await.remove(0);
		(row.status, row.attempts, row.last_status_code, row.failure)
	}

	async fn test_event(&self) -> VerilyAppWebhookDeliveryRow {
		events::record_test(&self.db, &self.app).await.unwrap();
		self.events().await.remove(0)
	}
}

fn stands(
	status: &str,
	calls: i64,
	answer: Option<i64>,
	failure: Option<&str>,
) -> (String, i64, Option<i64>, Option<String>) {
	(status.into(), calls, answer, failure.map(Into::into))
}

fn data(event: &VerilyAppWebhookDeliveryRow) -> Json {
	serde_json::from_str(&event.payload_json).unwrap()
}

#[tokio::test]
async fn a_linked_participants_outcome_is_queued_as_documented() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	assert_eq!(partner.settle(&mut attempt).await, AttemptStatus::Verified);
	partner.settle(&mut attempt).await;

	let events = partner.events().await;
	let [event] = events.as_slice() else {
		panic!("one event, not {}", events.len());
	};
	assert_eq!(event.event_type, "attempt.verified");
	assert_eq!(event.status, "pending");
	assert_eq!(
		data(event),
		json!({
			"attempt": attempt.id.to_string(),
			"action": partner.action.action_key,
			"revision": partner.action.revision,
			"subject": SUBJECT,
			"period": "once",
			"status": "verified",
			"settledAt": events::timestamp(attempt.verified_at.unwrap()),
		})
	);
	for private in [attempt.participant_id.to_string(), "member-1".into()] {
		assert!(!event.payload_json.contains(&private));
	}
}

#[tokio::test]
async fn a_rejection_says_why() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	let proof = Evidence::query()
		.filter(|row| row.attempt_id.eq(attempt.id))
		.one(&partner.db)
		.await
		.unwrap();
	record_decision(
		&partner.db,
		proof.id,
		EvidenceDecisionStatus::Rejected,
		"test",
		"not_shown",
		None,
		"Not shown",
	)
	.await
	.unwrap();
	assert_eq!(partner.settle(&mut attempt).await, AttemptStatus::Rejected);
	let events = partner.events().await;
	assert_eq!(events[0].event_type, "attempt.rejected");
	assert_eq!(data(&events[0])["status"], "rejected");
	assert_eq!(data(&events[0])["reason"], "proof_rejected");
}

#[tokio::test]
async fn a_reviewer_is_told_what_the_app_answered_and_nothing_it_did_not() {
	use crate::serve::external::AppDecision;

	let partner = Partner::new().await;
	for (key, outcome, measured) in [
		(
			"yes",
			AppDecision::Accepted,
			Some(r#"{"kind":"app","confirmed":true}"#),
		),
		(
			"no",
			AppDecision::Rejected,
			Some(r#"{"kind":"app","confirmed":false}"#),
		),
		("silence", AppDecision::Expired, None),
	] {
		let mut attempt = partner.attempt(&format!("{key}@example.com")).await;
		let tx = partner.db.begin().await.unwrap();
		crate::serve::external::decide(&tx, &partner.backend.0, &mut attempt, key, outcome, None)
			.await
			.unwrap();
		tx.commit().await.unwrap();
		let proof = Evidence::query()
			.filter(|row| row.requirement_key.eq(key))
			.one(&partner.db)
			.await
			.unwrap();
		assert_eq!(proof.measurement.as_deref(), measured, "{key}");
	}
}

/// Only the answer to a pull check can be a no.
#[tokio::test]
async fn an_app_that_says_no_rejects_the_attempt_and_the_person_hears_why() {
	use crate::serve::external::AppDecision;

	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	// The App answers in place of the proof that the fixture accepted.
	let mut proof = Evidence::query().one(&partner.db).await.unwrap();
	proof.delete(&partner.db).await.unwrap();
	let rules = requirements(&partner.action).unwrap();
	let tx = partner.db.begin().await.unwrap();
	crate::serve::external::decide(
		&tx,
		&partner.backend.0,
		&mut attempt,
		&rules[0].id.to_string(),
		AppDecision::Rejected,
		None,
	)
	.await
	.unwrap();
	tx.commit().await.unwrap();
	let attempt = Attempt::get(&partner.db, attempt.id).await.unwrap();
	assert_eq!(attempt.status, "rejected");
	assert_eq!(
		progress::reason(&partner.db, &attempt, &rules)
			.await
			.unwrap(),
		Some(verily_api::ProofReason::AppNotConfirmed)
	);
	let action = ActionRow::get(&partner.db, partner.action.id)
		.await
		.unwrap();
	assert_eq!(action.verified_completions, 0);
}

/// An App is the only proof of an action today. This one also asks for a photo.
#[tokio::test]
async fn a_result_counts_from_the_later_of_a_photo_and_what_an_app_was_asked() {
	use crate::schema::NewVerilyAppPullCheckRow;
	use crate::schema::VerilyAppPullCheckRow;
	use crate::serve::external::AppDecision;

	let sooner = STILL_LOOKING - chrono::Duration::minutes(3);
	let hour = chrono::Duration::hours(1);
	for (asked, photo, emailed) in [
		(hour, STILL_LOOKING, true),
		(hour, sooner, false),
		(STILL_LOOKING, hour, true),
		(sooner, hour, false),
	] {
		let mut partner = Partner::new().await;
		partner.action = ActionRow::query()
			.filter(|row| row.action_key.eq("seed-barbican-code"))
			.one(&partner.db)
			.await
			.unwrap();
		let rules = requirements(&partner.action).unwrap();
		let [app, shot] = [0, 1].map(|rule| rules[rule].id.to_string());
		let mut attempt = partner.attempt("walker@example.com").await;
		let now = Utc::now();
		Evidence::update()
			.filter(|row| row.attempt_id.eq(attempt.id))
			.set(|row| row.requirement_key, shot)
			.set(|row| row.kind, "photo")
			.set(|row| row.submitted_at, now - photo)
			.run(&partner.db)
			.await
			.unwrap();
		NewVerilyAppPullCheckRow {
			app_id: partner.app.id,
			attempt_id: attempt.id,
			requirement_id: app.clone(),
			status: "pending".into(),
			attempts: 1,
			calls: 1,
			last_status_code: None,
			failure: None,
			answer: None,
		}
		.insert(&partner.db)
		.await
		.unwrap();
		VerilyAppPullCheckRow::update()
			.filter(|row| row.attempt_id.eq(attempt.id))
			.set(|row| row.created_at, now - asked)
			.run(&partner.db)
			.await
			.unwrap();
		let (backend, no) = (&partner.backend.0, AppDecision::Rejected);
		let tx = partner.db.begin().await.unwrap();
		crate::serve::external::decide(&tx, backend, &mut attempt, &app, no, None)
			.await
			.unwrap();
		tx.commit().await.unwrap();
		assert_eq!(attempt.status, "rejected");
		let account = Account::get(&partner.db, attempt.participant_id)
			.await
			.unwrap();
		let due = account.results_email_at.is_some();
		assert_eq!(due, emailed, "asked {asked} ago, photo {photo} ago");
	}
}

#[tokio::test]
async fn an_app_hears_nothing_without_a_link_an_address_or_its_own_action() {
	let partner = Partner::new().await;
	let mut stranger = partner.attempt("stranger@example.com").await;
	partner.settle(&mut stranger).await;
	assert!(partner.events().await.is_empty());

	VerilyAppRow::update()
		.filter(|row| row.id.eq(partner.app.id))
		.set(|row| row.webhook_url, None::<String>)
		.run(&partner.db)
		.await
		.unwrap();
	let mut walker = partner.attempt("walker@example.com").await;
	partner.link(&walker).await;
	partner.settle(&mut walker).await;
	assert!(partner.events().await.is_empty());
}

#[tokio::test]
async fn an_unanswered_event_is_called_twelve_times_and_no_more() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	partner.settle(&mut attempt).await;
	let event = partner.events().await.remove(0);
	for number in 1..12 {
		assert!(partner.call(&event, number).await.is_err());
		let row = partner.events().await.remove(0);
		assert_eq!((row.status.as_str(), row.attempts), ("pending", number));
	}
	partner.call(&event, 12).await.unwrap();
	let row = partner.events().await.remove(0);
	assert_eq!((row.status.as_str(), row.attempts), ("failed", 12));
	partner.call(&event, 13).await.unwrap();
	assert_eq!(partner.events().await[0].attempts, 12);
}

#[tokio::test]
async fn permission_that_ends_while_an_event_waits_stops_it_without_a_call() {
	for revoke_app in [true, false] {
		let partner = Partner::new().await;
		let mut attempt = partner.attempt("walker@example.com").await;
		let mut link = partner.link(&attempt).await;
		partner.settle(&mut attempt).await;
		if revoke_app {
			VerilyAppRow::update()
				.filter(|row| row.id.eq(partner.app.id))
				.set(|row| row.active, false)
				.run(&partner.db)
				.await
				.unwrap();
		} else {
			// Linking again later is a new permission, with a new subject.
			link.delete(&partner.db).await.unwrap();
			NewVerilyAppLinkRow {
				app_id: partner.app.id,
				account_id: attempt.participant_id,
				external_user_id: "member-1".into(),
				subject: Some("vls_BBBBBBBBBBBBBBBBBBBBBB".into()),
			}
			.insert(&partner.db)
			.await
			.unwrap();
		}
		let event = partner.events().await.remove(0);
		let (result, sent) = partner.answered(&event, 1, Ok(200)).await;
		result.unwrap();
		assert_eq!(sent, Vec::<String>::new());
		// The reason names neither the person nor the App's server.
		let withheld = stands("failed", 0, None, Some("withheld"));
		assert_eq!(partner.stands().await, withheld);
	}
}

#[tokio::test]
async fn a_test_event_is_the_documented_one_and_gets_one_call_whatever_the_answer() {
	for (answer, outcome) in [
		(Ok(204), stands("delivered", 1, Some(204), None)),
		(Ok(503), stands("failed", 1, Some(503), None)),
		(Ok(302), stands("failed", 1, Some(302), None)),
		(Err("timeout"), stands("failed", 1, None, Some("timeout"))),
	] {
		let partner = Partner::new().await;
		let event = partner.test_event().await;
		let (result, sent) = partner.answered(&event, 1, answer).await;
		result.unwrap();
		let [sent] = sent.as_slice() else {
			panic!("{} calls", sent.len());
		};
		let (kind, body) = sent.split_once(' ').unwrap();
		assert_eq!(kind, "webhook.test");
		assert_eq!(
			serde_json::from_str::<Json>(body).unwrap(),
			json!({
				"id": crate::partner_http::webhook_event_id(event.id.uuid()),
				"type": "webhook.test",
				"createdAt": events::timestamp(event.created_at),
				"data": {},
			})
		);
		assert_eq!(partner.stands().await, outcome);
		let (result, sent) = partner.answered(&event, 2, Ok(200)).await;
		result.unwrap();
		assert_eq!(sent, Vec::<String>::new());
		assert_eq!(partner.stands().await, outcome);
	}
}

#[tokio::test]
async fn a_test_whose_call_was_cut_short_is_not_sent_again() {
	let partner = Partner::new().await;
	let event = partner.test_event().await;
	// The first worker stopped before it could say what came of the call.
	let (result, sent) = partner.answered(&event, 2, Ok(200)).await;
	result.unwrap();
	assert_eq!(sent, Vec::<String>::new());
	let lost = stands("failed", 1, None, Some("other"));
	assert_eq!(partner.stands().await, lost);
}

#[tokio::test]
async fn a_test_waiting_for_its_call_is_stopped_with_its_app() {
	for stopped in ["revoked", "held", "closed", "no address"] {
		let partner = Partner::new().await;
		let event = partner.test_event().await;
		let app = partner.app.id;
		let app = VerilyAppRow::update().filter(|row| row.id.eq(app));
		let db = &partner.db;
		match stopped {
			"revoked" => drop(app.set(|row| row.active, false).run(db).await.unwrap()),
			"no address" => {
				let none = None::<String>;
				app.set(|row| row.webhook_url, none).run(db).await.unwrap();
			}
			"closed" => {
				let account_id = partner.app.owner_id;
				let closure = NewAccountClosureRow { account_id };
				closure.insert(db).await.unwrap();
			}
			_ => {
				NewModerationCaseRow {
					reporter_id: partner.app.owner_id,
					owner_id: Some(partner.app.owner_id),
					target_kind: "app".into(),
					target_id: partner.app.id.to_string(),
					reason: "fraud".into(),
					holds_on_report: false,
					status: "held".into(),
					assigned_moderator_id: None,
					notes: None,
				}
				.insert(db)
				.await
				.unwrap();
			}
		}
		let (result, sent) = partner.answered(&event, 1, Ok(200)).await;
		result.unwrap();
		assert_eq!(sent, Vec::<String>::new(), "{stopped}");
		let withheld = stands("failed", 0, None, Some("withheld"));
		assert_eq!(partner.stands().await, withheld, "{stopped}");
	}
}

#[tokio::test]
async fn an_event_keeps_why_its_last_call_failed_until_the_app_answers() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	partner.settle(&mut attempt).await;
	let event = partner.events().await.remove(0);
	let calls = [
		(
			Err("tls_failed"),
			stands("pending", 1, None, Some("tls_failure")),
		),
		(Ok(500), stands("pending", 2, Some(500), None)),
		(
			Err("dns_failed"),
			stands("pending", 3, None, Some("host_not_public")),
		),
		(Ok(200), stands("delivered", 4, Some(200), None)),
	];
	for (number, (answer, outcome)) in (1..).zip(calls) {
		let (result, sent) = partner.answered(&event, number, answer).await;
		assert_eq!((result.is_ok(), sent.len()), (answer == Ok(200), 1));
		assert_eq!(partner.stands().await, outcome);
	}
}

#[tokio::test]
async fn a_fault_in_verilys_own_key_is_not_called_a_missing_secret() {
	let partner = Partner::new().await;
	let event = partner.test_event().await;
	let app = partner.app.id;
	VerilyAppRow::update()
		.filter(|row| row.id.eq(app))
		.set(|row| row.webhook_secret_version, 1)
		.set(|row| row.webhook_key_id, Some("b".repeat(64)))
		.run(&partner.db)
		.await
		.unwrap();
	let (result, sent) = partner.answered(&event, 1, Ok(200)).await;
	result.unwrap();
	assert_eq!(sent, Vec::<String>::new());
	let unavailable = stands("failed", 1, None, Some("unavailable"));
	assert_eq!(partner.stands().await, unavailable);
}

#[tokio::test]
async fn an_outcome_that_an_appeal_changed_is_not_sent_after_the_new_one() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	attempt.status = "rejected".into();
	attempt.rejection_code = Some("proof_rejected".into());
	attempt.save(&partner.db).await.unwrap();
	events::attempt_settled(&partner.db, &partner.action, &attempt)
		.await
		.unwrap();
	NewVerificationRequestRow {
		app_id: partner.app.id,
		kind: "photo".into(),
		checks_content: false,
		instructions: None,
		place_latitude: None,
		place_longitude: None,
		place_radius_meters: None,
		spoken_challenge: false,
		share_evidence: false,
		redirect_uri: "https://partner.example/done".into(),
		state: None,
		status: "completed".into(),
		participant_id: Some(attempt.participant_id),
		subject: Some(SUBJECT.into()),
		action_id: Some(partner.action.id),
		attempt_id: Some(attempt.id),
		accepted_at: Some(Utc::now()),
		code_hash: None,
		code_expires_at: None,
		code_used_at: None,
		completed_at: Some(Utc::now()),
		expires_at: Utc::now(),
	}
	.insert(&partner.db)
	.await
	.unwrap();
	let request = crate::schema::VerificationRequestRow::query()
		.one(&partner.db)
		.await
		.unwrap();
	for status in ["rejected", "verified"] {
		events::record(
			&partner.db,
			&partner.app,
			"verification_request.completed",
			&format!("{}:{status}", request.id),
			&json!({"request": request.id.to_string(), "status": status}),
		)
		.await
		.unwrap();
	}

	// The appeal is granted while the App isn't answering.
	attempt.status = "verified".into();
	attempt.verified_at = Some(Utc::now());
	attempt.save(&partner.db).await.unwrap();
	events::attempt_settled(&partner.db, &partner.action, &attempt)
		.await
		.unwrap();
	let queued = partner.events().await;
	assert_eq!(queued.len(), 4);
	for event in &queued {
		// Nothing answers here, so an event that may still go out fails.
		let sent = partner.call(event, 1).await.is_err();
		assert_eq!(sent, data(event)["status"] == "verified", "{event:?}");
	}
}

#[tokio::test]
async fn a_released_payout_is_reported_once_without_the_wallet() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	partner.settle(&mut attempt).await;
	let db = &partner.db;
	assert_eq!(events::report_released_payouts(db).await.unwrap(), 0);

	let mut payout = RewardPayoutRow::query().one(db).await.unwrap();
	payout.status = "released".into();
	payout.recipient_wallet = Some("wallet-address".into());
	payout.release_signature = Some("release-signature".into());
	payout.save(db).await.unwrap();
	assert_eq!(events::report_released_payouts(db).await.unwrap(), 1);
	assert_eq!(events::report_released_payouts(db).await.unwrap(), 0);

	let events = partner.events().await;
	assert_eq!(events.len(), 2);
	assert_eq!(events[1].event_type, "payout.released");
	let pool = RewardPoolRow::query()
		.filter(|row| row.id.eq(payout.pool_id))
		.one(db)
		.await
		.unwrap();
	assert_eq!(
		data(&events[1]),
		json!({
			"payout": payout.id.to_string(),
			"attempt": attempt.id.to_string(),
			"action": partner.action.action_key,
			"subject": SUBJECT,
			"amountAtoms": payout.amount.to_string(),
			"mint": pool.mint,
			"releasedAt": events::timestamp(payout.updated_at),
		})
	);
}

#[tokio::test]
async fn an_app_linked_after_a_payout_does_not_hear_about_it() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.settle(&mut attempt).await;
	let db = &partner.db;
	let mut payout = RewardPayoutRow::query().one(db).await.unwrap();
	payout.status = "released".into();
	payout.save(db).await.unwrap();
	tokio::time::sleep(std::time::Duration::from_millis(5)).await;
	partner.link(&attempt).await;

	assert_eq!(events::report_released_payouts(db).await.unwrap(), 1);
	assert_eq!(partner.events().await.len(), 0);
	assert_eq!(events::report_released_payouts(db).await.unwrap(), 0);
}

#[tokio::test]
async fn each_event_gets_one_delivery_job_however_often_the_sweep_runs() {
	let partner = Partner::new().await;
	let mut attempt = partner.attempt("walker@example.com").await;
	partner.link(&attempt).await;
	partner.settle(&mut attempt).await;
	crate::jobs::link_jobs();
	let jobs = TestJobs::new(&partner.db);
	for _ in 0..3 {
		jobs.advance(std::time::Duration::from_mins(1)).await;
		jobs.run_jobs_until_idle().await;
	}
	let deliveries = leptoskit_rpc::server::jobs::JobRow::query()
		.filter(|job| job.name.eq("deliver_event"))
		.all(&partner.db)
		.await
		.unwrap();
	assert_eq!(deliveries.len(), 1);
	assert_eq!(deliveries[0].queue, events::QUEUE);
	assert_eq!(deliveries[0].max_attempts, 12);
	let others = leptoskit_rpc::server::jobs::JobRow::query()
		.filter(|job| job.name.ne("deliver_event"))
		.all(&partner.db)
		.await
		.unwrap();
	assert!(!others.is_empty());
	assert!(
		others
			.iter()
			.all(|job| job.priority > deliveries[0].priority),
		"a line of events must never hide other work"
	);

	// An event whose job was lost does not wait forever.
	partner
		.db
		.run_script(
			"UPDATE verily_app_webhook_deliveries SET created_at = '2026-01-01T00:00:00.000Z'",
		)
		.await
		.unwrap();
	jobs.advance(std::time::Duration::from_mins(1)).await;
	jobs.run_jobs_until_idle().await;
	assert_eq!(partner.events().await[0].status, "failed");
}
