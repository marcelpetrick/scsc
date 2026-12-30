// SPDX-License-Identifier: GPL-3.0-or-later

//! Text for people: log lines, the summary of a check, the status.

use std::fmt::Write as _;
use std::io::{IsTerminal, Write};
use std::path::Path;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use scsc_core::{ApiPulses, Measurement, Outage, Status, Totals};

use crate::store::{Cleanup, Info};

pub fn local_time(ms: i64) -> String {
    match Timestamp::from_millisecond(ms) {
        Ok(t) => {
            let local = t.to_zoned_datetime(TimeZone::system());
            local.strftime("%Y-%m-%d %H:%M:%S").to_string()
        }
        Err(_) => format!("{ms} ms"),
    }
}

/// Text that may come from outside, such as the name of the provider: on one line, and
/// without sequences that control the terminal.
fn clean(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// The path of a file for the terminal.
pub fn path(path: &Path) -> String {
    clean(&path.display().to_string())
}

/// Prints one line to stderr. The reason of an error may hold a path or stored text.
pub fn warn(line: &str) {
    let _ = writeln!(std::io::stderr(), "scsc: {}", clean(line));
}

/// Where the messages of `scsc run` go.
#[derive(Debug, Clone, Copy)]
pub struct Terminal {
    pub colour: bool,
}

impl Terminal {
    pub fn detect() -> Self {
        let no_colour = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        Self::new(std::io::stdout().is_terminal(), no_colour)
    }

    fn new(is_terminal: bool, no_colour: bool) -> Self {
        Self {
            colour: is_terminal && !no_colour,
        }
    }

    /// Prints one line. A closed pipe or terminal is no reason to stop.
    pub fn print(self, line: &str) {
        let _ = writeln!(std::io::stdout(), "{line}");
    }

    pub fn warn(self, line: &str) {
        warn(line);
    }

    /// One line per check. Never the wifi name: logs get copied into bug reports.
    pub fn check_line(self, m: &Measurement) -> String {
        let mut line = format!(
            "  {}   down {:>14}   up {:>14}   ping {:>9}   {} / {}",
            local_time(m.started_at_ms),
            value(m.download_mbps, "Mbit/s"),
            value(m.upload_mbps, "Mbit/s"),
            value(m.ping_ms, "ms"),
            name(&m.download_server),
            name(&m.upload_server),
        );
        if m.under_load {
            let _ = write!(line, "   computer busy: {}", name(&m.load_reason));
        }
        if let Some(error) = &m.error {
            let _ = write!(line, "   {}", clean(error));
        }
        self.status(m.status) + &line
    }

    fn status(self, s: Status) -> String {
        let text = format!("{:<7}", status(s));
        let code = match s {
            Status::Ok => 32,
            Status::Partial => 33,
            Status::Failed => 31,
        };
        match self.colour {
            true => format!("\x1b[{code}m{text}\x1b[0m"),
            false => text,
        }
    }
}

/// Several lines for `scsc once` and `scsc status`.
pub fn summary(m: &Measurement) -> String {
    let mut rows = vec![
        ("Time", local_time(m.started_at_ms)),
        ("Result", status(m.status).to_string()),
        (
            "Download",
            format!(
                "{} from {}",
                value(m.download_mbps, "Mbit/s"),
                name(&m.download_server)
            ),
        ),
        (
            "Upload",
            format!(
                "{} to {}",
                value(m.upload_mbps, "Mbit/s"),
                name(&m.upload_server)
            ),
        ),
        (
            "Ping",
            format!(
                "{}, jitter {}, loss {}",
                value(m.ping_ms, "ms"),
                value(m.ping_jitter_ms, "ms"),
                value(m.packet_loss_pct, "%")
            ),
        ),
        (
            "Under load",
            format!(
                "ping {} while downloading, {} while uploading",
                value(m.loaded_ping_ms, "ms"),
                value(m.loaded_ping_up_ms, "ms")
            ),
        ),
        (
            "Connection",
            format!("{:?}, provider {}", m.conn_type, name(&m.isp)),
        ),
    ];
    rows.push(("Computer", computer(m)));
    if m.under_load {
        rows.push(("Busy", name(&m.load_reason)));
    }
    if let Some(error) = &m.error {
        rows.push(("Problem", clean(error)));
    }
    lines(&rows)
}

fn computer(m: &Measurement) -> String {
    let count = |v: Option<u32>| v.map_or("not measured".into(), |v| v.to_string());
    format!(
        "CPU {}, memory {}, swap {}; tasks waiting for a processor: {}, for the disk: {}",
        value(m.cpu_pct, "%"),
        value(m.mem_used_pct, "%"),
        value(m.swap_used_mb.map(f64::from), "MB"),
        count(m.tasks_waiting),
        count(m.tasks_blocked)
    )
}

pub fn outage(o: &Outage) -> String {
    let router = match o.gateway_lost {
        Some(true) => "the own router did not answer either",
        Some(false) => "the own router answered",
        None => "nothing known about the own router",
    };
    format!(
        "{} to {}, {} pings lost, {router}",
        local_time(o.first_lost_ms),
        local_time(o.last_lost_ms),
        o.lost_pings
    )
}

/// The outages of the last `span_ms`, one line each, for `scsc status`. "None" alone could mean
/// that nobody looked, so the watched time follows.
pub fn outages(watch: &ApiPulses, span_ms: i64) -> String {
    if watch.watched_ms == 0 {
        return "  unknown, the every-minute watch did not run\n".into();
    }
    // Edges and pauses are rounded, so the watch can seem longer than the time.
    let watched = duration(watch.watched_ms.min(span_ms));
    let watched = format!("watched for {watched} of {}\n", duration(span_ms));
    if watch.outages.is_empty() {
        return format!("  none, {watched}");
    }
    let lines = watch.outages.iter().map(|o| format!("  {}\n", outage(o)));
    lines.collect::<String>() + "  " + &watched
}

fn duration(ms: i64) -> String {
    let minutes = ms / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "less than 1 min".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// What was done since the beginning, several lines for `scsc status`.
pub fn totals(t: &Totals) -> String {
    let Some(since) = t.since_ms else {
        return "  nothing yet\n".into();
    };
    // Rounded to one digit this is 1000.0 MB, so it is written as 1.0 GB.
    const GB_FROM: u64 = 999_950_000;
    let moved = |bytes: u64| {
        let (unit, name) = if bytes >= GB_FROM {
            (1e9, "GB")
        } else {
            (1e6, "MB")
        };
        let amount = bytes as f64 / unit;
        format!("{amount:.1} {name}, only for the checks of SCSC, without failed transfers")
    };
    lines(&[
        ("Since", local_time(since)),
        ("Checks", t.checks.to_string()),
        ("Download", moved(t.download_bytes)),
        ("Upload", moved(t.upload_bytes)),
        (
            "Pings",
            format!("{} sent, {} without a reply", t.pings_sent, t.pings_lost),
        ),
        ("Watched", format!("{} minutes", t.watched_minutes)),
    ])
}

fn lines(rows: &[(&str, String)]) -> String {
    rows.iter()
        .map(|(title, text)| format!("  {title:<11} {text}\n"))
        .collect()
}

/// `None` when nothing was deleted.
pub fn cleanup(cleanup: &Cleanup) -> Option<String> {
    let (checks, pings) = (cleanup.deleted, cleanup.deleted_pulses);
    (checks + pings > 0).then(|| {
        format!("Size limit reached: deleted the oldest {checks} checks and {pings} pings")
    })
}

pub fn size(info: &Info) -> String {
    let mb = |bytes: u64| bytes as f64 / 1e6;
    format!(
        "{:.1} MB of at most {:.0} MB",
        mb(info.size_bytes),
        mb(info.max_bytes)
    )
}

fn status(s: Status) -> &'static str {
    match s {
        Status::Ok => "ok",
        Status::Partial => "partial",
        Status::Failed => "failed",
    }
}

fn value(v: Option<f64>, unit: &str) -> String {
    v.map_or("not measured".into(), |v| format!("{v:.1} {unit}"))
}

fn name(text: &Option<String>) -> String {
    clean(text.as_deref().unwrap_or("unknown"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{empty, full};

    const PLAIN: Terminal = Terminal { colour: false };

    #[test]
    fn only_a_terminal_gets_colours() {
        assert!(Terminal::new(true, false).colour);
        assert!(!Terminal::new(true, true).colour, "NO_COLOR");
        assert!(!Terminal::new(false, false).colour, "a file or a pipe");
    }

    #[test]
    fn check_line_is_one_line_without_the_wifi_name() {
        let mut m = full(0).measurement;
        m.error = Some("first\nsecond \x1b[2J".into());
        let line = PLAIN.check_line(&m);
        assert!(line.starts_with("partial  "), "{line}");
        for part in ["7.2 Mbit/s", "11.2 Mbit/s", "1.2 ms", "down / up"] {
            assert!(line.contains(part), "{line}");
        }
        assert!(line.contains("   first second") && !line.contains(char::is_control));
        assert!(!line.contains("secret-network") && !line.contains("busy"));
        m.under_load = true;
        assert!(PLAIN.check_line(&m).contains("computer busy: busy"));
    }

    #[test]
    fn colour_only_marks_the_status() {
        let terminal = Terminal { colour: true };
        let mut m = full(0).measurement;
        for (status, start) in [
            (Status::Ok, "\x1b[32mok     \x1b[0m"),
            (Status::Partial, "\x1b[33mpartial\x1b[0m"),
            (Status::Failed, "\x1b[31mfailed \x1b[0m"),
        ] {
            m.status = status;
            let line = terminal.check_line(&m);
            let plain = PLAIN.check_line(&m);
            assert_eq!(line.strip_prefix(start).unwrap(), &plain[7..]);
        }
        // Tests do not run in a terminal of their own.
        assert!(!Terminal::detect().colour || std::io::stdout().is_terminal());
    }

    #[test]
    fn impossible_time_is_still_shown() {
        assert_eq!(local_time(i64::MAX), format!("{} ms", i64::MAX));
    }

    #[test]
    fn outage_tells_what_is_known_about_the_router() {
        let mut o = Outage {
            first_lost_ms: 0,
            last_lost_ms: 60_000,
            lost_pings: 2,
            gateway_lost: None,
        };
        assert!(outage(&o).contains("nothing known"));
        o.gateway_lost = Some(true);
        assert!(outage(&o).contains("did not answer either"));
        o.gateway_lost = Some(false);
        assert!(outage(&o).contains("2 pings lost, the own router answered"));
    }

    #[test]
    fn no_outage_says_how_long_it_was_watched() {
        const MINUTE: i64 = 60_000;
        const DAY: i64 = 1_440 * MINUTE;
        let mut watch = crate::store::no_pulses();
        let unknown = "  unknown, the every-minute watch did not run\n";
        assert_eq!(outages(&watch, DAY), unknown);
        for (minutes, time) in [
            (1, "1 min"),
            (60, "1 h"),
            (125, "2 h 5 min"),
            (1_440, "24 h"),
            // Edges are rounded, so the watch can seem longer than the time.
            (1_442, "24 h"),
        ] {
            watch.watched_ms = minutes * MINUTE;
            let none = format!("  none, watched for {time} of 24 h\n");
            assert_eq!(outages(&watch, DAY), none);
        }
        watch.watched_ms = MINUTE / 2;
        assert!(outages(&watch, DAY).contains("none, watched for less than 1 min of"));
        let lost = Outage {
            first_lost_ms: 0,
            last_lost_ms: MINUTE,
            lost_pings: 2,
            gateway_lost: None,
        };
        watch.watched_ms = 60 * MINUTE;
        watch.outages = vec![lost.clone(), lost.clone()];
        let line = format!("  {}\n", outage(&lost));
        let all = format!("{line}{line}  watched for 1 h of 24 h\n");
        assert_eq!(outages(&watch, DAY), all);
    }

    #[test]
    fn totals_have_all_numbers_with_a_fitting_unit() {
        assert_eq!(totals(&Totals::default()), "  nothing yet\n");
        let mut t = Totals {
            checks: 11,
            download_bytes: 999_900_000,
            upload_bytes: 20_500_000_000,
            pings_sent: 22,
            pings_lost: 3,
            watched_minutes: 44,
            since_ms: Some(0),
        };
        let wanted = format!(
            "  Since       {}\n  Checks      11\n  \
             Download    999.9 MB, only for the checks of SCSC, without failed transfers\n  \
             Upload      20.5 GB, only for the checks of SCSC, without failed transfers\n  \
             Pings       22 sent, 3 without a reply\n  \
             Watched     44 minutes\n",
            local_time(0)
        );
        assert_eq!(totals(&t), wanted);
        // Never "1000.0 MB".
        t.download_bytes = 999_950_000;
        assert!(totals(&t).contains("Download    1.0 GB,"));
    }

    #[test]
    fn missing_values_are_not_shown_as_zero() {
        let m = empty(0).measurement;
        for text in [PLAIN.check_line(&m), summary(&m)] {
            assert!(
                text.contains("not measured") && !text.contains("0.0"),
                "{text}"
            );
        }
    }

    #[test]
    fn text_from_outside_cannot_control_the_terminal() {
        let mut m = full(0).measurement;
        m.under_load = true;
        let lines = summary(&m).lines().count();
        let clean = serde_json::to_value(&m).unwrap();
        let mut tried = 0;
        for (field, _) in clean
            .as_object()
            .unwrap()
            .iter()
            .filter(|f| f.1.is_string())
        {
            let mut json = clean.clone();
            json[field] = "Zoë\x1b[2J\r\n\u{9b}31m 日本 🛜".into();
            // Fields with a fixed list of values cannot hold it.
            let Ok(m) = serde_json::from_value::<Measurement>(json) else {
                continue;
            };
            tried += 1;
            for text in [summary(&m), PLAIN.check_line(&m) + "\n"] {
                let control = |c: char| c.is_control() && c != '\n';
                assert!(!text.contains(control), "{field}: {text:?}");
            }
            assert_eq!(summary(&m).lines().count(), lines, "{field}");
            assert_eq!(PLAIN.check_line(&m).lines().count(), 1, "{field}");
        }
        assert!(tried >= 5, "{tried}");
        m.isp = Some("Zoë\x1b[2J 日本".into());
        assert!(summary(&m).contains("provider Zoë [2J 日本\n"));
    }

    #[test]
    fn summary_names_both_servers() {
        let text = summary(&full(0).measurement);
        assert!(
            text.contains("from down\n") && text.contains("to up\n"),
            "{text}"
        );
        assert!(!text.contains("secret-network") && !text.contains("Busy"));
        let mut m = full(0).measurement;
        m.under_load = true;
        assert!(summary(&m).contains("Busy        busy\n"));
    }
}
