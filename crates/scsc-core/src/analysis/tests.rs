// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::LazyLock;

use super::*;
use crate::{ConnType, Measurement, Outage, Phase, Status};

pub(super) const HOUR: i64 = 3_600_000;
pub(super) const DAY: i64 = 24 * HOUR;
/// Monday, 2024-01-01 00:00 UTC.
pub(super) const MONDAY: i64 = 1_704_067_200_000;

pub(super) fn check(started_at_ms: i64, down: Option<f64>) -> Measurement {
    // Some tests need a million checks, and a copy is much faster than reading the text.
    static BLANK: LazyLock<Measurement> = LazyLock::new(|| {
        serde_json::from_str(
            r#"{"id":1,"started_at_ms":0,"finished_at_ms":0,"utc_offset_min":0,"status":"ok",
            "hostname":"desk","os":"linux","conn_type":"wifi","isp":"Net","vpn_active":false,
            "under_load":false}"#,
        )
        .expect("valid test check")
    });
    Measurement {
        started_at_ms,
        finished_at_ms: started_at_ms + 60_000,
        download_mbps: down,
        ..BLANK.clone()
    }
}

/// One check per hour from `start`.
pub(super) fn hourly(start: i64, speeds: &[f64]) -> Vec<Measurement> {
    speeds
        .iter()
        .zip(0..)
        .map(|(v, i)| check(start + i * HOUR, Some(*v)))
        .collect()
}

pub(super) fn refs(checks: &[Measurement]) -> Vec<&Measurement> {
    checks.iter().collect()
}

pub(super) fn on_server(server: &str, speeds: &[f64]) -> Vec<Measurement> {
    let mut checks = hourly(MONDAY, speeds);
    for m in &mut checks {
        m.download_server = Some(server.into());
    }
    checks
}

#[test]
fn percentiles_interpolate_and_ignore_what_is_not_a_number() {
    assert_eq!(median([4.0, 1.0, 3.0, 2.0]), Some(2.5));
    assert_eq!(median([f64::NAN, 7.0]), Some(7.0));
    assert_eq!(median([]), None);
    assert_eq!(mean([1.0, 2.0, 6.0]), Some(3.0));
    assert_eq!(mean([]), None);
    let s = Spread::of((0..=10).map(f64::from)).unwrap();
    assert_eq!((s.count, s.p10, s.median, s.p90), (11, 1.0, 5.0, 9.0));
}

#[test]
fn filter_checks_every_field() {
    let mut m = check(MONDAY, Some(1.0));
    m.isp = Some("Net A".into());
    m.ssid = Some("Home".into());
    m.download_server = Some("d1".into());
    m.upload_server = Some("u1".into());
    m.under_load = true;
    m.wifi_freq_mhz = Some(2437);
    m.wifi_ap = Some("aa:bb".into());
    let text = |s: &str| Some(s.to_string());
    let fits = [
        Filter::default(),
        Filter {
            from_ms: Some(MONDAY),
            to_ms: Some(MONDAY),
            ..Filter::default()
        },
        Filter {
            conn_type: Some(ConnType::Wifi),
            ..Filter::default()
        },
        Filter {
            isp: text("Net A"),
            network: text("Home"),
            ..Filter::default()
        },
        Filter {
            download_server: text("d1"),
            upload_server: text("u1"),
            ..Filter::default()
        },
        Filter {
            wifi_band: Some(Band::Ghz2),
            access_point: text("aa:bb"),
            ..Filter::default()
        },
        Filter {
            hostname: text("desk"),
            status: Some(Status::Ok),
            ..Filter::default()
        },
    ];
    for f in fits {
        assert!(f.matches(&m), "{f:?}");
    }
    let misses = [
        Filter {
            from_ms: Some(MONDAY + 1),
            ..Filter::default()
        },
        Filter {
            to_ms: Some(MONDAY - 1),
            ..Filter::default()
        },
        Filter {
            conn_type: Some(ConnType::Vpn),
            ..Filter::default()
        },
        Filter {
            isp: text("Net B"),
            ..Filter::default()
        },
        Filter {
            network: text("Work"),
            ..Filter::default()
        },
        // The upload server must not be found by its name as a download server.
        Filter {
            download_server: text("u1"),
            ..Filter::default()
        },
        Filter {
            upload_server: text("d1"),
            ..Filter::default()
        },
        Filter {
            hostname: text("other"),
            ..Filter::default()
        },
        Filter {
            status: Some(Status::Failed),
            ..Filter::default()
        },
        Filter {
            hide_under_load: true,
            ..Filter::default()
        },
        Filter {
            wifi_band: Some(Band::Ghz5),
            ..Filter::default()
        },
        Filter {
            access_point: text("cc:dd"),
            ..Filter::default()
        },
    ];
    for f in misses {
        assert!(!f.matches(&m), "{f:?}");
    }
}

#[test]
fn buckets_leave_gaps_and_stay_on_the_local_grid() {
    let values = [(MONDAY, 1.0), (MONDAY + HOUR, 3.0), (MONDAY + 3 * DAY, 9.0)];
    let b = time_buckets(values, DAY, 0);
    assert_eq!(b.len(), 2, "days without a check give no bucket");
    assert_eq!((b[0].start_ms, b[0].spread.median), (MONDAY, 2.0));
    assert_eq!((b[1].start_ms, b[1].spread.median), (MONDAY + 3 * DAY, 9.0));
    // One hour east of UTC the day starts at 23:00 UTC.
    let b = time_buckets(values, DAY, HOUR);
    assert_eq!(b[0].start_ms, MONDAY - HOUR);
    assert!(time_buckets(values, 0, 0).is_empty());
}

#[test]
fn bucket_width_keeps_a_year_readable() {
    assert_eq!(bucket_width_ms(DAY, 200), HOUR);
    let year = bucket_width_ms(365 * DAY, 200);
    assert!(365 * DAY / year <= 200 && year % DAY == 0, "{year}");
    assert!(100 * 365 * DAY / bucket_width_ms(100 * 365 * DAY, 200) <= 200);
}

#[test]
fn weekday_and_hour_use_the_local_time_of_the_check() {
    let mut late = check(MONDAY + 23 * HOUR + HOUR / 2, Some(10.0));
    late.utc_offset_min = 60;
    let mut busy = check(MONDAY, Some(1.0));
    busy.under_load = true;
    let checks = [late, busy];
    let grid = by_weekday_hour(&refs(&checks), Metric::Download);
    assert_eq!(grid[1][0].unwrap().median, 10.0, "Tuesday, 00:30");
    assert!(grid[0][23].is_none());
    assert!(
        grid[0][0].is_none(),
        "a check under load says little about the line"
    );
    assert_eq!(
        by_hour(&refs(&checks), Metric::Download)[0].unwrap().count,
        1
    );
}

fn contract(down: f64, on: &Measurement) -> Settings {
    Settings {
        contract_down_mbps: Some(down),
        contract_for: vec![Connection::of(on)],
        ..Settings::default()
    }
}

