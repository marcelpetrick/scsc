// SPDX-License-Identifier: GPL-3.0-or-later
//! Order statistics and rank tests.

/// Value at the share `p` (0 to 1) of sorted values, interpolated between neighbours.
pub fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    let last = sorted.len().checked_sub(1)?;
    let at = p.clamp(0.0, 1.0) * last as f64;
    let low = at.floor() as usize;
    let high = (low + 1).min(last);
    Some(sorted[low] + (sorted[high] - sorted[low]) * (at - low as f64))
}

fn sorted(values: impl IntoIterator<Item = f64>) -> Vec<f64> {
    let mut v: Vec<f64> = values.into_iter().filter(|v| v.is_finite()).collect();
    v.sort_unstable_by(f64::total_cmp);
    v
}

pub fn median(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    percentile(&sorted(values), 0.5)
}

/// Median where some values count more than others. Between two halves of the same weight it
/// is the middle of both neighbours, as with the plain median.
pub fn weighted_median(values: impl IntoIterator<Item = (f64, f64)>) -> Option<f64> {
    let mut v: Vec<(f64, f64)> = values.into_iter().filter(|v| v.1 > 0.0).collect();
    v.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let half = v.iter().map(|(_, w)| w).sum::<f64>() / 2.0;
    let slack = half * 1e-9;
    let mut sum = 0.0;
    for (i, (value, weight)) in v.iter().enumerate() {
        sum += weight;
        if sum > half + slack {
            return Some(*value);
        }
        if sum >= half - slack {
            let next = v.get(i + 1).map_or(*value, |n| n.0);
            return Some((value + next) / 2.0);
        }
    }
    None
}

pub fn mean(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    let (mut sum, mut count) = (0.0, 0_usize);
    for v in values.into_iter().filter(|v| v.is_finite()) {
        sum += v;
        count += 1;
    }
    (count > 0).then_some(sum / count as f64)
}

/// Where the middle of a group of values is and how far most of them scatter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    pub count: usize,
    pub median: f64,
    pub p10: f64,
    pub p90: f64,
}

impl Spread {
    pub fn of(values: impl IntoIterator<Item = f64>) -> Option<Self> {
        let v = sorted(values);
        Some(Self {
            count: v.len(),
            median: percentile(&v, 0.5)?,
            p10: percentile(&v, 0.1)?,
            p90: percentile(&v, 0.9)?,
        })
    }
}

/// Ranks from 1 on; equal values share the mean of their ranks. Also gives the sum of
/// t^3 - t over all groups of t equal values, which the tests need as a correction.
pub(super) fn ranks(values: &[f64]) -> (Vec<f64>, f64) {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_unstable_by(|a, b| values[*a].total_cmp(&values[*b]));
    let mut ranks = vec![0.0; values.len()];
    let mut ties = 0.0;
    let mut done = 0;
    for same in order.chunk_by(|a, b| values[*a] == values[*b]) {
        let t = same.len() as f64;
        for i in same {
            ranks[*i] = done as f64 + (t + 1.0) / 2.0;
        }
        done += same.len();
        ties += t * t * t - t;
    }
    (ranks, ties)
}

/// Kruskal-Wallis test: do these groups come from the same distribution? Works on ranks, so
/// single extreme values do no harm. Returns the statistic and the chance of such a
/// difference among equal groups. `None` if there is nothing to compare.
pub fn kruskal_wallis(groups: &[Vec<f64>]) -> Option<(f64, f64)> {
    let all: Vec<f64> = groups.iter().flatten().copied().collect();
    let used = groups.iter().filter(|g| !g.is_empty()).count();
    let n = all.len() as f64;
    let (ranks, ties) = ranks(&all);
    let correction = 1.0 - ties / (n * n * n - n);
    if used < 2 || correction <= 0.0 {
        return None;
    }
    let mut rest = ranks.as_slice();
    let mut sum = 0.0;
    for g in groups.iter().filter(|g| !g.is_empty()) {
        let (own, after) = rest.split_at(g.len());
        rest = after;
        sum += own.iter().sum::<f64>().powi(2) / g.len() as f64;
    }
    let h = ((12.0 / (n * (n + 1.0)) * sum - 3.0 * (n + 1.0)) / correction).max(0.0);
    Some((h, chi_square_tail(h, used - 1)))
}

/// Chance that a chi-square value with `df` degrees of freedom is above `x`.
pub fn chi_square_tail(x: f64, df: usize) -> f64 {
    if x <= 0.0 || df == 0 {
        return 1.0;
    }
    // Starts at one or two degrees of freedom and adds two with each step.
    let half = x / 2.0;
    let odd = df % 2 == 1;
    let mut tail = if odd {
        erfc(half.sqrt())
    } else {
        (-half).exp()
    };
    let mut a = if odd { 0.5 } else { 1.0 };
    let mut term = if odd {
        (-half).exp() * half.sqrt() * std::f64::consts::FRAC_2_SQRT_PI
    } else {
        (-half).exp() * half
    };
    while a < df as f64 / 2.0 {
        tail += term;
        a += 1.0;
        term *= half / a;
    }
    tail.clamp(0.0, 1.0)
}

/// Chance that Student's t with `df` degrees of freedom is farther from zero than `t`.
pub(super) fn student_tail(t: f64, df: usize) -> f64 {
    let angle = (t.abs() / (df as f64).sqrt()).atan();
    let (sin, cos) = angle.sin_cos();
    let odd = df % 2 == 1;
    let (mut term, mut k) = if odd { (cos, 2.0) } else { (1.0, 1.0) };
    let mut sum = 0.0;
    for _ in 0..df / 2 {
        sum += term;
        term *= cos * cos * k / (k + 1.0);
        k += 2.0;
    }
    let inside = if odd {
        std::f64::consts::FRAC_2_PI * (angle + sin * sum)
    } else {
        sin * sum
    };
    (1.0 - inside).clamp(0.0, 1.0)
}

