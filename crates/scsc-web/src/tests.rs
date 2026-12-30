// SPDX-License-Identifier: GPL-3.0-or-later
use std::cell::Cell;
use std::future::poll_fn;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use scsc_core::analysis::*;
use scsc_core::{
    ApiPulses, ComputerStats, ConnType, Measurement, Outage, Phase, PulseBucket, PulseStats, Status,
};

use crate::csv;
use crate::curve::{Bend, bends};
use crate::data::{both, choices, jitter_facts, merge, mostly};
use crate::details;
use crate::format as f;
use crate::pulses;
use crate::scale::{axis_limit, heat_level, nice_axis, time_ticks};
use crate::series::{
    Mode, Point, Stop, Tie, across, bucket_at, count_visible, heights, line_segments, lines, lone,
    max_gap, mode, nearest, points, slow_spots, visible,
};
use crate::state::{Prefs, Range, Tab, Theme, assign_slots, more_filters, name_of};
use crate::table::{Column, Table, page_count};
use crate::text;
use crate::tiles::{Shown, Tile, Tone, tiles};
use crate::time::{self, HOUR, MINUTE};
use crate::view::{Part, Window, overview_drag, overview_part, pinch};

const DAY: f64 = 86_400_000.0;
/// Monday, 2024-01-01 00:00 UTC.
const MONDAY: i64 = 1_704_067_200_000;
const T0: f64 = MONDAY as f64;

fn utc(_: f64) -> i32 {
    0
}

/// Berlin: one hour, and two from 2024-03-31 01:00 UTC on.
fn berlin(ms: f64) -> i32 {
    if ms >= 1_711_846_800_000.0 { 120 } else { 60 }
}

pub fn check(id: i64, started_at_ms: i64, down: Option<f64>) -> Measurement {
    let json = format!(
        r#"{{"id":{id},"started_at_ms":{started_at_ms},"finished_at_ms":{},"utc_offset_min":60,
        "status":"ok","hostname":"desk","os":"linux","conn_type":"wifi","vpn_active":false,
        "under_load":false}}"#,
        started_at_ms + 60_000
    );
    let mut m: Measurement = serde_json::from_str(&json).expect("valid test check");
    m.download_mbps = down;
    m
}

fn window(from_days: f64, to_days: f64) -> Window {
    Window::new(T0 + from_days * DAY, T0 + to_days * DAY)
}

#[test]
fn zoom_keeps_the_time_under_the_pointer() {
    let bounds = window(0.0, 10.0);
    let anchor = T0 + 3.0 * DAY;
    let z = bounds.zoom_at(anchor, 0.5, &bounds);
    assert_eq!(z.span(), 5.0 * DAY);
    let share = |w: &Window| (anchor - w.from) / w.span();
    assert!((share(&z) - share(&bounds)).abs() < 1e-9);
}

#[test]
fn zoom_and_pan_stay_inside() {
    let bounds = window(0.0, 10.0);
    assert_eq!(
        window(2.0, 4.0).zoom_at(T0 + 2.0 * DAY, 100.0, &bounds),
        bounds
    );
    let tiny = bounds.zoom_at(T0, 1e-9, &bounds);
    assert_eq!(tiny.span(), Window::MIN_SPAN);
    assert_eq!(
        window(2.0, 4.0).pan_by(-5.0 * DAY, &bounds),
        window(0.0, 2.0)
    );
    assert_eq!(
        window(2.0, 4.0).pan_by(50.0 * DAY, &bounds),
        window(8.0, 10.0)
    );
    assert_eq!(window(2.0, 4.0).pan_by(DAY, &bounds), window(3.0, 5.0));
}

#[test]
fn new_data_keeps_the_zoom() {
    // The new time is longer, so that keeping the old length would show.
    let (old, new) = (window(0.0, 7.0), window(1.0, 10.0));
    assert_ne!(old.clamped(&new), new);
    assert_eq!(old.follow(&old, &new), new, "everything stays everything");
    assert_eq!(window(2.0, 3.0).follow(&old, &new), window(2.0, 3.0));
    assert_eq!(
        window(0.0, 2.0).follow(&old, &new),
        window(1.0, 3.0),
        "old edge is gone"
    );
}

#[test]
fn pinch_holds_both_fingers() {
    let bounds = window(0.0, 100.0);
    let w = window(40.0, 60.0);
    let z = pinch(&w, (100.0, 300.0), (0.0, 400.0), 400.0, &bounds);
    // Before: 100 px is day 45 and 300 px is day 55. Now they are at the edges.
    assert!((z.from - (T0 + 45.0 * DAY)).abs() < 1.0 && (z.to - (T0 + 55.0 * DAY)).abs() < 1.0);
    let z = pinch(&w, (200.0, 200.0), (200.0, 200.0), 400.0, &bounds);
    assert!(z.span().is_finite());
}

#[test]
fn the_overview_window_can_be_moved_and_sized() {
    let bounds = window(0.0, 10.0);
    let w = window(2.0, 4.0);
    // 1000 px wide: the window is from 200 to 400.
    assert_eq!(overview_part(&w, 203.0, 1000.0, &bounds), Part::From);
    assert_eq!(overview_part(&w, 396.0, 1000.0, &bounds), Part::To);
    assert_eq!(overview_part(&w, 300.0, 1000.0, &bounds), Part::Body);
    assert_eq!(overview_part(&w, 700.0, 1000.0, &bounds), Part::Outside);
    let drag = |part| overview_drag(&w, part, 100.0, 1000.0, &bounds);
    assert_eq!(drag(Part::Body), window(3.0, 5.0));
    assert_eq!(drag(Part::From), window(3.0, 4.0));
    assert_eq!(drag(Part::To), window(2.0, 5.0));
    let crossed = overview_drag(&w, Part::From, 900.0, 1000.0, &bounds);
    assert!(crossed.span() >= Window::MIN_SPAN && crossed.to == w.to);
}

#[test]
fn axes_have_clean_numbers() {
    assert_eq!(
        nice_axis(94.0, 4),
        (100.0, vec![0.0, 20.0, 40.0, 60.0, 80.0, 100.0])
    );
    assert_eq!(nice_axis(0.7, 4).0, 0.8);
    let (top, ticks) = nice_axis(0.0, 4);
    assert!(top > 0.0 && ticks.len() > 1);
}

#[test]
fn one_spike_does_not_flatten_the_chart() {
    let mut values = vec![20.0; 99];
    values.push(3000.0);
    assert_eq!(axis_limit(&values, 1.0), 30.0);
    assert_eq!(axis_limit(&[10.0, 25.0], 1.0), 25.0);
    // Loss is mostly zero; the few other values are the story.
    let mut loss = vec![0.0; 99];
    loss.push(10.0);
    assert_eq!(axis_limit(&loss, 1.0), 10.0);
    assert_eq!(axis_limit(&[], 5.0), 5.0);
}

fn labels(w: Window, width: f64, off: time::Offset) -> Vec<String> {
    time_ticks(&w, width, off)
        .into_iter()
        .map(|t| t.label)
        .collect()
}

#[test]
fn time_ticks_fit_the_zoom() {
    assert_eq!(
        labels(window(0.0, 1.0), 420.0, &utc),
        ["1 Jan", "06:00", "12:00", "18:00", "2 Jan"]
    );
    assert_eq!(
        labels(window(0.0, 28.0), 500.0, &utc),
        ["1 Jan", "8 Jan", "15 Jan", "22 Jan", "29 Jan"]
    );
    // A week on a phone.
    assert!(labels(window(0.3, 7.3), 290.0, &utc).len() >= 3);
    let year = labels(window(-31.0, 334.0), 1200.0, &utc);
    assert_eq!(year[..3], ["Dec", "Jan 2024", "Feb"]);
    let long = labels(window(0.0, 3650.0), 1000.0, &utc);
    assert!(long.len() <= 12 && long[0] == "Jan 2024", "{long:?}");
}

#[test]
fn ticks_stay_at_local_midnight_over_a_clock_change() {
    // 2024-03-29 to 2024-04-02 in Berlin.
    let w = window(88.0, 92.0);
    let ticks = time_ticks(&w, 500.0, &berlin);
    assert!(ticks.len() >= 4);
    for t in ticks {
        let c = time::civil(t.t as i64, &berlin);
        assert_eq!((c.hour, c.minute), (0, 0), "{}", t.label);
    }
}

#[test]
fn dates_go_there_and_back() {
    assert_eq!(time::date_time(MONDAY, &berlin), "1 Jan 2024, 01:00");
    assert_eq!(time::iso_utc(MONDAY + 1500), "2024-01-01T00:00:01Z");
    assert_eq!(time::date_input(MONDAY, &utc), "2024-01-01");
    assert_eq!(
        time::parse_date("2024-02-29").map(|d| time::day_start(d, &utc)),
        Some(MONDAY + 59 * 86_400_000)
    );
    for bad in [
        "",
        "2024-13-01",
        "2023-02-29",
        "2024-01",
        "x-y-z",
        "2024-01-01-01",
    ] {
        assert_eq!(time::parse_date(bad), None, "{bad}");
    }
}

#[test]
fn a_chosen_day_is_a_whole_local_day() {
    let day = Range::Custom {
        from: Some("2024-03-31".into()),
        to: Some("2024-03-31".into()),
    };
    let (from, to) = day.resolve(0, &berlin);
    let length = to.unwrap() - from.unwrap() + 1;
    assert_eq!(
        length,
        23 * HOUR,
        "the day of the clock change has 23 hours"
    );
    assert_eq!(
        Range::Day.resolve(MONDAY, &utc),
        (Some(MONDAY - 24 * HOUR), Some(MONDAY))
    );
    assert_eq!(Range::All.resolve(MONDAY, &utc), (None, None));
}

#[test]
fn numbers_are_short_and_missing_is_a_dash() {
    assert_eq!(f::number(94.26), "94.3");
    assert_eq!(f::number(941.6), "942");
    assert_eq!(f::number(0.04), "0.04");
    assert_eq!(f::number(0.0), "0");
    assert_eq!(f::value(None, "ms"), "not measured");
    assert_eq!(f::value(Some(0.0), "ms"), "0 ms");
    assert_eq!(f::duration(59 * MINUTE), "59 min");
    assert_eq!(f::duration(150 * MINUTE), "2 h 30 min");
    assert_eq!(f::duration(50 * HOUR), "2 d 2 h");
    assert_eq!(f::signed_pct(-35.2), "\u{2212}35 %");
    assert_eq!(f::signed_pct(3.0), "+3 %");
    assert_eq!(f::signed_pct(0.2), "0 %");
}

/// The verdict against a contract of 100 Mbit/s.
fn against_100(m: &Measurement) -> Option<bool> {
    let set = Settings {
        contract_down_mbps: Some(100.0),
        contract_for: vec![Connection::of(m)],
        ..Settings::default()
    };
    let usual = References::of(&[m], None, Phase::Download, &set);
    is_slow(m, Phase::Download, &usual, &set)
}

fn series(values: &[(i64, Option<f64>)]) -> Vec<Point> {
    let checks: Vec<Measurement> = values
        .iter()
        .map(|(h, v)| check(*h, MONDAY + h * HOUR, *v))
        .collect();
    let all: Vec<&Measurement> = checks.iter().collect();
    points(&all, Metric::Download, against_100)
}

#[test]
fn lines_stop_at_missing_checks_and_values() {
    let v = Some(90.0);
    let p = series(&[(0, v), (1, v), (2, None), (3, v), (4, v), (9, v), (10, v)]);
    let gap = max_gap(&[0, 1, 2, 3, 4, 5, 6]);
    let s = line_segments(&p, gap);
    assert_eq!(s.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2]);
}

