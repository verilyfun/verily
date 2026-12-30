//! Reporting an action, and what an owner can do about a safety decision.
//!
//! A report goes to Verily's reviewers and never to the creator. An owner sees
//! what was decided about something of theirs, never who reported it or what
//! they wrote.

use leptoskit::component;
use leptoskit::native::Live;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Gesture;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextArea;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::use_query_client;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;

use crate::chrome;
use crate::follow::At;
use crate::follow::Follow;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::MAX_REPORT_CHARS;
use crate::model::MAX_SAFETY_APPEAL_CHARS;
use crate::model::ModerationCaseRow;
use crate::model::ReportCategory;
use crate::model::safety_text;
use crate::ops::AppealModeration;
use crate::ops::ListMyModerationCases;
use crate::ops::ReportContent;
use crate::routes::apps::app::refresh;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_visit_query;
use crate::theme;
use crate::theme::Role;

/// Reports one action, at the end of its page. The form opens on request, and
/// closing it keeps what was written.
#[component]
pub(crate) fn ReportAction(action_id: String) -> Element {
	report_form(action_id, mutation_scope::<ReportContent>())
}

fn report_form(
	action_id: String,
	scope: MutationScope<ReportContent, ModerationCaseRow, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&action_id);
	let key = format!("report.{action_id}");
	let open = remember(&format!("{key}.open"), || false);
	let category = remember(&format!("{key}.category"), || None::<ReportCategory>);
	let words = remember(&format!("{key}.words"), String::new);
	let feedback = remember(&format!("{key}.feedback"), String::new);
	let follow = Follow::of(&key);
	let send = mutation(
		&format!("{key}.send"),
		scope
			// The action's page isn't asked for again. A report can put the
			// action on hold, and then the thanks would go with the page.
			.with_on_success(move |_| {
				open.set(false);
				category.set(None);
				words.set(String::new());
				feedback.set(l10n.report_sent().to_owned());
				follow.to(At::Button);
			})
			.with_on_error(move |args| {
				feedback.set(report_refusal(&l10n, args.error.message()).to_owned());
			}),
	);
	let form = if open.get() {
		let pending = send.is_pending();
		let report = move || {
			Some(ReportContent {
				target_kind: "action".to_owned(),
				target_id: action_id.clone(),
				category: category.get_untracked()?,
				details: safety_text(&words.get_untracked(), MAX_REPORT_CHARS)?.to_owned(),
			})
		};
		let ready =
			category.get().is_some() && safety_text(&words.get(), MAX_REPORT_CHARS).is_some();
		chrome::Card(
			seed + 31,
			Fragment::new()
				.with(follow.at(At::Form, chrome::Title(l10n.report_title())))
				.with(chrome::Muted(l10n.report_body()))
				.with(chrome::Muted(l10n.report_emergency()))
				.with(reasons(&l10n, category, pending))
				.with(long_field(
					l10n.report_details_label(),
					l10n.report_details_helper(),
					words,
					pending,
				))
				.with(if pending {
					chrome::Waiting(l10n.report_send(), true)
				} else {
					chrome::Primary::builder()
						.label(l10n.report_send())
						.disabled(!ready)
						.on_press(move || {
							if send.is_pending() {
								return;
							}
							if let Some(report) = report() {
								feedback.set(String::new());
								send.mutate(report);
							}
						})
						.seed(seed + 32)
						.build()
				})
				.with(
					chrome::Quiet::builder()
						.label(l10n.dialog_cancel())
						.disabled(pending)
						.on_press(move || {
							feedback.set(String::new());
							open.set(false);
							follow.to(At::Button);
						})
						.seed(seed + 33)
						.build(),
				),
		)
	} else {
		let button = chrome::Quiet::builder()
			.label(l10n.report_open())
			.on_press(move || {
				feedback.set(String::new());
				open.set(true);
				follow.to(At::Form);
			})
			.seed(seed + 30)
			.build();
		follow.at(At::Button, button)
	};
	View()
		.test_id("report-action")
		.class(theme::STACK)
		.child(form)
		.child(said(feedback))
}

