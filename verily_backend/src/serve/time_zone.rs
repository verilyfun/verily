//! The clock changes of one time zone, for a phone that knows only its name.

use chrono::Offset;
use chrono::TimeZone;
use chrono::Utc;
use leptoskit_rpc as rpc;
use verily_shared::Zone;

/// What the clocks in the zone called `name` do from 2026 until 20 years from
/// now. It says nothing about anybody, so it needs no account.
pub fn time_zone(name: &str) -> rpc::Result<Zone> {
	let unknown = || rpc::Error::invalid("invalidTimeZone");
	if name.len() > Zone::MAX_NAME {
		return Err(unknown());
	}
	let zone = name.parse::<chrono_tz::Tz>().map_err(|_| unknown())?;
	Zone::known(name, Utc::now(), |at| {
		zone.offset_from_utc_datetime(&at.naive_utc())
			.fix()
			.local_minus_utc()
	})
	.ok_or_else(unknown)
}
