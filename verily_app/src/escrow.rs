//! A creator's own reward once it is funded: what the escrow holds, and the
//! one step they can take now.
//!
//! The server reads the chain and says which stage the reward is in. A step
//! needs the wallet that funded it, and a signature proves nothing, so the
//! card only believes what the server reads afterwards. Until it has read the
//! chain again, it never offers to sign a second time.
//!
//! A draft shows the same card for an escrow that can't fund its reward, until
//! the money is out of it.

use std::time::Duration;

use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryScope;
use leptoskit::query::try_sleep;
use leptoskit::query::use_query;
use leptoskit::query::use_query_client;
use leptoskit::query::use_query_with;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::call;
use leptoskit::rpc::client::query_scope;
use verily_shared::Timestamp;

use crate::availability;
use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::RewardEscrowStage as Stage;
use crate::model::RewardEscrowView;
use crate::ops::ConfirmRewardClose;
use crate::ops::ConfirmRewardFunding;
use crate::ops::GetAction;
use crate::ops::GetDraft;
use crate::ops::GetRewardEscrow;
use crate::ops::ListMyActions;
use crate::state::remember;
use crate::state::row_options;
use crate::theme;
use crate::theme::Role;
use crate::wallet;
use crate::wallet::EscrowStep;
use crate::wallet::LinkFault;
use crate::wallet::StepFault;

/// The wait between two reads of the chain, and how many reads a step gets.
/// Together they outlast the 90 seconds or so in which a sent transaction can
/// usually still land, and the half minute it can take to become final. That is
/// an estimate: the real limit is a block height, and a slow network takes
/// longer to reach it.
const PAUSE: Duration = Duration::from_secs(3);
const READS: usize = 45;

type EscrowScope = QueryScope<Args<GetRewardEscrow>, RewardEscrowView, FnError>;

/// The server, the wallet and the clock. Tests answer in their place.
trait Outside: Clone + Send + Sync + 'static {
	/// Whether Verily can open a wallet on this platform.
	fn has_wallet(&self) -> bool;
	fn escrow(&self) -> EscrowScope;
	async fn confirm_close(&self, action_id: &str) -> Result<(), FnError>;
	/// Asks the server to look at the draft's funding again. Once an escrow that
	/// didn't match is gone, that gives the draft back.
	async fn confirm_funding(&self, action_id: &str) -> Result<(), FnError>;
	/// `Ok` when the wallet sent the step, or may have.
	async fn sign(
		&self,
		step: EscrowStep,
		action_id: &str,
		funded_by: &str,
	) -> Result<(), StepFault>;
	/// Waits [`PAUSE`], or is false when this host can't.
	async fn pause(&self) -> bool;
}

#[derive(Clone, Copy)]
struct Live;

impl Outside for Live {
	fn has_wallet(&self) -> bool {
		wallet::mobile_link_supported()
	}

	fn escrow(&self) -> EscrowScope {
		// Every failure has a button to ask again.
		query_scope::<GetRewardEscrow>().with_retry(false)
	}

	async fn confirm_close(&self, action_id: &str) -> Result<(), FnError> {
		call(ConfirmRewardClose {
			action_id: action_id.to_owned(),
		})
		.await
		.map(drop)
	}

	async fn confirm_funding(&self, action_id: &str) -> Result<(), FnError> {
		call(ConfirmRewardFunding {
			action_id: action_id.to_owned(),
			funding_signature: String::new(),
		})
		.await
		.map(drop)
	}

	async fn sign(
		&self,
		step: EscrowStep,
		action_id: &str,
		funded_by: &str,
	) -> Result<(), StepFault> {
		wallet::sign_escrow_step(step, action_id, funded_by).await
	}

	async fn pause(&self) -> bool {
		try_sleep(PAUSE).await.is_ok()
	}
}

/// What one read of the chain says about a step that was sent, or may have been.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
	Done,
	NotYet,
	/// The read failed, so it says nothing.
	Unread,
}

/// Reads until the chain shows a step, for as long as it usually can arrive.
///
/// Only [`Seen::NotYet`] offers another signature. If the first step lands
/// after all, the second changes nothing: the program never moves an end later,
/// and there is no escrow left to close.
async fn watch(read: impl AsyncFn() -> Seen, pause: impl AsyncFn() -> bool) -> Seen {
	let mut seen = Seen::Unread;
	for _ in 0..READS {
		seen = read().await;
		if seen == Seen::Done {
			break;
		}
		if !pause().await {
			return Seen::Unread;
		}
	}
	seen
}

/// Where the current step is. The server's stage says everything else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Progress {
	#[default]
	Idle,
	/// The wallet has it.
	Signing,
	/// It was sent, or may have been, and the chain is being read.
	Checking(EscrowStep),
	/// The chain couldn't be read, so all that's safe is to read it again.
	Unsettled(EscrowStep),
}

/// Which escrow a page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
	/// The one that funds the reward, on the action's page.
	Reward,
	/// One that can't, on the draft that waits until the money is out of it.
	Mismatch,
}

/// Takes a step and follows it. It outlives the screen: leaving the page
/// neither stops a check nor brings back a button.
#[derive(Clone)]
struct Steps<O> {
	outside: O,
	shown: Shown,
	action_id: String,
	client: QueryClient,
	l10n: L10n,
	progress: RwSignal<Progress>,
	/// Why the last step stopped, in words.
	notice: RwSignal<Option<String>>,
	card: CardState,
}

impl<O: Outside> Steps<O> {
	/// Asks the wallet for `step`.
	fn take(&self, step: EscrowStep, funded_by: &str) {
		// A second tap can arrive before the next frame hides the button.
		if self.progress.get_untracked() != Progress::Idle {
			return;
		}
		self.notice.set(None);
		self.card.forget();
		self.progress.set(Progress::Signing);
		let steps = self.clone();
		let funded_by = funded_by.to_owned();
		Executor::spawn_local(async move {
			// By now the escrow may match, or be gone. This only saves opening the
			// wallet for nothing: it can still change until the server is asked.
			if steps.shown == Shown::Mismatch {
				match steps.view().await {
					Ok(view) if view.mismatch.is_some() => {}
					Ok(_) => return steps.leave(step).await,
					Err(_) => {
						let why = steps.l10n.escrow_unavailable().to_owned();
						return steps.stop(Progress::Idle, Some(why));
					}
				}
			}
			let signed = steps.outside.sign(step, &steps.action_id, &funded_by).await;
			let fault = match signed {
				Ok(()) => return steps.settle(step).await,
				// It has already happened, so it only needs reading. On a draft,
				// something else can have happened too.
				Err(StepFault::Refused(error))
					if matches!(
						error.message(),
						"poolEnded" | "escrowClosed" | "poolNotFunded"
					) =>
				{
					return match steps.shown {
						Shown::Reward => steps.settle(step).await,
						Shown::Mismatch => steps.leave(step).await,
					};
				}
				Err(fault) => fault,
			};
			// Asking to end a reward ends it, even if the wallet then says no. And
			// the escrow of a draft can match since.
			let view = steps.view().await;
			if steps.shown == Shown::Mismatch && view.is_ok_and(|view| view.mismatch.is_none()) {
				return steps.leave(step).await;
			}
			steps.stop(
				Progress::Idle,
				Some(fault_words(&fault, &funded_by, &steps.l10n)),
			);
		});
	}

	/// Reads the chain again for `step`, without a signature.
	fn check(&self, step: EscrowStep) {
		if matches!(
			self.progress.get_untracked(),
			Progress::Signing | Progress::Checking(_)
		) {
			return;
		}
		self.progress.set(Progress::Checking(step));
		let steps = self.clone();
		Executor::spawn_local(async move { steps.settle(step).await });
	}

	/// Reads what became of a draft's escrow that isn't what the card showed.
	/// Nothing was signed for it.
	async fn leave(&self, step: EscrowStep) {
		self.card.stop();
		self.settle(step).await;
	}

	async fn settle(&self, step: EscrowStep) {
		let _ = self.progress.try_set(Progress::Checking(step));
		let seen = watch(
			async || self.read(step).await,
			// The signal goes when the person signs out.
			async || self.outside.pause().await && self.progress.try_get_untracked().is_some(),
		)
		.await;
		match seen {
			Seen::Done => self.stop(Progress::Idle, None),
			Seen::NotYet => {
				self.stop(Progress::Idle, Some(self.l10n.escrow_missed().to_owned()));
			}
			Seen::Unread => self.stop(Progress::Unsettled(step), None),
		}
	}