/// Why a report was turned down, in plain words.
fn report_refusal(l10n: &L10n, code: &str) -> &'static str {
	match code {
		"rateLimited" => l10n.report_limited(),
		"notFound" => l10n.action_not_found_title(),
		_ => l10n.report_failed(),
	}
}

/// One reason to choose from the list that the server knows.
fn reasons(l10n: &L10n, category: RwSignal<Option<ReportCategory>>, disabled: bool) -> Element {
	let all = ReportCategory::ALL;
	chrome::Radios::builder()
		.label(l10n.report_title())
		.options(
			all.iter()
				.map(|reason| l10n.moderation_reason(reason.as_str()))
				.collect::<Vec<_>>(),
		)
		.chosen(
			all.iter()
				.position(|&reason| category.get() == Some(reason)),
		)
		.on_choose(move |index| {
			if !disabled {
				category.set(Some(all[index]));
			}
		})
		.seed(340)
		.build()
		.class("w-full min-w-0 flex-row flex-wrap gap-x-4 gap-y-1")
}

/// What is out of use for safety, or was appealed, among the viewer's own
/// things. `about` narrows it to one of them, on that one's own page, which
/// already names it. It is nothing while there is nothing to tell.
#[component]
pub(crate) fn SafetyDecisions(#[prop(optional, into)] about: Option<String>) -> Element {
	let l10n = use_l10n();
	let client = use_query_client();
	let cases = use_visit_query(ListMyModerationCases {
		about: about.clone(),
	});
	if cases.is_error() {
		return chrome::Failed(l10n.safety_load_failed(), l10n.dialog_retry(), move || {
			cases.refetch();
		});
	}
	let held = cases
		.data()
		.unwrap_or_default()
		.into_iter()
		.filter(|case| case.owned && case.held)
		// An older server doesn't know the question, and lists all it can.
		.filter(|case| about.as_ref().is_none_or(|id| *id == case.target_id))
		.map(|case| ModerationCaseRow {
			title: case.title.filter(|_| about.is_none()),
			..case
		})
		.collect::<Vec<_>>();
	if held.is_empty() {
		// The page that asks about one thing was drawn because that is held. So it
		// is read again, but only once: the two answers could go on to differ.
		if about.is_some() && !cases.is_stale() {
			remember_keyed(&about, || drop(refresh(&client)));
		}
		return View().aria_hidden(true);
	}
	View()
		.class(theme::STACK)
		.children(
			about
				.is_none()
				.then(|| chrome::Title(l10n.safety_heading())),
		)
		.children(
			held.into_iter()
				.map(|case| decision(case, mutation_scope::<AppealModeration>())),
		)
}

