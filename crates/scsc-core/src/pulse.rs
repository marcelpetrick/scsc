// SPDX-License-Identifier: GPL-3.0-or-later

//! Buckets and outages from the every-minute watch.
//!
//! Everything takes the pulses one by one in order of time, so that a year of them
//! never has to be in memory at once.

use crate::model::{
    ApiPulses, Computer, ComputerStats, Level, Outage, Pulse, PulseBucket, PulseJitter, PulseReply,
    PulseStats,
};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// A longer pause between two pulses means that the computer was off. Must be longer
/// than a speed check, because the watch rests during a check.
pub const MAX_GAP_MS: i64 = 5 * MINUTE;
pub const MAX_BUCKETS: i64 = 2_000;

/// Bucket sizes that people can read on an axis.
const BUCKET_SIZES: [i64; 14] = [
    MINUTE,
    2 * MINUTE,
    5 * MINUTE,
    10 * MINUTE,
    15 * MINUTE,
    30 * MINUTE,
    HOUR,
    2 * HOUR,
    3 * HOUR,
    6 * HOUR,
    12 * HOUR,
    DAY,
    2 * DAY,
    7 * DAY,
];

/// The smallest size with which the range fits into `MAX_BUCKETS`.
pub fn bucket_size(first_ms: i64, last_ms: i64) -> i64 {
    let fits = |size: i64| last_ms.div_euclid(size) - first_ms.div_euclid(size) < MAX_BUCKETS;
    BUCKET_SIZES
        .into_iter()
        .find(|&size| fits(size))
        .unwrap_or_else(|| {
            let week = 7 * DAY;
            let weeks = last_ms.div_euclid(week) - first_ms.div_euclid(week) + 1;
            // One more bucket is touched when the range does not start on a limit.
            week * (weeks / (MAX_BUCKETS - 1) + 1)
        })
}

/// Collects the answer for `/api/pulses`.
pub struct PulseSummary {
    bucket_ms: i64,
    buckets: Vec<PulseBucket>,
    outages: Vec<Outage>,
    finder: OutageFinder,
    open: Option<OpenBucket>,
    hour: Hour,
    jitter: Vec<PulseJitter>,
    watched_ms: i64,
    last_watched_ms: Option<i64>,
    first_ms: i64,
    last_ms: i64,
}

impl PulseSummary {
    /// First and last time of the pulses that will follow. For `gateway_answers` see
    /// `OutageFinder::new`.
    pub fn new(first_ms: i64, last_ms: i64, gateway_answers: bool) -> Self {
        Self {
            bucket_ms: bucket_size(first_ms, last_ms),
            buckets: Vec::new(),
            outages: Vec::new(),
            finder: OutageFinder::new(gateway_answers),
            open: None,
            hour: Hour::default(),
            jitter: Vec::new(),
            watched_ms: 0,
            last_watched_ms: None,
            first_ms,
            last_ms,
        }
    }

    /// A pulse before or after the range. It only shows how long an outage at the edge
    /// really was. Returns whether the pings are lost up to here.
    pub fn push_outside(&mut self, pulse: &Pulse) -> bool {
        if let Some(OutageEvent::Ended(outage)) = self.finder.push(pulse) {
            self.outages.push(outage);
        }
        self.finder.lost.is_some()
    }

    /// Whether the last pings were lost, so that later ones matter for the outage.
    pub fn ends_lost(&self) -> bool {
        self.finder.lost.is_some()
    }

    pub fn push(&mut self, pulse: &Pulse) {
        self.push_outside(pulse);
        let start_ms = pulse.at_ms - pulse.at_ms.rem_euclid(self.bucket_ms);
        if self.open.as_ref().is_some_and(|b| b.start_ms != start_ms) {
            self.close_bucket();
        }
        let bucket = self.open.get_or_insert_with(|| OpenBucket {
            start_ms,
            ..OpenBucket::default()
        });
        bucket.gateway.push(pulse.gateway);
        bucket.isp_hop.push(pulse.isp_hop);
        bucket.internet.push(pulse.internet);
        bucket.computer.push(&pulse.computer);
        self.push_hour(pulse);
        self.push_watched(pulse);
    }

