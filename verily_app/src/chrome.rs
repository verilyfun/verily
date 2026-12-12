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
use leptoskit::prelude::Heading as NativeHeading;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::ScrollView;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextInput;
use leptoskit::prelude::View;
use leptoskit::view;
use verily_ink::sketches;

use crate::theme;
use crate::theme::Role;

/// One page of the notebook: it scrolls, keeps the gutter, and spaces its
/// groups. The paper itself is the root layout's.
#[component]
pub fn Page(children: Children) -> Element {
	view! {
		<ScrollView role=AccessibilityRole::Main class=format!("{} {}", theme::PANE, theme::TYPE)>
			<View class=format!("{} {}", theme::COLUMN, theme::SHEET)>{children}</View>
		</ScrollView>
	}
}

/// The display line at the top of a page, with its explanation under it.
#[component]
pub fn Heading(text: impl Into<String>, #[prop(optional, into)] body: Option<String>) -> Element {
	let text = text.into();
	view! {
		<View class="gap-2">
			<NativeHeading aria_level=1 class=format!("{} {}", theme::HEADLINE, theme::ink())>
				{text}
			</NativeHeading>
			{body.map(|body| view! { <Muted text=body /> })}
		</View>
	}
}

/// A plain promise in display type.
#[component]
pub fn Display(text: impl Into<String>) -> Element {
	let text = text.into();
	view! {
		<NativeHeading aria_level=1 class=format!("{} {}", theme::DISPLAY, theme::ink())>
			{text}
		</NativeHeading>
	}
}

/// A section or card title.
#[component]
pub fn Title(text: impl Into<String>) -> Element {
	let text = text.into();
	view! {
		<NativeHeading aria_level=2 class=format!("{} {}", theme::TITLE, theme::ink())>
			{text}
		</NativeHeading>
	}
}

/// Body copy in ink.
#[component]
pub fn Body(text: impl Into<String>) -> Element {
	let text = text.into();
	view! { <Text class=format!("{} {}", theme::BODY, theme::ink())>{text}</Text> }
}

/// Secondary copy.
#[component]
pub fn Muted(text: impl Into<String>) -> Element {
	let text = text.into();
	view! { <Text class=format!("{} {}", theme::BODY, theme::muted())>{text}</Text> }
}

/// A short status word or place name.
#[component]
pub fn Label(text: impl Into<String>) -> Element {
	let text = text.into();
	view! { <Text class=format!("{} {}", theme::LABEL, theme::ink())>{text}</Text> }
}

/// A soft sheet of oatmeal paper or lifted plum.
#[component]
pub fn Card(#[prop(default = 1)] seed: i64, children: Children) -> Element {
	let _ = seed;
	view! { <View class=format!("{} {} {}", theme::CARD, theme::RAISED, theme::ink())>{children}</View> }
}

/// A sheet in the role’s wash.
/// Text on it stays ink.
#[component]
pub fn RoleCard(role: Role, #[prop(default = 1)] seed: i64, children: Children) -> Element {
	let _ = seed;
	view! { <View class=format!("{} {} {}", theme::CARD, role.surface(), theme::ink())>{children}</View> }
}

/// A status chip in a role's colours, always with its word.
#[component]
pub fn Chip(role: Role, text: impl Into<String>, #[prop(default = 1)] seed: i64) -> Element {
	let _ = seed;
	let text = text.into();
	view! {
		<View class=format!("{} {}", theme::CHIP, role.surface())>
			<Text class=format!("{} {}", theme::LABEL, theme::ink())>{text}</Text>
		</View>
	}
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
	view! {
		<Pressable
			accessibility_label=label.clone()
			enabled=!disabled
			class=format!(
				"self-start items-center justify-center min-h-11 rounded-2xl px-5 py-3 {} {background} {}",
				theme::BUTTON,
				if disabled { "opacity-50" } else { theme::PRESS },
			)
			on:press=on_press
		>
			<Text class=format!("text-base font-bold text-center max-w-full {foreground}")>
				{label}
			</Text>
		</Pressable>
	}
}

/// A labelled text field with a fine keyline.
#[component]
pub fn Field(
	label: impl Into<String>,
	value: impl Into<String>,
	on_change: impl Fn(&str) + Send + Sync + 'static,
	#[prop(optional, into)] placeholder: Option<String>,
	#[prop(optional)] disabled: bool,
	#[prop(default = 1)] seed: i64,
) -> Element {
	let label = label.into();
	let _ = seed;
	view! {
		<View class="w-full min-w-0 gap-2">
			<Text class=format!("{} {}", theme::LABEL, theme::ink()) aria_hidden=true>
				{label.clone()}
			</Text>
			<View class=theme::FRAME class=if disabled { "opacity-70" } else { "" }>
				<TextInput
					class=format!("{} {}", theme::INPUT, theme::ink())
					aria_label=label
					value=value
					placeholder=placeholder.unwrap_or_default()
					enabled=!disabled
					on:change=on_change
				/>
			</View>
		</View>
	}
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
	view! {
		<View class="flex flex-row items-center gap-3 min-h-11">
			{mark}
			<View class="flex-1 min-w-0 gap-1">
				<Body text=text />
				{detail.map(|detail| view! { <Muted text=detail /> })}
			</View>
		</View>
	}
}

/// A page that is still loading.
#[component]
pub fn Loading(text: impl Into<String>) -> Element {
	view! { <View role=AccessibilityRole::Status><Muted text=text.into() /></View> }
}

/// A load that failed, with the way to try again.
#[component]
pub fn Failed(
	title: impl Into<String>,
	retry: impl Into<String>,
	on_retry: impl Fn() + Send + Sync + 'static,
) -> Element {
	view! {
		<Card seed=91>
			<Title text=title.into() />
			<Quiet label=retry.into() on_press=on_retry />
		</Card>
	}
}

/// Nothing here yet: a picture, what that means, and what to do.
#[component]
pub fn Empty(
	title: impl Into<String>,
	body: impl Into<String>,
	#[prop(optional)] picture: Option<Element>,
) -> Element {
	view! {
		<Card seed=93>
			{picture.map(|picture| view! { <View class="items-center">{picture}</View> })}
			<Title text=title.into() />
			<Muted text=body.into() />
		</Card>
	}
}

/// A stable seed for a record, so its artwork stays consistent whenever
/// it is drawn.
#[must_use]
pub fn seed_for(id: &str) -> i64 {
	id.bytes()
		.fold(7_i64, |seed, byte| (seed * 31 + i64::from(byte)) % 10_007)
}
