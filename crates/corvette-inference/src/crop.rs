//! Zero-copy source planes. Nearest-centre sampling converts only model pixels.
use super::{BoundingBox, Detection, ModelError, Rect, Size, valid_size};

/// One lookup table per loaded model; no floating-point division per pixel.
pub(super) struct RgbTable<T>([T; 256]);
impl RgbTable<u8> {
    pub fn bytes() -> Self {
        Self(std::array::from_fn(|value| value as u8))
    }
}
impl RgbTable<i8> {
    pub fn quantized((zero, scale): (i32, f32)) -> Self {
        Self(std::array::from_fn(|value| {
            ((value as f32 / 255. / scale).round() + zero as f32) as i8
        }))
    }
}

pub struct I420<'a> {
    size: Size,
    planes: [&'a [u8]; 3],
}
impl<'a> I420<'a> {
    /// Tightly packed visible Y, U and V in that order (not NV12).
    pub fn from_planes(size: Size, planes: [&'a [u8]; 3]) -> Result<Self, ModelError> {
        if !valid_size(size) {
            return Err(ModelError::Shape);
        }
        let (w, h) = size;
        let uv = w.div_ceil(2) * h.div_ceil(2);
        if planes.map(<[u8]>::len) != [w * h, uv, uv] {
            return Err(ModelError::Length);
        }
        Ok(Self { size, planes })
    }

    /// The full picture as tightly packed RGB8, with the detector's conversion.
    /// One allocation; the caller must reserve memory first.
    pub fn rgb8(&self) -> std::sync::Arc<[u8]> {
        let [y, u, v] = self.planes;
        let width = self.size.0;
        let mut out: std::sync::Arc<[u8]> = std::iter::repeat_n(0, y.len() * 3).collect();
        if let Some(pixels) = std::sync::Arc::get_mut(&mut out) {
            for (index, pixel) in pixels.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let chroma = (index / width / 2) * width.div_ceil(2) + index % width / 2;
                *pixel = rgb(y[index], u[chroma], v[chroma]);
            }
        }
        out
    }

    // Size and sample encoding come only from a validated model header.
    pub(super) fn prepare<T: Copy>(
        &self,
        area: Rect,
        model: Size,
        table: &RgbTable<T>,
        out: &mut Vec<T>,
    ) -> Result<Crop, ModelError> {
        let crop = Crop::fit(self.size, area, model)?;
        let [y, u, v] = self.planes;
        let width = self.size.0;
        out.clear();
        out.resize(model.0 * model.1 * 3, table.0[0]);
        for (dy, sy) in crop.y.samples() {
            for (dx, sx) in crop.x.samples() {
                let index = sy * width + sx;
                let chroma = (sy / 2) * width.div_ceil(2) + sx / 2;
                let rgb = rgb(y[index], u[chroma], v[chroma]);
                let at = (dy * model.0 + dx) * 3;
                out[at..at + 3].copy_from_slice(&rgb.map(|value| table.0[usize::from(value)]));
            }
        }
        Ok(crop)
    }
}

// Limited-range BT.601 fixed point, including round-to-nearest before clipping.
fn rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let l = 298 * (i32::from(y) - 16);
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    [l + 409 * v, l - 100 * u - 208 * v, l + 516 * u].map(|n| ((n + 128) >> 8).clamp(0, 255) as u8)
}

struct Axis {
    frame: usize,
    start: usize,
    len: usize,
    model: usize,
    offset: usize,
    used: usize,
}
impl Axis {
    fn fit(frame: usize, start: usize, len: usize, model: usize, scale: f64) -> Self {
        let used = ((len as f64 * scale).round() as usize).max(1);
        Self {
            frame,
            start,
            len,
            model,
            offset: (model - used) / 2,
            used,
        }
    }
    fn samples(&self) -> impl Iterator<Item = (usize, usize)> {
        (0..self.used).map(|i| {
            let source = (2 * i + 1) * self.len / (2 * self.used);
            (self.offset + i, self.start + source)
        })
    }
    fn edge(&self, x: f32) -> f32 {
        let fraction =
            ((x * self.model as f32 - self.offset as f32) / self.used as f32).clamp(0., 1.);
        (self.start as f32 + fraction * self.len as f32) / self.frame as f32
    }
}

