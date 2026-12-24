//! The QR code an agent shows, so a person can open a request on their phone.
//!
//! It holds a link and nothing secret. Whoever scans it still has to be
//! signed in as the person the request was prepared for.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use leptoskit_mcp::Content;
use leptoskit_mcp::McpError;
use leptoskit_mcp::Result;
use qrcode::Color;
use qrcode::EcLevel;
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;

/// Pixels per module, and the clear border scanners need, in modules.
const SCALE: usize = 8;
const QUIET: usize = 4;

fn code(link: &str) -> Result<QrCode> {
	QrCode::with_error_correction_level(link, EcLevel::M)
		.map_err(|_| McpError::internal("The QR code could not be drawn"))
}

/// The code as an image, for clients that show one.
pub(super) fn image(link: &str) -> Result<Content> {
	let failed = |_| McpError::internal("The QR code could not be drawn");
	let code = code(link)?;
	let modules = code.width();
	let colors = code.to_colors();
	let side = (modules + 2 * QUIET) * SCALE;
	let mut pixels = vec![u8::MAX; side * side];
	for (index, _) in colors
		.iter()
		.enumerate()
		.filter(|(_, color)| **color == Color::Dark)
	{
		let left = (index % modules + QUIET) * SCALE;
		let top = (index / modules + QUIET) * SCALE;
		for row in top..top + SCALE {
			pixels[row * side + left..row * side + left + SCALE].fill(0);
		}
	}
	let edge =
		u32::try_from(side).map_err(|_| McpError::internal("The QR code could not be drawn"))?;
	let mut bytes = Vec::new();
	let mut encoder = png::Encoder::new(&mut bytes, edge, edge);
	encoder.set_color(png::ColorType::Grayscale);
	encoder.set_depth(png::BitDepth::Eight);
	let mut writer = encoder.write_header().map_err(failed)?;
	writer.write_image_data(&pixels).map_err(failed)?;
	writer.finish().map_err(failed)?;
	Ok(Content::Image {
		data: STANDARD.encode(bytes),
		mime_type: "image/png".to_owned(),
	})
}

/// The code as text, for agents that run in a terminal. Light modules are
/// drawn, because most terminals are dark.
pub(super) fn text(link: &str) -> Result<String> {
	Ok(code(link)?
		.render::<Dense1x2>()
		.dark_color(Dense1x2::Light)
		.light_color(Dense1x2::Dark)
		.build())
}

#[cfg(test)]
mod tests {
	use super::*;

	const LINK: &str = "https://verily.example/approve/6f9619ff-8b86-4d01-b42d-00cf4fc964ff";

	#[test]
	fn the_image_holds_every_module_inside_a_clear_border() {
		let Content::Image { data, mime_type } = image(LINK).unwrap() else {
			panic!("not an image");
		};
		assert_eq!(mime_type, "image/png");
		let bytes = STANDARD.decode(data).unwrap();
		let mut reader = png::Decoder::new(bytes.as_slice()).read_info().unwrap();
		let mut pixels = vec![0; reader.output_buffer_size()];
		let info = reader.next_frame(&mut pixels).unwrap();
		let side = info.width as usize;
		let expected = code(LINK).unwrap();
		assert_eq!(side, (expected.width() + 2 * QUIET) * SCALE);
		let read = (0..expected.width() * expected.width())
			.map(|index| {
				let x = (index % expected.width() + QUIET) * SCALE + SCALE / 2;
				let y = (index / expected.width() + QUIET) * SCALE + SCALE / 2;
				if pixels[y * side + x] == 0 {
					Color::Dark
				} else {
					Color::Light
				}
			})
			.collect::<Vec<_>>();
		assert_eq!(read, expected.to_colors());
		assert!(
			pixels[..side * QUIET * SCALE]
				.iter()
				.all(|pixel| *pixel == u8::MAX)
		);
	}

	#[test]
	fn the_text_fits_a_terminal() {
		let text = text(LINK).unwrap();
		assert!(text.lines().all(|line| line.chars().count() < 80));
		assert!(text.lines().count() < 30);
	}
}
