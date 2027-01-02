//! Where an action stands, and what its creator can do next. Only a draft can
//! be saved: once it's published, the server keeps the details as they are.

use leptoskit::native::{Live, Role};
use leptoskit::prelude::{
	Element, FocusRequest, Fragment, Get, GetUntracked, Reveal, RwSignal, ScrollAlign, Set, View,
};
use leptoskit::query::{MutationHandle, QueryClient, QueryData, QueryFilter, use_query_client};
use leptoskit::reactive::{Executor, use_context};
use leptoskit::rpc::FnError;
#[cfg(not(test))]
use leptoskit::rpc::client::call;

#[cfg(test)]
use self::tests::call;
use super::budget;
use crate::chrome;
use crate::l10n::{L10n, use_l10n};
use crate::model::{
	DraftFunding, DraftInput, DraftRow, DraftSaved, DraftStatus, ProofCheck, PublishOutcome,
};
use crate::ops::{GetAction, GetDraft, ListMyActions, PauseAction, PublishAction, SaveAction};
use crate::routes::{Action, Navigation};
use crate::state::{Store, is_final, query_scope, remember};
use crate::theme;

/// The form as it was last saved, or nothing while nobody knows what's stored.
/// Publishing makes that version live, so anything typed since has to be saved
/// first.
#[derive(Clone, Copy)]
pub(super) struct Saved(RwSignal<Option<DraftInput>>);

impl Saved {
	pub fn new(key: &str) -> Self {
		Self(remember(&format!("{key}.saved_form"), || None))
	}

	pub fn set(self, form: Option<DraftInput>) {
		self.0.set(form.map(as_stored));
	}

	/// Whether saving `form` would change anything. A space at the end of a title
	/// wouldn't.
	pub fn matches(self, form: &DraftInput) -> bool {
		self.0.get() == Some(as_stored(form.clone()))
	}
}

/// Only what the creator writes. The id, the version, the status, and whether
/// funding has started belong to the server and can change under an untouched
/// form.
fn written(mut form: DraftInput) -> DraftInput {
	form.id = None;
	form.revision = None;
	form.status = DraftStatus::default();
	if let Some(schedule) = &mut form.schedule {
		schedule.funding = DraftFunding::default();
	}
	form
}

/// Whether the server would still accept a save.
pub(super) fn can_edit(draft: &DraftInput) -> bool {
	draft.status.is_draft()
		&& draft
			.schedule
			.as_ref()
			.is_none_or(|schedule| schedule.funding == DraftFunding::Editable)
}

/// The key of the form for the creator's own action `id`. A draft stays in the
/// form it was made in, with everything typed there since it was saved.
pub(super) fn own_action_key(id: &str) -> String {
	use_context::<Store>()
		.and_then(|store| {
			store.form_holding(id).or_else(|| {
				// The answer to its first save got lost, or is still on its way.
				let form = store.form_making(id)?;
				hold(&store, &form, id.to_owned());
				Some(form)
			})
		})
		.unwrap_or_else(|| format!("editor.{id}"))
}

/// The new form `key` holds the draft `id` from here on, with what was typed
/// since its first save. That made the first version, so it's what the form is
/// based on.
fn hold(store: &Store, key: &str, id: String) {
	store
		.signal(&format!("{key}.revision"), || None)
		.set(Some(1_i64));
	store.signal(&format!("{key}.saved"), || None).set(Some(id));
}

/// The id that a new form chooses once for the draft it will make. It goes
/// with the first save every time that's sent, so the server knows a save that
/// it already stored.
///
/// A phone takes a moment to answer. Until it has, or when it can't, the server
/// chooses the id, and only that save's own answer tells the form which.
pub(super) fn new_draft_id(key: &str) -> RwSignal<Option<String>> {
	remember(&format!("{key}.new_id"), || {
		let id = RwSignal::new(None);
		Executor::spawn_local(async move {
			let _ = id.try_set(random_id().await);
		});
		id
	})
	.get()
}

async fn random_id() -> Option<String> {
	#[cfg(all(feature = "native", target_arch = "wasm32"))]
	let id = leptoskit_plugin_crypto::guest::Crypto::new()
		.ok()?
		.uuid_v4()
		.await;
	#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
	let id = leptoskit_plugin_crypto::uuid_v4();
	Some(id.ok()?.to_string())
}

/// What a form sent last, for as long as nobody knows what became of it. The
/// server may have stored it, or it's still on its way, and other words for the
/// same version would be refused as soon as it's there. So the form sends exactly
/// that again until it's answered, and then what it says by now.
#[derive(Clone, Copy)]
pub(super) struct Unanswered(RwSignal<Option<SaveAction>>);

impl Unanswered {
	pub fn new(key: &str) -> Self {
		Self(remember(&format!("{key}.unanswered"), || None))
	}

	/// What was sent, once that ended without an answer and as long as nothing that
	/// was read says what became of it.
	pub fn lost(self) -> Option<DraftInput> {
		self.0.get_untracked().map(|sent| sent.draft)
	}

	/// What was sent first, once the app has found the draft it made. No answer is
	/// needed from then on.
	pub fn take_first(self) -> Option<DraftInput> {
		self.take_if(|sent| sent.id.is_none())
	}

	/// What was sent for a stored draft, once `loaded` is the version it made. That
	/// answers it as well.
	pub fn take_stored(self, loaded: &DraftInput) -> Option<DraftInput> {
		self.take_if(|sent| {
			sent.id.is_some()
				&& sent.revision.map(|replaced| replaced + 1) == loaded.revision
				&& as_stored(sent.clone()) == as_stored(loaded.clone())
		})
	}

	fn take_if(self, is_known: impl FnOnce(&DraftInput) -> bool) -> Option<DraftInput> {
		let sent = self
			.0
			.get_untracked()
			.filter(|sent| is_known(&sent.draft))?;
		self.0.set(None);
		Some(sent.draft)
	}

	/// Sends `save`, after the last one if that has no answer yet. What the server
	/// says about that one goes to `keep` at once, so the form knows its version
	/// even if the second then fails.
	pub async fn send(
		self,
		save: SaveAction,
		keep: impl Fn(DraftInput, DraftSaved) -> bool + Send,
	) -> Result<DraftSaved, FnError> {
		// It can have waited for the network, and its creator signed out meanwhile.
		let Some(last) = self.0.try_get_untracked() else {
			return Err(signed_out());
		};
		// Without an id of its own, the server can't know a first save again.
		if save.draft.id.is_none() && save.new_id.is_none() {
			return call(save).await;
		}
		// The form can have moved on to a version from elsewhere since.
		let is_open = |last: &SaveAction| {
			last.draft.revision == save.draft.revision && last.draft != save.draft
		};
		if let Some(last) = last.filter(is_open) {
			let answer = self.send_known(last.clone()).await;
			if self.0.try_get_untracked().is_none() {
				return Err(signed_out());
			}
			match answer {
				Ok(saved) => {
					let draft = DraftInput {
						id: Some(saved.id.clone()),
						revision: Some(saved.revision),
						..save.draft
					};
					keep(last.draft, saved);
					let new_id = None;
					return self.send_known(SaveAction { draft, new_id }).await;
				}
				// It was stored, and changed on another device since. So what the form
				// says now replaces another version than its creator knows.
				Err(error) if error.message() == "revisionConflict" => return Err(error),
				Err(error) if is_unanswered(&error) => return Err(error),
				// Nothing was stored. What was wrong with it can be put right by now.
				Err(_) => {}
			}
		}
		self.send_known(save).await
	}

	/// Sends `save`, and remembers it until it's answered.
	async fn send_known(self, save: SaveAction) -> Result<DraftSaved, FnError> {
		self.0.set(Some(save.clone()));
		let answer = call(save).await;
		// A refusal is an answer, too: the same words would be refused again,
		// however often they're sent.
		if !answer.as_ref().is_err_and(is_unanswered) {
			self.0.set(None);
		}
		answer
	}
}

/// What the server makes of a form when it stores it: no room around the words,
/// and an amount without zeros that say nothing.
fn as_stored(form: DraftInput) -> DraftInput {
	let trim = |text: &mut String| *text = text.trim().to_owned();
	let mut form = written(form);
	for text in [
		&mut form.title,
		&mut form.summary,
		&mut form.place_name,
		&mut form.reward_amount,
	] {
		trim(text);
	}
	for rule in &mut form.proof_rules {
		trim(&mut rule.title);
		trim(&mut rule.instructions);
		if let ProofCheck::Media { prompt, .. } = &mut rule.check {
			trim(prompt);
		}
	}
	if let Ok(atoms) = budget::payout(&form.reward_amount) {
		form.reward_amount = atoms.to_string();
	}
	form
}

/// What a save comes to that isn't sent, because its creator has signed out. A new
/// draft would go to whoever is signed in by now.
fn signed_out() -> FnError {
	FnError::Invalid("signedOut".into())
}

/// Whether a failed save leaves open what becomes of it: the answer got lost, or
/// the server had no time for it.
fn is_unanswered(error: &FnError) -> bool {
	match error {
		FnError::Refused { code, .. } => matches!(code.as_str(), "rate_limited" | "timed_out"),
		error => !is_final(error),
	}
}

/// Whether a save of the form `key` is on its way.
pub(super) fn is_saving(key: &str) -> bool {
	is_sending::<SaveAction, DraftSaved>(&format!("{key}.save"))
}

/// Whether the action of the form `key` is on its way to be published, paused, or
/// brought back.
pub(super) fn is_publishing(key: &str) -> bool {
	is_sending::<PublishAction, PublishOutcome>(&format!("{key}.publish"))
		|| is_sending::<PauseAction, DraftRow>(&format!("{key}.pause"))
}

fn is_sending<V: QueryData, T: QueryData>(key: &str) -> bool {
	use_context::<Store>()
		.and_then(|store| store.held::<MutationHandle<V, T, FnError>>(key))
		.is_some_and(|change| change.is_pending())
}

/// Whether the app knows that the new form `key` was saved. The answer to its
/// first save can get lost. The creator's list, or the draft itself, tells then.
pub(super) fn is_known_saved(store: &Store, client: &QueryClient, key: &str) -> bool {
	let saved = store.held::<Option<String>>(&format!("{key}.saved"));
	if saved.flatten().is_some() {
		return true;
	}
	let chosen = store.held::<RwSignal<Option<String>>>(&format!("{key}.new_id"));
	let Some(id) = chosen.and_then(|id| id.try_get_untracked().flatten()) else {
		return false;
	};
	let draft = GetDraft {
		action_id: id.clone(),
	};
	let stored = client
		.get_query_data(&query_scope::<ListMyActions>(), &ListMyActions {}.into())
		.is_some_and(|rows| rows.iter().any(|row| row.id == id))
		|| client
			.get_query_data(&query_scope::<GetDraft>(), &draft.into())
			.is_some();
	if stored {
		hold(store, key, id);
	}
	stored
}

/// Reads the action and the creator's list again, here, on the hub, and on its
/// own page.
pub(crate) fn refresh(client: &QueryClient) {
	drop(client.invalidate_scope(&query_scope::<GetDraft>()));
	drop(client.invalidate_scope(&query_scope::<ListMyActions>()));
	drop(client.invalidate_scope(&query_scope::<GetAction>()));
}

/// What a press on "Preview" of the draft `action` does: it opens the page that
/// people will see.
///
/// The app may know that page from before the last save, and would show it until
/// the server answers, or for good when that fails. So it's forgotten first.
pub(crate) fn preview(
	navigation: Navigation,
	action: String,
) -> impl Fn() + Clone + Send + Sync + 'static {
	let client = use_query_client();
	move || {
		let page = GetAction {
			action_id: action.clone(),
		};
		client.remove_queries(QueryFilter::key(&query_scope::<GetAction>(), &page.into()));
		navigation.navigate(Action {
			action: action.clone(),
		});
	}
}

/// Why the server wouldn't save, publish, or pause the action, when that comes
/// down to where it stands.
pub(super) fn refusal(code: &str, rewarded: bool, l10n: &L10n) -> Option<&'static str> {
	Some(match code {
		"rewardTermsLocked" if rewarded => l10n.editor_reward_locked(),
		"rewardTermsLocked" => l10n.editor_read_only(),
		"revisionConflict" => l10n.editor_changed_unpublished(),
		"poolEnded" => l10n.editor_reward_ended_unpublished(),
		"actionNotPublished" => l10n.editor_not_published(),
		"safetyHold" => l10n.editor_safety_hold(),
		_ => return None,
	})
}

/// Room for a part of the form, dimmed and out of reach while `fixed`.
pub(super) fn part(class: &str, fixed: bool) -> Element {
	View()
		.class(class)
		.class(if fixed { "opacity-70" } else { "" })
		.enabled(!fixed)
}

/// Stands in for Save and Publish when another version of the draft is stored
/// by now. What's typed stays on the page until its creator lets it go.
pub(super) fn outdated(on_load: impl Fn() + Send + Sync + 'static) -> Element {
	let l10n = use_l10n();
	chrome::Card(
		238,
		Fragment::new()
			.with(chrome::Title(l10n.editor_changed_title()))
			.with(chrome::Body(l10n.editor_changed_body()))
			.with(chrome::Quiet(
				l10n.editor_changed_load(),
				on_load,
				false,
				239,
			)),
	)
	.role(Role::Alert)
}

/// Where the focus goes when the buttons, the question before an action goes live,
/// and how it's doing take each other's place.
#[derive(Clone, Copy)]
pub(super) struct StepsFocus {
	/// The question, or how it's doing.
	pub news: FocusRequest,
	/// The button to go back to: Publish, or Pause.
	pub button: FocusRequest,
	/// The whole question. It's taller than the buttons, and its answers come last.
	pub question: Reveal,
}

/// Asks once before an action goes live, in place of the buttons. A draft that
/// was funded says whether its reward is still on offer. `unnamed` says that its
/// creator has no name yet.
pub(super) fn confirmation(
	focus: StepsFocus,
	title: &str,
	funding: Option<DraftFunding>,
	unnamed: Option<Element>,
	busy: bool,
	on_cancel: impl Fn() + Send + Sync + 'static,
	on_publish: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let reward = match funding {
		Some(DraftFunding::Locked) => Some(l10n.editor_publish_with_reward()),
		Some(DraftFunding::Ended) => Some(l10n.editor_publish_without_reward()),
		_ => None,
	};
	chrome::Card(
		232,
		Fragment::new()
			.with(
				chrome::Title(l10n.editor_publish_confirm_title(title))
					.focus_on(focus.news)
					// A browser stops scrolling once the focus is here, so it's asked again.
					.on_focus(move || focus.question.request()),
			)
			.with(reward.map(chrome::Body))
			.with(chrome::Body(l10n.editor_publish_confirm_body()))
			.with(unnamed)
			.with(chrome::Quiet(l10n.dialog_cancel(), on_cancel, busy, 233))
			.with(if busy {
				chrome::Waiting(l10n.editor_publish_confirm(), true)
			} else {
				chrome::Primary(l10n.editor_publish_confirm(), on_publish, false, 234)
			}),
	)
	.reveal_on(focus.question, ScrollAlign::Nearest)
}

/// How a published action is doing, in place of Save and Publish. The way
/// forward comes first: see it while it's live, bring it back when it's paused.
pub(super) fn published(
	focus: StepsFocus,
	status: DraftStatus,
	title: &str,
	busy: bool,
	on_view: impl Fn() + Send + Sync + 'static,
	on_pause: impl Fn() + Send + Sync + 'static,
	on_resume: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	let line = match status {
		DraftStatus::Paused => l10n.action_creator_paused().to_owned(),
		DraftStatus::Completed => l10n.action_creator_completed().to_owned(),
		DraftStatus::Live | DraftStatus::Draft => l10n.hub_published(title),
	};
	let first = |button| View().class("grow shrink basis-36 min-w-0").child(button);
	let view = l10n.hub_view();
	let buttons = match status {
		DraftStatus::Paused => {
			let publish = if busy {
				chrome::Waiting(l10n.hub_publish(), true)
			} else {
				chrome::Primary(l10n.hub_publish(), on_resume, false, 236)
			};
			vec![
				first(publish.focus_on(focus.button)),
				chrome::Quiet(view, on_view, false, 237),
			]
		}
		DraftStatus::Completed => vec![first(chrome::Primary(view, on_view, false, 237))],
		DraftStatus::Live | DraftStatus::Draft => {
			let pause = if busy {
				chrome::Waiting(l10n.hub_pause(), false)
			} else {
				chrome::Quiet(l10n.hub_pause(), on_pause, false, 236)
			};
			vec![
				first(chrome::Primary(view, on_view, false, 237)),
				pause.focus_on(focus.button),
			]
		}
	};
	chrome::Card(
		235,
		Fragment::new()
			.with(
				View()
					.aria_live(Live::Polite)
					.child(chrome::Title(line).focus_on(focus.news)),
			)
			.with(View().class(theme::ROW).children(buttons)),
	)
}

#[cfg(test)]
pub(super) mod tests {
	use std::any::Any;
	use std::cell::RefCell;
	use std::fmt::Debug;
	use std::pin::Pin;
	use std::time::Duration;

	use leptoskit::native::{Frame, NativeEvent, NativeKind, Role};
	use leptoskit::query::{FetchStatus, MutationScope, RetryPolicy, try_sleep};
	use leptoskit::reactive::Owner;
	use leptoskit::remember::ScreenState;
	use leptoskit::rpc::{Error, Operation};
	use leptoskit_testing::{Finder, WidgetTester};

	use super::*;
	use crate::editor::funding::tests::browser_of;
	use crate::editor::place::tests::locates;
	use crate::editor::problems::tests::{CLOSED, NO_TIME, PASSED};
	use crate::editor::schedule::dates::tests::at;
	use crate::model::{ActionDetail, DraftSchedule, ProofKind, ProofRule};
	use crate::partner_test::{ButtonState, any_action, button};
	use crate::session_tests::signed_in;
	use crate::test_runtime::{advance, install, set_clock, settle};
	use crate::wallet::{FUNDING, LinkFault, StepFault};
	use crate::{CopyAction, EditAction, Route, Shared};

	pub(in crate::editor) const PUBLISH: &str = "Publish";
	const PAUSE: &str = "Pause";
	pub(in crate::editor) const SAVE: &str = "Save draft";
	pub(in crate::editor) const PREVIEW: &str = "Preview";
	pub(in crate::editor) const VIEW: &str = "View action";
	const READ_ONLY: &str = "This action has been published, so its details can't change.";
	const CONFIRM: &str = "Publish “Photograph the river”?";
	/// The ways out of a draft that can't change any more.
	const WAYS: [&str; 2] = ["Your reward", "Make a copy"];
	// Calls can't leave a unit test, so a request that was made ends here.
	const FAILED: &str = "Something went wrong. Try again in a moment.";
	const INVALID: &str = "Part of this action can't be saved yet. Check each step and try again.";

	thread_local! {
		static ANSWERS: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
		static SENT: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
	}

	type Answer<M> =
		Pin<Box<dyn Future<Output = Result<<M as Operation>::Output, FnError>> + Send>>;

	/// Sends what a page sends, unless [`server_answers`] it. Calls can't
	/// leave a unit test, so every other one fails.
	pub(crate) fn call<M>(op: M) -> impl Future<Output = Result<M::Output, FnError>> + Send
	where
		M: Operation + Clone,
	{
		SENT.with_borrow_mut(|sent| sent.push(Box::new(op.clone())));
		let answer = ANSWERS.with_borrow_mut(|answers| {
			let next = answers.iter().position(|answer| answer.is::<Answer<M>>())?;
			answers.remove(next).downcast::<Answer<M>>().ok()
		});
		async move {
			match answer {
				Some(answer) => answer.await,
				None => leptoskit::rpc::client::call(op).await,
			}
		}
	}

	pub(crate) fn mutation_scope<M>() -> MutationScope<M, M::Output, FnError>
	where
		M: Operation + Clone,
		M::Output: Clone,
	{
		MutationScope::new(call::<M>)
	}

