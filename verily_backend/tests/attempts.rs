//! Doing an action: attempts, capture windows, spoken words, proof, and the
//! server's decision, called the way the capture screen calls them.

#![allow(
	clippy::assert_is_empty,
	clippy::too_many_lines,
	clippy::similar_names,
	reason = "tests read best as one story per scenario"
)]

mod support;

use support::*;
use verily_api::ActionFilter;
use verily_api::AttemptStatus;
use verily_api::DraftInput;
use verily_api::PhoneMotion;
use verily_api::ProofKind;
use verily_api::ProofRule;
use verily_app::ops::BeginAttempt;
use verily_app::ops::BeginCapture;
use verily_app::ops::CompleteAttempt;
use verily_app::ops::GetAction;
use verily_app::ops::IssueSpokenChallenge;
use verily_app::ops::ListAvailableActions;
use verily_app::ops::ListMyAttempts;
use verily_app::ops::PublishAction;
use verily_app::ops::SaveAction;
use verily_app::ops::SubmitAttestation;
use verily_app::ops::SubmitLiveProof;
use verily_app::ops::SubmitMotionProof;
use verily_verification::motion;
use verily_verification::spoken::SPOKEN_CHALLENGE_WORDS;

/// The seeded action whose title contains `needle`, and its proofs.
async fn seeded(world: &World, who: &Person, needle: &str) -> verily_api::ActionDetail {
	let cards = world
		.call(
			&who.identity,
			ListAvailableActions {
				filter: ActionFilter::All,
				latitude: None,
				longitude: None,
			},
		)
		.await
		.unwrap();
	let card = cards
		.into_iter()
		.find(|card| card.title.contains(needle))
		.unwrap();
	world
		.call(&who.identity, GetAction { action_id: card.id })
		.await
		.unwrap()
}

fn proof_of(detail: &verily_api::ActionDetail, kind: ProofKind) -> String {
	detail
		.proofs
		.iter()
		.find(|proof| proof.kind == kind)
		.unwrap()
		.id
		.clone()
}

async fn capture(world: &World, who: &Person, attempt: &str, requirement: &str, byte: u8) {
	world
		.call(
			&who.identity,
			BeginCapture {
				attempt_id: attempt.to_owned(),
				requirement_id: requirement.to_owned(),
			},
		)
		.await
		.unwrap();
	let receipt = world
		.call(
			&who.identity,
			SubmitLiveProof {
				attempt_id: attempt.to_owned(),
				requirement_id: requirement.to_owned(),
				digest_hex: digest(byte),
			},
		)
		.await
		.unwrap();
	assert!(receipt.stored);
}

#[tokio::test]
async fn nobody_signed_out_starts_or_sends_anything() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let nobody = world.anonymous();
	let attempt_id = opened.attempt_id.clone();
	let requirement_id = opened.requirement_id.clone();
	assert_unauthorized(world.call(&nobody, ListMyAttempts {}).await);
	assert_unauthorized(
		world
			.call(
				&nobody,
				BeginAttempt {
					action_id: river.id.clone(),
				},
			)
			.await,
	);
	assert_unauthorized(
		world
			.call(
				&nobody,
				BeginCapture {
					attempt_id: attempt_id.clone(),
					requirement_id: requirement_id.clone(),
				},
			)
			.await,
	);
	assert_unauthorized(
		world
			.call(
				&nobody,
				IssueSpokenChallenge {
					attempt_id: attempt_id.clone(),
					requirement_id: requirement_id.clone(),
				},
			)
			.await,
	);
	assert_unauthorized(
		world
			.call(
				&nobody,
				SubmitLiveProof {
					attempt_id: attempt_id.clone(),
					requirement_id,
					digest_hex: digest(1),
				},
			)
			.await,
	);
	assert_unauthorized(
		world
			.call(
				&nobody,
				SubmitAttestation {
					attempt_id: attempt_id.clone(),
					requirement_id: opened.requirement_id.clone(),
					challenge: String::new(),
					digest_hex: digest(1),
				},
			)
			.await,
	);
	assert_unauthorized(world.call(&nobody, CompleteAttempt { attempt_id }).await);
}

