//! The notebook's parts: pages, type, cards, chips, buttons, fields, and the
//! proof checklist, all drawn with Verily's Skribble pen.
//!
//! Screens build from these, so the look lives in one place: soft paper,
//! washes behind the colour roles, ink for the one filled button,
//! and vermilion only on a verified tick or stamp.

use leptoskit::component;
use leptoskit::native::Role as AccessibilityRole;
use leptoskit::prelude::Children;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Heading as NativeHeading;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::ScrollView;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextInput;
use leptoskit::prelude::View;
use verily_ink::sketches;

use crate::theme;
use crate::theme::Role;

/// One page of the notebook: it scrolls, keeps the gutter, and spaces its
/// groups. The paper itself is the root layout's.
#[component]
pub fn Page(children: Children) -> Element {
	ScrollView()
		.role(AccessibilityRole::Main)
		.class(format!("{} {}", theme::PANE, theme::TYPE))
		.child(
			View()
				.class(format!("{} {}", theme::COLUMN, theme::SHEET))
				.children(children),
		)
}

/// The display line at the top of a page, with its explanation under it.
#[component]
pub fn Heading(text: impl Into<String>, #[prop(optional, into)] body: Option<String>) -> Element {
	let text = text.into();
	View()
		.class("gap-2")
		.child(NativeHeading(1, text).class(format!("{} {}", theme::HEADLINE, theme::ink())))
		.children(body.map(Muted))
}

/// A plain promise in display type.
#[component]
pub fn Display(text: impl Into<String>) -> Element {
	let text = text.into();
	NativeHeading(1, text).class(format!("{} {}", theme::DISPLAY, theme::ink()))
}

/// A section or card title.
#[component]
pub fn Title(text: impl Into<String>) -> Element {
	let text = text.into();
	NativeHeading(2, text).class(format!("{} {}", theme::TITLE, theme::ink()))
}

/// Body copy in ink.
#[component]
pub fn Body(text: impl Into<String>) -> Element {
	let text = text.into();
	Text(text).class(format!("{} {}", theme::BODY, theme::ink()))
}

/// Secondary copy.
#[component]
pub fn Muted(text: impl Into<String>) -> Element {
	let text = text.into();
	Text(text).class(format!("{} {}", theme::BODY, theme::muted()))
}

/// A short status word or place name.
#[component]
pub fn Label(text: impl Into<String>) -> Element {
	let text = text.into();
	Text(text).class(format!("{} {}", theme::LABEL, theme::ink()))
}

/// A soft sheet of oatmeal paper or lifted plum.
#[component]
pub fn Card(#[prop(default = 1)] seed: i64, children: Children) -> Element {
	let _ = seed;
	View()
		.class(format!(
			"{} {} {}",
			theme::CARD,
			theme::RAISED,
			theme::ink()
		))
		.children(children)
}

/// A sheet in the role’s wash.
/// Text on it stays ink.
#[component]
pub fn RoleCard(role: Role, #[prop(default = 1)] seed: i64, children: Children) -> Element {
	let _ = seed;
	View()
		.class(format!(
			"{} {} {}",
			theme::CARD,
			role.surface(),
			theme::ink()
		))
		.children(children)
}

/// A status chip in a role's colours, always with its word.
#[component]
pub fn Chip(role: Role, text: impl Into<String>, #[prop(default = 1)] seed: i64) -> Element {
	let _ = seed;
	let text = text.into();
	View()
		.class(format!("{} {}", theme::CHIP, role.surface()))
		.child(Text(text).class(format!("{} {}", theme::LABEL, theme::ink())))
}

/// The full-width primary action with a paper label on ink.
#[component]
pub fn Primary(
	label: impl Into<String>,
	on_press: impl Fn() + Send + Sync + 'static,
	#[prop(optional)] disabled: bool,
	#[prop(default = 1)] seed: i64,
) -> Element {
	let _ = seed;
	button(label.into(), on_press, disabled, true).class("w-full min-h-14")
}

/// A secondary action on a soft wash.
#[component]
pub fn Quiet(
	label: impl Into<String>,
	on_press: impl Fn() + Send + Sync + 'static,
	#[prop(optional)] disabled: bool,
	#[prop(default = 2)] seed: i64,
) -> Element {
	let _ = seed;
	button(label.into(), on_press, disabled, false)
}

/// A choice among several, filled when it is the chosen one.
#[component]
pub fn Choice(
	label: impl Into<String>,
	selected: bool,
	on_press: impl Fn() + Send + Sync + 'static,
	#[prop(default = 5)] seed: i64,
) -> Element {
	let _ = seed;
	button(label.into(), on_press, false, selected).aria_pressed(selected)
}

