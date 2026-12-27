// SPDX-License-Identifier: GPL-3.0-or-later
//! Does the test server matter?

use std::collections::BTreeMap;

use super::{Metric, Spread, change_pct, kruskal_wallis, median};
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
    /// Median against the median of the checks on all servers.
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
    pub overall_mbps: Option<f64>,
    pub verdict: ServerVerdict,
}

#[derive(Default)]
struct Group {
    speeds: Vec<f64>,
    pings: Vec<f64>,
}

pub fn by_server(checks: &[&Measurement], phase: Phase) -> ServerReport {
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for m in checks {
        let server = match phase {
            Phase::Download => m.download_server.as_deref(),
            Phase::Upload => m.upload_server.as_deref(),
        };
        let (Some(server), Some(mbps)) = (server, Metric::speed(phase).of_idle(m)) else {
            continue;
        };
        let group = groups.entry(server).or_default();
        group.speeds.push(mbps);
        if phase == Phase::Download {
            group.pings.extend(Metric::Ping.of(m));
        }
    }
    let overall_mbps = median(groups.values().flat_map(|g| g.speeds.iter().copied()));
    let verdict = compare(&groups);
    let mut rows: Vec<ServerStat> = groups
        .into_iter()
        .filter_map(|(name, group)| {
            let spread = Spread::of(group.speeds)?;
            Some(ServerStat {
                name: name.to_string(),
                spread,
                ping_ms: median(group.pings),
                diff_pct: overall_mbps.and_then(|all| change_pct(spread.median, all)),
            })
        })
        .collect();
    rows.sort_by(|a, b| b.spread.median.total_cmp(&a.spread.median));
    ServerReport {
        rows,
        overall_mbps,
        verdict,
    }
}

/// First asks whether the servers differ at all, then looks for the pair with the largest
/// gap that is clear by itself. The limit for a pair is divided by the number of pairs,
/// because among many pairs some differ by chance.
fn compare(groups: &BTreeMap<&str, Group>) -> ServerVerdict {
    let mut known: Vec<(&str, f64, &Vec<f64>)> = groups
        .iter()
        .filter(|(_, g)| g.speeds.len() >= MIN_SERVER_CHECKS)
        .filter_map(|(name, g)| Some((*name, median(g.speeds.iter().copied())?, &g.speeds)))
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
