//! The proof an appeal is about, on the card where someone decides it.

use std::time::Duration;

use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::QueryFilter;
use leptoskit::query::QueryHandle;
use leptoskit::query::QueryScope;
use leptoskit::query::now_ms;
use leptoskit::query::use_query;
use leptoskit::query::use_query_client;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::call;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::measured;
use crate::model::AppealProof;
use crate::ops::GetAppealProof;
use crate::proof_media::Inspection;
use crate::proof_media::LINKS_FRESH;
use crate::proof_media::Recording;
use crate::proof_media::given;
use crate::proof_media::is_missing;
use crate::proof_media::kind_name;
use crate::proof_media::media_tag;
use crate::proof_media::media_view;
use crate::proof_media::mounted_page;
use crate::proof_media::newest;
use crate::proof_media::said;
use crate::state::Store;
use crate::theme;

// What was looked at belongs to this response, even if a later one returns the
// same recording and deadline.
#[derive(Clone)]
struct Answer {
	proofs: Vec<AppealProof>,
	inspections: Store,
}

impl Answer {
	fn inspection(&self, proof: &AppealProof) -> RwSignal<Inspection> {
		self.inspections.signal(&proof.id, Inspection::default)
	}

	fn recordings(self) -> Vec<Recording> {
		let recording = |proof: &AppealProof| {
			let (url, until) = link(proof)?;
			Some(Recording {
				id: proof.id.clone(),
				url: url.to_owned(),
				until,
				inspection: self.inspection(proof),
			})
		};
		self.proofs.iter().filter_map(recording).collect()
	}
}

// Keep bearer links out of server-rendered HTML and persisted query snapshots.
fn private_proof() -> QueryScope<String, Option<Answer>, FnError> {
	QueryScope::new(|appeal_id: String| async move {
		said(
			call(GetAppealProof { appeal_id })
				.await
				.map(|proofs| Answer {
					proofs,
					inspections: Store::default(),
				}),
		)
	})
	.with_name("appeal.proof")
	// A browser draws the card, and so asks for this, again after every letter of
	// what they write.
	.with_stale_time(LINKS_FRESH)
	.with_gc_time(Duration::ZERO)
}

/// Answers for an appeal whose proof has no recording, so that it can be
/// decided at once.
#[cfg(test)]
pub(crate) fn answer_without_recordings(client: &leptoskit::query::QueryClient, appeal_id: &str) {
	let answer = Answer {
		proofs: Vec::new(),
		inspections: Store::default(),
	};
	client.set_query_data(&private_proof(), appeal_id.to_owned(), Some(answer));
}

/// The proof of one appeal, and how much of it this person has looked at.
#[derive(Clone)]
pub(crate) struct Appealed {
	appeal_id: String,
	query: QueryHandle<Option<Answer>, FnError>,
	mounted: RwSignal<bool>,
}

pub(crate) fn use_appealed(appeal_id: &str) -> Appealed {
	let id = appeal_id.to_owned();
	Appealed {
		appeal_id: appeal_id.to_owned(),
		query: use_query(private_proof(), move || id.clone()),
		mounted: mounted_page(&format!("appeal.{appeal_id}.mounted")),
	}
}

fn deadline(proof: &AppealProof) -> Option<u64> {
	proof
		.media_expires_at_ms
		.and_then(|ms| u64::try_from(ms).ok())
}

fn link(proof: &AppealProof) -> Option<(&str, u64)> {
	proof
		.media_review_url
		.as_deref()
		.filter(|url| !url.is_empty())
		.zip(deadline(proof))
}

impl Appealed {
	/// Accepting means that the recording shows what it should, so it waits
	/// until every recording was opened.
	pub fn can_accept(&self) -> bool {
		self.each_recording(|_, seen| seen)
	}

	/// Turning it down needs the same look, unless the recording is gone.
	pub fn can_reject(&self) -> bool {
		self.each_recording(|proof, seen| seen || link(proof).is_none())
	}

	/// Whether neither is possible before they look at a recording.
	pub fn waits_for_a_look(&self) -> bool {
		given(self.query).is_some() && !self.can_reject()
	}

	fn each_recording(&self, enough: impl Fn(&AppealProof, bool) -> bool) -> bool {
		given(self.query).is_some_and(|answer| {
			answer
				.proofs
				.iter()
				.filter(|proof| media_tag(proof.kind).is_some())
				.all(|proof| {
					let seen = answer.inspection(proof).get();
					enough(proof, seen.permits(deadline(proof), now_ms()))
				})
		})
	}

