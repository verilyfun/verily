//! Addresses a phone can open to hand someone back to a partner App.
//!
//! The server checks an address before it accepts a verification request, and
//! the app checks it again before opening it. `ios/App.swift` and
//! `android/app/src/main/java/MainActivity.kt` apply the same rules last.

/// Schemes no partner App may claim.
const RESERVED: [&str; 4] = [
	"com.apple.",
	"com.android.",
	"com.google.android.",
	"fun.verily.",
];

/// Whether both phones would open this address: an HTTPS page on a public
/// host, or an App's own reverse-domain scheme. The caller checks its query.
#[must_use]
pub fn phones_open(address: &str) -> bool {
	if address.len() > 512
		|| !address.bytes().all(plain)
		|| address.split('%').skip(1).any(|escape| {
			escape
				.get(..2)
				.and_then(|digits| u8::from_str_radix(digits, 16).ok())
				.is_none_or(|b| b.is_ascii_control() || b == b'\\')
		}) {
		return false;
	}
	let Some((scheme, target)) = address.split_once(":/") else {
		return false;
	};
	let path = target.split('?').next().unwrap_or_default();
	// iPhone looks for dots in the decoded path.
	let decoded = path
		.to_ascii_lowercase()
		.replace("%2e", ".")
		.replace("%2f", "/");
	// Android compares an address with its normalized form, which has no empty
	// parts.
	if path.is_empty()
		|| path.get(1..).is_some_and(|rest| rest.contains("//"))
		|| decoded.split('/').any(|part| matches!(part, "." | ".."))
	{
		return false;
	}
	let authority = path
		.strip_prefix('/')
		.and_then(|rest| rest.split('/').next());
	if scheme == "https" {
		return authority.is_some_and(public_host);
	}
	// Require a reverse-domain namespace. A denylist of system URL
	// handlers cannot cover every OS version and installed service.
	scheme.len() <= 63
		&& scheme.starts_with(|c: char| c.is_ascii_lowercase())
		&& scheme.split('.').count() >= 3
		&& scheme.split('.').all(label)
		&& !RESERVED.iter().any(|&prefix| scheme.starts_with(prefix))
		&& authority.is_none_or(app_host)
}

/// Android takes a host with several parts for a domain name, whose last part
/// can't begin with a digit.
fn app_host(host: &str) -> bool {
	host.split('.').all(label)
		&& host
			.rsplit_once('.')
			.is_none_or(|(_, last)| !last.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether both phones take this character as it is. They refuse an address with
/// quotation marks or brackets that aren't encoded. They would take a `*`, but it
/// reads like a wildcard, and an address is always exact.
fn plain(b: u8) -> bool {
	b.is_ascii_alphanumeric() || b"-._~:/?@!$&'()+,;=%".contains(&b)
}

fn public_host(authority: &str) -> bool {
	let host = authority
		.strip_suffix(":443")
		.unwrap_or(authority)
		.to_ascii_lowercase();
	host != "verily.fun"
		&& host.contains('.')
		&& host.split('.').all(label)
		&& host.rsplit('.').next().is_some_and(|tld| {
			tld.bytes().all(|b| b.is_ascii_alphabetic())
				&& !matches!(tld, "local" | "internal" | "localhost")
		})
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

	/// What `java.net.URI` and Foundation's `URLComponents` said about each of them.
	#[test]
	fn only_the_characters_that_both_phones_take_are_taken() {
		const REFUSED: &str = r##""#%*<>[\]^`{|}"##;
		for c in ' '..='\u{7f}' {
			let takes = c.is_ascii_graphic() && !REFUSED.contains(c);
			for address in [
				format!("https://a.example/x{c}y"),
				format!("https://a.example/x?k{c}y=1"),
				format!("com.example.app://cb/x{c}y"),
				format!("com.example.app://cb?k=1{c}y"),
				format!("com.example.app:/x{c}y"),
			] {
				assert_eq!(phones_open(&address), takes, "{address}");
			}
		}
	}

	#[test]
	fn an_app_is_reached_by_a_public_page_or_its_own_scheme() {
		for address in [
			"https://partner.example",
			"https://Partner.example:443/cb?x=%2F",
			"com.example.app://callback",
			"com.example.app:/callback?x=1",
			"com.example.my-app://return.here/now",
			"com.example.app://1",
			"com.example.app://1.v2/now",
			"com.example.app:/a%2F%2fb/c%2F.d",
			"https://partner.example/cb?next=https://a.example//x",
		] {
			assert!(phones_open(address), "{address}");
		}
		for address in [
			"hiker://callback",
			"example.hiker://callback",
			"com.example.app:callback",
			"com.example.app://callback:8080",
			"com.example.app://Callback",
			"com.example.app://@callback",
			"com.example.app://v1.2",
			"com.example.app://return.2here/now",
			"com.example.app:///callback",
			"com.example.app://callback//done",
			"Com.example.app://callback",
			"com.apple.settings://open",
			"com.android.system://open",
			"com.google.android.gm://open",
			"fun.verily.app://open",
			"verily://link",
			"http://partner.example/",
			"https://verily.fun/link",
			"https://partner.example:8443",
			"https://partner.xn--p1ai/cb",
			"https://127.0.0.1",
			"https://host.local",
			"https://a.example/%0d",
			"https://a.example/%5c",
			"https://a.example/%2e./cb",
			"https://a.example/cb%2F..",
			"https://a.example/%2e%2fcb",
			"com.example.app://a/%2e%2e%2fb",
			"https://a.example//cb",
			"https://a.example/cb//",
			"https://a.example/cb#x",
		] {
			assert!(!phones_open(address), "{address}");
		}
	}
}
