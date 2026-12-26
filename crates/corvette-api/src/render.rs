//! In-memory JPEG rendering. Annotations are drawn after scaling, so lines and
//! digits stay legible at any requested height.
use corvette_domain::BoundingBox;
use corvette_storage::snapshot::{FrameInfo, Picture};
use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops};

pub(crate) const MAX_HEIGHT: u32 = 1080;
const MAX_WIDTH: u32 = 1920;
pub(crate) const MAX_QUALITY: u8 = 95;

const BOX: Rgb<u8> = Rgb([0, 255, 0]);
const INK: Rgb<u8> = Rgb([255, 255, 255]);
const PAPER: Rgb<u8> = Rgb([0, 0, 0]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub bounding_box: bool,
    pub timestamp: bool,
    pub crop: bool,
    pub height: Option<u32>,
    pub quality: u8,
}

/// Half-open pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: (u32, u32),
    y: (u32, u32),
}

/// None only for a picture or encoder that breaks its own contract.
pub(crate) fn jpeg(picture: Picture, info: &FrameInfo, options: &Options) -> Option<Vec<u8>> {
    let image = draw(picture, info, options)?;
    let mut body = Vec::new();
    JpegEncoder::new_with_quality(&mut body, options.quality)
        .encode_image(&image)
        .ok()?;
    Some(body)
}

fn draw(picture: Picture, info: &FrameInfo, options: &Options) -> Option<RgbImage> {
    let (width, height) = picture.size;
    let mut image = RgbImage::from_raw(width, height, picture.rgb)?;
    let mut area = Area {
        x: (0, width),
        y: (0, height),
    };
    if options.crop {
        area = surroundings(info.bbox, (width, height));
        let size = (area.x.1 - area.x.0, area.y.1 - area.y.0);
        image = imageops::crop_imm(&image, area.x.0, area.y.0, size.0, size.1).to_image();
    }
    if let Some(height) = options.height {
        let (width, height) = fit(image.dimensions(), height);
        image = imageops::thumbnail(&image, width, height);
    }
    let unit = (image.height() / 240).max(1);
    if options.bounding_box {
        let target = project(info.bbox, (width, height), area, image.dimensions());
        outline(&mut image, target, unit);
    }
    if options.timestamp {
        stamp(&mut image, &label(info.time_us)?, unit);
    }
    Some(image)
}

/// The object plus a tenth of its size on every side, inside the picture.
fn surroundings(bbox: BoundingBox, (width, height): (u32, u32)) -> Area {
    let axis = |low: f32, high: f32, size: u32| {
        let (low, high, scale) = (f64::from(low), f64::from(high), f64::from(size));
        let pad = (high - low) / 10.;
        // Float casts saturate, so a negative start becomes zero.
        // A valid box has 0 <= low < high <= 1, hence start < end <= size.
        let start = ((low - pad) * scale).floor() as u32;
        let end = ((high + pad) * scale).ceil() as u32;
        (start, end.min(size))
    };
    let [left, top, right, bottom] = bbox.edges();
    Area {
        x: axis(left, right, width),
        y: axis(top, bottom, height),
    }
}

/// Keep the aspect ratio. A wide picture meets the width limit first.
fn fit((width, height): (u32, u32), wanted: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width), f64::from(height));
    let scale = (f64::from(wanted) / h).min(f64::from(MAX_WIDTH) / w);
    let size = |length: f64| ((length * scale).round() as u32).max(1);
    (size(w), size(h))
}

/// Object bounds in the pixels of the cropped and scaled image.
fn project(bbox: BoundingBox, frame: (u32, u32), area: Area, size: (u32, u32)) -> Area {
    let axis = |edge: f32, frame: u32, (start, end): (u32, u32), size: u32| {
        let offset = f64::from(edge) * f64::from(frame) - f64::from(start);
        let scaled = offset * f64::from(size) / f64::from(end - start);
        (scaled.round() as u32).min(size)
    };
    let [left, top, right, bottom] = bbox.edges();
    Area {
        x: (
            axis(left, frame.0, area.x, size.0),
            axis(right, frame.0, area.x, size.0),
        ),
        y: (
            axis(top, frame.1, area.y, size.1),
            axis(bottom, frame.1, area.y, size.1),
        ),
    }
}

