// SPDX-License-Identifier: GPL-3.0-or-later
//! Was the speed slower or not?

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::buckets::{hour_of_day, local_day};
use super::connection::{
    Group, Lines, Verdict, best_server, compare, first_unnamed, grouped, has_name, on_lines,
    without_slow_days,
};
use super::hours::{AtHour, Missing, Need, usual_mean};
use super::stats::{days_shift, ranks};
use super::{
    Connection, Metric, Pair, References, Spread, chi_square_tail, like_with_like, mean, median,
};
use crate::{Measurement, Phase};

/// Below this many checks there is no verdict.
pub const MIN_CHECKS: usize = 5;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// How far back "usual" looks.
const USUAL_DAYS: i64 = 30;
/// Below this share of the usual speed the text says "a little slower".
const NEARLY_USUAL: f64 = 0.9;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub contract_down_mbps: Option<f64>,
    pub contract_up_mbps: Option<f64>,
    /// Where the contracted speeds count. The line at home says nothing about a mobile network.
    pub contract_for: Vec<Connection>,
    /// The `known_wifis` of all stored checks, for a caller that hands over only a part of them. A
    /// second provider of a wifi may be among the rest. This is no setting, so it is not stored.
    #[serde(skip)]
    pub known: Vec<Connection>,
    /// Slow means below this share of the reference.
    pub slow_below: f64,
    /// Jitter above this counts as high.
    pub high_jitter_ms: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            contract_down_mbps: None,
            contract_up_mbps: None,
            contract_for: Vec::new(),
            known: Vec::new(),
            slow_below: 0.7,
            high_jitter_ms: 5.0,
        }
    }
}

impl Settings {
    /// The threshold, safe against odd stored values.
    pub fn slow_share(&self) -> f64 {
        if self.slow_below.is_finite() {
            self.slow_below.clamp(0.05, 1.0)
        } else {
            0.7
        }
    }

    pub fn jitter_limit(&self) -> f64 {
        if self.high_jitter_ms.is_finite() {
            self.high_jitter_ms.clamp(0.1, 1000.0)
        } else {
            5.0
        }
    }

    /// The contracted speed as it was entered.
    pub fn contract_mbps(&self, phase: Phase) -> Option<f64> {
        let mbps = match phase {
            Phase::Download => self.contract_down_mbps,
            Phase::Upload => self.contract_up_mbps,
        };
        mbps.filter(|v| v.is_finite() && *v > 0.0)
    }

    /// The contracted speed, if it counts for this connection.
    pub fn contract(&self, phase: Phase, connection: &Connection) -> Option<f64> {
        self.contract_mbps(phase)
            .filter(|_| self.contract_for.contains(connection))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    Contract,
    Median,
}

/// The speed that a check is compared with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reference {
    pub mbps: f64,
    pub kind: ReferenceKind,
}

/// `None` if the speed was not measured, the computer was busy, or there is nothing to compare
/// with.
pub fn is_slow(m: &Measurement, phase: Phase, usual: &References, set: &Settings) -> Option<bool> {
    Some(usual.base(m)?.judge(m, phase, set)? == Verdict::Slow)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Share {
    pub judged: usize,
    pub slow: usize,
    /// Below the limit too, but not called slow, because the usual scatter explains them.
    pub scattered: usize,
}

impl Share {
    /// `None` below `MIN_CHECKS`.
    pub fn percent(&self) -> Option<f64> {
        (self.judged >= MIN_CHECKS).then_some(self.slow as f64 * 100.0 / self.judged as f64)
    }

    /// So many checks lie within the scatter that the slow ones alone tell too little. On a
    /// line that scatters a lot, up to a fifth is there on every day.
    pub fn hides_slow(&self) -> bool {
        self.judged >= MIN_CHECKS && self.scattered * 4 >= self.judged
    }
}

/// A check with its verdict and the place of its connection in the list of references.
struct Judged<'a> {
    check: &'a Measurement,
    connection: usize,
    verdict: Verdict,
}

fn judged<'a>(
    groups: &[Group<'a>],
    phase: Phase,
    usual: &References,
    set: &Settings,
) -> Vec<Judged<'a>> {
    let mut all = Vec::new();
    for group in groups {
        let own = usual.base(group[0].0);
        let mut known = usual.list().iter().enumerate();
        if let Some((connection, usual)) =
            known.find(|(_, u)| own.is_some_and(|own| std::ptr::eq(own, *u)))
        {
            all.extend(group.iter().filter_map(|(check, _)| {
                Some(Judged {
                    check,
                    connection,
                    verdict: usual.judge(check, phase, set)?,
                })
            }));
        }
    }
    all
}

/// Percent of the earlier checks that were slow, at the hours and on the connections of the
/// checks in `now`. `None` when that says nothing about more than a fifth of them.
fn usually_slow(now: &[Judged], before: &[Judged], connections: usize) -> Option<f64> {
    let (mut known, mut slow) = (0, 0.0);
    for connection in 0..connections {
        let on = |checks: &[Judged]| -> Vec<AtHour> {
            let same = checks.iter().filter(|j| j.connection == connection);
            let slow = |j: &Judged| f64::from(j.verdict == Verdict::Slow);
            same.map(|j| (hour_of_day(j.check), slow(j))).collect()
        };
        let now = on(now);
        if let Some(share) = usual_mean(&now, &on(before)) {
            known += now.len();
            slow += share * now.len() as f64;
        }
    }
    (known > 0 && known * 5 >= now.len() * 4).then_some(slow * 100.0 / known as f64)
}

/// A part of the day that is slower than the rest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlowHours {
    /// Local hours, 0 to 23; the end is not included.
    pub from: usize,
    pub to: usize,
    /// Median share of the median of the same day that the checks reached.
    pub share: f64,
}

