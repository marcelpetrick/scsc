// SPDX-License-Identifier: GPL-3.0-or-later

//! Results of checks that gave no values.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use scsc_core::{ConnType, Measurement, Status};

use crate::measure::Outcome;

/// A check that broke off. Only what is really known is filled in.
pub fn outcome(started_at_ms: i64, finished_at_ms: i64, reason: String) -> Outcome {
    let time = Timestamp::from_millisecond(started_at_ms).unwrap_or_default();
    let measurement = Measurement {
        finished_at_ms,
        utc_offset_min: TimeZone::system().to_offset(time).seconds() / 60,
        error: Some(reason),
        ..blank(started_at_ms)
    };
    Outcome {
        measurement,
        samples: Vec::new(),
        pings: Vec::new(),
    }
}

/// Nothing measured at all.
pub fn blank(started_at_ms: i64) -> Measurement {
    Measurement {
        id: 0,
        started_at_ms,
        finished_at_ms: started_at_ms,
        utc_offset_min: 0,
        status: Status::Failed,
        error: None,
        hostname: "unknown".into(),
        os: std::env::consts::OS.into(),
        // Not `None`: that would claim that there was no connection.
        conn_type: ConnType::Other,
        interface: None,
        ssid: None,
        wifi_signal_dbm: None,
        wifi_freq_mhz: None,
        wifi_width_mhz: None,
        wifi_ap: None,
        wifi_roamed: None,
        wifi_power_save: None,
        wifi_retry_pct: None,
        wifi_channel_busy_pct: None,
        link_speed_mbps: None,
        vpn_active: false,
        isp: None,
        asn: None,
        country: None,
        ping_target: None,
        ping_ms: None,
        ping_min_ms: None,
        ping_max_ms: None,
        ping_jitter_ms: None,
        packet_loss_pct: None,
        loaded_ping_ms: None,
        loaded_ping_up_ms: None,
        gateway_ping_ms: None,
        gateway_jitter_ms: None,
        gateway_loss_pct: None,
        gateway_loaded_ping_ms: None,
        gateway_loaded_ping_up_ms: None,
        isp_hop_ping_ms: None,
        isp_hop_jitter_ms: None,
        isp_hop_loss_pct: None,
        dns_ms: None,
        tcp_connect_ms: None,
        ip_version: None,
        tcp_retrans_pct: None,
        interface_errors: None,
        download_mbps: None,
        download_jitter_mbps: None,
        download_bytes: None,
        download_ms: None,
        download_server: None,
        upload_mbps: None,
        upload_jitter_mbps: None,
        upload_bytes: None,
        upload_ms: None,
        upload_server: None,
        cpu_pct: None,
        load1: None,
        cpu_count: None,
        mem_used_pct: None,
        swap_used_mb: None,
        tasks_waiting: None,
        tasks_blocked: None,
        cpu_wait_pct: None,
        mem_wait_pct: None,
        background_rx_mbps: None,
        background_tx_mbps: None,
        on_battery: None,
        under_load: false,
        load_reason: None,
    }
}
