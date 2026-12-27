// SPDX-License-Identifier: GPL-3.0-or-later
//! Grouping by time.

use std::collections::BTreeMap;

use super::{Metric, Spread};
use crate::Measurement;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bucket {
    pub start_ms: i64,
    pub spread: Spread,
}

/// Smallest usual width that covers the span with at most `max_buckets`.
pub fn bucket_width_ms(span_ms: i64, max_buckets: usize) -> i64 {
    const WIDTHS: [i64; 10] = [
        HOUR,
        2 * HOUR,
        3 * HOUR,
        6 * HOUR,
        12 * HOUR,
        DAY,
        2 * DAY,
        7 * DAY,
        14 * DAY,
        28 * DAY,
    ];
    let max = i64::try_from(max_buckets).unwrap_or(i64::MAX).max(1);
    let needed = span_ms.max(0) / max + 1;
    let fits = WIDTHS.into_iter().find(|w| *w + 1 >= needed);
    // Longer than all usual widths: whole weeks.
    fits.unwrap_or_else(|| (needed / (28 * DAY) + 1) * 28 * DAY)
}

/// Groups values into buckets of equal width. Empty buckets are left out, so that a chart can
/// show the gap. `offset_ms` is the local offset from UTC: days then start at local midnight.
pub fn time_buckets(
    values: impl IntoIterator<Item = (i64, f64)>,
    width_ms: i64,
    offset_ms: i64,
) -> Vec<Bucket> {
    if width_ms <= 0 {
        return Vec::new();
    }
    let mut groups: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
    for (t, v) in values {
        groups
            .entry((t + offset_ms).div_euclid(width_ms))
            .or_default()
            .push(v);
    }
    groups
        .into_iter()
        .filter_map(|(n, group)| {
            let spread = Spread::of(group)?;
            Some(Bucket {
                start_ms: n * width_ms - offset_ms,
                spread,
            })
        })
        .collect()
}

/// Weekday (Monday is 0) and hour, both local to the check.
fn weekday_hour(m: &Measurement) -> (usize, usize) {
    let local = m.started_at_ms + i64::from(m.utc_offset_min) * 60_000;
    // 1970-01-01 was a Thursday.
    let weekday = (local.div_euclid(DAY) + 3).rem_euclid(7);
    let hour = local.rem_euclid(DAY) / HOUR;
    (weekday as usize, hour as usize)
}

/// Number of the local day.
pub(super) fn local_day(m: &Measurement) -> i64 {
    (m.started_at_ms + i64::from(m.utc_offset_min) * 60_000).div_euclid(DAY)
}

pub(super) fn hour_of_day(m: &Measurement) -> usize {
    weekday_hour(m).1
}

pub fn by_hour(checks: &[&Measurement], metric: Metric) -> [Option<Spread>; 24] {
    let mut groups: [Vec<f64>; 24] = Default::default();
    for m in checks {
        groups[hour_of_day(m)].extend(metric.of_idle(m));
    }
    groups.map(Spread::of)
}

pub fn by_weekday_hour(checks: &[&Measurement], metric: Metric) -> [[Option<Spread>; 24]; 7] {
    let mut groups: [[Vec<f64>; 24]; 7] = Default::default();
    for m in checks {
        let (day, hour) = weekday_hour(m);
        groups[day][hour].extend(metric.of_idle(m));
    }
    groups.map(|day| day.map(Spread::of))
}
