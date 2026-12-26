//! Runs one check.

use scsc_core::{Measurement, ThroughputSample};

use crate::plan::Plan;

/// Everything one check produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub measurement: Measurement,
    pub samples: Vec<ThroughputSample>,
}

/// Runs the check. Never fails: problems end up in `status` and `error`.
pub fn run(_plan: &Plan) -> Outcome {
    todo!("measurement engine")
}