/// Everything against itself, as with "All".
fn whole(checks: &[Measurement], phase: Phase, set: &Settings) -> PhaseSummary {
    summarize(&refs(checks), None, phase, set)
}

#[test]
fn the_reference_is_the_contract_or_else_the_median() {
    let mut checks = hourly(MONDAY, &[80.0, 90.0, 100.0, 110.0, 120.0].repeat(2));
    let set = Settings::default();
    let line = |checks: &[Measurement], set: &Settings| {
        let r = References::of(&refs(checks), None, Phase::Download, set).line()?;
        Some((r.mbps, r.kind))
    };
    assert_eq!(line(&checks, &set), Some((100.0, ReferenceKind::Median)));
    let agreed = contract(200.0, &checks[0]);
    assert_eq!(
        line(&checks, &agreed),
        Some((200.0, ReferenceKind::Contract))
    );
    checks[0].under_load = true;
    assert_eq!(line(&checks, &set), None, "only 9 count");
    // Two connections: one line would be wrong for both.
    let mixed = home_and_office(3);
    assert_eq!(line(&mixed, &set), None);
    let usual = References::of(&refs(&mixed), None, Phase::Download, &set);
    let seen: Vec<_> = usual.list().iter().map(|u| u.base.mbps).collect();
    assert_eq!(seen, [32.0, 102.0], "the most used one first");
    assert_eq!(usual.period, Period::WholeTime);
}

#[test]
fn slow_is_below_the_share_and_none_is_not_slow() {
    let set = Settings::default();
    let r = References::of(
        &refs(&hourly(MONDAY, &[100.0; 10])),
        None,
        Phase::Download,
        &set,
    );
    let of = |v| is_slow(&check(MONDAY, v), Phase::Download, &r, &set);
    assert_eq!(of(Some(69.9)), Some(true));
    assert_eq!(of(Some(70.0)), Some(false));
    assert_eq!(of(Some(0.0)), Some(true));
    assert_eq!(of(None), None);
    let mut busy = check(MONDAY, Some(1.0));
    busy.under_load = true;
    assert_eq!(is_slow(&busy, Phase::Download, &r, &set), None);
}

#[test]
fn a_broken_threshold_falls_back() {
    let odd = Settings {
        slow_below: f64::NAN,
        ..Settings::default()
    };
    assert_eq!(odd.slow_share(), 0.7);
    let odd = Settings {
        slow_below: 7.0,
        ..Settings::default()
    };
    assert_eq!(odd.slow_share(), 1.0);
}

#[test]
fn the_share_of_slow_checks_needs_five() {
    let mut checks = hourly(MONDAY, &[100.0, 100.0, 100.0, 50.0]);
    checks.push(check(MONDAY + 5 * HOUR, None));
    let set = contract(100.0, &checks[0]);
    let s = whole(&checks, Phase::Download, &set);
    assert_eq!(
        (s.share.judged, s.share.slow, s.share.percent()),
        (4, 1, None)
    );
    checks.push(check(MONDAY + 6 * HOUR, Some(100.0)));
    let s = whole(&checks, Phase::Download, &set);
    assert_eq!(s.share.percent(), Some(20.0));
    let up = whole(&checks, Phase::Upload, &set);
    assert_eq!((up.share.judged, up.share.percent()), (0, None));
}

#[test]
fn a_slow_period_ends_at_a_good_check_and_at_a_long_gap() {
    let mut speeds = vec![100.0; 20];
    speeds[2] = 10.0;
    speeds[3] = 10.0;
    for v in &mut speeds[8..12] {
        *v = 10.0;
    }
    let checks = hourly(MONDAY, &speeds);
    let set = Settings::default();
    let p = whole(&checks, Phase::Download, &set).longest_slow.unwrap();
    assert_eq!((p.from_ms, p.checks), (MONDAY + 8 * HOUR, 4));
    assert_eq!(p.to_ms, MONDAY + 11 * HOUR + 60_000);

    let mut gap = hourly(MONDAY, &[10.0, 10.0]);
    gap.extend(hourly(MONDAY + 2 * DAY, &[10.0, 10.0, 10.0]));
    let agreed = contract(100.0, &gap[0]);
    let p = whole(&gap, Phase::Download, &agreed).longest_slow.unwrap();
    assert_eq!(
        (p.from_ms, p.checks),
        (MONDAY + 2 * DAY, 3),
        "nobody knows what was in the gap"
    );
}

#[test]
fn the_slowest_hours_need_several_days() {
    let evening = |days: i64| -> Vec<Measurement> {
        (0..days * 24)
            .map(|h| {
                let slow = (20..23).contains(&(h % 24));
                check(MONDAY + h * HOUR, Some(if slow { 60.0 } else { 100.0 }))
            })
            .collect()
    };
    let of =
        |checks: &[Measurement]| whole(checks, Phase::Download, &Settings::default()).slowest_hours;
    let found = of(&evening(7)).unwrap();
    assert_eq!((found.from, found.to, found.share), (20, 23, 0.6));
    assert_eq!(of(&evening(2)), None, "two evenings are no habit");
    // Fast evenings only, then slow mornings only: the weeks differ, not the hours.
    let mut apart = Vec::new();
    for day in 0..14 {
        let (start, mbps) = if day < 7 { (18, 100.0) } else { (6, 40.0) };
        apart.extend((0..6).map(|h| {
            let wave = f64::from((day * 5 + h) as i32 % 3);
            check(MONDAY + day * DAY + (start + h) * HOUR, Some(mbps + wave))
        }));
    }
    assert_eq!(of(&apart), None);
}

#[test]
fn the_last_day_is_compared_with_the_time_before() {
    let mut checks = hourly(MONDAY, &[94.0; 72]);
    checks.extend(hourly(MONDAY + 3 * DAY, &[61.0; 24]));
    let end = MONDAY + 4 * DAY - 1;
    let set = Settings::default();
    let r = last_day(&refs(&checks), Phase::Download, &set, end).unwrap();
    assert_eq!(
        (r.recent.median, r.recent.count, r.base.mbps),
        (61.0, 24, 94.0)
    );
    assert_eq!(r.trend, Trend::Slower);
    // Two earlier days do not tell how much days differ.
    assert!(last_day(&refs(&checks[24..]), Phase::Download, &set, end).is_none());
    // Without earlier checks there is no "usual", but a contract is enough.
    assert!(last_day(&refs(&checks[72..]), Phase::Download, &set, end).is_none());
    let agreed = contract(64.0, &checks[0]);
    let r = last_day(&refs(&checks[72..]), Phase::Download, &agreed, end).unwrap();
    assert_eq!(
        (r.base.kind, r.trend),
        (ReferenceKind::Contract, Trend::Same)
    );
    assert!(last_day(&refs(&checks), Phase::Download, &set, end + 21 * HOUR).is_none());
}

