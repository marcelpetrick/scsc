// SPDX-License-Identifier: GPL-3.0-or-later
//! The checks held in the browser.

use std::collections::BTreeMap;
use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;

use scsc_core::analysis::{
    BloatGrade, BloatPlace, Bufferbloat, Connection, Origin, Path, Settings, bufferbloat,
};
use scsc_core::{ApiInfo, ConnType, Measurement, Phase};

use crate::text::JitterFacts;
use crate::view::Window;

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

/// Whether the server shows another file than before. Nothing known counts for that one.
pub fn another_file(old: Option<&ApiInfo>, info: &ApiInfo) -> bool {
    old.is_some_and(|old| old.db_path != info.db_path)
}

/// Adds the new checks after an answer about the file. `old`: the answer before it. Also says
/// whether a full reload is needed.
pub fn take_in(
    known: Vec<Measurement>,
    old: Option<&ApiInfo>,
    info: &ApiInfo,
    new: Vec<Measurement>,
) -> (Vec<Measurement>, bool) {
    let known = if another_file(old, info) {
        Vec::new()
    } else {
        known
    };
    let all = merge(known, new, info.first_ms);
    // Two files can hold the same number of checks, but they hardly begin at the same time.
    let same_start = all.first().map(|m| m.started_at_ms) == info.first_ms;
    let reload = !same_start || incomplete(all.len(), info.measurement_count);
    (all, reload)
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

/// The limits of the chosen time as they were when the shown checks were chosen. `range`: the
/// same limits by the present clock, which goes on while the server is away.
pub fn shown_limits(
    range: (Option<i64>, Option<i64>),
    bounds: &Window,
) -> (Option<i64>, Option<i64>) {
    let (from, to) = range;
    (
        from.map(|_| bounds.from as i64),
        to.map(|_| bounds.to as i64),
    )
}

/// The boxes for the connections of the contract, and which of them are ticked. As long as there
/// is no contract, it is the connection that the shown checks used most: an old provider can
/// have more checks in the whole time. `current`: their connections, the most used one first.
pub fn contract_boxes(
    set: &Settings,
    mut known: Vec<Connection>,
    current: &[Connection],
) -> Vec<(Connection, bool)> {
    let entered = [Phase::Download, Phase::Upload]
        .into_iter()
        .any(|phase| set.contract_mbps(phase).is_some());
    let ticked: Vec<Connection> = if entered {
        set.contract_for.clone()
    } else {
        current.first().cloned().into_iter().collect()
    };
    let gone: Vec<Connection> = ticked
        .iter()
        .filter(|c| !known.contains(c))
        .cloned()
        .collect();
    known.extend(gone);
    known
        .into_iter()
        .map(|c| (c.clone(), ticked.contains(&c)))
        .collect()
}

/// The connections to store with the contracted speeds. Without a speed nobody has chosen them:
/// the page ticked one, and later that may be the wrong one.
pub fn contract_for(
    ticked: Vec<Connection>,
    down: Option<f64>,
    up: Option<f64>,
) -> Vec<Connection> {
    if down.or(up).is_some() {
        ticked
    } else {
        Vec::new()
    }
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

    const HOUR: i64 = 3_600_000;

    /// One check an hour, from this hour on.
    fn hourly(from: i64, count: i64, mbps: f64) -> Vec<Measurement> {
        (from..from + count)
            .map(|h| check(h, h * HOUR, Some(mbps)))
            .collect()
    }

    fn about(path: &str, all: &[Measurement]) -> ApiInfo {
        ApiInfo {
            version: "0.4.0".into(),
            db_path: path.into(),
            db_size_bytes: 1,
            db_max_bytes: 2,
            measurement_count: all.len() as u64,
            first_ms: all.first().map(|m| m.started_at_ms),
            last_ms: all.last().map(|m| m.started_at_ms),
            totals: scsc_core::Totals::default(),
        }
    }

    /// What a refresh gets: the checks since the last known one.
    fn since(all: &[Measurement], last: &Measurement) -> Vec<Measurement> {
        let new = |m: &&Measurement| m.started_at_ms >= last.started_at_ms;
        all.iter().filter(new).cloned().collect()
    }

    // REQ-012
    /// Both files have one check an hour, so their numbers of checks fit together.
    #[test]
    fn another_database_replaces_all_checks() {
        let (demo, real) = (hourly(0, 100, 900.0), hourly(40, 60, 50.0));
        let (old, info) = (about("demo.db", &demo), about("real.db", &real));
        let new = since(&real, &demo[99]);
        let (all, reload) = take_in(demo, Some(&old), &info, new);
        assert!(all.iter().all(|m| m.download_mbps == Some(50.0)));
        assert!(reload, "the older checks of the new file are missing");

        // Nothing is missing when all of its checks are new.
        let (demo, real) = (hourly(0, 3, 900.0), hourly(3, 2, 50.0));
        let (old, info) = (about("demo.db", &demo), about("real.db", &real));
        let answer = take_in(demo, Some(&old), &info, real.clone());
        assert_eq!(answer, (real, false));
    }

    // REQ-012
    #[test]
    fn a_file_replaced_under_the_same_path_is_loaded_as_a_whole() {
        let mut known = hourly(0, 100, 900.0);
        let old = about("a.db", &known);
        // It begins between two known checks, and the number of checks fits.
        let mut real = hourly(40, 60, 50.0);
        for m in &mut real {
            m.started_at_ms -= 60_000;
        }
        let last = known[99].clone();
        let answer = take_in(
            known.clone(),
            Some(&old),
            &about("a.db", &real),
            since(&real, &last),
        );
        assert!(answer.1);
        // An emptied file, while the page holds one check.
        known.truncate(1);
        assert!(take_in(known, Some(&old), &about("a.db", &[]), Vec::new()).1);
    }

    // REQ-012
    #[test]
    fn the_same_file_needs_no_full_reload() {
        let all = hourly(0, 100, 50.0);
        let old = about("a.db", &all[..99]);
        let known = all[..99].to_vec();
        let new = since(&all, &all[98]);
        // The collector has deleted the ten oldest checks.
        let info = about("a.db", &all[10..]);
        let answer = take_in(known, Some(&old), &info, new);
        assert_eq!(answer, (all[10..].to_vec(), false));
        // The first answer of all, and a file without checks.
        let info = about("a.db", &all);
        assert!(!take_in(Vec::new(), None, &info, all).1);
        assert!(!take_in(Vec::new(), None, &about("a.db", &[]), Vec::new()).1);
    }

    // REQ-012
    #[test]
    fn the_shown_time_stands_still_while_the_server_is_away() {
        let day = 24 * HOUR;
        let bounds = Window::new(0.0, day as f64);
        let later = (Some(12 * HOUR), Some(day + 12 * HOUR));
        assert_eq!(shown_limits(later, &bounds), (Some(0), Some(day)));
        // An open side stays open: a check of a clock that was ahead belongs to it.
        assert_eq!(shown_limits((None, None), &bounds), (None, None));
    }

    fn wifi(network: &str) -> Connection {
        Connection {
            conn_type: scsc_core::ConnType::Wifi,
            isp: None,
            network: Some(network.into()),
        }
    }

    // REQ-013
    #[test]
    fn without_a_contract_no_connection_is_stored_for_it() {
        let (home, hotel) = (wifi("home"), wifi("hotel"));
        let ticked = || vec![hotel.clone()];
        assert_eq!(contract_for(ticked(), None, None), []);
        assert_eq!(contract_for(ticked(), Some(100.0), None), ticked());
        assert_eq!(contract_for(ticked(), None, Some(40.0)), ticked());

        // An older version stored the hotel without a contract.
        let set = Settings {
            contract_for: ticked(),
            ..Settings::default()
        };
        let known = vec![hotel.clone(), home.clone()];
        let boxes = contract_boxes(&set, known, std::slice::from_ref(&home));
        assert_eq!(boxes, [(hotel, false), (home, true)]);
    }

    // REQ-013
    #[test]
    fn a_contract_for_no_connection_stays_so() {
        let (home, old) = (wifi("home"), wifi("old"));
        let mut set = Settings {
            contract_up_mbps: Some(40.0),
            ..Settings::default()
        };
        let boxes = |set: &Settings| {
            let home = [home.clone()];
            contract_boxes(set, home.to_vec(), &home)
        };
        assert_eq!(boxes(&set), [(home.clone(), false)]);
        // A chosen connection has a box also when its checks are gone.
        set.contract_for = vec![old.clone()];
        assert_eq!(boxes(&set), [(home.clone(), false), (old, true)]);
    }
}
