// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers in plain words.

use scsc_core::analysis::*;
use scsc_core::{ConnType, Measurement, Phase, Status};

use crate::format::{duration, number, signed_pct};
use crate::time::{self, Offset, clock, date_input, date_time};

pub fn conn_type(c: ConnType) -> &'static str {
    match c {
        ConnType::Wifi => "Wifi",
        ConnType::Ethernet => "Cable",
        ConnType::Cellular => "Mobile",
        ConnType::Vpn => "VPN",
        ConnType::Other => "Other",
        ConnType::None => "Offline",
    }
}

pub fn status(s: Status) -> &'static str {
    match s {
        Status::Ok => "Complete",
        Status::Partial => "Partly measured",
        Status::Failed => "Failed",
    }
}

pub fn phase(p: Phase) -> &'static str {
    match p {
        Phase::Download => "Download",
        Phase::Upload => "Upload",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Good,
    Warn,
    Bad,
    Unknown,
}

fn state(day: &LastDay) -> &'static str {
    match (day.base.kind, day.trend) {
        (ReferenceKind::Median, Trend::Slower) => "is slower than usual",
        (ReferenceKind::Median, Trend::ABitSlower) => "is a little slower than usual",
        (ReferenceKind::Median, Trend::Same) => "is as usual",
        (ReferenceKind::Median, Trend::Faster) => "is faster than usual",
        (ReferenceKind::Median, Trend::Unclear) => {
            "varies too much to say whether it differs from usual"
        }
        (ReferenceKind::Contract, Trend::Slower) => "is below the contracted speed",
        (ReferenceKind::Contract, Trend::ABitSlower) => "is a little below the contracted speed",
        (ReferenceKind::Contract, Trend::Same) => "is about the contracted speed",
        (ReferenceKind::Contract, Trend::Faster) => "is above the contracted speed",
        (ReferenceKind::Contract, Trend::Unclear) => {
            "varies too much to compare it with the contracted speed"
        }
    }
}

fn speeds(day: &LastDay) -> String {
    let (now, base) = (number(day.recent.median), number(day.base.mbps));
    // With other servers than before the two medians would contradict the verdict.
    if let Some(share) = day.same_servers.filter(|_| day.trend != Trend::Same) {
        let share = share * 100.0;
        return format!("{now} Mbit/s, {share:.0} % of the usual speed of the same test servers");
    }
    // So would checks that could not be compared.
    if let Some(share) = day.compared_share.filter(|_| day.trend != Trend::Same) {
        let share = share * 100.0;
        return format!(
            "{now} Mbit/s, and the checks that could be compared had {share:.0} % of the usual \
             speed"
        );
    }
    match (day.trend, day.base.kind) {
        (Trend::Same, _) => format!("{now} Mbit/s"),
        (Trend::Faster, _) => format!("{now} instead of {base} Mbit/s"),
        (Trend::Slower | Trend::ABitSlower, _) => format!("{now} of {base} Mbit/s"),
        (Trend::Unclear, ReferenceKind::Median) => format!("{now}, usually {base} Mbit/s"),
        (Trend::Unclear, ReferenceKind::Contract) => format!("{now}, contract {base} Mbit/s"),
    }
}

fn mood(day: &LastDay) -> Mood {
    match day.trend {
        Trend::Slower => Mood::Bad,
        Trend::ABitSlower => Mood::Warn,
        Trend::Same | Trend::Faster => Mood::Good,
        Trend::Unclear => Mood::Unknown,
    }
}

/// Connection type, wifi name and provider: what two checks must share to be compared.
pub fn connection(c: &Connection) -> String {
    let isp = c.isp.as_deref().unwrap_or("provider not known");
    match &c.network {
        Some(network) => format!("{} {network}, {isp}", conn_type(c.conn_type)),
        None => format!("{}, {isp}", conn_type(c.conn_type)),
    }
}

/// Says what was compared, once if both directions used the same.
fn compared(days: &[(Phase, &LastDay)]) -> String {
    let mut parts: Vec<String> = days
        .iter()
        .map(|(_, d)| {
            let name = connection(&d.connection);
            match d.base.kind {
                ReferenceKind::Median => format!(
                    "Compared with similar hours of the 30 days before on the same connection \
                     ({name})."
                ),
                ReferenceKind::Contract => format!("Compared with the contract for {name}."),
            }
        })
        .collect();
    parts.dedup();
    if days.iter().any(|(_, d)| d.same_servers.is_some()) {
        parts.push(
            "The mix of test servers differs from before, so each check is compared with the same \
             server."
                .into(),
        );
    }
    parts.join(" ")
}

/// All checks that are stored, whatever the filters say.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stored {
    /// In the 24 hours that the headline is about.
    pub in_day: usize,
    /// When the newest one of all started.
    pub last_ms: Option<i64>,
}

impl Stored {
    pub fn of(all: &[Measurement], end_ms: i64) -> Self {
        let in_day = |m: &&Measurement| (0..time::DAY).contains(&(end_ms - m.started_at_ms));
        Self {
            in_day: all.iter().filter(in_day).count(),
            last_ms: all.last().map(|m| m.started_at_ms),
        }
    }

    /// Whether the filters hide some of the checks of the day.
    fn hides(&self, early: &Early) -> bool {
        early.iter().any(|(_, t)| self.in_day > t.checks.all)
    }
}

/// Both directions, or only the one that cannot be compared.
type Early<'a> = [(Phase, &'a TooEarly)];

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

/// Which 24 hours are meant.
fn last_24_h(until_now: bool) -> &'static str {
    if until_now {
        "last 24 h"
    } else {
        "last 24 h of the chosen time"
    }
}

/// The speeds that are known, and why they are not compared.
fn known_so_far(early: &Early, time: &str, stored: &Stored) -> String {
    let speeds = |of: fn(&TooEarly) -> Option<f64>| {
        let one = |(p, t): &(Phase, &TooEarly)| {
            let way = match p {
                Phase::Download => "down",
                Phase::Upload => "up",
            };
            Some(format!("{} Mbit/s {way}", number(of(t)?)))
        };
        let list: Vec<String> = early.iter().filter_map(one).collect();
        (!list.is_empty()).then(|| list.join(", "))
    };
    if let Some(known) = speeds(|t| t.mbps) {
        let lacks = |need| early.iter().any(|(_, t)| t.lacks(need));
        let why = if lacks(Need::Checks) {
            "Too few checks to compare them."
        } else if lacks(Need::Provider) {
            "They cannot be compared with earlier checks."
        } else {
            "Too early to say whether that is usual."
        };
        return format!("{}: {known}. {why}", capital(time));
    }
    if let Some(busy) = speeds(|t| t.busy_mbps) {
        return format!(
            "{}: {busy}, measured only while the computer was busy. That says little about the \
             line.",
            capital(time)
        );
    }
    if early.iter().all(|(_, t)| t.checks.all == 0) {
        let why = match stored.hides(early) {
            true => "no check fits the filters",
            false => "no check ran",
        };
        format!("Not enough data in the {time}: {why}.")
    } else {
        format!("Not enough data in the {time}: no check measured a speed.")
    }
}

