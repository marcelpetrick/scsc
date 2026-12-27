// SPDX-License-Identifier: GPL-3.0-or-later
//! Was the speed slower or not?

use serde::{Deserialize, Serialize};

use super::buckets::hour_of_day;
use super::{Connection, Metric, References, Spread, like_with_like, median};
use crate::{Measurement, Phase};

/// Below this many checks there is no verdict.
pub const MIN_CHECKS: usize = 5;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// How far back "usual" looks.
const USUAL_DAYS: i64 = 30;
/// Below this share of the usual speed the text says "a little slower".
const NEARLY_USUAL: f64 = 0.9;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub contract_down_mbps: Option<f64>,
    pub contract_up_mbps: Option<f64>,
    /// Slow means below this share of the reference.
    pub slow_below: f64,
    /// Jitter above this counts as high.
    pub high_jitter_ms: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            contract_down_mbps: None,
            contract_up_mbps: None,
            slow_below: 0.7,
            high_jitter_ms: 5.0,
        }
    }
}

impl Settings {
    /// The threshold, safe against odd stored values.
    pub fn slow_share(&self) -> f64 {
        if self.slow_below.is_finite() {
            self.slow_below.clamp(0.05, 1.0)
        } else {
            0.7
        }
    }

    pub fn jitter_limit(&self) -> f64 {
        if self.high_jitter_ms.is_finite() {
            self.high_jitter_ms.clamp(0.1, 1000.0)
        } else {
            5.0
        }
    }

