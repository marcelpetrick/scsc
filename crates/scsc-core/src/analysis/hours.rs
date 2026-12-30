// SPDX-License-Identifier: GPL-3.0-or-later
//! Compares two times by similar hours of the day. The collector may have run only on some
//! evenings, and evenings are often slower: all hours together would then show a change that
//! is none.

use super::stats::days_moved;
use super::{MIN_CHECKS, Spread, chi_square_tail, median, percentile, weighted_median};

/// Fewer earlier checks say too little about what is usual.
pub const MIN_EARLIER: usize = 10;
/// Earlier checks that each hour needs, one hour more or less included.
const MIN_PER_HOUR: usize = 3;

/// Fewer earlier days cannot tell how much days differ anyway.
pub const MIN_EARLIER_DAYS: usize = 3;

/// What a comparison needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Checks that count.
    Checks,
    /// The name of the provider, or of the wifi.
    Provider,
    /// Any check from before.
    Earlier,
    /// Earlier checks with the best known one of the servers that are in use now.
    Server,
    /// Checks with a server that has enough earlier ones.
    KnownServers,
    /// Checks at hours of the day that have enough earlier ones.
    KnownHours,
    /// Earlier checks at the hours of the checks.
    SimilarHours,
    /// Earlier days with enough checks.
    Days,
}

/// A condition of a comparison that is not met: what is there, and the least that is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Missing {
    pub need: Need,
    pub have: usize,
    pub least: usize,
}

impl Missing {
    /// `None` when the condition is met.
    pub(super) fn below(need: Need, have: usize, least: usize) -> Option<Self> {
        (have < least).then_some(Self { need, have, least })
    }
}

/// Local hour of a check and its value.
pub(super) type AtHour = (usize, f64);

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Matched {
    pub now: Spread,
    /// Median of the earlier checks, each counted as often as its hour is in `now`.
    pub usual: f64,
}

/// Both times with the hours that can be compared.
pub(super) struct Hours {
    used: [usize; 24],
    earlier: [usize; 24],
    /// See `windows` and `by_day`, both of the earlier values.
    windows: Vec<Vec<f64>>,
    days: Vec<f64>,
}

fn near(hour: usize) -> [usize; 3] {
    [(hour + 23) % 24, hour % 24, (hour + 1) % 24]
}

fn count(values: &[AtHour]) -> [usize; 24] {
    let mut counts = [0; 24];
    for (hour, _) in values {
        counts[hour % 24] += 1;
    }
    counts
}

/// How many of `now` have which hour, only hours with enough earlier checks. `Err` when that
/// leaves out more than a fifth: the rest would not stand for the whole.
fn comparable(now: &[AtHour], earlier: &[usize; 24]) -> Result<[usize; 24], Missing> {
    let mut hours = count(now);
    for (hour, n) in hours.iter_mut().enumerate() {
        if near(hour).iter().map(|h| earlier[*h]).sum::<usize>() < MIN_PER_HOUR {
            *n = 0;
        }
    }
    let used: usize = hours.iter().sum();
    let around: usize = (0..24)
        .filter(|h| near(*h).iter().any(|k| hours[*k] > 0))
        .map(|h| earlier[h])
        .sum();
    let least = (now.len() * 4).div_ceil(5).max(MIN_CHECKS);
    let missing = Missing::below(Need::KnownHours, used, least)
        .or_else(|| Missing::below(Need::SimilarHours, around, MIN_EARLIER));
    missing.map_or(Ok(hours), Err)
}

/// Weight of an earlier check at each hour, so that together they have the hours of `now`.
fn weights(now: &[usize; 24], earlier: &[usize; 24]) -> [f64; 24] {
    let mut weights = [0.0; 24];
    for (hour, n) in now.iter().enumerate().filter(|(_, n)| **n > 0) {
        let there: usize = near(hour).iter().map(|h| earlier[*h]).sum();
        for h in near(hour) {
            weights[h] += *n as f64 / there as f64;
        }
    }
    weights
}

