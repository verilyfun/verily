//! A draft's reward on its way into escrow: the Fund button, and what came of
//! pressing it.
//!
//! A wallet's word proves nothing, and Solana needs a while to make anything
//! final, so the page asks the server until the server has seen the escrow.
//! That takes no signature. It starts when the wallet has sent, and whenever
//! someone opens a draft that still waits for its escrow, on any device.
//!
//! The Android app opens a wallet app, and a browser asks a wallet that's in it.
//! Without either, the page says so as soon as a reward is asked for, leads to the
//! phone, and looks whether it's funded.

use std::sync::Arc;
use std::time::Duration;

use leptoskit::native::Live;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::FocusManager;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryFilter;
use leptoskit::query::try_sleep;
use leptoskit::query::use_query_client;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::call;

use super::budget;
use super::notice::Notice;
use super::schedule::Schedule;
use super::status;
use crate::chrome;
use crate::escrow;
use crate::follow::Follow;
use crate::handoff;
use crate::handoff::Device;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::DraftFunding;
use crate::model::RewardPoolStatusView;
use crate::model::RewardSupport;
use crate::ops::ConfirmRewardFunding;
use crate::ops::GetDraft;
use crate::ops::GetRewardSupport;
use crate::state::query_scope;
use crate::state::use_visit_query;
use crate::theme;
use crate::wallet;
use crate::wallet::BrowserWallet;
use crate::wallet::LinkFault;
use crate::wallet::Purpose;
use crate::wallet::StepFault;
use crate::wallet_choice;
use crate::wallet_choice::WalletChoice;

/// The waits between two checks, in seconds: three minutes in all, which is
/// long enough for what a wallet sent to become final. If nothing came by then,
/// the wallet can still open the escrow until five minutes after it was asked.
/// So the page doesn't say that it failed, and offers another check.
const WAITS: [u64; 14] = [2, 3, 5, 8, 10, 10, 12, 15, 15, 15, 20, 20, 20, 25];

/// How long after a wallet answered to look once more. The server gives it five
/// minutes from before that, by a clock that runs a little behind.
const LAPSED_AFTER: Duration = Duration::from_secs(320);

/// How often a page without a wallet reads the draft again, to see whether its
/// reward is being funded on the phone, and how many times in one visit: for a
/// quarter of an hour. Coming back to the page reads it again after that too.
const LOOK_EVERY: Duration = Duration::from_secs(10);
const LOOKS: u32 = 90;

/// What this visit to the page knows about the escrow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Progress {
	/// Nobody has looked yet.
	#[default]
	Unknown,
	/// Nothing is on its way: no wallet was asked, or nothing came of it.
	Idle,
	/// The server is being asked, and has seen the escrow if it has `landed`.
	Checking { landed: bool },
	/// Checking stopped, and it may still arrive.
	Unsettled,
	/// The escrow there is not this reward's.
	Mismatch,
}

impl Progress {
	/// Whether another signature has to wait: an escrow could be on its way, or
	/// money is in one already.
	fn holds(self) -> bool {
		matches!(self, Self::Checking { .. } | Self::Mismatch)
	}
}

/// What one check says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
	Funded,
	/// It's on chain and could still be dropped.
	Landed,
	/// It isn't there, and could still arrive.
	Absent,
	/// It isn't there and can't arrive any more, so the draft is free again.
	Lapsed,
	Mismatch,
	/// The reward no longer waits for an escrow.
	Over,
	/// The check failed, so it says nothing.
	Unread,
}

/// Funds the draft's reward and follows it for as long as the page is open.
#[derive(Clone)]
pub(super) struct Funding {
	client: QueryClient,
	schedule: Schedule,
	progress: RwSignal<Progress>,
	/// How often this visit has asked a wallet. [`Funding::look_later`] tells by
	/// it whether another try began while its answer was on the way.
	tries: RwSignal<u32>,
	/// What the last try or check came to, in words.
	notice: RwSignal<Option<&'static str>>,
	/// What rewards are like on this server, once it has said so.
	support: Option<RewardSupport>,
	/// Whether the reward had an amount at any time in this visit.
	wanted: RwSignal<bool>,
	/// Whether [`Funding::watch`] has begun in this visit.
	watched: RwSignal<bool>,
	/// The editor's own notice, by its buttons. It can ask for the funding.
	editor: Notice,
	/// The card for an escrow that isn't this reward's, and where focus goes when
	/// that card leaves.
	card: escrow::CardState,
	status: FocusRequest,
	choice: WalletChoice,
	l10n: L10n,
}

impl Funding {
	pub fn new(key: &str, schedule: Schedule, editor: Notice) -> Self {
		Self {
			client: use_query_client(),
			schedule,
			// These go when the page does, and that ends the checks.
			progress: remember_keyed(key, Progress::default),
			tries: remember_keyed(key, || 0),
			notice: remember_keyed(key, || None),
			support: use_visit_query(GetRewardSupport {}).data(),
			wanted: remember_keyed(key, || false),
			watched: remember_keyed(key, || false),
			editor,
			card: escrow::CardState::new(key),
			status: FocusRequest::new(),
			choice: WalletChoice {
				open: remember_keyed(key, || false),
				follow: Follow::of(&format!("{key}.fund")),
			},
			l10n: use_l10n(),
		}
	}

	pub fn is_checking(&self) -> bool {
		matches!(self.progress.get(), Progress::Checking { .. })
	}

	pub fn is_mismatched(&self) -> bool {
		self.progress.get() == Progress::Mismatch
	}

	/// Whether this server refuses to fund any reward.
	fn refuses_all(&self) -> bool {
		self.support == Some(RewardSupport::Off)
	}

	/// Tells whether that's still so, also after this visit.
	pub fn still_refuses_all(&self) -> impl Fn() -> bool + Clone + Send + Sync + use<> {
		let client = self.client.clone();
		move || {
			client.get_query_data(
				&query_scope::<GetRewardSupport>(),
				&GetRewardSupport {}.into(),
			) == Some(RewardSupport::Off)
		}
	}

	/// Whether nobody can fund the reward, because this server has none. An escrow
	/// that was asked for can still turn up.
	pub fn is_off(&self) -> bool {
		self.refuses_all() && self.schedule.funding.get() == DraftFunding::Editable
	}

	/// Whether the form asks for a reward's `amount`. A server without rewards
	/// offers none, but what is there already has to be taken out, and the field
	/// stays under the hands of who does that.
	pub fn asks_for(&self, amount: &str) -> bool {
		if is_written(amount) && !self.wanted.get_untracked() {
			self.wanted.set(true);
		}
		!self.is_off() || self.wanted.get_untracked()
	}

	/// Says above the reward's fields, or in their place, that nobody can fund one.
	pub fn unavailable(&self, amount: &str) -> Option<Element> {
		self.is_off().then(|| {
			chrome::Body(if is_written(amount) {
				self.l10n.editor_reward_unavailable()
			} else {
				self.l10n.funding_unavailable()
			})
		})
	}

	/// What a reward is, and that its money isn't real where it isn't. It's under
	/// the fields and above the way to fund them, so one time is enough for both.
	/// What was funded before can be real money, whatever the server uses now.
	pub fn about(&self) -> Vec<Element> {
		let test_money = self.support == Some(RewardSupport::TestMoney)
			&& self.schedule.funding.get() == DraftFunding::Editable;
		std::iter::once(self.l10n.editor_reward_help())
			.chain(test_money.then(|| self.l10n.editor_reward_test_money()))
			.map(chrome::Body)
			.collect()
	}

	/// Checks a draft that was already waiting for its escrow when it opened, and
	/// lets go of an escrow that didn't match once the draft no longer waits.
	pub fn resume(&self, action_id: &str) {
		match (self.schedule.funding.get(), self.progress.get()) {
			(DraftFunding::AwaitingFunding, Progress::Unknown) => self.check(action_id),
			(DraftFunding::AwaitingFunding, _) => {}
			// Another device learned that nothing came of it. The next try there
			// is looked at afresh.
			(DraftFunding::Editable, Progress::Unsettled) => {
				self.notice.set(None);
				self.progress.set(Progress::Unknown);
			}
			(funding, Progress::Mismatch) => {
				// Funded instead, it matched after all, and the page says so.
				let gone = funding == DraftFunding::Editable;
				self.notice
					.set(gone.then(|| self.l10n.funding_mismatch_gone()));
				self.progress.set(Progress::Unknown);
				if self.editor.text() == self.l10n.editor_escrow_mismatch() {
					self.editor.set(String::new());
				}
				if self.card.was_followed() {
					self.status.request();
				}
			}
			_ => {}
		}
	}

	/// Asks the wallet to fund the reward as `revision` of the draft has it, and
	/// then checks until it's there. In a browser that's the `chosen` one.
	fn start(&self, action_id: &str, revision: i64, chosen: Option<BrowserWallet>) {
		if self.schedule.pending.get_untracked() || self.progress.get_untracked().holds() {
			return;
		}
		self.choice.close();
		self.lead_to_status();
		self.schedule.pending.set(true);
		self.tries.set(self.tries.get_untracked() + 1);
		self.notice.set(None);
		self.card.forget();
		if self.progress.get_untracked() == Progress::Unknown {
			self.progress.set(Progress::Idle);
		}
		let funding = self.clone();
		let id = action_id.to_owned();
		// What they typed goes when its creator signs out.
		let pending = self.schedule.pending;
		let same_session = move || pending.try_get_untracked().is_some();
		let action = action_id.to_owned();
		wallet::begin_fund_escrow(chosen, action, revision, same_session, move |result| {
			let _ = funding.schedule.pending.try_set(false);
			if funding.lets_go() {
				return;
			}
			if matches!(&result, Err(StepFault::Refused(error)) if error.message() == "revisionConflict")
			{
				// The server prepared nothing. The newer version may be on its way
				// into escrow already, so it's looked at afresh.
				let _ = funding.progress.try_set(Progress::Unknown);
			} else if !matches!(result, Err(StepFault::Unsent(LinkFault::Unsupported))) {
				// Until the server answers, it may have fixed the terms already.
				// Without a wallet it wasn't asked.
				funding.schedule.set_funding(DraftFunding::AwaitingFunding);
				funding.look_later(id.clone());
			}
			status::refresh(&funding.client);
			let fault = match result {
				Ok(signature) => return funding.follow(id, signature.unwrap_or_default()),
				// There's an escrow already, so it only needs looking at.
				Err(StepFault::Refused(error))
					if matches!(error.message(), "escrowExists" | "rewardTermsLocked") =>
				{
					return funding.follow(id, String::new());
				}
				Err(fault) => fault,
			};
			// The escrow of the wallet that was asked first may be on its way.
			if matches!(&fault, StepFault::Refused(error) if error.message() == "fundingPending") {
				funding.follow(id, String::new());
			}
			// An earlier try can still be on its way, so `progress` stays.
			let _ = funding
				.notice
				.try_set(Some(fault_words(&fault, &funding.l10n)));
		});
	}

	/// Moves the focus to what becomes of a press. A browser takes it from a button
	/// that leaves or is disabled, and puts it at the top of the page.
	fn lead_to_status(&self) {
		if handoff::device() == Device::Browser {
			self.status.request();
		}
	}

	/// Looks for the escrow again, without a signature.
	fn check(&self, action_id: &str) {
		self.follow(action_id.to_owned(), String::new());
	}

	/// Whether the creator has signed out, so that nothing more may be asked or
	/// said. What they typed is gone then, but the page can still be there for
	/// whoever signs in next. If that's the creator again, it looks afresh.
	fn lets_go(&self) -> bool {
		let gone = self.schedule.pending.try_get_untracked().is_none();
		if gone {
			let _ = self.progress.try_set(Progress::Unknown);
		}
		gone
	}

	/// Checks until the server is certain, the waits run out, the page goes, or its
	/// creator signs out. `signature` is only for the server's records.
	fn follow(&self, action_id: String, signature: String) {
		// The page may be gone by now. Its next visit checks for itself.
		if !matches!(
			self.progress.try_get_untracked(),
			Some(Progress::Unknown | Progress::Idle | Progress::Unsettled | Progress::Mismatch)
		) {
			return;
		}
		self.notice.set(None);
		self.card.forget();
		self.progress.set(Progress::Checking { landed: false });
		let funding = self.clone();
		Executor::spawn_local(async move {
			let mut waits = WAITS.into_iter();
			let last = loop {
				if funding.lets_go() || funding.progress.try_get_untracked().is_none() {
					return;
				}
				let seen = check_once(&action_id, &signature).await;
				let landed = match seen {
					Seen::Landed => true,
					Seen::Absent => false,
					// It says nothing, so what was seen before still stands.
					Seen::Unread => {
						funding.progress.try_get_untracked()
							== Some(Progress::Checking { landed: true })
					}
					_ => break seen,
				};
				let checking = Progress::Checking { landed };
				if funding.progress.try_get_untracked() != Some(checking) {
					// A write to a page that has gone hands the value back.
					if funding.progress.try_set(checking).is_some() {
						return;
					}
				}
				let Some(wait) = waits.next() else {
					break seen;
				};
				if try_sleep(Duration::from_secs(wait)).await.is_err() {
					break Seen::Unread;
				}
			};
			funding.settle(last);
		});
	}

	/// Looks once more when nothing the wallet was given can open the escrow any
	/// more. Until then the server keeps the draft as it is, also for a creator
	/// who declined. It holds nothing up, and speaks only if it learns something.
	fn look_later(&self, action_id: String) {
		let funding = self.clone();
		Executor::spawn_local(async move {
			if try_sleep(LAPSED_AFTER).await.is_err() || !funding.is_left_waiting() {
				return;
			}
			let tries = funding.tries.try_get_untracked();
			let seen = check_once(&action_id, "").await;
			// A try that began meanwhile can still land, whatever this says.
			if !funding.is_left_waiting() || funding.tries.try_get_untracked() != tries {
				return;
			}
			match seen {
				Seen::Landed => funding.follow(action_id, String::new()),
				Seen::Absent | Seen::Unread => {
					let _ = funding.progress.try_set(Progress::Unsettled);
				}
				_ => funding.settle(seen),
			}
		});
	}

