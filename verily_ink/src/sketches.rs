//! The hand-drawn pictures: maps, jars, viewfinders, stamps, and arrows.
//!
//! Each is a leptoskit element drawn with Skribble's seeded pen, so the same
//! seed always wobbles the same way. They are decorative unless they carry a
//! label, and they recolour themselves on night paper.

use leptoskit::prelude::*;
use leptoskit_skribble::FillStyle;
use leptoskit_skribble::RoughPen;
use leptoskit_skribble::Shape;
use leptoskit_skribble::Sketch;
use leptoskit_skribble::Tone;

use crate::brand;

fn sketch(width: f32, height: f32, seed: i64, shapes: Vec<Shape>) -> Element {
	Sketch::builder()
		.width(width)
		.height(height)
		.shapes(shapes)
		.seed(seed)
		.theme(brand::INK)
		.build()
}

fn tinted(width: f32, height: f32, seed: i64, stroke: Tone, shapes: Vec<Shape>) -> Element {
	Sketch::builder()
		.width(width)
		.height(height)
		.shapes(shapes)
		.seed(seed)
		.theme(brand::INK)
		.stroke(stroke)
		.build()
}

fn filled(
	width: f32,
	height: f32,
	seed: i64,
	stroke: Tone,
	fill: Tone,
	fill_style: FillStyle,
	shapes: Vec<Shape>,
) -> Element {
	Sketch::builder()
		.width(width)
		.height(height)
		.shapes(shapes)
		.seed(seed)
		.theme(brand::INK)
		.stroke(stroke)
		.fill(fill)
		.fill_style(fill_style)
		.build()
}

/// Pins a sketch at its own size inside a positioned parent.
fn layer(at: &str, element: Element) -> Element {
	View()
		.class(format!("absolute {at}"))
		.children(Fragment::new().with(element))
}

/// A sketched street map with the place's hatched radius and a pin in the
/// middle: where the action happens.
pub fn place_map(seed: i64) -> Element {
	draw_place_map(seed, 240.0)
}

/// A 96 × 72 map for use beside the place name on a phone.
pub fn compact_place_map(seed: i64) -> Element {
	draw_place_map(seed, 96.0)
}

fn draw_place_map(seed: i64, width: f32) -> Element {
	// Draw each layer at its layout size, using the 240 × 180 street plan.
	let height = width * 0.75;
	let unit = f64::from(width) / 240.0;
	let point = |(x, y): (f64, f64)| (x * unit, y * unit);
	let street = |points: [(f64, f64); 4]| Shape::curve(points.map(point));
	let streets = vec![
		street([(5.0, 38.0), (74.0, 50.0), (146.0, 36.0), (235.0, 55.0)]),
		street([(5.0, 134.0), (88.0, 120.0), (160.0, 142.0), (235.0, 128.0)]),
		street([(46.0, 5.0), (55.0, 72.0), (42.0, 120.0), (52.0, 175.0)]),
		street([(192.0, 5.0), (184.0, 64.0), (198.0, 120.0), (187.0, 175.0)]),
		Shape::line(point((6.0, 170.0)), point((96.0, 98.0))),
	];
	let radius = vec![Shape::Circle {
		x: 120.0 * unit,
		y: 90.0 * unit,
		diameter: 124.0 * unit,
	}];
	let mut hatch = brand::PLACE;
	// The radius hatching uses 35% place ink in both appearances.
	hatch.light.alpha = 89;
	hatch.dark.alpha = 89;
	// Anchor the brand pin's tip at the centre of the radius.
	let (left, top) = point((90.0, 29.25));
	let size = width * 64.0 / 240.0;
	let pin = crate::mark::silhouette(brand::PLACE);
	let eye = vec![Shape::Circle {
		x: 30.0 * unit,
		y: 27.25 * unit,
		diameter: 12.0 * unit,
	}];
	View()
		.class(format!("relative w-[{width}px] h-[{height}px]"))
		.aria_hidden(true)
		.child(layer(
			"left-0 top-0",
			tinted(width, height, seed, brand::MUTED, streets),
		))
		.child(layer(
			"left-0 top-0",
			filled(
				width,
				height,
				seed + 1,
				brand::PLACE,
				hatch,
				FillStyle::Hachure,
				radius,
			),
		))
		.child(
			View()
				.class(format!(
					"absolute left-[{left}px] top-[{top}px] w-[{size}px] h-[{size}px]"
				))
				.children(Fragment::new().with(pin))
				.child(filled(
					size,
					size,
					seed + 2,
					brand::PAPER,
					brand::PAPER,
					FillStyle::Solid,
					eye,
				)),
		)
}

