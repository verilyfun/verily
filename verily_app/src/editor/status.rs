//! Where an action stands, and what its creator can do next. Only a draft can
//! be saved: once it's published, the server keeps the details as they are.

use leptoskit::native::Live;
use leptoskit::prelude::{
	Element, Fragment, Get, GetUntracked, RwSignal, Set, View, remember_keyed,
};
use leptoskit::query::QueryClient;
use leptoskit::rpc::client::query_scope;

use crate::chrome;
use crate::l10n::{L10n, use_l10n};
use crate::model::{DraftFunding, DraftInput, DraftStatus};
use crate::ops::{GetAction, GetDraft, ListMyActions};
use crate::state::remember;
use crate::theme;

/// The form as it was last saved. Publishing makes that version live, so
/// anything typed since has to be saved first.
#[derive(Clone, Copy)]
pub(super) struct Saved(RwSignal<Option<DraftInput>>);

impl Saved {
	pub fn new(key: &str) -> Self {
		Self(remember(&format!("{key}.saved_form"), || None))
	}

	pub fn set(self, form: Option<DraftInput>) {
		self.0.set(form.map(written));
	}

	pub fn matches(self, form: &DraftInput) -> bool {
		self.0.get() == Some(written(form.clone()))
	}
}

/// Only what the creator writes. The id, the status, and whether funding has
/// started belong to the server and can change under an untouched form.
fn written(mut form: DraftInput) -> DraftInput {
	form.id = None;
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

/// The key of the form `/actions/new` shows. A published action uses its form
/// up, so the next visit starts a blank one.
pub(super) fn new_action_key() -> String {
	let used = remember("editor.new.used", || 0_u32);
	let form = remember_keyed("editor.new", || {
		let form = used.get_untracked();
		let status = remember(&format!("editor.new.{form}.status"), DraftStatus::default);
		if status.get_untracked().is_draft() {
			return form;
		}
		used.set(form + 1);
		form + 1
	});
	format!("editor.new.{}", form.get())
}

/// Reads the action and the creator's list again, here, on the hub, and on its
/// own page.
pub(super) fn refresh(client: &QueryClient) {
	drop(client.invalidate_scope(&query_scope::<GetDraft>()));
	drop(client.invalidate_scope(&query_scope::<ListMyActions>()));
	drop(client.invalidate_scope(&query_scope::<GetAction>()));
}

/// Why the server wouldn't save, publish, or pause the action, when that comes
/// down to where it stands.
pub(super) fn refusal(code: &str, rewarded: bool, l10n: &L10n) -> Option<&'static str> {
	Some(match code {
		"rewardTermsLocked" if rewarded => l10n.editor_reward_locked(),
		"rewardTermsLocked" => l10n.editor_read_only(),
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

/// Asks once before an action goes live, in place of the buttons.
pub(super) fn confirmation(
	title: &str,
	busy: bool,
	on_cancel: impl Fn() + Send + Sync + 'static,
	on_publish: impl Fn() + Send + Sync + 'static,
) -> Element {
	let l10n = use_l10n();
	chrome::Card(
		232,
		Fragment::new()
			.with(chrome::Title(l10n.editor_publish_confirm_title(title)))
			.with(chrome::Body(l10n.editor_publish_confirm_body()))
			.with(chrome::Quiet(l10n.dialog_cancel(), on_cancel, busy, 233))
			.with(chrome::Primary(
				l10n.editor_publish_confirm(),
				on_publish,
				busy,
				234,
			)),
	)
}

/// How a published action is doing, in place of Save and Publish. The way
/// forward comes first: see it while it's live, bring it back when it's paused.
pub(super) fn published(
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
		DraftStatus::Paused => vec![
			first(chrome::Primary(l10n.hub_publish(), on_resume, busy, 236)),
			chrome::Quiet(view, on_view, false, 237),
		],
		DraftStatus::Completed => vec![first(chrome::Primary(view, on_view, false, 237))],
		DraftStatus::Live | DraftStatus::Draft => vec![
			first(chrome::Primary(view, on_view, false, 237)),
			chrome::Quiet(l10n.hub_pause(), on_pause, busy, 236),
		],
	};
	chrome::Card(
		235,
		Fragment::new()
			.with(View().aria_live(Live::Polite).child(chrome::Title(line)))
			.with(View().class(theme::ROW).children(buttons)),
	)
}

#[cfg(test)]
pub(super) mod tests {
	use leptoskit::native::Role;
	use leptoskit::query::{RetryPolicy, use_query_client};
	use leptoskit::reactive::Owner;
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::{Finder, WidgetTester};

	use super::*;
	use crate::model::{DraftSchedule, ProofKind, ProofRule};
	use crate::partner_test::button;
	use crate::test_runtime::{install, settle};
	use crate::wallet::{FUNDING, LinkFault};
	use crate::{Action, EditAction, Navigation, Route, Shared};

	pub(in crate::editor) const PUBLISH: &str = "Publish";
	const PAUSE: &str = "Pause";
	pub(in crate::editor) const SAVE: &str = "Save draft";
	const VIEW: &str = "View action";
	const READ_ONLY: &str = "This action has been published, so its details can't change.";
	const CONFIRM: &str = "Publish “Photograph the river”?";
	// Calls can't leave a unit test, so a request that was made ends here.
	const FAILED: &str = "Part of this action can't be saved yet. Check each step and try again.";

	pub(in crate::editor) fn action(status: DraftStatus) -> DraftInput {
		DraftInput {
			id: Some("river".into()),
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

	pub(in crate::editor) struct Screen {
		pub ui: WidgetTester,
		navigation: Navigation,
		pub owner: Owner,
	}

	impl Screen {
		pub fn open(route: Route) -> Self {
			install();
			let navigation = Navigation::new(Route::Create);
			navigation.navigate(route);
			let router = navigation.clone();
			let owner = Owner::new();
			let shared = Shared::new();
			owner.with(|| {
				shared.provide();
				// Show a failed call at once instead of waiting for the retry timers.
				let query = use_query_client();
				query.set_defaults(query.defaults().with_retry(RetryPolicy::Never));
			});
			let visit = owner.with(ScreenState::new);
			let session = owner.clone();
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
				owner: session,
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
			self.owner.with(|| {
				use_query_client().set_query_data(
					&query_scope::<GetDraft>(),
					GetDraft {
						action_id: "river".into(),
					}
					.into(),
					draft,
				);
			});
			self.ui.pump();
		}

		pub fn press(&mut self, name: &str) {
			self.ui.tap(&button(name)).unwrap();
			self.ui.pump();
		}

		fn settle(&mut self) {
			settle();
			self.ui.pump();
		}

		fn buttons(&self, names: &[&str]) -> Vec<usize> {
			names
				.iter()
				.map(|name| self.ui.find_all(&button(name)).len())
				.collect()
		}

		pub fn shows(&self, text: &str) -> usize {
			self.ui.find_all(&Finder::text(text)).len()
		}
	}

	#[test]
	fn a_draft_can_be_saved_or_published_but_not_paused() {
		for screen in [
			Screen::open(Route::NewAction),
			Screen::editing(action(DraftStatus::Draft)),
		] {
			assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [1, 1, 0, 0]);
			assert_eq!(screen.shows(READ_ONLY), 0);
		}
	}

	#[test]
	fn a_live_action_can_only_be_seen_or_paused() {
		let screen = Screen::editing(action(DraftStatus::Live));
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 0, 1, 1]);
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
			l10n.editor_opens_label(),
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
		assert!(screen.ui.tap(&button("Publish now")).is_err());
		assert!(screen.ui.tap(&button("Cancel")).is_err());
		screen.settle();
		assert_eq!(screen.shows(CONFIRM), 0);
		assert_eq!(screen.shows(FAILED), 1);
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE]), [1, 1, 0]);
	}

	#[test]
	fn unsaved_edits_are_saved_before_they_can_be_published() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		screen.ui.enter_text(&title, "Film the river").unwrap();
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_save_before_publishing()), 1);
		assert_eq!(screen.shows("Publish “Film the river”?"), 0);

		screen
			.ui
			.enter_text(&title, "Photograph the river")
			.unwrap();
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(screen.shows(l10n.editor_save_before_publishing()), 0);
	}

	fn rewarded(funding: DraftFunding) -> DraftInput {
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
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 1);
		assert_eq!(screen.shows(CONFIRM), 0);

		// Unsaved edits come first: funding would fix the draft without them.
		screen.ui.enter_text(&title, "Film the river").unwrap();
		screen.press(PUBLISH);
		assert_eq!(screen.shows(l10n.editor_save_before_publishing()), 1);
		assert_eq!(screen.shows(l10n.editor_fund_first()), 0);
	}

	#[test]
	fn a_reward_awaiting_funding_is_funded_before_publishing_asks() {
		let mut screen = Screen::editing(rewarded(DraftFunding::AwaitingFunding));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(L10n::new(&[]).editor_fund_first()), 1);
		assert_eq!(screen.shows(CONFIRM), 0);
	}

	#[test]
	fn a_funded_reward_can_be_published() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Locked));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
		assert_eq!(screen.shows(L10n::new(&[]).editor_fund_first()), 0);
	}

	/// Presses Fund on the saved draft, and hands back how its wallet answers.
	fn fund(screen: &mut Screen) -> impl FnOnce(Result<(), LinkFault>) + use<> {
		let l10n = L10n::new(&[]);
		screen.settle();
		screen.press(l10n.hub_fund());
		let (action, wallet) = FUNDING.take().expect("a wallet to open");
		assert_eq!(action, "river");
		assert_held(screen);
		assert!(screen.ui.tap(&button(l10n.hub_fund())).is_err());
		wallet
	}

	/// Whether what was read is out of date and being asked for again.
	fn asked_again(screen: &Screen) -> bool {
		screen.owner.with(|| {
			let river = GetDraft {
				action_id: "river".into(),
			};
			use_query_client()
				.get_query_state(&query_scope::<GetDraft>(), &river.into())
				.is_some_and(|state| state.meta.is_invalidated && state.is_fetching())
		})
	}

	fn assert_held(screen: &mut Screen) {
		let l10n = L10n::new(&[]);
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 1);
		assert!(screen.ui.tap(&button(SAVE)).is_err());
		for label in [
			l10n.editor_title_label(),
			l10n.editor_description_label(),
			l10n.editor_place_pin(),
			l10n.editor_proof_title_label(),
			l10n.editor_opens_label(),
			l10n.editor_reward_amount_label(),
			l10n.editor_reward_max_payouts_label(),
		] {
			let field = Finder::aria_role(Role::TextBox, label);
			assert!(screen.ui.enter_text(&field, "1").is_err(), "{label}");
		}
	}

	fn server_says(screen: &mut Screen, funding: DraftFunding) {
		std::thread::sleep(std::time::Duration::from_millis(2));
		screen.answer(rewarded(funding));
	}

	#[test]
	fn a_funding_the_server_never_prepared_leaves_the_draft_editable() {
		let l10n = L10n::new(&[]);
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Err(LinkFault::Failed));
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
		// The app can't tell a wallet that sent nothing from an escrow that
		// was sent but isn't visible yet. The server waits for funding in both.
		for fault in [
			LinkFault::Cancelled,
			LinkFault::TimedOut,
			LinkFault::WrongAccount,
			LinkFault::Unavailable,
			LinkFault::Invalid,
			LinkFault::Failed,
		] {
			let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
			fund(&mut screen)(Err(fault));
			screen.ui.pump();
			assert!(asked_again(&screen), "{fault:?}");
			assert_held(&mut screen);

			server_says(&mut screen, DraftFunding::AwaitingFunding);
			assert_held(&mut screen);
			fund(&mut screen)(Ok(()));
			screen.ui.pump();
			screen.press(PUBLISH);
			assert_eq!(screen.shows(CONFIRM), 1, "{fault:?}");
		}
	}

	#[test]
	fn funding_can_be_tried_again_while_the_server_is_out_of_reach() {
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Err(LinkFault::Cancelled));
		// Calls can't leave a unit test, so asking again fails here.
		screen.settle();
		assert_held(&mut screen);
		drop(fund(&mut screen));
	}

	#[test]
	fn a_funded_reward_is_read_again_and_can_be_published() {
		let l10n = L10n::new(&[]);
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Ok(()));
		screen.ui.pump();
		assert!(asked_again(&screen));
		assert_held(&mut screen);
		assert_eq!(screen.shows(l10n.hub_reward_funded()), 1);
		assert_eq!(screen.buttons(&[l10n.hub_fund()]), [0]);

		server_says(&mut screen, DraftFunding::Locked);
		assert_held(&mut screen);
		screen.press(PUBLISH);
		assert_eq!(screen.shows(CONFIRM), 1);
	}

	#[test]
	fn a_phone_without_a_wallet_adapter_changes_nothing() {
		let l10n = L10n::new(&[]);
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let mut screen = Screen::editing(rewarded(DraftFunding::Editable));
		fund(&mut screen)(Err(LinkFault::Unsupported));
		screen.ui.pump();
		assert_eq!(screen.shows(l10n.me_wallet_unsupported()), 1);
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

		wallet(Err(LinkFault::Cancelled));
		screen.settle();
		assert_eq!(screen.shows(l10n.editor_reward_locked()), 0);
		assert_eq!(screen.shows(l10n.me_wallet_failure_failed()), 0);
		let typed = screen.ui.find(&title).unwrap().props.value.clone();
		assert_eq!(typed.as_deref(), Some("Film the lake"));

		// What was read before the wallet opened is out of date by now.
		open(&mut screen, "river");
		assert!(asked_again(&screen));
		assert_held(&mut screen);
		server_says(&mut screen, DraftFunding::AwaitingFunding);
		assert_held(&mut screen);
		drop(fund(&mut screen));
	}

	#[test]
	fn a_later_answer_changes_the_status_but_keeps_a_drafts_edits() {
		let l10n = L10n::new(&[]);
		let title = Finder::aria_role(Role::TextBox, l10n.editor_title_label());
		let value = |screen: &Screen| screen.ui.find(&title).unwrap().props.value.clone();
		let mut screen = Screen::editing(action(DraftStatus::Draft));
		screen.ui.enter_text(&title, "Film the river").unwrap();

		std::thread::sleep(std::time::Duration::from_millis(2));
		screen.answer(action(DraftStatus::Draft));
		assert_eq!(value(&screen).as_deref(), Some("Film the river"));

		// Published from another device: what's live is what the server has.
		std::thread::sleep(std::time::Duration::from_millis(2));
		screen.answer(action(DraftStatus::Live));
		assert_eq!(value(&screen).as_deref(), Some("Photograph the river"));
		assert_eq!(screen.buttons(&[SAVE, PUBLISH, PAUSE, VIEW]), [0, 0, 1, 1]);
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
	fn a_new_action_stays_open_once_live_and_the_next_visit_starts_blank() {
		let title = Finder::aria_role(Role::TextBox, L10n::new(&[]).editor_title_label());
		let mut screen = Screen::open(Route::NewAction);
		screen
			.ui
			.enter_text(&title, "Photograph the river")
			.unwrap();
		// What saving and publishing leave behind.
		screen.owner.with(|| {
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
		screen.navigation.navigate(Route::NewAction);
		screen.ui.pump();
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
			Some("We're reviewing this action for safety, so it can't go live right now.")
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
}