fn button(
	label: String,
	on_press: impl Fn() + Send + Sync + 'static,
	disabled: bool,
	filled: bool,
) -> Element {
	let (background, foreground) = if filled {
		(
			verily_ink::tone_class("bg", verily_ink::INK_TONE),
			verily_ink::tone_class("text", verily_ink::PAPER),
		)
	} else {
		(theme::SOFT.to_owned(), theme::ink())
	};
	Pressable(label.clone())
		.enabled(!disabled)
		.class(format!(
			"self-start items-center justify-center min-h-11 rounded-2xl px-5 py-3 {} {background} {}",
			theme::BUTTON,
			if disabled { "opacity-50" } else { theme::PRESS },
		))
		.on_press(on_press)
		.child(Text(label).class(format!(
			"text-base font-bold text-center max-w-full {foreground}"
		)))
}

/// A labelled text field with a fine keyline, and what's wrong with it under
/// that.
#[component]
pub fn Field(
	label: impl Into<String>,
	value: impl Into<String>,
	on_change: impl Fn(&str) + Send + Sync + 'static,
	#[prop(optional, into)] placeholder: Option<String>,
	#[prop(optional)] disabled: bool,
	#[prop(default = 1)] seed: i64,
	#[prop(optional_no_strip)] error: Option<FieldError>,
) -> Element {
	let _ = seed;
	framed(
		label.into(),
		View().class(if disabled { "opacity-70" } else { "" }),
		TextInput()
			.class(format!("{} {}", theme::INPUT, theme::ink()))
			.value(value)
			.placeholder(placeholder.unwrap_or_default())
			.enabled(!disabled)
			.on_change(on_change),
		error,
	)
}

/// What's wrong with a field. The id lets its input point at the words, so a
/// screen reader reads them with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
	pub id: String,
	pub text: String,
}

impl FieldError {
	/// `field` with what's wrong close under it. The words look like a label,
	/// so an arrow points up from them, and the room below sets them apart from
	/// the next field.
	pub(crate) fn under(error: Option<Self>, field: Element) -> Element {
		View()
			.class("w-full min-w-0 gap-1")
			.child(field)
			.children(error.map(|error| {
				View()
					.class("flex flex-row items-start gap-1.5 pb-3")
					.child(sketches::arrow_hook(25))
					.child(
						View()
							.class("flex-1 min-w-0")
							.child(Label(error.text).id(error.id)),
					)
			}))
	}
}

/// An `input` inside the keyline `frame`, its label above and its error below.
pub(crate) fn framed(
	label: String,
	frame: Element,
	input: Element,
	error: Option<FieldError>,
) -> Element {
	let input = input.aria_label(label.clone());
	let frame = frame.class(theme::FRAME);
	let (frame, input) = match &error {
		Some(error) => (
			frame.class(theme::flagged()),
			input
				.aria_invalid(true)
				.aria_described_by([error.id.clone()]),
		),
		None => (frame, input),
	};
	View()
		.class("w-full min-w-0 gap-2")
		.child(
			Text(label)
				.class(format!("{} {}", theme::LABEL, theme::ink()))
				.aria_hidden(true),
		)
		.child(FieldError::under(error, frame.child(input)))
}

/// What a checklist row says happened to one plain outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
	/// Still to do: an empty box.
	Open,
	/// Passed: the box gets the vermilion check. Screens pass this once a
	/// proof is in; until then only `Open` is constructed.
	#[allow(dead_code)]
	Done,
}

/// One row of the proof checklist.
#[component]
pub fn ProofRow(
	text: impl Into<String>,
	outcome: Outcome,
	#[prop(optional, into)] detail: Option<String>,
	#[prop(default = 1)] seed: i64,
) -> Element {
	let text = text.into();
	let mark = match outcome {
		Outcome::Done => sketches::tick(seed),
		Outcome::Open => sketches::open_box(seed),
	};
	View()
		.class("flex flex-row items-center gap-3 min-h-11")
		.children(Fragment::new().with(mark))
		.child(
			View()
				.class("flex-1 min-w-0 gap-1")
				.child(Body(text))
				.children(detail.map(Muted)),
		)
}

/// A page that is still loading.
#[component]
pub fn Loading(text: impl Into<String>) -> Element {
	View()
		.role(AccessibilityRole::Status)
		.child(Muted(text.into()))
}

/// A load that failed, with the way to try again.
#[component]
pub fn Failed(
	title: impl Into<String>,
	retry: impl Into<String>,
	on_retry: impl Fn() + Send + Sync + 'static,
) -> Element {
	Card::builder()
		.seed(91)
		.children(
			Fragment::new().with(Title(title)).with(
				Quiet::builder()
					.label(retry.into())
					.on_press(on_retry)
					.build(),
			),
		)
		.build()
}

/// Nothing here yet: a picture, what that means, and what to do.
#[component]
pub fn Empty(
	title: impl Into<String>,
	body: impl Into<String>,
	#[prop(optional)] picture: Option<Element>,
) -> Element {
	Card::builder()
		.seed(93)
		.children(
			Fragment::new()
				.with(picture.map(|picture| View().class("items-center").child(picture)))
				.with(Title(title))
				.with(Muted(body)),
		)
		.build()
}

/// A stable seed for a record, so its artwork stays consistent whenever
/// it is drawn.
#[must_use]
pub fn seed_for(id: &str) -> i64 {
	id.bytes()
		.fold(7_i64, |seed, byte| (seed * 31 + i64::from(byte)) % 10_007)
}
