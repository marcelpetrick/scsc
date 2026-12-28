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
const DAY: i64 = 86_400_000;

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

/// How many of `now` have which hour, only hours with enough earlier checks. `None` when that
/// leaves out more than a fifth: the rest would not stand for the whole.
fn comparable(now: &[AtHour], earlier: &[usize; 24]) -> Option<[usize; 24]> {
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
    (used >= MIN_CHECKS && used * 5 >= now.len() * 4 && around >= MIN_EARLIER).then_some(hours)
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
    let weights = weights(&comparable(now, &earlier)?, &earlier);
    let sum: f64 = before.iter().map(|(h, v)| weights[h % 24] * v).sum();
    let all: f64 = before.iter().map(|(h, _)| weights[h % 24]).sum();
    Some(sum / all)
}

impl Hours {
    /// `None` when there are too few earlier checks at these hours.
    pub fn of(now: &[AtHour], before: &[AtHour]) -> Option<Self> {
        let earlier = count(before);
        let used = comparable(now, &earlier)?;
        Some(Self { used, earlier })
    }

    pub fn medians(&self, now: &[AtHour], before: &[AtHour]) -> Option<Matched> {
        let weights = weights(&self.used, &self.earlier);
        let used = now.iter().filter(|(h, _)| self.used[h % 24] > 0);
        Some(Matched {
            now: Spread::of(used.map(|(_, v)| *v))?,
            usual: weighted_median(before.iter().map(|(h, v)| (*v, weights[h % 24])))?,
        })
    }

    /// Is the difference more than chance, for the checks and also for whole days? The times
    /// say which checks belong to the same day. `None` with too few earlier days.
    pub fn differ(&self, now: (&[i64], &[AtHour]), before: (&[i64], &[AtHour])) -> Option<bool> {
        /// Highest accepted chance that two times that are alike look this different.
        const CHANCE: f64 = 0.01;
        let windows = windows(before.1);
        let days = |(times, values): (&[i64], &[AtHour])| by_day(times, values, &windows);
        let earlier = days(before);
        if earlier.len() < MIN_EARLIER_DAYS {
            return None;
        }
        Some(days_moved(&days(now), &earlier)? && self.chance(now.1, &windows) < CHANCE)
    }

    /// The rank test of Mann and Whitney, with each value ranked only among the earlier values
    /// of similar hours. The variance takes into account that neighbours share earlier values;
    /// with a single hour it is the one of the usual test.
    fn chance(&self, now: &[AtHour], windows: &[Vec<f64>]) -> f64 {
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
/// is usual at its hour. The checks of a day resemble each other, so many of them are not many proofs. With
/// very few checks a day, a "day" lasts until it has enough of them.
fn by_day(times: &[i64], values: &[AtHour], windows: &[Vec<f64>]) -> Vec<f64> {
    const LEAST: usize = 3;
    let mut days: Vec<(i64, Vec<f64>)> = Vec::new();
    for (time, (hour, v)) in times.iter().zip(values) {
        let usual = percentile(&windows[hour % 24], 0.5).filter(|u| *u > 0.0);
        let Some(usual) = usual else { continue };
        match days.last_mut() {
            Some((start, day)) if time - *start < DAY || day.len() < LEAST => day.push(v / usual),
            _ => days.push((*time, vec![v / usual])),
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

    /// With one check a day, a single check would be a weak proof for its day. Three of them
    /// count as one day, and a rest of fewer than three is left out.
    #[test]
    fn a_day_with_few_checks_lasts_until_it_has_enough() {
        let times: Vec<i64> = (0..8).map(|day| day * DAY).collect();
        let speeds = [100.0, 100.0, 100.0, 50.0, 50.0, 50.0, 10.0, 10.0];
        let values: Vec<AtHour> = speeds.map(|v| (8, v)).to_vec();
        let days = by_day(&times, &values, &windows(&[(8, 100.0)]));
        assert_eq!(days, [0.0, 0.5_f64.ln()]);
    }
}
