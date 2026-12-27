// SPDX-License-Identifier: GPL-3.0-or-later
//! Does the test server matter?

use std::collections::BTreeMap;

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
    /// Against the usual speed of the servers on the same connections. `None` when there is
    /// no connection with enough checks of this and of another server.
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

type Speeds<'a> = BTreeMap<&'a str, Vec<f64>>;

/// Speeds as shares of what the servers usually reach on the same connection. Only
/// connections with at least two servers to compare count: a server that was only used at
/// home and one that was only used at work differ by the line.
fn relative<'a>(checks: &[&'a Measurement], phase: Phase) -> Speeds<'a> {
    let mut shares = Speeds::new();
    for connection in by_connection(checks, Metric::speed(phase)) {
        let mut servers = Speeds::new();
        for (m, mbps) in connection {
            if let Some(server) = server(m, phase) {
                servers.entry(server).or_default().push(mbps);
            }
        }
        servers.retain(|_, speeds| speeds.len() >= MIN_SERVER_CHECKS);
        // Each server has the same weight, however often it was used.
        let usual = median(servers.values().filter_map(|s| median(s.iter().copied())));
        let Some(usual) = usual.filter(|v| *v > 0.0 && servers.len() >= 2) else {
            continue;
        };
        for (server, speeds) in servers {
            let own = shares.entry(server).or_default();
            own.extend(speeds.iter().map(|v| v / usual));
        }
    }
    shares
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
    let shares = relative(checks, phase);
    let single = by_connection(checks, metric).len() == 1;
    let speeds = groups.values().flat_map(|g| g.speeds.iter().copied());
    let overall_mbps = median(speeds).filter(|_| single);
    let mut rows: Vec<ServerStat> = groups
        .into_iter()
        .filter_map(|(name, group)| {
            let spread = Spread::of(group.speeds)?;
            let share = shares.get(name).and_then(|s| median(s.iter().copied()));
            Some(ServerStat {
                name: name.to_string(),
                spread,
                ping_ms: median(group.pings),
                diff_pct: share.map(|s| (s - 1.0) * 100.0),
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
        verdict: compare(&shares),
    }
}

/// First asks whether the servers differ at all, then looks for the pair with the largest
/// gap that is clear by itself. The limit for a pair is divided by the number of pairs,
/// because among many pairs some differ by chance.
fn compare(shares: &Speeds) -> ServerVerdict {
    let mut known: Vec<(&str, f64, &Vec<f64>)> = shares
        .iter()
        .filter_map(|(name, s)| Some((*name, median(s.iter().copied())?, s)))
        .collect();
    if known.len() < 2 {
        return ServerVerdict::NotEnoughData;
    }
    let all: Vec<Vec<f64>> = known.iter().map(|k| k.2.clone()).collect();
    if kruskal_wallis(&all).is_none_or(|(_, p)| p >= CHANCE) {
        return ServerVerdict::No;
    }
    known.sort_by(|a, b| b.1.total_cmp(&a.1));
    let pairs = known.len() * (known.len() - 1) / 2;
    let mut verdict = ServerVerdict::No;
    let mut largest = SIZEABLE;
    for (i, best) in known.iter().enumerate() {
        for worst in &known[i + 1..] {
            let gap = 1.0 - worst.1 / best.1;
            let clear = || {
                kruskal_wallis(&[best.2.clone(), worst.2.clone()])
                    .is_some_and(|(_, p)| p * (pairs as f64) < CHANCE)
            };
            if gap > largest && clear() {
                largest = gap;
                verdict = ServerVerdict::Yes {
                    best: best.0.to_string(),
                    worst: worst.0.to_string(),
                    gap_pct: gap * 100.0,
                };
            }
        }
    }
    verdict
}