	/// Whether the page is there and its draft waits for an escrow, while no
	/// wallet is open and nothing looks for it. The page can still be there when its
	/// creator has signed out, but not what they typed.
	fn is_left_waiting(&self) -> bool {
		self.progress
			.try_get_untracked()
			.is_some_and(|progress| !progress.holds())
			&& self.schedule.pending.try_get_untracked() == Some(false)
			&& self.schedule.funding.try_get_untracked() == Some(DraftFunding::AwaitingFunding)
	}

	/// Reads the draft now and then while the way to the phone is on the page, so
	/// that the page notices by itself what the phone did. From there it goes on
	/// as if the draft had just been opened.
	fn watch(&self, action_id: &str) {
		if self.watched.get_untracked() {
			return;
		}
		self.watched.set(true);
		let funding = self.clone();
		let draft = Args::new(GetDraft {
			action_id: action_id.to_owned(),
		});
		Executor::spawn_local(async move {
			let mut looks = 0;
			while looks < LOOKS && try_sleep(LOOK_EVERY).await.is_ok() {
				// What they typed goes when its creator signs out, and the page after
				// that.
				let there = funding.progress.try_get_untracked().is_some();
				let stored = funding.schedule.funding.try_get_untracked();
				if !there || stored.is_none_or(DraftFunding::was_funded) {
					return;
				}
				// A page out of sight reads it when somebody comes back to it.
				if !FocusManager::is_focused_untracked() {
					continue;
				}
				looks += 1;
				let filter = QueryFilter::key(&query_scope::<GetDraft>(), &draft);
				drop(funding.client.refetch_queries(filter));
			}
		});
	}

	fn settle(&self, seen: Seen) {
		if self.lets_go() {
			return;
		}
		let l10n = &self.l10n;
		match seen {
			Seen::Funded => self.schedule.set_funding(DraftFunding::Locked),
			Seen::Lapsed => self.schedule.set_funding(DraftFunding::Editable),
			_ => {}
		}
		let (progress, notice) = match seen {
			Seen::Funded => (Progress::Idle, Some(l10n.hub_reward_funded())),
			// If another device tries again, that is looked at afresh.
			Seen::Lapsed if self.schedule.has_ended() || self.schedule.has_closed() => {
				(Progress::Unknown, Some(l10n.funding_lapsed_ended()))
			}
			Seen::Lapsed => (Progress::Unknown, Some(l10n.funding_lapsed())),
			Seen::Over => (Progress::Idle, None),
			Seen::Mismatch => (Progress::Mismatch, Some(l10n.funding_mismatch())),
			Seen::Landed => (Progress::Unsettled, Some(l10n.funding_almost_there())),
			Seen::Absent => (Progress::Unsettled, Some(l10n.funding_sent_not_visible())),
			Seen::Unread => (Progress::Unsettled, Some(l10n.escrow_unsettled())),
		};
		status::refresh(&self.client);
		self.editor.set(String::new());
		let _ = self.notice.try_set(notice);
		let _ = self.progress.try_set(progress);
	}

	/// The reward's status, and the buttons for what comes next. `draft` is the
	/// stored one and the version on the page, `amount` is one payout as typed, and
	/// `ready` says whether it can be funded as it is. `on_late` hears a press that
	/// comes when it no longer can. Where there's no wallet, the way to the phone is
	/// there instead.
	pub fn show(
		&self,
		draft: Option<(String, i64)>,
		amount: &str,
		ready: impl Fn() -> bool + Send + Sync + 'static,
		on_late: impl Fn() + Send + Sync + 'static,
	) -> Element {
		let l10n = &self.l10n;
		let progress = self.progress.get();
		let words = if self.schedule.pending.get() {
			vec![l10n.me_wallet_linking()]
		} else {
			let checking = match progress {
				Progress::Checking { landed: true } => Some(l10n.funding_almost_there()),
				Progress::Checking { landed: false } => Some(l10n.escrow_checking()),
				_ => None,
			};
			let notice =
				if checking.is_none() && self.schedule.funding.get() == DraftFunding::Locked {
					Some(l10n.hub_reward_funded())
				} else {
					self.notice.get()
				};
			// While the card is there, it says this itself.
			let stopped = progress != Progress::Mismatch && self.card.was_stopped();
			let stopped = stopped.then(|| l10n.escrow_changed());
			stopped.into_iter().chain(notice).chain(checking).collect()
		};
		let card = draft
			.as_ref()
			.filter(|_| progress == Progress::Mismatch)
			.and_then(|(action_id, _)| escrow::mismatch_card(self.card, action_id, 226));
		let unfunded =
			is_written(amount) && !self.schedule.funding.get().was_funded() && !self.is_off();
		let draft = draft.filter(|_| unfunded);
		let look_again = draft
			.clone()
			.filter(|_| matches!(progress, Progress::Unsettled | Progress::Mismatch))
			.map(|(action_id, _)| {
				let funding = self.clone();
				chrome::Quiet::builder()
					.label(l10n.funding_check_again())
					.disabled(self.schedule.pending.get())
					.on_press(move || {
						funding.lead_to_status();
						funding.check(&action_id);
					})
					.seed(224)
					.build()
					.key("check")
			});
		// Without rewards, a try that may still work out is the last one.
		let fundable = unfunded && !self.refuses_all();
		let draft = draft.filter(|_| fundable);
		let wallets = wallet_choice::wallets(Purpose::Pay);
		let fund = if handoff::opens_wallet() || !wallets.is_empty() {
			let choice = self.choice;
			let buttons = draft.map(|(action_id, revision)| {
				let can_start = !progress.holds() && ready();
				if !can_start {
					choice.close();
				}
				let pressed = Arc::new(move |press: &dyn Fn()| {
					// A press can come before the frame that disables its button, and
					// time alone draws none.
					if ready() { press() } else { on_late() }
				});
				let funding = self.clone();
				let start = move |chosen| funding.start(&action_id, revision, chosen);
				let press = choice.press(&wallets, start.clone());
				let fund = chrome::Quiet::builder()
					.label(l10n.hub_fund())
					.disabled(!can_start)
					.on_press({
						let pressed = pressed.clone();
						move || pressed(&press)
					})
					.seed(222)
					.build();
				let pick = move |chosen: BrowserWallet| pressed(&|| start(Some(chosen.clone())));
				let choices = can_start.then(|| choice.buttons(&wallets, false, pick));
				let fund = choice.opener(&wallets, fund).key("fund");
				// Nobody presses this before they've read what their wallet will ask, and
				// the fields can be far above it.
				let asks = can_start
					.then(|| budget::locked(amount, self.schedule.payouts()))
					.flatten()
					.map(|total| chrome::Body(l10n.funding_asks(&total)));
				asks.into_iter().chain([fund]).chain(choices.flatten())
			});
			buttons.into_iter().flatten().collect()
		} else {
			let way = (fundable && !progress.holds()).then(|| {
				// The phone opens what is stored, so unsaved changes come first.
				let way = draft.filter(|_| ready()).and_then(|(action_id, _)| {
					self.watch(&action_id);
					handoff::way_to_wallet(&action_id)
				});
				View()
					.class(theme::STACK)
					.child(chrome::Body(l10n.funding_needs_wallet()))
					.children(way)
			});
			Vec::from_iter(way)
		};
		View()
			.class(theme::STACK)
			.child(
				View()
					.class(theme::STACK)
					.aria_live(Live::Polite)
					.focus_on(self.status)
					.children(words.into_iter().map(chrome::Body)),
			)
			.children(card)
			.children(look_again)
			.children(fund)
			// What's above it comes and goes, and the focus is in here.
			.key("funding")
	}
}

/// Whether the reward has an `amount`, right or wrong.
pub(super) fn is_written(amount: &str) -> bool {
	!amount.trim().is_empty()
}

/// Why nothing was sent, and what to do about it.
fn fault_words(fault: &StepFault, l10n: &L10n) -> &'static str {
	match fault {
		StepFault::Unsent(LinkFault::Unsupported) => l10n.funding_needs_wallet(),
		StepFault::Unsent(LinkFault::Unavailable) => wallet_choice::not_asked(l10n),
		StepFault::Unsent(LinkFault::Cancelled) => l10n.funding_wallet_cancelled(),
		StepFault::Unsent(LinkFault::TimedOut) => l10n.funding_wallet_timed_out(),
		StepFault::Unsent(LinkFault::Invalid) => l10n.funding_wallet_invalid(),
		StepFault::Unsent(LinkFault::WrongAccount | LinkFault::Failed) => {
			l10n.funding_wallet_failed()
		}
		StepFault::Refused(error) => match error.message() {
			"revisionConflict" => l10n.funding_draft_changed(),
			"fundingPending" => l10n.funding_other_wallet(),
			"escrowMismatch" => l10n.escrow_mismatch(),
			"poolEnded" => l10n.editor_reward_end_passed(),
			"rewardEndsBeforeOpening" => l10n.editor_reward_end_before_opening(),
			"rewardAfterClosing" => l10n.editor_reward_closed(),
			"rewardsUnavailable" => l10n.escrow_unavailable(),
			"appUnavailable" => l10n.hub_draft_app(),
			"safetyHold" => l10n.editor_safety_hold(),
			_ => l10n.error_generic(),
		},
	}
}

/// Asks the server to read the chain once.
async fn check_once(action_id: &str, signature: &str) -> Seen {
	match confirm(action_id.to_owned(), signature.to_owned()).await {
		Ok(pool) if pool.funded => Seen::Funded,
		Ok(pool) if pool.status == "draft" => Seen::Lapsed,
		Ok(_) => Seen::Unread,
		Err(error) => match error.message() {
			"escrowNotFinal" => Seen::Landed,
			"escrowNotFound" => Seen::Absent,
			"escrowMismatch" => Seen::Mismatch,
			"poolNotAwaitingFunding" => Seen::Over,
			_ => Seen::Unread,
		},
	}
}

async fn confirm(
	action_id: String,
	funding_signature: String,
) -> Result<RewardPoolStatusView, FnError> {
	// Calls can't leave a unit test.
	#[cfg(test)]
	if let Some(answer) = tests::answer(&action_id, &funding_signature).await {
		return answer;
	}
	call(ConfirmRewardFunding {
		action_id,
		funding_signature,
	})
	.await
}

#[cfg(test)]
pub(super) mod tests {
	use std::cell::RefCell;
	use std::collections::VecDeque;
	use std::sync::Arc;
	use std::sync::atomic::{AtomicUsize, Ordering};

	use leptoskit::native::reactive::defer_regions_scope;
	use leptoskit::query::now_ms;
	use leptoskit::query::sleep;
	use leptoskit::query::{QueryClient, QueryScope};
	use leptoskit::reactive::Owner;
	use leptoskit::reactive::RenderEffect;
	use leptoskit::remember::ScreenState;
	use leptoskit_router::OpenMode;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::editor::qr_drawing;
	use crate::editor::status::tests::{
		CHANGED, NEWER, PUBLISH, SAVE, Screen, action, asked_again, assert_held, fund, payable,
		rewarded, sent as last_sent, server_answers, server_says, times_sent,
	};
	use crate::follow::tests::Led;
	use crate::handoff::{Phone, on, on_phone};
	use crate::model::DraftInput;
	use crate::model::DraftSaved;
	use crate::model::DraftStatus;
	use crate::model::{ProofKind, ProofRule};
	use crate::model::{RewardAmount, RewardEscrowMismatch, RewardEscrowStage, RewardEscrowView};
	use crate::ops::{GetRewardEscrow, ListMyApps, PublishAction, SaveAction};
	use crate::partner_test::{ButtonState, button, serve_from, unreachable, went_to};
	use crate::phone_links;
	use crate::test_runtime::{advance, set_clock};
	use crate::wallet::FUNDING;
	use crate::wallet::browser::test_page::{self, TestWallet, arrive, leave, was_asked};
	use crate::{CopyAction, EditAction, Navigation, Route, Shared};

	/// A server that answers each check with the next code, or with the pool as
	/// `funded` or a `draft`, and then keeps giving the last one.
	struct Server {
		answers: VecDeque<&'static str>,
		/// When it was asked, and which signature came with it.
		asked: Vec<(u64, String)>,
		/// How long each answer is on its way.
		takes: Duration,
	}

	thread_local! {
		static SERVER: RefCell<Option<Server>> = const { RefCell::new(None) };
	}

	pub(super) async fn answer(
		action_id: &str,
		signature: &str,
	) -> Option<Result<RewardPoolStatusView, FnError>> {
		let (answer, takes) = SERVER.with_borrow_mut(|server| {
			let server = server.as_mut()?;
			assert_eq!(action_id, "river");
			server.asked.push((now_ms(), signature.to_owned()));
			let next = match server.answers.len() {
				1 => server.answers[0],
				_ => server.answers.pop_front().expect("an answer"),
			};
			let answer = match next {
				status @ ("funded" | "draft") => Ok(RewardPoolStatusView {
					pool_id: String::new(),
					status: status.into(),
					amount_label: String::new(),
					max_payouts: 1,
					payouts_released: 0,
					escrow_address: None,
					funding_signature: None,
					funded: status == "funded",
				}),
				code => Err(FnError::Invalid(code.into())),
			};
			Some((answer, server.takes))
		})?;
		sleep(takes).await;
		Some(answer)
	}

	const NOW: i64 = 1_800_000_000_000;