#[tokio::test]
async fn an_attempt_is_opened_once_per_period() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let first = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let again = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(first, again);
	assert!(
		river
			.proofs
			.iter()
			.any(|proof| proof.id == first.requirement_id)
	);
	let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(mine.len(), 1);
	assert_eq!(mine[0].status, AttemptStatus::CollectingEvidence);
	assert_eq!(mine[0].action_title, river.title);
	assert_eq!(mine[0].action_id.as_ref(), Some(&river.id));
	let started = mine[0].started_at.as_deref().unwrap();
	assert!(chrono::DateTime::parse_from_rfc3339(started).is_ok());

	assert_not_found(
		world
			.call(
				&ada.identity,
				BeginAttempt {
					action_id: uuid::Uuid::new_v4().to_string(),
				},
			)
			.await,
	);
}

#[tokio::test]
async fn someone_elses_attempt_is_not_found() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let eve = world.person("eve@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	capture(&world, &ada, &opened.attempt_id, &photo, 1).await;

	let attempt_id = opened.attempt_id.clone();
	assert_not_found(
		world
			.call(
				&eve.identity,
				BeginCapture {
					attempt_id: attempt_id.clone(),
					requirement_id: photo.clone(),
				},
			)
			.await,
	);
	assert_not_found(
		world
			.call(
				&eve.identity,
				SubmitLiveProof {
					attempt_id: attempt_id.clone(),
					requirement_id: photo.clone(),
					digest_hex: digest(2),
				},
			)
			.await,
	);
	assert_not_found(
		world
			.call(
				&eve.identity,
				SubmitAttestation {
					attempt_id: attempt_id.clone(),
					requirement_id: photo.clone(),
					challenge: String::new(),
					digest_hex: digest(1),
				},
			)
			.await,
	);
	assert_not_found(
		world
			.call(
				&eve.identity,
				CompleteAttempt {
					attempt_id: attempt_id.clone(),
				},
			)
			.await,
	);
	assert!(
		world
			.call(&eve.identity, ListMyAttempts {})
			.await
			.unwrap()
			.is_empty()
	);
}

#[tokio::test]
async fn proof_needs_an_open_window_and_is_pinned_to_its_digest() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let attempt_id = opened.attempt_id.clone();
	let submit = |byte: u8| SubmitLiveProof {
		attempt_id: attempt_id.clone(),
		requirement_id: photo.clone(),
		digest_hex: digest(byte),
	};

	// No window, no proof: a capture the server did not open is refused.
	assert_invalid(
		world.call(&ada.identity, submit(1)).await,
		"captureWindowClosed",
	);

	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(window.attempt_id, attempt_id);
	assert_eq!(window.requirement_id, photo);
	assert_eq!(window.challenge.len(), 43, "32 bytes, unpadded base64url");
	assert!(window.spoken_word.is_none(), "a photo has no spoken word");
	assert_eq!(window.kind, ProofKind::Photo);

	for bad in ["", "zz", &"g".repeat(64), &digest(1)[..63]] {
		assert_invalid(
			world
				.call(
					&ada.identity,
					SubmitLiveProof {
						attempt_id: attempt_id.clone(),
						requirement_id: photo.clone(),
						digest_hex: bad.to_owned(),
					},
				)
				.await,
			"invalidDigest",
		);
	}

	let stored = world.call(&ada.identity, submit(1)).await.unwrap();
	assert_eq!(stored.digest_hex, digest(1));
	// The same capture again is the same proof.
	assert!(world.call(&ada.identity, submit(1)).await.unwrap().stored);
	// Uppercase and padding do not make it another digest.
	let same = world
		.call(
			&ada.identity,
			SubmitLiveProof {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
				digest_hex: format!(" {} ", digest(1).to_uppercase()),
			},
		)
		.await
		.unwrap();
	assert_eq!(same.digest_hex, digest(1));
	// Another capture never replaces the pinned one, and starting again hands
	// back its own window instead of opening one.
	let again = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(again.challenge, window.challenge);
	assert_eq!(again.stored.unwrap().digest_hex, digest(1));
	assert_conflict(
		world.call(&ada.identity, submit(2)).await,
		"proofAlreadySubmitted",
	);

	// The attested digest is checked against the pinned one.
	let bound = world
		.call(
			&ada.identity,
			SubmitAttestation {
				attempt_id: attempt_id.clone(),
				requirement_id: photo.clone(),
				challenge: window.challenge.clone(),
				digest_hex: digest(1),
			},
		)
		.await
		.unwrap();
	assert!(bound.bound);
	for other in [digest(2), "not hex".to_owned()] {
		let unbound = world
			.call(
				&ada.identity,
				SubmitAttestation {
					attempt_id: attempt_id.clone(),
					requirement_id: photo.clone(),
					challenge: window.challenge.clone(),
					digest_hex: other,
				},
			)
			.await
			.unwrap();
		assert!(!unbound.bound);
	}

	// A requirement of another action is not this attempt's.
	let squats = seeded(&world, &ada, "squats").await;
	assert_not_found(
		world
			.call(
				&ada.identity,
				BeginCapture {
					attempt_id: attempt_id.clone(),
					requirement_id: squats.proofs[0].id.clone(),
				},
			)
			.await,
	);
}

