//! The notebook's parts: pages, type, cards, chips, buttons, fields, and the
//! proof checklist, all drawn with Verily's Skribble pen.
//!
//! Screens build from these, so the look lives in one place: soft paper,
//! washes behind the colour roles, ink for the one filled button,
//! and vermilion only on a verified tick or stamp.

use std::sync::Arc;
use std::time::Duration;

use leptoskit::component;
use leptoskit::native::EventOutcome;
use leptoskit::native::KeyPress;
use leptoskit::native::LinkTarget;
use leptoskit::native::Live;
use leptoskit::native::Role as AccessibilityRole;
use leptoskit::native::TextSpan;
use leptoskit::prelude::Children;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Gesture;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Heading as NativeHeading;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::ScrollView;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextArea;
use leptoskit::prelude::TextInput;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::sleep;
use leptoskit::reactive::Executor;
use leptoskit::yoga::Dimension;
use leptoskit_skribble::FocusIndicator;
use leptoskit_skribble::FocusOutline;
use leptoskit_skribble::WiredRadio;
use leptoskit_skribble::focus;
use leptoskit_skribble::ink;
use leptoskit_skribble::skribble_core::maps::ZOOM_BUTTON_SIZE;
use leptoskit_skribble::skribble_core::maps::zoom_button_drawing;
use verily_ink::sketches;

use crate::l10n::use_l10n;
use crate::scroll;
use crate::theme;
use crate::theme::Role;

