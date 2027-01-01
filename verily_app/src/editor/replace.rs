//! Asks before a template or an AI draft replaces what the creator wrote.

use std::sync::Arc;

use leptoskit::prelude::{Element, FocusRequest, Fragment, Get, Reveal, RwSignal, Set, View};

use super::funding::is_written;
use super::notice::answer;
use super::problems::{Problem, Spot};
use super::rules::Form;
use super::schedule;
use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::{PhoneMotion, ProofKind};
use crate::state::remember;
use crate::theme;

/// Everything on the form that a template or an AI draft fills in, finished or
/// not.
#[derive(Clone, PartialEq)]
pub(super) struct Written {
	pub title: String,
	pub summary: String,
	pub place: String,
	pub pin: (String, String),
	pub radius: i64,
	pub proofs: Vec<ProofKind>,
	pub rules: Vec<Form>,
	pub motion: Option<PhoneMotion>,
	/// The time zone of an action that happens daily, or none when nobody chose
	/// it. Only an AI draft fills that in.
	pub daily: Option<Option<String>>,
}

/// What else can be typed while an AI draft is on its way. That never replaces
/// any of it.
#[derive(Clone, PartialEq)]
pub(super) struct Beside {
	pub reward: String,
	pub description: String,
	pub schedule: schedule::Typed,
}

/// Whether the form says the same `now` about a `problem` as it did `then`, when
/// the server refused that.
pub(super) fn is_still_there(
	problem: Problem,
	then: &(Written, Beside),
	now: &(Written, Beside),
) -> bool {
	if problem.needs_reward() && !is_written(&now.1.reward) {
		return false;
	}
	let same_proofs = then.0.proofs == now.0.proofs;
	match problem.spot {
		Spot::MOTION => same_proofs && then.0.motion == now.0.motion,
		Spot::Proofs | Spot::Proof(..) => same_proofs && then.0.rules == now.0.rules,
		// Every reward is refused there, whatever it pays.
		Spot::Amount => true,
		spot => then.1.schedule.is_same_at(spot, &now.1.schedule),
	}
}

/// What wants to fill the form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum By {
	Template,
	Draft,
}

/// Knows what the creator wrote from what was filled in for them, and asks
/// before that's replaced.
#[derive(Clone, Copy)]
pub(super) struct Replacing {
	/// What the last template or AI draft put on the form. Until there is one,
	/// that's what a blank form says.
	filled: RwSignal<Written>,
	/// What the form said when an AI draft was asked for. That may go.
	agreed: RwSignal<Option<Written>>,
	/// What stood beside it then.
	beside: RwSignal<Option<Beside>>,
	question: RwSignal<Option<Question>>,
	/// The button that asked last, which gets the focus back.
	asker: RwSignal<String>,
	reveal: Reveal,
	back: FocusRequest,
}

#[derive(Clone)]
struct Question {
	text: String,
	/// What it asks about is an AI draft that has arrived.
	arrived: bool,
	replace: Arc<dyn Fn() + Send + Sync>,
}

impl Replacing {
	/// `blank` reads the form, which is blank the first time.
	pub fn new(key: &str, blank: impl FnOnce() -> Written) -> Self {
		// An AI draft can arrive on a later visit than the one that asked for it.
		Self {
			filled: remember(&format!("{key}.filled"), blank),
			agreed: remember(&format!("{key}.agreed"), || None),
			beside: remember(&format!("{key}.agreed_beside"), || None),
			question: remember(&format!("{key}.question"), || None),
			asker: remember(&format!("{key}.asker"), String::new),
			reveal: remember(&format!("{key}.question.reveal"), Reveal::new).get(),
			back: remember(&format!("{key}.question.back"), || FocusRequest::new()).get(),
		}
	}

	/// Whether filling a form that says `now` loses nothing its creator wrote.
	fn is_free(self, by: By, now: Written) -> bool {
		let filled = self.filled.get();
		match by {
			By::Draft => now == filled,
			By::Template => {
				now == Written {
					daily: now.daily.clone(),
					..filled
				}
			}
		}
	}

	/// The form says `now` what a template or an AI draft put there.
	pub fn fill(self, by: By, now: Written) {
		let daily = match by {
			By::Draft => now.daily,
			By::Template => self.filled.get().daily,
		};
		self.filled.set(Written { daily, ..now });
		self.question.set(None);
	}

	/// An AI draft is on its way, for a form that says `now`, with that `beside`
	/// it.
	pub fn agree(self, now: Written, beside: Beside) {
		self.agreed.set(Some(now));
		self.beside.set(Some(beside));
	}

	/// Whether the AI draft that arrived replaces only what it was asked to.
	pub fn is_agreed(self, now: &Written) -> bool {
		self.agreed.get().as_ref() == Some(now)
	}

