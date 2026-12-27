// SPDX-License-Identifier: GPL-3.0-or-later
//! What goes together with jitter? This finds connections, not causes.

use std::collections::BTreeMap;

use super::buckets::hour_of_day;
use super::stats::ranks;
use super::{Band, Metric, chi_square_tail, kruskal_wallis, median};
use crate::{ConnType, Measurement};

const MIN_PER_GROUP: usize = 10;
/// Highest accepted chance after the correction for many comparisons.
const CHANCE: f64 = 0.05;
/// With many checks even tiny connections are certain; these are not worth showing.
const WEAK: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Factor {
    Signal,
    Retries,
    ChannelBusy,
    LinkSpeed,
    Cpu,
    BackgroundDown,
    BackgroundUp,
    ConnType,
    Band,
    AccessPoint,
    PowerSave,
    Battery,
    Vpn,
    TimeOfDay,
    IpVersion,
    Server,
}

fn on_off(value: bool) -> String {
    if value { "on" } else { "off" }.to_string()
}

fn time_of_day(m: &Measurement) -> &'static str {
    match hour_of_day(m) {
        0..6 => "night (0-6 h)",
        6..12 => "morning (6-12 h)",
        12..18 => "afternoon (12-18 h)",
        _ => "evening (18-24 h)",
    }
}

fn conn_name(c: ConnType) -> &'static str {
    match c {
        ConnType::Wifi => "wifi",
        ConnType::Ethernet => "cable",
        ConnType::Cellular => "mobile",
        ConnType::Vpn => "VPN",
        ConnType::Other | ConnType::None => "other",
    }
}

