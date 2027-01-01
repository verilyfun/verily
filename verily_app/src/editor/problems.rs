//! What still needs fixing before an action can be saved, and where it is on
//! the form. The limits here repeat the server's so that an ordinary mistake
//! is caught beside its field, but the server still has the last word.

use leptoskit::native::Live;
use leptoskit::prelude::{Element, FocusRequest, Get, Reveal, RwSignal, ScrollAlign, Set, View};
use verily_api::DraftSchedule;

use super::rules;
use crate::chrome;
use crate::l10n::{L10n, use_l10n};
use crate::model::ProofKind;
use crate::state::remember;

/// Everything on the form that can have a problem. Adding one doesn't compile
/// until it has a name for the summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spot {
	Title,
	Description,
	Place,
	/// The pin, while neither coordinate says anything.
	Pin,
	Latitude,
	Longitude,
	Radius,
	/// Which proofs were chosen.
	Proofs,
	Proof(ProofKind, Part),
	TimeZone,
	Opens,
	Closes,
	Capacity,
	Amount,
	Payouts,
	Wins,
	Ends,
	Refund,
}

/// The parts of one proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
	Name,
	Instructions,
	Shortest,
	Longest,
	/// What Verily should check.
	Check,
	/// How many reps to count.
	Reps,
	App,
	Motion,
}

impl Spot {
	/// The phone movement, which has its own part of the form.
	pub const MOTION: Self = Self::Proof(ProofKind::Movement, Part::Motion);

	/// The label over the field.
	pub fn label(self, l10n: &L10n) -> &'static str {
		match self {
			Self::Title => l10n.editor_title_label(),
			Self::Description => l10n.editor_description_label(),
			Self::Place => l10n.editor_place_pin(),
			Self::Pin => l10n.editor_pin_label(),
			Self::Latitude => l10n.editor_latitude_label(),
			Self::Longitude => l10n.editor_longitude_label(),
			Self::Radius => l10n.editor_radius_semantic(),
			Self::Proofs => l10n.editor_proof_heading(),
			Self::Proof(_, part) => match part {
				Part::Name => l10n.editor_proof_title_label(),
				Part::Instructions => l10n.editor_proof_instructions_label(),
				Part::Shortest => l10n.editor_min_seconds_label(),
				Part::Longest => l10n.editor_max_seconds_label(),
				Part::Check => l10n.editor_verifier_prompt_label(),
				Part::Reps => l10n.editor_movement_target_label(),
				Part::App => l10n.editor_app_picker_label(),
				Part::Motion => l10n.editor_motion_type_label(),
			},
			Self::TimeZone => l10n.editor_time_zone_label(),
			Self::Opens => l10n.editor_opens_label(),
			Self::Closes => l10n.editor_closes_label(),
			Self::Capacity => l10n.editor_max_completions_label(),
			Self::Amount => l10n.editor_reward_amount_label(),
			Self::Payouts => l10n.editor_reward_max_payouts_label(),
			Self::Wins => l10n.editor_reward_max_wins_label(),
			Self::Ends => l10n.editor_reward_ends_label(),
			Self::Refund => l10n.editor_reward_refund_semantic(),
		}
	}

	/// Where to look. Every proof has the same labels, so its heading tells
	/// them apart.
	fn name(self, l10n: &L10n) -> String {
		let label = self.label(l10n);
		match self {
			Self::Proof(kind, _) => l10n.editor_fix_in_proof(label, rules::heading(kind, l10n)),
			_ => label.to_owned(),
		}
	}

	/// Ties the words under a field to its input.
	fn id(self) -> String {
		// The debug name is already unique, but an id can't hold spaces.
		format!("fix-{self:?}").replace(|c: char| !c.is_ascii_alphanumeric(), "-")
	}
}

/// What's wrong. Adding one doesn't compile until it has words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Issue {
	Empty,
	TooLong {
		by: usize,
	},
	NoPin,
	Coordinates,
	HalfAPin,
	Radius,
	NoProof,
	/// The server refused a proof without saying which part.
	Proof,
	Seconds,
	Check,
	Reps,
	RepsWontFit {
		most: u32,
	},
	App,
	Motion,
	TimeZone,
	Date,
	/// No whole day, in the fields for one.
	DateUnfinished,
	ClosesFirst,
	/// It has closed already, so nobody could earn its reward.
	ClosesPassed,
	/// It has closed already, so it can't go live.
	Closed,
	WholeNumber,
	Amount,
	AmountTooLarge,
	NoRewards,
	Payouts,
	Wins {
		most: i64,
	},
	EndsTooSoon,
	EndsTooLate,
	/// Payouts end before anybody could have earned one.
	EndsBeforeOpening,
	Refund,
}

impl Issue {
	pub fn text(self, l10n: &L10n) -> String {
		match self {
			Self::Empty => l10n.editor_field_required(),
			Self::TooLong { by } => {
				return l10n.editor_text_too_long(i64::try_from(by).unwrap_or(i64::MAX));
			}
			Self::NoPin => l10n.editor_pin_missing(),
			Self::Coordinates => l10n.editor_coordinates_invalid(),
			Self::HalfAPin => l10n.editor_place_missing(),
			Self::Radius => l10n.editor_radius_invalid(),
			Self::NoProof => l10n.editor_proof_none(),
			Self::Proof => l10n.editor_proof_invalid(),
			Self::Seconds => l10n.editor_seconds_invalid(),
			Self::Check => l10n.editor_verifier_prompt_invalid(),
			Self::Reps => l10n.editor_movement_target_invalid(),
			Self::RepsWontFit { most } => {
				return l10n.editor_movement_target_too_many(i64::from(most));
			}
			Self::App => l10n.editor_app_missing(),
			Self::Motion => l10n.editor_motion_choose(),
			Self::TimeZone => l10n.editor_time_zone_invalid(),
			Self::Date => l10n.editor_date_invalid(),
			Self::DateUnfinished => l10n.editor_date_unfinished(),
			Self::ClosesFirst => l10n.editor_closes_before_opens(),
			Self::ClosesPassed => l10n.editor_closes_passed(),
			Self::Closed => l10n.hub_draft_closed(),
			Self::WholeNumber => l10n.editor_whole_number_invalid(),
			Self::Amount => l10n.editor_reward_amount_invalid(),
			Self::AmountTooLarge => l10n.editor_reward_amount_too_large(),
			Self::NoRewards => l10n.funding_unavailable(),
			Self::Payouts => l10n.editor_reward_max_payouts_invalid(),
			Self::Wins { most } => return l10n.editor_reward_max_wins_invalid(most),
			Self::EndsTooSoon => l10n.editor_reward_end_too_soon(),
			Self::EndsTooLate => l10n.editor_reward_end_too_late(),
			Self::EndsBeforeOpening => l10n.editor_reward_end_before_opening(),
			Self::Refund => l10n.editor_refund_range(),
		}
		.to_owned()
	}
}

/// One thing to fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Problem {
	pub spot: Spot,
	pub issue: Issue,
}

impl Problem {
	pub const fn new(spot: Spot, issue: Issue) -> Self {
		Self { spot, issue }
	}

	/// Whether it's only wrong while there's a reward.
	pub fn needs_reward(self) -> bool {
		matches!(self.spot, Spot::Amount | Spot::Ends) || self.issue == Issue::ClosesPassed
	}

	/// Whether the pin isn't all there yet.
	const fn lacks_pin(self) -> bool {
		matches!(self.issue, Issue::NoPin | Issue::HalfAPin)
	}
}

/// What passed a check. What didn't joins the problems already `found`, so
/// that the rest of the form is still checked.
pub(super) fn passed<T>(checked: Result<T, Vec<Problem>>, found: &mut Vec<Problem>) -> Option<T> {
	checked.map_err(|problems| found.extend(problems)).ok()
}

/// How many characters the server takes once it has trimmed the text.
#[derive(Clone, Copy)]
pub(super) struct Length {
	optional: bool,
	characters: usize,
}

impl Length {
	pub const TITLE: Self = Self::NAME;
	pub const DESCRIPTION: Self = Self {
		optional: true,
		characters: 4000,
	};
	/// A place's name, or a proof's.
	pub const NAME: Self = Self {
		optional: false,
		characters: 128,
	};
	pub const INSTRUCTIONS: Self = Self {
		characters: 1000,
		..Self::NAME
	};

	pub fn check(self, spot: Spot, text: &str) -> Option<Problem> {
		let text = text.trim();
		let issue = if text.is_empty() {
			(!self.optional).then_some(Issue::Empty)
		} else {
			let by = text.chars().count().saturating_sub(self.characters);
			(by > 0).then_some(Issue::TooLong { by })
		};
		issue.map(|issue| Problem::new(spot, issue))
	}
}

