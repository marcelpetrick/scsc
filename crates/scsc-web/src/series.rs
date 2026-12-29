// SPDX-License-Identifier: GPL-3.0-or-later
//! Checks as points and lines for the charts.

use std::ops::Range;

use scsc_core::Measurement;
use scsc_core::analysis::{Metric, bucket_width_ms, median, time_buckets};

use crate::time::HOUR;
use crate::view::Window;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub t: f64,
    /// `None`: not measured. The line has a gap there.
    pub v: Option<f64>,
    pub busy: bool,
    pub slow: bool,
}

pub fn points(
    checks: &[&Measurement],
    metric: Metric,
    slow: impl Fn(&Measurement) -> Option<bool>,
) -> Vec<Point> {
    checks
        .iter()
        .map(|m| Point {
            t: m.started_at_ms as f64,
            v: metric.of(m),
            busy: m.under_load,
            slow: slow(m) == Some(true),
        })
        .collect()
}

/// Longest time between two checks that a line may cross. Checks come at a random minute of
/// each hour, so up to two hours are normal; other intervals are learned from the data.
pub fn max_gap(times: impl Iterator<Item = f64>) -> f64 {
    let times: Vec<f64> = times.collect();
    let usual = median(times.windows(2).map(|p| p[1] - p[0])).unwrap_or(0.0);
    (usual * 2.5).max(2.5 * HOUR as f64)
}

/// Adds a point to the last line or starts a new one after a long gap.
pub fn extend_line(lines: &mut Vec<Vec<(f64, f64)>>, t: f64, v: f64, gap: f64, broken: bool) {
    match lines.last_mut() {
        Some(line) if !broken && line.last().is_some_and(|p| t - p.0 <= gap) => line.push((t, v)),
        _ => lines.push(vec![(t, v)]),
    }
}

/// Lines through the idle checks. Checks under load are left out without breaking the line.
pub fn line_segments(points: &[Point], gap: f64) -> Vec<Vec<(f64, f64)>> {
    let mut lines = Vec::new();
    let mut broken = false;
    for p in points.iter().filter(|p| !p.busy) {
        let Some(v) = p.v else {
            broken = true;
            continue;
        };
        extend_line(&mut lines, p.t, v, gap, broken);
        broken = false;
    }
    lines
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Single,
    /// Too many checks for the width: median and band per bucket.
    Buckets {
        width_ms: i64,
        offset_ms: i64,
    },
}

pub fn mode(checks_in_sight: usize, w: &Window, plot_width: f64, offset_ms: i64) -> Mode {
    const PER_CHECK: f64 = 5.0;
    const PER_BUCKET: f64 = 7.0;
    if checks_in_sight as f64 * PER_CHECK <= plot_width {
        return Mode::Single;
    }
    let max = (plot_width / PER_BUCKET).max(1.0) as usize;
    Mode::Buckets {
        width_ms: bucket_width_ms(w.span() as i64, max),
        offset_ms,
    }
}

/// Points in the window plus one neighbour on each side, so that lines run to the edge.
pub fn visible(points: &[Point], w: &Window) -> Range<usize> {
    let start = points.partition_point(|p| p.t < w.from);
    let end = points.partition_point(|p| p.t <= w.to);
    start.saturating_sub(1)..(end + 1).min(points.len())
}

pub fn count_visible(points: &[Point], w: &Window) -> usize {
    let start = points.partition_point(|p| p.t < w.from);
    points
        .partition_point(|p| p.t <= w.to)
        .saturating_sub(start)
}

/// Index of the point in the window that is closest in time.
pub fn nearest(points: &[Point], t: f64, w: &Window) -> Option<usize> {
    let after = points.partition_point(|p| p.t < t);
    [after.checked_sub(1), Some(after)]
        .into_iter()
        .flatten()
        .filter(|i| points.get(*i).is_some_and(|p| w.contains(p.t)))
        .min_by(|a, b| {
            (points[*a].t - t)
                .abs()
                .total_cmp(&(points[*b].t - t).abs())
        })
}

/// Start and end of the bucket that holds a time.
pub fn bucket_at(t: i64, width_ms: i64, offset_ms: i64) -> (i64, i64) {
    let width = width_ms.max(1);
    let start = (t + offset_ms).div_euclid(width) * width - offset_ms;
    (start, start + width)
}

/// One place on a drawn line, with the band around it. A single check has no band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stop {
    pub t: f64,
    pub v: f64,
    pub low: f64,
    pub high: f64,
    /// More than half of the checks here were slow.
    pub slow: bool,
    /// Half of the time that a group stands for. Zero for a single check.
    pub half: f64,
}

impl Stop {
    /// Is a part of its time in the window? The middle of the newest group is often still to
    /// come, but its checks are there.
    fn in_sight(&self, w: &Window) -> bool {
        if self.half == 0.0 {
            return w.contains(self.t);
        }
        self.t - self.half < w.to && self.t + self.half > w.from
    }

    /// Time and value for a dot or mark, if it is in sight. The time is that of the middle, or
    /// the edge of the window if the middle lies outside.
    fn spot(&self, w: &Window) -> Option<(f64, f64)> {
        self.in_sight(w)
            .then(|| (self.t.clamp(w.from, w.to), self.v))
    }
}

/// Time and value of the dot for a line of one place, always inside of the window.
pub fn lone(line: &[Stop], w: &Window) -> Option<(f64, f64)> {
    match line {
        [s] => s.spot(w),
        _ => None,
    }
}

/// Times and values of the groups with a mark for "slow", always inside of the window.
pub fn slow_spots(lines: &[Vec<Stop>], w: &Window) -> Vec<(f64, f64)> {
    let slow = lines.iter().flatten().filter(|s| s.slow);
    slow.filter_map(|s| s.spot(w)).collect()
}