#[test]
fn a_busy_computer_is_skipped_by_the_line_but_kept_as_a_point() {
    let mut a = check(1, MONDAY, Some(90.0));
    let mut b = check(2, MONDAY + HOUR, Some(5.0));
    b.under_load = true;
    let c = check(3, MONDAY + 2 * HOUR, Some(90.0));
    a.download_mbps = Some(20.0);
    let p = points(&[&a, &b, &c], Metric::Download, against_100);
    assert_eq!((p[0].slow, p[1].slow, p[2].slow), (true, false, false));
    assert!(p[1].busy && p[1].v == Some(5.0));
    assert_eq!(
        line_segments(&p, 3.0 * HOUR as f64),
        [vec![(p[0].t, 20.0), (p[2].t, 90.0)]]
    );
}

fn ties(points: &[Point], w: &Window, mode: Mode, gap: f64) -> Vec<Tie> {
    crate::series::ties(points, w, mode, gap, &lines(points, w, mode, gap))
}

/// Hours and values at both ends of each dashed line.
fn hours(ties: &[Tie]) -> Vec<[(f64, f64); 2]> {
    let hour = |(t, v): (f64, f64)| ((t - T0) / HOUR as f64, v);
    ties.iter().map(|tie| tie.map(hour)).collect()
}

const GAP: f64 = 2.5 * HOUR as f64;

// REQ-026
#[test]
fn dashes_go_through_checks_under_load() {
    let v = Some(90.0);
    let mut p = series(&[(0, v), (1, Some(20.0)), (2, Some(30.0)), (3, v), (4, v)]);
    (p[1].busy, p[2].busy) = (true, true);
    assert_eq!(
        hours(&ties(&p, &window(0.0, 1.0), Mode::Single, GAP)),
        [
            [(0.0, 90.0), (1.0, 20.0)],
            [(1.0, 20.0), (2.0, 30.0)],
            [(2.0, 30.0), (3.0, 90.0)]
        ],
        "from 3 to 4 the solid line is enough"
    );
    // A check under load without a value neither ends the solid line nor asks for a dash.
    p[1].v = None;
    p[2].v = None;
    let wide = 3.5 * HOUR as f64;
    assert!(ties(&p, &window(0.0, 1.0), Mode::Single, wide).is_empty());
    assert_eq!(line_segments(&p, wide).len(), 1);
}

// REQ-026
#[test]
fn dashes_go_straight_over_breaks_and_never_to_zero() {
    let v = Some(90.0);
    let p = series(&[(0, v), (1, v), (2, None), (3, Some(70.0)), (9, v), (10, v)]);
    assert_eq!(
        hours(&ties(&p, &window(0.0, 1.0), Mode::Single, GAP)),
        [[(1.0, 90.0), (3.0, 70.0)], [(3.0, 70.0), (9.0, 90.0)]]
    );
    // The window lies inside of a break, and the checks next to it have no value.
    let p = series(&[(0, v), (1, None), (40, None), (50, Some(10.0)), (51, v)]);
    let inside = window(0.5, 1.0);
    assert_eq!(
        hours(&ties(&p, &inside, Mode::Single, GAP)),
        [[(0.0, 90.0), (50.0, 10.0)]]
    );
    // Before the first and after the last value there is nothing to connect.
    assert!(ties(&p, &window(3.0, 4.0), Mode::Single, GAP).is_empty());
    assert!(ties(&p, &window(-2.0, -1.0), Mode::Single, GAP).is_empty());
    assert!(ties(&[], &inside, Mode::Single, GAP).is_empty());
}

// REQ-026
#[test]
fn dashes_connect_the_medians_of_long_times() {
    let day = |day: i64, v: f64| (0..24).map(move |h| (day * 24 + h, Some(v + h as f64)));
    let values: Vec<(i64, Option<f64>)> = day(0, 10.0)
        .chain(day(1, 20.0))
        .chain(day(9, 50.0))
        .collect();
    let mut p = series(&values);
    let buckets = Mode::Buckets {
        width_ms: 24 * HOUR,
        offset_ms: 0,
    };
    let wanted = [[(36.0, 31.5), (9.0 * 24.0 + 12.0, 61.5)]];
    let all = window(0.0, 10.0);
    assert_eq!(hours(&ties(&p, &all, buckets, GAP)), wanted);
    let seen = lines(&p, &all, buckets, GAP);
    assert_eq!(across(&seen), ties(&p, &all, buckets, GAP));
    // Nothing but the break is in sight: the same line, between the same medians.
    let dashes = hours(&ties(&p, &window(4.0, 5.0), buckets, GAP));
    assert!(dashes.contains(&wanted[0]), "{dashes:?}");
    // Checks under load are in no median, so they are no place to start from.
    for p in &mut p[48..] {
        p.busy = true;
    }
    assert!(ties(&p, &all, buckets, GAP).is_empty());
    // The same holds for a check without a value, also outside of the window.
    p[47].v = None;
    assert!(ties(&p, &window(4.0, 5.0), buckets, GAP).is_empty());
}

/// The pieces of the lines that touch the window: both ends and the bend between them.
fn pieces(lines: &[Vec<Stop>], w: &Window) -> Vec<(Stop, Stop, Bend)> {
    let mut found = Vec::new();
    for line in lines {
        let places: Vec<(f64, f64)> = line.iter().map(|s| ((s.t - T0) / DAY, s.v)).collect();
        let ends = line.windows(2).zip(bends(&places));
        found.extend(
            ends.map(|(s, bend)| (s[0], s[1], bend))
                .filter(|(from, to, _)| to.t > w.from && from.t < w.to),
        );
    }
    found
}

// REQ-025
#[test]
fn a_curve_keeps_its_bend_while_the_time_moves() {
    let four = [(0, 40.0), (1, 60.0), (2, 200.0), (3, 60.0)];
    let four = series(&four.map(|(h, v)| (h, Some(v))));
    for hours in [1.9, 2.1, 2.9] {
        let w = window(0.0, hours / 24.0);
        let (from, to, bend) = pieces(&lines(&four, &w, Mode::Single, GAP), &w)[1];
        let middle = (from.v + 3.0 * (bend.c1.1 + bend.c2.1) + to.v) / 8.0;
        assert!((middle - 134.375).abs() < 1e-9, "{hours} h: {middle}");
    }

    // The same with checks under load, checks without a value and breaks.
    let values: Vec<(i64, Option<f64>)> = (0..400)
        .filter(|h| !(150..190).contains(h))
        .map(|h| (h, (h % 29 != 0).then_some((h * h % 97) as f64)))
        .collect();
    let mut p = series(&values);
    for p in p.iter_mut().step_by(7) {
        p.busy = true;
    }
    let buckets = Mode::Buckets {
        width_ms: 6 * HOUR,
        offset_ms: HOUR,
    };
    for (mode, days) in [(Mode::Single, 0.4), (buckets, 2.0)] {
        let all = lines(&p, &window(0.0, 17.0), mode, GAP);
        for step in 0..600 {
            let from = f64::from(step) / 40.0;
            let w = window(from, from + days);
            let seen = pieces(&lines(&p, &w, mode, GAP), &w);
            assert_eq!(seen, pieces(&all, &w), "{mode:?}, day {from}");
        }
    }
}

// REQ-025
#[test]
fn values_out_of_sight_do_not_change_the_axis() {
    let values: Vec<(i64, Option<f64>)> = (0..240)
        .map(|h| (h, Some(if (72..168).contains(&h) { 10.0 } else { 900.0 })))
        .collect();
    let p = series(&values);
    let buckets = Mode::Buckets {
        width_ms: 24 * HOUR,
        offset_ms: 0,
    };
    let w = window(3.2, 6.8);
    let seen = lines(&p, &w, buckets, GAP);
    assert!(seen[0].iter().any(|s| s.high > 800.0), "drawn to the edge");
    assert_eq!(heights(&seen, &w), [10.0; 4]);
}

/// Groups of six hours for 30 days, always 100. Two hours ago a new one began, with 300.
fn half_a_group() -> (Vec<Point>, Mode, Window) {
    let hours = 30 * 24;
    let values: Vec<(i64, Option<f64>)> = (0..hours + 2)
        .map(|h| (h, Some(if h < hours { 100.0 } else { 300.0 })))
        .collect();
    let buckets = Mode::Buckets {
        width_ms: 6 * HOUR,
        offset_ms: 0,
    };
    (series(&values), buckets, window(0.2, 30.0 + 2.0 / 24.0))
}

// REQ-012
#[test]
fn the_newest_group_counts_for_the_axis_from_its_first_check() {
    let (p, buckets, w) = half_a_group();
    let seen = heights(&lines(&p, &w, buckets, GAP), &w);
    assert_eq!(seen.last(), Some(&300.0));
    // So does the first one, whose middle has just gone; the time before it does not.
    assert_eq!(seen.len(), 30 * 4 + 1);
    let next = Window::new(T0 + 0.25 * DAY, w.to);
    assert_eq!(
        heights(&lines(&p, &next, buckets, GAP), &next).len(),
        30 * 4
    );
}

// REQ-012
#[test]
fn a_lone_group_has_its_dot_inside_of_the_window() {
    let (p, buckets, w) = half_a_group();
    let dots = |p: &[Point], w: &Window, mode| -> Vec<(f64, f64)> {
        let lines = lines(p, w, mode, GAP);
        lines.iter().filter_map(|line| lone(line, w)).collect()
    };
    // Its middle is still to come, or already gone.
    let newest = &p[30 * 24..];
    assert_eq!(dots(newest, &w, buckets), [(w.to, 300.0)]);
    let late = Window::new(T0 + 30.2 * DAY, T0 + 31.0 * DAY);
    assert_eq!(dots(newest, &late, buckets), [(late.from, 300.0)]);
    let all = Window::new(T0, T0 + 31.0 * DAY);
    assert_eq!(dots(newest, &all, buckets), [(T0 + 30.125 * DAY, 300.0)]);
    // One that is not in sight at all has none, and a line of more places needs none.
    let past = Window::new(T0, T0 + 30.0 * DAY);
    assert!(dots(newest, &past, buckets).is_empty());
    assert!(dots(&p, &w, buckets).is_empty());
    // A single check is a moment.
    let one = series(&[(1, Some(7.0))]);
    let hour = |h: f64| T0 + h * HOUR as f64;
    let before = Window::new(hour(0.0), hour(0.9));
    assert!(dots(&one, &before, Mode::Single).is_empty());
    let edge = Window::new(hour(0.0), hour(1.0));
    assert_eq!(dots(&one, &edge, Mode::Single), [(edge.to, 7.0)]);
}

// REQ-012
#[test]
fn the_newest_group_has_its_slow_mark_inside_of_the_window() {
    let (mut p, buckets, w) = half_a_group();
    let marks = |p: &[Point], w: &Window| slow_spots(&lines(p, w, buckets, GAP), w);
    assert!(marks(&p, &w).is_empty());
    p[..6].iter_mut().for_each(|p| p.slow = true);
    p[60..66].iter_mut().for_each(|p| p.slow = true);
    p[30 * 24..].iter_mut().for_each(|p| p.slow = true);
    // The middle of the first one has gone, that of the last one is still to come.
    let middle = (T0 + 2.625 * DAY, 100.0);
    assert_eq!(marks(&p, &w), [(w.from, 100.0), middle, (w.to, 300.0)]);
    let inner = window(0.25, 30.0);
    assert_eq!(marks(&p, &inner), [middle], "the others only touch it");
}

