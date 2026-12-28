// SPDX-License-Identifier: GPL-3.0-or-later

//! Made-up results for tests.

use scsc_core::{
    Computer, ConnType, Measurement, Phase, PingPoint, PingSample, Pulse, PulseReply, Status,
    ThroughputSample,
};

use crate::collector::Ping;
use crate::measure::Outcome;

/// A result in which every field has its own value, so that mixed-up columns show.
pub fn full(started_at_ms: i64) -> Outcome {
    let text = |s: &str| Some(s.to_string());
    let measurement = Measurement {
        id: 0,
        started_at_ms,
        finished_at_ms: started_at_ms + 30_000,
        utc_offset_min: -90,
        status: Status::Partial,
        error: text("some reason"),
        hostname: "host".into(),
        os: "os".into(),
        conn_type: ConnType::Wifi,
        interface: text("wlan0"),
        ssid: text("secret-network"),
        wifi_signal_dbm: Some(-61.5),
        wifi_freq_mhz: Some(5_180),
        wifi_width_mhz: Some(80),
        wifi_ap: text("a1:b2"),
        wifi_roamed: Some(true),
        wifi_power_save: Some(false),
        wifi_retry_pct: Some(21.25),
        wifi_channel_busy_pct: Some(22.25),
        link_speed_mbps: Some(866.7),
        vpn_active: true,
        isp: text("provider"),
        asn: Some(4_200_000_000),
        country: text("DE"),
        ping_target: text("ping.example"),
        ping_ms: Some(1.25),
        ping_min_ms: Some(2.25),
        ping_max_ms: Some(3.25),
        ping_jitter_ms: Some(4.25),
        packet_loss_pct: Some(5.25),
        loaded_ping_ms: Some(6.25),
        loaded_ping_up_ms: Some(23.25),
        gateway_ping_ms: Some(24.25),
        gateway_jitter_ms: Some(25.25),
        gateway_loss_pct: Some(26.25),
        gateway_loaded_ping_ms: Some(27.25),
        gateway_loaded_ping_up_ms: Some(27.5),
        isp_hop_ping_ms: Some(28.25),
        isp_hop_jitter_ms: Some(29.25),
        isp_hop_loss_pct: Some(30.25),
        dns_ms: Some(31.25),
        tcp_connect_ms: Some(32.25),
        ip_version: Some(6),
        tcp_retrans_pct: Some(33.25),
        interface_errors: Some(34),
        download_mbps: Some(7.25),
        download_jitter_mbps: Some(8.25),
        download_bytes: Some(9),
        download_ms: Some(10),
        download_server: text("down"),
        upload_mbps: Some(11.25),
        upload_jitter_mbps: Some(12.25),
        upload_bytes: Some(13),
        upload_ms: Some(14),
        upload_server: text("up"),
        cpu_pct: Some(15.25),
        load1: Some(16.25),
        cpu_count: Some(17),
        mem_used_pct: Some(18.25),
        swap_used_mb: Some(35),
        tasks_waiting: Some(36),
        tasks_blocked: Some(37),
        cpu_wait_pct: Some(38.25),
        mem_wait_pct: Some(39.25),
        background_rx_mbps: Some(19.25),
        background_tx_mbps: Some(20.25),
        on_battery: Some(true),
        under_load: false,
        load_reason: text("busy"),
    };
    let samples = [Phase::Download, Phase::Upload]
        .into_iter()
        .flat_map(|phase| {
            (1..=40).map(move |i| ThroughputSample {
                phase,
                t_ms: i * 250,
                mbps: i as f64 + 0.5,
            })
        })
        .collect();
    let pings = [PingPoint::Gateway, PingPoint::IspHop, PingPoint::Server]
        .into_iter()
        .flat_map(|point| {
            (0..30).map(move |i| PingSample {
                point,
                t_ms: i * 200,
                rtt_ms: (i != 7).then_some(i as f64 + 0.125),
            })
        })
        .collect();
    Outcome {
        measurement,
        samples,
        pings,
    }
}

/// A result in which nothing optional was measured.
pub fn empty(started_at_ms: i64) -> Outcome {
    Outcome {
        measurement: crate::failed::blank(started_at_ms),
        samples: Vec::new(),
        pings: Vec::new(),
    }
}

/// A watch without network. Crashes at its third ping.
pub fn pulser() -> Ping {
    let mut at_ms = 0;
    Box::new(move || {
        at_ms += 1;
        assert!(at_ms < 3, "on purpose");
        Pulse {
            at_ms,
            gateway: PulseReply::Lost,
            isp_hop: PulseReply::Lost,
            internet: PulseReply::Lost,
            computer: Computer::default(),
        }
    })
}

