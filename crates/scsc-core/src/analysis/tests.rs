// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{ConnType, Measurement, Outage, Phase, PulseBucket, PulseStats, Status};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Monday, 2024-01-01 00:00 UTC.
const MONDAY: i64 = 1_704_067_200_000;

fn check(started_at_ms: i64, down: Option<f64>) -> Measurement {
    let json = format!(
        r#"{{"id":1,"started_at_ms":{started_at_ms},"finished_at_ms":{},"utc_offset_min":0,
        "status":"ok","hostname":"desk","os":"linux","conn_type":"wifi","vpn_active":false,
        "under_load":false}}"#,
        started_at_ms + 60_000
    );
    let mut m: Measurement = serde_json::from_str(&json).expect("valid test check");
    m.download_mbps = down;
    m
}

/// One check per hour from `start`.
fn hourly(start: i64, speeds: &[f64]) -> Vec<Measurement> {
    speeds
        .iter()
        .zip(0..)
        .map(|(v, i)| check(start + i * HOUR, Some(*v)))
        .collect()
}

fn refs(checks: &[Measurement]) -> Vec<&Measurement> {
    checks.iter().collect()
}

fn on_server(server: &str, speeds: &[f64]) -> Vec<Measurement> {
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
fn change_needs_a_base() {
    assert_eq!(change_pct(50.0, 100.0), Some(-50.0));
    assert_eq!(change_pct(50.0, 0.0), None);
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

#[test]
fn the_reference_is_the_contract_or_else_the_median() {
    let mut checks = hourly(MONDAY, &[80.0, 90.0, 100.0, 110.0, 120.0]);
    let set = Settings::default();
    let line = |checks: &[Measurement], set: &Settings| {
        let r = References::of(&refs(checks), Phase::Download, set).line()?;
        Some((r.mbps, r.kind))
    };
    assert_eq!(line(&checks, &set), Some((100.0, ReferenceKind::Median)));
    let contract = Settings {
        contract_down_mbps: Some(200.0),
        ..set
    };
    assert_eq!(
        line(&checks, &contract),
        Some((200.0, ReferenceKind::Contract))
    );
    checks[0].under_load = true;
    assert_eq!(line(&checks, &set), None, "only 4 count");
    // Two connections: one line would be wrong for both.
    let mixed = home_and_office(3);
    assert_eq!(line(&mixed, &set), None);
    assert!(line(&mixed, &contract).is_some());
    let usual = References::of(&refs(&mixed), Phase::Download, &set);
    let seen: Vec<_> = usual.medians().iter().map(|u| (u.mbps, u.checks)).collect();
    assert_eq!(seen, [(32.0, 39), (102.0, 33)], "the most used one first");
}

#[test]
fn slow_is_below_the_share_and_none_is_not_slow() {
    let set = Settings::default();
    let r = References::of(&refs(&hourly(MONDAY, &[100.0; 5])), Phase::Download, &set);
    let of = |v| judge(&check(MONDAY, v), Phase::Download, &r, &set);
    assert_eq!(of(Some(69.9)), Some(Speed::Slow));
    assert_eq!(of(Some(70.0)), Some(Speed::Normal));
    assert_eq!(of(Some(130.1)), Some(Speed::Fast));
    assert_eq!(of(Some(0.0)), Some(Speed::Slow));
    assert_eq!(of(None), None);
    let mut busy = check(MONDAY, Some(1.0));
    busy.under_load = true;
    assert_eq!(judge(&busy, Phase::Download, &r, &set), None);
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
    let set = Settings {
        contract_down_mbps: Some(100.0),
        ..Settings::default()
    };
    let s = summarize(&refs(&checks), Phase::Download, &set);
    assert_eq!(
        (s.share.judged, s.share.slow, s.share.percent()),
        (4, 1, None)
    );
    checks.push(check(MONDAY + 6 * HOUR, Some(100.0)));
    let s = summarize(&refs(&checks), Phase::Download, &set);
    assert_eq!(s.share.percent(), Some(20.0));
    let up = summarize(&refs(&checks), Phase::Upload, &set);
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
    let p = summarize(&refs(&checks), Phase::Download, &set)
        .longest_slow
        .unwrap();
    assert_eq!((p.from_ms, p.checks), (MONDAY + 8 * HOUR, 4));
    assert_eq!(p.to_ms, MONDAY + 11 * HOUR + 60_000);

    let mut gap = hourly(MONDAY, &[10.0, 10.0]);
    gap.extend(hourly(MONDAY + 2 * DAY, &[10.0, 10.0, 10.0]));
    let contract = Settings {
        contract_down_mbps: Some(100.0),
        ..set
    };
    let p = summarize(&refs(&gap), Phase::Download, &contract)
        .longest_slow
        .unwrap();
    assert_eq!(
        (p.from_ms, p.checks),
        (MONDAY + 2 * DAY, 3),
        "nobody knows what was in the gap"
    );
}

#[test]
fn slowest_hours_are_below_the_median_and_seen_often_enough() {
    let mut checks = Vec::new();
    for day in 0..4 {
        for hour in (0..24).filter(|h| *h != 5) {
            let v = if hour == 20 {
                40.0
            } else if hour == 21 {
                60.0
            } else {
                100.0
            };
            checks.push(check(MONDAY + day * DAY + hour * HOUR, Some(v)));
        }
    }
    // Seen only once: could be chance.
    checks.push(check(MONDAY + 4 * DAY + 5 * HOUR, Some(1.0)));
    let s = summarize(&refs(&checks), Phase::Download, &Settings::default());
    let hours: Vec<usize> = s.slowest_hours.iter().map(|h| h.hour).collect();
    assert_eq!(hours, [20, 21]);
}

#[test]
fn the_last_day_is_compared_with_the_time_before() {
    let mut checks = hourly(MONDAY, &[94.0; 48]);
    checks.extend(hourly(MONDAY + 2 * DAY, &[61.0; 24]));
    let end = MONDAY + 3 * DAY - 1;
    let set = Settings::default();
    let r = last_day(&refs(&checks), Phase::Download, &set, end).unwrap();
    assert_eq!(
        (r.recent.median, r.recent.count, r.base.mbps),
        (61.0, 24, 94.0)
    );
    assert_eq!(r.trend, Trend::Slower);
    // Without earlier checks there is no "usual", but a contract is enough.
    assert!(last_day(&refs(&checks[48..]), Phase::Download, &set, end).is_none());
    let contract = Settings {
        contract_down_mbps: Some(64.0),
        ..set
    };
    let r = last_day(&refs(&checks[48..]), Phase::Download, &contract, end).unwrap();
    assert_eq!(
        (r.base.kind, r.trend),
        (ReferenceKind::Contract, Trend::Same)
    );
    assert!(last_day(&refs(&checks), Phase::Download, &set, end + 21 * HOUR).is_none());
}

#[test]
fn trends_have_four_steps() {
    let set = Settings::default();
    let of = |v| Trend::of(v, 100.0, &set);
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
    assert!((down.rows[0].diff_pct.unwrap() - 33.333).abs() < 0.01);
    assert_eq!(down.rows[1].ping_ms, None, "not measured is not zero");
    let up = by_server(&refs(&checks), Phase::Upload);
    assert_eq!(
        (
            up.rows[0].name.as_str(),
            up.rows[0].spread.count,
            up.rows[0].ping_ms
        ),
        ("u", 2, None)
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
    let mut m = check(MONDAY, None);
    m.gateway_loss_pct = Some(0.0);
    m.isp_hop_loss_pct = Some(10.0);
    m.packet_loss_pct = Some(10.0);
    let checks = [m];
    assert_eq!(loss_origins(&refs(&checks)).count(Origin::ProviderLine), 1);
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
    m.gateway_loaded_ping_ms = None;
    assert_eq!(of(&m, Phase::Download).unwrap().place, BloatPlace::Unknown);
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

fn minute(i: i64, gateway: f64, isp: f64, internet: f64) -> PulseBucket {
    let one = |ms: f64| PulseStats {
        sent: 1,
        lost: 0,
        median_ms: Some(ms),
        p95_ms: Some(ms),
        max_ms: Some(ms),
    };
    PulseBucket {
        start_ms: MONDAY + i * 60_000,
        gateway: one(gateway),
        isp_hop: one(isp),
        internet: one(internet),
    }
}

#[test]
fn single_pulses_show_where_the_spikes_start() {
    // Every fifth ping spikes, from the line of the provider on.
    let spikes: Vec<PulseBucket> = (0..60)
        .map(|i| {
            let extra = if i % 5 == 0 { 50.0 } else { 0.0 };
            minute(i, 2.0, 10.0 + extra, 20.0 + extra)
        })
        .collect();
    let shares = pulse_origins(&spikes, &Settings::default());
    assert_eq!((shares.total(), shares.count(Origin::ProviderLine)), (3, 3));
    assert_eq!(
        pulse_origins(&spikes[..19], &Settings::default()).total(),
        0
    );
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
            m.started_at_ms = MONDAY + if bad { 20 * HOUR } else { 2 * HOUR };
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
            m.started_at_ms = MONDAY + if i < 20 { 8 * HOUR } else { 14 * HOUR };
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
    let s = summarize(&refs(&checks), Phase::Download, &set);
    assert_eq!((s.share.judged, s.share.slow), (240, 0));
    assert!(s.slowest_hours.is_empty(), "{:?}", s.slowest_hours);
    assert_eq!(s.longest_slow, None);
    // Weekends and working days are mixed in another way, the verdict stays.
    for end in 4 * 24..10 * 24 {
        let day = last_day(&refs(&checks), Phase::Download, &set, MONDAY + end * HOUR);
        assert_eq!(day.unwrap().trend, Trend::Same, "{end}");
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