#[test]
fn many_checks_are_grouped() {
    let week = window(0.0, 7.0);
    assert_eq!(mode(168, &week, 1100.0, 0), Mode::Single);
    let Mode::Buckets { width_ms, .. } = mode(8760, &window(0.0, 365.0), 1100.0, 0) else {
        panic!("a year must be grouped")
    };
    assert!(width_ms >= 24 * HOUR);
}

#[test]
fn visible_points_include_one_neighbour_on_each_side() {
    let v = Some(1.0);
    let p = series(&[(0, v), (24, v), (48, v), (72, v), (96, v)]);
    assert_eq!(visible(&p, &window(1.5, 2.5)), 1..4);
    assert_eq!(visible(&p, &window(8.0, 9.0)), 4..5);
    assert_eq!(nearest(&p, T0 + 1.6 * DAY, &window(0.0, 9.0)), Some(2));
    assert_eq!(
        nearest(&p, T0 + 6.0 * DAY, &window(5.0, 9.0)),
        None,
        "nothing in sight"
    );
}

#[test]
fn csv_has_every_field_and_no_formulas() {
    let mut m = check(1, MONDAY, Some(94.5));
    m.ssid = Some("=HYPERLINK(\"http://x\")".into());
    m.isp = Some("Net, \"A\"\nB".into());
    m.wifi_signal_dbm = Some(-60.0);
    m.download_server = Some("d".into());
    m.upload_server = Some("@u".into());
    let out = csv::export(&[&m]);
    let (head, row) = out.split_once("\r\n").unwrap();
    let names: Vec<&str> = head.trim_start_matches('\u{feff}').split(',').collect();
    let fields = serde_json::to_value(&m).unwrap();
    for field in fields.as_object().unwrap().keys() {
        assert!(names.contains(&field.as_str()), "{field}");
    }
    assert_eq!(names[0], "started_utc");
    assert!(row.contains("\"'=HYPERLINK(\"\"http://x\"\")\""), "{row}");
    assert!(row.contains("\"Net, \"\"A\"\"\nB\""));
    assert!(row.contains(",-60.0,"), "numbers stay numbers");
    assert!(row.contains("'@u"));
}

#[test]
fn csv_guard_covers_all_formula_starts() {
    for start in ["=", "+", "-", "@", "\t", "\r"] {
        assert!(
            csv::text_cell(&format!("{start}1"))
                .trim_start_matches('"')
                .starts_with('\'')
        );
    }
    assert_eq!(csv::text_cell("Home"), "Home");
}

#[test]
fn table_sorts_missing_values_last_both_ways() {
    let checks = [
        check(1, MONDAY, Some(5.0)),
        check(2, MONDAY + HOUR, None),
        check(3, MONDAY + 2 * HOUR, Some(9.0)),
    ];
    let all: Vec<&Measurement> = checks.iter().collect();
    let ids = |t: &Table| t.sorted(&all).iter().map(|m| m.id).collect::<Vec<_>>();
    let mut t = Table::default();
    assert_eq!(ids(&t), [3, 2, 1], "newest first");
    t.sort_by(Column::Download);
    assert_eq!(ids(&t), [3, 1, 2]);
    t.sort_by(Column::Download);
    assert_eq!(ids(&t), [1, 3, 2]);
    assert_eq!((page_count(0), page_count(25), page_count(26)), (1, 1, 2));
}

