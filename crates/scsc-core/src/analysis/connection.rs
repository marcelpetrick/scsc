// SPDX-License-Identifier: GPL-3.0-or-later
//! Compare like with like: a check at home says nothing about the line in the office.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::buckets::{hour_of_day, local_day};
use super::hours::{AtHour, Hours, Missing, Need, WholeDays};
use super::{
    MIN_CHECKS, MIN_SERVER_CHECKS, Metric, Reference, ReferenceKind, Settings, Spread, median,
};
use crate::{ConnType, Measurement, Phase};

/// Checks with the same connection may be compared with each other.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Connection {
    pub conn_type: ConnType,
    pub isp: Option<String>,
    /// Wifi name.
    pub network: Option<String>,
}

pub(super) type Key<'a> = (ConnType, Option<&'a str>, Option<&'a str>);

pub(super) fn key(m: &Measurement) -> Key<'_> {
    (m.conn_type, m.isp.as_deref(), m.ssid.as_deref())
}

impl Connection {
    pub fn of(m: &Measurement) -> Self {
        Self {
            conn_type: m.conn_type,
            isp: m.isp.clone(),
            network: m.ssid.clone(),
        }
    }

    pub(super) fn key(&self) -> Key<'_> {
        (self.conn_type, self.isp.as_deref(), self.network.as_deref())
    }

    fn of_key((conn_type, isp, network): Key) -> Self {
        Self {
            conn_type,
            isp: isp.map(Into::into),
            network: network.map(Into::into),
        }
    }
}

/// The wifis whose provider is known, each once. When the lookup of the provider failed, a wifi
/// still has its name: with one provider for this name, that one is meant, and with two of them
/// nobody knows which one. So this needs all checks that are looked at, and not only those of
/// one time.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Lines(Vec<Connection>);

impl Lines {
    /// `more`: connections of checks that are known, but not looked at.
    pub fn of<'a>(
        checks: impl IntoIterator<Item = &'a Measurement>,
        more: &'a [Connection],
    ) -> Self {
        let mut wifis: Vec<Key> = Vec::new();
        for key in checks
            .into_iter()
            .map(key)
            .chain(more.iter().map(Connection::key))
        {
            if matches!(key, (ConnType::Wifi, Some(_), Some(_))) && !wifis.contains(&key) {
                wifis.push(key);
            }
        }
        Self(wifis.into_iter().map(Connection::of_key).collect())
    }

    /// With the provider, if it can be known.
    fn key<'a>(&'a self, key: Key<'a>) -> Key<'a> {
        let (ConnType::Wifi, None, Some(_)) = key else {
            return key;
        };
        let mut same = self.0.iter().map(Connection::key).filter(|c| c.2 == key.2);
        same.next().filter(|_| same.next().is_none()).unwrap_or(key)
    }

    /// The connection of a check.
    pub fn at(&self, m: &Measurement) -> Connection {
        Connection::of_key(self.key(key(m)))
    }

    pub fn is_at(&self, m: &Measurement, connection: &Connection) -> bool {
        self.key(key(m)) == connection.key()
    }

    /// The earlier checks on the connection of these ones. Earlier ones that never had a
    /// provider may be from another line than checks that have one.
    pub fn earlier<'g, 'a>(&self, own: &Group, groups: &'g [Group<'a>]) -> Option<&'g Group<'a>> {
        let named = |group: &Group| group.iter().any(|(m, _)| m.isp.is_some());
        let line = self.at(own.first()?.0);
        let same = groups.iter().find(|g| self.is_at(g[0].0, &line));
        same.filter(|g| named(g) || !named(own))
    }
}

/// Whether two checks with this connection surely used the same line. Without a provider,
/// the cable at home and the one in the office look alike; a wifi still has its name.
pub(super) fn has_name(m: &Measurement) -> bool {
    m.isp.is_some() || (m.conn_type == ConnType::Wifi && m.ssid.is_some())
}

pub(super) fn first_unnamed(groups: &[Group]) -> bool {
    groups.first().is_some_and(|g| !has_name(g[0].0))
}