	fn server(answers: &[&'static str]) {
		set_clock(NOW);
		SERVER.set(Some(Server {
			answers: answers.iter().copied().collect(),
			asked: Vec::new(),
			takes: Duration::ZERO,
		}));
	}

	/// When the server was asked, in milliseconds after the test began.
	fn asked() -> Vec<u64> {
		SERVER.with_borrow(|server| {
			let asked = &server.as_ref().expect("a server").asked;
			asked.iter().map(|(at, _)| at - NOW as u64).collect()
		})
	}

	fn wait(screen: &mut Screen, seconds: u64) {
		advance(Duration::from_secs(seconds));
		screen.ui.pump();
	}

	fn sent() -> Result<Option<String>, StepFault> {
		Ok(Some("signature".into()))
	}

	fn unsent(fault: LinkFault) -> Result<Option<String>, StepFault> {
		Err(StepFault::Unsent(fault))
	}

	fn refused(code: &str) -> Result<Option<String>, StepFault> {
		Err(StepFault::Refused(FnError::Invalid(code.into())))
	}

	/// Whether Fund and "check again" can be pressed.
	fn offers(screen: &mut Screen) -> (bool, bool) {
		let l10n = L10n::new(&[]);
		let enabled = |label| {
			screen
				.ui
				.find(&button(label))
				.is_ok_and(|button| button.props.enabled.unwrap_or(true))
		};
		(
			enabled(l10n.hub_fund()),
			enabled(l10n.funding_check_again()),
		)
	}

	#[test]
	fn a_creator_signs_once_and_the_app_waits_for_the_escrow() {
		let l10n = L10n::new(&[]);
		server(&[
			"escrowNotFound",
			"escrowNotFound",
			"escrowNotFinal",
			"rewardsUnavailable",
			"funded",
		]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(sent());
		screen.settle();
		assert_held(&mut screen);
		assert_eq!(screen.shows(l10n.escrow_checking()), 1);
		assert_eq!(offers(&mut screen), (false, false));

		// Nothing says that it's in escrow until it is.
		wait(&mut screen, 2);
		assert_eq!(asked(), [0, 2_000]);
		assert_eq!(screen.shows(l10n.escrow_checking()), 1);
		wait(&mut screen, 3);
		assert_eq!(screen.shows(l10n.funding_almost_there()), 1);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 0);
		assert_eq!(offers(&mut screen), (false, false));
		screen.press(PUBLISH);
		assert_eq!(screen.shows("Publish now"), 0);

		wait(&mut screen, 30);
		assert_eq!(asked().len(), 5);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
		assert_eq!(screen.shows(l10n.hub_fund()), 0);
		assert!(asked_again(&screen));
		assert_held(&mut screen);
		assert!(FUNDING.take().is_none(), "the wallet opened once");
		SERVER.with_borrow(|server| {
			let asked = &server.as_ref().unwrap().asked;
			assert!(asked.iter().all(|(_, signature)| signature == "signature"));
		});

		// And that is the end of it.
		wait(&mut screen, 3_600);
		assert_eq!(asked().len(), 5);
		screen.press(PUBLISH);
		assert_eq!(screen.shows("Publish now"), 1);
	}

	#[test]
	fn opening_a_draft_checks_what_was_sent_before_without_a_wallet() {
		let l10n = L10n::new(&[]);
		for (code, says, offered) in [
			("funded", l10n.hub_reward_funded(), (false, false)),
			("escrowNotFound", l10n.escrow_checking(), (false, false)),
			(
				"escrowNotFinal",
				l10n.funding_almost_there(),
				(false, false),
			),
			("rewardsUnavailable", l10n.escrow_checking(), (false, false)),
			("draft", l10n.funding_lapsed(), (true, false)),
			("escrowMismatch", l10n.funding_mismatch(), (false, true)),
		] {
			server(&[code]);
			let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
			screen.settle();
			assert_eq!(asked(), [0], "{code}");
			assert_eq!(screen.shows(says), 1, "{code}");
			assert_eq!(offers(&mut screen), offered, "{code}");
			if code == "draft" {
				assert_free(&mut screen);
			} else {
				assert_held(&mut screen);
			}
			assert!(FUNDING.take().is_none(), "{code}");
		}
	}

	/// The wallet can come back after that, and so can what the server says.
	#[test]
	fn an_answer_about_the_reward_after_signing_out_changes_nothing() {
		for result in [sent(), refused("escrowExists"), unsent(LinkFault::Failed)] {
			server(&["funded"]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			let wallet = fund(&mut screen);
			screen.sign_out();
			wallet(result);
			wait(&mut screen, 3_600);
			assert!(asked().is_empty(), "nobody is left to ask for");
		}
		for code in [
			"funded",
			"draft",
			"escrowMismatch",
			"poolNotAwaitingFunding",
		] {
			server(&[code]);
			SERVER.with_borrow_mut(|server| {
				server.as_mut().unwrap().takes = Duration::from_secs(1);
			});
			let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
			screen.settle();
			screen.sign_out();
			wait(&mut screen, 3_600);
			assert_eq!(asked(), [0], "{code}");
		}
		// The page can stay open, and its later look is still to come.
		server(&["draft"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(unsent(LinkFault::Cancelled));
		screen.switch_account();
		wait(&mut screen, 3_600);
		assert!(asked().is_empty(), "nobody is left to ask for");
	}

	/// The page can stay open while it checks, and its creator can come back to it.
	#[test]
	fn a_check_ends_with_its_creator_and_starts_afresh_when_they_are_back() {
		let l10n = L10n::new(&[]);
		for takes in [Duration::ZERO, Duration::from_secs(1)] {
			server(&["escrowNotFound"]);
			SERVER.with_borrow_mut(|server| server.as_mut().unwrap().takes = takes);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(sent());
			screen.settle();
			assert_eq!(asked(), [0]);
			screen.switch_account();
			wait(&mut screen, 3_600);
			assert_eq!(asked(), [0], "nobody is left to ask for");

			server(&["funded"]);
			screen.switch_back();
			screen.answer(rewarded(DraftFunding::AwaitingFunding));
			screen.settle();
			assert_eq!(asked(), [0]);
			assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
			assert!(FUNDING.take().is_none(), "no second signature");
		}
	}

	#[test]
	fn a_draft_is_not_published_before_its_escrow_is_seen() {
		let l10n = L10n::new(&[]);
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.press(PUBLISH);
		// By the reward, and by the button that was pressed.
		assert_eq!(screen.shows(l10n.escrow_checking()), 2);
		assert_eq!(screen.shows("Publish now"), 0);

		wait(&mut screen, 3_600);
		assert_eq!(screen.shows(l10n.escrow_checking()), 0);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 1);
		assert_eq!(screen.shows("Publish now"), 0);

		// Once it's funded, nothing asks for that any more.
		server(&["funded"]);
		fund(&mut screen)(sent());
		screen.settle();
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
	}

	#[test]
	fn only_a_draft_that_waits_for_its_escrow_is_checked() {
		for draft in [
			rewarded(DraftFunding::Editable),
			rewarded(DraftFunding::Locked),
			action(DraftStatus::Draft),
			action(DraftStatus::Live),
		] {
			server(&["funded"]);
			let mut screen = Screen::editing(draft);
			screen.settle();
			wait(&mut screen, 600);
			assert!(asked().is_empty());
		}
	}

	#[test]
	fn publishing_beside_an_escrow_that_does_not_match_never_asks_to_fund_it() {
		let l10n = L10n::new(&[]);
		server(&["escrowMismatch"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(screen.shows(l10n.funding_mismatch()), 1);
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 0);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_escrow_mismatch()), 1);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
		assert_eq!(screen.shows("Publish now"), 0);
	}

	/// What the server reads of an escrow that isn't the one the reward needs.
	fn mismatched(owner: &Owner) {
		let amount = |atoms: i64| RewardAmount {
			atoms: atoms * 1_000_000,
			label: format!("{atoms} USDC"),
		};
		owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<GetRewardEscrow>(),
				GetRewardEscrow {
					action_id: "river".into(),
				}
				.into(),
				RewardEscrowView {
					stage: RewardEscrowStage::Running,
					in_escrow: amount(20),
					owed: amount(0),
					returning: amount(20),
					returnable_from_unix: Some(32_472_349_200),
					creator_wallet: Some("7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU".into()),
					mismatch: Some(RewardEscrowMismatch {
						other_token: false,
						refund_delay_days: 5,
					}),
				},
			);
		});
	}

	const CARD: &str = "Get your money back";
	const GONE: &str = "That escrow is closed, and anything left in it went back to the wallet \
	                    that funded it. You can change this draft again.";

	#[test]
	fn a_draft_says_what_is_in_an_escrow_that_does_not_match_and_is_free_once_it_is_gone() {
		let l10n = L10n::new(&[]);
		server(&["escrowMismatch"]);
		let mut screen = Screen::open(Route::Create);
		mismatched(&screen.owner);
		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.answer(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		for text in [
			"There's an escrow, but it doesn't match this reward, so we can't use it. Once it's \
			 closed, you can change this draft and fund it again.",
			CARD,
			"20 USDC · in escrow",
		] {
			assert_eq!(screen.shows(text), 1, "{text}\n{}", screen.ui.tree());
		}
		// This platform has no wallet to open, so it says which one can do it.
		assert!(screen.ui.tree().contains("7xKX…gAsU"));
		assert_eq!(offers(&mut screen), (false, true));
		assert_held(&mut screen);
		screen.press(PUBLISH);
		assert_eq!(
			screen.shows(
				"This action can't be published yet, because the escrow for its reward doesn't \
				 match. Take back what's in it, then fund the reward again."
			),
			1
		);

		// The money is back, taken from here or from another device.
		later(&mut screen, rewarded(DraftFunding::Editable));
		screen.ui.pump();
		assert_eq!(screen.shows(GONE), 1);
		assert_eq!(screen.shows(CARD), 0);
		assert_eq!(screen.shows(l10n.funding_mismatch()), 0);
		assert_eq!(offers(&mut screen), (true, false));
		assert_free(&mut screen);
		assert_eq!(asked(), [0], "nothing is on its way any more");

		// It's funded like any other.
		server(&["escrowNotFound", "funded"]);
		fund(&mut screen)(sent());
		screen.settle();
		assert_eq!(screen.shows(GONE), 0);
		wait(&mut screen, 10);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
	}

	/// The server can also find that it matches, after a fault on our side.
	#[test]
	fn an_escrow_that_turns_out_to_match_leaves_nothing_to_take_back() {
		let l10n = L10n::new(&[]);
		server(&["escrowMismatch"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		mismatched(&screen.owner);
		screen.settle();
		assert_eq!(screen.shows(CARD), 1);
		later(&mut screen, rewarded(DraftFunding::Locked));
		screen.ui.pump();
		for gone in [CARD, GONE, l10n.funding_mismatch()] {
			assert_eq!(screen.shows(gone), 0, "{gone}");
		}
		assert_eq!(screen.shows("Your reward is in escrow."), 1);
		screen.press(PUBLISH);
		assert_eq!(screen.shows("Publish now"), 1);
	}

	/// The card stopped a step and has left, or leaves before the step stops.
	#[test]
	fn a_step_that_stopped_says_so_beside_what_is_true_now() {
		const STOPPED: &str = "Something has changed, so we stopped. Nothing was signed this time.";
		let shows = |ui: &WidgetTester, text: &str| ui.find_all(&Finder::text(text)).len();
		for (now, truth) in [
			(DraftFunding::Locked, "Your reward is in escrow."),
			(DraftFunding::Editable, GONE),
		] {
			for card_first in [true, false] {
				server(&["escrowMismatch"]);
				let shared = Shared::new();
				let session = Owner::new();
				session.with(|| shared.provide());
				mismatched(&session);
				let visit = session.with(ScreenState::new);
				let page = session.with(Owner::new);
				let shown = Arc::new(std::sync::Mutex::new(None::<Funding>));
				let last = shown.clone();
				let mut ui = WidgetTester::new(
					move || {
						page.cleanup();
						page.with(|| {
							visit.provide();
							visit.build(|| {
								let schedule = Schedule::new("river");
								let editor = Notice::new("river");
								let funding = Funding::new("river", schedule, editor);
								funding.resume("river");
								*last.lock().unwrap() = Some(funding.clone());
								funding.show(Some(("river".into(), 1)), "12.5", || true, || {})
							})
						})
					},
					390.0,
					1200.0,
				)
				.unwrap();
				let funding = || shown.lock().unwrap().clone().unwrap();
				funding()
					.schedule
					.funding
					.set(DraftFunding::AwaitingFunding);
				let turn = |ui: &mut WidgetTester| {
					ui.pump();
					crate::test_runtime::settle();
					ui.pump();
				};
				turn(&mut ui);
				assert_eq!((shows(&ui, CARD), shows(&ui, STOPPED)), (1, 0));

				if card_first {
					funding().card.stop();
				}
				funding().schedule.funding.set(now);
				turn(&mut ui);
				if !card_first {
					assert_eq!(shows(&ui, STOPPED), 0);
					funding().card.stop();
					turn(&mut ui);
				}
				assert_eq!(shows(&ui, CARD), 0);
				assert_eq!((shows(&ui, STOPPED), shows(&ui, truth)), (1, 1));

				// It's about that step only.
				funding().check("river");
				turn(&mut ui);
				assert_eq!(shows(&ui, STOPPED), 0);
			}
		}
	}

	#[test]
	fn checking_backs_off_and_gives_up_and_can_be_asked_for() {
		let l10n = L10n::new(&[]);
		for (code, says) in [
			("escrowNotFound", l10n.funding_sent_not_visible()),
			("escrowNotFinal", l10n.funding_almost_there()),
			("rewardsUnavailable", l10n.escrow_unsettled()),
		] {
			server(&[code]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(sent());
			wait(&mut screen, 300);
			let first = asked();
			assert!((10..=20).contains(&first.len()), "{first:?}");
			let waits: Vec<u64> = first.windows(2).map(|pair| pair[1] - pair[0]).collect();
			assert!(waits.is_sorted() && waits[0] >= 1_000, "{waits:?}");
			// What was sent has had the time to become final.
			let whole = first.last().unwrap();
			assert!((150_000..=300_000).contains(whole), "{whole}");
			assert_eq!(screen.shows(says), 1, "{code}");

			// It looks once more, and stays only if there's something to wait for.
			wait(&mut screen, 24 * 3_600);
			let landed = code == "escrowNotFinal";
			let before = first.len() + 1 + if landed { first.len() } else { 0 };
			assert_eq!(asked().len(), before, "{code}");
			assert_eq!(asked()[first.len()], 320_000);
			assert_eq!(screen.shows(says), 1, "{code}");
			assert_eq!(offers(&mut screen), (true, true), "{code}");

			// Without a wallet, and only once however often it's pressed.
			screen.press(l10n.funding_check_again());
			assert!(screen.ui.tap(&button(l10n.funding_check_again())).is_err());
			screen.settle();
			assert_eq!(asked().len(), before + 1);
			assert!(FUNDING.take().is_none());
			SERVER.with_borrow_mut(|server| {
				server.as_mut().unwrap().answers = ["funded"].into();
			});
			wait(&mut screen, 60);
			assert_eq!(asked().len(), before + 2);
			assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
		}
	}

	#[test]
	fn leaving_the_page_stops_the_checks_and_coming_back_starts_them() {
		let l10n = L10n::new(&[]);
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(asked().len(), 1);
		screen.navigation.replace(Route::Create);
		screen.ui.pump();
		wait(&mut screen, 3_600);
		assert_eq!(asked().len(), 1);

		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.ui.pump();
		screen.settle();
		assert_eq!(asked().len(), 2);
		assert_eq!(screen.shows(l10n.escrow_checking()), 1);
	}

	#[test]
	fn a_wallet_that_sends_after_the_page_closed_is_checked_on_the_next_visit() {
		server(&["escrowNotFound", "funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		let wallet = fund(&mut screen);
		screen.navigation.replace(Route::Create);
		screen.ui.pump();
		wallet(sent());
		wait(&mut screen, 3_600);
		assert!(asked().is_empty());

		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.ui.pump();
		wait(&mut screen, 5);
		assert_eq!(asked().len(), 2);
		assert_eq!(screen.shows(L10n::new(&[]).hub_reward_funded()), 1);
	}

	/// The draft can be changed and saved like any other.
	fn assert_free(screen: &mut Screen) {
		let l10n = L10n::new(&[]);
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 0);
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 0);
		for (label, text) in [
			(l10n.editor_title_label(), "Film the river"),
			(l10n.editor_reward_amount_label(), "2"),
		] {
			let field = Finder::aria_role(leptoskit::native::Role::TextBox, label);
			let before = screen.ui.find(&field).unwrap().props.value.clone();
			screen.ui.enter_text(&field, text).unwrap();
			screen.ui.enter_text(&field, before.unwrap()).unwrap();
		}
		assert_eq!(screen.buttons(&[SAVE]), [1]);
	}

	#[test]
	fn a_declined_wallet_sent_nothing_and_can_be_asked_again() {
		let l10n = L10n::new(&[]);
		server(&["draft", "funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(unsent(LinkFault::Cancelled));
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 1);
		// The server had prepared it, so the draft is fixed for as long as what the
		// wallet was given could still open the escrow.
		server_says(&mut screen, DraftFunding::AwaitingFunding);
		wait(&mut screen, 319);
		assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 1);
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 1);
		assert_held(&mut screen);
		assert_eq!(offers(&mut screen), (true, false));
		assert!(asked().is_empty());

		// Then it takes one look to have the draft back.
		wait(&mut screen, 1);
		assert_eq!(asked(), [320_000]);
		assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 0);
		assert_eq!(screen.shows(l10n.funding_lapsed()), 1);
		assert_free(&mut screen);
		wait(&mut screen, 3_600);
		assert_eq!(asked().len(), 1);

		assert_eq!(offers(&mut screen), (true, false));
		fund(&mut screen)(sent());
		screen.settle();
		assert_eq!(screen.shows(l10n.funding_lapsed()), 0);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
	}

	#[test]
	fn the_later_look_leaves_an_open_wallet_and_a_closed_page_alone() {
		server(&["draft"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(unsent(LinkFault::Cancelled));
		wait(&mut screen, 100);
		let wallet = fund(&mut screen);
		wait(&mut screen, 300);
		assert!(asked().is_empty());

		// The second try has a look of its own, unless nobody is there for it.
		wallet(unsent(LinkFault::Cancelled));
		screen.navigation.replace(Route::Create);
		screen.ui.pump();
		wait(&mut screen, 3_600);
		assert!(asked().is_empty());
	}

	#[test]
	fn an_answer_from_before_another_try_does_not_give_the_draft_back() {
		let l10n = L10n::new(&[]);
		server(&["draft"]);
		SERVER.with_borrow_mut(|server| {
			server.as_mut().unwrap().takes = Duration::from_secs(5);
		});
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(unsent(LinkFault::Cancelled));
		wait(&mut screen, 320);
		assert_eq!(asked(), [320_000]);

		// What this wallet was given can still open the escrow.
		fund(&mut screen)(unsent(LinkFault::Cancelled));
		wait(&mut screen, 5);
		assert_eq!(screen.shows(l10n.funding_lapsed()), 0);
		assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 1);
		assert_held(&mut screen);

		// The second try has a look of its own.
		wait(&mut screen, 320);
		assert_eq!(asked(), [320_000, 640_000]);
		assert_eq!(screen.shows(l10n.funding_lapsed()), 1);
		assert_free(&mut screen);
	}

	#[test]
	fn a_later_look_that_learns_nothing_offers_another() {
		let l10n = L10n::new(&[]);
		for code in ["escrowNotFound", "rewardsUnavailable"] {
			server(&[code]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(unsent(LinkFault::Cancelled));
			wait(&mut screen, 3_600);
			assert_eq!(asked(), [320_000], "{code}");
			assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 1, "{code}");
			assert_held(&mut screen);
			assert_eq!(offers(&mut screen), (true, true), "{code}");
		}
	}

	#[test]
	fn what_was_sent_and_never_landed_gives_the_draft_back() {
		let l10n = L10n::new(&[]);
		let mut answers = vec!["escrowNotFound"; WAITS.len() + 1];
		answers.push("draft");
		server(&answers);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(sent());
		wait(&mut screen, 200);
		assert_eq!(screen.shows(l10n.funding_sent_not_visible()), 1);
		assert_held(&mut screen);
		wait(&mut screen, 120);
		assert_eq!(asked().last(), Some(&320_000));
		assert_eq!(screen.shows(l10n.funding_lapsed()), 1);
		assert_free(&mut screen);
	}

	#[test]
	fn a_reward_whose_end_has_passed_gets_a_new_date_before_it_is_funded() {
		let l10n = L10n::new(&[]);
		for funding in [DraftFunding::Editable, DraftFunding::AwaitingFunding] {
			server(&["draft"]);
			let mut draft = rewarded(funding);
			draft.schedule.as_mut().unwrap().expires_at = Some("2027-01-15T07:59:00+00:00".into());
			let mut screen = Screen::editing(draft);
			screen.settle();
			let freed = usize::from(funding == DraftFunding::AwaitingFunding);
			assert_eq!(screen.shows(l10n.funding_lapsed_ended()), freed);
			assert_eq!(screen.shows(l10n.funding_lapsed()), 0);
			assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 1);
			assert_eq!(screen.shows(l10n.editor_save_before_funding()), 0);
			assert_eq!(offers(&mut screen), (false, false));
			screen.press(PUBLISH);
			assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 2);
			assert_eq!(screen.shows(l10n.editor_fund_first()), 0);

			crate::editor::schedule::dates::tests::tap(
				&mut screen,
				l10n.editor_reward_ends_label(),
				l10n.editor_date_month(),
			);
			assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 0);
			screen.press(SAVE);
			screen.settle();
			let saved = crate::editor::status::tests::sent::<SaveAction>().draft;
			let ends = saved.schedule.unwrap().expires_at;
			assert_eq!(ends.as_deref(), Some("2027-02-15T23:59:00+00:00"));
		}
	}

	#[test]
	fn a_draft_that_closed_while_it_waited_gets_a_new_date_before_it_is_funded() {
		let l10n = L10n::new(&[]);
		server(&["escrowNotFound"]);
		let closed = |funding| {
			let mut draft = rewarded(funding);
			draft.schedule.as_mut().unwrap().closes_at = Some("2027-01-15T07:59:00+00:00".into());
			draft
		};
		let mut screen = Screen::editing(closed(DraftFunding::AwaitingFunding));
		wait(&mut screen, 3_600);
		// Its dates are fixed until nothing can be locked any more.
		assert_eq!(offers(&mut screen), (false, true));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 2);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);

		server(&["draft"]);
		screen.press(l10n.funding_check_again());
		screen.settle();
		assert_eq!(screen.shows(l10n.funding_lapsed_ended()), 1);
		assert_eq!(screen.shows(l10n.funding_lapsed()), 0);
		assert_eq!(screen.shows(l10n.editor_reward_closed()), 1);
		assert_eq!(offers(&mut screen), (false, false));
	}

	#[test]
	fn what_publishing_said_of_the_wait_goes_once_the_draft_is_free_again() {
		let l10n = L10n::new(&[]);
		server(&["escrowNotFound"]);
		let ended = |funding| {
			let mut draft = rewarded(funding);
			draft.schedule.as_mut().unwrap().expires_at = Some("2027-01-15T07:59:00+00:00".into());
			draft
		};
		let mut screen = Screen::editing(ended(DraftFunding::AwaitingFunding));
		wait(&mut screen, 3_600);
		screen.press(PUBLISH);
		// By the reward, and by the button that was pressed.
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 2);

		// The reward's end is over either way, but nothing waits any more.
		std::thread::sleep(Duration::from_millis(2));
		screen.answer(ended(DraftFunding::Editable));
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 0);
		assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 1);
		assert_free(&mut screen);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 2);
	}

	#[test]
	fn declining_a_second_try_leaves_the_first_to_be_checked() {
		let l10n = L10n::new(&[]);
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		wait(&mut screen, 3_600);
		let before = asked().len();
		fund(&mut screen)(unsent(LinkFault::Cancelled));
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 1);
		assert_eq!(offers(&mut screen), (true, true));
		screen.press(l10n.funding_check_again());
		screen.settle();
		assert_eq!(asked().len(), before + 1);
	}

	#[test]
	fn every_way_it_can_stop_has_words_of_its_own() {
		let l10n = L10n::new(&[]);
		let mut said = std::collections::BTreeSet::new();
		for (stopped, says) in [
			(
				unsent(LinkFault::Cancelled),
				l10n.funding_wallet_cancelled(),
			),
			(unsent(LinkFault::TimedOut), l10n.funding_wallet_timed_out()),
			(
				unsent(LinkFault::Unavailable),
				l10n.me_wallet_failure_unavailable(),
			),
			(unsent(LinkFault::Unsupported), l10n.funding_needs_wallet()),
			(unsent(LinkFault::Invalid), l10n.funding_wallet_invalid()),
			(unsent(LinkFault::Failed), l10n.funding_wallet_failed()),
			(refused("revisionConflict"), NOTHING_SENT),
			(refused("rewardsUnavailable"), l10n.escrow_unavailable()),
			(refused("escrowMismatch"), l10n.escrow_mismatch()),
			(refused("poolEnded"), l10n.editor_reward_end_passed()),
			(
				refused("rewardEndsBeforeOpening"),
				l10n.editor_reward_end_before_opening(),
			),
			(refused("rewardAfterClosing"), l10n.editor_reward_closed()),
			(refused("appUnavailable"), l10n.hub_draft_app()),
			(refused("safetyHold"), l10n.editor_safety_hold()),
			(refused("network"), l10n.error_generic()),
		] {
			server(&["funded"]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			let answer = format!("{stopped:?}");
			fund(&mut screen)(stopped);
			screen.ui.pump();
			assert_eq!(screen.shows(says), 1, "{answer}");
			assert_eq!(screen.shows(l10n.me_wallet_failure_failed()), 0, "{answer}");
			assert!(said.insert(says), "{says}");
			assert_eq!(offers(&mut screen), (true, false), "{answer}");
			assert!(asked().is_empty(), "{answer}");
		}
	}

	#[test]
	fn an_escrow_the_server_already_sees_is_checked_and_not_signed_again() {
		// The pool may also have been funded since this page was read.
		for code in ["escrowExists", "rewardTermsLocked"] {
			server(&["escrowNotFinal", "funded"]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(refused(code));
			screen.settle();
			let l10n = L10n::new(&[]);
			assert_eq!(screen.shows(l10n.funding_almost_there()), 1, "{code}");
			wait(&mut screen, 10);
			assert_eq!(screen.shows(l10n.hub_reward_funded()), 1, "{code}");
			assert!(FUNDING.take().is_none());
		}
	}

	#[test]
	fn funding_that_another_wallet_started_is_followed_here_too() {
		let l10n = L10n::new(&[]);
		for (last, says, offered) in [
			("funded", l10n.hub_reward_funded(), (false, false)),
			(
				"escrowNotFound",
				l10n.funding_sent_not_visible(),
				(true, true),
			),
		] {
			server(&["escrowNotFound", "escrowNotFound", last]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(refused("fundingPending"));
			screen.settle();
			assert_eq!(asked(), [0]);
			// Why this wallet wasn't opened, and what happens instead.
			assert_eq!(screen.shows(l10n.funding_other_wallet()), 1);
			assert_eq!(screen.shows(l10n.escrow_checking()), 1);
			assert_eq!(offers(&mut screen), (false, false));

			wait(&mut screen, 200);
			assert_eq!(screen.shows(l10n.funding_other_wallet()), 0);
			assert_eq!(screen.shows(says), 1, "{last}");
			assert_eq!(offers(&mut screen), offered, "{last}");
			assert!(FUNDING.take().is_none());
		}
	}

	#[test]
	fn a_reward_that_ended_elsewhere_is_read_again() {
		server(&["poolNotAwaitingFunding"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert!(asked_again(&screen));
		wait(&mut screen, 3_600);
		assert_eq!(asked().len(), 1);
		assert_eq!(screen.shows(L10n::new(&[]).hub_reward_funded()), 0);
	}

	#[test]
	fn a_funded_draft_says_so_whenever_it_is_opened() {
		let funded = "Your reward is in escrow.";
		for (funding, says) in [
			(DraftFunding::Editable, 0),
			(DraftFunding::Locked, 1),
			(DraftFunding::Ended, 0),
		] {
			let mut screen = Screen::editing(rewarded(funding));
			screen.settle();
			assert_eq!(screen.shows(funded), says, "{funding:?}");
		}

		// It was funded on her phone after this page asked for that.
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(PUBLISH);
		let first = L10n::new(&[]).editor_fund_first();
		assert_eq!([screen.shows(funded), screen.shows(first)], [0, 1]);
		server_says(&mut screen, DraftFunding::Locked);
		assert_eq!([screen.shows(funded), screen.shows(first)], [1, 0]);
	}

	const NOTHING_SENT: &str = "This draft was changed somewhere else, so no money was sent.";

	/// The version that somebody saved on another device in the meantime.
	fn newer(funding: DraftFunding) -> DraftInput {
		DraftInput {
			revision: Some(2),
			reward_amount: "9".into(),
			..rewarded(funding)
		}
	}

	fn later(screen: &mut Screen, draft: DraftInput) {
		advance(Duration::from_millis(1));
		screen.answer(draft);
	}

	fn amount(screen: &Screen) -> Option<String> {
		let amount = L10n::new(&[]).editor_reward_amount_label();
		let amount = Finder::aria_role(leptoskit::native::Role::TextBox, amount);
		screen.ui.find(&amount).unwrap().props.value.clone()
	}

	#[test]
	fn a_version_the_creator_did_not_see_is_never_funded() {
		let l10n = L10n::new(&[]);
		server(&["funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(refused("revisionConflict"));
		screen.ui.pump();
		assert_eq!(screen.shows(NOTHING_SENT), 1);
		assert!(asked_again(&screen));
		// The server prepared nothing, so nothing waits for an escrow.
		screen.settle();
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 0);
		assert_eq!(screen.buttons(&[SAVE]), [1]);

		later(&mut screen, newer(DraftFunding::Editable));
		assert_eq!(amount(&screen).as_deref(), Some("9"));
		assert_eq!([screen.shows(NOTHING_SENT), screen.shows(NEWER)], [1, 1]);
		wait(&mut screen, 600);
		assert!(asked().is_empty());
		assert!(FUNDING.take().is_none(), "only she can start it again");

		assert_eq!(offers(&mut screen), (true, false));
		screen.press(l10n.hub_fund());
		let (_, revision, _) = FUNDING.take().expect("a wallet to open");
		assert_eq!(revision, 2);
	}

	#[test]
	fn a_newer_version_that_is_being_funded_already_is_checked_instead() {
		let l10n = L10n::new(&[]);
		server(&["escrowNotFinal", "funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		let wallet = fund(&mut screen);
		wallet(refused("revisionConflict"));
		screen.settle();
		assert!(asked().is_empty());

		later(&mut screen, newer(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(asked().len(), 1);
		assert_eq!(screen.shows(l10n.funding_almost_there()), 1);
		assert_eq!(offers(&mut screen), (false, false));
		wait(&mut screen, 10);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
		assert!(FUNDING.take().is_none());
	}

	#[test]
	fn the_checks_go_on_when_the_draft_has_moved_on() {
		let l10n = L10n::new(&[]);
		server(&[
			"escrowNotFound",
			"escrowNotFound",
			"escrowNotFinal",
			"funded",
		]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		later(&mut screen, newer(DraftFunding::AwaitingFunding));
		assert_eq!(amount(&screen).as_deref(), Some("9"));
		assert_eq!(offers(&mut screen), (false, false));
		wait(&mut screen, 60);
		assert_eq!(asked(), [0, 2_000, 5_000, 10_000]);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
		assert!(FUNDING.take().is_none());

		// It's published as the version that is on the page by now.
		later(&mut screen, newer(DraftFunding::Locked));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		let request = crate::editor::status::tests::sent::<PublishAction>();
		assert_eq!((request.revision, request.with_reward), (2, true));
	}

	#[test]
	fn a_draft_that_is_known_to_have_changed_offers_no_funding() {
		server(&["funded"]);
		let mut draft = rewarded(DraftFunding::Editable);
		// Only a reward that ends within a year can be saved.
		draft.schedule.as_mut().unwrap().expires_at = Some("2027-02-15T00:00:00+00:00".into());
		let mut screen = Screen::editing(draft);
		screen.settle();
		screen.type_title("Film the river");
		server_answers::<SaveAction>(Err(FnError::Server("revisionConflict".into())));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(screen.shows(CHANGED), 1);
		let l10n = L10n::new(&[]);
		assert_eq!(screen.shows(l10n.editor_save_before_funding()), 0);
		// Back to the text it was loaded with, but not to the current version.
		screen.type_title("Photograph the river");
		assert_eq!(offers(&mut screen), (false, false));
		assert_eq!(screen.shows(l10n.editor_save_before_funding()), 0);
	}

	#[test]
	fn a_reward_that_has_ended_is_not_funded_again() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Ended));
		assert_eq!(screen.shows(L10n::new(&[]).hub_fund()), 0);
		screen.press(PUBLISH);
		assert_eq!(screen.shows("Publish now"), 1);
	}

	/// The page as a browser shows it: every write redraws it at once, even
	/// halfway through a press, and ends what only that drawing held.
	fn browser(draft: DraftInput) -> WidgetTester {
		let action = "river".into();
		let page = EditAction { action }.into();
		browser_of(page, &query_scope::<GetDraft>(), draft, |_| {}).0
	}

	/// A `page` of the editor whose `draft` is read from `server` when it's
	/// asked again. `before` is what happens until the page opens.
	pub(in crate::editor) fn browser_of(
		page: Route,
		server: &QueryScope<Args<GetDraft>, DraftInput, FnError>,
		draft: DraftInput,
		before: impl FnOnce(&QueryClient),
	) -> (WidgetTester, QueryClient) {
		let navigation = Navigation::new(Route::Create);
		navigation.navigate(page);
		let shared = Shared::new();
		let owner = Owner::new();
		let client = owner.with(|| {
			shared.provide();
			use_query_client()
		});
		client.set_query_data(
			server,
			GetDraft {
				action_id: "river".into(),
			}
			.into(),
			draft,
		);
		before(&client);
		let state = ScreenState::new();
		let draw = Arc::new(move || {
			owner.cleanup();
			owner.with(|| {
				shared.provide();
				state.provide();
				let mut page =
					defer_regions_scope(|| state.build(|| crate::route(&shared, &navigation)));
				page.expand_regions();
				page
			})
		});
		let effects = Owner::new();
		let redraw = draw.clone();
		effects.with(|| RenderEffect::new(move |_| drop(redraw())));
		let ui = WidgetTester::new(
			move || {
				// The effect runs for as long as its owner lives.
				let _ = &effects;
				draw()
			},
			390.0,
			6000.0,
		)
		.unwrap();
		(ui, client)
	}

	#[test]
	fn a_browser_does_not_ask_without_end_for_a_draft_that_it_cannot_read() {
		let l10n = L10n::new(&[]);
		let river = || "river".to_owned();
		// A copy reads the action once, so only an answer that was out of date
		// before it opens makes it ask.
		for (page, opened) in [
			(EditAction { action: river() }.into(), true),
			(CopyAction { action: river() }.into(), false),
		] {
			set_clock(1_800_000_000_000);
			let asked = Arc::new(AtomicUsize::new(0));
			let count = asked.clone();
			let server = QueryScope::new(move |_: Args<GetDraft>| {
				count.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err::<DraftInput, _>(FnError::Server("notFound".into())))
			})
			.with_name(query_scope::<GetDraft>().name());
			let outdate = |client: &QueryClient| drop(client.invalidate_scope(&server));
			let draft = action(DraftStatus::Draft);
			let (mut ui, client) = browser_of(page, &server, draft, |client| {
				if !opened {
					outdate(client);
				}
			});
			if opened {
				outdate(&client);
			}
			for _ in 0..5 {
				advance(Duration::from_secs(10));
				ui.pump();
			}
			// One read, which the query itself tries three times more.
			assert_eq!(asked.load(Ordering::SeqCst), 4, "opened: {opened}");
			let failed = ui.find_all(&Finder::text(l10n.editor_load_failed())).len();
			assert_eq!(failed, usize::from(!opened));
			if !opened {
				ui.tap(&button(l10n.dialog_retry())).unwrap();
				advance(Duration::from_secs(10));
				assert_eq!(asked.load(Ordering::SeqCst), 8);
			}
		}
	}

	/// A browser draws the form again as soon as it says something, and ends what the
	/// drawing before that read the draft with.
	#[test]
	fn a_browser_asks_whether_a_reward_was_funded_elsewhere_when_publish_is_pressed() {
		let asked = Arc::new(AtomicUsize::new(0));
		let count = asked.clone();
		let server = QueryScope::new(move |_: Args<GetDraft>| {
			count.fetch_add(1, Ordering::SeqCst);
			std::future::ready(Ok::<_, FnError>(rewarded(DraftFunding::Locked)))
		})
		.with_name(query_scope::<GetDraft>().name());
		let action = "river".into();
		let page = EditAction { action }.into();
		let (mut ui, _) = browser_of(page, &server, payable(), |_| {});
		let shows = |ui: &WidgetTester, text| ui.find_all(&Finder::text(text)).len();
		let l10n = L10n::new(&[]);
		assert_eq!(asked.load(Ordering::SeqCst), 0);
		advance(Duration::from_secs(1));
		ui.tap(&button(PUBLISH)).unwrap();
		assert_eq!(shows(&ui, l10n.editor_fund_first()), 1);
		advance(Duration::from_secs(1));
		ui.pump();
		assert_eq!(asked.load(Ordering::SeqCst), 1);
		assert_eq!(shows(&ui, l10n.editor_fund_first()), 0);
		assert_eq!(shows(&ui, l10n.editor_reward_locked()), 1);
	}

	#[test]
	fn a_browser_asks_once_for_the_apps_that_it_cannot_read() {
		set_clock(1_800_000_000_000);
		let kind = ProofKind::App;
		let draft = DraftInput {
			proofs: vec![kind],
			proof_rules: vec![ProofRule::new(kind, "Proof", "Show it.")],
			..action(DraftStatus::Draft)
		};
		let (server, asked) = unreachable::<ListMyApps>();
		let list = |client: &QueryClient| {
			client.set_query_data(&server, ListMyApps {}.into(), Vec::new());
		};
		let action = "river".into();
		let page = EditAction { action }.into();
		let (mut ui, client) = browser_of(page, &query_scope::<GetDraft>(), draft, list);
		let l10n = L10n::new(&[]);
		assert!(ui.find(&Finder::text(l10n.editor_app_none())).is_ok());
		drop(client.invalidate_scope(&server));
		for _ in 0..5 {
			advance(Duration::from_secs(5));
			ui.pump();
		}
		assert!(ui.find(&Finder::text(l10n.editor_apps_failed())).is_ok());
		assert_eq!(asked.load(Ordering::SeqCst), 4);
	}

	#[test]
	fn a_browser_checks_and_says_where_funding_works() {
		let _browser = on(Device::Browser);
		let l10n = L10n::new(&[]);
		server(&["escrowNotFound", "escrowNotFinal", "draft"]);
		let mut ui = browser(rewarded(DraftFunding::AwaitingFunding));
		let shows = |ui: &WidgetTester, text| ui.find_all(&Finder::text(text)).len();
		let wait = |ui: &mut WidgetTester, seconds| {
			advance(Duration::from_secs(seconds));
			ui.pump();
		};
		wait(&mut ui, 0);
		assert_eq!(shows(&ui, l10n.escrow_checking()), 1);
		// While something may be on its way, nobody is sent to fund it.
		assert_eq!(shows(&ui, l10n.funding_needs_wallet()), 0);
		wait(&mut ui, 2);
		assert_eq!(shows(&ui, l10n.funding_almost_there()), 1);
		wait(&mut ui, 3);
		assert_eq!(shows(&ui, l10n.funding_lapsed()), 1);
		wait(&mut ui, 60);
		assert_eq!(asked(), [0, 2_000, 5_000]);

		// This browser has no wallet, so there's nothing to press.
		assert_eq!(shows(&ui, l10n.funding_needs_wallet()), 1);
		assert!(ui.find(&button(l10n.hub_fund())).is_err());
		assert!(FUNDING.take().is_none());
	}

	const OFF: &str = "Rewards aren't available on this server yet.";
	const OFF_WITH_A_REWARD: &str = "Rewards aren't available on this server yet. To publish this \
	                                 action without one, clear the amount and save.";
	const TEST_MONEY: &str = "Rewards here use Solana's test network, so this USDC has no value.";
	const NEEDS_WALLET: &str = "To fund this reward, open the draft in a browser that has a Solana wallet, or in Verily on an Android phone that has a Solana wallet app.";
	const OPEN_APP: &str = "Open the Verily app";
	const CODE: &str = "Code that opens this draft on your phone";

	fn field(label: &str) -> Finder {
		Finder::aria_role(leptoskit::native::Role::TextBox, label)
	}

	/// The server has said what its rewards are like.
	fn learn(screen: &mut Screen, support: RewardSupport) {
		screen.settle();
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<GetRewardSupport>(),
				GetRewardSupport {}.into(),
				support,
			);
		});
		screen.ui.pump();
	}

	/// How many amount fields and Fund buttons there are.
	fn parts(screen: &Screen) -> [usize; 2] {
		let l10n = L10n::new(&[]);
		let amount = field(l10n.editor_reward_amount_label());
		[
			screen.ui.find_all(&amount).len(),
			screen.ui.find_all(&button(l10n.hub_fund())).len(),
		]
	}

	#[test]
	fn a_server_without_rewards_says_so_in_place_of_the_fields() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::open(Route::NewAction);
		assert_eq!(parts(&screen), [1, 0]);
		learn(&mut screen, RewardSupport::Off);
		assert_eq!(parts(&screen), [0, 0]);
		assert_eq!(screen.shows(OFF), 1);
		for text in [l10n.editor_reward_help(), TEST_MONEY, NEEDS_WALLET] {
			assert_eq!(screen.shows(text), 0, "{text}");
		}
	}

	#[test]
	fn a_reward_that_nobody_can_fund_can_be_taken_out() {
		let l10n = L10n::new(&[]);
		let amount = field(l10n.editor_reward_amount_label());
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		assert_eq!(parts(&screen), [1, 1]);
		learn(&mut screen, RewardSupport::Off);
		// It's above the amount, and nothing on the page asks for the funding.
		let says = screen.ui.find(&Finder::text(OFF_WITH_A_REWARD)).unwrap();
		assert!(says.frame.y < screen.ui.find(&amount).unwrap().frame.y);
		assert_eq!(parts(&screen), [1, 0]);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(OFF_WITH_A_REWARD), 2);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
		assert_eq!(screen.shows("Publish now"), 0);
		// Once the server has rewards again, there's nothing to take out.
		learn(&mut screen, RewardSupport::TestMoney);
		assert_eq!(screen.shows(OFF_WITH_A_REWARD), 0);
		assert_eq!(parts(&screen), [1, 1]);
		learn(&mut screen, RewardSupport::Off);
		assert_eq!(screen.shows(OFF_WITH_A_REWARD), 1);
		// Another amount can't be funded either, saved or not.
		screen.ui.enter_text(&amount, "3").unwrap();
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.editor_save_before_funding()), 0);

		// The field stays under the hands of who empties it.
		screen.ui.enter_text(&amount, "").unwrap();
		screen.ui.pump();
		assert_eq!(parts(&screen), [1, 0]);
		assert_eq!([screen.shows(OFF), screen.shows(OFF_WITH_A_REWARD)], [1, 0]);
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 2,
		}));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(last_sent::<SaveAction>().draft.reward_amount, "");
		screen.press(PUBLISH);
		assert_eq!(screen.shows("Publish now"), 1);
	}

	/// Publish saves it first, and that much works without rewards.
	#[test]
	fn a_changed_reward_that_nobody_can_fund_is_saved_before_publishing_says_so() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::editing(payable());
		screen.settle();
		learn(&mut screen, RewardSupport::Off);
		let amount = field(l10n.editor_reward_amount_label());
		screen.ui.enter_text(&amount, "3").unwrap();
		screen.ui.pump();
		assert_eq!(screen.shows(OFF_WITH_A_REWARD), 1);
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 2,
		}));
		screen.press(PUBLISH);
		screen.settle();
		assert_eq!(last_sent::<SaveAction>().draft.reward_amount, "3");
		assert_eq!(screen.shows(OFF_WITH_A_REWARD), 2);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
		assert_eq!(screen.shows("Publish now"), 0);
	}

	#[test]
	fn an_escrow_outlasts_a_server_that_turned_rewards_off() {
		let l10n = L10n::new(&[]);
		for (funding, says) in [
			(DraftFunding::AwaitingFunding, l10n.escrow_checking()),
			(DraftFunding::Locked, l10n.hub_reward_funded()),
			(DraftFunding::Ended, l10n.editor_reward_ended()),
		] {
			server(&["rewardsUnavailable"]);
			let mut screen = Screen::editing(rewarded(funding));
			screen.settle();
			assert_eq!(screen.shows(says), 1, "{funding:?}");
			let [amounts, _] = parts(&screen);
			learn(&mut screen, RewardSupport::Off);
			assert_eq!(screen.shows(says), 1, "{funding:?}");
			assert_eq!(parts(&screen), [amounts, 0], "{funding:?}");
			let off = [screen.shows(OFF), screen.shows(OFF_WITH_A_REWARD)];
			assert_eq!(off, [0, 0], "{funding:?}");
		}
	}

	/// The money may still turn up, but the server would refuse another try.
	#[test]
	fn a_server_without_rewards_only_looks_for_an_escrow_again() {
		serve_from("https://app.example.com");
		let l10n = L10n::new(&[]);
		for (device, ways) in [
			(None, [0, 0]),
			(Some(Phone::Android), [1, 0]),
			(Some(Phone::Iphone), [0, 0]),
		] {
			let _browser = device.map(|phone| on_phone(phone, Device::Browser));
			server(&["escrowNotFound"]);
			let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
			wait(&mut screen, 600);
			assert_eq!(screen.shows(l10n.funding_sent_not_visible()), 1);
			let shows = |screen: &Screen| {
				[
					screen.buttons(&[OPEN_APP])[0],
					screen.ui.find_all(&Finder::label(CODE)).len(),
				]
			};
			assert_eq!(offers(&mut screen), (device.is_none(), true));
			assert_eq!(shows(&screen), ways, "{device:?}");
			learn(&mut screen, RewardSupport::Off);
			assert_eq!(offers(&mut screen), (false, true));
			assert_eq!(shows(&screen), [0, 0], "{device:?}");
			assert_eq!(screen.shows(NEEDS_WALLET), 0, "{device:?}");
			let before = asked().len();
			screen.press(l10n.funding_check_again());
			screen.settle();
			assert_eq!(asked().len(), before + 1);
		}
	}

	#[test]
	fn test_money_is_named_once_beside_the_amount_and_the_fund_button() {
		let l10n = L10n::new(&[]);
		let amount = field(l10n.editor_reward_amount_label());
		for (support, times) in [(RewardSupport::TestMoney, 1), (RewardSupport::RealMoney, 0)] {
			let mut new = Screen::open(Route::NewAction);
			learn(&mut new, support);
			assert_eq!(new.shows(TEST_MONEY), times);
			new.ui.enter_text(&amount, "2").unwrap();
			new.ui.pump();
			assert_eq!(new.shows(TEST_MONEY), times);

			let mut saved = Screen::editing(rewarded(DraftFunding::Editable));
			learn(&mut saved, support);
			assert_eq!(saved.shows(TEST_MONEY), times);
			assert_eq!(parts(&saved), [1, 1]);
			assert_eq!([saved.shows(OFF), saved.shows(NEEDS_WALLET)], [0, 0]);
			if times == 1 {
				// Nobody has to scroll from one to the other. Only what the wallet will ask
				// is between them.
				let says = saved.ui.find(&Finder::text(TEST_MONEY)).unwrap().frame;
				let fund = saved.ui.find(&button(l10n.hub_fund())).unwrap().frame;
				let between = fund.y - (says.y + says.height);
				assert!((0.0..160.0).contains(&between), "{between}");
			}

			// This one may have been funded before the server moved to the test
			// network, and then its money is real.
			for funding in [
				DraftFunding::AwaitingFunding,
				DraftFunding::Locked,
				DraftFunding::Ended,
			] {
				let mut funded = Screen::editing(rewarded(funding));
				learn(&mut funded, support);
				assert_eq!(funded.shows(TEST_MONEY), 0, "{funding:?}");
			}
		}
	}

	#[test]
	fn an_answer_that_is_on_its_way_or_failed_claims_nothing() {
		for failed in [false, true] {
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			if failed {
				screen.settle();
			}
			let asked = screen.owner.with(|| {
				let request = GetRewardSupport {}.into();
				use_query_client().get_query_state(&query_scope::<GetRewardSupport>(), &request)
			});
			assert_eq!(asked.expect("a request").error.is_some(), failed);
			for text in [OFF, OFF_WITH_A_REWARD, TEST_MONEY, NEEDS_WALLET] {
				assert_eq!(screen.shows(text), 0, "{text}");
			}
			assert_eq!(parts(&screen), [1, 1]);
			// One press still opens the wallet.
			drop(fund(&mut screen));
		}
	}

	#[test]
	fn a_build_without_a_wallet_says_so_as_soon_as_a_reward_is_asked_for() {
		let l10n = L10n::new(&[]);
		let amount = field(l10n.editor_reward_amount_label());
		let says = |support| {
			let mut screen = Screen::open(Route::NewAction);
			if let Some(support) = support {
				learn(&mut screen, support);
			}
			let before = screen.shows(NEEDS_WALLET);
			if support != Some(RewardSupport::Off) {
				screen.ui.enter_text(&amount, "2").unwrap();
				screen.ui.pump();
				// What's typed isn't stored, so it can't be opened elsewhere yet.
				assert_eq!(screen.shows(l10n.editor_save_before_funding()), 1);
				assert_eq!(screen.buttons(&[OPEN_APP]), [0]);
				assert_eq!(screen.ui.find_all(&Finder::label(CODE)).len(), 0);
			}
			[before, screen.shows(NEEDS_WALLET)]
		};
		let known = [
			None,
			Some(RewardSupport::TestMoney),
			Some(RewardSupport::RealMoney),
		];
		for device in [
			|| on(Device::Browser),
			|| on(Device::Desktop),
			|| on_phone(Phone::Iphone, Device::Browser),
			|| on_phone(Phone::Iphone, Device::Phone),
		] {
			let _device = device();
			for support in known {
				assert_eq!(says(support), [0, 1]);
			}
			assert_eq!(says(Some(RewardSupport::Off)), [0, 0]);
		}
		for support in known {
			assert_eq!(says(support), [0, 0]);
		}
	}

	#[test]
	fn a_browser_leads_to_the_stored_draft_on_an_android_phone() {
		serve_from("https://app.example.com");
		let ways = |screen: &mut Screen, width| {
			screen.ui.resize(width, 6000.0).unwrap();
			screen.ui.pump();
			assert_eq!(screen.shows(NEEDS_WALLET), 1);
			assert_eq!(parts(screen), [1, 0]);
			let code = screen.ui.find_all(&Finder::label(CODE)).len();
			[screen.buttons(&[OPEN_APP])[0], code]
		};
		let editing = || Screen::editing(rewarded(DraftFunding::Editable));
		// A phone can be held sideways, and it can't scan its own screen.
		{
			let _browser = on_phone(Phone::Android, Device::Browser);
			let mut screen = editing();
			for width in [390.0, 915.0] {
				assert_eq!(ways(&mut screen, width), [1, 0]);
				screen.press(OPEN_APP);
				assert_eq!(went_to().as_deref(), Some("verily://actions/river/edit"));
			}
		}
		// A window on a computer can be as narrow as a phone.
		{
			let _browser = on(Device::Browser);
			let mut screen = editing();
			for width in [320.0, 1280.0] {
				assert_eq!(ways(&mut screen, width), [0, 1]);
				let code = screen.ui.find(&Finder::label(CODE)).unwrap().frame;
				assert!(code.x >= 0.0 && code.x + code.width <= width, "{code:?}");
			}
			let code = screen.ui.find(&Finder::label(CODE)).unwrap();
			let draft = "https://app.example.com/actions/river/edit";
			let expected = qr_drawing(draft, CODE.into()).unwrap();
			let modules = |props: &leptoskit::native::NativeProps| {
				props.drawing.as_ref().unwrap().paths()[0].data().clone()
			};
			assert_eq!(modules(&code.props), modules(&expected.props));
		}
		// Nothing opens the draft on another phone from here.
		for device in [
			|| on(Device::Desktop),
			|| on_phone(Phone::Iphone, Device::Browser),
			|| on_phone(Phone::Iphone, Device::Phone),
		] {
			let _device = device();
			let mut screen = editing();
			for width in [390.0, 1280.0] {
				assert_eq!(ways(&mut screen, width), [0, 0]);
			}
		}
	}

	#[test]
	fn unsaved_changes_come_before_the_way_to_the_phone() {
		let _browser = on_phone(Phone::Android, Device::Browser);
		let l10n = L10n::new(&[]);
		let title = field(l10n.editor_title_label());
		set_clock(NOW);
		let mut draft = rewarded(DraftFunding::Editable);
		draft.schedule.as_mut().unwrap().expires_at = Some("2027-02-15T23:59:00+00:00".into());
		let mut screen = Screen::editing(draft);
		let shows = |screen: &Screen| {
			[
				screen.shows(l10n.editor_save_before_funding()),
				screen.shows(NEEDS_WALLET),
				screen.buttons(&[OPEN_APP])[0],
			]
		};
		assert_eq!(shows(&screen), [0, 1, 1]);
		screen.ui.enter_text(&title, "Film the river").unwrap();
		screen.ui.pump();
		assert_eq!(shows(&screen), [1, 1, 0]);
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 2,
		}));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(shows(&screen), [0, 1, 1]);
	}

	/// A server whose draft has the funding that `answers` name, one for each
	/// read, and then keeps the last one.
	fn drafts(
		answers: &[DraftFunding],
	) -> (
		QueryScope<Args<GetDraft>, DraftInput, FnError>,
		Arc<AtomicUsize>,
	) {
		let answers = answers.to_vec();
		let asked = Arc::new(AtomicUsize::new(0));
		let count = asked.clone();
		let server = QueryScope::new(move |_: Args<GetDraft>| {
			let next = count.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
			std::future::ready(Ok::<_, FnError>(rewarded(answers[next])))
		})
		.with_name(query_scope::<GetDraft>().name());
		(server, asked)
	}

	fn open_draft() -> Route {
		let action = "river".into();
		EditAction { action }.into()
	}

	#[test]
	fn a_page_that_stays_in_view_notices_that_the_phone_funded_the_reward() {
		use DraftFunding::{AwaitingFunding, Editable, Locked};
		let l10n = L10n::new(&[]);
		// The phone can be done before this page reads the draft again, or be
		// waiting for Solana still.
		for answers in [
			vec![Editable, Editable, Locked],
			vec![Editable, AwaitingFunding, AwaitingFunding, Locked],
		] {
			let _browser = on_phone(Phone::Android, Device::Browser);
			server(&["escrowNotFound", "escrowNotFinal", "funded"]);
			let (drafts, asked) = drafts(&answers);
			let page = open_draft();
			let (mut ui, _) = browser_of(page, &drafts, rewarded(Editable), |_| {});
			assert!(ui.find(&button(OPEN_APP)).is_ok());
			for _ in 0..12 {
				advance(Duration::from_secs(5));
				ui.pump();
			}
			let shows = |text| ui.find_all(&Finder::text(text)).len();
			assert_eq!(shows(l10n.hub_reward_funded()), 1, "{answers:?}");
			assert_eq!([shows(NEEDS_WALLET), shows(OPEN_APP)], [0, 0]);
			// Drawing the page asked once more. Then there's nothing left to look for.
			advance(Duration::from_secs(1));
			let before = asked.load(Ordering::SeqCst);
			advance(Duration::from_secs(3_600));
			assert_eq!(asked.load(Ordering::SeqCst), before, "{answers:?}");
		}
	}

	#[test]
	fn a_page_stops_looking_for_a_funding_that_never_comes() {
		let looked = |device, funding| {
			let _device = on(device);
			server(&["draft"]);
			let (drafts, asked) = drafts(&[funding]);
			let page = open_draft();
			let (_ui, _) = browser_of(page, &drafts, rewarded(funding), |_| {});
			advance(Duration::from_secs(3_600));
			asked.load(Ordering::SeqCst)
		};
		let unfunded = DraftFunding::Editable;
		assert_eq!(looked(Device::Browser, unfunded), LOOKS as usize);
		// The Android app funds it itself, and a funded one needs nothing.
		assert_eq!(looked(Device::Phone, unfunded), 0);
		assert_eq!(looked(Device::Browser, DraftFunding::Locked), 0);
	}

	/// The page can stay open for whoever signed in next. Nothing of what its
	/// creator typed is left to read, and nobody reads their draft again.
	#[test]
	fn a_page_stops_looking_once_its_creator_has_signed_out() {
		let _browser = on_phone(Phone::Android, Device::Browser);
		server(&["draft"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		assert_eq!(screen.buttons(&[OPEN_APP]), [1]);
		// The next person's page has a client of its own.
		let client = screen.owner.with(use_query_client);
		// Every read fails, because calls can't leave a unit test.
		let reads = || {
			let action_id = "river".into();
			client
				.get_query_state(&query_scope::<GetDraft>(), &GetDraft { action_id }.into())
				.expect("the creator's draft")
				.meta
				.error_update_count
		};
		screen.settle();
		let before = reads();
		wait(&mut screen, 15);
		assert_eq!(reads(), before + 1);
		screen.switch_account();
		wait(&mut screen, 60);
		assert_eq!(reads(), before + 1);
		wait(&mut screen, 3_600);
		assert!(asked().is_empty(), "nobody is left to ask for");
	}

	#[test]
	fn another_try_on_the_phone_is_looked_at_afresh() {
		let _browser = on_phone(Phone::Android, Device::Browser);
		let l10n = L10n::new(&[]);
		// This page heard itself that the first try came to nothing.
		server(&["draft", "funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(screen.shows(l10n.funding_lapsed()), 1);
		later(&mut screen, rewarded(DraftFunding::Editable));
		later(&mut screen, rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);

		// The phone heard it, after this page had stopped checking.
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		wait(&mut screen, 600);
		assert_eq!(screen.shows(l10n.funding_sent_not_visible()), 1);
		assert_eq!(offers(&mut screen), (false, true));
		later(&mut screen, rewarded(DraftFunding::Editable));
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.funding_sent_not_visible()), 0);
		assert_eq!(offers(&mut screen), (false, false));
		assert_eq!(screen.buttons(&[OPEN_APP]), [1]);
		server(&["funded"]);
		later(&mut screen, rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);

		// It took the money back out of an escrow that didn't match.
		server(&["escrowMismatch", "funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(screen.shows(l10n.funding_mismatch()), 1);
		later(&mut screen, rewarded(DraftFunding::Editable));
		screen.ui.pump();
		assert_eq!(screen.shows(GONE), 1);
		later(&mut screen, rewarded(DraftFunding::AwaitingFunding));
		screen.settle();
		assert_eq!(
			[screen.shows(GONE), screen.shows(l10n.hub_reward_funded())],
			[0, 1]
		);
	}

	const LINK: &str = "verily://actions/river/edit";

	#[test]
	fn a_link_to_a_draft_opens_the_editor_and_does_nothing_there() {
		server(&["funded"]);
		let mut screen = Screen::open(Route::Create);
		phone_links::deliver(&screen.navigation, LINK, OpenMode::Navigate);
		assert_eq!(screen.navigation.current(), open_draft());
		screen.answer(rewarded(DraftFunding::Editable));
		learn(&mut screen, RewardSupport::TestMoney);
		wait(&mut screen, 600);
		assert_eq!(parts(&screen), [1, 1]);
		assert!(FUNDING.take().is_none());
		assert!(asked().is_empty());
		assert_eq!(times_sent::<SaveAction>(), 0);
		assert_eq!(times_sent::<PublishAction>(), 0);
		assert_eq!(screen.shows("Publish now"), 0);
	}

	#[test]
	fn a_link_to_a_draft_leaves_an_open_form_as_it_was() {
		let l10n = L10n::new(&[]);
		let title = field(l10n.editor_title_label());
		let typed = |screen: &Screen| screen.ui.find(&title).unwrap().props.value.clone();
		set_clock(NOW);
		// Somebody else's draft can't be read, just as no answer comes in a test.
		for own in [true, false] {
			let mut screen = Screen::open(Route::NewAction);
			screen.ui.enter_text(&title, "Half a thought").unwrap();
			screen.ui.pump();
			phone_links::deliver(&screen.navigation, LINK, OpenMode::Navigate);
			screen.ui.pump();
			if own {
				screen.answer(rewarded(DraftFunding::Editable));
				assert_eq!(typed(&screen).as_deref(), Some("Photograph the river"));
			} else {
				screen.settle();
				assert_eq!(screen.shows(l10n.editor_load_failed()), 1);
			}
			screen.back();
			assert_eq!(screen.navigation.current(), Route::NewAction);
			assert_eq!(typed(&screen).as_deref(), Some("Half a thought"));
		}

		// The same draft is open already, with changes that aren't saved.
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.ui.enter_text(&title, "Film the river").unwrap();
		screen.ui.pump();
		phone_links::deliver(&screen.navigation, LINK, OpenMode::Navigate);
		later(&mut screen, rewarded(DraftFunding::Editable));
		assert_eq!(typed(&screen).as_deref(), Some("Film the river"));
		assert_eq!(screen.shows(l10n.editor_save_before_funding()), 1);
	}

	/// The server stores the number, so another way to write it is no change.
	#[test]
	fn an_amount_written_another_way_can_be_funded_as_it_was_saved() {
		let l10n = L10n::new(&[]);
		let amount = field(l10n.editor_reward_amount_label());
		let saved = DraftInput {
			reward_amount: "1.25".into(),
			..rewarded(DraftFunding::Editable)
		};
		let mut screen = Screen::editing(saved);
		for (typed, same) in [
			("1.250", true),
			("1.25 ", true),
			("1.2", false),
			("1.25x", false),
			("", false),
		] {
			screen.ui.enter_text(&amount, typed).unwrap();
			screen.ui.pump();
			let off = !typed.is_empty() && !same;
			let says = screen.shows(l10n.editor_save_before_funding());
			assert_eq!(says, usize::from(off), "{typed:?}");
			let fund = screen.ui.find_all(&button(l10n.hub_fund()));
			let on = fund.iter().any(|fund| fund.props.enabled != Some(false));
			assert_eq!(on, same, "{typed:?}");
		}
	}

	const FUND: &str = "Fund reward";
	const LINKING: &str = "Waiting for your wallet…";

	/// The states of the buttons with these `names`.
	fn states(ui: &WidgetTester, names: &[&str]) -> Vec<ButtonState> {
		let found = names.iter().flat_map(|name| ui.find_all(&button(name)));
		found.map(|button| ButtonState::of(&button)).collect()
	}

	/// The draft in a browser that draws it again after every write, and how often
	/// it was read.
	fn draft_in_a_browser() -> (WidgetTester, Arc<AtomicUsize>) {
		let (drafts, reads) = drafts(&[DraftFunding::AwaitingFunding, DraftFunding::Locked]);
		let draft = rewarded(DraftFunding::Editable);
		(browser_of(open_draft(), &drafts, draft, |_| {}).0, reads)
	}

	/// The focus is led all the way, or a browser would put it at the top.
	#[test]
	fn a_browser_with_one_wallet_funds_with_one_press() {
		let _browser = on(Device::Browser);
		let l10n = L10n::new(&[]);
		arrive(TestWallet::named("Phantom"));
		server(&["escrowNotFinal", "funded"]);
		let (mut ui, reads) = draft_in_a_browser();
		let shows = |ui: &WidgetTester, text| ui.find_all(&Finder::text(text)).len();
		assert_eq!(states(&ui, &[FUND, "Phantom"]), [ButtonState::Ready]);
		assert_eq!(shows(&ui, NEEDS_WALLET), 0);
		assert!(ui.find_all(&Finder::label(CODE)).is_empty());
		let mut led = Led::default();
		ui.tap(&button(FUND)).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), LINKING);

		// It says nothing about the money before the server does.
		advance(Duration::from_secs(3));
		ui.pump();
		let account = test_page::key(9).address();
		assert_eq!(
			test_page::asked(),
			[
				"connect Phantom".to_owned(),
				format!("prepare funding river 1 {account}"),
				format!("send the transaction as {account} on solana:devnet"),
			]
		);
		assert_eq!(asked(), [3_000]);
		SERVER.with_borrow(|server| {
			assert_eq!(server.as_ref().unwrap().asked[0].1, test_page::signed_by(9));
		});
		assert_eq!(shows(&ui, l10n.funding_almost_there()), 1);
		assert_eq!(states(&ui, &[FUND]), [ButtonState::Disabled]);
		advance(Duration::from_secs(2));
		ui.pump();
		assert_eq!(shows(&ui, l10n.hub_reward_funded()), 1);
		assert!(states(&ui, &[FUND]).is_empty());
		assert!(led.stays(&ui));

		// Nobody is led to a phone, so nothing looks what one did.
		let before = reads.load(Ordering::SeqCst);
		advance(Duration::from_secs(3_600));
		assert_eq!(reads.load(Ordering::SeqCst), before);
		assert!(FUNDING.take().is_none());
	}

	#[test]
	fn with_several_wallets_the_press_opens_a_button_for_each() {
		let _browser = on(Device::Browser);
		for name in ["Phantom", "Solflare"] {
			arrive(TestWallet::named(name));
		}
		server(&["funded"]);
		let (mut ui, _) = draft_in_a_browser();
		let names = ["Phantom", "Solflare"];
		let expanded = |ui: &WidgetTester| ui.find(&button(FUND)).unwrap().props.aria().expanded;
		assert_eq!((states(&ui, &names), expanded(&ui)), (vec![], Some(false)));
		let mut led = Led::default();
		ui.tap(&button(FUND)).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "Phantom");
		assert_eq!(states(&ui, &names), [ButtonState::Ready; 2]);
		assert_eq!(expanded(&ui), Some(true));
		// The same button closes them again.
		ui.tap(&button(FUND)).unwrap();
		ui.pump();
		assert_eq!(
			(states(&ui, &names), led.to(&ui)),
			(vec![], FUND.to_owned())
		);
		assert!(test_page::asked().is_empty());

		// While the reward can't be funded there's nothing to choose, and the choice
		// doesn't come back by itself.
		ui.tap(&button(FUND)).unwrap();
		ui.pump();
		assert_eq!(states(&ui, &names), [ButtonState::Ready; 2]);
		let amount = L10n::new(&[]).editor_reward_amount_label();
		let amount = Finder::aria_role(leptoskit::native::Role::TextBox, amount);
		let typed = ui.find(&amount).unwrap().props.value.clone().unwrap();
		for (typed, fund) in [("3", ButtonState::Disabled), (&*typed, ButtonState::Ready)] {
			ui.enter_text(&amount, typed).unwrap();
			ui.pump();
			assert_eq!(states(&ui, &[FUND]), [fund]);
			assert_eq!((states(&ui, &names), expanded(&ui)), (vec![], Some(false)));
		}

		ui.tap(&button(FUND)).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "Phantom");
		ui.tap(&button("Solflare")).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), LINKING);
		assert_eq!(states(&ui, &names), []);
		advance(Duration::from_secs(10));
		ui.pump();
		assert_eq!(test_page::asked()[0], "connect Solflare");
		let funded = Finder::text(L10n::new(&[]).hub_reward_funded());
		assert!(ui.find(&funded).is_ok());
		assert!(led.stays(&ui));
	}

	/// Only what is certain is said at once. The chain says the rest.
	#[test]
	fn a_wallet_in_the_browser_that_sent_nothing_says_why_and_the_rest_is_read() {
		use test_page::account;

		let _browser = on(Device::Browser);
		let l10n = L10n::new(&[]);
		let wallet = || TestWallet::named("Phantom");
		let sharing = |accounts: Vec<_>| TestWallet {
			accounts: [accounts.clone(), accounts],
			..wallet()
		};
		let connects = |fault| TestWallet {
			connects: Err(fault),
			..wallet()
		};
		let sends = |sends| TestWallet { sends, ..wallet() };
		let mut for_text = account(9);
		for_text.features.pop();
		for (wallet, says) in [
			(
				connects(LinkFault::Cancelled),
				Some(l10n.funding_wallet_cancelled()),
			),
			(
				connects(LinkFault::Failed),
				Some(l10n.funding_wallet_failed()),
			),
			(sharing(vec![]), Some(l10n.funding_wallet_invalid())),
			(
				sharing(vec![for_text]),
				Some("That wallet didn't work here. Try another wallet or account."),
			),
			(
				TestWallet {
					takes: Duration::from_secs(600),
					..wallet()
				},
				Some(l10n.funding_wallet_timed_out()),
			),
			(
				TestWallet {
					accounts: [vec![account(9)], vec![account(4)]],
					..wallet()
				},
				Some(l10n.funding_wallet_failed()),
			),
			(
				sends(Err((Some(4001.0), ""))),
				Some(l10n.funding_wallet_cancelled()),
			),
			(sends(Err((None, "Internal error"))), None),
			(sends(Ok(|_, _| None)), None),
			(sends(Ok(|_, _| Some(vec![7; 64]))), None),
			(
				TestWallet {
					sends_in: Duration::from_secs(600),
					..wallet()
				},
				None,
			),
		] {
			server(&["escrowNotFound"]);
			arrive(wallet);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			screen.press(FUND);
			assert_eq!(screen.shows(LINKING), 1);
			wait(&mut screen, 125);
			assert_eq!(
				screen.shows(says.unwrap_or(l10n.escrow_checking())),
				1,
				"{says:?}"
			);
			assert_eq!(screen.shows(l10n.hub_reward_funded()), 0);
			SERVER.with_borrow(|server| {
				let asked = &server.as_ref().unwrap().asked;
				assert_eq!(asked.is_empty(), says.is_some(), "{says:?}");
				// It can't name what no wallet told it.
				assert!(asked.iter().all(|(_, signature)| signature.is_empty()));
			});
			// A second signature waits until the chain was read for long enough.
			assert_eq!(offers(&mut screen), (says.is_some(), false), "{says:?}");
			leave("Phantom");
			// Whatever this page still looks for is over before the next one.
			wait(&mut screen, 3_600);
		}
	}

	#[test]
	fn two_presses_before_the_page_redraws_ask_one_wallet_once() {
		let _browser = on(Device::Browser);
		let connects = || {
			let asked = test_page::asked().into_iter();
			asked.filter(|it| it.starts_with("connect ")).count()
		};
		arrive(TestWallet::named("Phantom"));
		server(&["funded"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press_twice(FUND);
		wait(&mut screen, 0);
		// The second one doesn't end the wait for the first one's answer.
		assert_eq!(screen.shows(LINKING), 1);
		assert_eq!(states(&screen.ui, &[FUND]), [ButtonState::Disabled]);
		wait(&mut screen, 10);
		assert_eq!(connects(), 1);

		arrive(TestWallet::named("Solflare"));
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(FUND);
		screen.press_at_once(&["Solflare", "Phantom"]);
		wait(&mut screen, 10);
		assert_eq!(connects(), 1);

		// While the page looks for an escrow, one could still be on its way.
		leave("Solflare");
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		wait(&mut screen, 200);
		assert_eq!(offers(&mut screen), (true, true));
		screen.press_at_once(&[L10n::new(&[]).funding_check_again(), FUND]);
		wait(&mut screen, 10);
		assert_eq!(connects(), 0);
	}

	/// Time alone draws nothing, so the buttons are still there.
	#[test]
	fn a_press_that_comes_too_late_leads_to_the_date() {
		let _browser = on(Device::Browser);
		let l10n = L10n::new(&[]);
		for names in [&["Phantom"][..], &["Phantom", "Solflare"][..]] {
			for name in names {
				arrive(TestWallet::named(name));
			}
			for opened in [false, true] {
				let mut screen = Screen::editing(payable());
				screen.settle();
				let mut pressed = FUND;
				if opened && names.len() > 1 {
					screen.press(FUND);
					pressed = "Solflare";
				}
				let mut led = Led::default();
				if pressed != FUND {
					assert_eq!(led.to(&screen.ui), "Phantom");
				}
				set_clock(1_900_000_000_000);
				screen.ui.tap(&button(pressed)).unwrap();
				screen.ui.pump();
				led.to(&screen.ui);
				assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 1);
				assert_eq!(states(&screen.ui, &["Phantom", "Solflare"]), []);
				assert_eq!(states(&screen.ui, &[FUND]), [ButtonState::Disabled]);
				wait(&mut screen, 10);
				assert!(test_page::asked().is_empty());
			}
		}
	}

	#[test]
	fn a_wallet_that_comes_later_takes_the_place_of_the_way_to_the_phone() {
		let _browser = on(Device::Browser);
		serve_from("https://app.example.com");
		server(&["funded"]);
		let ways = |ui: &WidgetTester| {
			[
				ui.find_all(&Finder::text(NEEDS_WALLET)).len(),
				ui.find_all(&Finder::label(CODE)).len(),
				ui.find_all(&button(FUND)).len(),
			]
		};
		// This one can only link.
		let mut links = TestWallet::named("Only links");
		links.says.as_mut().unwrap().sends = None;
		arrive(links);
		let (mut ui, _) = draft_in_a_browser();
		assert_eq!(ways(&ui), [1, 1, 0]);
		arrive(TestWallet::named("Phantom"));
		ui.pump();
		assert_eq!(ways(&ui), [0, 0, 1]);
		leave("Phantom");
		ui.pump();
		assert_eq!(ways(&ui), [1, 1, 0]);
		arrive(TestWallet::named("Phantom"));
		ui.pump();
		ui.tap(&button(FUND)).unwrap();
		advance(Duration::from_secs(3));
		assert!(was_asked("send the transaction"));
	}

	/// The wallet's window can stay open for minutes, and somebody else can sign in
	/// on this page meanwhile.
	#[test]
	fn a_wallet_and_the_server_are_asked_nothing_more_after_signing_out() {
		let _browser = on(Device::Browser);
		for (after, last) in [
			(Duration::from_secs(10), "connect "),
			(Duration::from_millis(20_500), "prepare "),
			(Duration::from_secs(30), "send "),
		] {
			for stays in [false, true] {
				arrive(TestWallet {
					takes: Duration::from_secs(20),
					sends_in: Duration::from_secs(20),
					..TestWallet::named("Phantom")
				});
				server(&["funded"]);
				let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
				screen.press(FUND);
				advance(after);
				screen.ui.pump();
				assert_eq!(screen.shows(LINKING), 1);
				if stays {
					screen.switch_account();
				} else {
					screen.sign_out();
				}
				wait(&mut screen, 3_600);
				let questions = test_page::asked();
				let asked_last = questions.last().unwrap();
				assert!(asked_last.starts_with(last), "{last}: {questions:?}");
				assert!(asked().is_empty(), "nobody is left to ask for");
				assert_eq!(screen.shows(LINKING), 0);
				leave("Phantom");
			}
		}
	}

	/// A button that comes above it must not take its place under somebody's
	/// keyboard.
	#[test]
	fn the_button_that_funds_stays_the_same_whatever_comes_above_it() {
		let _browser = on(Device::Browser);
		let l10n = L10n::new(&[]);
		arrive(TestWallet {
			sends: Err((Some(4001.0), "")),
			..TestWallet::named("Phantom")
		});
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		let element = |screen: &Screen| {
			let frame = screen.ui.find(&button(FUND)).unwrap().frame;
			let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
			screen.ui.surface().hit_test(x, y).unwrap()
		};
		let before = element(&screen);
		screen.press(FUND);
		server_says(&mut screen, DraftFunding::AwaitingFunding);
		wait(&mut screen, 3);
		assert_eq!(offers(&mut screen), (true, false));
		// By now the page says above it that funding has started.
		assert_eq!(screen.shows(l10n.editor_reward_waiting()), 1);
		assert_eq!(element(&screen), before);
		wait(&mut screen, LAPSED_AFTER.as_secs());
		assert_eq!(offers(&mut screen), (true, true));
		assert_eq!(element(&screen), before);

		// That check takes its button away, and the focus goes on to its answer.
		let mut led = Led::default();
		led.to(&screen.ui);
		screen.press(l10n.funding_check_again());
		assert_eq!(led.to(&screen.ui), l10n.escrow_checking());
	}

	const ASKS: &str =
		"Your wallet will ask you to lock 12.5 USDC in escrow on Solana's test network.";

	/// Somebody reads it right before their wallet opens.
	#[test]
	fn what_a_wallet_will_ask_is_right_above_every_button_that_funds() {
		let names = ["Phantom", "Solflare"];
		let known = [
			None,
			Some(RewardSupport::TestMoney),
			Some(RewardSupport::RealMoney),
		];
		let says = |screen: &Screen, pressed: &str| {
			let button = screen.ui.find(&button(pressed)).unwrap();
			assert_eq!(ButtonState::of(&button), ButtonState::Ready, "{pressed}");
			let asks = screen.ui.find_all(&Finder::text(ASKS));
			assert_eq!(asks.len(), 1, "{pressed}");
			let gap = button.frame.y - (asks[0].frame.y + asks[0].frame.height);
			assert!((0.0..160.0).contains(&gap), "{pressed}: {gap}");
		};
		for support in known {
			for funding in [DraftFunding::Editable, DraftFunding::AwaitingFunding] {
				let open = || {
					server(&["escrowNotFound"]);
					let mut screen = Screen::editing(rewarded(funding));
					if let Some(support) = support {
						learn(&mut screen, support);
					}
					// A draft that waits for its escrow is looked at first.
					wait(&mut screen, 200);
					screen
				};
				says(&open(), FUND);

				let _browser = on(Device::Browser);
				arrive(TestWallet::named(names[0]));
				says(&open(), FUND);
				arrive(TestWallet::named(names[1]));
				let mut screen = open();
				screen.press(FUND);
				for pressed in [FUND, names[0], names[1]] {
					says(&screen, pressed);
				}
				assert!(test_page::asked().is_empty());
				for name in names {
					leave(name);
				}
				// Nobody is asked here, so it only says where to go.
				let screen = open();
				assert_eq!([screen.shows(ASKS), screen.shows(NEEDS_WALLET)], [0, 1]);
			}
		}
	}

	/// What is stored is what gets funded, so another amount has to be saved first.
	#[test]
	fn what_a_wallet_will_ask_is_said_only_while_it_can_be_asked() {
		let _browser = on(Device::Browser);
		arrive(TestWallet::named("Phantom"));
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		let says = |screen: &Screen| {
			let says = screen.ui.tree().contains("Your wallet will ask");
			(says, states(&screen.ui, &[FUND]))
		};
		assert_eq!(says(&screen), (true, vec![ButtonState::Ready]));
		let amount = field("Per completion (USDC)");
		screen.ui.enter_text(&amount, "9").unwrap();
		screen.ui.pump();
		assert_eq!(says(&screen), (false, vec![ButtonState::Disabled]));
		screen.ui.enter_text(&amount, "1.25").unwrap();
		screen.ui.pump();
		assert_eq!(says(&screen), (true, vec![ButtonState::Ready]));
		screen.press(FUND);
		assert_eq!(says(&screen), (false, vec![ButtonState::Disabled]));
	}

	#[test]
	fn only_a_press_asks_a_wallet_and_each_press_asks_it_anew() {
		let _browser = on(Device::Browser);
		let l10n = L10n::new(&[]);
		// Nothing is asked by opening the page, by a wallet that comes late or goes,
		// by looking for the escrow, or by time.
		for funding in [DraftFunding::Editable, DraftFunding::AwaitingFunding] {
			server(&["escrowNotFound"]);
			let mut screen = Screen::editing(rewarded(funding));
			arrive(TestWallet::named("Phantom"));
			wait(&mut screen, 400);
			if funding == DraftFunding::AwaitingFunding {
				screen.press(l10n.funding_check_again());
				wait(&mut screen, 400);
			}
			// The choice is open when all but one of them leave.
			arrive(TestWallet::named("Solflare"));
			screen.ui.pump();
			screen.press(FUND);
			assert_eq!(states(&screen.ui, &["Phantom", "Solflare"]).len(), 2);
			leave("Solflare");
			wait(&mut screen, 400);
			assert!(test_page::asked().is_empty(), "{funding:?}");
			leave("Phantom");
		}

		arrive(TestWallet {
			sends: Err((Some(4001.0), "")),
			..TestWallet::named("Phantom")
		});
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		for _ in 0..2 {
			screen.press(FUND);
			wait(&mut screen, 3_600);
			let questions = test_page::asked();
			assert_eq!(questions.len(), 3, "{questions:?}");
			assert_eq!(questions[0], "connect Phantom");
		}
	}

	/// The same choice can't come back by itself after the wallet has answered.
	#[test]
	fn the_choice_is_closed_again_after_a_wallet_declined() {
		let _browser = on(Device::Browser);
		for name in ["Phantom", "Solflare"] {
			arrive(TestWallet {
				sends: Err((Some(4001.0), "")),
				..TestWallet::named(name)
			});
		}
		server(&["escrowNotFound"]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(FUND);
		screen.press("Solflare");
		wait(&mut screen, 5);
		assert_eq!(screen.shows(L10n::new(&[]).funding_wallet_cancelled()), 1);
		assert!(offers(&mut screen).0);
		assert_eq!(states(&screen.ui, &["Phantom", "Solflare"]), []);
	}

	/// A wallet that comes or goes must not move another one under a finger.
	#[test]
	fn a_wallet_keeps_its_button_when_another_one_leaves() {
		let _browser = on(Device::Browser);
		for name in ["Phantom", "Solflare", "Backpack"] {
			arrive(TestWallet::named(name));
		}
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(FUND);
		let element = |screen: &Screen| {
			let frame = screen.ui.find(&button("Solflare")).unwrap().frame;
			let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
			screen.ui.surface().hit_test(x, y).unwrap()
		};
		let before = element(&screen);
		leave("Phantom");
		screen.ui.pump();
		assert_eq!(element(&screen), before);
	}

	/// A reload forgets what the page knew, and a visit to another page doesn't.
	/// Every thread has a page of its own, with nothing from before.
	#[test]
	fn a_page_that_was_closed_after_the_wallet_sent_checks_without_a_signature() {
		let first = std::thread::spawn(|| {
			let _browser = on(Device::Browser);
			arrive(TestWallet::named("Phantom"));
			server(&["escrowNotFound"]);
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			screen.press(FUND);
			wait(&mut screen, 3);
			assert!(was_asked("send the transaction"));
			assert_eq!(
				screen.shows(L10n::new(&[]).escrow_checking()),
				1,
				"nobody knows yet"
			);
		});
		first.join().unwrap();
		// The server has had the draft wait since it prepared the transaction.
		let next = std::thread::spawn(|| {
			let _browser = on(Device::Browser);
			arrive(TestWallet::named("Phantom"));
			server(&["escrowNotFinal", "funded"]);
			let (drafts, _) = drafts(&[DraftFunding::AwaitingFunding, DraftFunding::Locked]);
			let waiting = rewarded(DraftFunding::AwaitingFunding);
			let (mut ui, _) = browser_of(open_draft(), &drafts, waiting, |_| {});
			assert_eq!(states(&ui, &[FUND]), [ButtonState::Disabled]);
			advance(Duration::from_secs(10));
			ui.pump();
			let funded = Finder::text(L10n::new(&[]).hub_reward_funded());
			assert!(ui.find(&funded).is_ok());
			SERVER.with_borrow(|server| {
				let asked = &server.as_ref().unwrap().asked;
				assert_eq!(asked.len(), 2);
				assert!(asked.iter().all(|(_, signature)| signature.is_empty()));
			});
			assert!(test_page::asked().is_empty());
		});
		next.join().unwrap();
	}
}