#[test]
fn broken_or_old_preferences_do_not_matter() {
    assert_eq!(Prefs::parse(None), Prefs::default());
    assert_eq!(Prefs::parse(Some("{broken")), Prefs::default());
    let p = Prefs::parse(Some(r#"{"filter":{"isp":"Net A"},"unknown":1}"#));
    assert_eq!(p.filter.isp.as_deref(), Some("Net A"));
    assert_eq!(Prefs::parse(Some(&p.to_json())), p);
}

#[test]
fn a_server_keeps_its_colour() {
    let count = |names: &[(&str, usize)]| {
        names
            .iter()
            .map(|(n, c)| (n.to_string(), *c))
            .collect::<Vec<_>>()
    };
    let first = assign_slots(&[], &count(&[("a", 5), ("b", 9), ("c", 1), ("d", 2)]));
    assert_eq!(first, ["b", "a", "d"]);
    let later = assign_slots(&first, &count(&[("a", 5), ("b", 9), ("c", 99), ("d", 100)]));
    assert_eq!(
        later, first,
        "the order of the counts must not repaint anything"
    );
    let gone = assign_slots(&first, &count(&[("b", 9), ("c", 99), ("d", 1)]));
    assert_eq!(
        gone,
        ["b", "c", "d"],
        "a free colour goes to the next server"
    );
}

fn cable(isp: &str) -> Connection {
    Connection {
        conn_type: ConnType::Ethernet,
        isp: Some(isp.into()),
        network: None,
    }
}

fn last(median: f64, base: f64, kind: ReferenceKind) -> Option<LastDay> {
    Some(LastDay {
        connection: cable("Net A"),
        recent: Spread {
            count: 24,
            median,
            p10: median,
            p90: median,
        },
        compared: 24,
        base: Reference { mbps: base, kind },
        trend: Trend::of(median, base, true, &Settings::default()),
        same_servers: None,
        compared_share: None,
    })
}

/// The report for a day, or for one without any speed.
fn report(day: Option<LastDay>) -> DayReport {
    let nothing = [&check(1, MONDAY, None)];
    day.map_or_else(
        || day_report(&nothing, Phase::Download, &Settings::default(), MONDAY),
        DayReport::Compared,
    )
}

#[test]
fn the_headline_answers_in_plain_words() {
    let say = |down: Option<LastDay>, up: Option<LastDay>, now| {
        let (mood, line, basis) = text::headline(
            &report(down),
            &report(up),
            now,
            &text::Stored::default(),
            &utc,
        );
        (mood, format!("{line}|{basis}"))
    };
    let usual = ReferenceKind::Median;
    let (mood, line) = say(last(61.0, 94.0, usual), last(41.0, 40.0, usual), true);
    assert_eq!(mood, text::Mood::Bad);
    assert_eq!(
        line,
        "Download is slower than usual: 61 of 94 Mbit/s in the last 24 h. Upload is as usual: 41 Mbit/s.|Compared with similar hours of the 30 days before on the same connection (Cable, Net A)."
    );
    let (mood, line) = say(last(93.0, 94.0, usual), last(41.0, 40.0, usual), true);
    assert_eq!(mood, text::Mood::Good);
    assert_eq!(
        line,
        "Download and upload are as fast as usual: 93 and 41 Mbit/s in the last 24 h.|Compared with similar hours of the 30 days before on the same connection (Cable, Net A)."
    );
    let (_, line) = say(last(61.0, 100.0, ReferenceKind::Contract), None, false);
    assert_eq!(
        line,
        "Download is below the contracted speed: 61 of 100 Mbit/s in the last 24 h of the chosen time. Upload: not measured.|Compared with the contract for Cable, Net A. Upload: 1 check ran in the last 24 h of the chosen time, and it does not count, because it is incomplete. A comparison needs at least 5 checks that count, and it has 0."
    );
    let (mood, line) = say(None, None, true);
    assert_eq!(mood, text::Mood::Unknown);
    assert_eq!(
        line,
        "Not enough data in the last 24 h: no check measured a speed.|1 check ran in the last 24 h, and it does not count, because it is incomplete. A comparison needs at least 5 checks that count, and it has 0."
    );
    let mut other = last(41.0, 40.0, usual).unwrap();
    other.connection = Connection {
        conn_type: ConnType::Wifi,
        isp: None,
        network: Some("Home".into()),
    };
    let (_, line) = say(last(93.0, 94.0, usual), Some(other), true);
    assert!(
        line.contains("(Cable, Net A). ") && line.ends_with("(Wifi Home, provider not known)."),
        "{line}"
    );
}

#[test]
fn the_server_sentence_is_careful() {
    let yes = ServerVerdict::Yes {
        best: "A".into(),
        worst: "B".into(),
        gap_pct: 35.0,
    };
    assert_eq!(
        text::server_verdict(&yes),
        "Yes, the server matters: with B the median is 35 % lower than with A."
    );
    assert!(text::server_verdict(&ServerVerdict::NotEnoughData).starts_with("Not enough data"));
    assert!(text::server_verdict(&ServerVerdict::No).starts_with("No clear difference"));
}

#[test]
fn the_jitter_text_gives_an_origin_and_a_hint() {
    let wifi = text::JitterFacts {
        conn: Some(ConnType::Wifi),
        power_save: true,
        queue_on_line: false,
    };
    let home = MainOrigin::From(Origin::HomeNetwork);
    let answer = text::jitter_answer(home, MainOrigin::NotEnoughData, |_| wifi);
    assert!(answer.sentence.contains("home network"));
    let hint = answer.hint.unwrap();
    assert!(
        hint.contains("cable") && hint.contains("power saving"),
        "{hint}"
    );
    // Too few checks, but the pings of every minute know something.
    let line = MainOrigin::From(Origin::ProviderLine);
    let queue = text::JitterFacts {
        queue_on_line: true,
        ..wifi
    };
    let answer = text::jitter_answer(MainOrigin::NotEnoughData, line, |_| queue);
    assert!(
        answer.sentence.contains("line of the provider"),
        "{}",
        answer.sentence
    );
    assert!(answer.hint.unwrap().contains("queue"));
    let split = text::jitter_answer(home, line, |_| wifi);
    assert!(
        split.sentence.contains("every-minute pings point to"),
        "{}",
        split.sentence
    );
}

#[test]
fn factors_never_claim_a_cause() {
    let side = |label: &str, median_ms| Side {
        label: label.into(),
        median_ms,
        checks: 12,
    };
    let f = FactorResult {
        factor: Factor::Signal,
        strength: 0.6,
        chance: 0.001,
        worse: side("low", 12.0),
        better: side("high", 3.0),
        mirrors: None,
    };
    let line = text::factor(&f);
    assert_eq!(
        line,
        "More jitter goes together with low (12 ms) than with high (3 ms)."
    );
}

#[test]
fn new_checks_are_added_once_and_deleted_ones_go() {
    let known = vec![check(1, MONDAY, None), check(2, MONDAY + HOUR, None)];
    let new = vec![
        check(3, MONDAY + 2 * HOUR, None),
        check(2, MONDAY + HOUR, Some(7.0)),
    ];
    let all = merge(known, new, Some(MONDAY + 1));
    assert_eq!(
        all.iter()
            .map(|m| (m.id, m.download_mbps))
            .collect::<Vec<_>>(),
        [(2, Some(7.0)), (3, None)]
    );
}

#[test]
fn choices_and_majorities() {
    let mut checks = vec![
        check(1, MONDAY, None),
        check(2, MONDAY, None),
        check(3, MONDAY, None),
    ];
    checks[0].isp = Some("B".into());
    checks[1].isp = Some("A".into());
    let list = choices(&checks, |m| m.isp.as_deref());
    assert_eq!(list, [("A".to_string(), 1), ("B".to_string(), 1)]);
    assert_eq!(mostly([1, 2, 2, 3, 2].into_iter()), Some(2));
    assert_eq!(mostly([1, 2].into_iter()), None);
    assert_eq!(mostly(std::iter::empty::<bool>()), None);
}

fn hourly(from: i64, n: i64, down: f64, jitter: f64) -> Vec<Measurement> {
    (0..n)
        .map(|i| {
            let mut m = check(i, from + i * HOUR, Some(down));
            m.ping_jitter_ms = Some(jitter);
            m.isp = Some("Net".into());
            m
        })
        .collect()
}

/// The tiles of a time of one day; `earlier` is what came before it.
fn tiles_of(now: &[Measurement], earlier: Option<&[Measurement]>) -> Vec<Tile> {
    tiles_with(now, earlier, &[])
}

fn tiles_with(
    now: &[Measurement],
    earlier: Option<&[Measurement]>,
    known: &[Connection],
) -> Vec<Tile> {
    let now: Vec<&Measurement> = now.iter().collect();
    let earlier: Option<Vec<&Measurement>> = earlier.map(|e| e.iter().collect());
    let earlier = earlier.as_deref();
    let set = Settings::default();
    let of = |phase| summarize(&now, earlier, phase, &set);
    tiles(&Shown {
        now: &now,
        earlier,
        known,
        speeds: [&of(Phase::Download), &of(Phase::Upload)],
        pulses: None,
        from_ms: MONDAY,
        span_ms: 24 * HOUR,
        picked: false,
    })
}

/// This wifi had another provider before, and the computer was busy during all checks with it.
/// Today the lookup fails, so nobody knows which of the two it is.
// REQ-013
#[test]
fn a_tile_is_not_surer_than_the_answer_at_the_top() {
    let mut all = hourly(MONDAY, 24, 100.0, 1.0);
    all.extend(hourly(MONDAY + 60 * 24 * HOUR, 96, 100.0, 1.0));
    all.extend(hourly(MONDAY + 64 * 24 * HOUR, 24, 40.0, 1.0));
    for (i, m) in all.iter_mut().enumerate() {
        m.ssid = Some("Home".into());
        m.download_server = Some("one".into());
        match i {
            0..24 => (m.isp, m.under_load) = (Some("Other".into()), true),
            24..120 => {}
            _ => m.isp = None,
        }
    }
    let set = Settings {
        known: known_wifis(&all),
        ..Settings::default()
    };
    assert_eq!(set.known.len(), 2);
    let checks: Vec<&Measurement> = all.iter().collect();
    let end = MONDAY + 65 * 24 * HOUR - 1;
    let day = day_report(&checks, Phase::Download, &set, end);
    assert!(matches!(day, DayReport::TooEarly(_)), "{day:?}");
    let note = |known| {
        tiles_with(&all[120..], Some(&all[24..120]), known)[0]
            .note
            .clone()
    };
    assert!(note(&[]).contains("against the time before"));
    assert!(note(&set.known).contains("not compared"));
}

#[test]
fn tiles_show_the_change_and_whether_it_is_good() {
    let now = hourly(MONDAY, 6, 60.0, 2.0);
    let before = hourly(MONDAY - 72 * HOUR, 72, 100.0, 4.0);
    let t = tiles_of(&now, Some(&before));
    let ids: Vec<&str> = t.iter().map(|t| t.id).collect();
    assert_eq!(
        ids,
        ["download", "upload", "ping", "jitter", "slow", "outages"]
    );
    assert_eq!((t[0].value.as_str(), t[0].tone), ("60", Tone::Bad));
    assert!(t[0].note.contains("\u{2212}40 %"), "{}", t[0].note);
    assert_eq!(
        (t[1].value.as_str(), t[1].note.as_str()),
        ("", "not measured")
    );
    assert_eq!(t[3].tone, Tone::Good, "less jitter is better");
    assert_eq!(t[4].value, "100 / ?", "a slow time does not hide itself");
    assert!(t[4].note.contains("usually 0 / ? %"), "{}", t[4].note);
    let alone = tiles_of(&now, Some(&[]));
    assert!(
        alone[0]
            .note
            .contains("no check that counts is from before")
    );
    assert_eq!(alone[4].value, "");
    assert!(
        alone[4]
            .note
            .contains("no check that counts is from before")
    );
    let all = tiles_of(&before, None);
    assert_eq!(all[0].note, "median of the whole time");
    assert_eq!(
        (all[4].value.as_str(), all[4].note.as_str()),
        (
            "0 / ?",
            "download / upload; no upload value: 0 of 72 checks in this time count, and 5 are \
             needed; 72 are incomplete"
        )
    );
    // Nine checks today, most of them on a busy computer, and enough before: the time before
    // is not what is missing.
    let mut busy = hourly(MONDAY, 9, 60.0, 2.0);
    for m in &mut busy[4..] {
        m.under_load = true;
    }
    let few = tiles_of(&busy, Some(&before));
    let reason = "4 of 9 checks in this time count, and 5 are needed; the computer was busy \
                  during 5";
    assert_eq!(few[0].note, format!("median; not compared: {reason}"));
    assert_eq!(few[4].note, reason);
    // The same speeds at two places, only the mixture changed.
    let mixed = |home: i64, office: i64| -> Vec<Measurement> {
        let mut all = hourly(MONDAY, home, 100.0, 2.0);
        let mut there = hourly(MONDAY + 96 * HOUR, office, 500.0, 2.0);
        for m in &mut there {
            m.isp = Some("Office Net".into());
        }
        all.append(&mut there);
        all
    };
    let moved = tiles_of(&mixed(5, 20), Some(&mixed(90, 80)));
    assert_eq!(
        (moved[0].value.as_str(), moved[0].tone),
        ("500", Tone::Neutral)
    );
    assert!(
        moved[0].note.contains("as in the time before"),
        "{}",
        moved[0].note
    );
    assert_eq!(moved[4].value, "0 / ?");
    assert_eq!(tiles_of(&[], Some(&[]))[4].note, "no check in this time");
    // Six checks between 20 and 60 against a time that went from 20 to 90: can be chance.
    let spread = |from: i64, n: i64, step: f64| {
        let mut checks = hourly(from, n, 0.0, 2.0);
        for (i, m) in checks.iter_mut().enumerate() {
            m.download_mbps = Some(20.0 + step * i as f64);
        }
        checks
    };
    let wide = tiles_of(
        &spread(MONDAY, 6, 8.0),
        Some(&spread(MONDAY - 72 * HOUR, 72, 1.0)),
    );
    assert_eq!(wide[0].tone, Tone::Neutral);
    assert!(wide[0].note.contains("varies too much"), "{}", wide[0].note);
}

fn stats(sent: u32, lost: u32, median: Option<f64>) -> PulseStats {
    PulseStats {
        sent,
        lost,
        median_ms: median,
        p95_ms: median.map(|m| m * 2.0),
        max_ms: median,
    }
}

fn pulse(minute: i64, internet: PulseStats) -> PulseBucket {
    PulseBucket {
        start_ms: MONDAY + minute * MINUTE,
        gateway: PulseStats::default(),
        isp_hop: stats(1, 0, Some(9.0)),
        internet,
        computer: ComputerStats {
            tasks_waiting: Some((minute as f64, minute as f64 + 1.0)),
            ..ComputerStats::default()
        },
    }
}

fn outage(gateway_lost: Option<bool>) -> Outage {
    Outage {
        first_lost_ms: MONDAY + 10 * MINUTE,
        last_lost_ms: MONDAY + 12 * MINUTE,
        lost_pings: 3,
        gateway_lost,
    }
}

fn some_pulses() -> ApiPulses {
    let ok = || stats(1, 0, Some(20.0));
    ApiPulses {
        bucket_ms: MINUTE,
        buckets: vec![
            pulse(0, ok()),
            pulse(1, ok()),
            pulse(2, stats(1, 1, None)),
            pulse(3, ok()),
            pulse(30, ok()),
        ],
        outages: vec![outage(Some(true)), outage(Some(false)), outage(None)],
        jitter: Vec::new(),
        watched_ms: 3 * HOUR,
    }
}

#[test]
fn the_outage_tile_says_how_long_it_watched() {
    let day = summarize(&[], None, Phase::Download, &Settings::default());
    let tile = |pulses: Option<&ApiPulses>, picked| {
        tiles(&Shown {
            known: &[],
            now: &[],
            earlier: None,
            speeds: [&day, &day],
            pulses,
            from_ms: MONDAY,
            span_ms: 7 * 24 * HOUR,
            picked,
        })
        .remove(5)
    };
    assert_eq!(tile(None, false).value, "");
    let mut p = some_pulses();
    let t = tile(Some(&p), false);
    assert_eq!((t.value.as_str(), t.tone), ("3", Tone::Bad));
    assert_eq!(
        t.note,
        "about 9 min in 3 h watched of 7 d: 1 in the home network, 1 at the provider or beyond, \
         1 at an unknown place"
    );
    p.outages.clear();
    let t = tile(Some(&p), true);
    assert_eq!((t.value.as_str(), t.tone), ("0", Tone::Neutral));
    assert_eq!(t.note, "in 3 h watched of 7 d, all connections");
    p.watched_ms = 7 * 24 * HOUR + MINUTE;
    let t = tile(Some(&p), false);
    assert_eq!(
        (t.note.as_str(), t.tone),
        ("in 7 d watched of 7 d", Tone::Good)
    );
    // Only the router was pinged.
    p.watched_ms = 0;
    let t = tile(Some(&p), false);
    assert_eq!(
        (t.value.as_str(), t.note.as_str()),
        ("", "not watched in this time")
    );
}

#[test]
fn pulse_lines_stop_at_losses_and_gaps() {
    let p = some_pulses();
    let l = pulses::lines(&p, |b| &b.internet);
    assert_eq!(l.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1, 1]);
    assert_eq!(l[0][0], (T0 + 30_000.0, 20.0, 40.0));
    assert!(pulses::lines(&p, |b| &b.gateway).is_empty());
    // The computer is watched during an outage too.
    let l = pulses::computer_lines(&p, |c| c.tasks_waiting);
    assert_eq!(l.iter().map(Vec::len).collect::<Vec<_>>(), [4, 1]);
    assert!(pulses::computer_lines(&p, |c| c.cpu_pct).is_empty());
    let first = Window::new(T0, T0 + 600_000.0);
    assert_eq!(pulses::most_waiting(&p, &first), [1.0, 2.0, 3.0, 4.0]);
    let first_minutes = Window::new(T0, T0 + 600_000.0);
    assert_eq!(pulses::heights(&p, &first_minutes).len(), 7);
    // The third minute has begun, and what is known of it is drawn.
    let now = Window::new(T0 - 600_000.0, T0 + 130_000.0);
    assert_eq!(pulses::most_waiting(&p, &now), [1.0, 2.0, 3.0]);
    assert_eq!(pulses::heights(&p, &now).len(), 5);
    // The first minute is over before this window begins, the second one is not.
    let later = Window::new(T0 + 100_000.0, T0 + 700_000.0);
    assert_eq!(pulses::most_waiting(&p, &later), [2.0, 3.0, 4.0]);
    let at = |t: f64| pulses::nearest(&p, t, &first_minutes).map(|b| b.start_ms);
    assert_eq!(at(T0 + 100_000.0), Some(MONDAY + MINUTE));
    assert_eq!(
        at(T0 + 30.0 * 60_000.0),
        Some(MONDAY + 3 * MINUTE),
        "the last one is out of sight"
    );
}

// REQ-012
#[test]
fn the_newest_minutes_have_a_tooltip_inside_of_the_window() {
    let p = some_pulses();
    let found = |t: f64, w: &Window| {
        let b = pulses::nearest(&p, t, w).expect("a bucket");
        (b.start_ms, pulses::spot(b, p.bucket_ms, w))
    };
    // The third minute has begun ten seconds ago.
    let now = Window::new(T0 - 600_000.0, T0 + 130_000.0);
    assert_eq!(found(now.to, &now), (MONDAY + 2 * MINUTE, now.to));
    assert_eq!(found(T0 + 95_000.0, &now), (MONDAY + MINUTE, T0 + 90_000.0));
    // The second one ends soon after this window begins.
    let later = Window::new(T0 + 100_000.0, T0 + 700_000.0);
    assert_eq!(found(later.from, &later), (MONDAY + MINUTE, later.from));
}

// REQ-026
#[test]
fn dashes_connect_the_every_minute_lines() {
    let stop = |(t, v, high): pulses::Triple| Stop {
        t,
        v,
        low: v,
        high,
        slow: false,
        half: 30_000.0,
    };
    let lines: Vec<Vec<Stop>> = pulses::lines(&some_pulses(), |b| &b.internet)
        .into_iter()
        .map(|line| line.into_iter().map(stop).collect())
        .collect();
    let minute = |tie: &Tie| tie.map(|(t, v)| ((t - T0) / 60_000.0, v));
    let ties = across(&lines);
    assert_eq!(
        ties.iter().map(minute).collect::<Vec<_>>(),
        [[(1.5, 20.0), (3.5, 20.0)], [(3.5, 20.0), (30.5, 20.0)]],
        "over a lost ping and over a break"
    );
    assert!(across(&lines[..1]).is_empty() && across(&[]).is_empty());
}

#[test]
fn outages_are_found_by_time() {
    let list = [outage(None)];
    let minute = 60_000.0;
    assert!(pulses::outage_at(&list, T0 + 9.6 * minute, 0.0).is_some());
    assert!(pulses::outage_at(&list, T0 + 9.4 * minute, 0.0).is_none());
    assert!(pulses::outage_at(&list, T0 + 9.4 * minute, minute).is_some());
}

#[test]
fn the_server_is_asked_for_a_little_more_than_visible() {
    let (from, to) = pulses::wanted(&window(4.0, 8.0), &window(0.0, 8.5));
    assert_eq!((from, to), (MONDAY + 72 * HOUR, MONDAY + 204 * HOUR));
}

#[test]
fn pulse_tooltips_tell_lost_from_not_tried() {
    let p = some_pulses();
    let tip = details::pulse_tip(Some(&p.buckets[2]), MINUTE, Some(&p.outages[0]), &utc);
    assert_eq!(tip.lines[0].value, "no reply, 1 of 1 lost");
    assert_eq!(tip.lines[1].value, "9 ms");
    assert_eq!(tip.lines[2].value, "not tried");
    assert_eq!(
        tip.notes,
        ["Outage from 1 Jan 2024, 00:10, about 3 min (home network)"]
    );
    let wide = pulse(0, stats(10, 1, Some(20.0)));
    let tip = details::pulse_tip(Some(&wide), 10 * MINUTE, None, &utc);
    assert_eq!(tip.title, "1 Jan 2024, 00:00 to 00:10");
    assert_eq!(tip.lines[0].value, "20 ms (95 % below 40), 1 of 10 lost");
    let note = |i: usize| details::outage_note(&p.outages[i], &utc);
    assert!(note(1).contains("provider or internet") && note(2).contains("not known"));
}

#[test]
fn a_check_tooltip_has_all_values_and_marks() {
    let mut m = check(1, MONDAY, Some(20.0));
    m.download_server = Some("d".into());
    let tip = details::check_tip(&m, (true, false), &utc);
    assert_eq!(tip.title, "1 Jan 2024, 00:00");
    assert_eq!(
        (tip.lines[0].value.as_str(), tip.lines[1].value.as_str()),
        ("20 Mbit/s", "not measured")
    );
    assert_eq!(
        tip.notes,
        [
            "\u{25bc} Download was slow",
            "Wifi",
            "Servers: d (down), not known (up)"
        ]
    );
    m.under_load = true;
    m.load_reason = Some("backup".into());
    m.ssid = Some("Home".into());
    m.error = Some("upload: timeout".into());
    let notes = |slow| details::check_tip(&m, slow, &utc).notes;
    assert!(notes((false, false)).contains(&"\u{25cb} Computer was busy: backup".to_string()));
    assert!(notes((false, false)).contains(&"Wifi, Home".to_string()));
    assert!(notes((true, true))[0].contains("Download and upload"));
    assert!(notes((false, true))[0].contains("Upload was"));
}

#[test]
fn a_bucket_tooltip_leaves_busy_checks_out_of_the_median() {
    let mut checks = hourly(MONDAY, 3, 50.0, 1.0);
    checks[2].under_load = true;
    checks[2].download_mbps = Some(1.0);
    let all: Vec<&Measurement> = checks.iter().collect();
    let tip = details::bucket_tip(&all, MONDAY, MONDAY + 24 * HOUR, &utc);
    assert_eq!(tip.lines[0].value, "50 Mbit/s (50 to 50)");
    assert_eq!(tip.lines.len(), 2, "no line for what was never measured");
    let mut few = checks.clone();
    few[1].download_mbps = None;
    let few: Vec<&Measurement> = few.iter().collect();
    let tip_of_few = details::bucket_tip(&few, MONDAY, MONDAY + 24 * HOUR, &utc);
    assert_eq!(tip_of_few.lines[0].value, "50 Mbit/s (50 to 50, from 1)");
    assert_eq!(
        tip.notes[..2],
        [
            "Median (10 % to 90 %) of 2 checks",
            "1 more while the computer was busy"
        ]
    );
}

#[test]
fn details_name_what_is_missing() {
    let mut m = check(1, MONDAY, Some(94.0));
    m.download_bytes = Some(10_000_000);
    m.download_ms = Some(2500);
    m.wifi_power_save = Some(true);
    m.wifi_freq_mhz = Some(5180);
    let find = |m: &Measurement, title: &str, label: &str| {
        let groups = details::groups(m, &Settings::default(), &utc);
        let group = groups.into_iter().find(|g| g.title == title).unwrap();
        group.rows.into_iter().find(|r| r.0 == label).map(|r| r.1)
    };
    let get = |title, label| find(&m, title, label).unwrap();
    assert_eq!(get("Speed", "Download amount"), "10 MB in 2.5 s");
    assert_eq!(get("Speed", "Upload"), "not measured");
    assert_eq!(get("Speed", "Upload amount"), "not measured");
    assert_eq!(get("Connection", "Wifi power saving"), "yes");
    assert_eq!(get("Connection", "Wifi band"), "5 GHz");
    assert_eq!(get("Connection", "Provider"), "not known");
    assert_eq!(get("Where it starts", "Jitter"), "Not clear");
    assert_eq!(find(&m, "Result", "Problem"), None);
    m.error = Some("no route".into());
    m.load_reason = Some("backup".into());
    assert_eq!(find(&m, "Result", "Problem").as_deref(), Some("no route"));
    assert_eq!(find(&m, "Computer", "Reason").as_deref(), Some("backup"));
}

#[test]
fn heat_levels_cover_the_whole_scale() {
    assert_eq!(
        (heat_level(1.0, 1.0, 8.0), heat_level(8.0, 1.0, 8.0)),
        (0, 6)
    );
    assert_eq!(heat_level(4.5, 1.0, 8.0), 3);
    assert_eq!(heat_level(5.0, 5.0, 5.0), 3);
}

#[test]
fn a_time_finds_its_bucket() {
    let day = 24 * HOUR;
    assert_eq!(bucket_at(MONDAY + 5 * HOUR, day, 0), (MONDAY, MONDAY + day));
    assert_eq!(
        bucket_at(MONDAY + 23 * HOUR + 1, day, HOUR),
        (MONDAY + 23 * HOUR, MONDAY + 47 * HOUR)
    );
    let v = Some(1.0);
    let p = series(&[(0, v), (24, v), (48, v)]);
    assert_eq!(count_visible(&p, &window(0.5, 2.0)), 2);
}

#[test]
fn themes_and_tabs_have_a_fixed_round() {
    let round = [
        Theme::System,
        Theme::System.next(),
        Theme::System.next().next(),
        Theme::System.next().next().next(),
    ];
    assert_eq!(
        round,
        [Theme::System, Theme::Light, Theme::Dark, Theme::Neon]
    );
    assert_eq!(round[3].next(), Theme::System);
    assert_eq!(
        round.map(Theme::label),
        [
            "Theme: system",
            "Theme: light",
            "Theme: dark",
            "Theme: neon"
        ]
    );
    // The page has this name in "data-theme", and the browser remembers it.
    assert_eq!(name_of(&Theme::Neon), "neon");
    let neon = Prefs {
        theme: Theme::Neon,
        ..Prefs::default()
    };
    assert_eq!(Prefs::parse(Some(&neon.to_json())), neon);
    assert_eq!(Tab::ALL.map(Tab::id), ["overview", "jitter", "checks"]);
    let mut p = Prefs {
        down_slots: vec!["d".into()],
        ..Prefs::default()
    };
    p.up_slots = vec!["u".into()];
    assert_eq!(
        (
            p.slots(Phase::Download)[0].as_str(),
            p.slots(Phase::Upload)[0].as_str()
        ),
        ("d", "u")
    );
}

#[test]
fn presets_reach_back_the_right_time() {
    let days = |r: Range| {
        r.resolve(MONDAY, &utc)
            .0
            .map(|f| (MONDAY - f) / (24 * HOUR))
    };
    assert_eq!(
        [days(Range::Week), days(Range::Month), days(Range::Quarter)],
        [Some(7), Some(30), Some(90)]
    );
    let open = Range::Custom {
        from: None,
        to: Some("nonsense".into()),
    };
    assert_eq!(open.resolve(MONDAY, &utc), (None, None));
}

#[test]
fn insights_name_hours_and_the_longest_period() {
    let hours = SlowHours {
        from: 19,
        to: 22,
        share: 0.42,
    };
    let down = PhaseSummary {
        measured: 62,
        usually_slow_pct: Some(8.4),
        share: Share {
            judged: 50,
            slow: 5,
            scattered: 4,
        },
        slowest_hours: Some(hours),
        longest_slow: Some(SlowPeriod {
            from_ms: MONDAY,
            to_ms: MONDAY + 4 * HOUR,
            checks: 5,
        }),
        ..PhaseSummary::default()
    };
    let missing = |need, have, least| Some(Missing { need, have, least });
    let counts = |all, counted| Counts {
        all,
        counted,
        busy: all - counted,
        ..Counts::default()
    };
    let up = PhaseSummary {
        measured: 3,
        checks: counts(4, 3),
        missing: missing(Need::Checks, 3, 5),
        share: Share::default(),
        slowest_hours: None,
        longest_slow: None,
        ..down.clone()
    };
    let compared = DayReport::Compared(last(80.0, 80.0, ReferenceKind::Median).unwrap());
    let lines = text::insights([&down, &up], [&compared; 2], &utc);
    assert_eq!(
        lines[0],
        "Download: 5 of 50 checks were slow (10 %), at these hours usually 8 %. 12 more have too \
         little to compare with on their connection and server. Slowest hours: 19 to 22 h, 42 % of the median \
         of the same day. Longest slow period: 4 h from 1 Jan 2024, 00:00 (5 checks)."
    );
    assert_eq!(
        lines[1],
        "Upload: 3 of 4 checks in this time count, and 5 are needed; the computer was busy during 1."
    );
    let mut open = PhaseSummary {
        measured: 168,
        checks: counts(168, 168),
        missing: missing(Need::Server, 7, 10),
        ..up
    };
    let say = |s: &PhaseSummary| {
        let mut lines = text::insights([&down, s], [&compared; 2], &utc);
        lines.remove(1)
    };
    assert_eq!(
        say(&open),
        "Upload: the best known test server has 7 of the 10 earlier checks that are needed."
    );
    open.usual.period = Period::WholeTime;
    assert_eq!(
        say(&open),
        "Upload: the best known test server has 7 of the 10 checks that are needed."
    );
    open.missing = missing(Need::Provider, 0, 1);
    assert!(say(&open).contains("the provider is not known (its lookup is off or failed)"));
    // The scatter hides so many checks that the few slow ones alone would mislead.
    let hidden = PhaseSummary {
        share: Share {
            judged: 168,
            slow: 5,
            scattered: 60,
        },
        missing: None,
        ..open
    };
    assert!(say(&hidden).contains("60 more were below the limit too, but this line usually"));
}

#[test]
fn every_trend_has_words() {
    let set = Settings::default();
    let say = |median: f64, kind| {
        let day = LastDay {
            connection: cable("Net A"),
            recent: Spread {
                count: 9,
                median,
                p10: median,
                p90: median,
            },
            compared: 9,
            base: Reference { mbps: 100.0, kind },
            trend: Trend::of(median, 100.0, true, &set),
            same_servers: None,
            compared_share: None,
        };
        let (mood, line, _) = text::headline(
            &report(None),
            &report(Some(day)),
            true,
            &text::Stored::default(),
            &utc,
        );
        (mood, line)
    };
    let usual = ReferenceKind::Median;
    let contract = ReferenceKind::Contract;
    assert_eq!(
        say(80.0, usual).1,
        "Upload is a little slower than usual: 80 of 100 Mbit/s in the last 24 h. Download: not measured."
    );
    assert_eq!(say(80.0, usual).0, text::Mood::Warn);
    assert!(
        say(140.0, usual)
            .1
            .starts_with("Upload is faster than usual: 140 instead of 100")
    );
    assert!(
        say(100.0, usual)
            .1
            .starts_with("Upload is as usual: 100 Mbit/s")
    );
    assert!(
        say(80.0, contract)
            .1
            .contains("a little below the contracted speed")
    );
    assert!(
        say(100.0, contract)
            .1
            .contains("about the contracted speed")
    );
    assert!(
        say(140.0, contract)
            .1
            .contains("above the contracted speed")
    );
}

#[test]
fn names_are_complete() {
    use ConnType as C;
    let types = [C::Wifi, C::Ethernet, C::Cellular, C::Vpn, C::Other, C::None].map(text::conn_type);
    assert_eq!(
        types,
        ["Wifi", "Cable", "Mobile", "VPN", "Other", "Offline"]
    );
    let states = [Status::Ok, Status::Partial, Status::Failed].map(text::status);
    assert_eq!(states, ["Complete", "Partly measured", "Failed"]);
    let mut names = Origin::ALL.map(text::origin).to_vec();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), Origin::ALL.len());
    assert_eq!(f::megabytes(12_400_000), "12.4 MB");
    assert_eq!(f::amount(0), "0 MB");
    assert_eq!(f::amount(12_400_000), "12.4 MB");
    // Never "1000 MB".
    assert_eq!(f::amount(999_499_999), "999 MB");
    assert_eq!(f::amount(999_500_000), "1 GB");
    assert_eq!(f::amount(23_440_000_000), "23.4 GB");
    assert_eq!(f::amount(1_234_000_000_000), "1234 GB");
    assert_eq!(f::count(9_999), "9999");
    assert_eq!(f::count(10_000), "10\u{a0}000");
    assert_eq!(f::count(1_002_003), "1\u{a0}002\u{a0}003");
    assert_eq!(
        [f::duration(HOUR), f::duration(24 * HOUR), f::duration(5)],
        ["1 h", "1 d", "less than 1 min"]
    );
}

