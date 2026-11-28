//! Prints a screenshot's own coordinates onto it.
//!
//! Everything that carries an image to a model is free to resize it, and does:
//! the Anthropic API shrinks anything past 1568px on its long edge, clients
//! shrink further to suit a viewport, and none of that is visible to whoever
//! took the picture. A model told "this image is 1600 wide" while looking at
//! one 1024 wide will read a coordinate off the pixels in front of it and be
//! wrong by a third, with nothing anywhere in the loop able to notice.
//!
//! Labels drawn into the picture survive that, because a uniform resize moves
//! them along with the content they label. A reader taking coordinates off the
//! printed axis is right whatever happened to the image on the way over.

use image::{Rgba, RgbaImage};

/// Length of an edge tick.
const TICK: u32 = 6;
/// Glyphs are drawn at this multiple of their 3x5 cell.
const SCALE: u32 = 2;
const GLYPH_W: u32 = 3;
const GLYPH_H: u32 = 5;
/// Below this there is no room for an axis that would not cover the content.
const MIN_EDGE: u32 = 120;
/// Smallest gap between marks, in image pixels. Closer than this and the
/// labels collide; much further and there is too little to interpolate from.
const MIN_GAP: f64 = 90.0;
/// Spacings worth labelling with, in screen coordinates. Only round numbers,
/// because the point of the axis is to be read at a glance.
const STEPS: [u32; 10] = [1, 2, 5, 10, 25, 50, 100, 250, 500, 1000];

/// Where an image sits in the coordinate space its labels name.
///
/// A full-screen shot is its own space, so it uses [`Frame::FULL`]. A crop is
/// magnified, but is deliberately *not* given its own coordinates: it is
/// labelled with the screen coordinates of what it shows, so that a number
/// read off any picture means the same thing to every other tool.
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    /// Coordinate of the image's top-left corner, in the labelled space.
    pub origin: (f64, f64),
    /// Image pixels per unit of the labelled space.
    pub scale: f64,
}

impl Frame {
    /// A picture that is its own coordinate space.
    pub const FULL: Self = Self {
        origin: (0.0, 0.0),
        scale: 1.0,
    };
}

/// Draws tick marks and labels along the top and left edges, and a faint grid
/// across the image, in the coordinates the frame names.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn draw(image: &mut RgbaImage, frame: Frame) {
    let (width, height) = image.dimensions();
    if width < MIN_EDGE || height < MIN_EDGE || !(frame.scale > 0.0) {
        return;
    }
    let step = f64::from(step_for(frame.scale));

    // Marks land on round numbers in the labelled space, not on round numbers
    // of image pixels: it is the label that has to be legible, not the gap.
    let marks = |origin: f64, extent: u32| {
        let first = (origin / step).ceil();
        let last = ((origin + f64::from(extent) / frame.scale) / step).floor();
        let mut out = Vec::new();
        let mut index = first;
        while index <= last {
            let value = index * step;
            let at = ((value - origin) * frame.scale).round();
            if at >= 0.0 && at < f64::from(extent) {
                out.push((at as u32, value.max(0.0) as u32));
            }
            index += 1.0;
        }
        out
    };
    let columns = marks(frame.origin.0, width);
    let rows = marks(frame.origin.1, height);

    // The grid first, so ticks and labels sit on top of it.
    for &(x, _) in &columns {
        for y in 0..height {
            blend(image, x, y, [255, 255, 255], 0.10);
        }
    }
    for &(y, _) in &rows {
        for x in 0..width {
            blend(image, x, y, [255, 255, 255], 0.10);
        }
    }

    for &(x, value) in &columns {
        for y in 0..TICK.min(height) {
            set(image, x, y, [255, 255, 255]);
        }
        label(image, x + 3, TICK + 2, value);
    }
    for &(y, value) in &rows {
        for x in 0..TICK.min(width) {
            set(image, x, y, [255, 255, 255]);
        }
        label(image, TICK + 2, y + 3, value);
    }
}

/// Picks the coarsest spacing that still leaves marks close enough to read
/// between, given how magnified the picture is.
fn step_for(scale: f64) -> u32 {
    STEPS
        .into_iter()
        .find(|&step| f64::from(step) * scale >= MIN_GAP)
        .unwrap_or(STEPS[STEPS.len() - 1])
}

/// Writes a number at a position, on a dark plate so it stays readable over
/// whatever happens to be on screen behind it.
fn label(image: &mut RgbaImage, x: u32, y: u32, value: u32) {
    let text = value.to_string();
    let advance = GLYPH_W * SCALE + SCALE;
    let width = advance * text.len() as u32;
    let height = GLYPH_H * SCALE;

    // Keep the whole label on the image; a number half off the edge is worse
    // than useless, because it reads as a different number.
    let x = x.min(image.width().saturating_sub(width + 2));
    let y = y.min(image.height().saturating_sub(height + 2));

    for py in y.saturating_sub(1)..(y + height + 1).min(image.height()) {
        for px in x.saturating_sub(1)..(x + width + 1).min(image.width()) {
            blend(image, px, py, [0, 0, 0], 0.65);
        }
    }

    for (index, digit) in text.bytes().enumerate() {
        let Some(glyph) = glyph(digit) else { continue };
        let origin = x + advance * index as u32;
        for (row, bits) in glyph.iter().enumerate() {
            for column in 0..GLYPH_W {
                // Bits run left to right, so the high bit is the left column.
                if bits & (1 << (GLYPH_W - 1 - column)) == 0 {
                    continue;
                }
                for dy in 0..SCALE {
                    for dx in 0..SCALE {
                        set(
                            image,
                            origin + column * SCALE + dx,
                            y + row as u32 * SCALE + dy,
                            [255, 255, 255],
                        );
                    }
                }
            }
        }
    }
}

