// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers as text.

use crate::time::{DAY, HOUR, MINUTE};

/// Three digits are enough to compare: 942, 94.3, 9.4, 0.04.
pub fn number(v: f64) -> String {
    let digits = match v.abs() {
        a if a >= 99.95 => 0,
        a if a >= 1.0 => 1,
        _ => 2,
    };
    let text = format!("{v:.digits$}");
    if digits == 0 {
        return text;
    }
    let short = text.trim_end_matches('0').trim_end_matches('.');
    if short == "-0" {
        "0".into()
    } else {
        short.into()
    }
}

/// With its unit. A missing value is never shown as zero.
pub fn value(v: Option<f64>, unit: &str) -> String {
    match v {
        Some(v) => format!("{} {unit}", number(v)),
        None => "not measured".into(),
    }
}

pub fn duration(ms: i64) -> String {
    let (d, h, m) = (ms / DAY, ms % DAY / HOUR, ms % HOUR / MINUTE);
    match (d, h, m) {
        (0, 0, 0) => "less than 1 min".into(),
        (0, 0, m) => format!("{m} min"),
        (0, h, 0) => format!("{h} h"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, 0, _) => format!("{d} d"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}

/// With a real minus sign and always with a sign, for changes.
pub fn signed_pct(v: f64) -> String {
    match v.round() {
        r if r > 0.0 => format!("+{r} %"),
        r if r < 0.0 => format!("\u{2212}{} %", -r),
        _ => "0 %".into(),
    }
}

pub fn megabytes(bytes: u64) -> String {
    format!("{} MB", number(bytes as f64 / 1e6))
}

/// In MB, or in GB where MB would have four digits.
pub fn amount(bytes: u64) -> String {
    // From here on, `number` would round to 1000 MB.
    const GB_FROM: u64 = 999_500_000;
    if bytes < GB_FROM {
        return megabytes(bytes);
    }
    format!("{} GB", number(bytes as f64 / 1e9))
}

/// From five digits on in groups of three, which stay on one line.
pub fn count(n: u64) -> String {
    if n < 10_000 {
        return n.to_string();
    }
    groups(n)
}

fn groups(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    format!("{}\u{a0}{:03}", groups(n / 1_000), n % 1_000)
}