/// Checks and values of one connection.
pub(super) type Group<'a> = Vec<(&'a Measurement, f64)>;

/// The idle values of each connection, the most used one first; the later one wins a draw.
pub(super) fn on_lines<'a>(
    checks: &[&'a Measurement],
    metric: Metric,
    lines: &Lines,
) -> Vec<Group<'a>> {
    grouped(checks, |m| metric.of_idle(m), lines)
}

/// The same for any value of a check.
pub(super) fn grouped<'a>(
    checks: &[&'a Measurement],
    value: impl Fn(&Measurement) -> Option<f64>,
    lines: &Lines,
) -> Vec<Group<'a>> {
    let mut groups: HashMap<Key, Group> = HashMap::new();
    for m in checks {
        if let Some(v) = value(m) {
            groups.entry(lines.key(key(m))).or_default().push((m, v));
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    let last = |g: &Group| g.last().map(|(m, _)| (m.started_at_ms, m.id));
    groups.sort_by_key(|g| std::cmp::Reverse((g.len(), last(g))));
    groups
}

/// All connections with a measured speed, the most used one first.
pub fn connections(checks: &[&Measurement]) -> Vec<Connection> {
    connections_of_part(checks, &[])
}

/// The wifis of all checks whose provider is known, whatever the checks measured.
pub fn known_wifis(checks: &[Measurement]) -> Vec<Connection> {
    Lines::of(checks, &[]).0
}

/// The same as `connections` for a part of the checks. `known`: the `known_wifis` of all.
pub fn connections_of_part(checks: &[&Measurement], known: &[Connection]) -> Vec<Connection> {
    let lines = Lines::of(checks.iter().copied(), known);
    let groups = on_lines(checks, Metric::Download, &lines);
    groups.iter().map(|g| lines.at(g[0].0)).collect()
}

/// The server that a value was measured with.
fn server(m: &Measurement, metric: Metric) -> Option<&str> {
    match metric {
        Metric::Download => m.download_server.as_deref(),
        Metric::Upload => m.upload_server.as_deref(),
        _ => m.ping_target.as_deref(),
    }
}

/// The values of each server with enough checks. Values without a server are a group too.
fn by_server<'a>(group: &Group<'a>, metric: Metric) -> HashMap<Option<&'a str>, Vec<f64>> {
    let mut servers: HashMap<Option<&str>, Vec<f64>> = HashMap::new();
    for (m, v) in group {
        servers.entry(server(m, metric)).or_default().push(*v);
    }
    servers.retain(|_, values| values.len() >= MIN_SERVER_CHECKS);
    servers
}

/// Two times on the same connection at similar hours of the day.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub connection: Connection,
    /// Only the checks that could be compared.
    pub now: Spread,
    /// Median of the earlier checks, whatever their servers were.
    pub usual: f64,
    /// Median share of the usual value of the same server. Unlike the two medians it does not
    /// change when other servers are used.
    pub share: f64,
    /// More than chance.
    pub clear: bool,
}

/// Takes the most used connection of `now` and its checks in `before`. Servers with too few
/// earlier checks do not count. `Err` when too few checks are left on one side: another
/// connection is no replacement, and neither are other hours or servers. `known`: see
/// `connections_of_part`.
pub fn like_with_like(
    now: &[&Measurement],
    before: &[&Measurement],
    known: &[Connection],
    metric: Metric,
) -> Result<Pair, Vec<Missing>> {
    let lines = Lines::of(now.iter().chain(before).copied(), known);
    let main = on_lines(now, metric, &lines).into_iter().next();
    compare(&main.unwrap_or_default(), before, metric, &lines)
}

