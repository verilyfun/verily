//! Which addresses Verily calls for a partner App.
//!
//! A creator chooses the URL, so a call could be aimed at Verily's own
//! network. Only `https` on the standard port at a public address is allowed.
//! The URL is checked when it is saved, and what its host resolves to is
//! checked again on every call, because DNS can change in between.

use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::SocketAddr;

use url::Host;
use url::Url;

/// Names that only mean something inside a private network.
const PRIVATE_SUFFIXES: [&str; 12] = [
	".localhost",
	".local",
	".internal",
	".intranet",
	".lan",
	".home",
	".corp",
	".private",
	".localdomain",
	".home.arpa",
	".in-addr.arpa",
	".ip6.arpa",
];

/// Checks the shape of a partner URL, without resolving its host.
///
/// # Errors
///
/// Returns a static code for the first rule the URL breaks.
pub fn validate_outbound_url(raw: &str) -> Result<Url, &'static str> {
	let parsed = Url::parse(raw.trim()).map_err(|_| "invalid_url")?;
	if parsed.scheme() != "https" {
		return Err("https_required");
	}
	if !parsed.username().is_empty() || parsed.password().is_some() {
		return Err("userinfo_forbidden");
	}
	if parsed.fragment().is_some() {
		return Err("fragment_forbidden");
	}
	// The parser already dropped an explicit 443.
	if parsed.port().is_some() {
		return Err("port_forbidden");
	}
	match parsed.host().ok_or("missing_host")? {
		Host::Ipv4(ip) if !public_v4(ip) => Err("private_ip_forbidden"),
		Host::Ipv6(ip) if !public_v6(ip) => Err("private_ip_forbidden"),
		Host::Domain(name) if private_name(name) => Err("private_host_forbidden"),
		_ => Ok(parsed),
	}
}

fn private_name(name: &str) -> bool {
	let name = name.trim_end_matches('.').to_ascii_lowercase();
	!name.contains('.') || PRIVATE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// The address to pin a call to. One private answer among public ones
/// refuses the host, so a mixed DNS reply cannot slip a private one through.
pub(super) async fn resolve(url: &Url) -> Result<SocketAddr, &'static str> {
	const PORT: u16 = 443;
	let addresses: Vec<SocketAddr> = match url.host().ok_or("missing_host")? {
		Host::Ipv4(ip) => vec![(ip, PORT).into()],
		Host::Ipv6(ip) => vec![(ip, PORT).into()],
		Host::Domain(name) => tokio::net::lookup_host((name, PORT))
			.await
			.map_err(|_| "dns_failed")?
			.collect(),
	};
	if addresses.iter().any(|address| !is_public(address.ip())) {
		return Err("private_ip_forbidden");
	}
	addresses.first().copied().ok_or("dns_failed")
}

const fn is_public(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(ip) => public_v4(ip),
		IpAddr::V6(ip) => public_v6(ip),
	}
}

/// False for every range the IANA special-purpose registry keeps off the
/// public internet, and for multicast and reserved space.
const fn public_v4(ip: Ipv4Addr) -> bool {
	!matches!(
		ip.octets(),
		[0 | 10 | 127 | 224.., ..]
			| [100, 64..=127, ..]
			| [169, 254, ..]
			| [172, 16..=31, ..]
			| [192, 0, 0 | 2, _]
			| [192, 88, 99, _]
			| [192, 168, ..]
			| [198, 18 | 19, ..]
			| [198, 51, 100, _]
			| [203, 0, 113, _]
	)
}

