//! The pin-check and wordmark as native vectors.

use leptoskit::native::Element;
use leptoskit::native::Paint;
use leptoskit::native::PathData;
use leptoskit::native::Role;
use leptoskit::native::Stroke;
use leptoskit::native::StrokeScaling;
use leptoskit::native::VectorPath;
use leptoskit::native::VectorScaling;
use leptoskit::native::ViewBox;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Vector;
use leptoskit::prelude::View;
use leptoskit_skribble::Tone;

use crate::brand::INK_TONE;
use crate::brand::MARK_CHECK;
use crate::brand::MARK_FLICK;
use crate::brand::MARK_PEN;
use crate::brand::MARK_PIN;
use crate::brand::PAPER;
use crate::brand::STAMP;
use crate::brand::tone_class;

/// The pin-check, `size` pixels square, in vermilion on the page.
///
/// Native vectors have no masks, so the check is drawn in the page's own
/// colour over the pin: on paper or night paper it reads as the knockout.
/// Pass a `label` when the mark stands for Verily; without one it is
/// decorative and hidden from assistive technology.
#[must_use]
pub fn mark(size: f32, label: Option<&str>) -> Element {
	// The small mark has a wider cut and flick. Blend back to the regular
	// artboard weight between 32 and 64 pixels, keeping the pin unchanged.
	let small = ((64.0 - size) / 32.0).clamp(0.0, 1.0);
	let regular = MARK_PEN as f32;
	pin_check(size, regular + (54.0 - regular) * small, label)
}

fn pin_check(size: f32, width: f32, label: Option<&str>) -> Element {
	let pin = silhouette(STAMP);
	let knockout = layer(PAPER, pen(MARK_CHECK, width));
	// The cut extends beyond the rim along the flick's centreline.
	let flick = layer(STAMP, pen(MARK_FLICK, width));
	let class = format!("relative w-[{size}px] h-[{size}px]");
	let frame = View()
		.class(class)
		.children(Fragment::new().with(pin).with(knockout).with(flick));
	match label {
		Some(label) => frame.aria_label(label.to_owned()),
		None => frame.aria_hidden(true),
	}
}

/// The hand-lettered wordmark at `size` pixels tall, including its clear space.
#[must_use]
pub fn wordmark(size: f32) -> Element {
	lettering(size).role(Role::Img).aria_label("Verily")
}

fn lettering(size: f32) -> Element {
	// From brand/verily-wordmark.svg. The seven ink strokes share one pen.
	const CHECK_V: &str = "M 8 138 C 20 157 32 178 44 200 C 62 158 80 120 100 84";
	const ERILY: &str = "M 122 160 C 145 160 168 158 190 154 C 192 122 172 102 150 103 \
		C 124 105 114 134 116 160 C 118 190 140 203 162 201 C 177 199 187 193 194 183 \
		M 216 106 C 216 140 215 172 216 200 \
		M 216 148 C 221 122 238 106 259 110 \
		M 282 110 C 282 142 281 172 283 200 \
		M 312 26 C 307 86 305 146 309 186 C 311 201 322 205 334 197 \
		M 352 108 C 353 152 362 192 385 193 C 406 194 416 156 418 108 \
		M 418 108 C 418 160 418 196 415 232 C 412 262 386 272 360 254";
	let art = ViewBox::new(-9.0, 10.0, 443.0, 268.96).expect("valid wordmark artboard");
	let width = size * art.width() / art.height();
	let class = format!("relative w-[{width}px] h-[{size}px]");
	let ink = vector_layer(art, INK_TONE).path(pen(ERILY, 16.0));
	let dot = PathData::circle(283.0, 72.0, 11.0).expect("valid i-dot");
	let stamp = vector_layer(art, STAMP)
		.path(pen(CHECK_V, 18.0))
		.path(VectorPath::new(dot).fill(Paint::CurrentColor));
	View()
		.class(class)
		.children(Fragment::new().with(ink).with(stamp))
}

/// The pin-check beside the wordmark, announced once as `label` or "Verily".
#[must_use]
pub fn lockup(mark_size: f32, label: Option<&str>) -> Element {
	let word_size = (mark_size * 0.75).max(16.0);
	// The pin's right margin already leaves the gap before the check-v.
	let row = View()
		.class("flex-row items-center")
		.child(pin_check(mark_size, MARK_PEN as f32, None))
		.child(lettering(word_size));
	row.role(Role::Img).aria_label(label.unwrap_or("Verily"))
}

pub(super) fn silhouette(tone: Tone) -> Element {
	layer(
		tone,
		VectorPath::new(path(MARK_PIN)).fill(Paint::CurrentColor),
	)
}

fn layer(tone: Tone, path: VectorPath) -> Element {
	let view_box = ViewBox::new(0.0, 0.0, 512.0, 512.0).expect("the mark's artboard is 512 square");
	vector_layer(view_box, tone).path(path)
}

fn vector_layer(view_box: ViewBox, tone: Tone) -> Element {
	let class = format!(
		"absolute top-0 left-0 w-full h-full {}",
		tone_class("text", tone)
	);
	Vector(view_box)
		.scaling(VectorScaling::Fit)
		.class(class)
		.aria_hidden(true)
}

fn pen(data: &str, width: f32) -> VectorPath {
	VectorPath::new(path(data)).stroke(
		Stroke::new(Paint::CurrentColor, width)
			.expect("the mark's pen is positive")
			.scaling(StrokeScaling::Drawing)
			.round(),
	)
}

fn path(data: &str) -> PathData {
	PathData::parse(data).expect("the mark's paths are valid path data")
}
