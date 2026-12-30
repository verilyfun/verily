//! Where each page is scrolled to, and whether it takes the keyboard's focus.
//!
//! A rebuild matches views by their position, and every page scrolls inside
//! a view in the same position. A page that took over the last page's view
//! would open wherever that one was left, with its heading out of sight. So
//! each page that opens starts with a view of its own.
//!
//! The button that opened it is gone by then, and the focus with it. So the
//! page's heading takes it.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;

use leptoskit::native::Arrival;
use leptoskit::native::EventOutcome;
use leptoskit::native::NativeEvent;
use leptoskit::native::NativeEventSlot;
use leptoskit::native::ScrollOffset;
use leptoskit::prelude::Element;
use leptoskit::reactive::provide_context;
use leptoskit::reactive::use_context;
use leptoskit_router::Routable as _;

use crate::routes::Navigation;
use crate::routes::Route;

/// The address of `route` without its query.
fn path(route: &Route) -> String {
	let href = route.href();
	href.as_str()
		.split('?')
		.next()
		.unwrap_or_default()
		.to_owned()
}

/// The page on screen, and how far down each tab was left in this session.
#[derive(Clone, Default)]
pub(crate) struct Places(Arc<Mutex<Seen>>);

#[derive(Default)]
struct Seen {
	/// The page on screen, without its query: a page may change that itself.
	path: String,
	/// How many pages have opened, which tells this one's view from the last.
	page: usize,
	/// How far down the page opened, if it is a tab. It stays the same while
	/// the page is on screen, or a rebuild would pull the page back to it.
	opened_at: Option<f32>,
	/// How somebody came to the page, for its heading.
	arrival: Arrival,
	tabs: HashMap<String, f32>,
}

impl Places {
	/// Notes that `route` is on screen, and tells its heading. A tab opens where
	/// it was left, and any other page at its top.
	pub(crate) fn show(&self, route: &Route) {
		self.open(route);
		// In the phone apps the router tells it something else after this. In a
		// browser it leaves it to the page.
		provide_context(self.seen().arrival);
	}

	fn open(&self, route: &Route) {
		let path = path(route);
		let mut seen = self.seen();
		if seen.path == path {
			return;
		}
		let tab = matches!(route, Route::Do | Route::Create | Route::Me);
		// Whoever goes from tab to tab stays on the bar. The browser would scroll to
		// the heading, so a tab that was left further down does without.
		let switches = tab && seen.opened_at.is_some();
		seen.opened_at = tab.then(|| seen.tabs.get(&path).copied().unwrap_or_default());
		let is_lower = seen.opened_at.is_some_and(|offset| offset > 0.0);
		seen.arrival = if seen.page == 0 || switches || is_lower {
			Arrival::default()
		} else {
			Arrival::now()
		};
		seen.path = path;
		seen.page += 1;
	}

	/// The number of the page on screen. One that opens again has another.
	pub(crate) fn page(&self) -> usize {
		self.seen().page
	}

	/// Remembers how far down the tab at `path` is.
	fn leave(&self, path: &str, offset: f32) {
		// iOS reports the stretch above the top as a negative offset.
		self.seen().tabs.insert(path.to_owned(), offset.max(0.0));
	}

	fn seen(&self) -> MutexGuard<'_, Seen> {
		self.0.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

/// Gives the page on screen another address, in place of the one it has. It
/// stays the same page: scrolled to where it is, with the focus where it was.
pub(crate) fn readdress(navigation: &Navigation, to: impl Into<Route>) {
	let to = to.into();
	if let Some(places) = use_context::<Places>() {
		places.seen().path = path(&to);
	}
	navigation.replace(to);
}

/// Gives the page on screen a view of its own, so that it doesn't open where
/// the page before it was scrolled to.
pub(crate) fn own(page: Element) -> Element {
	match use_context::<Places>() {
		Some(places) => page.key(places.page()),
		None => page,
	}
}

/// [`own`], for the view that scrolls a whole page: a tab also goes back to
/// where it was left.
pub(crate) fn keep(page: Element) -> Element {
	let page = own(page);
	let Some(places) = use_context::<Places>() else {
		return page;
	};
	let (path, opened_at) = {
		let seen = places.seen();
		(seen.path.clone(), seen.opened_at)
	};
	let Some(opened_at) = opened_at else {
		return page;
	};
	let page = page.on(NativeEventSlot::Scroll, move |event| {
		let NativeEvent::Scroll { offset_y, .. } = event else {
			return EventOutcome::Unhandled;
		};
		places.leave(&path, *offset_y);
		EventOutcome::Handled
	});
	if opened_at > 0.0 {
		page.scroll_offset(ScrollOffset::new(0.0, opened_at))
	} else {
		page
	}
}

#[cfg(test)]
mod tests {
	use leptoskit::native::NativeKind;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::Shared;
	use crate::initial_route;
	use crate::session_tests::signed_in;

