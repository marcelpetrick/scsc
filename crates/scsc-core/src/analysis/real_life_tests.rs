// SPDX-License-Identifier: GPL-3.0-or-later
//! Data like that of a real line: days and neighbouring hours resemble each other, the list of
//! test servers changes, and single pings get lost.

use super::tests::{DAY, HOUR, MONDAY, Rng, check, hourly, refs};
use super::*;
use crate::{ConnType, Measurement, Phase};

/// How much hours and whole days scatter, and how much of its deviation each of them takes
/// over from the one before.
#[derive(Debug, Clone, Copy)]
struct Habit {
    scatter: f64,
    hour_memory: f64,
    by_day: f64,
    day_memory: f64,
}

fn habit(scatter: f64, hour_memory: f64, by_day: f64, day_memory: f64) -> Habit {
    Habit {
        scatter,
        hour_memory,
        by_day,
        day_memory,
    }
}

/// Hourly speeds around 100.
fn speeds(rng: &mut Rng, hours: usize, habit: Habit) -> Vec<f64> {
    let mut next =
        |state: f64, memory: f64| memory * state + (1.0 - memory * memory).sqrt() * rng.normal();
    let (mut day, mut hour) = (next(0.0, 0.0), next(0.0, 0.0));
    (0..hours)
        .map(|h| {
            if h % 24 == 0 {
                day = next(day, habit.day_memory);
            }
            hour = next(hour, habit.hour_memory);
            100.0 * (habit.by_day * day + habit.scatter * hour).exp()
        })
        .collect()
}

/// One check an hour, each with one of these servers and its lowest and highest speed.
fn served(rng: &mut Rng, start: i64, hours: i64, list: &[(&str, f64, f64)]) -> Vec<Measurement> {
    (0..hours)
        .map(|h| {
            let (name, low, high) = list[(rng.share() * list.len() as f64) as usize % list.len()];
            let mut m = check(start + h * HOUR, Some(rng.between(low, high)));
            m.download_server = Some(name.into());
            m
        })
        .collect()
}

const SERVERS: [(&str, f64, f64); 3] = [
    ("wtnet", 22.0, 45.0),
    ("cloudflare", 28.0, 79.0),
    ("vultr", 50.0, 92.0),
];

fn losing(points: [f64; 3]) -> Measurement {
    let mut m = check(MONDAY, None);
    [m.gateway_loss_pct, m.isp_hop_loss_pct, m.packet_loss_pct] = points.map(Some);
    m
}

#[test]
fn single_lost_pings_name_no_place() {
    let mut checks = vec![losing([0.0; 3]); 85];
    checks.extend(vec![losing([0.0, 0.0, 100.0 / 35.0]); 15]);
    let place = loss_place(&refs(&checks));
    assert!(matches!(place, LossPlace::HardlyAny(_)), "{place:?}");
    // The wifi loses one ping in 200, no matter where it goes to.
    let mut rng = Rng(5);
    let mut named = 0;
    for _ in 0..200 {
        let lost = |rng: &mut Rng| {
            let lost = (0..35).filter(|_| rng.share() < 0.005).count();
            lost as f64 * 100.0 / 35.0
        };
        let checks: Vec<Measurement> = (0..168)
            .map(|_| losing([lost(&mut rng), lost(&mut rng), lost(&mut rng)]))
            .collect();
        named += usize::from(matches!(loss_place(&refs(&checks)), LossPlace::From(_)));
    }
    assert_eq!(named, 0);
}

#[test]
fn servers_from_different_times_are_not_compared() {
    let mut rng = Rng(2);
    let near = |name, mbps: f64| (name, mbps * 0.9, mbps * 1.1);
    let mut checks = served(&mut rng, MONDAY, 720, &[near("A", 100.0), near("B", 100.0)]);
    let later = MONDAY + 30 * DAY;
    checks.extend(served(
        &mut rng,
        later,
        720,
        &[near("B", 60.0), near("C", 60.0)],
    ));
    let report = by_server(&refs(&checks), Phase::Download);
    assert_eq!(report.verdict, ServerVerdict::No);
    for row in &report.rows {
        assert!(row.diff_pct.unwrap().abs() < 5.0, "{row:?}");
    }
}