	fn reload(&self) -> impl Fn() + Clone + Send + Sync + 'static {
		let client = use_query_client();
		let id = self.appeal_id.clone();
		move || drop(client.reset_queries(QueryFilter::key(&private_proof(), &id)))
	}

	fn newest(&self) -> impl AsyncFn(String) -> Option<Recording> + Clone + Send + Sync + 'static {
		let client = use_query_client();
		let appeal = self.appeal_id.clone();
		async move |id: String| {
			newest(&client, &private_proof(), &appeal, Answer::recordings, &id).await
		}
	}

	pub fn view(&self) -> Element {
		let l10n = use_l10n();
		let (query, mounted) = (self.query, self.mounted);
		let (retry, again, newest) = (self.reload(), self.reload(), self.newest());
		View()
			.test_id("appeal-proof")
			.class(theme::STACK)
			.child(Show(
				move || query.is_loading(),
				move || chrome::Loading(l10n.review_media_loading()),
			))
			.child(Show(
				move || is_missing(query),
				move || {
					chrome::Failed(
						l10n.appeals_proof_failed_title(),
						l10n.dialog_retry(),
						retry.clone(),
					)
				},
			))
			.child(Show(
				move || given(query).is_some(),
				move || {
					let answer = given(query);
					View()
						.class(theme::STACK)
						.children(answer.iter().flat_map(|answer| {
							answer.proofs.iter().map(|proof| {
								one(
									proof,
									answer.inspection(proof),
									mounted,
									newest.clone(),
									again.clone(),
								)
							})
						}))
				},
			))
	}
}

fn one(
	proof: &AppealProof,
	inspection: RwSignal<Inspection>,
	mounted: RwSignal<bool>,
	newest: impl AsyncFn(String) -> Option<Recording> + Clone + Send + Sync + 'static,
	reload: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let kind = kind_name(proof.kind);
	let measured = measured::sentences(proof.kind, proof.measured.as_ref());
	View()
		.class("flex flex-col gap-1")
		.child(chrome::Label(
			l10n.appeals_requirement(&proof.requirement, kind),
		))
		.child(chrome::Body(proof.instructions.clone()))
		.children(
			proof
				.spoken_word
				.as_deref()
				.map(|word| chrome::Label(l10n.review_listen_for(word))),
		)
		.children(
			Fragment::new()
				.with((!measured.is_empty()).then(|| chrome::Label(l10n.review_measured_title()))),
		)
		.children(measured.into_iter().map(chrome::Body))
		.children(media_tag(proof.kind).map(|_| {
			media_view(
				(&proof.id, proof.kind),
				link(proof).map(|(_, until)| until),
				kind,
				inspection,
				mounted,
				newest,
				reload,
			)
		}))
}

#[cfg(test)]
pub(crate) mod tests {
	use std::time::Duration;

	use leptoskit::native::Role as AriaRole;
	use leptoskit::prelude::GetUntracked;
	use leptoskit::prelude::Set;
	use leptoskit::query::QueryClient;
	use leptoskit::reactive::Owner;
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::model::AppealItem;
	use crate::model::AppealStatus;
	use crate::model::ProofKind;
	use crate::ops::ListMyAppeals;
	use crate::ops::ListReviewAppeals;
	use crate::partner_test::Visit;
	use crate::proof_media::LINKS_WORK;
	use crate::proof_media::Player;
	use crate::proof_media::heard;
	use crate::proof_media::tests::Link;
	use crate::proof_media::tests::links;
	use crate::proof_media::tests::server;
	use crate::routes::Route;
	use crate::state::query_scope;

	fn proof(kind: ProofKind, linked: bool) -> AppealProof {
		AppealProof {
			id: "proof".into(),
			kind,
			requirement: "The market".into(),
			instructions: "Say the word beside the stalls.".into(),
			spoken_word: Some("lantern".into()),
			measured: None,
			media_review_url: linked
				.then(|| "https://example.invalid/?versionId=private-version".into()),
			media_expires_at_ms: linked.then_some(i64::MAX),
		}
	}

	/// The page of whoever decides about this one appeal.
	fn one_waits(client: &QueryClient, id: &str, accept_blocked: bool) {
		let waiting = AppealItem {
			id: id.into(),
			attempt_id: "attempt".into(),
			action_title: "Say hello at the book market".into(),
			reason: "The word is right at the end.".into(),
			status: AppealStatus::Pending,
			resolution_note: None,
			accept_blocked,
			reviewer_can_accept: false,
			sent_at_unix: None,
			proof_until_unix: None,
			reward_label: None,
			more_follow: false,
		};
		client.set_query_data(
			&query_scope::<ListReviewAppeals>(),
			ListReviewAppeals { after: None }.into(),
			vec![waiting],
		);
		client.set_query_data(
			&query_scope::<ListMyAppeals>(),
			ListMyAppeals {}.into(),
			Vec::new(),
		);
	}