pub(super) struct Crop {
    x: Axis,
    y: Axis,
}
impl Crop {
    fn fit((w, h): Size, area: Rect, (mw, mh): Size) -> Result<Self, ModelError> {
        let extent = |lo, hi, bound| {
            if (lo..bound).contains(&hi) {
                Ok(hi - lo + 1)
            } else {
                Err(ModelError::Shape)
            }
        };
        let width = extent(area.left, area.right, w)?;
        let height = extent(area.top, area.bottom, h)?;
        let scale = (mw as f64 / width as f64).min(mh as f64 / height as f64);
        Ok(Self {
            x: Axis::fit(w, area.left, width, mw, scale),
            y: Axis::fit(h, area.top, height, mh, scale),
        })
    }
    pub fn filtered<'a>(
        self,
        rows: &[Detection<'a>],
        masks: &corvette_tracking::Masks,
    ) -> impl Iterator<Item = Detection<'a>> {
        rows.iter().copied().filter_map(move |mut row| {
            row.bbox = self.project(row.bbox)?;
            (!masks.rejects(row.label, row.bbox)).then_some(row)
        })
    }

    // A detection wholly in the black bars collapses to zero area and is rejected.
    fn project(&self, bbox: BoundingBox) -> Option<BoundingBox> {
        let [l, t, r, b] = bbox.edges();
        BoundingBox::checked([
            self.x.edge(l),
            self.y.edge(t),
            self.x.edge(r),
            self.y.edge(b),
        ])
        .ok()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    fn area(left: usize, top: usize, right: usize, bottom: usize) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    // @REQ-REC-004
    #[test]
    fn full_picture_uses_each_pixels_own_chroma_on_odd_sizes() {
        let y: Vec<u8> = (0..15).map(|i| 40 + i * 10).collect();
        let u = [90, 100, 110, 120, 130, 140];
        let v = [140, 130, 120, 110, 100, 90];
        let out = I420::from_planes((5, 3), [&y, &u, &v]).expect("odd").rgb8();
        let chroma = [0, 0, 1, 1, 2, 0, 0, 1, 1, 2, 3, 3, 4, 4, 5];
        let expected: Vec<u8> = (0..15)
            .flat_map(|i| rgb(y[i], u[chroma[i]], v[chroma[i]]))
            .collect();
        assert_eq!(out.as_ref(), expected);
    }

    // @REQ-DET-001 @REQ-SEC-009
    #[test]
    fn plane_lengths_and_inclusive_coordinates_checked_before_resize() {
        let planes: [&[u8]; 3] = [&[16; 15], &[128; 6], &[128; 6]];
        let frame = I420::from_planes((5, 3), planes).expect("odd");
        for size in [(0, 1), (4097, 1), (1, 2305), (usize::MAX, usize::MAX)] {
            assert!(matches!(
                I420::from_planes(size, planes),
                Err(ModelError::Shape)
            ));
        }
        for i in 0..3 {
            let mut wrong = planes;
            wrong[i] = &wrong[i][1..];
            assert!(matches!(
                I420::from_planes((5, 3), wrong),
                Err(ModelError::Length)
            ));
        }
        let mut out = vec![9];
        let table = RgbTable::quantized((0, 1.));
        for a in [
            area(0, 0, 5, 2),
            area(0, 0, 4, 3),
            area(2, 0, 1, 0),
            area(0, 1, 0, 0),
            area(0, 0, usize::MAX, 1),
        ] {
            assert!(matches!(
                frame.prepare(a, (4, 3), &table, &mut out),
                Err(ModelError::Shape)
            ));
            assert_eq!(out, [9]);
        }
    }
    // @REQ-DET-003 @REQ-DET-001
    #[test]
    fn limited_range_rgb_quantizes_chroma_at_source_not_crop_origin() {
        assert_eq!(rgb(16, 128, 128), [0, 0, 0]);
        assert_eq!(rgb(235, 128, 128), [255, 255, 255]);
        assert_eq!(rgb(81, 90, 240), [255, 0, 0]);
        assert_eq!(rgb(145, 54, 34), [0, 255, 1]);
        assert_eq!(rgb(41, 240, 110), [0, 0, 255]);
        let mut y = [16; 15];
        y[11..].copy_from_slice(&[81, 145, 145, 41]);
        let frame = I420::from_planes(
            (5, 3),
            [
                &y,
                &[128, 128, 128, 90, 54, 240],
                &[128, 128, 128, 240, 34, 110],
            ],
        )
        .expect("odd");
        let mut out = Vec::new();
        let table = RgbTable::quantized((-128, 1. / 255.));
        frame
            .prepare(area(1, 2, 4, 2), (4, 1), &table, &mut out)
            .expect("colors");
        assert_eq!(
            out,
            [
                127, -128, -128, -128, 127, -127, -128, 127, -127, -128, -128, 127
            ]
        );
        frame
            .prepare(area(4, 2, 4, 2), (1, 1), &table, &mut out)
            .expect("last pixel");
        assert_eq!(out, [-128, -128, 127]);
        let table = RgbTable::quantized((3, 1. / 64.));
        assert_eq!(
            [0, 1, 127, 128, 254, 255].map(|i| table.0[i]),
            [3, 3, 35, 35, 67, 67]
        );
    }

    // @REQ-DET-001 @REQ-DET-003
    #[test]
    fn unsigned_crop_preserves_rgb_bytes_and_clears_old_padding() {
        let table = RgbTable::bytes();
        let frame = I420::from_planes(
            (4, 2),
            [&[81, 81, 41, 41, 81, 81, 41, 41], &[90, 240], &[240, 110]],
        )
        .expect("color");
        let mut input = vec![255; 12];
        let allocation = input.as_ptr();
        frame
            .prepare(area(0, 0, 3, 1), (2, 2), &table, &mut input)
            .expect("wide");
        assert_eq!(input, [255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0]);
        frame
            .prepare(area(2, 0, 2, 1), (2, 2), &table, &mut input)
            .expect("tall");
        assert_eq!(input, [0, 0, 255, 0, 0, 0, 0, 0, 255, 0, 0, 0]);
        assert_eq!(input.as_ptr(), allocation);
    }

    // @REQ-DET-001
    #[test]
    fn odd_letterbox_padding_reuses_black_and_projects_clipped_boxes() {
        let frame = I420::from_planes((8, 6), [&[235; 48], &[128; 12], &[128; 12]]).expect("frame");
        let mut out = vec![77; 90];
        let crop = frame
            .prepare(
                area(1, 2, 6, 3),
                (6, 5),
                &RgbTable::quantized((-4, 1. / 64.)),
                &mut out,
            )
            .expect("crop");
        assert_eq!(out, [vec![-4; 18], vec![60; 36], vec![-4; 36]].concat());
        let project = |corners| {
            crop.project(BoundingBox::checked(corners).expect("bbox"))
                .map(|b| b.edges())
        };
        assert_eq!(project([0., 0., 1., 0.2]), None);
        assert_eq!(project([0., 0.6, 1., 1.]), None);
        assert_eq!(
            project([0., 0., 1., 1.]),
            Some([0.125, 2. / 6., 0.875, 4. / 6.])
        );
        assert_eq!(
            project([0.25, 0.4, 0.75, 0.9]),
            Some([0.3125, 0.5, 0.6875, 4. / 6.])
        );
        let portrait = Crop::fit((6, 10), area(1, 1, 2, 8), (8, 8)).expect("tall");
        assert_eq!(portrait.x.samples().collect::<Vec<_>>(), [(3, 1), (4, 2)]);
        let thin = Crop::fit((4096, 2304), area(0, 0, 4095, 0), (8, 8)).expect("thin");
        assert_eq!(thin.y.samples().collect::<Vec<_>>(), [(3, 0)]);
        assert_eq!(
            thin.x.samples().map(|(_, x)| x).collect::<Vec<_>>(),
            [256, 768, 1280, 1792, 2304, 2816, 3328, 3840]
        );
    }
}
