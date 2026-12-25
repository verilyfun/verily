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
use leptoskit::query::QueryHandle;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use verily_ink::sketches;

use crate::availability;
use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::AppealReceipt;
use crate::model::AppealStatus;
use crate::model::AttemptRow;
use crate::model::AttemptStatus;
use crate::model::NoReward;
use crate::model::PayoutRow;
use crate::model::PayoutStatus;
use crate::model::WalletLink;
use crate::ops::CanReview;
use crate::ops::ListMyAttempts;
use crate::ops::ListMyPayouts;
use crate::ops::SubmitAppeal;
use crate::ops::WalletStatus;
use crate::routes::Action;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;
use crate::wallet::LinkFault;
use crate::wallet::begin_link;
use crate::wallet::mobile_link_supported;

/// Attempts, payouts, the wallet card, and the links out.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let attempts = use_rpc_query(|| ListMyAttempts {});
	let payouts = use_rpc_query(|| ListMyPayouts {});
	let wallet = use_rpc_query(|| WalletStatus {});
	let can_review = use_rpc_query(|| CanReview {});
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
						),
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
						.child(
							chrome::Quiet::builder()
								.label(l10n.me_link_appeals())
								.on_press(move || appeals.navigate(Route::Appeals))
								.seed(402)
								.build(),
						),
				),
		)
		.build()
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

/// `Started 3 January, 09:00 UTC` and the like, or nothing without a date.
fn dated(instant: Option<&str>, l10n: &L10n) -> Option<String> {
	instant.and_then(|at| availability::words(at, availability::now(), l10n))
}

/// One attempt, whose title opens the action. A verified one gets the stamp, and
/// says why it won nothing; one with a person says so in violet; an appeal, when
/// the server allows it, stays on this card.
#[component]
fn AttemptTile(navigation: Navigation, row: AttemptRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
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
	let carry_on = open
		.filter(|_| row.status == AttemptStatus::CollectingEvidence)
		.map(|open| {
			chrome::Quiet::builder()
				.label(l10n.me_attempt_continue())
				.on_press(open)
				.seed(seed + 7)
				.build()
		});
	let started = dated(row.started_at.as_deref(), &l10n)
		.map(|date| chrome::Muted(l10n.me_attempt_started(&date)));
	let no_reward = row.no_reward.map(|reason| {
		chrome::Body(match reason {
			NoReward::AllTaken => l10n.reward_outcome_pool_empty(),
			NoReward::AccountLimit => l10n.reward_outcome_account_limit(),
			NoReward::Ended => l10n.reward_outcome_pool_ended(),
		})
	});
	let words = match row.status {
		AttemptStatus::CollectingEvidence => l10n.attempt_status_collecting_evidence(),
		AttemptStatus::Verifying => l10n.attempt_status_verifying(),
		AttemptStatus::PendingReview => l10n.attempt_status_pending_review(),
		AttemptStatus::Verified => l10n.attempt_status_verified(),
		AttemptStatus::Rejected => l10n.action_rejected_body(),
		AttemptStatus::CapacityReached => l10n.attempt_status_capacity_reached(),
	};
	let status = match row.status {
		AttemptStatus::Verified => View()
			.class(theme::ROW)
			.child(
				View()
					.class("-rotate-[8deg]")
					.child(sketches::stamp(72.0, seed + 1)),
			)
			.child(chrome::Label(words)),
		AttemptStatus::PendingReview => chrome::Chip(Role::Review, words, seed + 1),
		AttemptStatus::CollectingEvidence | AttemptStatus::Verifying => chrome::ProofRow::builder()
			.text(words)
			.outcome(chrome::Outcome::Open)
			.seed(seed + 1)
			.build(),
		AttemptStatus::Rejected | AttemptStatus::CapacityReached => chrome::Label(words),
	};
	let appeal = match row.appeal {
		AppealStatus::Available => Some(AppealForm(row.id.clone())),
		AppealStatus::Pending => Some(chrome::Chip(
			Role::Review,
			l10n.me_appeal_pending(),
			seed + 5,
		)),
		AppealStatus::Accepted => Some(chrome::Muted(l10n.me_appeal_accepted())),
		AppealStatus::Rejected => Some(chrome::Muted(l10n.action_appeal_rejected())),
		AppealStatus::Unavailable => None,
	};
	chrome::Card(
		seed,
		Fragment::new()
			.with(View().class("gap-1").child(title).children(started))
			.with(status)
			.with(no_reward)
			.with(carry_on)
			.with(appeal),
	)
}