	async fn read(&self, step: EscrowStep) -> Seen {
		let Ok(view) = self.view().await else {
			return Seen::Unread;
		};
		match view.stage {
			// The escrow that didn't match is gone, or matches after all. The
			// server decides which when it looks at the draft's funding again.
			Stage::NotFunded if self.shown == Shown::Mismatch => {
				match self.outside.confirm_funding(&self.action_id).await {
					Ok(()) => Seen::Done,
					Err(_) => Seen::Unread,
				}
			}
			// It funds the reward by now, so there is no step to wait for.
			_ if self.shown == Shown::Mismatch && view.mismatch.is_none() => Seen::Done,
			Stage::Closed => Seen::Done,
			// The server saves the close only when it is asked to. If its
			// answer gets lost, the next read shows whether it did.
			Stage::ClosedOnChain => {
				if self.outside.confirm_close(&self.action_id).await.is_err() {
					return Seen::Unread;
				}
				let _ = self.view().await;
				Seen::Done
			}
			Stage::Ended | Stage::Returnable if step != EscrowStep::TakeBack => Seen::Done,
			_ => Seen::NotYet,
		}
	}

	/// Asks the server where the reward stands now, past the cache.
	async fn view(&self) -> Result<RewardEscrowView, FnError> {
		let scope = self.outside.escrow();
		let key = Args::new(GetRewardEscrow {
			action_id: self.action_id.clone(),
		});
		drop(self.client.invalidate_query(&scope, &key));
		self.client.fetch_query(&scope, key).await
	}

	fn stop(&self, progress: Progress, notice: Option<String>) {
		let action_id = &self.action_id;
		drop(self.client.invalidate_query(
			&query_scope::<GetAction>(),
			&Args::new(GetAction {
				action_id: action_id.clone(),
			}),
		));
		drop(self.client.invalidate_query(
			&query_scope::<GetDraft>(),
			&Args::new(GetDraft {
				action_id: action_id.clone(),
			}),
		));
		drop(
			self.client
				.invalidate_scope(&query_scope::<ListMyActions>()),
		);
		let _ = self.notice.try_set(notice);
		let _ = self.progress.try_set(progress);
	}
}

/// Why a step stopped before anything was sent, and what to do about it.
fn fault_words(fault: &StepFault, funded_by: &str, l10n: &L10n) -> String {
	match fault {
		StepFault::Unsent(LinkFault::WrongAccount) => {
			return l10n.escrow_other_wallet(&short(funded_by));
		}
		StepFault::Unsent(LinkFault::Unavailable) => l10n.me_wallet_failure_unavailable(),
		StepFault::Unsent(LinkFault::Cancelled) => l10n.funding_wallet_cancelled(),
		StepFault::Unsent(LinkFault::TimedOut) => l10n.funding_wallet_timed_out(),
		StepFault::Unsent(LinkFault::Invalid) => l10n.funding_wallet_invalid(),
		StepFault::Unsent(LinkFault::Unsupported | LinkFault::Failed) => {
			l10n.funding_wallet_failed()
		}
		StepFault::Refused(error) => match error.message() {
			"escrowStillOpen" => l10n.escrow_too_early(),
			"escrowMismatch" => l10n.escrow_mismatch(),
			"rewardsUnavailable" => l10n.escrow_unavailable(),
			_ => l10n.error_generic(),
		},
	}
	.to_owned()
}

/// Enough of an address to tell one's own wallets apart.
fn short(address: &str) -> String {
	match (address.get(..4), address.len().checked_sub(4)) {
		(Some(head), Some(tail)) if tail > 4 => {
			format!("{head}…{}", address.get(tail..).unwrap_or_default())
		}
		_ => address.to_owned(),
	}
}

/// What the card keeps while its page is open: whether it's asking, and where
/// focus goes when the control that had it leaves.
///
/// Make it in the page itself, not in a `For` or `Show`. Browsers build those
/// after the page, and forget what only they remembered.
#[derive(Clone, Copy)]
pub(crate) struct CardState {
	asking: RwSignal<bool>,
	followed: RwSignal<bool>,
	stopped: RwSignal<bool>,
	status: FocusRequest,
	question: FocusRequest,
	end: FocusRequest,
}

impl CardState {
	pub(crate) fn new(action_id: &str) -> Self {
		Self {
			asking: remember_keyed(action_id, || false),
			followed: remember_keyed(action_id, || false),
			stopped: remember_keyed(action_id, || false),
			status: FocusRequest::new(),
			question: FocusRequest::new(),
			end: FocusRequest::new(),
		}
	}

	/// Moves focus from the button of a step to what becomes of that step.
	fn follow(self) {
		self.followed.set(true);
		self.status.request();
	}

	/// Whether focus went to the card's status, so that it has to go somewhere
	/// else when the card leaves.
	pub(crate) fn was_followed(self) -> bool {
		self.followed.get_untracked()
	}

	/// Whether the last step on a draft's escrow stopped before anyone signed,
	/// because that escrow wasn't what the card showed any more. The draft says
	/// so when the card has left.
	pub(crate) fn was_stopped(self) -> bool {
		self.stopped.get()
	}

	pub(crate) fn stop(self) {
		// The page can be gone by now.
		let _ = self.stopped.try_set(true);
	}

	/// Drops [`Self::was_stopped`], because the draft moves on.
	pub(crate) fn forget(self) {
		self.stopped.set(false);
	}
}

/// The creator's reward, or nothing when this action has none in escrow.
/// Only for the creator: the server tells nobody else.
///
/// `expected` is whether the page already knows of a reward, so that it can
/// say that it's still being read.
pub(crate) fn card(
	state: CardState,
	action_id: &str,
	expected: bool,
	seed: i64,
) -> Option<Element> {
	show(Live, Shown::Reward, state, action_id, expected, seed)
}

/// The same card for a draft whose wallet opened an escrow that can't fund it:
/// what's in there, and the steps that give it back. Nothing for any other.
pub(crate) fn mismatch_card(state: CardState, action_id: &str, seed: i64) -> Option<Element> {
	show(Live, Shown::Mismatch, state, action_id, true, seed)
}

fn show<O: Outside>(
	outside: O,
	shown: Shown,
	state: CardState,
	action_id: &str,
	expected: bool,
	seed: i64,
) -> Option<Element> {
	let l10n = use_l10n();
	let steps = Steps {
		outside,
		shown,
		action_id: action_id.to_owned(),
		client: use_query_client(),
		l10n,
		progress: remember(&format!("escrow.{action_id}.progress"), Progress::default),
		notice: remember(&format!("escrow.{action_id}.notice"), || None),
		card: state,
	};
	let id = steps.action_id.clone();
	let escrow = use_query(steps.outside.escrow(), move || {
		Args::new(GetRewardEscrow {
			action_id: id.clone(),
		})
	});
	// A failed read must not hide a step that is still being followed.
	let following = steps.progress.get() != Progress::Idle;
	let belongs = |view: &RewardEscrowView| match shown {
		Shown::Reward => view.stage != Stage::NotFunded && view.mismatch.is_none(),
		Shown::Mismatch => view.mismatch.is_some() || following,
	};
	let view = match escrow.result() {
		Some(Ok(view)) if !belongs(&view) => return None,
		Some(Ok(view)) => Some(view),
		None | Some(Err(_)) if following => None,
		None => {
			return expected.then(|| {
				chrome::Card(
					seed,
					Fragment::new().with(chrome::Loading(l10n.escrow_loading())),
				)
			});
		}
		Some(Err(_)) => {
			return Some(chrome::Failed(
				l10n.escrow_load_failed(),
				l10n.dialog_retry(),
				move || {
					escrow.refetch();
				},
			));
		}
	};
	// The money is back, and only this record of it is missing. That needs no
	// wallet and nobody's decision.
	if view
		.as_ref()
		.is_some_and(|view| view.stage == Stage::ClosedOnChain)
		&& steps.progress.get_untracked() == Progress::Idle
	{
		steps.check(EscrowStep::TakeBack);
	}
	let lines = match steps.progress.get() {
		Progress::Signing => vec![l10n.me_wallet_linking().to_owned()],
		Progress::Checking(_) => vec![l10n.escrow_checking().to_owned()],
		Progress::Unsettled(_) => vec![l10n.escrow_unsettled().to_owned()],
		Progress::Idle => {
			let changed = || l10n.escrow_changed().to_owned();
			let notice = steps
				.notice
				.get()
				.or_else(|| state.was_stopped().then(changed));
			let stands = view
				.as_ref()
				.map(|view| stands(view, notice.is_some(), availability::now(), &l10n));
			notice
				.into_iter()
				.chain(stands.into_iter().flatten())
				.collect()
		}
	};
	let amounts = view.as_ref().and_then(|view| amounts(view, &l10n));
	let controls = controls(&steps, view, seed);
	let content = Fragment::new()
		.with(chrome::Title(match shown {
			Shown::Reward => l10n.escrow_title(),
			Shown::Mismatch => l10n.escrow_mismatch_title(),
		}))
		.with(
			View()
				.test_id("escrow-status")
				.role(AriaRole::Status)
				.focus_on(state.status)
				.class("gap-1")
				.children(lines.into_iter().map(chrome::Body)),
		)
		.with(amounts)
		.with(controls);
	let sheet = match shown {
		Shown::Reward => chrome::RoleCard(Role::Reward, seed, content).class("max-sm:p-3"),
		// The draft's own reward card is around it, and has the same colour.
		Shown::Mismatch => View().class(theme::STACK).children(content),
	};
	Some(sheet.test_id("escrow"))
}