/// Chance that two groups of days that are alike have means this far apart: Student's test.
/// A single day in one group is enough, because the other one tells how much days differ.
/// When a day resembles the day before, a week holds less news than seven separate days, but
/// never less than one. A short list hides that, so `least_memory` is always assumed. `None`
/// when there are too few days for that.
pub(super) fn days_differ(a: &[f64], b: &[f64], least_memory: f64) -> Option<f64> {
    let (mean_a, mean_b) = (mean(a.iter().copied())?, mean(b.iter().copied())?);
    let df = (a.len() + b.len()).checked_sub(2).filter(|df| *df > 0)?;
    let squares = |v: &[f64], mean: f64| v.iter().map(|x| (x - mean).powi(2)).sum::<f64>();
    let variance = (squares(a, mean_a) + squares(b, mean_b)) / df as f64;
    let memory = memory(a, mean_a, b, mean_b).clamp(least_memory, 0.9);
    let less = (1.0 + memory) / (1.0 - memory);
    let error = variance
        * [a, b]
            .map(|v| (less / v.len() as f64).min(1.0))
            .iter()
            .sum::<f64>();
    Some(tail(mean_a - mean_b, error, df))
}

/// Does a time differ from the days before it? The values are logarithms, so that half and
/// double are equally far. When a slowdown lasts, some of the earlier days are slow already.
/// They must not count as the usual difference between days, or else the slowdown would hide
/// itself after a few days. The days on the other side of the median are surely not part of
/// it, so they tell how much days differ, and earlier days much farther out are left out.
pub(super) fn days_moved(now: &[f64], earlier: &[f64]) -> Option<bool> {
    /// Highest accepted chance that days that are alike look this different.
    const CHANCE: f64 = 0.015;
    const LEAST_MEMORY: f64 = 0.5;
    /// Spreads that an earlier day may be away.
    const OUTSIDE: f64 = 2.5;
    /// A quarter slower or a third faster, and so many spreads: clear without a further test.
    /// Fewer days tell too little about the spread for that.
    const FAR: f64 = 0.3;
    const FAR_SPREADS: f64 = 2.5;
    const FAR_DAYS: usize = 10;
    let middle = median(earlier.iter().copied())?;
    let level = median(now.iter().copied())?;
    let toward = |day: f64| {
        if level > middle {
            day - middle
        } else {
            middle - day
        }
    };
    let away: f64 = earlier.iter().map(|d| toward(*d).min(0.0).powi(2)).sum();
    let spread = (2.0 * away / earlier.len().saturating_sub(1).max(1) as f64).sqrt();
    let usual: Vec<f64> = earlier
        .iter()
        .copied()
        .filter(|d| toward(*d) <= OUTSIDE * spread)
        .collect();
    let gap = (level - median(usual.iter().copied())?).abs();
    let far = earlier.len() >= FAR_DAYS && gap > FAR && gap > FAR_SPREADS * spread;
    Some(far || days_differ(now, &usual, LEAST_MEMORY)? < CHANCE)
}

/// How much of its deviation a day takes over from the day before, 0 to 1. A short list makes
/// this look smaller than it is, by about one part in its length.
fn memory(a: &[f64], mean_a: f64, b: &[f64], mean_b: f64) -> f64 {
    let (mut shared, mut all) = (0.0, 0.0);
    for (days, mean) in [(a, mean_a), (b, mean_b)] {
        shared += days
            .windows(2)
            .map(|d| (d[0] - mean) * (d[1] - mean))
            .sum::<f64>();
        all += days.iter().map(|d| (d - mean).powi(2)).sum::<f64>();
    }
    if all > 0.0 {
        shared / all + 1.0 / (a.len() + b.len()) as f64
    } else {
        0.0
    }
}

/// The same for the mean of differences within each day, against zero.
pub(super) fn days_shift(gaps: &[f64]) -> Option<f64> {
    let middle = mean(gaps.iter().copied())?;
    let df = gaps.len().checked_sub(1).filter(|df| *df > 0)?;
    let squares: f64 = gaps.iter().map(|x| (x - middle).powi(2)).sum();
    Some(tail(middle, squares / (df * gaps.len()) as f64, df))
}

fn tail(gap: f64, error: f64, df: usize) -> f64 {
    if gap == 0.0 {
        1.0
    } else {
        student_tail(gap / error.sqrt(), df)
    }
}

/// Complementary error function for x >= 0, Chebyshev fit from Numerical Recipes (`erfcc`),
/// relative error below 1.2e-7.
fn erfc(x: f64) -> f64 {
    const C: [f64; 10] = [
        -1.265_512_23,
        1.000_023_68,
        0.374_091_96,
        0.096_784_18,
        -0.186_288_06,
        0.278_868_07,
        -1.135_203_98,
        1.488_515_87,
        -0.822_152_23,
        0.170_872_77,
    ];
    let t = 1.0 / (1.0 + 0.5 * x);
    let poly = C.iter().rev().fold(0.0, |sum, c| sum * t + c);
    t * (-x * x + poly).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing was compared, so nothing may look clear, however large the value is.
    #[test]
    fn a_chi_square_without_degrees_of_freedom_proves_nothing() {
        assert_eq!(chi_square_tail(50.0, 0), 1.0);
        assert!(chi_square_tail(50.0, 1) < 1e-6);
    }
}