/// A jar with coins in it and a padlock on the lid: the reward, already in
/// escrow.
pub fn escrow_jar(seed: i64) -> Element {
	let honey = brand::REWARD_WASH;
	let wash = vec![
		Shape::Ellipse {
			x: 100.0,
			y: 130.0,
			width: 104.0,
			height: 65.0,
		},
		Shape::Ellipse {
			x: 87.0,
			y: 109.0,
			width: 69.0,
			height: 50.0,
		},
	];
	let twinkle = |x: f64, y: f64, r: f64| {
		[
			Shape::line((x - r, y + 1.0), (x + r, y - 1.0)),
			Shape::line((x - 1.0, y - r * 1.4), (x + 1.0, y + r * 1.4)),
		]
	};
	let sparks = [
		twinkle(24.0, 61.0, 6.0),
		twinkle(171.0, 34.0, 7.0),
		twinkle(125.0, 81.0, 4.0),
	]
	.into_iter()
	.flatten()
	.collect();
	let mint = vec![
		Shape::curve([(12.0, 111.0), (16.0, 115.0), (22.0, 118.0), (29.0, 119.0)]),
		Shape::line((20.0, 131.0), (29.0, 128.0)),
	];
	let lilac = vec![
		Shape::curve([(171.0, 91.0), (178.0, 87.0), (183.0, 82.0), (185.0, 77.0)]),
		Shape::line((174.0, 100.0), (188.0, 98.0)),
	];
	let jar = vec![
		Shape::RoundedRectangle {
			x: 40.0,
			y: 46.0,
			width: 120.0,
			height: 124.0,
			radii: [22.0, 22.0, 30.0, 30.0],
		},
		Shape::RoundedRectangle {
			x: 50.0,
			y: 34.0,
			width: 100.0,
			height: 16.0,
			radii: [6.0; 4],
		},
	];
	let coins = vec![
		Shape::Ellipse {
			x: 80.0,
			y: 146.0,
			width: 46.0,
			height: 22.0,
		},
		Shape::Ellipse {
			x: 120.0,
			y: 140.0,
			width: 46.0,
			height: 22.0,
		},
		Shape::Ellipse {
			x: 100.0,
			y: 122.0,
			width: 46.0,
			height: 22.0,
		},
		Shape::Ellipse {
			x: 86.0,
			y: 102.0,
			width: 46.0,
			height: 22.0,
		},
	];
	let lock = vec![
		Shape::RoundedRectangle {
			x: 84.0,
			y: 30.0,
			width: 32.0,
			height: 26.0,
			radii: [5.0; 4],
		},
		Shape::curve([(90.0, 30.0), (89.0, 12.0), (111.0, 12.0), (110.0, 30.0)]),
		Shape::Circle {
			x: 100.0,
			y: 42.0,
			diameter: 6.0,
		},
	];
	View()
		.class("relative w-[200px] h-[180px]")
		.aria_hidden(true)
		.child(layer(
			"left-0 top-0",
			filled(200.0, 180.0, seed + 3, honey, honey, FillStyle::Solid, wash),
		))
		.child(layer(
			"left-0 top-0",
			tinted(200.0, 180.0, seed + 4, brand::REWARD, sparks),
		))
		.child(layer(
			"left-0 top-0",
			tinted(200.0, 180.0, seed + 5, Tone::fixed(brand::PLACE.dark), mint),
		))
		.child(layer(
			"left-0 top-0",
			tinted(
				200.0,
				180.0,
				seed + 6,
				Tone::fixed(brand::REVIEW.dark),
				lilac,
			),
		))
		.child(layer(
			"left-0 top-0",
			filled(
				200.0,
				180.0,
				seed,
				brand::REWARD,
				brand::REWARD,
				FillStyle::Hachure,
				coins,
			),
		))
		.child(layer("left-0 top-0", sketch(200.0, 180.0, seed + 1, jar)))
		.child(layer("left-0 top-0", sketch(200.0, 180.0, seed + 2, lock)))
}