/// `like_with_like` for the checks of one connection. `Err` names the conditions that are not
/// met, as far as they can be known: with too few checks nothing else is looked at, and without
/// a known server nobody can say how many days are known.
pub(super) fn compare(
    main: &Group,
    before: &[&Measurement],
    metric: Metric,
    lines: &Lines,
) -> Result<Pair, Vec<Missing>> {
    let few = Missing::below(Need::Checks, main.len(), MIN_CHECKS);
    let unnamed = || Missing::below(Need::Provider, usize::from(has_name(main[0].0)), 1);
    if let Some(missing) = few.or_else(unnamed) {
        return Err(vec![missing]);
    }
    let connection = lines.at(main[0].0);
    // Also with a busy computer, or without a value: it was on then.
    let on = before.iter().filter(|m| lines.is_at(m, &connection));
    let (times, at): (Vec<i64>, Vec<usize>) = on.map(|m| (m.started_at_ms, hour_of_day(m))).unzip();
    let whole = WholeDays::of(main[0].0.started_at_ms, (&times, &at));
    let before = on_lines(before, metric, lines);
    let before = lines.earlier(main, &before).cloned().unwrap_or_default();
    let usual: HashMap<Option<&str>, f64> = by_server(&before, metric)
        .into_iter()
        .filter_map(|(name, values)| Some((name, median(values).filter(|v| *v > 0.0)?)))
        .collect();
    let now = Side::of(main, &usual, metric);
    // At least half of the checks, and as many as a comparison needs.
    let least = main.len().div_ceil(2).max(MIN_CHECKS);
    if let Some(few_known) = Missing::below(Need::KnownServers, now.times.len(), least) {
        let best = best_server(main, &before, metric);
        return Err(vec![best.unwrap_or(few_known)]);
    }
    let before = Side::of(&before, &usual, metric);
    let hours = Hours::of(&now.shares, (&before.times, &before.shares), &whole)?;
    // Only without any speed above zero at an hour is there nothing to divide by.
    let pair = || {
        let plain = hours.medians(&now.values, &before.values)?;
        let shares = hours.medians(&now.shares, &before.shares)?;
        Some(Pair {
            connection: connection.clone(),
            now: plain.now,
            usual: plain.usual,
            share: shares.now.median / shares.usual,
            clear: hours.differ((&now.times, &now.shares))?,
        })
    };
    pair().ok_or_else(Vec::new)
}

/// What is missing when none of the servers in use has enough checks in `known`.
pub(super) fn best_server(main: &Group, known: &Group, metric: Metric) -> Option<Missing> {
    let mut counts: HashMap<Option<&str>, usize> = HashMap::new();
    for (m, _) in known {
        *counts.entry(server(m, metric)).or_default() += 1;
    }
    let of = |(m, _): &(&Measurement, f64)| counts.get(&server(m, metric)).copied();
    let best = main.iter().filter_map(of).max().unwrap_or_default();
    Missing::below(Need::Server, best, MIN_SERVER_CHECKS)
}

/// The checks of one time whose server is known from before.
#[derive(Default)]
struct Side {
    times: Vec<i64>,
    values: Vec<AtHour>,
    /// The values as shares of the usual value of their server.
    shares: Vec<AtHour>,
}

impl Side {
    fn of(group: &Group, usual: &HashMap<Option<&str>, f64>, metric: Metric) -> Self {
        let mut side = Self::default();
        for (m, v) in group {
            if let Some(usual) = usual.get(&server(m, metric)) {
                side.times.push(m.started_at_ms);
                side.values.push((hour_of_day(m), *v));
                side.shares.push((hour_of_day(m), v / usual));
            }
        }
        side
    }
}

/// Which checks say what is usual.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Period {
    /// The time before the chosen one.
    #[default]
    Before,
    /// Nothing can be before "All", so it is compared with itself.
    WholeTime,
}

/// What each check is compared with: the contracted speed of its connection, or else the
/// median of its server on that connection in another time. The median of the same time would hide a long
/// slowdown, because it falls with it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct References {
    list: Vec<Usual>,
    /// Which connection a check has.
    lines: Lines,
    pub period: Period,
}

/// The usual speed of one connection.
#[derive(Debug, Clone, PartialEq)]
pub struct Usual {
    pub connection: Connection,
    /// Over all servers.
    pub base: Reference,
    /// Empty for a contract, which counts for all servers.
    servers: Vec<ServerUsual>,
}

