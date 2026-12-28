// SPDX-License-Identifier: GPL-3.0-or-later

//! What one speed check records.

use std::ops::Add;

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
    pub wifi_freq_mhz: Option<u32>,
    pub wifi_width_mhz: Option<u32>,
    /// Last two bytes of the access point address: enough to tell mesh nodes apart.
    pub wifi_ap: Option<String>,
    /// The computer moved to another access point during the check.
    pub wifi_roamed: Option<bool>,
    /// Power saving delays packets and is a common cause of jitter.
    pub wifi_power_save: Option<bool>,
    /// Wifi frames sent again during the check, percent of frames sent.
    pub wifi_retry_pct: Option<f64>,
    /// How busy the radio channel is, from all networks nearby.
    pub wifi_channel_busy_pct: Option<f64>,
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
    /// The same while uploading.
    pub loaded_ping_up_ms: Option<f64>,

    // The same idle test at nearer points, taken at the same time: shows where delay starts
    /// Own router: only the home network or wifi is in between.
    pub gateway_ping_ms: Option<f64>,
    pub gateway_jitter_ms: Option<f64>,
    pub gateway_loss_pct: Option<f64>,
    /// Own router while a download runs.
    pub gateway_loaded_ping_ms: Option<f64>,
    /// Own router while an upload runs.
    pub gateway_loaded_ping_up_ms: Option<f64>,
    /// First public router after the own one: adds the line of the provider.
    pub isp_hop_ping_ms: Option<f64>,
    pub isp_hop_jitter_ms: Option<f64>,
    pub isp_hop_loss_pct: Option<f64>,

    // Connection setup to the download server
    pub dns_ms: Option<f64>,
    pub tcp_connect_ms: Option<f64>,
    /// 4 or 6.
    pub ip_version: Option<u32>,

    // Trouble on the way during the check
    /// TCP segments sent again, percent of segments sent, whole computer.
    pub tcp_retrans_pct: Option<f64>,
    /// Packets the interface dropped or received damaged.
    pub interface_errors: Option<i64>,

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
    /// See `Computer`.
    pub swap_used_mb: Option<u32>,
    pub tasks_waiting: Option<u32>,
    pub tasks_blocked: Option<u32>,
    pub cpu_wait_pct: Option<f64>,
    pub mem_wait_pct: Option<f64>,
    /// Traffic of other programs on the interface just before the test.
    pub background_rx_mbps: Option<f64>,
    pub background_tx_mbps: Option<f64>,
    /// Laptops on battery slow down the processor and wifi.
    pub on_battery: Option<bool>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PingPoint {
    Gateway,
    IspHop,
    Server,
}

/// One ping of the idle test. Single values tell rare spikes from steady jitter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PingSample {
    pub point: PingPoint,
    /// Milliseconds after the idle test started.
    pub t_ms: i64,
    /// `None`: no reply.
    pub rtt_ms: Option<f64>,
}

/// What SCSC did since the beginning: all that is stored, and all that was deleted at the size
/// limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    /// All of them, also those that measured nothing.
    pub checks: u64,
    /// Of the checks only. How much a failed transfer moved is not known, so it is not in here.
    pub download_bytes: u64,
    pub upload_bytes: u64,
    /// The single pings of the checks and those of the every-minute watch, without `NotTried`.
    pub pings_sent: u64,
    pub pings_lost: u64,
    /// Minutes in which the watch had a look.
    pub watched_minutes: u64,
    /// The first check or look of the watch. `None`: there was none yet.
    pub since_ms: Option<i64>,
}

impl Add for Totals {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            checks: self.checks + other.checks,
            download_bytes: self.download_bytes + other.download_bytes,
            upload_bytes: self.upload_bytes + other.upload_bytes,
            pings_sent: self.pings_sent + other.pings_sent,
            pings_lost: self.pings_lost + other.pings_lost,
            watched_minutes: self.watched_minutes + other.watched_minutes,
            since_ms: [self.since_ms, other.since_ms].into_iter().flatten().min(),
        }
    }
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
    #[serde(default)]
    pub totals: Totals,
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
    pub pings: Vec<PingSample>,
}

/// Answer to a single ping of the every-minute watch.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PulseReply {
    /// Not possible, for example no known router. Not the same as lost.
    NotTried,
    Lost,
    Ms(f64),
}

/// How busy the computer is. "Task" is the word of the kernel for a process or a thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Computer {
    /// All processors together, mean since the reading before.
    pub cpu_pct: Option<f64>,
    pub mem_used_pct: Option<f64>,
    pub swap_used_mb: Option<u32>,
    /// Ready to run at this moment, but without a free processor.
    pub tasks_waiting: Option<u32>,
    /// Waiting for the disk at this moment.
    pub tasks_blocked: Option<u32>,
    /// Share of the time in which at least one task waited for a processor.
    pub cpu_wait_pct: Option<f64>,
    /// The same for memory. Above zero means that memory is tight.
    pub mem_wait_pct: Option<f64>,
}

/// The every-minute watch between the checks: one ping to each point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pulse {
    /// Unix time in milliseconds (UTC).
    pub at_ms: i64,
    pub gateway: PulseReply,
    pub isp_hop: PulseReply,
    /// A fixed, well-known address, so that values stay comparable.
    pub internet: PulseReply,
    pub computer: Computer,
}

/// One point within one time bucket.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PulseStats {
    /// Without `NotTried`.
    pub sent: u32,
    pub lost: u32,
    pub median_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

/// Median and 95 % value. No names, because each bucket has seven of them.
pub type Level = Option<(f64, f64)>;

/// `Computer` within one time bucket.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ComputerStats {
    pub cpu_pct: Level,
    pub mem_used_pct: Level,
    pub swap_used_mb: Level,
    pub tasks_waiting: Level,
    pub tasks_blocked: Level,
    pub cpu_wait_pct: Level,
    pub mem_wait_pct: Level,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PulseBucket {
    pub start_ms: i64,
    pub gateway: PulseStats,
    pub isp_hop: PulseStats,
    pub internet: PulseStats,
    pub computer: ComputerStats,
}

/// At least two lost pings to the internet in a row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outage {
    /// First and last lost ping. The true limits are up to a minute further out.
    pub first_lost_ms: i64,
    pub last_lost_ms: i64,
    pub lost_pings: u32,
    /// The own router did not answer either, so the home network was the problem.
    /// `None`: the router was not tried or never answers pings.
    pub gateway_lost: Option<bool>,
}

/// Mean difference of neighbouring pings in ms: own router, provider, internet. A list and no
/// names, because a year has 8760 of them.
pub type PulseJitter = [Option<f64>; 3];

/// `GET /api/pulses?from=<ms>&to=<ms>` (both optional, inclusive).
/// The server picks the bucket size so that there are at most 2000 buckets.
/// Empty buckets are left out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiPulses {
    pub bucket_ms: i64,
    pub buckets: Vec<PulseBucket>,
    pub outages: Vec<Outage>,
    /// One entry per clock hour with enough pings. Does not depend on `bucket_ms`, so that
    /// the same pings always give the same answer.
    pub jitter: Vec<PulseJitter>,
    /// How long the internet was really watched. Without it "no outage" could mean "not looked".
    pub watched_ms: i64,
}
