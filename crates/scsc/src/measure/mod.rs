// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs one check.

use scsc_core::{Measurement, PingSample, ThroughputSample};

use crate::plan::Plan;

/// Everything one check produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub measurement: Measurement,
    pub samples: Vec<ThroughputSample>,
    pub pings: Vec<PingSample>,
}

/// Runs the check. Never fails: problems end up in `status` and `error`.
pub fn run(_plan: &Plan) -> Outcome {
    todo!("measurement engine")
}
