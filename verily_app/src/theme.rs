//! Verily's look in the app, from `DESIGN.md`: the Skribble pen, the type
//! scale, and the colour roles as Tailwind classes.
//!
//! Each surface and shared ink colour carries
//! its night twin as a `dark:` class, so the app follows the device's
//! appearance on every platform. Screens never write a colour of their own.

use leptoskit_skribble::Palette;
use leptoskit_skribble::Theme;
use leptoskit_skribble::Tone;
use verily_ink::tone_class;

/// The app's pen: plum ink on paper, ink as the filled accent, so the one
/// primary button on a screen is ink on paper and vermilion stays for
/// "verified" and the brand.
pub const PEN: Theme = verily_ink::APP;

/// Display: one plain promise per screen.
pub const DISPLAY: &str = "font-[var(--display)] text-[2.5rem] sm:text-[3.25rem] leading-[1.08] font-extrabold tracking-tight max-w-full";
/// Headline: screen titles and big amounts.
pub const HEADLINE: &str = "font-[var(--display)] text-[1.75rem] sm:text-[2rem] leading-[1.1] font-extrabold tracking-tight max-w-full";
/// Title: action names on cards.
pub const TITLE: &str = "font-[var(--display)] text-xl leading-[1.2] font-extrabold max-w-full";
/// Body: explanations, kept short.
pub const BODY: &str = "font-[var(--body)] text-base leading-[1.45] font-medium max-w-full";
/// Label: chips, place names, status words.
pub const LABEL: &str = "font-[var(--body)] text-sm leading-[1.2] font-bold max-w-full";
/// Standalone numerals and codes keep the size of their surrounding text.
pub const NUMERAL: &str = "font-[var(--mono)] font-semibold";

/// Default family for inherited text, including Skribble controls.
pub(crate) const TYPE: &str = "font-[var(--body)] font-medium";

/// Standalone pages such as the session gate own their scroll and insets.
pub const PAGE: &str = "flex-1 overflow-scroll gap-6 px-safe-offset-4 pt-safe-offset-6 pb-safe-offset-12 sm:px-safe-offset-8";
/// Routed pages share one safe area, including the back button and tabs.
pub(crate) const PAPER: &str = "flex-1 min-h-0 p-safe";
/// The route and its back button share a measure. Keep the scroll view full
/// width so a pointer in either margin can still scroll the page.
pub(crate) const COLUMN: &str = "w-full max-w-3xl self-center px-4 sm:px-8";
pub(crate) const SHEET: &str = "shrink-0 gap-6 pt-6 pb-12 sm:pt-10 sm:pb-16";
pub(crate) const PANE: &str = "flex-1 min-h-0 min-w-0";
/// Shared sheet geometry keeps role washes independent of plain paper.
pub(crate) const CARD: &str = "w-full min-w-0 rounded-3xl p-4 gap-3";
pub(crate) const RAISED: &str = "bg-[#f7efdf] dark:bg-[#392f43]";
pub(crate) const SOFT: &str = "bg-[#eee8f7] dark:bg-[#493d59]";
pub(crate) const CHIP: &str =
	"self-start flex-row items-center gap-2 max-w-full min-h-11 shrink rounded-2xl px-3 py-2";
pub(crate) const PRESS: &str = "cursor-pointer hover:opacity-90 active:opacity-75";
pub(crate) const BUTTON: &str = "min-w-11 max-w-full max-sm:px-4";
/// AppKit starts its text at the editor's origin, ignoring inner padding.
pub(crate) const FRAME: &str = "w-full min-w-0 rounded-2xl border border-[#cfc3bd] dark:border-[#695b76] bg-[#fffefa] dark:bg-[#261f2e] px-4 pt-3 pb-1";
pub(crate) const INPUT: &str =
	"w-full min-w-0 min-h-11 p-0 border-0 bg-[#00000000] font-[var(--body)] text-base font-medium";
/// Related items: 12 points apart.
pub const STACK: &str = "flex flex-col gap-3";
/// A row that wraps instead of clipping.
pub const ROW: &str = "flex flex-row flex-wrap items-center gap-3";

