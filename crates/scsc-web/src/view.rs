// SPDX-License-Identifier: GPL-3.0-or-later
//! The visible part of the time axis: zoom, pan, the overview strip, and what is pointed at.

use crate::series::{Mode, Point, bucket_at, nearest};

/// A span of time in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub from: f64,
    pub to: f64,
}

impl Window {
    /// Ten minutes: closer in there is nothing more to see.
    pub const MIN_SPAN: f64 = 600_000.0;

    /// Puts the ends in order and keeps the smallest span.
    pub fn new(from: f64, to: f64) -> Self {
        let (from, to) = if from <= to { (from, to) } else { (to, from) };
        Self {
            from,
            to: to.max(from + Self::MIN_SPAN),
        }
    }

    pub fn span(&self) -> f64 {
        self.to - self.from
    }

    pub fn contains(&self, t: f64) -> bool {
        t >= self.from && t <= self.to
    }

    /// Same span if possible, moved into the bounds.
    fn inside(from: f64, span: f64, bounds: &Self) -> Self {
        let span = span.clamp(Self::MIN_SPAN.min(bounds.span()), bounds.span());
        let from = from.clamp(bounds.from, (bounds.to - span).max(bounds.from));
        Self {
            from,
            to: from + span,
        }
    }

    /// Factors below 1 zoom in. The time at `anchor` stays where it is on the screen.
    pub fn zoom_at(&self, anchor: f64, factor: f64, bounds: &Self) -> Self {
        let span = (self.span() * factor).clamp(Self::MIN_SPAN.min(bounds.span()), bounds.span());
        let share = (anchor - self.from) / self.span();
        Self::inside(anchor - share * span, span, bounds)
    }

    pub fn pan_by(&self, ms: f64, bounds: &Self) -> Self {
        Self::inside(self.from + ms, self.span(), bounds)
    }

    pub fn clamped(&self, bounds: &Self) -> Self {
        Self::inside(self.from, self.span(), bounds)
    }

    /// After new data: who saw everything still sees everything, all others keep their part.
    pub fn follow(&self, old: &Self, new: &Self) -> Self {
        if self == old { *new } else { self.clamped(new) }
    }

    pub fn time_at(&self, x: f64, width: f64) -> f64 {
        self.from + x / width.max(1.0) * self.span()
    }

    pub fn x_of(&self, t: f64, width: f64) -> f64 {
        (t - self.from) / self.span() * width
    }

    /// The time below the pointer. Beside the plot it is the nearest one inside.
    pub fn time_inside(&self, x: f64, width: f64) -> f64 {
        self.time_at(x, width).clamp(self.from, self.to)
    }

    /// The time that is now where `t` was before the window changed.
    pub fn same_place(&self, t: f64, before: &Self) -> f64 {
        self.time_at(before.x_of(t, 1.0), 1.0)
    }
}

/// The next check for the keyboard: from `at` one check on, or one group of checks where the
/// charts show groups. Without a start it is the last one in sight. `None` at the end.
pub fn next_check(
    points: &[Point],
    at: Option<f64>,
    by: isize,
    w: &Window,
    mode: Mode,
) -> Option<f64> {
    let next = match (at.and_then(|t| nearest(points, t, w)), mode) {
        (None, _) => points.partition_point(|p| p.t <= w.to).checked_sub(1),
        (Some(i), Mode::Single) => i.checked_add_signed(by),
        (
            Some(i),
            Mode::Buckets {
                width_ms,
                offset_ms,
            },
        ) => {
            let (from, to) = bucket_at(points[i].t as i64, width_ms, offset_ms);
            if by < 0 {
                points.partition_point(|p| p.t < from as f64).checked_sub(1)
            } else {
                Some(points.partition_point(|p| p.t < to as f64))
            }
        }
    };
    points.get(next?).map(|p| p.t)
}

/// Where the charts draw the line for a check: at the check, or in the middle of its group.
pub fn line_at(t: f64, w: &Window, mode: Mode) -> f64 {
    match mode {
        Mode::Single => t,
        Mode::Buckets {
            width_ms,
            offset_ms,
        } => {
            let (from, to) = bucket_at(t as i64, width_ms, offset_ms);
            ((from + to) as f64 / 2.0).clamp(w.from, w.to)
        }
    }
}