#[test]
fn trends_have_four_steps_and_can_be_unclear() {
    let set = Settings::default();
    let of = |v| Trend::of(v, 100.0, true, &set);
    assert_eq!(Trend::of(69.0, 100.0, false, &set), Trend::Unclear);
    assert_eq!(Trend::of(95.0, 100.0, false, &set), Trend::Same);
    assert_eq!(of(69.0), Trend::Slower);
    assert_eq!(of(80.0), Trend::ABitSlower);
    assert_eq!(of(95.0), Trend::Same);
    assert_eq!(of(140.0), Trend::Faster);
}

#[test]
fn kruskal_wallis_gives_the_textbook_values() {
    // Ranks 1..6 split cleanly: H = 12/(6*7) * (6^2/3 + 15^2/3) - 3*7 = 27/7.
    let (h, p) = kruskal_wallis(&[vec![1.0, 2.0, 3.0], vec![4.0, 5.0, 6.0]]).unwrap();
    assert!((h - 27.0 / 7.0).abs() < 1e-9, "{h}");
    assert!((p - 0.049_53).abs() < 1e-4, "{p}");
    // Ties: rank sums 6.5 and 14.5 give 3.0476, divided by 1 - 18/210 for three pairs of ties.
    let (h, _) = kruskal_wallis(&[vec![1.0, 1.0, 2.0], vec![2.0, 3.0, 3.0]]).unwrap();
    assert!((h - 10.0 / 3.0).abs() < 1e-9, "{h}");
    assert!(
        kruskal_wallis(&[vec![5.0; 4], vec![5.0; 4]]).is_none(),
        "all the same"
    );
}

#[test]
fn chi_square_tail_matches_the_tables() {
    for (x, df, p) in [
        (3.841, 1, 0.05),
        (5.991, 2, 0.05),
        (7.815, 3, 0.05),
        (13.277, 4, 0.01),
        (15.086, 5, 0.01),
    ] {
        let got = chi_square_tail(x, df);
        assert!((got - p).abs() < 1e-4, "{x} {df}: {got}");
    }
}

#[test]
fn days_are_compared_like_in_the_tables_of_student() {
    use super::stats::{days_differ, days_shift, student_tail};
    for (t, df, p) in [
        (12.706, 1, 0.05),
        (4.303, 2, 0.05),
        (5.841, 3, 0.01),
        (2.776, 4, 0.05),
        (2.045, 29, 0.05),
    ] {
        let got = student_tail(t, df);
        assert!((got - p).abs() < 1e-4, "{t} {df}: {got}");
    }
    // Four days with a deviation of 1 and one that is 5 away: t = 5 / sqrt(4/3 * 5/4).
    let p = days_differ(&[15.0], &[9.0, 11.0, 11.0, 9.0], 0.0).unwrap();
    assert!(
        (p - student_tail(5.0 / (5.0_f64 / 3.0).sqrt(), 3)).abs() < 1e-12,
        "{p}"
    );
    assert_eq!(
        days_differ(&[15.0], &[9.0], 0.0),
        None,
        "nobody knows how much days differ"
    );
    assert_eq!(days_differ(&[9.0], &[9.0, 9.0], 0.0), Some(1.0));
    assert_eq!(days_shift(&[1.0]), None);
    // t = 2 / sqrt(2/3 / 2) with two degrees of freedom.
    let p = days_shift(&[1.0, 2.0, 3.0]).unwrap();
    assert!(
        (p - student_tail(2.0 * 3.0_f64.sqrt(), 2)).abs() < 1e-12,
        "{p}"
    );
}

/// Values around `center` with a fixed scatter of plus or minus 10 %.
fn scatter(center: f64, n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| center * (0.9 + 0.2 * ((i * 7) % n) as f64 / n as f64))
        .collect()
}

#[test]
fn a_clearly_slower_server_matters() {
    let mut checks = on_server("fast", &scatter(100.0, 20));
    checks.extend(on_server("slow", &scatter(60.0, 20)));
    checks.extend(on_server("rare", &[1.0; 9]));
    let report = by_server(&refs(&checks), Phase::Download);
    let ServerVerdict::Yes {
        best,
        worst,
        gap_pct,
    } = report.verdict
    else {
        panic!("{:?}", report.verdict)
    };
    assert_eq!(
        (best.as_str(), worst.as_str()),
        ("fast", "slow"),
        "rare has too few checks"
    );
    assert!((gap_pct - 40.0).abs() < 1.0, "{gap_pct}");
    assert_eq!(report.rows.len(), 3);
    assert_eq!(report.rows[0].name, "fast");
}

#[test]
fn small_or_chance_differences_do_not_matter() {
    // Clear in the statistics, but only 5 % apart.
    let mut checks = on_server(
        "a",
        &[
            100.0, 100.1, 100.2, 100.3, 100.4, 100.5, 100.6, 100.7, 100.8, 100.9,
        ],
    );
    checks.extend(on_server(
        "b",
        &[95.0, 95.1, 95.2, 95.3, 95.4, 95.5, 95.6, 95.7, 95.8, 95.9],
    ));
    assert_eq!(
        by_server(&refs(&checks), Phase::Download).verdict,
        ServerVerdict::No
    );
    // Medians far apart, but the values overlap widely.
    let mut checks = on_server(
        "a",
        &[10.0, 20.0, 30.0, 40.0, 50.0, 70.0, 80.0, 90.0, 100.0, 110.0],
    );
    checks.extend(on_server(
        "b",
        &[
            15.0, 25.0, 35.0, 45.0, 65.0, 85.0, 95.0, 105.0, 115.0, 125.0,
        ],
    ));
    assert_eq!(
        by_server(&refs(&checks), Phase::Download).verdict,
        ServerVerdict::No
    );
}

#[test]
fn one_server_or_few_checks_are_not_enough() {
    let checks = on_server("a", &[50.0; 30]);
    assert_eq!(
        by_server(&refs(&checks), Phase::Download).verdict,
        ServerVerdict::NotEnoughData
    );
    let mut checks = on_server("a", &[50.0; 10]);
    checks.extend(on_server("b", &[10.0; 9]));
    assert_eq!(
        by_server(&refs(&checks), Phase::Download).verdict,
        ServerVerdict::NotEnoughData
    );
}

#[test]
fn servers_are_kept_apart_by_direction_and_load() {
    let mut a = check(MONDAY, Some(100.0));
    a.upload_mbps = Some(20.0);
    a.ping_ms = Some(12.0);
    a.download_server = Some("d".into());
    a.upload_server = Some("u".into());
    let mut busy = a.clone();
    busy.under_load = true;
    busy.download_mbps = Some(1.0);
    let mut other = a.clone();
    other.upload_server = None;
    other.download_mbps = Some(50.0);
    other.download_server = Some("e".into());
    other.ping_ms = None;
    let checks = [a, busy, other];
    let down = by_server(&refs(&checks), Phase::Download);
    assert_eq!(down.rows.len(), 2);
    assert_eq!(
        (down.rows[0].spread.count, down.rows[0].ping_ms),
        (1, Some(12.0))
    );
    assert_eq!(down.overall_mbps, Some(75.0));
    assert_eq!(down.rows[0].diff_pct, None, "too few checks to compare");
    assert_eq!(down.rows[1].ping_ms, None, "not measured is not zero");
    let up = by_server(&refs(&checks), Phase::Upload);
    assert_eq!(
        (
            up.rows[0].name.as_str(),
            up.rows[0].spread.count,
            up.rows[0].ping_ms
        ),
        ("u", 1, None)
    );
}

