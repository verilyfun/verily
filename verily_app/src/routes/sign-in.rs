//! The dedicated sign-in screen, `/sign-in`.

use leptoskit::component;
use leptoskit::prelude::Element;

/// Keep repeated parameters distinguishable from a single return address.
#[derive(leptoskit_router::Route, Clone, Debug, Default, PartialEq)]
pub struct SignIn {
	pub return_to: Vec<String>,
}

impl SignIn {
	/// The router has already decoded the outer parameter. Pass the IdP's
	/// form-encoded query through byte for byte, including state and PKCE.
	pub(crate) fn authorize_target(&self) -> Option<&str> {
		let [target] = self.return_to.as_slice() else {
			return None;
		};
		let query = target.strip_prefix("/oauth/authorize?")?;
		if query.is_empty() || !query.contains('=') {
			return None;
		}
		let mut bytes = query.bytes();
		while let Some(byte) = bytes.next() {
			match byte {
				b'%' => {
					let high = char::from(bytes.next()?).to_digit(16)?;
					let low = char::from(bytes.next()?).to_digit(16)?;
					if matches!(high * 16 + low, 0..=31 | 127) {
						return None;
					}
				}
				b'&' | b'=' | b'+' | b'-' | b'.' | b'_' | b'*' | b'~' => {}
				b if b.is_ascii_alphanumeric() => {}
				_ => return None,
			}
		}
		Some(target)
	}
}

/// Only browser authorization requests use the IdP's sign-in flow.
#[component]
pub fn Page(route: &SignIn) -> Element {
	match route.authorize_target() {
		#[cfg(feature = "web")]
		Some(target) => {
			crate::chrome::Page(leptoskit::prelude::Fragment::new().with(agent_sign_in(target)))
		}
		_ => crate::sign_in::SignIn(),
	}
}

#[cfg(feature = "web")]
fn agent_sign_in(target: &str) -> Element {
	use leptoskit::auth_ui;
	use leptoskit::prelude::Get;
	use leptoskit::reactive::Owner;

	// auth_ui needs one owner for its queries, form and redirect effect
	// across all redraws. The session store owns and cleans up this child.
	let client = leptoskit::query::use_query_client();
	let title = crate::l10n::use_l10n().app_title();
	let owner = crate::state::remember("sign_in.agent", || {
		let owner = Owner::new();
		owner.with(|| {
			client.provide();
			let layout = auth_ui::Layout::default().app_name(title);
			auth_ui::provide(auth_ui::Appearance::default().layout(layout));
		});
		owner
	});
	owner.get().with(|| {
		auth_ui::SignIn::new()
			.redirect_to("/sign-in")
			.return_to(Some(target))
			.into()
	})
}

#[cfg(test)]
mod tests {
	use crate::Route;
	use crate::initial_route;

	#[test]
	fn provider_and_email_round_trip_the_idp_query_once() {
		let path = "/sign-in?return_to=%2Foauth%2Fauthorize%3Fclient_id%3Dagent%26state%3Da%252Bb%2526c%26scope%3Dread%2Bmore%26redirect_uri%3Dhttps%253A%252F%252Fexample.org&auth=second_factor";
		let Route::SignIn(page) = initial_route(path) else {
			panic!("expected the sign-in route");
		};
		assert_eq!(
			page.authorize_target(),
			Some(
				"/oauth/authorize?client_id=agent&state=a%2Bb%26c&scope=read+more&redirect_uri=https%3A%2F%2Fexample.org"
			)
		);
	}

	#[test]
	fn only_a_single_exact_local_authorize_path_is_allowed() {
		for target in [
			"",
			"//example.org",
			"https://example.org",
			"/%2Fexample.org",
			"/oauth/authorize",
			"/oauth/authorize?",
			"/oauth/authorize/../other?a=b",
			"/oauth/authorize?x=a#fragment",
			"/oauth/authorize?x=a\\b",
			"/oauth/authorize?x=\n",
			"/oauth/authorize?x=%0D%0A",
			"/oauth/authorize?x=%zz",
			"/settings?x=y",
			"%2Foauth%2Fauthorize%3Fx%3Dy",
		] {
			let page = super::SignIn {
				return_to: vec![target.into()],
			};
			assert_eq!(page.authorize_target(), None);
		}
		let Route::SignIn(page) =
			initial_route("/sign-in?return_to=/oauth/authorize?x=y&return_to=//example.org")
		else {
			panic!("expected the sign-in route");
		};
		assert_eq!(page.authorize_target(), None);
	}
}