/// Clipped to the image.
fn fill(image: &mut RgbImage, area: Area, color: Rgb<u8>) {
    for y in area.y.0..area.y.1.min(image.height()) {
        for x in area.x.0..area.x.1.min(image.width()) {
            image.put_pixel(x, y, color);
        }
    }
}

/// Lines lie inside the bounds and may meet in a very small box.
fn outline(image: &mut RgbImage, Area { x, y }: Area, line: u32) {
    let left = (x.0, (x.0 + line).min(x.1));
    let right = (x.1.saturating_sub(line).max(x.0), x.1);
    let top = (y.0, (y.0 + line).min(y.1));
    let bottom = (y.1.saturating_sub(line).max(y.0), y.1);
    for area in [
        Area { x: left, y },
        Area { x: right, y },
        Area { x, y: top },
        Area { x, y: bottom },
    ] {
        fill(image, area, BOX);
    }
}

/// UTC, because the server's zone is not part of the recorded evidence.
fn label(time_us: i64) -> Option<String> {
    let time = time::OffsetDateTime::from_unix_timestamp(time_us.div_euclid(1_000_000)).ok()?;
    let (hour, minute, second) = time.to_hms();
    Some(format!(
        "{:04}-{:02}-{:02} {hour:02}:{minute:02}:{second:02}Z",
        time.year(),
        u8::from(time.month()),
        time.day()
    ))
}

/// 5x7 glyphs, one byte per row, leftmost pixel in bit 4.
fn glyph(symbol: u8) -> [u8; 7] {
    match symbol {
        b'0' => [14, 17, 19, 21, 25, 17, 14],
        b'1' => [4, 12, 4, 4, 4, 4, 14],
        b'2' => [14, 17, 1, 2, 4, 8, 31],
        b'3' => [31, 2, 4, 2, 1, 17, 14],
        b'4' => [2, 6, 10, 18, 31, 2, 2],
        b'5' => [31, 16, 30, 1, 1, 17, 14],
        b'6' => [6, 8, 16, 30, 17, 17, 14],
        b'7' => [31, 1, 2, 4, 8, 8, 8],
        b'8' => [14, 17, 17, 14, 17, 17, 14],
        b'9' => [14, 17, 17, 15, 1, 2, 12],
        b'-' => [0, 0, 0, 31, 0, 0, 0],
        b':' => [0, 4, 0, 0, 0, 4, 0],
        b'Z' => [31, 1, 2, 4, 8, 16, 31],
        _ => [0; 7],
    }
}