#[test]
fn wifi_bands_come_from_the_frequency() {
    let band = |mhz| Band::of(mhz);
    assert_eq!(band(2412), Some(Band::Ghz2));
    assert_eq!(band(5180), Some(Band::Ghz5));
    assert_eq!(band(5955), Some(Band::Ghz6));
    assert_eq!(band(900), None);
}

fn origin(gateway: Option<f64>, isp_hop: Option<f64>, server: Option<f64>) -> Origin {
    Path {
        gateway,
        isp_hop,
        server,
    }
    .origin(5.0)
}

#[test]
fn jitter_starts_at_the_nearest_point_that_explains_it() {
    let s = Some;
    assert_eq!(origin(s(9.0), s(10.0), s(11.0)), Origin::HomeNetwork);
    assert_eq!(origin(s(1.0), s(10.0), s(11.0)), Origin::ProviderLine);
    assert_eq!(origin(s(1.0), s(2.0), s(11.0)), Origin::Beyond);
    assert_eq!(origin(s(1.0), s(2.0), s(5.0)), Origin::Calm);
    // A little at home does not explain much more further out.
    assert_eq!(origin(s(6.0), s(38.0), s(40.0)), Origin::ProviderLine);
}

#[test]
fn missing_points_are_said_and_not_guessed() {
    let s = Some;
    assert_eq!(origin(s(1.0), s(1.0), None), Origin::Unknown);
    assert_eq!(origin(s(1.0), None, s(11.0)), Origin::ProviderOrBeyond);
    assert_eq!(origin(None, None, s(11.0)), Origin::Unknown);
    assert_eq!(
        origin(None, s(10.0), s(11.0)),
        Origin::Unknown,
        "home or provider"
    );
    assert_eq!(origin(None, s(1.0), s(11.0)), Origin::Beyond);
    // No clear step between two points.
    assert_eq!(origin(s(4.9), s(5.0), s(5.5)), Origin::Unknown);
}

#[test]
fn a_router_that_answers_late_is_not_the_cause() {
    let s = Some;
    assert_eq!(origin(s(40.0), s(30.0), s(2.0)), Origin::Calm);
    assert_eq!(origin(s(40.0), s(1.0), s(11.0)), Origin::Beyond);
    assert_eq!(origin(s(1.0), s(40.0), s(11.0)), Origin::ProviderOrBeyond);
}

fn jittery(gateway: f64, isp: f64, server: f64) -> Measurement {
    let mut m = check(MONDAY, None);
    m.gateway_jitter_ms = Some(gateway);
    m.isp_hop_jitter_ms = Some(isp);
    m.ping_jitter_ms = Some(server);
    m
}

#[test]
fn the_main_origin_needs_enough_checks_and_a_majority() {
    let set = Settings::default();
    let main = |checks: &[Measurement]| jitter_origins(&refs(checks), &set).main();
    let mut checks = vec![jittery(1.0, 1.0, 1.0); 4];
    assert_eq!(main(&checks), MainOrigin::NotEnoughData);
    checks.extend(vec![jittery(1.0, 1.0, 1.0); 60]);
    assert_eq!(main(&checks), MainOrigin::MostlyCalm);
    checks.extend(vec![jittery(20.0, 21.0, 22.0); 20]);
    assert_eq!(main(&checks), MainOrigin::From(Origin::HomeNetwork));
    checks.extend(vec![jittery(1.0, 21.0, 22.0); 18]);
    checks.extend(vec![jittery(1.0, 1.0, 22.0); 18]);
    assert_eq!(main(&checks), MainOrigin::Mixed);
}

#[test]
fn loss_is_located_like_jitter() {
    let mut rng = Rng(4);
    // The share of pings lost on each part of the way; `None`: the point never answers.
    let mut place = |home: f64, line: Option<f64>, beyond: f64| {
        let checks: Vec<Measurement> = (0..168)
            .map(|_| {
                let mut lost = |share: f64| {
                    let lost = (0..35).filter(|_| rng.share() < share).count();
                    Some(lost as f64 * 100.0 / 35.0)
                };
                let mut m = check(MONDAY, None);
                m.gateway_loss_pct = lost(home);
                m.isp_hop_loss_pct = line.and_then(|line| lost(home + line));
                m.packet_loss_pct = lost(home + line.unwrap_or(0.0) + beyond);
                m
            })
            .collect();
        loss_place(&refs(&checks))
    };
    use LossPlace::From;
    assert_eq!(place(0.03, Some(0.0), 0.0), From(Origin::HomeNetwork));
    assert_eq!(place(0.001, Some(0.03), 0.0), From(Origin::ProviderLine));
    assert_eq!(place(0.0, Some(0.001), 0.03), From(Origin::Beyond));
    assert_eq!(place(0.0, None, 0.03), From(Origin::ProviderOrBeyond));
    assert_eq!(place(0.02, Some(0.0), 0.02), LossPlace::Unclear);
    let mut m = check(MONDAY, None);
    m.packet_loss_pct = Some(0.0);
    let mut checks = vec![m.clone(); 23];
    assert_eq!(loss_place(&refs(&checks[..4])), LossPlace::NotEnoughData);
    // The provider's router answers only every second ping, although the server lost none.
    m.isp_hop_loss_pct = Some(50.0);
    m.gateway_loss_pct = Some(0.0);
    m.packet_loss_pct = Some(5.0);
    let late = vec![m.clone(); 23];
    assert_eq!(loss_place(&refs(&late)), From(Origin::ProviderOrBeyond));
    // One outage is one case.
    m.packet_loss_pct = Some(100.0);
    checks.push(m);
    assert_eq!(loss_place(&refs(&checks)), LossPlace::NotEnoughData);
}

