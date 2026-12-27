// SPDX-License-Identifier: GPL-3.0-or-later

use std::process::ExitCode;

use scsc::collector::Engine;
use scsc::measure::{self, Pulser};

fn main() -> ExitCode {
    scsc::cli::main(Engine {
        measure: measure::run_until,
        pulser: || {
            let mut pulser = Pulser::new();
            Box::new(move || pulser.ping())
        },
    })
}
