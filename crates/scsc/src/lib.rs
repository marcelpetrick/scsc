// SPDX-License-Identifier: GPL-3.0-or-later

//! SCSC, simple continuous speed check: the collector and the local dashboard server.

pub mod cli;
pub mod collector;
pub mod demo;
pub mod failed;
pub mod http;
pub mod measure;
pub mod plan;
pub mod report;
pub mod schedule;
pub mod server;
pub mod store;

#[cfg(test)]
mod testutil;