#[test]
fn server_rows_show_what_is_known() {
    let mut row = ServerStat {
        name: "a".into(),
        spread: Spread {
            count: 12,
            median: 94.0,
            p10: 80.0,
            p90: 99.0,
        },
        ping_ms: Some(12.0),
        diff_pct: Some(-5.0),
    };
    assert_eq!(
        text::server_row(&row),
        "94 Mbit/s \u{b7} \u{2212}5 % \u{b7} 12 checks \u{b7} ping 12 ms"
    );
    row.ping_ms = None;
    row.spread.count = 1;
    assert_eq!(
        text::server_row(&row),
        "94 Mbit/s \u{b7} \u{2212}5 % \u{b7} 1 check"
    );
}

#[test]
fn every_origin_has_its_own_hint() {
    let cable = text::JitterFacts {
        conn: Some(ConnType::Ethernet),
        power_save: false,
        queue_on_line: false,
    };
    let hint =
        |o| text::jitter_answer(MainOrigin::From(o), MainOrigin::NotEnoughData, |_| cable).hint;
    assert!(hint(Origin::HomeNetwork).unwrap().contains("another cable"));
    assert!(hint(Origin::ProviderLine).unwrap().contains("modem"));
    assert!(
        hint(Origin::ProviderOrBeyond)
            .unwrap()
            .contains("Your own network looks fine")
    );
    assert!(hint(Origin::Beyond).unwrap().contains("Nothing at home"));
    assert_eq!(hint(Origin::Unknown), None);
    let say = |c, p| text::jitter_answer(c, p, |_| cable).sentence;
    let home = MainOrigin::From(Origin::HomeNetwork);
    assert!(say(home, home).ends_with("say the same."));
    assert!(say(MainOrigin::Mixed, MainOrigin::MostlyCalm).ends_with("pings are mostly calm."));
    assert!(say(MainOrigin::MostlyCalm, MainOrigin::MostlyCalm).ends_with("calm in the checks."));
}