/// Mean of the earlier values at the hours of `now`.
pub(super) fn usual_mean(now: &[AtHour], before: &[AtHour]) -> Option<f64> {
    let earlier = count(before);
    let weights = weights(&comparable(now, &earlier).ok()?, &earlier);
    let sum: f64 = before.iter().map(|(h, v)| weights[h % 24] * v).sum();
    let all: f64 = before.iter().map(|(h, _)| weights[h % 24]).sum();
    Some(sum / all)
}

impl Hours {
    /// `before` starts with the local day of each check. `Err` when there are too few earlier
    /// checks at these hours, or too few earlier days.
    pub fn of(now: &[AtHour], before: (&[i64], &[AtHour])) -> Result<Self, Vec<Missing>> {
        let earlier = count(before.1);
        let windows = windows(before.1);
        let days = by_day(before.0, before.1, &windows);
        let few_days = Missing::below(Need::Days, days.len(), MIN_EARLIER_DAYS);
        match (comparable(now, &earlier), few_days) {
            (Ok(used), None) => Ok(Self {
                used,
                earlier,
                windows,
                days,
            }),
            (used, few) => Err(used.err().into_iter().chain(few).collect()),
        }
    }

    pub fn medians(&self, now: &[AtHour], before: &[AtHour]) -> Option<Matched> {
        let weights = weights(&self.used, &self.earlier);
        let used = now.iter().filter(|(h, _)| self.used[h % 24] > 0);
        Some(Matched {
            now: Spread::of(used.map(|(_, v)| *v))?,
            usual: weighted_median(before.iter().map(|(h, v)| (*v, weights[h % 24])))?,
        })
    }

    /// Is the difference more than chance, for the checks and also for whole days? `days` are
    /// the local days of the checks.
    pub fn differ(&self, days: &[i64], now: &[AtHour]) -> Option<bool> {
        /// Highest accepted chance that two times that are alike look this different.
        const CHANCE: f64 = 0.01;
        let days = by_day(days, now, &self.windows);
        Some(days_moved(&days, &self.days)? && self.chance(now) < CHANCE)
    }

    /// The rank test of Mann and Whitney, with each value ranked only among the earlier values
    /// of similar hours. The variance takes into account that neighbours share earlier values;
    /// with a single hour it is the one of the usual test.
    fn chance(&self, now: &[AtHour]) -> f64 {
        let windows = &self.windows;
        let hours = || self.used.iter().enumerate().filter(|(_, n)| **n > 0);
        let mut sum = 0.0;
        for (hour, v) in now.iter().filter(|(h, _)| self.used[h % 24] > 0) {
            let window = &windows[hour % 24];
            let below = window.partition_point(|w| w < v);
            let equal = window.partition_point(|w| w <= v) - below;
            sum += (below as f64 + equal as f64 / 2.0) / window.len() as f64 - 0.5;
        }
        let mut variance = 0.0;
        for (a, na) in hours() {
            let size = windows[a].len() as f64;
            variance += *na as f64 * (1.0 + 1.0 / size) / 12.0;
            for (b, nb) in hours() {
                let shared = near(a).into_iter().filter(|h| near(b).contains(h));
                let shared: usize = shared.map(|h| self.earlier[h]).sum();
                variance += (na * nb * shared) as f64 / (12.0 * size * windows[b].len() as f64);
            }
        }
        chi_square_tail(sum * sum / variance, 1)
    }
}

/// The sorted earlier values of similar hours, for each hour.
fn windows(before: &[AtHour]) -> Vec<Vec<f64>> {
    let window = |hour| {
        let inside = before
            .iter()
            .filter(|(h, _)| near(hour).contains(&(h % 24)));
        let mut window: Vec<f64> = inside.map(|(_, v)| *v).collect();
        window.sort_unstable_by(f64::total_cmp);
        window
    };
    (0..24).map(window).collect()
}