/// Where the server's refusal of the terms it was `sent` belongs, when its
/// code says. Text the safety policy refused never gets a field, because that
/// would hint at what tripped it.
pub(super) fn refused(code: &str, sent: Option<&DraftSchedule>) -> Vec<Problem> {
	let (spot, issue) = match code {
		"invalidTimeZone" => (Spot::TimeZone, Issue::TimeZone),
		"invalidActionWindow" => (Spot::Closes, Issue::ClosesFirst),
		"invalidCapacity" => (Spot::Capacity, Issue::WholeNumber),
		"invalidProofRule" | "unsupportedProof" => (Spot::Proofs, Issue::Proof),
		"invalidMotion" => (Spot::MOTION, Issue::Motion),
		"appUnavailable" => (Spot::Proof(ProofKind::App, Part::App), Issue::App),
		"rewardsUnavailable" => (Spot::Amount, Issue::NoRewards),
		"rewardEndsBeforeOpening" => (Spot::Ends, Issue::EndsBeforeOpening),
		"rewardAfterClosing" => (Spot::Closes, Issue::ClosesPassed),
		"draftClosed" => (Spot::Closes, Issue::Closed),
		// It doesn't say which, so ask about every date that was sent.
		"invalidScheduleDate" => {
			return sent.map_or_else(Vec::new, |terms| {
				[
					(Spot::Opens, &terms.opens_at),
					(Spot::Closes, &terms.closes_at),
					(Spot::Ends, &terms.expires_at),
				]
				.into_iter()
				.filter(|(_, date)| date.is_some())
				.map(|(spot, _)| Problem::new(spot, Issue::Date))
				.collect()
			});
		}
		_ => return Vec::new(),
	};
	vec![Problem::new(spot, issue)]
}

/// The problems on show since the creator last tried to save or publish.
#[derive(Clone, Copy)]
pub(super) struct Problems {
	shown: RwSignal<Shown>,
	reveal: Reveal,
	focus: FocusRequest,
}

#[derive(Clone, Default)]
struct Shown {
	problems: Vec<Problem>,
	/// The server found them, so checking the form again can't settle them.
	refused: bool,
	/// Where the page scrolled to, or the focus went since. Fixing it must not
	/// scroll to the next one.
	first: Option<Spot>,
}

impl Problems {
	pub fn new(key: &str) -> Self {
		Self {
			shown: remember(&format!("{key}.problems"), Shown::default),
			// The server can answer after the screen that asked was rebuilt.
			reveal: remember(&format!("{key}.reveal"), Reveal::new).get(),
			focus: remember(&format!("{key}.first"), || FocusRequest::new()).get(),
		}
	}

	/// Replaces what's on show with what a check of the form `found`.
	pub fn show(self, found: Vec<Problem>) {
		self.set(found, false);
	}

	/// Shows what the server refused.
	pub fn refuse(self, found: Vec<Problem>) {
		self.set(found, true);
	}

	fn set(self, problems: Vec<Problem>, refused: bool) {
		let first = problems.first().map(|problem| problem.spot);
		self.shown.set(Shown {
			problems,
			refused,
			first,
		});
		if first.is_some() {
			self.reveal.request();
		}
	}

	/// Takes the focus to the first problem, from a button that went away. Returns
	/// whether there is one.
	pub fn focus(self) -> bool {
		let is_wrong = !self.shown.get().problems.is_empty();
		if is_wrong {
			self.focus.request();
		}
		is_wrong
	}

	/// Takes the focus to what is at `spot`, whether or not it has a problem.
	pub fn lead_to(self, spot: Spot) {
		let mut shown = self.shown.get();
		shown.first = Some(spot);
		self.shown.set(shown);
		self.focus.request();
	}

	/// Drops a problem once its field changes, until the next check.
	pub fn clear(self, spot: Spot) {
		self.keep(|problem| (problem.spot != spot).then_some(problem));
	}

	/// Choosing other proofs answers whatever the server refused about them.
	pub fn clear_refused_proofs(self) {
		self.clear_refused(|problem| matches!(problem.spot, Spot::Proofs | Spot::Proof(..)));
	}

	/// Without a reward, nothing that the server refused about it is left.
	pub fn clear_refused_reward(self) {
		self.clear_refused(Problem::needs_reward);
	}

	fn clear_refused(self, is_settled: impl Fn(Problem) -> bool) {
		if self.shown.get().refused {
			self.keep(|problem| (!is_settled(problem)).then_some(problem));
		}
	}

	/// Fixing one field can settle another: an earlier opening makes a closing
	/// date right, and dropping a proof takes its fields away. `check` is only
	/// asked while there is something to settle, and never adds a problem. A pin
	/// that's still missing moves to where the rest of it goes.
	pub fn settle(self, check: impl FnOnce() -> Vec<Problem>) {
		let shown = self.shown.get();
		if shown.refused || shown.problems.is_empty() {
			return;
		}
		let left = check();
		self.keep(|problem| {
			let same = left.iter().find(|now| now.spot == problem.spot);
			let rest = || {
				left.iter()
					.find(|now| problem.lacks_pin() && now.lacks_pin())
			};
			same.or_else(rest).copied()
		});
	}

	fn keep(self, change: impl Fn(Problem) -> Option<Problem>) {
		let mut shown = self.shown.get();
		let left = shown.problems.iter().copied().filter_map(change).collect();
		if shown.problems != left {
			shown.problems = left;
			self.shown.set(shown);
		}
	}

	/// The line by the buttons: where to look while there is something to fix,
	/// and any `notice`. It's announced, since the fields can be out of sight.
	pub fn line(self, notice: &str) -> Element {
		let notice = (!notice.is_empty()).then(|| notice.to_owned());
		View().aria_live(Live::Polite).children(
			self.summary()
				.into_iter()
				.chain(notice)
				.map(|line| chrome::Body(line).class("mb-3"))
				.collect::<Vec<_>>(),
		)
	}

	fn summary(self) -> Option<String> {
		let l10n = use_l10n();
		let problems = self.shown.get().problems;
		// A long list is quicker to follow down the page than to read here.
		let named = if problems.len() > 3 {
			1
		} else {
			problems.len()
		};
		let fields = problems[..named]
			.iter()
			.map(|problem| problem.spot.name(&l10n))
			.reduce(|fields, next| l10n.editor_fix_list(&fields, &next))?;
		let count = i64::try_from(problems.len()).unwrap_or(i64::MAX);
		Some(l10n.editor_fix_errors(count, &fields))
	}

	/// Whether the field at `spot` has a problem on show.
	pub fn is_at(self, spot: Spot) -> bool {
		let shown = self.shown.get();
		shown.problems.iter().any(|problem| problem.spot == spot)
	}

	/// What to say under the field at `spot`.
	pub fn at(self, spot: Spot) -> Option<chrome::FieldError> {
		let l10n = use_l10n();
		self.shown
			.get()
			.problems
			.iter()
			.find(|problem| problem.spot == spot)
			.map(|problem| chrome::FieldError {
				id: spot.id(),
				text: problem.issue.text(&l10n),
				// The line by the buttons is announced.
				alert: false,
			})
	}

	/// The text field at `spot`.
	pub fn field(
		self,
		spot: Spot,
		value: impl Into<String>,
		disabled: bool,
		on_change: impl Fn(&str) + Send + Sync + 'static,
	) -> Element {
		self.found(
			spot,
			chrome::Field::builder()
				.label(spot.label(&use_l10n()))
				.value(value)
				.disabled(disabled)
				.error(self.at(spot))
				.focus(self.focus_at(spot))
				.on_change(move |next| {
					self.clear(spot);
					on_change(next);
				})
				.build(),
		)
	}

	/// The field at `spot` with room for several lines, and for more as they are
	/// written. Its whole frame takes the focus. A proof has two of these, which
	/// mostly say one sentence, so they start with two lines.
	pub fn text_area(
		self,
		spot: Spot,
		value: String,
		on_change: impl Fn(&str) + Send + Sync + 'static,
	) -> Element {
		self.found(
			spot,
			chrome::LongField::builder()
				.label(spot.label(&use_l10n()))
				.value(value)
				.error(self.at(spot))
				.focus(self.focus_at(spot))
				.short(matches!(spot, Spot::Proof(..)))
				.on_change(move |next| {
					self.clear(spot);
					on_change(next);
				})
				.build(),
		)
	}

	/// The `choices` at `spot`, or a map, which name themselves, with what's wrong
	/// under them.
	pub fn choices(self, spot: Spot, choices: Element) -> Element {
		let error = self.at(spot);
		let choices = match &error {
			Some(error) => choices.aria_described_by([error.id.clone()]),
			None => choices,
		};
		let choices = match self.focus_at(spot) {
			Some(focus) => choices.focus_on(focus),
			None => choices,
		};
		self.found(spot, chrome::FieldError::under(error, choices))
	}

	/// Scrolls to `element` when it holds the first problem.
	fn found(self, spot: Spot, element: Element) -> Element {
		if self.is_first(spot) {
			element.reveal_on(self.reveal, ScrollAlign::Center)
		} else {
			element
		}
	}

