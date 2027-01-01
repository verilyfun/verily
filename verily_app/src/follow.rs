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
use leptoskit::reactive::UpdateUntracked;
use leptoskit::reactive::use_context;

use crate::scroll::Places;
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
	/// The field whose text a press couldn't send.
	Text,
	/// Somewhere in it, where the focus is already.
	Somewhere,
}

/// Where the focus is, or goes as soon as the page shows it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Place {
	page: usize,
	form: String,
	at: At,
}

/// Leads the focus through one form, during a visit to its page.
#[derive(Clone, Copy)]
pub(crate) struct Follow {
	page: usize,
	form: RwSignal<String>,
	place: RwSignal<Option<Place>>,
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

/// Where somebody is among all of a session's forms. They share it like the
/// [`request`]. An App's page has a store of its own, and kept there, it could
/// lead somebody back whenever another page's form asks for the focus.
fn shared_place() -> RwSignal<Option<Place>> {
	match use_context::<Session>() {
		Some(session) => session.0.signal("follow.place", || None),
		// Only a one-off render has no session.
		None => RwSignal::new(None),
	}
}

/// For the focus on something beside the forms, such as another field on their
/// page. No answer leads anybody away from there.
pub(crate) fn elsewhere() -> impl Fn() + Send + Sync + 'static {
	let place = shared_place();
	move || place.update_untracked(|place| *place = None)
}

impl Follow {
	/// For the form that keeps its own values under `key`, or for all the forms
	/// whose keys go on from there after a dot.
	pub(crate) fn of(key: &str) -> Self {
		let focus = use_context::<Session>().map(|session| request(&session.0));
		Self {
			page: use_context::<Places>().map_or(0, |places| places.page()),
			form: remember(&format!("{key}.follow"), || key.to_owned()),
			place: shared_place(),
			// Only a one-off render has no session.
			focus: focus.unwrap_or_else(|| FocusRequest::new()),
		}
	}

	/// Moves the focus there, for a press in this form.
	pub(crate) fn to(self, at: At) {
		self.place.set(Some(Place {
			page: self.page,
			form: self.form.get_untracked(),
			at,
		}));
		self.focus.request();
	}

	/// Moves the focus there, for an answer to this form. Whoever went on to
	/// another form or another page meanwhile stays where they are.
	///
	/// It can come after somebody left the page or signed out. The form is gone
	/// then, and this does nothing.
	pub(crate) fn answered(self, at: At) {
		if let Some(place) = self.place() {
			self.place.set(Some(Place { at, ..place }));
			self.focus.request();
		}
	}

	/// Where somebody is in this form. It's nothing while they are anywhere else.
	pub(crate) fn place(self) -> Option<Place> {
		let place = self.place.try_get_untracked().flatten();
		place.filter(|place| self.holds(place))
	}

	/// Notes that somebody is in this form now, however they came there.
	pub(crate) fn here(self) {
		// Nothing has to be led there, so the page stays as it is.
		self.place.update_untracked(|place| {
			*place = Some(Place {
				page: self.page,
				form: self.form.get_untracked(),
				at: At::Somewhere,
			});
		});
	}

	/// The `element` that is there.
	pub(crate) fn at(self, at: At, element: Element) -> Element {
		match self.asks(at) {
			Some(focus) => element.focus_on(focus),
			None => element,
		}
	}

	/// What the element that is there asks for the focus with, for one that
	/// takes it as it is built.
	pub(crate) fn asks(self, at: At) -> Option<FocusRequest> {
		let place = self.place.get();
		place
			.is_some_and(|place| place.page == self.page && place.at == at && self.holds(&place))
			.then_some(self.focus)
	}

