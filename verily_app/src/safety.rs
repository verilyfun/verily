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
use leptoskit::reactive::Executor;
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
				follow.answered(At::Button);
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
								follow.here();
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
		.on_focus(move || follow.here())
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
	decisions(about, mutation_scope::<AppealModeration>())
}

fn decisions(
	about: Option<String>,
	scope: MutationScope<AppealModeration, ModerationCaseRow, FnError>,
) -> Element {
	let l10n = use_l10n();
	let client = use_query_client();
	let cases = use_visit_query(ListMyModerationCases {
		about: about.clone(),
	});
	if cases.is_error() {
		// This takes the place of every form. So it takes the focus as it appears,
		// whichever of them somebody is in.
		let follow = Follow::of("safety");
		remember_keyed("safety.failed", || follow.answered(At::Answer));
		let title = follow.at(At::Answer, chrome::Title(l10n.safety_load_failed()));
		return chrome::failed(title, l10n.dialog_retry(), move || {
			let from = follow.place();
			let read = cases.refetch();
			Executor::spawn_local(async move {
				read.await;
				// Back to that decision. They can be at one on another page by now.
				if follow.place() == from {
					follow.answered(At::Answer);
				}
			});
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
		.children(held.into_iter().map(|case| decision(case, scope.clone())))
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
		follow.answered(At::Answer);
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
								follow.here();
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
	.on_focus(move || follow.here())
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
	use std::sync::atomic::AtomicBool;
	use std::sync::atomic::Ordering;
	use std::time::Duration;
	use std::time::Instant;

	use leptoskit::native::KeyPress;
	use leptoskit::native::NativeEvent;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::QueryScope;
	use leptoskit::query::try_sleep;
	use leptoskit::rpc::client::Args;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::chrome::tests::{press_key, radios};
	use crate::follow::tests::{Led, announced, assert_only_leads_who_waits};
	use crate::ops::ListMyApps;
	use crate::partner_test::ButtonState;
	use crate::partner_test::button;
	use crate::partner_test::tester_with_height;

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
		let mut led = Led::default();
		ui.tap(&button("Report this action")).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "What's wrong with this action?");
		ui.tap(&button("Cancel")).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "Report this action");
		write_report(&mut ui);
		assert_eq!(led.to(&ui), "What's wrong with this action?");
		ui.tap(&button("Send report")).unwrap();
		let thanks = "Thanks for telling us. A person will look at it.";
		settle(&mut ui, thanks);
		assert_eq!(led.to(&ui), "Report this action");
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
	) -> (WidgetTester, Led)
	where
		F: Future<Output = Result<Vec<ModerationCaseRow>, FnError>> + Send + 'static,
	{
		let server = QueryScope::new(move |_: Args<ListMyModerationCases>| stands())
			.with_name(query_scope::<ListMyModerationCases>().name());
		let scope = MutationScope::new(move |_: AppealModeration| {
			let answer = answer.map(|()| case("appealed", false));
			std::future::ready(answer.map_err(|code| FnError::Server(code.into())))
		});
		crate::test_runtime::set_clock(1_798_231_585_000);
		let mut known = Some(vec![case("open", false), case("held", true)]);
		let mut ui = tester_with_height(
			move || {
				if let Some(known) = known.take() {
					let asked = ListMyModerationCases { about: None };
					use_query_client().set_query_data(&server, asked.into(), known);
				}
				decisions(None, scope.clone())
			},
			1600.0,
		);
		let mut led = Led::default();
		write_appeal(&mut ui);
		assert_eq!(led.to(&ui), "Appeal this decision");
		ui.tap(&button("Send appeal")).unwrap();
		for _ in 0..3 {
			crate::test_runtime::advance(Duration::ZERO);
			ui.pump();
		}
		(ui, led)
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
			let (ui, mut led) = appealing(answer, move || {
				let decided = now(case(status, false), "held");
				// The order can change.
				std::future::ready(Ok(vec![decided, case("open", false)]))
			});
			assert_eq!(led.to(&ui), said, "{answer:?} {status}");
			assert_eq!(ui.find_all(&button("Appeal")).len(), 0);
			assert_eq!(ui.find_all(&button("Send appeal")).len(), 0);
		}
	}

	#[test]
	fn an_appeal_is_not_offered_again_while_the_page_reads_what_came_of_it() {
		for answer in [Ok(()), Err("cannotAppeal")] {
			let (ui, led) = appealing(answer, std::future::pending);
			assert!(led.stays(&ui), "{answer:?}");
			assert_eq!(ui.find_all(&button("Appeal")).len(), 0, "{answer:?}");
			let send = ui.find(&button("Send appeal")).unwrap();
			assert_eq!(ButtonState::of(&send), ButtonState::BUSY, "{answer:?}");
			let field = ui.find(&Finder::label("Why should we look again?"));
			assert_eq!(field.unwrap().props.value.as_deref(), Some(WORDS));
		}
	}

	fn write_appeal(ui: &mut WidgetTester) {
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		ui.enter_text(&Finder::label("Why should we look again?"), WORDS)
			.unwrap();
		ui.pump();
	}

	#[test]
	fn a_late_answer_only_leads_who_waits_for_it() {
		let later = async |answer: Result<ModerationCaseRow, FnError>| {
			let _ = try_sleep(Duration::from_secs(1)).await;
			answer
		};
		let reports = MutationScope::new(move |_: ReportContent| later(Ok(case("open", false))));
		let report = move || report_form("mural".into(), reports.clone());
		assert_only_leads_who_waits(report, write_report, "What did you see?", "Send report");
		for refused in [None, Some("cannotAppeal")] {
			let appeals = MutationScope::new(move |_: AppealModeration| {
				let refused = refused.map(|code| FnError::Server(code.into()));
				later(refused.map_or(Ok(case("appealed", false)), Err))
			});
			let appeal = move || decision(case("held", true), appeals.clone());
			let field = "Why should we look again?";
			assert_only_leads_who_waits(appeal, write_appeal, field, "Send appeal");
		}
	}

	/// A page with two decisions that somebody can appeal, and the server that
	/// says how they stand while it's not `down`.
	fn two_decisions(down: &Arc<AtomicBool>) -> (WidgetTester, QueryClient, Led) {
		let broken = down.clone();
		let server = QueryScope::new(move |_: Args<ListMyModerationCases>| {
			std::future::ready(if broken.load(Ordering::SeqCst) {
				Err(FnError::Server("unavailable".into()))
			} else {
				let appealed = now(case("appealed", false), "held");
				Ok(vec![appealed, case("removed", true)])
			})
		})
		.with_name(query_scope::<ListMyModerationCases>().name());
		let sent = |_: AppealModeration| std::future::ready(Ok(case("appealed", false)));
		let scope = MutationScope::new(sent);
		crate::test_runtime::set_clock(1_798_231_585_000);
		let client = Arc::new(Mutex::new(None));
		let seen = client.clone();
		let mut known = Some(vec![case("held", true), case("removed", true)]);
		let ui = tester_with_height(
			move || {
				if let Some(known) = known.take() {
					let asked = ListMyModerationCases { about: None };
					let client = use_query_client();
					client.set_query_data(&server, asked.into(), known);
					*seen.lock().unwrap() = Some(client);
				}
				let another = Follow::of("safety.case-elsewhere");
				let button = chrome::Quiet::builder()
					.label("Another page's decision")
					.on_press(move || another.here());
				View()
					.child(decisions(None, scope.clone()))
					.child(button.build())
					.child(another.at(At::Answer, chrome::Title("How that stands")))
			},
			2400.0,
		);
		let client = client.lock().unwrap().take().unwrap();
		(ui, client, Led::default())
	}

	/// Presses the "Appeal" at this place among those on the page.
	fn press_appeal(ui: &mut WidgetTester, place: usize) {
		let frame = ui.find_all(&button("Appeal"))[place].frame;
		let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
		let page = ui.surface();
		page.dispatch_event(page.hit_test(x, y).unwrap(), &NativeEvent::Press);
		ui.pump();
	}

	fn appeal_the_first(ui: &mut WidgetTester) {
		press_appeal(ui, 0);
		ui.enter_text(&Finder::label("Why should we look again?"), WORDS)
			.unwrap();
		ui.pump();
		ui.tap(&button("Send appeal")).unwrap();
		crate::test_runtime::advance(Duration::ZERO);
		ui.pump();
	}

	/// Long enough for a question to be asked again a few times.
	fn wait_for_the_page(ui: &mut WidgetTester) {
		for _ in 0..10 {
			crate::test_runtime::advance(Duration::from_secs(10));
			ui.pump();
		}
	}

	/// No form is left then, so nobody can stay in theirs.
	#[test]
	fn the_focus_goes_there_from_any_decision() {
		let l10n = L10n::new(&[]);
		for sends in [true, false] {
			let down = Arc::new(AtomicBool::new(true));
			let (mut ui, client, mut led) = two_decisions(&down);
			if sends {
				appeal_the_first(&mut ui);
			} else {
				drop(client.invalidate_scope(&query_scope::<ListMyModerationCases>()));
			}
			// The first one's button is gone while its form is open.
			press_appeal(&mut ui, usize::from(!sends));
			assert_eq!(led.to(&ui), "Appeal this decision", "{sends}");
			wait_for_the_page(&mut ui);
			assert_eq!(led.to(&ui), l10n.safety_load_failed(), "{sends}");

			// And back to that decision, not to the one that was appealed.
			down.store(false, Ordering::SeqCst);
			ui.tap(&button(l10n.dialog_retry())).unwrap();
			wait_for_the_page(&mut ui);
			assert_eq!(led.to(&ui), l10n.safety_state("removed"), "{sends}");

			// The next time that it can't be read is another one.
			down.store(true, Ordering::SeqCst);
			drop(client.invalidate_scope(&query_scope::<ListMyModerationCases>()));
			wait_for_the_page(&mut ui);
			assert_eq!(led.to(&ui), l10n.safety_load_failed(), "{sends}");
		}
	}

	#[test]
	fn trying_again_leaves_whoever_went_on_to_another_decision() {
		let l10n = L10n::new(&[]);
		let down = Arc::new(AtomicBool::new(true));
		let (mut ui, _, mut led) = two_decisions(&down);
		appeal_the_first(&mut ui);
		wait_for_the_page(&mut ui);
		assert_eq!(led.to(&ui), l10n.safety_load_failed());
		down.store(false, Ordering::SeqCst);
		ui.tap(&button(l10n.dialog_retry())).unwrap();
		ui.tap(&button("Another page's decision")).unwrap();
		wait_for_the_page(&mut ui);
		assert_eq!(
			ui.find_all(&Finder::text(l10n.safety_load_failed())).len(),
			0
		);
		assert!(led.stays(&ui));
	}

	/// The page has nothing else to show then, and the appeal was sent.
	#[test]
	fn the_focus_goes_to_what_says_that_the_page_could_not_be_read() {
		let l10n = L10n::new(&[]);
		for answer in [Ok(()), Err("cannotAppeal")] {
			let down = Arc::new(AtomicBool::new(true));
			let broken = down.clone();
			let (mut ui, mut led) = appealing(answer, move || {
				std::future::ready(if broken.load(Ordering::SeqCst) {
					Err(FnError::Server("unavailable".into()))
				} else {
					Ok(vec![now(case("appealed", false), "held")])
				})
			});
			let mut wait = |ui: &mut WidgetTester| {
				for _ in 0..10 {
					crate::test_runtime::advance(Duration::from_secs(10));
					ui.pump();
				}
				led.to(ui)
			};
			assert_eq!(wait(&mut ui), l10n.safety_load_failed(), "{answer:?}");
			let again = button(l10n.dialog_retry());
			ui.tap(&again).unwrap();
			assert_eq!(wait(&mut ui), l10n.safety_load_failed(), "{answer:?}");
			down.store(false, Ordering::SeqCst);
			ui.tap(&again).unwrap();
			assert_eq!(wait(&mut ui), l10n.safety_state("appealed"), "{answer:?}");
		}
	}

	#[test]
	fn the_focus_goes_back_to_the_button_of_a_cancelled_appeal() {
		let scope = mutation_scope::<AppealModeration>();
		let mut ui =
			tester_with_height(move || decision(case("held", true), scope.clone()), 1600.0);
		let mut led = Led::default();
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "Appeal this decision");
		ui.tap(&button("Cancel")).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "Appeal");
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