/// One decision, with the way to appeal it while that is possible.
fn decision(
	case: ModerationCaseRow,
	scope: MutationScope<AppealModeration, ModerationCaseRow, FnError>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&case.id);
	let key = format!("safety.{}", case.id);
	let open = remember(&format!("{key}.open"), || false);
	let words = remember(&format!("{key}.words"), String::new);
	let feedback = remember(&format!("{key}.feedback"), String::new);
	let follow = Follow::of(&key);
	// The form waits until the page knows what came of the appeal. Otherwise it
	// would offer another one for a moment.
	let close = move |client: QueryClient| async move {
		client
			.invalidate_scope(&query_scope::<ListMyModerationCases>())
			.await;
		open.set(false);
		follow.to(At::Answer);
	};
	let send = mutation(
		&format!("{key}.send"),
		scope
			.with_on_success_async(move |args| async move {
				close(args.client).await;
				words.set(String::new());
			})
			.with_on_error_async(move |args| async move {
				if args.error.message() != "cannotAppeal" {
					feedback.set(l10n.me_appeal_failed().to_owned());
					return;
				}
				// The week ran out, it was appealed on another phone, or it's back in
				// use. Then the page around this says so too.
				drop(refresh(&args.client));
				close(args.client).await;
			}),
	);
	let state = chrome::Body(l10n.safety_state(&case.status));
	let decided = matches!(case.status.as_str(), "held" | "removed");
	let closed = decided && !case.can_appeal;
	let state = if closed {
		state
	} else {
		follow.at(At::Answer, state)
	};
	let appeal = if !decided {
		None
	} else if closed {
		Some(follow.at(At::Answer, chrome::Muted(l10n.safety_appeal_closed())))
	} else if open.get() {
		let id = case.id.clone();
		let pending = send.is_pending();
		let ready = safety_text(&words.get(), MAX_SAFETY_APPEAL_CHARS).is_some();
		Some(
			View()
				.class(theme::STACK)
				.child(follow.at(At::Form, chrome::Title(l10n.me_appeal_title())))
				.child(long_field(
					l10n.safety_appeal_label(),
					l10n.safety_appeal_helper(),
					words,
					pending,
				))
				.child(if pending {
					chrome::Waiting(l10n.me_appeal_send(), true)
				} else {
					chrome::Primary::builder()
						.label(l10n.me_appeal_send())
						.disabled(!ready)
						.on_press(move || {
							if send.is_pending() {
								return;
							}
							let words = words.get_untracked();
							if let Some(reason) = safety_text(&words, MAX_SAFETY_APPEAL_CHARS) {
								feedback.set(String::new());
								send.mutate(AppealModeration {
									case_id: id.clone(),
									reason: reason.to_owned(),
								});
							}
						})
						.seed(seed + 3)
						.build()
				})
				.child(
					chrome::Quiet::builder()
						.label(l10n.me_appeal_cancel())
						.disabled(pending)
						.on_press(move || {
							feedback.set(String::new());
							open.set(false);
							follow.to(At::Button);
						})
						.seed(seed + 4)
						.build(),
				),
		)
	} else {
		let button = chrome::Quiet::builder()
			.label(l10n.me_appeal())
			.on_press(move || {
				open.set(true);
				follow.to(At::Form);
			})
			.seed(seed + 2)
			.build();
		Some(
			View()
				.class(theme::STACK)
				.child(chrome::Muted(l10n.safety_appeal_invite()))
				.child(follow.at(At::Button, button)),
		)
	};
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Chip(
				Role::Review,
				l10n.safety_target(&case.target_kind),
				seed + 1,
			))
			.with(case.title.map(chrome::Title))
			.with(state)
			.with(chrome::Muted(
				l10n.safety_reason(&l10n.moderation_reason(&case.reason)),
			))
			.with(appeal)
			.with(said(feedback)),
	)
}

/// What came of sending. The line is there while it is empty, because a screen
/// reader only speaks up when a line it already knows changes.
fn said(feedback: RwSignal<String>) -> Element {
	let text = feedback.get();
	View()
		.aria_live(Live::Polite)
		.children((!text.is_empty()).then(|| chrome::Body(text)))
}

