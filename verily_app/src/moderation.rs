//! A report as a Verily reviewer decides it.
//!
//! The words of the report, the reported item and the appeal are other
//! people's. They are only ever shown as plain text.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Reveal;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::ScrollAlign;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::use_query_with;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::mutation_scope;

use crate::chrome;
use crate::follow::Follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ModerationCaseDetail;
use crate::model::ModerationCaseRow;
use crate::ops::GetModerationCase;
use crate::ops::ListModerationQueue;
use crate::ops::ReviewModerationCase;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::row_options;
use crate::theme;
use crate::theme::Role;
use crate::written::Written;

/// One report that waits for a decision. The buttons come with the reported
/// item and the owner's appeal, so nobody decides without seeing them.
#[component]
pub(crate) fn CaseCard(case: ModerationCaseRow) -> Element {
	case_card(case, mutation_scope::<ReviewModerationCase>())
}

/// The list of reports, for [`Decided`].
pub(crate) const REPORTS: &str = "moderation";

/// What became of the last thing they decided in a list. Its card is gone then,
/// so the page says it.
#[derive(Clone, Copy)]
pub(crate) struct Decided {
	outcome: RwSignal<Option<Outcome>>,
	/// They write in another card by now.
	writing: RwSignal<bool>,
	focus: FocusRequest,
	reveal: Reveal,
}

#[derive(Clone)]
enum Outcome {
	/// It had left the list before that, so nothing was saved.
	TooLate,
	/// It was saved, and this says what.
	Saved(String),
}

impl Decided {
	pub(crate) fn of(list: &str) -> Self {
		let key = format!("{list}.decided");
		Self {
			outcome: remember(&key, || None),
			writing: remember(&format!("{key}.writing"), || false),
			// A card asks for these, and a browser builds it after the page.
			focus: remember(&format!("{key}.focus"), || FocusRequest::new()).get(),
			reveal: remember(&format!("{key}.reveal"), Reveal::new).get(),
		}
	}

	pub(crate) fn too_late(self) {
		self.say(Outcome::TooLate);
	}

	pub(crate) fn saved(self, words: String) {
		self.say(Outcome::Saved(words));
	}

	/// Takes them to the words, because the button they pressed leaves with its
	/// card. Whoever writes about the next one already stays there.
	fn say(self, outcome: Outcome) {
		self.outcome.set(Some(outcome));
		if !self.writing.get_untracked() {
			self.focus.request();
			self.reveal.request();
		}
	}

	/// Takes down what they write in a card, into its `note`. The card `waits`
	/// once they decided, and then it leaves with the answer.
	pub(crate) fn write(
		self,
		note: RwSignal<String>,
		waits: impl Fn() -> bool + Send + Sync + 'static,
	) -> impl Fn(&str) + Send + Sync + 'static {
		move |next| {
			note.set(next.to_owned());
			if !waits() {
				self.writing.set(true);
			}
		}
	}

	/// The next decision is on its way.
	pub(crate) fn forget(self) {
		self.outcome.set(None);
		self.writing.set(false);
	}
}

/// Says above a `list` what became of a decision, during one visit. `too_late`
/// is what it says of one that wasn't saved.
#[component]
pub(crate) fn DecidedNote(list: &'static str, too_late: &'static str) -> Element {
	let decided = Decided::of(list);
	remember_keyed(&(list, "decided"), || decided.forget());
	Show(
		move || decided.outcome.get().is_some(),
		move || {
			let (role, words) = match decided.outcome.get() {
				Some(Outcome::Saved(words)) => (AriaRole::Status, words),
				_ => (AriaRole::Alert, too_late.to_owned()),
			};
			chrome::Body(words)
				.class("pb-3")
				.role(role)
				.focus_on(decided.focus)
				.reveal_on(decided.reveal, ScrollAlign::Center)
		},
	)
}

