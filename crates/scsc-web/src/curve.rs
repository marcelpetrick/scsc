// SPDX-License-Identifier: GPL-3.0-or-later
//! The shape of the lines, in pixels.

use std::ops::Range;

pub type Place = (f64, f64);

/// The plot between its axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edges {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

/// Radius of the dot that stands for a line of one point.
pub const DOT: f64 = 2.5;
/// Space around a plot, so that a dot and a line at its edge are whole. The texts of the axes
/// are further away.
pub const MARGIN: f64 = 3.0;

impl Edges {
    /// Where to paint, as left, top, width and height. Above the plot there is always space,
    /// because marks stand there.
    pub fn clip(&self, margin: f64) -> [f64; 4] {
        [
            self.left - margin,
            0.0,
            self.right - self.left + 2.0 * margin,
            self.bottom + margin,
        ]
    }
}

/// One piece of a curve: two control points of a Bezier curve and its end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bend {
    pub c1: Place,
    pub c2: Place,
    pub to: Place,
}

/// A smooth curve through all points, from the first one on. Between two points it only rises
/// or only falls, so it never shows a value that nobody measured (Fritsch and Carlson 1980,
/// with the slopes of Fritsch and Butland 1984).
pub fn bends(points: &[Place]) -> Vec<Bend> {
    // Width and slope of the straight line of each piece.
    let steps: Vec<(f64, f64)> = points
        .windows(2)
        .map(|p| {
            let (dx, dy) = (p[1].0 - p[0].0, p[1].1 - p[0].1);
            (dx, if dx == 0.0 { 0.0 } else { dy / dx })
        })
        .collect();
    let (Some(first), Some(last)) = (steps.first(), steps.last()) else {
        return Vec::new();
    };
    let mut slopes = vec![first.1];
    slopes.extend(steps.windows(2).map(|s| slope_between(s[0], s[1])));
    slopes.push(last.1);
    points
        .windows(2)
        .zip(slopes.windows(2))
        .map(|(p, slope)| {
            let (from, to) = (p[0], p[1]);
            let third = (to.0 - from.0) / 3.0;
            // Rounding must not carry a control point beyond the two ends.
            let inside = |y: f64| y.max(from.1.min(to.1)).min(from.1.max(to.1));
            Bend {
                c1: (from.0 + third, inside(from.1 + slope[0] * third)),
                c2: (to.0 - third, inside(to.1 - slope[1] * third)),
                to,
            }
        })
        .collect()
}

/// The points from the last one before the plot to the first one behind it. `more` widens the
/// plot on both sides. The points may also run back in time.
pub fn shown(points: &[Place], edges: &Edges, more: f64) -> Range<usize> {
    let (left, right) = (edges.left - more, edges.right + more);
    let back = matches!(points, [first, .., last] if first.0 > last.0);
    let before = |p: &Place| if back { p.0 > right } else { p.0 < left };
    let behind = |p: &Place| if back { p.0 < left } else { p.0 > right };
    let start = points.partition_point(before).saturating_sub(1);
    let end = points.partition_point(|p| !behind(p)) + 1;
    start..end.min(points.len())
}

/// The pieces between these points, with the same shape as in the curve through all points.
pub fn bends_in(points: &[Place], part: Range<usize>) -> Vec<Bend> {
    // The slope at each end comes from one point more.
    let from = part.start.saturating_sub(1);
    let to = (part.end + 1).min(points.len());
    bends(&points[from..to])
        .into_iter()
        .skip(part.start - from)
        .take(part.len().saturating_sub(1))
        .collect()
}

/// Points so close together that nobody sees a curve between them. Straight lines take much
/// less time there.
pub fn dense(points: &[Place]) -> bool {
    const PIXELS: f64 = 3.0;
    let pieces = points.len().saturating_sub(1) as f64;
    let width = points
        .first()
        .zip(points.last())
        .map_or(0.0, |(a, b)| (b.0 - a.0).abs());
    width < pieces * PIXELS
}

/// Slope at a point between two pieces: level at a peak, else a mean that is never more than
/// three times the flatter piece. That keeps the curve between its points.
fn slope_between((w0, s0): (f64, f64), (w1, s1): (f64, f64)) -> f64 {
    if s0 * s1 <= 0.0 {
        return 0.0;
    }
    3.0 * (w0 + w1) / ((2.0 * w1 + w0) / s0 + (w1 + 2.0 * w0) / s1)
}

