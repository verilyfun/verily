//! What still needs fixing before an action can be saved, and where it is on
//! the form. The limits here repeat the server's so that an ordinary mistake
//! is caught beside its field, but the server still has the last word.

use leptoskit::native::Live;
use leptoskit::prelude::{
	Element, FocusRequest, Gesture, Get, Reveal, RwSignal, ScrollAlign, Set, TextArea, View,
};
use verily_api::DraftSchedule;

use super::rules;
use crate::chrome;
use crate::l10n::{L10n, use_l10n};
use crate::model::ProofKind;
use crate::state::remember;
use crate::theme;

/// Everything on the form that can have a problem. Adding one doesn't compile
/// until it has a name for the summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spot {
	Title,
	Description,
	Place,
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
	Refund,
}

impl Issue {
	pub fn text(self, l10n: &L10n) -> String {
		match self {
			Self::Empty => l10n.editor_field_required(),
			Self::TooLong { by } => {
				return l10n.editor_text_too_long(i64::try_from(by).unwrap_or(i64::MAX));
			}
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
			Self::WholeNumber => l10n.editor_whole_number_invalid(),
			Self::Amount => l10n.editor_reward_amount_invalid(),
			Self::AmountTooLarge => l10n.editor_reward_amount_too_large(),
			Self::NoRewards => l10n.funding_unavailable(),
			Self::Payouts => l10n.editor_reward_max_payouts_invalid(),
			Self::Wins { most } => return l10n.editor_reward_max_wins_invalid(most),
			Self::EndsTooSoon => l10n.editor_reward_end_too_soon(),
			Self::EndsTooLate => l10n.editor_reward_end_too_late(),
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
}

#[derive(Clone, Default)]
struct Shown {
	problems: Vec<Problem>,
	/// The server found them, so checking the form again can't settle them.
	refused: bool,
	/// Where the page scrolled to. Fixing it must not scroll to the next one.
	first: Option<Spot>,
}

impl Problems {
	pub fn new(key: &str) -> Self {
		Self {
			shown: remember(&format!("{key}.problems"), Shown::default),
			// The server can answer after the screen that asked was rebuilt.
			reveal: remember(&format!("{key}.reveal"), Reveal::new).get(),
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

	/// Drops a problem once its field changes, until the next check.
	pub fn clear(self, spot: Spot) {
		self.keep(|problem| (problem.spot != spot).then_some(problem));
	}

	/// Choosing other proofs answers whatever the server refused about them.
	pub fn clear_refused_proofs(self) {
		if self.shown.get().refused {
			self.keep(|problem| {
				(!matches!(problem.spot, Spot::Proofs | Spot::Proof(..))).then_some(problem)
			});
		}
	}

	/// Fixing one field can settle another: an earlier opening makes a closing
	/// date right, and dropping a proof takes its fields away. `check` is only
	/// asked while there is something to settle, and never adds a problem.
	pub fn settle(self, check: impl FnOnce() -> Vec<Problem>) {
		let shown = self.shown.get();
		if shown.refused || shown.problems.is_empty() {
			return;
		}
		let left = check();
		self.keep(|problem| left.iter().find(|now| now.spot == problem.spot).copied());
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
				.on_change(move |next| {
					self.clear(spot);
					on_change(next);
				})
				.build(),
		)
	}

	/// The field at `spot` with room for several lines, and for more as they are
	/// written. Its whole frame takes the focus.
	pub fn text_area(
		self,
		spot: Spot,
		value: String,
		on_change: impl Fn(&str) + Send + Sync + 'static,
	) -> Element {
		let focus = FocusRequest::new();
		self.found(
			spot,
			chrome::framed(
				spot.label(&use_l10n()).to_owned(),
				View().gesture(Gesture::tap().on_end(move |_| focus.request())),
				TextArea()
					.focus_on(focus)
					.class(theme::INPUT)
					.class("min-h-28 leading-[1.45]")
					.class(theme::ink())
					.value(value)
					.on_change(move |next: &str| {
						self.clear(spot);
						on_change(next);
					}),
				self.at(spot),
			),
		)
	}

	/// The `choices` at `spot`, which name themselves, with what's wrong under
	/// them.
	pub fn choices(self, spot: Spot, choices: Element) -> Element {
		let error = self.at(spot);
		let choices = match &error {
			Some(error) => choices.aria_described_by([error.id.clone()]),
			None => choices,
		};
		self.found(spot, chrome::FieldError::under(error, choices))
	}

	/// Scrolls to `element` when it holds the first problem.
	fn found(self, spot: Spot, element: Element) -> Element {
		if self.shown.get().first == Some(spot) {
			element.reveal_on(self.reveal, ScrollAlign::Center)
		} else {
			element
		}
	}
}

#[cfg(test)]
pub(super) mod tests {
	use leptoskit::native::{Invalid, NativeKind, Role};
	use leptoskit::query::use_query_client;
	use leptoskit::rpc::client::query_scope;
	use leptoskit_testing::{Finder, Widget};

	use super::*;
	use crate::Route;
	use crate::editor::schedule::dates::tests as dates;
	use crate::editor::status::tests::{LOAD, PUBLISH, SAVE, Screen, action};
	use crate::model::{ActionTemplateItem, DraftInput, DraftStatus, VerilyAppRow};
	use crate::ops::{GetDraft, ListMyApps, ListTemplates};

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
				let save = screen.ui.find(&crate::partner_test::button(SAVE)).unwrap();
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

	pub(in crate::editor) fn river_club() -> VerilyAppRow {
		VerilyAppRow {
			id: "club".into(),
			name: "River Club".into(),
			slug: "river-club".into(),
			webhook_url: None,
			webhook_signed: true,
			signing_secret_version: None,
			previous_secret_until_unix: None,
			active: true,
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
		for label in ["Latitude", "Longitude"] {
			assert_eq!(
				wrong(&screen, label).as_deref(),
				Some("Enter both latitude and longitude to set the pin.")
			);
		}
		let radius = screen
			.ui
			.find(&Finder::aria_role(
				Role::RadioGroup,
				"Radius around the place",
			))
			.unwrap();
		assert_eq!(
			radius.props.aria().description.as_deref(),
			Some("Choose a radius for the location check.")
		);
		assert_eq!(
			summary(&screen).as_deref(),
			Some("4 things to fix, starting with What people do.")
		);
	}

	#[test]
	fn the_page_scrolls_to_the_first_problem_once_for_each_try() {
		let mut screen = Screen::editing(ready());
		let asked = |screen: &Screen| {
			let form = screen.ui.surface();
			let mut left = Vec::from_iter(form.root());
			let mut serials = Vec::new();
			while let Some(id) = left.pop() {
				serials.extend(form.props(id).reveal.map(|reveal| reveal.serial));
				left.extend(form.children(id));
			}
			serials
		};
		assert!(asked(&screen).is_empty());
		enter(&mut screen, TITLE, "");
		enter(&mut screen, PLACE, "");
		screen.press(SAVE);
		let first = asked(&screen);
		assert_eq!(first.len(), 1);
		// Fixing it leaves the page where it is.
		enter(&mut screen, TITLE, "Photograph the river");
		assert_eq!(asked(&screen), first);
		screen.press(SAVE);
		let second = asked(&screen);
		assert_eq!(second.len(), 1);
		assert!(second > first);
	}

	#[test]
	fn an_earlier_notice_does_not_come_back_once_a_problem_is_fixed() {
		const SAVE_FIRST: &str = "Save your changes before you publish.";
		let mut screen = Screen::editing(ready());
		enter(&mut screen, TITLE, "Film the river");
		screen.press(PUBLISH);
		assert_eq!(screen.shows(SAVE_FIRST), 1);
		enter(&mut screen, PLACE, "");
		screen.press(SAVE);
		assert_eq!(screen.shows(SAVE_FIRST), 0);
		enter(&mut screen, PLACE, "Westminster Bridge");
		assert_eq!(summary(&screen), None);
		assert_eq!(screen.shows(SAVE_FIRST), 0);
	}

	#[test]
	fn a_reminder_to_save_goes_once_nothing_is_left_to_save() {
		const SAVE_FIRST: &str = "Save your changes before you publish.";
		let mut screen = Screen::editing(ready());
		enter(&mut screen, TITLE, "Film the river");
		screen.press(PUBLISH);
		enter(&mut screen, PLACE, "");
		enter(&mut screen, PLACE, "Westminster Bridge");
		assert_eq!(screen.shows(SAVE_FIRST), 1);
		enter(&mut screen, TITLE, "Photograph the river");
		assert_eq!(screen.shows(SAVE_FIRST), 0);
	}

	#[test]
	fn what_to_do_with_a_filled_form_stays_while_the_creator_goes_through_it() {
		const READY: &str = "Draft ready. Check every field before you save.";
		let mut screen = Screen::open(Route::NewAction);
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<ListTemplates>(),
				ListTemplates {}.into(),
				vec![ActionTemplateItem {
					id: "river".into(),
					title: "Photograph a river".into(),
					summary: String::new(),
					category: "nature".into(),
					place_name: "Any bridge".into(),
					radius_meters: 100,
					proofs: vec![ProofKind::Photo],
					proof_rules: Vec::new(),
					motion: None,
				}],
			);
		});
		screen.press("Or start from a template");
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
