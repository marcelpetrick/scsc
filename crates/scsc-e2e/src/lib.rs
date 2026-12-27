// SPDX-License-Identifier: GPL-3.0-or-later
//! Drives the release program and a real browser for the end-to-end tests.
//!
//! Needs `target/release/scsc` (or `SCSC_BIN`) and Chrome or Chromium (or `CHROME`).
//! A broken setup is a failed test, so this crate panics with a clear text.

mod browser;
mod page;
mod server;

pub use browser::Browser;
pub use page::{Page, Span};
pub use server::Scsc;
