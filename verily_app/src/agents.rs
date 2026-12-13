//! The read permissions Verily can explain, shared by consent and Settings.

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

/// Progress includes the catalogue. A narrower grant is possible only if
/// the client actually included the catalogue scope in its request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
	Catalogue,
	Progress,
	Both,
}

impl Access {
	pub(crate) fn from_scopes(scopes: &[ScopeDescription]) -> Option<Self> {
		let mut catalogue = false;
		let mut progress = false;
		for scope in scopes {
			match scope.name.as_str() {
				CATALOGUE => catalogue = true,
				PROGRESS => progress = true,
				_ => return None,
			}
		}
		match (catalogue, progress) {
			(true, false) => Some(Self::Catalogue),
			(false, true) => Some(Self::Progress),
			(true, true) => Some(Self::Both),
			(false, false) => None,
		}
	}

	pub(crate) fn description(self, l10n: &L10n) -> &'static str {
		match self {
			Self::Catalogue => l10n.agent_catalogue(),
			Self::Progress | Self::Both => l10n.agent_progress(),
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