	/// What takes the focus to `spot` when it has the first problem. It belongs on
	/// what has the name: around that, typing does nothing.
	fn focus_at(self, spot: Spot) -> Option<FocusRequest> {
		self.is_first(spot).then_some(self.focus)
	}

	fn is_first(self, spot: Spot) -> bool {
		self.shown.get().first == Some(spot)
	}
}

#[cfg(test)]
pub(super) mod tests {
	use std::time::Duration;

	use leptoskit::native::{Invalid, NativeKind, Role};
	use leptoskit::query::use_query_client;
	use leptoskit::rpc::FnError;
	use leptoskit_testing::{Finder, Widget};

	use super::*;
	use crate::Route;
	use crate::editor::place::{self, Pin};
	use crate::editor::replace::tests::TEMPLATES;
	use crate::editor::schedule::dates::tests as dates;
	use crate::editor::status::tests::{
		LOAD, PREVIEW, PUBLISH, SAVE, Screen, action, server_answers_late, times_sent,
	};
	use crate::model::{
		ActionTemplateItem, DraftInput, DraftRecurrence, DraftStatus, VerilyAppRow,
	};
	use crate::ops::{GetDraft, ListMyApps, ListTemplates, PublishAction, SaveAction};
	use crate::partner_test::{button, tester};
	use crate::state::query_scope;
	use crate::test_runtime::{advance, set_clock};

	const TITLE: &str = "Title";
	const PLACE: &str = "Where the action happens";
	const CHECK: &str = "What Verily should check";
	const OPENS: &str = "Opens";
	const CLOSES: &str = "Closes";
	const AMOUNT: &str = "Per completion (USDC)";
	const PAYOUTS: &str = "Number of payouts";
	const EMPTY: &str = "Fill this in.";
	const CHECK_LENGTH: &str = "Describe what to check in 10 to 2,000 characters.";
	const ENDS: &str = "Payouts end";
	const DATE: &str = "That isn't a date we can read. Use YYYY-MM-DD, and HH:MM for the time.";
	const ORDER: &str = "It has to close after it opens.";
	pub(in crate::editor) const NO_TIME: &str = "People need at least an hour to earn this once it opens. Choose a later end, or an earlier opening.";
	pub(in crate::editor) const PASSED: &str =
		"This date has passed, so nobody could earn the reward. Choose a later one.";
	pub(in crate::editor) const CLOSED: &str =
		"Its closing date has passed. Choose a later one before you publish it.";
	const FUND_FIRST: &str = "Fund the reward to publish this action.";
	const INCOMPLETE: &str = "Enter an amount and the number of payouts to see the total.";

	/// A draft with nothing left to fix.
	pub(in crate::editor) fn ready() -> DraftInput {
		let mut draft = action(DraftStatus::Draft);
		draft.proof_rules[0].check = crate::model::ProofCheck::Media {
			prompt: "The river and one bank are visible.".into(),
			local_check: None,
		};
		draft
	}

	/// A date is a group of choices, with its own fields when those are open.
	fn is_date(label: &str) -> bool {
		[OPENS, CLOSES, ENDS].contains(&label)
	}

	fn field(screen: &Screen, label: &str) -> Widget {
		if is_date(label) {
			return dates::group(screen, label);
		}
		screen
			.ui
			.find(&Finder::aria_role(Role::TextBox, label))
			.unwrap()
	}

	fn enter(screen: &mut Screen, label: &str, text: &str) {
		if is_date(label) {
			return dates::enter(screen, label, text);
		}
		screen
			.ui
			.enter_text(&Finder::aria_role(Role::TextBox, label), text)
			.unwrap();
		screen.ui.pump();
	}

	/// What is wrong with a field: the words right under it, which are also
	/// what assistive technology reads for the input.
	fn wrong(screen: &Screen, label: &str) -> Option<String> {
		let input = field(screen, label);
		let aria = input.props.aria();
		// What describes a date is what the form understood, unless it's wrong.
		let flagged = aria.described_by.iter().any(|id| id.starts_with("fix-"));
		let said = aria.description.clone().filter(|_| flagged);
		assert_eq!(
			aria.invalid
				.is_some_and(|invalid| invalid != Invalid::False),
			said.is_some() && !is_date(label),
			"{label}"
		);
		if let Some(text) = &said {
			let bottom = input.frame.y + input.frame.height;
			assert!(
				screen
					.ui
					.find_all(&Finder::text(text.as_str()))
					.iter()
					.any(|note| (bottom..bottom + 24.0).contains(&note.frame.y)),
				"{label}: {text}"
			);
		}
		said
	}

	#[test]
	fn whole_sentences_can_be_read_where_they_are_written() {
		let mut screen = Screen::editing(ready());
		let long = "Take one photo from the summit that shows the city below. ".repeat(6);
		for label in ["What people do for it", CHECK, "What people do"] {
			enter(&mut screen, label, "One photo.");
			let short = field(&screen, label);
			enter(&mut screen, label, &long);
			let grown = field(&screen, label);
			assert_eq!(grown.kind, NativeKind::TextArea, "{label}");
			assert_eq!(grown.props.value.as_deref(), Some(long.as_str()));
			assert!(
				grown.frame.height > short.frame.height,
				"{label}: {:?} {:?}",
				short.frame,
				grown.frame
			);
		}
	}

	/// They mostly hold one sentence, so the page stays short. More of it is never
	/// out of sight.
	#[test]
	fn the_texts_of_a_proof_start_with_two_lines_and_the_description_with_more() {
		const LINE: f32 = 16.0 * 1.45;
		let mut screen = Screen::editing(ready());
		for (label, start) in [
			("What people do for it", 56.0),
			(CHECK, 56.0),
			("What people do", 112.0),
		] {
			for short in ["", "One photo."] {
				enter(&mut screen, label, short);
				let height = field(&screen, label).frame.height;
				assert!((height - start).abs() < 0.5, "{label} {short:?}: {height}");
				assert!(height >= 2.0 * LINE, "{label}");
			}
			let long = ["Show the river."; 9].join("\n");
			enter(&mut screen, label, &long);
			let grown = field(&screen, label).frame.height;
			assert!(grown > 9.0 * LINE - 0.5, "{label}: {grown}");
		}
	}

	/// A browser that can't let a field grow keeps the room it had.
	#[test]
	fn a_browser_starts_with_two_lines_only_where_a_field_grows() {
		let two_lines = chrome::TWO_LINES;
		let ours = include_str!("../../../assets/app.css");
		let grows = "\tfield-sizing: content;\n\tmin-height: 8rem;\n";
		let small = format!(
			"\n@supports (field-sizing: content) {{\n\t[data-lk-root] textarea.{two_lines} \
			 {{\n\t\tmin-height: 4.5rem;\n"
		);
		let (before, _) = ours.split_once(&small).expect(&small);
		assert!(before.contains(grows));
		assert_eq!(ours.matches(two_lines).count(), 1);
	}

	/// Around it, typing would do nothing, and a screen reader wouldn't say which
	/// field it is.
	#[test]
	fn the_focus_goes_to_the_field_that_has_the_name() {
		for (spot, role, kind) in [
			(Spot::Capacity, Role::TextBox, NativeKind::TextInput),
			(Spot::Description, Role::TextBox, NativeKind::TextArea),
			(Spot::Proofs, Role::Group, NativeKind::View),
		] {
			let mut ui = tester(move || {
				let problems = Problems::new("editor");
				let field = match kind {
					NativeKind::TextInput => problems.field(spot, "", false, |_| {}),
					NativeKind::TextArea => problems.text_area(spot, String::new(), |_| {}),
					_ => {
						let choices = View().role(Role::Group).child(chrome::Muted("Photo"));
						problems.choices(spot, choices.aria_label(spot.label(&use_l10n())))
					}
				};
				let refuse = move || {
					problems.refuse(vec![Problem::new(spot, Issue::Empty)]);
					assert!(problems.focus());
				};
				View()
					.child(chrome::Quiet("Publish", refuse, false, 1))
					.child(field)
			});
			ui.tap(&button("Publish")).unwrap();
			let label = spot.label(&L10n::new(&[]));
			let named = ui.find(&Finder::aria_role(role, label)).unwrap();
			assert_eq!(named.kind, kind);
			assert!(named.props.focus_request.is_some(), "{label}");
			assert_eq!(named.props.aria().description.as_deref(), Some(EMPTY));

			let page = ui.surface();
			let mut left = Vec::from_iter(page.root());
			let mut asked = 0;
			while let Some(id) = left.pop() {
				asked += usize::from(page.props(id).focus_request.is_some());
				left.extend(page.children(id));
			}
			assert_eq!(asked, 1, "{label}");
		}
	}