/// The usual speed of one server on a connection. Servers differ, and the list changes.
#[derive(Debug, Clone, PartialEq)]
struct ServerUsual {
    server: Option<String>,
    mbps: f64,
    /// Slower checks are rare with this server.
    rare_below: f64,
}

impl ServerUsual {
    /// `steady`: the speeds without the days that were slow as a whole.
    fn of(server: Option<&str>, speeds: &[f64], steady: &[f64]) -> Option<Self> {
        /// Below this many mean deviations from the median are 5 % of evenly scattered values.
        const RARE: f64 = 1.645 * 1.4826;
        let mbps = median(speeds.iter().copied())?;
        let middle = median(steady.iter().copied()).unwrap_or(mbps);
        let steady = if steady.is_empty() { speeds } else { steady };
        let scatter = median(steady.iter().map(|v| (v - middle).abs()))?;
        Some(Self {
            server: server.map(Into::into),
            mbps,
            rare_below: mbps - RARE * scatter,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Normal,
    /// Below the chosen share, but the usual scatter explains it.
    Scatter,
    Slow,
}

/// The checks without the days that were slow as a whole. When a slowdown lasts, they are part
/// of the time before. Counted as usual scatter, they would soon make every slow check look
/// usual. With many checks a day, a line that only scatters hardly has such days.
pub(super) fn without_slow_days<'a>(group: &Group<'a>, metric: Metric) -> Group<'a> {
    /// A whole day below this share of the usual speed is no scatter.
    const SLOW_DAY: f64 = 0.8;
    const LEAST: usize = 3;
    let usual: HashMap<Option<&str>, f64> = by_server(group, metric)
        .into_iter()
        .filter_map(|(name, values)| Some((name, median(values).filter(|v| *v > 0.0)?)))
        .collect();
    let mut days: HashMap<i64, Vec<f64>> = HashMap::new();
    for (m, v) in group {
        if let Some(usual) = usual.get(&server(m, metric)) {
            days.entry(local_day(m)).or_default().push(v / usual);
        }
    }
    days.retain(|_, day| {
        day.len() >= LEAST && median(day.iter().copied()).is_some_and(|share| share < SLOW_DAY)
    });
    let steady = |m: &Measurement| !days.contains_key(&local_day(m));
    group.iter().filter(|(m, _)| steady(m)).copied().collect()
}

impl Usual {
    fn of(connection: Connection, group: &Group, metric: Metric) -> Option<Self> {
        let steady = by_server(&without_slow_days(group, metric), metric);
        let servers: Vec<ServerUsual> = by_server(group, metric)
            .into_iter()
            .filter_map(|(server, speeds)| {
                let steady = steady.get(&server).map_or(&[][..], Vec::as_slice);
                ServerUsual::of(server, &speeds, steady)
            })
            .collect();
        if servers.is_empty() {
            return None;
        }
        Some(Self {
            connection,
            base: Reference {
                mbps: median(group.iter().map(|(_, v)| *v))?,
                kind: ReferenceKind::Median,
            },
            servers,
        })
    }

    /// `None` when too little is known about the server.
    pub(super) fn judge(&self, m: &Measurement, phase: Phase, set: &Settings) -> Option<Verdict> {
        let metric = Metric::speed(phase);
        let mbps = metric.of_idle(m)?;
        let (usual, rare_below) = match self.base.kind {
            ReferenceKind::Contract => (self.base.mbps, f64::INFINITY),
            ReferenceKind::Median => {
                let name = server(m, metric);
                let own = self.servers.iter().find(|s| s.server.as_deref() == name)?;
                (own.mbps, own.rare_below)
            }
        };
        Some(if mbps >= usual * set.slow_share() {
            Verdict::Normal
        } else if mbps >= rare_below {
            Verdict::Scatter
        } else {
            Verdict::Slow
        })
    }
}

impl References {
    /// For the connections in `now`. `earlier`: the checks before, or `None` when `now` is
    /// the whole time.
    pub fn of(
        now: &[&Measurement],
        earlier: Option<&[&Measurement]>,
        phase: Phase,
        set: &Settings,
    ) -> Self {
        let metric = Metric::speed(phase);
        let lines = Lines::of(
            now.iter().chain(earlier.unwrap_or(&[])).copied(),
            &set.known,
        );
        let earlier = earlier.map(|earlier| on_lines(earlier, metric, &lines));
        let now = on_lines(now, metric, &lines);
        Self::of_groups(&now, earlier.as_deref(), phase, set, lines)
    }

