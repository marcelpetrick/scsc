// SPDX-License-Identifier: GPL-3.0-or-later
//! What the browser remembers between visits.

use scsc_core::Phase;
use scsc_core::analysis::{Filter, Settings, earlier_from};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::time::{DAY, Offset, day_start, parse_date};

/// The chosen time. Presets move along with the clock.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Range {
    Day,
    #[default]
    Week,
    Month,
    Quarter,
    All,
    /// Local dates as in a date input, both days included. An empty side is open.
    Custom {
        from: Option<String>,
        to: Option<String>,
    },
}

impl Range {
    pub fn resolve(&self, now: i64, off: Offset) -> (Option<i64>, Option<i64>) {
        let last = |days: i64| (Some(now - days * DAY), Some(now));
        match self {
            Self::Day => last(1),
            Self::Week => last(7),
            Self::Month => last(30),
            Self::Quarter => last(90),
            Self::All => (None, None),
            Self::Custom { from, to } => {
                let days = |text: &Option<String>| text.as_deref().and_then(parse_date);
                (
                    days(from).map(|d| day_start(d, off)),
                    days(to).map(|d| day_start(d + 1, off) - 1),
                )
            }
        }
    }

    /// After a new date in "From". An end that nobody has chosen stays open.
    pub fn with_from(&self, from: Option<String>) -> Self {
        let to = match self {
            Self::Custom { to, .. } => to.clone(),
            _ => None,
        };
        Self::Custom { from, to }
    }

    /// After a new date in "To". The start is the chosen one, or else the one that is shown.
    pub fn with_to(&self, to: Option<String>, shown_from: String) -> Self {
        let from = match self {
            Self::Custom { from, .. } => from.clone(),
            _ => Some(shown_from),
        };
        Self::Custom { from, to }
    }
}

/// First and last moment of the time before the chosen one, which says what is usual. `None`
/// when nothing can be before it.
pub fn time_before((from, to): (Option<i64>, Option<i64>), now: i64) -> Option<(i64, i64)> {
    let from = from?;
    // An end that is still to come would reach further back than the time that is shown.
    let end = to.map_or(now, |t| t.min(now));
    Some((earlier_from(from, end), from - 1))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
    Neon,
}

impl Theme {
    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::Neon,
            Self::Neon => Self::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "Theme: system",
            Self::Light => "Theme: light",
            Self::Dark => "Theme: dark",
            Self::Neon => "Theme: neon",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tab {
    #[default]
    Overview,
    Jitter,
    Checks,
}

impl Tab {
    pub const ALL: [Self; 3] = [Self::Overview, Self::Jitter, Self::Checks];

    pub fn id(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Jitter => "jitter",
            Self::Checks => "checks",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub range: Range,
    /// Without times: those come from `range`.
    pub filter: Filter,
    pub settings: Settings,
    pub theme: Theme,
    pub tab: Tab,
    pub heat: Phase,
    pub servers: Phase,
    pub color_by: Option<Phase>,
    /// Which server has which colour, so that colours never move.
    pub down_slots: Vec<String>,
    pub up_slots: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            range: Range::default(),
            filter: Filter::default(),
            settings: Settings::default(),
            theme: Theme::default(),
            tab: Tab::default(),
            heat: Phase::Download,
            servers: Phase::Download,
            color_by: None,
            down_slots: Vec::new(),
            up_slots: Vec::new(),
        }
    }
}