#[test]
fn another_list_of_servers_is_no_other_line() {
    let set = Settings::default();
    for gone in ["vultr", "wtnet"] {
        let left: Vec<_> = SERVERS.into_iter().filter(|s| s.0 != gone).collect();
        let mut rng = Rng(17);
        let (mut days, mut weeks) = (0, 0);
        for _ in 0..60 {
            let mut checks = served(&mut rng, MONDAY, 720, &SERVERS);
            checks.extend(served(&mut rng, MONDAY + 30 * DAY, 168, &left));
            let all = refs(&checks);
            let day = last_day(&all[..744], Phase::Download, &set, MONDAY + 31 * DAY - 1).unwrap();
            days += usize::from(!matches!(day.trend, Trend::Same | Trend::Unclear));
            let week = change(&all[720..], &all[..720], Metric::Download, 0.0);
            weeks += usize::from(matches!(week.unwrap(), Change::Clear(_)));
        }
        assert!(days <= 3 && weeks <= 3, "without {gone}: {days} {weeks}");
    }
}

#[test]
fn a_slower_line_is_seen_through_another_list_of_servers() {
    let set = Settings::default();
    let mut rng = Rng(29);
    let mut checks = served(&mut rng, MONDAY, 720, &SERVERS);
    // Only the fastest server is left, and the line has 60 % of its speed.
    let slow = [("vultr", 30.0, 55.2)];
    checks.extend(served(&mut rng, MONDAY + 30 * DAY, 24, &slow));
    let end = MONDAY + 31 * DAY - 1;
    let day = last_day(&refs(&checks), Phase::Download, &set, end).unwrap();
    assert_eq!(day.trend, Trend::Slower);
    assert!((0.5..0.7).contains(&day.same_servers.unwrap()), "{day:?}");
    // A server without a past says nothing about the line.
    let new = [("new", 30.0, 55.2)];
    checks.truncate(720);
    checks.extend(served(&mut rng, MONDAY + 30 * DAY, 24, &new));
    let all = refs(&checks);
    assert_eq!(last_day(&all, Phase::Download, &set, end), None);
    let s = summarize(&all[720..], Some(&all[..720]), Phase::Download, &set);
    assert_eq!((s.measured, s.share.judged), (24, 0));
}

/// Whether the answer for the day names the missing provider as the reason.
fn no_provider(checks: &[&Measurement], end: i64) -> bool {
    match day_report(checks, Phase::Download, &Settings::default(), end) {
        DayReport::TooEarly(early) => early.lacks(Need::Provider),
        DayReport::Compared(_) => false,
    }
}

#[test]
fn a_cable_without_a_provider_is_not_compared() {
    let set = Settings::default();
    // The cable at home, then the one in the office.
    let mut checks = hourly(MONDAY, &[250.0; 720]);
    checks.extend(hourly(MONDAY + 30 * DAY, &[50.0; 24]));
    let end = MONDAY + 31 * DAY - 1;
    let nothing_said = |checks: &[Measurement]| {
        let all = refs(checks);
        let (before, now) = all.split_at(720);
        let s = summarize(now, Some(before), Phase::Download, &set);
        let whole = summarize(&all, None, Phase::Download, &set);
        assert_eq!(s.unnamed, no_provider(&all, end));
        s.unnamed
            && last_day(&all, Phase::Download, &set, end).is_none()
            && change(now, before, Metric::Download, 0.0).is_none()
            && s.share.judged + whole.share.judged == 0
            && whole.slowest_hours.is_none()
    };
    for (conn_type, ssid, silent) in [
        (ConnType::Ethernet, None, true),
        (ConnType::Cellular, None, true),
        (ConnType::Wifi, None, true),
        (ConnType::Wifi, Some("Home"), false),
    ] {
        for m in &mut checks {
            (m.isp, m.conn_type, m.ssid) = (None, conn_type, ssid.map(Into::into));
        }
        assert_eq!(nothing_said(&checks), silent, "{conn_type:?} {ssid:?}");
    }
    // A contract is no earlier time.
    for m in &mut checks {
        (m.conn_type, m.ssid) = (ConnType::Ethernet, None);
    }
    let contract = Settings {
        contract_down_mbps: Some(250.0),
        contract_for: vec![Connection::of(&checks[0])],
        ..Settings::default()
    };
    let day = last_day(&refs(&checks), Phase::Download, &contract, end).unwrap();
    assert_eq!(day.trend, Trend::Slower);
}