#[test]
fn bufferbloat_is_graded_and_placed() {
    let mut m = check(MONDAY, None);
    m.ping_ms = Some(20.0);
    m.loaded_ping_ms = Some(120.0);
    m.gateway_ping_ms = Some(2.0);
    m.gateway_loaded_ping_ms = Some(4.0);
    let of = |m: &Measurement, phase| bufferbloat(&refs(&vec![m.clone(); 5]), phase);
    let b = of(&m, Phase::Download).unwrap();
    assert_eq!(
        (b.added_ms, b.grade, b.place),
        (100.0, BloatGrade::Poor, BloatPlace::Line)
    );
    assert_eq!(of(&m, Phase::Upload), None, "not measured is not zero");
    m.gateway_loaded_ping_ms = Some(92.0);
    assert_eq!(
        of(&m, Phase::Download).unwrap().place,
        BloatPlace::HomeNetwork
    );
    // The upload has a ping to the router of its own.
    m.loaded_ping_up_ms = Some(120.0);
    m.gateway_loaded_ping_up_ms = Some(4.0);
    assert_eq!(of(&m, Phase::Upload).unwrap().place, BloatPlace::Line);
    m.gateway_loaded_ping_ms = None;
    assert_eq!(of(&m, Phase::Download).unwrap().place, BloatPlace::Unknown);
    // Four checks with all values among many without the router are too few for a place.
    let mut few = vec![m.clone(); 20];
    for m in &mut few[..4] {
        m.gateway_loaded_ping_ms = Some(92.0);
    }
    let place = |c: &[Measurement]| bufferbloat(&refs(c), Phase::Download).unwrap().place;
    assert_eq!(place(&few), BloatPlace::Unknown);
    few[4].gateway_loaded_ping_ms = Some(92.0);
    assert_eq!(place(&few), BloatPlace::HomeNetwork);
    m.loaded_ping_ms = Some(15.0);
    let b = of(&m, Phase::Download).unwrap();
    assert_eq!((b.added_ms, b.grade), (0.0, BloatGrade::Good));
    assert_eq!(
        bufferbloat(&refs(&[m]), Phase::Download),
        None,
        "too few checks"
    );
}

/// 40 checks whose jitter falls with a better signal; the processor use is unrelated.
fn weak_signal() -> Vec<Measurement> {
    (0..40)
        .map(|i| {
            let mut m = jittery(1.0, 1.0, 30.0 - 0.5 * f64::from(i) + f64::from(i % 3));
            m.wifi_signal_dbm = Some(-90.0 + f64::from(i));
            m.cpu_pct = Some(f64::from(i * 17 % 40));
            m.wifi_power_save = Some(i % 2 == 0);
            m
        })
        .collect()
}

#[test]
fn only_factors_that_go_together_with_jitter_are_listed() {
    let checks = weak_signal();
    let report = jitter_factors(&refs(&checks));
    assert_eq!(
        report.tested, 3,
        "signal, processor, power saving; all checks share the other groups"
    );
    let names: Vec<Factor> = report.found.iter().map(|f| f.factor).collect();
    assert_eq!(names, [Factor::Signal]);
    let f = &report.found[0];
    assert!(f.strength > 0.9 && f.strength <= 1.0, "{}", f.strength);
    assert_eq!(
        (f.worse.label.as_str(), f.better.label.as_str()),
        ("low", "high")
    );
    assert!(f.worse.median_ms > f.better.median_ms + 5.0);
}

#[test]
fn groups_need_ten_checks_each() {
    let on_band = |mhz, jitter, n| {
        (0..n).map(move |i| {
            let mut m = jittery(1.0, 1.0, jitter + 0.1 * f64::from(i));
            m.wifi_freq_mhz = Some(mhz);
            m
        })
    };
    let mut checks: Vec<Measurement> = on_band(2412, 20.0, 12)
        .chain(on_band(5180, 3.0, 9))
        .collect();
    assert!(jitter_factors(&refs(&checks)).found.is_empty());
    checks.extend(on_band(5180, 3.0, 1));
    let report = jitter_factors(&refs(&checks));
    assert_eq!(report.found.len(), 1);
    let f = &report.found[0];
    assert_eq!(
        (f.factor, f.worse.label.as_str(), f.better.label.as_str()),
        (Factor::Band, "2.4 GHz", "5 GHz")
    );
}

#[test]
fn many_comparisons_make_the_bar_higher() {
    // Holm: 0.01*4, then 0.02*3, and never below the one before.
    let adjusted = holm(&[0.02, 0.01, 0.9, 0.021]);
    let want = [0.06, 0.04, 0.9, 0.06];
    for (a, w) in adjusted.iter().zip(want) {
        assert!((a - w).abs() < 1e-12, "{adjusted:?}");
    }
}

#[test]
fn spearman_follows_the_order_not_the_size() {
    let r = spearman(&[(1.0, 1.0), (2.0, 10.0), (3.0, 1000.0)]).unwrap();
    assert!((r - 1.0).abs() < 1e-12);
    let r = spearman(&[(1.0, 3.0), (2.0, 2.0), (3.0, 1.0)]).unwrap();
    assert!((r + 1.0).abs() < 1e-12);
    assert!(
        spearman(&[(1.0, 3.0), (1.0, 2.0)]).is_none(),
        "no order in the first value"
    );
}

#[test]
fn watched_hours_show_where_the_jitter_starts() {
    let hours = [
        [Some(0.5), Some(9.0), Some(9.5)],
        [Some(0.5), None, Some(1.0)],
        [None, None, Some(9.5)],
    ];
    let shares = pulse_origins(&hours, &Settings::default());
    let counts = [Origin::ProviderLine, Origin::Calm, Origin::Unknown].map(|o| shares.count(o));
    assert_eq!((shares.total(), counts), (3, [1, 1, 1]));
}

#[test]
fn outages_are_counted_with_about_a_minute_more() {
    let outage = |first: i64, last: i64, gateway_lost| Outage {
        first_lost_ms: MONDAY + first * 60_000,
        last_lost_ms: MONDAY + last * 60_000,
        lost_pings: 2,
        gateway_lost,
    };
    let sum = outage_summary(&[
        outage(0, 1, Some(true)),
        outage(9, 13, Some(false)),
        outage(20, 21, None),
    ]);
    assert_eq!((sum.count, sum.total_ms), (3, (2 + 5 + 2) * 60_000));
    assert_eq!((sum.home, sum.provider), (1, 1));
}