    fn push_hour(&mut self, pulse: &Pulse) {
        let number = pulse.at_ms.div_euclid(HOUR);
        if self.hour.number != number {
            let done = std::mem::take(&mut self.hour);
            self.jitter.extend(done.jitter());
            self.hour.number = number;
        }
        for (steps, reply) in
            self.hour
                .points
                .iter_mut()
                .zip([pulse.gateway, pulse.isp_hop, pulse.internet])
        {
            steps.push(reply);
        }
    }

    /// The time since the ping before, as long as the watch did not rest. The first one
    /// after a rest stands for its own minute.
    fn push_watched(&mut self, pulse: &Pulse) {
        if pulse.internet == PulseReply::NotTried {
            return;
        }
        let before = self.last_watched_ms.replace(pulse.at_ms);
        let step = before.map(|last| pulse.at_ms - last);
        self.watched_ms += step
            .filter(|ms| (0..=MAX_GAP_MS).contains(ms))
            .unwrap_or(MINUTE);
    }

    pub fn finish(mut self) -> ApiPulses {
        self.close_bucket();
        self.jitter.extend(self.hour.jitter());
        self.outages.extend(self.finder.finish());
        self.outages
            .retain(|o| o.last_lost_ms >= self.first_ms && o.first_lost_ms <= self.last_ms);
        ApiPulses {
            bucket_ms: self.bucket_ms,
            buckets: self.buckets,
            outages: self.outages,
            jitter: self.jitter,
            watched_ms: self.watched_ms,
        }
    }

    fn close_bucket(&mut self) {
        let Some(open) = self.open.take() else { return };
        let bucket = PulseBucket {
            start_ms: open.start_ms,
            gateway: open.gateway.stats(),
            isp_hop: open.isp_hop.stats(),
            internet: open.internet.stats(),
            computer: open.computer.stats(),
        };
        let pings = bucket.gateway.sent + bucket.isp_hop.sent + bucket.internet.sent;
        if pings > 0 || bucket.computer != ComputerStats::default() {
            self.buckets.push(bucket);
        }
    }
}

/// The pings of one clock hour: router, provider, internet.
#[derive(Default)]
struct Hour {
    number: i64,
    points: [Steps; 3],
}

impl Hour {
    /// `None` with too few pings to the internet to say how much they scatter.
    fn jitter(&self) -> Option<PulseJitter> {
        const ENOUGH: u32 = 20;
        // Some routers answer only a part of the pings.
        let [gateway, isp_hop, internet] = &self.points;
        let internet = internet.mean(ENOUGH)?;
        Some([
            gateway.mean(ENOUGH / 2),
            isp_hop.mean(ENOUGH / 2),
            Some(internet),
        ])
    }
}

/// Differences of neighbouring answers. Their mean is the jitter, as in a speed check.
#[derive(Default)]
struct Steps {
    last: Option<f64>,
    sum: f64,
    count: u32,
}

impl Steps {
    fn push(&mut self, reply: PulseReply) {
        let PulseReply::Ms(ms) = reply else { return };
        if let Some(last) = self.last.replace(ms) {
            self.sum += (ms - last).abs();
            self.count += 1;
        }
    }

    fn mean(&self, enough: u32) -> Option<f64> {
        let mean = self.sum / f64::from(self.count);
        // A hundredth of a millisecond is enough, and keeps the answer for a year small.
        (self.count >= enough).then(|| (mean * 100.0).round() / 100.0)
    }
}

#[derive(Default)]
struct OpenBucket {
    start_ms: i64,
    gateway: Replies,
    isp_hop: Replies,
    internet: Replies,
    computer: Readings,
}

/// The values of `Computer`, in its order.
#[derive(Default)]
struct Readings([Vec<f64>; 7]);

