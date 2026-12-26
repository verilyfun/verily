//! Editing an action, `/actions/:action/edit`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit_router::Route;

use crate::editor::Editor;
use crate::editor::Start;
use crate::routes::Navigation;

/// `/actions/:action/edit`.
#[derive(Route, Clone, Debug, PartialEq)]
pub struct EditAction {
	pub action: String,
}

/// The saved draft, or the published action as it stands.
#[component]
pub fn Page(route: &EditAction, navigation: &Navigation) -> Element {
	Editor(Start::Own(route.action.clone()), navigation.clone())
}