/// A field with room for several lines, and how much it takes under it. Its
/// whole frame takes the focus.
fn long_field(
	label: &'static str,
	helper: &'static str,
	words: RwSignal<String>,
	disabled: bool,
) -> Element {
	let focus = FocusRequest::new();
	View()
		.class("w-full min-w-0 gap-2")
		.child(
			Text(label)
				.class(format!("{} {}", theme::LABEL, theme::ink()))
				.aria_hidden(true),
		)
		.child(
			View()
				.class(theme::FRAME)
				.class(if disabled { "opacity-70" } else { "" })
				.gesture(Gesture::tap().on_end(move |_| focus.request()))
				.child(
					TextArea()
						.focus_on(focus)
						.class(theme::INPUT)
						.class("h-28 leading-[1.45]")
						.class(theme::ink())
						.aria_label(label)
						.enabled(!disabled)
						.value(words.get())
						.on_change(move |next: &str| words.set(next.to_owned())),
				),
		)
		.child(chrome::Muted(helper))
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;
	use std::time::Duration;
	use std::time::Instant;

	use leptoskit::native::KeyPress;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::QueryScope;
	use leptoskit::query::try_sleep;
	use leptoskit::reactive::Owner;
	use leptoskit::reactive::provide_context;
	use leptoskit::rpc::client::Args;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::chrome::tests::{press_key, radios};
	use crate::follow::tests::{announced, led_to};
	use crate::ops::ListMyApps;
	use crate::partner_test::ButtonState;
	use crate::partner_test::button;
	use crate::partner_test::tester_with_height;
	use crate::state::Store;

	const WORDS: &str = "The crossing has no signal at night.";

	fn case(status: &str, can_appeal: bool) -> ModerationCaseRow {
		ModerationCaseRow {
			id: format!("case-{status}"),
			target_kind: "action".into(),
			target_id: "mural".into(),
			reason: "dangerous_activity".into(),
			status: status.into(),
			notes: None,
			held: true,
			can_appeal,
			owned: true,
			title: Some("Mural crossing".into()),
		}
	}

	fn settle(ui: &mut WidgetTester, text: &str) {
		let until = Instant::now() + Duration::from_secs(5);
		while ui.find_all(&Finder::text(text)).is_empty() {
			assert!(Instant::now() < until, "never said {text:?}");
			crate::test_runtime::settle();
			std::thread::sleep(Duration::from_millis(1));
			ui.pump();
		}
	}

	/// The report form, answered by `answer`, with every report that was sent.
	fn reporting(
		answer: impl Fn() -> Result<ModerationCaseRow, FnError> + Send + Sync + 'static,
	) -> (WidgetTester, Arc<Mutex<Vec<ReportContent>>>) {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let seen = sent.clone();
		let scope = MutationScope::new(move |report: ReportContent| {
			seen.lock().unwrap().push(report);
			std::future::ready(answer())
		});
		let ui = tester_with_height(move || report_form("mural".into(), scope.clone()), 1600.0);
		(ui, sent)
	}

	fn write_report(ui: &mut WidgetTester) {
		ui.tap(&button("Report this action")).unwrap();
		ui.pump();
		ui.tap(&Finder::aria_role(AriaRole::Radio, "Dangerous activity"))
			.unwrap();
		ui.pump();
		ui.enter_text(&Finder::label("What did you see?"), format!("  {WORDS} "))
			.unwrap();
		ui.pump();
	}

	#[test]
	fn a_report_needs_a_reason_and_words_before_it_can_be_sent() {
		let (mut ui, sent) = reporting(|| Ok(case("open", false)));
		ui.tap(&button("Report this action")).unwrap();
		ui.pump();
		assert_eq!(
			ReportCategory::ALL.len(),
			ReportCategory::ALL
				.iter()
				.filter(|reason| {
					let label = L10n::new(&[]).moderation_reason(reason.as_str());
					ui.find(&Finder::aria_role(AriaRole::Radio, &label)).is_ok()
				})
				.count()
		);
		assert!(ui.tap(&button("Send report")).is_err());
		ui.tap(&Finder::aria_role(AriaRole::Radio, "Spam")).unwrap();
		ui.pump();
		assert!(ui.tap(&button("Send report")).is_err());
		let field = Finder::label("What did you see?");
		ui.enter_text(&field, "Too short").unwrap();
		ui.pump();
		assert!(ui.tap(&button("Send report")).is_err());
		ui.enter_text(&field, WORDS).unwrap();
		ui.pump();
		ui.tap(&button("Send report")).unwrap();
		crate::test_runtime::settle();
		assert_eq!(sent.lock().unwrap().len(), 1);
	}

	#[test]
	fn the_keyboard_goes_through_the_reasons_and_past_them() {
		let (mut ui, _) = reporting(|| Ok(case("open", false)));
		ui.tap(&button("Report this action")).unwrap();
		ui.pump();
		let reasons = ReportCategory::ALL.map(|reason| {
			let l10n = L10n::new(&[]);
			l10n.moderation_reason(reason.as_str())
		});
		// Nothing is chosen for them, and Tab still finds the first.
		assert_eq!(radios(&ui, &reasons), (vec![0], None));
		press_key(&mut ui, &reasons[0], KeyPress::new("ArrowDown"));
		assert_eq!(radios(&ui, &reasons), (vec![1], Some(1)));
		press_key(&mut ui, &reasons[1], KeyPress::new("ArrowUp"));
		assert_eq!(radios(&ui, &reasons), (vec![0], Some(0)));
	}

	#[test]
	fn a_report_says_what_was_chosen_and_thanks_for_it() {
		let (mut ui, sent) = reporting(|| Ok(case("open", false)));
		write_report(&mut ui);
		ui.tap(&button("Send report")).unwrap();
		settle(&mut ui, "Thanks for telling us. A person will look at it.");
		let sent = sent.lock().unwrap();
		assert_eq!(sent.len(), 1);
		assert_eq!(sent[0].target_kind, "action");
		assert_eq!(sent[0].target_id, "mural");
		assert_eq!(sent[0].category, ReportCategory::DangerousActivity);
		assert_eq!(sent[0].details, WORDS);
		assert_eq!(ui.find_all(&button("Send report")).len(), 0);
	}

	#[test]
	fn the_focus_follows_a_report() {
		let (mut ui, _) = reporting(|| Ok(case("open", false)));
		ui.tap(&button("Report this action")).unwrap();
		ui.pump();
		assert_eq!(led_to(&ui), "What's wrong with this action?");
		ui.tap(&button("Cancel")).unwrap();
		ui.pump();
		assert_eq!(led_to(&ui), "Report this action");
		write_report(&mut ui);
		assert_eq!(led_to(&ui), "What's wrong with this action?");
		ui.tap(&button("Send report")).unwrap();
		let thanks = "Thanks for telling us. A person will look at it.";
		settle(&mut ui, thanks);
		assert_eq!(led_to(&ui), "Report this action");
		assert_eq!(announced(&ui), [thanks]);
	}

	#[test]
	fn a_report_on_its_way_keeps_the_focus_on_its_button() {
		let scope = MutationScope::new(|_: ReportContent| {
			std::future::pending::<Result<ModerationCaseRow, FnError>>()
		});
		let mut ui = tester_with_height(move || report_form("mural".into(), scope.clone()), 1600.0);
		write_report(&mut ui);
		ui.tap(&button("Send report")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		let send = ui.find(&button("Send report")).unwrap();
		assert_eq!(ButtonState::of(&send), ButtonState::BUSY);
		assert!(ui.tap(&button("Cancel")).is_err());
	}

	#[test]
	fn a_report_that_fails_keeps_its_words_and_says_why() {
		for (code, said) in [
			(
				"rateLimited",
				"You've reported this creator many times today. Please try again tomorrow.",
			),
			("notFound", "This action isn't here"),
			(
				"connection",
				"We couldn't send your report. Please try again.",
			),
		] {
			let (mut ui, _) = reporting(move || Err(FnError::Server(code.into())));
			write_report(&mut ui);
			ui.tap(&button("Send report")).unwrap();
			settle(&mut ui, said);
			let field = ui.find(&Finder::label("What did you see?")).unwrap();
			assert!(field.props.value.as_deref().unwrap().contains(WORDS));
			ui.tap(&button("Send report")).unwrap();
		}
	}

	/// The owner's part of a page, with the cases that the server knows.
	fn deciding(cases: Vec<ModerationCaseRow>, about: Option<&'static str>) -> WidgetTester {
		let mut known = Some(cases);
		tester_with_height(
			move || {
				if let Some(cases) = known.take() {
					use_query_client().set_query_data(
						&query_scope::<ListMyModerationCases>(),
						ListMyModerationCases {
							about: about.map(str::to_owned),
						}
						.into(),
						cases,
					);
				}
				SafetyDecisions(about.map(str::to_owned))
			},
			1600.0,
		)
	}

	#[test]
	fn an_owner_sees_what_is_on_hold_and_why() {
		let l10n = L10n::new(&[]);
		for status in ["open", "under_review", "held", "removed", "appealed"] {
			let ui = deciding(vec![case(status, false)], None);
			for text in [
				"Safety decisions",
				"Mural crossing",
				"Reported for: Dangerous activity",
				&l10n.safety_state(status),
			] {
				assert_eq!(
					ui.find_all(&Finder::text(text)).len(),
					1,
					"{status}: {text}"
				);
			}
			let decided = matches!(status, "held" | "removed");
			assert_eq!(
				ui.find_all(&Finder::text(l10n.safety_appeal_closed()))
					.len(),
				usize::from(decided),
				"{status}"
			);
			assert_eq!(ui.find_all(&button("Appeal")).len(), 0);
		}
	}

	#[test]
	fn nothing_is_said_about_other_peoples_things_or_what_is_back_in_use() {
		let reported = ModerationCaseRow {
			owned: false,
			title: None,
			..case("held", false)
		};
		let cleared = ModerationCaseRow {
			held: false,
			..case("cleared", false)
		};
		let ui = deciding(vec![reported, cleared], None);
		assert_eq!(ui.find_all(&Finder::text("Safety decisions")).len(), 0);
		assert_eq!(ui.find_all(&Finder::text("Mural crossing")).len(), 0);

		// Another action's page doesn't show this one's decision either, even
		// when an older server answers it with all of them.
		for (about, shown) in [("river", 0), ("mural", 1)] {
			let ui = deciding(vec![case("held", true)], Some(about));
			let reason = Finder::text("Reported for: Dangerous activity");
			assert_eq!(ui.find_all(&reason).len(), shown, "{about}");
			assert_eq!(ui.find_all(&button("Appeal")).len(), shown, "{about}");
		}
	}

	#[test]
	fn the_actions_own_page_shows_its_decision_without_naming_it_again() {
		let ui = deciding(vec![case("held", true)], Some("mural"));
		for text in ["Safety decisions", "Mural crossing"] {
			assert_eq!(ui.find_all(&Finder::text(text)).len(), 0, "{text}");
		}
		assert_eq!(ui.find_all(&button("Appeal")).len(), 1);
	}

	#[test]
	fn an_appeal_sends_the_owners_words_once() {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let seen = sent.clone();
		let scope = MutationScope::new(move |appeal: AppealModeration| {
			seen.lock().unwrap().push(appeal);
			std::future::pending::<Result<ModerationCaseRow, FnError>>()
		});
		let mut ui = tester_with_height(
			move || decision(case("removed", true), scope.clone()),
			1600.0,
		);
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		let field = Finder::label("Why should we look again?");
		assert!(ui.tap(&button("Send appeal")).is_err());
		ui.enter_text(&field, "x".repeat(MAX_SAFETY_APPEAL_CHARS + 1))
			.unwrap();
		ui.pump();
		assert!(ui.tap(&button("Send appeal")).is_err());
		ui.enter_text(&field, WORDS).unwrap();
		ui.pump();
		ui.tap(&button("Send appeal")).unwrap();
		crate::test_runtime::settle();
		ui.pump();
		let send = ui.find(&button("Send appeal")).unwrap();
		assert_eq!(ButtonState::of(&send), ButtonState::BUSY);
		let _ = ui.tap(&button("Send appeal"));
		crate::test_runtime::settle();
		let sent = sent.lock().unwrap();
		assert_eq!(sent.len(), 1);
		assert_eq!(sent[0].case_id, "case-removed");
		assert_eq!(sent[0].reason, WORDS);
	}

	/// A page with another decision and one that somebody appeals. The server
	/// gives that this `answer`, and then says how it `stands`.
	fn appealing<F>(
		answer: Result<(), &'static str>,
		stands: impl Fn() -> F + Send + Sync + 'static,
	) -> WidgetTester
	where
		F: Future<Output = Result<Vec<ModerationCaseRow>, FnError>> + Send + 'static,
	{
		let server = QueryScope::new(move |_: Args<ListMyModerationCases>| stands())
			.with_name(query_scope::<ListMyModerationCases>().name());
		let scope = MutationScope::new(move |_: AppealModeration| {
			let answer = answer.map(|()| case("appealed", false));
			std::future::ready(answer.map_err(|code| FnError::Server(code.into())))
		});
		let asked = ListMyModerationCases { about: None };
		let mut known = Some(vec![case("open", false), case("held", true)]);
		let mut ui = tester_with_height(
			move || {
				if let Some(known) = known.take() {
					use_query_client().set_query_data(&server, asked.clone().into(), known);
				}
				let cases = use_visit_query(asked.clone()).data().unwrap_or_default();
				let decide = |case| decision(case, scope.clone());
				View().children(cases.into_iter().map(decide))
			},
			1600.0,
		);
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		assert_eq!(led_to(&ui), "Appeal this decision");
		ui.enter_text(&Finder::label("Why should we look again?"), WORDS)
			.unwrap();
		ui.pump();
		ui.tap(&button("Send appeal")).unwrap();
		for _ in 0..3 {
			crate::test_runtime::settle();
			ui.pump();
		}
		ui
	}

	/// As `case`, for one that had this other `status` before.
	fn now(case: ModerationCaseRow, before: &str) -> ModerationCaseRow {
		ModerationCaseRow {
			id: format!("case-{before}"),
			..case
		}
	}

	#[test]
	fn the_focus_goes_to_what_came_of_an_appeal() {
		let l10n = L10n::new(&[]);
		let (appealed, closed) = (l10n.safety_state("appealed"), l10n.safety_appeal_closed());
		for (answer, status, said) in [
			(Ok(()), "appealed", &*appealed),
			// It was appealed on another phone, or the week ran out.
			(Err("cannotAppeal"), "appealed", &*appealed),
			(Err("cannotAppeal"), "held", closed),
		] {
			let ui = appealing(answer, move || {
				let decided = now(case(status, false), "held");
				// The order can change.
				std::future::ready(Ok(vec![decided, case("open", false)]))
			});
			assert_eq!(led_to(&ui), said, "{answer:?} {status}");
			assert_eq!(ui.find_all(&button("Appeal")).len(), 0);
			assert_eq!(ui.find_all(&button("Send appeal")).len(), 0);
		}
	}

	#[test]
	fn an_appeal_is_not_offered_again_while_the_page_reads_what_came_of_it() {
		for answer in [Ok(()), Err("cannotAppeal")] {
			let ui = appealing(answer, std::future::pending);
			assert_eq!(ui.find_all(&button("Appeal")).len(), 0, "{answer:?}");
			let send = ui.find(&button("Send appeal")).unwrap();
			assert_eq!(ButtonState::of(&send), ButtonState::BUSY, "{answer:?}");
			let field = ui.find(&Finder::label("Why should we look again?"));
			assert_eq!(field.unwrap().props.value.as_deref(), Some(WORDS));
		}
	}

	/// An App's page forgets its forms as soon as somebody leaves it, and signing
	/// out forgets all of them.
	#[test]
	fn an_answer_that_comes_after_the_form_is_gone_changes_nothing() {
		let later = async |answer: Result<ModerationCaseRow, FnError>| {
			let _ = try_sleep(Duration::from_secs(1)).await;
			answer
		};
		let refused = || Err(FnError::Server("cannotAppeal".into()));
		let reports = MutationScope::new(move |_: ReportContent| later(Ok(case("open", false))));
		let accepts =
			MutationScope::new(move |_: AppealModeration| later(Ok(case("appealed", false))));
		let refuses = MutationScope::new(move |_: AppealModeration| later(refused()));
		let forms: [(&str, Box<dyn Fn() -> Element>); 3] = [
			(
				"Send report",
				Box::new(move || report_form("mural".into(), reports.clone())),
			),
			(
				"Send appeal",
				Box::new(move || decision(case("held", true), accepts.clone())),
			),
			(
				"Send appeal",
				Box::new(move || decision(case("held", true), refuses.clone())),
			),
		];
		for (send, form) in forms {
			crate::test_runtime::set_clock(1_798_231_585_000);
			let owner = Owner::new();
			let visit = owner.with(|| RwSignal::new(Some(Store::default())));
			let mut ui = tester_with_height(
				move || {
					let Some(store) = visit.get() else {
						return chrome::Body("Another page");
					};
					provide_context(store);
					form()
				},
				1600.0,
			);
			if send == "Send report" {
				write_report(&mut ui);
			} else {
				ui.tap(&button("Appeal")).unwrap();
				ui.pump();
				ui.enter_text(&Finder::label("Why should we look again?"), WORDS)
					.unwrap();
				ui.pump();
			}
			ui.tap(&button(send)).unwrap();
			crate::test_runtime::advance(Duration::ZERO);
			ui.pump();
			visit.set(None);
			ui.pump();
			crate::test_runtime::advance(Duration::from_secs(1));
			ui.pump();
			assert!(ui.find(&Finder::text("Another page")).is_ok());
		}
	}

	#[test]
	fn the_focus_goes_back_to_the_button_of_a_cancelled_appeal() {
		let scope = mutation_scope::<AppealModeration>();
		let mut ui =
			tester_with_height(move || decision(case("held", true), scope.clone()), 1600.0);
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		ui.tap(&button("Cancel")).unwrap();
		ui.pump();
		assert_eq!(led_to(&ui), "Appeal");
	}

	#[test]
	fn an_appeal_that_fails_can_be_sent_again() {
		let scope = MutationScope::new(|_: AppealModeration| {
			std::future::ready(Err::<ModerationCaseRow, _>(FnError::Server(
				"connection".into(),
			)))
		});
		let mut ui =
			tester_with_height(move || decision(case("held", true), scope.clone()), 1600.0);
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		ui.enter_text(&Finder::label("Why should we look again?"), WORDS)
			.unwrap();
		ui.pump();
		ui.tap(&button("Send appeal")).unwrap();
		settle(&mut ui, "We couldn't send your appeal. Please try again.");
		ui.tap(&button("Send appeal")).unwrap();
	}

	#[test]
	fn an_appeal_that_is_no_longer_possible_reads_the_page_around_it_again() {
		for (code, again) in [("cannotAppeal", true), ("connection", false)] {
			let scope = MutationScope::new(move |_: AppealModeration| {
				std::future::ready(Err::<ModerationCaseRow, _>(FnError::Server(code.into())))
			});
			let client = Arc::new(Mutex::new(None));
			let seen = client.clone();
			let mut ui = tester_with_height(
				move || {
					*seen.lock().unwrap() = Some(use_query_client());
					decision(case("held", true), scope.clone())
				},
				1600.0,
			);
			let client = client.lock().unwrap().clone().unwrap();
			let apps = query_scope::<ListMyApps>();
			client.set_query_data(&apps, ListMyApps {}.into(), Vec::new());
			ui.tap(&button("Appeal")).unwrap();
			ui.pump();
			ui.enter_text(&Finder::label("Why should we look again?"), WORDS)
				.unwrap();
			ui.pump();
			ui.tap(&button("Send appeal")).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			let known = client
				.get_query_state(&apps, &ListMyApps {}.into())
				.unwrap();
			assert_eq!(known.meta.is_invalidated, again, "{code}");
		}
	}
}
