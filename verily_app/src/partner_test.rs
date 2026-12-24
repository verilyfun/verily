//! Offline widget harness for whole pages.

use leptoskit::native::{NativeEvent, Role};
use leptoskit::prelude::Element;
use leptoskit::query::{QueryClient, use_query_client};
use leptoskit::reactive::Owner;
use leptoskit::remember::ScreenState;
use leptoskit::rpc::Operation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit_testing::{Finder, WidgetTester};

use crate::test_runtime::{install, settle};
use crate::{Navigation, Route};

pub(crate) fn button(name: &str) -> Finder {
	Finder::aria_role(Role::Button, name)
}

pub(crate) fn tester(render: impl FnMut() -> Element + 'static) -> WidgetTester {
	tester_with_height(render, 1000.0)
}

/// For a page longer than a phone's screen, whose end a test has to reach.
pub(crate) fn tester_with_height(
	mut render: impl FnMut() -> Element + 'static,
	height: f32,
) -> WidgetTester {
	install();
	let owner = Owner::new();
	let shared = crate::Shared::new();
	// As the renderers do, keep what a screen remembers between builds.
	let state = ScreenState::new();
	WidgetTester::new(
		move || {
			owner.cleanup();
			owner.with(|| {
				shared.provide();
				state.provide();
				state.build(&mut render)
			})
		},
		390.0,
		height,
	)
	.unwrap()
}

pub(crate) fn credential_count(ui: &WidgetTester, label: &str, value: &str) -> usize {
	// Native renders a read-only text area so its contents can be copied.
	if cfg!(feature = "native") {
		ui.find_all(&Finder::label(label))
			.iter()
			.filter(|field| field.props.value.as_deref() == Some(value))
			.count()
	} else {
		ui.find_all(&Finder::text(value)).len()
	}
}

/// A page of the app that a person can leave and open again. `answers` is what
/// the server says each time it opens. What the page sends waits for
/// [`Visit::answer`], and is refused then: calls can't leave a unit test.
pub(crate) struct Visit {
	pub ui: WidgetTester,
	pub client: QueryClient,
	navigation: Navigation,
	route: Route,
	answers: fn(&QueryClient),
}

impl Visit {
	pub fn open(route: Route, answers: fn(&QueryClient)) -> Self {
		install();
		let navigation = Navigation::new(Route::Do);
		let router = navigation.clone();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		let client = owner.with(|| {
			shared.provide();
			use_query_client()
		});
		// Every redraw drops what the last one made, as a browser's does.
		let ui = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &router))
			},
			390.0,
			3000.0,
		)
		.unwrap();
		let mut visit = Self {
			ui,
			client,
			navigation,
			route,
			answers,
		};
		visit.enter();
		visit
	}

	pub fn enter(&mut self) {
		(self.answers)(&self.client);
		self.navigation.navigate(self.route.clone());
		self.ui.pump();
	}

	pub fn leave(&mut self) {
		self.navigation.navigate(Route::Do);
		self.ui.pump();
	}

	pub fn answer(&mut self) {
		settle();
		self.ui.pump();
	}

	/// Presses the button at `spot` this often before the page redraws.
	fn press_at(&mut self, (x, y): (f32, f32), times: usize) {
		let surface = self.ui.surface();
		let target = surface.hit_test(x, y).unwrap();
		for _ in 0..times {
			surface.dispatch_event(target, &NativeEvent::Press);
		}
		self.ui.pump();
	}

	fn spot(&self, name: &str, row: usize) -> (f32, f32) {
		let frame = self.ui.find_all(&button(name))[row].frame;
		(frame.x + frame.width / 2.0, frame.y + frame.height / 2.0)
	}

	pub fn press(&mut self, name: &str, row: usize) {
		self.press_at(self.spot(name, row), 1);
	}

	/// Whether each button with this name can be pressed, from the top down.
	pub fn on(&self, name: &str) -> Vec<bool> {
		self.ui
			.find_all(&button(name))
			.iter()
			.map(|button| button.props.enabled.unwrap_or(true))
			.collect()
	}

	pub fn shows(&self, text: &str) -> usize {
		self.ui.find_all(&Finder::text(text)).len()
	}

	/// How many `M` the page has sent.
	pub fn sent<M>(&self) -> usize
	where
		M: Operation,
		M::Output: Clone,
	{
		self.client.mutation_states(&mutation_scope::<M>()).len()
	}
}

/// Checks a page of two rows that each offer `choices`, whichever is pressed:
/// one press sends one `M`, its button says `busy` and holds its own row until
/// the answer, and a refusal says `refused` and lets the person try again.
pub(crate) fn assert_one_request_per_press<M>(
	open: impl Fn() -> Visit,
	choices: &[&str],
	busy: &str,
	refused: &str,
) where
	M: Operation,
	M::Output: Clone,
{
	for &choice in choices {
		let mut page = open();
		let spots: Vec<_> = choices.iter().map(|name| page.spot(name, 0)).collect();
		page.press_at(page.spot(choice, 0), 2);
		assert_eq!(page.sent::<M>(), 1, "{choice}: two quick presses");
		for spot in spots {
			page.press_at(spot, 1);
		}
		assert_eq!(page.sent::<M>(), 1, "{choice}: presses while it waits");
		assert_eq!(page.on(busy), [false], "{choice}: the pressed button");
		assert_eq!(page.on(choice), [true], "{choice}: the other row");
		for other in choices.iter().filter(|other| **other != choice) {
			assert_eq!(page.on(other), [false, true], "{other} beside {choice}");
		}

		page.press(choice, 0);
		assert_eq!(page.sent::<M>(), 2, "{choice}: the other row's press");
		page.leave();
		page.enter();
		assert_eq!(page.on(busy), [false, false], "{choice}: after coming back");
		assert_eq!(page.shows(refused), 0);

		page.answer();
		assert_eq!((page.on(busy).len(), page.shows(refused)), (0, 2));
		for name in choices {
			assert_eq!(page.on(name), [true, true], "{name}: after the refusals");
		}

		page.press(choice, 0);
		assert_eq!(page.sent::<M>(), 3, "{choice}: another try");
		assert_eq!((page.on(busy), page.shows(refused)), (vec![false], 1));
		page.leave();
		page.answer();
		page.enter();
		assert_eq!(
			page.on(choice),
			[true, true],
			"{choice}: answered while away"
		);
		page.press(choice, 0);
		assert_eq!(page.sent::<M>(), 4, "{choice}: a try after coming back");
	}
}
