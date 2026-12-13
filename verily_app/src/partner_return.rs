//! Partner returns are one-shot RPC replies. Never launch a route parameter,
//! reserialize the registered address, or retain a code for a retry.

use leptoskit::query::{QueryClient, now_ms};
use leptoskit_router::RouteUrl;

use crate::model::{AppLinkRedirect, AppLinkView};

pub(crate) fn session_id(client: &QueryClient) -> Option<String> {
	let state = client.get_query_state(&leptoskit::auth::client::session(), &())?;
	let session = state.data??;
	let now = i64::try_from(now_ms()).ok()?;
	(now > 0
		&& state.error.is_none()
		&& !state.meta.is_invalidated
		&& session.revoked_at.is_none()
		&& session.idle_expires_at.timestamp_millis() > now
		&& session.expires_at.timestamp_millis() > now)
		.then(|| session.id.to_string())
}

// The visit-owned signal covers leaving and returning to the same route.
// Also check the auth cache, which can change before the gate next renders.
pub(crate) fn current(client: &QueryClient, expected: Option<&str>) -> bool {
	expected.is_some_and(|id| session_id(client).as_deref() == Some(id))
}

pub(crate) struct Consent<'a>(pub &'a AppLinkView, pub bool);

impl Consent<'_> {
	pub(crate) async fn open(self, reply: AppLinkRedirect) -> bool {
		if !self.accepts(&reply.redirect_to) {
			return false;
		}
		open_checked(reply, 2).await
	}

	fn accepts(&self, url: &str) -> bool {
		let Self(shown, approved) = self;
		let base = shown.redirect_uri.as_str();
		if !safe_destination(base) {
			return false;
		}
		let separator = match base.split_once('?') {
			None => "?",
			Some((_, "")) => "",
			Some((_, query)) if query.ends_with('&') => "",
			Some(_) => "&",
		};
		let Some(fields) = url
			.strip_prefix(base)
			.and_then(|rest| rest.strip_prefix(separator))
		else {
			return false;
		};
		let mut fields = fields.split('&');
		let outcome = fields.next().unwrap_or_default();
		let matches = if *approved {
			outcome.strip_prefix("code=vlc_").is_some_and(|token| {
				token.len() == 32
					&& token
						.bytes()
						.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
			})
		} else {
			outcome == "error=access_denied"
		};
		matches
			&& match (shown.state.as_deref(), fields.next(), fields.next()) {
				(None, None, None) => true,
				(Some(state), Some(field), None) if field.starts_with("state=") => {
					field.len() <= 774
						&& !field.contains(['#', ';'])
						&& RouteUrl::parse(&format!("?{field}"))
							.query()
							.first()
							.is_some_and(|(_, value)| value == state)
				}
				_ => false,
			}
	}
}

pub(crate) async fn open_verification(reply: AppLinkRedirect, declined: bool) -> bool {
	if !verification_destination(&reply.redirect_to, declined) {
		return false;
	}
	open_checked(reply, 3).await
}

fn verification_destination(url: &str, declined: bool) -> bool {
	// The server rechecks the exact registration. Only a single, final
	// status parameter may be added, never credentials or a receipt.
	let Some((base, status)) = url.rsplit_once(['?', '&']) else {
		return false;
	};
	let separator = if base.contains('?') { '&' } else { '?' };
	base.starts_with("https://")
		&& url[base.len()..].starts_with(separator)
		&& safe_destination(base)
		&& !RouteUrl::parse(base).query().iter().any(|(key, _)| {
			matches!(
				key.trim().to_ascii_lowercase().as_str(),
				"status" | "request_id"
			)
		})
		&& if declined {
			status == "status=declined"
		} else {
			matches!(
				status,
				"status=verified" | "status=rejected" | "status=pending" | "status=cancelled"
			)
		}
}

// PhoneLinks reserves 0 and 1 for EVENTS and SCHEMES, 2 for links and 3 for requests.
async fn open_checked(reply: AppLinkRedirect, method: u32) -> bool {
	if cfg!(feature = "web") {
		return leptoskit::auth::client::go_to(&reply.redirect_to).is_ok();
	}
	#[cfg(all(target_arch = "wasm32", any(feature = "android", feature = "ios")))]
	{
		use leptoskit_bridge::{MethodId, guest::Client};

		let method = MethodId(method);
		let Ok(call) = Client::new("deep-link")
			.and_then(|client| client.call(method, reply.redirect_to.as_bytes()))
		else {
			return false;
		};
		drop(reply);
		call.await.is_ok_and(|bytes| bytes.is_empty())
	}
	#[cfg(not(all(target_arch = "wasm32", any(feature = "android", feature = "ios"))))]
	{
		let _ = method;
		false
	}
}

