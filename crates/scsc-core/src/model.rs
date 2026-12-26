//! What one speed check records.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Ping, download and upload all gave a value.
    Ok,
    /// At least one of them gave a value.
    Partial,
    /// Nothing could be measured, for example because the machine was offline.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnType {
    Wifi,
    Ethernet,
    Cellular,
    Vpn,
    Other,
    /// No default route.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Download,
    Upload,
}

/// One speed check. `None` always means "not measured", never zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    /// Database id; 0 until stored.
    pub id: i64,
    /// Start and end, Unix time in milliseconds (UTC).
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    /// Local offset from UTC at the start, in minutes.
    pub utc_offset_min: i32,
    pub status: Status,
    /// Readable reasons for missing values, joined with "; ".
    pub error: Option<String>,

    // Computer
    pub hostname: String,
    pub os: String,

    // Connection
    pub conn_type: ConnType,
    pub interface: Option<String>,
    pub ssid: Option<String>,
    pub wifi_signal_dbm: Option<f64>,
    /// Negotiated link rate to the router, not internet speed.
    pub link_speed_mbps: Option<f64>,
    /// A VPN/tunnel carries the default route.
    pub vpn_active: bool,
    pub isp: Option<String>,
    pub asn: Option<u32>,
    pub country: Option<String>,

    // Latency on an idle line
    pub ping_target: Option<String>,
    pub ping_ms: Option<f64>,
    pub ping_min_ms: Option<f64>,
    pub ping_max_ms: Option<f64>,
    /// Mean absolute difference of consecutive round trips.
    pub ping_jitter_ms: Option<f64>,
    pub packet_loss_pct: Option<f64>,
    /// Median round trip while downloading (shows bufferbloat).
    pub loaded_ping_ms: Option<f64>,

    // Throughput, megabit per second, after the warm-up is cut off
    pub download_mbps: Option<f64>,
    /// Standard deviation of the throughput samples.
    pub download_jitter_mbps: Option<f64>,
    pub download_bytes: Option<i64>,
    pub download_ms: Option<i64>,
    pub download_server: Option<String>,
    pub upload_mbps: Option<f64>,
    pub upload_jitter_mbps: Option<f64>,
    pub upload_bytes: Option<i64>,
    pub upload_ms: Option<i64>,
    pub upload_server: Option<String>,

    // State of the computer just before the transfer
    pub cpu_pct: Option<f64>,
    pub load1: Option<f64>,
    pub cpu_count: Option<u32>,
    pub mem_used_pct: Option<f64>,
    /// Traffic of other programs on the interface just before the test.
    pub background_rx_mbps: Option<f64>,
    pub background_tx_mbps: Option<f64>,
    /// The computer was busy, so the result may say little about the line.
    pub under_load: bool,
    /// Readable reasons, joined with "; ".
    pub load_reason: Option<String>,
}

/// Throughput during one short slice of a transfer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThroughputSample {
    pub phase: Phase,
    /// End of the slice, milliseconds after the phase started.
    pub t_ms: i64,
    pub mbps: f64,
}

/// `GET /api/info`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiInfo {
    pub version: String,
    pub db_path: String,
    pub db_size_bytes: u64,
    pub db_max_bytes: u64,
    pub measurement_count: u64,
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
}

/// `GET /api/measurements?from=<ms>&to=<ms>` (both optional, inclusive), oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiMeasurements {
    pub measurements: Vec<Measurement>,
}

/// `GET /api/measurements/<id>/samples`, ordered by phase and time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiSamples {
    pub samples: Vec<ThroughputSample>,
}
