// SPDX-License-Identifier: GPL-3.0-or-later
//! Axes: limits and ticks.

use scsc_core::analysis::percentile;

use crate::time::{
    DAY, HOUR, MINUTE, Offset, civil, clock, day_month, days_from_civil, month_name,
};
use crate::time::{to_local, to_utc};
use crate::view::Window;

/// Round step near `raw`: 1, 2 or 5 times a power of ten.
fn nice_step(raw: f64) -> f64 {
    let power = 10_f64.powf(raw.log10().floor());
    let step = match raw / power {
        r if r < 1.5 => 1.0,
        r if r < 3.0 => 2.0,
        r if r < 7.0 => 5.0,
        _ => 10.0,
    };
    step * power
}

/// Top of an axis that starts at zero, and its ticks.
pub fn nice_axis(max: f64, steps: usize) -> (f64, Vec<f64>) {
    let max = if max.is_finite() && max > 0.0 {
        max
    } else {
        1.0
    };
    let step = nice_step(max / steps.max(1) as f64);
    // The small tolerance keeps 0.6000000001 from adding a step.
    let count = (max / step - 1e-9).ceil().max(1.0) as usize;
    (
        count as f64 * step,
        (0..=count).map(|i| i as f64 * step).collect(),
    )
}

/// Highest value the axis has to show. A few extreme spikes are cut off (the chart marks
/// them), because otherwise everything else would be a flat line.
pub fn axis_limit(values: &[f64], at_least: f64) -> f64 {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_unstable_by(f64::total_cmp);
    let max = sorted.last().copied().unwrap_or(0.0);
    let usual = percentile(&sorted, 0.95).unwrap_or(0.0);
    let limit = if usual > 0.0 && max > 4.0 * usual {
        1.5 * usual
    } else {
        max
    };
    limit.max(at_least)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub t: f64,
    pub label: String,
}

enum Step {
    Ms(i64),
    Months(i64),
}

const STEPS: [Step; 21] = [
    Step::Ms(5 * MINUTE),
    Step::Ms(10 * MINUTE),
    Step::Ms(15 * MINUTE),
    Step::Ms(30 * MINUTE),
    Step::Ms(HOUR),
    Step::Ms(2 * HOUR),
    Step::Ms(3 * HOUR),
    Step::Ms(6 * HOUR),
    Step::Ms(12 * HOUR),
    Step::Ms(DAY),
    Step::Ms(2 * DAY),
    Step::Ms(4 * DAY),
    Step::Ms(7 * DAY),
    Step::Ms(14 * DAY),
    Step::Months(1),
    Step::Months(2),
    Step::Months(3),
    Step::Months(6),
    Step::Months(12),
    Step::Months(24),
    Step::Months(60),
];

/// Ticks at round local times, far enough apart for their labels.
pub fn time_ticks(w: &Window, width: f64, off: Offset) -> Vec<Tick> {
    const LABEL: f64 = 72.0;
    let smallest = w.span() / (width / LABEL).max(1.0);
    let fits = |s: &&Step| match s {
        Step::Ms(ms) => *ms as f64 >= smallest,
        Step::Months(m) => (*m * 28 * DAY) as f64 >= smallest,
    };
    match STEPS.iter().find(fits).unwrap_or(&Step::Months(120)) {
        Step::Ms(ms) => even_ticks(w, *ms, off),
        Step::Months(m) => month_ticks(w, *m, off),
    }
}

fn even_ticks(w: &Window, step: i64, off: Offset) -> Vec<Tick> {
    // Weeks start on Monday, and 1970-01-05 was one.
    let phase = if step % (7 * DAY) == 0 { 4 * DAY } else { 0 };
    let first = (to_local(w.from as i64, off) - phase).div_euclid(step) * step + phase;
    let label = |local: i64, t: i64| {
        if local.rem_euclid(DAY) == 0 {
            day_month(t, off)
        } else {
            clock(t, off)
        }
    };
    let mut ticks: Vec<Tick> = (0..)
        .map(|i| first + i * step)
        .map(|local| (local, to_utc(local, off)))
        .take_while(|(_, t)| *t as f64 <= w.to)
        .filter(|(_, t)| *t as f64 >= w.from)
        .map(|(local, t)| Tick {
            t: t as f64,
            label: label(local, t),
        })
        .collect();
    // Times that the clocks skip lie on later ones. The first label of each place stays.
    ticks.sort_by(|a, b| a.t.total_cmp(&b.t));
    ticks.dedup_by_key(|tick| tick.t);
    ticks
}

fn month_ticks(w: &Window, step: i64, off: Offset) -> Vec<Tick> {
    let start = civil(w.from as i64, off);
    let first = (start.year * 12 + start.month - 1).div_euclid(step) * step;
    (0..)
        .map(|i| first + i * step)
        .map(|n| (n.div_euclid(12), n.rem_euclid(12) + 1))
        .map(|(year, month)| {
            let t = to_utc(days_from_civil(year, month, 1) * DAY, off) as f64;
            let name = month_name(month);
            let label = if month == 1 {
                format!("{name} {year}")
            } else {
                name.to_string()
            };
            Tick { t, label }
        })
        .take_while(|tick| tick.t <= w.to)
        .filter(|tick| tick.t >= w.from)
        .collect()
}

/// Steps of the heat map colours.
pub const HEAT_LEVELS: usize = 7;

/// Colour step of a value, 0 for the lowest.
pub fn heat_level(v: f64, min: f64, max: f64) -> usize {
    if max <= min {
        return HEAT_LEVELS / 2;
    }
    let share = ((v - min) / (max - min)).clamp(0.0, 1.0);
    ((share * HEAT_LEVELS as f64) as usize).min(HEAT_LEVELS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_one_two_or_five() {
        let steps = [1.0, 1.49, 1.5, 2.99, 3.0, 6.99, 7.0, 9.0].map(nice_step);
        assert_eq!(steps, [1.0, 1.0, 2.0, 2.0, 5.0, 5.0, 10.0, 10.0]);
        assert_eq!(nice_axis(4.0, 4), (4.0, vec![0.0, 1.0, 2.0, 3.0, 4.0]));
        assert_eq!(nice_axis(16.0, 4), (20.0, vec![0.0, 5.0, 10.0, 15.0, 20.0]));
    }

    // REQ-012
    /// In Santiago the clocks go from midnight to 01:00, so both would be on one place.
    #[test]
    fn skipped_hours_have_one_label_on_the_axis() {
        let change = 1_788_667_200_000.0; // 2026-09-06 04:00 UTC
        let off = move |t: f64| if t < change { -240 } else { -180 };
        let hour = HOUR as f64;
        let w = Window::new(change - 2.0 * hour, change + 2.0 * hour);
        let labels = time_ticks(&w, 400.0, &off).into_iter().map(|t| t.label);
        assert_eq!(
            labels.collect::<Vec<_>>(),
            ["22:00", "23:00", "6 Sep", "02:00", "03:00"]
        );
        let ticks = time_ticks(&w, 700.0, &off);
        let minutes = ticks.iter().map(|t| (t.t - change) / 60_000.0);
        let want: Vec<f64> = (-4..=4).map(|i| f64::from(i) * 30.0).collect();
        assert_eq!(minutes.collect::<Vec<_>>(), want, "each place once");
    }

    /// An endless axis would have endless ticks.
    #[test]
    fn an_axis_without_a_real_maximum_ends_at_one() {
        for max in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -5.0] {
            let (top, ticks) = nice_axis(max, 4);
            assert_eq!((top, ticks.len()), (1.0, 6), "{max}");
        }
    }
}
