// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared data types and pure analysis code for SCSC.
//!
//! No I/O in here: the collector, the server and the browser UI all use this crate.

pub mod analysis;
pub mod model;
pub mod pulse;

pub use model::*;