	/// The line by the buttons, as a screen reader announces it.
	fn summary(screen: &Screen) -> Option<String> {
		screen
			.ui
			.semantics()
			.lines()
			.filter(|line| line.contains("live=polite") && line.contains(" to fix"))
			.map(|line| line.split('"').nth(1).unwrap().to_owned())
			.next()
			.inspect(|text| {
				let save = screen.ui.find(&button(SAVE)).unwrap();
				let line = screen.ui.find(&Finder::text(text.as_str())).unwrap().frame;
				assert!(line.y < save.frame.y && line.y > save.frame.y - 120.0);
			})
	}

	#[test]
	fn an_empty_form_shows_every_problem_beside_its_field() {
		let mut screen = Screen::open(Route::NewAction);
		assert_eq!(summary(&screen), None);
		assert_eq!(wrong(&screen, TITLE), None);

		screen.press(SAVE);
		assert_eq!(wrong(&screen, TITLE).as_deref(), Some(EMPTY));
		assert_eq!(wrong(&screen, PLACE).as_deref(), Some(EMPTY));
		assert_eq!(wrong(&screen, CHECK).as_deref(), Some(CHECK_LENGTH));
		assert_eq!(wrong(&screen, CLOSES), None);
		// The words belong to the field above them, not to the next label.
		let words = screen.ui.find_all(&Finder::text(EMPTY))[0].frame;
		let above = field(&screen, TITLE).frame;
		let below = screen
			.ui
			.find(&Finder::text("What people do"))
			.unwrap()
			.frame;
		let (gap, room) = (
			words.y - (above.y + above.height),
			below.y - (words.y + words.height),
		);
		assert!(gap > 0.0 && room > gap * 2.0, "{gap} above, {room} below");
		assert_eq!(
			summary(&screen).as_deref(),
			Some(
				"Three things to fix: Title, Where the action happens, What Verily should check under “Take a photo”."
			)
		);

		enter(&mut screen, TITLE, "Photograph the river");
		assert_eq!(wrong(&screen, TITLE), None);
		assert_eq!(wrong(&screen, PLACE).as_deref(), Some(EMPTY));
		assert_eq!(wrong(&screen, CHECK).as_deref(), Some(CHECK_LENGTH));
		assert_eq!(
			summary(&screen).as_deref(),
			Some(
				"Two things to fix: Where the action happens, What Verily should check under “Take a photo”."
			)
		);

		enter(&mut screen, PLACE, "Westminster Bridge");
		enter(&mut screen, CHECK, "The river and one bank.");
		assert_eq!(summary(&screen), None);
		assert_eq!(screen.shows(EMPTY), 0);
	}

	/// Preview and Publish save it first. So they ask for what a save needs, also
	/// when what's stored could still be published.
	#[test]
	fn every_button_that_saves_asks_the_same_of_the_form() {
		set_clock(dates::at(dates::NOW).timestamp_millis());
		let blank = || Screen::open(Route::NewAction);
		let changed = || {
			let hurried = paying(Some("2027-02-10T18:00:00+00:00"), None);
			let mut screen = Screen::editing(hurried);
			enter(&mut screen, TITLE, "Film the river");
			screen
		};
		for (open, says) in [
			(
				&blank as &dyn Fn() -> Screen,
				"Three things to fix: Title, Where the action happens, What Verily should check under “Take a photo”.",
			),
			(&changed, "One thing to fix: Payouts end."),
		] {
			let [saved, previewed, published] = [SAVE, PREVIEW, PUBLISH].map(|name| {
				let mut screen = open();
				screen.press(name);
				assert_eq!(summary(&screen).as_deref(), Some(says), "{name}");
				(screen.ui.semantics(), screen.scrolls().len())
			});
			assert_eq!(saved, previewed, "{says}");
			assert_eq!(saved, published, "{says}");
		}
		assert_eq!(times_sent::<SaveAction>(), 0);
	}

	#[test]
	fn the_summary_reads_well_for_one_and_for_many() {
		let mut screen = Screen::editing(ready());
		enter(&mut screen, TITLE, " ");
		screen.press(SAVE);
		assert_eq!(
			summary(&screen).as_deref(),
			Some("One thing to fix: Title.")
		);

		for label in [PLACE, CHECK] {
			enter(&mut screen, label, "");
		}
		for label in [OPENS, CLOSES] {
			enter(&mut screen, label, "tomorrow");
		}
		// Publishing asks the same of the form as saving does.
		screen.press(PUBLISH);
		assert_eq!(wrong(&screen, OPENS).as_deref(), Some(DATE));
		assert_eq!(
			summary(&screen).as_deref(),
			Some("5 things to fix, starting with Title.")
		);
	}

	#[test]
	fn another_field_can_settle_a_problem() {
		let mut screen = Screen::editing(ready());
		enter(&mut screen, OPENS, "2030-06-12");
		enter(&mut screen, CLOSES, "2030-06-11");
		enter(&mut screen, TITLE, "");
		screen.press(SAVE);
		assert_eq!(wrong(&screen, CLOSES).as_deref(), Some(ORDER));

		enter(&mut screen, OPENS, "2030-06-10");
		assert_eq!(wrong(&screen, CLOSES), None);
		assert_eq!(wrong(&screen, TITLE).as_deref(), Some(EMPTY));
		assert_eq!(
			summary(&screen).as_deref(),
			Some("One thing to fix: Title.")
		);
	}

	/// A saved draft that pays until 18:30 on 10 February 2027.
	fn paying(opens: Option<&str>, closes: Option<&str>) -> DraftInput {
		DraftInput {
			reward_amount: "2.5".into(),
			schedule: Some(DraftSchedule {
				opens_at: opens.map(str::to_owned),
				closes_at: closes.map(str::to_owned),
				expires_at: Some("2027-02-10T18:30:00+00:00".into()),
				..DraftSchedule::default()
			}),
			..ready()
		}
	}

	/// The money would be locked until the refund date, and nobody could get any.
	#[test]
	fn a_reward_that_nobody_has_time_to_earn_is_not_saved_funded_or_published() {
		set_clock(dates::at(dates::NOW).timestamp_millis());
		let l10n = L10n::new(&[]);
		let mut sent = 0;
		for recurrence in [DraftRecurrence::Once, DraftRecurrence::Daily] {
			for (opens, saves, funds) in [
				(None, true, true),
				(Some("2020-01-01T00:00:00+00:00"), true, true),
				(Some("2027-02-10T17:30:00+00:00"), true, true),
				// Whoever saved this before can still fund it: somebody can earn it.
				(Some("2027-02-10T17:30:00.001+00:00"), false, true),
				(Some("2027-02-10T18:29:59.999+00:00"), false, true),
				(Some("2027-02-10T18:30:00+00:00"), false, false),
				(Some("2027-03-01T00:00:00+00:00"), false, false),
			] {
				let when = format!("{recurrence:?} {opens:?}");
				let mut draft = paying(opens, None);
				draft.schedule.as_mut().unwrap().recurrence = recurrence;
				let mut screen = Screen::editing(draft);
				assert_eq!(summary(&screen), None, "{when}");
				let fund = button(l10n.hub_fund());
				let fund = screen.ui.find(&fund).unwrap();
				assert_eq!(fund.props.enabled.unwrap_or(true), funds, "{when}");

				screen.press(PUBLISH);
				let refused = (!funds).then_some(NO_TIME);
				assert_eq!(wrong(&screen, ENDS).as_deref(), refused, "{when}");
				let fund_first = screen.shows(l10n.editor_fund_first());
				assert_eq!(fund_first, usize::from(funds), "{when}");

				screen.press(SAVE);
				let refused = (!saves).then_some(NO_TIME);
				assert_eq!(wrong(&screen, ENDS).as_deref(), refused, "{when}");
				let fix = (!saves).then_some("One thing to fix: Payouts end.");
				assert_eq!(summary(&screen).as_deref(), fix, "{when}");
				screen.settle();
				sent += usize::from(saves);
				assert_eq!(times_sent::<SaveAction>(), sent, "{when}");
			}
		}
		assert_eq!(times_sent::<PublishAction>(), 0);
	}

	#[test]
	fn either_date_gives_people_time_to_earn_a_reward() {
		set_clock(dates::at(dates::NOW).timestamp_millis());
		for (date, to) in [(OPENS, "2027-02-01"), (ENDS, "2027-03-02")] {
			let mut screen = Screen::editing(paying(Some("2027-03-01T00:00:00Z"), None));
			screen.press(SAVE);
			assert_eq!(wrong(&screen, ENDS).as_deref(), Some(NO_TIME));
			enter(&mut screen, date, to);
			assert_eq!(summary(&screen), None, "{date}");
			screen.press(SAVE);
			assert_eq!(summary(&screen), None, "{date}");
		}
	}

