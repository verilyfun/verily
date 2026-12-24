//! The agent permissions Verily can explain, shared by consent and Settings.

use leptoskit::idp::AppInfo;
use leptoskit::idp::ScopeDescription;
use leptoskit::prelude::Element;
use leptoskit::prelude::View;

use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::theme;

pub(crate) const CATALOGUE: &str = "verily:catalogue";
pub(crate) const PROGRESS: &str = "verily:progress";
pub(crate) const CREATE: &str = "verily:create";

/// What an agent may do. Each level includes the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Access {
	Catalogue,
	Progress,
	/// Prepare changes. The person's phone still has to confirm each one.
	Create,
}

impl Access {
	/// The levels an agent asked for, narrowest first. A person can allow
	/// only a level it asked for. `None` when Verily can't explain them all.
	pub(crate) fn requested(scopes: &[ScopeDescription]) -> Option<Vec<Self>> {
		let mut levels = scopes
			.iter()
			.map(|scope| match scope.name.as_str() {
				CATALOGUE => Some(Self::Catalogue),
				PROGRESS => Some(Self::Progress),
				CREATE => Some(Self::Create),
				_ => None,
			})
			.collect::<Option<Vec<_>>>()?;
		levels.sort_unstable();
		levels.dedup();
		(!levels.is_empty()).then_some(levels)
	}

	/// The widest level among an agent's scopes, which says all it can do.
	pub(crate) fn from_scopes(scopes: &[ScopeDescription]) -> Option<Self> {
		Self::requested(scopes)?.pop()
	}

	pub(crate) const fn scope(self) -> &'static str {
		match self {
			Self::Catalogue => CATALOGUE,
			Self::Progress => PROGRESS,
			Self::Create => CREATE,
		}
	}

	pub(crate) fn description(self, l10n: &L10n) -> &'static str {
		match self {
			Self::Catalogue => l10n.agent_catalogue(),
			Self::Progress => l10n.agent_progress(),
			Self::Create => l10n.agent_create(),
		}
	}

	pub(crate) fn limits(self, l10n: &L10n) -> &'static str {
		match self {
			Self::Catalogue | Self::Progress => l10n.agent_limits(),
			Self::Create => l10n.agent_create_limits(),
		}
	}

	pub(crate) fn allow(self, l10n: &L10n) -> &'static str {
		match self {
			Self::Catalogue => l10n.agent_allow_catalogue(),
			Self::Progress => l10n.agent_allow_progress(),
			Self::Create => l10n.agent_allow_create(),
		}
	}
}

/// The site is the only independent context for a self-declared app name.
pub(crate) fn identity(app: &AppInfo) -> Element {
	let l10n = use_l10n();
	View()
		.class(theme::STACK)
		.child(chrome::Title(app.name.clone()))
		.children(
			app.site
				.as_deref()
				.map(|site| chrome::Muted(l10n.agent_from(site))),
		)
}

#[cfg(test)]
pub(crate) mod fixture {
	use leptoskit::native::Role;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;

	pub fn button(name: &str) -> Finder {
		Finder::aria_role(Role::Button, name)
	}

	pub fn tester(mut render: impl FnMut() -> Element + 'static) -> WidgetTester {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| {
					shared.provide();
					render()
				})
			},
			390.0,
			1000.0,
		)
		.unwrap()
	}

	pub fn app() -> AppInfo {
		AppInfo {
			client_id: "private-client-id".into(),
			name: "Hiker".into(),
			site: Some("hiker.example".into()),
		}
	}

	pub fn scope(name: &str) -> ScopeDescription {
		ScopeDescription {
			name: name.into(),
			description: "raw permission".into(),
		}
	}
}
