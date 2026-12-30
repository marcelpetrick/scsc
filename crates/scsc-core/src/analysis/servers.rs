// SPDX-License-Identifier: GPL-3.0-or-later
//! Does the test server matter?

use std::collections::{BTreeMap, BTreeSet};

use super::connection::{Lines as Wifis, on_lines};
use super::{Connection, Metric, Spread, kruskal_wallis, median};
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
    /// Median idle ping to this server; only for downloads, because the ping goes to the first
    /// download server of a check.
    pub ping_ms: Option<f64>,
    /// Against the usual speed of the servers on the same connections, each over the time that
    /// it was in use together with this one. `None` when there is no connection with enough
    /// checks of this and another server in the same time.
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

fn lines<'a>(checks: &[&'a Measurement], known: &[Connection], phase: Phase) -> Lines<'a> {
    let mut lines = Lines::new();
    let wifis = Wifis::of(checks.iter().copied(), known);
    for connection in on_lines(checks, Metric::speed(phase), &wifis) {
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

/// The speeds of two servers from the time when both were in use: the line may have been another
/// one before or after it.
fn together(a: &Uses, b: &Uses) -> Option<[Vec<f64>; 2]> {
    let ((from_a, to_a), (from_b, to_b)) = (in_use(a), in_use(b));
    let both = (from_a.max(from_b), to_a.min(to_b));
    Some([during(a, both)?, during(b, both)?])
}

/// Median share of the usual speed of all servers. Each other server is compared only over the
/// time that it has in common with this one.
fn share(lines: &Lines, name: &str) -> Option<f64> {
    let mut shares = Vec::new();
    for servers in lines {
        let Some(own) = servers.get(name) else {
            continue;
        };
        let others = servers.iter().filter(|(other, _)| **other != name);
        let pairs: Vec<(Vec<f64>, f64, f64)> = others
            .filter_map(|(_, uses)| {
                let [own, other] = together(own, uses)?;
                let (middle, other) = (median(own.iter().copied())?, median(other)?);
                (middle + other > 0.0).then_some((own, middle, other))
            })
            .collect();
        // This server is 1. Each server has the same weight, however often it was used.
        let levels = pairs.iter().map(|(_, own, other)| other / own);
        let usual = median(levels.chain([1.0])).unwrap_or(1.0);
        for (speeds, middle, _) in &pairs {
            shares.extend(speeds.iter().map(|v| match *middle > 0.0 {
                true => v / middle / usual,
                false => 0.0,
            }));
        }
    }
    median(shares)
}

/// The speeds of two servers as shares of what both reached together.
fn pair(lines: &Lines, a: &str, b: &str) -> Option<[Vec<f64>; 2]> {
    let mut shares = [Vec::new(), Vec::new()];
    for servers in lines {
        let (Some(a), Some(b)) = (servers.get(a), servers.get(b)) else {
            continue;
        };
        let Some(both) = together(a, b) else {
            continue;
        };
        let usual = median(both.iter().filter_map(|v| median(v.iter().copied())));
        if let Some(usual) = usual.filter(|v| *v > 0.0) {
            for (all, own) in shares.iter_mut().zip(both) {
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

/// Where the ping of a check went to, without the method in brackets.
fn ping_host(m: &Measurement) -> Option<&str> {
    let target = m.ping_target.as_deref()?;
    Some(target.split_once(" (").map_or(target, |(host, _)| host))
}

/// Whether the error text says anything against the ping or the download.
fn idle_problem(m: &Measurement) -> bool {
    let mut problems = m.error.iter().flat_map(|e| e.split("; "));
    problems.any(|p| !p.starts_with("upload: "))
}

/// The servers with the hosts they were pinged at. A spare server that steps in for the ping or
/// for the download leaves an error text, so without one both belong to the same server.
fn own_hosts<'a>(checks: &[&'a Measurement]) -> BTreeSet<(&'a str, &'a str)> {
    checks
        .iter()
        .filter(|m| !idle_problem(m))
        .filter_map(|m| Some((server(m, Phase::Download)?, ping_host(m)?)))
        .collect()
}

pub fn by_server(checks: &[&Measurement], phase: Phase) -> ServerReport {
    by_server_of_part(checks, &[], phase)
}

/// The same for a part of the checks. `known`: the `known_wifis` of all of them.
pub fn by_server_of_part(
    checks: &[&Measurement],
    known: &[Connection],
    phase: Phase,
) -> ServerReport {
    let metric = Metric::speed(phase);
    let hosts = own_hosts(checks);
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for m in checks {
        let (Some(server), Some(mbps)) = (server(m, phase), metric.of_idle(m)) else {
            continue;
        };
        let group = groups.entry(server).or_default();
        group.speeds.push(mbps);
        let own_ping =
            || !idle_problem(m) || ping_host(m).is_some_and(|h| hosts.contains(&(server, h)));
        if phase == Phase::Download && own_ping() {
            group.pings.extend(Metric::Ping.of(m));
        }
    }
    let lines = lines(checks, known, phase);
    // One entry for each connection.
    let single = lines.len() == 1;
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
    use crate::analysis::tests::{HOUR, MONDAY, check, on_server, refs};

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

    /// The checks of a server that begin some hours later.
    fn later(server: &str, hours: i64, speeds: &[f64]) -> Vec<Measurement> {
        let mut checks = on_server(server, speeds);
        for m in &mut checks {
            m.started_at_ms += hours * HOUR;
        }
        checks
    }

    fn rows(checks: &[Measurement]) -> Vec<(String, i64)> {
        let report = by_server(&refs(checks), Phase::Download);
        let row = |r: ServerStat| (r.name, r.diff_pct.unwrap().round() as i64);
        report.rows.into_iter().map(row).collect()
    }

    fn named(expected: &[(&str, i64)]) -> Vec<(String, i64)> {
        expected.iter().map(|(n, d)| (n.to_string(), *d)).collect()
    }

    // REQ-009
    /// Server a was also in use when the line was twice as fast. That is not its merit.
    #[test]
    fn the_rows_of_the_servers_agree_with_the_verdict() {
        let mut checks = on_server("a", &[[100.0; 60].as_slice(), &[50.0; 30]].concat());
        checks.extend(later("b", 60, &[60.0; 30]));
        let ServerVerdict::Yes { best, worst, .. } =
            by_server(&refs(&checks), Phase::Download).verdict
        else {
            panic!("b is faster")
        };
        assert_eq!((best.as_str(), worst.as_str()), ("b", "a"));
        assert_eq!(rows(&checks), named(&[("b", 9), ("a", -9)]));
    }

    /// Servers in use at the same time are compared with the middle one of them all.
    #[test]
    fn a_row_is_compared_with_all_servers_of_its_time() {
        let mut checks = on_server("a", &[110.0; 20]);
        checks.extend(on_server("b", &[100.0; 20]));
        checks.extend(on_server("c", &[60.0; 20]));
        assert_eq!(rows(&checks), named(&[("a", 10), ("b", 0), ("c", -40)]));
        let mut checks = on_server("a", &[50.0; 20]);
        checks.extend(on_server("dead", &[0.0; 20]));
        assert_eq!(rows(&checks), named(&[("a", 100), ("dead", -100)]));
    }

    // REQ-009
    /// Server a answers pings but refuses downloads, so b steps in and the ping is that of a.
    #[test]
    fn a_row_shows_only_the_ping_of_its_own_server() {
        let ping = |target: &str, ms: f64, error: Option<&str>| {
            let mut m = check(MONDAY, Some(50.0));
            m.download_server = Some("b".into());
            m.ping_target = Some(target.into());
            m.ping_ms = Some(ms);
            m.error = error.map(Into::into);
            m
        };
        let stepped_in = ping(
            "a.example (icmp)",
            40.0,
            Some("download: a: HTTP 429, used b instead"),
        );
        let of = |checks: &[Measurement]| by_server(&refs(checks), Phase::Download).rows[0].ping_ms;
        let no_upload = ping("b.example (icmp)", 9.0, Some("upload: c: HTTP 503"));
        assert_eq!(of(&[no_upload]), Some(9.0), "also when every upload fails");
        let mut checks = vec![stepped_in; 8];
        assert_eq!(of(&checks), None, "no ping of b is known");
        checks.extend(vec![ping("b.example (icmp)", 10.0, None); 4]);
        assert_eq!(of(&checks), Some(10.0));
        // A failed upload says nothing against the ping, and neither does another method.
        let upload = Some("upload: c: HTTP 503");
        checks.extend(vec![ping("b.example (tcp)", 12.0, upload); 5]);
        assert_eq!(of(&checks), Some(12.0));
    }
}