/// The three hours in a row that are the slowest, if they are clearly slower than the rest of
/// the day. A single hour has too few checks in a week to tell it from chance. Each check is
/// compared with the same day on the same connection: a slow week with checks only in the
/// morning would else make the morning slow. Each day counts once, because neighbouring hours
/// resemble each other: one slow evening is one case and not three.
fn slowest_hours(groups: Vec<Group>) -> Option<SlowHours> {
    const LENGTH: usize = 3;
    /// Two slow evenings are no habit. Also the days that each of the hours needs.
    const DAYS: usize = 3;
    /// All 24 starts are tested, and neighbours share two of their three hours. With this limit
    /// random data gives slowest hours in less than 5 % of the cases, measured.
    const CHANCE: f64 = 0.003;
    let mut days: BTreeMap<i64, Vec<AtHour>> = BTreeMap::new();
    for mut group in groups {
        group.retain(|(m, _)| has_name(m));
        group.sort_by_key(|(m, _)| local_day(m));
        for day in group.chunk_by(|a, b| local_day(a.0) == local_day(b.0)) {
            let usual = median(day.iter().map(|(_, v)| *v)).filter(|v| *v > 0.0);
            if let Some(usual) = usual.filter(|_| day.len() >= MIN_CHECKS) {
                let shares = day.iter().map(|(m, v)| (hour_of_day(m), v / usual));
                days.entry(local_day(day[0].0)).or_default().extend(shares);
            }
        }
    }
    let mut seen = [0; 24];
    for day in days.values() {
        for (hour, seen) in seen.iter_mut().enumerate() {
            *seen += usize::from(day.iter().any(|(h, _)| *h == hour));
        }
    }
    let all: Vec<AtHour> = days.values().flatten().copied().collect();
    // Ranks, because a single very slow check must not decide about its day.
    let (ranks, _) = ranks(&all.iter().map(|(_, v)| *v).collect::<Vec<_>>());
    let clearly_slower = |from: usize| {
        let inside = |hour: usize| (hour + 24 - from) % 24 < LENGTH;
        // Hours without a check must not be named.
        if (0..24).any(|hour| inside(hour) && seen[hour] < DAYS) {
            return None;
        }
        let own = all.iter().filter(|(hour, _)| inside(*hour));
        let share = median(own.map(|(_, v)| *v)).filter(|share| *share < NEARLY_USUAL)?;
        let mut rest = ranks.as_slice();
        let mut gaps = Vec::new();
        for day in days.values() {
            let (own, after) = rest.split_at(day.len());
            rest = after;
            let of = |part: bool| {
                let part = day.iter().zip(own).filter(|((h, _), _)| inside(*h) == part);
                mean(part.map(|(_, rank)| *rank))
            };
            gaps.extend(of(true).zip(of(false)).map(|(own, rest)| own - rest));
        }
        let gap = mean(gaps.iter().copied()).filter(|gap| *gap < 0.0 && gaps.len() >= DAYS)?;
        let hours = SlowHours {
            from,
            to: (from + LENGTH) % 24,
            share,
        };
        (days_shift(&gaps)? < CHANCE).then_some((hours, gap))
    };
    let slow = (0..24).filter_map(clearly_slower);
    // Between equal medians the larger gap decides.
    slow.min_by(|(a, gap_a), (b, gap_b)| (a.share.total_cmp(&b.share)).then(gap_a.total_cmp(gap_b)))
        .map(|(hours, _)| hours)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlowPeriod {
    pub from_ms: i64,
    pub to_ms: i64,
    pub checks: usize,
}

/// Slow checks in a row that are more than chance and more than usual. Even when nothing is
/// wrong, up to one check in ten may be slow, and among many checks some of them are
/// neighbours. On some lines one slow check often follows another.
fn long_run(judged: usize, earlier: &[Judged]) -> usize {
    const SLOW_BY_CHANCE: f64 = 0.1;
    const RARE: f64 = 0.05;
    /// So many slow checks tell as much as the chance above.
    const WEIGHT: f64 = 5.0;
    let slow = |j: &Judged| j.verdict == Verdict::Slow;
    let all = earlier.iter().filter(|j| slow(j)).count() as f64;
    let again = earlier.windows(2).filter(|p| slow(&p[0]) && slow(&p[1]));
    let again = (again.count() as f64 + WEIGHT * SLOW_BY_CHANCE) / (all + WEIGHT);
    let first = (all / earlier.len().max(1) as f64).max(SLOW_BY_CHANCE);
    let more = (RARE / judged.max(1) as f64 / first).ln() / again.max(SLOW_BY_CHANCE).ln();
    1 + more.ceil().max(1.0) as usize
}

/// Longest run of slow checks. A normal check ends a run, and so does a long time without
/// any result, because nobody knows what the speed was then.
fn longest_slow(checks: &[Judged], earlier: &[Judged]) -> Option<SlowPeriod> {
    const LONG_GAP: i64 = 3 * HOUR;
    let mut runs: Vec<SlowPeriod> = Vec::new();
    let mut open = false;
    let mut in_time: Vec<&Judged> = checks.iter().collect();
    in_time.sort_by_key(|j| j.check.started_at_ms);
    for j in in_time {
        let m = j.check;
        if j.verdict != Verdict::Slow {
            open = false;
            continue;
        }
        match runs.last_mut() {
            Some(run) if open && m.started_at_ms - run.to_ms <= LONG_GAP => {
                run.to_ms = m.finished_at_ms;
                run.checks += 1;
            }
            _ => runs.push(SlowPeriod {
                from_ms: m.started_at_ms,
                to_ms: m.finished_at_ms,
                checks: 1,
            }),
        }
        open = true;
    }
    let long = long_run(checks.len(), earlier);
    runs.into_iter()
        .filter(|r| r.checks >= long)
        .max_by_key(|r| r.to_ms - r.from_ms)
}

/// How many checks count, and why the others do not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub all: usize,
    pub counted: usize,
    pub busy: usize,
    /// The value is missing.
    pub incomplete: usize,
    /// Not on the connection that is looked at.
    pub other_connection: usize,
}

