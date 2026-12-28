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

#[cfg_attr(
	not(target_arch = "wasm32"),
	allow(dead_code, reason = "only a phone receives links")
)]
pub(super) fn deliver(navigation: &Navigation, url: &str, mode: OpenMode) {
	if let Some(route) = destination(url) {
		match mode {
			OpenMode::Replace => navigation.replace(route),
			OpenMode::Navigate => navigation.navigate(route),
		}
	}
}

/// The request in a code the person scanned inside the app. An agent's code
/// names the server it is connected to, which can be any address, so accept
/// the one this build talks to as well. Nothing else a code says is followed.
pub(super) fn scanned(code: &str, origin: Option<&str>) -> Option<crate::Approve> {
	let code = code.trim();
	let path = origin.and_then(|origin| code.strip_prefix(origin)?.strip_prefix('/'));
	let route = match path {
		Some(path) => destination(&format!("verily://{path}")),
		None => destination(code),
	};
	match route? {
		Route::Approve(request) => Some(request),
		_ => None,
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
	// A creator funds on the phone what they wrote on a computer. The editor
	// only opens: it saves, funds and publishes nothing by itself.
	let (id, edits) = match id.strip_suffix("/edit") {
		Some(id) if page == "actions" => (id, true),
		_ => (id, false),
	};
	if !(1..=128).contains(&id.len())
		|| !id
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
	{
		return None;
	}
	match page {
		"actions" if id != "new" && edits => {
			Some(Route::EditAction(crate::EditAction { action: id.into() }))
		}
		"actions" if id != "new" => Some(Route::Action(crate::Action { action: id.into() })),
		"r" => Some(Route::VerifyRequest(crate::VerifyRequest {
			request: id.into(),
		})),
		"approve" => Some(crate::Approve { request: id.into() })
			.filter(crate::Approve::valid)
			.map(Route::Approve),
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
			"actions/hill-walk-0123abcd/edit",
			"r/req_99",
			"approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff",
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
			"verily://actions/new/edit",
			"verily://actions/one/copy",
			"verily://actions/one/edit/",
			"verily://actions/one/edit/edit",
			"verily://actions/one/edit?publish=1",
			"verily://actions/one/edit#fund",
			"verily://actions//edit",
			"verily://actions/edit/",
			"verily://actions/../r/one",
			"verily://actions/../edit",
			"verily://actions/a%2Fb/edit",
			"verily://r/one/edit",
			"verily://actions/a%2Fb",
			"verily://r/%2e%2e",
			"verily://r/",
			"verily://r/one#fragment",
			"verily://r/one?return_to=//other.test",
			"verily://sign-in?return_to=//other.test",
			"verily://approve/one",
			"verily://approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff/confirm",
			"verily://approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff?confirm=1",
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
	fn a_scan_opens_only_a_request_on_this_apps_own_server() {
		const ID: &str = "6f9619ff-8b86-4d01-b42d-00cf4fc964ff";
		let origin = Some("https://app.example.com");
		for code in [
			format!("https://app.example.com/approve/{ID}"),
			format!("https://verily.fun/approve/{ID}"),
			format!(" verily://approve/{ID}\n"),
		] {
			assert_eq!(scanned(&code, origin).unwrap().request, ID, "{code}");
		}
		for code in [
			format!("https://app.example.com.evil.test/approve/{ID}"),
			format!("https://app.example.com@evil.test/approve/{ID}"),
			format!("https://evil.test/approve/{ID}"),
			format!("https://app.example.com//approve/{ID}"),
			format!("https://app.example.com/approve/{ID}?next=//evil.test"),
			"https://app.example.com/actions/one".into(),
			"verily://r/one".into(),
			"vqr_aB9-T_f2AZh6cs-xNgp9UVa2".into(),
			String::new(),
		] {
			assert!(scanned(&code, origin).is_none(), "{code}");
		}
		assert!(scanned(&format!("https://app.example.com/approve/{ID}"), None).is_none());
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
