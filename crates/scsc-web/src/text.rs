// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers in plain words.

use scsc_core::analysis::*;
use scsc_core::{ConnType, Phase, Status};

use crate::format::{duration, number, signed_pct};
use crate::time::{Offset, clock, date_input, date_time};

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

/// Both directions, or only the one that cannot be compared.
type Early<'a> = [(Phase, &'a TooEarly)];

/// The speeds that are known, and why they are not compared.
fn known_so_far(early: &Early, time: &str) -> String {
    let speeds = |of: fn(&TooEarly) -> Option<f64>| -> Vec<String> {
        let one = |(p, t): &(Phase, &TooEarly)| {
            let name = phase(*p).to_lowercase();
            Some(format!("{} Mbit/s for the {name}", number(of(t)?)))
        };
        early.iter().filter_map(one).collect()
    };
    let known = speeds(|t| t.mbps);
    if !known.is_empty() {
        let are = if known.len() == 1 {
            "median of {} is"
        } else {
            "medians of {} are"
        };
        let lacks = |need| early.iter().any(|(_, t)| t.lacks(need));
        let why = if lacks(Need::Checks) {
            "Too few checks count to compare that."
        } else if lacks(Need::Provider) {
            "That cannot be compared with earlier checks."
        } else {
            "It is too early to say whether that is usual."
        };
        let are = are.replace("{}", time);
        return format!("The {are} {}. {why}", known.join(" and "));
    }
    let busy = speeds(|t| t.busy_mbps);
    if !busy.is_empty() {
        return format!(
            "Speeds were measured only while the computer was busy: {} in {time}. They say \
             little about the line.",
            busy.join(" and ")
        );
    }
    if early.iter().all(|(_, t)| t.checks.all == 0) {
        format!("Not enough data in {time}: no check ran.")
    } else {
        format!("Not enough data in {time}: no check measured a speed.")
    }
}

