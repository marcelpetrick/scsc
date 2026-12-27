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

/// Change in percent. `None` when there is nothing to compare with.
pub fn change_pct(now: f64, before: f64) -> Option<f64> {
    (before > 0.0).then_some((now / before - 1.0) * 100.0)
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