/// Where the reward stands, in whole sentences.
fn stands(view: &RewardEscrowView, stopped: bool, now: Timestamp, l10n: &L10n) -> Vec<String> {
	let from = view
		.returnable_from_unix
		.and_then(|from| Timestamp::from_timestamp(from, 0))
		.map(|from| availability::date(from, now, l10n));
	if view.mismatch.is_some() {
		let line = match (view.stage, from) {
			(Stage::Running, Some(from)) => l10n.escrow_mismatch_running(&from),
			(Stage::Ended, Some(from)) => l10n.escrow_mismatch_ended(&from),
			(Stage::Returnable, _) if view.in_escrow.atoms > 0 => {
				l10n.escrow_mismatch_returnable().to_owned()
			}
			(Stage::Returnable, _) => l10n.escrow_mismatch_empty().to_owned(),
			_ => return Vec::new(),
		};
		return vec![line];
	}
	let take_back_from = from.as_deref().map(|from| l10n.escrow_take_back_from(from));
	let mut lines = Vec::new();
	match view.stage {
		Stage::NotFunded => {}
		Stage::Running => {
			lines.push(l10n.escrow_running().to_owned());
			lines.extend(take_back_from);
		}
		Stage::EndUnsigned => {
			lines.push(l10n.escrow_end_unsigned().to_owned());
			lines.extend(from.map(|from| l10n.escrow_end_unsigned_from(&from)));
			// A step that just stopped was not approved a moment ago.
			lines.extend((!stopped).then(|| l10n.escrow_end_unsigned_wait().to_owned()));
		}
		Stage::Ended => {
			lines.push(l10n.hub_reward_ended().to_owned());
			if let Some(from) = take_back_from {
				lines.extend([from, l10n.escrow_paid_until().to_owned()]);
			}
		}
		Stage::Returnable if view.in_escrow.atoms > 0 => {
			lines.push(l10n.escrow_returnable(&view.returning.label));
		}
		Stage::Returnable => lines.push(l10n.escrow_nothing_left().to_owned()),
		Stage::ClosedOnChain => lines.push(l10n.escrow_checking().to_owned()),
		Stage::Closed => lines.push(l10n.hub_reward_closed().to_owned()),
	}
	lines
}

/// What the escrow holds while people can still be paid from it, or what is in
/// one that pays nobody.
fn amounts(view: &RewardEscrowView, l10n: &L10n) -> Option<Element> {
	let waiting = matches!(
		view.stage,
		Stage::Running | Stage::EndUnsigned | Stage::Ended
	);
	let lines = match &view.mismatch {
		Some(_) if view.in_escrow.atoms == 0 => Vec::new(),
		Some(mismatch) if mismatch.other_token => {
			vec![l10n.escrow_mismatch_other_token().to_owned()]
		}
		Some(_) => vec![l10n.reward_in_escrow(&view.in_escrow.label)],
		None if waiting => vec![
			l10n.reward_in_escrow(&view.in_escrow.label),
			l10n.escrow_owed(&view.owed.label),
			l10n.escrow_returning(&view.returning.label),
		],
		None => Vec::new(),
	};
	(!lines.is_empty()).then(|| {
		View()
			.test_id("escrow-amounts")
			.role(AriaRole::List)
			.class("gap-1")
			.children(
				lines
					.into_iter()
					.map(|line| View().role(AriaRole::ListItem).child(chrome::Label(line))),
			)
	})
}

/// The one step possible now, or who can take it where no wallet can open.
fn controls<O: Outside>(
	steps: &Steps<O>,
	view: Option<RewardEscrowView>,
	seed: i64,
) -> Option<Element> {
	let l10n = steps.l10n;
	let state = steps.card;
	let button = |label: String, press: Box<dyn Fn() + Send + Sync>| {
		chrome::Quiet::builder()
			.label(label)
			.on_press(press)
			.seed(seed + 1)
			.build()
	};
	match steps.progress.get() {
		Progress::Idle => {}
		Progress::Signing | Progress::Checking(_) => return None,
		Progress::Unsettled(step) => {
			let steps = steps.clone();
			return Some(button(
				l10n.action_app_check_again().to_owned(),
				Box::new(move || {
					state.follow();
					steps.check(step);
				}),
			));
		}
	}
	let view = view?;
	let funded_by = view.creator_wallet?;
	let sign = |step| {
		let steps = steps.clone();
		let funded_by = funded_by.clone();
		Box::new(move || {
			state.follow();
			steps.take(step, &funded_by);
		})
	};
	match view.stage {
		Stage::NotFunded | Stage::ClosedOnChain | Stage::Closed => None,
		_ if !steps.outside.has_wallet() => {
			Some(chrome::Muted(l10n.escrow_needs_wallet(&short(&funded_by))))
		}
		Stage::Ended => None,
		Stage::Running => {
			let drafts = query_scope::<GetDraft>();
			let draft = Args::new(GetDraft {
				action_id: steps.action_id.clone(),
			});
			// The page builds this after itself, so it can't remember the visit.
			// Without the terms, the question names no number of days.
			let options = row_options(&drafts, &draft);
			let terms = use_query_with(drafts, move || draft.clone(), options);
			let (step, early, confirmed) = match view.mismatch {
				Some(_) => (
					EscrowStep::EndMismatched,
					l10n.escrow_mismatch_end(),
					l10n.escrow_mismatch_end_confirm(),
				),
				None => (
					EscrowStep::End,
					l10n.escrow_end_early(),
					l10n.escrow_end_confirm(),
				),
			};
			if !state.asking.get() {
				let open = move || {
					state.asking.set(true);
					state.question.request();
				};
				return Some(button(early.to_owned(), Box::new(open)).focus_on(state.end));
			}
			let question = match view.mismatch {
				Some(mismatch) => mismatch_question(mismatch.refund_delay_days, &l10n),
				None => question(
					terms
						.data()
						.and_then(|draft| draft.schedule)
						.map(|terms| terms.refund_delay_days),
					&l10n,
				),
			};
			let end = sign(step);
			let confirm = move || {
				state.asking.set(false);
				end();
			};
			let keep = move || {
				state.asking.set(false);
				state.end.request();
			};
			Some(
				question.focus_on(state.question).child(
					View()
						.class(theme::ROW)
						.child(button(confirmed.to_owned(), Box::new(confirm)))
						.child(button(l10n.escrow_end_keep().to_owned(), Box::new(keep))),
				),
			)
		}
		Stage::EndUnsigned => Some(button(
			l10n.funding_approve().to_owned(),
			sign(EscrowStep::End),
		)),
		Stage::Returnable => {
			let label = if view.in_escrow.atoms == 0 {
				l10n.escrow_close().to_owned()
			} else if view.mismatch.is_some_and(|mismatch| mismatch.other_token) {
				l10n.escrow_mismatch_take_back().to_owned()
			} else {
				l10n.escrow_take_back(&view.returning.label)
			};
			Some(button(label, sign(EscrowStep::TakeBack)))
		}
	}
}

/// What ending early does, before anyone agrees to it. The date depends on
/// when the reward ends, so here it is a number of days from the terms.
fn question(days: Option<i64>, l10n: &L10n) -> Element {
	let rest = match days {
		Some(days) if days > 0 => l10n.escrow_end_rest(days),
		_ => l10n.escrow_end_rest_later().to_owned(),
	};
	asked(
		l10n.escrow_end_question(),
		vec![
			l10n.escrow_end_new_proof().to_owned(),
			l10n.escrow_end_old_proof().to_owned(),
			rest,
			l10n.escrow_end_final().to_owned(),
		],
	)
}

/// The same for an escrow that never matched. Only its creator has anything in
/// it, and nothing ends unless their wallet says so.
fn mismatch_question(days: i64, l10n: &L10n) -> Element {
	asked(
		l10n.escrow_mismatch_end_question(),
		vec![
			l10n.escrow_mismatch_end_nobody().to_owned(),
			l10n.escrow_mismatch_end_rest(days),
			l10n.escrow_mismatch_end_final().to_owned(),
		],
	)
}

fn asked(question: &'static str, effects: Vec<String>) -> Element {
	View()
		.test_id("escrow-question")
		.role(AriaRole::Group)
		.aria_label(question)
		.class(theme::STACK)
		.child(chrome::Title(question))
		.child(
			View().role(AriaRole::List).class("gap-1").children(
				effects
					.into_iter()
					.map(|effect| View().role(AriaRole::ListItem).child(chrome::Body(effect))),
			),
		)
}

#[cfg(test)]
mod tests {
	use std::collections::VecDeque;
	use std::future::poll_fn;
	use std::sync::Arc;
	use std::sync::Mutex;
	use std::sync::MutexGuard;
	use std::sync::atomic::Ordering;
	use std::task::Poll;
	use std::task::Waker;

	use leptoskit::native::reactive::defer_regions_scope;
	use leptoskit::prelude::For;
	use leptoskit::prelude::Text;
	use leptoskit::reactive::Owner;
	use leptoskit::reactive::RenderEffect;
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::model::DraftInput;
	use crate::model::DraftSchedule;
	use crate::model::RewardAmount;
	use crate::model::RewardEscrowMismatch;
	use crate::partner_test::unreachable;
	use crate::test_runtime;

