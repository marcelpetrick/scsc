// SPDX-License-Identifier: GPL-3.0-or-later
//! What SCSC did since the beginning, as text.

use scsc_core::Totals;

use crate::format::{amount, count};
use crate::time::{Offset, date_time};

#[derive(Debug, PartialEq)]
pub struct Strip {
    pub since: String,
    /// Label and value.
    pub numbers: [(&'static str, String); 6],
}

/// `None` when nothing was done yet or the numbers are not known.
pub fn strip(t: &Totals, off: Offset) -> Option<Strip> {
    let since = t.since_ms?;
    Some(Strip {
        since: format!("since {}", date_time(since, off)),
        numbers: [
            ("Checks", count(t.checks)),
            ("Download", amount(t.download_bytes)),
            ("Upload", amount(t.upload_bytes)),
            ("Pings sent", count(t.pings_sent)),
            ("Pings lost", count(t.pings_lost)),
            ("Minutes watched", count(t.watched_minutes)),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use scsc_core::ApiInfo;

    #[test]
    fn the_totals_say_since_when_and_have_fitting_units() {
        let totals = Totals {
            checks: 1_440,
            download_bytes: 12_345_678_901,
            upload_bytes: 987_654_321,
            pings_sent: 1_234_567,
            pings_lost: 0,
            watched_minutes: 83_520,
            // 2024-01-01 00:00 UTC
            since_ms: Some(1_704_067_200_000),
        };
        let strip = strip(&totals, &|_| 60).expect("something was done");
        assert_eq!(strip.since, "since 1 Jan 2024, 01:00");
        let numbers = strip
            .numbers
            .map(|(label, value)| format!("{label}: {value}"));
        assert_eq!(
            numbers,
            [
                "Checks: 1440",
                "Download: 12.3 GB",
                "Upload: 988 MB",
                "Pings sent: 1\u{a0}234\u{a0}567",
                "Pings lost: 0",
                "Minutes watched: 83\u{a0}520",
            ]
        );
    }

    #[test]
    fn without_numbers_there_are_no_totals() {
        // A server of an older version does not send them.
        let old = r#"{"version":"0.3.0","db_path":"a.db","db_size_bytes":1,"db_max_bytes":2,
            "measurement_count":3,"first_ms":4,"last_ms":5}"#;
        let info: ApiInfo = serde_json::from_str(old).expect("an answer");
        assert_eq!(strip(&info.totals, &|_| 0), None);
    }
}
