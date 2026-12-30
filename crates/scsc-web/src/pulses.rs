// SPDX-License-Identifier: GPL-3.0-or-later
//! The every-minute pings, ready to draw.

use scsc_core::{ApiPulses, ComputerStats, Level, Outage, PulseBucket, PulseStats};

use crate::time::MINUTE;
use crate::view::Window;

/// Middle of a bucket, its median and its 95 % value.
pub type Triple = (f64, f64, f64);

pub fn middle(b: &PulseBucket, bucket_ms: i64) -> f64 {
    b.start_ms as f64 + bucket_ms as f64 / 2.0
}

/// Lines of one point. They end where pings are missing or all were lost.
pub fn lines(p: &ApiPulses, pick: impl Fn(&PulseBucket) -> &PulseStats) -> Vec<Vec<Triple>> {
    level_lines(p, |b| pick(b).median_ms.zip(pick(b).p95_ms))
}

/// The same for the state of the computer. They end where it is not known.
pub fn computer_lines(p: &ApiPulses, pick: impl Fn(&ComputerStats) -> Level) -> Vec<Vec<Triple>> {
    level_lines(p, |b| pick(&b.computer))
}

fn level_lines(p: &ApiPulses, pick: impl Fn(&PulseBucket) -> Level) -> Vec<Vec<Triple>> {
    // The minute between two pings varies, and the watch pauses during a check.
    let gap = (p.bucket_ms as f64 * 1.5).max(3.5 * MINUTE as f64);
    let mut lines: Vec<Vec<Triple>> = Vec::new();
    let mut open = false;
    for b in &p.buckets {
        let Some((median, p95)) = pick(b) else {
            open = false;
            continue;
        };
        let point = (middle(b, p.bucket_ms), median, p95);
        match lines.last_mut() {
            Some(l) if open && l.last().is_some_and(|last| point.0 - last.0 <= gap) => {
                l.push(point);
            }
            _ => lines.push(vec![point]),
        }
        open = true;
    }
    lines
}

/// Is a part of the bucket in the window? The middle of the newest one can be still to come.
fn in_sight(b: &PulseBucket, bucket_ms: i64, w: &Window) -> bool {
    let start = b.start_ms as f64;
    start < w.to && start + bucket_ms as f64 > w.from
}

/// The middle of a bucket, or the edge of the window if the middle lies outside.
pub fn spot(b: &PulseBucket, bucket_ms: i64, w: &Window) -> f64 {
    middle(b, bucket_ms).clamp(w.from, w.to)
}

/// The 95 % values in sight, for the height of the axis.
pub fn heights(p: &ApiPulses, w: &Window) -> Vec<f64> {
    p.buckets
        .iter()
        .filter(|b| in_sight(b, p.bucket_ms, w))
        .flat_map(|b| [b.gateway.p95_ms, b.isp_hop.p95_ms, b.internet.p95_ms])
        .flatten()
        .collect()
}

/// The most waiting tasks in sight, for the height of the axis.
pub fn most_waiting(p: &ApiPulses, w: &Window) -> Vec<f64> {
    p.buckets
        .iter()
        .filter(|b| in_sight(b, p.bucket_ms, w))
        .flat_map(|b| [b.computer.tasks_waiting, b.computer.tasks_blocked])
        .flatten()
        .map(|(_, p95)| p95)
        .collect()
}

pub fn nearest<'a>(p: &'a ApiPulses, t: f64, w: &Window) -> Option<&'a PulseBucket> {
    let distance = |b: &PulseBucket| (middle(b, p.bucket_ms) - t).abs();
    let after = p.buckets.partition_point(|b| middle(b, p.bucket_ms) < t);
    [after.checked_sub(1), Some(after)]
        .into_iter()
        .flatten()
        .filter_map(|i| p.buckets.get(i))
        .filter(|b| in_sight(b, p.bucket_ms, w))
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

/// Times of the crosses for lost pings, always inside of the window.
pub fn lost_spots(p: &ApiPulses, w: &Window) -> Vec<f64> {
    let lost = p.buckets.iter().filter(|b| b.internet.lost > 0);
    lost.filter(|b| in_sight(b, p.bucket_ms, w))
        .map(|b| spot(b, p.bucket_ms, w))
        .collect()
}

/// Shaded span of an outage: half a minute more on each side, as in its length.
pub fn outage_span(o: &Outage) -> (f64, f64) {
    let half = MINUTE as f64 / 2.0;
    (o.first_lost_ms as f64 - half, o.last_lost_ms as f64 + half)
}

/// The outage at a time, or else the closest one. `slack` makes very short ones easier to hit.
pub fn outage_at(outages: &[Outage], t: f64, slack: f64) -> Option<&Outage> {
    // Zero inside of the outage.
    let distance = |o: &Outage| {
        let (from, to) = outage_span(o);
        (from - t).max(t - to).max(0.0)
    };
    let near = outages.iter().filter(|o| distance(o) <= slack);
    near.min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

/// What to ask the server for: the visible part and some more, so that a short move does not
/// show an empty edge.
pub fn wanted(view: &Window, bounds: &Window) -> (i64, i64) {
    let more = view.span() / 4.0;
    let from = (view.from - more).max(bounds.from);
    let to = (view.to + more).min(bounds.to);
    (from.floor() as i64, to.ceil() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: f64) -> f64 {
        minute * MINUTE as f64
    }

    // REQ-011
    #[test]
    fn the_outage_below_the_pointer_wins_over_one_close_by() {
        let outage = |first: i64, last: i64| Outage {
            first_lost_ms: first * MINUTE,
            last_lost_ms: last * MINUTE,
            lost_pings: 3,
            gateway_lost: None,
        };
        let list = [outage(0, 2), outage(6, 30), outage(40, 41)];
        let found = |minute: f64, slack: f64| {
            outage_at(&list, at(minute), at(slack)).map(|o| o.first_lost_ms / MINUTE)
        };
        assert_eq!(found(8.0, 7.6), Some(6), "inside of the second one");
        assert_eq!(found(1.0, 7.6), Some(0));
        assert_eq!(found(5.0, 7.6), Some(6), "closer to the second one");
        assert_eq!(found(3.0, 7.6), Some(0));
        assert_eq!(found(38.0, 50.0), Some(40));
        assert_eq!(found(35.0, 1.0), None);
    }

    // REQ-012
    #[test]
    fn a_newly_lost_ping_has_its_cross_inside_of_the_window() {
        let bucket = |minute: i64, lost: u32| PulseBucket {
            start_ms: minute * MINUTE,
            gateway: PulseStats::default(),
            isp_hop: PulseStats::default(),
            internet: PulseStats {
                sent: 1,
                lost,
                ..PulseStats::default()
            },
            computer: ComputerStats::default(),
        };
        let pulses = ApiPulses {
            bucket_ms: MINUTE,
            buckets: vec![bucket(0, 1), bucket(5, 1), bucket(6, 0), bucket(12, 1)],
            outages: Vec::new(),
            jitter: Vec::new(),
            watched_ms: 0,
        };
        // The newest minute has begun 20 seconds ago, so its middle is still to come.
        let now = Window::new(at(2.0), at(12.0) + 20_000.0);
        assert_eq!(lost_spots(&pulses, &now), [at(5.5), now.to]);
    }
}