#[tokio::test]
async fn capture_windows_are_rationed() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let photo = proof_of(&river, ProofKind::Photo);
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let open = || BeginCapture {
		attempt_id: opened.attempt_id.clone(),
		requirement_id: photo.clone(),
	};
	let mut challenges = std::collections::HashSet::new();
	for _ in 0..10 {
		challenges.insert(world.call(&ada.identity, open()).await.unwrap().challenge);
	}
	assert_eq!(challenges.len(), 10, "every window gets a fresh challenge");
	assert_conflict(world.call(&ada.identity, open()).await, "tooManyCaptures");
}

#[tokio::test]
async fn video_coaching_uses_the_stored_rule_even_when_the_title_says_squats() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let db = world
		.db
		.system("configure a video movement on a seeded requirement");
	let mut action = verily_backend::ActionRow::query()
		.filter(|row| row.action_key.eq("seed-hyde-park-squats"))
		.one(&db)
		.await
		.unwrap();
	let mut stored: serde_json::Value = serde_json::from_str(&action.requirements_json).unwrap();
	stored[0]["draft"]["movementKind"] = serde_json::json!("footballKickUps");
	stored[0]["draft"]["targetRepetitions"] = serde_json::json!(7);
	action.requirements_json = stored.to_string();
	action.save(&db).await.unwrap();
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: action.id.to_string(),
			},
		)
		.await
		.unwrap();
	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: opened.attempt_id,
				requirement_id: opened.requirement_id,
			},
		)
		.await
		.unwrap();
	assert_eq!(window.kind, ProofKind::Video);
	assert_eq!(window.movement_kind.as_deref(), Some("footballKickUps"));
	assert_eq!(window.target_repetitions, Some(7));
	assert_eq!((window.motion, window.motion_rule), (None, None));
}

/// A phone that turns `speed` radians per second for three seconds.
fn turning(speed: f64) -> Vec<motion::MotionSample> {
	(0..=60)
		.map(|step| motion::MotionSample {
			elapsed_microseconds: step * 50_000,
			gyroscope_x: 0.0,
			gyroscope_y: 0.0,
			gyroscope_z: speed,
			acceleration_x: 0.0,
			acceleration_y: 0.0,
			acceleration_z: 9.81,
		})
		.collect()
}

