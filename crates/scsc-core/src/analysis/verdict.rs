// SPDX-License-Identifier: GPL-3.0-or-later
//! Was the speed slower or not?

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::buckets::{hour_of_day, local_day};
use super::connection::by_connection;
use super::hours::{AtHour, usual_mean};
use super::stats::ranks;
use super::{Connection, Metric, References, Spread, chi_square_tail, like_with_like, median};
use crate::{Measurement, Phase};

/// Below this many checks there is no verdict.
pub const MIN_CHECKS: usize = 5;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// How far back "usual" looks.
const USUAL_DAYS: i64 = 30;
/// Below this share of the usual speed the text says "a little slower".
const NEARLY_USUAL: f64 = 0.9;
/// Highest accepted chance that two times that are alike look this different.
const CHANCE: f64 = 0.01;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub contract_down_mbps: Option<f64>,
    pub contract_up_mbps: Option<f64>,
    /// Where the contracted speeds count. The line at home says nothing about a mobile network.
    pub contract_for: Vec<Connection>,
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
            contract_for: Vec::new(),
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

    /// The contracted speed as it was entered.
    pub fn contract_mbps(&self, phase: Phase) -> Option<f64> {
        let mbps = match phase {
            Phase::Download => self.contract_down_mbps,
            Phase::Upload => self.contract_up_mbps,
        };
        mbps.filter(|v| v.is_finite() && *v > 0.0)
    }

    /// The contracted speed, if it counts for this connection.
    pub fn contract(&self, phase: Phase, connection: &Connection) -> Option<f64> {
        self.contract_mbps(phase)
            .filter(|_| self.contract_for.contains(connection))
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

/// `None` if the speed was not measured, the computer was busy, or there is nothing to compare
/// with.
pub fn is_slow(m: &Measurement, phase: Phase, usual: &References, set: &Settings) -> Option<bool> {
    let mbps = Metric::speed(phase).of_idle(m)?;
    Some(usual.base(m)?.is_slow(mbps, set))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Share {
    pub judged: usize,
    pub slow: usize,
}

impl Share {
    /// `None` below `MIN_CHECKS`.
    pub fn percent(&self) -> Option<f64> {
        (self.judged >= MIN_CHECKS).then_some(self.slow as f64 * 100.0 / self.judged as f64)
    }
}

/// Local hour of each judged check, and 1 for a slow one.
fn judged(
    checks: &[&Measurement],
    phase: Phase,
    usual: &References,
    set: &Settings,
) -> Vec<AtHour> {
    let judge = |m: &&Measurement| {
        let slow = is_slow(m, phase, usual, set)?;
        Some((hour_of_day(m), f64::from(u8::from(slow))))
    };
    checks.iter().filter_map(judge).collect()
}

/// A part of the day that is slower than the rest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlowHours {
    /// Local hours, 0 to 23; the end is not included.
    pub from: usize,
    pub to: usize,
    /// Median share of the median of the same day that the checks reached.
    pub share: f64,
}

/// The three hours in a row that are the slowest, if they are clearly slower than the rest of
/// the day. A single hour has too few checks in a week to tell it from chance. Each check is
/// compared with the same day on the same connection: a slow week with checks only in the
/// morning would else make the morning slow.
fn slowest_hours(checks: &[&Measurement], phase: Phase) -> Option<SlowHours> {
    const LENGTH: usize = 3;
    /// Two slow evenings are no habit.
    const DAYS: usize = 3;
    let (mut hours, mut days, mut shares) = (Vec::new(), Vec::new(), Vec::new());
    for mut group in by_connection(checks, Metric::speed(phase)) {
        group.sort_by_key(|(m, _)| local_day(m));
        for day in group.chunk_by(|a, b| local_day(a.0) == local_day(b.0)) {
            let usual = median(day.iter().map(|(_, v)| *v)).filter(|v| *v > 0.0);
            let Some(usual) = usual.filter(|_| day.len() >= MIN_CHECKS) else {
                continue;
            };
            for (m, v) in day {
                hours.push(hour_of_day(m));
                days.push(local_day(m));
                shares.push(v / usual);
            }
        }
    }
    let (ranks, ties) = ranks(&shares);
    let n = shares.len() as f64;
    let clearly_slower = |from: usize| {
        let own: Vec<usize> = (0..shares.len())
            .filter(|i| (hours[*i] + 24 - from) % 24 < LENGTH)
            .collect();
        let seen: BTreeSet<i64> = own.iter().map(|i| days[*i]).collect();
        let share = median(own.iter().map(|i| shares[*i]))?;
        // The rank test of Mann and Whitney against the rest of the day.
        let size = own.len() as f64;
        let gap = own.iter().map(|i| ranks[*i]).sum::<f64>() - size * (n + 1.0) / 2.0;
        let variance = size * (n - size) / 12.0 * (n + 1.0 - ties / (n * (n - 1.0)));
        // Every start is tested, so the limit for one is divided by their number.
        let chance = chi_square_tail(gap * gap / variance, 1) * 24.0;
        let clear = variance > 0.0 && gap < 0.0 && chance < CHANCE;
        let hours = SlowHours {
            from,
            to: (from + LENGTH) % 24,
            share,
        };
        (share < NEARLY_USUAL && clear && seen.len() >= DAYS).then_some((hours, gap / size))
    };
    let slow = (0..24).filter_map(clearly_slower);
    // Between equal medians the lower ranks decide.
    slow.min_by(|(a, low_a), (b, low_b)| (a.share.total_cmp(&b.share)).then(low_a.total_cmp(low_b)))
        .map(|(hours, _)| hours)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlowPeriod {
    pub from_ms: i64,
    pub to_ms: i64,
    pub checks: usize,
}

/// Slow checks in a row that are more than chance. Even when nothing is wrong, up to one check
/// in ten may be slow, and among many checks some of them are neighbours.
fn long_run(judged: usize) -> usize {
    const SLOW_BY_CHANCE: f64 = 0.1;
    const RARE: f64 = 0.05;
    let run = (RARE / judged.max(1) as f64).ln() / SLOW_BY_CHANCE.ln();
    run.ceil().max(2.0) as usize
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
    let mut judged = 0;
    for m in checks {
        let Some(slow) = is_slow(m, phase, usual, set) else {
            continue;
        };
        judged += 1;
        if !slow {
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
    let long = long_run(judged);
    runs.into_iter()
        .filter(|r| r.checks >= long)
        .max_by_key(|r| r.to_ms - r.from_ms)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhaseSummary {
    pub usual: References,
    /// Checks with a speed that counts.
    pub measured: usize,
    pub share: Share,
    /// Percent of the earlier checks at these hours that were slow.
    pub usually_slow_pct: Option<f64>,
    pub slowest_hours: Option<SlowHours>,
    pub longest_slow: Option<SlowPeriod>,
}

/// `earlier`: the checks before the chosen time, or `None` when `checks` are all there are.
pub fn summarize(
    checks: &[&Measurement],
    earlier: Option<&[&Measurement]>,
    phase: Phase,
    set: &Settings,
) -> PhaseSummary {
    let usual = References::of(checks, earlier, phase, set);
    let now = judged(checks, phase, &usual, set);
    let before = judged(earlier.unwrap_or_default(), phase, &usual, set);
    let metric = Metric::speed(phase);
    PhaseSummary {
        measured: checks.iter().filter_map(|m| metric.of_idle(m)).count(),
        share: Share {
            judged: now.len(),
            slow: now.iter().filter(|(_, slow)| *slow > 0.0).count(),
        },
        usually_slow_pct: usual_mean(&now, &before).map(|share| share * 100.0),
        slowest_hours: slowest_hours(checks, phase),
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
    /// Far from the usual speed, but the checks scatter so much that this can be chance.
    Unclear,
}

impl Trend {
    /// `clear`: more than chance.
    pub fn of(mbps: f64, base: f64, clear: bool, set: &Settings) -> Self {
        let slow = set.slow_share();
        let trend = if mbps < base * slow {
            Self::Slower
        } else if mbps < base * NEARLY_USUAL {
            Self::ABitSlower
        } else if mbps > base * (2.0 - slow).max(1.0 / NEARLY_USUAL) {
            Self::Faster
        } else {
            Self::Same
        };
        if clear || trend == Self::Same {
            trend
        } else {
            Self::Unclear
        }
    }
}

/// The 24 hours up to a point in time on the most used connection, against its contract, or
/// else against similar hours of the 30 days before.
#[derive(Debug, Clone, PartialEq)]
pub struct LastDay {
    pub recent: Spread,
    pub base: Reference,
    pub trend: Trend,
    pub connection: Connection,
}

/// Do most checks lie on one side of a fixed speed? The sign test: like throwing a coin.
fn on_one_side(values: &[f64], mbps: f64) -> bool {
    /// Both sides are counted, so one side has half of it.
    const CHANCE: f64 = 0.1;
    let half = values.len() as f64 / 2.0;
    let below = values.iter().filter(|v| **v < mbps).count() as f64;
    let steps = ((below - half).abs() - 0.5).max(0.0);
    chi_square_tail(steps * steps / (half / 2.0), 1) < CHANCE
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
    let main = by_connection(&last, metric).into_iter().next()?;
    let connection = Connection::of(main.first()?.0);
    let (recent, base, clear) = if let Some(mbps) = set.contract(phase, &connection) {
        let speeds: Vec<f64> = main.iter().map(|(_, v)| *v).collect();
        let clear = on_one_side(&speeds, mbps);
        let recent = Spread::of(speeds).filter(|s| s.count >= MIN_CHECKS)?;
        let kind = ReferenceKind::Contract;
        (recent, Reference { mbps, kind }, clear)
    } else {
        let earlier = between(start - USUAL_DAYS * DAY, start);
        let pair = like_with_like(&last, &earlier, metric)?.matched;
        let (mbps, kind) = (pair.usual, ReferenceKind::Median);
        (pair.now, Reference { mbps, kind }, pair.chance < CHANCE)
    };
    Some(LastDay {
        recent,
        trend: Trend::of(recent.median, base.mbps, clear, set),
        base,
        connection,
    })
}

/// Start of the time that says what is usual before a chosen time: at least 30 days, because
/// a single day says little, and not shorter than the chosen time.
pub fn earlier_from(from_ms: i64, to_ms: i64) -> i64 {
    from_ms - (to_ms - from_ms).max(USUAL_DAYS * DAY)
}

/// A clear change: large enough to matter and more than chance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Same,
    /// Percent.
    Clear(f64),
    /// Sizeable, but it can be chance.
    Unclear,
}

/// Against similar hours of the earlier checks on the same connection. `least`: smaller steps
/// do not matter, whatever they are in percent.
pub fn change(
    now: &[&Measurement],
    earlier: &[&Measurement],
    metric: Metric,
    least: f64,
) -> Option<Change> {
    const SIZEABLE_PCT: f64 = 10.0;
    let pair = like_with_like(now, earlier, metric)?.matched;
    let pct = super::change_pct(pair.now.median, pair.usual)?;
    let step = (pair.now.median - pair.usual).abs();
    Some(if pct.abs() < SIZEABLE_PCT || step < least {
        Change::Same
    } else if pair.chance < CHANCE {
        Change::Clear(pct)
    } else {
        Change::Unclear
    })
}
