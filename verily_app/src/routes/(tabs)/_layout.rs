//! Do, Create, and Me: the three roots, under a hand-drawn tab bar.
//!
//! Switching a tab replaces history, so Back never wanders into another tab.
//! The pinned router paints its own title row whenever `navigator()` returns
//! `Tabs`, and that row cannot be restyled, so the bar is drawn here and this
//! directory exports no navigator.

use leptoskit::component;
use leptoskit::native::Current;
use leptoskit::native::Role;
use leptoskit::prelude::Children;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit_router::navigators::route_matches_root;
use leptoskit_skribble::HighlightKind;
use leptoskit_skribble::WiredDivider;
use leptoskit_skribble::WiredHighlight;

use crate::l10n::use_l10n;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::theme;

const SHELL: &str = "flex-1 min-h-0 w-full self-center lg:max-w-[960px] lg:flex-row-reverse";
const NAV: &str =
	"w-full max-w-3xl self-center px-2 pb-2 lg:w-44 lg:self-stretch lg:pt-10 lg:overflow-scroll";
const TABS: &str = "flex-row lg:pt-2 lg:flex-col lg:gap-1";
const TAB: &str = "flex-1 min-w-11 min-h-14 items-center justify-center py-2 lg:flex-none";

/// The same controls sit below a phone page or beside a wide notebook.
#[component]
pub fn Layout(children: Children, navigation: &Navigation, route: &Route) -> Element {
	let l10n = use_l10n();
	let navigation = navigation.clone();
	let route = route.clone();
	View()
		.class(SHELL)
		.child(View().class(theme::PANE).children(children))
		.child(
			View()
				.role(Role::Navigation)
				.class(format!("{} {}", NAV, theme::paper()))
				.test_id("tab-navigation")
				.child(
					WiredDivider::builder()
						.seed(60)
						.theme(theme::PEN)
						.class("lg:hidden")
						.build(),
				)
				.child(
					View()
						.class("hidden lg:flex items-center pb-4")
						.aria_hidden(true)
						.child(verily_ink::mark(48.0, None)),
				)
				.child(
					View()
						.class(TABS)
						.child(
							Tab::builder()
								.navigation(navigation.clone())
								.route(Route::Do)
								.current(route.clone())
								.label(l10n.tab_do())
								.seed(61)
								.build(),
						)
						.child(
							Tab::builder()
								.navigation(navigation.clone())
								.route(Route::Create)
								.current(route.clone())
								.label(l10n.tab_create())
								.seed(63)
								.build(),
						)
						.child(
							Tab::builder()
								.navigation(navigation)
								.route(Route::Me)
								.current(route)
								.label(l10n.tab_me())
								.seed(65)
								.build(),
						),
				),
		)
}

/// One written tab. The selected root is ink, underlined by hand.
#[component]
fn Tab(
	navigation: Navigation,
	route: Route,
	current: Route,
	label: impl Into<String>,
	seed: i64,
) -> Element {
	let label = label.into();
	let selected = route_matches_root(&current, &route);
	let word = if selected {
		let text = label.clone();
		WiredHighlight::builder()
			.kind(HighlightKind::Underline)
			.seed(seed)
			.theme(theme::PEN)
			.class("max-w-full px-2")
			.children(Fragment::new().with(Text(text).class(format!(
				"text-center {} {}",
				theme::LABEL,
				theme::ink()
			))))
			.build()
	} else {
		let text = label.clone();
		Text(text).class(format!("pb-1.5 {} {}", theme::LABEL, theme::muted()))
	};
	Pressable(label)
		.class(format!("{} {} text-center", TAB, theme::PRESS))
		.on_press(move || navigation.replace(route.clone()))
		.aria_current(if selected {
			Current::Page
		} else {
			Current::False
		})
		// WiredHighlight starts at its parent's leading edge. Center the
		// whole word and its underline together on either navigation axis.
		.child(
			View()
				.class("flex-row justify-center items-center max-w-full")
				.child(word),
		)
}

#[cfg(test)]
mod tests {
	use leptoskit::prelude::{FlexDirection, NativeProps, Style, StyleContext, Tailwind};

	use super::*;

	#[test]
	fn navigation_changes_axis_without_stretching_the_rail_buttons() {
		let resolve = |classes: &str, width: f32| {
			let mut context = StyleContext::default();
			context.viewport.width = width;
			let mut style = Style::default();
			Tailwind::parse(classes).unwrap().apply(
				&mut style,
				&mut NativeProps::default(),
				&context,
			);
			style
		};
		assert_eq!(resolve(TABS, 320.0).flex_direction, FlexDirection::Row);
		assert_eq!(
			resolve(SHELL, 1024.0).flex_direction,
			FlexDirection::RowReverse
		);
		assert_eq!(resolve(TABS, 1024.0).flex_direction, FlexDirection::Column);
		assert_eq!(resolve(TAB, 1024.0).flex_grow, 0.0);
		assert!(Tailwind::parse(NAV).unwrap().css().contains("width>=64rem"));
	}
}
