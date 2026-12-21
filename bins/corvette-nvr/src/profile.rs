//! Offline, sequential measurements; no scheduler, model queue or camera input.
use corvette_inference::{
    I420, ModelError,
    legacy::{MobileNet, Phase},
};
use corvette_tracking::{Masks, Rect};
use serde_json::{Value, json};
use std::{io::Write, path::Path, process::ExitCode, time::Instant};

pub(super) fn run(root: &Path, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    match profile(root) {
        Ok(report) if writeln!(out, "{report}").is_ok() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            let _ = writeln!(err, "MobileNet profile failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn profile(root: &Path) -> Result<Value, ModelError> {
    let start = Instant::now();
    let mut model = MobileNet::load(root, &[])?;
    let load = start.elapsed();
    let image: &[u8; 135000] =
        include_bytes!("../../../crates/corvette-inference/fixtures/coral/hopper.i420");
    let (y, chroma) = image.split_at(90000);
    let (u, v) = chroma.split_at(22500);
    let area = Rect {
        left: 0,
        top: 0,
        right: 299,
        bottom: 299,
    };
    let masks = Masks::default();
    let mut sample = || {
        let mut times = Timings::default();
        let start = Instant::now();
        let frame = I420::from_planes((300, 300), [y, u, v])?;
        let detections = model
            .detect_observed(&frame, area, &masks, |phase| {
                times.mark(phase, start.elapsed().as_nanos())
            })?
            .count();
        Ok::<_, ModelError>(times.report(start.elapsed().as_nanos(), detections))
    };
    let first = sample()?;
    let warm = (0..5).map(|_| sample()).collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"model_load_ns":load.as_nanos(),"first": first,"warm":warm}))
}

#[derive(Default)]
struct Timings {
    crop_end: u128,
    tensor_end: u128,
    graph_end: u128,
}

impl Timings {
    fn mark(&mut self, phase: Phase, ns: u128) {
        match phase {
            Phase::Crop => self.crop_end = ns,
            Phase::Tensor => self.tensor_end = ns,
            Phase::Graph => self.graph_end = ns,
        }
    }

    fn report(&self, total: u128, detections: usize) -> Value {
        json!({
            "crop_ns": self.crop_end,
            "tensor_ns": self.tensor_end - self.crop_end,
            "graph_ns": self.graph_end - self.tensor_end,
            "output_ns": total - self.graph_end,
            "wall_ns": total,
            "detections": detections,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // @REQ-DET-003
    #[test]
    fn partitions_one_completion_using_nonoverlapping_intervals() {
        let mut t = Timings::default();
        t.mark(Phase::Crop, 3);
        t.mark(Phase::Tensor, 10);
        t.mark(Phase::Graph, 30);
        assert_eq!(
            t.report(41, 2),
            json!({"crop_ns":3,"tensor_ns":7,"graph_ns":20,"output_ns":11,"wall_ns":41,"detections":2})
        );
    }
}