impl Readings {
    fn push(&mut self, c: &Computer) {
        let values = [
            c.cpu_pct,
            c.mem_used_pct,
            c.swap_used_mb.map(f64::from),
            c.tasks_waiting.map(f64::from),
            c.tasks_blocked.map(f64::from),
            c.cpu_wait_pct,
            c.mem_wait_pct,
        ];
        for (all, value) in self.0.iter_mut().zip(values) {
            all.extend(value);
        }
    }

    fn stats(self) -> ComputerStats {
        let [cpu, memory, swap, waiting, blocked, cpu_wait, mem_wait] = self.0.map(level);
        ComputerStats {
            cpu_pct: cpu,
            mem_used_pct: memory,
            swap_used_mb: swap,
            tasks_waiting: waiting,
            tasks_blocked: blocked,
            cpu_wait_pct: cpu_wait,
            mem_wait_pct: mem_wait,
        }
    }
}

fn level(mut values: Vec<f64>) -> Level {
    values.sort_unstable_by(f64::total_cmp);
    let tenths = |v: f64| (v * 10.0).round() / 10.0;
    Some((tenths(median(&values)?), tenths(p95(&values)?)))
}

fn median(sorted: &[f64]) -> Option<f64> {
    let n = sorted.len();
    let (a, b) = (sorted.get(n / 2)?, sorted.get(n.saturating_sub(1) / 2)?);
    Some((a + b) / 2.0)
}

/// Nearest rank: always a value that was really measured.
fn p95(sorted: &[f64]) -> Option<f64> {
    let rank = (sorted.len() * 95).div_ceil(100);
    sorted.get(rank.saturating_sub(1)).copied()
}

#[derive(Default)]
struct Replies {
    lost: u32,
    times: Vec<f64>,
}

impl Replies {
    fn push(&mut self, reply: PulseReply) {
        match reply {
            PulseReply::NotTried => {}
            PulseReply::Lost => self.lost += 1,
            PulseReply::Ms(ms) => self.times.push(ms),
        }
    }