/// One value for each day: the logarithm of the median of its checks, each as a share of what
/// is usual at its hour. The checks of a day resemble each other, so many of them are not many
/// proofs. A day is a local calendar day: with 24 hours from its first check, evenings that start
/// earlier or later would slip from one day into the other. With very few checks a day, a "day"
/// lasts until it has enough of them.
fn by_day(local_days: &[i64], values: &[AtHour], windows: &[Vec<f64>]) -> Vec<f64> {
    const LEAST: usize = 3;
    let mut days: Vec<(i64, Vec<f64>)> = Vec::new();
    for (local_day, (hour, v)) in local_days.iter().zip(values) {
        let usual = percentile(&windows[hour % 24], 0.5).filter(|u| *u > 0.0);
        let Some(usual) = usual else { continue };
        match days.last_mut() {
            Some((last, day)) if last == local_day || day.len() < LEAST => {
                *last = *local_day;
                day.push(v / usual);
            }
            _ => days.push((*local_day, vec![v / usual])),
        }
    }
    let full = days.into_iter().filter(|(_, day)| day.len() >= LEAST);
    // A day without any speed has no logarithm; a hundredth is far enough from usual.
    full.filter_map(|(_, day)| Some(median(day)?.max(0.01).ln()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{DAY, HOUR, MONDAY, Rng, hourly, refs};
    use crate::analysis::{Settings, Trend, last_day};
    use crate::{Measurement, Phase};

    /// With one check a day, a single check would be a weak proof for its day. Three of them
    /// count as one day, and a rest of fewer than three is left out.
    #[test]
    fn a_day_with_few_checks_lasts_until_it_has_enough() {
        let times: Vec<i64> = (0..8).collect();
        let speeds = [100.0, 100.0, 100.0, 50.0, 50.0, 50.0, 10.0, 10.0];
        let values: Vec<AtHour> = speeds.map(|v| (8, v)).to_vec();
        let days = by_day(&times, &values, &windows(&[(8, 100.0)]));
        assert_eq!(days, [0.0, 0.5_f64.ln()]);
    }

    // REQ-013
    #[test]
    fn evenings_that_start_earlier_or_later_are_days_of_their_own() {
        let values = [(18, 100.0); 12];
        // Three evenings with four checks each.
        let evenings: Vec<i64> = (0..12).map(|i| i / 4).collect();
        assert_eq!(by_day(&evenings, &values, &windows(&values)), [0.0; 3]);
        // The first two checks need the next day to be enough, and that day stays whole.
        let days = by_day(&[0, 0, 1, 1, 1, 1], &values[..6], &windows(&values));
        assert_eq!(days, [0.0]);
    }

    /// Whole days differ, but no time is slower. The collector starts and stops at any hour, so
    /// the first and the last day are only parts of one.
    // REQ-013
    #[test]
    fn parts_of_days_and_evenings_are_no_finding() {
        const RUNS: usize = 480;
        let set = Settings::default();
        let mut rng = Rng(91);
        let named = |checks: &[Measurement], end: i64| {
            let day = last_day(&refs(checks), Phase::Download, &set, end);
            day.is_some_and(|d| !matches!(d.trend, Trend::Same | Trend::Unclear))
        };
        for differ in [0.1, 0.2] {
            // Hours before the last day, then evenings.
            for (hours, evenings) in [(42, 0), (60, 0), (130, 0), (0, 4), (0, 11)] {
                let mut found = 0;
                for run in 0..RUNS {
                    let first = run % 24;
                    let mut day = 0.0;
                    let mut speed = |new_day: bool| {
                        if new_day {
                            day = differ * rng.normal();
                        }
                        100.0 * (day + 0.05 * rng.normal()).exp()
                    };
                    let mut checks = Vec::new();
                    for evening in 0..evenings {
                        let late = (run * 7 + evening * 25) % 60;
                        let start = MONDAY + evening as i64 * DAY + 18 * HOUR;
                        let list: Vec<f64> = (0..5).map(|i| speed(i == 0)).collect();
                        checks.extend(hourly(start + late as i64 * 60_000, &list));
                    }
                    let mut end = MONDAY + evenings as i64 * DAY;
                    if hours > 0 {
                        let all = 0..first + hours + 24;
                        let list: Vec<f64> = all.map(|h| speed(h % 24 == 0)).collect();
                        checks = hourly(MONDAY + first as i64 * HOUR, &list[first..]);
                        end = checks[checks.len() - 1].started_at_ms;
                    }
                    found += usize::from(named(&checks, end));
                }
                // 5 % of the runs, or 10 % when days differ a lot.
                let most = if differ > 0.1 { RUNS / 10 } else { RUNS / 20 };
                assert!(found <= most, "{differ}, {hours} h, {evenings}: {found}");
            }
        }
    }
}