    pub(super) fn of_groups(
        now: &[Group],
        earlier: Option<&[Group]>,
        phase: Phase,
        set: &Settings,
        lines: Lines,
    ) -> Self {
        let known = earlier.unwrap_or(now);
        let usual = |own: &Group| {
            let connection = lines.at(own[0].0);
            if let Some(mbps) = set.contract(phase, &connection) {
                return Some(Usual {
                    connection,
                    base: Reference {
                        mbps,
                        kind: ReferenceKind::Contract,
                    },
                    servers: Vec::new(),
                });
            }
            let same = lines.earlier(own, known).filter(|_| has_name(own[0].0))?;
            Usual::of(connection, same, Metric::speed(phase))
        };
        Self {
            list: now.iter().filter_map(usual).collect(),
            lines,
            period: match earlier {
                Some(_) => Period::Before,
                None => Period::WholeTime,
            },
        }
    }

    /// `None` when there are too few checks to say what is usual on this connection.
    pub fn base(&self, m: &Measurement) -> Option<&Usual> {
        let mut list = self.list.iter();
        list.find(|u| self.lines.is_at(m, &u.connection))
    }

    /// The most used connection comes first.
    pub fn list(&self) -> &[Usual] {
        &self.list
    }

    /// A line for the chart, if one speed counts for all checks. Several connections with a
    /// speed each would need a line that jumps from check to check.
    pub fn line(&self) -> Option<Reference> {
        let first = self.list.first()?.base;
        self.list.iter().all(|u| u.base == first).then_some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::is_slow;
    use crate::analysis::tests::{DAY, MONDAY, check, hourly, refs};

    /// The settings tick the connection of the shown checks. When the lookup of the provider failed
    /// for all of them, the others say which one it is.
    // REQ-013
    #[test]
    fn a_part_of_the_checks_has_the_connection_that_the_others_name() {
        let mut checks = hourly(MONDAY, &[60.0; 6]);
        for m in &mut checks {
            m.ssid = Some("Home".into());
        }
        for m in &mut checks[3..] {
            m.isp = None;
        }
        let all = refs(&checks);
        let known = connections(&all);
        assert_eq!(known, [Connection::of(&checks[0])]);
        assert_eq!(connections_of_part(&all[3..], &known), known);
        assert_eq!(connections(&all[3..]), [Connection::of(&checks[3])]);
    }

    /// Without its one slow day, this server has fewer checks than it needs. The slow day then
    /// counts too: a server with enough checks must not lose its verdict.
    #[test]
    fn a_server_with_few_steady_checks_is_still_judged() {
        let mut checks: Vec<Measurement> = (0..3)
            .flat_map(|day| hourly(MONDAY + day * DAY, &[100.0; 3]))
            .collect();
        checks.extend(hourly(MONDAY + 3 * DAY, &[50.0; 3]));
        let all = refs(&checks);
        let set = Settings::default();
        let group = &on_lines(&all, Metric::Download, &Lines::of(all.iter().copied(), &[]))[0];
        assert_eq!(without_slow_days(group, Metric::Download).len(), 9);

        let usual = References::of(&all, None, Phase::Download, &set);
        let slow = |mbps| {
            let m = check(MONDAY + 4 * DAY, Some(mbps));
            is_slow(&m, Phase::Download, &usual, &set)
        };
        assert_eq!(slow(60.0), Some(true));
        assert_eq!(slow(80.0), Some(false));
    }
}