	#[test]
	fn an_action_that_closes_before_it_opens_has_one_thing_to_fix() {
		const END: &str = "2027-02-10T18:30:00+00:00";
		set_clock(dates::at(dates::NOW).timestamp_millis());
		for (opens, closes, wrongs) in [
			// Payouts end when it closes, so there's one date to fix.
			("2027-03-01T00:00:00Z", END, [Some(ORDER), None]),
			("2027-02-10T18:00:00Z", END, [None, Some(NO_TIME)]),
		] {
			let mut screen = Screen::editing(paying(Some(opens), Some(closes)));
			screen.press(SAVE);
			let said = [CLOSES, ENDS].map(|date| wrong(&screen, date));
			assert_eq!(said.each_ref().map(Option::as_deref), wrongs, "{opens}");
			screen.settle();
		}
		assert_eq!(times_sent::<SaveAction>(), 0);
	}

	/// Whether the button that funds the reward can be pressed.
	fn can_fund(screen: &Screen) -> bool {
		let fund = button(L10n::new(&[]).hub_fund());
		let fund = screen.ui.find(&fund).unwrap();
		fund.props.enabled.unwrap_or(true)
	}

	#[test]
	fn a_reward_is_not_saved_funded_or_published_once_the_action_has_closed() {
		let l10n = L10n::new(&[]);
		let now = dates::at(dates::NOW);
		set_clock(now.timestamp_millis());
		let mut sent = 0;
		for (closes, open) in [
			(now + Duration::from_secs(20 * 60), true),
			(now + Duration::from_millis(1), true),
			(now, false),
			(now - Duration::from_secs(86_400), false),
		] {
			let mut screen = Screen::editing(paying(None, Some(&closes.to_rfc3339())));
			let refused = (!open).then_some(PASSED);
			assert_eq!(can_fund(&screen), open, "{closes}");
			// The page says why before anything is pressed.
			let why = [
				l10n.editor_reward_closed(),
				l10n.editor_save_before_funding(),
			];
			let why = why.map(|why| screen.shows(why));
			assert_eq!(why, [usize::from(!open), 0], "{closes}");
			for name in [PUBLISH, SAVE] {
				screen.press(name);
				assert_eq!(wrong(&screen, CLOSES).as_deref(), refused, "{closes}");
				assert_eq!(wrong(&screen, ENDS), None, "{closes}");
				let fix = refused.map(|_| "One thing to fix: Closes.");
				assert_eq!(summary(&screen).as_deref(), fix, "{closes}");
			}
			screen.settle();
			sent += usize::from(open);
			assert_eq!(times_sent::<SaveAction>(), sent, "{closes}");
			if !open {
				enter(&mut screen, CLOSES, "2027-02-01");
				assert_eq!(summary(&screen), None);
				screen.press(SAVE);
				screen.settle();
				sent += 1;
				assert_eq!(times_sent::<SaveAction>(), sent, "{closes}");
			}
		}
		assert_eq!(times_sent::<PublishAction>(), 0);

		// One that pays nothing can be saved like that, but it can't go live.
		let mut free = paying(None, Some("2020-01-01T00:00:00+00:00"));
		free.reward_amount.clear();
		free.schedule.as_mut().unwrap().expires_at = None;
		let mut screen = Screen::editing(free);
		screen.press(SAVE);
		screen.settle();
		assert_eq!(times_sent::<SaveAction>(), sent + 1);
		assert_eq!(wrong(&screen, CLOSES), None);
		screen.press(PUBLISH);
		assert_eq!(wrong(&screen, CLOSES).as_deref(), Some(CLOSED));
		assert_eq!(
			summary(&screen).as_deref(),
			Some("One thing to fix: Closes.")
		);
		assert_eq!(screen.buttons(&["Publish now"]), [0]);
		enter(&mut screen, CLOSES, "2027-02-01");
		assert_eq!(wrong(&screen, CLOSES), None);
		assert_eq!(summary(&screen), None);
	}

	#[test]
	fn a_form_that_stays_open_notices_that_the_action_has_closed() {
		let l10n = L10n::new(&[]);
		let now = dates::at(dates::NOW);
		let closes = now + Duration::from_secs(60);
		let draft = paying(None, Some(&closes.to_rfc3339()));
		for name in [SAVE, PUBLISH, l10n.hub_fund()] {
			set_clock(now.timestamp_millis());
			let mut screen = Screen::editing(draft.clone());
			screen.settle();
			// Nothing redraws the page when the minute is over.
			set_clock(closes.timestamp_millis());
			assert!(can_fund(&screen));
			screen.press(name);
			assert_eq!(wrong(&screen, CLOSES).as_deref(), Some(PASSED), "{name}");
			assert!(!can_fund(&screen), "{name}");
			screen.settle();
			assert!(crate::wallet::FUNDING.take().is_none());

			// Its creator typed nothing, so a version from elsewhere still comes in.
			let mut newer = draft.clone();
			newer.revision = Some(2);
			"Film the river".clone_into(&mut newer.title);
			newer.schedule.as_mut().unwrap().closes_at = None;
			screen.later(newer);
			assert_eq!(screen.title(), "Film the river", "{name}");
			assert_eq!(summary(&screen), None, "{name}");
		}
		assert_eq!(times_sent::<SaveAction>(), 0);
	}

	/// The action itself goes on, so only the other date is wrong.
	#[test]
	fn a_form_that_stays_open_notices_that_the_payouts_have_ended() {
		let l10n = L10n::new(&[]);
		let now = dates::at(dates::NOW);
		let ends = now + Duration::from_secs(60);
		for closes in [None, Some("2027-02-10T18:30:00+00:00")] {
			set_clock(now.timestamp_millis());
			let mut draft = paying(None, closes);
			draft.schedule.as_mut().unwrap().expires_at = Some(ends.to_rfc3339());
			let mut screen = Screen::editing(draft);
			screen.settle();
			set_clock(ends.timestamp_millis());
			assert!(can_fund(&screen));
			screen.press(l10n.hub_fund());
			let said = [CLOSES, ENDS].map(|date| wrong(&screen, date));
			let said = said.each_ref().map(Option::as_deref);
			assert_eq!(said, [None, Some("Give it at least an hour.")]);
			let fix = "One thing to fix: Payouts end.";
			assert_eq!(summary(&screen).as_deref(), Some(fix));
			assert!(!can_fund(&screen));
			assert_eq!(screen.shows(l10n.editor_reward_end_passed()), 1);
			screen.settle();
			assert!(crate::wallet::FUNDING.take().is_none());

			enter(&mut screen, ENDS, "2027-02-01");
			assert_eq!(summary(&screen), None);
		}
	}

	#[test]
	fn a_closing_date_that_is_wrong_in_two_ways_is_one_thing_to_fix() {
		const YESTERDAY: &str = "2026-12-25T09:30:00+00:00";
		let now = dates::at(dates::NOW);
		set_clock(now.timestamp_millis());
		for (opens, ends, wrongs) in [
			// It also closes before it opens, which is said first here and on the
			// server.
			(Some("2027-03-01T00:00:00+00:00"), None, [Some(ORDER), None]),
			// The payouts end when it closes, so they get their date from there.
			(None, Some(YESTERDAY), [Some(PASSED), None]),
			(
				Some("2027-03-01T00:00:00+00:00"),
				Some(YESTERDAY),
				[Some(ORDER), None],
			),
			// An end of their own is another date to change.
			(
				None,
				Some("2026-12-24T09:30:00+00:00"),
				[Some(PASSED), Some("Give it at least an hour.")],
			),
		] {
			let mut draft = paying(opens, Some(YESTERDAY));
			if let Some(ends) = ends {
				draft.schedule.as_mut().unwrap().expires_at = Some(ends.into());
			}
			let mut screen = Screen::editing(draft);
			screen.press(SAVE);
			let said = [CLOSES, ENDS].map(|date| wrong(&screen, date));
			assert_eq!(said.each_ref().map(Option::as_deref), wrongs, "{ends:?}");
		}
		assert_eq!(times_sent::<SaveAction>(), 0);
	}

