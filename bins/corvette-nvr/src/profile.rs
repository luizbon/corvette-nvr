//! Offline, sequential measurements; no scheduler, model queue or camera input.
use corvette_inference::{
    I420, ModelError,
    legacy::{
        MobileNet, Phase, SpatialLayout,
        operators::{Dispatch, OperatorProfile, Total},
    },
};
use corvette_tracking::{Masks, Rect};
use serde_json::{Value, json};
use std::{io::Write, path::Path, process::ExitCode, time::Instant};

pub(super) fn run(
    root: &Path,
    trace: bool,
    layout: SpatialLayout,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    match profile(root, trace, layout) {
        Ok(report) if writeln!(out, "{report}").is_ok() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            let _ = writeln!(err, "MobileNet profile failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn profile(root: &Path, trace: bool, layout: SpatialLayout) -> Result<Value, ModelError> {
    let start = Instant::now();
    let mut model = MobileNet::load_for_profile(root, &[], layout)?;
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
        let mut operators = trace.then(OperatorProfile::new);
        let start = Instant::now();
        let frame = I420::from_planes((300, 300), [y, u, v])?;
        let mark = |phase| times.mark(phase, start.elapsed().as_nanos());
        let detections = match &mut operators {
            None => model.detect_observed(&frame, area, &masks, mark)?.count(),
            Some(ops) => model
                .detect_profiled(&frame, area, &masks, mark, ops)?
                .count(),
        };
        let mut report = times.report(start.elapsed().as_nanos(), detections);
        if let Some(ops) = operators {
            add_operators(&mut report, times.graph_ns(), ops)?;
        }
        Ok::<_, ModelError>(report)
    };
    let first = sample()?;
    let warm = (0..5).map(|_| sample()).collect::<Result<Vec<_>, _>>()?;
    let mut report = json!({"model_load_ns":load.as_nanos(),"first": first,"warm":warm});
    if let SpatialLayout::Coalesced = layout {
        report["layout"] = json!("coalesced");
    }
    Ok(report)
}

fn add_operators(report: &mut Value, graph: u128, ops: OperatorProfile) -> Result<(), ModelError> {
    let accounted: u128 = ops.values().map(|op| op.total.ns).sum();
    report["unaccounted_ns"] = json!(graph.checked_sub(accounted).ok_or(ModelError::Run)?);
    for (name, op) in ops {
        let mut entry = json!({"calls": op.total.calls, "ns": op.total.ns});
        if !op.dispatch.is_empty() {
            entry["dispatch"] =
                Value::Array(op.dispatch.into_iter().map(dispatch_report).collect());
        }
        report["operators"][name] = entry;
    }
    Ok(())
}

fn dispatch_report((mode, total): (Option<Dispatch>, Total)) -> Value {
    let mut item = match mode {
        Some(d) => json!({"m":d.m,"n":d.n,"mode":d.mode,"kernel":d.kernel}),
        None => json!({"kernel":"unknown"}),
    };
    item["ns"] = json!(total.ns);
    item["calls"] = json!(total.calls);
    item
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

    fn graph_ns(&self) -> u128 {
        self.graph_end - self.tensor_end
    }

    fn report(&self, total: u128, detections: usize) -> Value {
        json!({
            "crop_ns": self.crop_end,
            "tensor_ns": self.tensor_end - self.crop_end,
            "graph_ns": self.graph_ns(),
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

    // @REQ-DET-003
    #[test]
    fn unknown_dispatch_is_a_subtotal_and_impossible_intervals_fail() {
        let mut ops = OperatorProfile::new();
        let mm = ops.entry("OptMatMul".into()).or_default();
        mm.total = Total { calls: 2, ns: 9 };
        mm.dispatch.insert(None, Total { calls: 2, ns: 9 });
        let mut report = json!({});
        assert_eq!(add_operators(&mut report, 13, ops), Ok(()));
        assert_eq!(
            report,
            json!({"unaccounted_ns":4,"operators":{"OptMatMul":{"ns":9,"calls":2,"dispatch":[{"kernel":"unknown","ns":9,"calls":2}]}}})
        );
        let mut ops = OperatorProfile::new();
        ops.entry("Source".into()).or_default().total.ns = 10;
        assert_eq!(add_operators(&mut report, 9, ops), Err(ModelError::Run));
    }
}
