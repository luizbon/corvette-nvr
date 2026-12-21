//! Coral SSD MobileNet v1 COCO. Each predictor uses a different affine
//! quantization. Combine them only after dequantizing, never as raw bytes.
use super::{CpuGraph, CpuPlan, Model, ModelError, Phase, RgbTable, float_slice, operators};
use crate::{Decoder, Detection, DetectorBackend, I420, Output};
use corvette_tracking::{Masks, Rect};
use std::{path::Path, sync::Arc};
use tract_tflite::prelude::*;

const LEVELS: [usize; 6] = [1083, 600, 150, 54, 24, 6];
const ROWS: usize = 1917;
const STRIDE: usize = 91; // background followed by the sparse COCO table
const SIDE: usize = 300;

pub struct MobileNet<'a> {
    cpu: CpuPlan,
    input: Vec<u8>,
    table: RgbTable<u8>,
    decoder: Decoder<'a>,
    anchors: Vec<[f32; 4]>,
    offsets: Vec<f32>,
    scores: Vec<f32>,
}

impl<'a> MobileNet<'a> {
    /// Only the reviewed predictor export, never the original custom-op graph.
    pub fn load(root: &Path, overrides: &[(usize, &'a str)]) -> Result<Self, ModelError> {
        let labels: Vec<_> = include_str!("../../fixtures/coral/coco_labels.txt")
            .lines()
            .collect();
        let model = Model {
            file: "mobilenet.tflite",
            sha256: "138a58d0bf37fa48f86669c0978f8b60fdd465942bbd17faf9ff750f75a1c432",
            labels: &labels,
        };
        let decoder = Decoder::new((SIDE, SIDE), &labels, overrides, 0.5, 0.5)
            .map_err(|_| ModelError::Output)?;
        let graph = CpuGraph::load(root, &model)?;
        if graph.shape != [1, SIDE, SIDE, 3] {
            return Err(ModelError::Shape);
        }
        let anchors = anchors(graph.proto.root()).ok_or(ModelError::Output)?;
        Ok(Self {
            cpu: graph.compile()?,
            input: Vec::new(),
            table: RgbTable::bytes(),
            decoder,
            anchors,
            offsets: Vec::with_capacity(ROWS * 4),
            scores: Vec::with_capacity(ROWS * STRIDE),
        })
    }

    /// Sample an inclusive camera region as unsigned RGB and return only
    /// unmasked detections in normalized full-frame coordinates.
    pub fn detect(
        &mut self,
        frame: &I420<'_>,
        region: Rect,
        masks: &Masks,
    ) -> Result<impl Iterator<Item = Detection<'a>>, ModelError> {
        self.detect_observed(frame, region, masks, |_| {})
    }

    /// Same detector as `detect`, with phase boundaries for offline profiling.
    pub fn detect_observed(
        &mut self,
        frame: &I420<'_>,
        region: Rect,
        masks: &Masks,
        finished: impl FnMut(Phase),
    ) -> Result<impl Iterator<Item = Detection<'a>>, ModelError> {
        self.detect_with(frame, region, masks, finished, TypedRunnableModel::run)
    }

    /// Like `detect_observed`, additionally accumulate executed operator totals.
    pub fn detect_profiled(
        &mut self,
        frame: &I420<'_>,
        region: Rect,
        masks: &Masks,
        finished: impl FnMut(Phase),
        profile: &mut operators::OperatorProfile,
    ) -> Result<impl Iterator<Item = Detection<'a>>, ModelError> {
        self.detect_with(frame, region, masks, finished, |plan, inputs| {
            operators::execute(plan, inputs, profile)
        })
    }

    fn detect_with(
        &mut self,
        frame: &I420<'_>,
        region: Rect,
        masks: &Masks,
        finished: impl FnMut(Phase),
        execute: impl FnOnce(&Arc<TypedRunnableModel>, TVec<TValue>) -> TractResult<TVec<TValue>>,
    ) -> Result<impl Iterator<Item = Detection<'a>>, ModelError> {
        let (crop, outputs) = self.cpu.run_crop(
            frame,
            region,
            &self.table,
            &mut self.input,
            finished,
            execute,
        )?;
        Ok(crop.filtered(self.decode(&outputs)?, masks))
    }

    fn decode(&mut self, outputs: &[TValue]) -> Result<&[Detection<'a>], ModelError> {
        if outputs.len() != LEVELS.len() * 2 {
            return Err(ModelError::Output);
        }
        self.offsets.clear();
        self.scores.clear();
        for ([boxes, classes], rows) in outputs.as_chunks::<2>().0.iter().zip(LEVELS) {
            append(boxes, rows * 4, &mut self.offsets)?;
            append(classes, rows * STRIDE, &mut self.scores)?;
        }
        for logit in &mut self.scores {
            *logit = 1. / (1. + (-*logit).exp());
        }
        self.decoder
            .decode(Output::SsdAnchors {
                offsets: self.offsets.as_chunks::<4>().0,
                anchors: &self.anchors,
                scores: &self.scores,
            })
            .map_err(|_| ModelError::Output)
    }
}

impl<'a> DetectorBackend<'a> for MobileNet<'a> {
    type Sample = u8;
    /// One 300×300 interleaved RGB image. The model already expects bytes.
    fn infer(&mut self, rgb: &[u8]) -> Result<&[Detection<'a>], ModelError> {
        let outputs = self.cpu.run(rgb, |_| {}, TypedRunnableModel::run)?;
        self.decode(&outputs)
    }
}

fn append(tensor: &Tensor, expected: usize, dest: &mut Vec<f32>) -> Result<(), ModelError> {
    if tensor.len() != expected {
        return Err(ModelError::Output);
    }
    let floats = tensor.cast_to::<f32>().map_err(|_| ModelError::Run)?;
    dest.extend_from_slice(float_slice(&floats)?);
    Ok(())
}

// Tensor 171 is constant, not an output of the convolution graph. These
// buffer and quantization parameters belong exclusively to the pinned digest.
fn anchors(root: tract_tflite::tflite::Model<'_>) -> Option<Vec<[f32; 4]>> {
    let data = root.buffers()?.iter().nth(90)?.data()?.bytes();
    if data.len() != ROWS * 4 {
        return None;
    }
    Some(
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|row| row.map(|v| f32::from(v) * 0.0064530605))
            .collect(),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-DET-003 @REQ-DET-004
    #[test]
    fn missing_and_misaligned_levels_fail_without_leaking_previous_rows() {
        let mut detector = MobileNet::load(Path::new("fixtures/coral"), &[]).expect("model");
        let mut heads = Vec::new();
        for n in LEVELS {
            heads.push(tensor1(&vec![0.0f32; 4 * n]).into_tvalue());
            heads.push(tensor1(&vec![-10.0f32; 91 * n]).into_tvalue());
        }
        assert_eq!(detector.decode(&heads[..11]), Err(ModelError::Output));
        let last = std::mem::replace(&mut heads[11], tensor1(&[0.0f32]).into_tvalue());
        assert_eq!(detector.decode(&heads), Err(ModelError::Output));
        heads[11] = last;
        assert!(detector.decode(&heads).expect("reset").is_empty());
        assert_eq!(detector.offsets.len(), 7668);
        assert_eq!(detector.scores.len(), 174447);
    }
}
