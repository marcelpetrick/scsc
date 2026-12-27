// SPDX-License-Identifier: GPL-3.0-or-later
//! Compare like with like: a check at home says nothing about the line in the office.

use std::collections::HashMap;

use super::{MIN_CHECKS, Metric, Reference, ReferenceKind, Settings, Spread};
use crate::{ConnType, Measurement, Phase};

/// Checks with the same connection may be compared with each other.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Connection {
    pub conn_type: ConnType,
    pub isp: Option<String>,
    /// Wifi name.
    pub network: Option<String>,
}

type Key<'a> = (ConnType, Option<&'a str>, Option<&'a str>);

fn key(m: &Measurement) -> Key<'_> {
    (m.conn_type, m.isp.as_deref(), m.ssid.as_deref())
}

impl Connection {
    fn of(m: &Measurement) -> Self {
        Self {
            conn_type: m.conn_type,
            isp: m.isp.clone(),
            network: m.ssid.clone(),
        }
    }
}

fn idle<'a>(
    checks: &[&'a Measurement],
    metric: Metric,
) -> impl Iterator<Item = (&'a Measurement, f64)> {
    checks
        .iter()
        .filter_map(move |m| Some((*m, metric.of_idle(m)?)))
}

/// Two times on the same connection.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub connection: Connection,
    pub now: Spread,
    pub before: Spread,
}

/// Takes the most used connection of `now` and its checks in `before`. `None` when one side
/// has too few of them: another connection is no replacement.
pub fn like_with_like(
    now: &[&Measurement],
    before: &[&Measurement],
    metric: Metric,
) -> Option<Pair> {
    let mut counts: HashMap<Key, (usize, i64)> = HashMap::new();
    let mut main: Option<(&Measurement, (usize, i64))> = None;
    for (m, _) in idle(now, metric) {
        let count = counts.entry(key(m)).or_default();
        // The later one wins a draw.
        *count = (count.0 + 1, m.started_at_ms);
        if main.is_none_or(|(_, most)| *count > most) {
            main = Some((m, *count));
        }
    }
    let (example, _) = main?;
    let spread = |checks| {
        let same = idle(checks, metric).filter(|(m, _)| key(m) == key(example));
        Spread::of(same.map(|(_, v)| v)).filter(|s| s.count >= MIN_CHECKS)
    };
    Some(Pair {
        connection: Connection::of(example),
        now: spread(now)?,
        before: spread(before)?,
    })
}

/// What each check is compared with: the contracted speed, or else the median of its own
/// connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct References {
    contract: Option<f64>,
    medians: Vec<Usual>,
}

/// The usual speed of one connection.
#[derive(Debug, Clone, PartialEq)]
pub struct Usual {
    pub connection: Connection,
    pub mbps: f64,
    pub checks: usize,
}

impl References {
    pub fn of(checks: &[&Measurement], phase: Phase, set: &Settings) -> Self {
        let mut groups: HashMap<Key, (&Measurement, Vec<f64>)> = HashMap::new();
        for (m, v) in idle(checks, Metric::speed(phase)) {
            groups
                .entry(key(m))
                .or_insert_with(|| (m, Vec::new()))
                .1
                .push(v);
        }
        let mut medians: Vec<Usual> = groups
            .into_values()
            .filter_map(|(m, values)| {
                let spread = Spread::of(values).filter(|s| s.count >= MIN_CHECKS)?;
                Some(Usual {
                    connection: Connection::of(m),
                    mbps: spread.median,
                    checks: spread.count,
                })
            })
            .collect();
        medians.sort_by(|a, b| {
            let order = b.checks.cmp(&a.checks);
            order.then_with(|| b.mbps.total_cmp(&a.mbps))
        });
        Self {
            contract: set.contract(phase),
            medians,
        }
    }

    /// `None` when there are too few checks with this connection.
    pub fn base(&self, m: &Measurement) -> Option<f64> {
        self.contract.or_else(|| {
            let own =
                |c: &Connection| (c.conn_type, c.isp.as_deref(), c.network.as_deref()) == key(m);
            self.medians
                .iter()
                .find(|u| own(&u.connection))
                .map(|u| u.mbps)
        })
    }

    /// The most used connection comes first.
    pub fn medians(&self) -> &[Usual] {
        &self.medians
    }

    /// A line for the chart, if one speed counts for all checks. Several connections with a
    /// median each would need a line that jumps from check to check.
    pub fn line(&self) -> Option<Reference> {
        let (mbps, kind) = match (self.contract, self.medians.as_slice()) {
            (Some(contract), _) => (contract, ReferenceKind::Contract),
            (None, [only]) => (only.mbps, ReferenceKind::Median),
            _ => return None,
        };
        Some(Reference { mbps, kind })
    }
}