    fn stats(mut self) -> PulseStats {
        self.times.sort_unstable_by(f64::total_cmp);
        PulseStats {
            sent: self.lost + self.times.len() as u32,
            lost: self.lost,
            median_ms: median(&self.times),
            p95_ms: p95(&self.times),
            max_ms: self.times.last().copied(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OutageEvent {
    /// The second ping in a row was lost.
    Started {
        first_lost_ms: i64,
    },
    Ended(Outage),
}

/// Finds outages in a stream of pulses.
pub struct OutageFinder {
    /// The router is known to answer pings, so silence from it means something.
    gateway_answers: bool,
    last_tried_ms: Option<i64>,
    lost: Option<LostRun>,
}

struct LostRun {
    first_ms: i64,
    last_ms: i64,
    pings: u32,
    gateway_tried: u32,
    gateway_lost: u32,
}

impl OutageFinder {
    /// `gateway_answers`: the router answered a ping at some time around the first pulse.
    /// Later answers are noticed.
    pub fn new(gateway_answers: bool) -> Self {
        Self {
            gateway_answers,
            last_tried_ms: None,
            lost: None,
        }
    }

    pub fn push(&mut self, pulse: &Pulse) -> Option<OutageEvent> {
        self.gateway_answers |= matches!(pulse.gateway, PulseReply::Ms(_));
        if pulse.internet == PulseReply::NotTried {
            return None;
        }
        let gap = self
            .last_tried_ms
            .replace(pulse.at_ms)
            // Before the last one: the clock was set back.
            .is_some_and(|last| pulse.at_ms < last || pulse.at_ms - last > MAX_GAP_MS);
        let answered = pulse.internet != PulseReply::Lost;
        let ended = if gap || answered {
            self.take_outage().map(OutageEvent::Ended)
        } else {
            None
        };
        if answered {
            return ended;
        }
        let started = self.count_lost(pulse);
        ended.or(started)
    }

    /// The outage that was still going on at the end.
    pub fn finish(mut self) -> Option<Outage> {
        self.take_outage()
    }

    fn count_lost(&mut self, pulse: &Pulse) -> Option<OutageEvent> {
        let run = self.lost.get_or_insert(LostRun {
            first_ms: pulse.at_ms,
            last_ms: pulse.at_ms,
            pings: 0,
            gateway_tried: 0,
            gateway_lost: 0,
        });
        run.last_ms = pulse.at_ms;
        run.pings += 1;
        run.gateway_tried += u32::from(pulse.gateway != PulseReply::NotTried);
        run.gateway_lost += u32::from(pulse.gateway == PulseReply::Lost);
        (run.pings == 2).then_some(OutageEvent::Started {
            first_lost_ms: run.first_ms,
        })
    }

    fn take_outage(&mut self) -> Option<Outage> {
        let run = self.lost.take().filter(|run| run.pings >= 2)?;
        // Most pings decide: a single lost one says little.
        let mostly_lost = run.gateway_lost * 2 > run.gateway_tried;
        Some(Outage {
            first_lost_ms: run.first_ms,
            last_lost_ms: run.last_ms,
            lost_pings: run.pings,
            gateway_lost: match (run.gateway_tried, mostly_lost) {
                (0, _) => None,
                (_, true) => self.gateway_answers.then_some(true),
                (_, false) => Some(false),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::PulseReply::{Lost, Ms, NotTried};
    use super::*;

    fn pulse(minute: i64, gateway: PulseReply, internet: PulseReply) -> Pulse {
        Pulse {
            at_ms: minute * MINUTE,
            gateway,
            isp_hop: NotTried,
            internet,
            computer: Computer::default(),
        }
    }

    fn summary(pulses: &[Pulse], gateway_answers: bool) -> ApiPulses {
        let first = pulses.first().map_or(0, |p| p.at_ms);
        let last = pulses.last().map_or(0, |p| p.at_ms);
        let mut summary = PulseSummary::new(first, last, gateway_answers);
        pulses.iter().for_each(|p| summary.push(p));
        summary.finish()
    }

    fn outage(first: i64, last: i64, lost_pings: u32, gateway_lost: Option<bool>) -> Outage {
        Outage {
            first_lost_ms: first * MINUTE,
            last_lost_ms: last * MINUTE,
            lost_pings,
            gateway_lost,
        }
    }

    #[test]
    fn bucket_size_keeps_the_number_of_buckets_low() {
        assert_eq!(bucket_size(0, 0), MINUTE);
        assert_eq!(bucket_size(0, 2_000 * MINUTE - 1), MINUTE);
        assert_eq!(bucket_size(0, 2_000 * MINUTE), 2 * MINUTE);
        assert_eq!(bucket_size(0, 365 * DAY), 6 * HOUR);
        for days in [1, 3, 30, 400, 9_000, 20_000, 200_000, 3_000_000] {
            for first in [-7, 0, 123_456_789] {
                let last = first + days * DAY;
                let size = bucket_size(first, last);
                let count = last.div_euclid(size) - first.div_euclid(size) + 1;
                assert!(count <= MAX_BUCKETS, "{days} days: {count}");
            }
        }
    }

    #[test]
    fn a_bucket_tells_how_busy_the_computer_was() {
        let busy = |minute, cpu: Option<f64>, waiting| Pulse {
            computer: Computer {
                cpu_pct: cpu,
                tasks_waiting: Some(waiting),
                ..Computer::default()
            },
            ..pulse(minute, NotTried, NotTried)
        };
        // Also without any ping. A missing value is not a zero.
        let one = summary(&[busy(0, None, 3)], false);
        assert_eq!(one.buckets.len(), 1);
        assert_eq!(one.buckets[0].computer.cpu_pct, None);
        assert_eq!(one.buckets[0].computer.tasks_waiting, Some((3.0, 3.0)));
        // Each value has its own place.
        let all = Pulse {
            computer: Computer {
                cpu_pct: Some(1.0),
                mem_used_pct: Some(2.0),
                swap_used_mb: Some(3),
                tasks_waiting: Some(4),
                tasks_blocked: Some(5),
                cpu_wait_pct: Some(6.0),
                mem_wait_pct: Some(7.0),
            },
            ..pulse(0, NotTried, NotTried)
        };
        let all = &summary(&[all], false).buckets[0].computer;
        let value = |level: Level| level.unwrap().0;
        assert_eq!(value(all.cpu_pct), 1.0);
        assert_eq!(value(all.mem_used_pct), 2.0);
        assert_eq!(value(all.swap_used_mb), 3.0);
        assert_eq!(value(all.tasks_waiting), 4.0);
        assert_eq!(value(all.tasks_blocked), 5.0);
        assert_eq!(value(all.cpu_wait_pct), 6.0);
        assert_eq!(value(all.mem_wait_pct), 7.0);
        // Three days make buckets of five minutes.
        let mut many: Vec<Pulse> = (0..5).map(|i| busy(i, Some(10.04 * i as f64), 1)).collect();
        many.push(busy(3 * 1_440, None, 0));
        let many = summary(&many, false);
        assert_eq!(many.buckets[0].computer.cpu_pct, Some((20.1, 40.2)));
        // Nothing known at all: no bucket.
        assert!(
            summary(&[pulse(0, NotTried, NotTried)], false)
                .buckets
                .is_empty()
        );
    }

    #[test]
    fn stats_count_only_what_was_tried() {
        let mut replies = Replies::default();
        for reply in [Ms(4.0), Lost, Ms(1.0), NotTried, Ms(2.0), Ms(9.0)] {
            replies.push(reply);
        }
        let expected = PulseStats {
            sent: 5,
            lost: 1,
            median_ms: Some(3.0),
            p95_ms: Some(9.0),
            max_ms: Some(9.0),
        };
        assert_eq!(replies.stats(), expected);

        let mut replies = Replies::default();
        (1..=100).rev().for_each(|i| replies.push(Ms(i.into())));
        let stats = replies.stats();
        assert_eq!((stats.median_ms, stats.p95_ms), (Some(50.5), Some(95.0)));
        assert_eq!(Replies::default().stats(), PulseStats::default());
    }

    #[test]
    fn buckets_are_aligned_and_empty_ones_left_out() {
        // 3000 minutes need buckets of two minutes.
        let pulses = [
            pulse(1, Ms(1.0), Ms(10.0)),
            pulse(2, Ms(2.0), Ms(20.0)),
            pulse(3, Ms(4.0), Lost),
            pulse(8, NotTried, NotTried),
            pulse(3_001, NotTried, Ms(5.0)),
        ];
        let result = summary(&pulses, true);
        assert_eq!(result.bucket_ms, 2 * MINUTE);
        let starts: Vec<i64> = result.buckets.iter().map(|b| b.start_ms / MINUTE).collect();
        assert_eq!(starts, [0, 2, 3_000]);
        let second = &result.buckets[1];
        assert_eq!((second.internet.sent, second.internet.lost), (2, 1));
        assert_eq!(second.internet.max_ms, Some(20.0));
        assert_eq!(second.gateway.median_ms, Some(3.0));
        assert_eq!(result.buckets[2].gateway, PulseStats::default());
        assert_eq!(result.outages, []);
    }

    #[test]
    fn two_lost_pings_in_a_row_are_an_outage() {
        let ok = |m| pulse(m, Ms(1.0), Ms(9.0));
        let line = |m| pulse(m, Ms(1.0), Lost);
        let home = |m| pulse(m, Lost, Lost);
        let pulses = [
            ok(0),
            line(1),
            ok(2),
            line(3),
            line(4),
            ok(5),
            home(6),
            home(7),
            line(8),
            ok(9),
            line(10),
            line(11),
        ];
        assert_eq!(
            summary(&pulses, false).outages,
            [
                outage(3, 4, 2, Some(false)),
                outage(6, 8, 3, Some(true)),
                outage(10, 11, 2, Some(false)),
            ]
        );
    }

    #[test]
    fn gap_ends_an_outage_and_is_none() {
        let lost = |m| pulse(m, NotTried, Lost);
        assert_eq!(summary(&[lost(0), lost(6), lost(12)], true).outages, []);
        assert_eq!(
            summary(&[lost(0), lost(1), lost(60), lost(65)], true).outages,
            [outage(0, 1, 2, None), outage(60, 65, 2, None)]
        );
        let ok = |m| pulse(m, NotTried, Ms(1.0));
        assert_eq!(summary(&[ok(0), ok(600)], true).outages, []);
    }

    #[test]
    fn pings_that_were_not_tried_neither_count_nor_end_an_outage() {
        let pulses = [
            pulse(0, Lost, Lost),
            pulse(1, Lost, NotTried),
            pulse(2, Lost, Lost),
        ];
        assert_eq!(
            summary(&pulses, true).outages,
            [outage(0, 2, 2, Some(true))]
        );
        // Silence of a router that never answers means nothing.
        assert_eq!(summary(&pulses, false).outages, [outage(0, 2, 2, None)]);
    }

    #[test]
    fn start_and_end_are_reported_once() {
        let mut finder = OutageFinder::new(true);
        let mut events = Vec::new();
        for m in 0..6 {
            let reply = if (1..=4).contains(&m) { Lost } else { Ms(1.0) };
            events.extend(finder.push(&pulse(m, Ms(1.0), reply)).map(|e| (m, e)));
        }
        let first_lost_ms = MINUTE;
        assert_eq!(
            events,
            [
                (2, OutageEvent::Started { first_lost_ms }),
                (5, OutageEvent::Ended(outage(1, 4, 4, Some(false)))),
            ]
        );
    }

    #[test]
    fn clock_set_back_ends_an_outage_like_a_gap() {
        let mut finder = OutageFinder::new(true);
        let mut events = Vec::new();
        for m in [100, 101, 40, 41, 42] {
            events.extend(finder.push(&pulse(m, Ms(1.0), Lost)));
        }
        let start = |m| OutageEvent::Started {
            first_lost_ms: m * MINUTE,
        };
        let first = OutageEvent::Ended(outage(100, 101, 2, Some(false)));
        assert_eq!(events, [start(100), first, start(40)]);
        assert_eq!(finder.finish(), Some(outage(40, 42, 3, Some(false))));
    }

    #[test]
    fn the_same_pings_give_the_same_jitter_for_every_range() {
        let spiky = |i: i64| i % 10 == 7;
        let all: Vec<Pulse> = (0..30 * 1_440)
            .map(|i| Pulse {
                at_ms: i * MINUTE,
                gateway: Ms(if spiky(i) { 60.0 } else { 2.0 }),
                isp_hop: if i % 2 == 0 { Lost } else { Ms(8.0) },
                internet: Ms(if spiky(i) { 70.0 } else { 12.0 }),
                computer: Computer::default(),
            })
            .collect();
        for days in [1, 7, 30] {
            let result = summary(&all[..days * 1_440], true);
            assert_eq!(result.jitter.len(), days * 24, "one per hour");
            // 12 steps of 58 ms among 59.
            for hour in &result.jitter {
                assert_eq!(*hour, [Some(11.8), Some(0.0), Some(11.8)]);
            }
            assert_eq!(result.watched_ms, days as i64 * DAY);
        }
    }

    #[test]
    fn hours_with_few_pings_and_silent_routers_have_no_jitter() {
        let hour =
            |tried: i64| -> Vec<Pulse> { (0..tried).map(|i| pulse(i, Lost, Ms(9.0))).collect() };
        assert!(summary(&hour(20), true).jitter.is_empty());
        assert_eq!(summary(&hour(21), true).jitter, [[None, None, Some(0.0)]]);
    }

    #[test]
    fn only_watched_time_counts() {
        let ok = |m| pulse(m, Ms(1.0), Ms(1.0));
        let away = |m| pulse(m, Ms(1.0), NotTried);
        assert_eq!(summary(&[away(0), away(1)], true).watched_ms, 0);
        // Three minutes, a night without the computer, then a short rest for a check.
        let watched = summary(&[ok(0), ok(1), ok(2), ok(600), ok(603)], true).watched_ms;
        assert_eq!(watched, 7 * MINUTE);
    }
}