/// One page of the notebook: it scrolls, keeps the gutter, and spaces its
/// groups. The paper itself is the root layout's.
#[component]
pub fn Page(children: Children) -> Element {
	scroll::keep(
		ScrollView()
			.role(AccessibilityRole::Main)
			.test_id("page")
			.class(format!("{} {}", theme::PANE, theme::TYPE))
			.child(
				View()
					.class(format!("{} {}", theme::COLUMN, theme::SHEET))
					.children(children),
			),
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

/// A [`Quiet`] button with a `line` under its label, which says more about what a
/// press does. The label alone is its name, and the line describes it. An empty
/// line isn't there at all. `id` is the line's own on the page.
#[component]
pub(crate) fn Explained(
	label: impl Into<String>,
	line: impl Into<String>,
	id: impl Into<String>,
	on_press: impl Fn() + Send + Sync + 'static,
) -> Element {
	let (label, line, id) = (label.into(), line.into(), id.into());
	let button = Pressable(label.clone())
		.class(format!(
			"w-full justify-start gap-1 min-h-11 rounded-2xl px-5 py-3 {} {} {}",
			theme::BUTTON,
			theme::SOFT,
			theme::PRESS
		))
		.on_press(on_press)
		.child(Text(label).class(format!("text-base font-bold max-w-full {}", theme::ink())));
	if line.trim().is_empty() {
		return button;
	}
	// Muted ink is too faint on this wash.
	button
		.aria_described_by([id.clone()])
		.child(Body(line).id(id))
}

/// The guide for creators, from the first idea to the money.
pub(crate) const CREATOR_GUIDE: &str =
	"https://github.com/verilyfun/verily/blob/main/docs/create-a-rewarded-action.md";
/// The part of [`CREATOR_GUIDE`] that sets up an App, step by step.
pub(crate) const APP_GUIDE: &str = "https://github.com/verilyfun/verily/blob/main/docs/create-a-rewarded-action.md#do-it-through-the-api";
/// The reference for App developers: every call, limit and error code.
pub(crate) const APP_REFERENCE: &str =
	"https://github.com/verilyfun/verily/blob/main/docs/platform.md";
/// The part of [`APP_REFERENCE`] about asking somebody for a proof.
pub(crate) const PROOF_REFERENCE: &str = "https://github.com/verilyfun/verily/blob/main/docs/platform.md#2-verify-with-verily-deep-links";

/// An underlined link that leaves Verily. A browser opens it in a new tab, so
/// the screen stays as it was.
#[component]
pub fn OutsideLink(label: impl Into<String>, address: impl Into<String>) -> Element {
	let label = label.into();
	Pressable(label.clone())
		.href(address)
		.target(LinkTarget::NewTab)
		.role(AccessibilityRole::Link)
		.class(format!(
			"self-start justify-center min-h-11 min-w-0 max-w-full {}",
			theme::PRESS
		))
		.child(
			Text("")
				.spans([TextSpan::new(label).underline()])
				.class(format!("{} {}", theme::BODY, theme::ink())),
		)
}

/// The way to Verily's page in the phone's settings.
#[component]
pub fn OpenSettings(seed: i64) -> Element {
	Quiet::builder()
		.label(use_l10n().do_open_settings())
		.on_press(|| Executor::spawn_local(crate::host::open_settings()))
		.seed(seed)
		.build()
}

/// A [`Quiet`] or [`Primary`] button while the request it sent is running: it
/// looks disabled, says that it's unavailable, and ignores every press. It keeps
/// the keyboard focus. A button that is off for another reason is `disabled`.
#[component]
pub fn Waiting(label: impl Into<String>, #[prop(optional)] primary: bool) -> Element {
	let button = if primary {
		Primary(label, || {}, true, 0)
	} else {
		Quiet(label, || {}, true, 0)
	};
	unavailable(button)
}

/// `button`, which does nothing for now and says so.
///
/// A browser takes the keyboard focus from a disabled button, so there this one
/// only says that it's unavailable.
fn unavailable(button: Element) -> Element {
	if cfg!(feature = "native") {
		button.enabled(false)
	} else {
		button.enabled(true).aria_attr("aria-disabled", "true")
	}
}

/// A square button that shows a `sign` and is named `label`, drawn like the zoom
/// buttons on a map. Without `on_press` it has nowhere to go: it's unavailable
/// then, and keeps the keyboard focus.
pub(crate) fn sign_button(
	label: &str,
	sign: &str,
	on_press: Option<impl Fn() + Send + Sync + 'static>,
	seed: i64,
) -> Element {
	let drawing = zoom_button_drawing(seed, theme::PEN);
	let ring = focus::ring_drawing(
		drawing.width,
		drawing.height,
		theme::PEN,
		theme::PEN.ink(),
		focus::BUTTON_RING_RADIUS,
	);
	let outline = FocusOutline::ring_drawn(ring, FocusIndicator::WhileFocusVisible, label);
	let button = Pressable(label)
		.class("shrink-0 items-center justify-center")
		.child(ink::layer(&drawing))
		.child(outline.indicator())
		.child(Text(sign).class("text-2xl font-bold").class(theme::ink()))
		.with_style(|style| {
			style.width = Dimension::Points(ZOOM_BUTTON_SIZE);
			style.height = Dimension::Points(ZOOM_BUTTON_SIZE);
		});
	let button = outline.control(button);
	match on_press {
		Some(on_press) => button.on_press(on_press),
		None => unavailable(button.class("opacity-50").on_press(|| {})),
	}
}

/// How long a copy button says it copied.
const COPIED_FOR: Duration = Duration::from_secs(2);

/// A secondary action that copies `value` and says beside itself how that
/// went.
///
/// `label` names what is copied, such as "Copy key". In a list, `name` says to
/// a screen reader which one, and starts with `label`. `seed` tells this
/// button's outcome from another's, so copy buttons on one screen each need
/// their own. The value goes to the clipboard and nowhere else: the screen
/// remembers only the outcome.
#[component]
pub fn CopyButton(
	value: impl Into<String>,
	label: impl Into<String>,
	name: Option<String>,
	seed: i64,
) -> Element {
	copy_button(value.into(), label.into(), name, seed, write_clipboard)
}

/// A [`CopyButton`] for a link that isn't secret. When the clipboard refuses
/// it, the link is written out beside the button, because the screen doesn't
/// show it anywhere else.
#[component]
pub fn CopyLink(link: impl Into<String>, label: impl Into<String>, seed: i64) -> Element {
	let link = link.into();
	let refused = use_l10n().copy_link_failed(&link);
	copy_or_say(link, label.into(), None, refused, seed, write_clipboard)
}

fn copy_button<F>(
	value: String,
	label: String,
	name: Option<String>,
	seed: i64,
	write: impl Fn(String) -> F + Send + Sync + 'static,
) -> Element
where
	F: Future<Output = bool> + 'static,
{
	let refused = use_l10n().copy_failed().to_owned();
	copy_or_say(value, label, name, refused, seed, write)
}

/// The button, and `refused` beside it once the clipboard didn't take `value`.
fn copy_or_say<F>(
	value: String,
	label: String,
	name: Option<String>,
	refused: String,
	seed: i64,
	write: impl Fn(String) -> F + Send + Sync + 'static,
) -> Element
where
	F: Future<Output = bool> + 'static,
{
	let l10n = use_l10n();
	// The latest press and whether it copied. A late answer or timer from an
	// earlier press no longer matches, so it can't change what is shown.
	let latest = remember_keyed(&seed, || (0_u32, None::<bool>));
	let copy = move || {
		let press = latest.get_untracked().0.wrapping_add(1);
		latest.set((press, None));
		let written = write(value.clone());
		Executor::spawn_local(async move {
			let copied = written.await;
			if latest.try_get_untracked() != Some((press, None)) {
				return;
			}
			latest.set((press, Some(copied)));
			if !copied {
				return;
			}
			sleep(COPIED_FOR).await;
			if latest.try_get_untracked() == Some((press, Some(true))) {
				latest.set((press, None));
			}
		});
	};
	// The live region is there before it has anything to say, so a screen
	// reader hears each change.
	let outcome = Element::text_from(move || {
		match latest.get().1 {
			Some(true) => l10n.copied(),
			Some(false) => &refused,
			None => "",
		}
		.to_owned()
	})
	.class(format!("{} {}", theme::LABEL, theme::ink()))
	.aria_live(Live::Polite);
	let button = Quiet(label, copy, false, seed);
	View()
		.class(theme::ROW)
		.child(match name {
			Some(name) => button.aria_label(name),
			None => button,
		})
		.child(outcome)
}

/// Puts `text` on the device's clipboard. The plugin can't mark it as
/// sensitive, so Android may preview it.
#[cfg(all(target_arch = "wasm32", feature = "native"))]
async fn write_clipboard(text: String) -> bool {
	match leptoskit_plugin_clipboard::guest::Clipboard::new() {
		Ok(clipboard) => clipboard.write_text(&text).await.is_ok(),
		Err(_) => false,
	}
}

/// Puts `text` on the clipboard, which the browser may refuse.
#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
async fn write_clipboard(text: String) -> bool {
	leptoskit_plugin_clipboard::web::write_text(&text)
		.await
		.is_ok()
}

#[cfg(test)]
use crate::partner_test::write_clipboard;

/// Only a browser or a device has a clipboard.
#[cfg(not(any(
	test,
	all(target_arch = "wasm32", any(feature = "native", feature = "web"))
)))]
async fn write_clipboard(_text: String) -> bool {
	false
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

/// One choice of several, as radio buttons named `label` together. Tab stops
/// once, at the chosen one, or at the first while none is. The arrow keys, Home
/// and End choose another and take the focus there, as a browser's own do.
#[component]
pub(crate) fn Radios(
	label: impl Into<String>,
	options: Vec<String>,
	chosen: Option<usize>,
	on_choose: impl Fn(usize) + Send + Sync + 'static,
	seed: i64,
) -> Element {
	let focus = FocusRequest::new();
	let count = options.len();
	let stop = chosen.unwrap_or_default();
	let on_choose = Arc::new(on_choose);
	let choose = Arc::clone(&on_choose);
	View()
		.role(AccessibilityRole::RadioGroup)
		.aria_label(label)
		.on_key(move |key| {
			let Some(next) = option_at(key, stop, count) else {
				return EventOutcome::Unhandled;
			};
			choose(next);
			focus.request();
			EventOutcome::Handled
		})
		.children(
			options
				.into_iter()
				.enumerate()
				.zip(seed..)
				.map(|((index, label), seed)| {
					let on_choose = Arc::clone(&on_choose);
					let radio = WiredRadio::builder()
						.theme(theme::PEN)
						.label(label)
						.selected(chosen == Some(index))
						.seed(seed)
						.on_select(move || on_choose(index))
						.build();
					if index == stop {
						radio.tab_index(0).focus_on(focus)
					} else {
						radio.tab_index(-1)
					}
				}),
		)
}

/// The option that `key` leads to from the one `at` the Tab stop, round and
/// round. A key held with another is the browser's, such as the one to go back.
fn option_at(key: &KeyPress, at: usize, count: usize) -> Option<usize> {
	let last = count.checked_sub(1)?;
	if key.ctrl || key.alt || key.shift || key.meta {
		return None;
	}
	match key.key.as_str() {
		"ArrowRight" | "ArrowDown" => Some((at + 1) % count),
		"ArrowLeft" | "ArrowUp" => Some((at + last) % count),
		"Home" => Some(0),
		"End" => Some(last),
		_ => None,
	}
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
	#[prop(optional_no_strip)] focus: Option<FocusRequest>,
) -> Element {
	let _ = seed;
	let input = TextInput()
		.class(format!("{} {}", theme::INPUT, theme::ink()))
		.value(value)
		.placeholder(placeholder.unwrap_or_default())
		.enabled(!disabled)
		.on_change(on_change);
	framed(
		label.into(),
		View().class(if disabled { "opacity-70" } else { "" }),
		match focus {
			Some(focus) => input.focus_on(focus),
			None => input,
		},
		error,
	)
}

/// Room for two lines of text. `app.css` sets a browser's own by this name.
pub(crate) const TWO_LINES: &str = "min-h-14";

/// A [`Field`] for text that is longer than a line. It has room for several
/// lines, and for more as they are written. A `short` one is mostly a sentence,
/// so it starts with [`TWO_LINES`]. Its whole frame takes the focus.
#[component]
pub fn LongField(
	label: impl Into<String>,
	value: impl Into<String>,
	on_change: impl Fn(&str) + Send + Sync + 'static,
	#[prop(optional, into)] placeholder: Option<String>,
	#[prop(optional)] disabled: bool,
	#[prop(optional)] short: bool,
	#[prop(optional_no_strip)] error: Option<FieldError>,
	#[prop(optional_no_strip)] focus: Option<FocusRequest>,
) -> Element {
	// For a tap on the frame, while nothing else leads the focus here.
	let tapped = FocusRequest::new();
	let focus = focus.unwrap_or(tapped);
	let input = TextArea()
		.focus_on(focus)
		.class(theme::INPUT)
		.class(if short { TWO_LINES } else { "min-h-28" })
		.class("leading-[1.45]")
		.class(theme::ink())
		.value(value)
		.placeholder(placeholder.unwrap_or_default())
		.enabled(!disabled)
		.on_change(on_change);
	let frame = if disabled {
		View().class("opacity-70")
	} else {
		View().gesture(Gesture::tap().on_end(move |_| focus.request()))
	};
	framed(label.into(), frame, input, error)
}

/// What's wrong with a field. The id lets its input point at the words, so a
/// screen reader reads them with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
	pub id: String,
	pub text: String,
	/// Whether a screen reader says it as soon as it's there. Without that,
	/// something else on the page has to.
	pub alert: bool,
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
				let words = Label(error.text).id(error.id);
				View()
					.class("flex flex-row items-start gap-1.5 pb-3")
					.child(sketches::arrow_hook(25))
					.child(View().class("flex-1 min-w-0").child(if error.alert {
						words.role(AccessibilityRole::Alert)
					} else {
						words
					}))
			}))
	}
}