impl Prefs {
    /// Anything unreadable gives the defaults.
    pub fn parse(json: Option<&str>) -> Self {
        json.and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Says whether the colours changed: only then there is something to save.
    pub fn set_slots(&mut self, down: Vec<String>, up: Vec<String>) -> bool {
        let changed = self.down_slots != down || self.up_slots != up;
        self.down_slots = down;
        self.up_slots = up;
        changed
    }

    /// What another window stored, if it can be read and differs. Each window keeps its own
    /// view, so that two of them can stand side by side.
    pub fn changed_elsewhere(&self, json: Option<&str>) -> Option<Self> {
        let other: Self = json.and_then(from_json)?;
        let other = Self {
            tab: self.tab,
            ..other
        };
        (other != *self).then_some(other)
    }

    pub fn slots(&self, phase: Phase) -> &[String] {
        match phase {
            Phase::Download => &self.down_slots,
            Phase::Upload => &self.up_slots,
        }
    }
}

/// How many of the filters below "More filters" are set.
pub fn more_filters(f: &Filter) -> usize {
    [
        f.network.is_some(),
        f.wifi_band.is_some(),
        f.access_point.is_some(),
        f.download_server.is_some(),
        f.upload_server.is_some(),
        f.hostname.is_some(),
        f.status.is_some(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
}

/// More colours than this cannot be told apart safely by everyone.
pub const SLOTS: usize = 3;

/// Servers keep their colour. Only the place of a server that is gone, or a free place, goes
/// to the most used server without one.
pub fn assign_slots(before: &[String], counts: &[(String, usize)]) -> Vec<String> {
    let mut waiting: Vec<&(String, usize)> = counts
        .iter()
        .filter(|(name, _)| !before.contains(name))
        .collect();
    waiting.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut waiting = waiting.into_iter().map(|(name, _)| name.clone());
    let known = |name: &String| counts.iter().any(|(n, _)| n == name);
    (0..SLOTS)
        .filter_map(|i| {
            before
                .get(i)
                .filter(|n| known(n))
                .cloned()
                .or_else(|| waiting.next())
        })
        .collect()
}

/// Name of a simple enum value as in the JSON, for the values of form controls.
pub fn name_of<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => name,
        _ => String::new(),
    }
}

pub fn by_name<T: DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(Value::String(name.to_string())).ok()
}

/// A value with several fields, as the value of an input.
pub fn to_json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

pub fn from_json<T: DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_str(text).ok()
}

/// Number from an input. Empty or not above zero means: no value.
pub fn positive(text: &str) -> Option<f64> {
    text.trim()
        .replace(',', ".")
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An open end written as a date far away is the same as no end.
    #[test]
    fn an_end_that_is_still_to_come_does_not_stretch_the_time_before() {
        let (from, now) = (1_000 * DAY, 1_029 * DAY);
        let open = time_before((Some(from), None), now);
        assert_eq!(open, Some((from - 30 * DAY, from - 1)));
        assert_eq!(time_before((Some(from), Some(from + 396 * DAY)), now), open);
        // An end that is over counts as it is.
        let long = (Some(from), Some(from + 90 * DAY));
        let before = Some((from - 90 * DAY, from - 1));
        assert_eq!(time_before(long, from + 200 * DAY), before);
        assert_eq!(time_before((None, Some(now)), now), None);
    }

    #[test]
    fn one_changed_date_leaves_the_other_as_it_was_chosen() {
        let date = |text: &str| Some(text.to_string());
        let custom = |from, to| Range::Custom { from, to };
        let (first, last) = (date("2026-12-01"), date("2026-12-20"));
        // The page has filled in today, and tomorrow that would hide the new checks.
        let open = Range::Week.with_from(first.clone());
        assert_eq!(open, custom(first.clone(), None));
        let both = open.with_to(last.clone(), "2026-12-23".into());
        assert_eq!(both, custom(first.clone(), last.clone()));
        let later = both.with_from(date("2026-12-05"));
        assert_eq!(later, custom(date("2026-12-05"), last.clone()));
        assert_eq!(
            later.with_to(None, String::new()),
            custom(date("2026-12-05"), None)
        );
        // The start that is shown is where the data in sight begins.
        let ended = Range::Week.with_to(last.clone(), "2026-12-23".into());
        assert_eq!(ended, custom(date("2026-12-23"), last));
    }

    /// Rust reads these words as numbers, but no line has such a speed.
    #[test]
    fn an_endless_number_is_no_value() {
        for text in ["inf", "Infinity", "NaN", "1e999", "-inf", "-5"] {
            assert_eq!(positive(text), None, "{text}");
        }
    }
}
