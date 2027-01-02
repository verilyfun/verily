//! Offline widget harness for whole pages.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use leptoskit::auth::{ErrorResponse, ProviderOutcome};
use leptoskit::native::reactive::defer_regions_scope;
use leptoskit::native::{NativeEvent, NativeKind, Role};
use leptoskit::prelude::Element;
use leptoskit::query::{QueryClient, QueryScope, use_query_client};
use leptoskit::reactive::Owner;
use leptoskit::remember::ScreenState;
use leptoskit::rpc::client::{Args, mutation_scope};
use leptoskit::rpc::{FnError, Operation};
use leptoskit_testing::{Finder, Widget, WidgetTester};

use crate::model::{ActionDetail, RewardEscrowView};
use crate::state::query_scope;
use crate::test_runtime::{advance, install, set_clock, settle};
use crate::{Navigation, Route};

thread_local! {
	static ORIGIN: Cell<Option<&'static str>> = const { Cell::new(None) };
	static COPIED: RefCell<Option<String>> = const { RefCell::new(None) };
	static WENT_TO: RefCell<Option<String>> = const { RefCell::new(None) };
	static OUTCOME: RefCell<Option<ProviderOutcome>> = const { RefCell::new(None) };
}

/// Serves this thread's pages from `origin`. Until then they have no address,
/// as in a phone build without a server.
pub(crate) fn serve_from(origin: &'static str) {
	ORIGIN.set(Some(origin));
}

pub(crate) fn served_from() -> Option<String> {
	ORIGIN.get().map(str::to_owned)
}

/// A test has no clipboard, so every copy fails. It only remembers the text.
pub(crate) async fn write_clipboard(text: String) -> bool {
	COPIED.set(Some(text));
	false
}

/// What this thread's page tried to copy last.
pub(crate) fn copied() -> Option<String> {
	COPIED.take()
}

/// A test has no browser to send, so this fails. It only remembers the address.
pub(crate) fn go_to(address: &str) -> Result<(), ErrorResponse> {
	WENT_TO.set(Some(address.to_owned()));
	leptoskit::auth::client::go_to(address)
}

/// Where this thread's page tried to send the person last.
pub(crate) fn went_to() -> Option<String> {
	WENT_TO.take()
}

/// Ends this thread's last sign-in with a provider as `query` says.
pub(crate) fn provider_answers(query: &str) {
	OUTCOME.set(ProviderOutcome::from_query(query));
}

/// A test has no address and no provider. As in a phone app, what
/// [`provider_answers`] said stays until the next answer.
pub(crate) fn provider_outcome() -> Option<ProviderOutcome> {
	OUTCOME.with_borrow(Clone::clone)
}

pub(crate) fn button(name: &str) -> Finder {
	Finder::aria_role(Role::Button, name)
}

/// The screen has one link named `words`, and it leads to `address`.
pub(crate) fn assert_link(ui: &WidgetTester, words: &str, address: &str) {
	let links = ui.find_all(&Finder::aria_role(Role::Link, words));
	assert_eq!(links.len(), 1, "{words}: {}", ui.tree());
	assert_eq!(links[0].props.href(), Some(address), "{words}");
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

/// What's wrong with the field called `name`: the words right under it, which a
/// screen reader reads with it.
pub(crate) fn wrong(ui: &WidgetTester, name: &str) -> Option<String> {
	let field = ui.find(&Finder::role(NativeKind::TextInput, name)).unwrap();
	let aria = field.props.aria();
	let said = aria.described_by.first().map(|id| {
		let words = aria.description.clone().unwrap();
		let below = field.frame.y + field.frame.height;
		let found = ui.find_all(&Finder::text(words.as_str()));
		assert_eq!(found.len(), 1, "{name}: {words}");
		assert_eq!(found[0].props.id.as_ref(), Some(id), "{name}: {words}");
		assert!((below..below + 30.0).contains(&found[0].frame.y), "{name}");
		words
	});
	assert_eq!(aria.invalid.is_some(), said.is_some(), "{name}");
	said
}

/// What `GetAction` answers for an action that a test says nothing about.
pub(crate) fn any_action() -> ActionDetail {
	serde_json::from_value(serde_json::json!({
		"id": "", "title": "", "summary": "", "creator": "", "place_name": "",
		"radius_meters": 0, "proofs": [], "reward_label": "", "rewarded": false,
		"funded": false, "paused": false,
	}))
	.unwrap()
}

/// What `GetRewardEscrow` answers for an escrow that a test says nothing about.
pub(crate) fn any_escrow() -> RewardEscrowView {
	let none = serde_json::json!({ "atoms": 0, "label": "" });
	serde_json::from_value(serde_json::json!({
		"stage": "running", "in_escrow": none, "owed": none, "returning": none,
	}))
	.unwrap()
}

/// What a button lets a person do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonState {
	Ready,
	/// Says that it's unavailable, but keeps the keyboard focus.
	Waiting,
	Disabled,
}