fn case_card(
	case: ModerationCaseRow,
	scope: MutationScope<ReviewModerationCase, ModerationCaseRow, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&case.id);
	let key = format!("moderation.{}", case.id);
	let open = remember(&format!("{key}.open"), || false);
	let note = remember(&format!("{key}.note"), String::new);
	let feedback = remember(&format!("{key}.feedback"), String::new);
	let decided = Decided::of(REPORTS);
	let written = Written::note(&key, note, Follow::of(&key));
	let decide = mutation(
		&format!("{key}.decision"),
		scope
			.with_on_success_async(move |args| async move {
				feedback.set(l10n.review_saved().to_owned());
				read_again(&args.client).await;
			})
			.with_on_error_async(move |args| async move {
				match args.error.message() {
					"caseChanged" | "alreadyResolved" => {}
					"reviewNote" => {
						feedback.set(l10n.review_note_refused().to_owned());
						return;
					}
					_ => {
						feedback.set(l10n.review_save_failed().to_owned());
						return;
					}
				}
				feedback.set(l10n.moderation_changed().to_owned());
				read_again(&args.client).await;
				if !waits(&args.client, &args.variables.case_id) {
					feedback.set(String::new());
					decided.too_late();
				}
			}),
	);
	let summary = summary(&l10n, &case, seed);
	let details = if open.get() {
		let reports = query_scope::<GetModerationCase>();
		let read = Args::new(GetModerationCase {
			case_id: case.id.clone(),
		});
		let options = row_options(&reports, &read);
		let detail = use_query_with(reports, move || read.clone(), options);
		View()
			.class(theme::STACK)
			.child(Show(
				move || detail.is_loading(),
				move || chrome::Loading(l10n.moderation_loading()),
			))
			.child(Show(
				move || detail.is_error(),
				move || {
					chrome::Failed(
						l10n.moderation_load_failed(),
						l10n.dialog_retry(),
						move || {
							detail.refetch();
						},
					)
				},
			))
			.child(Show(
				move || detail.data().is_some(),
				move || {
					let id = case.id.clone();
					let sent = decide
						.variables()
						.filter(|_| decide.is_pending())
						.map(|sent| Sent {
							status: sent.new_status,
							saved: !feedback.get().is_empty(),
						});
					View()
						.class(theme::STACK)
						.children(detail.data().map(|detail| {
							let seen = detail.case.status.clone();
							decision(&detail, written, sent, seed, move |new_status: &str| {
								if !decide.is_pending() && written.sends() {
									decide.mutate(ReviewModerationCase {
										case_id: id.clone(),
										seen_status: seen.clone(),
										new_status: new_status.to_owned(),
										note: note.get(),
									});
									feedback.set(String::new());
									decided.forget();
								}
							})
						}))
				},
			))
	} else {
		chrome::Quiet::builder()
			.label(l10n.moderation_open())
			.on_press(move || open.set(true))
			.seed(seed + 2)
			.build()
	};
	chrome::Card(
		seed,
		Fragment::new().with(summary).with(details).with(Show(
			move || !feedback.get().is_empty(),
			move || chrome::Body(feedback.get()).role(AriaRole::Alert),
		)),
	)
}

/// Asks for the queue and for the opened reports again.
async fn read_again(client: &QueryClient) {
	client
		.invalidate_scope(&query_scope::<ListModerationQueue>())
		.await;
	client
		.invalidate_scope(&query_scope::<GetModerationCase>())
		.await;
}

/// Whether the queue, as it was last read, still has this report.
fn waits(client: &QueryClient, case_id: &str) -> bool {
	client
		.get_query_data(
			&query_scope::<ListModerationQueue>(),
			&ListModerationQueue {}.into(),
		)
		.is_none_or(|rows| rows.iter().any(|row| row.id == case_id))
}

/// What the queue already knows: the state, the reason, and the report's words.
fn summary(l10n: &L10n, case: &ModerationCaseRow, seed: i64) -> Element {
	View()
		.class(theme::STACK)
		.child(chrome::Chip(
			Role::Review,
			l10n.moderation_case_status(&case.status),
			seed + 1,
		))
		.child(
			View()
				.class("flex flex-col gap-1")
				.child(chrome::Muted(l10n.moderation_target(&case.target_kind)))
				.child(chrome::Title(l10n.moderation_reason(&case.reason)))
				.children(case.notes.clone().map(chrome::Body))
				.children(
					case.held
						.then(|| chrome::Body(l10n.moderation_held().to_owned())),
				),
		)
}

/// The decision that is on its way, and whether the server has saved it.
struct Sent {
	status: String,
	saved: bool,
}