/// How many checks count, and why the others do not.
fn who_counts(c: &Counts) -> String {
    let others = c.all - c.counted;
    let start = match (c.counted, c.all) {
        (0, 1) => "it does not count".to_string(),
        (0, _) => "none of them counts".into(),
        (1, 1) => return "it counts.".into(),
        (n, all) if n == all => return "all of them count.".into(),
        (1, _) => "1 of them counts".into(),
        (n, _) => format!("{n} of them count"),
    };
    let is = |n: usize| if n == 1 { "is" } else { "are" };
    let (busy, incomplete, other) = (c.busy, c.incomplete, c.other_connection);
    let reasons = [
        (
            busy,
            "the computer was busy".to_string(),
            format!("the computer was busy during {busy}"),
        ),
        (
            incomplete,
            format!(
                "{} incomplete",
                if others == 1 { "it is" } else { "they are" }
            ),
            format!("{incomplete} {} incomplete", is(incomplete)),
        ),
        (
            other,
            format!(
                "{} used another connection",
                if others == 1 { "it" } else { "they" }
            ),
            format!("{other} used another connection"),
        ),
    ];
    let why = match reasons.iter().find(|(n, ..)| *n == others) {
        Some((_, alone, _)) => format!(", because {alone}."),
        None => {
            let some = reasons.iter().filter(|(n, ..)| *n > 0);
            let some: Vec<&str> = some.map(|(_, _, each)| each.as_str()).collect();
            format!(": {}.", some.join(", "))
        }
    };
    match (c.counted, others) {
        (0, _) => format!("{start}{why}"),
        (_, 1) => format!("{start}. The other one does not{why}"),
        _ => format!("{start}. The other {others} do not{why}"),
    }
}

/// When the newest check was, and why there may be none after it.
fn newest(last_ms: i64, off: Offset) -> String {
    format!(
        "The newest check is from {}. SCSC measures only while the computer is awake and the \
         collector runs.",
        date_time(last_ms, off)
    )
}

fn counts(early: &Early, time: &str, stored: &Stored, off: Offset) -> String {
    let stored_then = stored.in_day;
    let all = match early.first().map_or(0, |(_, t)| t.checks.all) {
        0 if stored_then == 1 => {
            return format!("1 check ran in the {time}, but it does not fit the filters.");
        }
        0 if stored_then > 0 => {
            return format!("{stored_then} checks ran in the {time}, but none fits the filters.");
        }
        0 => {
            let last = stored.last_ms.map(|last| newest(last, off));
            return last.unwrap_or_else(|| "There is no check yet.".into());
        }
        n if stored.hides(early) => {
            let fit = if n == 1 { "fits" } else { "fit" };
            format!("{n} of the {stored_then} checks in the {time} {fit} the filters")
        }
        1 => format!("1 check ran in the {time}"),
        n => format!("{n} checks ran in the {time}"),
    };
    let mut each: Vec<(Phase, String)> = early
        .iter()
        .map(|(p, t)| (*p, who_counts(&t.checks)))
        .collect();
    each.dedup_by(|b, a| a.1 == b.1);
    match each.as_slice() {
        [(_, one)] => format!("{all}, and {one}"),
        _ => {
            let each = each.iter().map(|(p, of)| format!(" {}: {of}", phase(*p)));
            format!("{all}.{}", each.collect::<String>())
        }
    }
}

/// A condition that is not met. `have` is a number, or one for each direction.
fn missing(need: Need, have: &str, least: usize) -> String {
    match need {
        Need::Checks => {
            format!("A comparison needs at least {least} checks that count, and it has {have}.")
        }
        Need::Provider => format!("Nothing to compare with: {UNNAMED}."),
        Need::Earlier => "There is no earlier check that counts.".into(),
        Need::Server => format!(
            "The best known test server has {have} of the {least} earlier checks that are needed."
        ),
        Need::KnownServers => format!(
            "A comparison needs at least {least} checks with a test server that has enough earlier \
             ones, and it has {have}."
        ),
        Need::KnownHours => format!(
            "A comparison needs at least {least} checks at hours of the day with enough earlier \
             ones, and it has {have}."
        ),
        Need::SimilarHours => format!(
            "The time before has {have} of the {least} checks at similar hours of the day that \
             are needed."
        ),
        Need::Days => format!(
            "Enough checks are there for {have} of the {least} earlier days that are needed."
        ),
    }
}

/// Each condition that is not met, once if both directions lack it.
fn conditions(early: &Early) -> Vec<String> {
    let mut open: Vec<(Phase, Missing)> = Vec::new();
    for (p, t) in early {
        open.extend(t.missing.iter().map(|m| (*p, *m)));
    }
    let mut texts = Vec::new();
    while !open.is_empty() {
        let (p, first) = open.remove(0);
        let same = |(_, m): &(Phase, Missing)| (m.need, m.least) == (first.need, first.least);
        let have = first.have;
        texts.push(match open.iter().position(same).map(|i| open.remove(i).1) {
            Some(up) if up.have == have => missing(first.need, &have.to_string(), first.least),
            Some(up) => {
                let have = format!("{have} (download) and {} (upload)", up.have);
                missing(first.need, &have, first.least)
            }
            None if early.len() == 1 => missing(first.need, &have.to_string(), first.least),
            None => {
                let text = missing(first.need, &have.to_string(), first.least);
                format!("{}: {text}", phase(p))
            }
        });
    }
    texts
}

/// What a contracted speed would change. With too few checks it does not help either.
fn contract_hint(t: &TooEarly) -> Option<String> {
    if t.lacks(Need::Checks) {
        return None;
    }
    match (t.contract, &t.connection) {
        (ContractUse::NotEntered, _) => {
            Some("A contracted speed in the settings can be compared at once.".into())
        }
        (ContractUse::OtherConnection, Some(c)) => Some(format!(
            "Your contracted speed does not count for this connection ({}): tick it in the \
             settings.",
            connection(c)
        )),
        _ => None,
    }
}

/// The counts, what is missing, and what helps.
fn reasons(early: &Early, time: &str, stored: &Stored, off: Offset) -> String {
    let mut parts = vec![counts(early, time, stored, off)];
    parts.extend(conditions(early));
    let others = |t: &TooEarly| {
        let name = t.connection.as_ref().filter(|_| t.others_before)?;
        Some(format!(
            "Earlier checks on other connections than this one ({}) do not count.",
            connection(name)
        ))
    };
    // With too few checks nothing else matters yet.
    let enough = || early.iter().filter(|(_, t)| !t.lacks(Need::Checks));
    let more = enough().filter_map(|(_, t)| others(t));
    for text in more.chain(early.iter().filter_map(|(_, t)| contract_hint(t))) {
        if !parts.contains(&text) {
            parts.push(text);
        }
    }
    parts.join(" ")
}

/// How many checks a verdict rests on, when not all of them could be compared.
fn partly_compared(known: &[(Phase, &LastDay)]) -> Vec<String> {
    let mut texts: Vec<(Phase, String)> = known
        .iter()
        .filter(|(_, d)| d.compared < d.recent.count)
        .map(|(p, d)| {
            let others = match d.recent.count - d.compared {
                1 => "other one",
                _ => "others",
            };
            let text = format!(
                "only {} of the {} checks could be compared: the {others} used a test server or \
                 an hour of the day with too few earlier checks.",
                d.compared, d.recent.count
            );
            (*p, text)
        })
        .collect();
    let all = texts.len() == known.len();
    texts.dedup_by(|b, a| a.1 == b.1);
    let single = all && texts.len() == 1;
    let name = |(p, text): &(Phase, String)| match single {
        true => capital(text),
        false => format!("{}: {text}", phase(*p)),
    };
    texts.iter().map(name).collect()
}

/// The direction that is not compared, next to the one that is.
fn not_compared(p: Phase, t: &TooEarly) -> String {
    let name = phase(p);
    match (t.mbps, t.busy_mbps) {
        (Some(mbps), _) => format!("{name}: {} Mbit/s, not compared yet.", number(mbps)),
        (None, Some(mbps)) => format!(
            "{name}: {} Mbit/s, measured only while the computer was busy.",
            number(mbps)
        ),
        (None, None) => format!("{name}: not measured."),
    }
}

