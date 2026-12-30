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

const UNNAMED: &str = "the provider is not known (its lookup is off or failed), so earlier checks \
                       may be from another line";

/// Was the last day slower? The worse direction comes first. `until_now`: the chosen time
/// ends now, otherwise the text says which day it means. `unnamed`: the provider is missing.
pub fn headline(
    down: Option<&LastDay>,
    up: Option<&LastDay>,
    until_now: bool,
    unnamed: bool,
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
    let basis = compared(&known);
    let rank = |d: &LastDay| match mood(d) {
        Mood::Bad => 0,
        Mood::Warn => 1,
        Mood::Unknown => 2,
        Mood::Good => 3,
    };
    known.sort_by_key(|(_, d)| rank(d));
    let Some((first_phase, first)) = known.first() else {
        let text = format!("Not enough data to compare {when}.");
        let basis = if unnamed {
            format!("Nothing to compare with: {UNNAMED}. A contracted speed in the settings helps.")
        } else {
            format!(
                "This needs at least {MIN_CHECKS} checks in 24 h. From the 30 days before it needs \
                 {MIN_SERVER_CHECKS} checks with the same test server and {MIN_EARLIER_DAYS} days \
                 with similar hours, on the same connection (type, network and provider). Or enter \
                 a contracted speed in the settings."
            )
        };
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