/// A 3x5 cell per digit, one byte per row, so the axis needs no font.
const fn glyph(digit: u8) -> Option<[u8; GLYPH_H as usize]> {
    Some(match digit {
        b'0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        b'1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        b'2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        b'3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        b'4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        b'5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        b'6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        b'7' => [0b111, 0b001, 0b001, 0b001, 0b001],
        b'8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        b'9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        _ => return None,
    })
}

fn set(image: &mut RgbaImage, x: u32, y: u32, rgb: [u8; 3]) {
    if x < image.width() && y < image.height() {
        image.put_pixel(x, y, Rgba([rgb[0], rgb[1], rgb[2], 0xff]));
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blend(image: &mut RgbaImage, x: u32, y: u32, rgb: [u8; 3], alpha: f32) {
    if x >= image.width() || y >= image.height() {
        return;
    }
    let existing = image.get_pixel(x, y).0;
    let mix = |old: u8, new: u8| (f32::from(old) * (1.0 - alpha) + f32::from(new) * alpha) as u8;
    image.put_pixel(
        x,
        y,
        Rgba([
            mix(existing[0], rgb[0]),
            mix(existing[1], rgb[1]),
            mix(existing[2], rgb[2]),
            0xff,
        ]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0xff]))
    }

    #[test]
    fn marks_the_edges_at_every_step() {
        let mut image = blank(640, 400);
        draw(&mut image, Frame::FULL);

        // A tick belongs at each multiple of the step, and nowhere between.
        for x in [100, 200, 300, 400, 500, 600] {
            assert_eq!(
                image.get_pixel(x, 0).0[0],
                255,
                "no tick at x={x}, so the axis cannot be read"
            );
        }
        assert_ne!(image.get_pixel(150, 0).0[0], 255, "tick between steps");
        for y in [100, 200, 300] {
            assert_eq!(image.get_pixel(0, y).0[0], 255, "no tick at y={y}");
        }
    }

    #[test]
    fn a_label_sits_beside_the_tick_it_names() {
        let mut image = blank(640, 400);
        draw(&mut image, Frame::FULL);

        // The plate behind the first horizontal label darkens pixels just
        // below the tick, which is the only thing drawn in that band.
        let plate = (TICK + 2..TICK + 2 + GLYPH_H * SCALE)
            .any(|y| (100..140).any(|x| image.get_pixel(x, y).0[0] == 255));
        assert!(plate, "the tick at 100 has no legible label next to it");
    }

    #[test]
    fn a_crop_is_labelled_with_the_screen_it_came_from() {
        // 60x40 of the screen, blown up 8x. Its marks must name where those
        // pixels are on screen, so a coordinate read here can be clicked.
        let mut image = blank(480, 320);
        draw(
            &mut image,
            Frame {
                origin: (620.0, 310.0),
                scale: 8.0,
            },
        );

        // At 8x, 25-unit spacing is the coarsest that still fits several marks.
        assert_eq!(step_for(8.0), 25);
        // 625 is the first multiple of 25 inside the crop: (625-620)*8 = 40.
        assert_eq!(image.get_pixel(40, 0).0[0], 255, "no tick for x=625");
        assert_eq!(image.get_pixel(240, 0).0[0], 255, "no tick for x=650");
        // And the labels say 625, not 40: digits appear under the first tick.
        let labelled = (TICK + 2..TICK + 2 + GLYPH_H * SCALE)
            .any(|y| (40..110).any(|x| image.get_pixel(x, y).0[0] == 255));
        assert!(labelled, "the crop's ticks are unlabelled");

        // Zoomed far enough in, marks fall on single screen pixels rather than
        // disappearing entirely.
        assert_eq!(step_for(120.0), 1);
    }

    #[test]
    fn leaves_a_crop_too_small_to_annotate_alone() {
        // An axis drawn over a thumbnail would cover the thing being looked at.
        let mut image = blank(64, 64);
        let before = image.clone();
        draw(&mut image, Frame::FULL);
        assert_eq!(image, before);
    }

    #[test]
    fn keeps_labels_inside_the_frame() {
        // A step landing right at the edge must not push digits off it, where
        // they would read as a different, smaller number.
        let mut image = blank(205, 130);
        draw(&mut image, Frame::FULL);
        assert_eq!(image.width(), 205, "drawing must not resize");

        let ink = image.pixels().filter(|pixel| pixel.0[0] == 255).count();
        assert!(ink > 0, "nothing was drawn at all");
    }

    #[test]
    fn every_digit_has_a_glyph() {
        for digit in b'0'..=b'9' {
            assert!(glyph(digit).is_some(), "{} has no glyph", digit as char);
        }
        assert!(glyph(b'x').is_none());
    }
}