impl Counts {
    /// `counted` of the checks count, the idle ones with a value on the right connection.
    pub fn of(checks: &[&Measurement], metric: Metric, counted: usize) -> Self {
        let busy = checks.iter().filter(|m| m.under_load).count();
        let idle = checks.iter().filter(|m| metric.of_idle(m).is_some());
        let measured = idle.count();
        Self {
            all: checks.len(),
            counted,
            busy,
            incomplete: checks.len() - busy - measured,
            other_connection: measured - counted,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhaseSummary {
    pub usual: References,
    pub checks: Counts,
    pub first_ms: Option<i64>,
    /// Why there is no share of slow checks.
    pub missing: Option<Missing>,
    /// Checks with a speed that counts.
    pub measured: usize,
    pub share: Share,
    /// Percent of the earlier checks at these hours that were slow.
    pub usually_slow_pct: Option<f64>,
    pub slowest_hours: Option<SlowHours>,
    pub longest_slow: Option<SlowPeriod>,
    /// The provider is not known, so earlier checks may be from another line.
    pub unnamed: bool,
}

/// Why fewer than `MIN_CHECKS` are judged. The most used connection gives the reason.
fn missing_share(
    measured: usize,
    judged: usize,
    groups: &[Group],
    earlier: Option<&[Group]>,
    phase: Phase,
    set: &Settings,
    lines: &Lines,
) -> Option<Missing> {
    let few_judged = Missing::below(Need::KnownServers, judged, MIN_CHECKS)?;
    let few = Missing::below(Need::Checks, measured, MIN_CHECKS);
    let Some(main) = groups.first().filter(|_| few.is_none()) else {
        return few;
    };
    if set.contract(phase, &lines.at(main[0].0)).is_some() {
        return Some(few_judged);
    }
    let named = usize::from(!first_unnamed(groups));
    let known = lines.earlier(main, earlier.unwrap_or(groups));
    let known = known.cloned().unwrap_or_default();
    Missing::below(Need::Provider, named, 1)
        .or_else(|| Missing::below(Need::Earlier, earlier.map_or(1, <[Group]>::len), 1))
        .or_else(|| best_server(main, &known, Metric::speed(phase)))
        .or(Some(few_judged))
}

/// `earlier`: the checks before the chosen time, or `None` when `checks` are all there are.
pub fn summarize(
    checks: &[&Measurement],
    earlier: Option<&[&Measurement]>,
    phase: Phase,
    set: &Settings,
) -> PhaseSummary {
    let metric = Metric::speed(phase);
    let lines = Lines::of(
        checks.iter().chain(earlier.unwrap_or(&[])).copied(),
        &set.known,
    );
    let groups = on_lines(checks, metric, &lines);
    let before = earlier.map(|earlier| on_lines(earlier, metric, &lines));
    let usual = References::of_groups(&groups, before.as_deref(), phase, set, lines.clone());
    let now = judged(&groups, phase, &usual, set);
    let known = before.clone();
    let before = before.unwrap_or_default();
    // Days that were slow as a whole do not tell how slow checks follow each other by chance.
    let steady: Vec<Group> = before
        .iter()
        .map(|group| without_slow_days(group, metric))
        .filter(|group| !group.is_empty())
        .collect();
    let steady = judged(&steady, phase, &usual, set);
    let before = judged(&before, phase, &usual, set);
    let count = |verdict| now.iter().filter(|j| j.verdict == verdict).count();
    let measured = groups.iter().map(Vec::len).sum();
    PhaseSummary {
        checks: Counts::of(checks, metric, measured),
        first_ms: checks.first().map(|m| m.started_at_ms),
        missing: missing_share(
            measured,
            now.len(),
            &groups,
            known.as_deref(),
            phase,
            set,
            &lines,
        ),
        measured,
        share: Share {
            judged: now.len(),
            slow: count(Verdict::Slow),
            scattered: count(Verdict::Scatter),
        },
        usually_slow_pct: usually_slow(&now, &before, usual.list().len()),
        longest_slow: longest_slow(&now, &steady),
        unnamed: first_unnamed(&groups),
        slowest_hours: slowest_hours(groups),
        usual,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trend {
    Slower,
    ABitSlower,
    Same,
    Faster,
    /// Far from the usual speed, but the checks scatter so much that this can be chance.
    Unclear,
}

impl Trend {
    /// `clear`: more than chance.
    pub fn of(mbps: f64, base: f64, clear: bool, set: &Settings) -> Self {
        let slow = set.slow_share();
        let trend = if mbps < base * slow {
            Self::Slower
        } else if mbps < base * NEARLY_USUAL {
            Self::ABitSlower
        } else if mbps > base * (2.0 - slow).max(1.0 / NEARLY_USUAL) {
            Self::Faster
        } else {
            Self::Same
        };
        if clear || trend == Self::Same {
            trend
        } else {
            Self::Unclear
        }
    }
}

/// The 24 hours up to a point in time on the most used connection, against its contract, or
/// else against similar hours of the 30 days before.
#[derive(Debug, Clone, PartialEq)]
pub struct LastDay {
    /// All checks that count.
    pub recent: Spread,
    /// So many of them could be compared: the others used a server or an hour of the day with
    /// too few earlier checks.
    pub compared: usize,
    pub base: Reference,
    pub trend: Trend,
    pub connection: Connection,
    /// The share of the usual speed of the same servers. Only set when the mix of servers differs
    /// from before, by a new list or by chance, and the two medians would tell something else.
    pub same_servers: Option<f64>,
    /// The share of the usual speed that the compared checks reached. Only set when the servers
    /// alone are not the reason, but the other checks, or both together, move the median: then it
    /// would contradict the verdict.
    pub compared_share: Option<f64>,
}

impl LastDay {
    fn against_usual(recent: Spread, pair: Pair, set: &Settings) -> Self {
        /// What moves a median by less needs no explanation.
        const MOVED: f64 = 0.1;
        let share = |moved: f64| ((moved - 1.0).abs() > MOVED).then_some(pair.share);
        // Only the compared checks: the others say nothing about the servers.
        let same_servers = share(pair.now.median / pair.usual / pair.share);
        // Each of the two can be small, and both together too much.
        let others = share(recent.median / pair.now.median)
            .or_else(|| share(recent.median / pair.usual / pair.share));
        // "Slower than usual: 107 of 100 Mbit/s" is wrong, and so is "100 of 100".
        let moved = pair.share - 1.0;
        let opposite = moved != 0.0 && (recent.median - pair.usual) * moved <= 0.0;
        let others = others.or(opposite.then_some(pair.share));
        Self {
            recent,
            compared: pair.now.count,
            base: Reference {
                mbps: pair.usual,
                kind: ReferenceKind::Median,
            },
            trend: Trend::of(pair.share, 1.0, pair.clear, set),
            connection: pair.connection,
            same_servers,
            compared_share: others.filter(|_| same_servers.is_none()),
        }
    }
}

/// Do most checks lie on one side of a fixed speed? The sign test: like throwing a coin.
fn on_one_side(values: &[f64], mbps: f64) -> bool {
    /// Both sides are counted, so one side has half of it.
    const CHANCE: f64 = 0.1;
    let half = values.len() as f64 / 2.0;
    let below = values.iter().filter(|v| **v < mbps).count() as f64;
    let steps = ((below - half).abs() - 0.5).max(0.0);
    chi_square_tail(steps * steps / (half / 2.0), 1) < CHANCE
}

/// What is known about 24 hours that cannot be compared yet.
#[derive(Debug, Clone, PartialEq)]
pub struct TooEarly {
    pub checks: Counts,
    /// Median of the checks that count.
    pub mbps: Option<f64>,
    /// Median of the checks on the busy computer. Only set when no check counts.
    pub busy_mbps: Option<f64>,
    /// The conditions that are not met.
    pub missing: Vec<Missing>,
    /// The most used one.
    pub connection: Option<Connection>,
    /// There are earlier checks on other connections, which do not count.
    pub others_before: bool,
    pub contract: ContractUse,
}

/// Whether a contracted speed is what the checks are compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractUse {
    Counts,
    /// There is one, but not for this connection.
    OtherConnection,
    NotEntered,
}

impl TooEarly {
    pub fn lacks(&self, need: Need) -> bool {
        self.missing.iter().any(|m| m.need == need)
    }
}

/// The answer for 24 hours.
#[derive(Debug, Clone, PartialEq)]
pub enum DayReport {
    Compared(LastDay),
    TooEarly(TooEarly),
}

/// `None` when either side has too few checks.
pub fn last_day(
    checks: &[&Measurement],
    phase: Phase,
    set: &Settings,
    end_ms: i64,
) -> Option<LastDay> {
    match day_report(checks, phase, set, end_ms) {
        DayReport::Compared(day) => Some(day),
        DayReport::TooEarly(_) => None,
    }
}

/// Compares the 24 hours up to a point in time, or says what is missing for that.
pub fn day_report(checks: &[&Measurement], phase: Phase, set: &Settings, end_ms: i64) -> DayReport {
    let start = end_ms - DAY;
    let metric = Metric::speed(phase);
    let between = |from: i64, to: i64| -> Vec<&Measurement> {
        let inside = |m: &&&Measurement| m.started_at_ms > from && m.started_at_ms <= to;
        checks.iter().filter(inside).copied().collect()
    };
    let last = between(start, end_ms);
    let lines = Lines::of(checks.iter().copied(), &set.known);
    let main = on_lines(&last, metric, &lines).into_iter().next();
    let main = main.unwrap_or_default();
    let speeds: Vec<f64> = main.iter().map(|(_, v)| *v).collect();
    let few = Missing::below(Need::Checks, main.len(), MIN_CHECKS);
    let connection = main.first().map(|(m, _)| lines.at(m));
    let contract = connection.as_ref().and_then(|c| set.contract(phase, c));
    let earlier = between(start - USUAL_DAYS * DAY, start);
    let missing = match (contract, Spread::of(speeds.iter().copied()), &connection) {
        (Some(mbps), Some(recent), Some(connection)) if few.is_none() => {
            let clear = on_one_side(&speeds, mbps);
            return DayReport::Compared(LastDay {
                recent,
                compared: recent.count,
                trend: Trend::of(recent.median, mbps, clear, set),
                base: Reference {
                    mbps,
                    kind: ReferenceKind::Contract,
                },
                connection: connection.clone(),
                same_servers: None,
                compared_share: None,
            });
        }
        (None, Some(recent), _) => match compare(&main, &earlier, metric, &lines) {
            Ok(pair) => return DayReport::Compared(LastDay::against_usual(recent, pair, set)),
            Err(missing) => missing,
        },
        // Without a check that counts, nobody knows which earlier ones it needs.
        _ => few.into_iter().collect(),
    };
    let busy: Vec<&Measurement> = last.iter().filter(|m| m.under_load).copied().collect();
    let of_busy = || grouped(&busy, |m| metric.of(m), &lines).into_iter().next();
    let before = on_lines(&earlier, metric, &lines);
    let same = usize::from(lines.earlier(&main, &before).is_some());
    DayReport::TooEarly(TooEarly {
        checks: Counts::of(&last, metric, main.len()),
        busy_mbps: if main.is_empty() {
            of_busy().and_then(|group| median(group.iter().map(|(_, v)| *v)))
        } else {
            None
        },
        mbps: median(speeds),
        missing,
        others_before: connection.is_some() && before.len() > same,
        connection,
        contract: match (contract, set.contract_mbps(phase)) {
            (Some(_), _) => ContractUse::Counts,
            (None, Some(_)) => ContractUse::OtherConnection,
            (None, None) => ContractUse::NotEntered,
        },
    })
}

/// Start of the time that says what is usual before a chosen time: at least 30 days, because
/// a single day says little, and not shorter than the chosen time.
pub fn earlier_from(from_ms: i64, to_ms: i64) -> i64 {
    from_ms - (to_ms - from_ms).max(USUAL_DAYS * DAY)
}

/// A clear change: large enough to matter and more than chance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Same,
    /// Percent.
    Clear(f64),
    /// Sizeable, but it can be chance.
    Unclear,
}

/// `change_or_missing` without the reasons.
pub fn change(
    now: &[&Measurement],
    earlier: &[&Measurement],
    metric: Metric,
    least: f64,
) -> Option<Change> {
    change_or_missing(now, earlier, &[], metric, least).ok()
}

/// Against similar hours of the earlier checks with the same servers on the same connection.
/// `known`: the `known_wifis` of all stored checks. `least`: smaller steps do not matter, whatever
/// they are in percent. `Err` names the conditions of a comparison that are not met.
pub fn change_or_missing(
    now: &[&Measurement],
    earlier: &[&Measurement],
    known: &[Connection],
    metric: Metric,
    least: f64,
) -> Result<Change, Vec<Missing>> {
    const SIZEABLE_PCT: f64 = 10.0;
    let pair = like_with_like(now, earlier, known, metric).map_err(|missing| {
        // Without any earlier check, a server with 0 of them is only half of the reason.
        let counts = earlier.iter().filter(|m| metric.of_idle(m).is_some());
        match (
            missing.as_slice(),
            Missing::below(Need::Earlier, counts.count(), 1),
        ) {
            (
                [
                    Missing {
                        need: Need::Server, ..
                    },
                ],
                Some(none),
            ) => vec![none],
            _ => missing,
        }
    })?;
    let pct = (pair.share - 1.0) * 100.0;
    let step = (pair.now.median - pair.now.median / pair.share).abs();
    Ok(if pct.abs() < SIZEABLE_PCT || step < least {
        Change::Same
    } else if pair.clear {
        Change::Clear(pct)
    } else {
        Change::Unclear
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::connections;
    use crate::analysis::tests::{MONDAY, hourly, refs};

    #[test]
    fn a_broken_jitter_limit_falls_back() {
        let limit = |high_jitter_ms| {
            let set = Settings {
                high_jitter_ms,
                ..Settings::default()
            };
            set.jitter_limit()
        };
        assert_eq!(limit(f64::NAN), 5.0);
        assert_eq!(limit(f64::INFINITY), 5.0);
        assert_eq!(limit(-1.0), 0.1);
        assert_eq!(limit(12.0), 12.0);
    }

    #[test]
    fn a_contract_without_a_usable_number_is_none() {
        let contract = |mbps| {
            let set = Settings {
                contract_down_mbps: Some(mbps),
                ..Settings::default()
            };
            set.contract_mbps(Phase::Download)
        };
        assert_eq!(contract(f64::INFINITY), None);
        assert_eq!(contract(f64::NAN), None);
        assert_eq!(contract(0.0), None);
        assert_eq!(contract(100.0), Some(100.0));
    }

    fn early(checks: &[Measurement], set: &Settings, end: i64) -> TooEarly {
        match day_report(&refs(checks), Phase::Download, set, end) {
            DayReport::TooEarly(early) => early,
            DayReport::Compared(day) => panic!("{day:?}"),
        }
    }

    fn missing(early: &TooEarly) -> Vec<(Need, usize, usize)> {
        let one = |m: &Missing| (m.need, m.have, m.least);
        early.missing.iter().map(one).collect()
    }

    /// Hourly checks with the servers in turn.
    fn in_turn(speeds: usize, servers: usize) -> Vec<Measurement> {
        let mut checks = hourly(MONDAY, &vec![60.0; speeds]);
        for (i, m) in checks.iter_mut().enumerate() {
            m.ssid = Some("Home".into());
            m.download_server = Some(format!("server {}", i % servers));
        }
        checks
    }

    // REQ-013
    #[test]
    fn a_busy_day_names_its_counts_and_only_what_is_missing() {
        let mut checks = in_turn(54, 5);
        for (i, m) in checks.iter_mut().enumerate() {
            m.under_load = if i < 30 { i % 2 == 1 } else { i % 3 != 0 };
        }
        let set = Settings::default();
        let end = MONDAY + 54 * HOUR - 1;
        let found = early(&checks, &set, end);
        let counts = Counts {
            all: 24,
            counted: 8,
            busy: 16,
            ..Counts::default()
        };
        assert_eq!((found.checks, found.mbps), (counts, Some(60.0)));
        assert_eq!((found.busy_mbps, found.others_before), (None, false));
        // How many days are known depends on the servers, so nothing is said about them yet.
        assert_eq!(missing(&found), [(Need::Server, 3, 10)]);
        assert_eq!(found.contract, ContractUse::NotEntered);
        // The day is still not compared, and with a contract it is.
        assert_eq!(last_day(&refs(&checks), Phase::Download, &set, end), None);
        let agreed = Settings {
            contract_down_mbps: Some(60.0),
            contract_for: vec![Connection::of(&checks[0])],
            ..set.clone()
        };
        let day = last_day(&refs(&checks), Phase::Download, &agreed, end).unwrap();
        assert_eq!((day.recent.count, day.trend), (8, Trend::Same));

        // A busy computer all the time: its speeds are known, but of one connection only.
        for (i, m) in checks.iter_mut().enumerate() {
            m.under_load = true;
            if i % 4 == 0 {
                (m.ssid, m.download_mbps) = (Some("Office".into()), Some(900.0));
            }
        }
        let found = early(&checks, &set, end);
        assert_eq!((found.checks.counted, found.checks.busy), (0, 24));
        assert_eq!((found.mbps, found.busy_mbps), (None, Some(60.0)));
        assert_eq!(missing(&found), [(Need::Checks, 0, 5)]);
        // With too few checks the contract is not what is missing.
        for m in &mut checks[..52] {
            m.under_load = false;
        }
        let few = early(&checks[48..], &agreed, end);
        assert_eq!(few.contract, ContractUse::Counts);
        assert_eq!(missing(&few), [(Need::Checks, 3, 5)]);
        let elsewhere = Settings {
            contract_for: Vec::new(),
            ..agreed
        };
        let few = early(&checks[48..], &elsewhere, end);
        assert_eq!(few.contract, ContractUse::OtherConnection);
    }

    // REQ-013
    #[test]
    fn each_condition_is_named_when_it_is_not_met() {
        let set = Settings::default();
        let of = |checks: &[Measurement], hours: i64| {
            missing(&early(checks, &set, MONDAY + hours * HOUR - 1))
        };
        // Two days before, one server: every hour was seen there only twice. With one hour
        // more or less that is enough, so only a day is missing.
        assert_eq!(of(&in_turn(72, 1), 72), [(Need::Days, 2, 3)]);
        // Most checks of the last day used a server that is new.
        let mut checks = in_turn(96, 1);
        for m in &mut checks[75..] {
            m.download_server = Some("new".into());
        }
        assert_eq!(of(&checks, 96), [(Need::KnownServers, 3, 12)]);
        // The evenings are known, the mornings are not.
        let mut checks = in_turn(96, 1);
        checks.retain(|m| m.started_at_ms >= MONDAY + 72 * HOUR || hour_of_day(m) >= 12);
        assert_eq!(of(&checks, 96), [(Need::KnownHours, 14, 20)]);
        // Each hour from 7 to 11 has three earlier checks nearby, but only six in all; the
        // other six were in the evening.
        let mut checks = in_turn(96, 1);
        checks.retain(|m| match (m.started_at_ms - MONDAY) / DAY {
            3 => (7..12).contains(&hour_of_day(m)),
            _ => [8, 10, 18, 19].contains(&hour_of_day(m)),
        });
        assert_eq!(of(&checks, 96), [(Need::SimilarHours, 6, 10)]);
        // Fewer than five checks: that their hours are not known is no second reason.
        assert_eq!(of(&in_turn(75, 1), 96), [(Need::Checks, 3, 5)]);
        let mut checks = in_turn(96, 1);
        checks
            .iter_mut()
            .for_each(|m| (m.ssid, m.isp) = (None, None));
        assert_eq!(of(&checks, 96), [(Need::Provider, 0, 1)]);
    }

    /// Three evenings of four checks that start earlier or later, then a fourth one.
    // REQ-013
    #[test]
    fn three_evenings_are_three_earlier_days() {
        let start = [18 * 60 + 50, 18 * 60 + 10, 17 * 60 + 30, 17 * 60 + 30];
        let checks: Vec<Measurement> = (0..)
            .zip(start)
            .flat_map(|(day, minute)| {
                let count = if day < 3 { 4 } else { 5 };
                hourly(MONDAY + day * DAY + minute * 60_000, &vec![60.0; count])
            })
            .collect();
        let end = MONDAY + 4 * DAY - 1;
        let day = last_day(&refs(&checks), Phase::Download, &Settings::default(), end);
        assert_eq!(day.unwrap().trend, Trend::Same);
    }

    /// The other servers move the median by 9 %, and the checks that were not compared once more.
    /// "A bit slower: 101 of 100 Mbit/s" would contradict itself.
    // REQ-013
    #[test]
    fn two_small_reasons_together_are_one() {
        let day = |recent: f64, compared: f64, share: f64| {
            let pair = Pair {
                connection: Connection::of(&hourly(MONDAY, &[1.0])[0]),
                now: Spread::of([compared]).unwrap(),
                usual: 100.0,
                share,
                clear: true,
            };
            LastDay::against_usual(Spread::of([recent]).unwrap(), pair, &Settings::default())
        };
        let both = day(101.0, 92.7, 0.85);
        assert_eq!((both.same_servers, both.compared_share), (None, Some(0.85)));
        let one = day(92.7, 92.7, 0.85);
        assert_eq!((one.same_servers, one.compared_share), (None, None));
        // Less than 10 %, but the medians point the other way.
        let other_way = day(107.0, 107.0, 0.98);
        assert_eq!(other_way.compared_share, Some(0.98));
        assert_eq!(day(100.0, 100.0, 0.98).compared_share, Some(0.98));
        assert_eq!(day(100.0, 100.0, 1.0).compared_share, None);
    }

    /// Two months ago this wifi had another provider, and only the caller knows it. So the tiles
    /// and the servers must not be surer than the answer at the top.
    // REQ-013
    #[test]
    fn a_second_provider_from_long_ago_counts_for_every_number() {
        let mut checks = hourly(MONDAY, &[vec![100.0; 96], vec![40.0; 24]].concat());
        for (i, m) in checks.iter_mut().enumerate() {
            (m.conn_type, m.ssid) = (crate::ConnType::Wifi, Some("Home".into()));
            m.isp = (i < 96).then(|| "Net".into());
            m.download_server = Some("one".into());
        }
        let own = Connection::of(&checks[0]);
        let other = Connection {
            isp: Some("Other".into()),
            ..own.clone()
        };
        let (all, known) = (refs(&checks), [own, other]);
        let change =
            |known| change_or_missing(&all[96..], &all[..96], known, Metric::Download, 0.0);
        assert!(matches!(change(&[]), Ok(Change::Clear(_))));
        let missing = change(&known).unwrap_err();
        assert_eq!(missing[0].need, Need::Server);
        let overall =
            |known| crate::analysis::by_server_of_part(&all, known, Phase::Download).overall_mbps;
        assert!(overall(&[]).is_some());
        assert_eq!(overall(&known), None, "two lines have no common speed");
    }

    /// Five checks on a known server and five slow ones on a server with too few earlier checks.
    // REQ-013
    #[test]
    fn the_speed_of_a_day_is_the_median_of_all_checks_that_count() {
        let mut checks = hourly(MONDAY, &vec![94.0; 72]);
        for m in &mut checks[..9] {
            m.download_server = Some("new".into());
        }
        let mut now = hourly(MONDAY + 3 * DAY, &[94.0, 30.0].repeat(5));
        for m in now.iter_mut().skip(1).step_by(2) {
            m.download_server = Some("new".into());
        }
        checks.extend(now);
        let end = MONDAY + 4 * DAY - 1;
        let set = Settings::default();
        let day = last_day(&refs(&checks), Phase::Download, &set, end).unwrap();
        assert_eq!((day.recent.count, day.recent.median), (10, 62.0));
        assert_eq!((day.compared, day.trend), (5, Trend::Same));
        assert_eq!((day.same_servers, day.compared_share), (None, Some(1.0)));
    }

    // REQ-013
    #[test]
    fn a_wifi_stays_one_connection_when_the_lookup_of_the_provider_fails() {
        let set = Settings::default();
        let mut checks = in_turn(104, 1);
        let end = MONDAY + 104 * HOUR - 1;
        for m in checks[96..].iter_mut().step_by(2) {
            m.isp = None;
        }
        let of = |checks: &[Measurement], set: &Settings| {
            last_day(&refs(checks), Phase::Download, set, end)
        };
        let day = of(&checks, &set).unwrap();
        assert_eq!((day.recent.count, day.trend), (24, Trend::Same));
        assert_eq!(day.connection.isp.as_deref(), Some("Net"));
        let known = connections(&refs(&checks));
        assert_eq!(known.as_slice(), std::slice::from_ref(&day.connection));
        // Also when it fails all day, for the slow checks and for the contract.
        for m in &mut checks[80..] {
            m.isp = None;
        }
        assert_eq!(of(&checks, &set).unwrap().recent.count, 24);
        let (before, now) = checks.split_at(80);
        let s = summarize(&refs(now), Some(&refs(before)), Phase::Download, &set);
        assert_eq!((s.share.judged, s.usually_slow_pct), (24, Some(0.0)));
        assert_eq!(
            is_slow(&now[0], Phase::Download, &s.usual, &set),
            Some(false)
        );
        let agreed = Settings {
            contract_down_mbps: Some(60.0),
            contract_for: known,
            ..Settings::default()
        };
        let day = of(&checks, &agreed).unwrap();
        assert_eq!(day.base.kind, ReferenceKind::Contract);
        // With two providers for this name nobody knows which one it was.
        for m in &mut checks[..40] {
            m.isp = Some("Other".into());
        }
        assert_eq!(of(&checks, &set), None);
        assert_eq!(connections(&refs(&checks)).len(), 3);
        // Earlier checks that never had a provider may be from another line.
        let mut checks = in_turn(104, 1);
        for m in &mut checks[..80] {
            m.isp = None;
        }
        assert_eq!(of(&checks, &set), None);
    }

    /// One wifi name with two providers, and today the lookup fails. The settings show three boxes
    /// then, and only the one of "Net" is ticked.
    // REQ-013
    #[test]
    fn a_ticked_provider_does_not_stand_for_a_check_without_one() {
        let mut checks = in_turn(104, 1);
        for m in &mut checks[..40] {
            m.isp = Some("Other".into());
        }
        let ticked = Connection::of(&checks[40]);
        for m in &mut checks[80..] {
            m.isp = None;
        }
        let set = Settings {
            contract_down_mbps: Some(100.0),
            contract_for: vec![ticked.clone()],
            ..Settings::default()
        };
        assert_eq!(connections(&refs(&checks)).len(), 3);
        let found = early(&checks, &set, MONDAY + 104 * HOUR - 1);
        assert_eq!(found.contract, ContractUse::OtherConnection);
        assert_eq!(found.connection, Some(Connection::of(&checks[80])));
        let (before, now) = checks.split_at(80);
        let s = summarize(&refs(now), Some(&refs(before)), Phase::Download, &set);
        assert_eq!((s.share.judged, s.usual.list().len()), (0, 0));
        assert_eq!(is_slow(&now[0], Phase::Download, &s.usual, &set), None);
        // Also when only the caller knows the checks of the other provider.
        let part = &checks[60..];
        let known = connections(&refs(&checks));
        let set = Settings { known, ..set };
        let found = early(part, &set, MONDAY + 104 * HOUR - 1);
        assert_eq!(found.contract, ContractUse::OtherConnection);
        let usual = References::of(&refs(part), None, Phase::Download, &set);
        let kind = |m| usual.base(m).map(|u| u.base.kind);
        assert_eq!(kind(&part[0]), Some(ReferenceKind::Contract));
        assert_eq!(kind(&now[0]), Some(ReferenceKind::Median));
        // On the ticked connection the contract counts.
        let s = summarize(&refs(&checks[40..80]), None, Phase::Download, &set);
        assert_eq!((s.share.judged, s.share.slow), (40, 40));
    }

    /// The second provider of this wifi has too few checks for a usual speed. Checks without a
    /// provider may be from it, so neither the count nor the chart may call them slow.
    // REQ-013
    #[test]
    fn the_chart_marks_the_checks_that_are_counted() {
        let mut checks = in_turn(71, 1);
        for m in &mut checks[60..63] {
            m.isp = Some("Other".into());
        }
        for m in &mut checks[63..] {
            (m.isp, m.download_mbps) = (None, Some(20.0));
        }
        let (before, now) = checks.split_at(40);
        let set = Settings::default();
        let s = summarize(&refs(now), Some(&refs(before)), Phase::Download, &set);
        let marks = now
            .iter()
            .filter_map(|m| is_slow(m, Phase::Download, &s.usual, &set));
        let marks: Vec<bool> = marks.collect();
        let slow = marks.iter().filter(|slow| **slow).count();
        assert_eq!((s.share.judged, s.share.slow), (20, 0));
        assert_eq!((marks.len(), slow), (s.share.judged, s.share.slow));
    }

    /// One server only. The evenings are known, and at the other hours, which are not, the
    /// speed was another one.
    // REQ-013
    #[test]
    fn hours_that_are_not_known_are_no_other_servers() {
        let mut checks = in_turn(96, 1);
        checks.retain(|m| {
            hour_of_day(m) >= 12 || (75..78).contains(&((m.started_at_ms - MONDAY) / HOUR))
        });
        for m in &mut checks {
            let hour = hour_of_day(m) as f64;
            m.download_mbps = Some(if hour < 12.0 {
                200.0
            } else {
                20.0 + 8.0 * (hour - 12.0)
            });
        }
        let end = MONDAY + 96 * HOUR - 1;
        let day = last_day(&refs(&checks), Phase::Download, &Settings::default(), end).unwrap();
        assert_eq!((day.recent.count, day.compared), (15, 12));
        assert_eq!((day.trend, day.same_servers), (Trend::Same, None));
        assert_eq!(
            day.compared_share,
            Some(1.0),
            "the two medians need a reason"
        );
    }

    // REQ-013
    #[test]
    fn a_missing_share_of_slow_checks_has_its_reason() {
        let set = Settings::default();
        let checks = in_turn(96, 1);
        let all = refs(&checks);
        let of = |now: &[&Measurement], before: Option<&[&Measurement]>, set: &Settings| {
            let s = summarize(now, before, Phase::Download, set);
            assert_eq!(s.missing.is_none(), s.share.percent().is_some());
            s.missing.map(|m| (m.need, m.have, m.least))
        };
        assert_eq!(of(&all[72..], Some(&all[..72]), &set), None);
        assert_eq!(
            of(&all[93..], Some(&all[..72]), &set),
            Some((Need::Checks, 3, 5))
        );
        assert_eq!(of(&all, Some(&[]), &set), Some((Need::Earlier, 0, 1)));
        assert_eq!(
            of(&all[72..], Some(&all[..7]), &set),
            Some((Need::Server, 7, 10))
        );
        assert_eq!(of(&all[..8], None, &set), Some((Need::Server, 8, 10)));
        let mut mixed = checks.clone();
        for m in &mut mixed[75..] {
            m.download_server = Some("new".into());
        }
        let mixed = refs(&mixed);
        assert_eq!(
            of(&mixed[72..], Some(&mixed[..72]), &set),
            Some((Need::KnownServers, 3, 5))
        );
        // The contract is enough for three checks, and the other two have nothing.
        let mut two = in_turn(5, 1);
        for m in &mut two[3..] {
            m.ssid = Some("Office".into());
        }
        let agreed = Settings {
            contract_down_mbps: Some(60.0),
            contract_for: vec![Connection::of(&two[0])],
            ..Settings::default()
        };
        assert_eq!(
            of(&refs(&two), Some(&[]), &agreed),
            Some((Need::KnownServers, 3, 5))
        );
        let mut nameless = checks.clone();
        for m in &mut nameless {
            (m.ssid, m.isp) = (None, None);
        }
        let nameless = refs(&nameless);
        assert_eq!(
            of(&nameless[72..], Some(&nameless[..72]), &set),
            Some((Need::Provider, 0, 1))
        );
        // A key number has the same reasons.
        let change = |now, before| change_or_missing(now, before, &[], Metric::Download, 0.0);
        let reason = |found: Result<Change, Vec<Missing>>| found.unwrap_err()[0].need;
        assert_eq!(reason(change(&all[72..], &[])), Need::Earlier);
        assert_eq!(reason(change(&all[72..], &all[..7])), Need::Server);
        assert_eq!(reason(change(&all[93..], &[])), Need::Checks);
    }

    /// A ping of 15 ms instead of 10 ms is half more, but nobody feels five milliseconds.
    #[test]
    fn a_step_that_is_too_small_to_matter_is_no_change() {
        let pings = |start: i64, ms: f64, days: usize| {
            let mut checks = hourly(start, &vec![100.0; days * 24]);
            for m in &mut checks {
                m.ping_ms = Some(ms);
            }
            checks
        };
        let before = pings(MONDAY, 10.0, 10);
        let now = pings(MONDAY + 10 * DAY, 15.0, 2);
        let with = |least| change(&refs(&now), &refs(&before), Metric::Ping, least);
        assert_eq!(with(6.0), Some(Change::Same));
        assert_eq!(with(4.0), Some(Change::Clear(50.0)));
    }
}