#[test]
fn checks_that_the_scatter_hides_are_counted() {
    let set = Settings::default();
    let mut rng = Rng(31);
    let mut of = |servers: &[(&str, f64, f64)], share: f64| {
        let slower: Vec<_> = servers
            .iter()
            .map(|(name, low, high)| (*name, low * share, high * share))
            .collect();
        let mut checks = served(&mut rng, MONDAY, 720, servers);
        checks.extend(served(&mut rng, MONDAY + 30 * DAY, 168, &slower));
        let all = refs(&checks);
        summarize(&all[720..], Some(&all[..720]), Phase::Download, &set).share
    };
    // Each server has its own usual speed, so half the speed is seen.
    let calm = of(&SERVERS, 1.0);
    assert!(calm.slow * 20 < calm.judged, "{calm:?}");
    let half = of(&SERVERS, 0.5);
    assert!(half.slow * 2 > half.judged, "{half:?}");
    // One server alone scatters so much that 70 % of the speed hardly looks slow.
    let wide = &SERVERS[1..2];
    let calm = of(wide, 1.0);
    assert!(!calm.hides_slow(), "{calm:?}");
    let slower = of(wide, 0.7);
    assert!(
        slower.slow * 3 < slower.judged && slower.hides_slow(),
        "{slower:?}"
    );
}

#[test]
fn single_slow_pings_name_no_place() {
    let set = Settings::default();
    let of = |[gateway, isp_hop, server]: [f64; 3]| {
        let mut m = check(MONDAY, None);
        (m.gateway_jitter_ms, m.isp_hop_jitter_ms) = (Some(gateway), Some(isp_hop));
        m.ping_jitter_ms = Some(server);
        m
    };
    // The wifi delays one ping now and then, no matter where it goes to.
    let spikes = [[12.0, 1.0, 1.0], [1.0, 12.0, 1.0], [1.0, 1.0, 12.0]];
    let mut checks: Vec<Measurement> = spikes.iter().flat_map(|s| vec![of(*s); 15]).collect();
    checks.extend(vec![of([1.0; 3]); 55]);
    let shares = jitter_origins(&refs(&checks), &set);
    assert_eq!(shares.main(), MainOrigin::MostlyUnknown);
    assert_eq!((shares.count(Origin::Beyond), shares.total()), (0, 100));
    // If it is only ever the server, the place is known.
    let checks: Vec<Measurement> = checks
        .into_iter()
        .filter(|m| m.isp_hop_jitter_ms < Some(5.0))
        .collect();
    let main = jitter_origins(&refs(&checks), &set).main();
    assert_eq!(main, MainOrigin::From(Origin::Beyond));
}

#[test]
fn the_usual_share_of_slow_checks_belongs_to_the_same_connection() {
    let mut rng = Rng(23);
    // The mobile network is slow in every third check, the wifi never.
    let mut mixed = |start: i64, hours: i64, mobile: f64| -> Vec<Measurement> {
        (0..hours)
            .map(|h| {
                let away = rng.share() < mobile;
                let slow = away && rng.share() < 0.35;
                let wave = 5.0 * rng.share();
                let mut m = check(
                    start + h * HOUR,
                    Some(if slow { 20.0 } else { 100.0 } + wave),
                );
                if away {
                    m.conn_type = ConnType::Cellular;
                    m.isp = Some("Mobile".into());
                }
                m
            })
            .collect()
    };
    let before = mixed(MONDAY, 720, 0.1);
    let now = mixed(MONDAY + 30 * DAY, 168, 0.9);
    let set = Settings::default();
    let s = summarize(&refs(&now), Some(&refs(&before)), Phase::Download, &set);
    let share = s.share.percent().unwrap();
    let usual = s.usually_slow_pct.unwrap();
    assert!((share - usual).abs() < 12.0, "{share} {usual}");
}

