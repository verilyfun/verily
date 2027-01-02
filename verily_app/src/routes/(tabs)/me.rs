//! Your page, `/me`: the payout wallet, attempts, payouts, and the way into
//! reviewing and settings.
//!
//! The wallet card does not show an address, a key, or a signature. An appeal
//! belongs to one attempt, and the form never prints that attempt's id.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryHandle;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;

use crate::attempt;
use crate::chrome;
use crate::emails;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AttemptRow;
use crate::model::EmailSetting;
use crate::model::PayoutRow;
use crate::model::WalletLink;
use crate::ops::CanReview;
use crate::ops::GetResultEmails;
use crate::ops::ListMyAttempts;
use crate::ops::ListMyPayouts;
use crate::ops::SetResultEmails;
use crate::ops::WalletStatus;
use crate::routes::Action;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::routes::appeals::waiting_card;
use crate::state::remember;
use crate::state::use_rpc_query;
use crate::state::use_visit_query;
use crate::theme;
use crate::theme::Role;
use crate::wallet::LinkFault;
use crate::wallet::begin_link;
use crate::wallet::mobile_link_supported;

/// Attempts, payouts, the wallet card, and the links out.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let attempts = use_visit_query(ListMyAttempts {});
	let payouts = use_rpc_query(|| ListMyPayouts {});
	let wallet = use_rpc_query(|| WalletStatus {});
	let can_review = use_rpc_query(|| CanReview {});
	let waiting = waiting_card(navigation);
	let none_waits = waiting.is_none();
	// Somebody without an attempt has no results or rewards to hear about.
	let emails = attempts
		.data()
		.filter(|rows| !rows.is_empty())
		.and_then(|_| emails(mutation_scope::<SetResultEmails>()));
	let actions = navigation.clone();
	let review = navigation.clone();
	let appeals = navigation.clone();
	let apps = navigation.clone();
	let settings = navigation.clone();
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(
					View()
						.class(theme::ROW)
						.child(
							View()
								.class("grow shrink basis-64 min-w-0")
								.child(chrome::Heading(l10n.me_title(), None)),
						)
						.child(
							chrome::Quiet::builder()
								.label(l10n.settings_title())
								.on_press(move || settings.navigate(Route::Settings))
								.seed(403)
								.build(),
						),
				)
				.with(waiting)
				.with(WalletCard(wallet))
				.with(
					View()
						.child(
							View()
								.class("pb-3")
								.child(chrome::Title(l10n.me_attempts_title())),
						)
						.child(Show(
							move || attempts.is_loading(),
							move || chrome::Loading(l10n.me_loading_attempts()),
						))
						.child(Show(
							move || attempts.is_error(),
							move || {
								chrome::Failed(
									l10n.me_load_failed_title(),
									l10n.dialog_retry(),
									move || {
										attempts.refetch();
									},
								)
							},
						))
						.child(Show(
							move || attempts.data().is_some_and(|rows| rows.is_empty()),
							move || chrome::Muted(l10n.me_attempts_empty()),
						))
						.child(
							For(
								move || attempts.data().unwrap_or_default(),
								|row: &AttemptRow| row.id.clone(),
								move |row| AttemptTile(actions.clone(), row),
							)
							.class(theme::STACK),
						)
						.children(emails.map(|emails| View().class("pt-6").child(emails))),
				)
				.with(
					View()
						.child(
							View()
								.class("pb-3")
								.child(chrome::Title(l10n.me_payouts_title())),
						)
						.child(Show(
							move || payouts.is_loading(),
							move || chrome::Loading(l10n.me_loading_payouts()),
						))
						.child(Show(
							move || payouts.is_error(),
							move || chrome::Body(l10n.me_load_failed_title()),
						))
						.child(Show(
							move || payouts.data().is_some_and(|rows| rows.is_empty()),
							move || chrome::Muted(l10n.me_payouts_empty()),
						))
						.child(
							For(
								move || payouts.data().unwrap_or_default(),
								|row: &PayoutRow| row.id.clone(),
								PayoutTile,
							)
							.class(theme::STACK),
						),
				)
				.with(
					View()
						.class(theme::ROW)
						.children((can_review.data() == Some(true)).then(|| {
							chrome::Quiet::builder()
								.label(l10n.me_link_review())
								.on_press(move || review.navigate(Route::Reviews))
								.seed(401)
								.build()
						}))
						.child(
							chrome::Quiet::builder()
								.label(l10n.apps_title())
								.on_press(move || apps.navigate(Route::Apps))
								.seed(404)
								.build(),
						)
						.children(none_waits.then(|| {
							chrome::Quiet::builder()
								.label(l10n.me_link_appeals())
								.on_press(move || appeals.navigate(Route::Appeals))
								.seed(402)
								.build()
						})),
				),
		)
		.build()
}

