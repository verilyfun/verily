//! Finds the coordinates a creator wrote in their idea.
//!
//! A model asked for a place will happily invent one, and a wrong pin looks
//! exactly like a right one. So a drafted point is kept only when the creator
//! wrote it.

/// About ten centimetres.
const SAME: f64 = 1e-6;

/// Whether `idea` holds `point`, both numbers with decimals: `51.5074,
/// -0.1278`, `51.5074° N, 0.1278° W`, or `longitude -0.1278, latitude 51.5074`.
///
/// Two bare numbers are a latitude and then a longitude. Words and compass
/// letters win over that order, and a pair they leave unclear is no point.
pub(super) fn wrote(idea: &str, point: (f64, f64)) -> bool {
	let numbers = decimals(idea);
	let mut rest = numbers.as_slice();
	let mut before = 0;
	while let [first, second, ..] = rest {
		let after = rest.get(2).map_or(idea.len(), |next| next.start);
		let written = pair(
			(first, second),
			&idea[before..first.start],
			&idea[first.end..second.start],
			&idea[second.end..after],
		);
		// A number belongs to one place only.
		let used = if let Some((latitude, longitude)) = written {
			if (latitude - point.0).abs() < SAME && (longitude - point.1).abs() < SAME {
				return true;
			}
			2
		} else {
			1
		};
		before = rest[used - 1].end;
		rest = &rest[used..];
	}
	false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
	Latitude,
	Longitude,
}

impl Axis {
	const fn other(self) -> Self {
		match self {
			Self::Latitude => Self::Longitude,
			Self::Longitude => Self::Latitude,
		}
	}
}

/// The latitude and longitude that two numbers in a row stand for, given the
/// text before, between, and after them.
fn pair(
	(first, second): (&Decimal, &Decimal),
	before: &str,
	between: &str,
	after: &str,
) -> Option<(f64, f64)> {
	let between = words(between).map(label).collect::<Option<Vec<_>>>()?;
	let between: Vec<_> = between.into_iter().flatten().collect();
	let mut before: Vec<_> = words(before).rev().map_while(label).flatten().collect();
	before.reverse();
	let after: Vec<_> = words(after).map_while(label).flatten().collect();
	let (first_word, second_word) = match (&before[..], &between[..], &after[..]) {
		([], [], []) => (None, None),
		([], [], [one]) => (None, Some(*one)),
		([one], [], _) => (Some(*one), None),
		([one], [two], _)
		| ([one, two], [], _)
		| ([], [], [one, two])
		| ([], [one], [two])
		| ([], [one, two], _) => (Some(*one), Some(*two)),
		// One word between two numbers could belong to either.
		_ => return None,
	};
	let first_axis = agreed(first.axis, first_word)?;
	let second_axis = agreed(second.axis, second_word)?;
	let first_axis = match (first_axis, second_axis) {
		(None, None) => Axis::Latitude,
		(Some(one), None) => one,
		(None, Some(two)) => two.other(),
		(Some(one), Some(two)) if one != two => one,
		_ => return None,
	};
	Some(match first_axis {
		Axis::Latitude => (first.value, second.value),
		Axis::Longitude => (second.value, first.value),
	})
}

/// What a compass letter and a word say together, or `None` when they
/// disagree.
fn agreed(compass: Option<Axis>, word: Option<Axis>) -> Option<Option<Axis>> {
	match (compass, word) {
		(Some(one), Some(two)) if one != two => None,
		(one, two) => Some(one.or(two)),
	}
}

fn words(text: &str) -> impl DoubleEndedIterator<Item = &str> {
	text.split(|c: char| !c.is_alphanumeric())
		.filter(|word| !word.is_empty())
}

/// The axis a word names. `Some(None)` is a word that only joins, and `None`
/// is any other word.
fn label(word: &str) -> Option<Option<Axis>> {
	match word.to_lowercase().as_str() {
		"and" => Some(None),
		"lat" | "latitude" => Some(Some(Axis::Latitude)),
		"lng" | "lon" | "long" | "longitude" => Some(Some(Axis::Longitude)),
		_ => None,
	}
}

/// A number with a decimal point, and where it stands in the idea. `end` is
/// after its compass letter.
struct Decimal {
	value: f64,
	axis: Option<Axis>,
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
			axis: compass.map(|letter| match letter {
				'n' | 's' => Axis::Latitude,
				_ => Axis::Longitude,
			}),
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
			"Wave at longitude -0.1278 and latitude 51.5074",
			"Wave at 0.1278° W, 51.5074° N",
			"Wave at lat/lng 51.5074, -0.1278",
			"Wave at 51.5074, -0.1278 (lat, long)",
			"Wave at 51.5074 latitude, -0.1278 longitude",
			"Latitude and longitude: 51.5074, -0.1278",
			"Start at 48.8584, 2.2945 and wave at 51.5074, -0.1278",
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
			// The words say the other way round.
			"Wave at longitude 51.5074 and latitude -0.1278",
			"Wave at lng, lat 51.5074, -0.1278",
			"Wave at 51.5074° E, 0.1278° W",
			"Wave at latitude 51.5074° E, -0.1278",
			"Wave at latitude 51.5074, latitude -0.1278",
			// Nobody can tell which number the word is about.
			"Wave at 51.5074 longitude -0.1278",
			// The end of one place and the start of the next.
			"Go from 40.4168, 51.5074 to -0.1278, 3.7038",
			"Go to 40.4168, 51.5074, -0.1278, 3.7038",
		] {
			assert!(!wrote(idea, LONDON), "{idea}");
		}
		// Counts are not coordinates.
		assert!(!wrote("Do 5, 10 or 15 squats", (5.0, 10.0)));
		assert!(!wrote("Run 2.5 km in 10.5 minutes", (2.5, 10.5)));
	}
}