#[test]
fn hours_without_a_check_are_not_named() {
    let checks: Vec<Measurement> = (0..14)
        .flat_map(|day| (8..18).map(move |hour| (day, hour)))
        .map(|(day, hour)| {
            let mbps = if hour == 17 { 60.0 } else { 100.0 };
            check(MONDAY + day * DAY + hour * HOUR, Some(mbps))
        })
        .collect();
    let set = Settings::default();
    let s = summarize(&refs(&checks), None, Phase::Download, &set);
    assert_eq!(s.slowest_hours, None);
}

#[test]
fn days_and_hours_that_resemble_each_other_are_no_finding() {
    let set = Settings::default();
    let mut rng = Rng(41);
    for habit in [
        habit(0.05, 0.0, 0.1, 0.0),
        habit(0.2, 0.8, 0.0, 0.0),
        habit(0.05, 0.0, 0.1, 0.5),
    ] {
        for days in [1, 7] {
            const RUNS: usize = 200;
            let mut found = [0; 3];
            for _ in 0..RUNS {
                let list = speeds(&mut rng, 24 * (30 + days), habit);
                let checks = hourly(MONDAY, &list);
                let all = refs(&checks);
                let (before, now) = all.split_at(24 * 30);
                let s = summarize(now, Some(before), Phase::Download, &set);
                let week = change(now, before, Metric::Download, 0.0);
                let end = now[now.len() - 1].started_at_ms;
                let day = last_day(&all, Phase::Download, &set, end).unwrap();
                found[0] += usize::from(s.slowest_hours.is_some());
                found[1] += usize::from(matches!(week, Some(Change::Clear(_))));
                found[2] += usize::from(!matches!(day.trend, Trend::Same | Trend::Unclear));
            }
            let most = RUNS / 20;
            assert!(
                found.iter().all(|n| *n <= most),
                "{habit:?}, {days} days: {found:?}"
            );
        }
    }
}

#[test]
fn few_and_uneven_days_are_no_finding() {
    const RUNS: usize = 400;
    let mut rng = Rng(5);
    for by_day in [0.1, 0.2] {
        for history in [3, 5, 10, 30] {
            let mut found = 0;
            for _ in 0..RUNS {
                let list = speeds(&mut rng, 24 * (history + 1), habit(0.05, 0.0, by_day, 0.0));
                let checks = hourly(MONDAY, &list);
                let all = refs(&checks);
                let (before, now) = all.split_at(24 * history);
                let change = change(now, before, Metric::Download, 0.0);
                found += usize::from(matches!(change, Some(Change::Clear(_))));
            }
            assert!(
                found <= RUNS / 10,
                "{by_day}, {history} days: {found} of {RUNS}"
            );
        }
    }
}

#[test]
fn a_clear_slowdown_is_still_named() {
    let set = Settings::default();
    let mut rng = Rng(8);
    for habit in [
        habit(0.1, 0.0, 0.0, 0.0),
        habit(0.25, 0.0, 0.0, 0.0),
        habit(0.15, 0.0, 0.05, 0.0),
    ] {
        const RUNS: usize = 50;
        let mut found = [0; 3];
        for _ in 0..RUNS {
            let list = speeds(&mut rng, 24 * 37, habit);
            let slower = |from: usize, share: f64| -> Vec<Measurement> {
                let speed = |(h, v): (usize, &f64)| if h >= from { v * share } else { *v };
                hourly(
                    MONDAY,
                    &list.iter().enumerate().map(speed).collect::<Vec<_>>(),
                )
            };
            let week = slower(24 * 30, 0.65);
            let (before, now) = week.split_at(24 * 30);
            let change = change(&refs(now), &refs(before), Metric::Download, 0.0);
            found[0] += usize::from(matches!(change, Some(Change::Clear(_))));
            let day = slower(24 * 36, 0.65);
            let end = MONDAY + 37 * DAY - 1;
            let day = last_day(&refs(&day), Phase::Download, &set, end).unwrap();
            found[1] += usize::from(matches!(day.trend, Trend::Slower | Trend::ABitSlower));
            let evening = |(h, v): (usize, &f64)| if h % 24 >= 19 { v * 0.6 } else { *v };
            let evenings = hourly(
                MONDAY,
                &list[..168]
                    .iter()
                    .enumerate()
                    .map(evening)
                    .collect::<Vec<_>>(),
            );
            let s = summarize(&refs(&evenings), None, Phase::Download, &set);
            found[2] += usize::from(s.slowest_hours.is_some_and(|h| (18..22).contains(&h.from)));
        }
        let least = RUNS * 9 / 10;
        assert!(found.iter().all(|n| *n >= least), "{habit:?}: {found:?}");
    }
}

