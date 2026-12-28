//! CPU-only INT8 TFLite. Only reviewed model digests are trusted; tract is not
//! a sandbox for user-supplied graphs. No network or camera access here.
#![deny(unsafe_code)]
use super::{
    Detection, I420,
    crop::{Crop, RgbTable},
};
use corvette_tracking::{Masks, Rect};
use std::{path::Path, sync::Arc};
use tract_tflite::{internal::tract_core::tract_linalg::knobs::TRACT_CPU_ISA, prelude::*};

use super::model::{Head, check_head, read, validate_rgb};
pub use super::{Model, ModelError};

mod mobilenet;
pub mod operators;
pub use mobilenet::{MobileNet, SpatialLayout};

/// End of each synchronous input/execution phase. Output decoding and filtering
/// finish only when the caller consumes the returned detections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Crop,
    Tensor,
    Graph,
}

pub const MARKER: Model<'static> = Model {
    file: "marker.tflite",
    sha256: "ecd676adfb35109f3f999336b0cbf453ab50ebed8460def0577f6edf804530d7",
    labels: &["marker"],
};

pub struct Legacy<'a> {
    input: Vec<i8>,
    table: RgbTable<i8>,
    cpu: CpuPlan,
    head: Head<'a>,
}

fn input_shape(root: tract_tflite::tflite::Model<'_>) -> Result<[usize; 4], ModelError> {
    let graphs = root.subgraphs().ok_or(ModelError::Graph)?;
    if graphs.len() != 1 {
        return Err(ModelError::Graph);
    }
    let graph = graphs.get(0);
    let inputs = graph.inputs().ok_or(ModelError::Shape)?;
    let tensors = graph.tensors().ok_or(ModelError::Graph)?;
    if inputs.len() != 1 {
        return Err(ModelError::Shape);
    }
    let tensor = tensors
        .iter()
        .nth(inputs.get(0) as usize)
        .ok_or(ModelError::Shape)?;
    let dims = tensor.shape().ok_or(ModelError::Shape)?;
    if dims.len() != 4 {
        return Err(ModelError::Shape);
    }
    let shape = std::array::from_fn(|i| dims.get(i) as usize);
    validate_rgb(shape)
}

fn signed(dt: DatumType) -> Result<DatumType, ModelError> {
    if !matches!(dt, DatumType::QI8(_)) {
        return Err(ModelError::Quantization);
    }
    let (zero, scale) = dt.zp_scale();
    if i8::try_from(zero).is_err() || !scale.is_normal() || scale.is_sign_negative() {
        return Err(ModelError::Quantization);
    }
    Ok(dt)
}

impl<'a> Legacy<'a> {
    /// Load a pinned, single-image model with a channel-first CXCYWH + score head.
    pub fn load(root: &Path, model: Model<'a>) -> Result<Self, ModelError> {
        let graph = CpuGraph::load(root, &model)?;
        let input_type = signed(graph.input_type)?;
        let rows = output_rows(&graph.model, model.labels.len())?;
        let head = Head::new(graph.shape, model.labels, rows)?;
        Ok(Self {
            input: Vec::new(),
            table: RgbTable::quantized(input_type.zp_scale()),
            cpu: graph.compile()?,
            head,
        })
    }

    /// Caller supplies the model's quantized RGB samples, row-major NHWC.
    pub fn infer(&mut self, rgb: &[i8]) -> Result<&[Detection<'a>], ModelError> {
        self.decode_result(self.cpu.run(rgb, |_| {}, TypedRunnableModel::run)?)
    }

    /// Run a limited-range BT.601 crop on a model trained for RGB in [0,1].
    /// Boxes leave this boundary in camera coordinates, never tensor coordinates.
    pub fn detect(
        &mut self,
        frame: &I420<'_>,
        region: Rect,
        masks: &Masks,
    ) -> Result<impl Iterator<Item = Detection<'a>>, ModelError> {
        let (crop, outputs) = self.cpu.run_crop(
            frame,
            region,
            &self.table,
            &mut self.input,
            |_| {},
            TypedRunnableModel::run,
        )?;
        Ok(crop.filtered(self.decode_result(outputs)?, masks))
    }

    fn decode_result(&mut self, outputs: TVec<TValue>) -> Result<&[Detection<'a>], ModelError> {
        let [output] = outputs.as_slice() else {
            return Err(ModelError::Output);
        };
        let result = output.cast_to::<f32>().map_err(|_| ModelError::Run)?;
        self.head.decode(float_slice(&result)?)
    }
}

fn float_slice(tensor: &Tensor) -> Result<&[f32], ModelError> {
    tensor
        .try_as_plain_ram()
        .and_then(|v| v.as_slice::<f32>())
        .map_err(|_| ModelError::Run)
}

/// CPU features tract must not use, in its `TRACT_CPU_ISA` syntax. Its AMX
/// kernels read operand B in blocks of 64 rows, but the packing pads only to 4,
/// so they can read past the buffer and crash the process (#226). Naming a
/// feature of another architecture makes tract panic.
fn isa_edit(arch: &str) -> &'static str {
    match arch {
        "x86_64" => "-amx-int8,-amx-bf16",
        _ => "",
    }
}

/// tract probes the CPU once per process, so call this before it sees a graph.
/// Replaces any `TRACT_CPU_ISA` from the environment.
fn exclude_unsafe_kernels() {
    TRACT_CPU_ISA.set(Some(isa_edit(std::env::consts::ARCH).to_owned()));
}

struct CpuGraph {
    proto: tract_tflite::internal::TfliteProtoModel,
    model: TypedModel,
    shape: [usize; 4],
    input_type: DatumType,
}

