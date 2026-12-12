//! The dedicated sign-in screen, `/sign-in`.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::view;

use crate::sign_in::SignIn;

/// The same scrolling form as the signed-out session gate.
#[component]
pub fn Page() -> Element {
	view! { <SignIn /> }
}
