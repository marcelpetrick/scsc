// SPDX-License-Identifier: GPL-3.0-or-later
//! Which checks to look at, and which of their values.

use serde::{Deserialize, Serialize};

use crate::{ConnType, Measurement, Phase, Status};

/// Wifi frequency band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    Ghz2,
    Ghz5,
    Ghz6,
}

impl Band {
    pub fn of(mhz: u32) -> Option<Self> {
        match mhz {
            2400..=2500 => Some(Self::Ghz2),
            4900..=5924 => Some(Self::Ghz5),
            5925..=7125 => Some(Self::Ghz6),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ghz2 => "2.4 GHz",
            Self::Ghz5 => "5 GHz",
            Self::Ghz6 => "6 GHz",
        }
    }
}

/// Empty fields let everything through. Both time limits are inclusive.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub conn_type: Option<ConnType>,
    pub isp: Option<String>,
    /// Wifi name.
    pub network: Option<String>,
    pub wifi_band: Option<Band>,
    pub access_point: Option<String>,
    pub download_server: Option<String>,
    pub upload_server: Option<String>,
    pub hostname: Option<String>,
    pub status: Option<Status>,
    pub hide_under_load: bool,
}

fn same(wanted: Option<&String>, value: Option<&String>) -> bool {
    wanted.is_none() || wanted == value
}

impl Filter {
    pub fn matches(&self, m: &Measurement) -> bool {
        self.from_ms.is_none_or(|t| m.started_at_ms >= t)
            && self.to_ms.is_none_or(|t| m.started_at_ms <= t)
            && self.conn_type.is_none_or(|c| m.conn_type == c)
            && self.status.is_none_or(|s| m.status == s)
            && !(self.hide_under_load && m.under_load)
            && self
                .wifi_band
                .is_none_or(|b| m.wifi_freq_mhz.and_then(Band::of) == Some(b))
            && same(self.isp.as_ref(), m.isp.as_ref())
            && same(self.network.as_ref(), m.ssid.as_ref())
            && same(self.access_point.as_ref(), m.wifi_ap.as_ref())
            && same(self.download_server.as_ref(), m.download_server.as_ref())
            && same(self.upload_server.as_ref(), m.upload_server.as_ref())
            && same(self.hostname.as_ref(), Some(&m.hostname))
    }

    /// Whether only some connections are let through. The every-minute pings do not say which
    /// connection they used, so they do not belong to such a choice.
    pub fn picks_connection(&self) -> bool {
        self.conn_type.is_some()
            || self.isp.is_some()
            || self.network.is_some()
            || self.wifi_band.is_some()
            || self.access_point.is_some()
            || self.hostname.is_some()
    }

    /// The same filter without its time limits.
    pub fn any_time(&self) -> Self {
        Self {
            from_ms: None,
            to_ms: None,
            ..self.clone()
        }
    }

    /// For the answer about 24 hours. Checks under load never count there, but the answer says
    /// how many there are, also when the charts hide them.
    pub fn for_day_report(&self) -> Self {
        Self {
            hide_under_load: false,
            ..self.any_time()
        }
    }
}

/// One of the measured values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    Download,
    Upload,
    Ping,
    LoadedPing,
    Jitter,
    Loss,
    GatewayJitter,
    IspHopJitter,
}

impl Metric {
    pub fn speed(phase: Phase) -> Self {
        match phase {
            Phase::Download => Self::Download,
            Phase::Upload => Self::Upload,
        }
    }

    pub fn of(self, m: &Measurement) -> Option<f64> {
        let value = match self {
            Self::Download => m.download_mbps,
            Self::Upload => m.upload_mbps,
            Self::Ping => m.ping_ms,
            Self::LoadedPing => m.loaded_ping_ms,
            Self::Jitter => m.ping_jitter_ms,
            Self::Loss => m.packet_loss_pct,
            Self::GatewayJitter => m.gateway_jitter_ms,
            Self::IspHopJitter => m.isp_hop_jitter_ms,
        };
        value.filter(|v| v.is_finite())
    }

    /// The value, unless the computer was busy.
    pub fn of_idle(self, m: &Measurement) -> Option<f64> {
        if m.under_load { None } else { self.of(m) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{MONDAY, check};

    #[test]
    fn hiding_checks_under_load_keeps_the_idle_ones() {
        let hide = Filter {
            hide_under_load: true,
            ..Filter::default()
        };
        let mut m = check(MONDAY, Some(1.0));
        assert!(hide.matches(&m));
        m.under_load = true;
        assert!(!hide.matches(&m));
    }

    // REQ-013
    #[test]
    fn the_answer_for_a_day_also_knows_the_hidden_checks_under_load() {
        let hide = Filter {
            from_ms: Some(MONDAY),
            isp: Some("Net".into()),
            hide_under_load: true,
            ..Filter::default()
        };
        let want = Filter {
            isp: Some("Net".into()),
            ..Filter::default()
        };
        assert_eq!(hide.for_day_report(), want);
    }

    #[test]
    fn each_field_of_the_connection_picks_one_by_itself() {
        let text = || Some("a".to_string());
        let picks: [fn(&mut Filter, Option<String>); 6] = [
            |f, _| f.conn_type = Some(ConnType::Wifi),
            |f, a| f.isp = a,
            |f, a| f.network = a,
            |f, _| f.wifi_band = Some(Band::Ghz5),
            |f, a| f.access_point = a,
            |f, a| f.hostname = a,
        ];
        for (i, set) in picks.iter().enumerate() {
            let mut f = Filter::default();
            set(&mut f, text());
            assert!(f.picks_connection(), "field {i}: {f:?}");
        }
        // A test server is no connection.
        let f = Filter {
            download_server: text(),
            upload_server: text(),
            ..Filter::default()
        };
        assert!(!f.picks_connection());
    }
}