/// The reported item, every step since the report, and the ways to decide.
fn decision(
	detail: &ModerationCaseDetail,
	written: Written,
	sent: Option<Sent>,
	seed: i64,
	decide: impl Fn(&str) + Clone + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let reported = match &detail.reported {
		Some(reported) => View()
			.class("flex flex-col gap-1")
			.child(chrome::Label(l10n.moderation_reported_title()))
			.child(chrome::Title(reported.title.clone()))
			.children(reported.text.iter().cloned().map(chrome::Body)),
		None => chrome::Body(l10n.moderation_gone()),
	};
	let steps = detail
		.audit
		.iter()
		.filter(|step| step.action != "reported")
		.map(|step| {
			View()
				.class("flex flex-col gap-1")
				.child(chrome::Label(l10n.moderation_step(&step.action)))
				.child(chrome::Body(step.note.clone()))
		});
	let ways = if detail.decided_by_viewer {
		chrome::Muted(l10n.moderation_another_reviewer())
	} else {
		let waits = sent.is_some();
		let disabled = waits || written.says_nothing();
		let buttons = ways(&l10n, detail)
			.into_iter()
			.zip(3..)
			.map(|((label, status), offset)| {
				if let Some(sent) = sent.as_ref().filter(|sent| sent.status == status) {
					// Once it's saved, the report waits for the queue, and the
					// message says so.
					return chrome::Waiting(if sent.saved { label } else { l10n.saving() }, false);
				}
				let decide = decide.clone();
				chrome::Quiet::builder()
					.label(label)
					.disabled(disabled)
					.on_press(move || decide(&status))
					.seed(seed + offset)
					.build()
			});
		View()
			.class(theme::STACK)
			.child(written.field(
				&detail.case.id,
				l10n.review_note_label(),
				l10n.review_note_hint(),
				false,
				Decided::of(REPORTS).write(written.text(), move || waits),
			))
			.child(
				View()
					.class("flex flex-row flex-wrap items-center justify-end gap-3")
					.children(buttons),
			)
	};
	View()
		.class(theme::STACK)
		.child(reported)
		.children(steps)
		.child(ways)
}