#[test]
fn every_factor_finds_its_field() {
    // 60 checks: in the first half every field is "bad" and the jitter is high.
    let checks: Vec<Measurement> = (0..60)
        .map(|i| {
            let bad = i < 30;
            let level = if bad { 80.0 } else { 10.0 } + f64::from(i % 5);
            let mut m = jittery(1.0, 1.0, level);
            // Checks of one evening are one case, so each is on another day.
            m.started_at_ms = MONDAY + i64::from(i) * DAY + if bad { 20 * HOUR } else { 2 * HOUR };
            m.wifi_signal_dbm = Some(-level);
            m.wifi_retry_pct = Some(level);
            m.wifi_channel_busy_pct = Some(level);
            m.link_speed_mbps = Some(1000.0 - level);
            m.cpu_pct = Some(level);
            m.background_rx_mbps = Some(level);
            m.background_tx_mbps = Some(level);
            m.conn_type = if bad {
                ConnType::Wifi
            } else {
                ConnType::Ethernet
            };
            m.wifi_freq_mhz = Some(if bad { 2437 } else { 5955 });
            m.wifi_ap = Some(if bad { "aa:01" } else { "aa:02" }.into());
            m.wifi_power_save = Some(bad);
            m.on_battery = Some(bad);
            m.vpn_active = bad;
            m.ip_version = Some(if bad { 4 } else { 6 });
            m.ping_target = Some(if bad { "far" } else { "near" }.into());
            m
        })
        .collect();
    let report = jitter_factors(&refs(&checks));
    assert_eq!((report.tested, report.found.len()), (16, 16));
    let mut names = std::collections::BTreeSet::new();
    for f in &report.found {
        names.insert(f.factor.label());
        assert!(
            f.worse.median_ms > 70.0 && f.better.median_ms < 20.0,
            "{f:?}"
        );
    }
    assert_eq!(names.len(), 16, "each factor has its own name");
    let sides = |factor| {
        let f = report.found.iter().find(|f| f.factor == factor).unwrap();
        (f.worse.label.clone(), f.better.label.clone())
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(sides(Factor::Signal), pair("low", "high"));
    assert_eq!(sides(Factor::Retries), pair("high", "low"));
    assert_eq!(sides(Factor::ConnType), pair("wifi", "cable"));
    assert_eq!(sides(Factor::Band), pair("2.4 GHz", "6 GHz"));
    assert_eq!(sides(Factor::Battery), pair("battery", "mains"));
    assert_eq!(sides(Factor::PowerSave), pair("on", "off"));
    assert_eq!(
        sides(Factor::TimeOfDay),
        pair("evening (18-24 h)", "night (0-6 h)")
    );
    assert_eq!(sides(Factor::IpVersion), pair("IPv4", "IPv6"));
}

#[test]
fn groups_have_names_for_all_types_and_times() {
    let types = [ConnType::Cellular, ConnType::Vpn, ConnType::Other];
    let checks: Vec<Measurement> = (0..60)
        .map(|i| {
            let mut m = jittery(
                1.0,
                1.0,
                f64::from(i % 20) + if i < 20 { 50.0 } else { 0.0 },
            );
            m.conn_type = types[i as usize / 20];
            m.started_at_ms =
                MONDAY + i64::from(i) * DAY + if i < 20 { 8 * HOUR } else { 14 * HOUR };
            m
        })
        .collect();
    let report = jitter_factors(&refs(&checks));
    let worse: Vec<&str> = report
        .found
        .iter()
        .map(|f| f.worse.label.as_str())
        .collect();
    assert_eq!(worse, ["mobile", "morning (6-12 h)"]);
}

#[test]
fn bufferbloat_grades_have_four_steps() {
    let grade = |loaded: f64| {
        let mut m = check(MONDAY, None);
        m.ping_ms = Some(10.0);
        m.loaded_ping_up_ms = Some(10.0 + loaded);
        bufferbloat(&refs(&vec![m; 5]), Phase::Upload)
            .unwrap()
            .grade
    };
    let grades = [29.0, 59.0, 199.0, 200.0].map(grade);
    assert_eq!(
        grades,
        [
            BloatGrade::Good,
            BloatGrade::Fair,
            BloatGrade::Poor,
            BloatGrade::Bad
        ]
    );
}

#[test]
fn every_metric_reads_its_own_field() {
    let mut m = check(MONDAY, Some(1.0));
    m.upload_mbps = Some(2.0);
    m.ping_ms = Some(3.0);
    m.loaded_ping_ms = Some(4.0);
    m.ping_jitter_ms = Some(5.0);
    m.packet_loss_pct = Some(6.0);
    m.gateway_jitter_ms = Some(7.0);
    m.isp_hop_jitter_ms = Some(8.0);
    use Metric as M;
    let all = [
        M::Download,
        M::Upload,
        M::Ping,
        M::LoadedPing,
        M::Jitter,
        M::Loss,
    ];
    assert_eq!(
        all.map(|k| k.of(&m)),
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0].map(Some)
    );
    assert_eq!(
        (M::GatewayJitter.of(&m), M::IspHopJitter.of(&m)),
        (Some(7.0), Some(8.0))
    );
    m.ping_ms = Some(f64::NAN);
    assert_eq!(M::Ping.of(&m), None);
}

#[test]
fn a_filter_without_times_keeps_the_rest() {
    let f = Filter {
        from_ms: Some(1),
        to_ms: Some(2),
        hide_under_load: true,
        ..Filter::default()
    };
    let want = Filter {
        hide_under_load: true,
        ..Filter::default()
    };
    assert_eq!(f.any_time(), want);
}

/// Long working days at a slow line, the rest at a fast one. Both are as always.
fn home_and_office(days: i64) -> Vec<Measurement> {
    (0..days * 24)
        .map(|h| {
            let office = h / 24 % 7 < 5 && (7..20).contains(&(h % 24));
            let wave = f64::from((h % 5) as i32);
            let mut m = check(
                MONDAY + h * HOUR,
                Some(if office { 30.0 } else { 100.0 } + wave),
            );
            m.isp = Some(if office { "Office Net" } else { "Home Net" }.into());
            m.ssid = Some(if office { "Office" } else { "Home" }.into());
            m
        })
        .collect()
}

#[test]
fn moving_between_home_and_office_is_not_slow_or_fast() {
    let checks = home_and_office(10);
    let set = Settings::default();
    let s = whole(&checks, Phase::Download, &set);
    assert_eq!((s.share.judged, s.share.slow), (240, 0));
    assert!(s.slowest_hours.is_none(), "{:?}", s.slowest_hours);
    assert_eq!(s.longest_slow, None);
    // Weekends and working days are mixed in another way, the verdict stays.
    for end in 4 * 24..10 * 24 {
        let day = last_day(&refs(&checks), Phase::Download, &set, MONDAY + end * HOUR);
        // The first weekend at home has hours that were never seen there before.
        assert!(day.is_none_or(|d| d.trend == Trend::Same), "{end}");
        assert!(
            end > 5 * 24
                || last_day(&refs(&checks), Phase::Download, &set, MONDAY + end * HOUR).is_some()
        );
    }
}

#[test]
fn a_new_provider_has_no_usual_speed_yet() {
    let mut checks = hourly(MONDAY, &[100.0; 72]);
    for (i, m) in checks.iter_mut().enumerate() {
        m.isp = Some(if i < 48 { "Old" } else { "New" }.into());
        m.download_mbps = Some(if i < 48 { 100.0 } else { 230.0 });
    }
    let end = MONDAY + 3 * DAY - 1;
    let set = Settings::default();
    assert_eq!(last_day(&refs(&checks), Phase::Download, &set, end), None);
}

/// Repeatable random numbers.
pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn share(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }

    pub(super) fn normal(&mut self) -> f64 {
        let size = (-2.0 * self.share().max(1e-12).ln()).sqrt();
        size * (std::f64::consts::TAU * self.share()).cos()
    }

    pub(super) fn between(&mut self, low: f64, high: f64) -> f64 {
        low + self.share() * (high - low)
    }
}