const UNNAMED: &str = "the provider is not known (its lookup is off or failed), so earlier checks \
                       may be from another line";

/// Was the last day slower? The worse direction comes first. `until_now`: the chosen time
/// ends now, otherwise the text says which day it means. `stored`: also the checks that the
/// filters left out of the two reports.
pub fn headline(
    down: &DayReport,
    up: &DayReport,
    until_now: bool,
    stored: &Stored,
    off: Offset,
) -> (Mood, String, String) {
    let time = last_24_h(until_now);
    let when = format!("in the {time}");
    let mut known: Vec<(Phase, &LastDay)> = Vec::new();
    let mut early: Vec<(Phase, &TooEarly)> = Vec::new();
    for (p, report) in [(Phase::Download, down), (Phase::Upload, up)] {
        match report {
            DayReport::Compared(day) => known.push((p, day)),
            DayReport::TooEarly(t) => early.push((p, t)),
        }
    }
    let mut basis = vec![compared(&known)];
    basis.extend(partly_compared(&known));
    let rank = |d: &LastDay| match mood(d) {
        Mood::Bad => 0,
        Mood::Warn => 1,
        Mood::Unknown => 2,
        Mood::Good => 3,
    };
    known.sort_by_key(|(_, d)| rank(d));
    let Some((first_phase, first)) = known.first() else {
        return (
            Mood::Unknown,
            known_so_far(&early, time, stored),
            reasons(&early, time, stored, off),
        );
    };
    let usual = |d: &LastDay| d.trend == Trend::Same && d.base.kind == ReferenceKind::Median;
    if let (DayReport::Compared(d), DayReport::Compared(u)) = (down, up)
        && usual(d)
        && usual(u)
    {
        let (d, u) = (number(d.recent.median), number(u.recent.median));
        let text = format!("Download and upload are as fast as usual: {d} and {u} Mbit/s {when}.");
        return (Mood::Good, text, basis.join(" "));
    }
    let lead = format!(
        "{} {}: {} {when}.",
        phase(*first_phase),
        state(first),
        speeds(first)
    );
    let mut rest: Vec<String> = known
        .iter()
        .skip(1)
        .map(|(p, d)| format!("{} {}: {}.", phase(*p), state(d), speeds(d)))
        .collect();
    if let [(p, t)] = early.as_slice() {
        rest.push(not_compared(*p, t));
        basis.push(format!(
            "{}: {}",
            phase(*p),
            reasons(&early, time, stored, off)
        ));
    }
    let line = format!("{lead} {}", rest.join(" "));
    (mood(first), line, basis.join(" "))
}

fn period(p: Period) -> &'static str {
    match p {
        Period::Before => "of the time before",
        Period::WholeTime => "of the whole time",
    }
}