/// Pressed pointers with their position in the plot.
pub type Held = Vec<(i32, f64)>;

/// The last position of the pointer that holds the overview strip. Others do not move it.
pub fn strip_held_at(held: &[(i32, f64)], id: i32) -> Option<f64> {
    held.iter().find(|p| p.0 == id).map(|p| p.1)
}

/// May this pointer take the overview strip? Not while another one holds it.
pub fn strip_is_free(held: &[(i32, f64)], id: i32) -> bool {
    held.iter().all(|p| p.0 == id)
}

/// Two fingers moved from `old` to `new` (pixels): the times below them move along.
pub fn pinch(w: &Window, old: (f64, f64), new: (f64, f64), width: f64, bounds: &Window) -> Window {
    /// Fingers at the same place would mean endless zoom.
    const CLOSEST: f64 = 10.0;
    let distance = |p: (f64, f64)| (p.0 - p.1).abs().max(CLOSEST);
    let middle = |p: (f64, f64)| (p.0 + p.1) / 2.0;
    let factor = distance(old) / distance(new);
    let zoomed = w.zoom_at(w.time_at(middle(old), width), factor, bounds);
    let moved = (middle(old) - middle(new)) / width.max(1.0) * zoomed.span();
    zoomed.pan_by(moved, bounds)
}

/// What the pointer holds in the overview strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    From,
    To,
    Body,
    Outside,
}

pub fn overview_part(w: &Window, x: f64, width: f64, bounds: &Window) -> Part {
    /// To each side of an edge. Both sides together are wide enough for a finger.
    const GRIP: f64 = 12.0;
    let (from, to) = (bounds.x_of(w.from, width), bounds.x_of(w.to, width));
    let (middle, half) = ((from + to) / 2.0, (to - from) / 2.0);
    // In a narrow window the grips make room, or else it could be sized but never moved.
    let body = (half - GRIP).max(GRIP / 2.0);
    let away = (x - middle).abs();
    if away < body {
        Part::Body
    } else if away > half.max(body) + GRIP {
        Part::Outside
    } else if x < middle {
        Part::From
    } else {
        Part::To
    }
}