/// The camera's corner brackets on night paper, with nothing in the middle:
/// no face boxes, no grids.
pub fn viewfinder(width: f32, height: f32, seed: i64) -> Element {
	let arm = 34.0_f64;
	let (w, h) = (f64::from(width), f64::from(height));
	let inset = 14.0;
	let corners = vec![
		Shape::linear_path([(inset, inset + arm), (inset, inset), (inset + arm, inset)]),
		Shape::linear_path([
			(w - inset - arm, inset),
			(w - inset, inset),
			(w - inset, inset + arm),
		]),
		Shape::linear_path([
			(inset, h - inset - arm),
			(inset, h - inset),
			(inset + arm, h - inset),
		]),
		Shape::linear_path([
			(w - inset - arm, h - inset),
			(w - inset, h - inset),
			(w - inset, h - inset - arm),
		]),
	];
	let paper = Tone::fixed(brand::INK.light.paper);
	View()
		.class("absolute left-0 top-0")
		.aria_hidden(true)
		.child(
			Sketch::builder()
				.width(width)
				.height(height)
				.shapes(corners)
				.seed(seed)
				.theme(brand::INK)
				.stroke(paper)
				.pen(RoughPen::FINELINER)
				.build(),
		)
}

/// The verified stamp: a double ring and the brand check, pressed at an
/// angle. Only ever pressed onto proof that passed.
pub fn stamp(size: f32, seed: i64) -> Element {
	let s = f64::from(size);
	let c = s / 2.0;
	let rings = vec![
		Shape::Circle {
			x: c,
			y: c,
			diameter: s * 0.94,
		},
		Shape::Circle {
			x: c,
			y: c,
			diameter: s * 0.78,
		},
	];
	let check = vec![Shape::curve([
		(s * 0.3, s * 0.5),
		(s * 0.38, s * 0.58),
		(s * 0.45, s * 0.66),
		(s * 0.56, s * 0.52),
		(s * 0.72, s * 0.3),
	])];
	View()
		.class(format!("relative w-[{size}px] h-[{size}px]"))
		.child(layer(
			"left-0 top-0",
			tinted(size, size, seed, brand::STAMP, rings),
		))
		.child(
			View().class("absolute left-0 top-0").child(
				Sketch::builder()
					.width(size)
					.height(size)
					.shapes(check)
					.seed(seed + 1)
					.theme(brand::INK)
					.stroke(brand::STAMP)
					.pen(RoughPen::BRUSH)
					.build(),
			),
		)
}

/// A doodled arrow that rises from the bottom left and points up and to the
/// right, curling as it goes.
pub fn arrow_up(width: f32, height: f32, seed: i64) -> Element {
	let (w, h) = (f64::from(width), f64::from(height));
	let shapes = vec![
		Shape::curve([
			(6.0, h - 6.0),
			(w * 0.15, h * 0.35),
			(w * 0.55, h * 0.2),
			(w - 6.0, 8.0),
		])
		.with_arrowhead(),
	];
	View().aria_hidden(true).child(
		Sketch::builder()
			.width(width)
			.height(height)
			.shapes(shapes)
			.seed(seed)
			.theme(brand::INK)
			.build(),
	)
}

/// A doodled arrow pointing back, to the left.
pub fn arrow_back(size: f32, seed: i64) -> Element {
	let s = f64::from(size);
	let tip = (s * 0.16, s * 0.5);
	let shapes = vec![
		Shape::line(tip, (s * 0.86, s * 0.5)),
		Shape::linear_path([(s * 0.45, s * 0.21), tip, (s * 0.45, s * 0.79)]),
	];
	View().aria_hidden(true).child(
		Sketch::builder()
			.width(size)
			.height(size)
			.shapes(shapes)
			.seed(seed)
			.theme(brand::APP)
			.build(),
	)
}