/// The decisions a reviewer can take now, each with the status it sets. An
/// appeal is answered by keeping the decision it is against or by lifting it.
fn ways(l10n: &L10n, detail: &ModerationCaseDetail) -> Vec<(&'static str, String)> {
	if detail.case.status == "appealed" {
		let against = detail
			.audit
			.iter()
			.rev()
			.map(|step| step.action.as_str())
			.find(|action| matches!(*action, "held" | "removed"))
			.unwrap_or("held");
		return vec![
			(l10n.moderation_lift(), "cleared".to_owned()),
			(l10n.moderation_uphold(), against.to_owned()),
		];
	}
	vec![
		(l10n.moderation_clear_case(), "cleared".to_owned()),
		(
			if detail.case.held {
				l10n.moderation_keep_hold()
			} else {
				l10n.moderation_hold()
			},
			"held".to_owned(),
		),
		(l10n.moderation_mark_removed(), "removed".to_owned()),
	]
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;

	use leptoskit::query::use_query_client;
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::follow::tests::Led;
	use crate::model::ModerationAuditItem;
	use crate::model::ReportedContent;
	use crate::partner_test::button;
	use crate::partner_test::tester;
	use crate::state::use_rpc_query;
	use crate::test_runtime::settle;

	const APPEAL: &str = "The council reopened this crossing last week.";

	fn detail(status: &str, steps: &[(&str, &str)]) -> ModerationCaseDetail {
		ModerationCaseDetail {
			case: ModerationCaseRow {
				id: "case".into(),
				target_kind: "action".into(),
				target_id: "mural".into(),
				reason: "dangerous_activity".into(),
				status: status.into(),
				notes: Some("The crossing has no signal.".into()),
				held: true,
				can_appeal: false,
				owned: false,
				title: None,
			},
			reported: Some(ReportedContent {
				title: "Mural crossing".into(),
				text: vec!["Ada".into(), "Cross at the mural.".into()],
			}),
			decided_by_viewer: false,
			audit: steps
				.iter()
				.map(|(action, note)| ModerationAuditItem {
					action: (*action).into(),
					note: (*note).into(),
					actor_id: "someone".into(),
					created_at_unix: 0,
				})
				.collect(),
		}
	}

	fn appealed() -> ModerationCaseDetail {
		detail(
			"appealed",
			&[
				("reported", "A person needs to review it."),
				("removed", "No signal on the street view."),
				("appealed", APPEAL),
			],
		)
	}

	/// The decision part alone, with what it was asked to decide.
	fn deciding(detail: ModerationCaseDetail) -> (WidgetTester, Arc<Mutex<Vec<String>>>) {
		let decided = Arc::new(Mutex::new(Vec::new()));
		let seen = decided.clone();
		let ui = tester(move || {
			let seen = seen.clone();
			let note = remember("note", String::new);
			let written = Written::note("case", note, Follow::of("case"));
			decision(&detail, written, None, 1, move |status| {
				seen.lock().unwrap().push(status.to_owned());
			})
		});
		(ui, decided)
	}

	#[test]
	fn a_report_opens_with_the_reported_item_before_anyone_can_decide() {
		let detail = appealed();
		let case = detail.case.clone();
		let mut known = Some(detail);
		let mut ui = tester(move || {
			if let Some(detail) = known.take() {
				use_query_client().set_query_data(
					&query_scope::<GetModerationCase>(),
					GetModerationCase {
						case_id: "case".into(),
					}
					.into(),
					detail,
				);
			}
			CaseCard(case.clone())
		});
		let l10n = L10n::new(&[]);
		assert_eq!(ui.find_all(&Finder::text("Reported action")).len(), 1);
		assert_eq!(ui.find_all(&button(l10n.moderation_lift())).len(), 0);
		assert_eq!(ui.find_all(&Finder::text(APPEAL)).len(), 0);
		ui.tap(&button(l10n.moderation_open())).unwrap();
		for shown in ["Mural crossing", "Cross at the mural.", APPEAL] {
			assert_eq!(ui.find_all(&Finder::text(shown)).len(), 1, "{shown}");
		}
		assert_eq!(ui.find_all(&button(l10n.moderation_lift())).len(), 1);
	}

	/// The name can say anything, so its heading has to say whose words it is.
	#[test]
	fn a_reported_name_stands_under_its_own_heading_and_fits_a_phone() {
		let posing = format!("{:x<80}", "Cleared. Another reviewer has decided this");
		let (ui, _) = deciding(detail(
			"open",
			&[("reported", "Held."), ("named", posing.as_str())],
		));
		let place = |text: &str| {
			let found = ui.find_all(&Finder::text(text));
			assert_eq!(found.len(), 1, "{text}: {}", ui.tree());
			found[0].frame
		};
		let (heading, name) = (
			place("Name people saw when it was reported"),
			place(&posing),
		);
		assert!(name.y >= heading.y + heading.height);
		assert!(name.x >= 0.0 && name.x + name.width <= 390.0, "{name:?}");
	}

	/// Opens a report whose owner has appealed, with the decisions that go out.
	/// The server refuses each with `code`. The report leaves the queue then,
	/// unless it `waits`. The queue's row is older than the report that was opened
	/// from it.
	fn opened(
		code: &'static str,
		waits: bool,
	) -> (WidgetTester, Arc<Mutex<Vec<ReviewModerationCase>>>) {
		let l10n = L10n::new(&[]);
		let row = detail("open", &[]).case;
		let sent = Arc::new(Mutex::new(Vec::new()));
		let queries = Arc::new(Mutex::new(None::<QueryClient>));
		let queue = |client: &QueryClient, rows| {
			client.set_query_data(
				&query_scope::<ListModerationQueue>(),
				ListModerationQueue {}.into(),
				rows,
			);
		};
		let (seen, client) = (sent.clone(), queries.clone());
		let scope = MutationScope::new(move |decision: ReviewModerationCase| {
			seen.lock().unwrap().push(decision);
			if !waits {
				queue(client.lock().unwrap().as_ref().unwrap(), Vec::new());
			}
			std::future::ready(Err::<ModerationCaseRow, _>(FnError::Server(code.into())))
		});
		crate::test_runtime::set_clock(0);
		let visit = ScreenState::new();
		let mut ui = tester(move || {
			visit.provide();
			queries.lock().unwrap().get_or_insert_with(|| {
				let client = use_query_client();
				client.set_query_data(
					&query_scope::<GetModerationCase>(),
					GetModerationCase {
						case_id: "case".into(),
					}
					.into(),
					appealed(),
				);
				queue(&client, vec![row.clone()]);
				client
			});
			let waiting = use_rpc_query(|| ListModerationQueue {});
			let decided = DecidedNote(REPORTS, use_l10n().moderation_decided_first());
			View().child(decided).children(
				waiting
					.data()
					.into_iter()
					.flatten()
					.map(|row| case_card(row, scope.clone())),
			)
		});
		ui.tap(&button(l10n.moderation_open())).unwrap();
		(ui, sent)
	}

	/// Lifts the decision on an [`opened`] report, and waits for the refusal.
	fn refused(code: &'static str, waits: bool) -> (WidgetTester, Vec<ReviewModerationCase>) {
		let l10n = L10n::new(&[]);
		let (mut ui, sent) = opened(code, waits);
		ui.enter_text(
			&Finder::aria_role(AriaRole::TextBox, l10n.review_note_label()),
			"The signal is back.",
		)
		.unwrap();
		ui.tap(&button(l10n.moderation_lift())).unwrap();
		// No answer comes to reading it all again, which gives up after a while.
		crate::test_runtime::advance(std::time::Duration::from_mins(5));
		ui.pump();
		let sent = std::mem::take(&mut *sent.lock().unwrap());
		(ui, sent)
	}

	#[test]
	fn a_decision_names_the_state_on_screen_and_says_when_that_is_over() {
		let l10n = L10n::new(&[]);
		let (ui, sent) = refused("caseChanged", true);
		assert_eq!(sent.len(), 1);
		assert_eq!(sent[0].seen_status, "appealed");
		assert_eq!(sent[0].new_status, "cleared");
		let said = Finder::text(l10n.moderation_changed());
		assert_eq!(ui.find_all(&said).len(), 1, "{}", ui.tree());
		// What was written is still there for the next try.
		let note = Finder::aria_role(AriaRole::TextBox, l10n.review_note_label());
		let note = ui.find(&note).unwrap();
		assert_eq!(note.props.value.as_deref(), Some("The signal is back."));
		let first = Finder::text(l10n.moderation_decided_first());
		assert!(ui.find_all(&first).is_empty());
	}

	#[test]
	fn a_note_that_another_server_refuses_says_so() {
		let l10n = L10n::new(&[]);
		let (ui, _) = refused("reviewNote", true);
		let shown = [
			l10n.review_note_refused(),
			l10n.review_save_failed(),
			l10n.moderation_changed(),
		]
		.map(|words| ui.find_all(&Finder::text(words)).len());
		assert_eq!(shown, [1, 0, 0]);
	}

	#[test]
	fn a_note_that_is_too_long_says_so_and_decides_nothing() {
		let l10n = L10n::new(&[]);
		let (mut ui, sent) = opened("reviewNote", true);
		let note = Finder::aria_role(AriaRole::TextBox, l10n.review_note_label());
		let said = Finder::text("Too long by 2 characters.");
		ui.enter_text(&note, "a".repeat(502)).unwrap();
		let mut led = Led::default();
		for way in [l10n.moderation_lift(), l10n.moderation_uphold()] {
			ui.tap(&button(way)).unwrap();
			settle();
			ui.pump();
			assert_eq!(ui.find_all(&said).len(), 1, "{way}: {}", ui.tree());
			assert!(sent.lock().unwrap().is_empty(), "{way}");
			led.to(&ui);
			let field = ui.find(&note).unwrap();
			assert_eq!(field.props.focus_request, Some(led.0), "{way}");
		}
		ui.enter_text(&note, "The signal is back.").unwrap();
		ui.pump();
		assert!(ui.find_all(&said).is_empty());
		ui.tap(&button(l10n.moderation_lift())).unwrap();
		settle();
		let sent = sent.lock().unwrap();
		let sent = sent.iter().map(|sent| sent.new_status.as_str());
		assert_eq!(sent.collect::<Vec<_>>(), ["cleared"]);
	}

	/// Its card is gone, and with it everything that the card could say.
	#[test]
	fn a_report_that_someone_else_decided_first_is_named_above_the_others() {
		let l10n = L10n::new(&[]);
		let (ui, sent) = refused("caseChanged", false);
		assert_eq!(sent.len(), 1);
		assert!(ui.find_all(&Finder::text("Reported action")).is_empty());
		let said = Finder::aria_role(AriaRole::Alert, l10n.moderation_decided_first());
		assert_eq!(ui.find_all(&said).len(), 1, "{}", ui.tree());
	}

	#[test]
	fn what_became_of_a_decision_is_said_during_one_visit() {
		let open = RwSignal::new(true);
		let page = Arc::new(Mutex::new(None::<Decided>));
		let seen = page.clone();
		let mut ui = tester(move || {
			*seen.lock().unwrap() = Some(Decided::of("list"));
			if open.get() {
				DecidedNote("list", "That was too late.")
			} else {
				View()
			}
		});
		let decided = page.lock().unwrap().unwrap();
		let says = |ui: &mut WidgetTester, role, words| {
			ui.pump();
			ui.find_all(&Finder::aria_role(role, words)).len()
		};
		let focus = |ui: &WidgetTester, words| {
			let note = ui.find(&Finder::text(words)).unwrap();
			(note.props.focus_request, note.props.reveal)
		};
		decided.saved("You kept it.".into());
		assert_eq!(says(&mut ui, AriaRole::Status, "You kept it."), 1);
		let first = focus(&ui, "You kept it.");
		decided.too_late();
		assert_eq!(says(&mut ui, AriaRole::Status, "You kept it."), 0);
		assert_eq!(says(&mut ui, AriaRole::Alert, "That was too late."), 1);
		let second = focus(&ui, "That was too late.");
		assert!(first.0 != second.0 && first.1 != second.1);
		// Whoever writes about the next one stays there, until they decide it.
		decided.write(RwSignal::new(String::new()), || false)("It is");
		decided.saved("You kept it.".into());
		ui.pump();
		assert_eq!(focus(&ui, "You kept it."), second);
		decided.forget();
		decided.too_late();
		ui.pump();
		assert_ne!(focus(&ui, "That was too late."), second);
		decided.forget();
		assert_eq!(says(&mut ui, AriaRole::Alert, "That was too late."), 0);

		decided.saved("You kept it.".into());
		for visit in [false, true] {
			open.set(visit);
			assert_eq!(says(&mut ui, AriaRole::Status, "You kept it."), 0);
		}
	}

	#[test]
	fn an_appeal_is_answered_by_lifting_or_keeping_the_decision_it_is_against() {
		let l10n = L10n::new(&[]);
		let (mut ui, decided) = deciding(appealed());
		assert_eq!(ui.find_all(&button(l10n.moderation_hold())).len(), 0);
		// The server wants a reason, so nothing is sent without one.
		drop(ui.tap(&button(l10n.moderation_uphold())));
		assert_eq!(decided.lock().unwrap().len(), 0);
		ui.enter_text(
			&Finder::aria_role(leptoskit::native::Role::TextBox, l10n.review_note_label()),
			"The signal is still off.",
		)
		.unwrap();
		ui.tap(&button(l10n.moderation_uphold())).unwrap();
		ui.tap(&button(l10n.moderation_lift())).unwrap();
		assert_eq!(*decided.lock().unwrap(), ["removed", "cleared"]);
	}

	#[test]
	fn the_reviewer_who_decided_only_reads_the_appeal() {
		let l10n = L10n::new(&[]);
		let (ui, _) = deciding(ModerationCaseDetail {
			decided_by_viewer: true,
			..appealed()
		});
		assert_eq!(ui.find_all(&Finder::text(APPEAL)).len(), 1);
		assert_eq!(ui.find_all(&button(l10n.moderation_uphold())).len(), 0);
		let why = Finder::text(l10n.moderation_another_reviewer());
		assert_eq!(ui.find_all(&why).len(), 1);
	}

	#[test]
	fn a_new_report_can_be_cleared_held_or_removed() {
		let l10n = L10n::new(&[]);
		let mut fresh = detail("open", &[("reported", "Held until reviewed.")]);
		let named = |detail: &ModerationCaseDetail| {
			ways(&l10n, detail)
				.into_iter()
				.map(|(label, status)| format!("{label}: {status}"))
				.collect::<Vec<_>>()
		};
		assert_eq!(
			named(&fresh),
			[
				"Clear case: cleared",
				"Keep on hold: held",
				"Mark as removed: removed"
			]
		);
		fresh.case.held = false;
		assert_eq!(named(&fresh)[1], "Put on hold: held");
		fresh.reported = None;
		let (ui, _) = deciding(fresh);
		assert_eq!(ui.find_all(&Finder::text(l10n.moderation_gone())).len(), 1);
	}
}