	const WALLET: &str = "7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU";
	const CHECKING: &str = "Checking whether it went through. This can take a minute or two. You \
	                        don't need to approve anything again.";
	const ENDED: &str = "This reward has ended, so new proof doesn't earn it.";
	const CLOSED: &str =
		"This reward is closed. Anything that was left went back to the wallet that funded it.";
	const TAKE_BACK: &str = "Take back 36 USDC";
	const APPROVE: &str = "Approve in your wallet";
	const END_EARLY: &str = "End this reward early";

	/// A server, a chain and a wallet that behave as the real ones document.
	struct World {
		wallet: bool,
		stage: Stage,
		/// Nothing was left when the reward ended.
		all_paid: bool,
		/// It holds an escrow that doesn't match its draft.
		mismatch: Option<RewardEscrowMismatch>,
		/// What the wallet or the server says to each signature asked for.
		signs: VecDeque<Result<(), StepFault>>,
		/// What happens while the wallet opens, before the server is asked.
		meanwhile: Option<fn(&mut World)>,
		/// The step on its way, and the reads until it is final.
		sent: Option<EscrowStep>,
		lag: usize,
		/// A transaction the network drops.
		dropped: bool,
		/// Failures of the next reads and closes.
		unreadable: usize,
		confirms: VecDeque<Result<(), FnError>>,
		timer: bool,
		/// The clock stands still until [`Fake::release`].
		held: bool,
		waiting: Option<Waker>,
		signed: Vec<(EscrowStep, String)>,
		confirmed: usize,
		/// How often the draft's funding was looked at again.
		released: usize,
		reads: usize,
	}

	impl World {
		fn at(stage: Stage) -> Self {
			Self {
				wallet: true,
				stage,
				all_paid: false,
				mismatch: None,
				signs: VecDeque::new(),
				meanwhile: None,
				sent: None,
				lag: 0,
				dropped: false,
				unreadable: 0,
				confirms: VecDeque::new(),
				timer: true,
				held: false,
				waiting: None,
				signed: Vec::new(),
				confirmed: 0,
				released: 0,
				reads: 0,
			}
		}

		/// A draft whose escrow can't fund it, and pays out 5 days after its end.
		fn mismatched(stage: Stage, other_token: bool) -> Self {
			Self {
				mismatch: Some(RewardEscrowMismatch {
					other_token,
					refund_delay_days: 5,
				}),
				..Self::at(stage)
			}
		}

		/// What another device or the chain did to it since.
		fn gone(&mut self, stage: Stage) {
			self.mismatch = None;
			self.stage = stage;
		}

		/// Why the server gives nothing to sign for `step` on a draft's escrow.
		fn refuses(&self, step: EscrowStep) -> Option<&'static str> {
			match (step, self.stage) {
				(EscrowStep::EndMismatched, Stage::Running) if self.mismatch.is_some() => None,
				(EscrowStep::EndMismatched, _) => Some("poolEnded"),
				(EscrowStep::TakeBack, Stage::NotFunded) => Some("poolNotFunded"),
				(EscrowStep::TakeBack, Stage::Running) => Some("escrowStillOpen"),
				_ => None,
			}
		}