	pub(crate) fn server_answers<M: Operation>(answer: Result<M::Output, FnError>) {
		answers_with::<M>(Box::pin(std::future::ready(answer)));
	}

	/// The server takes a second for this one, until [`advance`] lets it pass.
	pub(crate) fn server_answers_late<M: Operation>(answer: Result<M::Output, FnError>) {
		answers_with::<M>(Box::pin(async {
			try_sleep(Duration::from_secs(1)).await.unwrap();
			answer
		}));
	}

	fn answers_with<M: Operation>(answer: Answer<M>) {
		ANSWERS.with_borrow_mut(|answers| answers.push(Box::new(answer)));
	}

	fn refused(code: &str) -> FnError {
		FnError::Server(code.into())
	}

	/// The last `M` that the editor sent.
	pub(in crate::editor) fn sent<M: Operation + Clone>() -> M {
		SENT.with_borrow(|sent| {
			sent.iter()
				.rev()
				.find_map(|op| op.downcast_ref::<M>())
				.cloned()
		})
		.expect("a request")
	}

	/// How often the editor sent an `M`.
	pub(in crate::editor) fn times_sent<M: Operation>() -> usize {
		SENT.with_borrow(|sent| sent.iter().filter(|op| op.is::<M>()).count())
	}

	pub(in crate::editor) fn action(status: DraftStatus) -> DraftInput {
		DraftInput {
			id: Some("river".into()),
			revision: Some(1),
			status,
			title: "Photograph the river".into(),
			summary: "Stand on the bridge and take one photo.".into(),
			place_name: "Westminster Bridge".into(),
			schedule: Some(DraftSchedule::default()),
			proofs: vec![ProofKind::Photo],
			proof_rules: vec![ProofRule::new(
				ProofKind::Photo,
				"The river",
				"Show the water and one bank.",
			)],
			..DraftInput::blank()
		}
	}

	/// The action `id` in its creator's list, and what a pause answers.
	fn row(id: &str, status: DraftStatus) -> DraftRow {
		DraftRow {
			id: id.into(),
			title: "Photograph the river".into(),
			rewarded: false,
			funded: false,
			has_escrow: false,
			live: !status.is_draft(),
			paused: false,
			availability: None,
			closed_for_good: false,
			blocked_by: None,
			opens_at_unix: None,
			uptake: None,
		}
	}

	pub(in crate::editor) struct Screen {
		pub ui: WidgetTester,
		pub navigation: Navigation,
		pub owner: Owner,
		shared: Shared,
	}

	impl Screen {
		pub fn open(route: Route) -> Self {
			install();
			let navigation = Navigation::new(Route::Create);
			navigation.navigate(route);
			let router = navigation.clone();
			let owner = Owner::new();
			let shared = Shared::new();
			let session = shared.clone();
			owner.with(|| {
				shared.provide();
				// Show a failed call at once instead of waiting for the retry timers.
				let query = use_query_client();
				query.set_defaults(query.defaults().with_retry(RetryPolicy::Never));
			});
			let visit = owner.with(ScreenState::new);
			let page = owner.clone();
			let render = Owner::new();
			let ui = WidgetTester::new(
				move || {
					render.cleanup();
					render.with(|| {
						visit.provide();
						visit.build(|| crate::route(&shared, &router))
					})
				},
				390.0,
				6000.0,
			)
			.unwrap();
			Self {
				ui,
				navigation,
				owner: page,
				shared: session,
			}
		}

		/// The editor of an action the server has answered for.
		pub fn editing(draft: DraftInput) -> Self {
			let mut screen = Self::open(
				EditAction {
					action: "river".into(),
				}
				.into(),
			);
			screen.answer(draft);
			screen
		}

		pub fn answer(&mut self, draft: DraftInput) {
			self.answer_before_the_page_redraws(draft);
			self.ui.pump();
		}

		pub fn answer_before_the_page_redraws(&self, draft: DraftInput) {
			let action_id = draft.id.clone().expect("a stored action");
			self.owner.with(|| {
				use_query_client().set_query_data(
					&query_scope::<GetDraft>(),
					GetDraft { action_id }.into(),
					draft,
				);
			});
		}

		/// Opens the action `id` the way its creator does, in the list.
		pub fn open_from_list(&mut self, id: &str, status: DraftStatus) {
			self.list(id, status);
			self.navigation.navigate(Route::Create);
			self.ui.pump();
			self.press(if status.is_draft() { "Edit" } else { "Details" });
			let editor = EditAction { action: id.into() };
			assert_eq!(self.navigation.current(), editor.into());
		}

		/// The server's answer about the creator's list: only the action `id`.
		fn list(&mut self, id: &str, status: DraftStatus) {
			let row = row(id, status);
			self.owner.with(|| {
				use_query_client().set_query_data(
					&query_scope::<ListMyActions>(),
					ListMyActions {}.into(),
					vec![row],
				);
			});
			self.ui.pump();
		}

		/// Starts another action the way its creator does, under Create.
		pub fn post_an_action(&mut self) {
			self.navigation.navigate(Route::Create);
			self.ui.pump();
			self.press("Post an action");
		}

		/// The creator leaves the page, and somebody else signs in.
		pub fn sign_out(&mut self) {
			self.navigation.navigate(Route::Create);
			self.switch_account();
		}

		/// Somebody else signs in while the page is open, for example in another
		/// tab, and nothing of what the creator had stays.
		pub fn switch_account(&mut self) {
			self.switch_to("00000000-0000-4000-8000-000000000001");
		}

		/// The creator signs in again on the same page, which is another session.
		pub fn switch_back(&mut self) {
			self.switch_to("00000000-0000-4000-8000-000000000002");
		}

		fn switch_to(&mut self, session: &str) {
			let kept = self.owner.with(|| remember("editor.kept", || ()));
			self.owner.with(|| {
				self.shared.synchronize_session(Some(signed_in(session)));
			});
			self.ui.pump();
			assert!(
				kept.try_get_untracked().is_none(),
				"the store is still there"
			);
		}

		/// Goes back, as the browser's button does.
		pub fn back(&mut self) {
			assert!(self.navigation.back());
			self.ui.pump();
		}

		/// Publishes the draft on the screen, which has no reward.
		pub fn publish(&mut self) {
			server_answers::<PublishAction>(Ok(PublishOutcome {
				published: true,
				rewarded: false,
				funded: false,
			}));
			self.press(PUBLISH);
			self.press("Publish now");
			self.settle();
		}

		pub fn press(&mut self, name: &str) {
			self.ui.tap(&button(name)).unwrap();
			self.ui.pump();
		}

		/// Presses `name` twice before the page redraws.
		pub fn press_twice(&mut self, name: &str) {
			self.press_at_once(&[name, name]);
		}

		/// Presses all `names`, or ticks them, before the page redraws.
		pub fn press_at_once(&mut self, names: &[&str]) {
			for name in names {
				let tick = Finder::aria_role(Role::Checkbox, *name);
				let found = self.ui.find(&button(name));
				let frame = found.or_else(|_| self.ui.find(&tick)).unwrap().frame;
				let surface = self.ui.surface();
				let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
				let target = surface.hit_test(x, y).unwrap();
				surface.dispatch_event(target, &NativeEvent::Press);
			}
			self.ui.pump();
		}

		pub fn settle(&mut self) {
			settle();
			self.ui.pump();
		}

		pub fn buttons(&self, names: &[&str]) -> Vec<usize> {
			names
				.iter()
				.map(|name| self.ui.find_all(&button(name)).len())
				.collect()
		}

		pub fn shows(&self, text: &str) -> usize {
			self.ui.find_all(&Finder::text(text)).len()
		}

		/// The view that scrolls the page, and everything in it that takes the
		/// focus. A phone and a browser keep each for as long as it's the same.
		fn parts(&self) -> Vec<impl PartialEq + use<>> {
			let page = self.ui.surface();
			let mut left = Vec::from_iter(page.root());
			let mut parts = Vec::new();
			while let Some(id) = left.pop() {
				if matches!(
					page.kind(id),
					NativeKind::ScrollView
						| NativeKind::TextInput
						| NativeKind::TextArea
						| NativeKind::Checkbox
						| NativeKind::Pressable
				) {
					parts.push(id);
				}
				left.extend(page.children(id));
			}
			parts
		}

		/// The button `name` itself, which keeps the focus for as long as it's the
		/// same.
		pub fn part(&self, name: &str) -> impl PartialEq + Debug + use<> {
			let page = self.ui.surface();
			let mut left = Vec::from_iter(page.root());
			let mut found = None;
			while let Some(id) = left.pop() {
				let is_button = page.kind(id) == NativeKind::Pressable;
				if is_button && page.props(id).accessible_name() == Some(name) {
					assert_eq!(found.replace(id), None, "two buttons {name}");
				}
				left.extend(page.children(id));
			}
			found.expect(name)
		}

		/// The focus arrives where it was last asked for.
		pub fn gets_the_focus(&mut self) {
			let asked = self.focus();
			let page = self.ui.surface();
			let mut left = Vec::from_iter(page.root());
			while let Some(id) = left.pop() {
				if page.props(id).focus_request == asked {
					let _ = page.dispatch_event(id, &NativeEvent::Focus);
					break;
				}
				left.extend(page.children(id));
			}
			self.ui.pump();
		}

		/// What the page was asked to scroll to. A later request has a higher
		/// number.
		pub fn scrolls(&self) -> Vec<u64> {
			let page = self.ui.surface();
			let mut left = Vec::from_iter(page.root());
			let mut serials = Vec::new();
			while let Some(id) = left.pop() {
				serials.extend(page.props(id).reveal.map(|reveal| reveal.serial));
				left.extend(page.children(id));
			}
			serials
		}

		/// Asserts that what `finder` finds asked for the focus after `before`, and
		/// nothing else since. Returns that request.
		pub fn focuses(&self, finder: &Finder, before: Option<u64>) -> Option<u64> {
			let found = self.ui.find(finder).unwrap();
			let asked = found.props.focus_request;
			assert_eq!(asked, self.focus(), "{finder:?}");
			assert!(asked > before, "{finder:?}");
			// A browser gives a disabled button no focus. A phone does.
			let takes_it = ButtonState::of(&found) != ButtonState::Disabled;
			assert!(takes_it || cfg!(feature = "native"), "{finder:?}");
			asked
		}

		/// The last request for the focus, wherever it is on the page.
		pub fn focus(&self) -> Option<u64> {
			let page = self.ui.surface();
			let mut left = Vec::from_iter(page.root());
			let mut last = None;
			while let Some(id) = left.pop() {
				last = last.max(page.props(id).focus_request);
				left.extend(page.children(id));
			}
			last
		}
	}

	const PAUSED: &str = "It's paused, so nobody can start it.";

	/// The answer to Pause, or to Publish on a paused action.
	fn says_paused(paused: bool) -> DraftRow {
		let status = if paused {
			DraftStatus::Paused
		} else {
			DraftStatus::Live
		};
		DraftRow {
			paused,
			live: !paused,
			..row("river", status)
		}
	}

	/// The button that was pressed is gone each time, and the focus with it.
	#[test]
	fn the_focus_goes_to_what_takes_the_place_of_the_buttons() {
		let question = Finder::text(CONFIRM);
		let publish = button(PUBLISH);
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		let opened = screen.focus();
		screen.press(PUBLISH);
		let asked = screen.focuses(&question, opened);
		screen.press("Cancel");
		let kept = screen.focuses(&publish, asked);

		// Nothing listens here, so this one fails. Why is said above the button.
		screen.press(PUBLISH);
		let asked = screen.focuses(&question, kept);
		screen.press("Publish now");
		screen.settle();
		assert_eq!(screen.shows(FAILED), 1);
		let failed = screen.focuses(&publish, asked);
		// The server refuses its proof, so that's where to go.
		server_answers::<PublishAction>(Err(FnError::Invalid("invalidProofRule".into())));
		screen.press(PUBLISH);
		let asked = screen.focuses(&question, failed);
		screen.press("Publish now");
		screen.settle();
		let proofs = L10n::new(&[]).editor_proof_heading();
		let refused = screen.focuses(&Finder::aria_role(Role::Group, proofs), asked);

		server_answers::<PublishAction>(Ok(PublishOutcome {
			published: true,
			rewarded: false,
			funded: false,
		}));
		screen.press(PUBLISH);
		let asked = screen.focuses(&question, refused);
		screen.press("Publish now");
		screen.settle();
		screen.focuses(&Finder::text("Photograph the river is live."), asked);
	}

	#[test]
	fn the_focus_of_a_published_action_goes_to_what_is_new_or_back_to_its_button() {
		let question = Finder::text(CONFIRM);
		let live = Finder::text("Photograph the river is live.");
		let (pause, publish) = (button(PAUSE), button(PUBLISH));
		let mut screen = Screen::editing(action(DraftStatus::Live));
		screen.settle();
		let opened = screen.focus();
		screen.press(PAUSE);
		screen.settle();
		assert_eq!(screen.shows(FAILED), 1);
		let failed = screen.focuses(&pause, opened);
		server_answers::<PauseAction>(Ok(says_paused(true)));
		screen.press(PAUSE);
		screen.settle();
		let paused = screen.focuses(&Finder::text(PAUSED), failed);

		screen.press(PUBLISH);
		let asked = screen.focuses(&question, paused);
		screen.press("Cancel");
		let kept = screen.focuses(&publish, asked);
		server_answers::<PauseAction>(Err(FnError::Invalid("safetyHold".into())));
		screen.press(PUBLISH);
		let asked = screen.focuses(&question, kept);
		screen.press("Publish now");
		screen.settle();
		let refused = screen.focuses(&publish, asked);
		server_answers::<PauseAction>(Ok(says_paused(false)));
		screen.press(PUBLISH);
		let asked = screen.focuses(&question, refused);
		screen.press("Publish now");
		screen.settle();
		screen.focuses(&live, asked);
	}

	/// What the page reads can take away what has the focus. Otherwise it leaves the
	/// focus alone.
	#[test]
	fn the_focus_moves_with_a_read_only_when_the_read_took_its_place() {
		let live = Finder::text("Photograph the river at noon is live.");
		let publish = button(PUBLISH);
		let published = DraftInput {
			revision: Some(3),
			..elsewhere(DraftStatus::Live)
		};
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.press(PUBLISH);
		let asked = screen.focuses(&Finder::text(CONFIRM), None);
		screen.later(elsewhere(DraftStatus::Draft));
		let kept = screen.focuses(&publish, asked);
		screen.press(PUBLISH);
		let newer = Finder::text("Publish “Photograph the river at noon”?");
		let asked = screen.focuses(&newer, kept);
		screen.later(published.clone());
		screen.focuses(&live, asked);

		// Somebody else published it while nothing was asked here.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		let before = screen.focus();
		screen.later(published.clone());
		assert_eq!((screen.shows(PAUSE), screen.focus()), (1, before));

		// It went live, and only the answer got lost.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		let failed = screen.focuses(&publish, None);
		screen.later(published.clone());
		screen.focuses(&live, failed);

		// Once a read has found it as it was, the next one is about something else.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		screen.later(action(DraftStatus::Draft));
		let before = screen.focus();
		screen.later(published.clone());
		assert_eq!((screen.shows(PAUSE), screen.focus()), (1, before));

		// One from before the last save says nothing about it.
		let mut screen = Screen::editing(elsewhere(DraftStatus::Draft));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		let failed = screen.focuses(&publish, None);
		screen.later(action(DraftStatus::Draft));
		screen.later(published.clone());
		screen.focuses(&live, failed);

		// The creator left the page in between, and comes back to its heading.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		screen.focuses(&publish, None);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.back();
		let before = screen.focus();
		screen.later(published);
		assert_eq!((screen.shows(PAUSE), screen.focus()), (1, before));
	}

	/// A read closes the question while "Publish now" is on its way. The focus goes
	/// to the button, which the answer can take away.
	#[test]
	fn a_late_answer_takes_the_focus_along_from_the_button() {
		let live = Finder::text("Photograph the river at noon is live.");
		let publish = button(PUBLISH);
		let proof = Finder::aria_role(Role::Group, L10n::new(&[]).editor_proof_heading());
		let published = PublishOutcome {
			published: true,
			rewarded: false,
			funded: false,
		};
		for (status, answer, goes_to) in [
			(DraftStatus::Draft, Ok(()), &live),
			(DraftStatus::Paused, Ok(()), &live),
			(DraftStatus::Draft, Err("invalidProofRule"), &proof),
			(DraftStatus::Draft, Err("safetyHold"), &publish),
			(DraftStatus::Paused, Err("safetyHold"), &publish),
		] {
			let mut screen = Screen::editing(action(status));
			screen.settle();
			let answer = answer.map_err(|code| FnError::Invalid(code.into()));
			if status.is_draft() {
				server_answers::<PublishAction>(answer.map(|()| published.clone()));
			} else {
				server_answers::<PauseAction>(answer.map(|()| says_paused(false)));
			}
			screen.press(PUBLISH);
			let asked = screen.focuses(&Finder::text(CONFIRM), None);
			screen.press("Publish now");
			let going = screen.ui.find(&button("Publish now")).unwrap();
			assert_eq!(ButtonState::of(&going), ButtonState::BUSY);
			screen.later(elsewhere(status));
			let back = screen.focuses(&publish, asked);
			let waiting = screen.ui.find(&publish).unwrap();
			assert_eq!(ButtonState::of(&waiting), ButtonState::BUSY, "{status:?}");
			// Nothing can be saved until it's there.
			for other in [SAVE, PREVIEW] {
				let other = screen.ui.find(&button(other)).ok();
				let other = other.map(|other| ButtonState::of(&other));
				assert_eq!(other, status.is_draft().then_some(ButtonState::Disabled));
			}
			// Another read changes nothing about that.
			screen.later(elsewhere(status));
			screen.settle();
			screen.focuses(goes_to, back);
		}
	}

	#[test]
	fn pause_keeps_the_focus_while_it_is_on_its_way() {
		let paused = Finder::text(PAUSED);
		let pause = button(PAUSE);
		let mut screen = Screen::editing(action(DraftStatus::Live));
		screen.settle();
		screen.press(PAUSE);
		let waiting = screen.ui.find(&pause).unwrap();
		assert_eq!(ButtonState::of(&waiting), ButtonState::BUSY);
		// It went through, a read knows, and then the answer gets lost.
		let before = screen.focus();
		screen.later(action(DraftStatus::Paused));
		let read = screen.focuses(&paused, before);
		screen.settle();
		assert_eq!((screen.shows(FAILED), screen.focus()), (1, read));
	}

	/// The form can be edited again once a read has closed the question.
	#[test]
	fn a_late_answer_leaves_the_focus_to_somebody_who_is_typing() {
		let unfunded = PublishOutcome {
			published: false,
			rewarded: true,
			funded: false,
		};
		for (answer, typed) in [
			(
				Err(FnError::Invalid("invalidProofRule".into())),
				"Film the river",
			),
			(Err(FnError::Server("down".into())), "Film the river"),
			(Ok(unfunded), "Film the river"),
			// It wouldn't be stored, but it's typed.
			(
				Err(FnError::Invalid("invalidProofRule".into())),
				"Photograph the river at noon ",
			),
		] {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			server_answers::<PublishAction>(answer.clone());
			screen.press(PUBLISH);
			screen.press("Publish now");
			screen.later(elsewhere(DraftStatus::Draft));
			assert_eq!(screen.shows(NEWER), 1);
			screen.type_title(typed);
			let typing = screen.focus();
			screen.settle();
			assert_eq!(screen.shows(NEWER), 0, "{answer:?} {typed}");
			assert_eq!(screen.focus(), typing, "{answer:?} {typed}");
			assert_eq!(screen.title(), typed);
		}
	}

