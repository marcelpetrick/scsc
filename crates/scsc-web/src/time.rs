// SPDX-License-Identifier: GPL-3.0-or-later
//! Calendar and clock. The local offset comes in as a function, so that this works in tests.

/// Minutes that local time is ahead of UTC at a point in time (ms).
pub type Offset<'a> = &'a dyn Fn(f64) -> i32;

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    /// 1 to 12.
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
}

/// Days since 1970-01-01 to a date, after Howard Hinnant's public "civil" algorithms.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn to_local(ms: i64, off: Offset) -> i64 {
    ms + i64::from(off(ms as f64)) * MINUTE
}

/// Local clock time (ms, as if it were UTC) to UTC. The second look at the offset gets the
/// hours around a clock change right. A time that the clocks skip gives one after the change.
pub fn to_utc(local: i64, off: Offset) -> i64 {
    let guess = local - i64::from(off(local as f64)) * MINUTE;
    let exact = local - i64::from(off(guess as f64)) * MINUTE;
    // West of UTC the second look sees the new offset, and with it a skipped time would be one
    // before the change: midnight would be 23:00 of the day before.
    if to_local(exact, off) < local {
        guess
    } else {
        exact
    }
}

pub fn civil(ms: i64, off: Offset) -> Civil {
    let local = to_local(ms, off);
    let (year, month, day) = civil_from_days(local.div_euclid(DAY));
    let rest = local.rem_euclid(DAY);
    Civil {
        year,
        month,
        day,
        hour: rest / HOUR,
        minute: rest % HOUR / MINUTE,
        second: rest % MINUTE / 1000,
    }
}

pub fn month_name(month: i64) -> &'static str {
    usize::try_from(month - 1)
        .ok()
        .and_then(|m| MONTHS.get(m))
        .copied()
        .unwrap_or("?")
}

/// "26 Dec"
pub fn day_month(ms: i64, off: Offset) -> String {
    let c = civil(ms, off);
    format!("{} {}", c.day, month_name(c.month))
}

/// "14:05"
pub fn clock(ms: i64, off: Offset) -> String {
    let c = civil(ms, off);
    format!("{:02}:{:02}", c.hour, c.minute)
}

/// "26 Dec 2026, 14:05"
pub fn date_time(ms: i64, off: Offset) -> String {
    format!(
        "{} {}, {}",
        day_month(ms, off),
        civil(ms, off).year,
        clock(ms, off)
    )
}

/// Both ends, without repeating the date when they are on the same day.
pub fn span(from: i64, to: i64, off: Offset) -> String {
    let (a, b) = (civil(from, off), civil(to, off));
    if (a.year, a.month, a.day) == (b.year, b.month, b.day) {
        format!("{} to {}", date_time(from, off), clock(to, off))
    } else {
        format!("{} to {}", date_time(from, off), date_time(to, off))
    }
}

pub fn iso_utc(ms: i64) -> String {
    let c = civil(ms, &|_| 0);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    )
}

/// Value for a date input.
pub fn date_input(ms: i64, off: Offset) -> String {
    let c = civil(ms, off);
    format!("{:04}-{:02}-{:02}", c.year, c.month, c.day)
}

/// Days since 1970 from "2026-12-26". `None` for anything that is not a real date.
pub fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || !(1970..=9999).contains(&year) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    // 30 February would turn into a day in March.
    (civil_from_days(days) == (year, month, day)).then_some(days)
}

/// Local midnight at the start of a day, in UTC milliseconds.
pub fn day_start(days: i64, off: Offset) -> i64 {
    to_utc(days * DAY, off)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clocks that go one hour ahead at a point in time: minutes from UTC before it, and the
    /// date whose midnight is skipped.
    const NO_MIDNIGHT: [(&str, i32, (i64, i64, i64)); 4] = [
        ("Santiago", -240, (2026, 9, 6)),
        ("Havana", -300, (2026, 3, 8)),
        ("Azores", -60, (2026, 3, 29)),
        ("Beirut", 120, (2026, 3, 29)),
    ];

    /// Such a day begins at 01:00, and the day before it is a whole one.
    #[test]
    fn a_day_without_a_midnight_begins_after_the_change_of_the_clocks() {
        for (zone, minutes, (year, month, day)) in NO_MIDNIGHT {
            let days = days_from_civil(year, month, day);
            let change = days * DAY - i64::from(minutes) * MINUTE;
            let off = move |ms: f64| minutes + if ms < change as f64 { 0 } else { 60 };
            assert_eq!(day_start(days, &off), change, "{zone}");
            assert_eq!(clock(change, &off), "01:00", "{zone}");
            assert_eq!(change - day_start(days - 1, &off), DAY, "{zone}");
            assert_eq!(day_start(days + 1, &off) - change, 23 * HOUR, "{zone}");
            // All times but the skipped hour are found exactly.
            for quarter in -96..96 {
                let local = days * DAY + quarter * 15 * MINUTE;
                let ahead = to_local(to_utc(local, &off), &off) - local;
                let wanted = if (0..4).contains(&quarter) { HOUR } else { 0 };
                assert_eq!(ahead, wanted, "{zone}, quarter {quarter}");
            }

            let week = crate::view::Window::new(
                day_start(days - 2, &off) as f64,
                day_start(days + 2, &off) as f64,
            );
            let ticks = crate::scale::time_ticks(&week, 500.0, &off);
            let labels: Vec<String> = ticks.into_iter().map(|t| t.label).collect();
            let wanted = (-2..=2).map(|n| day_month(day_start(days + n, &off), &off));
            assert_eq!(labels, wanted.collect::<Vec<_>>(), "{zone}");
            assert!(
                labels[2].starts_with(&format!("{day} ")),
                "{zone}: {labels:?}"
            );
        }
    }

    /// These are real dates, but a date input can hold them while a year is being typed.
    #[test]
    fn years_outside_of_the_range_are_no_dates() {
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("9999-12-31"), Some(2_932_896));
        for text in ["1969-12-31", "0202-01-01", "10000-01-01"] {
            assert_eq!(parse_date(text), None, "{text}");
        }
    }
}