/// A colour role: its pen colour and the wash behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
	/// Pins, radii, and "inside the place".
	Place,
	/// Escrowed rewards and payouts. Text on its wash stays ink.
	Reward,
	/// Anything a person decides.
	Review,
}

impl Role {
	/// The role's pen colour, for outlines and marks.
	#[must_use]
	pub const fn tone(self) -> Tone {
		match self {
			Self::Place => verily_ink::PLACE,
			Self::Reward => verily_ink::REWARD,
			Self::Review => verily_ink::REVIEW,
		}
	}

	/// The surface behind the role's content.
	#[must_use]
	pub const fn wash(self) -> Tone {
		match self {
			Self::Place => verily_ink::PLACE_WASH,
			Self::Reward => verily_ink::REWARD_WASH,
			Self::Review => verily_ink::REVIEW_WASH,
		}
	}

	pub(crate) fn surface(self) -> String {
		tone_class("bg", self.wash())
	}

	/// [`PEN`] outlining in the role's colour.
	#[must_use]
	pub const fn pen(self) -> Theme {
		outlined(self.tone())
	}
}

/// [`PEN`] with its outlines in `tone`.
#[must_use]
pub const fn outlined(tone: Tone) -> Theme {
	Theme {
		light: Palette {
			ink: tone.light,
			..PEN.light
		},
		dark: Palette {
			ink: tone.dark,
			..PEN.dark
		},
		..PEN
	}
}

/// Ink text: plum on paper, paper on night.
#[must_use]
pub fn ink() -> String {
	tone_class("text", verily_ink::INK_TONE)
}

/// Secondary text: muted ink, or muted paper on night.
#[must_use]
pub fn muted() -> String {
	tone_class("text", verily_ink::MUTED_INK)
}

/// Text in a role's colour, for labels large enough to carry it.
#[must_use]
pub fn role_text(role: Role) -> String {
	tone_class("text", role.tone())
}

/// The keyline of a field that needs fixing, over [`FRAME`]'s.
#[must_use]
pub fn flagged() -> String {
	tone_class("!border", verily_ink::INK_TONE)
}

/// The page colour behind everything.
#[must_use]
pub fn paper() -> String {
	tone_class("bg", verily_ink::PAPER)
}

/// Every fixed class string, so a test can reject one the renderer does not
/// know.
#[must_use]
pub fn class_sheet() -> Vec<String> {
	let mut sheet = [
		DISPLAY, HEADLINE, TITLE, BODY, LABEL, NUMERAL, PAGE, PAPER, COLUMN, SHEET, PANE, CARD,
		RAISED, SOFT, CHIP, PRESS, BUTTON, TYPE, FRAME, INPUT, STACK, ROW,
	]
	.map(str::to_owned)
	.to_vec();
	sheet.extend([ink(), muted(), paper(), flagged()]);
	sheet.extend([Role::Place, Role::Reward, Role::Review].map(role_text));
	sheet.extend([Role::Place, Role::Reward, Role::Review].map(Role::surface));
	sheet
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn primary_fills_are_ink_not_vermilion() {
		assert_eq!(PEN.light.accent, verily_ink::INK_TONE.light);
		assert_eq!(PEN.dark.accent, verily_ink::INK_TONE.dark);
		for role in [Role::Place, Role::Reward, Role::Review] {
			assert_ne!(role.pen().light.accent, verily_ink::STAMP.light);
		}
	}

	#[test]
	fn roles_outline_in_their_colour_and_keep_the_paper() {
		let place = Role::Place.pen();
		assert_eq!(place.light.ink, verily_ink::PLACE.light);
		assert_eq!(place.dark.ink, verily_ink::PLACE.dark);
		assert_eq!(place.light.paper, PEN.light.paper);
	}

	#[test]
	fn colours_follow_the_device_appearance() {
		assert_eq!(ink(), "text-[#34283f] dark:text-[#fffaf0]");
		assert_eq!(paper(), "bg-[#fffaf0] dark:bg-[#292331]");
	}
}