	/// What's typed after one read counts at the next one too, down to a space that
	/// wouldn't be stored.
	#[test]
	fn another_read_leaves_the_focus_to_somebody_who_is_typing() {
		let l10n = L10n::new(&[]);
		let newest = || DraftInput {
			revision: Some(3),
			title: "Photograph the river at dusk".into(),
			..action(DraftStatus::Draft)
		};
		for (label, typed) in [
			(l10n.editor_title_label(), "Photograph the river at noon "),
			(l10n.editor_max_completions_label(), " "),
		] {
			for reads_again in [false, true] {
				let mut screen = Screen::editing(action(DraftStatus::Draft));
				screen.settle();
				let refusal = FnError::Invalid("invalidProofRule".into());
				server_answers::<PublishAction>(Err(refusal));
				screen.press(PUBLISH);
				screen.press("Publish now");
				screen.later(elsewhere(DraftStatus::Draft));
				let field = Finder::aria_role(Role::TextBox, label);
				screen.ui.enter_text(&field, typed).unwrap();
				screen.ui.pump();
				if reads_again {
					screen.later(newest());
					assert_eq!(screen.title(), newest().title);
				}
				let typing = screen.focus();
				screen.settle();
				assert_eq!(screen.shows(NEWER), 0, "{label} {reads_again}");
				assert_eq!(screen.focus(), typing, "{label} {reads_again}");
			}
		}
	}

	#[test]
	fn a_draft_can_be_saved_previewed_or_published_but_not_paused() {
		for screen in [
			Screen::open(Route::NewAction),
			Screen::editing(action(DraftStatus::Draft)),
		] {
			let buttons = screen.buttons(&[SAVE, PREVIEW, PUBLISH, PAUSE, VIEW]);
			assert_eq!(buttons, [1, 1, 1, 0, 0]);
			assert_eq!(screen.shows(READ_ONLY), 0);
		}
	}

	#[test]
	fn a_live_action_can_only_be_seen_or_paused() {
		let screen = Screen::editing(action(DraftStatus::Live));
		let buttons = screen.buttons(&[SAVE, PREVIEW, PUBLISH, PAUSE, VIEW]);
		assert_eq!(buttons, [0, 0, 0, 1, 1]);
		assert_eq!(screen.shows("Photograph the river is live."), 1);
	}