pub fn overview_drag(w: &Window, part: Part, dx: f64, width: f64, bounds: &Window) -> Window {
    let ms = dx / width.max(1.0) * bounds.span();
    match part {
        Part::Body | Part::Outside => w.pan_by(ms, bounds),
        Part::From => Window {
            from: (w.from + ms).min(w.to - Window::MIN_SPAN).max(bounds.from),
            to: w.to,
        },
        Part::To => Window {
            from: w.from,
            to: (w.to + ms).max(w.from + Window::MIN_SPAN).min(bounds.to),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Callers may give the ends in any order.
    #[test]
    fn a_window_puts_its_ends_in_order() {
        let day = 86_400_000.0;
        let ordered = Window {
            from: day,
            to: 3.0 * day,
        };
        assert_eq!(Window::new(day, 3.0 * day), ordered);
        assert_eq!(Window::new(3.0 * day, day), ordered);
    }

    const HOUR: f64 = 3_600_000.0;
    const DAY: f64 = 24.0 * HOUR;

    fn days(from: f64, to: f64) -> Window {
        Window::new(from * DAY, to * DAY)
    }

    /// The last day of a week is in sight, 1000 px wide, and the view moves by 300 px.
    #[test]
    fn a_resting_pointer_gets_the_time_that_moves_below_it() {
        let (before, bounds) = (days(6.0, 7.0), days(0.0, 7.0));
        let t = before.time_at(500.0, 1000.0);
        let panned = before.pan_by(-0.3 * DAY, &bounds);
        assert_eq!(panned.same_place(t, &before), t - 0.3 * DAY);
        // At the edge a zoom cannot keep the time below the pointer.
        let zoomed = before.zoom_at(t, 2.0, &bounds);
        assert_eq!(zoomed, days(5.0, 7.0));
        assert_eq!(zoomed.same_place(t, &before), 6.0 * DAY);
    }

    #[test]
    fn a_selection_that_starts_beside_the_plot_starts_at_its_edge() {
        let week = days(0.0, 7.0);
        assert_eq!(week.time_inside(-40.0, 1000.0), week.from);
        assert_eq!(week.time_inside(1010.0, 1000.0), week.to);
        assert_eq!(week.time_inside(500.0, 1000.0), 3.5 * DAY);
    }

    #[test]
    fn a_second_finger_does_not_move_the_overview_strip() {
        let held = vec![(1, 300.0)];
        assert!(strip_is_free(&Held::new(), 1) && !strip_is_free(&held, 2));
        // The press of a mouse whose release got lost.
        assert!(strip_is_free(&held, 1));
        assert_eq!(strip_held_at(&held, 1), Some(300.0));
        assert_eq!(strip_held_at(&held, 2), None);
        assert_eq!(strip_held_at(&Held::new(), 1), None);
    }

    fn every_hour(hours: std::ops::Range<i64>) -> Vec<Point> {
        let point = |h: i64| Point {
            t: h as f64 * HOUR + 600_000.0,
            v: Some(100.0),
            busy: false,
            slow: false,
        };
        hours.map(point).collect()
    }

    /// 90 days with a check in each hour are drawn as one group for each day.
    #[test]
    fn the_keys_go_from_group_to_group_in_long_times() {
        let (points, w) = (every_hour(0..90 * 24), days(0.0, 90.0));
        let mode = crate::series::mode(points.len(), &w, 1154.0, 0);
        assert!(matches!(mode, Mode::Buckets { width_ms, .. } if width_ms == DAY as i64));
        let lines = |by| {
            let mut at = Some(45.5 * DAY);
            let step = |_| {
                at = next_check(&points, at, by, &w, mode);
                at.map(|t| line_at(t, &w, mode) / DAY)
            };
            (0..3).map(step).collect::<Vec<_>>()
        };
        assert_eq!(lines(1), [Some(46.5), Some(47.5), Some(48.5)]);
        assert_eq!(lines(-1), [Some(44.5), Some(43.5), Some(42.5)]);
        // It begins with the newest group and ends at both sides.
        let newest = next_check(&points, None, 1, &w, mode).expect("a check");
        assert_eq!(line_at(newest, &w, mode), 89.5 * DAY);
        assert_eq!(next_check(&points, Some(newest), 1, &w, mode), None);
        assert_eq!(next_check(&points, Some(0.0), -1, &w, mode), None);
    }

    /// A break in the data is one step, and the line stays inside of the window.
    #[test]
    fn the_keys_step_over_groups_without_a_check() {
        let mut points = every_hour(0..24);
        points.extend(every_hour(10 * 24..10 * 24 + 6));
        let w = days(0.0, 10.25);
        let mode = Mode::Buckets {
            width_ms: DAY as i64,
            offset_ms: 0,
        };
        let next = next_check(&points, Some(0.5 * DAY), 1, &w, mode).expect("a check");
        assert_eq!(line_at(next, &w, mode), w.to);
        let back = next_check(&points, Some(next), -1, &w, mode).expect("a check");
        assert_eq!(line_at(back, &w, mode), 0.5 * DAY);
    }

    #[test]
    fn the_keys_go_from_check_to_check_in_short_times() {
        let (points, w) = (every_hour(0..10), Window::new(0.0, 5.0 * HOUR));
        let step = |at, by| next_check(&points, at, by, &w, Mode::Single);
        assert_eq!(step(None, -1), Some(points[4].t));
        assert_eq!(step(Some(points[4].t), 1), Some(points[5].t));
        assert_eq!(step(Some(points[4].t), -1), Some(points[3].t));
        assert_eq!(step(Some(points[0].t), -1), None);
        assert_eq!(line_at(points[3].t, &w, Mode::Single), points[3].t);
        assert_eq!(next_check(&[], None, 1, &w, Mode::Single), None);
    }
}