/// Only global unicast is public. An address that carries an IPv4 one is
/// judged by the address it carries.
const fn public_v6(ip: Ipv6Addr) -> bool {
	match ip.segments() {
		// Mapped, and NAT64.
		[0, 0, 0, 0, 0, 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
		// 6to4.
		| [0x2002, high, low, ..] => public_v4(embedded(high, low)),
		// Protocol assignments such as Teredo, and documentation.
		[0x2001, 0..=0x01ff | 0x0db8, ..] | [0x3fff, 0..=0x0fff, ..] => false,
		[first, ..] => first & 0xe000 == 0x2000,
	}
}

const fn embedded(high: u16, low: u16) -> Ipv4Addr {
	let [a, b] = high.to_be_bytes();
	let [c, d] = low.to_be_bytes();
	Ipv4Addr::new(a, b, c, d)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_https_on_the_standard_port_at_a_public_host_is_allowed() {
		for url in [
			"https://partner.example/webhooks/verily",
			"https://partner.example:443/hook?team=1",
			"https://8.8.8.8/hook",
			"https://[2606:4700::1111]/hook",
		] {
			assert!(validate_outbound_url(url).is_ok(), "{url}");
		}
		for (url, code) in [
			("not a url", "invalid_url"),
			("http://partner.example/hook", "https_required"),
			(
				"https://user:pass@partner.example/hook",
				"userinfo_forbidden",
			),
			("https://partner.example/hook#top", "fragment_forbidden"),
			("https://partner.example:8443/hook", "port_forbidden"),
			("https://localhost/hook", "private_host_forbidden"),
			("https://localhost./hook", "private_host_forbidden"),
			("https://intranet/hook", "private_host_forbidden"),
			("https://db.internal/hook", "private_host_forbidden"),
			("https://printer.LOCAL/hook", "private_host_forbidden"),
			("https://router.home.arpa/hook", "private_host_forbidden"),
			("https://127.1/hook", "private_ip_forbidden"),
			("https://0x7f000001/hook", "private_ip_forbidden"),
			("https://169.254.169.254/latest", "private_ip_forbidden"),
			("https://[::1]/hook", "private_ip_forbidden"),
			("https://[::ffff:127.0.0.1]/hook", "private_ip_forbidden"),
		] {
			assert_eq!(validate_outbound_url(url).unwrap_err(), code, "{url}");
		}
	}

	#[test]
	fn private_local_and_reserved_addresses_are_not_public() {
		for ip in [
			"0.0.0.0",
			"10.0.0.1",
			"100.64.0.1",
			"127.0.0.1",
			"169.254.169.254",
			"172.16.0.1",
			"172.31.255.255",
			"192.0.0.1",
			"192.0.2.1",
			"192.88.99.1",
			"192.168.1.1",
			"198.18.0.1",
			"198.19.255.255",
			"198.51.100.1",
			"203.0.113.1",
			"224.0.0.1",
			"240.0.0.1",
			"255.255.255.255",
			"::",
			"::1",
			"::7f00:1",
			"::ffff:10.0.0.1",
			"64:ff9b::a00:1",
			"64:ff9b:1::1",
			"100::1",
			"2001::1",
			"2001:2::1",
			"2001:db8::1",
			"2002:a00:1::1",
			"3fff::1",
			"fc00::1",
			"fd12:3456::1",
			"fe80::1",
			"fec0::1",
			"ff02::1",
		] {
			assert!(!is_public(ip.parse().unwrap()), "{ip}");
		}
	}

	#[test]
	fn ordinary_internet_addresses_are_public() {
		for ip in [
			"1.1.1.1",
			"100.63.255.255",
			"100.128.0.1",
			"172.15.0.1",
			"172.32.0.1",
			"192.0.1.1",
			"198.17.0.1",
			"223.255.255.255",
			"::ffff:8.8.8.8",
			"64:ff9b::808:808",
			"2001:4860:4860::8888",
			"2002:808:808::1",
			"2606:4700::1111",
		] {
			assert!(is_public(ip.parse().unwrap()), "{ip}");
		}
	}

	#[tokio::test]
	async fn a_literal_address_is_checked_again_when_it_is_called() {
		let public = Url::parse("https://8.8.8.8/hook").unwrap();
		assert_eq!(resolve(&public).await, Ok("8.8.8.8:443".parse().unwrap()));
		let private = Url::parse("https://[fd12::1]/hook").unwrap();
		assert_eq!(resolve(&private).await, Err("private_ip_forbidden"));
	}
}