	/// A template has no dates, and a new reward ends in a month.
	#[test]
	fn a_template_cannot_bring_in_a_reward_that_nobody_has_time_to_earn() {
		set_clock(dates::at(dates::NOW).timestamp_millis());
		let mut screen = Screen::open(Route::NewAction);
		enter(&mut screen, OPENS, "2027-03-01");
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<ListTemplates>(),
				ListTemplates {}.into(),
				vec![river_template()],
			);
		});
		screen.press(TEMPLATES);
		screen.press("Photograph a river");
		enter(&mut screen, AMOUNT, "2.5");
		screen.press(SAVE);
		assert_eq!(wrong(&screen, ENDS).as_deref(), Some(NO_TIME));
		screen.settle();
		assert_eq!(times_sent::<SaveAction>(), 0);
	}

	#[test]
	fn the_reward_shows_what_it_costs_in_total() {
		let mut screen = Screen::editing(ready());
		assert_eq!(screen.shows(INCOMPLETE), 0);
		assert_eq!(screen.shows("You lock 25 USDC in escrow"), 0);

		enter(&mut screen, AMOUNT, "2.5");
		assert_eq!(screen.shows("You lock 25 USDC in escrow"), 1);
		enter(&mut screen, PAYOUTS, "3");
		assert_eq!(screen.shows("You lock 7.5 USDC in escrow"), 1);
		for payouts in ["", "0", "2.5", "2049"] {
			enter(&mut screen, PAYOUTS, payouts);
			assert_eq!(screen.shows(INCOMPLETE), 1, "{payouts}");
		}
		enter(&mut screen, PAYOUTS, "3");
		enter(&mut screen, AMOUNT, "two");
		assert_eq!(screen.shows(INCOMPLETE), 1);
		enter(&mut screen, AMOUNT, "");
		assert_eq!(screen.shows(INCOMPLETE), 0);
	}

	#[test]
	fn text_is_held_to_the_length_the_server_takes() {
		use Issue::{Empty, TooLong};
		let check = |length: Length, text: &str| {
			length.check(Spot::Title, text).map(|problem| problem.issue)
		};
		for text in ["", " \n\t"] {
			for length in [Length::TITLE, Length::NAME, Length::INSTRUCTIONS] {
				assert_eq!(check(length, text), Some(Empty));
			}
			assert_eq!(check(Length::DESCRIPTION, text), None);
		}
		for (length, most) in [
			(Length::TITLE, 128),
			(Length::NAME, 128),
			(Length::INSTRUCTIONS, 1000),
			(Length::DESCRIPTION, 4000),
		] {
			// Every script gets as many: one, three, and four bytes each.
			for letter in ["a", "水", "𠮷"] {
				assert_eq!(check(length, &format!(" {} ", letter.repeat(most))), None);
				assert_eq!(
					check(length, &letter.repeat(most + 2)),
					Some(TooLong { by: 2 })
				);
			}
		}
	}

	/// What the server says when it refuses `code`, as the screen takes it.
	fn refuse(screen: &mut Screen, code: &str, sent: Option<&DraftSchedule>) {
		screen
			.owner
			.with(|| Problems::new("editor.river").refuse(refused(code, sent)));
		screen.ui.pump();
	}

	#[test]
	fn a_server_code_lands_on_the_field_it_is_about() {
		let mut draft = ready();
		draft.reward_amount = "2.5".into();
		let sent = DraftSchedule {
			recurrence: crate::model::DraftRecurrence::Daily,
			opens_at: Some("2030-06-12T00:00:00Z".into()),
			expires_at: Some("2030-07-12T00:00:00Z".into()),
			..DraftSchedule::default()
		};
		draft.schedule = Some(sent.clone());
		let mut screen = Screen::editing(draft);
		for (code, fields, text) in [
			(
				"invalidTimeZone",
				&["Time zone for daily resets"][..],
				"That isn't a time zone we know.",
			),
			("invalidScheduleDate", &[OPENS, ENDS], DATE),
			("invalidActionWindow", &[CLOSES], ORDER),
			(
				"invalidCapacity",
				&["Most completions (optional)"],
				"A whole number above zero.",
			),
			(
				"rewardsUnavailable",
				&[AMOUNT],
				"Rewards aren't available on this server yet.",
			),
			("rewardEndsBeforeOpening", &[ENDS], NO_TIME),
			("rewardAfterClosing", &[CLOSES], PASSED),
			("draftClosed", &[CLOSES], CLOSED),
		] {
			refuse(&mut screen, code, Some(&sent));
			for label in [
				"Time zone for daily resets",
				OPENS,
				CLOSES,
				"Most completions (optional)",
				AMOUNT,
				ENDS,
				TITLE,
			] {
				assert_eq!(
					wrong(&screen, label).as_deref(),
					fields.contains(&label).then_some(text),
					"{code}: {label}"
				);
			}
			assert!(summary(&screen).unwrap().contains(fields[0]), "{code}");
			for label in fields {
				enter(&mut screen, label, "2031-01-01");
			}
			assert_eq!(summary(&screen), None, "{code}");
		}
	}

	/// Somebody can put it right before they hear that it was wrong. What's there
	/// then was never refused.
	#[test]
	fn a_refusal_is_not_about_what_was_typed_since() {
		const ZONE: &str = "Time zone for daily resets";
		const CAPACITY: &str = "Most completions (optional)";
		const AGAIN: &str =
			"Part of this action can't be saved yet. Check each step and try again.";
		let l10n = L10n::new(&[]);
		let proof = l10n.editor_proof_title_label();
		for (code, at, about) in [
			("invalidTimeZone", ZONE, &[(ZONE, "Europe/London")][..]),
			(
				"invalidCapacity",
				CAPACITY,
				&[(CAPACITY, "20"), (PAYOUTS, "20")],
			),
			(
				"rewardEndsBeforeOpening",
				ENDS,
				&[
					(ENDS, "2027-02-01"),
					(OPENS, "2027-01-02"),
					(ZONE, "Europe/London"),
				],
			),
			("invalidProofRule", proof, &[(proof, "The far bank")]),
		] {
			let other = (TITLE, "Film the river");
			for (index, (label, text)) in about.iter().copied().chain([other]).enumerate() {
				set_clock(dates::at("2026-12-26T21:00:00+00:00").timestamp_millis());
				let mut screen = Screen::editing(DraftInput {
					reward_amount: "2.5".into(),
					schedule: Some(DraftSchedule {
						recurrence: crate::model::DraftRecurrence::Daily,
						expires_at: Some("2027-01-26T00:00:00Z".into()),
						..DraftSchedule::default()
					}),
					..ready()
				});
				screen.press("Change the time zone");
				server_answers_late::<SaveAction>(Err(FnError::Invalid(code.into())));
				screen.press(SAVE);
				screen.settle();
				enter(&mut screen, label, text);
				advance(Duration::from_secs(1));
				screen.ui.pump();
				let case = format!("{code}: {label}");
				let is_other = index == about.len();
				assert_eq!(summary(&screen).is_some(), is_other, "{case}");
				assert_eq!(screen.shows(AGAIN), usize::from(!is_other), "{case}");
				if at != proof {
					assert_eq!(wrong(&screen, at).is_some(), is_other, "{case}");
				}
			}
		}
	}

	/// A look at the list is no answer to that, before the server refuses the proof or
	/// after it. A pick is one.
	#[test]
	fn a_look_at_what_a_quick_check_finds_leaves_the_proof_refused() {
		let l10n = L10n::new(&[]);
		let look = |screen: &mut Screen| {
			screen.press(l10n.editor_quick_check_task_object());
			screen.press(l10n.editor_quick_show_all());
		};
		for is_late in [false, true] {
			set_clock(dates::at("2026-12-26T21:00:00+00:00").timestamp_millis());
			let mut screen = Screen::editing(ready());
			server_answers_late::<SaveAction>(Err(FnError::Invalid("invalidProofRule".into())));
			screen.press(SAVE);
			screen.settle();
			if !is_late {
				look(&mut screen);
			}
			advance(Duration::from_secs(1));
			screen.ui.pump();
			if is_late {
				look(&mut screen);
			}
			let says = summary(&screen);
			assert_eq!(says.as_deref(), Some("One thing to fix: Proof."));
			screen.press("Bicycle");
			assert_eq!(summary(&screen), None);
		}
	}

	/// Its part of the form goes with the movement, and with the reward. What that
	/// was refused for is gone then, whether it goes before the answer or after it.
	#[test]
	fn a_refusal_is_not_about_what_is_gone_from_the_form() {
		type Change = fn(&mut Screen);
		let unticks: Change = |screen| {
			let movement = L10n::new(&[]).do_proof_motion();
			let choice = Finder::aria_role(Role::Checkbox, movement);
			screen.ui.tap(&choice).unwrap();
			screen.ui.pump();
		};
		let empties: Change = |screen| enter(screen, AMOUNT, " ");
		let both = "Two things to fix: Closes, Payouts end.";
		let closes = "One thing to fix: Closes.";
		for (code, change, says, left) in [
			(
				"invalidMotion",
				unticks,
				"One thing to fix: Movement under “Move the phone”.",
				None,
			),
			(
				"rewardEndsBeforeOpening",
				empties,
				"One thing to fix: Payouts end.",
				None,
			),
			("rewardAfterClosing", empties, closes, None),
			("invalidScheduleDate", empties, both, Some(closes)),
			// Without a reward, it still closes before it opens.
			("invalidActionWindow", empties, closes, Some(closes)),
			(
				"rewardsUnavailable",
				empties,
				"One thing to fix: Per completion (USDC).",
				None,
			),
		] {
			for is_late in [false, true] {
				set_clock(dates::at("2026-12-26T21:00:00+00:00").timestamp_millis());
				let mut draft = ready();
				draft.proofs.push(ProofKind::Movement);
				draft.motion = Some(crate::model::PhoneMotion::Shake { repetitions: 3 });
				let mut screen = Screen::editing(DraftInput {
					reward_amount: "2.5".into(),
					schedule: Some(DraftSchedule {
						closes_at: Some("2027-01-30T00:00:00Z".into()),
						expires_at: Some("2027-01-26T00:00:00Z".into()),
						..DraftSchedule::default()
					}),
					..draft
				});
				server_answers_late::<SaveAction>(Err(FnError::Invalid(code.into())));
				screen.press(SAVE);
				screen.settle();
				if !is_late {
					change(&mut screen);
				}
				advance(Duration::from_secs(1));
				screen.ui.pump();
				if is_late {
					assert_eq!(summary(&screen).as_deref(), Some(says), "{code}");
					change(&mut screen);
				}
				assert_eq!(summary(&screen).as_deref(), left, "{code} {is_late}");
			}
		}
	}

	/// The server has no rewards at all, so it would refuse every other one too.
	#[test]
	fn a_reward_that_is_refused_stays_so_with_another_amount() {
		set_clock(dates::at("2026-12-26T21:00:00+00:00").timestamp_millis());
		let mut draft = ready();
		draft.reward_amount = "2.5".into();
		let mut screen = Screen::editing(draft);
		server_answers_late::<SaveAction>(Err(FnError::Invalid("rewardsUnavailable".into())));
		screen.press(SAVE);
		screen.settle();
		enter(&mut screen, AMOUNT, "3");
		advance(Duration::from_secs(1));
		screen.ui.pump();
		assert!(wrong(&screen, AMOUNT).is_some());
	}

	pub(in crate::editor) fn river_club() -> VerilyAppRow {
		VerilyAppRow {
			id: "club".into(),
			name: "River Club".into(),
			slug: "river-club".into(),
			webhook_url: None,
			webhook_signed: true,
			signing_secret_version: None,
			signing_secret_state: None,
			previous_secret_until_unix: None,
			active: true,
			stopped: false,
			key_prefix: String::new(),
			keys: Vec::new(),
			redirect_uris: Vec::new(),
		}
	}

	#[test]
	fn a_refused_proof_is_pointed_out_until_the_proofs_change() {
		for (code, spot, group, text) in [
			(
				"invalidProofRule",
				Spot::Proofs,
				"Proof",
				"Something about the proof can't be saved. Check each choice below.",
			),
			(
				"unsupportedProof",
				Spot::Proofs,
				"Proof",
				"Something about the proof can't be saved. Check each choice below.",
			),
			(
				"invalidMotion",
				Spot::MOTION,
				"Movement",
				"Choose what the phone should measure.",
			),
			(
				"appUnavailable",
				Spot::Proof(ProofKind::App, Part::App),
				"Your App",
				"Choose the App that confirms this.",
			),
		] {
			let kind = match spot {
				Spot::Proof(kind, _) => kind,
				_ => ProofKind::Photo,
			};
			let mut draft = action(DraftStatus::Draft);
			draft.proofs = vec![kind];
			draft.proof_rules = vec![crate::model::ProofRule::new(kind, "Proof", "Show it.")];
			let mut screen = Screen::editing(draft);
			screen.owner.with(|| {
				use_query_client().set_query_data(
					&query_scope::<ListMyApps>(),
					ListMyApps {}.into(),
					vec![river_club()],
				);
			});
			screen.ui.pump();
			refuse(&mut screen, code, None);
			// Once, even where a hint would say the same.
			assert_eq!(screen.shows(text), 1, "{code}");
			let choices = screen
				.ui
				.find(&Finder::aria_role(Role::Group, group))
				.unwrap();
			assert_eq!(
				choices.props.aria().description.as_deref(),
				Some(text),
				"{code}"
			);
			assert!(summary(&screen).is_some(), "{code}");

			let proof = match kind {
				ProofKind::Photo => "Video",
				ProofKind::App => "App confirms",
				_ => "Photo",
			};
			screen
				.ui
				.tap(&Finder::aria_role(Role::Checkbox, proof))
				.unwrap();
			screen.ui.pump();
			assert_eq!(summary(&screen), None, "{code}");
		}
	}

	/// The last App can go while the form is open. The way to register one takes the
	/// place of the choices then, and their name.
	#[test]
	fn a_refused_app_is_pointed_out_without_any_app_to_choose() {
		let mut draft = action(DraftStatus::Draft);
		draft.proofs = vec![ProofKind::App];
		draft.proof_rules = vec![crate::model::ProofRule::new(
			ProofKind::App,
			"Proof",
			"Come along.",
		)];
		let mut screen = Screen::editing(draft);
		screen.owner.with(|| {
			let mut off = river_club();
			off.active = false;
			use_query_client().set_query_data(
				&query_scope::<ListMyApps>(),
				ListMyApps {}.into(),
				vec![off],
			);
		});
		refuse(&mut screen, "appUnavailable", None);
		screen.owner.with(|| Problems::new("editor.river").focus());
		screen.ui.pump();
		let group = Finder::aria_role(Role::Group, "Your App");
		let group = screen.ui.find(&group).unwrap();
		assert!(group.props.focus_request.is_some());
		let says = group.props.aria().description.clone();
		assert_eq!(says.as_deref(), Some("Choose the App that confirms this."));
		assert_eq!(screen.buttons(&["Manage Apps"]), [1]);
	}

	#[test]
	fn codes_that_name_no_field_stay_by_the_buttons() {
		for code in [
			"unsafeText",
			"invalidRequest",
			"rewardTermsLocked",
			"safetyHold",
			"somethingNew",
			// Without the dates it's about, there is nothing to point at.
			"invalidScheduleDate",
		] {
			assert_eq!(refused(code, None), [], "{code}");
		}
	}

	#[test]
	fn a_long_description_and_a_missing_pin_are_pointed_out_too() {
		let mut draft = ready();
		draft.proofs.push(ProofKind::Presence);
		draft.proof_rules.push(crate::model::ProofRule::new(
			ProofKind::Presence,
			"There",
			"Stand on the bridge.",
		));
		draft.radius_meters = 0;
		let mut screen = Screen::editing(draft);
		let long = "a".repeat(4001);
		enter(&mut screen, "What people do", &long);
		screen.press(SAVE);
		assert_eq!(
			wrong(&screen, "What people do").as_deref(),
			Some("Too long by 1 character.")
		);
		assert_eq!(said(&screen, MAP).as_deref(), Some(NO_PIN));
		assert_eq!(
			said(&screen, RADIUS).as_deref(),
			Some("Choose a radius for the location check.")
		);
		assert_eq!(
			summary(&screen).as_deref(),
			Some("Three things to fix: What people do, Pin on the map, Radius around the place.")
		);

		// The radius is there before the pin only to be put right. The button that
		// does it stays, and so does the focus.
		let pressed = screen.part("Larger radius");
		for _ in 0..2 {
			screen.press("Larger radius");
			assert_eq!(said(&screen, RADIUS), None);
			assert_eq!(screen.part("Larger radius"), pressed);
		}
		assert_eq!(screen.shows("Within 25 m of the pin"), 1);

		// From then on it comes and goes with the pin.
		screen.press("Coordinates");
		enter(&mut screen, "Latitude", "51.507, -0.128");
		assert_eq!(screen.buttons(&["Larger radius"]), [1]);
		enter(&mut screen, "Latitude", "");
		enter(&mut screen, "Longitude", "");
		assert_eq!(screen.buttons(&["Larger radius"]), [0]);
	}

	const MAP: &str = "Map for placing the pin";
	const RADIUS: &str = "Radius around the place";
	const NO_PIN: &str = "Place the pin on the map, so that Verily knows where people have to be.";

	/// What assistive technology reads for the group `name`.
	fn said(screen: &Screen, name: &str) -> Option<String> {
		let group = Finder::aria_role(Role::Group, name);
		let group = screen.ui.find(&group).unwrap();
		group.props.aria().description.clone()
	}

	#[test]
	fn a_missing_pin_is_one_thing_to_fix_until_it_is_placed_in_any_way() {
		type Place = fn(&mut Screen, &L10n);
		let ways: [(&str, Place); 3] = [
			("map", |screen, l10n| {
				let size = (358.0, 286.0);
				screen
					.owner
					.with(|| crate::street_map::Room::new("editor.pin").set(size));
				screen.ui.pump();
				for _ in 0..6 {
					screen.press(l10n.map_zoom_in());
				}
				// Looking around places nothing.
				assert_eq!(said(screen, MAP).as_deref(), Some(NO_PIN));
				let map = Finder::aria_role(Role::Group, MAP);
				let before = screen.focuses(&map, None);
				screen.press(l10n.editor_pin_map_place());
				// The button is gone, so the focus goes to the map.
				screen.focuses(&map, before);
			}),
			("location", |screen, _| {
				let pin = screen.owner.with(|| Pin::new("editor.river"));
				place::tests::find(pin, 51.5, -0.12);
				screen.settle();
			}),
			("coordinates", |screen, l10n| {
				screen.press(l10n.editor_coordinates());
				enter(screen, "Latitude", "51.5074, -0.1278");
			}),
		];
		let l10n = L10n::new(&[]);
		let mut draft = ready();
		draft.proofs.push(ProofKind::Presence);
		draft.proof_rules.push(crate::model::ProofRule::new(
			ProofKind::Presence,
			"There",
			"Stand on the bridge.",
		));
		for (way, place) in ways {
			let mut screen = Screen::editing(draft.clone());
			assert_eq!(screen.shows(l10n.editor_pin_map_find_checked()), 1);
			assert!(screen.scrolls().is_empty());
			screen.press(SAVE);
			assert_eq!(said(&screen, MAP).as_deref(), Some(NO_PIN), "{way}");
			let fix = "One thing to fix: Pin on the map.";
			assert_eq!(summary(&screen).as_deref(), Some(fix), "{way}");
			assert_eq!(screen.scrolls().len(), 1, "{way}");
			// Once, right under the map, where the hint was.
			assert_eq!(screen.shows(NO_PIN), 1, "{way}");
			assert_eq!(screen.shows(l10n.editor_pin_map_find_checked()), 0);
			let map = Finder::aria_role(Role::Group, MAP);
			let frame = screen.ui.find(&map).unwrap().frame;
			let words = screen.ui.find(&Finder::text(NO_PIN)).unwrap().frame;
			let bottom = frame.y + frame.height;
			assert!((bottom..bottom + 24.0).contains(&words.y), "{way}");
			// The fields hold nothing wrong, so they stay closed.
			let latitude = Finder::aria_role(Role::TextBox, "Latitude");
			assert!(screen.ui.find_all(&latitude).is_empty(), "{way}");
			screen
				.owner
				.with(|| assert!(Problems::new("editor.river").focus()));
			screen.ui.pump();
			screen.focuses(&map, None);

			place(&mut screen, &l10n);
			assert_eq!(said(&screen, MAP), None, "{way}");
			assert_eq!(screen.shows(NO_PIN), 0, "{way}");
			assert_eq!(summary(&screen), None, "{way}");
			screen.press(SAVE);
			assert_eq!(summary(&screen), None, "{way}");
		}

		// Half a pin is wrong at the half that's empty.
		let mut screen = Screen::editing(draft);
		screen.press(SAVE);
		screen.press(l10n.editor_coordinates());
		let check = |screen: &Screen, half: bool| {
			let fix = if half {
				"One thing to fix: Longitude."
			} else {
				"One thing to fix: Pin on the map."
			};
			assert_eq!(summary(screen).as_deref(), Some(fix));
			assert_eq!(said(screen, MAP).is_none(), half);
			assert_eq!(wrong(screen, "Latitude"), None);
			let half = half.then_some("Enter both latitude and longitude to set the pin.");
			assert_eq!(wrong(screen, "Longitude").as_deref(), half);
		};
		// It's still one thing to fix, before anybody saves again.
		for text in ["51.5", "", "-", "51.5"] {
			enter(&mut screen, "Latitude", text);
			check(&screen, !text.is_empty());
		}
		screen.press(SAVE);
		check(&screen, true);
		enter(&mut screen, "Latitude", "");
		check(&screen, false);
		enter(&mut screen, "Latitude", "51.507, -0.128");
		assert_eq!(summary(&screen), None);
	}

	#[test]
	fn the_page_scrolls_to_the_first_problem_once_for_each_try() {
		let mut screen = Screen::editing(ready());
		assert!(screen.scrolls().is_empty());
		enter(&mut screen, TITLE, "");
		enter(&mut screen, PLACE, "");
		screen.press(SAVE);
		let first = screen.scrolls();
		assert_eq!(first.len(), 1);
		// Fixing it leaves the page where it is.
		enter(&mut screen, TITLE, "Photograph the river");
		assert_eq!(screen.scrolls(), first);
		screen.press(SAVE);
		let second = screen.scrolls();
		assert_eq!(second.len(), 1);
		assert!(second > first);
	}

	#[test]
	fn an_earlier_notice_does_not_come_back_once_a_problem_is_fixed() {
		set_clock(dates::at(dates::NOW).timestamp_millis());
		let mut screen = Screen::editing(paying(None, None));
		screen.press(PUBLISH);
		assert_eq!(screen.shows(FUND_FIRST), 1);
		enter(&mut screen, PLACE, "");
		screen.press(SAVE);
		assert_eq!(screen.shows(FUND_FIRST), 0);
		enter(&mut screen, PLACE, "Westminster Bridge");
		assert_eq!(summary(&screen), None);
		assert_eq!(screen.shows(FUND_FIRST), 0);
	}

	#[test]
	fn a_reminder_to_fund_goes_once_nothing_is_left_to_fund() {
		set_clock(dates::at(dates::NOW).timestamp_millis());
		let mut screen = Screen::editing(paying(None, None));
		screen.press(PUBLISH);
		enter(&mut screen, PLACE, "");
		enter(&mut screen, PLACE, "Westminster Bridge");
		assert_eq!(screen.shows(FUND_FIRST), 1);
		enter(&mut screen, AMOUNT, "");
		assert_eq!(screen.shows(FUND_FIRST), 0);
		// It's read out, so it doesn't come back with the amount.
		enter(&mut screen, AMOUNT, "2.5");
		assert_eq!(screen.shows(FUND_FIRST), 0);
	}

	fn river_template() -> ActionTemplateItem {
		ActionTemplateItem {
			id: "river".into(),
			title: "Photograph a river".into(),
			summary: String::new(),
			category: "nature".into(),
			place_name: "Any bridge".into(),
			radius_meters: 100,
			proofs: vec![ProofKind::Photo],
			proof_rules: Vec::new(),
			motion: None,
		}
	}

	#[test]
	fn what_to_do_with_a_filled_form_stays_while_the_creator_goes_through_it() {
		const READY: &str = "Draft ready. Check every field before you save.";
		let mut screen = Screen::open(Route::NewAction);
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<ListTemplates>(),
				ListTemplates {}.into(),
				vec![river_template()],
			);
		});
		screen.press(TEMPLATES);
		screen.press("Photograph a river");
		assert_eq!(screen.shows(READY), 1);
		for (label, text) in [(TITLE, ""), (TITLE, "Film a river"), (PLACE, "The Thames")] {
			enter(&mut screen, label, text);
			assert_eq!(screen.shows(READY), 1, "{label} {text:?}");
		}
	}

	#[test]
	fn a_short_idea_is_too_short_only_until_it_says_enough() {
		const TOO_SHORT: &str = "Say a little more: at least 20 characters.";
		let l10n = L10n::new(&[]);
		let mut screen = Screen::open(Route::NewAction);
		screen.press(l10n.editor_prompt_label());
		screen.press(l10n.editor_prompt_action());
		assert_eq!(screen.shows(TOO_SHORT), 1);
		enter(
			&mut screen,
			l10n.editor_prompt_label(),
			"Photograph a river ",
		);
		assert_eq!(screen.shows(TOO_SHORT), 1);
		enter(
			&mut screen,
			l10n.editor_prompt_label(),
			"Photograph a river near you",
		);
		assert_eq!(screen.shows(TOO_SHORT), 0);
	}

	#[test]
	fn a_published_form_has_nothing_left_to_fix() {
		let mut screen = Screen::editing(ready());
		enter(&mut screen, TITLE, "");
		screen.press(SAVE);
		assert!(summary(&screen).is_some());
		screen.answer(action(DraftStatus::Live));
		assert_eq!(summary(&screen), None);
		assert_eq!(wrong(&screen, TITLE), None);
		assert_eq!(field(&screen, TITLE).props.value.as_deref(), Some(""));

		screen.press(LOAD);
		std::thread::sleep(std::time::Duration::from_millis(2));
		screen.answer(action(DraftStatus::Live));
		assert_eq!(
			field(&screen, TITLE).props.value.as_deref(),
			Some("Photograph the river")
		);
	}

	#[test]
	fn a_new_action_is_not_read_until_it_has_been_saved() {
		let mut screen = Screen::open(Route::NewAction);
		let reads = |screen: &Screen| {
			screen.owner.with(|| {
				use_query_client()
					.get_queries_data(&query_scope::<GetDraft>())
					.into_iter()
					.map(|(args, _)| args.get().action_id.clone())
					.collect::<Vec<_>>()
			})
		};
		assert!(reads(&screen).is_empty());

		// What a first save leaves behind.
		screen.owner.with(|| {
			remember("editor.new.0.saved", || None::<String>).set(Some("river".into()));
		});
		screen.ui.pump();
		assert_eq!(reads(&screen), ["river"]);
		screen.answer(action(DraftStatus::Live));
		assert_eq!(screen.shows("Photograph the river is live."), 1);
	}
}