/// The localized status already includes the amount.
#[component]
fn PayoutTile(row: PayoutRow) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&row.id);
	let amount = row.amount_label;
	let status = match row.status {
		PayoutStatus::AwaitingWallet => l10n.payout_awaiting_wallet(&amount),
		PayoutStatus::OnItsWay => l10n.payout_on_its_way(&amount),
		PayoutStatus::Released => l10n.payout_released(&amount),
		PayoutStatus::HeldForReview => l10n.payout_held_for_review(&amount),
		PayoutStatus::Failed => l10n.payout_failed(&amount),
		PayoutStatus::Expired => l10n.payout_expired(&amount),
	};
	let outcome = match row.status {
		PayoutStatus::HeldForReview => chrome::Chip(Role::Review, status, seed + 2),
		PayoutStatus::Released => chrome::Chip(Role::Reward, status, seed + 2),
		_ => chrome::Body(status),
	};
	// Nobody pays it after that.
	let link_by = dated(row.link_wallet_by.as_deref(), &l10n)
		.map(|date| chrome::Body(l10n.me_payout_payable_until(&date)));
	chrome::Card(
		seed,
		Fragment::new()
			.with(chrome::Title(row.action_title))
			.with(outcome)
			.with(link_by),
	)
}

/// Contest one decision: the reason stays on this attempt.
#[component]
fn AppealForm(attempt_id: String) -> Element {
	appeal_form(attempt_id, mutation_scope::<SubmitAppeal>())
}

