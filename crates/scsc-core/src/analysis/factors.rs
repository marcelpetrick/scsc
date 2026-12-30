// SPDX-License-Identifier: GPL-3.0-or-later
//! What goes together with jitter? This finds connections, not causes.

use std::collections::BTreeMap;

use super::buckets::{hour_of_day, local_day};
use super::stats::ranks;
use super::{Band, Metric, chi_square_tail, kruskal_wallis, median};
use crate::{ConnType, Measurement};

const MIN_PER_GROUP: usize = 10;
/// Highest accepted chance after the correction for many comparisons.
const CHANCE: f64 = 0.05;
/// With many checks even tiny connections are certain; these are not worth showing.
const WEAK: f64 = 0.15;
/// The side with more jitter must have this many times more; else the sentence would name two
/// equal numbers, or even contradict itself.
const SIZEABLE: f64 = 1.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Factor {
    Signal,
    Retries,
    ChannelBusy,
    LinkSpeed,
    Cpu,
    CpuWait,
    MemoryWait,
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
    const ALL: [Self; 18] = [
        Self::Signal,
        Self::Retries,
        Self::ChannelBusy,
        Self::LinkSpeed,
        Self::Cpu,
        Self::CpuWait,
        Self::MemoryWait,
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
            Self::CpuWait => "Waiting for a processor",
            Self::MemoryWait => "Waiting for memory",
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
            Self::CpuWait => m.cpu_wait_pct,
            Self::MemoryWait => m.mem_wait_pct,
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
    /// A stronger factor that splits the checks in nearly the same way, such as the band and
    /// the access point: the data cannot tell which of them counts.
    pub mirrors: Option<Factor>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FactorReport {
    /// Strongest first, only clear ones.
    pub found: Vec<FactorResult>,
    /// How many factors had enough different checks to look at.
    pub tested: usize,
}

/// A factor with the side of each check: true for more jitter, `None` for neither side.
struct Candidate {
    result: FactorResult,
    sides: Vec<Option<bool>>,
}

pub fn jitter_factors(checks: &[&Measurement]) -> FactorReport {
    let mut all: Vec<Candidate> = Factor::ALL
        .into_iter()
        .filter_map(|f| numbers(f, checks).or_else(|| groups(f, checks)))
        .collect();
    let tested = all.len();
    let chances: Vec<f64> = all.iter().map(|c| c.result.chance).collect();
    for (candidate, chance) in all.iter_mut().zip(holm(&chances)) {
        candidate.result.chance = chance;
    }
    all.retain(|c| {
        let r = &c.result;
        r.chance < CHANCE && r.strength >= WEAK && r.worse.median_ms > r.better.median_ms * SIZEABLE
    });
    all.sort_by(|a, b| b.result.strength.total_cmp(&a.result.strength));
    for i in 1..all.len() {
        let (before, rest) = all.split_at_mut(i);
        let own = &mut rest[0];
        let leader = before
            .iter()
            .find(|c| c.result.mirrors.is_none() && same_split(&c.sides, &own.sides));
        own.result.mirrors = leader.map(|c| c.result.factor);
    }
    FactorReport {
        found: all.into_iter().map(|c| c.result).collect(),
        tested,
    }
}

/// Whether two factors put at least nine of ten checks on the same side. Both sides must
/// have checks, or else there is nothing that could differ.
fn same_split(a: &[Option<bool>], b: &[Option<bool>]) -> bool {
    let both: Vec<(bool, bool)> = a.iter().zip(b).filter_map(|(a, b)| (*a).zip(*b)).collect();
    let agree = |side| {
        both.iter()
            .filter(|(a, b)| *a == side && *b == side)
            .count()
    };
    let on = |side| both.iter().filter(|(a, _)| *a == side).count();
    [true, false]
        .into_iter()
        .all(|side| on(side) >= MIN_PER_GROUP && agree(side) * 10 >= on(side) * 9)
}

/// The largest value of the low side and the smallest of the high side: about a third each.
/// Equal values always stay on one side. `None` when all are equal.
fn cut(sorted: &[f64]) -> Option<(f64, f64)> {
    let third = (sorted.len() / 3).max(MIN_PER_GROUP);
    let (low, high) = (
        *sorted.get(third - 1)?,
        *sorted.get(sorted.len().checked_sub(third)?)?,
    );
    if low < high {
        return Some((low, high));
    }
    // One value fills the middle. It goes to the side that leaves the other one larger.
    let below = sorted.partition_point(|v| *v < low);
    let up_to = sorted.partition_point(|v| *v <= low);
    if below > sorted.len() - up_to {
        Some((sorted[below - 1], low))
    } else {
        Some((low, *sorted.get(up_to)?))
    }
}

fn numbers(factor: Factor, checks: &[&Measurement]) -> Option<Candidate> {
    let values: Vec<Option<(f64, f64)>> = checks
        .iter()
        .map(|m| Some((factor.number(m)?, Metric::Jitter.of(m)?)))
        .collect();
    let pairs: Vec<(f64, f64)> = values.iter().flatten().copied().collect();
    if pairs.len() < 2 * MIN_PER_GROUP {
        return None;
    }
    let rho = spearman(&pairs)?;
    let chance = chi_square_tail(rho * rho * (pairs.len() - 1) as f64, 1);
    let mut sorted: Vec<f64> = pairs.iter().map(|p| p.0).collect();
    sorted.sort_unstable_by(f64::total_cmp);
    let (low_to, high_from) = cut(&sorted)?;
    let is_high = |v: f64| {
        if v <= low_to {
            Some(false)
        } else {
            (v >= high_from).then_some(true)
        }
    };
    let side = |label: &str, high: bool| {
        let part = pairs.iter().filter(|p| is_high(p.0) == Some(high));
        let jitter: Vec<f64> = part.map(|p| p.1).collect();
        let checks = jitter.len();
        Some(Side {
            label: label.to_string(),
            median_ms: median(jitter).filter(|_| checks >= MIN_PER_GROUP)?,
            checks,
        })
    };
    let nothing = low_to == 0.0 && sorted[0] == 0.0;
    let low = side(if nothing { "none" } else { "low" }, false)?;
    let high = side(if nothing { "some" } else { "high" }, true)?;
    // When the medians point the other way than the correlation, the caller drops it.
    let (worse, better) = if rho > 0.0 { (high, low) } else { (low, high) };
    let sides = values
        .iter()
        .map(|v| Some(is_high(v.as_ref()?.0)? == (rho > 0.0)));
    Some(Candidate {
        sides: sides.collect(),
        result: FactorResult {
            factor,
            strength: rho.abs(),
            chance,
            worse,
            better,
            mirrors: None,
        },
    })
}

/// One group of checks with the values that are tested.
struct Members {
    side: Side,
    values: Vec<f64>,
}

/// The two groups with the largest gap that is clear by itself: that all groups together
/// differ says nothing about two of them. The limit is divided by the number of pairs.
fn clear_pair(groups: &[Members]) -> Option<(&Side, &Side)> {
    let pairs = (groups.len() * (groups.len() - 1) / 2) as f64;
    let mut largest = SIZEABLE;
    let mut found = None;
    for a in groups {
        for b in groups {
            let times = a.side.median_ms / b.side.median_ms;
            let clear = || {
                kruskal_wallis(&[a.values.clone(), b.values.clone()])
                    .is_some_and(|(_, p)| p * pairs < CHANCE)
            };
            // The time of day is tested by its days: they must say the same as all checks.
            let agree = || median(a.values.clone()) > median(b.values.clone());
            if times > largest && agree() && clear() {
                largest = times;
                found = Some((&a.side, &b.side));
            }
        }
    }
    found
}

fn groups(factor: Factor, checks: &[&Measurement]) -> Option<Candidate> {
    let mut by_name: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
    for m in checks {
        if let (Some(name), Some(jitter)) = (factor.group(m), Metric::Jitter.of(m)) {
            by_name
                .entry(name)
                .or_default()
                .push((local_day(m), jitter));
        }
    }
    by_name.retain(|_, values| values.len() >= MIN_PER_GROUP);
    // Neighbouring hours resemble each other: one bad evening is one case, not six.
    let tested = |values: &[(i64, f64)]| -> Vec<f64> {
        let jitter = |part: &[(i64, f64)]| median(part.iter().map(|v| v.1));
        if factor == Factor::TimeOfDay {
            let days = values.chunk_by(|a, b| a.0 == b.0);
            days.filter_map(jitter).collect()
        } else {
            values.iter().map(|v| v.1).collect()
        }
    };
    let groups: Vec<Members> = by_name
        .into_iter()
        .filter_map(|(label, values)| {
            Some(Members {
                side: Side {
                    label,
                    median_ms: median(values.iter().map(|v| v.1))?,
                    checks: values.len(),
                },
                values: tested(&values),
            })
        })
        .collect();
    let values: Vec<Vec<f64>> = groups.iter().map(|g| g.values.clone()).collect();
    let count: usize = values.iter().map(Vec::len).sum();
    let (h, chance) = kruskal_wallis(&values)?;
    // For two groups this equals the size of Spearman's rho, so both kinds compare fairly.
    let strength = (h / (count - 1) as f64).sqrt().min(1.0);
    let first = &groups.first()?.side;
    // Without a clear pair both sides are the same, and the caller drops the factor.
    let (worse, better) = clear_pair(&groups).unwrap_or((first, first));
    let (worse, better) = (worse.clone(), better.clone());
    let side = |m: &&Measurement| {
        Metric::Jitter.of(m)?;
        let name = factor.group(m)?;
        if name == worse.label {
            Some(true)
        } else {
            (name == better.label).then_some(false)
        }
    };
    Some(Candidate {
        sides: checks.iter().map(side).collect(),
        result: FactorResult {
            factor,
            strength,
            chance,
            worse,
            better,
            mirrors: None,
        },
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{DAY, HOUR, MONDAY, check, refs};

    /// A check with a lot of jitter or with little.
    fn jittery(high: bool) -> Measurement {
        let mut m = check(MONDAY, None);
        m.ping_jitter_ms = Some(if high { 20.0 } else { 5.0 });
        m
    }

    fn mirrors(checks: &[Measurement]) -> Vec<(Factor, Option<Factor>)> {
        let found = jitter_factors(&refs(checks)).found;
        found.iter().map(|f| (f.factor, f.mirrors)).collect()
    }

    /// The VPN splits the checks like the power saving, and that one like the battery, but the
    /// VPN and the battery differ. Only a factor that stands for itself is named as the other
    /// one, so the VPN stays a finding of its own.
    #[test]
    fn a_factor_never_mirrors_one_that_is_a_mirror_itself() {
        let checks: Vec<Measurement> = (0..100)
            .map(|i| {
                let mut m = jittery(i < 50);
                m.on_battery = Some(i < 50);
                m.wifi_power_save = Some(i < 46);
                m.vpn_active = i < 42;
                m
            })
            .collect();
        assert_eq!(
            mirrors(&checks),
            [
                (Factor::Battery, None),
                (Factor::PowerSave, Some(Factor::Battery)),
                (Factor::Vpn, None),
            ]
        );
    }

    /// Both factors are known for ten checks only, five on each side. That they agree there is
    /// too little to call them the same.
    #[test]
    fn factors_with_few_common_checks_are_no_mirrors() {
        let checks: Vec<Measurement> = (0..70)
            .map(|i| {
                let high = i % 2 == 0;
                let mut m = jittery(high);
                m.on_battery = (i < 40).then_some(high);
                m.wifi_power_save = (i >= 30).then_some(high);
                m
            })
            .collect();
        let mut found = mirrors(&checks);
        found.sort_by_key(|(factor, _)| factor.label());
        assert_eq!(found, [(Factor::Battery, None), (Factor::PowerSave, None)]);
    }

    // REQ-010
    /// Many checks on a few bad evenings raise the median of all evenings, but most evenings
    /// were calmer than the mornings. The test counts days, so it must not name the evening.
    #[test]
    fn the_time_of_day_is_not_named_against_most_days() {
        let found = |on_workdays: f64| {
            let mut checks = Vec::new();
            for day in 0..28 {
                let mut add = |hour: i64, jitter: f64| {
                    let mut m = check(MONDAY + day * DAY + hour * HOUR, None);
                    m.ping_jitter_ms = Some(jitter + (day % 5) as f64 * 0.1);
                    checks.push(m);
                };
                add(8, 5.0);
                if day % 7 < 5 {
                    add(18, on_workdays);
                } else {
                    (18..24).for_each(|hour| add(hour, 20.0));
                }
            }
            let found = jitter_factors(&refs(&checks)).found;
            let sides = |f: FactorResult| (f.factor, f.worse.label, f.better.label);
            found.into_iter().map(sides).collect::<Vec<_>>()
        };
        assert_eq!(found(2.0), []);
        let evening = ("evening (18-24 h)".into(), "morning (6-12 h)".into());
        assert_eq!(found(15.0), [(Factor::TimeOfDay, evening.0, evening.1)]);
    }
}
