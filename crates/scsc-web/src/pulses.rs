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

/// Shaded span of an outage: half a minute more on each side, as in its length.
pub fn outage_span(o: &Outage) -> (f64, f64) {
    let half = MINUTE as f64 / 2.0;
    (o.first_lost_ms as f64 - half, o.last_lost_ms as f64 + half)
}

/// The outage at a time. `slack` makes very short ones easier to hit.
pub fn outage_at(outages: &[Outage], t: f64, slack: f64) -> Option<&Outage> {
    outages.iter().find(|o| {
        let (from, to) = outage_span(o);
        t >= from - slack && t <= to + slack
    })
}

/// What to ask the server for: the visible part and some more, so that a short move does not
/// show an empty edge.
pub fn wanted(view: &Window, bounds: &Window) -> (i64, i64) {
    let more = view.span() / 4.0;
    let from = (view.from - more).max(bounds.from);
    let to = (view.to + more).min(bounds.to);
    (from.floor() as i64, to.ceil() as i64)
}