/// The speeds that slow checks are measured by, for the line below the title of the chart.
pub fn usual_speeds(down: &References, up: &References) -> Option<String> {
    let both = [(Phase::Download, down), (Phase::Upload, up)];
    // Two lists of the same connections would say each name twice.
    let median = |u: &Usual| u.base.kind == ReferenceKind::Median;
    let several = both.iter().any(|(_, r)| r.list().len() > 1);
    let parts = if several && both.iter().all(|(_, r)| r.list().iter().all(median)) {
        let title = format!("Median download / upload {}", period(down.period));
        vec![each(&title, down.list(), Some(up.list()))]
    } else {
        let one = |(p, r): (Phase, &References)| match r.line() {
            Some(line) => {
                let kind = match line.kind {
                    ReferenceKind::Contract => "contract".to_string(),
                    ReferenceKind::Median => format!("median {}", period(r.period)),
                };
                Some(format!("{} {kind}: {}", phase(p), number(line.mbps)))
            }
            None => each(
                &format!("{}, median {}", phase(p), period(r.period)),
                r.list(),
                None,
            ),
        };
        both.into_iter().map(one).collect()
    };
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

fn each(title: &str, list: &[Usual], second: Option<&[Usual]>) -> Option<String> {
    const SHOWN: usize = 3;
    let speed = |u: &Usual| {
        let contract = match u.base.kind {
            ReferenceKind::Contract => " (contract)",
            ReferenceKind::Median => "",
        };
        let Some(second) = second else {
            return format!("{}{contract}", number(u.base.mbps));
        };
        let other = second.iter().find(|o| o.connection == u.connection);
        let other = other.map_or("?".to_string(), |o| number(o.base.mbps));
        format!("{} / {other}", number(u.base.mbps))
    };
    let mut parts: Vec<String> = list
        .iter()
        .take(SHOWN)
        .map(|u| format!("{} with {}", speed(u), connection(&u.connection)))
        .collect();
    if list.len() > SHOWN {
        parts.push(format!("{} more", list.len() - SHOWN));
    }
    (!parts.is_empty()).then(|| format!("{title}: {}", parts.join("; ")))
}

fn checks(n: usize) -> String {
    format!("{n} {}", if n == 1 { "check" } else { "checks" })
}

/// Why a number of the chosen time has no comparison, in a few words. `counts` are the checks
/// of that time, and `period` says where the checks to compare with come from.
pub fn not_known(m: Missing, counts: &Counts, period: Period) -> String {
    let (have, least) = (m.have, m.least);
    match m.need {
        Need::Checks if counts.all == 0 => "no check in this time".into(),
        Need::Checks => {
            let count = if have == 1 { "counts" } else { "count" };
            let mut text = if have == counts.all {
                format!("only {} in this time, and {least} are needed", checks(have))
            } else {
                format!(
                    "{have} of {} in this time {count}, and {least} are needed",
                    checks(counts.all)
                )
            };
            if counts.busy > 0 {
                text.push_str(&format!("; the computer was busy during {}", counts.busy));
            }
            if counts.incomplete > 0 {
                let is = if counts.incomplete == 1 { "is" } else { "are" };
                text.push_str(&format!("; {} {is} incomplete", counts.incomplete));
            }
            if counts.other_connection > 0 {
                let n = counts.other_connection;
                text.push_str(&format!("; {n} used another connection"));
            }
            text
        }
        Need::Provider => UNNAMED.into(),
        Need::Earlier => "no check that counts is from before this time".into(),
        Need::Server => {
            let earlier = match period {
                Period::Before => "earlier ",
                Period::WholeTime => "",
            };
            format!(
                "the best known test server has {have} of the {least} {earlier}checks that are \
                 needed"
            )
        }
        Need::KnownServers => format!(
            "only {} had enough to compare with on the same connection and server, and {least} \
             are needed",
            checks(have)
        ),
        Need::KnownHours => format!(
            "only {} ran at hours of the day with enough earlier ones, and {least} are needed",
            checks(have)
        ),
        Need::SimilarHours => format!(
            "the time before has {have} of the {least} checks at similar hours of the day that \
             are needed"
        ),
        Need::Days => {
            format!("enough checks are there for {have} of the {least} earlier days")
        }
    }
}

/// Why there is no share of slow checks.
pub fn no_share(s: &PhaseSummary) -> String {
    let text = |m| not_known(m, &s.checks, s.usual.period);
    s.missing.map(text).unwrap_or_default()
}

/// The lines below the banner. `day` is what the banner says: a reason that stands there is
/// not said again.
pub fn insights(speeds: [&PhaseSummary; 2], day: [&DayReport; 2], off: Offset) -> Vec<String> {
    let said = |m: &Missing| {
        let has = |d: &&DayReport| match d {
            DayReport::TooEarly(t) => t.missing.contains(m),
            DayReport::Compared(_) => false,
        };
        day.iter().any(has)
    };
    let line = |s: &PhaseSummary| {
        let mut parts = Vec::new();
        match (s.share.percent(), s.missing) {
            (None, Some(m)) if !said(&m) => {
                parts.push(format!("{}.", no_share(s)));
                if let Some(first) = s.first_ms.filter(|_| m.need == Need::Earlier) {
                    parts.push(format!(
                        "The first check is from {}. Choose \"All\" to compare with the whole time.",
                        date_time(first, off)
                    ));
                }
            }
            (None, _) => {}
            (Some(pct), _) => {
                let usual = s.usually_slow_pct.map_or(String::new(), |usual| {
                    format!(", at these hours usually {usual:.0} %")
                });
                parts.push(format!(
                    "{} of {} checks were slow ({pct:.0} %){usual}.",
                    s.share.slow, s.share.judged
                ));
                let open = s.measured - s.share.judged;
                if open > 0 {
                    parts.push(format!(
                        "{open} more have too little to compare with on their connection and \
                         server."
                    ));
                }
            }
        }
        if s.share.hides_slow() {
            parts.push(format!(
                "{} more were below the limit too, but this line usually scatters that much, so \
                 they are not counted.",
                s.share.scattered
            ));
        }
        if let Some(h) = s.slowest_hours {
            parts.push(format!(
                "Slowest hours: {} to {} h, {:.0} % of the median of the same day.",
                h.from,
                h.to,
                h.share * 100.0
            ));
        }
        if let Some(p) = s.longest_slow {
            parts.push(format!(
                "Longest slow period: {} from {} ({} checks).",
                duration(p.to_ms - p.from_ms),
                date_time(p.from_ms, off),
                p.checks
            ));
        }
        parts.join(" ")
    };
    let [down, up] = speeds.map(line);
    if down == up && !down.is_empty() {
        return vec![format!("Download and upload: {down}")];
    }
    let named = [("Download", down), ("Upload", up)];
    let some = named.into_iter().filter(|(_, text)| !text.is_empty());
    some.map(|(name, text)| format!("{name}: {text}")).collect()
}

/// The box that stands in for the charts when no check fits.
#[derive(Debug, PartialEq)]
pub struct NoMatch {
    pub title: &'static str,
    pub text: String,
    /// What the button does that takes back the filters and the time.
    pub button: Option<&'static str>,
}

/// `in_time`: checks in the chosen time, whatever the filters say. `filtered`: some filter is
/// set. `usual_time`: the chosen time is the one that the page starts with.
pub fn no_match(
    in_time: usize,
    filtered: bool,
    usual_time: bool,
    last_ms: Option<i64>,
    watched_ms: i64,
    off: Offset,
) -> NoMatch {
    let button = match (filtered, usual_time) {
        (true, _) => Some("Reset the filters"),
        (false, false) => Some("Show the last 7 days"),
        (false, true) => None,
    };
    if in_time > 0 {
        let fits = if in_time == 1 {
            "1 check is in this time, but it does not fit the filters.".into()
        } else {
            format!("{in_time} checks are in this time, but none fits the filters.")
        };
        return NoMatch {
            title: "Nothing matches",
            text: fits,
            button,
        };
    }
    let mut parts: Vec<String> = last_ms.map(|last| newest(last, off)).into_iter().collect();
    if watched_ms > 0 {
        parts.push(format!(
            "The ping of every minute ran for {} of this time.",
            duration(watched_ms)
        ));
    }
    if button.is_none() {
        parts.push("Choose \"All\" to see older checks.".into());
    }
    NoMatch {
        title: "No check in this time",
        text: parts.join(" "),
        button,
    }
}

pub fn server_verdict(v: &ServerVerdict) -> String {
    match v {
        ServerVerdict::NotEnoughData => format!(
            "Not enough data to say whether the server matters: at least two servers need \
             {MIN_SERVER_CHECKS} checks each on the same connection and during the same time."
        ),
        ServerVerdict::No => {
            "No clear difference between the servers: what is there is small or may be chance."
                .into()
        }
        ServerVerdict::Yes {
            best,
            worst,
            gap_pct,
        } => format!(
            "Yes, the server matters: with {worst} the median is {gap_pct:.0} % lower than with \
             {best}."
        ),
    }
}

/// The servers that share the grey: more colours could not be told apart.
pub fn other_servers(names: &[String]) -> String {
    match names {
        [] => "not known".into(),
        _ => format!("{} (grey: no own colour)", names.join(", ")),
    }
}

/// The percentage is against the servers on the same connections.
pub fn server_row(s: &ServerStat) -> String {
    let mut parts = vec![format!("{} Mbit/s", number(s.spread.median))];
    parts.extend(s.diff_pct.map(signed_pct));
    let word = if s.spread.count == 1 {
        "check"
    } else {
        "checks"
    };
    parts.push(format!("{} {word}", s.spread.count));
    parts.extend(s.ping_ms.map(|p| format!("ping {} ms", number(p))));
    parts.join(" \u{b7} ")
}

pub fn origin(o: Origin) -> &'static str {
    match o {
        Origin::Calm => "Calm",
        Origin::HomeNetwork => "Home network",
        Origin::ProviderLine => "Provider line",
        Origin::ProviderOrBeyond => "Provider or beyond",
        Origin::Beyond => "Beyond the provider's router",
        Origin::Unknown => "Not clear",
    }
}

fn place(o: Origin) -> &'static str {
    match o {
        Origin::HomeNetwork => "the home network",
        Origin::ProviderLine => "the line of the provider",
        Origin::Beyond => "the internet behind the provider's first router",
        Origin::ProviderOrBeyond => {
            "the provider or further out (its router gives no usable answer)"
        }
        Origin::Calm | Origin::Unknown => "no clear place",
    }
}

fn at_place(o: Origin) -> &'static str {
    match o {
        Origin::HomeNetwork => "at home",
        Origin::ProviderLine => "in the line of the provider",
        Origin::Beyond => "behind the provider's first router",
        Origin::ProviderOrBeyond => "at the provider or further out",
        Origin::Calm | Origin::Unknown => "at no clear place",
    }
}

fn about_equally(a: Place, b: Place, of: &str) -> String {
    format!(
        "about equally {} ({:.0} %) and {} ({:.0} % of the {of})",
        at_place(a.origin),
        a.pct,
        at_place(b.origin),
        b.pct
    )
}

pub fn loss(place_of: LossPlace) -> String {
    match place_of {
        LossPlace::NotEnoughData => "Not enough checks with loss to name a place.".into(),
        LossPlace::HardlyAny(pct) => format!("Hardly any pings get lost ({} %).", number(pct)),
        LossPlace::Unclear => {
            "Pings get lost, but the checks do not show clearly where most of them do.".into()
        }
        LossPlace::From(o) => format!("Most lost pings get lost in {}.", place(o)),
    }
}

/// Where a single check lost its pings.
pub fn loss_of_check(loss: &Path) -> &'static str {
    match loss.server {
        Some(pct) if pct > 0.0 && pct <= HIGH_LOSS_PCT => "Too few lost pings to say",
        _ => origin(loss.origin(HIGH_LOSS_PCT)),
    }
}

/// Below the heat map: the field that was pointed at, and a warning when its hours belong to
/// different lines.
pub fn heat_readout(cell: Option<String>, connections: usize) -> String {
    let mut text = cell.unwrap_or_else(|| {
        "Point at a field, or use the arrow keys. Local time, without checks under load.".into()
    });
    if connections > 1 {
        if !text.ends_with('.') {
            text.push('.');
        }
        text.push_str(&format!(
            " {connections} connections are mixed here: choose one in the filters to compare hours."
        ));
    }
    text
}