/// The part of a straight line inside of the plot, and how long the part before it is: with
/// that the dashes stay in their places while the chart moves. Without the cut, a break of a
/// year would have millions of dashes far outside of the plot. An end above the plot is
/// lowered to its top only after the cut, or else the slope would be wrong.
pub fn cut(from: Place, to: Place, edges: &Edges) -> Option<(Place, Place, f64)> {
    let Edges {
        left, right, top, ..
    } = *edges;
    if to.0 <= left || from.0 >= right {
        return None;
    }
    let dx = (to.0 - from.0).max(f64::MIN_POSITIVE);
    let at = |x: f64| (x, from.1 + (to.1 - from.1) * ((x - from.0) / dx));
    let start = at(from.0.max(left));
    let before = (start.0 - from.0).hypot(start.1 - from.1);
    let limited = |p: Place| (p.0, p.1.max(top));
    Some((limited(start), limited(at(to.0.min(right))), before))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Place on a piece, for a share from 0 to 1.
    fn on(from: Place, b: &Bend, s: f64) -> Place {
        let r = 1.0 - s;
        let mix = |p0: f64, p1: f64, p2: f64, p3: f64| {
            r * r * r * p0 + 3.0 * r * r * s * p1 + 3.0 * r * s * s * p2 + s * s * s * p3
        };
        (
            mix(from.0, b.c1.0, b.c2.0, b.to.0),
            mix(from.1, b.c1.1, b.c2.1, b.to.1),
        )
    }

    // REQ-025
    #[test]
    fn a_curve_goes_through_every_point_and_never_beyond_its_neighbours() {
        // Uneven steps, jumps, flat parts, a peak and two values at one place.
        let mut seed = 7_u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            f64::from(seed >> 16 & 0x7fff) / 32_768.0
        };
        let mut points = vec![
            (0.0, 5.0),
            (1.0, 5.0),
            (2.0, 90.0),
            (2.0, 10.0),
            (30.0, 11.0),
        ];
        for _ in 0..500 {
            let last = points[points.len() - 1].0;
            points.push((last + 0.01 + 20.0 * random(), 100.0 * random().powi(3)));
        }
        let pieces = bends(&points);
        assert_eq!(pieces.len(), points.len() - 1);
        for (ends, piece) in points.windows(2).zip(&pieces) {
            assert_eq!(piece.to, ends[1], "through every point");
            let (low, high) = (ends[0].1.min(ends[1].1), ends[0].1.max(ends[1].1));
            let mut before = ends[0];
            for step in 1..=20 {
                let p = on(ends[0], piece, f64::from(step) / 20.0);
                assert!(p.1 >= low - 1e-9 && p.1 <= high + 1e-9, "{p:?} in {ends:?}");
                assert!(p.0 >= before.0 - 1e-9, "never back in time");
                let up = (p.1 - before.1) * (ends[1].1 - ends[0].1);
                assert!(up >= -1e-6, "no wave between two points: {ends:?}");
                before = p;
            }
        }
    }

    // REQ-025
    #[test]
    fn a_curve_is_smooth_where_the_values_go_on_rising() {
        let pieces = bends(&[(0.0, 0.0), (10.0, 10.0), (20.0, 40.0)]);
        let slope = |a: Place, b: Place| (b.1 - a.1) / (b.0 - a.0);
        let (before, after) = (
            slope(pieces[0].c2, pieces[0].to),
            slope(pieces[0].to, pieces[1].c1),
        );
        assert!((before - after).abs() < 1e-9, "no corner: {before} {after}");
        assert!(
            (before - 1.5).abs() < 1e-9,
            "between the slopes 1 and 3: {before}"
        );
        // At a peak it is level.
        let peak = bends(&[(0.0, 0.0), (10.0, 10.0), (20.0, 0.0)]);
        assert_eq!((peak[0].c2.1, peak[1].c1.1), (10.0, 10.0));
    }

    // REQ-025
    #[test]
    fn a_curve_is_the_same_from_both_ends() {
        let mut points = vec![(0.0, 1.0), (4.0, 3.0), (5.0, 9.0), (9.0, 10.0)];
        let there = bends(&points);
        points.reverse();
        let back = bends(&points);
        assert_eq!((there.len(), back.len()), (3, 3));
        for (a, b) in there.iter().zip(back.iter().rev()) {
            assert!((a.c1.1 - b.c2.1).abs() < 1e-9 && (a.c2.1 - b.c1.1).abs() < 1e-9);
        }
        assert!(bends(&[]).is_empty());
        assert!(bends(&[(1.0, 1.0)]).is_empty(), "one point has no curve");
    }

    // REQ-025
    #[test]
    fn points_close_together_need_no_curve() {
        let row = |n: u32, step: f64| -> Vec<Place> {
            (0..n).map(|i| (f64::from(i) * step, 1.0)).collect()
        };
        assert!(
            dense(&row(2000, 0.6)),
            "every minute, in a chart of 1200 px"
        );
        assert!(!dense(&row(230, 5.0)), "single checks");
        assert!(!dense(&row(1, 1.0)) && !dense(&[]));
        let mut back = row(2000, 0.6);
        back.reverse();
        assert!(dense(&back), "the lower edge of a band runs back");
    }

    fn edges(left: f64, right: f64) -> Edges {
        Edges {
            left,
            right,
            top: 0.0,
            bottom: 1000.0,
        }
    }

    // REQ-025
    #[test]
    fn only_the_pieces_in_sight_are_drawn_and_keep_their_shape() {
        let mut points: Vec<Place> = (0..12)
            .map(|i| (f64::from(i) * 10.0, f64::from(i * i * 7 % 23)))
            .collect();
        let sight = edges(32.0, 58.0);
        for _ in ["there", "back"] {
            let part = shown(&points, &sight, 0.0);
            let mut ends = [points[part.start].0, points[part.end - 1].0];
            ends.sort_by(f64::total_cmp);
            assert_eq!(ends, [30.0, 60.0], "one point on each side");
            let all = bends(&points);
            assert_eq!(
                bends_in(&points, part.clone()),
                all[part.start..part.end - 1]
            );
            assert_eq!(
                shown(&points, &sight, 5.0).len(),
                part.len() + 2,
                "from 27 to 63"
            );
            assert_eq!(shown(&points, &edges(-9.0, 900.0), 0.0), 0..12);
            points.reverse();
        }
        // Nothing of the line is in sight, or there is no line.
        for sight in [edges(200.0, 300.0), edges(-300.0, -200.0)] {
            let part = shown(&points, &sight, 0.0);
            assert_eq!(part.len(), 1);
            assert!(bends_in(&points, part).is_empty());
        }
        assert!(shown(&[], &sight, 0.0).is_empty());
        assert!(bends_in(&[], 0..0).is_empty());
    }

    // REQ-025
    #[test]
    fn a_dot_and_a_line_at_the_edge_of_a_plot_are_whole() {
        let plot = Edges {
            left: 46.0,
            right: 400.0,
            top: 16.0,
            bottom: 128.0,
        };
        let [x, y, w, h] = plot.clip(MARGIN);
        assert!(x <= plot.left - DOT && x + w >= plot.right + DOT, "{x} {w}");
        assert!(y + h >= plot.bottom + DOT, "a value of zero: {y} {h}");
        assert!(y <= plot.top - DOT, "the highest value: {y}");
        // No glow over the texts: 6 pixels to the left and 7 below.
        assert!(x > plot.left - 6.0 && y + h < plot.bottom + 6.0);
    }

    // REQ-026
    #[test]
    fn a_dashed_line_to_a_value_above_the_axis_keeps_its_slope() {
        // From 10 to 300 on an axis up to 20.
        let y = |v: f64| 16.0 + 100.0 * (1.0 - v / 20.0);
        let plot = |right: f64| Edges {
            left: 0.0,
            right,
            top: 16.0,
            bottom: 116.0,
        };
        let (from, to) = ((0.0, y(10.0)), (1000.0, y(300.0)));
        let (_, end, _) = cut(from, to, &plot(30.0)).unwrap();
        let value = 20.0 * (1.0 - (end.1 - 16.0) / 100.0);
        assert!((value - 18.7).abs() < 1e-9, "{value} is not 18.7");
        // Still nothing above the plot.
        let (_, end, _) = cut(from, to, &plot(500.0)).unwrap();
        assert_eq!(end, (500.0, 16.0));
        let (start, ..) = cut((-500.0, y(300.0)), (500.0, y(10.0)), &plot(600.0)).unwrap();
        assert_eq!(start, (0.0, 16.0));
    }

    // REQ-026
    #[test]
    fn a_dashed_line_is_cut_at_the_plot_and_keeps_its_dashes() {
        let cut = |from, to, left, right| cut(from, to, &edges(left, right));
        let (from, to) = ((-300.0, 0.0), (500.0, 600.0));
        assert_eq!(
            cut(from, to, 100.0, 180.0),
            Some(((100.0, 300.0), (180.0, 360.0), 500.0))
        );
        assert_eq!(cut(from, to, -400.0, 600.0), Some((from, to, 0.0)));
        assert_eq!(cut(from, to, 500.0, 600.0), None, "ends before the plot");
        assert_eq!(cut(from, to, -400.0, -300.0), None, "starts behind it");
        let upright = cut((5.0, 1.0), (5.0, 9.0), 0.0, 10.0).unwrap();
        assert!(upright.1.1.is_finite(), "two values at one time");
    }
}