#[test]
fn a_long_slowdown_does_not_hide_itself() {
    let mut rng = Rng(7);
    let speeds: Vec<f64> = (0..24 * 37)
        .map(|h| if h < 24 * 30 { 100.0 } else { 40.0 } * (1.0 + 0.05 * rng.normal()))
        .collect();
    let checks = hourly(MONDAY, &speeds);
    let (before, week) = checks.split_at(24 * 30);
    let set = Settings::default();
    let s = summarize(&refs(week), Some(&refs(before)), Phase::Download, &set);
    assert_eq!((s.share.judged, s.share.slow), (168, 168));
    assert_eq!(s.longest_slow.unwrap().checks, 168);
    assert!(s.usually_slow_pct.unwrap() < 1.0);
    let change = change(&refs(week), &refs(before), Metric::Download, 0.0);
    assert!(matches!(change, Some(Change::Clear(pct)) if (-62.0..-58.0).contains(&pct)));
    // Nothing before: the week alone cannot say what is usual, but all together can.
    let s = summarize(&refs(week), Some(&[]), Phase::Download, &set);
    assert_eq!((s.measured, s.share.judged), (168, 0));
    let s = whole(&checks, Phase::Download, &set);
    assert_eq!((s.share.judged, s.share.slow), (888, 168));
}

#[test]
fn evenings_are_compared_with_evenings() {
    let speed = |h: i64| {
        if (18..23).contains(&(h % 24)) {
            60.0
        } else {
            100.0
        }
    };
    let mut checks: Vec<Measurement> = (0..24 * 30)
        .map(|h| check(MONDAY + h * HOUR, Some(speed(h))))
        .collect();
    checks.extend((18..23).map(|h| check(MONDAY + (24 * 30 + h) * HOUR, Some(60.0))));
    let end = MONDAY + 31 * DAY;
    let set = Settings::default();
    let day = last_day(&refs(&checks), Phase::Download, &set, end).unwrap();
    assert_eq!((day.trend, day.base.mbps), (Trend::Same, 60.0));
    let (before, now) = checks.split_at(24 * 30);
    let s = summarize(&refs(now), Some(&refs(before)), Phase::Download, &set);
    assert_eq!(s.share.percent(), Some(100.0));
    assert!(s.usually_slow_pct.unwrap() > 85.0, "so it is as always");
    // Only mornings before: nothing to compare an evening with.
    let mornings: Vec<&Measurement> = before
        .iter()
        .filter(|m| (6..12).contains(&(m.started_at_ms / HOUR % 24)))
        .chain(now)
        .collect();
    assert_eq!(last_day(&mornings, Phase::Download, &set, end), None);
}

#[test]
fn chance_is_not_shown_as_a_finding() {
    let set = Settings::default();
    let mut rng = Rng(99);
    for scatter in [0.1, 0.15, 0.25] {
        for days in [1, 3, 7, 30] {
            let runs = if days < 30 { 200 } else { 40 };
            let mut found = [0; 4];
            for _ in 0..runs {
                let speeds: Vec<f64> = (0..24 * days * 2)
                    .map(|_| 100.0 * (scatter * rng.normal()).exp())
                    .collect();
                let checks = hourly(MONDAY, &speeds);
                let (before, now) = checks.split_at(24 * days);
                let s = summarize(&refs(now), Some(&refs(before)), Phase::Download, &set);
                let change = change(&refs(now), &refs(before), Metric::Download, 0.0);
                let end = now[now.len() - 1].started_at_ms;
                let day = last_day(&refs(&checks), Phase::Download, &set, end);
                let day = day.is_none_or(|d| matches!(d.trend, Trend::Same | Trend::Unclear));
                found[0] += usize::from(!s.slowest_hours.is_none());
                found[1] += usize::from(matches!(change, Some(Change::Clear(_))));
                found[2] += usize::from(!day);
                found[3] += usize::from(s.longest_slow.is_some());
            }
            let most = runs / 20;
            assert!(
                found.iter().all(|n| *n <= most),
                "{scatter} {days}: {found:?}"
            );
        }
    }
}

/// Numbers like those of a real line of 80 Mbit/s: each server has its own range.
pub(super) fn scattering_line(rng: &mut Rng, hours: usize) -> Vec<Measurement> {
    let servers = [
        ("wtnet", 22.0, 45.0),
        ("cloudflare", 28.0, 79.0),
        ("vultr", 50.0, 92.0),
    ];
    (0..hours)
        .map(|h| {
            let (name, low, high) = servers[(rng.share() * 3.0) as usize % 3];
            let mut m = check(MONDAY + h as i64 * HOUR, Some(rng.between(low, high)));
            m.download_server = Some(name.into());
            m.upload_mbps = Some(rng.between(77.0, 84.0));
            m
        })
        .collect()
}

#[test]
fn a_line_whose_checks_scatter_is_not_called_slow() {
    const RUNS: usize = 40;
    let set = Settings::default();
    let mut rng = Rng(3);
    let (mut verdicts, mut hours, mut periods, mut slow, mut judged) = (0, 0, 0, 0, 0);
    for _ in 0..RUNS {
        let checks = scattering_line(&mut rng, 24 * 10);
        let (before, now) = checks.split_at(24 * 3);
        for phase in [Phase::Download, Phase::Upload] {
            let day = last_day(&refs(&checks), phase, &set, MONDAY + 10 * DAY).unwrap();
            verdicts += usize::from(!matches!(day.trend, Trend::Same | Trend::Unclear));
            let s = summarize(&refs(now), Some(&refs(before)), phase, &set);
            slow += s.share.slow;
            judged += s.share.judged;
            hours += usize::from(s.slowest_hours.is_some());
            periods += usize::from(s.longest_slow.is_some());
        }
        let report = by_server(&refs(&checks), Phase::Download);
        assert!(
            matches!(report.verdict, ServerVerdict::Yes { .. }),
            "that is real"
        );
    }
    assert!(verdicts <= 2 * RUNS / 20, "{verdicts}");
    assert!(
        hours <= 2 * RUNS / 20 && periods <= 2 * RUNS / 20,
        "{hours} {periods}"
    );
    assert!(slow * 50 < judged, "{slow} of {judged}");
}

#[test]
fn a_contract_counts_only_for_its_own_connections() {
    let mut checks = hourly(MONDAY, &[[250.0; 96].as_slice(), &[50.0; 24]].concat());
    for (i, m) in checks.iter_mut().enumerate() {
        let home = i < 96;
        m.conn_type = if home {
            ConnType::Ethernet
        } else {
            ConnType::Cellular
        };
        m.isp = Some(if home { "Fibre" } else { "Mobile" }.into());
    }
    let set = contract(250.0, &checks[0]);
    let end = MONDAY + 5 * DAY - 1;
    let day = |set| last_day(&refs(&checks), Phase::Download, set, end);
    assert_eq!(day(&set), None, "the mobile network has no usual speed yet");
    let s = whole(&checks, Phase::Download, &set);
    assert_eq!((s.share.judged, s.share.slow), (120, 0));
    let kinds: Vec<_> = s.usual.list().iter().map(|u| u.base.kind).collect();
    assert_eq!(kinds, [ReferenceKind::Contract, ReferenceKind::Median]);
    let mobile = contract(250.0, &checks[119]);
    assert_eq!(day(&mobile).unwrap().trend, Trend::Slower);
    let known = connections(&refs(&checks));
    assert_eq!(
        known,
        [Connection::of(&checks[0]), Connection::of(&checks[119])]
    );
    // Three below and two above say nothing about the line.
    let few = hourly(MONDAY, &[60.0, 60.0, 60.0, 120.0, 120.0]);
    let day = last_day(
        &refs(&few),
        Phase::Download,
        &contract(100.0, &few[0]),
        MONDAY + DAY - 1,
    );
    assert_eq!(day.unwrap().trend, Trend::Unclear);
}