/// What the hint needs to know about the checks with its origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JitterFacts {
    /// Most frequent connection type; wifi also below a VPN.
    pub conn: Option<ConnType>,
    /// Wifi power saving is mostly on.
    pub power_save: bool,
    /// Transfers delay other traffic a lot, and not in the home network.
    pub queue_on_line: bool,
}

pub struct Answer {
    pub sentence: String,
    pub hint: Option<String>,
}

fn hint(o: Origin, facts: &JitterFacts) -> Option<String> {
    let text = match o {
        Origin::HomeNetwork if facts.conn == Some(ConnType::Wifi) => {
            let mut text = String::from(
                "Try a network cable for a day and compare, or move closer to the access point.",
            );
            if facts.power_save {
                text.push_str(" Wifi power saving is on: try to turn it off.");
            }
            text
        }
        Origin::HomeNetwork if facts.conn == Some(ConnType::Ethernet) => {
            "Try another cable or port, and restart the router.".into()
        }
        Origin::HomeNetwork => "Compare wifi and a network cable for a day each.".into(),
        Origin::ProviderLine | Origin::ProviderOrBeyond if facts.queue_on_line => {
            "Ping rises a lot during transfers: limit the queue in the router (often called SQM \
             or QoS) to a little below the speed of the line."
                .into()
        }
        Origin::ProviderLine => {
            "Restart the modem once. If it stays like this, export the checks and show them to \
             the provider."
                .into()
        }
        Origin::ProviderOrBeyond => {
            "Your own network looks fine. Compare the test servers to see whether only some are \
             affected."
                .into()
        }
        Origin::Beyond => {
            "Nothing at home will change this. Compare the test servers: some routes may be \
             better."
                .into()
        }
        Origin::Calm | Origin::Unknown => return None,
    };
    Some(text)
}

/// Where the jitter most likely starts, from the checks and the every-minute pings.
/// `facts` are asked for the one origin that the hint is about.
pub fn jitter_answer(
    checks: MainOrigin,
    pulses: MainOrigin,
    facts: impl Fn(Origin) -> JitterFacts,
) -> Answer {
    let from = |m| {
        if let MainOrigin::From(o) = m {
            Some(o)
        } else {
            None
        }
    };
    let mut sentence = match checks {
        MainOrigin::From(o) => format!("Most high jitter starts in {}.", place(o)),
        MainOrigin::MostlyCalm => "The connection is mostly calm in the checks.".into(),
        MainOrigin::Mixed => "High jitter starts in different places, none stands out.".into(),
        MainOrigin::Between(a, b) => {
            format!("High jitter starts {}.", about_equally(a, b, "checks"))
        }
        MainOrigin::MostlyUnknown => {
            "There is high jitter, but most checks do not show where it starts.".into()
        }
        MainOrigin::NotEnoughData => "Not enough checks with high jitter to name a place.".into(),
    };
    match (from(checks), pulses) {
        (Some(a), MainOrigin::From(b)) if a == b => {
            sentence.push_str(" The every-minute pings say the same.");
        }
        (_, MainOrigin::From(o)) => {
            sentence.push_str(&format!(" The every-minute pings point to {}.", place(o)));
        }
        (_, MainOrigin::MostlyCalm) if checks != MainOrigin::MostlyCalm => {
            sentence.push_str(" The every-minute pings are mostly calm.");
        }
        (_, MainOrigin::Between(a, b)) => {
            let places = about_equally(a, b, "hours");
            sentence.push_str(&format!(
                " In the every-minute pings, high jitter starts {places}."
            ));
        }
        (_, MainOrigin::Mixed) => sentence.push_str(
            " In the every-minute pings, high jitter starts in different places, none stands out.",
        ),
        (_, MainOrigin::MostlyUnknown) => sentence.push_str(
            " The every-minute pings show high jitter, but most hours do not show where it \
             starts.",
        ),
        (_, MainOrigin::MostlyCalm | MainOrigin::NotEnoughData) => {}
    }
    let hint = from(checks)
        .or(from(pulses))
        .and_then(|o| hint(o, &facts(o)));
    Answer { sentence, hint }
}

pub fn bufferbloat(p: Phase, b: Option<Bufferbloat>) -> String {
    let name = phase(p);
    let Some(b) = b else {
        return format!("{name}: not enough checks with a ping under load.");
    };
    let grade = match b.grade {
        BloatGrade::Good => "good",
        BloatGrade::Fair => "fair",
        BloatGrade::Poor => "poor",
        BloatGrade::Bad => "bad",
    };
    let place = match (b.grade, b.place) {
        (BloatGrade::Good, _) => "",
        (_, BloatPlace::HomeNetwork) => " It arises in the wifi or the own router.",
        (_, BloatPlace::Line) => " It arises on the line, not in the wifi.",
        (_, BloatPlace::Unknown) => {
            " The own router gave no value in too many checks, so the place is not known."
        }
    };
    format!(
        "{name} adds {} ms to the ping ({grade}).{place}",
        number(b.added_ms)
    )
}

pub fn factor(f: &FactorResult) -> String {
    format!(
        "More jitter goes together with {} ({} ms) than with {} ({} ms).",
        f.worse.label,
        number(f.worse.median_ms),
        f.better.label,
        number(f.better.median_ms)
    )
}

/// Names the factors that split the checks like this one.
pub fn mirrors(report: &FactorReport, leader: Factor) -> Option<String> {
    let same: Vec<&str> = report
        .found
        .iter()
        .filter(|f| f.mirrors == Some(leader))
        .map(|f| f.factor.label())
        .collect();
    (!same.is_empty()).then(|| {
        format!(
            "Changes together with: {}. The data cannot tell which of them counts.",
            same.join(", ")
        )
    })
}

pub fn outages(s: &OutageSummary) -> String {
    let mut parts = Vec::new();
    if s.home > 0 {
        parts.push(format!("{} in the home network", s.home));
    }
    if s.provider > 0 {
        parts.push(format!("{} at the provider or beyond", s.provider));
    }
    let open = s.count - s.home - s.provider;
    if open > 0 {
        parts.push(format!("{open} at an unknown place"));
    }
    parts.join(", ")
}

/// The problem when no answer comes at all.
pub const NO_ANSWER: &str = "The server does not answer. Is it running?";

/// The title above a problem, while there are no checks to show.
pub fn error_title(problem: &str) -> &'static str {
    if problem == NO_ANSWER {
        "No answer from the server"
    } else {
        "The checks cannot be loaded"
    }
}

/// When the last whole answer came. A clock time alone would be read as one of today.
pub fn answered_at(last_ms: i64, now_ms: i64, off: Offset) -> String {
    if date_input(last_ms, off) == date_input(now_ms, off) {
        clock(last_ms, off)
    } else {
        date_time(last_ms, off)
    }
}

/// An answer with an error: the reason that the server names in its body, if there is one.
pub fn server_error(status: u16, url: &str, body: &str) -> String {
    let body: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let reason = body.as_ref().and_then(|b| b.get("error")?.as_str());
    match reason.map(str::trim).filter(|reason| !reason.is_empty()) {
        Some(reason) => format!("The server reports an error: {reason}"),
        None => format!("The server answered with error {status} for {url}"),
    }
}

