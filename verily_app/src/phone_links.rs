//! Inbound phone activations only. Never open the supplied URL or use it as
//! a sign-in redirect. The typed destination stays under the normal auth gate.

use leptoskit_router::OpenMode;
use leptoskit_router::Routable as _;
use leptoskit_router::RouteUrl;

use crate::Navigation;
use crate::Route;

/// One listener per guest. Only the initial EVENTS snapshot can be empty.
/// Both mobile hosts suspend every subsequent call until a URL arrives.
#[cfg(all(target_arch = "wasm32", any(feature = "android", feature = "ios")))]
pub(super) fn listen(navigation: Navigation) {
	use leptoskit_plugin_deep_link::Activation;
	use leptoskit_plugin_deep_link::guest::DeepLinkClient;

	let Ok(client) = DeepLinkClient::new() else {
		return;
	};
	leptoskit::guest::spawn(async move {
		let mut mode = OpenMode::Replace;
		while let Ok((_, events)) = client.events().await {
			if events.is_empty() && mode == OpenMode::Navigate {
				break;
			}
			for event in events {
				if let Activation::Url(url) = event {
					deliver(&navigation, &url, mode);
				}
			}
			mode = OpenMode::Navigate;
		}
	});
}

pub(super) fn deliver(navigation: &Navigation, url: &str, mode: OpenMode) {
	if let Some(route) = destination(url) {
		match mode {
			OpenMode::Replace => navigation.replace(route),
			OpenMode::Navigate => navigation.navigate(route),
		}
	}
}

fn destination(url: &str) -> Option<Route> {
	// Check the original spelling before the browser-style router folds dot
	// segments, repeated slashes, fragments and escaped path separators.
	if url.len() > 8192 || url.contains(['#', '\\']) || !url.bytes().all(|b| b.is_ascii_graphic()) {
		return None;
	}
	let target = url
		.strip_prefix("https://verily.fun/")
		.or_else(|| url.strip_prefix("verily://"))?;
	if let Some(query) = target.strip_prefix("link?") {
		return partner(query);
	}
	let (page, id) = target.split_once('/')?;
	if !(1..=128).contains(&id.len())
		|| !id
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
	{
		return None;
	}
	match page {
		"actions" if id != "new" => Some(Route::Action(crate::Action { action: id.into() })),
		"r" => Some(Route::VerifyRequest(crate::VerifyRequest {
			request: id.into(),
		})),
		_ => None,
	}
}

fn partner(query: &str) -> Option<Route> {
	// Decode once with the same rules as the web route. The callback is
	// opaque data for the existing consent flow, never a navigation target.
	let url = RouteUrl::parse(&format!("/link?{query}"));
	if url.query().iter().any(|(key, value)| {
		!matches!(key.as_str(), "app" | "redirect_uri" | "state")
			|| value.is_empty()
			|| value.contains(['\u{fffd}', '\\'])
			|| value.chars().any(char::is_control)
	}) {
		return None;
	}
	let Route::Link(link) = Route::from_url(&url).ok()? else {
		return None;
	};
	if link.app.len() != 1 || link.redirect_uri.len() != 1 || link.state.len() > 1 {
		return None;
	}
	Some(Route::Link(link))
}

#[cfg(test)]
mod tests {
	use leptoskit_router::SystemBack;

	use super::*;
	use crate::initial_route;

	#[test]
	fn both_phone_forms_keep_the_typed_destination_and_decode_only_once() {
		for target in [
			"actions/act_123",
			"actions/hill-walk-0123abcd",
			"r/req_99",
			"link?app=demo&redirect_uri=demo%3A%2F%2Fcb%3Fx%3Da%252Fb%26y%3D2&state=a%2Bb+c",
		] {
			for origin in ["verily://", "https://verily.fun/"] {
				assert_eq!(
					destination(&format!("{origin}{target}")),
					Some(initial_route(&format!("/{target}")))
				);
			}
		}
	}

	#[test]
	fn rejects_other_authorities_routes_and_ambiguous_parameters() {
		for url in [
			"/actions/one",
			"http://verily.fun/actions/one",
			"https://verily.fun.evil.test/r/one",
			"https://verily.fun@evil.test/r/one",
			"https://evil.test@verily.fun/r/one",
			"https://verily.fun:443/r/one",
			"https://verily.fun//actions/one",
			"verily:///r/one",
			"verily://actions/new",
			"verily://actions/one/edit",
			"verily://actions/../r/one",
			"verily://actions/a%2Fb",
			"verily://r/%2e%2e",
			"verily://r/",
			"verily://r/one#fragment",
			"verily://r/one?return_to=//other.test",
			"verily://sign-in?return_to=//other.test",
			"verily://link/other?app=a&redirect_uri=demo://cb",
			"verily://link?app=a",
			"verily://link?app=a&redirect_uri=demo://cb&redirect%5Furi=demo://cb",
			"verily://link?app=a&redirect_uri=demo://cb&state=%0A",
			"verily://link?app=a&redirect_uri=demo://cb&code=opaque",
		] {
			assert!(destination(url).is_none());
		}
		assert!(destination(&format!("verily://r/{}", "a".repeat(129))).is_none());
	}

	#[test]
	fn cold_and_warm_deliveries_share_one_back_stack() {
		let nav = Navigation::new(Route::Index);
		deliver(&nav, "verily://actions/first", OpenMode::Replace);
		assert_eq!(nav.current(), initial_route("/actions/first"));
		assert!(!nav.can_go_back());
		deliver(&nav, "https://verily.fun/r/second", OpenMode::Navigate);
		deliver(&nav, "verily://r/second", OpenMode::Navigate);
		deliver(&nav, "verily://settings", OpenMode::Navigate);
		assert_eq!(nav.current(), initial_route("/r/second"));
		assert_eq!(nav.handle_system_back(), SystemBack::Consumed);
		assert_eq!(nav.current(), initial_route("/actions/first"));
		assert_eq!(nav.handle_system_back(), SystemBack::Propagate);
	}
}