impl ButtonState {
	/// While its own request runs. Only a browser takes the focus from a
	/// disabled button, so a phone's is simply disabled.
	pub const BUSY: Self = if cfg!(feature = "native") {
		Self::Disabled
	} else {
		Self::Waiting
	};

	pub fn of(button: &Widget) -> Self {
		let unavailable = button.props.aria().extra.get("aria-disabled");
		if button.props.enabled == Some(false) {
			Self::Disabled
		} else if unavailable.is_some_and(|value| value == "true") {
			Self::Waiting
		} else {
			Self::Ready
		}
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
		// Every redraw drops what the last one made, as a browser's does, except
		// for what the screen remembers. The rows of a list are drawn after that.
		let state = owner.with(ScreenState::new);
		let ui = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					state.provide();
					let mut page =
						defer_regions_scope(|| state.build(|| crate::route(&shared, &router)));
					page.expand_regions();
					page
				})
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

	/// Opens another page, and comes back to that one from then on.
	pub fn go(&mut self, route: Route) {
		self.route = route;
		self.enter();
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
	pub fn press_at(&mut self, (x, y): (f32, f32), times: usize) {
		let surface = self.ui.surface();
		let target = surface.hit_test(x, y).unwrap();
		for _ in 0..times {
			surface.dispatch_event(target, &NativeEvent::Press);
		}
		self.ui.pump();
	}

	pub fn spot(&self, name: &str, row: usize) -> (f32, f32) {
		self.middle(&button(name), row)
	}

	fn middle(&self, finder: &Finder, row: usize) -> (f32, f32) {
		let frame = self.ui.find_all(finder)[row].frame;
		(frame.x + frame.width / 2.0, frame.y + frame.height / 2.0)
	}

	/// Fills in the field with this name, in the given row from the top down.
	pub fn write(&mut self, name: &str, row: usize, text: &str) {
		let (x, y) = self.middle(&Finder::aria_role(Role::TextBox, name), row);
		let surface = self.ui.surface();
		let target = surface.hit_test(x, y).unwrap();
		let value = text.to_owned();
		surface.dispatch_event(target, &NativeEvent::Change { value });
		self.ui.pump();
	}

	pub fn press(&mut self, name: &str, row: usize) {
		self.press_at(self.spot(name, row), 1);
	}

	/// The state of each button with this name, from the top down.
	pub fn state(&self, name: &str) -> Vec<ButtonState> {
		self.ui
			.find_all(&button(name))
			.iter()
			.map(ButtonState::of)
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

/// A server that can't be reached, and how often it was asked.
pub(crate) fn unreachable<Q>() -> (QueryScope<Args<Q>, Q::Output, FnError>, Arc<AtomicUsize>)
where
	Q: Operation,
	Q::Output: Clone,
{
	serving::<Q>(|| Err(FnError::Network("offline".into())))
}

/// A server that always gives this `answer`, and how often it was asked.
pub(crate) fn serving<Q>(
	answer: impl Fn() -> Result<Q::Output, FnError> + Send + Sync + 'static,
) -> (QueryScope<Args<Q>, Q::Output, FnError>, Arc<AtomicUsize>)
where
	Q: Operation,
	Q::Output: Clone,
{
	let asked = Arc::new(AtomicUsize::new(0));
	let count = asked.clone();
	let server = QueryScope::new(move |_: Args<Q>| {
		count.fetch_add(1, Ordering::SeqCst);
		std::future::ready(answer())
	})
	.with_name(query_scope::<Q>().name());
	(server, asked)
}

/// Checks that a page asks once per visit when `known` is out of date and can't
/// be read again, however often it's drawn. `answers` is what else the page
/// needs.
pub(crate) fn assert_asks_once<Q>(
	route: Route,
	answers: fn(&QueryClient),
	request: Q,
	known: Q::Output,
) where
	Q: Operation,
	Q::Output: Clone,
{
	set_clock(1_800_000_000_000);
	let (server, asked) = unreachable::<Q>();
	let mut page = Visit::open(Route::Do, answers);
	page.client
		.set_query_data(&server, Args::new(request), known);
	page.go(route);
	drop(page.client.invalidate_scope(&server));
	for _ in 0..5 {
		advance(Duration::from_secs(5));
		page.ui.pump();
	}
	// One read, which the query itself tries three times more.
	assert_eq!(asked.swap(0, Ordering::SeqCst), 4, "{:?}", page.route);

	page.leave();
	page.enter();
	for _ in 0..5 {
		advance(Duration::from_secs(5));
		page.ui.pump();
	}
	let again = asked.load(Ordering::SeqCst);
	assert_eq!(again, 4, "{:?} on the next visit", page.route);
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
	use ButtonState::{Disabled, Ready};
	const BUSY: ButtonState = ButtonState::BUSY;

	for &choice in choices {
		let mut page = open();
		let spots: Vec<_> = choices.iter().map(|name| page.spot(name, 0)).collect();
		page.press_at(page.spot(choice, 0), 2);
		assert_eq!(page.sent::<M>(), 1, "{choice}: two quick presses");
		for spot in spots {
			page.press_at(spot, 1);
		}
		assert_eq!(page.sent::<M>(), 1, "{choice}: presses while it waits");
		assert_eq!(page.state(busy), [BUSY], "{choice}: the pressed button");
		assert_eq!(page.state(choice), [Ready], "{choice}: the other row");
		for other in choices.iter().filter(|other| **other != choice) {
			assert_eq!(
				page.state(other),
				[Disabled, Ready],
				"{other} beside {choice}"
			);
		}

		page.press(choice, 0);
		assert_eq!(page.sent::<M>(), 2, "{choice}: the other row's press");
		page.leave();
		page.enter();
		assert_eq!(
			page.state(busy),
			[BUSY, BUSY],
			"{choice}: after coming back"
		);
		assert_eq!(page.shows(refused), 0);

		page.answer();
		assert_eq!((page.state(busy).len(), page.shows(refused)), (0, 2));
		let alerts = page.ui.find_all(&Finder::aria_role(Role::Alert, refused));
		assert_eq!(alerts.len(), 2, "{choice}: the refusals are announced");
		for name in choices {
			assert_eq!(
				page.state(name),
				[Ready, Ready],
				"{name}: after the refusals"
			);
		}

		page.press(choice, 0);
		assert_eq!(page.sent::<M>(), 3, "{choice}: another try");
		assert_eq!((page.state(busy), page.shows(refused)), (vec![BUSY], 1));
		page.leave();
		page.answer();
		page.enter();
		assert_eq!(
			page.state(choice),
			[Ready, Ready],
			"{choice}: answered while away"
		);
		page.press(choice, 0);
		assert_eq!(page.sent::<M>(), 4, "{choice}: a try after coming back");
	}
}
