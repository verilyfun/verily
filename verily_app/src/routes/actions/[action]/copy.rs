//! A copy of an action, `/actions/:action/copy`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit_router::Route;

use crate::editor::Editor;
use crate::editor::Start;
use crate::routes::Navigation;

/// `/actions/:action/copy`.
#[derive(Route, Clone, Debug, PartialEq)]
pub struct CopyAction {
	pub action: String,
}

/// A new action that starts with everything from this one but its dates.
#[component]
pub fn Page(route: &CopyAction, navigation: &Navigation) -> Element {
	Editor(Start::Copy(route.action.clone()), navigation.clone())
}
