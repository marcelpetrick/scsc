// SPDX-License-Identifier: GPL-3.0-or-later

//! What the next check will do. Built at random so that no two checks look alike.

use std::time::Duration;

/// A public speed-test server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Short stable name, stored with each result.
    pub name: String,
    /// Host for the latency test.
    pub host: String,
    pub port: u16,
    pub kind: ServerKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerKind {
    /// GET, with `{bytes}` in the URL replaced by the wanted size.
    DownloadSized { url: String },
    /// GET of a large static file with a `Range: bytes=0-N` header. `file_bytes` is its size.
    DownloadRange { url: String, file_bytes: u64 },
    /// POST of random bytes.
    Upload { url: String },
}

/// Limits for one transfer. It ends at whichever comes first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub server: Server,
    pub max_duration: Duration,
    /// Total over all streams.
    pub max_bytes: u64,
    /// Parallel connections.
    pub streams: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub download: Transfer,
    pub upload: Transfer,
    pub upload_first: bool,
    /// Pause between the phases.
    pub pause: Duration,
    pub ping_count: usize,
    /// Ask a public service for the provider name. Off: provider stays unknown.
    pub lookup_isp: bool,
}
