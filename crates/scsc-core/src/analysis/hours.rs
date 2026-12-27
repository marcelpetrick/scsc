// SPDX-License-Identifier: GPL-3.0-or-later
//! Compares two times by similar hours of the day. The collector may have run only on some
//! evenings, and evenings are often slower: all hours together would then show a change that
//! is none.

use super::{MIN_CHECKS, Spread, chi_square_tail, weighted_median};

/// Fewer earlier checks say too little about what is usual.
pub const MIN_EARLIER: usize = 10;
/// Earlier checks that each hour needs, one hour more or less included.
const MIN_PER_HOUR: usize = 3;

/// Local hour of a check and its value.
pub(super) type AtHour = (usize, f64);

#[derive(Debug, Clone, PartialEq)]
pub struct Matched {
    pub now: Spread,
    /// Median of the earlier checks, each counted as often as its hour is in `now`.
    pub usual: f64,
    /// Chance of such a difference between two times that are alike.
    pub chance: f64,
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

/// `None` when there are too few earlier checks at these hours.
pub(super) fn compare(now: &[AtHour], before: &[AtHour]) -> Option<Matched> {
    let earlier = count(before);
    let hours = comparable(now, &earlier)?;
    let weights = weights(&hours, &earlier);
    let used = || now.iter().filter(|(h, _)| hours[h % 24] > 0);
    Some(Matched {
        now: Spread::of(used().map(|(_, v)| *v))?,
        usual: weighted_median(before.iter().map(|(h, v)| (*v, weights[h % 24])))?,
        chance: chance(used(), &hours, before, &earlier),
    })
}

/// The rank test of Mann and Whitney, with each value ranked only among the earlier values of
/// similar hours. The variance takes into account that neighbours share earlier values; with
/// a single hour it is the one of the usual test.
fn chance<'a>(
    now: impl Iterator<Item = &'a AtHour>,
    hours: &[usize; 24],
    before: &[AtHour],
    earlier: &[usize; 24],
) -> f64 {
    let windows: Vec<Vec<f64>> = (0..24)
        .map(|hour| {
            let inside = before
                .iter()
                .filter(|(h, _)| near(hour).contains(&(h % 24)));
            let mut window: Vec<f64> = inside.map(|(_, v)| *v).collect();
            window.sort_unstable_by(f64::total_cmp);
            window
        })
        .collect();
    let mut sum = 0.0;
    for (hour, v) in now {
        let window = &windows[hour % 24];
        let below = window.partition_point(|w| w < v);
        let equal = window.partition_point(|w| w <= v) - below;
        sum += (below as f64 + equal as f64 / 2.0) / window.len() as f64 - 0.5;
    }
    let mut variance = 0.0;
    for (a, na) in hours.iter().enumerate().filter(|(_, n)| **n > 0) {
        let size = windows[a].len() as f64;
        variance += *na as f64 * (1.0 + 1.0 / size) / 12.0;
        for (b, nb) in hours.iter().enumerate().filter(|(_, n)| **n > 0) {
            let shared = near(a).into_iter().filter(|h| near(b).contains(h));
            let shared: usize = shared.map(|h| earlier[h]).sum();
            variance += (na * nb * shared) as f64 / (12.0 * size * windows[b].len() as f64);
        }
    }
    chi_square_tail(sum * sum / variance, 1)
}
