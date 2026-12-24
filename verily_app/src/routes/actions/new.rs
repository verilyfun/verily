//! A new action, `/actions/new`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit_router::Route;

use crate::editor::Editor;
use crate::routes::Navigation;

/// `/actions/new`.
#[derive(Route, Clone, Debug, PartialEq)]
pub struct NewAction;

/// A blank draft.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	Editor(None, navigation.clone())
}
