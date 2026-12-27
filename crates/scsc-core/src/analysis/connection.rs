// SPDX-License-Identifier: GPL-3.0-or-later
//! Compare like with like: a check at home says nothing about the line in the office.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::buckets::hour_of_day;
use super::hours::{self, MIN_EARLIER, Matched};
use super::{Metric, Reference, ReferenceKind, Settings, median};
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

/// Checks and values of one connection.
type Group<'a> = Vec<(&'a Measurement, f64)>;

/// The idle values of each connection, the most used one first; the later one wins a draw.
pub(super) fn by_connection<'a>(checks: &[&'a Measurement], metric: Metric) -> Vec<Group<'a>> {
    let mut groups: HashMap<Key, Group> = HashMap::new();
    for m in checks {
        if let Some(v) = metric.of_idle(m) {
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

/// Two times on the same connection at similar hours of the day.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub connection: Connection,
    pub matched: Matched,
}

/// Takes the most used connection of `now` and its checks in `before`. `None` when one side
/// has too few of them: another connection is no replacement, and neither are other hours.
pub fn like_with_like(
    now: &[&Measurement],
    before: &[&Measurement],
    metric: Metric,
) -> Option<Pair> {
    let main = by_connection(now, metric).into_iter().next()?;
    let example = main.first()?.0;
    let at_hour = |(m, v): (&Measurement, f64)| (hour_of_day(m), v);
    let now: Vec<_> = main.into_iter().map(at_hour).collect();
    let same = before.iter().filter(|m| key(m) == key(example));
    let before: Vec<_> = same
        .filter_map(|m| Some(at_hour((m, metric.of_idle(m)?))))
        .collect();
    Some(Pair {
        connection: Connection::of(example),
        matched: hours::compare(&now, &before)?,
    })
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
/// median of that connection in another time. The median of the same time would hide a long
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
    pub base: Reference,
    /// Slower checks are rare on this connection; for a contract there is no such limit.
    rare_below: f64,
}

impl Usual {
    fn of(connection: Connection, group: &Group) -> Option<Self> {
        /// Below this many mean deviations from the median are 5 % of evenly scattered values.
        const RARE: f64 = 1.645 * 1.4826;
        if group.len() < MIN_EARLIER {
            return None;
        }
        let mbps = median(group.iter().map(|(_, v)| *v))?;
        let scatter = median(group.iter().map(|(_, v)| (v - mbps).abs()))?;
        Some(Self {
            connection,
            base: Reference {
                mbps,
                kind: ReferenceKind::Median,
            },
            rare_below: mbps - RARE * scatter,
        })
    }

    /// Below the chosen share, and less than the usual scatter explains.
    pub fn is_slow(&self, mbps: f64, set: &Settings) -> bool {
        let clearly = self.base.kind == ReferenceKind::Contract || mbps < self.rare_below;
        clearly && mbps < self.base.mbps * set.slow_share()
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
        let known = by_connection(earlier.unwrap_or(now), metric);
        let usual = |own: &Group| {
            let connection = Connection::of(own.first()?.0);
            if let Some(mbps) = set.contract(phase, &connection) {
                return Some(Usual {
                    connection,
                    base: Reference {
                        mbps,
                        kind: ReferenceKind::Contract,
                    },
                    rare_below: mbps,
                });
            }
            let same = known.iter().find(|g| connection.has(g[0].0))?;
            Usual::of(connection, same)
        };
        Self {
            list: by_connection(now, metric)
                .iter()
                .filter_map(usual)
                .collect(),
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
