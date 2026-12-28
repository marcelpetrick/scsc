// SPDX-License-Identifier: GPL-3.0-or-later
//! Texts for tooltips and for the details of one check.

use scsc_core::analysis::{Band, Metric, Path, Settings, Spread, outage_length_ms};
use scsc_core::{Measurement, Outage, PulseBucket, PulseStats};

use crate::format::{duration, number, value};
use crate::table::connection;
use crate::text;
use crate::time::{Offset, date_time, span};

/// One value in a tooltip. `key` names the colour of the line it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub key: &'static str,
    pub value: String,
    pub label: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tip {
    pub title: String,
    pub lines: Vec<Line>,
    pub notes: Vec<String>,
}

const TIP_LINES: [(&str, &str, Metric, &str); 8] = [
    ("down", "Download", Metric::Download, "Mbit/s"),
    ("up", "Upload", Metric::Upload, "Mbit/s"),
    ("net", "Ping", Metric::Ping, "ms"),
    ("loaded", "Ping while downloading", Metric::LoadedPing, "ms"),
    ("net", "Jitter", Metric::Jitter, "ms"),
    (
        "gateway",
        "Jitter to the router",
        Metric::GatewayJitter,
        "ms",
    ),
    ("isp", "Jitter to the provider", Metric::IspHopJitter, "ms"),
    ("net", "Loss", Metric::Loss, "%"),
];

fn servers(m: &Measurement) -> String {
    let name = |s: &Option<String>| s.clone().unwrap_or_else(|| "not known".into());
    format!(
        "Servers: {} (down), {} (up)",
        name(&m.download_server),
        name(&m.upload_server)
    )
}

/// `slow`: download, upload.
pub fn check_tip(m: &Measurement, slow: (bool, bool), off: Offset) -> Tip {
    let lines = TIP_LINES
        .iter()
        .map(|(key, label, metric, unit)| Line {
            key,
            value: value(metric.of(m), unit),
            label,
        })
        .collect();
    let mut notes = Vec::new();
    match slow {
        (true, true) => notes.push("\u{25bc} Download and upload were slow".into()),
        (true, false) => notes.push("\u{25bc} Download was slow".into()),
        (false, true) => notes.push("\u{25bc} Upload was slow".into()),
        (false, false) => {}
    }
    if m.under_load {
        let why = m.load_reason.as_deref().unwrap_or("no reason stored");
        notes.push(format!("\u{25cb} Computer was busy: {why}"));
    }
    notes.extend(m.error.clone());
    notes.push(connection(m));
    notes.push(servers(m));
    Tip {
        title: date_time(m.started_at_ms, off),
        lines,
        notes,
    }
}

/// Several checks that the chart shows as one. Medians without checks under load.
pub fn bucket_tip(checks: &[&Measurement], from: i64, to: i64, off: Offset) -> Tip {
    let busy = checks.iter().filter(|m| m.under_load).count();
    let calm = checks.len() - busy;
    let lines = TIP_LINES
        .iter()
        .filter_map(|(key, label, metric, unit)| {
            let s = Spread::of(checks.iter().filter_map(|m| metric.of_idle(m)))?;
            // Some checks lack this value, and the note below names all of them.
            let few = if s.count < calm {
                format!(", from {}", s.count)
            } else {
                String::new()
            };
            let value = format!(
                "{} {unit} ({} to {}{few})",
                number(s.median),
                number(s.p10),
                number(s.p90)
            );
            Some(Line { key, value, label })
        })
        .collect();
    let mut notes = vec![format!("Median (10 % to 90 %) of {calm} checks")];
    if busy > 0 {
        notes.push(format!("{busy} more while the computer was busy"));
    }
    notes.push("Zoom in to see single checks".into());
    Tip {
        title: span(from, to, off),
        lines,
        notes,
    }
}

fn pulse_value(s: &PulseStats) -> String {
    if s.sent == 0 {
        return "not tried".into();
    }
    let lost = if s.lost > 0 {
        format!(", {} of {} lost", s.lost, s.sent)
    } else {
        String::new()
    };
    match (s.median_ms, s.p95_ms) {
        (Some(m), Some(p)) if s.sent > 1 => {
            format!("{} ms (95 % below {}){lost}", number(m), number(p))
        }
        (Some(m), _) => format!("{} ms{lost}", number(m)),
        (None, _) => format!("no reply{lost}"),
    }
}

