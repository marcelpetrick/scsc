// SPDX-License-Identifier: GPL-3.0-or-later
//! The dashboard. Only drawing and events live here; the numbers come from `scsc_core::analysis`.
//!
//! Only `ui` needs a browser. All other modules are pure and tested natively.

mod csv;
mod curve;
mod data;
mod details;
mod format;
#[cfg(test)]
mod palette;
mod pulses;
mod scale;
mod series;
mod state;
mod table;
#[cfg(test)]
mod tests;
mod text;
mod tiles;
mod time;
mod totals;
mod ui;
mod view;
