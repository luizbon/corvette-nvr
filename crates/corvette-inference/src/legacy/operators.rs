//! Offline only. Time each successful plan callback, not the list of model nodes.
use std::{collections::BTreeMap, sync::Arc, time::Instant};
use tract_tflite::{
    internal::tract_core::{ops::matmul::optimized::OptMatMul, plan},
    prelude::*,
};

#[derive(Default)]
pub struct Total {
    pub calls: usize,
    pub ns: u128,
}

impl Total {
    fn record(&mut self, ns: u128) {
        self.calls += 1;
        self.ns += ns;
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dispatch {
    pub m: usize,
    pub n: usize,
    pub mode: usize,
    pub kernel: String,
}

// Mirror tract-core 0.23.11 OptMatMul::eval_with_scratch, using the actual
// result shape (including resolved symbols). Absent axes have extent one.
fn dispatch(op: &OptMatMul, shape: &[usize]) -> Option<Dispatch> {
    let extent = |axis: Option<usize>| match axis {
        None => Some(1),
        Some(i) => shape.get(i).copied(),
    };
    let m = extent(op.c_m_axis)?;
    let n = extent(op.c_n_axis)?;
    let mode = op.mode_picker.pick(n).ok()?;
    let kernel = op.mmm.get(mode)?.name().to_owned();
    Some(Dispatch { m, n, mode, kernel })
}

#[derive(Default)]
pub struct Operator {
    pub total: Total,
    /// A subdivision of total, never additional time. None means unknown.
    pub dispatch: BTreeMap<Option<Dispatch>, Total>,
}

pub type OperatorProfile = BTreeMap<String, Operator>;

pub(super) fn execute(
    plan: &Arc<TypedRunnableModel>,
    inputs: TVec<TValue>,
    profile: &mut OperatorProfile,
) -> TractResult<TVec<TValue>> {
    plan.spawn()?
        .run_plan_with_eval(inputs, |ctx, state, node, args| {
            let start = Instant::now();
            let outputs = plan::eval(ctx, state, node, args)?;
            let ns = start.elapsed().as_nanos();
            let op = profile.entry(node.op().name().to_string()).or_default();
            op.total.record(ns);
            if let Some(mm) = node.op_as::<OptMatMul>() {
                let key = outputs.first().and_then(|c| dispatch(mm, c.shape()));
                op.dispatch.entry(key).or_default().record(ns);
            }
            TractResult::Ok(outputs)
        })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::legacy::{Legacy, MARKER, ModelError};
    use std::path::Path;

    // @REQ-DET-003
    #[test]
    fn signed_plan_counts_each_executed_node_and_propagates_failure() {
        let mut model = Legacy::load(Path::new("fixtures"), MARKER).expect("signed graph");
        let mut rgb = [0_i8; 192];
        for i in [0, 3, 24, 27] {
            rgb[i] = 64;
        }
        let control = model.infer(&rgb).expect("control").to_vec();
        assert_eq!(control.len(), 1);
        let mut profile = OperatorProfile::new();
        let outputs = model
            .cpu
            .run(&rgb, |_| {}, |plan, args| execute(plan, args, &mut profile))
            .expect("trace");
        assert_eq!(model.decode_result(outputs).expect("decode"), control);
        let plan = &model.cpu.plan;
        let mut expected = BTreeMap::new();
        for &id in plan.order_without_consts() {
            let name = plan.model().node(id).op().name().to_string();
            *expected.entry(name).or_default() += 1_usize;
        }
        let counts: BTreeMap<_, _> = profile
            .into_iter()
            .map(|(op, v)| (op, v.total.calls))
            .collect();
        assert_eq!(counts, expected);
        let failure = model.cpu.run(
            &rgb,
            |_| {},
            |plan, _| execute(plan, tvec![], &mut OperatorProfile::new()),
        );
        assert_eq!(failure.err(), Some(ModelError::Run));
    }

    // @REQ-DET-003
    #[test]
    fn repeated_evaluations_accumulate_even_at_clock_resolution() {
        let mut total = Total::default();
        for ns in [3, 0, 8] {
            total.record(ns);
        }
        assert_eq!((total.calls, total.ns), (3, 11));
    }
}