/// Whether Verily emails them about later results and uncollected rewards, and the
/// way to change it.
fn emails(save: MutationScope<SetResultEmails, EmailSetting, FnError>) -> Option<Element> {
	let l10n = use_l10n();
	emails::setting(
		"me.emails",
		GetResultEmails {},
		save,
		|on| SetResultEmails { on },
		l10n.me_emails_on(),
		l10n.me_emails_off(),
	)
}

/// Where rewards go: linked or not, in plain words, with the way to link one
/// on a phone that can talk to a wallet.
#[component]
fn WalletCard(wallet: QueryHandle<WalletLink, FnError>) -> Element {
	let l10n = use_l10n();
	let linking = remember("me.wallet.linking", || false);
	let fault = remember("me.wallet.fault", || None::<LinkFault>);
	let linked_here = remember("me.wallet.linked_here", || false);
	let linked = wallet.data().is_some_and(|link| link.linked) || linked_here.get();
	let busy = linking.get();
	let can_link = mobile_link_supported();
	let fault_line = fault.get().map(|fault| wallet_fault(&l10n, fault));
	let title = if linked {
		l10n.me_wallet_linked()
	} else {
		l10n.me_wallet_unlinked_title()
	};
	let label = if busy {
		l10n.me_wallet_linking()
	} else if linked {
		l10n.me_wallet_change()
	} else {
		l10n.me_wallet_link()
	};
	let button = if can_link && linked {
		Some(
			chrome::Quiet::builder()
				.label(label)
				.disabled(busy)
				.on_press(move || press_wallet_link(linking, fault, linked_here, wallet))
				.seed(407)
				.build(),
		)
	} else if can_link {
		Some(
			chrome::Primary::builder()
				.label(label)
				.disabled(busy)
				.on_press(move || press_wallet_link(linking, fault, linked_here, wallet))
				.seed(407)
				.build(),
		)
	} else if linked {
		None
	} else {
		Some(chrome::Body(l10n.me_wallet_unsupported()))
	};
	chrome::RoleCard(
		Role::Reward,
		405,
		Fragment::new()
			.with(
				View()
					.class("flex flex-row items-center gap-3")
					.child(sketches::coin(32.0, 407))
					.child(
						View()
							.class("flex flex-col flex-1 gap-1")
							.child(chrome::Title(l10n.me_wallet_title()))
							.child(chrome::Label(title)),
					),
			)
			.with((!linked && can_link).then(|| chrome::Body(l10n.me_wallet_unlinked_body())))
			.with(button)
			.with(fault_line.map(chrome::Body)),
	)
}

fn press_wallet_link(
	linking: RwSignal<bool>,
	fault: RwSignal<Option<LinkFault>>,
	linked_here: RwSignal<bool>,
	wallet: QueryHandle<WalletLink, FnError>,
) {
	if linking.get() {
		return;
	}
	linking.set(true);
	fault.set(None);
	begin_link(move |result| {
		linking.set(false);
		match result {
			Ok(()) => {
				fault.set(None);
				linked_here.set(true);
				wallet.invalidate();
			}
			Err(error) => fault.set(Some(error)),
		}
	});
}

