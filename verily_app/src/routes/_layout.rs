//! The paper under every page, and the stack the pages sit in.
//!
//! The stack navigator keeps history. The layout adds a written "Back"
//! above every page that is not a tab root or the front door.

use leptoskit::component;
use leptoskit::prelude::Children;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit_router::navigators::Stack;
use leptoskit_router::navigators::StackGesture;
use leptoskit_skribble::SkribblePage;
use verily_ink::sketches;

use crate::l10n::use_l10n;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::theme;

/// On the web, the edge gesture would add a second, narrow Back button.
pub fn navigator() -> Stack<Route> {
	Stack::new().gesture(if cfg!(feature = "native") {
		StackGesture::EdgeSwipe
	} else {
		StackGesture::None
	})
}

/// Paper and ink behind every route, and a way back off the tab roots.
#[component]
pub fn Layout(children: Children, navigation: &Navigation, route: &Route) -> Element {
	let roots = matches!(route, Route::Index | Route::Do | Route::Create | Route::Me);
	let back = (!roots && navigation.can_go_back()).then(|| {
		let l10n = use_l10n();
		let back = navigation.clone();
		View()
			.class(format!("{} pt-3 sm:pt-6", theme::COLUMN))
			.child(
				Pressable(l10n.action_back())
					.test_id("layout-back")
					.class(format!(
						"self-start flex-row items-center gap-2 min-h-11 min-w-11 max-w-full {}",
						theme::PRESS
					))
					.on_press(move || {
						back.back();
					})
					.child(sketches::arrow_back(28.0, 41))
					.child(Text(l10n.action_back()).class(format!(
						"shrink {} {}",
						theme::LABEL,
						theme::ink()
					))),
			)
	});
	SkribblePage::builder()
		.theme(theme::PEN)
		.class(format!("{} {}", theme::PAPER, theme::TYPE))
		.children(
			Fragment::new()
				.with(back)
				.with(View().class(theme::PANE).children(children)),
		)
		.build()
}