	fn opened(shared: &Shared, path: &str) -> (WidgetTester, Navigation) {
		let navigation = Navigation::new(initial_route(path));
		let (shared, shown) = (shared.clone(), navigation.clone());
		let tester = WidgetTester::new(move || crate::route(&shared, &shown), 390.0, 844.0);
		(tester.expect("the page opens"), navigation)
	}

	/// The view that scrolls the page, which the phone keeps for as long as
	/// this stays the same, and where the app last told it to scroll.
	fn page(tester: &WidgetTester) -> (impl PartialEq + std::fmt::Debug + use<>, Option<f32>) {
		let surface = tester.surface();
		let mut waiting: Vec<_> = surface.root().into_iter().collect();
		while let Some(id) = waiting.pop() {
			if surface.kind(id) == NativeKind::ScrollView {
				return (id, surface.props(id).scroll_offset.map(|offset| offset.y));
			}
			waiting.extend(surface.children(id).iter().rev());
		}
		panic!("no page scrolls:\n{}", tester.tree());
	}

	fn scroll(tester: &mut WidgetTester, offset: f32) {
		tester
			.scroll(&Finder::test_id("page"), 0.0, offset)
			.unwrap();
	}

	#[test]
	fn a_tab_opens_at_its_top_and_goes_back_to_where_it_was_left() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let (mut tester, navigation) = opened(&Shared::new(), "/do");
			let (first, offset) = page(&tester);
			assert_eq!(offset, None);
			scroll(&mut tester, 420.0);
			assert_eq!(page(&tester).0, first, "scrolling keeps the page's view");

			navigation.replace(Route::Create);
			tester.pump();
			let (create, offset) = page(&tester);
			assert_ne!(create, first);
			assert_eq!(offset, None);

			navigation.replace(Route::Do);
			tester.pump();
			let (again, offset) = page(&tester);
			assert_ne!(again, create);
			assert_eq!(offset, Some(420.0));

			// The person scrolls on: the page must not be pulled back.
			scroll(&mut tester, 300.0);
			tester.pump();
			assert_eq!(page(&tester), (again, Some(420.0)));
			navigation.replace(Route::Me);
			tester.pump();
			navigation.replace(Route::Do);
			tester.pump();
			assert_eq!(page(&tester).1, Some(300.0));

			// iOS stretches a page past its top and reports that, too.
			scroll(&mut tester, -30.0);
			navigation.replace(Route::Create);
			tester.pump();
			navigation.replace(Route::Do);
			tester.pump();
			assert_eq!(page(&tester).1, None);
		});
	}

	#[test]
	fn every_other_page_opens_at_its_top() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let (mut tester, navigation) = opened(&Shared::new(), "/me");
			scroll(&mut tester, 500.0);
			let (mut last, _) = page(&tester);
			for route in [Route::Settings, Route::Appeals, Route::Settings] {
				navigation.navigate(route);
				tester.pump();
				let (opened, offset) = page(&tester);
				assert_ne!(opened, last);
				assert_eq!(offset, None);
				last = opened;
			}

			navigation.navigate(Route::Me);
			tester.pump();
			assert_eq!(page(&tester).1, Some(500.0));
		});
	}

	/// Whether the heading of the page at `route` takes the focus, and which
	/// request that is.
	fn heading(places: &Places, route: &Route) -> Option<u64> {
		Owner::new().with(|| {
			places.show(route);
			let heading = crate::chrome::Heading("Post an action", None);
			heading.children[0].props.focus_request
		})
	}

	#[test]
	fn the_heading_of_a_page_takes_the_focus_once_when_it_opens() {
		let places = Places::default();
		assert_eq!(heading(&places, &Route::Create), None, "the app opens");
		let new = heading(&places, &Route::NewAction);
		assert!(new.is_some());
		assert_eq!(heading(&places, &Route::NewAction), new, "a rebuild");
		// Its first save gives it another address, and somebody is still on it.
		let saved: Route = crate::EditAction {
			action: "river".into(),
		}
		.into();
		places.seen().path = path(&saved);
		assert_eq!(heading(&places, &saved), new);
		assert!(heading(&places, &Route::Apps) > new);

		// Back to a tab. From there to another, the focus stays on the bar.
		assert!(heading(&places, &Route::Create).is_some());
		assert_eq!(heading(&places, &Route::Do), None);
		// It would scroll the page away from where it was left.
		places.leave("/do", 420.0);
		assert!(heading(&places, &Route::Apps).is_some());
		assert_eq!(heading(&places, &Route::Do), None);
	}

	#[test]
	fn a_new_session_forgets_where_the_tabs_were_left() {
		crate::test_runtime::install();
		Owner::new().with(|| {
			let shared = Shared::new();
			let somebody = |last| {
				Some(signed_in(&format!(
					"00000000-0000-4000-8000-00000000000{last}"
				)))
			};
			shared.synchronize_session(somebody(1));
			let (mut tester, navigation) = opened(&shared, "/do");
			scroll(&mut tester, 420.0);

			shared.synchronize_session(somebody(2));
			for (tab, offset) in [(Route::Create, None), (Route::Do, None)] {
				navigation.replace(tab);
				tester.pump();
				assert_eq!(page(&tester).1, offset);
			}
		});
	}
}