#[tokio::test]
async fn the_phone_can_check_a_movement_and_the_server_still_decides() {
	let world = world().await;
	let owner = world.person("owner@example.com").await;
	let draft = DraftInput {
		title: "Spin your phone".into(),
		summary: "Turn your phone around twice.".into(),
		place_name: "Anywhere".into(),
		proofs: vec![ProofKind::Movement],
		proof_rules: vec![ProofRule::new(
			ProofKind::Movement,
			"Spin",
			"Turn your phone around twice.",
		)],
		motion: Some(PhoneMotion::Rotation { repetitions: 2 }),
		..DraftInput::blank()
	};
	let action_id = world
		.call(&owner.identity, SaveAction { draft })
		.await
		.unwrap()
		.id;
	world
		.call(
			&owner.identity,
			PublishAction {
				action_id: action_id.clone(),
				revision: 1,
				with_reward: false,
			},
		)
		.await
		.unwrap();
	for (email, speed, counts) in [
		("ada@example.com", std::f64::consts::TAU, true),
		("bea@example.com", std::f64::consts::FRAC_PI_2, false),
	] {
		let person = world.person(email).await;
		let begin = BeginAttempt {
			action_id: action_id.clone(),
		};
		let opened = world.call(&person.identity, begin).await.unwrap();
		let capture = BeginCapture {
			attempt_id: opened.attempt_id.clone(),
			requirement_id: opened.requirement_id.clone(),
		};
		let window = world.call(&person.identity, capture).await.unwrap();
		let trace = turning(speed);
		let checked = motion::analyze(&trace, &window.motion_rule.unwrap()).unwrap();
		assert_eq!(checked.accepted, counts, "{}", checked.reason_code);

		// An app that sends a wrong movement anyway gets the same answer.
		let proof = SubmitMotionProof {
			attempt_id: opened.attempt_id.clone(),
			requirement_id: opened.requirement_id,
			trace_json: motion::canonical_motion_trace_json(&trace).unwrap(),
		};
		world.call(&person.identity, proof).await.unwrap();
		let complete = CompleteAttempt {
			attempt_id: opened.attempt_id,
		};
		let outcome = world.call(&person.identity, complete).await.unwrap();
		let expected = if counts {
			AttemptStatus::Verified
		} else {
			AttemptStatus::Rejected
		};
		assert_eq!(outcome.status, expected);
	}
}

#[tokio::test]
async fn a_window_says_how_long_its_recording_may_run() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let db = world
		.db
		.system("change the lengths of a seeded requirement");
	let mut action = verily_backend::ActionRow::query()
		.filter(|row| row.action_key.eq("seed-hyde-park-squats"))
		.one(&db)
		.await
		.unwrap();
	let river = seeded(&world, &ada, "Westminster").await;
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: action.id.to_string(),
			},
		)
		.await
		.unwrap();
	for (stored, expected) in [
		((Some(90), Some(240)), (90, 240)),
		((Some(5), None), (5, 300)),
		// Written before the editor checked them.
		((None, Some(900)), (1, 300)),
		((Some(20), Some(10)), (20, 20)),
	] {
		let mut rule: serde_json::Value = serde_json::from_str(&action.requirements_json).unwrap();
		rule[0]["draft"]["minDurationSeconds"] = serde_json::json!(stored.0);
		rule[0]["draft"]["maxDurationSeconds"] = serde_json::json!(stored.1);
		action.requirements_json = rule.to_string();
		action.save(&db).await.unwrap();
		let window = world
			.call(
				&ada.identity,
				BeginCapture {
					attempt_id: opened.attempt_id.clone(),
					requirement_id: opened.requirement_id.clone(),
				},
			)
			.await
			.unwrap();
		assert_eq!(window.kind, ProofKind::Video);
		let limits = window.recording.unwrap();
		assert_eq!((limits.min_seconds, limits.max_seconds), expected);
	}

	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: opened.attempt_id,
				requirement_id: proof_of(&river, ProofKind::Photo),
			},
		)
		.await
		.unwrap();
	assert_eq!(window.recording, None);
}

