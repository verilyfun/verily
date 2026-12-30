//! Where the keyboard's focus goes when the button that has it leaves with its
//! form.
//!
//! A browser puts it back at the top of the page then, and a screen reader says
//! nothing. So whatever takes that button's place asks for it here.

use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::reactive::use_context;

use crate::state::Session;
use crate::state::Store;
use crate::state::remember;

/// A part of a form that opens on request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
	/// The button that opens it.
	Button,
	/// Its title.
	Form,
	/// What came of it.
	Answer,
}

/// Leads the focus through one form, during a visit to its page.
#[derive(Clone, Copy)]
pub(crate) struct Follow {
	form: RwSignal<String>,
	next: RwSignal<Option<(String, At)>>,
	focus: FocusRequest,
}

/// The one request that every form shares. One for each form in a list could go
/// to another form once the list changes.
///
/// The app makes it before it builds a page. Made in a `Show` or a `For`, it
/// would be gone as soon as that builds again.
pub(crate) fn request(session: &Store) -> FocusRequest {
	let request = session.signal("follow.focus", || FocusRequest::new());
	request.get_untracked()
}

impl Follow {
	/// For the form that keeps its own values under `key`.
	pub(crate) fn of(key: &str) -> Self {
		let focus = use_context::<Session>().map(|session| request(&session.0));
		Self {
			form: remember(&format!("{key}.follow"), || key.to_owned()),
			next: remember("follow.next", || None),
			// Only a one-off render has no session.
			focus: focus.unwrap_or_else(|| FocusRequest::new()),
		}
	}

	/// Moves the focus there, as soon as the page shows it.
	///
	/// An answer can come after somebody left the page or signed out. The form is
	/// gone then, and this does nothing.
	pub(crate) fn to(self, at: At) {
		if let Some(form) = self.form.try_get_untracked() {
			self.next.set(Some((form, at)));
			self.focus.request();
		}
	}

	/// The `element` that is there.
	pub(crate) fn at(self, at: At, element: Element) -> Element {
		if self.next.get() == Some((self.form.get_untracked(), at)) {
			element.focus_on(self.focus)
		} else {
			element
		}
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use leptoskit::native::Live;
	use leptoskit::prelude::NativeProps;
	use leptoskit::prelude::Show;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::chrome;
	use crate::partner_test::button;
	use crate::partner_test::tester;

	/// What `wanted` says of each element, with the words in that element.
	fn found<T>(ui: &WidgetTester, wanted: impl Fn(&NativeProps) -> Option<T>) -> Vec<(T, String)> {
		let page = ui.surface();
		let below = |from| {
			let mut all = Vec::from_iter(from);
			let mut next = 0;
			while let Some(&id) = all.get(next) {
				all.extend(page.children(id));
				next += 1;
			}
			all
		};
		let words = |id| {
			let words = below(Some(id)).into_iter();
			let words = words.filter_map(|id| page.props(id).text.clone());
			words.collect::<Vec<_>>().join(" ")
		};
		let all = below(page.root()).into_iter();
		all.filter_map(|id| Some((wanted(page.props(id))?, words(id))))
			.collect()
	}

	/// The words of what the latest request leads to. Only one element may have
	/// it, or a browser would choose.
	pub(crate) fn led_to(ui: &WidgetTester) -> String {
		let mut asked = found(ui, |props| props.focus_request);
		let last = asked.iter().map(|(request, _)| *request).max();
		asked.retain(|(request, _)| Some(*request) == last);
		assert_eq!(asked.len(), 1);
		asked.remove(0).1
	}

	/// The words that a screen reader says when they change.
	pub(crate) fn announced(ui: &WidgetTester) -> Vec<String> {
		let live =
			|props: &NativeProps| props.aria.as_ref()?.live.filter(|live| *live != Live::Off);
		let found = found(ui, live).into_iter();
		found.map(|(_, words)| words).collect()
	}

	/// The page of an action shows its forms in a `For`, which builds them again
	/// without the page around it.
	#[test]
	fn a_part_of_a_page_that_is_built_again_keeps_the_request() {
		let part = || {
			let follow = Follow::of("form");
			let open = remember("form.open", || false);
			if open.get() {
				return follow.at(At::Form, chrome::Title("Appeal this decision"));
			}
			let button = chrome::Quiet::builder().label("Appeal").on_press(move || {
				open.set(true);
				follow.to(At::Form);
			});
			follow.at(At::Button, button.build())
		};
		let mut ui = tester(move || Show(|| true, part));
		ui.pump();
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		assert_eq!(led_to(&ui), "Appeal this decision");
	}
}
