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

#[derive(Clone, Copy)]
pub enum SpatialLayout {
    Direct,
    Coalesced,
}

const PINNED: Model<'static> = Model {
    file: "mobilenet.tflite",
    sha256: "138a58d0bf37fa48f86669c0978f8b60fdd465942bbd17faf9ff750f75a1c432",
    labels: &[],
};

pub struct MobileNet<'a> {
    cpu: CpuPlan,
    input: Vec<u8>,
    table: RgbTable<u8>,
    decoder: Decoder<'a>,
    anchors: Arc<[[f32; 4]]>,
    offsets: Vec<f32>,
    scores: Vec<f32>,
}

impl<'a> MobileNet<'a> {
    /// Only the reviewed predictor export, never the original custom-op graph.
    pub fn load(root: &Path, overrides: &[(usize, &'a str)]) -> Result<Self, ModelError> {
        Self::load_for_profile(root, overrides, SpatialLayout::Direct)
    }

    /// Offline comparison only. Live callers always use `load`.
    pub fn load_for_profile(
        root: &Path,
        overrides: &[(usize, &'a str)],
        layout: SpatialLayout,
    ) -> Result<Self, ModelError> {
        let decoder = decoder(overrides)?;
        let mut graph = CpuGraph::load(root, &PINNED)?;
        if graph.shape != [1, SIDE, SIDE, 3] {
            return Err(ModelError::Shape);
        }
        let anchors = anchors(graph.proto.root()).ok_or(ModelError::Output)?;
        if let SpatialLayout::Coalesced = layout {
            coalesce(&mut graph.model).map_err(|_| ModelError::Graph)?;
        }
        Ok(Self::assemble(graph.compile()?, decoder, anchors.into()))
    }

    /// Another detector on the same immutable compiled graph. Inputs, scratch
    /// buffers and execution state are its own, so both can run concurrently.
    pub fn sharing_graph(&self, overrides: &[(usize, &'a str)]) -> Result<Self, ModelError> {
        Ok(Self::assemble(
            self.cpu.clone(),
            decoder(overrides)?,
            self.anchors.clone(),
        ))
    }

    fn assemble(cpu: CpuPlan, decoder: Decoder<'a>, anchors: Arc<[[f32; 4]]>) -> Self {
        Self {
            cpu,
            input: Vec::new(),
            table: RgbTable::bytes(),
            decoder,
            anchors,
            offsets: Vec::with_capacity(ROWS * 4),
            scores: Vec::with_capacity(ROWS * STRIDE),
        }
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

fn decoder<'a>(overrides: &[(usize, &'a str)]) -> Result<Decoder<'a>, ModelError> {
    let labels: Vec<_> = include_str!("../../fixtures/coral/coco_labels.txt")
        .lines()
        .collect();
    Decoder::new((SIDE, SIDE), &labels, overrides, 0.5, 0.5).map_err(|_| ModelError::Output)
}

impl<'a> DetectorBackend<'a> for MobileNet<'a> {
    type Sample = u8;
    /// One 300×300 interleaved RGB image. The model already expects bytes.
    fn infer(&mut self, rgb: &[u8]) -> Result<&[Detection<'a>], ModelError> {
        let outputs = self.cpu.run(rgb, |_| {}, TypedRunnableModel::run)?;
        self.decode(&outputs)
    }
}

// Only the digest-checked NHWC graph above. Each of these 1x1 convolutions
// has stride one, group one and no spatial padding. Reuse all weight, bias
// and quantization inputs; restore H,W before any spatial consumer.
fn coalesce(model: &mut TypedModel) -> TractResult<()> {
    use tract_tflite::internal::tract_core::internal::AxisOp;
    let flatten = AxisOp::Reshape(1, tvec!(19.into(), 19.into()), tvec!(1.into(), 361.into()));
    let mut patch = TypedModelPatch::new("MobileNet spatial rows");
    let mut views = Vec::new();
    for layer in 6..=11 {
        let name = pointwise(layer);
        let before = format!("{name}.flatten");
        let after = format!("{name}.restore");
        let node = model.node_by_name(&name)?;
        let mut inputs = patch.taps(model, &node.inputs)?;
        inputs[0] = patch.wire_node(&before, flatten.clone(), &inputs[..1])?[0];
        let flat = patch.wire_node(format!("{name}.pointwise"), node.op.clone(), &inputs)?;
        let restored = patch.wire_node(&after, flatten.recip(), &flat)?;
        views.extend([before, after]);
        patch.shunt_outside(model, OutletId::new(node.id, 0), restored[0])?;
    }
    patch.apply(model)?;
    // Lower just the new views before decluttering. Otherwise axis propagation
    // cancels the reshape pair across the pointwise convolution.
    for view in views {
        let node = model.node_by_name(view)?;
        let lowering = node.op.codegen(model, node)?.ok_or_else(|| {
            tract_tflite::internal::tract_core::internal::format_err!("unresolved spatial view")
        })?;
        lowering.apply(model)?;
    }
    Ok(())
}

fn pointwise(layer: usize) -> String {
    format!("FeatureExtractor/MobilenetV1/MobilenetV1/Conv2d_{layer}_pointwise/Relu6")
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

    fn predictors_and_spatial_rows(coalesced: bool) -> TVec<TValue> {
        use tract_tflite::internal::tract_core::ops::cnn::{Conv, PaddingSpec};
        let mut graph = CpuGraph::load(Path::new("fixtures/coral"), &PINNED).expect("graph");
        let model = &mut graph.model;
        let mut outputs = model.output_outlets().expect("heads").to_vec();
        for layer in 6..=11 {
            let node = model.node_by_name(pointwise(layer)).expect("target");
            let conv = node.op_as::<Conv>().expect("convolution");
            let spec = &conv.pool_spec;
            assert_eq!(conv.group, 1);
            assert_eq!(spec.kernel_shape.as_slice(), &[1, 1]);
            assert_eq!(&*spec.strides(), &[1, 1]);
            assert_eq!(&*spec.dilations(), &[1, 1]);
            assert_eq!(spec.padding, PaddingSpec::SameUpper);
            let k = if layer == 6 { 256 } else { 512 };
            let input = model.outlet_fact(node.inputs[0]).expect("activation");
            assert_eq!(input.shape.as_concrete().expect("NHWC"), &[1, 19, 19, k]);
            outputs.push(OutletId::new(node.id, 0));
        }
        model.select_output_outlets(&outputs).expect("tap outputs");
        if coalesced {
            coalesce(model).expect("reshape");
        }
        let image = include_bytes!("../../fixtures/coral/hopper.rgb");
        graph
            .compile()
            .expect("compile")
            .run(image, |_| {}, TypedRunnableModel::run)
            .expect("run")
    }

    // @REQ-DET-003
    #[test]
    fn all_six_layers_including_every_row_tail_and_all_predictors_match() {
        let direct = predictors_and_spatial_rows(false);
        let candidate = predictors_and_spatial_rows(true);
        assert_eq!((direct.len(), candidate.len()), (18, 18));
        for (i, (a, b)) in direct.iter().zip(&candidate).enumerate() {
            if i >= 12 {
                assert_eq!(a.shape(), &[1, 19, 19, 512]);
            }
            assert!(**a == **b, "output {i} differs");
        }
    }

    // @REQ-DET-003
    #[test]
    fn no_partial_patch_on_a_non_target_graph() {
        let mut graph =
            CpuGraph::load(Path::new("fixtures"), &super::super::MARKER).expect("signed");
        let size = graph.model.nodes().len();
        assert!(coalesce(&mut graph.model).is_err());
        assert_eq!(graph.model.nodes().len(), size);
    }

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

    // @REQ-DET-003 @REQ-FND-001
    #[test]
    fn workers_share_one_graph_but_not_labels_or_results() {
        let root = Path::new("fixtures/coral");
        let mut first = MobileNet::load(root, &[]).expect("model");
        let mut second = first.sharing_graph(&[(0, "visitor")]).expect("worker");
        assert!(Arc::ptr_eq(&first.cpu.plan, &second.cpu.plan));
        assert!(Arc::ptr_eq(&first.anchors, &second.anchors));
        assert!(first.sharing_graph(&[(0, "a"), (0, "b")]).is_err());
        let portrait = include_bytes!("../../fixtures/coral/hopper.rgb");
        let blank = vec![0; portrait.len()];
        let labels = |rows: &[Detection<'_>]| -> Vec<String> {
            rows.iter().map(|row| row.label.to_owned()).collect()
        };
        let (named, empty) = std::thread::scope(|scope| {
            let named = scope.spawn(|| labels(second.infer(portrait).expect("portrait")));
            let empty = scope.spawn(|| labels(first.infer(&blank).expect("blank")));
            (named.join().expect("worker"), empty.join().expect("worker"))
        });
        assert!(named.contains(&"visitor".to_owned()), "{named:?}");
        assert!(empty.is_empty(), "{empty:?}");
        let original = labels(first.infer(portrait).expect("portrait"));
        assert!(original.contains(&"person".to_owned()), "{original:?}");
    }
}