/// Two places with time and value that a dashed line connects.
pub type Tie = [(f64, f64); 2];

/// From the end of each line to the start of the next.
pub fn across(lines: &[Vec<Stop>]) -> Vec<Tie> {
    let place = |s: &Stop| (s.t, s.v);
    let pairs = lines.windows(2);
    pairs
        .filter_map(|l| Some([l[0].last().map(place)?, l[1].first().map(place)?]))
        .collect()
}

/// The window, wider up to the next point with a value on each side.
fn reach(points: &[Point], w: &Window) -> Window {
    let before = points.partition_point(|p| p.t < w.from);
    let after = points.partition_point(|p| p.t <= w.to);
    let from = points[..before].iter().rfind(|p| p.v.is_some());
    let to = points[after..].iter().find(|p| p.v.is_some());
    Window::new(from.map_or(w.from, |p| p.t), to.map_or(w.to, |p| p.t))
}

/// Where the solid lines do not go: through the checks under load, and straight over breaks.
/// Only for the eye: no number, limit or tooltip may come from here. `lines` are those of the
/// same window: to find the medians again would take as long as the first time.
pub fn ties(points: &[Point], w: &Window, mode: Mode, gap: f64, lines: &[Vec<Stop>]) -> Vec<Tie> {
    if mode != Mode::Single {
        return across(lines);
    }
    let wide = reach(points, w);
    let mut ties = Vec::new();
    let mut last: Option<(&Point, f64)> = None;
    let mut broken = false;
    for p in points.iter().filter(|p| wide.contains(p.t)) {
        let Some(v) = p.v else {
            // As in the solid line, which leaves out the checks under load.
            broken |= !p.busy;
            continue;
        };
        if let Some((from, start)) = last {
            broken |= from.busy | p.busy | (p.t - from.t > gap);
            if broken {
                ties.push([(from.t, start), (p.t, v)]);
            }
        }
        last = Some((p, v));
        broken = false;
    }
    ties
}

/// The highest values in sight, for the height of the axis.
pub fn heights(lines: &[Vec<Stop>], w: &Window) -> Vec<f64> {
    let stops = lines.iter().flatten();
    stops.filter(|s| s.in_sight(w)).map(|s| s.high).collect()
}

/// How far a line goes on outside of the window: to the first place there, and to one more,
/// because the bend at the first one depends on it.
const BEYOND: usize = 2;

/// The checks that the solid line goes through.
fn on_line(p: &Point) -> bool {
    !p.busy && p.v.is_some()
}

/// Points in the window and those that the line needs on each side.
fn around(points: &[Point], w: &Window) -> Range<usize> {
    let start = points.partition_point(|p| p.t < w.from);
    let end = points.partition_point(|p| p.t <= w.to);
    let fits = |i: &usize| on_line(&points[*i]);
    let before = (0..start).rev().filter(fits).take(BEYOND).last();
    let after = (end..points.len()).filter(fits).take(BEYOND).last();
    before.unwrap_or(start)..after.map_or(end, |i| i + 1)
}

/// The same for buckets, and always whole ones, or else they would change while moving.
fn around_buckets(points: &[Point], w: &Window, width_ms: i64, offset_ms: i64) -> Range<usize> {
    let bucket = |t: f64| bucket_at(t as i64, width_ms, offset_ms);
    let first_in = |start: i64| points.partition_point(|p| p.t < start as f64);
    let (mut start, mut end) = (first_in(bucket(w.from).0), first_in(bucket(w.to).1));
    for _ in 0..BEYOND {
        if let Some(p) = points[..start].iter().rfind(|p| on_line(p)) {
            start = first_in(bucket(p.t).0);
        }
        if let Some(p) = points[end..].iter().find(|p| on_line(p)) {
            end = first_in(bucket(p.t).1);
        }
    }
    start..end
}

/// The lines of one value in sight, with gaps between them. They go on for two places outside
/// of the window; those are only for the drawing.
pub fn lines(points: &[Point], w: &Window, mode: Mode, gap: f64) -> Vec<Vec<Stop>> {
    let Mode::Buckets {
        width_ms,
        offset_ms,
    } = mode
    else {
        let single = |(t, v)| Stop {
            t,
            v,
            low: v,
            high: v,
            slow: false,
            half: 0.0,
        };
        return line_segments(&points[around(points, w)], gap)
            .into_iter()
            .map(|line| line.into_iter().map(single).collect())
            .collect();
    };
    let width = width_ms as f64;
    let near = &points[around_buckets(points, w, width_ms, offset_ms)];
    let idle = |value: fn(&Point) -> Option<f64>| {
        near.iter()
            .filter(|p| on_line(p))
            .filter_map(move |p| Some((p.t as i64, value(p)?)))
    };
    // Each check was judged by its own connection, so the median of the speeds cannot say it.
    let slow = time_buckets(
        idle(|p| Some(f64::from(u8::from(p.slow)))),
        width_ms,
        offset_ms,
    );
    let gap = gap.max(width * 1.5);
    let mut lines: Vec<Vec<Stop>> = Vec::new();
    for (b, slow) in time_buckets(idle(|p| p.v), width_ms, offset_ms)
        .into_iter()
        .zip(slow)
    {
        let s = b.spread;
        let stop = Stop {
            t: b.start_ms as f64 + width / 2.0,
            v: s.median,
            low: s.p10,
            high: s.p90,
            slow: slow.spread.median > 0.5,
            half: width / 2.0,
        };
        match lines.last_mut() {
            Some(l) if l.last().is_some_and(|p| stop.t - p.t <= gap) => l.push(stop),
            _ => lines.push(vec![stop]),
        }
    }
    lines
}