	#[test]
	fn a_paused_action_can_be_published_again() {
		let mut screen = Screen::editing(action(DraftStatus::Paused));
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 1, 0, 1]);
		assert_eq!(screen.shows("It's paused, so nobody can start it."), 1);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
	}

	#[test]
	fn a_safety_hold_is_not_repeated_once_the_action_has_moved_on() {
		let held = "We've hidden this action for safety, so it can't go live. Its page says why.";
		let refused = || {
			let mut screen = Screen::editing(action(DraftStatus::Paused));
			screen.settle();
			screen.press(PUBLISH);
			server_answers::<PauseAction>(Err(refused("safetyHold")));
			screen.press("Publish now");
			screen.settle();
			assert_eq!(screen.shows(held), 1);
			screen
		};
		// It was published from the hub, and then paused again.
		let mut screen = refused();
		for status in [DraftStatus::Live, DraftStatus::Paused] {
			screen.later(action(status));
			assert_eq!(screen.shows(held), 0, "{status:?}");
		}
		// The same, while this page was out of sight.
		let mut screen = refused();
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.ui.pump();
		assert_eq!(screen.buttons(&[PUBLISH]), [1]);
		assert_eq!(screen.shows(held), 0);
	}

	#[test]
	fn a_fixed_form_whose_app_is_off_says_what_to_do_about_it() {
		let off = "The App that confirms this action can't do that right now. Check it under \
			Your Apps, or post a new action with another App.";
		let choose = "Choose the App that confirms this.";
		for (draft, ways) in [
			// Its money is locked, and the App stays off once it's revoked.
			(rewarded(DraftFunding::Locked), [1, 1]),
			// It's above the form of everything that was published.
			(action(DraftStatus::Paused), [0, 1]),
		] {
			let mut screen = Screen::editing(draft);
			screen.settle();
			screen.press(PUBLISH);
			server_answers::<PublishAction>(Err(refused("appUnavailable")));
			server_answers::<PauseAction>(Err(refused("appUnavailable")));
			screen.press("Publish now");
			screen.settle();
			assert_eq!([screen.shows(off), screen.shows(choose)], [1, 0]);
			assert_eq!(screen.buttons(&WAYS), ways);
		}
	}

	#[test]
	fn a_finished_action_can_only_be_seen() {
		let screen = Screen::editing(action(DraftStatus::Completed));
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 0, 0, 1]);
		assert_eq!(screen.shows("It's finished."), 1);
	}

	#[test]
	fn a_published_form_says_so_once_and_takes_no_input() {
		let l10n = L10n::new(&[]);
		let field = |label| Finder::aria_role(Role::TextBox, label);
		let labels = [
			l10n.editor_title_label(),
			l10n.editor_description_label(),
			l10n.editor_place_pin(),
			l10n.editor_proof_title_label(),
			l10n.editor_max_completions_label(),
			l10n.editor_reward_amount_label(),
		];
		let mut draft = Screen::editing(action(DraftStatus::Draft));
		for label in labels {
			draft.ui.enter_text(&field(label), "1").unwrap();
		}
		for status in [
			DraftStatus::Live,
			DraftStatus::Paused,
			DraftStatus::Completed,
		] {
			let mut screen = Screen::editing(action(status));
			assert_eq!(screen.shows(READ_ONLY), 1, "{status:?}");
			for label in labels {
				screen.ui.find(&field(label)).unwrap();
				assert!(
					screen.ui.enter_text(&field(label), "1").is_err(),
					"{status:?} {label}"
				);
			}
			for choice in [l10n.do_proof_video(), l10n.editor_daily()] {
				let choice = Finder::label(choice);
				assert!(!screen.ui.find_all(&choice).is_empty());
				assert!(screen.ui.tap(&choice).is_err(), "{status:?}");
			}
		}
	}

	#[test]
	fn publishing_asks_first_and_cancelling_sends_nothing() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		settle();
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH]), [0, 0]);

		screen.press("Cancel");
		screen.settle();
		assert_eq!(screen.shows(CONFIRM), 0);
		assert_eq!(screen.shows(FAILED), 0);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH]), [1, 1]);

		screen.press(PUBLISH);
		screen.press("Publish now");
		// It keeps asking, without a second press, until the server answers.
		assert_eq!(screen.shows(CONFIRM), 1);
		let going = screen.ui.find(&button("Publish now")).unwrap();
		assert_eq!(ButtonState::of(&going), ButtonState::BUSY);
		assert!(screen.ui.tap(&button("Cancel")).is_err());
		screen.settle();
		assert_eq!(screen.shows(CONFIRM), 0);
		assert_eq!(screen.shows(FAILED), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE]), [1, 1, 0]);
	}

	#[test]
	fn a_second_press_before_the_page_redraws_sends_nothing() {
		let open = |status| {
			let mut screen = Screen::editing(action(status));
			screen.settle();
			screen
		};
		let mut screen = open(DraftStatus::Draft);
		screen.press_twice(SAVE);
		screen.settle();
		let saves = times_sent::<SaveAction>();
		screen.press(PUBLISH);
		screen.press_twice("Publish now");
		screen.settle();
		let publishes = times_sent::<PublishAction>();

		let mut screen = open(DraftStatus::Live);
		screen.press_twice(PAUSE);
		screen.settle();
		assert!(sent::<PauseAction>().paused);
		let pauses = times_sent::<PauseAction>();

		let mut screen = open(DraftStatus::Paused);
		screen.press(PUBLISH);
		screen.press_twice("Publish now");
		screen.settle();
		assert!(!sent::<PauseAction>().paused);
		let resumes = times_sent::<PauseAction>() - pauses;
		assert_eq!([saves, publishes, pauses, resumes], [1; 4]);

		// Once it's answered, the next press counts.
		let mut screen = open(DraftStatus::Draft);
		screen.press_twice(SAVE);
		screen.settle();
		assert_eq!(times_sent::<SaveAction>(), saves + 1);
	}

	/// The answer got lost, or the server broke down. Nobody knows then
	/// whether it did what was asked, and nothing is wrong with the form.
	#[test]
	fn only_a_refused_form_is_told_to_check_its_steps() {
		let invalid = FnError::Invalid("invalidRequest".into());
		for (error, says) in [
			(FnError::Network("offline".into()), FAILED),
			(FnError::Decode("cut off".into()), FAILED),
			(refused("something went wrong; try again"), FAILED),
			(invalid, INVALID),
		] {
			let only = |screen: &Screen| {
				let shown = [FAILED, INVALID].map(|words| screen.shows(words));
				assert_eq!(
					shown,
					[FAILED, INVALID].map(|words| usize::from(words == says))
				);
			};
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			server_answers::<SaveAction>(Err(error.clone()));
			screen.press(SAVE);
			screen.settle();
			only(&screen);

			server_answers::<PublishAction>(Err(error.clone()));
			screen.press(PUBLISH);
			screen.press("Publish now");
			screen.settle();
			only(&screen);

			let mut screen = Screen::editing(action(DraftStatus::Live));
			screen.settle();
			server_answers::<PauseAction>(Err(error));
			screen.press(PAUSE);
			screen.settle();
			only(&screen);
		}
	}

	/// Fills in the blank form at `/actions/new`, with a reward.
	fn fill(screen: &mut Screen) {
		fill_in(&mut screen.ui, "1.25");
	}

	/// The same, with a reward of `amount`.
	fn fill_in(ui: &mut WidgetTester, amount: &str) {
		let l10n = L10n::new(&[]);
		// Its draft has an id by then.
		settle();
		ui.pump();
		for (label, text) in [
			(l10n.editor_title_label(), "Photograph the river"),
			(l10n.editor_place_pin(), "Westminster Bridge"),
			(
				l10n.editor_verifier_prompt_label(),
				"Show the water and one bank.",
			),
			(l10n.editor_reward_amount_label(), amount),
		] {
			let field = Finder::aria_role(Role::TextBox, label);
			ui.enter_text(&field, text).unwrap();
			ui.pump();
		}
	}

	fn new_form() -> Screen {
		new_form_for("1.25")
	}

	fn new_form_for(amount: &str) -> Screen {
		let mut screen = Screen::open(Route::NewAction);
		fill_in(&mut screen.ui, amount);
		screen
	}

	fn lose_the_answer(screen: &mut Screen) -> SaveAction {
		server_answers::<SaveAction>(Err(FnError::Network("offline".into())));
		screen.press(SAVE);
		screen.settle();
		sent()
	}

	#[test]
	fn a_first_save_is_sent_again_under_the_same_id() {
		let mut screen = new_form();
		let first = lose_the_answer(&mut screen);
		let id = first.new_id.expect("an id for the draft");
		assert_eq!((first.draft.id, id.len()), (None, 36));

		// Neither typing nor a look at another page makes it another form.
		screen.type_title("Film the river");
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.navigation.navigate(Route::NewAction);
		screen.ui.pump();
		screen.settle();
		assert_eq!(screen.title(), "Film the river");
		let again = lose_the_answer(&mut screen);
		assert_eq!((again.draft.id, again.new_id), (None, Some(id.clone())));

		// The answer that arrives in the end counts like any first one, and
		// without a change there is nothing to send after it.
		screen.type_title("Photograph the river");
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 1,
		}));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(times_sent::<SaveAction>(), 3);
		assert_eq!(sent::<SaveAction>().new_id, Some(id));
		assert_eq!([screen.shows("Draft saved."), screen.shows(FAILED)], [1, 0]);
		let wallet = fund(&mut screen);
		wallet(Err(StepFault::Unsent(LinkFault::Unsupported)));
		screen.ui.pump();
		screen.later(rewarded(DraftFunding::Locked));
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		let publish = sent::<PublishAction>();
		assert_eq!((publish.action_id.as_str(), publish.revision), ("river", 1));
	}

	/// The title of a save, the draft it names, and whether it's a first one, with
	/// an id of its own.
	type Sent = (String, Option<(String, i64)>, bool);

	/// Every save so far.
	fn saves() -> Vec<Sent> {
		SENT.with_borrow(|sent| {
			let saves = sent.iter().filter_map(|op| op.downcast_ref::<SaveAction>());
			saves
				.map(|SaveAction { draft, new_id }| {
					let stored = draft.id.clone().zip(draft.revision);
					(draft.title.clone(), stored, new_id.is_some())
				})
				.collect()
		})
	}

	fn first(title: &str) -> Sent {
		(title.into(), None, true)
	}

	fn edit(title: &str, revision: i64) -> Sent {
		(title.into(), Some(("river".into(), revision)), false)
	}

	const PHOTO: &str = "Photograph the river";
	const FILM: &str = "Film the river";

	/// The first one may be stored, or still be on its way. Only its own answer
	/// says which version the new words replace.
	#[test]
	fn what_was_typed_since_a_lost_first_save_goes_out_right_after_it() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let mut screen = new_form();
		let lost = lose_the_answer(&mut screen);
		screen.type_title(FILM);
		save(&mut screen, 1);
		server_answers_late::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 2,
		}));
		screen.settle();
		assert_eq!(saves(), [first(PHOTO), first(PHOTO), edit(FILM, 1)]);
		SENT.with_borrow(|sent| {
			let again = sent[1].downcast_ref::<SaveAction>().unwrap();
			assert_eq!((&again.draft, &again.new_id), (&lost.draft, &lost.new_id));
		});
		// It was one press, so there's one answer.
		screen.ui.pump();
		let saver = |screen: &Screen| ButtonState::of(&screen.ui.find(&button(SAVE)).unwrap());
		assert_eq!(saver(&screen), ButtonState::BUSY);
		assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [0, 0]);

		advance(Duration::from_secs(1));
		screen.ui.pump();
		assert_eq!(saver(&screen), ButtonState::Ready);
		assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [1, 0]);
		assert_eq!(screen.navigation.current(), river_editor());

		// The page began to read the draft before the new words were stored. What
		// it read arrives last, and is older than what the form knows.
		screen.later(action(DraftStatus::Draft));
		assert_eq!(screen.title(), FILM);
		assert_eq!([screen.shows(SAVED), screen.shows(NEWER)], [1, 0]);
		// Whoever opens or copies the draft next shouldn't see that either.
		assert!(screen.is_reading_again());
		advance(Duration::from_millis(1));
		screen.answer(action(DraftStatus::Draft));
		assert!(!screen.is_reading_again(), "it asks once, not without end");
		screen.type_title(PHOTO);
		save(&mut screen, 3);
		screen.settle();
		assert_eq!(saves()[3..], [edit(PHOTO, 2)]);

		// Nor does it stand in for the version that somebody asks for later.
		screen.type_title(FILM);
		server_answers::<SaveAction>(Err(refused("revisionConflict")));
		screen.press(SAVE);
		screen.settle();
		screen.press(LOAD);
		assert_eq!(screen.shows("Opening your action…"), 1);
		assert_eq!(screen.buttons(&[SAVE]), [0]);
	}

	/// What the page reads can know of a save before the save itself is answered.
	#[test]
	fn a_read_never_replaces_what_was_typed_during_a_save() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title(FILM);
		server_answers_late::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 2,
		}));
		screen.press(SAVE);
		// What was there before is what they want after all.
		screen.type_title(PHOTO);
		advance(Duration::from_millis(500));
		screen.answer(DraftInput {
			title: FILM.into(),
			..elsewhere(DraftStatus::Draft)
		});
		assert_eq!(screen.title(), PHOTO);

		advance(Duration::from_millis(500));
		screen.ui.pump();
		assert_eq!(screen.title(), PHOTO);
		save(&mut screen, 3);
		screen.settle();
		assert_eq!(saves(), [edit(FILM, 1), edit(PHOTO, 2)]);
	}

	/// The draft as the server has it, once it stored `title` without the room that
	/// was typed around it.
	fn stored(title: &str) -> DraftInput {
		DraftInput {
			title: title.trim().into(),
			..elsewhere(DraftStatus::Draft)
		}
	}

	/// The server stored it, and nobody else changed anything.
	#[test]
	fn a_save_whose_answer_got_lost_is_found_by_the_next_read() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		for sent in [FILM, "Film the river "] {
			// What was there before can be what they want after all.
			for typed in [None, Some(PHOTO), Some("Film the river twice")] {
				let mut screen = Screen::editing(action(DraftStatus::Draft));
				screen.settle();
				screen.type_title(sent);
				lose_the_answer(&mut screen);
				assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [0, 1]);
				if let Some(typed) = typed {
					screen.type_title(typed);
				}
				screen.later(stored(sent));
				assert_eq!(screen.title(), typed.unwrap_or(sent));
				assert_eq!([screen.shows(NEWER), screen.shows(FAILED)], [0, 0]);
				assert_eq!(screen.shows(SAVED), usize::from(typed.is_none()));

				let before = saves().len();
				screen.type_title("Film the lake");
				save(&mut screen, 3);
				screen.settle();
				assert_eq!(saves()[before..], [edit("Film the lake", 2)]);
				assert_eq!(screen.shows(SAVED), 1);
			}
		}
	}

	/// A read can come back before the save itself does.
	#[test]
	fn a_save_that_was_read_before_its_answer_got_lost_is_known_too() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title(FILM);
		server_answers_late::<SaveAction>(Err(FnError::Network("offline".into())));
		screen.press(SAVE);
		advance(Duration::from_millis(500));
		screen.answer(stored(FILM));
		assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [0, 0]);
		advance(Duration::from_millis(500));
		screen.settle();
		assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [1, 0]);
		screen.type_title(PHOTO);
		save(&mut screen, 3);
		screen.settle();
		assert_eq!(saves(), [edit(FILM, 1), edit(PHOTO, 2)]);
	}

	/// The server would refuse the new words, because it has another version by
	/// now: their own.
	#[test]
	fn a_save_whose_answer_got_lost_goes_out_again_before_the_next_one() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title(FILM);
		lose_the_answer(&mut screen);
		screen.type_title(PHOTO);
		save(&mut screen, 2);
		save_answered(3);
		screen.settle();
		assert_eq!(saves(), [edit(FILM, 1), edit(FILM, 1), edit(PHOTO, 2)]);
		assert_eq!([screen.shows(SAVED), screen.shows(CHANGED)], [1, 0]);

		// Somebody else changed it after that, so that's what they hear.
		screen.type_title(FILM);
		lose_the_answer(&mut screen);
		screen.type_title(PHOTO);
		server_answers::<SaveAction>(Err(refused("revisionConflict")));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(saves()[3..], [edit(FILM, 3), edit(FILM, 3)]);
		assert_eq!([screen.shows(SAVED), screen.shows(CHANGED)], [0, 1]);
		assert_eq!(screen.title(), PHOTO);
	}

	/// A rewarded draft that can be saved: its reward ends soon enough.
	pub(in crate::editor) fn payable() -> DraftInput {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let mut draft = rewarded(DraftFunding::Editable);
		draft.schedule.as_mut().unwrap().expires_at = Some("2027-02-10T18:30:00+00:00".into());
		draft
	}

	/// The server keeps an amount without zeros that say nothing, and only spaces
	/// are no reward.
	#[test]
	fn a_lost_save_is_known_by_what_its_amount_comes_to() {
		let amount = L10n::new(&[]).editor_reward_amount_label();
		for (typed, reads, kept) in [
			("  ", "", action(DraftStatus::Draft)),
			("2.50", "2.5", payable()),
			(" 2.50 ", "2.5", payable()),
		] {
			let mut screen = Screen::editing(kept.clone());
			screen.settle();
			let field = Finder::aria_role(Role::TextBox, amount);
			screen.ui.enter_text(&field, typed).unwrap();
			screen.ui.pump();
			screen.type_title(FILM);
			lose_the_answer(&mut screen);
			assert_eq!(screen.shows(FAILED), 1, "{typed:?}");
			screen.later(DraftInput {
				revision: Some(2),
				title: FILM.into(),
				reward_amount: reads.into(),
				..kept
			});
			assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [1, 0]);
		}
	}

	/// What was there before is typed again, and it's still not what the server
	/// has: that's what got lost. So what goes live is always what the page shows.
	#[test]
	fn what_was_there_before_a_lost_save_is_saved_before_it_goes_live() {
		for is_read_first in [false, true] {
			let mut screen = changed();
			lose_the_answer(&mut screen);
			screen.type_title(PHOTO);
			let before = saves().len();
			if is_read_first {
				screen.later(stored(FILM));
				assert_eq!(screen.title(), PHOTO);
			} else {
				// What got lost goes out again first.
				save_answered(2);
			}
			save_answered(3);
			screen.press(PUBLISH);
			assert_eq!(screen.shows(CONFIRM), 0);
			screen.settle();
			let sends = [edit(FILM, 1), edit(PHOTO, 2)];
			assert_eq!(saves()[before..], sends[usize::from(is_read_first)..]);
			assert_eq!(screen.shows(CONFIRM), 1);
			screen.press("Publish now");
			screen.settle();
			assert_eq!(sent::<PublishAction>().revision, 3);
		}
	}

	/// Both times the draft went out as it was already stored. What was typed in
	/// between never left the form.
	#[test]
	fn what_was_there_before_is_still_saved_when_only_that_was_sent() {
		let l10n = L10n::new(&[]);
		for draft in [action(DraftStatus::Draft), payable()] {
			let rewarded = !draft.reward_amount.is_empty();
			let before = saves().len();
			let mut screen = Screen::editing(draft);
			screen.settle();
			lose_the_answer(&mut screen);
			screen.type_title(FILM);
			lose_the_answer(&mut screen);
			assert_eq!(saves()[before..], [edit(PHOTO, 1), edit(PHOTO, 1)]);
			screen.type_title(PHOTO);
			if rewarded {
				screen.press(l10n.hub_fund());
				let (_, revision, _) = FUNDING.take().expect("a wallet to open");
				assert_eq!(revision, 1);
			} else {
				screen.press(PUBLISH);
				assert_eq!(screen.shows(CONFIRM), 1);
			}
		}
	}

	/// The server takes the space away, so it stores the same with and without it.
	#[test]
	fn a_lost_save_that_only_added_a_space_leaves_no_doubt() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title(&format!("{PHOTO} "));
		lose_the_answer(&mut screen);
		screen.type_title(PHOTO);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		screen.press("Cancel");

		// The next read finds that save, which is no reason to save once more.
		screen.later(stored(PHOTO));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(saves().len(), 1);
	}

	/// Funding fixes the draft that's stored, whatever the page shows.
	#[test]
	fn what_was_there_before_a_lost_save_is_saved_before_it_is_funded() {
		let l10n = L10n::new(&[]);
		let save_first = l10n.editor_save_before_funding();
		let mut screen = Screen::editing(payable());
		screen.settle();
		screen.type_title(FILM);
		lose_the_answer(&mut screen);
		screen.type_title(PHOTO);
		assert_eq!(screen.shows(save_first), 1);
		assert!(screen.ui.tap(&button(l10n.hub_fund())).is_err());

		save(&mut screen, 2);
		save_answered(3);
		screen.settle();
		assert_eq!(saves(), [edit(FILM, 1), edit(FILM, 1), edit(PHOTO, 2)]);
		assert_eq!(screen.shows(save_first), 0);
		screen.press(l10n.hub_fund());
		let (_, revision, _) = FUNDING.take().expect("a wallet to open");
		assert_eq!(revision, 3);
	}

	/// Other words, or a version further on, are somebody else's. They replace
	/// nothing that was typed, not even what was there before.
	#[test]
	fn a_newer_version_from_elsewhere_is_no_lost_answer() {
		for newer in [
			elsewhere(DraftStatus::Draft),
			DraftInput {
				revision: Some(3),
				..stored(FILM)
			},
		] {
			// It can be read before the next press on Save, or only after that.
			for is_read_first in [true, false] {
				let before = saves().len();
				let mut screen = Screen::editing(action(DraftStatus::Draft));
				screen.settle();
				screen.type_title(FILM);
				lose_the_answer(&mut screen);
				screen.type_title(PHOTO);
				if is_read_first {
					screen.later(newer.clone());
					assert_eq!(screen.title(), PHOTO);
					assert_eq!([screen.shows(NEWER), screen.shows(CHANGED)], [0, 0]);
				}
				server_answers::<SaveAction>(Err(refused("revisionConflict")));
				screen.press(SAVE);
				screen.settle();
				assert_eq!(saves()[before..], [edit(FILM, 1), edit(FILM, 1)]);
				assert_eq!(screen.shows(CHANGED), 1);
				screen.later(newer.clone());
				assert_eq!(screen.title(), PHOTO);
				assert_eq!([screen.shows(NEWER), screen.shows(CHANGED)], [0, 1]);

				screen.press(LOAD);
				screen.later(newer.clone());
				assert_eq!(screen.title(), newer.title);
				assert_eq!(screen.shows(CHANGED), 0);
				screen.press(PUBLISH);
				assert_eq!(screen.buttons(&["Publish now"]), [1]);
			}
		}
	}

	/// The card about the newer version stays until it's pressed, too. Whoever
	/// changed nothing has nothing to lose, and just sees that version.
	#[test]
	fn a_refused_save_leaves_what_is_typed_after_it_alone() {
		for typed in [Some(FILM), None] {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			if let Some(typed) = typed {
				screen.type_title(typed);
			}
			server_answers::<SaveAction>(Err(refused("revisionConflict")));
			screen.press(SAVE);
			screen.settle();
			assert_eq!(screen.shows(CHANGED), 1);
			screen.type_title(PHOTO);
			let newer = elsewhere(DraftStatus::Draft);
			screen.later(newer.clone());
			let (title, news) = match typed {
				Some(_) => (PHOTO, [0, 1]),
				None => (newer.title.as_str(), [1, 0]),
			};
			assert_eq!(screen.title(), title);
			assert_eq!([screen.shows(NEWER), screen.shows(CHANGED)], news);
		}
	}

	/// Whether the second save failed or only its answer got lost: the server
	/// knows a save again that it stored.
	#[test]
	fn a_save_that_fails_after_the_first_one_was_answered_leaves_a_draft() {
		for (error, says) in [
			(FnError::Network("offline".into()), FAILED),
			(refused("something went wrong; try again"), FAILED),
			(FnError::Invalid("invalidRequest".into()), INVALID),
		] {
			let mut screen = new_form();
			lose_the_answer(&mut screen);
			screen.type_title(FILM);
			save(&mut screen, 1);
			server_answers::<SaveAction>(Err(error));
			screen.settle();
			assert_eq!([screen.shows(SAVED), screen.shows(says)], [0, 1]);
			assert_eq!(screen.navigation.current(), river_editor());
			screen.ui.pump();
			assert_eq!(screen.title(), FILM);

			let before = saves().len();
			save(&mut screen, 2);
			screen.settle();
			assert_eq!(saves()[before..], [edit(FILM, 1)]);
			assert_eq!(screen.shows(SAVED), 1);
		}
	}

	/// What the server says when it won't store a first save, and what the page
	/// says then.
	fn refusals() -> [(FnError, &'static str); 3] {
		let too_large = Error::Refused {
			code: "too_large".into(),
			message: "send at most 1048576 bytes of arguments".into(),
			status: 413,
		};
		[
			(FnError::Invalid("invalidRequest".into()), INVALID),
			(
				refused("rewardsUnavailable"),
				L10n::new(&[]).funding_unavailable(),
			),
			(too_large.into(), FAILED),
		]
	}

	/// Nothing was stored, and why it was refused is no news once the form says
	/// something else. So that goes out in the same press, as the first save.
	#[test]
	fn a_refused_first_save_makes_way_for_what_the_form_says_now() {
		for (error, says) in refusals() {
			let mut screen = new_form();
			let lost = lose_the_answer(&mut screen).new_id;
			screen.type_title(FILM);
			let before = saves().len();
			server_answers::<SaveAction>(Err(error));
			save(&mut screen, 1);
			screen.settle();
			assert_eq!(saves()[before..], [first(PHOTO), first(FILM)]);
			assert_eq!(sent::<SaveAction>().new_id, lost);
			assert_eq!([screen.shows(SAVED), screen.shows(says)], [1, 0]);
		}
	}

	/// They're the ones that are sent again, too, and not the refused ones.
	#[test]
	fn after_a_refused_first_save_only_the_new_words_are_answered_for() {
		let mut screen = new_form();
		lose_the_answer(&mut screen);
		screen.type_title(FILM);
		server_answers::<SaveAction>(Err(refused("poolEnded")));
		server_answers::<SaveAction>(Err(FnError::Network("offline".into())));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(saves()[1..], [first(PHOTO), first(FILM)]);
		let ended = L10n::new(&[]).editor_reward_ended_unpublished();
		assert_eq!([screen.shows(ended), screen.shows(FAILED)], [0, 1]);

		screen.type_title(PHOTO);
		save(&mut screen, 1);
		save_answered(2);
		screen.settle();
		assert_eq!(saves()[3..], [first(FILM), edit(PHOTO, 1)]);
	}

	/// The same words would be refused for ever.
	#[test]
	fn a_refused_first_save_is_not_sent_again() {
		for (error, says) in refusals() {
			let mut screen = new_form();
			lose_the_answer(&mut screen);
			let before = saves().len();
			server_answers::<SaveAction>(Err(error));
			screen.press(SAVE);
			screen.settle();
			assert_eq!(saves()[before..], [first(PHOTO)]);
			assert_eq!([screen.shows(SAVED), screen.shows(says)], [0, 1]);

			screen.type_title(FILM);
			save(&mut screen, 1);
			screen.settle();
			assert_eq!(saves()[before + 1..], [first(FILM)]);
			assert_eq!(screen.shows(SAVED), 1);
		}
	}

	/// None of these says anything about the words that were sent.
	#[test]
	fn a_first_save_that_the_server_had_no_time_for_is_sent_again() {
		for error in [
			FnError::Network("offline".into()),
			FnError::Decode("cut off".into()),
			FnError::Other("the server answered HTTP 502".into()),
			Error::Contended.into(),
			Error::server("something went wrong; try again").into(),
			Error::retry("backendUnavailable").into(),
			Error::rate_limited(Duration::from_secs(30)).into(),
			Error::Refused {
				code: "timed_out".into(),
				message: "the call took longer than its 30s and was stopped".into(),
				status: 504,
			}
			.into(),
		] {
			let mut screen = new_form();
			let before = saves().len();
			server_answers::<SaveAction>(Err(error));
			screen.press(SAVE);
			screen.settle();
			screen.type_title(FILM);
			save(&mut screen, 1);
			save_answered(2);
			screen.settle();
			assert_eq!(
				saves()[before..],
				[first(PHOTO), first(PHOTO), edit(FILM, 1)]
			);
		}
	}

	/// A phone that couldn't choose an id yet. The server can't know such a save
	/// again, so sending it twice would make two drafts for certain.
	#[test]
	fn a_first_save_without_an_id_says_what_the_form_says() {
		let mut screen = new_form();
		screen.owner.with(|| {
			let id = remember("editor.new.0.new_id", || RwSignal::new(None::<String>));
			id.get().set(None);
		});
		lose_the_answer(&mut screen);
		screen.type_title(FILM);
		save(&mut screen, 1);
		screen.settle();
		let without = |title: &str| (title.to_owned(), None, false);
		assert_eq!(saves(), [without(PHOTO), without(FILM)]);
		assert_eq!(screen.shows(SAVED), 1);
	}

	/// A new form that chose the id of the river for its draft.
	fn river_form() -> Screen {
		let screen = new_form();
		screen.owner.with(|| {
			let id = remember("editor.new.0.new_id", || RwSignal::new(None::<String>));
			id.get().set(Some("river".into()));
		});
		screen
	}

	/// A version from another device can be on the page before the save that made
	/// the first one is answered.
	#[test]
	fn a_first_save_answered_after_a_newer_version_leaves_that_alone() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let stored = DraftSaved {
			id: "river".into(),
			revision: 1,
		};
		for (again, answer) in [
			(false, Ok(stored)),
			(true, Err(refused("revisionConflict"))),
		] {
			let mut screen = river_form();
			if again {
				lose_the_answer(&mut screen);
			}
			server_answers_late::<SaveAction>(answer);
			screen.press(SAVE);
			screen.settle();
			screen.open_from_list("river", DraftStatus::Draft);
			screen.answer(elsewhere(DraftStatus::Draft));
			advance(Duration::from_secs(1));
			screen.ui.pump();
			// The page reads the draft again after every save.
			screen.answer(elsewhere(DraftStatus::Draft));
			assert_eq!(screen.title(), "Photograph the river at noon");
			assert_eq!(
				[SAVED, NEWER, CHANGED].map(|text| screen.shows(text)),
				[0, 1, 0]
			);

			screen.type_title(FILM);
			save(&mut screen, 3);
			screen.settle();
			assert_eq!(saves().last(), Some(&edit(FILM, 2)));
			assert_eq!(screen.shows(SAVED), 1);
		}
	}

	/// Whoever loads the newer version lets go of their own words, also of those
	/// that are on their way.
	#[test]
	fn a_save_answered_late_never_brings_back_what_somebody_let_go_of() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let stored = DraftSaved {
			id: "river".into(),
			revision: 2,
		};
		let live = DraftInput {
			revision: Some(3),
			..elsewhere(DraftStatus::Live)
		};
		let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
		for (answer, now) in [
			(Ok(stored), live.clone()),
			(Err(refused("revisionConflict")), live),
			// Neither of these has to come with a new version.
			(Err(refused("revisionConflict")), action(DraftStatus::Live)),
			(
				Err(refused("rewardTermsLocked")),
				rewarded(DraftFunding::Locked),
			),
		] {
			for is_read_first in [true, false] {
				let mut screen = Screen::editing(action(DraftStatus::Draft));
				screen.settle();
				screen.type_title(FILM);
				let before = saves().len();
				server_answers_late::<SaveAction>(answer.clone());
				screen.press(SAVE);
				screen.settle();
				assert_eq!(saves()[before..], [edit(FILM, 1)]);
				advance(Duration::from_millis(1));
				screen.answer(now.clone());
				assert_eq!(screen.shows(CHANGED), 1);
				screen.press(LOAD);
				if is_read_first {
					advance(Duration::from_millis(1));
					screen.answer(now.clone());
				}
				advance(Duration::from_secs(1));
				screen.ui.pump();
				if !is_read_first {
					assert_eq!(screen.ui.find_all(&title).len(), 0);
					screen.answer(now.clone());
				}
				assert_eq!(screen.title(), now.title);
				assert_eq!([SAVED, CHANGED].map(|text| screen.shows(text)), [0, 0]);
				let next = if now.status.is_draft() { PUBLISH } else { VIEW };
				assert_eq!(screen.buttons(&[next, LOAD]), [1, 0]);
			}
		}
	}

	/// The first save can be a later version by now, when the same words were saved
	/// again on another device. The form shows nothing newer than that.
	#[test]
	fn a_refusal_of_what_was_typed_since_is_told_whatever_version_it_was_about() {
		for code in ["revisionConflict", "rewardTermsLocked"] {
			let mut screen = new_form();
			lose_the_answer(&mut screen);
			screen.type_title(FILM);
			save(&mut screen, 2);
			server_answers::<SaveAction>(Err(refused(code)));
			screen.settle();
			assert_eq!(saves().last(), Some(&edit(FILM, 2)));
			assert_eq!((screen.title().as_str(), screen.shows(CHANGED)), (FILM, 1));
			assert_eq!(screen.buttons(&[SAVE, LOAD]), [0, 1]);
		}
	}

	/// Presses what sends an `M`, and has the creator sign out before the `answer`.
	fn sign_out_before<M: Operation>(
		answer: Result<M::Output, FnError>,
		status: DraftStatus,
		press: impl FnOnce(&mut Screen),
	) {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let mut screen = Screen::editing(action(status));
		screen.settle();
		let client = screen.owner.with(use_query_client);
		server_answers_late::<M>(answer);
		press(&mut screen);
		screen.settle();
		screen.sign_out();
		advance(Duration::from_secs(1));
		screen.ui.pump();
		let river = GetDraft {
			action_id: "river".into(),
		};
		let read = client.get_query_state(&query_scope::<GetDraft>(), &river.into());
		let is_current = read.is_some_and(|read| !read.meta.is_invalidated);
		assert!(is_current, "nobody is left to read it for");
	}

	/// The form is gone then, and a signal that's gone can't be read.
	#[test]
	fn an_answer_after_signing_out_changes_nothing() {
		let stored = |revision| DraftSaved {
			id: "river".into(),
			revision,
		};
		let offline = || FnError::Network("offline".into());
		for answer in [
			Ok(stored(2)),
			Err(offline()),
			Err(refused("revisionConflict")),
		] {
			sign_out_before::<SaveAction>(answer, DraftStatus::Draft, |screen| {
				screen.type_title(FILM);
				screen.press(SAVE);
			});
		}
		let live = PublishOutcome {
			published: true,
			rewarded: false,
			funded: false,
		};
		for answer in [Ok(live), Err(offline())] {
			sign_out_before::<PublishAction>(answer, DraftStatus::Draft, |screen| {
				screen.press(PUBLISH);
				screen.press("Publish now");
			});
		}
		for answer in [Ok(row("river", DraftStatus::Paused)), Err(offline())] {
			sign_out_before::<PauseAction>(answer, DraftStatus::Live, |screen| {
				screen.press(PAUSE);
			});
		}
	}

	/// It would make a draft for whoever is signed in by then.
	#[test]
	fn a_new_draft_is_never_sent_after_signing_out() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let stored = DraftSaved {
			id: "river".into(),
			revision: 1,
		};
		// What was typed since the first save waits until that's answered.
		for answer in [Ok(stored), Err(refused("invalidRequest"))] {
			let mut screen = new_form();
			lose_the_answer(&mut screen);
			screen.type_title(FILM);
			let before = saves().len();
			server_answers_late::<SaveAction>(answer);
			screen.press(SAVE);
			screen.settle();
			screen.sign_out();
			advance(Duration::from_secs(1));
			screen.ui.pump();
			assert_eq!(saves()[before..], [first(PHOTO)]);
		}

		// Without a network, a save only starts later.
		for has_id in [true, false] {
			let mut screen = new_form();
			if !has_id {
				screen.owner.with(|| {
					let id = remember("editor.new.0.new_id", || RwSignal::new(None::<String>));
					id.get().set(None);
				});
			}
			let before = saves().len();
			screen.press(SAVE);
			screen.sign_out();
			screen.settle();
			assert_eq!(saves()[before..], [], "with an id: {has_id}");
		}
	}

	/// What was typed since is no first save then, and no version either. It stays
	/// until its creator lets it go, wherever they open the draft.
	#[test]
	fn what_was_typed_since_stays_after_the_first_save_was_changed_elsewhere() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let open = |screen: &mut Screen| {
			screen.open_from_list("river", DraftStatus::Draft);
			screen.answer(elsewhere(DraftStatus::Draft));
		};
		for (opens_before, opens_after) in [(false, false), (true, false), (false, true)] {
			let mut screen = river_form();
			lose_the_answer(&mut screen);
			screen.type_title(FILM);
			let before = saves().len();
			server_answers_late::<SaveAction>(Err(refused("revisionConflict")));
			screen.press(SAVE);
			screen.settle();
			if opens_before {
				open(&mut screen);
			}
			advance(Duration::from_secs(1));
			screen.ui.pump();
			if opens_after {
				open(&mut screen);
			}
			assert_eq!(screen.title(), FILM);
			assert_eq!(screen.shows(CHANGED), 1);
			assert_eq!(screen.buttons(&[SAVE, PUBLISH, LOAD]), [0, 0, 1]);
			assert_eq!(saves()[before..], [first(PHOTO)]);

			screen.press(LOAD);
			assert_eq!(screen.shows("Opening your action…"), 1);
			advance(Duration::from_millis(1));
			screen.later(elsewhere(DraftStatus::Draft));
			assert_eq!(screen.title(), "Photograph the river at noon");
			assert_eq!(screen.shows(CHANGED), 0);
			screen.type_title(FILM);
			save(&mut screen, 3);
			screen.settle();
			assert_eq!(saves()[before + 1..], [edit(FILM, 2)]);
		}
	}

	#[test]
	fn a_first_save_that_was_edited_elsewhere_can_load_the_newer_version() {
		let mut screen = new_form();
		let id = lose_the_answer(&mut screen).new_id;
		server_answers::<SaveAction>(Err(refused("revisionConflict")));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(screen.shows(CHANGED), 1);
		assert_eq!(screen.title(), "Photograph the river");

		screen.press(LOAD);
		assert_eq!(screen.shows("Opening your action…"), 1);
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<GetDraft>(),
				GetDraft {
					action_id: id.clone().expect("an id for the draft"),
				}
				.into(),
				DraftInput {
					id: id.clone(),
					..elsewhere(DraftStatus::Draft)
				},
			);
		});
		screen.ui.pump();
		assert_eq!(screen.title(), "Photograph the river at noon");
		assert_eq!(screen.shows(CHANGED), 0);
		screen.type_title("Film the river at noon");
		screen.press(SAVE);
		screen.settle();
		let next = sent::<SaveAction>().draft;
		assert_eq!((next.id, next.revision), (id, Some(2)));
	}

	#[test]
	fn every_blank_form_has_an_id_of_its_own() {
		let mut screen = new_form();
		let first = lose_the_answer(&mut screen).new_id;
		save(&mut screen, 1);
		screen.settle();
		screen.post_an_action();
		fill(&mut screen);
		let second = lose_the_answer(&mut screen).new_id;
		assert!(first.is_some() && second.is_some());
		assert_ne!(first, second);

		// An action that is there already keeps the id it has.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		let edit = lose_the_answer(&mut screen);
		assert_eq!(
			(edit.draft.id.as_deref(), edit.new_id),
			(Some("river"), None)
		);
	}

	#[test]
	fn a_new_draft_opened_from_the_list_has_what_was_typed_since_it_was_saved() {
		let l10n = L10n::new(&[]);
		let starters = [l10n.editor_prompt_label(), l10n.editor_templates_heading()];
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.settle();
		screen.later(rewarded(DraftFunding::Editable));
		screen.type_title("Film the river");

		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.title(), "Film the river");
		assert_eq!([screen.shows("Edit action"), screen.shows(SAVED)], [1, 0]);
		assert_eq!(screen.buttons(&starters), [0, 0]);
		save(&mut screen, 2);
		screen.settle();
		let edit = sent::<SaveAction>();
		assert_eq!(edit.draft.title, "Film the river");
		assert_eq!(
			(edit.draft.id.as_deref(), edit.draft.revision, edit.new_id),
			(Some("river"), Some(1), None)
		);
		assert_eq!(screen.shows(SAVED), 1);
	}

	#[test]
	fn a_new_draft_published_from_the_list_uses_its_form_up() {
		let mut screen = new_form();
		let amount = L10n::new(&[]).editor_reward_amount_label();
		let amount = Finder::aria_role(Role::TextBox, amount);
		screen.ui.enter_text(&amount, "").unwrap();
		save(&mut screen, 1);
		screen.settle();
		screen.later(action(DraftStatus::Draft));
		screen.open_from_list("river", DraftStatus::Draft);
		screen.publish();
		assert_eq!(screen.shows("Photograph the river is live."), 1);

		screen.post_an_action();
		assert_eq!(screen.title(), "");
		assert_eq!(screen.buttons(&[SAVE, VIEW]), [1, 0]);
	}

	/// The list can know a draft before the form that made it does.
	#[test]
	fn a_first_save_answered_late_leaves_the_open_draft_alone() {
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.answer(rewarded(DraftFunding::Editable));
		screen.open_from_list("river", DraftStatus::Draft);
		screen.type_title("Film the river");
		screen.settle();
		assert_eq!(screen.title(), "Film the river");
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.title(), "Film the river");
	}

	fn river_editor() -> Route {
		EditAction {
			action: "river".into(),
		}
		.into()
	}

	#[test]
	fn the_next_action_starts_blank_and_leaves_the_saved_one_alone() {
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.settle();
		let first = sent::<SaveAction>();
		screen.answer(rewarded(DraftFunding::Editable));
		screen.type_title("Film the river");

		screen.post_an_action();
		assert_eq!(screen.navigation.current(), Route::NewAction);
		assert_eq!(screen.title(), "");
		let headings = ["New action", "Edit action", SAVED];
		assert_eq!(headings.map(|text| screen.shows(text)), [1, 0, 0]);
		fill(&mut screen);
		screen.type_title("Paint the bridge");
		save_as(&mut screen, "bridge", 1);
		screen.settle();
		let second = sent::<SaveAction>();
		assert_eq!(second.draft.title, "Paint the bridge");
		assert_eq!((second.draft.id, second.draft.revision), (None, None));
		assert!(first.new_id.is_some() && second.new_id.is_some());
		assert_ne!(first.new_id, second.new_id);

		// The first one still has what was typed since it was saved.
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.title(), "Film the river");
		save(&mut screen, 2);
		screen.settle();
		let edit = sent::<SaveAction>().draft;
		assert_eq!(
			(edit.id.as_deref(), edit.revision),
			(Some("river"), Some(1))
		);
	}

	#[test]
	fn an_action_that_was_never_saved_is_still_there_at_the_next_press() {
		let mut screen = new_form();
		screen.type_title("Film the river");
		screen.post_an_action();
		assert_eq!(screen.title(), "Film the river");
		assert_eq!(screen.navigation.current(), Route::NewAction);
	}

	/// The first save takes the page to the draft's own address. Nothing on it
	/// moves: it stays scrolled, and the field somebody types in keeps the focus.
	#[test]
	fn a_first_save_gives_the_page_the_address_of_its_draft() {
		let mut screen = new_form();
		let l10n = L10n::new(&[]);
		let starters = [l10n.editor_prompt_label(), l10n.editor_templates_heading()];
		let before = screen.parts();
		save(&mut screen, 1);
		screen.settle();
		assert_eq!(screen.navigation.current(), river_editor());
		screen.ui.pump();
		assert_eq!([screen.shows("Edit action"), screen.shows(SAVED)], [1, 1]);
		assert_eq!(screen.buttons(&starters), [1, 1]);
		let after = screen.parts();
		assert!(before.iter().all(|part| after.contains(part)));

		// A reload knows only the address.
		let mut reloaded = Screen::open(screen.navigation.current());
		reloaded.answer(rewarded(DraftFunding::Editable));
		assert_eq!(reloaded.title(), "Photograph the river");
		assert_eq!(reloaded.buttons(&starters), [0, 0]);

		// Going back finds it too, and never the form it was made in.
		screen.navigation.navigate(river_page());
		screen.ui.pump();
		screen.back();
		assert_eq!(screen.title(), "Photograph the river");
		screen.back();
		assert_eq!(screen.navigation.current(), Route::Create);
	}

	#[test]
	fn what_is_typed_while_the_first_save_is_on_its_way_stays() {
		let mut screen = new_form();
		save(&mut screen, 1);
		// The button that was pressed keeps the focus meanwhile.
		let waiting = ButtonState::of(&screen.ui.find(&button(SAVE)).unwrap());
		assert_eq!(waiting, ButtonState::BUSY);
		screen.type_title("Film the river");
		screen.settle();
		screen.ui.pump();
		assert_eq!(screen.navigation.current(), river_editor());
		assert_eq!(screen.title(), "Film the river");
		assert_eq!(screen.shows(SAVED), 0);
	}

	/// Until the answer is there, nobody knows that it was saved.
	#[test]
	fn an_action_that_is_not_known_to_be_saved_is_still_there_at_the_next_press() {
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.post_an_action();
		assert_eq!(screen.title(), "Photograph the river");
		screen.settle();
		screen.ui.pump();
		assert_eq!(screen.navigation.current(), river_editor());
		assert_eq!([screen.shows("Edit action"), screen.shows(SAVED)], [1, 1]);

		// The answer got lost, so it's sent again, and leads to the same draft.
		let mut screen = new_form();
		let lost = lose_the_answer(&mut screen);
		assert_eq!(screen.navigation.current(), Route::NewAction);
		screen.post_an_action();
		assert_eq!(screen.title(), "Photograph the river");
		save(&mut screen, 1);
		screen.settle();
		assert_eq!(sent::<SaveAction>().new_id, lost.new_id);
		assert_eq!(screen.navigation.current(), river_editor());
	}

	/// The next action needs an id of its own: the server takes a save with the same
	/// one as another try of the first, and refuses what it says.
	#[test]
	fn a_draft_whose_answer_got_lost_is_left_alone_once_the_app_knows_it() {
		type Tell = fn(&mut Screen, &str);
		let listed: Tell = |screen, id| screen.list(id, DraftStatus::Draft);
		let read: Tell = |screen, id| {
			screen.answer(DraftInput {
				id: Some(id.into()),
				..action(DraftStatus::Draft)
			});
		};
		for tell in [listed, read] {
			let mut screen = new_form();
			let lost = lose_the_answer(&mut screen).new_id.unwrap();
			screen.type_title("Film the river");
			tell(&mut screen, &lost);

			screen.post_an_action();
			assert_eq!(screen.navigation.current(), Route::NewAction);
			assert_eq!(screen.title(), "");
			fill(&mut screen);
			screen.type_title("Paint the bridge");
			save_as(&mut screen, "bridge", 1);
			screen.settle();
			let next = sent::<SaveAction>();
			assert_eq!(next.draft.id, None);
			assert_ne!(next.new_id.unwrap(), lost);

			// What was typed after the save is still there, on top of what it stored.
			screen.open_from_list(&lost, DraftStatus::Draft);
			assert_eq!(screen.title(), "Film the river");
			screen.answer(DraftInput {
				id: Some(lost.clone()),
				..action(DraftStatus::Draft)
			});
			assert_eq!(screen.title(), "Film the river");
			save_as(&mut screen, &lost, 2);
			screen.settle();
			let edit = sent::<SaveAction>();
			assert_eq!((edit.draft.id, edit.draft.revision), (Some(lost), Some(1)));
			assert_eq!((edit.new_id, screen.shows(SAVED)), (None, 1));
		}
	}

	/// What was typed since is only in the form that made it. "Post an action"
	/// starts a blank one from then on, so nothing else would lead back there.
	#[test]
	fn a_draft_whose_answer_got_lost_opens_with_what_was_typed_since() {
		// It's a stored draft, so it can go live once this is saved, and its reward is
		// funded.
		let fund_first = L10n::new(&[]).editor_fund_first();
		for (pressed, says) in [(SAVE, SAVED), (PUBLISH, fund_first)] {
			let mut screen = new_form();
			let lost = lose_the_answer(&mut screen).new_id.unwrap();
			screen.type_title("Film the river");
			let stored = DraftInput {
				id: Some(lost.clone()),
				..action(DraftStatus::Draft)
			};
			screen.open_from_list(&lost, DraftStatus::Draft);
			assert_eq!(screen.title(), "Film the river");
			screen.answer(stored);
			assert_eq!(screen.title(), "Film the river");

			screen.post_an_action();
			assert_eq!(screen.title(), "");
			screen.open_from_list(&lost, DraftStatus::Draft);
			assert_eq!(screen.title(), "Film the river");
			server_answers::<SaveAction>(Ok(DraftSaved {
				id: lost.clone(),
				revision: 2,
			}));
			screen.press(pressed);
			screen.settle();
			let edit = sent::<SaveAction>();
			assert_eq!((edit.draft.id, edit.draft.revision), (Some(lost), Some(1)));
			assert_eq!((edit.new_id, screen.shows(says)), (None, 1), "{pressed}");
		}
	}

	/// Nothing was typed since, so there's nothing to keep from a newer version.
	#[test]
	fn a_draft_whose_answer_got_lost_opens_as_it_was_changed_elsewhere() {
		let mut screen = new_form();
		let lost = lose_the_answer(&mut screen).new_id.unwrap();
		screen.open_from_list(&lost, DraftStatus::Draft);
		screen.answer(DraftInput {
			id: Some(lost.clone()),
			..elsewhere(DraftStatus::Draft)
		});
		assert_eq!(screen.title(), "Photograph the river at noon");
		assert_eq!(screen.shows(NEWER), 1);
		save_as(&mut screen, &lost, 3);
		screen.settle();
		assert_eq!(sent::<SaveAction>().draft.revision, Some(2));
	}

	/// It's stored as the form says, so it doesn't have to be saved again first.
	#[test]
	fn a_draft_whose_answer_got_lost_can_be_funded_as_it_is() {
		let mut screen = new_form();
		let lost = lose_the_answer(&mut screen).new_id.unwrap();
		screen.open_from_list(&lost, DraftStatus::Draft);
		screen.answer(DraftInput {
			id: Some(lost.clone()),
			..rewarded(DraftFunding::Editable)
		});
		screen.press(L10n::new(&[]).hub_fund());
		let (action, revision, _) = FUNDING.take().expect("a wallet to open");
		assert_eq!((action, revision), (lost, 1));
	}

	/// The browser's Forward leads to the address where it was written.
	#[test]
	fn a_first_save_whose_answer_got_lost_is_a_draft_after_back_and_forward() {
		let mut screen = new_form();
		let lost = lose_the_answer(&mut screen).new_id.unwrap();
		screen.type_title("Film the river");
		screen.back();
		screen.list(&lost, DraftStatus::Draft);
		screen.navigation.navigate(Route::NewAction);
		screen.ui.pump();
		let editor = EditAction { action: lost };
		assert_eq!(screen.navigation.current(), editor.into());
		let headings = ["New action", "Edit action"];
		assert_eq!(headings.map(|text| screen.shows(text)), [0, 1]);
		assert_eq!(screen.title(), "Film the river");
		// It's a draft like one from the list, so nothing offers to fill it.
		let l10n = L10n::new(&[]);
		let starters = [l10n.editor_prompt_label(), l10n.editor_templates_heading()];
		assert_eq!(screen.buttons(&starters), [0, 0]);
	}

	#[test]
	fn a_first_save_answered_on_another_page_only_changes_where_back_leads() {
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.settle();
		assert_eq!(screen.navigation.current(), Route::Create);

		screen.back();
		assert_eq!(screen.title(), "Photograph the river");
		assert_eq!(screen.navigation.current(), river_editor());
	}

	/// The draft was opened from the list before its first save was answered, so
	/// two forms hold it. Its own address would show the other one.
	#[test]
	fn a_first_save_answered_late_keeps_what_was_typed_since_on_the_page() {
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.answer(rewarded(DraftFunding::Editable));
		screen.open_from_list("river", DraftStatus::Draft);
		screen.back();
		screen.back();
		screen.type_title("Film the river");
		screen.settle();
		screen.ui.pump();
		assert_eq!(screen.title(), "Film the river");
		screen.post_an_action();
		assert_eq!(screen.title(), "");
	}

	/// The question is about what was saved, and that's what goes live.
	#[test]
	fn unsaved_edits_are_saved_before_they_can_be_published() {
		for (mut screen, save) in [(new_form_for(""), first(PHOTO)), (changed(), edit(FILM, 1))] {
			let (before, focus) = (saves().len(), screen.focus());
			let title = save.0.clone();
			save_answered(2);
			screen.press(PUBLISH);
			assert!(!went_on(&screen, PUBLISH), "too early");
			screen.settle();
			assert_eq!(saves()[before..], [save]);
			assert!(went_on(&screen, PUBLISH));
			let question = Finder::text(format!("Publish “{title}”?"));
			screen.focuses(&question, focus);
			assert_eq!([SAVED, FAILED].map(|text| screen.shows(text)), [0, 0]);

			// It's what's stored now, so the next press only asks.
			screen.press("Cancel");
			assert_eq!(screen.navigation.current(), river_editor());
			assert_eq!(screen.title(), title);
			screen.publish();
			assert_eq!(saves().len(), before + 1);
			assert_eq!(sent::<PublishAction>().revision, 2);
			assert_eq!(screen.shows(&format!("{title} is live.")), 1);
		}
		assert_eq!(times_sent::<PublishAction>(), 2, "only when she says so");

		// What's typed back to what is stored needs no save.
		let mut screen = changed();
		let before = saves().len();
		screen.type_title(PHOTO);
		screen.press(PUBLISH);
		assert_eq!((screen.shows(CONFIRM), saves().len()), (1, before));
	}

	pub(in crate::editor) fn rewarded(funding: DraftFunding) -> DraftInput {
		DraftInput {
			reward_amount: "1.25".into(),
			schedule: Some(DraftSchedule {
				expires_at: Some("2099-01-01T00:00:00+00:00".into()),
				funding,
				..DraftSchedule::default()
			}),
			..action(DraftStatus::Draft)
		}
	}

	#[test]
	fn an_unfunded_reward_is_funded_before_publishing_asks() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 1);
		assert_eq!(screen.shows(CONFIRM), 0);

		// Unsaved edits are saved first: funding would fix the draft without them.
		let mut draft = Screen::editing(payable());
		draft.settle();
		draft.type_title(FILM);
		for mut screen in [draft, new_form()] {
			let before = saves().len();
			save_answered(2);
			screen.press(PUBLISH);
			assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
			screen.settle();
			assert_eq!(screen.shows(l10n.editor_fund_first()), 1);
			assert!(!went_on(&screen, PUBLISH));
			assert_eq!(saves().len(), before + 1);
			screen.press(l10n.hub_fund());
			let (_, revision, _) = FUNDING.take().expect("a wallet to open");
			assert_eq!(revision, 2);
		}

		// Without a reward there is nothing to fund.
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(PUBLISH);
		screen.type_title("Film the river");
		assert_eq!(screen.shows(l10n.editor_fund_first()), 1);
		let amount = Finder::aria_role(Role::TextBox, l10n.editor_reward_amount_label());
		screen.ui.enter_text(&amount, "").unwrap();
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
	}

	/// Nobody could fund it by the time it's saved.
	#[test]
	fn a_reward_that_ends_while_it_is_saved_gets_a_new_date() {
		let l10n = L10n::new(&[]);
		let draft = payable();
		let ends = at(draft
			.schedule
			.as_ref()
			.unwrap()
			.expires_at
			.as_ref()
			.unwrap());
		let mut screen = Screen::editing(draft);
		screen.settle();
		screen.type_title(FILM);
		press_slowly(&mut screen, PUBLISH, stored_as(2));
		set_clock(ends.timestamp_millis());
		advance(Duration::from_secs(1));
		screen.ui.pump();
		assert_eq!(saves(), [edit(FILM, 1)]);
		// By the reward, and by the button that was pressed.
		assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 2);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
		assert!(!went_on(&screen, PUBLISH));
	}

	#[test]
	fn a_funded_reward_can_be_published() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Locked));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(screen.shows(L10n::new(&[]).editor_fund_first()), 0);
	}

	#[test]
	fn publishing_stands_out_once_there_is_nothing_left_to_save() {
		let fills = |funding| {
			let screen = Screen::editing(rewarded(funding));
			[SAVE, PUBLISH].map(|name| screen.ui.find(&button(name)).unwrap().props.background)
		};
		let [main, quiet] = fills(DraftFunding::Editable);
		assert_ne!(main, quiet);
		assert_eq!(fills(DraftFunding::AwaitingFunding), [main, quiet]);
		for funding in [DraftFunding::Locked, DraftFunding::Ended] {
			assert_eq!(fills(funding), [quiet, main], "{funding:?}");
		}
	}

	const WITH: &str = "It goes live with its reward.";
	const WITHOUT: &str = "Its reward has ended, so it goes live without one.";

	#[test]
	fn publishing_says_whether_it_was_confirmed_with_a_reward() {
		for (draft, with, without) in [
			(action(DraftStatus::Draft), 0, 0),
			(rewarded(DraftFunding::Locked), 1, 0),
			(rewarded(DraftFunding::Ended), 0, 1),
		] {
			let mut screen = Screen::editing(draft);
			screen.settle();
			screen.press(PUBLISH);
			assert_eq!([screen.shows(WITH), screen.shows(WITHOUT)], [with, without]);
			screen.press("Publish now");
			screen.settle();
			assert_eq!(sent::<PublishAction>().with_reward, with == 1);
		}
		// Bringing a paused action back asks nothing about its reward.
		let mut screen = Screen::editing(DraftInput {
			status: DraftStatus::Paused,
			..rewarded(DraftFunding::Ended)
		});
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(screen.shows(WITHOUT), 0);
	}

	#[test]
	fn a_reward_that_ended_after_she_confirmed_is_said_before_anything_goes_live() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Locked));
		screen.settle();
		screen.press(PUBLISH);
		server_answers::<PublishAction>(Err(refused("poolEnded")));
		screen.press("Publish now");
		screen.settle();
		let ended = "The reward ended before this went live, so it wasn't published. You can still publish it without a reward.";
		assert_eq!(screen.shows(ended), 1);
		// It can still go live, so there's nothing to do elsewhere.
		assert_eq!(screen.buttons(&WAYS), [0, 0]);
		assert_eq!(screen.buttons(&["Publish now", PUBLISH]), [0, 1]);
		assert!(asked_again(&screen));

		screen.later(rewarded(DraftFunding::Ended));
		assert_eq!(screen.shows(ended), 1);
		let over = "This reward has ended, so nobody can earn it any more.";
		assert_eq!(screen.shows(over), 1);
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 0);
		assert_eq!(screen.buttons(&[l10n.hub_fund()]), [0]);
		screen.press(PUBLISH);
		assert_eq!([screen.shows(WITH), screen.shows(WITHOUT)], [0, 1]);
	}

	/// Only a reward that was funded before the form checked this. Its dates are
	/// fixed, so the page can't ask for others.
	#[test]
	fn a_funded_reward_that_nobody_can_earn_is_ended_before_the_action_goes_live() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Locked));
		screen.settle();
		screen.press(PUBLISH);
		server_answers::<PublishAction>(Err(refused("rewardEndsBeforeOpening")));
		screen.press("Publish now");
		screen.settle();
		let unpublished = "This wasn't published, because its reward ends before it opens and nobody could earn it. End the reward first, then publish without one.";
		assert_eq!(screen.shows(unpublished), 1);
		assert_eq!(screen.shows(NO_TIME), 0);
		assert_eq!(screen.buttons(&["Publish now", PUBLISH]), [0, 1]);
		// It says how this one can still go live, so it offers no other.
		assert_eq!(screen.buttons(&WAYS), [1, 0]);
		screen.press("Your reward");
		assert_eq!(screen.navigation.current(), river_page());

		assert!(screen.navigation.back());
		screen.ui.pump();
		screen.later(rewarded(DraftFunding::Ended));
		assert_eq!(screen.buttons(&WAYS), [0, 0]);
		screen.press(PUBLISH);
		assert_eq!([screen.shows(WITH), screen.shows(WITHOUT)], [0, 1]);
	}

	/// Where the card with the reward's money is.
	fn river_page() -> Route {
		Action {
			action: "river".into(),
		}
		.into()
	}

	/// It closed after it was funded, and that date is fixed as well. Ending the
	/// reward can't open the action again, so the page asks for another one.
	#[test]
	fn a_funded_reward_whose_action_has_closed_is_ended_and_posted_anew() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Locked));
		publish_too_late(&mut screen);
		let unpublished = "This wasn't published, because its closing date has passed and nobody could earn its reward. End the reward to take your money back, then post a new action with a later date.";
		assert_eq!(screen.shows(unpublished), 1);
		assert_eq!(screen.shows(PASSED), 0);
		assert_eq!(screen.buttons(&["Publish now", PUBLISH]), [0, 1]);
		assert_eq!(screen.buttons(&WAYS), [1, 1]);

		// They belong to that answer, and not to the next question.
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(screen.buttons(&WAYS), [0, 0]);
	}

	/// Publishes the funded draft on the screen once it has closed.
	fn publish_too_late(screen: &mut Screen) {
		screen.settle();
		screen.press(PUBLISH);
		server_answers::<PublishAction>(Err(refused("rewardAfterClosing")));
		screen.press("Publish now");
		screen.settle();
	}

	/// The buttons come between what the page says and the ones it's about.
	#[test]
	fn a_draft_that_closed_for_good_leads_to_its_reward_and_to_a_copy() {
		let copy = CopyAction {
			action: "river".into(),
		};
		for (name, leads) in WAYS.into_iter().zip([river_page(), copy.into()]) {
			let mut screen = Screen::editing(rewarded(DraftFunding::Locked));
			publish_too_late(&mut screen);
			for width in [320.0, 390.0, 1200.0] {
				screen.ui.resize(width, 6000.0).unwrap();
				screen.ui.pump();
				let way = screen.ui.find(&button(name)).unwrap().frame;
				let publish = screen.ui.find(&button(PUBLISH)).unwrap().frame;
				assert!(way.height >= 44.0 && way.x + way.width <= width - 16.0);
				assert!(way.y + way.height <= publish.y, "{name}: {way:?}");
			}
			screen.press(name);
			assert_eq!(screen.navigation.current(), leads);
		}
	}

	/// The same draft once its reward has ended, whether its creator did that or
	/// its payouts ended when it closed.
	#[test]
	fn a_closed_draft_whose_reward_has_ended_is_posted_anew_too() {
		const OVER: &str = "This wasn't published, because its closing date has passed and nobody could do it. Take back any money that's still in escrow, then post a new action with a later date.";
		const CLOSES: &str = "2026-12-26T21:00:00+00:00";
		let draft = |funding| {
			let mut draft = rewarded(funding);
			let terms = draft.schedule.as_mut().unwrap();
			terms.closes_at = Some(CLOSES.into());
			terms.expires_at = Some(CLOSES.into());
			draft
		};
		let clock = |minutes: i64| set_clock(at(CLOSES).timestamp_millis() + minutes * 60_000);
		let publish = |funding, minutes| {
			clock(minutes);
			let mut screen = Screen::editing(draft(funding));
			screen.settle();
			screen.press(PUBLISH);
			screen
		};

		// Until it closes, people can still do it without a reward.
		let mut screen = publish(DraftFunding::Ended, -1);
		assert_eq!([screen.shows(WITHOUT), screen.shows(OVER)], [1, 0]);
		assert_eq!(screen.buttons(&WAYS), [0, 0]);
		let asked = screen.scrolls().into_iter().max();
		// It can close before she answers, and then the server refuses it.
		clock(0);
		screen.press("Publish now");
		screen.settle();
		assert_eq!([screen.shows(CONFIRM), screen.shows(OVER)], [0, 1]);
		assert_eq!(screen.buttons(&WAYS), [1, 1]);
		assert!(screen.scrolls().into_iter().max() > asked);
		assert_eq!(times_sent::<PublishAction>(), 0);

		// The buttons take the place of the one she pressed, at the page's end.
		let screen = publish(DraftFunding::Ended, 0);
		assert_eq!([screen.shows(CONFIRM), screen.shows(OVER)], [0, 1]);
		assert_eq!(screen.buttons(&WAYS), [1, 1]);
		assert_eq!(screen.scrolls().len(), 1);
		assert_eq!(times_sent::<PublishAction>(), 0);

		// The page asked before both dates passed, and she answers after that.
		let mut screen = publish(DraftFunding::Locked, -1);
		assert_eq!(screen.shows(WITH), 1);
		clock(0);
		server_answers::<PublishAction>(Err(refused("poolEnded")));
		screen.press("Publish now");
		screen.settle();
		screen.later(draft(DraftFunding::Ended));
		assert_eq!([screen.shows(CONFIRM), screen.shows(OVER)], [0, 1]);
		assert_eq!(screen.buttons(&WAYS), [1, 1]);
	}

	/// Its date can still change, so that's where the page takes her. A paused
	/// action resumes as it was published.
	#[test]
	fn a_draft_that_closes_before_she_confirms_leads_to_its_date() {
		const CLOSES: &str = "2026-12-26T21:00:00+00:00";
		let closing = |status| {
			let mut draft = action(status);
			draft.schedule.as_mut().unwrap().closes_at = Some(CLOSES.into());
			draft
		};
		let clock = |minutes: i64| set_clock(at(CLOSES).timestamp_millis() + minutes * 60_000);
		clock(-1);
		let mut screen = Screen::editing(closing(DraftStatus::Draft));
		screen.settle();
		screen.press(PUBLISH);
		assert_eq!([screen.shows(CONFIRM), screen.shows(CLOSED)], [1, 0]);
		clock(0);
		server_answers::<PublishAction>(Err(refused("draftClosed")));
		let asked = screen.scrolls().into_iter().max();
		screen.press("Publish now");
		screen.settle();
		assert_eq!([screen.shows(CONFIRM), screen.shows(CLOSED)], [0, 1]);
		assert_eq!(screen.shows("One thing to fix: Closes."), 1);
		assert!(screen.scrolls().into_iter().max() > asked);
		assert_eq!(screen.buttons(&WAYS), [0, 0]);
		assert_eq!(times_sent::<PublishAction>(), 1);

		let mut screen = Screen::editing(closing(DraftStatus::Paused));
		screen.settle();
		screen.press(PUBLISH);
		assert_eq!([screen.shows(CONFIRM), screen.shows(CLOSED)], [1, 0]);
	}

	#[test]
	fn coming_back_from_the_reward_of_a_new_action_finds_that_action() {
		let mut screen = new_form();
		save(&mut screen, 1);
		screen.settle();
		screen.later(rewarded(DraftFunding::Locked));
		publish_too_late(&mut screen);
		screen.press("Your reward");
		assert_eq!(screen.navigation.current(), river_page());
		assert!(screen.navigation.back());
		let own = EditAction {
			action: "river".into(),
		};
		assert_eq!(screen.navigation.current(), own.into());
	}

	/// Presses Fund on the saved draft, and hands back how its wallet answers.
	pub(in crate::editor) fn fund(
		screen: &mut Screen,
	) -> impl FnOnce(Result<Option<String>, StepFault>) + use<> {
		let l10n = L10n::new(&[]);
		screen.settle();
		screen.press(l10n.hub_fund());
		let (action, revision, wallet) = FUNDING.take().expect("a wallet to open");
		assert_eq!((action.as_str(), revision), ("river", 1));
		assert_held(screen);
		assert!(screen.ui.tap(&button(l10n.hub_fund())).is_err());
		wallet
	}

	/// Whether what was read is out of date and was asked for again. A request
	/// can't leave a unit test, so that fails at once.
	pub(in crate::editor) fn asked_again(screen: &Screen) -> bool {
		screen.owner.with(|| {
			let river = GetDraft {
				action_id: "river".into(),
			};
			use_query_client()
				.get_query_state(&query_scope::<GetDraft>(), &river.into())
				.is_some_and(|state| state.meta.is_invalidated && state.error.is_some())
		})
	}

	pub(in crate::editor) fn assert_held(screen: &mut Screen) {
		let l10n = L10n::new(&[]);
		let why = [l10n.editor_reward_locked(), l10n.editor_reward_waiting()];
		assert_eq!(why.map(|why| screen.shows(why)).iter().sum::<usize>(), 1);
		assert!(screen.ui.tap(&button(SAVE)).is_err());
		for label in [
			l10n.editor_title_label(),
			l10n.editor_description_label(),
			l10n.editor_place_pin(),
			l10n.editor_proof_title_label(),
			l10n.editor_max_completions_label(),
			l10n.editor_reward_amount_label(),
			l10n.editor_reward_max_payouts_label(),
		] {
			let field = Finder::aria_role(Role::TextBox, label);
			assert!(screen.ui.enter_text(&field, "1").is_err(), "{label}");
		}
	}

	pub(in crate::editor) fn server_says(screen: &mut Screen, funding: DraftFunding) {
		std::thread::sleep(std::time::Duration::from_millis(2));
		screen.answer(rewarded(funding));
	}

	#[test]
	fn a_funding_the_server_never_prepared_leaves_the_draft_editable() {
		let l10n = L10n::new(&[]);
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Err(StepFault::Unsent(LinkFault::Failed)));
		screen.ui.pump();
		// Only the server knows whether it prepared anything.
		assert!(asked_again(&screen));
		assert_held(&mut screen);

		server_says(&mut screen, DraftFunding::Editable);
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 0);
		screen.ui.find(&button(l10n.hub_fund())).unwrap();
		screen.ui.enter_text(&title, "Film the river").unwrap();
		screen.press(SAVE);
		assert!(FUNDING.take().is_none());
	}

	#[test]
	fn an_unfinished_funding_fixes_the_terms_and_can_be_tried_again() {
		// The wallet sent nothing, but the server waits for funding all the same.
		for fault in [
			LinkFault::Cancelled,
			LinkFault::TimedOut,
			LinkFault::WrongAccount,
			LinkFault::Unavailable,
			LinkFault::Invalid,
			LinkFault::Failed,
		] {
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(Err(StepFault::Unsent(fault)));
			screen.ui.pump();
			assert!(asked_again(&screen), "{fault:?}");
			assert_held(&mut screen);

			server_says(&mut screen, DraftFunding::AwaitingFunding);
			assert_held(&mut screen);
			fund(&mut screen)(Ok(None));
			screen.ui.pump();
			assert_eq!(screen.shows(L10n::new(&[]).escrow_checking()), 1);
		}
	}

	#[test]
	fn funding_can_be_tried_again_while_the_server_is_out_of_reach() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Err(StepFault::Unsent(LinkFault::Cancelled)));
		// Calls can't leave a unit test, so asking again fails here.
		screen.settle();
		assert_held(&mut screen);
		drop(fund(&mut screen));
	}

	#[test]
	fn a_phone_without_a_wallet_adapter_changes_nothing() {
		let l10n = L10n::new(&[]);
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Err(StepFault::Unsent(LinkFault::Unsupported)));
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.funding_needs_wallet()), 1);
		screen.ui.enter_text(&title, "Film the river").unwrap();
		server_says(&mut screen, DraftFunding::Editable);
		let typed = screen.ui.find(&title).unwrap().props.value.clone();
		assert_eq!(typed.as_deref(), Some("Film the river"));
	}

	#[test]
	fn a_wallet_that_answers_after_the_editor_closed_holds_only_its_own_draft() {
		let l10n = L10n::new(&[]);
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let open = |screen: &mut Screen, action: &str| {
			let action = action.into();
			screen.navigation.navigate(EditAction { action });
			screen.ui.pump();
		};
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		let wallet = fund(&mut screen);
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<GetDraft>(),
				GetDraft {
					action_id: "lake".into(),
				}
				.into(),
				DraftInput {
					id: Some("lake".into()),
					..rewarded(DraftFunding::Editable)
				},
			);
		});
		open(&mut screen, "lake");
		screen.ui.enter_text(&title, "Film the lake").unwrap();

		wallet(Err(StepFault::Unsent(LinkFault::Cancelled)));
		screen.settle();
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 0);
		assert_eq!(screen.shows(l10n.funding_wallet_cancelled()), 0);
		let typed = screen.ui.find(&title).unwrap().props.value.clone();
		assert_eq!(typed.as_deref(), Some("Film the lake"));

		// What was read before the wallet opened is out of date by now.
		open(&mut screen, "river");
		assert!(asked_again(&screen));
		assert_held(&mut screen);
		server_says(&mut screen, DraftFunding::AwaitingFunding);
		assert_held(&mut screen);
		assert_eq!(screen.shows(l10n.escrow_checking()), 1);
	}

	pub(in crate::editor) const CHANGED: &str = "This draft was changed somewhere else";
	pub(in crate::editor) const LOAD: &str = "Load the newer version";
	pub(in crate::editor) const NEWER: &str =
		"This draft was changed somewhere else. You're looking at the newer version now.";

	/// What somebody saved or published on another device.
	pub(in crate::editor) fn elsewhere(status: DraftStatus) -> DraftInput {
		DraftInput {
			revision: Some(2),
			title: "Photograph the river at noon".into(),
			..action(status)
		}
	}

	impl Screen {
		pub fn title(&self) -> String {
			let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
			let value = self.ui.find(&title).unwrap().props.value.clone();
			value.unwrap_or_default()
		}

		pub fn type_title(&mut self, text: &str) {
			let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
			self.ui.enter_text(&title, text).unwrap();
			self.ui.pump();
		}

		/// Whether what the app knows of the draft is out of date, and the page is
		/// asking the server for it.
		fn is_reading_again(&self) -> bool {
			let read = GetDraft {
				action_id: "river".into(),
			};
			self.owner.with(|| {
				use_query_client()
					.get_query_state(&query_scope::<GetDraft>(), &read.into())
					.is_some_and(|draft| {
						draft.meta.is_invalidated && draft.fetch_status == FetchStatus::Fetching
					})
			})
		}

		/// The server's next answer about the action, some time after the last.
		pub fn later(&mut self, draft: DraftInput) {
			std::thread::sleep(std::time::Duration::from_millis(2));
			self.answer(draft);
		}
	}

	#[test]
	fn a_form_left_open_keeps_its_text_when_the_phone_confirmed_an_edit_meanwhile() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title("Film the river");
		server_answers::<SaveAction>(Err(refused("revisionConflict")));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(sent::<SaveAction>().draft.revision, Some(1));
		assert_eq!(screen.shows(CHANGED), 1);
		let buttons = screen.buttons(&[SAVE, PREVIEW, PUBLISH, LOAD]);
		assert_eq!(buttons, [0, 0, 0, 1]);
		assert_eq!(screen.title(), "Film the river");

		// Reading the newer version replaces nothing by itself.
		screen.later(elsewhere(DraftStatus::Draft));
		assert_eq!(screen.shows(CHANGED), 1);
		screen.type_title("Film the river twice");
		assert_eq!(screen.title(), "Film the river twice");

		screen.press(LOAD);
		assert_eq!(screen.shows("Opening your action…"), 1);
		// Calls can't leave a unit test, so this one fails and can be repeated.
		screen.settle();
		screen.press("Try again");
		screen.later(elsewhere(DraftStatus::Draft));
		assert_eq!(screen.title(), "Photograph the river at noon");
		assert_eq!(screen.shows(CHANGED), 0);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, LOAD]), [1, 1, 0]);

		screen.type_title("Film the river at noon");
		screen.press(SAVE);
		screen.settle();
		assert_eq!(sent::<SaveAction>().draft.revision, Some(2));
	}

	#[test]
	fn a_form_goes_on_from_the_version_it_just_saved() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		for (revision, title) in [(1, "Film the river"), (2, "Film the bridge")] {
			screen.type_title(title);
			server_answers::<SaveAction>(Ok(DraftSaved {
				id: "river".into(),
				revision: revision + 1,
			}));
			screen.press(SAVE);
			screen.settle();
			assert_eq!(sent::<SaveAction>().draft.revision, Some(revision));
			assert_eq!(screen.shows("Draft saved."), 1);
			// Its own version is no news, whatever has been typed since.
			screen.type_title("Something else");
			screen.later(DraftInput {
				revision: Some(revision + 1),
				title: title.into(),
				..action(DraftStatus::Draft)
			});
			assert_eq!(screen.title(), "Something else");
			assert_eq!(screen.shows(CHANGED) + screen.shows(NEWER), 0);
		}
		screen.type_title("Film the bridge");
		screen.press(PUBLISH);
		screen.press("Publish now");
		screen.settle();
		assert_eq!(sent::<PublishAction>().revision, 3);
	}

	const SAVED: &str = "Draft saved.";

	/// Saves the form as `revision`, once the screen settles.
	fn save(screen: &mut Screen, revision: i64) {
		save_as(screen, "river", revision);
	}

	fn save_as(screen: &mut Screen, id: &str, revision: i64) {
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: id.into(),
			revision,
		}));
		screen.press(SAVE);
	}

	/// The server also stores the save that follows.
	fn save_answered(revision: i64) {
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision,
		}));
	}

	#[test]
	fn a_draft_is_called_saved_only_until_the_form_is_edited() {
		let l10n = L10n::new(&[]);
		let (text, title) = (Role::TextBox, l10n.editor_title_label());
		for (role, label, typed) in [
			(text, title, "Film the river"),
			// Without a title it couldn't even be saved.
			(text, title, ""),
			(text, l10n.editor_proof_title_label(), "The bank"),
			(text, l10n.editor_max_completions_label(), "20"),
			(Role::Checkbox, l10n.do_proof_video(), ""),
			(Role::Button, l10n.editor_daily(), ""),
		] {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			save(&mut screen, 2);
			screen.settle();
			assert_eq!(screen.shows(SAVED), 1, "{label}");

			let field = Finder::aria_role(role, label);
			if role == text {
				screen.ui.enter_text(&field, typed).unwrap();
			} else {
				screen.ui.tap(&field).unwrap();
			}
			screen.ui.pump();
			assert_eq!(screen.shows(SAVED), 0, "{label} {typed:?}");
			// The line is read out, so undoing the edit doesn't repeat it.
			screen.type_title("Photograph the river");
			assert_eq!(screen.shows(SAVED), 0, "{label} {typed:?}");
		}
	}

	#[test]
	fn what_is_typed_while_a_save_is_on_its_way_is_not_called_saved() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		save(&mut screen, 2);
		screen.type_title("Film the river");
		screen.settle();
		let sent = sent::<SaveAction>().draft;
		assert_eq!(sent.title, "Photograph the river");
		assert_eq!(screen.shows(SAVED), 0);

		// The next visit goes on with the same form and the same save.
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.ui.pump();
		save(&mut screen, 3);
		screen.settle();
		assert_eq!(screen.shows(SAVED), 1);
		screen.type_title("Film the river twice");
		assert_eq!(screen.shows(SAVED), 0);
	}

	#[test]
	fn an_untouched_form_follows_the_newer_version_and_says_so() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		// She was asked about the version that has just been replaced.
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		screen.later(elsewhere(DraftStatus::Draft));
		assert_eq!(screen.title(), "Photograph the river at noon");
		assert_eq!(screen.shows(NEWER), 1);
		assert_eq!(screen.buttons(&["Publish now", SAVE, LOAD]), [0, 1, 0]);

		// A page that has turned into a live action explains itself.
		screen.later(DraftInput {
			revision: Some(3),
			..elsewhere(DraftStatus::Live)
		});
		assert_eq!(screen.shows(NEWER), 0);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 0, 1, 1]);
	}

	#[test]
	fn a_draft_changed_elsewhere_is_not_published_as_it_was() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.press(PUBLISH);
		server_answers::<PublishAction>(Err(refused("revisionConflict")));
		screen.press("Publish now");
		screen.settle();
		assert_eq!(sent::<PublishAction>().revision, 1);
		assert_eq!(
			screen.shows("This draft was changed somewhere else, so it wasn't published."),
			1
		);
		assert_eq!(screen.buttons(&["Publish now", SAVE, PUBLISH]), [0, 1, 1]);
		assert!(asked_again(&screen));

		screen.later(elsewhere(DraftStatus::Draft));
		assert_eq!(screen.title(), "Photograph the river at noon");
		assert_eq!(screen.shows(NEWER), 1);
	}

	#[test]
	fn a_later_answer_never_replaces_what_is_typed() {
		// Published or funded on another device, so no save can succeed.
		for later in [
			elsewhere(DraftStatus::Live),
			rewarded(DraftFunding::AwaitingFunding),
		] {
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			screen.type_title("Film the river");
			screen.later(rewarded(DraftFunding::Editable));
			assert_eq!(screen.title(), "Film the river");
			assert_eq!(screen.buttons(&[SAVE, PUBLISH, LOAD]), [1, 1, 0]);

			screen.later(later.clone());
			assert_eq!(screen.title(), "Film the river");
			assert_eq!(screen.buttons(&[SAVE, PUBLISH, LOAD]), [0, 0, 1]);

			screen.press(LOAD);
			screen.later(later.clone());
			assert_eq!(screen.title(), later.title);
			assert_eq!(screen.shows(CHANGED), 0);
		}
		// The page hadn't heard of it yet, and the server refuses the save.
		let mut screen = Screen::editing(elsewhere(DraftStatus::Draft));
		screen.settle();
		screen.type_title("Film the river");
		server_answers::<SaveAction>(Err(refused("rewardTermsLocked")));
		screen.press(SAVE);
		screen.settle();
		assert_eq!(screen.shows(CHANGED), 1);
		assert_eq!(screen.title(), "Film the river");
	}

	#[test]
	fn what_the_buttons_said_goes_when_the_action_moved_on_elsewhere() {
		let l10n = L10n::new(&[]);
		for later in [
			elsewhere(DraftStatus::Live),
			rewarded(DraftFunding::AwaitingFunding),
			rewarded(DraftFunding::Locked),
		] {
			let mut screen = changed();
			lose_the_answer(&mut screen);
			// It can still be saved, so that's still what to do.
			screen.later(action(DraftStatus::Draft));
			assert_eq!([screen.shows(CHANGED), screen.shows(FAILED)], [0, 1]);

			screen.later(later.clone());
			assert_eq!([screen.shows(CHANGED), screen.shows(FAILED)], [1, 0]);

			// The form still answers a tap, whenever the action is read again.
			let app = Finder::aria_role(Role::Checkbox, l10n.do_proof_app());
			screen.ui.tap(&app).unwrap();
			screen.later(later);
			assert_eq!(screen.shows(CHANGED), 1);
			assert_eq!(screen.shows(l10n.editor_proof_app_only()), 1);
			assert_eq!(screen.title(), "Film the river");
		}
	}

	#[test]
	fn a_page_opened_again_still_has_the_text_that_was_refused() {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title("Film the river");
		server_answers::<SaveAction>(Err(refused("revisionConflict")));
		screen.press(SAVE);
		screen.settle();
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.navigation.navigate(EditAction {
			action: "river".into(),
		});
		screen.ui.pump();
		screen.later(elsewhere(DraftStatus::Draft));
		assert_eq!(screen.title(), "Film the river");
		assert_eq!(screen.shows(CHANGED), 1);
	}

	#[test]
	fn the_view_link_opens_the_participants_page() {
		let mut screen = Screen::editing(action(DraftStatus::Live));
		screen.press(VIEW);
		assert_eq!(
			screen.navigation.current(),
			Action {
				action: "river".into()
			}
			.into()
		);
	}

	#[test]
	fn a_new_action_stays_open_once_live_and_the_next_one_starts_blank() {
		let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
		let mut screen = Screen::open(Route::NewAction);
		screen
			.ui
			.enter_text(&title, "Photograph the river")
			.unwrap();
		// What saving and publishing leave behind.
		screen.owner.with(|| {
			remember("editor.new.0.revision", || None::<i64>).set(Some(2));
			remember("editor.new.0.saved", || None::<String>).set(Some("river".into()));
			remember("editor.new.0.status", DraftStatus::default).set(DraftStatus::Live);
		});
		screen.ui.pump();
		assert_eq!(screen.shows("Photograph the river is live."), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 0, 1, 1]);

		screen.press(VIEW);
		assert!(screen.navigation.back());
		let own_editor = EditAction {
			action: "river".into(),
		};
		assert_eq!(screen.navigation.current(), own_editor.into());

		screen.ui.pump();
		screen.post_an_action();
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [1, 1, 0, 0]);
		let blank = screen.ui.find(&title).unwrap().props.value.clone();
		assert_eq!(blank.unwrap_or_default(), "");
	}

	#[test]
	fn a_confirmation_holds_the_whole_new_form_still() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::open(Route::NewAction);
		let starter = button(l10n.editor_templates_heading());
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let top = screen.ui.find(&title).unwrap().frame.y;
		screen.owner.with(|| {
			remember("editor.new.0.confirming", || false).set(true);
		});
		screen.ui.pump();
		assert_eq!(screen.buttons(&["Publish now", SAVE]), [1, 0]);
		assert_eq!(screen.ui.find(&title).unwrap().frame.y, top);
		assert!(screen.ui.tap(&starter).is_err());
		assert!(screen.ui.enter_text(&title, "1").is_err());
	}

	#[test]
	fn a_refusal_only_mentions_funding_when_there_is_a_reward() {
		let l10n = L10n::new(&[]);
		let says = |code, rewarded| refusal(code, rewarded, &l10n);
		assert_eq!(says("rewardTermsLocked", false), Some(READ_ONLY));
		assert_eq!(
			says("rewardTermsLocked", true),
			Some(l10n.editor_reward_locked())
		);
		assert_eq!(
			says("actionNotPublished", false),
			Some("This action isn't live, so there's nothing to pause or restart.")
		);
		assert_eq!(
			says("safetyHold", false),
			Some("We've hidden this action for safety, so it can't go live. Its page says why.")
		);
		assert_eq!(says("somethingElse", false), None);
	}

	#[test]
	fn nothing_can_be_edited_before_the_action_arrives() {
		let route = EditAction {
			action: "river".into(),
		};
		let mut screen = Screen::open(route.into());
		assert_eq!(screen.shows("Opening your action…"), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 0, 0, 0]);
		screen.settle();
		assert_eq!(screen.shows("We couldn't open this action"), 1);
		assert_eq!(screen.buttons(&[SAVE, "Try again"]), [0, 1]);
	}

	/// What the app knows of the river's page from before.
	fn knows_the_page(screen: &Screen, title: &str) {
		screen.owner.with(|| {
			let page = GetAction {
				action_id: "river".into(),
			};
			let known = ActionDetail {
				id: "river".into(),
				title: title.into(),
				..any_action()
			};
			use_query_client().set_query_data(&query_scope::<GetAction>(), page.into(), known);
		});
	}

	/// The river's draft with other words than the ones that are stored.
	fn changed() -> Screen {
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.type_title(FILM);
		screen
	}

	/// The buttons that save the draft before they go on.
	const SAVES_FIRST: [&str; 2] = [PREVIEW, PUBLISH];

	/// Presses one of them, and the server takes a second to answer the save.
	fn press_slowly(screen: &mut Screen, pressed: &str, answer: Result<DraftSaved, FnError>) {
		server_answers_late::<SaveAction>(answer);
		screen.press(pressed);
		screen.settle();
	}

	/// Whether the one that was `pressed` went on: Preview to the page, or Publish to
	/// its question.
	fn went_on(screen: &Screen, pressed: &str) -> bool {
		let opens = screen.navigation.current() == river_page();
		let asks = screen.buttons(&["Publish now"]) == [1];
		let is_preview = pressed == PREVIEW;
		assert!(!(if is_preview { asks } else { opens }), "{pressed}");
		if is_preview { opens } else { asks }
	}

	fn stored_as(revision: i64) -> Result<DraftSaved, FnError> {
		Ok(DraftSaved {
			id: "river".into(),
			revision,
		})
	}

	#[test]
	fn a_press_on_a_draft_that_is_saved_goes_on_at_once() {
		for pressed in SAVES_FIRST {
			// The space wouldn't be stored.
			for typed in [None, Some("Photograph the river ")] {
				let mut screen = Screen::editing(action(DraftStatus::Draft));
				screen.settle();
				if let Some(typed) = typed {
					screen.type_title(typed);
				}
				screen.press(pressed);
				assert!(went_on(&screen, pressed));
				screen.settle();
				assert_eq!(times_sent::<SaveAction>(), 0);
				if pressed == PREVIEW {
					screen.back();
				} else {
					screen.press("Cancel");
				}
				assert_eq!(screen.navigation.current(), river_editor());
				assert_eq!(screen.title(), typed.unwrap_or(PHOTO));
			}
		}
	}

	#[test]
	fn a_draft_is_saved_before_its_page_shows() {
		for (mut screen, save) in [(new_form(), first(PHOTO)), (changed(), edit(FILM, 1))] {
			let (before, form) = (saves().len(), screen.navigation.current());
			save_answered(2);
			screen.press(PREVIEW);
			assert_eq!(screen.navigation.current(), form);
			screen.settle();
			assert_eq!(saves()[before..], [save]);
			assert_eq!(screen.navigation.current(), river_page());

			// Back leads to the draft that was saved, and nowhere twice.
			screen.back();
			assert_eq!(screen.navigation.current(), river_editor());
			assert_eq!(screen.shows("Edit action"), 1);
			// It's what's stored now, so it shows without another save.
			screen.press(PREVIEW);
			assert_eq!(screen.navigation.current(), river_page());
			assert_eq!(saves().len(), before + 1);
			screen.back();
			screen.back();
			assert_eq!(screen.navigation.current(), Route::Create);
		}
	}

	/// A page that's known already shows while the server is asked again, and stays
	/// when that fails. So it would show an older version and not say so.
	#[test]
	fn a_page_from_before_the_last_change_never_shows() {
		let after_a_save = || {
			let screen = changed();
			save_answered(2);
			screen
		};
		let after_a_change_elsewhere = || {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			screen.later(elsewhere(DraftStatus::Draft));
			screen
		};
		let in_the_list = || {
			let mut screen = Screen::editing(elsewhere(DraftStatus::Draft));
			screen.list("river", DraftStatus::Draft);
			screen.navigation.navigate(Route::Create);
			screen.ui.pump();
			screen
		};
		let screens = [after_a_save(), after_a_change_elsewhere(), in_the_list()];
		for (index, mut screen) in screens.into_iter().enumerate() {
			knows_the_page(&screen, "Photograph the pond");
			screen.press(PREVIEW);
			screen.settle();
			// The form opens the page while it's drawn, so that shows a draw later.
			screen.ui.pump();
			assert_eq!(screen.navigation.current(), river_page(), "{index}");
			for gone in ["Edit action", "Your actions", "Photograph the pond"] {
				assert_eq!(screen.shows(gone), 0, "{index} {gone}");
			}
		}
	}

	/// The page would throw away what the phone finds, and what goes live would be
	/// without it.
	#[test]
	fn a_press_does_not_go_on_while_the_phone_looks_for_the_place() {
		for pressed in SAVES_FIRST {
			set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let mut screen = changed();
			press_slowly(&mut screen, pressed, stored_as(2));
			screen.owner.with(|| {
				let store = use_context::<Store>().expect("a form");
				locates(&store, "editor.river");
			});
			screen.ui.pump();
			advance(Duration::from_secs(1));
			screen.ui.pump();
			screen.settle();
			assert_eq!(screen.shows(SAVED), 1, "{pressed}");
			assert!(!went_on(&screen, pressed));
			assert!(screen.ui.tap(&button(pressed)).is_err(), "it still looks");
		}
	}

	/// Another version would take the place of what the phone finds.
	#[test]
	fn a_newer_version_waits_while_the_phone_looks_for_the_place() {
		for pressed in [SAVE, PREVIEW, PUBLISH] {
			set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let mut screen = changed();
			if pressed == SAVE {
				save(&mut screen, 2);
				screen.settle();
			} else {
				press_slowly(&mut screen, pressed, stored_as(2));
			}
			screen.owner.with(|| {
				let store = use_context::<Store>().expect("a form");
				locates(&store, "editor.river");
			});
			screen.ui.pump();
			advance(Duration::from_millis(1));
			screen.answer(DraftInput {
				revision: Some(3),
				..elsewhere(DraftStatus::Draft)
			});
			advance(Duration::from_secs(1));
			screen.ui.pump();
			screen.settle();
			assert_eq!(screen.title(), FILM, "{pressed}");
			assert!(!went_on(&screen, pressed));
			assert!(screen.ui.tap(&button(pressed)).is_err(), "it still looks");
		}
	}

	/// Nothing else happens after the save, so the form has to ask for that draw.
	/// And it's drawn with every step of the press and of the answer before that,
	/// when the page would still show what was stored earlier.
	#[test]
	fn a_browser_goes_on_by_itself_once_the_draft_is_saved() {
		for (pressed, shows) in [
			(PREVIEW, "Opening the action…"),
			(PUBLISH, "Publish “Film the river”?"),
		] {
			set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let page = EditAction {
				action: "river".into(),
			};
			let draft = action(DraftStatus::Draft);
			let (mut ui, _) = browser_of(page.into(), &query_scope::<GetDraft>(), draft, |_| {});
			let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
			ui.enter_text(&title, FILM).unwrap();
			let before = saves().len();
			server_answers_late::<SaveAction>(stored_as(2));
			ui.tap(&button(pressed)).unwrap();
			settle();
			ui.pump();
			assert!(!ui.semantics().contains(shows), "{pressed}: too early");
			assert_eq!(ui.find_all(&title).len(), 1);
			advance(Duration::from_secs(1));
			ui.pump();
			assert_eq!(saves()[before..], [edit(FILM, 1)]);
			let shown = ui.semantics();
			assert!(shown.contains(shows), "{shown}");
			let is_open = usize::from(pressed == PUBLISH);
			assert_eq!(ui.find_all(&title).len(), is_open, "{pressed}");
			if pressed == PUBLISH {
				let question = ui.find(&Finder::text(shows)).unwrap();
				assert!(question.props.focus_request.is_some());
			}
		}
	}

	/// Its first save gives the form another address on the way, and a draw while the
	/// answer is taken in must not send another.
	#[test]
	fn a_browser_saves_a_new_action_once_before_it_goes_on() {
		let fund_first = L10n::new(&[]).editor_fund_first();
		for (amount, says) in [("", CONFIRM), ("1.25", fund_first)] {
			set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let draft = action(DraftStatus::Draft);
			let server = query_scope::<GetDraft>();
			let (mut ui, _) = browser_of(Route::NewAction, &server, draft, |_| {});
			fill_in(&mut ui, amount);
			let before = saves().len();
			server_answers_late::<SaveAction>(stored_as(1));
			ui.tap(&button(PUBLISH)).unwrap();
			settle();
			ui.pump();
			assert_eq!(ui.find_all(&Finder::text(says)).len(), 0, "too early");
			for _ in 0..5 {
				advance(Duration::from_secs(1));
				ui.pump();
				assert_eq!(ui.find_all(&Finder::text(says)).len(), 1, "{says}");
			}
			assert_eq!(saves()[before..], [first(PHOTO)]);
			assert_eq!(ui.find_all(&Finder::text("Edit action")).len(), 1);
		}
		assert_eq!(times_sent::<PublishAction>(), 0);
	}

	/// It says the same as after a press on Save, and the focus goes to the same
	/// place.
	#[test]
	fn a_save_that_does_not_go_through_leaves_her_on_the_form() {
		let l10n = L10n::new(&[]);
		let refuses = |code: &str| Some(FnError::Invalid(code.into()));
		for (title, answer, says) in [
			("", None, "One thing to fix: Title."),
			(FILM, Some(FnError::Network("offline".into())), FAILED),
			(FILM, refuses("invalidRequest"), INVALID),
			(FILM, refuses("unsafeText"), l10n.error_action_unsafe_text()),
			(
				FILM,
				refuses("invalidProofRule"),
				"One thing to fix: Proof.",
			),
			(FILM, Some(refused("revisionConflict")), CHANGED),
		] {
			let [saved, previewed, published] = [SAVE, PREVIEW, PUBLISH].map(|pressed| {
				let mut screen = changed();
				screen.type_title(title);
				let (sent, focus) = (saves().len(), screen.focus());
				if let Some(answer) = answer.clone() {
					server_answers::<SaveAction>(Err(answer));
				}
				screen.press(pressed);
				screen.settle();
				assert_eq!(saves().len() - sent, usize::from(answer.is_some()));
				assert!(!went_on(&screen, pressed), "{says}");
				assert_eq!(screen.shows(says), 1, "{says}\n{}", screen.ui.semantics());
				(screen.ui.semantics(), screen.focus() > focus)
			});
			assert_eq!(saved, previewed, "{says}");
			assert_eq!(saved, published, "{says}");
		}
	}

	/// How to fund a reward comes above the buttons once it's saved, and the question
	/// is taller than they are. So the page follows, unless she has gone on.
	#[test]
	fn what_a_press_comes_to_is_in_sight() {
		for pressed in [SAVE, PUBLISH] {
			for types in [false, true] {
				let draft = payable();
				let mut screen = Screen::editing(draft);
				screen.settle();
				screen.type_title(FILM);
				press_slowly(&mut screen, pressed, stored_as(2));
				assert!(screen.scrolls().is_empty());
				if types {
					screen.type_title("Film the river twice");
				}
				advance(Duration::from_secs(1));
				screen.ui.pump();
				assert_eq!(screen.scrolls().is_empty(), types, "{pressed}");
			}
		}
		// A browser stops scrolling to the question once the focus is on it.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.press(PUBLISH);
		let asked = screen.scrolls();
		assert_eq!(asked.len(), 1);
		screen.gets_the_focus();
		let again = screen.scrolls();
		assert!(again.len() == 1 && again > asked);
	}

	/// Whoever has left the form finds it at its top again, as on any other visit.
	#[test]
	fn a_save_answered_after_she_left_does_not_scroll_her_later() {
		for pressed in [SAVE, PREVIEW, PUBLISH] {
			for leaves in [true, false] {
				let mut screen = Screen::editing(payable());
				screen.settle();
				screen.type_title(FILM);
				press_slowly(&mut screen, pressed, stored_as(2));
				if leaves {
					screen.navigation.navigate(Route::Create);
					screen.ui.pump();
				}
				advance(Duration::from_secs(1));
				screen.ui.pump();
				if !leaves {
					// Preview leaves by itself.
					let asked = !screen.scrolls().is_empty();
					assert_eq!(asked, pressed != PREVIEW, "{pressed}");
					continue;
				}
				screen.back();
				screen.settle();
				assert_eq!(screen.title(), FILM);
				assert!(screen.scrolls().is_empty(), "{pressed}");
			}
		}
		let mut screen = Screen::editing(payable());
		screen.settle();
		screen.type_title(FILM);
		save_answered(2);
		screen.press(PREVIEW);
		screen.settle();
		assert!(went_on(&screen, PREVIEW));
		screen.back();
		assert!(screen.scrolls().is_empty());
	}

	/// Without a connection a save can take hours, and its dates pass meanwhile.
	#[test]
	fn a_draft_that_closes_while_it_is_saved_leads_to_its_date() {
		const CLOSES: &str = "2026-12-26T22:00:00+00:00";
		let l10n = L10n::new(&[]);
		for (amount, says) in [("", CLOSED), ("1.25", PASSED)] {
			let mut draft = payable();
			draft.reward_amount = amount.into();
			draft.schedule.as_mut().unwrap().closes_at = Some(CLOSES.into());
			for passes in [false, true] {
				let mut screen = Screen::editing(draft.clone());
				screen.settle();
				screen.type_title(FILM);
				let before = saves().len();
				press_slowly(&mut screen, PUBLISH, stored_as(2));
				set_clock(at(CLOSES).timestamp_millis() - i64::from(!passes) * 60_000);
				advance(Duration::from_secs(1));
				screen.ui.pump();
				assert_eq!(saves().len(), before + 1);
				let shown = [says, "One thing to fix: Closes."].map(|text| screen.shows(text));
				assert_eq!(shown, [usize::from(passes); 2], "{amount}");
				let asks = !passes && amount.is_empty();
				assert_eq!(went_on(&screen, PUBLISH), asks, "{amount}");
				let funds = !passes && !amount.is_empty();
				let fund = screen.shows(l10n.editor_fund_first());
				assert_eq!(fund, usize::from(funds), "{amount}");
				assert_eq!(screen.shows(SAVED), 0);
				if passes {
					// It was saved, and its date can still change.
					assert_eq!(screen.buttons(&[SAVE, PUBLISH]), [1, 1]);
					assert!(!screen.scrolls().is_empty());
				}
			}
		}
		// One that has closed by then isn't saved first.
		let mut draft = action(DraftStatus::Draft);
		draft.schedule.as_mut().unwrap().closes_at = Some(CLOSES.into());
		let mut screen = Screen::editing(draft);
		screen.settle();
		screen.type_title(FILM);
		let before = saves().len();
		screen.press(PUBLISH);
		screen.settle();
		assert_eq!((screen.shows(CLOSED), saves().len()), (1, before));
		assert_eq!(times_sent::<PublishAction>(), 0);
	}

	/// What goes live is what's stored, so the page only asks while it shows that.
	#[test]
	fn a_changed_form_is_never_published_as_it_was() {
		let daily = L10n::new(&[]).editor_daily();
		for changes in ["Photo", daily] {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			let focus = screen.focus();
			// A phone can hand over both before the form is drawn again.
			screen.press_at_once(&[PUBLISH, changes]);
			assert!(!went_on(&screen, PUBLISH), "{changes}");
			assert_eq!(screen.buttons(&[SAVE, PUBLISH]), [1, 1]);
			assert_eq!((screen.focus(), screen.scrolls()), (focus, Vec::new()));
			screen.settle();
			assert!(!went_on(&screen, PUBLISH), "{changes}");
		}
		assert!(saves().is_empty());

		// Nothing on the page can change while it asks. If anything does, the answer
		// was about something else.
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.settle();
		screen.press(PUBLISH);
		screen.owner.with(|| {
			remember("editor.river.title", String::new).set(FILM.into());
		});
		screen.press_twice("Publish now");
		screen.settle();
		assert_eq!(screen.title(), FILM);
		assert_eq!([screen.shows(CONFIRM), screen.shows(FAILED)], [0, 0]);
		assert_eq!(times_sent::<PublishAction>(), 0);
		save_answered(2);
		screen.press(PUBLISH);
		screen.settle();
		screen.press("Publish now");
		screen.settle();
		assert_eq!(saves(), [edit(FILM, 1)]);
		assert_eq!(sent::<PublishAction>().revision, 2);
	}

	/// A phone can hand over the press and the answer to a read before the form is
	/// drawn again.
	#[test]
	fn publish_asks_nothing_about_what_went_live_elsewhere() {
		for (status, asks) in [
			(DraftStatus::Live, false),
			(DraftStatus::Paused, false),
			// The form shows this version by the time it asks.
			(DraftStatus::Draft, true),
		] {
			let mut screen = Screen::editing(action(DraftStatus::Draft));
			screen.settle();
			screen.answer_before_the_page_redraws(DraftInput {
				revision: Some(2),
				..action(status)
			});
			screen.press_at_once(&[PUBLISH]);
			assert_eq!(went_on(&screen, PUBLISH), asks, "{status:?}");
			screen.settle();
			assert_eq!(went_on(&screen, PUBLISH), asks, "{status:?}");
		}
	}

	#[test]
	fn pressing_twice_saves_once() {
		for pressed in SAVES_FIRST {
			let mut screen = changed();
			let before = saves().len();
			save_answered(2);
			screen.press_twice(pressed);
			screen.settle();
			assert_eq!(saves()[before..], [edit(FILM, 1)]);
			assert!(went_on(&screen, pressed));
		}
	}

	/// The page would open over what she's doing by then, and the question would take
	/// the form out of her hands.
	#[test]
	fn a_press_does_not_go_on_once_she_is_doing_something_else() {
		type Meanwhile = fn(&mut Screen);
		let l10n = L10n::new(&[]);
		let types: Meanwhile = |screen| screen.type_title("Film the river twice");
		// It wouldn't be stored, but it's typed.
		let types_a_space: Meanwhile = |screen| screen.type_title("Film the river ");
		// Nothing has changed by the time the save is answered.
		let types_and_undoes: Meanwhile = |screen| {
			let had = screen.title();
			screen.type_title("Film the river twice");
			screen.type_title(&had);
		};
		let chooses: Meanwhile = |screen| {
			let daily = L10n::new(&[]).editor_daily();
			screen.press(daily);
		};
		let leaves: Meanwhile = |screen| {
			screen.navigation.navigate(Route::Create);
			screen.ui.pump();
		};
		let leaves_and_returns: Meanwhile = |screen| {
			screen.navigation.navigate(Route::Create);
			screen.ui.pump();
			screen.back();
		};
		let signs_out: Meanwhile = Screen::sign_out;
		let switches: Meanwhile = Screen::switch_account;
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		for (index, meanwhile) in [
			types,
			types_a_space,
			types_and_undoes,
			chooses,
			leaves,
			leaves_and_returns,
			signs_out,
			switches,
		]
		.into_iter()
		.enumerate()
		{
			for (pressed, mut screen) in SAVES_FIRST
				.into_iter()
				.flat_map(|pressed| [(pressed, new_form_for("")), (pressed, changed())])
			{
				let (had, before) = (screen.title(), saves().len());
				press_slowly(&mut screen, pressed, stored_as(2));
				meanwhile(&mut screen);
				let at = screen.navigation.current();
				advance(Duration::from_secs(1));
				screen.ui.pump();
				screen.settle();
				// A first save gives the form its own address, and that's all.
				let stays = [at.clone(), river_editor()];
				let now = screen.navigation.current();
				assert!(stays.contains(&now), "{index}: {now:?}");
				if at == Route::Create {
					assert_eq!(now, at, "{index}");
					screen.back();
				}
				assert!(!went_on(&screen, pressed), "{index}");
				// Nor does it go on when she's back at what she had, or comes back.
				if screen.shows(l10n.editor_title_label()) == 1 {
					screen.type_title(&had);
					screen.settle();
				}
				assert!(!went_on(&screen, pressed), "{index}");
				assert_eq!(saves().len(), before + 1, "{index}");
			}
		}
	}

	/// Another version is stored by the time her save is answered. The form says so,
	/// or shows it when she has let go of her own words.
	#[test]
	fn a_press_does_not_go_on_over_the_news_of_another_version() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		// The words can be her own.
		let live = DraftInput {
			revision: Some(3),
			title: FILM.into(),
			..action(DraftStatus::Live)
		};
		for (pressed, (loads, is_read_first)) in SAVES_FIRST.into_iter().flat_map(|pressed| {
			[(false, false), (true, false), (true, true)].map(|case| (pressed, case))
		}) {
			let mut screen = changed();
			press_slowly(&mut screen, pressed, stored_as(2));
			advance(Duration::from_millis(1));
			screen.answer(live.clone());
			assert_eq!(screen.shows(CHANGED), 1);
			if loads {
				screen.press(LOAD);
			}
			if is_read_first {
				advance(Duration::from_millis(1));
				screen.answer(live.clone());
			}
			advance(Duration::from_secs(1));
			screen.ui.pump();
			assert!(!went_on(&screen, pressed), "{loads} {is_read_first}");
			advance(Duration::from_millis(1));
			screen.answer(live.clone());
			assert!(!went_on(&screen, pressed), "{loads} {is_read_first}");
			// Her words are the ones that are live, so nothing is left to load.
			assert_eq!([screen.shows(CHANGED), screen.buttons(&[VIEW])[0]], [0, 1]);
		}
	}

	/// The same, when the other version can still be edited. A read that was there
	/// before the answer to her save counts, too.
	#[test]
	fn a_press_does_not_go_on_with_somebody_elses_words() {
		const OTHERS: &str = "Photograph the river at noon";
		let l10n = L10n::new(&[]);
		let newer = |revision| DraftInput {
			revision: Some(revision),
			..elsewhere(DraftStatus::Draft)
		};
		for (pressed, types) in [
			(PREVIEW, false),
			(PREVIEW, true),
			(PUBLISH, false),
			(PUBLISH, true),
		] {
			set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let mut screen = changed();
			press_slowly(&mut screen, pressed, stored_as(2));
			advance(Duration::from_millis(1));
			screen.answer(newer(3));
			// Until her save is answered, that can be hers.
			assert_eq!((screen.shows(CHANGED), screen.title().as_str()), (0, FILM));
			if types {
				screen.type_title(PHOTO);
			}
			advance(Duration::from_secs(1));
			screen.ui.pump();
			screen.ui.pump();
			assert!(!went_on(&screen, pressed), "{types}");
			let shown = screen.shows(l10n.editor_newer_shown());
			let expected = if types { (0, PHOTO) } else { (1, OTHERS) };
			assert_eq!((shown, screen.title().as_str()), expected);
		}

		// It's her own that was read, so what comes next has her words.
		for pressed in SAVES_FIRST {
			let mut screen = changed();
			press_slowly(&mut screen, pressed, stored_as(2));
			advance(Duration::from_millis(1));
			screen.answer(stored(FILM));
			advance(Duration::from_secs(1));
			screen.ui.pump();
			assert!(went_on(&screen, pressed));
		}
	}

	/// A browser draws the form while the answer is still being taken in.
	#[test]
	fn a_browser_does_not_go_on_with_somebody_elses_words() {
		for pressed in SAVES_FIRST {
			set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let page = EditAction {
				action: "river".into(),
			};
			let (server, draft) = (query_scope::<GetDraft>(), action(DraftStatus::Draft));
			let (mut ui, client) = browser_of(page.into(), &server, draft, |_| {});
			let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
			ui.enter_text(&title, FILM).unwrap();
			server_answers_late::<SaveAction>(stored_as(2));
			ui.tap(&button(pressed)).unwrap();
			settle();
			advance(Duration::from_millis(1));
			let read = GetDraft {
				action_id: "river".into(),
			};
			let newer = DraftInput {
				revision: Some(3),
				..elsewhere(DraftStatus::Draft)
			};
			client.set_query_data(&server, read.into(), newer.clone());
			advance(Duration::from_secs(1));
			ui.pump();
			let shown = ui.find(&title).unwrap().props.value.clone();
			assert_eq!(shown, Some(newer.title), "{pressed}");
			assert_eq!(ui.find_all(&button("Publish now")).len(), 0);
		}
	}

	/// She has read by then that it went wrong.
	#[test]
	fn a_press_does_not_go_on_once_its_save_turns_out_to_be_stored_later() {
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let offline = || Err(FnError::Network("offline".into()));
		// A read can tell after the answer got lost, or before that.
		for (pressed, is_read_first) in [
			(PREVIEW, false),
			(PREVIEW, true),
			(PUBLISH, false),
			(PUBLISH, true),
		] {
			let mut screen = changed();
			press_slowly(&mut screen, pressed, offline());
			if is_read_first {
				advance(Duration::from_millis(500));
				screen.answer(stored(FILM));
			}
			advance(Duration::from_secs(1));
			screen.ui.pump();
			if !is_read_first {
				assert_eq!(screen.shows(FAILED), 1);
				screen.answer(stored(FILM));
			}
			screen.settle();
			assert_eq!([screen.shows(SAVED), screen.shows(FAILED)], [1, 0]);
			assert!(!went_on(&screen, pressed), "{is_read_first}");
			// The next press goes on at once, because that's what is stored.
			let before = saves().len();
			screen.press(pressed);
			assert!(went_on(&screen, pressed), "{is_read_first}");
			assert_eq!(saves().len(), before);
		}

		// What got lost goes out again, and only then what was typed since.
		let mut screen = changed();
		lose_the_answer(&mut screen);
		screen.type_title(PHOTO);
		let before = saves().len();
		save_answered(2);
		save_answered(3);
		screen.press(PREVIEW);
		screen.settle();
		assert_eq!(saves()[before..], [edit(FILM, 1), edit(PHOTO, 2)]);
		assert_eq!(screen.navigation.current(), river_page());
	}

	#[test]
	fn save_draft_only_ever_saves() {
		for pressed in SAVES_FIRST {
			for mut screen in [new_form_for(""), changed()] {
				// Not even what was pressed before goes on, if that failed.
				server_answers::<SaveAction>(Err(FnError::Network("offline".into())));
				screen.press(pressed);
				screen.settle();
				save(&mut screen, 2);
				screen.settle();
				screen.settle();
				assert_eq!(screen.shows(SAVED), 1);
				assert!(!went_on(&screen, pressed));
			}
		}
	}

	/// Its funding has started, so there's nothing to save, and what's stored is what
	/// the form says.
	#[test]
	fn a_draft_that_cannot_be_saved_any_more_just_shows_its_page() {
		let locked = [
			DraftFunding::AwaitingFunding,
			DraftFunding::Locked,
			DraftFunding::Ended,
		];
		let mut screens = Vec::from(locked.map(|funding| Screen::editing(rewarded(funding))));
		// Its wallet is open.
		let mut funding = Screen::editing(rewarded(DraftFunding::Editable));
		let wallet = fund(&mut funding);
		screens.push(funding);
		for mut screen in screens {
			assert!(screen.ui.tap(&button(SAVE)).is_err());
			screen.press(PREVIEW);
			assert_eq!(screen.navigation.current(), river_page());
		}
		assert_eq!(times_sent::<SaveAction>(), 0);
		drop(wallet);
	}

	/// The one that was pressed keeps the focus while it waits. The others can't be
	/// pressed meanwhile.
	#[test]
	fn the_button_that_was_pressed_is_the_one_that_waits() {
		const ROW: [&str; 3] = [SAVE, PREVIEW, PUBLISH];
		set_clock(at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let states = |screen: &Screen| {
			ROW.map(|name| ButtonState::of(&screen.ui.find(&button(name)).unwrap()))
		};
		let ready = [ButtonState::Ready; 3];
		for (index, pressed) in ROW.into_iter().enumerate() {
			let mut screen = changed();
			assert_eq!(states(&screen), ready);
			let parts = ROW.map(|name| screen.part(name));
			let focus = screen.focus();
			server_answers_late::<SaveAction>(Err(FnError::Network("offline".into())));
			screen.press(pressed);
			screen.settle();
			let mut waits = [ButtonState::Disabled; 3];
			waits[index] = ButtonState::BUSY;
			assert_eq!(states(&screen), waits, "{pressed}");
			assert_eq!(ROW.map(|name| screen.part(name)), parts, "{pressed}");
			for other in ROW.into_iter().filter(|name| *name != pressed) {
				assert!(screen.ui.tap(&button(other)).is_err(), "{other}");
			}
			// Typing doesn't make another button wait.
			screen.type_title(PHOTO);
			assert_eq!(states(&screen), waits, "{pressed}");

			advance(Duration::from_secs(1));
			screen.ui.pump();
			assert_eq!(states(&screen), ready);
			assert_eq!(ROW.map(|name| screen.part(name)), parts, "{pressed}");
			assert_eq!(screen.focus(), focus, "{pressed}");
		}
		assert_eq!(times_sent::<SaveAction>(), 3);
	}

	/// First save, then look, then publish. On a phone the last two wrap together.
	#[test]
	fn the_buttons_of_a_draft_are_in_order_and_none_is_cut_off() {
		for draft in [
			action(DraftStatus::Draft),
			rewarded(DraftFunding::AwaitingFunding),
			rewarded(DraftFunding::Locked),
		] {
			let funding = draft.schedule.as_ref().unwrap().funding;
			let mut screen = Screen::editing(draft);
			for (width, scale) in [
				(320.0, 1.0),
				(360.0, 1.0),
				(375.0, 1.0),
				(390.0, 1.0),
				(430.0, 1.0),
				(640.0, 1.0),
				(1200.0, 1.0),
				// Large text. A test's letters are whole points wide at this scale.
				(320.0, 1.75),
				(390.0, 1.75),
			] {
				let case = format!("{funding:?} {width} {scale}");
				screen.ui.set_text_scale(scale);
				screen.ui.resize(width, 12_000.0).unwrap();
				screen.ui.pump();
				let frames = [SAVE, PREVIEW, PUBLISH].map(|name| {
					let frame = screen.ui.find(&button(name)).unwrap().frame;
					let words = screen.ui.find(&Finder::text(name)).unwrap().frame;
					let (end, words_end) = (frame.x + frame.width, words.x + words.width);
					assert!(frame.height >= 44.0 && frame.x >= 16.0, "{case}: {name}");
					// Widths are rounded to a fraction of a point.
					assert!(end <= width - 15.9, "{case}: {name}");
					assert!(words.x >= frame.x && words_end <= end, "{case}: {name}");
					frame
				});
				let [save, preview, publish] = frames;
				let is_after = |before: Frame, after: Frame| {
					before.x + before.width <= after.x || before.y + before.height <= after.y
				};
				assert!(
					is_after(save, preview) && is_after(preview, publish),
					"{case}"
				);
				if scale == 1.0 {
					let middle = |frame: Frame| frame.y + frame.height / 2.0;
					let apart = middle(preview) - middle(publish);
					assert!(apart.abs() <= 1.0, "{case}: {preview:?} {publish:?}");
					assert!(preview.x + preview.width <= publish.x, "{case}");
				}
				let main = if funding == DraftFunding::Locked {
					publish
				} else {
					save
				};
				let widest = frames.iter().map(|frame| frame.width).fold(0.0, f32::max);
				assert!(main.width >= widest, "{case}: {frames:?}");
			}
		}
	}
}
