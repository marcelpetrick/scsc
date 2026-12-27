// SPDX-License-Identifier: GPL-3.0-or-later

//! Buckets and outages from the every-minute watch.
//!
//! Everything takes the pulses one by one in order of time, so that a year of them
//! never has to be in memory at once.

use crate::model::{ApiPulses, Outage, Pulse, PulseBucket, PulseReply, PulseStats};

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
    }

    pub fn finish(mut self) -> ApiPulses {
        self.close_bucket();
        self.outages.extend(self.finder.finish());
        self.outages
            .retain(|o| o.last_lost_ms >= self.first_ms && o.first_lost_ms <= self.last_ms);
        ApiPulses {
            bucket_ms: self.bucket_ms,
            buckets: self.buckets,
            outages: self.outages,
        }
    }

    fn close_bucket(&mut self) {
        let Some(open) = self.open.take() else { return };
        let bucket = PulseBucket {
            start_ms: open.start_ms,
            gateway: open.gateway.stats(),
            isp_hop: open.isp_hop.stats(),
            internet: open.internet.stats(),
        };
        if bucket.gateway.sent + bucket.isp_hop.sent + bucket.internet.sent > 0 {
            self.buckets.push(bucket);
        }
    }
}

#[derive(Default)]
struct OpenBucket {
    start_ms: i64,
    gateway: Replies,
    isp_hop: Replies,
    internet: Replies,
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
        let n = self.times.len();
        let at = |i: usize| self.times.get(i).copied();
        PulseStats {
            sent: self.lost + n as u32,
            lost: self.lost,
            median_ms: at(n / 2)
                .zip(at(n.saturating_sub(1) / 2))
                .map(|(a, b)| (a + b) / 2.0),
            // Nearest rank: always a value that was really measured.
            p95_ms: at((n * 95).div_ceil(100).saturating_sub(1)),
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
}
