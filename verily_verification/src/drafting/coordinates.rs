//! Finds the coordinates a creator wrote in their idea.
//!
//! A model asked for a place will happily invent one, and a wrong pin looks
//! exactly like a right one. So a drafted point is kept only when the creator
//! wrote it.

/// About ten centimetres.
const SAME: f64 = 1e-6;

/// The words that may stand between a latitude and its longitude.
const LABELS: [&str; 7] = ["and", "lat", "latitude", "lng", "lon", "long", "longitude"];

/// Whether `idea` holds `point` as a latitude followed by its longitude, both
/// with decimals: `51.5074, -0.1278` or `51.5074° N, 0.1278° W`.
pub(super) fn wrote(idea: &str, point: (f64, f64)) -> bool {
	let numbers = decimals(idea);
	numbers.windows(2).any(|pair| {
		(pair[0].value - point.0).abs() < SAME
			&& (pair[1].value - point.1).abs() < SAME
			&& only_labels(&idea[pair[0].end..pair[1].start])
	})
}

/// A number with a decimal point, and where it stands in the idea. `end` is
/// after its compass letter.
struct Decimal {
	value: f64,
	start: usize,
	end: usize,
}

fn decimals(idea: &str) -> Vec<Decimal> {
	let mut found = Vec::new();
	let mut rest = 0;
	while let Some(offset) = idea[rest..].find(|c: char| c.is_ascii_digit()) {
		let digits = rest + offset;
		let length = idea[digits..]
			.find(|c: char| !c.is_ascii_digit() && c != '.')
			.unwrap_or(idea.len() - digits);
		// A full stop after a number ends the sentence.
		let written = idea[digits..digits + length].trim_end_matches('.');
		rest = digits + length;
		let Some(value) = written
			.contains('.')
			.then(|| written.parse::<f64>().ok())
			.flatten()
		else {
			continue;
		};
		let sign = idea[..digits]
			.chars()
			.next_back()
			.filter(|c| matches!(c, '-' | '\u{2212}'));
		let end = digits + written.len();
		let (compass, end) = compass(idea, end);
		found.push(Decimal {
			value: if sign.is_some() || matches!(compass, Some('s' | 'w')) {
				-value
			} else {
				value
			},
			start: digits - sign.map_or(0, char::len_utf8),
			end,
		});
	}
	found
}

/// The compass letter right after a number, and where it ends.
fn compass(idea: &str, end: usize) -> (Option<char>, usize) {
	let after = idea[end..].trim_start_matches([' ', '°']);
	let mut letters = after.chars();
	let letter = letters
		.next()
		.map(|c| c.to_ascii_lowercase())
		.filter(|c| matches!(c, 'n' | 's' | 'e' | 'w'));
	match letter {
		Some(letter) if !letters.next().is_some_and(char::is_alphanumeric) => {
			(Some(letter), idea.len() - after.len() + letter.len_utf8())
		}
		_ => (None, end),
	}
}

fn only_labels(between: &str) -> bool {
	between
		.split(|c: char| !c.is_alphanumeric())
		.filter(|word| !word.is_empty())
		.all(|word| LABELS.contains(&word.to_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
	use super::*;

	const LONDON: (f64, f64) = (51.5074, -0.1278);

	#[test]
	fn a_pair_is_found_however_a_creator_writes_it() {
		for idea in [
			"Wave at 51.5074, -0.1278.",
			"Wave at (51.5074,-0.1278) and smile",
			"Wave at 51.5074 -0.1278",
			"Wave at 51.5074, \u{2212}0.1278",
			"Wave at 51.5074° N, 0.1278° W.",
			"Wave at 51.5074N 0.1278W",
			"Wave at latitude 51.5074 and longitude -0.1278",
			"Lat: 51.5074; Lng: -0.1278. Wave 3 times.",
			"Run 2.5 km, then wave at 51.507400, -0.127800",
		] {
			assert!(wrote(idea, LONDON), "{idea}");
		}
		assert!(wrote(
			"Surf at 33.8908° S, 151.2743° E",
			(-33.8908, 151.2743)
		));
	}

	#[test]
	fn anything_else_is_the_models_own_guess() {
		for idea in [
			"Wave at Trafalgar Square in London",
			"",
			"Wave at 51.5074",
			"Wave at 51.5074, 0.1278",
			"Wave at 51.5074, -0.1279",
			// The longitude first is another place.
			"Wave at -0.1278, 51.5074",
			"Pay 51.5074 dollars at -0.1278",
			"Wave at 51.5074.1, -0.1278",
			"Wave at 151.5074, -0.1278",
		] {
			assert!(!wrote(idea, LONDON), "{idea}");
		}
		// Counts are not coordinates.
		assert!(!wrote("Do 5, 10 or 15 squats", (5.0, 10.0)));
		assert!(!wrote("Run 2.5 km in 10.5 minutes", (2.5, 10.5)));
	}
}