	/// That page, for an appeal about two recordings.
	fn one_with_two_waits(client: &QueryClient, id: &str) {
		fn answer(links: Vec<Link>) -> Answer {
			let proofs = links.into_iter().map(|(id, url, until)| AppealProof {
				id: id.into(),
				media_review_url: url,
				media_expires_at_ms: until,
				..proof(ProofKind::Video, true)
			});
			Answer {
				proofs: proofs.collect(),
				inspections: Store::default(),
			}
		}
		one_waits(client, id, true);
		let server = server(&private_proof(), answer);
		client.set_query_data(&server, id.to_owned(), Some(answer(links())));
	}

	pub(crate) fn open_with_two() -> Visit {
		Visit::open(Route::Appeals, |client| {
			one_with_two_waits(client, "appeal")
		})
	}

	pub(crate) fn known(client: &QueryClient) -> Vec<Recording> {
		let answer = client.get_query_data(&private_proof(), &"appeal".to_owned());
		answer.flatten().map(Answer::recordings).unwrap_or_default()
	}

	fn page(proof: AppealProof, seen: Inspection, note: &str) -> WidgetTester {
		page_with(vec![(proof, seen)], note).0
	}

	/// The appeals page as a creator opens it, with one appeal to decide, and
	/// how far they got with each recording.
	fn page_with(
		proofs: Vec<(AppealProof, Inspection)>,
		note: &str,
	) -> (WidgetTester, Vec<RwSignal<Inspection>>) {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		let state = ScreenState::new();
		let note = note.to_owned();
		let inspections = owner.with(|| {
			shared.provide();
			let client = use_query_client();
			// The server refuses to accept when two proofs were rejected.
			one_waits(&client, "appeal", proofs.len() > 1);
			let (proofs, seen): (Vec<_>, Vec<_>) = proofs.into_iter().unzip();
			let answer = Answer {
				proofs,
				inspections: Store::default(),
			};
			let inspections: Vec<_> = answer
				.proofs
				.iter()
				.zip(seen)
				.map(|(proof, seen)| {
					let inspection = answer.inspection(proof);
					inspection.set(seen);
					inspection
				})
				.collect();
			client.set_query_data(&private_proof(), "appeal".to_owned(), Some(answer));
			// A bearer link never reaches a page the server renders.
			let kept = serde_json::to_string(&client.dehydrate()).unwrap();
			assert!(!kept.contains("private-version"));
			inspections
		});
		let tester = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					shared.provide();
					state.provide();
					crate::state::remember("appeal.appeal.note", || note.clone());
					state.build(crate::routes::appeals::Page)
				})
			},
			390.0,
			1600.0,
		)
		.unwrap();
		(tester, inspections)
	}

	fn enabled(ui: &WidgetTester, label: &str) -> bool {
		let button = ui
			.find(&Finder::aria_role(AriaRole::Button, label))
			.unwrap();
		button.props.enabled != Some(false)
	}

	#[test]
	fn whoever_decides_sees_what_was_asked_and_what_to_listen_for() {
		let ui = page(proof(ProofKind::Audio, true), Inspection::default(), "");
		for text in [
			"Say hello at the book market",
			"The word is right at the end.",
			"The market · Audio proof",
			"Say the word beside the stalls.",
			"Listen for “lantern”",
			"Accepting counts the proof as verified.",
			"Rejecting keeps the original decision.",
		] {
			assert!(
				ui.find(&Finder::text(text)).is_ok(),
				"{text}: {}",
				ui.tree()
			);
		}
		assert!(!ui.tree().contains("private-version"));
		assert!(!ui.semantics().contains("private-version"));
	}

	const SAY_WHY: &str = "You can decide once you've said why, in a sentence. They'll read it.";
	const LOOK_AND_SAY_WHY: &str = "You can decide once you've looked at the proof and said why, in a sentence. They'll read your answer.";

	#[test]
	fn a_decision_waits_for_the_recording_and_an_answer() {
		let viewed = Inspection::seen(i64::MAX as u64);
		for (kind, linked, seen, note, accept, reject) in [
			(ProofKind::Audio, true, viewed, "It's there.", true, true),
			(ProofKind::Audio, true, viewed, "  ", false, false),
			(
				ProofKind::Audio,
				true,
				Inspection::default(),
				"No.",
				false,
				false,
			),
			(
				ProofKind::Audio,
				true,
				Player::Failed.into(),
				"No.",
				false,
				false,
			),
			// Once the original is deleted, nobody can say that it was right.
			(
				ProofKind::Audio,
				false,
				Inspection::default(),
				"No.",
				false,
				true,
			),
			(
				ProofKind::Presence,
				false,
				Inspection::default(),
				"Yes.",
				true,
				true,
			),
		] {
			let ui = page(proof(kind, linked), seen, note);
			assert_eq!(enabled(&ui, "Accept"), accept, "{kind:?} {seen:?} {note}");
			assert_eq!(enabled(&ui, "Reject"), reject, "{kind:?} {seen:?} {note}");
			let look = linked && seen != viewed;
			for (hint, shown) in [(SAY_WHY, !look), (LOOK_AND_SAY_WHY, look)] {
				let found = ui.find(&Finder::text(hint)).is_ok();
				assert_eq!(found, shown, "{kind:?} {seen:?}: {hint}");
			}
		}
	}

	#[test]
	fn the_proof_is_read_again_only_ten_seconds_before_its_links_run_out() {
		crate::test_runtime::set_clock(1_767_225_600_000);
		let owner = Owner::new();
		let shared = crate::Shared::new();
		owner.with(|| {
			shared.provide();
			answer_without_recordings(&use_query_client(), "appeal");
			use_appealed("appeal");
		});
		for (later, reads) in [(1, false), (288, false), (1, true)] {
			crate::test_runtime::advance(Duration::from_secs(later));
			owner.cleanup();
			owner.with(|| {
				shared.provide();
				let reading = use_appealed("appeal").query.is_fetching();
				assert_eq!(reading, reads, "after another {later} s");
			});
		}
	}

	#[test]
	fn two_recordings_count_one_after_the_other_until_their_links_run_out() {
		const NOW: i64 = 1_767_225_600_000;
		crate::test_runtime::set_clock(NOW);
		let until = NOW as u64 + LINKS_WORK.as_millis() as u64;
		let recording = |id: &str| AppealProof {
			id: id.into(),
			media_expires_at_ms: Some(until as i64),
			..proof(ProofKind::Video, true)
		};
		let (mut ui, seen) = page_with(
			vec![
				(recording("first"), Player::Loading.into()),
				(recording("second"), Inspection::default()),
			],
			"I watched both.",
		);
		let mut can_reject = |expected: bool, when: &str| {
			crate::test_runtime::settle();
			ui.pump();
			assert_eq!(enabled(&ui, "Reject"), expected, "{when}");
			assert!(!enabled(&ui, "Accept"), "{when}");
		};
		for event in ["play", "viewed"] {
			heard(seen[0], event, until);
		}
		can_reject(false, "after the first");
		// The browser keeps one player, so the second closes the first.
		heard(seen[0], "closed", until);
		for event in ["play", "viewed"] {
			heard(seen[1], event, until);
		}
		can_reject(true, "after the second");
		heard(seen[1], "closed", until);
		can_reject(true, "with both players closed");
		// Another look at the first takes nothing back.
		seen[0].set(seen[0].get_untracked().with(Player::Loading));
		heard(seen[0], "play", until);
		can_reject(true, "while the first opens again");
		heard(seen[0], "closed", until);

		crate::test_runtime::advance(LINKS_WORK.checked_sub(Duration::from_millis(1)).unwrap());
		can_reject(true, "just before the links run out");
		crate::test_runtime::advance(Duration::from_millis(1));
		can_reject(false, "once the links ran out");
		for inspection in seen {
			assert_eq!(inspection.get_untracked(), Inspection::default());
		}
		ui.find(&Finder::text(LOOK_AND_SAY_WHY)).unwrap();
	}

	#[test]
	fn an_appeal_that_is_gone_by_the_time_its_proof_was_read_opens_nothing() {
		crate::test_runtime::set_clock(1_767_225_600_000);
		let mut page = open_with_two();
		crate::test_runtime::advance(Duration::from_secs(60));
		page.press("Review proof", 0);
		crate::test_runtime::settle();
		// A browser drops the proof only after the press went on, a test before that.
		let owner = Owner::new();
		owner.with(|| {
			page.client.clone().provide();
			use_query(private_proof(), || "appeal".to_owned());
		});
		one_with_two_waits(&page.client, "another");
		page.ui.pump();
		crate::test_runtime::advance(Duration::from_secs(1));
		assert_eq!(crate::host::viewer::opened(), [""; 0]);
		let states = known(&page.client).into_iter().map(|recording| {
			assert!(recording.url.ends_with("read=1"));
			recording.inspection.get_untracked()
		});
		assert_eq!(Vec::from_iter(states), [Inspection::default(); 2]);
	}
}