pub fn outage_note(o: &Outage, off: Offset) -> String {
    let place = match o.gateway_lost {
        Some(true) => "home network",
        Some(false) => "provider or internet",
        None => "place not known",
    };
    format!(
        "Outage from {}, about {} ({place})",
        date_time(o.first_lost_ms, off),
        duration(outage_length_ms(o))
    )
}

pub fn pulse_tip(b: Option<&PulseBucket>, width_ms: i64, o: Option<&Outage>, off: Offset) -> Tip {
    let mut tip = Tip::default();
    if let Some(b) = b {
        tip.title = if width_ms <= 60_000 {
            date_time(b.start_ms, off)
        } else {
            span(b.start_ms, b.start_ms + width_ms, off)
        };
        tip.lines = vec![
            Line {
                key: "net",
                value: pulse_value(&b.internet),
                label: "Internet",
            },
            Line {
                key: "isp",
                value: pulse_value(&b.isp_hop),
                label: "Provider",
            },
            Line {
                key: "gateway",
                value: pulse_value(&b.gateway),
                label: "Own router",
            },
        ];
    }
    tip.notes.extend(o.map(|o| outage_note(o, off)));
    tip
}

pub struct Group {
    pub title: &'static str,
    pub rows: Vec<(&'static str, String)>,
}

fn known(v: Option<impl ToString>) -> String {
    v.map_or_else(|| "not known".into(), |v| v.to_string())
}

fn yes_no(v: Option<bool>) -> String {
    known(v.map(|b| if b { "yes" } else { "no" }))
}

/// "12.4 MB in 3.2 s", or what of it is known.
fn amount(bytes: Option<i64>, ms: Option<i64>) -> String {
    if bytes.is_none() && ms.is_none() {
        return value(None, "");
    }
    let megabytes = value(bytes.map(|b| b as f64 / 1e6), "MB");
    let seconds = value(ms.map(|t| t as f64 / 1e3), "s");
    format!("{megabytes} in {seconds}")
}

pub fn groups(m: &Measurement, set: &Settings, off: Offset) -> Vec<Group> {
    let jitter = Path::jitter(m).origin(set.jitter_limit());
    vec![
        Group {
            title: "Result",
            rows: result_rows(m, off),
        },
        Group {
            title: "Speed",
            rows: vec![
                ("Download", value(m.download_mbps, "Mbit/s")),
                ("Download scatter", value(m.download_jitter_mbps, "Mbit/s")),
                ("Download amount", amount(m.download_bytes, m.download_ms)),
                ("Download server", known(m.download_server.clone())),
                ("Upload", value(m.upload_mbps, "Mbit/s")),
                ("Upload scatter", value(m.upload_jitter_mbps, "Mbit/s")),
                ("Upload amount", amount(m.upload_bytes, m.upload_ms)),
                ("Upload server", known(m.upload_server.clone())),
            ],
        },
        Group {
            title: "Ping and jitter",
            rows: ping_rows(m),
        },
        Group {
            title: "Where it starts",
            rows: vec![
                ("Jitter", text::origin(jitter).to_string()),
                ("Loss", text::loss_of_check(&Path::loss(m)).to_string()),
                ("Lost TCP segments", value(m.tcp_retrans_pct, "%")),
                ("Interface errors", known(m.interface_errors)),
                ("Name lookup", value(m.dns_ms, "ms")),
                ("Connection setup", value(m.tcp_connect_ms, "ms")),
                ("IP version", known(m.ip_version)),
            ],
        },
        Group {
            title: "Connection",
            rows: connection_rows(m),
        },
        Group {
            title: "Computer",
            rows: computer_rows(m),
        },
    ]
}

fn result_rows(m: &Measurement, off: Offset) -> Vec<(&'static str, String)> {
    let mut rows = vec![
        ("Time", date_time(m.started_at_ms, off)),
        ("Status", text::status(m.status).to_string()),
    ];
    rows.extend(m.error.clone().map(|e| ("Problem", e)));
    rows
}

fn ping_rows(m: &Measurement) -> Vec<(&'static str, String)> {
    vec![
        ("Ping to", known(m.ping_target.clone())),
        ("Ping", value(m.ping_ms, "ms")),
        (
            "Lowest and highest",
            format!(
                "{} / {}",
                value(m.ping_min_ms, "ms"),
                value(m.ping_max_ms, "ms")
            ),
        ),
        ("While downloading", value(m.loaded_ping_ms, "ms")),
        ("While uploading", value(m.loaded_ping_up_ms, "ms")),
        ("Jitter", value(m.ping_jitter_ms, "ms")),
        ("Loss", value(m.packet_loss_pct, "%")),
        ("Router ping", value(m.gateway_ping_ms, "ms")),
        (
            "Router ping while downloading",
            value(m.gateway_loaded_ping_ms, "ms"),
        ),
        (
            "Router ping while uploading",
            value(m.gateway_loaded_ping_up_ms, "ms"),
        ),
        ("Router jitter", value(m.gateway_jitter_ms, "ms")),
        ("Router loss", value(m.gateway_loss_pct, "%")),
        ("Provider ping", value(m.isp_hop_ping_ms, "ms")),
        ("Provider jitter", value(m.isp_hop_jitter_ms, "ms")),
        ("Provider loss", value(m.isp_hop_loss_pct, "%")),
    ]
}

fn connection_rows(m: &Measurement) -> Vec<(&'static str, String)> {
    vec![
        ("Type", connection(m)),
        ("Interface", known(m.interface.clone())),
        ("VPN", yes_no(Some(m.vpn_active))),
        ("Provider", known(m.isp.clone())),
        ("Provider number (ASN)", known(m.asn)),
        ("Country", known(m.country.clone())),
        (
            "Link rate to the router",
            value(m.link_speed_mbps, "Mbit/s"),
        ),
        ("Signal", value(m.wifi_signal_dbm, "dBm")),
        (
            "Wifi band",
            known(m.wifi_freq_mhz.and_then(Band::of).map(Band::label)),
        ),
        ("Frequency", value(m.wifi_freq_mhz.map(f64::from), "MHz")),
        (
            "Channel width",
            value(m.wifi_width_mhz.map(f64::from), "MHz"),
        ),
        ("Access point", known(m.wifi_ap.clone())),
        ("Changed access point", yes_no(m.wifi_roamed)),
        ("Wifi power saving", yes_no(m.wifi_power_save)),
        ("Repeated frames", value(m.wifi_retry_pct, "%")),
        ("Channel busy", value(m.wifi_channel_busy_pct, "%")),
    ]
}

fn computer_rows(m: &Measurement) -> Vec<(&'static str, String)> {
    let mut rows = vec![
        ("Name", m.hostname.clone()),
        ("System", m.os.clone()),
        ("Processor use", value(m.cpu_pct, "%")),
        ("Load", known(m.load1.map(number))),
        ("Processors", known(m.cpu_count)),
        ("Memory used", value(m.mem_used_pct, "%")),
        ("Other downloads", value(m.background_rx_mbps, "Mbit/s")),
        ("Other uploads", value(m.background_tx_mbps, "Mbit/s")),
        ("On battery", yes_no(m.on_battery)),
        ("Busy", yes_no(Some(m.under_load))),
    ];
    rows.extend(m.load_reason.clone().map(|r| ("Reason", r)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::check;

    #[test]
    fn a_bucket_without_busy_checks_does_not_mention_them() {
        let checks = [check(1, 0, Some(50.0)), check(2, 60_000, Some(50.0))];
        let all: Vec<&Measurement> = checks.iter().collect();
        assert_eq!(
            bucket_tip(&all, 0, 3_600_000, &|_| 0).notes,
            [
                "Median (10 % to 90 %) of 2 checks",
                "Zoom in to see single checks"
            ]
        );
    }

    /// The pointer can be on an outage where the chart has no pings.
    #[test]
    fn an_outage_has_a_tooltip_without_pings() {
        let outage = Outage {
            first_lost_ms: 600_000,
            last_lost_ms: 720_000,
            lost_pings: 3,
            gateway_lost: Some(false),
        };
        let tip = pulse_tip(None, 60_000, Some(&outage), &|_| 0);
        assert_eq!(
            tip,
            Tip {
                title: String::new(),
                lines: Vec::new(),
                notes: vec![
                    "Outage from 1 Jan 1970, 00:10, about 3 min (provider or internet)".into()
                ],
            }
        );
    }

    #[test]
    fn a_transfer_shows_its_time_without_its_size() {
        assert_eq!(amount(None, None), "not measured");
        let only_time = amount(None, Some(3200));
        assert!(only_time.ends_with(" in 3.2 s"), "{only_time}");
    }
}