/// How many checks count, and why the others do not.
fn who_counts(c: &DayChecks) -> String {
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

fn counts(early: &Early, time: &str) -> String {
    let all = match early.first().map_or(0, |(_, t)| t.checks.all) {
        0 => return "The collector did not run then, or the filters leave its checks out.".into(),
        1 => format!("1 check ran in {time}"),
        n => format!("{n} checks ran in {time}"),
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

/// The counts, what is missing, and what helps.
fn reasons(early: &Early, time: &str) -> String {
    let mut parts = vec![counts(early, time)];
    parts.extend(conditions(early));
    let mut only: Vec<String> = early
        .iter()
        .filter_map(|(_, t)| t.only.as_ref().map(connection))
        .collect();
    only.dedup();
    parts.extend(only.iter().map(|name| {
        format!("Earlier checks on other connections than this one ({name}) do not count.")
    }));
    if early.iter().any(|(_, t)| t.contract_helps) {
        parts.push("A contracted speed in the settings can be compared at once.".into());
    }
    parts.join(" ")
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
/// ends now, otherwise the text says which day it means.
pub fn headline(down: &DayReport, up: &DayReport, until_now: bool) -> (Mood, String, String) {
    let time = if until_now {
        "the last 24 h"
    } else {
        "the last 24 h of the chosen time"
    };
    let when = format!("in {time}");
    let mut known: Vec<(Phase, &LastDay)> = Vec::new();
    let mut early: Vec<(Phase, &TooEarly)> = Vec::new();
    for (p, report) in [(Phase::Download, down), (Phase::Upload, up)] {
        match report {
            DayReport::Compared(day) => known.push((p, day)),
            DayReport::TooEarly(t) => early.push((p, t)),
        }
    }
    let mut basis = compared(&known);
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
            known_so_far(&early, time),
            reasons(&early, time),
        );
    };
    let usual = |d: &LastDay| d.trend == Trend::Same && d.base.kind == ReferenceKind::Median;
    if let (DayReport::Compared(d), DayReport::Compared(u)) = (down, up)
        && usual(d)
        && usual(u)
    {
        let (d, u) = (number(d.recent.median), number(u.recent.median));
        let text = format!("Download and upload are as fast as usual: {d} and {u} Mbit/s {when}.");
        return (Mood::Good, text, basis);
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
        basis.push_str(&format!(" {}: {}", phase(*p), reasons(&early, time)));
    }
    (mood(first), format!("{lead} {}", rest.join(" ")), basis)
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

/// Why there is no share of slow checks.
pub fn no_share(s: &PhaseSummary) -> String {
    match s.usual.period {
        _ if s.measured < MIN_CHECKS => "not enough data in the chosen time".into(),
        _ if s.unnamed => UNNAMED.into(),
        Period::Before => format!(
            "too little earlier data to compare with, a test server needs {MIN_SERVER_CHECKS} \
             checks on the same connection"
        ),
        Period::WholeTime => format!(
            "not enough data, a test server needs {MIN_SERVER_CHECKS} checks on the same connection"
        ),
    }
}

pub fn insights(down: &PhaseSummary, up: &PhaseSummary, off: Offset) -> Vec<String> {
    let line = |(name, s): (&str, &PhaseSummary)| {
        let mut line = match s.share.percent() {
            None => format!("{name}: {}.", no_share(s)),
            Some(pct) => {
                let usual = s.usually_slow_pct.map_or(String::new(), |usual| {
                    format!(", at these hours usually {usual:.0} %")
                });
                format!(
                    "{name}: {} of {} checks were slow ({pct:.0} %){usual}.",
                    s.share.slow, s.share.judged
                )
            }
        };
        let open = s.measured - s.share.judged;
        if open > 0 && s.share.percent().is_some() {
            line.push_str(&format!(
                " {open} more have too little to compare with on their connection and server."
            ));
        }
        if s.share.hides_slow() {
            line.push_str(&format!(
                " {} more were below the limit too, but this line usually scatters that much, so \
                 they are not counted.",
                s.share.scattered
            ));
        }
        if let Some(h) = s.slowest_hours {
            line.push_str(&format!(
                " Slowest hours: {} to {} h, {:.0} % of the median of the same day.",
                h.from,
                h.to,
                h.share * 100.0
            ));
        }
        if let Some(p) = s.longest_slow {
            line.push_str(&format!(
                " Longest slow period: {} from {} ({} checks).",
                duration(p.to_ms - p.from_ms),
                date_time(p.from_ms, off),
                p.checks
            ));
        }
        line
    };
    [("Download", down), ("Upload", up)].map(line).to_vec()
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

    // REQ-013
    #[test]
    fn too_early_gives_the_speeds_the_counts_and_what_is_missing() {
        let checks = owners_line();
        let all: Vec<&Measurement> = checks.iter().collect();
        let end = MONDAY + 54 * HOUR - 1;
        let day = |phase| day_report(&all, phase, &Settings::default(), end);
        let (mood, line, basis) = headline(&day(Phase::Download), &day(Phase::Upload), true);
        assert_eq!(mood, Mood::Unknown);
        assert_eq!(
            line,
            "The medians of the last 24 h are 60 Mbit/s for the download and 40 Mbit/s for the \
             upload. It is too early to say whether that is usual."
        );
        assert_eq!(
            basis,
            "24 checks ran in the last 24 h, and 8 of them count. The other 16 do not, because \
             the computer was busy. The best known test server has 3 of the 10 earlier checks \
             that are needed. Enough checks are there for 2 of the 3 earlier days that are \
             needed. A contracted speed in the settings can be compared at once."
        );
    }

    fn say(checks: &[Measurement], end: i64) -> (String, String) {
        let all: Vec<&Measurement> = checks.iter().collect();
        let day = |phase| day_report(&all, phase, &Settings::default(), end);
        let (mood, line, basis) = headline(&day(Phase::Download), &day(Phase::Upload), true);
        assert_eq!(mood, Mood::Unknown);
        (line, basis)
    }

    // REQ-013
    #[test]
    fn speeds_of_a_busy_computer_are_named_as_such() {
        let mut checks = owners_line();
        checks.iter_mut().for_each(|m| m.under_load = true);
        let (line, basis) = say(&checks, MONDAY + 54 * HOUR - 1);
        assert_eq!(
            line,
            "Speeds were measured only while the computer was busy: 61 Mbit/s for the download \
             and 40 Mbit/s for the upload in the last 24 h. They say little about the line."
        );
        assert_eq!(
            basis,
            "24 checks ran in the last 24 h, and none of them counts, because the computer was \
             busy. A comparison needs at least 5 checks that count, and it has 0."
        );
    }

    // REQ-013
    #[test]
    fn few_checks_and_mixed_reasons_are_counted_for_each_direction() {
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
            "The medians of the last 24 h are 61.5 Mbit/s for the download and 40 Mbit/s for the \
             upload. Too few checks count to compare that."
        );
        let known = "The best known test server has 0 of the 10 earlier checks that are needed. \
                     Enough checks are there for 0 of the 3 earlier days that are needed.";
        assert_eq!(
            basis,
            format!(
                "6 checks ran in the last 24 h. Download: 4 of them count. The other 2 do not: \
                 the computer was busy during 1, 1 used another connection. Upload: 3 of them \
                 count. The other 3 do not: the computer was busy during 1, 1 is incomplete, 1 \
                 used another connection. A comparison needs at least 5 checks that count, and \
                 it has 4 (download) and 3 (upload). {known}"
            )
        );
        // One check is no plural, and neither is one direction.
        checks[0].upload_mbps = None;
        let (line, _) = say(&checks[..1], MONDAY + HOUR);
        assert_eq!(
            line,
            "The median of the last 24 h is 60 Mbit/s for the download. Too few checks count to \
             compare that."
        );
        checks[0].upload_mbps = Some(40.0);
        let (_, basis) = say(&checks[..1], MONDAY + HOUR);
        assert!(
            basis.starts_with("1 check ran in the last 24 h, and it counts. A comparison needs"),
            "{basis}"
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
    fn a_day_without_a_check_says_so() {
        let (line, basis) = say(&owners_line(), MONDAY + 200 * HOUR);
        assert_eq!(line, "Not enough data in the last 24 h: no check ran.");
        assert_eq!(
            basis,
            "The collector did not run then, or the filters leave its checks out. A comparison \
             needs at least 5 checks that count, and it has 0."
        );
    }

    // REQ-013
    #[test]
    fn a_direction_that_lacks_more_has_its_own_sentence() {
        let mut checks = owners_line();
        // Only the download is compared with one server, and one connection was left behind.
        for (i, m) in checks.iter_mut().enumerate() {
            m.under_load = false;
            m.download_server = Some("one".into());
            if i < 3 {
                m.ssid = Some("Office".into());
            }
        }
        let (_, basis) = say(&checks, MONDAY + 54 * HOUR - 1);
        assert_eq!(
            basis,
            "24 checks ran in the last 24 h, and all of them count. Enough checks are \
             there for 2 of the 3 earlier days that are needed. Upload: The best known test \
             server has 6 of the 10 earlier checks that are needed. Earlier checks on other \
             connections than this one (Wifi Home, Net) do not count. A contracted speed in the \
             settings can be compared at once."
        );
    }

    #[test]
    fn a_direction_without_a_comparison_keeps_its_speed() {
        let mut early = TooEarly {
            checks: DayChecks::default(),
            mbps: Some(40.0),
            busy_mbps: None,
            missing: Vec::new(),
            only: None,
            contract_helps: false,
        };
        let say = |t: &TooEarly| not_compared(Phase::Upload, t);
        assert_eq!(say(&early), "Upload: 40 Mbit/s, not compared yet.");
        (early.mbps, early.busy_mbps) = (None, Some(20.0));
        assert_eq!(
            say(&early),
            "Upload: 20 Mbit/s, measured only while the computer was busy."
        );
        assert_eq!(
            missing(Need::KnownServers, "3", 5),
            "A comparison needs at least 5 checks with a test server that has enough earlier \
             ones, and it has 3."
        );
        assert_eq!(
            missing(Need::KnownHours, "14", 20),
            "A comparison needs at least 20 checks at hours of the day with enough earlier ones, \
             and it has 14."
        );
        assert_eq!(
            missing(Need::SimilarHours, "8", 10),
            "The time before has 8 of the 10 checks at similar hours of the day that are needed."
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
