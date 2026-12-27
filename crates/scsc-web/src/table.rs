// SPDX-License-Identifier: GPL-3.0-or-later
//! Sorting and paging of the table of checks.

use std::cmp::Ordering;

use scsc_core::Measurement;

pub const PAGE: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Time,
    Download,
    Upload,
    Ping,
    Jitter,
    Loss,
    Connection,
    Provider,
    DownloadServer,
    UploadServer,
}

impl Column {
    pub const ALL: [Self; 10] = [
        Self::Time,
        Self::Download,
        Self::Upload,
        Self::Ping,
        Self::Jitter,
        Self::Loss,
        Self::Connection,
        Self::Provider,
        Self::DownloadServer,
        Self::UploadServer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Time => "Time",
            Self::Download => "Download",
            Self::Upload => "Upload",
            Self::Ping => "Ping",
            Self::Jitter => "Jitter",
            Self::Loss => "Loss",
            Self::Connection => "Connection",
            Self::Provider => "Provider",
            Self::DownloadServer => "Download server",
            Self::UploadServer => "Upload server",
        }
    }

    fn number(self, m: &Measurement) -> Option<f64> {
        match self {
            Self::Time => Some(m.started_at_ms as f64),
            Self::Download => m.download_mbps,
            Self::Upload => m.upload_mbps,
            Self::Ping => m.ping_ms,
            Self::Jitter => m.ping_jitter_ms,
            Self::Loss => m.packet_loss_pct,
            _ => None,
        }
    }

    fn text(self, m: &Measurement) -> Option<String> {
        match self {
            Self::Connection => Some(connection(m)),
            Self::Provider => m.isp.clone(),
            Self::DownloadServer => m.download_server.clone(),
            Self::UploadServer => m.upload_server.clone(),
            _ => None,
        }
    }

    fn is_text(self) -> bool {
        matches!(
            self,
            Self::Connection | Self::Provider | Self::DownloadServer | Self::UploadServer
        )
    }
}

/// "Wifi, Home"
pub fn connection(m: &Measurement) -> String {
    let kind = crate::text::conn_type(m.conn_type);
    match &m.ssid {
        Some(name) => format!("{kind}, {name}"),
        None => kind.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    pub column: Column,
    pub descending: bool,
    pub page: usize,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            column: Column::Time,
            descending: true,
            page: 0,
        }
    }
}

/// Missing values are last in both directions.
fn order<T>(a: Option<T>, b: Option<T>, down: bool, cmp: impl Fn(&T, &T) -> Ordering) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if down => cmp(&b, &a),
        (Some(a), Some(b)) => cmp(&a, &b),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

impl Table {
    /// The same column again turns the order around. Numbers start with the highest.
    pub fn sort_by(&mut self, column: Column) {
        self.descending = if self.column == column {
            !self.descending
        } else {
            !column.is_text()
        };
        self.column = column;
        self.page = 0;
    }

    pub fn sorted<'a>(&self, checks: &[&'a Measurement]) -> Vec<&'a Measurement> {
        let (column, down) = (self.column, self.descending);
        let mut rows = checks.to_vec();
        if column.is_text() {
            rows.sort_by(|a, b| order(column.text(a), column.text(b), down, Ord::cmp));
        } else {
            rows.sort_by(|a, b| order(column.number(a), column.number(b), down, f64::total_cmp));
        }
        rows
    }
}

pub fn page_count(rows: usize) -> usize {
    rows.div_ceil(PAGE).max(1)
}
