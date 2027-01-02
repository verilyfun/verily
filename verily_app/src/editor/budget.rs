//! What a reward costs. Amounts stay in whole atoms, as the escrow holds
//! them, so the total is exact.

use leptoskit::prelude::Element;
use verily_shared::RewardTermsDraft;

use super::problems::Issue;
use crate::chrome;
use crate::l10n::use_l10n;

/// USDC's decimal places.
const PLACES: usize = 6;
/// The most one payout can be: a million USDC.
const MAX_PAYOUT: i64 = RewardTermsDraft::MAX_AMOUNT_PER_PAYOUT_ATOMS;

/// One payout as typed, `2.5`, in atoms. The server reads it the same way: no
/// sign, no exponent, and nothing left out before the point.
pub(super) fn payout(text: &str) -> Result<i64, Issue> {
	let (whole, fraction) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
	let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
	if whole.is_empty() || !digits(whole) || !digits(fraction) || fraction.len() > PLACES {
		return Err(Issue::Amount);
	}
	// Only digits are left, so what doesn't fit is too much.
	match format!("{whole}{fraction:0<PLACES$}").parse::<i64>() {
		Ok(0) => Err(Issue::Amount),
		Ok(atoms) if atoms <= MAX_PAYOUT => Ok(atoms),
		_ => Err(Issue::AmountTooLarge),
	}
}

/// Every payout together, in USDC.
fn total(atoms: i64, payouts: i64) -> Option<String> {
	let atoms = atoms.checked_mul(payouts)?;
	let scale = 10_i64.pow(PLACES as u32);
	let (whole, fraction) = (atoms / scale, atoms % scale);
	Some(if fraction == 0 {
		format!("{whole} USDC")
	} else {
		let fraction = format!("{fraction:0PLACES$}");
		format!("{whole}.{} USDC", fraction.trim_end_matches('0'))
	})
}

/// What a reward of this `amount` locks, once both are right.
pub(super) fn locked(amount: &str, payouts: Option<i64>) -> Option<String> {
	total(payout(amount).ok()?, payouts?)
}

/// What the creator is about to lock, or what's missing to work it out.
pub(super) fn line(amount: &str, payouts: Option<i64>) -> Element {
	let l10n = use_l10n();
	match locked(amount, payouts) {
		Some(total) => chrome::Body(l10n.editor_reward_budget(&total)),
		None => chrome::Muted(l10n.editor_reward_budget_incomplete()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_amount_is_read_to_the_last_atom_as_the_server_reads_it() {
		for (text, atoms) in [
			("2", 2_000_000),
			(" 2.5 ", 2_500_000),
			("5.", 5_000_000),
			("0.000001", 1),
			("999999.999999", 999_999_999_999),
			("1000000", MAX_PAYOUT),
		] {
			assert_eq!(payout(text), Ok(atoms), "{text}");
		}
		for text in [
			"",
			"0",
			"0.0",
			"-1",
			"+1",
			"1e3",
			"1,000",
			"0.0000001",
			"1.2.3",
			".5",
			"two",
		] {
			assert_eq!(payout(text), Err(Issue::Amount), "{text}");
		}
		for text in ["1000000.000001", "9223372036854775808", &"9".repeat(80)] {
			assert_eq!(payout(text), Err(Issue::AmountTooLarge), "{text}");
		}
	}

	#[test]
	fn a_total_is_exact_or_missing() {
		assert_eq!(total(2_500_000, 10).as_deref(), Some("25 USDC"));
		assert_eq!(total(1, 3).as_deref(), Some("0.000003 USDC"));
		assert_eq!(total(1_100_001, 7).as_deref(), Some("7.700007 USDC"));
		// The largest amount and number of payouts the server takes.
		assert_eq!(total(MAX_PAYOUT, 2048).as_deref(), Some("2048000000 USDC"));
		assert_eq!(
			total(MAX_PAYOUT - 1, 2048).as_deref(),
			Some("2047999999.997952 USDC")
		);
		assert_eq!(
			total(i64::MAX, 1).as_deref(),
			Some("9223372036854.775807 USDC")
		);
		assert_eq!(total(i64::MAX, 2), None);
	}
}