/// A conservative subset of server registrations that both OS parsers can
/// hand off verbatim. Only account linking accepts private-use app schemes.
pub(crate) fn safe_destination(base: &str) -> bool {
	if base.len() > 512
		|| !base.bytes().all(|b| b.is_ascii_graphic())
		|| base.contains(['#', '\\', '*'])
		|| base.split('%').skip(1).any(|escape| {
			escape
				.get(..2)
				.and_then(|digits| u8::from_str_radix(digits, 16).ok())
				.is_none_or(|b| b.is_ascii_control() || b == b'\\')
		}) {
		return false;
	}
	let Some((scheme, target)) = base.split_once(":/") else {
		return false;
	};
	let (path, query) = target.split_once('?').unwrap_or((target, ""));
	if path.is_empty()
		|| query.contains(';')
		|| path.split('/').any(|part| {
			matches!(
				part.to_ascii_lowercase().replace("%2e", ".").as_str(),
				"." | ".."
			)
		})
		|| RouteUrl::parse(base).query().iter().any(|(key, _)| {
			let key = key.trim().to_ascii_lowercase();
			key.contains(['%', '[', ']', '\u{fffd}'])
				|| matches!(
					key.as_str(),
					"code" | "state" | "error" | "error_uri" | "error_description"
				)
		}) {
		return false;
	}
	let authority = path
		.strip_prefix('/')
		.and_then(|rest| rest.split('/').next());
	if scheme == "https" {
		let Some(host) = authority else { return false };
		let host = host
			.strip_suffix(":443")
			.unwrap_or(host)
			.to_ascii_lowercase();
		return host != "verily.fun"
			&& host.contains('.')
			&& host.split('.').all(label)
			&& host.rsplit('.').next().is_some_and(|tld| {
				tld.bytes().all(|b| b.is_ascii_alphabetic())
					&& !matches!(tld, "local" | "internal" | "localhost")
			});
	}
	// Require a reverse-domain namespace. A denylist of system URL
	// handlers cannot cover every OS version and installed service.
	scheme.len() <= 63
		&& scheme.starts_with(|c: char| c.is_ascii_lowercase())
		&& scheme.split('.').count() >= 3
		&& scheme.split('.').all(label)
		&& ![
			"com.apple.",
			"com.android.",
			"com.google.android.",
			"fun.verily.",
		]
		.iter()
		.any(|&prefix| scheme.starts_with(prefix))
		&& authority.is_none_or(|host| host.split('.').all(label))
}

fn label(value: &str) -> bool {
	(1..=63).contains(&value.len())
		&& !value.starts_with('-')
		&& !value.ends_with('-')
		&& value
			.bytes()
			.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
	use super::*;

	fn shown(base: &str) -> AppLinkView {
		AppLinkView {
			app_id: "demo".into(),
			app_name: "Hiker".into(),
			session_id: "session".into(),
			redirect_uri: base.into(),
			state: Some(" a+b%&= ".into()),
		}
	}

	#[test]
	fn only_the_displayed_registration_decision_and_state_can_return() {
		let view = shown("https://Partner.example:443/link?keep=%2f");
		let consent = Consent(&view, true);
		let code = "code=vlc_0123456789abcdef0123456789ABC_-D";
		let state = "state=+a%2Bb%25%26%3D+";
		let reply = format!("{}&{code}&{state}", view.redirect_uri);
		assert!(consent.accepts(&reply));
		assert!(!Consent(&view, false).accepts(&reply));
		for invalid in [
			reply.replace("%2f", "%2F"),
			reply.replace("Partner.example", "partner.example"),
			reply.replace("link?", "link/other?"),
			reply.replace(code, "error=access_denied"),
			reply.replace(code, "code=wrong"),
			reply.replace(state, "state=swapped"),
			format!("{reply}&{state}"),
			format!("{reply}#fragment"),
			format!("{reply}&more=1"),
		] {
			assert!(!consent.accepts(&invalid));
		}
	}

	#[test]
	fn denial_preserves_every_registered_separator_and_needs_no_code() {
		for (base, separator) in [
			("com.example.hiker://callback", "?"),
			("com.example.hiker:/return?", ""),
			("https://partner.example/cb?x=1&", ""),
			("https://partner.example/cb?x=1", "&"),
		] {
			let mut view = shown(base);
			view.state = None;
			let denial = Consent(&view, false);
			let reply = format!("{base}{separator}error=access_denied");
			assert!(denial.accepts(&reply));
			assert!(!denial.accepts(&format!("{reply}&state=added")));
		}
	}

	#[test]
	fn verification_only_accepts_a_matching_https_status() {
		let declined = |url: &str| verification_destination(url, true);
		let returned = |url: &str| verification_destination(url, false);
		for status in ["verified", "pending", "rejected", "cancelled", "declined"] {
			let url = format!("https://partner.example/cb?x=%2F&status={status}");
			assert_eq!(declined(&url), status == "declined");
			assert_eq!(returned(&url), status != "declined");
		}
		for url in [
			"com.example.app://callback?status=verified",
			"https://partner.example/cb?status=approved",
			"https://partner.example/cb?%73tatus=declined&status=verified",
			"https://partner.example/cb?code=other&status=verified",
			"https://partner.example/cb?request_id=other&status=verified",
			"https://partner.example/cb?status=verified&extra=1",
			"https://partner.example/cb&status=verified",
		] {
			assert!(!returned(url));
		}
	}

	#[test]
	fn registration_alone_cannot_enable_a_system_handler_or_ambiguous_target() {
		for base in [
			"verily://link",
			"https://verily.fun/link",
			"file:///tmp/foo",
			"intent://x",
			"sms://number",
			"facetime://contact",
			"com.apple.settings://open",
			"com.android.system://open",
			"javascript:alert(1)",
			"http://partner.example/",
			"https://partner.example:8443",
			"https://u@partner.example",
			"https://host.local",
			"https://127.0.0.1",
			"https://[::1]",
			"https://0x7f.1",
			"https://a.example/%0d",
			"https://a.example/%5c",
			"https://a.example/%2e./cb",
			"https://a.example/cb#x",
			"https://a.example/cb?%73tate=x",
			"com.example.app://@callback",
			"com.example.app:///cb",
		] {
			assert!(!safe_destination(base), "{base}");
		}
	}
}