#[test]
fn bufferbloat_has_a_grade_and_a_place() {
    let say = |grade, place| {
        text::bufferbloat(
            Phase::Download,
            Some(Bufferbloat {
                added_ms: 85.0,
                grade,
                place,
            }),
        )
    };
    assert_eq!(
        say(BloatGrade::Good, BloatPlace::Line),
        "Download adds 85 ms to the ping (good)."
    );
    assert!(say(BloatGrade::Poor, BloatPlace::Line).contains("(poor). It arises on the line"));
    assert!(
        say(BloatGrade::Fair, BloatPlace::HomeNetwork).contains("(fair). It arises in the wifi")
    );
    assert!(
        say(BloatGrade::Bad, BloatPlace::Unknown).contains("(bad). The own router gave no value")
    );
    assert!(text::bufferbloat(Phase::Upload, None).starts_with("Upload: not enough"));
}

#[test]
fn the_page_knows_its_state() {
    use crate::data::{incomplete, page_state};
    assert_eq!(page_state(false, false, false), "loading");
    assert_eq!(page_state(false, true, false), "empty");
    assert_eq!(page_state(false, false, true), "error");
    assert_eq!(
        page_state(true, true, true),
        "ready",
        "old data stays on the screen"
    );
    assert!(incomplete(5, 6) && incomplete(8, 6));
    assert!(!incomplete(6, 6) && !incomplete(7, 6));
}

/// An answer that comes when the test says so.
#[derive(Default)]
struct Answer {
    asked: Cell<bool>,
    came: Cell<Option<Result<i32, &'static str>>>,
}

impl Answer {
    fn wait(&self) -> impl Future<Output = Result<i32, &'static str>> {
        poll_fn(|_| {
            self.asked.set(true);
            self.came.take().map_or(Poll::Pending, Poll::Ready)
        })
    }
}

// REQ-012
#[test]
fn two_answers_are_awaited_side_by_side_and_the_first_decides() {
    let mut now = Context::from_waker(Waker::noop());
    for (one, two, wanted) in [
        (Ok(1), Ok(2), Ok((1, 2))),
        (Ok(1), Err("two"), Err("two")),
        (Err("one"), Err("two"), Err("one")),
    ] {
        let (first, second) = (Answer::default(), Answer::default());
        let mut wait = pin!(both(first.wait(), second.wait()));
        assert_eq!(wait.as_mut().poll(&mut now), Poll::Pending);
        assert!(first.asked.get() && second.asked.get(), "both at once");
        second.came.set(Some(two));
        assert_eq!(wait.as_mut().poll(&mut now), Poll::Pending, "not alone");
        first.came.set(Some(one));
        assert_eq!(wait.as_mut().poll(&mut now), Poll::Ready(wanted));
    }
    // The second one comes last, or it is not needed any more.
    let (first, second) = (Answer::default(), Answer::default());
    let mut wait = pin!(both(first.wait(), second.wait()));
    first.came.set(Some(Ok(1)));
    assert_eq!(wait.as_mut().poll(&mut now), Poll::Pending);
    second.came.set(Some(Ok(2)));
    assert_eq!(wait.as_mut().poll(&mut now), Poll::Ready(Ok((1, 2))));
    let (first, second) = (Answer::default(), Answer::default());
    let mut wait = pin!(both(first.wait(), second.wait()));
    first.came.set(Some(Err("one")));
    assert_eq!(wait.as_mut().poll(&mut now), Poll::Ready(Err("one")));
}

#[test]
fn form_values_go_there_and_back() {
    use crate::state::{by_name, name_of, positive};
    assert_eq!(name_of(&ConnType::Wifi), "wifi");
    assert_eq!(by_name::<ConnType>("wifi"), Some(ConnType::Wifi));
    assert_eq!(by_name::<ConnType>("pigeon"), None);
    assert_eq!(by_name::<Range>("quarter"), Some(Range::Quarter));
    let custom = Range::Custom {
        from: None,
        to: None,
    };
    assert_eq!(name_of(&custom), "", "no preset button fits own dates");
    assert_eq!(
        [
            positive("100,5"),
            positive(" 5 "),
            positive("0"),
            positive("x")
        ],
        [Some(100.5), Some(5.0), None, None]
    );
}

