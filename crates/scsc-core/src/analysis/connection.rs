// SPDX-License-Identifier: GPL-3.0-or-later
//! Compare like with like: a check at home says nothing about the line in the office.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::buckets::{hour_of_day, local_day};
use super::hours::{AtHour, Hours, Missing, Need, too_few_days};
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

    pub fn has(&self, m: &Measurement) -> bool {
        (self.conn_type, self.isp.as_deref(), self.network.as_deref()) == key(m)
    }
}

/// Whether two checks with this connection surely used the same line. Without a provider,
/// the cable at home and the one in the office look alike; a wifi still has its name.
pub(super) fn has_name(m: &Measurement) -> bool {
    m.isp.is_some() || (m.conn_type == ConnType::Wifi && m.ssid.is_some())
}

/// The most used connection has no name, so its checks are not compared with earlier ones.
pub(super) fn unnamed(checks: &[&Measurement], metric: Metric) -> bool {
    first_unnamed(&by_connection(checks, metric))
}

pub(super) fn first_unnamed(groups: &[Group]) -> bool {
    groups.first().is_some_and(|g| !has_name(g[0].0))
}

/// Checks and values of one connection.
pub(super) type Group<'a> = Vec<(&'a Measurement, f64)>;

/// The idle values of each connection, the most used one first; the later one wins a draw.
pub(super) fn by_connection<'a>(checks: &[&'a Measurement], metric: Metric) -> Vec<Group<'a>> {
    grouped(checks, |m| metric.of_idle(m))
}

/// The same for any value of a check.
pub(super) fn grouped<'a>(
    checks: &[&'a Measurement],
    value: impl Fn(&Measurement) -> Option<f64>,
) -> Vec<Group<'a>> {
    let mut groups: HashMap<Key, Group> = HashMap::new();
    for m in checks {
        if let Some(v) = value(m) {
            groups.entry(key(m)).or_default().push((m, v));
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    let last = |g: &Group| g.last().map(|(m, _)| (m.started_at_ms, m.id));
    groups.sort_by_key(|g| std::cmp::Reverse((g.len(), last(g))));
    groups
}

/// All connections with a measured speed, the most used one first.
pub fn connections(checks: &[&Measurement]) -> Vec<Connection> {
    let groups = by_connection(checks, Metric::Download);
    groups.iter().map(|g| Connection::of(g[0].0)).collect()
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
/// earlier checks do not count. `None` when too few checks are left on one side: another
/// connection is no replacement, and neither are other hours or servers.
pub fn like_with_like(
    now: &[&Measurement],
    before: &[&Measurement],
    metric: Metric,
) -> Option<Pair> {
    let main = by_connection(now, metric).into_iter().next()?;
    compare(&main, before, metric).ok()
}

/// `like_with_like` for the checks of one connection. `Err` names each condition that is
/// surely not met. Whether enough hours are known shows only when enough servers are.
pub(super) fn compare(
    main: &Group,
    before: &[&Measurement],
    metric: Metric,
) -> Result<Pair, Vec<Missing>> {
    let few = Missing::below(Need::Checks, main.len(), MIN_CHECKS);
    let with = |more: Vec<Missing>| few.into_iter().chain(more).collect::<Vec<_>>();
    let Some((example, _)) = main.first().filter(|(m, _)| has_name(m)) else {
        return Err(with(
            Missing::below(Need::Provider, 0, 1).into_iter().collect(),
        ));
    };
    let same = before.iter().filter(|m| key(m) == key(example));
    let before: Group = same
        .filter_map(|m| Some((*m, metric.of_idle(m)?)))
        .collect();
    let usual: HashMap<Option<&str>, f64> = by_server(&before, metric)
        .into_iter()
        .filter_map(|(name, values)| Some((name, median(values).filter(|v| *v > 0.0)?)))
        .collect();
    let now = Side::of(main, &usual, metric);
    if let Some(server) = unknown_servers(main, &before, now.times.len(), metric) {
        let at = |(m, v): &(&Measurement, f64)| (m.started_at_ms, (hour_of_day(m), *v));
        let (times, values): (Vec<i64>, Vec<AtHour>) = before.iter().map(at).unzip();
        let days = too_few_days(&times, &values);
        return Err(with([server].into_iter().chain(days).collect()));
    }
    let before = Side::of(&before, &usual, metric);
    let hours = Hours::of(&now.shares, (&before.times, &before.shares)).map_err(|mut more| {
        // So few checks cannot be at enough hours either: that is not a second reason.
        more.retain(|m| few.is_none() || m.need != Need::KnownHours);
        with(more)
    })?;
    // Only without any speed above zero at an hour is there nothing to divide by.
    let pair = || {
        let plain = hours.medians(&now.values, &before.values)?;
        let shares = hours.medians(&now.shares, &before.shares)?;
        Some(Pair {
            connection: Connection::of(example),
            now: plain.now,
            usual: plain.usual,
            share: shares.now.median / shares.usual,
            clear: hours.differ(&now.times, &now.shares)?,
        })
    };
    pair().ok_or_else(Vec::new)
}

/// What is missing when fewer than half of the checks, or fewer than a comparison needs, used
/// a server that is `known` from before.
fn unknown_servers(main: &Group, before: &Group, known: usize, metric: Metric) -> Option<Missing> {
    let half = main.len().div_ceil(2);
    let least = if main.len() < MIN_CHECKS {
        half
    } else {
        half.max(MIN_CHECKS)
    };
    let missing = Missing::below(Need::KnownServers, known, least)?;
    let checks = |name| {
        before
            .iter()
            .filter(move |(m, _)| server(m, metric) == name)
    };
    let best = main.iter().map(|(m, _)| checks(server(m, metric)).count());
    let best = Missing::below(Need::Server, best.max()?, MIN_SERVER_CHECKS);
    Some(best.unwrap_or(missing))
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
        let earlier = earlier.map(|earlier| by_connection(earlier, metric));
        Self::of_groups(&by_connection(now, metric), earlier.as_deref(), phase, set)
    }

    pub(super) fn of_groups(
        now: &[Group],
        earlier: Option<&[Group]>,
        phase: Phase,
        set: &Settings,
    ) -> Self {
        let known = earlier.unwrap_or(now);
        let usual = |own: &Group| {
            let connection = Connection::of(own.first()?.0);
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
            let same = known.iter().find(|g| connection.has(g[0].0))?;
            Usual::of(connection, same, Metric::speed(phase)).filter(|_| has_name(same[0].0))
        };
        Self {
            list: now.iter().filter_map(usual).collect(),
            period: match earlier {
                Some(_) => Period::Before,
                None => Period::WholeTime,
            },
        }
    }

    /// `None` when there are too few checks to say what is usual on this connection.
    pub fn base(&self, m: &Measurement) -> Option<&Usual> {
        self.list.iter().find(|u| u.connection.has(m))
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
        let group = &by_connection(&all, Metric::Download)[0];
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