/// An `input` inside the keyline `frame`, its label above and its error below.
fn framed(label: String, frame: Element, input: Element, error: Option<FieldError>) -> Element {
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
		.child(View().class("flex-1 min-w-0").child(Body(text)))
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
	failed(Title(title), retry, on_retry)
}

/// [`Failed`], for a title that takes the focus.
pub(crate) fn failed(
	title: Element,
	retry: impl Into<String>,
	on_retry: impl Fn() + Send + Sync + 'static,
) -> Element {
	Card::builder()
		.seed(91)
		.children(
			Fragment::new().with(title).with(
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

#[cfg(test)]
pub(crate) mod tests {
	use std::sync::Mutex;

	use leptoskit::native::Tristate;
	use leptoskit::prelude::remember;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::partner_test::ButtonState;
	use crate::partner_test::button;
	use crate::partner_test::tester;
	use crate::test_runtime::advance;
	use crate::test_runtime::set_clock;
	use crate::test_runtime::settle;

	/// Presses `key` on the radio button `name`.
	pub(crate) fn press_key(ui: &mut WidgetTester, name: &str, key: KeyPress) {
		let radio = Finder::aria_role(AccessibilityRole::Radio, name);
		ui.press_key(&radio, key).unwrap();
		ui.pump();
	}

	/// Which of the radio buttons `names` Tab stops at, and which is chosen. Tab
	/// passes the others only when they say so.
	pub(crate) fn radios(ui: &WidgetTester, names: &[String]) -> (Vec<usize>, Option<usize>) {
		let all = names.iter().map(|name| {
			let radio = Finder::aria_role(AccessibilityRole::Radio, name.as_str());
			ui.find(&radio).unwrap().props.aria().clone()
		});
		let all: Vec<_> = all.collect();
		let stops = (0..all.len()).filter(|&index| all[index].tab_index != Some(-1));
		let chosen = all
			.iter()
			.position(|aria| aria.checked == Some(Tristate::True));
		(stops.collect(), chosen)
	}

	const COPIED: &str = "Copied";
	const FAILED: &str = "That didn't copy. Select the text instead.";

	/// Two copy buttons on one screen. The clipboard takes only the key.
	fn screen() -> (WidgetTester, Arc<Mutex<Vec<String>>>) {
		let clipboard = Arc::new(Mutex::new(Vec::new()));
		let writes = clipboard.clone();
		let ui = tester(move || {
			let write = {
				let writes = writes.clone();
				move |text: String| {
					let taken = text == "made-up-key";
					writes.lock().unwrap().push(text);
					std::future::ready(taken)
				}
			};
			View()
				.child(copy_button(
					"made-up-key".into(),
					"Copy key".into(),
					None,
					1,
					write.clone(),
				))
				.child(copy_button(
					"made-up-secret".into(),
					"Copy secret".into(),
					None,
					2,
					write,
				))
		});
		(ui, clipboard)
	}

	fn press(ui: &mut WidgetTester, name: &str) {
		ui.tap(&button(name)).unwrap();
		settle();
		ui.pump();
	}

	fn shown(ui: &WidgetTester, text: &str) -> usize {
		ui.find_all(&Finder::text(text)).len()
	}

	#[test]
	fn an_outside_link_wraps_and_is_tall_enough_to_tap() {
		const WORDS: &str = "Every call, limit and error code, and then some more words";
		let mut ui = tester(|| {
			View()
				.class(theme::STACK)
				.child(OutsideLink(WORDS, APP_REFERENCE))
		});
		ui.resize(390.0, 600.0).unwrap();
		ui.pump();
		let link = Finder::aria_role(AccessibilityRole::Link, WORDS);
		// Whoever reads there keeps the screen they were on.
		let target = ui.find(&link).unwrap().props.link_target();
		assert_eq!(target, LinkTarget::NewTab);
		let wide = ui.find(&link).unwrap().frame;
		assert!(wide.height >= 44.0, "{wide:?}");
		ui.resize(200.0, 600.0).unwrap();
		ui.pump();
		let narrow = ui.find(&link).unwrap().frame;
		assert!(
			narrow.width <= 200.0 && narrow.height > wide.height,
			"{narrow:?}"
		);
		let text = ui.find(&Finder::text(WORDS)).unwrap();
		assert_eq!(text.props.spans.as_ref().unwrap()[0].underline, Some(true));
	}

	/// The anchor that GitHub gives a heading.
	fn anchor(heading: &str) -> String {
		heading
			.to_lowercase()
			.chars()
			.filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
			.map(|c| if c == ' ' { '-' } else { c })
			.collect()
	}

	#[test]
	fn each_address_names_a_file_and_heading_of_this_repository() {
		let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
		for (address, heading) in [
			(CREATOR_GUIDE, None),
			(APP_GUIDE, Some("Do it through the API")),
			(APP_REFERENCE, None),
			(PROOF_REFERENCE, Some("2. Verify with Verily (deep links)")),
		] {
			let path = address
				.strip_prefix("https://github.com/verilyfun/verily/blob/main/")
				.expect(address);
			let (path, section) = match path.split_once('#') {
				Some((path, section)) => (path, Some(section)),
				None => (path, None),
			};
			assert_eq!(section, heading.map(anchor).as_deref(), "{address}");
			let file = std::fs::read_to_string(root.join(path)).expect(address);
			let Some(heading) = heading else { continue };
			// A `#` in a block of code is a comment, not a heading.
			let mut code = false;
			let found = file.lines().any(|line| {
				code ^= line.starts_with("```");
				let words = line.trim_start_matches('#');
				// Without a space after its signs, GitHub shows a heading as plain words.
				!code
					&& words.len() < line.len()
					&& words.starts_with(' ')
					&& words.trim() == heading
			});
			assert!(found, "{address}");
		}
	}

	#[test]
	fn round_corners_leave_a_browser_its_focus_ring() {
		let ours = include_str!("../../assets/app.css");
		for focused in [":focus-visible", ":has(> :focus-visible)"] {
			let start = format!("\n[data-lk-root] {focused} {{\n");
			let (_, rule) = ours.split_once(&start).expect(&start);
			let (rule, _) = rule.split_once('}').unwrap();
			assert!(rule.contains("\tclip-path: none;\n"), "{start}{rule}");
		}
	}

	/// The focus goes along, or the next key would start from the last one again.
	#[test]
	fn radio_buttons_are_one_tab_stop_and_the_keys_choose_among_them() {
		let mut ui = tester(|| {
			let chosen = remember(|| Some(1));
			Radios::builder()
				.label("Radius")
				.options(vec!["10 m".into(), "25 m".into(), "50 m".into()])
				.chosen(chosen.get())
				.on_choose(move |index| chosen.set(Some(index)))
				.seed(1)
				.build()
		});
		let names = ["10 m", "25 m", "50 m"].map(str::to_owned);
		assert_eq!(radios(&ui, &names), (vec![1], Some(1)));
		let mut at = 1;
		let mut asked = None;
		for (key, next) in [
			("ArrowRight", 2),
			("ArrowDown", 0),
			("ArrowLeft", 2),
			("ArrowUp", 1),
			("Home", 0),
			("End", 2),
		] {
			press_key(&mut ui, &names[at], KeyPress::new(key));
			assert_eq!(radios(&ui, &names), (vec![next], Some(next)), "{key}");
			let radio = Finder::aria_role(AccessibilityRole::Radio, names[next].as_str());
			let focus = ui.find(&radio).unwrap().props.focus_request;
			assert!(focus > asked, "{key}");
			(at, asked) = (next, focus);
		}
		// The browser's own: on a Mac the first goes back a page.
		let radio = Finder::aria_role(AccessibilityRole::Radio, names[at].as_str());
		for key in [KeyPress::new("ArrowLeft").meta(), KeyPress::new("Tab")] {
			assert!(ui.press_key(&radio, key).is_err());
		}
		assert_eq!(radios(&ui, &names), (vec![2], Some(2)));
	}

	#[test]
	fn a_waiting_button_looks_disabled_and_ignores_presses() {
		let mut ui = tester(|| {
			View()
				.child(Quiet("Off", || panic!("pressed"), true, 1))
				.child(Waiting("Sending", false))
				.child(Primary("Shut", || panic!("pressed"), true, 1))
				.child(Waiting("Starting", true))
		});
		for (off, busy) in [("Off", "Sending"), ("Shut", "Starting")] {
			let off = ui.find(&button(off)).unwrap();
			let waiting = ui.find(&button(busy)).unwrap();
			assert_eq!(ButtonState::of(&off), ButtonState::Disabled);
			assert_eq!(ButtonState::of(&waiting), ButtonState::BUSY);
			assert_eq!(waiting.props.opacity, off.props.opacity);
			assert_eq!(waiting.frame.height, off.frame.height);
			// A phone doesn't deliver a press to it at all.
			let pressed = ui.tap(&button(busy));
			assert_eq!(pressed.is_err(), cfg!(feature = "native"));
		}
	}

	#[test]
	fn a_copy_is_announced_and_the_button_returns_to_normal() {
		set_clock(0);
		let (mut ui, clipboard) = screen();
		let quiet = ui.semantics();
		assert_eq!(quiet.matches("polite").count(), 2, "{quiet}");
		press(&mut ui, "Copy key");
		assert_eq!(*clipboard.lock().unwrap(), ["made-up-key"]);
		assert_eq!((shown(&ui, COPIED), shown(&ui, FAILED)), (1, 0));
		assert!(ui.find(&button("Copy key")).is_ok());

		advance(COPIED_FOR);
		ui.pump();
		assert_eq!(ui.semantics(), quiet);
	}

	#[test]
	fn a_failed_copy_says_so_beside_its_own_button_until_the_next_try() {
		let (mut ui, clipboard) = screen();
		press(&mut ui, "Copy secret");
		press(&mut ui, "Copy key");
		assert_eq!((shown(&ui, COPIED), shown(&ui, FAILED)), (1, 1));
		press(&mut ui, "Copy secret");
		assert_eq!(shown(&ui, FAILED), 1);
		assert_eq!(
			*clipboard.lock().unwrap(),
			["made-up-secret", "made-up-key", "made-up-secret"]
		);
	}

	#[test]
	fn the_copied_value_never_reaches_the_screen() {
		let (mut ui, _) = screen();
		press(&mut ui, "Copy key");
		press(&mut ui, "Copy secret");
		let seen = ui.tree() + &ui.semantics();
		assert!(!seen.contains("made-up"), "{seen}");
	}
}