#[test]
fn a_place_is_named_only_with_a_clear_majority() {
    let main = |home, line, unknown, calm| {
        let checks = [
            vec![jittery(9.0, 10.0, 10.0); home],
            vec![jittery(1.0, 10.0, 10.0); line],
            vec![jittery(5.0, 5.0, 5.5); unknown],
            vec![jittery(1.0, 1.0, 1.0); calm],
        ]
        .concat();
        jitter_origins(&refs(&checks), &Settings::default()).main()
    };
    let place = |origin, pct| Place { origin, pct };
    let (home, line) = (Origin::HomeNetwork, Origin::ProviderLine);
    assert_eq!(
        main(13, 14, 0, 73),
        MainOrigin::Between(place(line, 14.0), place(home, 13.0))
    );
    assert_eq!(main(0, 5, 60, 0), MainOrigin::MostlyUnknown);
    assert_eq!(main(5, 5, 60, 0), MainOrigin::MostlyUnknown);
    assert_eq!(main(30, 5, 10, 20), MainOrigin::From(home));
    assert_eq!(main(12, 9, 2, 20).clone(), {
        let all = 43.0;
        MainOrigin::Between(place(home, 1200.0 / all), place(line, 900.0 / all))
    });
    assert_eq!(main(20, 6, 16, 20), MainOrigin::Mixed, "less than half");
    // Checks without a ping are not a bad sign, they are missing.
    let empty = vec![check(MONDAY, None); 50];
    let shares = jitter_origins(&refs(&empty), &Settings::default());
    assert_eq!(
        (shares.total(), shares.main()),
        (0, MainOrigin::NotEnoughData)
    );
}

#[test]
fn equal_values_stay_together_and_sides_never_contradict() {
    // Nine of ten checks without other downloads: "none" against "some", not three thirds.
    let mut checks = Vec::new();
    for i in 0..100 {
        let busy = i % 5 == 0;
        let mut m = jittery(
            1.0,
            1.0,
            if busy { 9.0 } else { 3.0 } + f64::from(i % 7) * 0.1,
        );
        m.background_rx_mbps = Some(if busy { 1.0 + f64::from(i) } else { 0.0 });
        // One value for most checks, and lower ones for the rest.
        m.link_speed_mbps = Some(if busy { 65.0 - f64::from(i % 3) } else { 866.7 });
        checks.push(m);
    }
    let report = jitter_factors(&refs(&checks));
    let find = |factor| report.found.iter().find(|f| f.factor == factor).unwrap();
    let f = find(Factor::BackgroundDown);
    let side = |s: &Side| (s.label.clone(), s.checks);
    assert_eq!(side(&f.worse), ("some".into(), 20));
    assert_eq!(side(&f.better), ("none".into(), 80));
    let f = find(Factor::LinkSpeed);
    assert_eq!(
        (side(&f.worse), side(&f.better)),
        (("low".into(), 20), ("high".into(), 80))
    );
    // Jitter that also drifts over time once turned the sentence around.
    let mut rng = Rng(11);
    let mut found = 0;
    for run in 0..300 {
        let calm = rng.between(0.7, 0.95);
        let n = 60 + run % 5 * 40;
        let checks: Vec<Measurement> = (0..n)
            .map(|i| {
                let busy = rng.share() > calm;
                let drift = if i < n / 3 { 1.6 } else { 1.0 };
                let more = if busy { 1.7 } else { 1.0 };
                let mut m = jittery(1.0, 1.0, 3.0 * drift * more * (0.4 * rng.normal()).exp());
                m.background_rx_mbps = Some(if busy { rng.between(1.0, 2.0) } else { 0.0 });
                m
            })
            .collect();
        for f in jitter_factors(&refs(&checks)).found {
            found += 1;
            assert!(f.worse.median_ms > f.better.median_ms, "{f:?}");
        }
    }
    assert!(found > 30, "{found}");
}

#[test]
fn servers_are_compared_on_the_same_connection_only() {
    let mut rng = Rng(3);
    let mut used = |server: &str, isp: &str, mbps: f64, n: usize| {
        let speeds: Vec<f64> = (0..n).map(|_| mbps * (0.1 * rng.normal()).exp()).collect();
        let mut checks = on_server(server, &speeds);
        for m in &mut checks {
            m.isp = Some(isp.into());
        }
        checks
    };
    let mut checks = used("ovh", "Office", 50.0, 30);
    checks.extend(used("wtnet", "Fibre", 250.0, 30));
    let report = by_server(&refs(&checks), Phase::Download);
    assert_eq!(report.verdict, ServerVerdict::NotEnoughData);
    assert_eq!((report.overall_mbps, report.rows[0].diff_pct), (None, None));
    // The same servers on one line: now the difference is theirs.
    checks.extend(used("ovh", "Fibre", 150.0, 30));
    let report = by_server(&refs(&checks), Phase::Download);
    let ServerVerdict::Yes {
        best,
        worst,
        gap_pct,
    } = report.verdict
    else {
        panic!("{:?}", report.verdict)
    };
    assert_eq!((best.as_str(), worst.as_str()), ("wtnet", "ovh"));
    assert!((30.0..50.0).contains(&gap_pct), "{gap_pct}");
    assert!(report.rows[0].diff_pct.unwrap() > 15.0);
}

#[test]
fn a_filter_knows_whether_it_picks_a_connection() {
    let f = Filter {
        from_ms: Some(1),
        status: Some(Status::Ok),
        hide_under_load: true,
        ..Filter::default()
    };
    assert!(!f.picks_connection());
    let f = Filter {
        isp: Some("A".into()),
        ..f
    };
    assert!(f.picks_connection());
}

#[test]
fn weights_count_like_copies() {
    let median = weighted_median([(1.0, 1.0), (5.0, 3.0), (9.0, 1.0), (2.0, 0.0)]);
    assert_eq!(median, Some(5.0));
    assert_eq!(
        weighted_median([(1.0, 2.0), (3.0, 1.0), (4.0, 1.0)]),
        Some(2.0)
    );
    assert_eq!(weighted_median([]), None);
    assert_eq!(earlier_from(40 * DAY, 41 * DAY), 10 * DAY);
    assert_eq!(earlier_from(100 * DAY, 190 * DAY), 10 * DAY);
}