	/// Whether somebody has typed on since they asked for the AI draft. The page
	/// stays where it is then.
	pub fn is_typing(self, now: &Written, beside: &Beside) -> bool {
		!self.is_agreed(now) || self.beside.get().as_ref() != Some(beside)
	}

	/// A press on `asker`, which fills a form that says `now`. It does that at
	/// once, or asks `text` when that would replace what its creator wrote.
	pub fn press(
		self,
		by: By,
		now: Written,
		asker: &str,
		text: String,
		replace: impl Fn() + Send + Sync + 'static,
	) {
		if self.is_free(by, now) {
			self.question.set(None);
			replace();
		} else {
			self.asker.set(asker.to_owned());
			self.question.set(Some(Question {
				text,
				arrived: false,
				replace: Arc::new(replace),
			}));
			// It can open below the screen.
			self.reveal.request();
		}
	}

	/// An AI draft has arrived. Asks `text` right under `asker`, and does
	/// `replace` after a yes.
	pub fn ask(self, asker: &str, text: String, replace: impl Fn() + Send + Sync + 'static) {
		self.asker.set(asker.to_owned());
		self.question.set(Some(Question {
			text,
			arrived: true,
			replace: Arc::new(replace),
		}));
	}

	/// Goes back to the question about an AI draft that has arrived, if it's still
	/// open. Any other in its place would drop that draft without a word.
	pub fn returns_to_draft(self) -> bool {
		let waits = self.question.get().is_some_and(|question| question.arrived);
		if waits {
			self.back.request();
			self.reveal.request();
		}
		waits
	}

	pub fn is_asking(self) -> bool {
		self.question.get().is_some()
	}

	/// Moves the focus to `asker`, from a button that goes away.
	pub fn focus(self, asker: &str) {
		self.asker.set(asker.to_owned());
		self.back.request();
	}

	/// The `button` that goes by `asker` here, so that it can get the focus.
	pub fn button(self, asker: &str, button: Element) -> Element {
		if self.asker.get() == asker {
			button.focus_on(self.back)
		} else {
			button
		}
	}

	/// That button, and the question it led to.
	pub fn with_question(self, asker: &str, button: Element) -> Element {
		let question = self.question.get().filter(|_| self.asker.get() == asker);
		View()
			.class(theme::STACK)
			.child(self.button(asker, button))
			.children(question.map(|question| self.show(question)))
	}

	fn show(self, question: Question) -> Element {
		let l10n = use_l10n();
		let Question { text, replace, .. } = question;
		let close = move || {
			self.question.set(None);
			self.back.request();
		};
		let replace = move || {
			close();
			replace();
		};
		// The room below keeps the answers apart from the next template.
		answer(text, self.reveal).class("pb-3").child(
			View().class(theme::ROW).children(
				Fragment::new()
					.with(chrome::Quiet(l10n.editor_replace(), replace, false, 241))
					.with(chrome::Quiet(l10n.editor_replace_keep(), close, false, 243)),
			),
		)
	}
}

#[cfg(test)]
pub(super) mod tests {
	use leptoskit::native::Role;
	use leptoskit::query::use_query_client;
	use leptoskit::rpc::FnError;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::Route;
	use crate::editor::schedule::dates::tests::at;
	use crate::editor::status::tests::{SAVE, Screen, sent, server_answers, times_sent};
	use crate::l10n::L10n;
	use crate::model::{
		ActionDraftSuggestion, ActionTemplateItem, DraftInput, DraftRecurrence, DraftSaved,
		DraftSchedule, DraftStatus, ProofRule,
	};
	use crate::ops::{DraftActionFromPrompt, ListTemplates, SaveAction};
	use crate::partner_test::{ButtonState, button};
	use crate::state::query_scope;
	use crate::test_runtime::set_clock;
	use crate::zone::somewhere::set_zone;

	pub(in crate::editor) const TEMPLATES: &str = "Start from a template";
	pub(in crate::editor) const DESCRIBE: &str = "Describe the action";
	pub(in crate::editor) const DRAFT: &str = "Draft it for me";
	pub(in crate::editor) const LAKE: &str = "Film a lake";
	const SQUATS: &str = "Ten squats";
	const WITH_LAKE: &str = "Replace what you've written with “Film a lake”?";
	const WITH_DRAFT: &str = "Replace what you've written with a new draft?";
	const CHANGED: &str =
		"Your draft is ready, but you've changed the form since. Replace what you've written?";
	const REPLACE: &str = "Replace it";
	const KEEP: &str = "Keep what I wrote";
	pub(in crate::editor) const READY: &str = "Draft ready. Check every field before you save.";
	pub(in crate::editor) const TOO_SHORT: &str = "Say a little more: at least 20 characters.";
	pub(in crate::editor) const FAILED: &str =
		"We couldn’t draft that action. Try rewording it or start from a template.";

