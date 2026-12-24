//! Offline widget harness for the partner pages.

use leptoskit::native::Role;
use leptoskit::prelude::Element;
use leptoskit::reactive::Owner;
use leptoskit::remember::ScreenState;
use leptoskit_testing::{Finder, WidgetTester};

use crate::test_runtime::install;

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