		fn read(&mut self) -> Result<RewardEscrowView, FnError> {
			self.reads += 1;
			if self.unreadable > 0 {
				self.unreadable -= 1;
				return Err(refused("rewardsUnavailable"));
			}
			if let Some(step) = self.sent
				&& !self.dropped
			{
				if self.lag == 0 {
					match step {
						EscrowStep::End | EscrowStep::EndMismatched => self.stage = Stage::Ended,
						EscrowStep::TakeBack if self.mismatch.is_some() => {
							self.gone(Stage::NotFunded);
						}
						EscrowStep::TakeBack => self.stage = Stage::ClosedOnChain,
					}
					self.sent = None;
				} else {
					self.lag -= 1;
				}
			}
			let mut view = view(self.stage, self.all_paid);
			if let Some(mismatch) = &self.mismatch {
				view.returning = view.in_escrow.clone();
				view.owed = amount(0);
				if mismatch.other_token {
					for amount in [&mut view.in_escrow, &mut view.owed, &mut view.returning] {
						amount.label.clear();
					}
				}
			}
			view.mismatch = self.mismatch.clone();
			Ok(view)
		}
	}

	fn amount(atoms: i64) -> RewardAmount {
		RewardAmount {
			atoms: atoms * 1_000_000,
			label: format!("{atoms} USDC"),
		}
	}

	fn refused(code: &str) -> FnError {
		FnError::Invalid(code.into())
	}

	fn view(stage: Stage, all_paid: bool) -> RewardEscrowView {
		let (in_escrow, owed) = match stage {
			Stage::Running | Stage::EndUnsigned | Stage::Ended => (40, 4),
			Stage::Returnable if !all_paid => (36, 0),
			_ => (0, 0),
		};
		RewardEscrowView {
			stage,
			in_escrow: amount(in_escrow),
			owed: amount(owed),
			returning: amount(in_escrow - owed),
			// 3 January 2999, 09:00 UTC.
			returnable_from_unix: (owed > 0).then_some(32_472_349_200),
			creator_wallet: Some(WALLET.into()),
			mismatch: None,
		}
	}

	#[derive(Clone)]
	struct Fake(Arc<Mutex<World>>);

	impl Fake {
		fn world(&self) -> MutexGuard<'_, World> {
			self.0.lock().unwrap()
		}

		fn release(&self) {
			let mut world = self.world();
			world.held = false;
			if let Some(waker) = world.waiting.take() {
				waker.wake();
			}
		}

		fn signatures(&self) -> usize {
			self.world().signed.len()
		}
	}

	impl Outside for Fake {
		fn has_wallet(&self) -> bool {
			self.world().wallet
		}

		fn escrow(&self) -> EscrowScope {
			let fake = self.clone();
			QueryScope::new(move |_| std::future::ready(fake.world().read()))
				.with_name("rpc:get_reward_escrow")
				.with_retry(false)
		}

		async fn confirm_close(&self, _: &str) -> Result<(), FnError> {
			let mut world = self.world();
			world.confirmed += 1;
			let answer = world.confirms.pop_front().unwrap_or(Ok(()));
			if answer.is_ok() {
				world.stage = Stage::Closed;
			}
			answer
		}

		async fn confirm_funding(&self, action_id: &str) -> Result<(), FnError> {
			assert_eq!(action_id, "river");
			let mut world = self.world();
			world.released += 1;
			world.confirms.pop_front().unwrap_or(Ok(()))
		}

		async fn sign(
			&self,
			step: EscrowStep,
			action_id: &str,
			funded_by: &str,
		) -> Result<(), StepFault> {
			assert_eq!(action_id, "river");
			let mut world = self.world();
			if let Some(meanwhile) = world.meanwhile.take() {
				meanwhile(&mut world);
				if let Some(code) = world.refuses(step) {
					return Err(StepFault::Refused(refused(code)));
				}
			}
			world.signed.push((step, funded_by.to_owned()));
			let answer = world.signs.pop_front().unwrap_or(Ok(()));
			// The server ends the reward before the wallet signs anything.
			let reached_server = !matches!(
				answer,
				Err(
					StepFault::Unsent(LinkFault::WrongAccount | LinkFault::Unavailable)
						| StepFault::Refused(_)
				)
			);
			if reached_server && step == EscrowStep::End {
				world.stage = Stage::EndUnsigned;
			}
			if answer.is_ok() {
				world.sent = Some(step);
			}
			answer
		}

		async fn pause(&self) -> bool {
			poll_fn(|context| {
				let mut world = self.world();
				if world.held {
					world.waiting = Some(context.waker().clone());
					Poll::Pending
				} else {
					Poll::Ready(world.timer)
				}
			})
			.await
		}
	}

	/// The card for one session; opening it twice is leaving and coming back.
	struct Session {
		shared: crate::Shared,
		fake: Fake,
		shown: Shown,
	}

	impl Session {
		fn new(world: World) -> Self {
			test_runtime::install();
			let session = Self {
				shared: crate::Shared::new(),
				shown: if world.mismatch.is_some() {
					Shown::Mismatch
				} else {
					Shown::Reward
				},
				fake: Fake(Arc::new(Mutex::new(world))),
			};
			Owner::new().with(|| {
				session.shared.provide();
				use_query_client().set_query_data(
					&query_scope::<GetDraft>(),
					Args::new(GetDraft {
						action_id: "river".into(),
					}),
					DraftInput {
						schedule: Some(DraftSchedule {
							refund_delay_days: 7,
							..DraftSchedule::default()
						}),
						..DraftInput::blank()
					},
				);
			});
			session
		}

		/// The page as a browser shows it. A write redraws it at once, even
		/// halfway through a press, and ends what only that drawing held.
		fn open(&self) -> WidgetTester {
			let owner = Owner::new();
			let shared = self.shared.clone();
			let fake = self.fake.clone();
			let shown = self.shown;
			let state = ScreenState::new();
			let draw = Arc::new(move || {
				owner.cleanup();
				owner.with(|| {
					shared.provide();
					state.provide();
					// The page's build ends before its regions are built.
					let mut page =
						defer_regions_scope(|| state.build(|| page(fake.clone(), shown)));
					page.expand_regions();
					page
				})
			});
			let browser = Owner::new();
			let redraw = draw.clone();
			browser.with(|| RenderEffect::new(move |_| drop(redraw())));
			let mut ui = WidgetTester::new(
				move || {
					// The effect runs for as long as its owner lives.
					let _ = &browser;
					draw()
				},
				390.0,
				1200.0,
			)
			.unwrap();
			turn(&mut ui);
			ui
		}
	}

	/// The card in a region, where the action page has it. A draft says itself
	/// that a step stopped once the card has left.
	fn page(fake: Fake, shown: Shown) -> Element {
		let state = CardState::new("river");
		View()
			.class(theme::COLUMN)
			.child(
				For(
					|| vec!["river"],
					|id| *id,
					move |id| View().children(show(fake.clone(), shown, state, id, true, 7)),
				)
				.class(theme::COLUMN),
			)
			.children(state.was_stopped().then(|| Text("stopped")))
	}

	fn open(world: World) -> (WidgetTester, Fake) {
		let session = Session::new(world);
		(session.open(), session.fake)
	}

	/// Lets answers arrive, and what the next frame starts because of them.
	fn turn(ui: &mut WidgetTester) {
		for _ in 0..2 {
			test_runtime::settle();
			ui.pump();
		}
	}

	fn button(label: &str) -> Finder {
		Finder::aria_role(AriaRole::Button, label)
	}

	fn press(ui: &mut WidgetTester, label: &str) {
		ui.tap(&button(label)).unwrap();
		turn(ui);
	}

	fn buttons(ui: &WidgetTester) -> Vec<String> {
		ui.semantics()
			.lines()
			.filter(|line| line.trim_start().to_lowercase().starts_with("button"))
			.map(ToOwned::to_owned)
			.collect()
	}

	/// The sentences in the live region, top to bottom.
	fn status(ui: &WidgetTester, sentences: &[&str]) {
		let region = ui.find(&Finder::test_id("escrow-status")).unwrap();
		assert_eq!(region.props.aria().role, Some(AriaRole::Status));
		let mut above = region.frame.y;
		for sentence in sentences {
			let frame = ui
				.find(&Finder::text(*sentence))
				.unwrap_or_else(|_| panic!("{sentence:?} is missing from:\n{}", ui.tree()))
				.frame;
			assert!(frame.y >= above - 0.1, "{sentence}");
			above = frame.y + frame.height;
		}
		assert!(above <= region.frame.y + region.frame.height + 0.1);
	}

	const RUNNING: &[&str] = &[
		"This reward is still running.",
		"You can take back what's left from 3 January 2999, 09:00 UTC. It doesn't come back by \
		 itself.",
	];
	const END_UNSIGNED: &[&str] = &[
		"You ended this reward, so new proof doesn't earn it. Your wallet still has to approve \
		 that.",
		"Without that approval, you can take back what's left from 3 January 2999, 09:00 UTC.",
	];
	const RETURNABLE: &str = "This reward is over. 36 USDC is left, and it's yours to take back.";
	const NOTHING_LEFT: &str = "The whole reward has been paid out, so there's nothing to take \
	                            back. Closing the escrow returns the small SOL deposit your \
	                            wallet paid to open it.";

	/// What the card says and offers at one stage.
	struct Case {
		stage: Stage,
		all_paid: bool,
		words: Vec<&'static str>,
		step: Option<&'static str>,
		amounts: bool,
	}

	fn cases() -> Vec<Case> {
		let case = |stage, words: &[&'static str], step| Case {
			stage,
			all_paid: false,
			words: words.to_vec(),
			step,
			amounts: matches!(stage, Stage::Running | Stage::EndUnsigned | Stage::Ended),
		};
		vec![
			case(Stage::Running, RUNNING, Some(END_EARLY)),
			case(
				Stage::EndUnsigned,
				&[
					END_UNSIGNED[0],
					END_UNSIGNED[1],
					"If you've just approved it, give it a minute to show here.",
				],
				Some(APPROVE),
			),
			case(
				Stage::Ended,
				&[
					ENDED,
					RUNNING[1],
					"Until then, people who've already earned it can still be paid.",
				],
				None,
			),
			case(Stage::Returnable, &[RETURNABLE], Some(TAKE_BACK)),
			Case {
				all_paid: true,
				..case(Stage::Returnable, &[NOTHING_LEFT], Some("Close the escrow"))
			},
			case(Stage::Closed, &[CLOSED], None),
		]
	}

	/// A refused pause calls the draft out of date, and then the connection is
	/// gone.
	#[test]
	fn the_question_asks_once_for_terms_that_it_cannot_read() {
		test_runtime::set_clock(1_800_000_000_000);
		let session = Session::new(World::at(Stage::Running));
		let client = Owner::new().with(|| {
			session.shared.provide();
			use_query_client()
		});
		client.clear();
		let (server, asked) = unreachable::<GetDraft>();
		let action_id = "river".into();
		client.set_query_data(&server, GetDraft { action_id }.into(), DraftInput::blank());
		let mut ui = session.open();
		press(&mut ui, END_EARLY);
		drop(client.invalidate_scope(&server));
		for _ in 0..5 {
			test_runtime::advance(Duration::from_secs(5));
			ui.pump();
		}
		assert_eq!(asked.load(Ordering::SeqCst), 4);
	}

	#[test]
	fn every_stage_says_where_the_reward_stands_and_offers_its_one_step() {
		for case in cases() {
			let Case {
				stage,
				all_paid,
				words,
				step,
				amounts,
			} = case;
			let (mut ui, fake) = open(World {
				all_paid,
				..World::at(stage)
			});
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 1400.0).unwrap();
				ui.pump();
				ui.find(&Finder::text("Your reward")).unwrap();
				status(&ui, &words);
				assert_eq!(buttons(&ui).len(), usize::from(step.is_some()), "{stage:?}");
				if let Some(step) = step {
					let frame = ui.find(&button(step)).unwrap().frame;
					assert!(frame.height >= 44.0 && frame.width >= 44.0, "{frame:?}");
					assert!(frame.x >= 16.0 && frame.x + frame.width <= width - 16.0);
				}
			}
			for line in [
				"40 USDC · in escrow",
				"4 USDC · owed to people who earned it",
				"36 USDC · left for you if nobody else earns it",
			] {
				assert_eq!(ui.find(&Finder::text(line)).is_ok(), amounts, "{line}");
			}
			assert!(!ui.tree().contains("Android"), "{stage:?}");
			assert_eq!(fake.signatures(), 0);
		}
	}

	#[test]
	fn without_a_wallet_it_names_the_one_that_can_sign_and_offers_no_step() {
		let needs = "Only the wallet that funded this reward, 7xKX…gAsU, can end it or take money \
		             back. To do that, open this action in Verily on an Android phone with that \
		             wallet.";
		for case in cases() {
			let Case {
				stage,
				all_paid,
				words,
				..
			} = case;
			let (ui, _) = open(World {
				wallet: false,
				all_paid,
				..World::at(stage)
			});
			status(&ui, &words);
			assert!(buttons(&ui).is_empty(), "{stage:?}");
			assert_eq!(
				ui.find(&Finder::text(needs)).is_ok(),
				stage != Stage::Closed,
				"{stage:?}"
			);
			assert!(!ui.tree().contains(WALLET), "the whole address is noise");
		}
	}

	#[test]
	fn an_action_without_an_escrow_shows_nothing() {
		let (ui, _) = open(World::at(Stage::NotFunded));
		assert!(ui.find_all(&Finder::test_id("escrow")).is_empty());
		assert!(!ui.tree().contains("Your reward"));
		assert!(!ui.tree().contains("Try again"));
	}

	#[test]
	fn a_reward_that_cannot_be_read_says_so_and_can_be_read_again() {
		let (mut ui, _) = open(World {
			unreadable: 1,
			..World::at(Stage::Ended)
		});
		ui.find(&Finder::text("We can't read your reward right now."))
			.unwrap();
		assert!(!ui.tree().contains("USDC"));
		press(&mut ui, "Try again");
		status(&ui, &[ENDED]);
	}

	#[test]
	fn ending_early_asks_first_and_says_what_it_does() {
		let (mut ui, fake) = open(World::at(Stage::Running));
		press(&mut ui, END_EARLY);
		assert_eq!(fake.signatures(), 0, "the question ends nothing");
		let mut above = 0.0;
		for line in [
			"End this reward early?",
			"New proof won't earn it.",
			"Proof we've already received can still be paid.",
			"You can take back the rest 7 days after it ends.",
			"You can't undo this, even if you then decline in your wallet.",
		] {
			let frame = ui.find(&Finder::text(line)).unwrap().frame;
			assert!(frame.y >= above, "{line}");
			above = frame.y + frame.height;
		}
		let question = ui.find(&Finder::test_id("escrow-question")).unwrap();
		assert_eq!(question.props.aria().role, Some(AriaRole::Group));
		assert!(question.props.focus_request.is_some());
		for label in ["End the reward", "Keep it running"] {
			let frame = ui.find(&button(label)).unwrap().frame;
			assert!(frame.height >= 44.0 && frame.width >= 44.0, "{frame:?}");
		}

		press(&mut ui, "Keep it running");
		assert_eq!(fake.signatures(), 0);
		assert!(ui.find_all(&Finder::test_id("escrow-question")).is_empty());
		// Focus goes back to the button that asked.
		let end = ui.find(&button(END_EARLY)).unwrap();
		assert!(end.props.focus_request > question.props.focus_request);

		press(&mut ui, END_EARLY);
		press(&mut ui, "End the reward");
		assert_eq!(
			fake.world().signed,
			[(EscrowStep::End, WALLET.to_owned())],
			"one signature, from the wallet that funded it"
		);
		status(&ui, &[ENDED]);
		let region = ui.find(&Finder::test_id("escrow-status")).unwrap();
		assert!(region.props.focus_request > end.props.focus_request);
	}

	#[test]
	fn a_second_tap_before_the_next_frame_does_not_ask_the_wallet_twice() {
		let fake = Session::new(World::at(Stage::Returnable)).fake;
		let owner = Owner::new();
		owner.with(|| {
			// The handler of a button the first tap has already used.
			let steps = Steps {
				outside: fake.clone(),
				shown: Shown::Reward,
				action_id: "river".into(),
				client: QueryClient::new(),
				l10n: L10n::new(&[]),
				progress: RwSignal::new(Progress::Idle),
				notice: RwSignal::new(None),
				card: ScreenState::new().build(|| CardState::new("river")),
			};
			steps.take(EscrowStep::TakeBack, WALLET);
			steps.take(EscrowStep::TakeBack, WALLET);
			steps.check(EscrowStep::TakeBack);
		});
		test_runtime::settle();
		assert_eq!(fake.signatures(), 1);

		// While the wallet is open the card has no button to tap.
		let (mut ui, fake) = open(World::at(Stage::Returnable));
		ui.tap(&button(TAKE_BACK)).unwrap();
		status(&ui, &["Waiting for your wallet…"]);
		assert!(buttons(&ui).is_empty());
		turn(&mut ui);
		assert_eq!(fake.signatures(), 1);
	}

	#[test]
	fn a_step_the_wallet_never_sent_says_why_and_can_be_tried_again() {
		for (fault, words) in [
			(
				LinkFault::Cancelled,
				"You declined in your wallet. Nothing was sent.",
			),
			(
				LinkFault::TimedOut,
				"Your wallet didn't answer in time. Try again.",
			),
			(
				LinkFault::WrongAccount,
				"That's a different wallet, so nothing was sent. Choose 7xKX…gAsU, the one that \
				 funded this reward, and try again.",
			),
			(
				LinkFault::Unavailable,
				"No Solana wallet app answered. Install one, then try again.",
			),
			(
				LinkFault::Invalid,
				"Your wallet sent back something we couldn't use. Try again.",
			),
			(
				LinkFault::Failed,
				"The wallet request didn't finish. Try again.",
			),
		] {
			// Ending has happened on the server unless the wallet never got that far.
			let mut world = World::at(Stage::Running);
			world.signs.push_back(Err(StepFault::Unsent(fault)));
			let (mut ui, fake) = open(world);
			press(&mut ui, END_EARLY);
			press(&mut ui, "End the reward");
			let untouched = matches!(fault, LinkFault::WrongAccount | LinkFault::Unavailable);
			if untouched {
				status(&ui, &[&[words], RUNNING].concat());
				ui.find(&button(END_EARLY)).unwrap();
			} else {
				status(&ui, &[&[words], END_UNSIGNED].concat());
				assert!(!ui.tree().contains("If you've just approved it"));
				press(&mut ui, APPROVE);
				status(&ui, &[ENDED]);
				assert_eq!(fake.signatures(), 2);
			}
			assert!(!ui.tree().contains(CHECKING));

			let mut world = World::at(Stage::Returnable);
			world.signs.push_back(Err(StepFault::Unsent(fault)));
			let (mut ui, fake) = open(world);
			press(&mut ui, TAKE_BACK);
			status(&ui, &[words, RETURNABLE]);
			press(&mut ui, TAKE_BACK);
			status(&ui, &[CLOSED]);
			assert_eq!((fake.signatures(), fake.world().confirmed), (2, 1));
			assert!(!ui.tree().contains(words));
		}
	}

	#[test]
	fn a_step_the_server_refuses_says_why() {
		for (code, words) in [
			(
				"escrowStillOpen",
				"It's too early to take this back. Nothing was sent.",
			),
			(
				"escrowMismatch",
				"This escrow doesn't match what we have on record, so we stopped. Nothing was \
				 sent.",
			),
			(
				"rewardsUnavailable",
				"We can't reach the escrow right now. Nothing was sent. Try again in a moment.",
			),
			(
				"the server was too busy to finish this; try again",
				"Something went wrong. Try again in a moment.",
			),
			(
				"connection reset by peer",
				"Something went wrong. Try again in a moment.",
			),
		] {
			let mut world = World::at(Stage::Returnable);
			world
				.signs
				.push_back(Err(StepFault::Refused(refused(code))));
			let (mut ui, fake) = open(world);
			press(&mut ui, TAKE_BACK);
			status(&ui, &[words, RETURNABLE]);
			assert!(!ui.tree().contains(code));
			ui.find(&button(TAKE_BACK)).unwrap();
			assert_eq!(fake.world().confirmed, 0);
		}
	}

	#[test]
	fn a_step_that_already_happened_is_read_and_not_reported_as_a_failure() {
		// Another phone ended it, or took the money back, since this was read.
		let (mut ui, fake) = open(World::at(Stage::Running));
		press(&mut ui, END_EARLY);
		{
			let mut world = fake.world();
			world.stage = Stage::Ended;
			world
				.signs
				.push_back(Err(StepFault::Refused(refused("poolEnded"))));
		}
		press(&mut ui, "End the reward");
		status(&ui, &[ENDED]);

		for stage in [Stage::ClosedOnChain, Stage::Closed] {
			let (mut ui, fake) = open(World::at(Stage::Returnable));
			{
				let mut world = fake.world();
				world.stage = stage;
				world
					.signs
					.push_back(Err(StepFault::Refused(refused("escrowClosed"))));
			}
			press(&mut ui, TAKE_BACK);
			status(&ui, &[CLOSED]);
			assert_eq!(fake.signatures(), 1);
			assert_eq!(
				fake.world().confirmed,
				usize::from(stage == Stage::ClosedOnChain)
			);
		}
	}

	#[test]
	fn a_sent_step_is_followed_until_the_server_confirms_it_with_one_tap() {
		let mut world = World::at(Stage::Returnable);
		world.lag = 5;
		world.held = true;
		// The answer to the first close gets lost, and the second is too early.
		world
			.confirms
			.extend([Err(refused("network")), Err(refused("escrowNotClosed"))]);
		let (mut ui, fake) = open(world);
		press(&mut ui, TAKE_BACK);
		status(&ui, &[CHECKING]);
		assert!(buttons(&ui).is_empty(), "never a second signature");
		assert!(!ui.tree().contains(CLOSED));
		assert_eq!(fake.world().confirmed, 0);

		fake.release();
		turn(&mut ui);
		status(&ui, &[CLOSED]);
		assert!(buttons(&ui).is_empty());
		assert_eq!((fake.signatures(), fake.world().confirmed), (1, 3));
		// The server sends no amount for a closed escrow, so none is shown.
		assert!(!ui.tree().contains("USDC"));
	}

	#[test]
	fn a_lost_answer_to_a_close_that_was_saved_does_not_close_twice() {
		let (mut ui, fake) = open(World {
			held: true,
			..World::at(Stage::ClosedOnChain)
		});
		// Nothing to press: the money is back, so the card saves that itself.
		assert_eq!((fake.signatures(), fake.world().confirmed), (0, 1));
		status(&ui, &[CLOSED]);
		turn(&mut ui);
		assert_eq!(fake.world().confirmed, 1);

		let mut world = World::at(Stage::ClosedOnChain);
		world.confirms.push_back(Err(refused("network")));
		world.held = true;
		world.wallet = false;
		let (mut ui, fake) = open(world);
		status(&ui, &[CHECKING]);
		fake.world().stage = Stage::Closed;
		fake.release();
		turn(&mut ui);
		status(&ui, &[CLOSED]);
		assert_eq!(fake.world().confirmed, 1);
	}

	#[test]
	fn a_step_the_network_dropped_is_offered_again_only_after_reading_for_long_enough() {
		assert!(PAUSE * u32::try_from(READS).unwrap() >= Duration::from_secs(120));
		let (mut ui, fake) = open(World {
			dropped: true,
			..World::at(Stage::Returnable)
		});
		let before = fake.world().reads;
		press(&mut ui, TAKE_BACK);
		assert!(fake.world().reads - before >= READS);
		status(
			&ui,
			&[
				"We can't see it on the network yet. You can try again.",
				RETURNABLE,
			],
		);
		fake.world().dropped = false;
		press(&mut ui, TAKE_BACK);
		status(&ui, &[CLOSED]);
		assert_eq!(fake.signatures(), 2);

		// An end moves no money, so the words mention none.
		let (mut ui, fake) = open(World {
			dropped: true,
			..World::at(Stage::EndUnsigned)
		});
		press(&mut ui, APPROVE);
		status(
			&ui,
			&[
				"We can't see it on the network yet. You can try again.",
				END_UNSIGNED[0],
				END_UNSIGNED[1],
			],
		);
		fake.world().dropped = false;
		press(&mut ui, APPROVE);
		status(&ui, &[ENDED]);
		assert_eq!(fake.signatures(), 2);
	}

	#[test]
	fn a_step_nobody_could_read_back_can_only_be_checked_again() {
		let unsettled = "We can't tell yet whether it went through. Check again before you approve anything \
			 else.";
		for (unreadable, timer) in [(READS * 3, true), (0, false)] {
			let (mut ui, fake) = open(World::at(Stage::Returnable));
			{
				let mut world = fake.world();
				(world.unreadable, world.timer) = (unreadable, timer);
				world.lag = 2;
			}
			press(&mut ui, TAKE_BACK);
			status(&ui, &[unsettled]);
			assert_eq!(buttons(&ui).len(), 1);
			assert!(ui.find(&button(TAKE_BACK)).is_err());
			{
				let mut world = fake.world();
				(world.unreadable, world.timer) = (0, true);
			}
			press(&mut ui, "Check again");
			status(&ui, &[CLOSED]);
			assert_eq!(fake.signatures(), 1);
		}
	}

	#[test]
	fn leaving_the_page_keeps_following_and_coming_back_offers_no_signature() {
		let mut world = World::at(Stage::Returnable);
		world.held = true;
		world.lag = 1;
		let session = Session::new(world);
		let mut ui = session.open();
		press(&mut ui, TAKE_BACK);
		status(&ui, &[CHECKING]);
		drop(ui);

		let ui = session.open();
		status(&ui, &[CHECKING]);
		assert!(buttons(&ui).is_empty());
		drop(ui);

		// It finishes while nobody is looking.
		session.fake.release();
		test_runtime::settle();
		assert_eq!(session.fake.world().confirmed, 1);
		let ui = session.open();
		status(&ui, &[CLOSED]);
		assert_eq!(session.fake.signatures(), 1);
	}

	#[test]
	fn an_app_that_was_closed_halfway_goes_by_what_the_server_reads() {
		// A new session knows nothing about the tap before it.
		for (stage, words) in [
			(Stage::EndUnsigned, END_UNSIGNED),
			(Stage::Returnable, &[RETURNABLE][..]),
			(Stage::ClosedOnChain, &[CLOSED][..]),
		] {
			let (ui, fake) = open(World::at(stage));
			status(&ui, words);
			assert_eq!(fake.signatures(), 0);
		}
	}

	const MISMATCH: &str = "Get your money back";
	const MISMATCH_RUNNING: &str = "Nobody can earn what's in this escrow. You can take the \
	                                money back from 3 January 2999, 09:00 UTC, or sooner if you \
	                                end the escrow early. It doesn't come back by itself.";
	const MISMATCH_ENDED: &str = "This escrow has ended. You can take the money back from 3 \
	                              January 2999, 09:00 UTC. It doesn't come back by itself.";
	const MISMATCH_RETURNABLE: &str =
		"You can take the money back now. It doesn't come back by itself.";
	const MISMATCH_EMPTY: &str = "This escrow is empty. Closing it returns the small SOL deposit \
	                              your wallet paid to open it.";
	const OTHER_TOKEN: &str = "There's money in this escrow, in another token than this reward \
	                           pays, so we can't show how much.";
	const END_ESCROW: &str = "End this escrow early";
	const TAKE_BACK_ALL: &str = "Take back the money";

	/// Nobody earned anything from it, whatever its stage.
	fn assert_only_the_creators(ui: &WidgetTester) {
		let tree = ui.tree().to_lowercase();
		for wrong in [
			"proof",
			"owed",
			"paid out",
			"earned",
			"this reward is",
			"usdc · left",
		] {
			assert!(!tree.contains(wrong), "{wrong:?} in:\n{tree}");
		}
	}

	#[test]
	fn an_escrow_that_does_not_match_says_what_is_in_it_and_offers_its_one_step() {
		for other_token in [false, true] {
			let amount = if other_token {
				OTHER_TOKEN
			} else {
				"40 USDC · in escrow"
			};
			let rest = if other_token {
				OTHER_TOKEN
			} else {
				"36 USDC · in escrow"
			};
			let take_back = if other_token {
				TAKE_BACK_ALL
			} else {
				TAKE_BACK
			};
			for (stage, all_paid, words, amount, step) in [
				(
					Stage::Running,
					false,
					MISMATCH_RUNNING,
					Some(amount),
					Some(END_ESCROW),
				),
				(Stage::Ended, false, MISMATCH_ENDED, Some(amount), None),
				(
					Stage::Returnable,
					false,
					MISMATCH_RETURNABLE,
					Some(rest),
					Some(take_back),
				),
				(
					Stage::Returnable,
					true,
					MISMATCH_EMPTY,
					None,
					Some("Close the escrow"),
				),
			] {
				for wallet in [true, false] {
					let (mut ui, fake) = open(World {
						all_paid,
						wallet,
						..World::mismatched(stage, other_token)
					});
					for width in [320.0, 390.0, 1200.0] {
						ui.resize(width, 1400.0).unwrap();
						ui.pump();
						ui.find(&Finder::text(MISMATCH)).unwrap();
						status(&ui, &[words]);
						let shown = step.filter(|_| wallet);
						assert_eq!(
							buttons(&ui).len(),
							usize::from(shown.is_some()),
							"{stage:?}"
						);
						if let Some(step) = shown {
							let frame = ui.find(&button(step)).unwrap().frame;
							assert!(frame.height >= 44.0 && frame.x >= 16.0, "{frame:?}");
							assert!(frame.x + frame.width <= width - 16.0, "{frame:?}");
						}
					}
					let amounts = ui.find_all(&Finder::test_id("escrow-amounts"));
					assert_eq!(amounts.len(), usize::from(amount.is_some()), "{stage:?}");
					if let Some(amount) = amount {
						ui.find(&Finder::text(amount)).unwrap();
					}
					assert_eq!(ui.tree().contains("7xKX…gAsU"), !wallet);
					assert!(!other_token || !ui.tree().contains("USDC"), "{}", ui.tree());
					assert_only_the_creators(&ui);
					assert_eq!(fake.signatures(), 0);
				}
			}
		}
	}

	#[test]
	fn the_question_before_ending_it_says_only_what_is_true_of_it() {
		let (mut ui, fake) = open(World::mismatched(Stage::Running, false));
		press(&mut ui, END_ESCROW);
		let mut above = 0.0;
		for line in [
			"End this escrow early?",
			"Nobody can earn from it, so nobody loses anything.",
			// The escrow's own days. The draft here says 7.
			"You can take the money back 5 days after it ends.",
			"You can't undo this once you've approved it in your wallet.",
		] {
			let frame = ui.find(&Finder::text(line)).unwrap().frame;
			assert!(frame.y >= above, "{line}");
			above = frame.y + frame.height;
		}
		assert_only_the_creators(&ui);
		let question = ui.find(&Finder::test_id("escrow-question")).unwrap();
		assert!(question.props.focus_request.is_some());
		assert_eq!(fake.signatures(), 0, "the question ends nothing");
		press(&mut ui, "Keep it running");
		assert_eq!(fake.signatures(), 0);
		let end = ui.find(&button(END_ESCROW)).unwrap();
		assert!(end.props.focus_request > question.props.focus_request);

		press(&mut ui, END_ESCROW);
		press(&mut ui, "End the escrow");
		assert_eq!(
			fake.world().signed,
			[(EscrowStep::EndMismatched, WALLET.to_owned())]
		);
		status(&ui, &[MISMATCH_ENDED]);
		let region = ui.find(&Finder::test_id("escrow-status")).unwrap();
		assert!(region.props.focus_request > end.props.focus_request);
		assert_eq!(fake.world().released, 0, "the money is still in it");
	}

	#[test]
	fn declining_leaves_an_escrow_that_does_not_match_as_it_was() {
		let declined = "You declined in your wallet. Nothing was sent.";
		for (stage, words) in [
			(Stage::Running, MISMATCH_RUNNING),
			(Stage::Returnable, MISMATCH_RETURNABLE),
		] {
			let mut world = World::mismatched(stage, false);
			world
				.signs
				.push_back(Err(StepFault::Unsent(LinkFault::Cancelled)));
			let (mut ui, fake) = open(world);
			let take = |ui: &mut WidgetTester| {
				if stage == Stage::Running {
					press(ui, END_ESCROW);
					press(ui, "End the escrow");
				} else {
					press(ui, TAKE_BACK);
				}
			};
			take(&mut ui);
			status(&ui, &[declined, words]);
			assert_eq!(fake.world().released, 0);
			take(&mut ui);
			assert_eq!(fake.signatures(), 2);
			assert!(!ui.tree().contains(declined));
		}
	}

	#[test]
	fn the_draft_is_given_back_once_the_chain_shows_that_the_money_is_out() {
		let mut world = World::mismatched(Stage::Returnable, false);
		world.lag = 5;
		world.held = true;
		// The first answer gets lost, so the draft is asked about again.
		world.confirms.push_back(Err(refused("network")));
		let (mut ui, fake) = open(world);
		press(&mut ui, TAKE_BACK);
		status(&ui, &[CHECKING]);
		assert!(buttons(&ui).is_empty(), "never a second signature");
		assert_eq!(fake.world().released, 0);

		fake.release();
		turn(&mut ui);
		assert_eq!((fake.signatures(), fake.world().released), (1, 2));
		// The draft says the rest.
		assert!(ui.find_all(&Finder::test_id("escrow")).is_empty());
	}

	const CHANGED: &str = "Something has changed, so we stopped. Nothing was signed this time.";

	/// The card has left, and what is true now is for the draft to say.
	fn assert_left_to_the_draft(ui: &WidgetTester, stopped: bool) {
		assert!(ui.find_all(&Finder::test_id("escrow")).is_empty());
		let said = ui.find_all(&Finder::text("stopped")).len();
		assert_eq!(said, usize::from(stopped), "nothing was signed");
	}

	#[test]
	fn a_page_that_is_out_of_date_never_ends_or_closes_a_good_reward() {
		for (stage, released) in [
			// It matches after all, and somebody has checked since.
			(Stage::Running, 0),
			// Nobody has, or another device took the money back.
			(Stage::NotFunded, 1),
		] {
			for shown in [Stage::Running, Stage::Returnable] {
				let (mut ui, fake) = open(World::mismatched(shown, false));
				if shown == Stage::Running {
					press(&mut ui, END_ESCROW);
				}
				fake.world().gone(stage);
				press(
					&mut ui,
					if shown == Stage::Running {
						"End the escrow"
					} else {
						TAKE_BACK
					},
				);
				assert_eq!(fake.signatures(), 0, "{shown:?} and then {stage:?}");
				assert_eq!(fake.world().released, released);
				assert_left_to_the_draft(&ui, true);
			}
		}

		// If it can't tell, it doesn't ask the wallet either.
		let (mut ui, fake) = open(World::mismatched(Stage::Returnable, false));
		fake.world().unreadable = 1;
		press(&mut ui, TAKE_BACK);
		assert_eq!(fake.signatures(), 0);
		ui.find(&button(TAKE_BACK)).unwrap();
		status(
			&ui,
			&[
				"We can't reach the escrow right now. Nothing was sent. Try again in a moment.",
				MISMATCH_RETURNABLE,
			],
		);
	}

	/// The second look can't know what happens while the wallet opens.
	#[test]
	fn a_reward_that_is_funded_while_the_wallet_opens_is_not_ended() {
		for answer in [Ok(()), Err(StepFault::Unsent(LinkFault::Cancelled))] {
			let mut world = World::mismatched(Stage::Running, false);
			world.meanwhile = Some(|world| world.gone(Stage::Running));
			world.signs.push_back(answer);
			let (mut ui, fake) = open(world);
			press(&mut ui, END_ESCROW);
			press(&mut ui, "End the escrow");
			assert_eq!(fake.world().stage, Stage::Running, "it was a good reward");
			assert_eq!(fake.signatures(), 0);
			assert!(fake.world().reads < 6, "nothing is coming to wait for");
			assert_left_to_the_draft(&ui, true);
			let tree = ui.tree().to_lowercase();
			assert!(!tree.contains("ended"), "{tree}");
		}
	}

	#[test]
	fn a_reward_that_is_funded_while_the_wallet_opens_is_not_closed() {
		for (meanwhile, stage, asked) in [
			// The server refuses until the refund date.
			(
				(|world| world.gone(Stage::Running)) as fn(&mut World),
				Stage::Running,
				0,
			),
			// From then on it's an ordinary close, and the person declines it.
			(|world| world.gone(Stage::Returnable), Stage::Returnable, 1),
		] {
			let mut world = World::mismatched(Stage::Returnable, false);
			world.meanwhile = Some(meanwhile);
			world
				.signs
				.push_back(Err(StepFault::Unsent(LinkFault::Cancelled)));
			let (mut ui, fake) = open(world);
			press(&mut ui, TAKE_BACK);
			assert_eq!((fake.signatures(), fake.world().released), (asked, 0));
			assert_eq!(fake.world().stage, stage);
			assert_left_to_the_draft(&ui, true);
		}
	}

	#[test]
	fn an_escrow_that_goes_away_while_the_wallet_opens_gives_the_draft_back() {
		let mut world = World::mismatched(Stage::Returnable, false);
		world.meanwhile = Some(|world| world.gone(Stage::NotFunded));
		let (mut ui, fake) = open(world);
		press(&mut ui, TAKE_BACK);
		assert_eq!((fake.signatures(), fake.world().released), (0, 1));
		assert_left_to_the_draft(&ui, true);
	}

	#[test]
	fn an_escrow_that_ends_while_the_wallet_opens_says_that_nothing_was_signed() {
		let mut world = World::mismatched(Stage::Running, false);
		world.meanwhile = Some(|world| world.stage = Stage::Ended);
		let session = Session::new(world);
		let (mut ui, fake) = (session.open(), &session.fake);
		press(&mut ui, END_ESCROW);
		press(&mut ui, "End the escrow");
		assert_eq!(fake.signatures(), 0);
		status(&ui, &[CHANGED, MISMATCH_ENDED]);
		assert!(buttons(&ui).is_empty());

		// The next step has its own answer.
		fake.world().stage = Stage::Returnable;
		Owner::new().with(|| {
			session.shared.provide();
			drop(use_query_client().invalidate_scope(&fake.escrow()));
		});
		turn(&mut ui);
		status(&ui, &[CHANGED, MISMATCH_RETURNABLE]);
		fake.world()
			.signs
			.push_back(Err(StepFault::Unsent(LinkFault::Cancelled)));
		press(&mut ui, TAKE_BACK);
		status(
			&ui,
			&[
				"You declined in your wallet. Nothing was sent.",
				MISMATCH_RETURNABLE,
			],
		);
		assert_eq!(ui.find_all(&Finder::text(CHANGED)).len(), 0);
	}

	/// A server from before this request doesn't know it. It ends nothing then,
	/// and the person can try again.
	#[test]
	fn a_server_that_does_not_know_the_request_ends_nothing() {
		let mut world = World::mismatched(Stage::Running, false);
		world.signs.push_back(Err(StepFault::Refused(FnError::Other(
			"the server answered HTTP 404".into(),
		))));
		let (mut ui, _) = open(world);
		press(&mut ui, END_ESCROW);
		press(&mut ui, "End the escrow");
		status(
			&ui,
			&[
				"Something went wrong. Try again in a moment.",
				MISMATCH_RUNNING,
			],
		);
		ui.find(&button(END_ESCROW)).unwrap();
	}

	/// Funded after the wallet had sent, so it has no end to wait for here.
	#[test]
	fn a_step_is_not_followed_once_the_escrow_matches() {
		let mut world = World::mismatched(Stage::Running, false);
		world.dropped = true;
		world.held = true;
		let (mut ui, fake) = open(world);
		press(&mut ui, END_ESCROW);
		press(&mut ui, "End the escrow");
		status(&ui, &[CHECKING]);
		fake.world().gone(Stage::Running);
		fake.release();
		turn(&mut ui);
		assert!(fake.world().reads < 6, "{}", fake.world().reads);
		// The wallet did sign, so nobody says that it didn't.
		assert_left_to_the_draft(&ui, false);
	}

	#[test]
	fn each_page_shows_only_its_own_kind_of_escrow() {
		for (world, shown) in [
			(World::mismatched(Stage::Running, false), Shown::Reward),
			(World::at(Stage::Running), Shown::Mismatch),
			(World::at(Stage::NotFunded), Shown::Mismatch),
		] {
			let session = Session {
				shown,
				..Session::new(world)
			};
			let ui = session.open();
			assert!(ui.find_all(&Finder::test_id("escrow")).is_empty());
		}
	}

	#[test]
	fn an_address_is_shortened_only_when_that_hides_something() {
		assert_eq!(short(WALLET), "7xKX…gAsU");
		assert_eq!(short("12345678"), "12345678");
		assert_eq!(short(""), "");
	}
}