	fn template(id: &str, title: &str, kind: ProofKind) -> ActionTemplateItem {
		ActionTemplateItem {
			id: id.into(),
			title: title.into(),
			summary: format!("{title}, and take your time."),
			category: "nature".into(),
			place_name: format!("Where you {title}"),
			radius_meters: 250,
			proofs: vec![kind],
			proof_rules: vec![ProofRule::new(kind, title, "In one go.")],
			motion: (kind == ProofKind::Movement).then_some(PhoneMotion::Shake { repetitions: 3 }),
		}
	}

	pub(in crate::editor) fn blank() -> Screen {
		offering(vec![
			template("lake", LAKE, ProofKind::Video),
			template("squats", SQUATS, ProofKind::Movement),
		])
	}

	/// A new action, with these `templates` to start from.
	fn offering(templates: Vec<ActionTemplateItem>) -> Screen {
		let mut screen = Screen::open(Route::NewAction);
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<ListTemplates>(),
				ListTemplates {}.into(),
				templates,
			);
		});
		screen.ui.pump();
		screen
	}

	pub(in crate::editor) fn enter(screen: &mut Screen, label: &str, text: &str) {
		let field = Finder::aria_role(Role::TextBox, label);
		screen.ui.enter_text(&field, text).unwrap();
		screen.ui.pump();
	}

	pub(in crate::editor) fn tick(screen: &mut Screen, label: &str) {
		let proof = Finder::aria_role(Role::Checkbox, label);
		screen.ui.tap(&proof).unwrap();
		screen.ui.pump();
	}

	/// Everything in the fields, and which choices are made.
	fn form(screen: &Screen) -> String {
		let page = screen.ui.semantics();
		let (_, form) = page.split_once("The action").expect("the form");
		form.split("Save draft").next().unwrap().to_owned()
	}

	fn choose(screen: &mut Screen, template: &str) {
		screen.press(TEMPLATES);
		screen.press(template);
	}

	fn save(screen: &mut Screen, revision: i64) {
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision,
		}));
		screen.press(SAVE);
		screen.settle();
	}

	/// How often the form asks each question.
	fn asks(screen: &Screen) -> [usize; 3] {
		[WITH_LAKE, WITH_DRAFT, CHANGED].map(|text| screen.shows(text))
	}

	/// An AI draft that says when it happens.
	pub(in crate::editor) fn drafted(
		title: &str,
		schedule: Option<DraftSchedule>,
	) -> ActionDraftSuggestion {
		ActionDraftSuggestion {
			draft: DraftInput {
				title: title.into(),
				summary: "Walk around it once.".into(),
				place_name: "Any park".into(),
				radius_meters: 100,
				schedule,
				proofs: vec![ProofKind::Photo],
				proof_rules: vec![ProofRule::new(ProofKind::Photo, "The park", "Show a tree.")],
				..DraftInput::blank()
			},
			safety_notes: vec!["Stay on the path.".into()],
			assumptions: Vec::new(),
		}
	}

	fn daily(time_zone: &str) -> Option<DraftSchedule> {
		Some(DraftSchedule {
			recurrence: DraftRecurrence::Daily,
			time_zone: time_zone.into(),
			..DraftSchedule::default()
		})
	}

	pub(in crate::editor) fn describe(screen: &mut Screen) {
		screen.press(DESCRIBE);
		enter(screen, DESCRIBE, "Walk around a park near you");
	}

	fn drafts_sent() -> usize {
		times_sent::<DraftActionFromPrompt>()
	}

	#[test]
	fn a_blank_form_is_filled_at_once_and_again_while_nothing_is_changed() {
		let mut screen = blank();
		choose(&mut screen, LAKE);
		assert_eq!((screen.title().as_str(), screen.shows(READY)), (LAKE, 1));
		choose(&mut screen, SQUATS);
		assert_eq!(screen.title(), SQUATS);
		assert_eq!(asks(&screen), [0; 3]);

		describe(&mut screen);
		for (title, schedule) in [
			("Walk around the park", daily("Europe/London")),
			("Walk around the lake", None),
		] {
			server_answers::<DraftActionFromPrompt>(Ok(drafted(title, schedule)));
			screen.press(DRAFT);
			screen.settle();
			assert_eq!((screen.title().as_str(), screen.shows(READY)), (title, 1));
			assert_eq!(asks(&screen), [0; 3]);
		}
		choose(&mut screen, LAKE);
		assert_eq!((screen.title().as_str(), asks(&screen)), (LAKE, [0; 3]));

		// What was typed and taken out again is nothing to keep.
		let mut screen = blank();
		screen.type_title("Film the river");
		screen.type_title("");
		let check = L10n::new(&[]).editor_verifier_prompt_label();
		enter(&mut screen, check, "The river is visible.");
		enter(&mut screen, check, "");
		choose(&mut screen, LAKE);
		assert_eq!((screen.title().as_str(), asks(&screen)), (LAKE, [0; 3]));

		// Nor is a look at what a quick check can find.
		let l10n = L10n::new(&[]);
		let mut screen = blank();
		screen.press(l10n.editor_quick_check_task_object());
		screen.press(l10n.editor_quick_show_all());
		enter(&mut screen, l10n.editor_quick_check_search(), "boat");
		choose(&mut screen, LAKE);
		assert_eq!((screen.title().as_str(), asks(&screen)), (LAKE, [0; 3]));
	}

	#[test]
	fn anything_the_creator_wrote_is_asked_about_before_it_is_replaced() {
		type Write = fn(&mut Screen, &L10n);
		let writes: [(&str, Write); 10] = [
			("title", |screen, _| screen.type_title("Mine")),
			("description", |screen, l10n| {
				enter(screen, l10n.editor_description_label(), "Mine");
			}),
			("place", |screen, l10n| {
				enter(screen, l10n.editor_place_pin(), "Mine");
			}),
			("half a pin", |screen, l10n| {
				screen.press(l10n.editor_coordinates());
				enter(screen, l10n.editor_latitude_label(), "51.5");
			}),
			// Only a pin has a radius to change. It stays changed without one.
			("radius", |screen, l10n| {
				let pin = [l10n.editor_latitude_label(), l10n.editor_longitude_label()];
				screen.press(l10n.editor_coordinates());
				for label in pin {
					enter(screen, label, "51.5");
				}
				screen.press(l10n.editor_radius_larger());
				for label in pin {
					enter(screen, label, "");
				}
			}),
			("proof", |screen, l10n| tick(screen, l10n.do_proof_audio())),
			("rule", |screen, l10n| {
				enter(screen, l10n.editor_verifier_prompt_label(), "Mine");
			}),
			("quick check", |screen, l10n| {
				screen.press(l10n.editor_quick_check_task_gesture());
				screen.press("Thumbs up");
			}),
			("rule of a proof that's off", |screen, l10n| {
				tick(screen, l10n.do_proof_photo());
				tick(screen, l10n.do_proof_audio());
				enter(screen, l10n.editor_proof_title_label(), "Mine");
				tick(screen, l10n.do_proof_audio());
				tick(screen, l10n.do_proof_photo());
			}),
			("movement", |screen, l10n| {
				tick(screen, l10n.do_proof_motion());
				screen.press(l10n.editor_motion_shake());
				tick(screen, l10n.do_proof_motion());
			}),
		];
		let l10n = L10n::new(&[]);
		for (what, write) in writes {
			let mut screen = blank();
			write(&mut screen, &l10n);
			let mine = form(&screen);

			choose(&mut screen, LAKE);
			assert_eq!(asks(&screen), [1, 0, 0], "{what}");
			assert_eq!(form(&screen), mine, "{what}");
			screen.press(KEEP);
			assert_eq!(asks(&screen), [0; 3], "{what}");
			assert_eq!(form(&screen), mine, "{what}");
			assert_eq!(screen.shows(READY), 0, "{what}");

			describe(&mut screen);
			screen.press(DRAFT);
			assert_eq!(asks(&screen), [0, 1, 0], "{what}");
			screen.settle();
			assert_eq!((form(&screen), drafts_sent()), (mine, 0), "{what}");

			choose(&mut screen, LAKE);
			screen.press(REPLACE);
			assert_eq!(asks(&screen), [0; 3], "{what}");
			assert_eq!((screen.title().as_str(), screen.shows(READY)), (LAKE, 1));
			let mut untouched = blank();
			choose(&mut untouched, LAKE);
			assert_eq!(form(&screen), form(&untouched), "{what}");
		}
	}

	/// It goes by its title alone, also for the question that it asks.
	#[test]
	fn a_template_says_under_its_title_what_people_would_do() {
		let mut screen = blank();
		screen.type_title("Film the river");
		assert_eq!(screen.shows("Film a lake, and take your time."), 0);
		screen.press(TEMPLATES);
		for title in [LAKE, SQUATS] {
			let line = format!("{title}, and take your time.");
			let found = screen.ui.find(&button(title)).unwrap();
			let says = found.props.aria().description.as_deref();
			assert_eq!(says, Some(line.as_str()));
			assert_eq!(screen.shows(&line), 1);
		}

		screen.press(LAKE);
		assert_eq!(
			(screen.title().as_str(), asks(&screen)),
			("Film the river", [1, 0, 0])
		);
		assert_eq!(screen.shows("Film a lake, and take your time."), 1);
		screen.press(REPLACE);
		assert_eq!((screen.title().as_str(), asks(&screen)), (LAKE, [0; 3]));
	}

	#[test]
	fn a_template_without_a_summary_is_only_its_title() {
		for summary in ["", " "] {
			let bare = ActionTemplateItem {
				summary: summary.into(),
				..template("lake", LAKE, ProofKind::Video)
			};
			let mut screen = offering(vec![bare, template("squats", SQUATS, ProofKind::Movement)]);
			screen.press(TEMPLATES);
			let [lake, squats] =
				[LAKE, SQUATS].map(|title| screen.ui.find(&button(title)).unwrap());
			assert_eq!(lake.props.aria().description, None, "{summary:?}");
			assert!(lake.frame.height >= 44.0, "{:?}", lake.frame);
			assert!(lake.frame.height < squats.frame.height, "{:?}", lake.frame);
			screen.press(LAKE);
			assert_eq!(screen.title(), LAKE);
		}
	}

	#[test]
	fn templates_are_one_under_another_on_a_phone_and_two_alike_in_a_row_with_more_room() {
		let long = "Walk all the way around it, and film the water from each side. ".repeat(4);
		let wordy = ActionTemplateItem {
			summary: long.trim().into(),
			..template("lake", LAKE, ProofKind::Video)
		};
		let mut screen = offering(vec![wordy, template("squats", SQUATS, ProofKind::Movement)]);
		screen.press(TEMPLATES);
		let frames = |screen: &Screen| {
			[LAKE, SQUATS].map(|title| screen.ui.find(&button(title)).unwrap().frame)
		};
		for (width, in_a_row) in [
			(320.0, false),
			(390.0, false),
			(700.0, true),
			(1280.0, true),
		] {
			screen.ui.resize(width, 6000.0).unwrap();
			let [lake, squats] = frames(&screen);
			assert_eq!(lake.width.to_bits(), squats.width.to_bits(), "{width}");
			if in_a_row {
				assert_eq!(lake.y.to_bits(), squats.y.to_bits(), "{width}");
				assert_eq!(lake.height.to_bits(), squats.height.to_bits(), "{width}");
				assert!(squats.x >= lake.x + lake.width, "{width}");
			} else {
				assert_eq!(lake.x.to_bits(), squats.x.to_bits(), "{width}");
				assert!(squats.y >= lake.y + lake.height, "{width}");
			}
			// All of a long line is on its button.
			let line = screen.ui.find(&Finder::text(long.trim())).unwrap().frame;
			let columns = (line.width / 8.0).floor();
			let lines = (long.trim().len() as f32 / columns).ceil();
			assert!(line.height >= lines * 16.0, "{width}: {line:?}");
			assert!(
				line.y >= lake.y && line.y + line.height <= lake.y + lake.height,
				"{width}"
			);
			assert!(
				line.x >= lake.x && line.x + line.width <= lake.x + lake.width,
				"{width}"
			);
		}

		// The question under one of two short ones makes neither button taller.
		let mut screen = blank();
		screen.ui.resize(1280.0, 6000.0).unwrap();
		screen.press(TEMPLATES);
		let before = frames(&screen);
		screen.type_title("Film the river");
		screen.press(SQUATS);
		assert_eq!(screen.buttons(&[REPLACE]), [1]);
		for (before, asking) in before.into_iter().zip(frames(&screen)) {
			assert!(asking.height <= before.height, "{asking:?} {before:?}");
		}
	}

	/// The two ways to fill the form have one heading, which says that they're
	/// extra.
	#[test]
	fn what_can_be_skipped_says_so_once() {
		let mut screen = blank();
		let heading = Finder::aria_role(Role::Heading, "Need a head start? (optional)");
		let heading = screen.ui.find(&heading).unwrap().frame;
		for name in [DESCRIBE, TEMPLATES] {
			let starter = screen.ui.find(&button(name)).unwrap().frame;
			assert!(starter.y >= heading.y + heading.height, "{name}");
		}
		assert_eq!(screen.shows("Optional"), 0);
		// A stored action has something to change already.
		screen = Screen::editing(DraftInput {
			id: Some("river".into()),
			..DraftInput::blank()
		});
		assert_eq!(screen.shows("Need a head start? (optional)"), 0);
	}

	/// A template says nothing about any of these.
	#[test]
	fn a_template_leaves_the_reward_and_the_dates_and_does_not_ask_about_them() {
		let l10n = L10n::new(&[]);
		let mut screen = blank();
		enter(&mut screen, l10n.editor_reward_amount_label(), "1.25");
		screen.press(l10n.editor_daily());
		screen.press(l10n.editor_time_zone_change_semantic());
		enter(&mut screen, l10n.editor_time_zone_label(), "Europe/London");
		choose(&mut screen, LAKE);
		assert_eq!((screen.title().as_str(), asks(&screen)), (LAKE, [0; 3]));
		for (label, text) in [
			(l10n.editor_reward_amount_label(), "1.25"),
			(l10n.editor_time_zone_label(), "Europe/London"),
		] {
			let field = Finder::aria_role(Role::TextBox, label);
			let field = screen.ui.find(&field).unwrap();
			assert_eq!(field.props.value.as_deref(), Some(text));
		}

		// An AI draft also says how often it happens.
		describe(&mut screen);
		screen.press(DRAFT);
		assert_eq!(asks(&screen), [0, 1, 0]);
		screen.settle();
		assert_eq!(drafts_sent(), 0);
	}

	/// The phone can learn where it is while the draft is on its way, and after.
	#[test]
	fn a_time_zone_that_becomes_known_is_nothing_the_creator_wrote() {
		let day = |zone| L10n::new(&[]).editor_day_starts(zone);
		let mut screen = blank();
		describe(&mut screen);
		for (zone, title) in [("Africa/Lagos", "Walk"), ("Asia/Tokyo", "Run")] {
			server_answers::<DraftActionFromPrompt>(Ok(drafted(title, daily("UTC"))));
			screen.press(DRAFT);
			let _here = set_zone(zone);
			screen.ui.pump();
			screen.settle();
			assert_eq!((screen.title().as_str(), asks(&screen)), (title, [0; 3]));
			assert_eq!(screen.shows(&day(zone)), 1);
		}
		assert_eq!(screen.shows(&day("UTC")), 0);
		screen.ui.pump();
		assert_eq!(screen.shows(&day("UTC")), 1);

		// Another zone that the idea names is one to look at, and stays.
		let _here = set_zone("Africa/Lagos");
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Swim", daily("Europe/London"))));
		screen.press(DRAFT);
		screen.settle();
		assert_eq!((screen.title().as_str(), asks(&screen)), ("Swim", [0; 3]));
		assert_eq!(screen.shows(&day("Europe/London")), 1);
	}

	/// Drafts are limited, so none is asked for before the creator says yes.
	#[test]
	fn an_ai_draft_is_asked_for_once_what_is_there_may_go() {
		let mut screen = blank();
		screen.type_title("Film the river");
		describe(&mut screen);
		screen.press(DRAFT);
		screen.press(KEEP);
		screen.settle();
		assert_eq!(
			(screen.title().as_str(), drafts_sent()),
			("Film the river", 0)
		);

		// The idea can still change while the question is open.
		screen.press(DRAFT);
		enter(&mut screen, DESCRIBE, "Walk");
		screen.press(REPLACE);
		screen.settle();
		assert_eq!((screen.shows(TOO_SHORT), drafts_sent()), (1, 0));
		enter(&mut screen, DESCRIBE, "Walk around a park near you");

		screen.press(DRAFT);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press_twice(REPLACE);
		let waiting = ButtonState::of(&screen.ui.find(&button(DRAFT)).unwrap());
		assert_eq!(waiting, ButtonState::BUSY);
		assert_eq!(screen.title(), "Film the river");
		screen.settle();
		assert_eq!(screen.title(), "Walk around the park");
		assert_eq!((asks(&screen), drafts_sent()), ([0; 3], 1));
		assert_eq!(
			sent::<DraftActionFromPrompt>().prompt,
			"Walk around a park near you"
		);

		// Without an answer there is nothing to replace it with.
		screen.type_title("Film the river");
		screen.press(DRAFT);
		server_answers::<DraftActionFromPrompt>(Err(FnError::Network("offline".into())));
		screen.press(REPLACE);
		screen.settle();
		assert_eq!(screen.title(), "Film the river");
		assert_eq!((asks(&screen), screen.shows(FAILED)), ([0; 3], 1));
	}

	#[test]
	fn an_ai_draft_that_is_ready_after_signing_out_changes_nothing() {
		for answer in [
			Ok(drafted("Walk around the park", None)),
			Err(FnError::Network("offline".into())),
		] {
			let mut screen = blank();
			describe(&mut screen);
			server_answers::<DraftActionFromPrompt>(answer);
			screen.press(DRAFT);
			screen.sign_out();
			screen.settle();
			assert_eq!([READY, FAILED].map(|text| screen.shows(text)), [0, 0]);
		}
	}

	#[test]
	fn an_ai_draft_never_replaces_what_was_typed_while_it_was_being_written() {
		for (yes, title) in [(false, "Film the river"), (true, "Walk around the park")] {
			let before = drafts_sent();
			let mut screen = blank();
			describe(&mut screen);
			server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
			screen.press(DRAFT);
			screen.type_title("Film the river");
			let scrolls = screen.scrolls();
			screen.settle();
			assert_eq!(screen.title(), "Film the river");
			assert_eq!((asks(&screen), screen.shows(READY)), ([0, 0, 1], 0));
			// Somebody is typing, so the page stays where it is.
			assert_eq!(screen.scrolls(), scrolls);

			screen.press(if yes { REPLACE } else { KEEP });
			screen.settle();
			assert_eq!((screen.title().as_str(), asks(&screen)), (title, [0; 3]));
			assert_eq!(screen.shows("Stay on the path."), usize::from(yes));
			// It's the draft that arrived, and not another one.
			assert_eq!(drafts_sent(), before + 1);
		}
	}

	/// Payouts end in a month, and by then that can be another day.
	#[test]
	fn an_ai_draft_that_arrives_on_another_day_is_still_shown() {
		for zone in [None, Some("Africa/Lagos")] {
			set_clock(at("2026-12-31T23:30:00Z").timestamp_millis());
			let mut screen = blank();
			describe(&mut screen);
			server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
			screen.press(DRAFT);
			let _here = zone.map(set_zone);
			if zone.is_none() {
				set_clock(at("2027-01-01T00:30:00Z").timestamp_millis());
			}
			let scrolls = screen.scrolls();
			screen.settle();
			assert_eq!(screen.shows(READY), 1, "{zone:?}");
			assert!(screen.scrolls() > scrolls, "{zone:?}");
		}
	}

	/// "Draft ready" is about the template, and the draft isn't on the form yet.
	#[test]
	fn a_question_about_an_ai_draft_stands_alone() {
		let mut screen = blank();
		describe(&mut screen);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press(DRAFT);
		choose(&mut screen, LAKE);
		assert_eq!(screen.shows(READY), 1);
		screen.settle();
		assert_eq!((asks(&screen), screen.shows(READY)), ([0, 0, 1], 0));
		let scrolls = screen.scrolls();
		screen.press(REPLACE);
		assert_eq!(screen.title(), "Walk around the park");
		assert_eq!(screen.shows(READY), 1);
		assert!(screen.scrolls() > scrolls);
	}

	/// Another question in its place would drop it, whatever the answer is.
	#[test]
	fn an_ai_draft_that_has_arrived_waits_for_its_answer() {
		let before = drafts_sent();
		let mut screen = blank();
		describe(&mut screen);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press(DRAFT);
		screen.type_title("Film the river");
		screen.settle();
		let asker = |screen: &Screen| screen.ui.find(&button(DRAFT)).unwrap().props.focus_request;
		for choice in [LAKE, DRAFT] {
			let (scrolls, focus) = (screen.scrolls(), asker(&screen));
			if choice == LAKE {
				choose(&mut screen, choice);
			} else {
				screen.press(choice);
			}
			assert_eq!(asks(&screen), [0, 0, 1], "{choice}");
			assert_ne!(screen.scrolls(), scrolls, "{choice}");
			assert_ne!(asker(&screen), focus, "{choice}");
		}
		assert_eq!(
			(screen.title().as_str(), drafts_sent()),
			("Film the river", before + 1)
		);
		screen.press(REPLACE);
		assert_eq!(screen.title(), "Walk around the park");
		choose(&mut screen, LAKE);
		assert_eq!(screen.title(), LAKE);
	}

	/// The question waits with the draft, wherever its creator went.
	#[test]
	fn an_ai_draft_that_arrives_on_another_page_still_asks() {
		let mut screen = blank();
		describe(&mut screen);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press(DRAFT);
		// It's still on its way after a redraw, so it can't be asked for twice.
		let waiting = ButtonState::of(&screen.ui.find(&button(DRAFT)).unwrap());
		assert_eq!(waiting, ButtonState::BUSY);
		screen.type_title("Film the river");
		screen.press(DESCRIBE);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.settle();
		screen.back();
		assert_eq!(screen.title(), "Film the river");
		assert_eq!((asks(&screen), drafts_sent()), ([0, 0, 1], 1));
		screen.press(REPLACE);
		assert_eq!(screen.title(), "Walk around the park");
	}

	/// The draft can be saved by then, and opened from the list, where nothing
	/// offers to fill it.
	#[test]
	fn an_ai_draft_that_arrives_for_a_saved_action_still_asks() {
		let mut screen = blank();
		let l10n = L10n::new(&[]);
		describe(&mut screen);
		screen.type_title("Film the river");
		enter(&mut screen, l10n.editor_place_pin(), "Westminster Bridge");
		enter(
			&mut screen,
			l10n.editor_verifier_prompt_label(),
			"The river is visible.",
		);
		screen.press(DRAFT);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press(REPLACE);
		screen.type_title("Film the river twice");
		server_answers::<SaveAction>(Ok(DraftSaved {
			id: "river".into(),
			revision: 1,
		}));
		screen.press(SAVE);
		screen.navigation.navigate(Route::Create);
		screen.ui.pump();
		screen.settle();
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.title(), "Film the river twice");
		assert_eq!(asks(&screen), [0, 0, 1]);
		screen.press(KEEP);
		assert_eq!(screen.title(), "Film the river twice");
		// The page doesn't move under the button. The next visit is without them.
		assert_eq!(screen.buttons(&[DESCRIBE, TEMPLATES]), [1, 1]);
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.buttons(&[DESCRIBE, TEMPLATES]), [0, 0]);
	}

	/// Nothing else has it, and nothing was drafted from it yet.
	#[test]
	fn a_description_that_was_not_used_is_still_there_in_the_saved_draft() {
		let mut screen = blank();
		let l10n = L10n::new(&[]);
		let starters = [DESCRIBE, TEMPLATES];
		let description = |screen: &Screen| {
			let field = Finder::aria_role(Role::TextBox, DESCRIBE);
			screen.ui.find(&field).unwrap().props.value.clone()
		};
		describe(&mut screen);
		screen.type_title("Film the river");
		enter(&mut screen, l10n.editor_place_pin(), "Westminster Bridge");
		enter(
			&mut screen,
			l10n.editor_verifier_prompt_label(),
			"The river is visible.",
		);
		save(&mut screen, 1);

		// The second time the server couldn't draft anything from it.
		for _ in 0..2 {
			screen.open_from_list("river", DraftStatus::Draft);
			let typed = description(&screen);
			assert_eq!(typed.as_deref(), Some("Walk around a park near you"));
			// Emptying it moves nothing either.
			enter(&mut screen, DESCRIBE, "");
			assert_eq!(screen.buttons(&starters), [1, 1]);
			enter(&mut screen, DESCRIBE, "Walk around a park near you");
			screen.press(DRAFT);
			server_answers::<DraftActionFromPrompt>(Err(FnError::Network("offline".into())));
			screen.press(REPLACE);
			screen.settle();
			assert_eq!(screen.shows(FAILED), 1);
		}

		screen.press(DRAFT);
		server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
		screen.press(REPLACE);
		screen.settle();
		assert_eq!(screen.title(), "Walk around the park");
		assert_eq!(screen.buttons(&starters), [1, 1]);
		// Until it's saved, "Draft ready" is there to be read.
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.shows(READY), 1);
		assert_eq!(screen.buttons(&starters), [1, 1]);
		save(&mut screen, 2);
		screen.open_from_list("river", DraftStatus::Draft);
		assert_eq!(screen.title(), "Walk around the park");
		assert_eq!(screen.shows(READY), 0);
		assert_eq!(screen.buttons(&starters), [0, 0]);
	}

	/// "Draft ready" can be the only reason that they're there, and each of these
	/// buttons takes it away.
	#[test]
	fn the_ways_to_start_do_not_go_away_under_a_button_that_is_pressed() {
		for pressed in [DESCRIBE, DRAFT, SAVE] {
			let mut screen = blank();
			let l10n = L10n::new(&[]);
			screen.type_title("Film the river");
			enter(&mut screen, l10n.editor_place_pin(), "Westminster Bridge");
			enter(
				&mut screen,
				l10n.editor_verifier_prompt_label(),
				"The river is visible.",
			);
			save(&mut screen, 1);
			describe(&mut screen);
			server_answers::<DraftActionFromPrompt>(Ok(drafted("Walk around the park", None)));
			screen.press(DRAFT);
			screen.press(REPLACE);
			screen.settle();
			screen.open_from_list("river", DraftStatus::Draft);
			assert_eq!(screen.shows(READY), 1, "{pressed}");

			if pressed == SAVE {
				save(&mut screen, 2);
			} else {
				screen.press(pressed);
			}
			assert_eq!(screen.shows(READY), 0, "{pressed}");
			assert_eq!(screen.buttons(&[DESCRIBE, TEMPLATES]), [1, 1], "{pressed}");
			if pressed != DRAFT {
				screen.open_from_list("river", DraftStatus::Draft);
				assert_eq!(screen.buttons(&[DESCRIBE, TEMPLATES]), [0, 0], "{pressed}");
			}
		}
	}

	#[test]
	fn the_question_is_read_out_right_under_the_button_and_hands_the_focus_back() {
		let mut screen = blank();
		screen.type_title("Film the river");
		let find = |screen: &Screen, name: &str| screen.ui.find(&button(name)).unwrap();
		choose(&mut screen, LAKE);
		let asked = Finder::aria_role(Role::Alert, WITH_LAKE);
		let asked = screen.ui.find(&asked).unwrap().frame;
		let lake = find(&screen, LAKE);
		let gap = asked.y - (lake.frame.y + lake.frame.height);
		assert!((0.0..=16.0).contains(&gap), "{gap}");
		assert!(find(&screen, SQUATS).frame.y > find(&screen, KEEP).frame.y);
		assert_eq!(screen.scrolls().len(), 1);
		// The button keeps the focus, and the answers come next.
		assert_eq!(lake.props.focus_request, None);

		screen.press(KEEP);
		let kept = find(&screen, LAKE).props.focus_request;
		assert!(kept.is_some());

		// The list closes behind a template, up to the button that opens it.
		screen.press(LAKE);
		screen.press(REPLACE);
		assert!(find(&screen, TEMPLATES).props.focus_request > kept);
	}
}
