// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers in plain words.

use scsc_core::analysis::*;
use scsc_core::{ConnType, Phase, Status};

use crate::format::{duration, number, signed_pct};
use crate::time::{Offset, date_time};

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
        (ReferenceKind::Contract, Trend::Slower) => "is below the contracted speed",
        (ReferenceKind::Contract, Trend::ABitSlower) => "is a little below the contracted speed",
        (ReferenceKind::Contract, Trend::Same) => "is about the contracted speed",
        (ReferenceKind::Contract, Trend::Faster) => "is above the contracted speed",
    }
}

fn speeds(day: &LastDay) -> String {
    let (now, base) = (number(day.recent.median), number(day.base.mbps));
    match day.trend {
        Trend::Same => format!("{now} Mbit/s"),
        Trend::Faster => format!("{now} instead of {base} Mbit/s"),
        Trend::Slower | Trend::ABitSlower => format!("{now} of {base} Mbit/s"),
    }
}

fn mood(day: &LastDay) -> Mood {
    match day.trend {
        Trend::Slower => Mood::Bad,
        Trend::ABitSlower => Mood::Warn,
        Trend::Same | Trend::Faster => Mood::Good,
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

/// Says which connection was compared, once if both directions used the same.
fn compared(days: &[(Phase, &LastDay)]) -> String {
    let mut names: Vec<String> = days
        .iter()
        .filter_map(|(_, d)| d.connection.as_ref().map(connection))
        .collect();
    names.dedup();
    if names.is_empty() {
        return String::new();
    }
    format!(
        " Compared with the 30 days before on the same connection ({}).",
        names.join("; ")
    )
}

/// Was the last day slower? The worse direction comes first. `until_now`: the chosen time
/// ends now, otherwise the text says which day it means.
pub fn headline(
    down: Option<&LastDay>,
    up: Option<&LastDay>,
    until_now: bool,
) -> (Mood, String, String) {
    let when = if until_now {
        "in the last 24 h"
    } else {
        "in the last 24 h of the chosen time"
    };
    let mut known: Vec<(Phase, &LastDay)> = [(Phase::Download, down), (Phase::Upload, up)]
        .into_iter()
        .filter_map(|(p, d)| Some((p, d?)))
        .collect();
    let basis = compared(&known).trim_start().to_string();
    let rank = |d: &LastDay| match mood(d) {
        Mood::Bad => 0,
        Mood::Warn => 1,
        _ => 2,
    };
    known.sort_by_key(|(_, d)| rank(d));
    let Some((first_phase, first)) = known.first() else {
        let text = format!("Not enough data to compare {when}.");
        let basis = format!(
            "This needs at least {MIN_CHECKS} checks in 24 h and {MIN_CHECKS} in the 30 days \
             before on the same connection (type, network and provider), or a contracted speed \
             in the settings."
        );
        return (Mood::Unknown, text, basis);
    };
    let usual = |d: &&LastDay| d.trend == Trend::Same && d.base.kind == ReferenceKind::Median;
    if let (Some(d), Some(u)) = (down.filter(usual), up.filter(usual)) {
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
    let rest = match known.get(1) {
        Some((p, d)) => format!("{} {}: {}.", phase(*p), state(d), speeds(d)),
        None if *first_phase == Phase::Download => "Upload: not enough data.".into(),
        None => "Download: not enough data.".into(),
    };
    (mood(first), format!("{lead} {rest}"), basis)
}

/// The speeds that slow checks are measured by, for the line below the title of the chart.
pub fn usual_speeds(down: &References, up: &References) -> Option<String> {
    let both = [(Phase::Download, down), (Phase::Upload, up)];
    // Two lists of the same connections would say each name twice.
    let contract = |r: &References| r.line().is_some_and(|l| l.kind == ReferenceKind::Contract);
    let several = both.iter().any(|(_, r)| r.medians().len() > 1);
    let parts = if several && !contract(down) && !contract(up) {
        vec![medians(
            "Median download / upload",
            down.medians(),
            Some(up.medians()),
        )]
    } else {
        let one = |(p, r): (Phase, &References)| match r.line() {
            Some(line) => {
                let kind = match line.kind {
                    ReferenceKind::Contract => "contract",
                    ReferenceKind::Median => "median",
                };
                Some(format!("{} {kind}: {}", phase(p), number(line.mbps)))
            }
            None => medians(&format!("{} medians", phase(p)), r.medians(), None),
        };
        both.into_iter().map(one).collect()
    };
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

fn medians(title: &str, list: &[Usual], second: Option<&[Usual]>) -> Option<String> {
    const SHOWN: usize = 3;
    let speed = |u: &Usual| {
        let Some(second) = second else {
            return number(u.mbps);
        };
        let other = second.iter().find(|o| o.connection == u.connection);
        let other = other.map_or("?".to_string(), |o| number(o.mbps));
        format!("{} / {other}", number(u.mbps))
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

pub fn insights(down: &PhaseSummary, up: &PhaseSummary, off: Offset) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, s) in [("Download", down), ("Upload", up)] {
        let Some(pct) = s.share.percent() else {
            lines.push(format!("{name}: not enough data in the chosen time."));
            continue;
        };
        let mut line = format!(
            "{name}: {} of {} checks were slow ({pct:.0} %).",
            s.share.slow, s.share.judged
        );
        if !s.slowest_hours.is_empty() {
            let hours: Vec<String> = s
                .slowest_hours
                .iter()
                .map(|h| format!("{}-{} h ({:.0} %)", h.hour, h.hour + 1, h.share * 100.0))
                .collect();
            line.push_str(&format!(
                " Slowest hours: {} of the reference.",
                hours.join(", ")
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
        lines.push(line);
    }
    lines
}

pub fn server_verdict(v: &ServerVerdict) -> String {
    match v {
        ServerVerdict::NotEnoughData => format!(
            "Not enough data to say whether the server matters: at least two servers need \
             {MIN_SERVER_CHECKS} checks each."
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

/// Against the median of all servers.
/// The servers that share the grey: more colours could not be told apart.
pub fn other_servers(names: &[String]) -> String {
    match names {
        [] => "not known".into(),
        _ => format!("{} (grey: no own colour)", names.join(", ")),
    }
}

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

/// What the hint needs to know about the connection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JitterFacts {
    /// Most frequent connection type.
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
        Origin::HomeNetwork => "Try another cable or port, and restart the router.".into(),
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
pub fn jitter_answer(checks: MainOrigin, pulses: MainOrigin, facts: &JitterFacts) -> Answer {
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
        MainOrigin::NotEnoughData => {
            "Not enough checks with high jitter and a clear start to name a place.".into()
        }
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
        _ => {}
    }
    let hint = from(checks).or(from(pulses)).and_then(|o| hint(o, facts));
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
        (_, BloatPlace::Unknown) => " The own router gave no value, so the place is not known.",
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