    pub fn contract(&self, phase: Phase) -> Option<f64> {
        let mbps = match phase {
            Phase::Download => self.contract_down_mbps,
            Phase::Upload => self.contract_up_mbps,
        };
        mbps.filter(|v| v.is_finite() && *v > 0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    Contract,
    Median,
}

/// The speed that a check is compared with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reference {
    pub mbps: f64,
    pub kind: ReferenceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speed {
    Slow,
    Normal,
    Fast,
}

/// `None` if the speed was not measured, the computer was busy, or there is nothing to compare
/// with.
pub fn judge(m: &Measurement, phase: Phase, usual: &References, set: &Settings) -> Option<Speed> {
    let mbps = Metric::speed(phase).of_idle(m)?;
    let base = usual.base(m)?;
    let slow = set.slow_share();
    Some(if mbps < base * slow {
        Speed::Slow
    } else if mbps > base * (2.0 - slow) {
        Speed::Fast
    } else {
        Speed::Normal
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Share {
    pub judged: usize,
    pub slow: usize,
}

impl Share {
    /// `None` below `MIN_CHECKS`.
    pub fn percent(&self) -> Option<f64> {
        (self.judged >= MIN_CHECKS).then(|| self.slow as f64 * 100.0 / self.judged as f64)
    }
}

pub fn share_of_slow(
    checks: &[&Measurement],
    phase: Phase,
    usual: &References,
    set: &Settings,
) -> Share {
    let mut share = Share::default();
    for speed in checks.iter().filter_map(|m| judge(m, phase, usual, set)) {
        share.judged += 1;
        share.slow += usize::from(speed == Speed::Slow);
    }
    share
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HourStat {
    /// Local hour, 0 to 23.
    pub hour: usize,
    /// Median share of the reference that the checks reached.
    pub share: f64,
}

/// Up to three hours that reach clearly less than the reference. The share is used and not the
/// speed, or else the hours at a slower place would always be the slowest.
fn slowest_hours(checks: &[&Measurement], phase: Phase, usual: &References) -> Vec<HourStat> {
    const SEEN: usize = 3;
    const SHOWN: usize = 3;
    let mut hours: [Vec<f64>; 24] = Default::default();
    for m in checks {
        let mbps = Metric::speed(phase).of_idle(m);
        if let Some((mbps, base)) = mbps.zip(usual.base(m)) {
            hours[hour_of_day(m)].push(mbps / base);
        }
    }
    let mut hours: Vec<HourStat> = hours
        .into_iter()
        .enumerate()
        .filter(|(_, shares)| shares.len() >= SEEN)
        .filter_map(|(hour, shares)| {
            Some(HourStat {
                hour,
                share: median(shares)?,
            })
        })
        .filter(|h| h.share < NEARLY_USUAL)
        .collect();
    hours.sort_by(|a, b| a.share.total_cmp(&b.share));
    hours.truncate(SHOWN);
    hours
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlowPeriod {
    pub from_ms: i64,
    pub to_ms: i64,
    pub checks: usize,
}

/// Longest run of slow checks. A normal check ends a run, and so does a long time without
/// any result, because nobody knows what the speed was then.
fn longest_slow(
    checks: &[&Measurement],
    phase: Phase,
    usual: &References,
    set: &Settings,
) -> Option<SlowPeriod> {
    const LONG_GAP: i64 = 3 * HOUR;
    let mut runs: Vec<SlowPeriod> = Vec::new();
    let mut open = false;
    for m in checks {
        let Some(speed) = judge(m, phase, usual, set) else {
            continue;
        };
        if speed != Speed::Slow {
            open = false;
            continue;
        }
        match runs.last_mut() {
            Some(run) if open && m.started_at_ms - run.to_ms <= LONG_GAP => {
                run.to_ms = m.finished_at_ms;
                run.checks += 1;
            }
            _ => runs.push(SlowPeriod {
                from_ms: m.started_at_ms,
                to_ms: m.finished_at_ms,
                checks: 1,
            }),
        }
        open = true;
    }
    // A single slow check is no period.
    runs.into_iter()
        .filter(|r| r.checks > 1)
        .max_by_key(|r| r.to_ms - r.from_ms)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhaseSummary {
    pub usual: References,
    pub share: Share,
    pub slowest_hours: Vec<HourStat>,
    pub longest_slow: Option<SlowPeriod>,
}

pub fn summarize(checks: &[&Measurement], phase: Phase, set: &Settings) -> PhaseSummary {
    let usual = References::of(checks, phase, set);
    PhaseSummary {
        share: share_of_slow(checks, phase, &usual, set),
        slowest_hours: slowest_hours(checks, phase, &usual),
        longest_slow: longest_slow(checks, phase, &usual, set),
        usual,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trend {
    Slower,
    ABitSlower,
    Same,
    Faster,
}

impl Trend {
    pub fn of(mbps: f64, base: f64, set: &Settings) -> Self {
        let slow = set.slow_share();
        if mbps < base * slow {
            Self::Slower
        } else if mbps < base * NEARLY_USUAL {
            Self::ABitSlower
        } else if mbps > base * (2.0 - slow).max(1.0 / NEARLY_USUAL) {
            Self::Faster
        } else {
            Self::Same
        }
    }
}

/// The 24 hours up to a point in time against the contract, or else against the 30 days before
/// on the same connection.
#[derive(Debug, Clone, PartialEq)]
pub struct LastDay {
    pub recent: Spread,
    pub base: Reference,
    pub trend: Trend,
    /// The connection that both sides share; `None` with a contracted speed.
    pub connection: Option<Connection>,
}

/// `None` when either side has too few checks.
pub fn last_day(
    checks: &[&Measurement],
    phase: Phase,
    set: &Settings,
    end_ms: i64,
) -> Option<LastDay> {
    let start = end_ms - DAY;
    let metric = Metric::speed(phase);
    let between = |from: i64, to: i64| -> Vec<&Measurement> {
        let inside = |m: &&&Measurement| m.started_at_ms > from && m.started_at_ms <= to;
        checks.iter().filter(inside).copied().collect()
    };
    let last = between(start, end_ms);
    let (recent, mbps, kind, connection) = if let Some(contract) = set.contract(phase) {
        let recent = Spread::of(last.iter().filter_map(|m| metric.of_idle(m)))
            .filter(|s| s.count >= MIN_CHECKS)?;
        (recent, contract, ReferenceKind::Contract, None)
    } else {
        let earlier = between(start - USUAL_DAYS * DAY, start);
        let pair = like_with_like(&last, &earlier, metric)?;
        let median = ReferenceKind::Median;
        (pair.now, pair.before.median, median, Some(pair.connection))
    };
    Some(LastDay {
        recent,
        base: Reference { mbps, kind },
        trend: Trend::of(recent.median, mbps, set),
        connection,
    })
}