/// Bottom-left label on an opaque strip, clipped on a narrow image.
fn stamp(image: &mut RgbImage, text: &str, unit: u32) {
    let top = image.height().saturating_sub(9 * unit);
    let width = (text.len() as u32 * 6 + 1) * unit;
    let strip = Area {
        x: (0, width),
        y: (top, image.height()),
    };
    fill(image, strip, PAPER);
    for (column, symbol) in (0u32..).zip(text.bytes()) {
        for (row, bits) in (0u32..).zip(glyph(symbol)) {
            for bit in (0..5).filter(|bit| bits >> (4 - bit) & 1 == 1) {
                let x = (column * 6 + bit + 1) * unit;
                let y = top + (row + 1) * unit;
                let dot = Area {
                    x: (x, x + unit),
                    y: (y, y + unit),
                };
                fill(image, dot, INK);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    const PLAIN: Options = Options {
        bounding_box: false,
        timestamp: false,
        crop: false,
        height: None,
        quality: 95,
    };

    fn bbox(edges: [f32; 4]) -> BoundingBox {
        BoundingBox::checked(edges).expect("box")
    }

    fn info(edges: [f32; 4]) -> FrameInfo {
        FrameInfo {
            time_us: 0,
            score: 1.,
            bbox: bbox(edges),
        }
    }

    fn picture(width: u32, height: u32) -> Picture {
        let rgb = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 90]))
            .collect();
        Picture {
            size: (width, height),
            rgb,
        }
    }

    fn art(image: &RgbImage) -> Vec<String> {
        image
            .rows()
            .map(|row| {
                row.map(|pixel| match *pixel {
                    BOX => '#',
                    INK => 'o',
                    PAPER => ' ',
                    _ => '.',
                })
                .collect()
            })
            .collect()
    }

    fn area(x: (u32, u32), y: (u32, u32)) -> Area {
        Area { x, y }
    }

    // @REQ-REC-004
    #[test]
    fn crop_pads_the_object_and_stays_inside_the_picture() {
        let around = |edges, size| surroundings(bbox(edges), size);
        assert_eq!(
            around([0.25, 0.5, 0.75, 0.625], (100, 80)),
            area((20, 80), (39, 51))
        );
        assert_eq!(around([0., 0., 1., 1.], (100, 80)), area((0, 100), (0, 80)));
        assert_eq!(
            around([0.5, 0.75, 0.75, 0.875], (1000, 800)),
            area((475, 775), (590, 710))
        );
        assert_eq!(
            around([0.99999994, 0., 1., 0.0001], (4096, 1)),
            area((4095, 4096), (0, 1))
        );
        let options = Options {
            crop: true,
            ..PLAIN
        };
        let out = draw(picture(100, 80), &info([0.25, 0.5, 0.75, 0.625]), &options).expect("image");
        assert_eq!(out.dimensions(), (60, 12));
        assert_eq!(out.get_pixel(0, 0), &Rgb([20, 39, 90]));
        assert_eq!(out.get_pixel(59, 11), &Rgb([79, 50, 90]));
    }

    // @REQ-REC-004
    #[test]
    fn scaling_keeps_the_aspect_ratio_within_both_limits() {
        for (from, wanted, to) in [
            ((1920, 1080), 480, (853, 480)),
            ((60, 12), 24, (120, 24)),
            ((1920, 1080), 1080, (1920, 1080)),
            ((4096, 506), 1080, (1920, 237)),
            ((1, 4096), 1, (1, 1)),
        ] {
            assert_eq!(fit(from, wanted), to, "{from:?}");
        }
        let options = Options {
            height: Some(4),
            ..PLAIN
        };
        let out = draw(picture(16, 8), &info([0., 0., 1., 1.]), &options).expect("image");
        assert_eq!(out.dimensions(), (8, 4));
        assert_eq!(
            draw(picture(16, 8), &info([0., 0., 1., 1.]), &PLAIN)
                .expect("image")
                .into_raw(),
            picture(16, 8).rgb,
            "an unmodified request keeps every pixel"
        );
    }

    // @REQ-REC-004
    #[test]
    fn the_box_follows_cropping_and_scaling() {
        let edges = [0.25, 0.25, 0.75, 0.75];
        let options = Options {
            bounding_box: true,
            ..PLAIN
        };
        let out = draw(picture(12, 8), &info(edges), &options).expect("image");
        assert_eq!(
            art(&out),
            [
                "............",
                "............",
                "...######...",
                "...#....#...",
                "...#....#...",
                "...######...",
                "............",
                "............",
            ]
        );
        // Crop (20..80, 16..64) of 100x80, doubled: (25-20)*2, (75-20)*2.
        let target = project(bbox(edges), (100, 80), area((20, 80), (16, 64)), (120, 96));
        assert_eq!(target, area((10, 110), (8, 88)));
        let whole = project(bbox([0., 0., 1., 1.]), (9, 9), area((0, 9), (0, 9)), (9, 9));
        assert_eq!(whole, area((0, 9), (0, 9)));
        // Bounds beyond the crop are clipped on both sides.
        let clipped = project(
            bbox([0., 0., 1., 1.]),
            (100, 80),
            area((20, 80), (16, 64)),
            (60, 48),
        );
        assert_eq!(clipped, area((0, 60), (0, 48)));
    }

    // @REQ-REC-004
    #[test]
    fn thick_lines_stay_inside_small_boxes() {
        let mut image = RgbImage::from_pixel(8, 7, Rgb([9; 3]));
        outline(&mut image, area((1, 7), (1, 6)), 2);
        assert_eq!(
            art(&image),
            [
                "........", ".######.", ".######.", ".##..##.", ".######.", ".######.", "........",
            ]
        );
        let mut image = RgbImage::from_pixel(4, 3, Rgb([9; 3]));
        outline(&mut image, area((1, 2), (1, 2)), 3);
        assert_eq!(art(&image), ["....", ".#..", "...."]);
    }

    // @REQ-REC-004
    #[test]
    fn the_label_is_utc_and_drawn_at_the_bottom_left() {
        assert_eq!(label(0).as_deref(), Some("1970-01-01 00:00:00Z"));
        assert_eq!(
            label(1_798_263_483_999_999).as_deref(),
            Some("2026-12-26 05:38:03Z")
        );
        let mut image = RgbImage::from_pixel(21, 10, Rgb([9; 3]));
        stamp(&mut image, "1:Z", 1);
        assert_eq!(
            art(&image),
            [
                ".....................",
                "                   ..",
                "   o         ooooo ..",
                "  oo     o       o ..",
                "   o            o  ..",
                "   o           o   ..",
                "   o          o    ..",
                "   o     o   o     ..",
                "  ooo        ooooo ..",
                "                   ..",
            ]
        );
    }

    // @REQ-REC-004
    #[test]
    fn every_label_symbol_has_its_own_shape() {
        let mut image = RgbImage::from_pixel(79, 9, Rgb([9; 3]));
        stamp(&mut image, "0123456789-:Z", 1);
        assert_eq!(
            art(&image)[1..8],
            [
                "  ooo    o    ooo  ooooo    o  ooooo   oo  ooooo  ooo   ooo              ooooo ",
                " o   o  oo   o   o    o    oo  o      o        o o   o o   o         o       o ",
                " o  oo   o       o   o    o o  oooo  o        o  o   o o   o                o  ",
                " o o o   o      o     o  o  o      o oooo    o    ooo   oooo ooooo         o   ",
                " oo  o   o     o       o ooooo     o o   o  o    o   o     o              o    ",
                " o   o   o    o    o   o    o  o   o o   o  o    o   o    o          o   o     ",
                "  ooo   ooo  ooooo  ooo     o   ooo   ooo   o     ooo   oo               ooooo ",
            ]
        );
    }

    // @REQ-REC-004
    #[test]
    fn annotations_scale_with_the_output_and_clip_when_narrow() {
        let options = Options {
            bounding_box: true,
            timestamp: true,
            ..PLAIN
        };
        let out = draw(picture(300, 480), &info([0.1, 0.1, 0.9, 0.5]), &options).expect("image");
        let rows = art(&out);
        assert!(rows[49].starts_with(&format!("{}#", ".".repeat(30))));
        assert!(rows[50].starts_with(&format!("{}##.", ".".repeat(30))));
        // Two-pixel dots: an 18-row strip, 20 symbols of 12 pixels plus one unit.
        assert_eq!(rows[461], ".".repeat(300));
        assert_eq!(rows[462], format!("{}{}", " ".repeat(242), ".".repeat(58)));
        assert_eq!(&rows[464][..14], "      oo      ");
        let small = draw(picture(10, 4), &info([0., 0., 1., 1.]), &options).expect("image");
        assert_eq!(small.dimensions(), (10, 4));
    }

    // @REQ-REC-004
    #[test]
    fn output_is_a_jpeg_of_the_requested_quality() {
        let encode = |quality| {
            let options = Options { quality, ..PLAIN };
            jpeg(picture(64, 48), &info([0., 0., 1., 1.]), &options).expect("jpeg")
        };
        let (small, large) = (encode(5), encode(95));
        assert!(small.len() < large.len());
        let decoded = image::load_from_memory_with_format(&large, image::ImageFormat::Jpeg)
            .expect("decode")
            .into_rgb8();
        assert_eq!(decoded.dimensions(), (64, 48));
        assert!(decoded.get_pixel(60, 40)[0].abs_diff(60) < 12);
        let broken = Picture {
            size: (4, 4),
            rgb: vec![0; 3],
        };
        assert!(jpeg(broken, &info([0., 0., 1., 1.]), &PLAIN).is_none());
    }
}