#[test]
fn bucket_lines_have_a_band_and_gaps() {
    use crate::series::lines;
    let day = 24 * HOUR;
    let mut values: Vec<(i64, Option<f64>)> = (0..48).map(|h| (h, Some((h % 24) as f64))).collect();
    values.extend((240..264).map(|h| (h, Some(5.0))));
    let p = series(&values);
    let buckets = Mode::Buckets {
        width_ms: day,
        offset_ms: 0,
    };
    let l = lines(&p, &window(0.0, 11.0), buckets, 2.5 * HOUR as f64);
    assert_eq!(l.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    let first = l[0][0];
    assert_eq!((first.t, first.v), (T0 + DAY / 2.0, 11.5));
    assert!(first.low < 3.0 && first.high > 20.0);
    // Half of a day in sight still shows the median of the whole day.
    let cut = lines(&p, &window(0.5, 1.5), buckets, 2.5 * HOUR as f64);
    assert_eq!(cut[0][0], first);
    let single = lines(&p, &window(0.0, 1.0), Mode::Single, 2.5 * HOUR as f64);
    assert_eq!(
        (single[0][3].v, single[0][3].low, single[0][3].high),
        (3.0, 3.0, 3.0)
    );
}

#[test]
fn every_column_sorts_by_its_own_field() {
    // Check number i stands out only in column i, so no two columns give the same order.
    let count = Column::ALL.len();
    let checks: Vec<Measurement> = (0..count)
        .map(|i| {
            let at = |c| Column::ALL[i] == c;
            let number = |c| Some(if at(c) { 2.0 } else { 1.0 });
            let name = |c| Some(if at(c) { "a" } else { "b" }.to_string());
            let started = MONDAY + if at(Column::Time) { HOUR } else { 0 };
            let mut m = check(i as i64, started, number(Column::Download));
            m.upload_mbps = number(Column::Upload);
            m.ping_ms = number(Column::Ping);
            m.ping_jitter_ms = number(Column::Jitter);
            m.packet_loss_pct = number(Column::Loss);
            m.ssid = name(Column::Connection);
            m.isp = name(Column::Provider);
            m.download_server = name(Column::DownloadServer);
            m.upload_server = name(Column::UploadServer);
            m
        })
        .collect();
    let all: Vec<&Measurement> = checks.iter().collect();
    let mut names = std::collections::BTreeSet::new();
    for (i, column) in Column::ALL.into_iter().enumerate() {
        names.insert(column.label());
        let mut t = Table {
            column: Column::ALL[(i + 1) % count],
            page: 3,
            ..Table::default()
        };
        t.sort_by(column);
        assert_eq!(t.page, 0);
        assert_eq!(t.sorted(&all)[0].id, i as i64, "{column:?}");
        t.sort_by(column);
        let last = t.sorted(&all)[count - 1].id;
        assert_eq!(last, i as i64, "{column:?} turns around");
    }
    assert_eq!(names.len(), Column::ALL.len());
    let mut t = Table::default();
    t.sort_by(Column::Provider);
    assert!(!t.descending, "names start with A");
    t.sort_by(Column::Ping);
    assert!(t.descending, "numbers start with the highest");
}

#[test]
fn hints_for_the_line_and_for_a_missing_start() {
    let facts = text::JitterFacts {
        conn: None,
        power_save: false,
        queue_on_line: false,
    };
    let say = |c, p| text::jitter_answer(c, p, |_| facts);
    let mixed = say(MainOrigin::Mixed, MainOrigin::NotEnoughData);
    assert_eq!(
        mixed.sentence,
        "High jitter starts in different places, none stands out."
    );
    assert_eq!(mixed.hint, None);
    let open = say(
        MainOrigin::From(Origin::ProviderOrBeyond),
        MainOrigin::From(Origin::Beyond),
    );
    assert!(open.sentence.contains("the provider or further out"));
    assert!(open.sentence.contains("behind the provider's first router"));
    let unclear = say(MainOrigin::From(Origin::Unknown), MainOrigin::NotEnoughData);
    assert!(unclear.sentence.contains("no clear place"));
}

#[test]
fn both_directions_below_the_contract() {
    let contract = ReferenceKind::Contract;
    let (mood, line, basis) = text::headline(
        &report(last(95.0, 100.0, contract)),
        &report(last(20.0, 40.0, contract)),
        true,
        &text::Stored::default(),
        &utc,
    );
    assert_eq!(basis, "Compared with the contract for Cable, Net A.");
    assert_eq!(mood, text::Mood::Bad);
    assert!(
        line.starts_with("Upload is below the contracted speed: 20 of 40"),
        "the worse one first: {line}"
    );
    assert!(line.ends_with("Download is about the contracted speed: 95 Mbit/s."));
}

#[test]
fn very_long_and_odd_times_have_ticks() {
    let ticks = time_ticks(&window(0.0, 200.0 * 365.0), 700.0, &utc);
    assert!((1..=30).contains(&ticks.len()));
    let short = labels(window(0.0, 1.0 / 24.0), 420.0, &utc);
    assert_eq!(short, ["1 Jan", "00:15", "00:30", "00:45", "01:00"]);
    assert_eq!(nice_axis(8.0, 1).0, 10.0);
    assert_eq!(f::number(-0.001), "0");
}

#[test]
fn slow_groups_are_judged_by_their_checks() {
    let mut p: Vec<Point> = (0..4)
        .map(|i| Point {
            t: (MONDAY + i * HOUR) as f64,
            v: Some(100.0),
            busy: false,
            slow: i >= 1,
        })
        .collect();
    let week = Mode::Buckets {
        width_ms: 24 * HOUR,
        offset_ms: 0,
    };
    let slow = |p: &[Point]| lines(p, &window(0.0, 1.0), week, HOUR as f64)[0][0].slow;
    assert!(slow(&p), "3 of 4");
    p[1].slow = false;
    assert!(!slow(&p), "half is not most");
    // A check without a value or under load has no say.
    p[1].slow = true;
    p[1].v = None;
    p[2].busy = true;
    assert!(!slow(&p), "1 of 2");
}

#[test]
fn the_reference_line_names_each_connection() {
    let mut checks = Vec::new();
    for (i, mbps) in [200.0, 50.0, 90.0, 30.0].into_iter().enumerate() {
        checks.extend(hourly(
            MONDAY + i as i64 * 24 * HOUR,
            19 - i as i64,
            mbps,
            2.0,
        ));
        for m in checks
            .iter_mut()
            .filter(|m| m.isp.as_deref() == Some("Net"))
        {
            m.isp = Some(format!("Net {i}"));
            m.conn_type = ConnType::Ethernet;
        }
    }
    for m in &mut checks[19..37] {
        m.upload_mbps = Some(20.0);
    }
    let all: Vec<&Measurement> = checks.iter().collect();
    let say = |checks: &[&Measurement], set: &Settings| {
        let of = |phase| References::of(checks, None, phase, set);
        text::usual_speeds(&of(Phase::Download), &of(Phase::Upload))
    };
    let set = Settings::default();
    assert_eq!(say(&[], &set), None);
    assert_eq!(
        say(&all[..19], &set).unwrap(),
        "Download median of the whole time: 200"
    );
    assert_eq!(
        say(&all, &set).unwrap(),
        "Median download / upload of the whole time: 200 / ? with Cable, Net 0; \
         50 / 20 with Cable, Net 1; 90 / ? with Cable, Net 2; 1 more"
    );
    let contract = Settings {
        contract_down_mbps: Some(250.0),
        contract_for: vec![cable("Net 0")],
        ..Settings::default()
    };
    assert_eq!(
        say(&all[..37], &contract).unwrap(),
        "Download, median of the whole time: 250 (contract) with Cable, Net 0; \
         50 with Cable, Net 1 \u{b7} Upload median of the whole time: 20"
    );
    assert_eq!(
        say(&all[..19], &contract).unwrap(),
        "Download contract: 250"
    );
    // The checks before the chosen time say what is usual in it.
    let before = References::of(&all[..5], Some(&all[5..19]), Phase::Download, &set);
    assert_eq!(
        text::usual_speeds(&before, &References::default()).unwrap(),
        "Download median of the time before: 200"
    );
}

#[test]
fn places_close_to_each_other_are_both_named() {
    let place = |origin, pct| Place { origin, pct };
    let both = MainOrigin::Between(
        place(Origin::ProviderLine, 14.2),
        place(Origin::HomeNetwork, 13.0),
    );
    let none = text::JitterFacts {
        conn: None,
        power_save: false,
        queue_on_line: false,
    };
    let say = |main| text::jitter_answer(main, MainOrigin::NotEnoughData, |_| none);
    assert_eq!(
        say(both).sentence,
        "High jitter starts about equally in the line of the provider (14 %) and at home \
         (13 % of the checks)."
    );
    assert_eq!(say(both).hint, None);
    assert!(
        say(MainOrigin::MostlyUnknown)
            .sentence
            .contains("do not show where")
    );
    let far = MainOrigin::Between(
        place(Origin::Beyond, 14.0),
        place(Origin::ProviderOrBeyond, 13.0),
    );
    let far = say(far).sentence;
    assert!(far.contains("first router (14 %) and at the provider or further out"));
    let unknown = MainOrigin::Between(place(Origin::Calm, 1.0), place(Origin::Unknown, 1.0));
    assert!(say(unknown).sentence.contains("no clear place"));
}

#[test]
fn lost_pings_have_a_place_only_when_they_are_many() {
    for (place, words) in [
        (LossPlace::NotEnoughData, "Not enough checks"),
        (
            LossPlace::HardlyAny(0.33),
            "Hardly any pings get lost (0.33 %)",
        ),
        (LossPlace::Unclear, "do not show clearly"),
        (
            LossPlace::From(Origin::HomeNetwork),
            "Most lost pings get lost in the home network.",
        ),
    ] {
        assert!(text::loss(place).contains(words), "{words}");
    }
    let of = |server| {
        let mut m = check(1, MONDAY, None);
        (m.gateway_loss_pct, m.isp_hop_loss_pct) = (Some(0.0), Some(0.0));
        m.packet_loss_pct = server;
        text::loss_of_check(&Path::loss(&m))
    };
    assert_eq!(
        [of(None), of(Some(0.0)), of(Some(2.9)), of(Some(40.0))],
        [
            "Not clear",
            "Calm",
            "Too few lost pings to say",
            "Beyond the provider's router"
        ]
    );
}

#[test]
fn a_heat_map_of_several_connections_says_so() {
    assert!(text::heat_readout(None, 1).ends_with("without checks under load."));
    let mixed = text::heat_readout(Some("Mon 8-9 h: median 30 Mbit/s, 4 checks".into()), 2);
    assert_eq!(
        mixed,
        "Mon 8-9 h: median 30 Mbit/s, 4 checks. 2 connections are mixed here: choose one in the \
         filters to compare hours."
    );
}

#[test]
fn other_servers_and_a_missing_provider_are_explained() {
    let mut day = last(43.0, 40.0, ReferenceKind::Median).unwrap();
    day.trend = Trend::Slower;
    day.same_servers = Some(0.6);
    let (_, line, basis) = text::headline(
        &report(Some(day)),
        &report(None),
        true,
        &text::Stored::default(),
        &utc,
    );
    assert!(
        line.starts_with(
            "Download is slower than usual: 43 Mbit/s, 60 % of the usual speed of the same test \
             servers in the last 24 h."
        ),
        "{line}"
    );
    assert!(
        basis.contains("The mix of test servers differs from before"),
        "{basis}"
    );
    // Checks at other hours or with a new server move the median above the usual one.
    let mut day = last(43.0, 40.0, ReferenceKind::Median).unwrap();
    (day.trend, day.compared_share) = (Trend::Slower, Some(0.6));
    let day = report(Some(day));
    let (_, line, basis) =
        text::headline(&day, &report(None), true, &text::Stored::default(), &utc);
    assert!(
        line.starts_with(
            "Download is slower than usual: 43 Mbit/s, and the checks that could be compared had \
             60 % of the usual speed in the last 24 h."
        ),
        "{line}"
    );
    assert!(!basis.contains("test servers"), "{basis}");
    let nameless = |from: i64, n: i64, down: f64| {
        let mut checks = hourly(from, n, down, 2.0);
        for m in &mut checks {
            (m.conn_type, m.isp) = (ConnType::Ethernet, None);
        }
        checks
    };
    let before = nameless(MONDAY - 96 * HOUR, 96, 100.0);
    let day = nameless(MONDAY, 24, 50.0);
    let all: Vec<&Measurement> = before.iter().chain(&day).collect();
    let end = MONDAY + 24 * HOUR - 1;
    let day = day_report(&all, Phase::Download, &Settings::default(), end);
    let (_, line, basis) = text::headline(&day, &day, true, &text::Stored::default(), &utc);
    assert!(
        line.ends_with("They cannot be compared with earlier checks."),
        "{line}"
    );
    assert_eq!(
        basis,
        "24 checks ran in the last 24 h, and all of them count. Nothing to compare with: the \
         provider is not known (its lookup is off or failed), so earlier checks may be from \
         another line. A contracted speed in the settings can be compared at once."
    );
    let t = tiles_of(&nameless(MONDAY, 24, 50.0), Some(&before));
    assert_eq!((t[0].value.as_str(), t[0].tone), ("50", Tone::Neutral));
    assert!(
        t[0].note.contains("the provider is not known"),
        "{}",
        t[0].note
    );
    assert!(
        t[4].note.contains("the provider is not known"),
        "{}",
        t[4].note
    );
}

/// The first ten checks of a real line: they scatter, one upload was bad because of a weak
/// signal, and one ping got lost.
#[test]
fn the_first_ten_checks_give_a_calm_page() {
    let down = [84.0, 41.0, 97.0, 62.0, 110.0, 55.0, 73.0, 90.0, 48.0, 101.0];
    let up = [77.0, 82.0, 65.0, 79.0, 7.4, 80.0, 71.0, 78.0, 81.0, 74.0];
    let mut checks = hourly(MONDAY + 9 * HOUR, 10, 0.0, 2.0);
    for (i, m) in checks.iter_mut().enumerate() {
        (m.download_mbps, m.upload_mbps) = (Some(down[i]), Some(up[i]));
        m.ssid = Some("Home".into());
        m.wifi_signal_dbm = Some(if i == 4 { -72.0 } else { -62.0 });
        let names = ["cloudflare", "wtnet", "vultr", "scaleway"];
        m.download_server = Some(names[i % 4].into());
        m.upload_server = Some(names[i % 3].into());
        m.ping_target = m.download_server.clone();
        (m.gateway_loss_pct, m.isp_hop_loss_pct) = (Some(0.0), Some(0.0));
        m.packet_loss_pct = Some(if i == 6 { 100.0 / 30.0 } else { 0.0 });
    }
    let all: Vec<&Measurement> = checks.iter().collect();
    let set = Settings::default();
    let end = MONDAY + 20 * HOUR;
    let day = |phase| day_report(&all, phase, &set, end);
    let (mood, line, basis) = text::headline(
        &day(Phase::Download),
        &day(Phase::Upload),
        true,
        &text::Stored::default(),
        &utc,
    );
    assert_eq!(mood, text::Mood::Unknown);
    assert_eq!(
        line,
        "Last 24 h: 78.5 Mbit/s down, 77.5 Mbit/s up. Too early to say whether that is usual."
    );
    assert_eq!(
        basis,
        "10 checks ran in the last 24 h, and all of them count. The best known test server has 0 \
         of the 10 earlier checks that are needed. A contracted speed in the settings can be compared at once."
    );
    for earlier in [None, Some(&[][..])] {
        let calm = |t: &Tile| t.tone == Tone::Neutral;
        assert!(tiles_of(&checks, earlier).iter().all(calm));
        let none: Option<&[&Measurement]> = earlier.map(|_| &[][..]);
        let of = |phase| summarize(&all, none, phase, &set);
        let speeds = [&of(Phase::Download), &of(Phase::Upload)];
        let lines = text::insights(speeds, [&report(None); 2], &utc);
        assert!(!lines.is_empty());
        for line in lines {
            let reason = match earlier {
                None => "of the 10 checks that are needed",
                Some(_) => "no check that counts is from before this time",
            };
            assert!(line.contains(reason), "{line}");
            assert!(!line.contains("low"), "nothing is called slow: {line}");
        }
    }
    assert!(text::loss(loss_place(&all)).contains("Hardly any pings get lost (0.33 %)"));
    let servers = by_server(&all, Phase::Upload).verdict;
    assert_eq!(servers, ServerVerdict::NotEnoughData);
    assert_eq!(jitter_origins(&all, &set).main(), MainOrigin::MostlyCalm);
    assert!(jitter_factors(&all).found.is_empty());
}

#[test]
fn the_hint_is_about_the_checks_with_that_origin() {
    // Most checks are calm and on a cable; the jitter is only in the wifi.
    let mut checks = hourly(MONDAY, 100, 90.0, 1.0);
    for (i, m) in checks.iter_mut().enumerate() {
        if i < 60 {
            m.conn_type = ConnType::Ethernet;
            m.gateway_jitter_ms = Some(1.0);
            continue;
        }
        m.gateway_jitter_ms = Some(9.0);
        m.ping_jitter_ms = Some(10.0);
        m.wifi_power_save = Some(true);
        m.ping_ms = Some(10.0);
        m.loaded_ping_up_ms = Some(300.0);
        m.gateway_ping_ms = Some(1.0);
        m.gateway_loaded_ping_up_ms = Some(2.0);
    }
    let all: Vec<&Measurement> = checks.iter().collect();
    let set = Settings::default();
    let facts = |origin| jitter_facts(&all, origin, &set);
    let answer = text::jitter_answer(
        jitter_origins(&all, &set).main(),
        MainOrigin::NotEnoughData,
        facts,
    );
    let hint = answer.hint.unwrap();
    assert!(
        hint.contains("Try a network cable") && hint.contains("power saving"),
        "{hint}"
    );
    assert!(facts(Origin::HomeNetwork).queue_on_line);
    assert_eq!(facts(Origin::Beyond).conn, None);
    // Only the pings of every minute know the home network: nothing is known about the wifi.
    let home = MainOrigin::From(Origin::HomeNetwork);
    let answer = text::jitter_answer(MainOrigin::NotEnoughData, home, |_| facts(Origin::Beyond));
    assert!(answer.hint.unwrap().contains("wifi and a network cable"));
}

#[test]
fn factors_that_cannot_be_told_apart_are_named_together() {
    let mut checks = hourly(MONDAY, 80, 90.0, 1.0);
    for (i, m) in checks.iter_mut().enumerate() {
        let far = i % 3 == 0;
        m.ping_jitter_ms = Some(if far { 12.0 } else { 2.0 } + (i % 7) as f64 * 0.1);
        m.wifi_freq_mhz = Some(if far { 2437 } else { 5180 });
        m.wifi_ap = Some(if far { "aa:01" } else { "aa:02" }.into());
    }
    let report = jitter_factors(&checks.iter().collect::<Vec<_>>());
    let leaders: Vec<&FactorResult> = report
        .found
        .iter()
        .filter(|f| f.mirrors.is_none())
        .collect();
    assert_eq!((leaders.len(), report.found.len()), (1, 2));
    assert_eq!(
        text::mirrors(&report, leaders[0].factor).unwrap(),
        "Changes together with: Access point. The data cannot tell which of them counts."
    );
    assert_eq!(text::mirrors(&report, Factor::AccessPoint), None);
}

#[test]
fn an_unclear_day_is_called_unclear() {
    let day = |kind| {
        let mut day = last(45.0, 60.0, kind).unwrap();
        day.trend = Trend::of(45.0, 60.0, false, &Settings::default());
        text::headline(
            &report(Some(day)),
            &report(last(80.0, 81.0, kind)),
            true,
            &text::Stored::default(),
            &utc,
        )
    };
    let (mood, line, _) = day(ReferenceKind::Median);
    assert_eq!(mood, text::Mood::Unknown);
    assert_eq!(
        line,
        "Download varies too much to say whether it differs from usual: 45, usually 60 Mbit/s in \
         the last 24 h. Upload is as usual: 80 Mbit/s."
    );
    let (_, line, _) = day(ReferenceKind::Contract);
    assert!(
        line.contains("with the contracted speed: 45, contract 60 Mbit/s"),
        "{line}"
    );
}

#[test]
fn a_connection_survives_a_form() {
    use crate::state::{from_json, to_json};
    let home = cable("Net \"A\"");
    assert_eq!(from_json(&to_json(&home)), Some(home));
    assert_eq!(from_json::<Connection>("{"), None);
}

#[test]
fn hidden_filters_are_counted() {
    let mut f = Filter {
        hide_under_load: true,
        isp: Some("A".into()),
        ..Filter::default()
    };
    assert_eq!(more_filters(&f), 0, "these are always in sight");
    f.network = Some("Home".into());
    f.status = Some(Status::Failed);
    assert_eq!(more_filters(&f), 2);
}

#[test]
fn servers_without_a_colour_are_named() {
    assert_eq!(text::other_servers(&[]), "not known");
    let two = ["a".to_string(), "b".to_string()];
    assert!(text::other_servers(&two).starts_with("a, b (grey"));
}

#[test]
fn a_narrow_overview_window_can_still_be_moved() {
    let bounds = window(0.0, 90.0);
    let part = |w: &Window, x| overview_part(w, x, 1100.0, &bounds);
    // One day is 12 px wide here: from 550 to 562.
    let day = window(45.0, 46.0);
    for (x, wanted) in [
        (530.0, Part::Outside),
        (545.0, Part::From),
        (552.0, Part::Body),
        (556.0, Part::Body),
        (560.0, Part::Body),
        (567.0, Part::To),
        (582.0, Part::Outside),
    ] {
        assert_eq!(part(&day, x), wanted, "{x} px");
    }
    // Two hours are 1 px wide, and there is still something to hold.
    let hours = window(45.0, 45.0 + 2.0 / 24.0);
    assert_eq!(part(&hours, 547.0), Part::Body);
    assert_eq!(part(&hours, 554.0), Part::Body);
    assert_eq!(part(&hours, 540.0), Part::From);
    assert_eq!(part(&hours, 561.0), Part::To);
}

#[test]
fn csv_guard_holds_where_a_spreadsheet_splits_the_text() {
    // With German settings a cell ends at each semicolon, and quotes inside of it do not help.
    for (text, cell) in [
        ("x;=1+1;", "x;'=1+1;"),
        ("x;;@a", "x;;'@a"),
        ("=a;-b", "'=a;'-b"),
        ("x\t=1", "x\t'=1"),
        ("x;\"=1+1;", "\"x;'\"\"=1+1;\""),
        ("x\n=1+1", "\"x\n'=1+1\""),
        ("x\r\n+1", "\"x\r\n'+1\""),
    ] {
        assert_eq!(csv::text_cell(text), cell);
    }
    for harmless in ["Cafe; Bar", "a-b;c=d", "\u{1f600};\u{e9}", ";", ""] {
        assert_eq!(csv::text_cell(harmless), harmless);
    }
}

#[test]
fn only_new_colours_are_a_reason_to_save() {
    let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let mut p = Prefs::default();
    assert!(p.set_slots(names(&["a"]), names(&["b"])));
    assert_eq!(
        (&p.down_slots, &p.up_slots),
        (&names(&["a"]), &names(&["b"]))
    );
    assert!(!p.set_slots(names(&["a"]), names(&["b"])), "nothing is new");
    assert!(p.set_slots(names(&["a", "c"]), names(&["b"])));
    assert!(p.set_slots(names(&["a", "c"]), names(&["d"])));
}

#[test]
fn changes_of_another_tab_are_taken_over() {
    let own = Prefs::default();
    let mut other = own.clone();
    other.settings.contract_down_mbps = Some(250.0);
    other.filter.isp = Some("Net A".into());
    assert_eq!(own.changed_elsewhere(Some(&other.to_json())), Some(other));
    assert_eq!(own.changed_elsewhere(Some(&own.to_json())), None);
    // Two windows can show different views side by side.
    let jitter = Prefs {
        tab: Tab::Jitter,
        ..own.clone()
    };
    assert_eq!(own.changed_elsewhere(Some(&jitter.to_json())), None);
    // A cleared or broken store is no wish of the user.
    assert_eq!(own.changed_elsewhere(Some("{broken")), None);
    assert_eq!(own.changed_elsewhere(None), None);
}
