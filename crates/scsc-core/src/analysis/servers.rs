// SPDX-License-Identifier: GPL-3.0-or-later
//! Does the test server matter?

use std::collections::{BTreeMap, BTreeSet};

use super::connection::by_connection;
use super::{Metric, Spread, kruskal_wallis, median};
use crate::{Measurement, Phase};

/// Servers with fewer checks are shown but not compared.
pub const MIN_SERVER_CHECKS: usize = 10;
/// Difference between two medians that a person would care about.
const SIZEABLE: f64 = 0.1;
/// Highest accepted chance that equal servers look this different.
const CHANCE: f64 = 0.01;

#[derive(Debug, Clone, PartialEq)]
pub struct ServerStat {
    pub name: String,
    pub spread: Spread,
    /// Median idle ping; only for downloads, because the ping goes to that server.
    pub ping_ms: Option<f64>,
    /// Against the usual speed of the servers on the same connections, while this one was in
    /// use. `None` when there is no connection with enough checks of this and another server.
    pub diff_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerVerdict {
    NotEnoughData,
    /// No difference that is both sizeable and clear.
    No,
    Yes {
        best: String,
        worst: String,
        /// How much slower the worst is, in percent of the best.
        gap_pct: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerReport {
    /// Fastest first.
    pub rows: Vec<ServerStat>,
    /// Median of all checks; `None` with several connections, where it means nothing.
    pub overall_mbps: Option<f64>,
    pub verdict: ServerVerdict,
}

#[derive(Default)]
struct Group {
    speeds: Vec<f64>,
    pings: Vec<f64>,
}

/// Time and speed of the checks of one server on one connection.
type Uses = Vec<(i64, f64)>;
/// Only connections are compared that used at least two servers: a server that was only used at
/// home and one that was only used at work differ by the line.
type Lines<'a> = Vec<BTreeMap<&'a str, Uses>>;

fn lines<'a>(checks: &[&'a Measurement], phase: Phase) -> Lines<'a> {
    let mut lines = Lines::new();
    for connection in by_connection(checks, Metric::speed(phase)) {
        let mut servers: BTreeMap<&str, Uses> = BTreeMap::new();
        for (m, mbps) in connection {
            if let Some(server) = server(m, phase) {
                let own = servers.entry(server).or_default();
                own.push((m.started_at_ms, mbps));
            }
        }
        servers.retain(|_, uses| uses.len() >= MIN_SERVER_CHECKS);
        lines.push(servers);
    }
    lines
}

/// First and last check.
fn in_use(uses: &Uses) -> (i64, i64) {
    let times = || uses.iter().map(|u| u.0);
    (times().min().unwrap_or(0), times().max().unwrap_or(0))
}

/// The speeds within a time; `None` when they are too few.
fn during(uses: &Uses, (from, to): (i64, i64)) -> Option<Vec<f64>> {
    let inside = uses.iter().filter(|u| (from..=to).contains(&u.0));
    let speeds: Vec<f64> = inside.map(|u| u.1).collect();
    (speeds.len() >= MIN_SERVER_CHECKS).then_some(speeds)
}

/// Median share of what all servers usually reached while this one was in use.
fn share(lines: &Lines, name: &str) -> Option<f64> {
    let mut shares = Vec::new();
    for servers in lines {
        let Some(own) = servers.get(name) else {
            continue;
        };
        let time = in_use(own);
        let medians: Vec<f64> = servers
            .values()
            .filter_map(|uses| median(during(uses, time)?))
            .collect();
        // Each server has the same weight, however often it was used.
        let usual = median(medians.iter().copied()).filter(|v| *v > 0.0 && medians.len() >= 2);
        if let Some(usual) = usual {
            shares.extend(own.iter().map(|(_, v)| v / usual));
        }
    }
    median(shares)
}

/// The speeds of two servers as shares of what both reached together, from the time when both
/// were in use: the line may have been another one before or after it.
fn pair(lines: &Lines, a: &str, b: &str) -> Option<[Vec<f64>; 2]> {
    let mut shares = [Vec::new(), Vec::new()];
    for servers in lines {
        let (Some(a), Some(b)) = (servers.get(a), servers.get(b)) else {
            continue;
        };
        let ((from_a, to_a), (from_b, to_b)) = (in_use(a), in_use(b));
        let both = (from_a.max(from_b), to_a.min(to_b));
        let (Some(a), Some(b)) = (during(a, both), during(b, both)) else {
            continue;
        };
        let usual = median(
            [&a, &b]
                .into_iter()
                .filter_map(|v| median(v.iter().copied())),
        );
        if let Some(usual) = usual.filter(|v| *v > 0.0) {
            for (all, own) in shares.iter_mut().zip([a, b]) {
                all.extend(own.iter().map(|v| v / usual));
            }
        }
    }
    (!shares[0].is_empty()).then_some(shares)
}

