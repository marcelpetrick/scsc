// SPDX-License-Identifier: GPL-3.0-or-later
//! The checks held in the browser.

use std::collections::BTreeMap;
use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;

use scsc_core::analysis::{
    BloatGrade, BloatPlace, Bufferbloat, Origin, Path, Settings, bufferbloat,
};
use scsc_core::{ConnType, Measurement, Phase};

use crate::text::JitterFacts;

/// Adds new checks to the known ones, oldest first and each only once. Checks from before
/// `first_ms` were deleted by the collector and go away here too.
pub fn merge(
    known: Vec<Measurement>,
    new: Vec<Measurement>,
    first_ms: Option<i64>,
) -> Vec<Measurement> {
    let mut by_id: BTreeMap<(i64, i64), Measurement> = BTreeMap::new();
    for m in known.into_iter().chain(new) {
        if first_ms.is_none_or(|first| m.started_at_ms >= first) {
            by_id.insert((m.started_at_ms, m.id), m);
        }
    }
    by_id.into_values().collect()
}

/// All values of a field with their number of checks, in the order of the names.
pub fn choices<'a>(
    checks: impl IntoIterator<Item = &'a Measurement>,
    field: impl Fn(&'a Measurement) -> Option<&'a str>,
) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for name in checks.into_iter().filter_map(field) {
        *counts.entry(name).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(name, n)| (name.to_string(), n))
        .collect()
}

/// The value that more than half of the known answers have.
pub fn mostly<T: PartialEq + Copy>(values: impl Iterator<Item = T>) -> Option<T> {
    // Votes: a value with a majority survives when different values cancel each other.
    let all: Vec<T> = values.collect();
    let mut lead = 0_usize;
    let mut candidate = None;
    for v in &all {
        if lead == 0 {
            candidate = Some(*v);
        }
        if candidate == Some(*v) {
            lead += 1
        } else {
            lead -= 1
        }
    }
    candidate.filter(|c| all.iter().filter(|v| *v == c).count() * 2 > all.len())
}

/// What the hint for this origin has to know, only from the checks with that origin: jitter in
/// the wifi is no reason to change a cable that most other checks used.
pub fn jitter_facts(checks: &[&Measurement], origin: Origin, set: &Settings) -> JitterFacts {
    let limit = set.jitter_limit();
    let own: Vec<&Measurement> = checks
        .iter()
        .filter(|m| Path::jitter(m).origin(limit) == origin)
        .copied()
        .collect();
    let queue = |b: Bufferbloat| {
        b.place == BloatPlace::Line && matches!(b.grade, BloatGrade::Poor | BloatGrade::Bad)
    };
    // Through a VPN the type is "VPN", but the values of the wifi below it are there.
    let conn = |m: &&Measurement| {
        let wifi = m.wifi_signal_dbm.is_some() || m.ssid.is_some();
        if wifi { ConnType::Wifi } else { m.conn_type }
    };
    JitterFacts {
        conn: mostly(own.iter().map(conn)),
        power_save: mostly(own.iter().filter_map(|m| m.wifi_power_save)) == Some(true),
        queue_on_line: [Phase::Download, Phase::Upload]
            .into_iter()
            .any(|phase| bufferbloat(&own, phase).is_some_and(queue)),
    }
}

/// Is a full reload needed because checks are missing or the file is another one? One more
/// than counted is fine: a check can finish between the two requests.
pub fn incomplete(held: usize, counted: u64) -> bool {
    let held = held as u64;
    held < counted || held > counted + 1
}

/// Waits for two answers side by side. The error of the first one ends the wait at once; one of
/// the second counts only after the first has come, as if they were asked one after the other.
pub async fn both<A, B, E>(
    first: impl Future<Output = Result<A, E>>,
    second: impl Future<Output = Result<B, E>>,
) -> Result<(A, B), E> {
    let (mut first, mut second) = (pin!(first), pin!(second));
    let mut early = None;
    let one = poll_fn(|now| {
        let one = first.as_mut().poll(now);
        if early.is_none()
            && let Poll::Ready(two) = second.as_mut().poll(now)
        {
            early = Some(two);
        }
        one
    })
    .await?;
    let two = match early {
        Some(two) => two,
        None => second.await,
    }?;
    Ok((one, two))
}

/// What the page shows as a whole.
pub fn page_state(has_checks: bool, answered: bool, failed: bool) -> &'static str {
    match (has_checks, answered, failed) {
        (true, _, _) => "ready",
        (_, _, true) => "error",
        (_, true, _) => "empty",
        _ => "loading",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::check;

    /// A queue in the wifi or the own router is no reason to limit the speed of the line.
    #[test]
    fn a_queue_at_home_is_not_a_queue_on_the_line() {
        let facts = |ping_to_router_ms| {
            let checks: Vec<Measurement> = (0..5)
                .map(|i| {
                    let mut m = check(i, i * 3_600_000, Some(90.0));
                    m.ping_jitter_ms = Some(10.0);
                    m.gateway_jitter_ms = Some(9.0);
                    m.ping_ms = Some(10.0);
                    m.loaded_ping_ms = Some(300.0);
                    m.gateway_ping_ms = Some(1.0);
                    m.gateway_loaded_ping_ms = Some(ping_to_router_ms);
                    m
                })
                .collect();
            let all: Vec<&Measurement> = checks.iter().collect();
            jitter_facts(&all, Origin::HomeNetwork, &Settings::default())
        };
        assert!(!facts(280.0).queue_on_line, "the router is slow as well");
        assert!(facts(2.0).queue_on_line, "the router answers at once");
    }

    // REQ-010
    /// A VPN hides the kind of the connection, but the values of the wifi are there.
    #[test]
    fn a_vpn_over_wifi_counts_as_wifi() {
        let conn = |change: fn(&mut Measurement)| {
            let mut m = check(1, 0, Some(90.0));
            m.conn_type = ConnType::Vpn;
            (m.ping_jitter_ms, m.gateway_jitter_ms) = (Some(10.0), Some(9.0));
            change(&mut m);
            jitter_facts(&[&m], Origin::HomeNetwork, &Settings::default()).conn
        };
        assert_eq!(
            conn(|m| m.wifi_signal_dbm = Some(-60.0)),
            Some(ConnType::Wifi)
        );
        assert_eq!(conn(|m| m.ssid = Some("Home".into())), Some(ConnType::Wifi));
        assert_eq!(
            conn(|m| m.link_speed_mbps = Some(1000.0)),
            Some(ConnType::Vpn)
        );
    }
}