/// The steps to the file formats: 1 to 3 as v0.1.0 wrote them, 4 as v0.3.0. Files like these exist on the
/// computers of users: never change an entry, only append.
pub const RELEASED_FORMATS: [&str; 4] = [
    "
CREATE TABLE measurements (
    id INTEGER PRIMARY KEY,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER NOT NULL,
    utc_offset_min INTEGER NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    hostname TEXT NOT NULL,
    os TEXT NOT NULL,
    conn_type TEXT NOT NULL,
    interface TEXT,
    ssid TEXT,
    wifi_signal_dbm REAL,
    wifi_freq_mhz INTEGER,
    wifi_width_mhz INTEGER,
    wifi_ap TEXT,
    wifi_roamed INTEGER,
    wifi_power_save INTEGER,
    wifi_retry_pct REAL,
    wifi_channel_busy_pct REAL,
    link_speed_mbps REAL,
    vpn_active INTEGER NOT NULL,
    isp TEXT,
    asn INTEGER,
    country TEXT,
    ping_target TEXT,
    ping_ms REAL,
    ping_min_ms REAL,
    ping_max_ms REAL,
    ping_jitter_ms REAL,
    packet_loss_pct REAL,
    loaded_ping_ms REAL,
    loaded_ping_up_ms REAL,
    gateway_ping_ms REAL,
    gateway_jitter_ms REAL,
    gateway_loss_pct REAL,
    gateway_loaded_ping_ms REAL,
    isp_hop_ping_ms REAL,
    isp_hop_jitter_ms REAL,
    isp_hop_loss_pct REAL,
    dns_ms REAL,
    tcp_connect_ms REAL,
    ip_version INTEGER,
    tcp_retrans_pct REAL,
    interface_errors INTEGER,
    download_mbps REAL,
    download_jitter_mbps REAL,
    download_bytes INTEGER,
    download_ms INTEGER,
    download_server TEXT,
    upload_mbps REAL,
    upload_jitter_mbps REAL,
    upload_bytes INTEGER,
    upload_ms INTEGER,
    upload_server TEXT,
    cpu_pct REAL,
    load1 REAL,
    cpu_count INTEGER,
    mem_used_pct REAL,
    background_rx_mbps REAL,
    background_tx_mbps REAL,
    on_battery INTEGER,
    under_load INTEGER NOT NULL,
    load_reason TEXT
);
CREATE INDEX measurements_started ON measurements (started_at_ms);
-- phase: 0 = download, 1 = upload
CREATE TABLE samples (
    measurement_id INTEGER NOT NULL REFERENCES measurements (id) ON DELETE CASCADE,
    phase INTEGER NOT NULL CHECK (phase IN (0, 1)),
    t_ms INTEGER NOT NULL,
    mbps REAL NOT NULL,
    PRIMARY KEY (measurement_id, phase, t_ms)
) WITHOUT ROWID;
-- point: 0 = gateway, 1 = first router of the provider, 2 = server; rtt_ms NULL = no reply
CREATE TABLE ping_samples (
    measurement_id INTEGER NOT NULL REFERENCES measurements (id) ON DELETE CASCADE,
    point INTEGER NOT NULL CHECK (point IN (0, 1, 2)),
    t_ms INTEGER NOT NULL,
    rtt_ms REAL,
    PRIMARY KEY (measurement_id, point, t_ms)
) WITHOUT ROWID;
-- Checks that have begun but are not stored yet
CREATE TABLE started (at_ms INTEGER PRIMARY KEY);
-- Round trips in microseconds; -1 = lost, NULL = not tried
CREATE TABLE pulses (
    at_ms INTEGER PRIMARY KEY,
    gateway INTEGER,
    isp_hop INTEGER,
    internet INTEGER
);
",
    "CREATE TABLE settings (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;",
    "
ALTER TABLE measurements ADD COLUMN gateway_loaded_ping_up_ms REAL;
UPDATE measurements SET
    gateway_loaded_ping_up_ms = CASE WHEN download_mbps IS NULL THEN gateway_loaded_ping_ms END,
    gateway_loaded_ping_ms = CASE WHEN upload_mbps IS NULL THEN gateway_loaded_ping_ms END
WHERE gateway_loaded_ping_ms IS NOT NULL;
",
    "
ALTER TABLE measurements ADD COLUMN swap_used_mb INTEGER;
ALTER TABLE measurements ADD COLUMN tasks_waiting INTEGER;
ALTER TABLE measurements ADD COLUMN tasks_blocked INTEGER;
ALTER TABLE measurements ADD COLUMN cpu_wait_pct REAL;
ALTER TABLE measurements ADD COLUMN mem_wait_pct REAL;
ALTER TABLE pulses ADD COLUMN cpu_tenths INTEGER;
ALTER TABLE pulses ADD COLUMN mem_used_tenths INTEGER;
ALTER TABLE pulses ADD COLUMN swap_used_mb INTEGER;
ALTER TABLE pulses ADD COLUMN tasks_waiting INTEGER;
ALTER TABLE pulses ADD COLUMN tasks_blocked INTEGER;
ALTER TABLE pulses ADD COLUMN cpu_wait_tenths INTEGER;
ALTER TABLE pulses ADD COLUMN mem_wait_tenths INTEGER;
",
];