	/// Whether the `place` is in this form.
	fn holds(self, place: &Place) -> bool {
		self.form.try_get_untracked().is_some_and(|form| {
			let rest = place.form.strip_prefix(&form);
			rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
		})
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use std::time::Duration;

	use leptoskit::native::Live;
	use leptoskit::native::NativeEvent;
	use leptoskit::prelude::NativeProps;
	use leptoskit::prelude::Show;
	use leptoskit::prelude::TextInput;
	use leptoskit::prelude::View;
	use leptoskit::reactive::Owner;
	use leptoskit::reactive::provide_context;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::chrome;
	use crate::partner_test::button;
	use crate::partner_test::tester;
	use crate::partner_test::tester_with_height;
	use crate::routes::Route;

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

	/// Where a page led the focus, one request after the other. Like a browser, it
	/// only carries out a request that is newer than the last.
	#[derive(Default)]
	pub(crate) struct Led(pub(crate) u64);

	impl Led {
		/// The words of what a new request leads to. Only one element may have it,
		/// or a browser would choose.
		pub(crate) fn to(&mut self, ui: &WidgetTester) -> String {
			let mut asked = found(ui, |props| props.focus_request);
			let last = asked.iter().map(|(request, _)| *request).max().unwrap();
			assert!(last > self.0, "nothing asks for the focus again");
			asked.retain(|(request, _)| *request == last);
			assert_eq!(asked.len(), 1);
			self.0 = last;
			asked.remove(0).1
		}

		/// Whether nothing has asked for it since.
		pub(crate) fn stays(&self, ui: &WidgetTester) -> bool {
			let asked = found(ui, |props| props.focus_request);
			asked.iter().all(|(request, _)| *request <= self.0)
		}
	}

	/// The words that an answer leads to, when it puts `what` in the place of the
	/// pressed button. The form is the one that `follow` leads through.
	pub(crate) fn led_by_answer(
		follow: fn() -> Follow,
		what: impl Fn() -> Element + 'static,
	) -> String {
		crate::test_runtime::set_clock(1_000);
		let mut ui = tester(move || {
			let follow = follow();
			let answer = move || {
				follow.here();
				follow.answered(At::Answer);
			};
			View()
				.child(chrome::Quiet("Answer it", answer, false, 1))
				.child(what())
		});
		// Whatever `what` has to wait for.
		for _ in 0..60 {
			crate::test_runtime::advance(Duration::from_secs(1));
			ui.pump();
		}
		let mut led = Led::default();
		assert!(led.stays(&ui));
		ui.tap(&button("Answer it")).unwrap();
		ui.pump();
		led.to(&ui)
	}

	/// Whether something with these `words` has a request for the focus.
	pub(crate) fn leads_to(ui: &WidgetTester, words: &str) -> bool {
		let asked = found(ui, |props| props.focus_request);
		asked.iter().any(|(_, said)| said == words)
	}

	/// Somebody goes to the element with this `label`, by keyboard or by a press.
	pub(crate) fn go_to(ui: &mut WidgetTester, label: &str) {
		let page = ui.surface();
		let mut inside = Vec::from_iter(page.root());
		let id = loop {
			let id = inside.pop().unwrap();
			if page.props(id).accessibility_label.as_deref() == Some(label) {
				break id;
			}
			inside.extend(page.children(id));
		};
		let _ = page.dispatch_event(id, &NativeEvent::Focus);
		ui.pump();
	}

	/// A form that has been answered as soon as somebody presses "Answer it".
	fn other_form() -> Element {
		let follow = Follow::of("other");
		let press = |label: &str, press: Box<dyn Fn() + Send + Sync>| {
			chrome::Quiet::builder()
				.label(label)
				.on_press(press)
				.build()
		};
		View()
			.child(press("Open it", Box::new(move || follow.to(At::Form))))
			.child(press(
				"Answer it",
				Box::new(move || follow.answered(At::Answer)),
			))
			.child(follow.at(At::Form, chrome::Title("The other form")))
			.child(follow.at(At::Answer, chrome::Title("The other answer")))
			.child(
				TextInput()
					.aria_label("Other field")
					.on_focus(move || follow.here()),
			)
	}

	/// Checks when an answer to `form` moves the focus. `write` opens that and
	/// fills in its `field`. The answer comes a second after a press on `send`.
	pub(crate) fn assert_only_leads_who_waits(
		form: impl Fn() -> Element + Clone + 'static,
		write: impl Fn(&mut WidgetTester),
		field: &str,
		send: &str,
	) {
		#[derive(Clone, Copy, Debug, PartialEq)]
		enum Then {
			Waits,
			OpensAnother,
			GoesToAnother,
			GoesBeside,
			LeavesThePage,
			SignsOut,
		}
		for then in [
			Then::Waits,
			Then::OpensAnother,
			Then::GoesToAnother,
			Then::GoesBeside,
			Then::LeavesThePage,
			Then::SignsOut,
		] {
			crate::test_runtime::set_clock(1_798_231_585_000);
			let form = form.clone();
			let owner = Owner::new();
			let (route, store) = owner.with(|| {
				let store = RwSignal::new(Some(Store::default()));
				(RwSignal::new(Route::Me), store)
			});
			let page = move || {
				use_context::<Places>().unwrap().show(&route.get());
				let Some(store) = store.get() else {
					return chrome::Body("Signed out");
				};
				provide_context(Session(store.clone()));
				provide_context(store);
				let beside = TextInput().aria_label("Beside the forms");
				View()
					.child(other_form())
					.child(form())
					.child(beside.on_focus(elsewhere()))
			};
			let mut ui = tester_with_height(page, 2400.0);
			// What hears the answer is from somebody's first visit to a page. It has
			// to lead them on every later one, too.
			for visited in [Route::Create, Route::Me] {
				route.set(visited);
				ui.pump();
			}
			let mut led = Led::default();
			write(&mut ui);
			let title = led.to(&ui);
			// The other form's answer leaves somebody alone who has come here.
			ui.tap(&button("Open it")).unwrap();
			assert_eq!(led.to(&ui), "The other form");
			go_to(&mut ui, field);
			ui.tap(&button("Answer it")).unwrap();
			assert!(led.stays(&ui), "{title} {then:?}");

			// Not every browser gives a pressed button the focus.
			ui.tap(&button("Open it")).unwrap();
			assert_eq!(led.to(&ui), "The other form");
			ui.tap(&button(send)).unwrap();
			crate::test_runtime::advance(Duration::ZERO);
			ui.pump();
			match then {
				Then::Waits => {}
				Then::OpensAnother => {
					ui.tap(&button("Open it")).unwrap();
					assert_eq!(led.to(&ui), "The other form");
				}
				Then::GoesToAnother => go_to(&mut ui, "Other field"),
				Then::GoesBeside => go_to(&mut ui, "Beside the forms"),
				// The same form can be there, too.
				Then::LeavesThePage => route.set(Route::Create),
				Then::SignsOut => store.set(None),
			}
			ui.pump();
			crate::test_runtime::advance(Duration::from_secs(1));
			ui.pump();
			assert_eq!(led.stays(&ui), then != Then::Waits, "{title} {then:?}");
			if then == Then::LeavesThePage {
				route.set(Route::Me);
				ui.pump();
				assert!(led.stays(&ui), "{title}");
			}
		}
	}

	/// The words that a screen reader says when they change.
	pub(crate) fn announced(ui: &WidgetTester) -> Vec<String> {
		let live =
			|props: &NativeProps| props.aria.as_ref()?.live.filter(|live| *live != Live::Off);
		let found = found(ui, live).into_iter();
		found.map(|(_, words)| words).collect()
	}

	/// An App's page keeps its values in a store of its own, and somebody can
	/// come to it before an answer to another page's form.
	#[test]
	fn an_answer_to_another_page_leaves_the_place_on_a_page_with_its_own_store() {
		let own = Store::default();
		let mut ui = tester(move || {
			let other = Follow::of("other");
			remember("other.sent", || other.here());
			provide_context(own.clone());
			let press = |label: &str, press: Box<dyn Fn() + Send + Sync>| {
				let button = chrome::Quiet::builder().label(label);
				button.on_press(press).build()
			};
			let follow = Follow::of("form");
			let answer = move || other.answered(At::Answer);
			View()
				.child(press("Appeal", Box::new(move || follow.to(At::Form))))
				.child(press("Answer the other", Box::new(answer)))
				.child(follow.at(At::Form, chrome::Title("Appeal this decision")))
		});
		let mut led = Led::default();
		ui.tap(&button("Appeal")).unwrap();
		ui.pump();
		assert_eq!(led.to(&ui), "Appeal this decision");
		ui.tap(&button("Answer the other")).unwrap();
		ui.pump();
		assert!(led.stays(&ui));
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
		assert_eq!(Led::default().to(&ui), "Appeal this decision");
	}
}