fn wallet_fault(l10n: &L10n, fault: LinkFault) -> &'static str {
	match fault {
		LinkFault::Unsupported => l10n.me_wallet_unsupported(),
		LinkFault::Unavailable => l10n.me_wallet_failure_unavailable(),
		LinkFault::Cancelled => l10n.me_wallet_failure_cancelled(),
		LinkFault::TimedOut => l10n.me_wallet_failure_timed_out(),
		LinkFault::Invalid => l10n.me_wallet_failure_invalid_response(),
		LinkFault::WrongAccount => l10n.me_wallet_failure_wrong_account(),
		LinkFault::Failed => l10n.me_wallet_failure_failed(),
	}
}

/// One attempt, whose title opens the action. A verified one gets the stamp, and
/// says why it won nothing; one with a person says so in violet; an appeal, when
/// the server allows it, stays on this card.
#[component]
pub(crate) fn AttemptTile(navigation: Navigation, row: AttemptRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let standing = attempt::standing(&row, seed);
	let open = row.action_id.map(|action| {
		move || {
			navigation.navigate(Action {
				action: action.clone(),
			});
		}
	});
	let name = if row.action_title.is_empty() {
		l10n.me_attempt_unknown_action().to_owned()
	} else {
		row.action_title
	};
	let title = match open.clone() {
		Some(open) => Pressable(name.clone())
			.class(theme::PRESS)
			.class("min-h-11 max-w-full self-start justify-center rounded-2xl")
			.on_press(open)
			.child(chrome::Title(name)),
		None => chrome::Title(name),
	};
	// While an App has to answer, there's nothing to do.
	let goes_on = row.can_continue && row.waiting_for.is_none();
	let carry_on = open.filter(|_| goes_on).map(|open| {
		chrome::Quiet::builder()
			.label(l10n.me_attempt_continue())
			.on_press(open)
			.seed(seed + 7)
			.build()
	});
	let started = attempt::dated(row.started_at.as_deref(), &l10n)
		.map(|date| chrome::Muted(l10n.me_attempt_started(&date)));
	chrome::Card(
		seed,
		Fragment::new()
			.with(View().class("gap-1").child(title).children(started))
			.with(standing)
			.with(carry_on),
	)
}