/// Above the old data, while the server does not answer. `last`: when the last whole answer came,
/// if there was one.
pub fn offline(problem: &str, last: Option<&str>) -> String {
    let data = last.map_or_else(
        || "Some data may be missing.".to_string(),
        |last| format!("You see the data from {last}."),
    );
    let stop = if problem.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("{problem}{stop} {data} Trying again every few seconds.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::check;
    use scsc_core::Measurement;

    #[test]
    fn a_full_sentence_gets_no_second_full_stop() {
        assert_eq!(
            heat_readout(None, 2),
            "Point at a field, or use the arrow keys. Local time, without checks under load. \
             2 connections are mixed here: choose one in the filters to compare hours."
        );
    }

    /// Nobody should look for a setting that is off already, or that is not known.
    #[test]
    fn the_wifi_hint_names_power_saving_only_when_it_is_on() {
        let hint = |power_save| {
            let facts = JitterFacts {
                conn: Some(ConnType::Wifi),
                power_save,
                queue_on_line: false,
            };
            hint(Origin::HomeNetwork, &facts).unwrap()
        };
        let cable =
            "Try a network cable for a day and compare, or move closer to the access point.";
        assert_eq!(hint(false), cable);
        assert_eq!(
            hint(true),
            format!("{cable} Wifi power saving is on: try to turn it off.")
        );
    }

    // REQ-010
    /// Only who uses a cable can try another one.
    #[test]
    fn the_hint_about_another_cable_is_only_for_a_cable() {
        let hint = |conn| {
            let facts = JitterFacts {
                conn,
                power_save: false,
                queue_on_line: false,
            };
            hint(Origin::HomeNetwork, &facts).unwrap()
        };
        let cable = "Try another cable or port, and restart the router.";
        let compare = "Compare wifi and a network cable for a day each.";
        assert_eq!(hint(Some(ConnType::Ethernet)), cable);
        assert_eq!(hint(Some(ConnType::Vpn)), compare);
        assert_eq!(hint(Some(ConnType::Cellular)), compare);
    }

    // REQ-010
    /// The bars below show the bad hours, so the text must not be silent about them.
    #[test]
    fn bad_every_minute_pings_are_named_also_without_one_place() {
        let say = |pulses| {
            let facts = |_| unreachable!("no single place, no hint");
            jitter_answer(MainOrigin::MostlyCalm, pulses, facts).sentence
        };
        let place = |origin| Place { origin, pct: 50.0 };
        let calm = "The connection is mostly calm in the checks.";
        assert_eq!(
            say(MainOrigin::Between(
                place(Origin::HomeNetwork),
                place(Origin::ProviderLine)
            )),
            format!(
                "{calm} In the every-minute pings, high jitter starts about equally at home \
                 (50 %) and in the line of the provider (50 % of the hours)."
            )
        );
        assert_eq!(
            say(MainOrigin::Mixed),
            format!(
                "{calm} In the every-minute pings, high jitter starts in different places, none \
                 stands out."
            )
        );
        assert_eq!(
            say(MainOrigin::MostlyUnknown),
            format!(
                "{calm} The every-minute pings show high jitter, but most hours do not show \
                 where it starts."
            )
        );
        assert_eq!(say(MainOrigin::NotEnoughData), calm);
    }

    // REQ-009
    #[test]
    fn too_few_common_checks_of_the_servers_are_explained() {
        assert_eq!(
            server_verdict(&ServerVerdict::NotEnoughData),
            "Not enough data to say whether the server matters: at least two servers need 10 \
             checks each on the same connection and during the same time."
        );
    }

    // REQ-010
    /// Some checks can have a value of the router, only not enough of them.
    #[test]
    fn a_delay_without_a_place_says_why() {
        let bloat = Bufferbloat {
            added_ms: 300.0,
            grade: BloatGrade::Bad,
            place: BloatPlace::Unknown,
        };
        assert_eq!(
            bufferbloat(Phase::Download, Some(bloat)),
            "Download adds 300 ms to the ping (bad). The own router gave no value in too many \
             checks, so the place is not known."
        );
    }

    #[test]
    fn outages_name_only_the_places_that_had_some() {
        let say = |home, provider, unknown| {
            outages(&OutageSummary {
                count: home + provider + unknown,
                total_ms: 0,
                home,
                provider,
            })
        };
        assert_eq!(say(2, 0, 0), "2 in the home network");
        assert_eq!(say(0, 3, 0), "3 at the provider or beyond");
        assert_eq!(say(0, 0, 1), "1 at an unknown place");
        assert_eq!(
            say(2, 3, 1),
            "2 in the home network, 3 at the provider or beyond, 1 at an unknown place"
        );
    }

    const HOUR: i64 = 3_600_000;
    /// Monday, 2024-01-01 00:00 UTC.
    const MONDAY: i64 = 1_704_067_200_000;

    /// A wifi with the collector on all the time and five test servers in turn. In the last
    /// 24 h the computer was busy two hours out of three, before that every second hour.
    fn owners_line() -> Vec<Measurement> {
        (0..54)
            .map(|i| {
                let mut m = check(i, MONDAY + i * HOUR, Some(60.0 + (i % 3) as f64));
                m.upload_mbps = Some(40.0);
                (m.isp, m.ssid) = (Some("Net".into()), Some("Home".into()));
                m.under_load = if i < 30 { i % 2 == 1 } else { i % 3 != 0 };
                let server = format!("server {}", i % 5);
                m.download_server = Some(server.clone());
                m.upload_server = Some(server);
                m
            })
            .collect()
    }

    fn utc(_: f64) -> i32 {
        0
    }

    fn day_of(checks: &[Measurement], set: &Settings, end: i64) -> [DayReport; 2] {
        let all: Vec<&Measurement> = checks.iter().collect();
        [Phase::Download, Phase::Upload].map(|phase| day_report(&all, phase, set, end))
    }

    fn say(checks: &[Measurement], end: i64) -> (String, String) {
        let [down, up] = day_of(checks, &Settings::default(), end);
        let stored = Stored::of(checks, end);
        let (mood, line, basis) = headline(&down, &up, true, &stored, &utc);
        assert_eq!(mood, Mood::Unknown);
        (line, basis)
    }

    // REQ-013
    #[test]
    fn too_early_gives_the_speeds_the_counts_and_what_is_missing() {
        let checks = owners_line();
        let end = MONDAY + 54 * HOUR - 1;
        let (line, basis) = say(&checks, end);
        assert_eq!(
            line,
            "Last 24 h: 60 Mbit/s down, 40 Mbit/s up. Too early to say whether that is usual."
        );
        let counts = "24 checks ran in the last 24 h, and 8 of them count. The other 16 do not, \
                      because the computer was busy. The best known test server has 3 of the 10 \
                      earlier checks that are needed.";
        assert_eq!(
            basis,
            format!("{counts} A contracted speed in the settings can be compared at once.")
        );
        // There is a contract, but its box is not ticked for this wifi.
        let set = Settings {
            contract_down_mbps: Some(100.0),
            contract_up_mbps: Some(40.0),
            ..Settings::default()
        };
        let [down, up] = day_of(&checks, &set, end);
        let (_, line, basis) = headline(&down, &up, false, &Stored::of(&checks, end), &utc);
        assert!(line.starts_with("Last 24 h of the chosen time: "), "{line}");
        assert!(
            basis.ends_with(
                "Your contracted speed does not count for this connection (Wifi Home, Net): tick \
                 it in the settings."
            ),
            "{basis}"
        );
    }

    // REQ-013
    #[test]
    fn the_lines_below_the_banner_do_not_repeat_it() {
        let checks = owners_line();
        let all: Vec<&Measurement> = checks.iter().collect();
        let set = Settings::default();
        let day = day_of(&checks, &set, MONDAY + 54 * HOUR - 1);
        let below = |now: &[&Measurement], before: Option<&[&Measurement]>| {
            let of = |phase| summarize(now, before, phase, &set);
            let [down, up] = &day;
            insights([&of(Phase::Download), &of(Phase::Upload)], [down, up], &utc)
        };
        // The last 24 h: the reason is the one of the banner.
        assert!(below(&all[30..], Some(&all[..30])).is_empty());
        // Seven days, with nothing before them.
        assert_eq!(
            below(&all, Some(&[])),
            [
                "Download and upload: no check that counts is from before this time. The first \
                 check is from 1 Jan 2024, 00:00. Choose \"All\" to compare with the whole time."
            ]
        );
        // The whole time: a server has five of the checks.
        assert_eq!(
            below(&all, None),
            [
                "Download and upload: the best known test server has 5 of the 10 checks that are \
              needed."
            ]
        );
    }

    // REQ-013
    #[test]
    fn speeds_of_a_busy_computer_are_named_as_such() {
        let mut checks = owners_line();
        checks.iter_mut().for_each(|m| m.under_load = true);
        let (line, basis) = say(&checks, MONDAY + 54 * HOUR - 1);
        assert_eq!(
            line,
            "Last 24 h: 61 Mbit/s down, 40 Mbit/s up, measured only while the computer was busy. \
             That says little about the line."
        );
        assert_eq!(
            basis,
            "24 checks ran in the last 24 h, and none of them counts, because the computer was \
             busy. A comparison needs at least 5 checks that count, and it has 0."
        );
    }

    // REQ-013
    #[test]
    fn few_checks_are_the_only_reason_and_counted_for_each_direction() {
        let mut checks = owners_line();
        checks.truncate(6);
        for (i, m) in checks.iter_mut().enumerate() {
            m.under_load = i == 1;
        }
        checks[2].upload_mbps = None;
        checks[3].ssid = Some("Office".into());
        let (line, basis) = say(&checks, MONDAY + 6 * HOUR);
        assert_eq!(
            line,
            "Last 24 h: 61.5 Mbit/s down, 40 Mbit/s up. Too few checks to compare them."
        );
        assert_eq!(
            basis,
            "6 checks ran in the last 24 h. Download: 4 of them count. The other 2 do not: the \
             computer was busy during 1, 1 used another connection. Upload: 3 of them count. The \
             other 3 do not: the computer was busy during 1, 1 is incomplete, 1 used another \
             connection. A comparison needs at least 5 checks that count, and it has 4 \
             (download) and 3 (upload)."
        );
        // One check is no plural, and neither is one direction.
        checks[0].upload_mbps = None;
        let (line, _) = say(&checks[..1], MONDAY + HOUR);
        assert_eq!(
            line,
            "Last 24 h: 60 Mbit/s down. Too few checks to compare them."
        );
        checks[0].upload_mbps = Some(40.0);
        let (_, basis) = say(&checks[..1], MONDAY + HOUR);
        assert_eq!(
            basis,
            "1 check ran in the last 24 h, and it counts. A comparison needs at least 5 checks \
             that count, and it has 1."
        );
        let (_, basis) = say(&checks[..2], MONDAY + 2 * HOUR);
        assert!(
            basis.starts_with(
                "2 checks ran in the last 24 h, and 1 of them counts. The other one does not, \
                 because the computer was busy."
            ),
            "{basis}"
        );
    }

    // REQ-013
    #[test]
    fn a_day_without_a_check_names_the_newest_one() {
        let (line, basis) = say(&owners_line(), MONDAY + 200 * HOUR);
        assert_eq!(line, "Not enough data in the last 24 h: no check ran.");
        assert_eq!(
            basis,
            "The newest check is from 3 Jan 2024, 05:00. SCSC measures only while the computer is \
             awake and the collector runs. A comparison needs at least 5 checks that count, and it \
             has 0."
        );
        let (_, basis) = say(&[], MONDAY);
        assert!(basis.starts_with("There is no check yet. "), "{basis}");
    }

    /// The filters leave out checks that ran. Sleep or the collector is not the reason then.
    // REQ-013
    #[test]
    fn a_day_that_the_filters_empty_names_them() {
        let all = owners_line();
        let end = MONDAY + 54 * HOUR - 1;
        let stored = Stored::of(&all, end);
        assert_eq!(
            (stored.in_day, stored.last_ms),
            (24, Some(MONDAY + 53 * HOUR))
        );
        let say = |fits: &dyn Fn(&Measurement) -> bool, stored: &Stored| {
            let shown: Vec<Measurement> = all.iter().filter(|m| fits(m)).cloned().collect();
            let [down, up] = day_of(&shown, &Settings::default(), end);
            let (_, line, basis) = headline(&down, &up, true, stored, &utc);
            (line, basis)
        };
        let before = |m: &Measurement| m.started_at_ms < MONDAY + 20 * HOUR;
        let (line, basis) = say(&before, &stored);
        assert_eq!(
            line,
            "Not enough data in the last 24 h: no check fits the filters."
        );
        assert_eq!(
            basis,
            "24 checks ran in the last 24 h, but none fits the filters. A comparison needs at \
             least 5 checks that count, and it has 0."
        );
        let one = Stored {
            in_day: 1,
            ..stored
        };
        assert!(
            say(&before, &one)
                .1
                .starts_with("1 check ran in the last 24 h, but it does not fit the filters. ")
        );
        // The newest check is the one of all: the box in place of the charts names it too.
        let none = Stored {
            in_day: 0,
            ..stored
        };
        let (line, basis) = say(&before, &none);
        assert_eq!(line, "Not enough data in the last 24 h: no check ran.");
        assert!(
            basis.starts_with("The newest check is from 3 Jan 2024, 05:00. "),
            "{basis}"
        );
        // Some checks fit.
        let some = |m: &Measurement| m.download_server.as_deref() == Some("server 0");
        let (_, basis) = say(&some, &stored);
        assert!(
            basis.starts_with(
                "5 of the 24 checks in the last 24 h fit the filters, and 2 of them count. The \
                 other 3 do not, because the computer was busy. "
            ),
            "{basis}"
        );
        let last = |m: &Measurement| m.started_at_ms == MONDAY + 51 * HOUR;
        let (_, basis) = say(&last, &stored);
        assert!(
            basis.starts_with(
                "1 of the 24 checks in the last 24 h fits the filters, and it counts. "
            ),
            "{basis}"
        );
    }

    // REQ-013
    #[test]
    fn a_direction_that_lacks_more_has_its_own_sentence() {
        let mut checks = owners_line();
        // The download always used one server, and another wifi was in use at first.
        for (i, m) in checks.iter_mut().enumerate() {
            m.under_load = false;
            m.download_server = Some("one".into());
            if i < 6 {
                m.ssid = Some("Office".into());
            }
        }
        let (_, basis) = say(&checks, MONDAY + 54 * HOUR - 1);
        assert_eq!(
            basis,
            "24 checks ran in the last 24 h, and all of them count. Download: Enough checks are \
             there for 1 of the 3 earlier days that are needed. Upload: The best known test \
             server has 5 of the 10 earlier checks that are needed. Earlier checks on other \
             connections than this one (Wifi Home, Net) do not count. A contracted speed in the \
             settings can be compared at once."
        );
    }

    // REQ-013
    #[test]
    fn checks_that_could_not_be_compared_are_named() {
        let mut checks = owners_line();
        for (i, m) in checks.iter_mut().enumerate() {
            m.under_load = false;
            m.started_at_ms += 48 * HOUR;
            m.download_server = Some("one".into());
            m.upload_server = Some("one".into());
            if i >= 48 {
                m.download_server = Some("new".into());
            }
        }
        // The two days before had checks too, so that three earlier days are known.
        let mut all = owners_line();
        all.truncate(48);
        for m in &mut all {
            m.under_load = false;
            m.download_server = Some("one".into());
            m.upload_server = Some("one".into());
        }
        all.append(&mut checks);
        let end = MONDAY + 102 * HOUR - 1;
        let [down, up] = day_of(&all, &Settings::default(), end);
        let stored = Stored::of(&all, end);
        let (_, line, basis) = headline(&down, &up, true, &stored, &utc);
        assert_eq!(
            line,
            "Download and upload are as fast as usual: 61 and 40 Mbit/s in the last 24 h."
        );
        let only = "only 18 of the 24 checks could be compared: the others used a test server or \
                    an hour of the day with too few earlier checks.";
        assert!(basis.ends_with(&format!(" Download: {only}")), "{basis}");
        let (_, _, basis) = headline(&down, &down, true, &stored, &utc);
        assert!(basis.ends_with(&capital(only)), "{basis}");
        let DayReport::Compared(mut day) = down else {
            panic!("{down:?}");
        };
        day.compared = 23;
        assert_eq!(
            partly_compared(&[(Phase::Download, &day)]),
            [
                "Only 23 of the 24 checks could be compared: the other one used a test server or an \
              hour of the day with too few earlier checks."
            ]
        );
    }

    // REQ-013
    #[test]
    fn a_direction_without_a_comparison_keeps_its_speed() {
        let mut early = TooEarly {
            checks: Counts::default(),
            mbps: Some(40.0),
            busy_mbps: None,
            missing: Vec::new(),
            connection: None,
            others_before: false,
            contract: ContractUse::Counts,
        };
        let say = |t: &TooEarly| not_compared(Phase::Upload, t);
        assert_eq!(say(&early), "Upload: 40 Mbit/s, not compared yet.");
        (early.mbps, early.busy_mbps) = (None, Some(20.0));
        assert_eq!(
            say(&early),
            "Upload: 20 Mbit/s, measured only while the computer was busy."
        );
    }

    // REQ-013
    #[test]
    fn each_missing_condition_has_its_numbers() {
        let counts = Counts {
            all: 9,
            counted: 4,
            busy: 3,
            incomplete: 1,
            other_connection: 1,
        };
        let short =
            |need, have, least| not_known(Missing { need, have, least }, &counts, Period::Before);
        assert_eq!(
            short(Need::Checks, 4, 5),
            "4 of 9 checks in this time count, and 5 are needed; the computer was busy during 3; \
             1 is incomplete; 1 used another connection"
        );
        let one = Counts {
            all: 1,
            counted: 1,
            ..Counts::default()
        };
        let few = Missing {
            need: Need::Checks,
            have: 1,
            least: 5,
        };
        assert_eq!(
            not_known(few, &one, Period::Before),
            "only 1 check in this time, and 5 are needed"
        );
        let only = "A comparison needs at least";
        for (need, long, text) in [
            (
                Need::KnownServers,
                format!(
                    "{only} 5 checks with a test server that has enough earlier ones, and it has 3."
                ),
                "only 3 checks had enough to compare with on the same connection and server, and \
                 5 are needed",
            ),
            (
                Need::KnownHours,
                format!(
                    "{only} 5 checks at hours of the day with enough earlier ones, and it has 3."
                ),
                "only 3 checks ran at hours of the day with enough earlier ones, and 5 are needed",
            ),
            (
                Need::SimilarHours,
                "The time before has 3 of the 5 checks at similar hours of the day that are \
                 needed."
                    .into(),
                "the time before has 3 of the 5 checks at similar hours of the day that are needed",
            ),
            (
                Need::Days,
                "Enough checks are there for 3 of the 5 earlier days that are needed.".into(),
                "enough checks are there for 3 of the 5 earlier days",
            ),
        ] {
            assert_eq!(missing(need, "3", 5), long);
            assert_eq!(short(need, 3, 5), text);
        }
        assert_eq!(
            missing(Need::Earlier, "0", 1),
            "There is no earlier check that counts."
        );
    }

    // REQ-012
    #[test]
    fn an_empty_time_names_the_newest_check_and_the_way_back() {
        let last = Some(MONDAY + 14 * HOUR);
        let say = |in_time, filtered, usual, watched| {
            no_match(in_time, filtered, usual, last, watched, &utc)
        };
        let newest = "The newest check is from 1 Jan 2024, 14:00. SCSC measures only while the \
                      computer is awake and the collector runs.";
        // A day switched off, and no filter is set.
        assert_eq!(
            say(0, false, false, 2 * HOUR),
            NoMatch {
                title: "No check in this time",
                text: format!("{newest} The ping of every minute ran for 2 h of this time."),
                button: Some("Show the last 7 days"),
            }
        );
        let week = say(0, false, true, 0);
        assert_eq!(
            week.text,
            format!("{newest} Choose \"All\" to see older checks.")
        );
        assert_eq!(week.button, None, "the button would change nothing");
        let hidden = say(3, true, true, 0);
        assert_eq!(hidden.title, "Nothing matches");
        assert_eq!(
            hidden.text,
            "3 checks are in this time, but none fits the filters."
        );
        assert_eq!(hidden.button, Some("Reset the filters"));
        assert_eq!(
            say(1, true, true, 0).text,
            "1 check is in this time, but it does not fit the filters."
        );
    }

    // REQ-012
    #[test]
    fn the_banner_is_whole_sentences_also_without_a_time() {
        assert_eq!(
            offline("No answer.", Some("14:05")),
            "No answer. You see the data from 14:05. Trying again every few seconds."
        );
        assert_eq!(
            offline("No answer.", None),
            "No answer. Some data may be missing. Trying again every few seconds."
        );
    }

    // REQ-012
    #[test]
    fn an_error_of_the_server_names_its_reason() {
        let say = |body| server_error(500, "/api/info", body);
        assert_eq!(
            say(r#"{"error":"/home/zoë/😀.db is not an scsc database"}"#),
            "The server reports an error: /home/zoë/😀.db is not an scsc database"
        );
        for no_reason in [
            "",
            "not JSON",
            "[]",
            "{}",
            r#"{"error":null}"#,
            r#"{"error":5}"#,
            r#"{"error":" "}"#,
        ] {
            assert_eq!(
                say(no_reason),
                "The server answered with error 500 for /api/info",
                "{no_reason}"
            );
        }
    }

    // REQ-012
    #[test]
    fn the_title_says_no_answer_only_when_there_was_none() {
        assert_eq!(error_title(NO_ANSWER), "No answer from the server");
        let answered = server_error(500, "/api/info", r#"{"error":"a.db is damaged"}"#);
        assert_eq!(error_title(&answered), "The checks cannot be loaded");
    }

    // REQ-012
    #[test]
    fn old_data_has_a_date_when_it_is_not_from_today() {
        // One hour ahead of UTC. 2026-12-24 14:05 there.
        let off = |_| 60;
        let last = 1_798_117_500_000;
        let at = |later_min: i64| answered_at(last, last + later_min * 60_000, &off);
        assert_eq!(at(1), "14:05");
        assert_eq!(at(9 * 60 + 54), "14:05", "23:59 on the same day");
        assert_eq!(at(9 * 60 + 55), "24 Dec 2026, 14:05", "midnight");
        assert_eq!(at(3 * 24 * 60), "24 Dec 2026, 14:05");
    }

    // REQ-012
    #[test]
    fn the_banner_ends_the_sentence_about_the_problem() {
        for (problem, sentence) in [
            ("It broke off", "It broke off."),
            ("It broke off.", "It broke off."),
            ("Is it running?", "Is it running?"),
        ] {
            assert_eq!(
                offline(problem, Some("14:05")),
                format!("{sentence} You see the data from 14:05. Trying again every few seconds.")
            );
        }
    }
}