impl CpuGraph {
    fn load(root: &Path, spec: &Model<'_>) -> Result<Self, ModelError> {
        let bytes = read(root, spec)?;
        exclude_unsafe_kernels();
        let format = tract_tflite::tflite();
        let proto = format
            .proto_model_for_read(&mut bytes.as_slice())
            .map_err(|_| ModelError::Graph)?;
        let shape = input_shape(proto.root())?;
        let model = format
            .model_for_proto_model(&proto)
            .map_err(|_| ModelError::Graph)?;
        let input_type = model
            .input_fact(0)
            .map_err(|_| ModelError::Shape)?
            .datum_type;
        Ok(Self {
            proto,
            model,
            shape,
            input_type,
        })
    }
    fn compile(self) -> Result<CpuPlan, ModelError> {
        let plan = self
            .model
            .into_optimized()
            .and_then(|g| g.into_runnable())
            .map_err(|_| ModelError::Graph)?;
        Ok(CpuPlan {
            plan,
            shape: self.shape,
            input_type: self.input_type,
        })
    }
}

#[derive(Clone)]
struct CpuPlan {
    plan: Arc<TypedRunnableModel>,
    shape: [usize; 4],
    input_type: DatumType,
}
impl CpuPlan {
    fn run_crop<T: Datum + Copy>(
        &self,
        frame: &I420<'_>,
        region: Rect,
        table: &RgbTable<T>,
        input: &mut Vec<T>,
        mut finished: impl FnMut(Phase),
        execute: impl FnOnce(&Arc<TypedRunnableModel>, TVec<TValue>) -> TractResult<TVec<TValue>>,
    ) -> Result<(Crop, TVec<TValue>), ModelError> {
        let [_, h, w, _] = self.shape;
        let crop = frame.prepare(region, (w, h), table, input)?;
        finished(Phase::Crop);
        Ok((crop, self.run(input, finished, execute)?))
    }

    fn run<T: Datum + Copy>(
        &self,
        rgb: &[T],
        mut finished: impl FnMut(Phase),
        execute: impl FnOnce(&Arc<TypedRunnableModel>, TVec<TValue>) -> TractResult<TVec<TValue>>,
    ) -> Result<TVec<TValue>, ModelError> {
        if rgb.len() != self.shape.iter().product::<usize>() {
            return Err(ModelError::Length);
        }
        let mut input =
            Tensor::zero_dt(self.input_type, &self.shape).map_err(|_| ModelError::Run)?;
        input
            .try_as_plain_ram_mut()
            .and_then(|mut v| {
                v.as_slice_mut::<T>()?.copy_from_slice(rgb);
                Ok(())
            })
            .map_err(|_| ModelError::Run)?;
        finished(Phase::Tensor);
        let outputs = execute(&self.plan, tvec!(input.into())).map_err(|_| ModelError::Run)?;
        finished(Phase::Graph);
        Ok(outputs)
    }
}

fn output_rows(graph: &TypedModel, classes: usize) -> Result<usize, ModelError> {
    if graph
        .output_outlets()
        .map_err(|_| ModelError::Output)?
        .len()
        != 1
    {
        return Err(ModelError::Output);
    }
    let out = graph.output_fact(0).map_err(|_| ModelError::Output)?;
    signed(out.datum_type)?;
    head_rows(out.shape.as_concrete(), classes)
}

fn head_rows(shape: Option<&[usize]>, classes: usize) -> Result<usize, ModelError> {
    let (channels, rows) = match shape {
        Some(&[1, channels, rows]) => (channels, rows),
        Some(&[1, 1, 1, channels]) => (channels, 1),
        _ => return Err(ModelError::Output),
    };
    check_head(channels, rows, classes)
}

impl<'a> super::DetectorBackend<'a> for Legacy<'a> {
    type Sample = i8;
    fn infer(&mut self, rgb: &[i8]) -> Result<&[Detection<'a>], ModelError> {
        self.infer(rgb)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    // @REQ-DET-003
    #[test]
    fn signed_tensor_requires_finite_positive_scale_and_valid_zero() {
        assert_eq!(signed(DatumType::I8), Err(ModelError::Quantization));
        for (zero_point, scale) in [
            (128, 1.),
            (-129, 1.),
            (0, -1.),
            (0, 0.),
            (0, f32::NAN),
            (0, f32::INFINITY),
        ] {
            let dt = DatumType::QI8(QParams::ZpScale { zero_point, scale });
            assert_eq!(signed(dt), Err(ModelError::Quantization));
        }
    }

    // @REQ-DET-003
    #[test]
    fn loading_a_model_excludes_the_amx_kernels() {
        use tract_tflite::internal::tract_core::tract_linalg::isa::{Isa, native};
        assert_eq!(isa_edit("x86_64"), "-amx-int8,-amx-bf16");
        assert_eq!(isa_edit("aarch64"), "");
        CpuGraph::load(Path::new("fixtures"), &MARKER)
            .and_then(CpuGraph::compile)
            .expect("marker");
        assert_eq!(
            TRACT_CPU_ISA.get().as_deref(),
            Some(isa_edit(std::env::consts::ARCH))
        );
        // Only an AMX host can fail this one.
        assert!(!native().has(Isa::X86_64AmxInt8));
        assert!(!native().has(Isa::X86_64AmxBf16));
    }

    // @REQ-DET-003
    #[test]
    fn head_must_fit_decoder_before_plan_compilation() {
        assert_eq!(head_rows(Some(&[1, 6, 32768]), 2), Ok(32768));
        for shape in [
            None,
            Some(&[1, 5, 1][..]),
            Some(&[1, 6, 32769]),
            Some(&[1, 6, 0]),
            Some(&[2, 6, 5]),
            Some(&[1, 1, 2, 6]),
        ] {
            assert_eq!(head_rows(shape, 2), Err(ModelError::Output));
        }
    }
}