fn appeal_form(
	attempt_id: String,
	scope: leptoskit::query::MutationScope<SubmitAppeal, AppealReceipt, FnError>,
) -> Element {
	let l10n = use_l10n();
	let key = format!("me.appeal.{attempt_id}");
	let reason = remember(&format!("{key}.reason"), String::new);
	let open = remember(&format!("{key}.open"), || false);
	let sent = remember(&format!("{key}.sent"), || false);
	let submit = mutation(
		&format!("{key}.submit"),
		scope.with_on_success_async(move |args| async move {
			sent.set(true);
			open.set(false);
			reason.set(String::new());
			args.client
				.invalidate_scope(&query_scope::<ListMyAttempts>())
				.await;
		}),
	);
	if sent.get() {
		return chrome::Chip(Role::Review, l10n.me_appeal_pending(), 209);
	}
	if !open.get() {
		return View()
			.class(theme::STACK)
			.child(chrome::Body(l10n.action_appeal_invite()))
			.child(
				chrome::Quiet::builder()
					.label(l10n.me_appeal())
					.seed(201)
					.on_press(move || open.set(true))
					.build(),
			);
	}
	let pending = submit.is_pending();
	let disabled = pending || !crate::model::valid_appeal_reason(&reason.get());
	View()
		.class(theme::STACK)
		.child(chrome::Title(l10n.me_appeal_title()))
		.child(chrome::Muted(l10n.me_appeal_body()))
		.child(
			chrome::Field::builder()
				.label(l10n.me_appeal_reason_label())
				.placeholder(l10n.me_appeal_reason_hint())
				.value(reason.get())
				.seed(205)
				.disabled(pending)
				.on_change(move |next: &str| {
					if !submit.is_pending() {
						reason.set(next.to_owned());
					}
				})
				.build(),
		)
		.child(chrome::Muted(l10n.me_appeal_reason_helper()))
		.child(
			View()
				.class(theme::STACK)
				.child(
					chrome::Primary::builder()
						.label(l10n.me_appeal_send())
						.seed(207)
						.disabled(disabled)
						.on_press(move || {
							if submit.is_pending()
								|| !crate::model::valid_appeal_reason(&reason.get())
							{
								return;
							}
							submit.mutate(SubmitAppeal {
								attempt_id: attempt_id.clone(),
								reason: reason.get().trim().to_owned(),
							});
						})
						.build(),
				)
				.child(
					chrome::Quiet::builder()
						.label(l10n.me_appeal_cancel())
						.seed(211)
						.disabled(pending)
						.on_press(move || open.set(false))
						.build(),
				),
		)
		.child(Show(
			move || submit.is_error(),
			move || chrome::Body(l10n.me_appeal_failed()),
		))
}

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::native::Role as AriaRole;
	use leptoskit::query::{MutationScope, QueryClient};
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
			action_id: None,
			started_at: None,
			no_reward: None,
		}
	}

	fn tile(row: AttemptRow) -> WidgetTester {
		tester(move || AttemptTile(Navigation::new(Route::Me), row.clone()))
	}

	fn settle(tester: &mut WidgetTester, text: &str) {
		let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
		loop {
			crate::test_runtime::settle();
			tester.pump();
			if !tester.find_all(&Finder::text(text)).is_empty() {
				tester.pump();
				return;
			}
			assert!(
				std::time::Instant::now() < until,
				"waiting for {text}: {}",
				tester.tree()
			);
			std::thread::sleep(std::time::Duration::from_millis(1));
		}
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
		let mut tester = tile(row(AppealStatus::Available));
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
		assert!(
			tester.tap(&button("Send appeal")).is_err(),
			"blank appeal is disabled"
		);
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
	fn an_attempt_without_a_page_opens_nothing() {
		let shown = tile(AttemptRow {
			status: AttemptStatus::CollectingEvidence,
			action_title: String::new(),
			..row(AppealStatus::Unavailable)
		});
		assert!(shown.find(&Finder::text("An action you tried")).is_ok());
		assert!(shown.find_all(&button("An action you tried")).is_empty());
		assert!(shown.find_all(&button("Carry on")).is_empty());
	}

	#[test]
	fn a_verified_attempt_says_why_it_won_nothing() {
		let l10n = crate::l10n::L10n::new(&[]);
		for (reason, words) in [
			(NoReward::AllTaken, l10n.reward_outcome_pool_empty()),
			(NoReward::AccountLimit, l10n.reward_outcome_account_limit()),
			(NoReward::Ended, l10n.reward_outcome_pool_ended()),
		] {
			let shown = tile(AttemptRow {
				status: AttemptStatus::Verified,
				no_reward: Some(reason),
				..row(AppealStatus::Unavailable)
			});
			assert!(shown.find(&Finder::text(words)).is_ok(), "{reason:?}");
		}
	}

	#[test]
	fn a_payout_says_until_when_a_wallet_can_be_linked() {
		let payout = |link_wallet_by: Option<&str>| PayoutRow {
			id: "payout".into(),
			action_title: "Visit the market".into(),
			amount_label: "5 USDC".into(),
			status: PayoutStatus::AwaitingWallet,
			link_wallet_by: link_wallet_by.map(ToOwned::to_owned),
		};
		let waiting = payout(Some("2026-01-03T09:00:00Z"));
		let shown = tester(move || PayoutTile(waiting.clone()));
		assert!(shown.tree().contains("Link a wallet by 3 January"));
		let without = payout(None);
		let shown = tester(move || PayoutTile(without.clone()));
		assert!(!shown.tree().contains("Link a wallet by"));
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

	#[test]
	fn drafts_belong_to_their_attempt_and_submit_uses_the_selected_id() {
		let active = Arc::new(Mutex::new("first".to_owned()));
		let selected = active.clone();
		let submitted = Arc::new(Mutex::new(Vec::new()));
		let requests = submitted.clone();
		let scope = MutationScope::new(move |input: SubmitAppeal| {
			requests
				.lock()
				.unwrap()
				.push((input.attempt_id, input.reason));
			std::future::ready(Ok(AppealReceipt {
				id: "stored".into(),
			}))
		});
		let mut tester =
			tester(move || appeal_form(selected.lock().unwrap().clone(), scope.clone()));
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		tester
			.enter_text(&Finder::label("What should they know?"), "First draft")
			.unwrap();
		tester.pump();
		tester.tap(&button("Cancel")).unwrap();
		tester.pump();
		assert!(
			tester
				.find_all(&Finder::label("What should they know?"))
				.is_empty()
		);
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("First draft")
		);
		*active.lock().unwrap() = "second".into();
		tester.pump();
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		assert!(tester.tree().contains("What should they know?"));
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("")
		);
		tester
			.enter_text(
				&Finder::label("What should they know?"),
				" Second explanation ",
			)
			.unwrap();
		tester.pump();
		tester.tap(&button("Send appeal")).unwrap();
		settle(&mut tester, "Appeal sent · waiting for the creator");
		assert_eq!(
			*submitted.lock().unwrap(),
			[("second".to_owned(), "Second explanation".to_owned())]
		);
		*active.lock().unwrap() = "first".into();
		tester.pump();
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("First draft")
		);
	}

	#[test]
	fn a_failed_send_keeps_the_draft_and_can_be_retried() {
		let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
		let offline = fail.clone();
		let scope = MutationScope::new(move |_input: SubmitAppeal| {
			std::future::ready(if offline.load(std::sync::atomic::Ordering::SeqCst) {
				Err(leptoskit::rpc::FnError::Server("unavailable".into()))
			} else {
				Ok(AppealReceipt {
					id: "stored".into(),
				})
			})
		});
		let mut tester = tester(move || appeal_form("attempt".into(), scope.clone()));
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		tester
			.enter_text(
				&Finder::label("What should they know?"),
				"Please check the ending.",
			)
			.unwrap();
		tester.pump();
		tester.tap(&button("Send appeal")).unwrap();
		settle(
			&mut tester,
			"We couldn't send your appeal. Please try again.",
		);
		assert_eq!(
			tester
				.find(&Finder::label("What should they know?"))
				.unwrap()
				.props
				.value
				.as_deref(),
			Some("Please check the ending.")
		);
		fail.store(false, std::sync::atomic::Ordering::SeqCst);
		tester.tap(&button("Send appeal")).unwrap();
		settle(&mut tester, "Appeal sent · waiting for the creator");
		assert!(tester.find_all(&button("Send appeal")).is_empty());
	}

	#[test]
	fn a_send_runs_where_the_screen_renders() {
		let rendered_on = Arc::new(Mutex::new(None));
		let callback_thread = rendered_on.clone();
		let scope = MutationScope::new(move |_: SubmitAppeal| {
			*callback_thread.lock().unwrap() = Some(std::thread::current().id());
			std::future::ready(Ok::<_, leptoskit::rpc::FnError>(AppealReceipt {
				id: "stored".into(),
			}))
		});
		let mut tester = tester(move || appeal_form("attempt".into(), scope.clone()));
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		tester
			.enter_text(&Finder::label("What should they know?"), "Please check it.")
			.unwrap();
		tester.pump();
		tester.tap(&button("Send appeal")).unwrap();
		settle(&mut tester, "Appeal sent · waiting for the creator");
		assert_eq!(
			*rendered_on.lock().unwrap(),
			Some(std::thread::current().id()),
			"the send ran on another thread while the screen rendered here"
		);
	}

	#[test]
	fn pending_send_disables_repeated_submission_and_cancel() {
		let scope = MutationScope::new(|_: SubmitAppeal| {
			std::future::pending::<Result<AppealReceipt, leptoskit::rpc::FnError>>()
		});
		let mut tester = tester(move || appeal_form("attempt".into(), scope.clone()));
		tester.tap(&button("Appeal")).unwrap();
		tester.pump();
		tester
			.enter_text(&Finder::label("What should they know?"), "Please check it.")
			.unwrap();
		tester.pump();
		tester.tap(&button("Send appeal")).unwrap();
		tester.pump();
		assert!(tester.tap(&button("Send appeal")).is_err());
		assert!(tester.tap(&button("Cancel")).is_err());
		assert!(
			tester
				.enter_text(
					&Finder::label("What should they know?"),
					"Changed while sending"
				)
				.is_err()
		);
	}
}