/// A small doodled arrow that starts beside the words on its right and hooks
/// up to what's above them. It's drawn at one size, about a line of a label:
/// [`arrow_up`] fills in when it's this small.
pub fn arrow_hook(seed: i64) -> Element {
	let shapes = vec![
		Shape::curve([(16.0, 14.5), (10.0, 14.0), (7.0, 10.0), (7.0, 3.0)]),
		Shape::linear_path([(2.5, 7.5), (7.0, 2.5), (11.5, 7.5)]),
	];
	View().aria_hidden(true).child(
		Sketch::builder()
			.width(18.0)
			.height(18.0)
			.shapes(shapes)
			.seed(seed)
			.theme(brand::APP)
			.build(),
	)
}

/// A hand-drawn underline, as wide as the words it sits under.
pub fn underline(width: f32, seed: i64, tone: Tone) -> Element {
	let w = f64::from(width);
	let shapes = vec![Shape::curve([
		(2.0, 10.0),
		(w * 0.3, 4.0),
		(w * 0.7, 12.0),
		(w - 2.0, 5.0),
	])];
	View().aria_hidden(true).child(
		Sketch::builder()
			.width(width)
			.height(16.0)
			.shapes(shapes)
			.seed(seed)
			.theme(brand::INK)
			.stroke(tone)
			.pen(RoughPen::BRUSH)
			.build(),
	)
}

/// A ticked checkbox in ink with the check in vermilion, as the proof
/// checklist draws it.
pub fn tick(seed: i64) -> Element {
	let boxed = vec![Shape::RoundedRectangle {
		x: 3.0,
		y: 5.0,
		width: 24.0,
		height: 24.0,
		radii: [5.0; 4],
	}];
	let check = vec![Shape::curve([
		(8.0, 17.0),
		(12.0, 22.0),
		(15.0, 25.0),
		(22.0, 12.0),
		(32.0, 2.0),
	])];
	View()
		.class("relative w-[34px] h-[32px]")
		.aria_hidden(true)
		.child(layer("left-0 top-0", sketch(34.0, 32.0, seed, boxed)))
		.child(
			View().class("absolute left-0 top-0").child(
				Sketch::builder()
					.width(34.0)
					.height(32.0)
					.shapes(check)
					.seed(seed + 1)
					.theme(brand::INK)
					.stroke(brand::STAMP)
					.pen(RoughPen::BRUSH)
					.build(),
			),
		)
}

/// The proof checklist's empty box: an outcome still to come.
pub fn open_box(seed: i64) -> Element {
	let boxed = vec![Shape::RoundedRectangle {
		x: 3.0,
		y: 5.0,
		width: 24.0,
		height: 24.0,
		radii: [5.0; 4],
	}];
	View()
		.class("relative w-[34px] h-[32px]")
		.aria_hidden(true)
		.child(layer("left-0 top-0", sketch(34.0, 32.0, seed, boxed)))
}

/// How far down its square the tip of [`pin`] is, as a share of its size.
pub const PIN_TIP: f32 = 0.96;

/// A small place pin in place green, for cards and chips.
pub fn pin(size: f32, seed: i64) -> Element {
	let s = f64::from(size);
	let tip = (s * 0.5, s * f64::from(PIN_TIP));
	let outline = vec![
		Shape::curve([
			tip,
			(s * 0.24, s * 0.62),
			(s * 0.14, s * 0.46),
			(s * 0.18, s * 0.3),
		]),
		Shape::curve([
			(s * 0.18, s * 0.3),
			(s * 0.3, s * 0.02),
			(s * 0.7, s * 0.02),
			(s * 0.82, s * 0.3),
		]),
		Shape::curve([
			(s * 0.82, s * 0.3),
			(s * 0.86, s * 0.46),
			(s * 0.76, s * 0.62),
			tip,
		]),
	];
	let dot = vec![Shape::Circle {
		x: s * 0.5,
		y: s * 0.34,
		diameter: s * 0.22,
	}];
	View()
		.class(format!("relative w-[{size}px] h-[{size}px]"))
		.aria_hidden(true)
		.child(layer(
			"left-0 top-0",
			tinted(size, size, seed, brand::PLACE, outline),
		))
		.child(layer(
			"left-0 top-0",
			filled(
				size,
				size,
				seed + 1,
				brand::PLACE,
				brand::PLACE,
				FillStyle::Solid,
				dot,
			),
		))
}