fn server(m: &Measurement, phase: Phase) -> Option<&str> {
    match phase {
        Phase::Download => m.download_server.as_deref(),
        Phase::Upload => m.upload_server.as_deref(),
    }
}

pub fn by_server(checks: &[&Measurement], phase: Phase) -> ServerReport {
    let metric = Metric::speed(phase);
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for m in checks {
        let (Some(server), Some(mbps)) = (server(m, phase), metric.of_idle(m)) else {
            continue;
        };
        let group = groups.entry(server).or_default();
        group.speeds.push(mbps);
        if phase == Phase::Download {
            group.pings.extend(Metric::Ping.of(m));
        }
    }
    let lines = lines(checks, phase);
    let single = by_connection(checks, metric).len() == 1;
    let speeds = groups.values().flat_map(|g| g.speeds.iter().copied());
    let overall_mbps = median(speeds).filter(|_| single);
    let mut rows: Vec<ServerStat> = groups
        .into_iter()
        .filter_map(|(name, group)| {
            let spread = Spread::of(group.speeds)?;
            Some(ServerStat {
                name: name.to_string(),
                spread,
                ping_ms: median(group.pings),
                diff_pct: share(&lines, name).map(|s| (s - 1.0) * 100.0),
            })
        })
        .collect();
    // Servers that can be compared come first.
    let rank = |r: &ServerStat| (r.diff_pct.unwrap_or(f64::NEG_INFINITY), r.spread.median);
    rows.sort_by(|a, b| {
        let (a, b) = (rank(a), rank(b));
        b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1))
    });
    ServerReport {
        rows,
        overall_mbps,
        verdict: compare(&lines),
    }
}

/// Looks for the two servers with the largest gap that is clear by itself. The limit for a pair
/// is divided by the number of pairs, because among many pairs some differ by chance.
fn compare(lines: &Lines) -> ServerVerdict {
    let names: BTreeSet<&str> = lines.iter().flat_map(|l| l.keys().copied()).collect();
    let names: Vec<&str> = names.into_iter().collect();
    let mut pairs = Vec::new();
    for (i, a) in names.iter().enumerate() {
        for b in &names[i + 1..] {
            pairs.extend(pair(lines, a, b).map(|shares| ([*a, *b], shares)));
        }
    }
    if pairs.is_empty() {
        return ServerVerdict::NotEnoughData;
    }
    let mut verdict = ServerVerdict::No;
    let mut largest = SIZEABLE;
    for ([a, b], shares) in &pairs {
        let [of_a, of_b] = shares
            .each_ref()
            .map(|s| median(s.iter().copied()).unwrap_or_default());
        let (best, worst) = if of_a >= of_b { (a, b) } else { (b, a) };
        let gap = 1.0 - of_a.min(of_b) / of_a.max(of_b);
        let clear =
            || kruskal_wallis(shares).is_some_and(|(_, p)| p * (pairs.len() as f64) < CHANCE);
        if gap > largest && clear() {
            largest = gap;
            verdict = ServerVerdict::Yes {
                best: best.to_string(),
                worst: worst.to_string(),
                gap_pct: gap * 100.0,
            };
        }
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{on_server, refs};

    /// On a line without any speed there is no usual speed to compare the servers with.
    #[test]
    fn servers_without_any_speed_are_shown_but_not_compared() {
        let mut checks = on_server("a", &[0.0; MIN_SERVER_CHECKS]);
        checks.extend(on_server("b", &[0.0; MIN_SERVER_CHECKS]));
        let report = by_server(&refs(&checks), Phase::Download);
        let rows: Vec<_> = report
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.spread.median, r.diff_pct))
            .collect();
        assert_eq!(rows, [("a", 0.0, None), ("b", 0.0, None)]);
        assert_eq!(report.verdict, ServerVerdict::NotEnoughData);
    }
}
