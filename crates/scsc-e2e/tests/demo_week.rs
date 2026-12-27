// SPDX-License-Identifier: GPL-3.0-or-later
//! The demo data moves with the clock: another hour or weekday gives other checks. The browser
//! tests see only the hour in which they run, so this looks at hours of the whole week.

use std::thread;

use jiff::tz::TimeZone;
use scsc::demo;
use scsc_core::analysis::{
    Factor, Filter, MainOrigin, Origin, Period, PhaseSummary, ReferenceKind, References,
    ServerVerdict, Settings, Trend, by_server, connections, earlier_from, jitter_factors,
    jitter_origins, last_day, pulse_origins, summarize,
};
use scsc_core::pulse::PulseSummary;
use scsc_core::{ConnType, Measurement, Phase, Pulse, Status};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// A Monday, 0 h UTC.
const MONDAY: i64 = 19_674 * DAY;
/// The same as in `scsc demo`.
const SEED: u64 = 1;
/// All 168 hours take too long in a debug build. Steps of 5 reach each hour of the day and each
/// weekday; 1 looks at every hour.
const STEP: usize = 5;
/// Hours of the week in which the last 7 days show slowest hours in neither direction. A browser
/// test that expected them there failed.
const HARD: [i64; 7] = [21, 59, 86, 111, 137, 158, 165];
const FIBRE: &str = "Example Fibre";

/// What the page knows at one moment.
struct Seen<'a> {
    all: &'a [&'a Measurement],
    now: i64,
}

fn pick<'a>(checks: &[&'a Measurement], filter: &Filter) -> Vec<&'a Measurement> {
    let fits = checks.iter().filter(|m| filter.matches(m));
    fits.copied().collect()
}

impl<'a> Seen<'a> {
    fn between(&self, from: i64, to: i64) -> Vec<&'a Measurement> {
        let time = Filter {
            from_ms: Some(from),
            to_ms: Some(to),
            ..Filter::default()
        };
        pick(self.all, &time)
    }

    fn last(&self, days: i64) -> Vec<&'a Measurement> {
        self.between(self.now - days * DAY, self.now)
    }

    fn before(&self, days: i64) -> Vec<&'a Measurement> {
        let from = self.now - days * DAY;
        self.between(earlier_from(from, self.now), from - 1)
    }

    /// Download and upload, as the page sums them up for the last days.
    fn summaries(&self, days: i64) -> [PhaseSummary; 2] {
        let (now, before) = (self.last(days), self.before(days));
        [Phase::Download, Phase::Upload]
            .map(|p| summarize(&now, Some(&before), p, &Settings::default()))
    }

    /// Statements that change with the time of the visit. False ones are named.
    fn moment(&self) -> Vec<&'static str> {
        let usual = Settings::default();
        let day = |phase, set: &Settings| last_day(self.all, phase, set, self.now);
        let week = self.summaries(7);
        let quarter = self.summaries(90);
        let current = connections(&self.last(7));
        let one = Settings {
            contract_down_mbps: Some(1000.0),
            contract_for: current.iter().take(1).cloned().collect(),
            ..Settings::default()
        };
        let every = Settings {
            contract_for: connections(self.all),
            ..one.clone()
        };
        let (now, before) = (self.last(7), self.before(7));
        let mixed = References::of(&now, Some(&before), Phase::Download, &one);
        let kind = |k| mixed.list().iter().filter(|u| u.base.kind == k).count();
        let wifi = |u: &scsc_core::analysis::Usual| u.connection.conn_type == ConnType::Wifi;
        let newest = now.iter().rfind(|m| m.status == Status::Ok);
        failed([
            (
                "the headline knows both directions",
                day(Phase::Download, &usual).is_some() && day(Phase::Upload, &usual).is_some(),
            ),
            (
                "a contract of 1000 is not reached",
                day(Phase::Download, &every).is_some_and(|d| {
                    d.trend == Trend::Slower && d.base.kind == ReferenceKind::Contract
                }),
            ),
            (
                "one contract, and wifi among the three connections that are named",
                kind(ReferenceKind::Contract) == 1 && mixed.list().iter().take(3).any(wifi),
            ),
            (
                "week: usual speeds, and how many checks were slow and usually are",
                week.iter().all(|s| {
                    let known = s.share.percent().is_some() && s.usually_slow_pct.is_some();
                    known && !s.usual.list().is_empty()
                }),
            ),
            (
                "month: slowest hours",
                self.summaries(30).iter().any(|s| s.slowest_hours.is_some()),
            ),
            (
                "quarter: nothing earlier to compare with",
                quarter
                    .iter()
                    .all(|s| s.usual.period == Period::Before && s.share.percent().is_none()),
            ),
            (
                "the newest complete check is on the new provider",
                newest.is_some_and(|m| m.isp.as_deref() == Some(FIBRE)),
            ),
        ])
    }
}