/// A coin in reward gold, for amounts.
pub fn coin(size: f32, seed: i64) -> Element {
	let s = f64::from(size);
	let rim = vec![Shape::Circle {
		x: s / 2.0,
		y: s / 2.0,
		diameter: s * 0.86,
	}];
	let face = vec![Shape::Circle {
		x: s / 2.0,
		y: s / 2.0,
		diameter: s * 0.5,
	}];
	View()
		.class(format!("relative w-[{size}px] h-[{size}px]"))
		.aria_hidden(true)
		.child(layer(
			"left-0 top-0",
			filled(
				size,
				size,
				seed,
				brand::REWARD,
				brand::REWARD,
				FillStyle::Hachure,
				rim,
			),
		))
		.child(layer(
			"left-0 top-0",
			tinted(size, size, seed + 1, brand::REWARD, face),
		))
}

/// A speech bubble's outline, for the live challenge.
pub fn bubble(width: f32, height: f32, seed: i64) -> Element {
	let (w, h) = (f64::from(width), f64::from(height));
	let shapes = vec![Shape::polygon([
		(10.0, 6.0),
		(w - 8.0, 4.0),
		(w - 4.0, h - 18.0),
		(42.0, h - 16.0),
		(22.0, h - 2.0),
		(26.0, h - 17.0),
		(6.0, h - 18.0),
	])];
	let paper = Tone::fixed(brand::INK.light.paper);
	View()
		.class("absolute left-0 top-0")
		.aria_hidden(true)
		.child(
			Sketch::builder()
				.width(width)
				.height(height)
				.shapes(shapes)
				.seed(seed)
				.theme(brand::INK)
				.stroke(paper)
				.fill(paper)
				.fill_style(FillStyle::Solid)
				.build(),
		)
}

/// "Prove it." circled by hand in vermilion.
pub fn prove_it() -> Element {
	leptoskit_skribble::WiredHighlight::builder()
		.kind(leptoskit_skribble::HighlightKind::Circle)
		.seed(7)
		.color(brand::STAMP)
		.theme(brand::INK)
		.children(Fragment::new().with(Text("Prove it.").class("px-2")))
		.build()
}

/// The stamp, slammed down once with a bounce, `delay` after it's seen.
pub fn slammed_stamp(size: f32, seed: i64, delay_ms: u64, when_seen: bool) -> Element {
	let motion = Motion::enter(Pose::new().scale(2.2).rotate(-24.0).opacity(0.0))
		.spring(Spring::BOUNCY)
		.delay(std::time::Duration::from_millis(delay_ms));
	let motion = if when_seen {
		motion.in_view(ViewRange::entry())
	} else {
		motion
	};
	View().motion(motion).child(stamp(size, seed))
}

/// A picture that rises into place, tilting the way `seed` says, as it
/// scrolls into view.
pub fn rising(element: Element, seed: i64) -> Element {
	let tilt = if seed % 2 == 0 { 2.0 } else { -2.0 };
	let motion = Motion::enter(Pose::new().y(28.0).rotate(tilt).opacity(0.0))
		.spring(Spring::GENTLE)
		.in_view(ViewRange::entry());
	View()
		.motion(motion)
		.children(Fragment::new().with(element))
}

/// A step's number, circled by hand.
pub fn step_number(number: usize, seed: i64) -> Element {
	let wash = match number % 3 {
		1 => brand::PLACE_WASH,
		2 => brand::REVIEW_WASH,
		_ => brand::REWARD_WASH,
	};
	let circle = vec![Shape::Circle {
		x: 28.0,
		y: 28.0,
		diameter: 49.0,
	}];
	let label = format!(
		"text-xl font-bold {}",
		brand::tone_class("text", brand::INK_TONE)
	);
	View()
		.class("relative size-14 items-center justify-center")
		.child(layer(
			"left-0 top-0",
			filled(56.0, 56.0, seed, wash, wash, FillStyle::Solid, circle),
		))
		.child(Text(number.to_string()).class(label))
}
