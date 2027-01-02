//! What text from outside may hold before Verily shows it.

/// Whether `c` breaks a line or changes how the text around it is read.
#[must_use]
pub fn unsafe_display_char(c: char) -> bool {
	c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
}