impl Factor {
    const ALL: [Self; 16] = [
        Self::Signal,
        Self::Retries,
        Self::ChannelBusy,
        Self::LinkSpeed,
        Self::Cpu,
        Self::BackgroundDown,
        Self::BackgroundUp,
        Self::ConnType,
        Self::Band,
        Self::AccessPoint,
        Self::PowerSave,
        Self::Battery,
        Self::Vpn,
        Self::TimeOfDay,
        Self::IpVersion,
        Self::Server,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Signal => "Wifi signal",
            Self::Retries => "Repeated wifi frames",
            Self::ChannelBusy => "Busy wifi channel",
            Self::LinkSpeed => "Link rate to the router",
            Self::Cpu => "Processor use",
            Self::BackgroundDown => "Other downloads",
            Self::BackgroundUp => "Other uploads",
            Self::ConnType => "Connection type",
            Self::Band => "Wifi band",
            Self::AccessPoint => "Access point",
            Self::PowerSave => "Wifi power saving",
            Self::Battery => "Running on battery",
            Self::Vpn => "VPN",
            Self::TimeOfDay => "Time of day",
            Self::IpVersion => "IP version",
            Self::Server => "Test server",
        }
    }

    fn number(self, m: &Measurement) -> Option<f64> {
        match self {
            Self::Signal => m.wifi_signal_dbm,
            Self::Retries => m.wifi_retry_pct,
            Self::ChannelBusy => m.wifi_channel_busy_pct,
            Self::LinkSpeed => m.link_speed_mbps,
            Self::Cpu => m.cpu_pct,
            Self::BackgroundDown => m.background_rx_mbps,
            Self::BackgroundUp => m.background_tx_mbps,
            _ => None,
        }
        .filter(|v| v.is_finite())
    }

    fn group(self, m: &Measurement) -> Option<String> {
        match self {
            Self::ConnType => Some(conn_name(m.conn_type).to_string()),
            Self::Band => m
                .wifi_freq_mhz
                .and_then(Band::of)
                .map(|b| b.label().to_string()),
            Self::AccessPoint => m.wifi_ap.clone(),
            Self::PowerSave => m.wifi_power_save.map(on_off),
            Self::Battery => m
                .on_battery
                .map(|b| if b { "battery" } else { "mains" }.to_string()),
            Self::Vpn => Some(on_off(m.vpn_active)),
            Self::TimeOfDay => Some(time_of_day(m).to_string()),
            Self::IpVersion => m.ip_version.map(|v| format!("IPv{v}")),
            Self::Server => m.ping_target.clone(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    pub label: String,
    pub median_ms: f64,
    pub checks: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FactorResult {
    pub factor: Factor,
    /// 0 (no connection) to 1. The same scale for numbers and groups.
    pub strength: f64,
    /// Chance of such a connection by accident, corrected for the number of comparisons.
    pub chance: f64,
    /// Groups with the most and the least jitter. For numbers the "low" and "high" third.
    pub worse: Side,
    pub better: Side,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FactorReport {
    /// Strongest first, only clear ones.
    pub found: Vec<FactorResult>,
    /// How many factors had enough different checks to look at.
    pub tested: usize,
}

pub fn jitter_factors(checks: &[&Measurement]) -> FactorReport {
    let mut results: Vec<FactorResult> = Factor::ALL
        .into_iter()
        .filter_map(|f| numbers(f, checks).or_else(|| groups(f, checks)))
        .collect();
    let tested = results.len();
    let chances: Vec<f64> = results.iter().map(|r| r.chance).collect();
    for (result, chance) in results.iter_mut().zip(holm(&chances)) {
        result.chance = chance;
    }
    results.retain(|r| r.chance < CHANCE && r.strength >= WEAK);
    results.sort_by(|a, b| b.strength.total_cmp(&a.strength));
    FactorReport {
        found: results,
        tested,
    }
}

fn numbers(factor: Factor, checks: &[&Measurement]) -> Option<FactorResult> {
    let mut pairs: Vec<(f64, f64)> = checks
        .iter()
        .filter_map(|m| Some((factor.number(m)?, Metric::Jitter.of(m)?)))
        .collect();
    if pairs.len() < 2 * MIN_PER_GROUP {
        return None;
    }
    let rho = spearman(&pairs)?;
    let chance = chi_square_tail(rho * rho * (pairs.len() - 1) as f64, 1);
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let third = (pairs.len() / 3).max(MIN_PER_GROUP);
    let side = |label: &str, part: &[(f64, f64)]| {
        let median_ms = median(part.iter().map(|p| p.1))?;
        Some(Side {
            label: label.to_string(),
            median_ms,
            checks: part.len(),
        })
    };
    let low = side("low", &pairs[..third])?;
    let high = side("high", &pairs[pairs.len() - third..])?;
    let (worse, better) = if rho > 0.0 { (high, low) } else { (low, high) };
    Some(FactorResult {
        factor,
        strength: rho.abs(),
        chance,
        worse,
        better,
    })
}

fn groups(factor: Factor, checks: &[&Measurement]) -> Option<FactorResult> {
    let mut by_name: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for m in checks {
        if let (Some(name), Some(jitter)) = (factor.group(m), Metric::Jitter.of(m)) {
            by_name.entry(name).or_default().push(jitter);
        }
    }
    by_name.retain(|_, values| values.len() >= MIN_PER_GROUP);
    let mut sides: Vec<Side> = by_name
        .iter()
        .filter_map(|(name, values)| {
            let median_ms = median(values.iter().copied())?;
            Some(Side {
                label: name.clone(),
                median_ms,
                checks: values.len(),
            })
        })
        .collect();
    let values: Vec<Vec<f64>> = by_name.into_values().collect();
    let count: usize = values.iter().map(Vec::len).sum();
    let (h, chance) = kruskal_wallis(&values)?;
    // For two groups this equals the size of Spearman's rho, so both kinds compare fairly.
    let strength = (h / (count - 1) as f64).sqrt().min(1.0);
    sides.sort_by(|a, b| a.median_ms.total_cmp(&b.median_ms));
    let better = sides.first()?.clone();
    let worse = sides.last()?.clone();
    Some(FactorResult {
        factor,
        strength,
        chance,
        worse,
        better,
    })
}

/// Rank correlation, -1 to 1. `None` if one side never changes.
pub fn spearman(pairs: &[(f64, f64)]) -> Option<f64> {
    let (a, _) = ranks(&pairs.iter().map(|p| p.0).collect::<Vec<_>>());
    let (b, _) = ranks(&pairs.iter().map(|p| p.1).collect::<Vec<_>>());
    let middle = (pairs.len() as f64 + 1.0) / 2.0;
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(&b) {
        ab += (x - middle) * (y - middle);
        aa += (x - middle).powi(2);
        bb += (y - middle).powi(2);
    }
    (aa > 0.0 && bb > 0.0).then(|| (ab / (aa * bb).sqrt()).clamp(-1.0, 1.0))
}

/// Holm's correction: among many comparisons some look clear by accident.
pub fn holm(chances: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..chances.len()).collect();
    order.sort_unstable_by(|a, b| chances[*a].total_cmp(&chances[*b]));
    let mut adjusted = vec![0.0; chances.len()];
    let mut highest: f64 = 0.0;
    for (done, i) in order.into_iter().enumerate() {
        highest = highest
            .max(chances[i] * (chances.len() - done) as f64)
            .min(1.0);
        adjusted[i] = highest;
    }
    adjusted
}