#[tokio::test]
async fn the_spoken_word_comes_from_the_server_list_and_stays_put() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let squats = seeded(&world, &ada, "squats").await;
	let video = proof_of(&squats, ProofKind::Video);
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: squats.id.clone(),
			},
		)
		.await
		.unwrap();
	let ask = || IssueSpokenChallenge {
		attempt_id: opened.attempt_id.clone(),
		requirement_id: video.clone(),
	};

	// The screen reads it as it opens, and again on a refetch: one word.
	let word = world
		.call(&ada.identity, ask())
		.await
		.unwrap()
		.unwrap()
		.word;
	assert!(SPOKEN_CHALLENGE_WORDS.contains(&word.as_str()));
	let again = world.call(&ada.identity, ask()).await.unwrap().unwrap();
	assert_eq!(again.word, word);

	// Proof without a window is still refused; the window carries the word.
	let window = world
		.call(
			&ada.identity,
			BeginCapture {
				attempt_id: opened.attempt_id.clone(),
				requirement_id: video.clone(),
			},
		)
		.await
		.unwrap();
	assert_eq!(window.spoken_word.as_deref(), Some(word.as_str()));
	assert_eq!(
		(window.movement_kind, window.target_repetitions),
		(None, None)
	);
	// A new preview after recording started cannot replace the recorded word.
	let db = world.db.system("simulate a later spoken challenge");
	let mut challenge = verily_backend::schema::SpokenChallengeRow::query()
		.one(&db)
		.await
		.unwrap();
	let original = challenge.issued_at;
	challenge.issued_at = chrono::Utc::now() + chrono::Duration::seconds(1);
	challenge.save(&db).await.unwrap();
	assert_invalid(
		world
			.call(
				&ada.identity,
				SubmitLiveProof {
					attempt_id: opened.attempt_id.clone(),
					requirement_id: video.clone(),
					digest_hex: digest(7),
				},
			)
			.await,
		"spokenChallengeMissing",
	);
	challenge.issued_at = original;
	challenge.save(&db).await.unwrap();
	world
		.call(
			&ada.identity,
			SubmitLiveProof {
				attempt_id: opened.attempt_id.clone(),
				requirement_id: video.clone(),
				digest_hex: digest(7),
			},
		)
		.await
		.unwrap();
	// Bound to the proof, the word does not change.
	let again = world.call(&ada.identity, ask()).await.unwrap().unwrap();
	assert_eq!(again.word, word);

	// A photo has no word, and someone else's attempt has none for them.
	let river = seeded(&world, &ada, "Westminster").await;
	let river_attempt = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let river_word = world
		.call(
			&ada.identity,
			IssueSpokenChallenge {
				attempt_id: river_attempt.attempt_id,
				requirement_id: proof_of(&river, ProofKind::Photo),
			},
		)
		.await
		.unwrap();
	assert_eq!(river_word, None);
	let eve = world.person("eve@example.com").await;
	assert_not_found(world.call(&eve.identity, ask()).await);
}

#[tokio::test]
async fn completing_never_passes_proof_a_person_has_not_seen() {
	let world = world().await;
	world.seed().await;
	let ada = world.person("ada@example.com").await;
	let river = seeded(&world, &ada, "Westminster").await;
	let opened = world
		.call(
			&ada.identity,
			BeginAttempt {
				action_id: river.id.clone(),
			},
		)
		.await
		.unwrap();
	let complete = || CompleteAttempt {
		attempt_id: opened.attempt_id.clone(),
	};

	let first = world.call(&ada.identity, complete()).await.unwrap();
	assert_eq!(first.status, AttemptStatus::CollectingEvidence);
	assert_eq!(opened.requirement_id, proof_of(&river, ProofKind::Photo));
	assert_eq!(
		first.next_requirement_id.as_ref(),
		Some(&opened.requirement_id)
	);
	capture(&world, &ada, &opened.attempt_id, &opened.requirement_id, 1).await;

	let partial = world.call(&ada.identity, complete()).await.unwrap();
	assert_eq!(partial.status, AttemptStatus::CollectingEvidence);
	let next = partial.next_requirement_id.expect("missing location proof");
	assert_eq!(next, proof_of(&river, ProofKind::Presence));
	// The continuation identifies the next proof but grants no capture window.
	assert_invalid(
		world
			.call(
				&ada.identity,
				SubmitLiveProof {
					attempt_id: opened.attempt_id.clone(),
					requirement_id: next.clone(),
					digest_hex: digest(2),
				},
			)
			.await,
		"captureWindowClosed",
	);
	capture(&world, &ada, &opened.attempt_id, &next, 2).await;

	// Every proof is in. The manual-review verifier sends it to a person.
	let outcome = world.call(&ada.identity, complete()).await.unwrap();
	assert_eq!(outcome.status, AttemptStatus::PendingReview);
	assert_eq!(outcome.next_requirement_id, None);
	assert_eq!(
		world.call(&ada.identity, complete()).await.unwrap(),
		outcome
	);
	let mine = world.call(&ada.identity, ListMyAttempts {}).await.unwrap();
	assert_eq!(mine[0].status, AttemptStatus::PendingReview);

	// The attempt takes no more proof once it is decided.
	assert_invalid(
		world
			.call(
				&ada.identity,
				BeginCapture {
					attempt_id: opened.attempt_id.clone(),
					requirement_id: proof_of(&river, ProofKind::Photo),
				},
			)
			.await,
		"attemptClosed",
	);
}
