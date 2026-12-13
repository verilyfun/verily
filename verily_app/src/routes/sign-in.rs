//! The dedicated sign-in screen, `/sign-in`.

use leptoskit::component;
use leptoskit::prelude::Element;

use crate::sign_in::SignIn;

/// The same scrolling form as the signed-out session gate.
#[component]
pub fn Page() -> Element {
	SignIn()
}