#[test]
fn a_slowdown_stays_named_while_it_lasts() {
    const RUNS: usize = 40;
    let set = Settings::default();
    let mut rng = Rng(23);
    let steady = habit(0.15, 0.0, 0.05, 0.0);
    // Speed, days of history, and how many of them were slow or fast already.
    for (habit, share, history, days) in [
        (steady, 0.5, 30, 1),
        (steady, 0.5, 14, 2),
        (steady, 0.5, 14, 5),
        (steady, 0.5, 30, 10),
        (steady, 0.65, 30, 5),
        (steady, 0.65, 30, 10),
        (steady, 2.0, 30, 10),
        (habit(0.05, 0.0, 0.1, 0.0), 0.5, 30, 10),
    ] {
        let mut found = [0; 4];
        for _ in 0..RUNS {
            let mut list = speeds(&mut rng, 24 * (history + 1), habit);
            list[24 * (history - days)..]
                .iter_mut()
                .for_each(|v| *v *= share);
            let mut checks = hourly(MONDAY, &list);
            for m in &mut checks {
                m.ping_ms = m.download_mbps;
            }
            let all = refs(&checks);
            let (before, now) = all.split_at(24 * history);
            let end = now[23].started_at_ms;
            let trend = last_day(&all, Phase::Download, &set, end).unwrap().trend;
            let slower = matches!(trend, Trend::Slower | Trend::ABitSlower);
            found[0] += usize::from(if share < 1.0 {
                slower
            } else {
                trend == Trend::Faster
            });
            for (i, metric) in [(1, Metric::Download), (2, Metric::Ping)] {
                let change = change(now, before, metric, 0.0);
                let right = |pct: f64| (pct < 0.0) == (share < 1.0);
                found[i] += usize::from(matches!(change, Some(Change::Clear(p)) if right(p)));
            }
            let s = summarize(now, Some(before), Phase::Download, &set);
            // Single checks stay slow too, and so does the period.
            let most = s.share.slow >= 12 && s.longest_slow.is_some();
            found[3] += usize::from(most || share > 0.5);
        }
        let least = RUNS * 9 / 10;
        assert!(
            found.iter().all(|n| *n >= least),
            "{habit:?}, {share}, {days} of {history} days: {found:?}"
        );
    }
}

#[test]
fn only_a_group_that_differs_is_named() {
    // Two large groups differ. A third one is like the better of them, but has few checks.
    let mut rng = Rng(77);
    let mut wrong = 0;
    for _ in 0..100 {
        let checks: Vec<Measurement> = (0..510)
            .map(|i| {
                let (server, level) = match i {
                    0..250 => ("best", 3.0),
                    250..500 => ("other", 4.2),
                    _ => ("few", 3.0),
                };
                let mut m = check(MONDAY + i * HOUR, None);
                m.ping_jitter_ms = Some(level * (0.9 * rng.normal()).exp());
                m.ping_target = Some(server.into());
                m
            })
            .collect();
        let report = jitter_factors(&refs(&checks));
        let server = report.found.iter().find(|f| f.factor == Factor::Server);
        wrong += usize::from(server.is_some_and(|f| f.worse.label == "few"));
    }
    assert!(wrong <= 5, "{wrong}");
}