fn failed<const N: usize>(statements: [(&'static str, bool); N]) -> Vec<&'static str> {
    let wrong = statements.into_iter().filter(|(_, holds)| !holds);
    wrong.map(|(what, _)| what).collect()
}

/// Statements about the whole time.
fn whole(all: &[&Measurement]) -> Vec<&'static str> {
    let set = Settings::default();
    let fibre = Filter {
        isp: Some(FIBRE.into()),
        ..Filter::default()
    };
    let fibre = pick(all, &fibre);
    let verdict = |checks: &[&Measurement], phase| by_server(checks, phase).verdict;
    let slow_one = |v| matches!(v, ServerVerdict::Yes { worst, .. } if worst == demo::SLOW_SERVER);
    let at = |name: &str| {
        let point = Filter {
            access_point: Some(name.into()),
            ..Filter::default()
        };
        pick(all, &point)
    };
    let (far, near) = (at("3c:07"), at("3c:01"));
    let place = |checks: &[&Measurement]| jitter_origins(checks, &set).main();
    let factors = jitter_factors(all).found;
    let evening = |f: &scsc_core::analysis::FactorResult| {
        // The page writes the sentence only for a factor that mirrors no other one.
        f.factor == Factor::TimeOfDay && f.mirrors.is_none() && f.worse.label == "evening (18-24 h)"
    };
    failed([
        (
            "all: the server matters for the download",
            slow_one(verdict(all, Phase::Download)),
        ),
        (
            "new provider: the server matters for the download",
            slow_one(verdict(&fibre, Phase::Download)),
        ),
        (
            "new provider: no difference for the upload",
            verdict(&fibre, Phase::Upload) == ServerVerdict::No,
        ),
        (
            "wifi signal, repeated frames and time of day go with jitter",
            [Factor::Signal, Factor::Retries, Factor::TimeOfDay]
                .iter()
                .all(|wanted| factors.iter().any(|f| f.factor == *wanted)),
        ),
        (
            "far access point: jitter starts at home",
            place(&far) == MainOrigin::From(Origin::HomeNetwork),
        ),
        (
            "near access point: jitter starts at the provider",
            place(&near) == MainOrigin::From(Origin::ProviderLine),
        ),
        (
            "near access point: evenings are the worst",
            jitter_factors(&near).found.iter().any(evening),
        ),
    ])
}

/// The outage tile tells the pings of a week from those of the whole time by the watched days.
fn watched(pulses: &[Pulse], now: i64) -> Vec<&'static str> {
    let part = |days: i64| {
        let from = now - days * DAY;
        let inside = || pulses.iter().filter(|p| p.at_ms >= from && p.at_ms <= now);
        let last = inside().next_back().map_or(now, |p| p.at_ms);
        let mut summary = PulseSummary::new(from, last, true);
        inside().for_each(|p| summary.push(p));
        summary.finish()
    };
    let (week, all) = (part(7), part(61));
    failed([
        (
            "a week is watched for 6 or 7 days",
            (6..=7).contains(&(week.watched_ms / DAY)),
        ),
        (
            "all is watched for 59 or 60 days",
            (59..=60).contains(&(all.watched_ms / DAY)),
        ),
        (
            "whole hours are watched for jitter",
            pulse_origins(&all.jitter, &Settings::default()).total() > 0,
        ),
    ])
}

fn problems(hour: i64) -> Vec<String> {
    let end = MONDAY + hour * HOUR;
    let demo = demo::generate(end, &TimeZone::UTC, SEED);
    let all: Vec<&Measurement> = demo.checks.iter().map(|c| &c.measurement).collect();
    let mut wrong = whole(&all);
    // The data is the same during the hour, but the last days begin later and later.
    let late = end + HOUR - 1;
    for now in [end, late] {
        wrong.extend(Seen { all: &all, now }.moment());
    }
    wrong.extend(watched(&demo.pulses, late));
    let name = |what| format!("day {}, {} h: {what}", hour / 24 + 1, hour % 24);
    wrong.into_iter().map(name).collect()
}

// REQ-009, REQ-010, REQ-013
#[test]
fn what_the_browser_tests_expect_holds_at_any_hour_of_the_week() {
    const THREADS: usize = 4;
    let mut hours: Vec<i64> = (0..168).step_by(STEP).chain(HARD).collect();
    hours.sort_unstable();
    hours.dedup();
    let part = |i| hours.iter().skip(i).step_by(THREADS).copied();
    let wrong: Vec<String> = thread::scope(|scope| {
        let run = |i| scope.spawn(move || part(i).flat_map(problems).collect());
        let parts: [_; THREADS] = std::array::from_fn(run);
        let done = parts.map(|p| -> Vec<String> { p.join().expect("no panic in a thread") });
        done.concat()
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}