/// One payout. Its action is the title, because one person can win several.
#[component]
fn PayoutTile(row: PayoutRow) -> Element {
	let seed = chrome::seed_for(&row.id);
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(row.action_title.clone()))
			.with(attempt::payout(&row, seed)),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::{AppealStatus, AttemptStatus};
	use crate::ops::CountWaitingAppeals;
	use crate::partner_test::{ButtonState, Visit};
	use crate::state::query_scope;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::QueryClient;
	use leptoskit::reactive::{Owner, provide_context};
	use leptoskit_testing::{Finder, WidgetTester};
	use std::sync::{Arc, Mutex};

	fn button(name: &str) -> Finder {
		Finder::aria_role(AriaRole::Button, name)
	}

	fn tester(mut render: impl FnMut() -> Element + 'static) -> WidgetTester {
		crate::test_runtime::install();
		let owner = Owner::new();
		let store = crate::state::Store::default();
		let client = QueryClient::new();
		WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					provide_context(store.clone());
					crate::l10n::L10n::new(&[]).provide();
					client.provide();
					render()
				})
			},
			390.0,
			844.0,
		)
		.unwrap()
	}

	fn row(appeal: AppealStatus) -> AttemptRow {
		AttemptRow {
			id: "private-attempt-id".into(),
			action_title: "Visit the market".into(),
			status: AttemptStatus::Rejected,
			appeal,
			appeal_until: None,
			appeal_proof_gone: false,
			appeal_answer: None,
			action_id: None,
			started_at: None,
			reason: None,
			no_reward: None,
			can_continue: false,
			waiting_for: None,
		}
	}

	fn tile(row: AttemptRow) -> WidgetTester {
		tester(move || AttemptTile(Navigation::new(Route::Me), row.clone()))
	}

	#[test]
	fn only_an_available_attempt_offers_an_appeal() {
		for status in [
			AppealStatus::Unavailable,
			AppealStatus::Pending,
			AppealStatus::Accepted,
			AppealStatus::Rejected,
		] {
			let tester = tile(row(status));
			assert!(tester.find_all(&button("Appeal")).is_empty());
			assert!(
				tester
					.find_all(&Finder::label("What should they know?"))
					.is_empty()
			);
		}
		// The form keeps what a press said as the app's screens do.
		let mut tester = crate::partner_test::tester(|| {
			AttemptTile(Navigation::new(Route::Me), row(AppealStatus::Available))
		});
		assert!(tester.find(&button("Appeal")).is_ok());
		assert!(
			tester
				.find_all(&Finder::label("What should they know?"))
				.is_empty()
		);
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		assert!(
			tester
				.find(&Finder::label("What should they know?"))
				.is_ok()
		);
		assert!(!tester.tree().contains("private-attempt-id"));
		tester.tap(&button("Send appeal")).unwrap();
		tester.pump();
		let said = Finder::text("Write what your proof shows, then send it.");
		assert!(tester.find(&said).is_ok(), "a blank appeal says why");
	}

	#[test]
	fn an_attempt_opens_its_action_and_an_unfinished_one_asks_to_carry_on() {
		for (status, name) in [
			(AttemptStatus::CollectingEvidence, "Visit the market"),
			(AttemptStatus::CollectingEvidence, "Carry on"),
			(AttemptStatus::Rejected, "Visit the market"),
		] {
			let navigation = Navigation::new(Route::Me);
			let moved = navigation.clone();
			let row = AttemptRow {
				status,
				can_continue: status == AttemptStatus::CollectingEvidence,
				action_id: Some("the-action".into()),
				started_at: Some("2026-01-03T09:00:00Z".into()),
				..row(AppealStatus::Unavailable)
			};
			let mut tester = tester(move || AttemptTile(navigation.clone(), row.clone()));
			assert!(tester.tree().contains("Started 3 January"), "{status:?}");
			assert_eq!(
				tester.find_all(&button("Carry on")).len(),
				usize::from(status == AttemptStatus::CollectingEvidence)
			);
			tester.tap(&button(name)).unwrap();
			let page = Route::from(Action {
				action: "the-action".into(),
			});
			assert_eq!(moved.current(), page, "{name}");
		}
	}

	#[test]
	fn an_unfinished_attempt_that_cannot_go_on_says_so_and_offers_no_way_on() {
		for (can_continue, says, never) in [
			(true, "In progress", "Not finished"),
			(false, "Not finished", "In progress"),
		] {
			let shown = tile(AttemptRow {
				status: AttemptStatus::CollectingEvidence,
				can_continue,
				action_id: Some("the-action".into()),
				..row(AppealStatus::Unavailable)
			});
			assert!(shown.tree().contains(says) && !shown.tree().contains(never));
			let offered = shown.find_all(&button("Carry on")).len();
			assert_eq!(offered, usize::from(can_continue), "{says}");
			// Its page says why.
			assert!(shown.find(&button("Visit the market")).is_ok());
		}
	}

	#[test]
	fn an_attempt_that_waits_for_an_app_names_it_and_asks_for_nothing() {
		// The App can still answer once the attempt takes no new proof.
		for can_continue in [true, false] {
			let shown = tile(AttemptRow {
				status: AttemptStatus::CollectingEvidence,
				can_continue,
				waiting_for: Some("Trail Log".into()),
				action_id: Some("the-action".into()),
				..row(AppealStatus::Unavailable)
			});
			assert!(shown.find(&Finder::text("Waiting for Trail Log")).is_ok());
			for other in ["Not finished", "In progress", "Carry on"] {
				assert!(!shown.tree().contains(other), "{other}");
			}
			assert!(shown.find(&button("Visit the market")).is_ok());
		}
	}

	#[test]
	fn an_attempt_without_a_page_opens_nothing() {
		let shown = tile(AttemptRow {
			status: AttemptStatus::CollectingEvidence,
			can_continue: true,
			action_title: String::new(),
			..row(AppealStatus::Unavailable)
		});
		assert!(shown.find(&Finder::text("An action you tried")).is_ok());
		assert!(shown.find_all(&button("An action you tried")).is_empty());
		assert!(shown.find_all(&button("Carry on")).is_empty());
	}

	#[test]
	fn only_a_reviewer_is_offered_the_review_queue() {
		for (answer, offered) in [(Some(true), 1), (Some(false), 0), (None, 0)] {
			let navigation = Navigation::new(Route::Me);
			let mut tester = tester(move || {
				if let Some(answer) = answer {
					leptoskit::query::use_query_client().set_query_data(
						&query_scope::<CanReview>(),
						CanReview {}.into(),
						answer,
					);
				}
				Page::builder().navigation(&navigation).build()
			});
			tester.resize(390.0, 3000.0).unwrap();
			tester.pump();
			assert_eq!(tester.find_all(&button("Review proof")).len(), offered);
			assert_eq!(tester.find_all(&button("Appeals on your actions")).len(), 1);
		}
	}

	#[test]
	fn appeals_that_wait_are_named_at_the_top_instead_of_the_usual_link() {
		for (count, says) in [
			(None, None),
			(Some(0), None),
			(Some(1), Some("1 appeal is waiting for your answer")),
			(Some(3), Some("3 appeals are waiting for your answer")),
		] {
			let navigation = Navigation::new(Route::Me);
			let moved = navigation.clone();
			let mut tester = tester(move || {
				if let Some(count) = count {
					leptoskit::query::use_query_client().set_query_data(
						&query_scope::<CountWaitingAppeals>(),
						CountWaitingAppeals {}.into(),
						count,
					);
				}
				Page::builder().navigation(&navigation).build()
			});
			tester.resize(390.0, 3000.0).unwrap();
			tester.pump();
			let link = tester.find_all(&button("Appeals on your actions")).len();
			assert_eq!(link, usize::from(says.is_none()), "{count:?}");
			assert_eq!(tester.tree().contains("waiting for your answer"), link == 0);
			let Some(says) = says else {
				assert!(tester.find_all(&button("Open appeals")).is_empty());
				continue;
			};
			let line = tester.find(&Finder::text(says)).unwrap().frame;
			let wallet = tester.find(&Finder::text("Payout wallet")).unwrap().frame;
			assert!(line.y < wallet.y, "{count:?}");
			tester.tap(&button("Open appeals")).unwrap();
			assert_eq!(moved.current(), Route::Appeals);
		}
	}

	#[test]
	fn an_empty_attempt_list_has_no_appeal_form() {
		let navigation = Navigation::new(Route::Me);
		let tester = tester(move || {
			leptoskit::query::use_query_client().set_query_data(
				&query_scope::<ListMyAttempts>(),
				ListMyAttempts {}.into(),
				Vec::new(),
			);
			Page::builder().navigation(&navigation).build()
		});
		assert!(
			tester
				.find(&Finder::text(
					"You haven't tried an action yet. Find one in Do."
				))
				.is_ok()
		);
		assert!(tester.find_all(&button("Appeal")).is_empty());
		assert!(
			tester
				.find_all(&Finder::label("What should they know?"))
				.is_empty()
		);
	}

	const EMAILED: &str = "Verily emails you when a result comes later, and before a reward you haven't collected runs out.";
	const NOT_EMAILED: &str = "Verily doesn't email you about results or rewards.";
	const STOP: &str = "Don't email me";
	const START: &str = "Email me";

	/// The page of somebody with these attempts and this setting, once the server
	/// has said so.
	fn visit(attempts: Option<Vec<AttemptRow>>, emails: Option<EmailSetting>) -> Visit {
		let mut page = Visit::open(Route::Me, |_| {});
		if let Some(attempts) = attempts {
			let scope = query_scope::<ListMyAttempts>();
			page.client
				.set_query_data(&scope, ListMyAttempts {}.into(), attempts);
		}
		if let Some(emails) = emails {
			let scope = query_scope::<GetResultEmails>();
			page.client
				.set_query_data(&scope, GetResultEmails {}.into(), emails);
		}
		page.ui.pump();
		page
	}

	#[test]
	fn the_emails_about_results_can_be_changed_under_the_attempts() {
		let one = || Some(vec![row(AppealStatus::Unavailable)]);
		for (attempts, emails, says, offers) in [
			(one(), Some(EmailSetting::On), Some(EMAILED), Some(STOP)),
			(
				one(),
				Some(EmailSetting::Off),
				Some(NOT_EMAILED),
				Some(START),
			),
			(one(), Some(EmailSetting::Unavailable), None, None),
			(one(), None, None, None),
			// There's no result to hear about, or nobody knows of one.
			(Some(Vec::new()), Some(EmailSetting::On), None, None),
			(None, Some(EmailSetting::On), None, None),
		] {
			let case = format!("{emails:?} with {attempts:?}");
			let mut page = visit(attempts, emails);
			for answered in [false, true] {
				if answered {
					page.answer();
				}
				for line in [EMAILED, NOT_EMAILED] {
					assert_eq!(page.shows(line), usize::from(says == Some(line)), "{case}");
				}
				for name in [STOP, START] {
					let shown = usize::from(offers == Some(name));
					assert_eq!(page.state(name).len(), shown, "{case}: {name}");
				}
			}
			let Some(line) = says else {
				continue;
			};
			let below = ["Visit the market", line, "Payouts"]
				.map(|text| page.ui.find(&Finder::text(text)).unwrap().frame.y);
			assert!(below.is_sorted(), "{case}: {below:?}");
		}
	}

	#[test]
	fn one_button_turns_the_emails_about_results_off_and_on_and_keeps_the_focus() {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let calls = sent.clone();
		let server = MutationScope::new(move |set: SetResultEmails| {
			calls.lock().unwrap().push(set.on);
			std::future::ready(Ok(if set.on {
				EmailSetting::On
			} else {
				EmailSetting::Off
			}))
		});
		let mut known = false;
		let mut ui = crate::partner_test::tester(move || {
			if !known {
				let scope = query_scope::<GetResultEmails>();
				let client = leptoskit::query::use_query_client();
				client.set_query_data(&scope, GetResultEmails {}.into(), EmailSetting::On);
				known = true;
			}
			View().children(emails(server.clone()))
		});
		let node = |ui: &WidgetTester, name: &str| {
			let frame = ui.find(&button(name)).unwrap().frame;
			let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
			ui.surface().hit_test(x, y).unwrap()
		};
		let focus = node(&ui, STOP);
		for (press, says, next) in [(STOP, NOT_EMAILED, START), (START, EMAILED, STOP)] {
			ui.tap(&button(press)).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			ui.find(&Finder::text(says)).unwrap();
			assert_eq!(node(&ui, next), focus);
		}
		assert_eq!(*sent.lock().unwrap(), [false, true]);
	}

	#[test]
	fn emails_about_results_that_could_not_be_turned_off_say_so_and_stay_on() {
		const UNSAVED: &str = "We couldn't save that. Try again.";
		let attempts = vec![row(AppealStatus::Unavailable)];
		let mut page = visit(Some(attempts), Some(EmailSetting::On));
		page.press(STOP, 0);
		assert_eq!(page.sent::<SetResultEmails>(), 1);
		assert_eq!(page.state("Saving…"), [ButtonState::BUSY]);
		page.answer();
		assert_eq!((page.shows(EMAILED), page.shows(UNSAVED)), (1, 1));
		assert_eq!(page.state(STOP), [ButtonState::Ready]);
		page.leave();
		page.enter();
		assert_eq!((page.shows(EMAILED), page.shows(UNSAVED)), (1, 0));
	}
}
