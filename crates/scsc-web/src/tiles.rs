// SPDX-License-Identifier: GPL-3.0-or-later
//! The row of key numbers.

use scsc_core::analysis::*;
use scsc_core::{ApiPulses, Measurement};

use crate::format::{duration, number, signed_pct};
use crate::text;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Bad,
    Neutral,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub id: &'static str,
    pub label: &'static str,
    /// Empty text means: no value.
    pub value: String,
    pub unit: &'static str,
    pub note: String,
    pub tone: Tone,
}

struct Kind {
    id: &'static str,
    label: &'static str,
    metric: Metric,
    unit: &'static str,
    more_is_better: bool,
    /// Smaller steps do not matter to a person.
    least: f64,
}

const KINDS: [Kind; 4] = [
    Kind {
        id: "download",
        label: "Download",
        metric: Metric::Download,
        unit: "Mbit/s",
        more_is_better: true,
        least: 0.0,
    },
    Kind {
        id: "upload",
        label: "Upload",
        metric: Metric::Upload,
        unit: "Mbit/s",
        more_is_better: true,
        least: 0.0,
    },
    Kind {
        id: "ping",
        label: "Ping",
        metric: Metric::Ping,
        unit: "ms",
        more_is_better: false,
        least: 1.0,
    },
    Kind {
        id: "jitter",
        label: "Jitter",
        metric: Metric::Jitter,
        unit: "ms",
        more_is_better: false,
        least: 1.0,
    },
];

/// Everything that the tiles are about.
pub struct Shown<'a> {
    pub now: &'a [&'a Measurement],
    /// The checks before the chosen time; `None` when all are shown.
    pub earlier: Option<&'a [&'a Measurement]>,
    /// Download and upload.
    pub speeds: [&'a PhaseSummary; 2],
    pub pulses: Option<&'a ApiPulses>,
    /// Length of the chosen time.
    pub span_ms: i64,
    /// Only some connections are chosen, but the pings belong to all.
    pub picked: bool,
}

/// Median of the chosen time, with the change against the time before. The change is that of
/// the most used connection at similar hours with the same servers, or else moving to another
/// place or a new list of servers would look like one. It has a colour only when it is sizeable
/// and more than chance.
fn median_tile(kind: &Kind, shown: &Shown) -> Tile {
    let values = shown.now.iter().filter_map(|m| kind.metric.of_idle(m));
    let current = Spread::of(values);
    let change = shown
        .earlier
        .and_then(|earlier| change(shown.now, earlier, kind.metric, kind.least));
    let (note, tone) = match (change, shown.earlier) {
        _ if current.is_none() => {
            let busy = |m: &&Measurement| m.under_load && kind.metric.of(m).is_some();
            let note = if shown.now.iter().any(busy) {
                "measured only while the computer was busy, which does not count"
            } else {
                "not measured"
            };
            (note.into(), Tone::Neutral)
        }
        (None, None) => ("median of the whole time".into(), Tone::Neutral),
        (None, Some(_)) if shown.speeds.iter().any(|s| s.unnamed) => (
            "median; not compared, because the provider is not known".into(),
            Tone::Neutral,
        ),
        (None, Some(_)) => (
            "median; too little earlier data on the same connection and server".into(),
            Tone::Neutral,
        ),
        (Some(Change::Same), _) => (
            "median; about as in the time before on the same connection and server".into(),
            Tone::Neutral,
        ),
        (Some(Change::Unclear), _) => (
            "median; varies too much to compare it with the time before".into(),
            Tone::Neutral,
        ),
        (Some(Change::Clear(pct)), _) => {
            let good = (pct > 0.0) == kind.more_is_better;
            let tone = if good { Tone::Good } else { Tone::Bad };
            (
                format!(
                    "median; {} against the time before on the same connection and server",
                    signed_pct(pct)
                ),
                tone,
            )
        }
    };
    Tile {
        id: kind.id,
        label: kind.label,
        value: current.map(|s| number(s.median)).unwrap_or_default(),
        unit: kind.unit,
        note,
        tone,
    }
}

fn slow_tile(speeds: [&PhaseSummary; 2]) -> Tile {
    let pair = |values: [Option<f64>; 2]| {
        let text = |v: Option<f64>| v.map_or("?".to_string(), |p| format!("{p:.0}"));
        let known = values.iter().any(Option::is_some);
        known.then(|| format!("{} / {}", text(values[0]), text(values[1])))
    };
    let value = pair(speeds.map(|s| s.share.percent()));
    let mut note = match (&value, pair(speeds.map(|s| s.usually_slow_pct))) {
        (None, _) => {
            // The direction with more checks knows the better reason.
            let [down, up] = speeds;
            let most = if down.measured >= up.measured {
                down
            } else {
                up
            };
            text::no_share(most)
        }
        (Some(_), None) => "download / upload".into(),
        (Some(_), Some(usual)) => {
            format!("download / upload; at these hours usually {usual} %")
        }
    };
    if speeds.iter().any(|s| s.share.hides_slow()) {
        note.push_str("; the usual scatter may hide more");
    }
    Tile {
        id: "slow",
        label: "Slow checks",
        value: value.unwrap_or_default(),
        unit: "%",
        note,
        tone: Tone::Neutral,
    }
}

fn outage_tile(shown: &Shown) -> Tile {
    /// With less of the time watched, "no outage" is no good news.
    const MOST: f64 = 0.8;
    let (value, note, tone) = match shown.pulses {
        None => (
            String::new(),
            "no answer from the server yet".into(),
            Tone::Neutral,
        ),
        Some(p) if p.watched_ms == 0 => (
            String::new(),
            "not watched in this time".into(),
            Tone::Neutral,
        ),
        Some(p) => {
            // Edges and pauses are rounded, so the watch can seem longer than the time.
            let watched = p.watched_ms.min(shown.span_ms);
            let all = if shown.picked {
                ", all connections"
            } else {
                ""
            };
            let time = format!(
                "in {} watched of {}{all}",
                duration(watched),
                duration(shown.span_ms)
            );
            let sum = outage_summary(&p.outages);
            if sum.count == 0 {
                let most = watched as f64 >= MOST * shown.span_ms as f64;
                let tone = if most { Tone::Good } else { Tone::Neutral };
                ("0".into(), time, tone)
            } else {
                let note = format!(
                    "about {} {time}: {}",
                    duration(sum.total_ms),
                    text::outages(&sum)
                );
                (sum.count.to_string(), note, Tone::Bad)
            }
        }
    };
    Tile {
        id: "outages",
        label: "Outages",
        value,
        unit: "",
        note,
        tone,
    }
}

pub fn tiles(shown: &Shown) -> Vec<Tile> {
    let mut tiles: Vec<Tile> = KINDS.iter().map(|k| median_tile(k, shown)).collect();
    tiles.push(slow_tile(shown.speeds));
    tiles.push(outage_tile(shown));
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::check;
    use scsc_core::Phase;

    // REQ-013
    #[test]
    fn a_tile_without_a_value_says_when_only_a_busy_computer_measured_one() {
        let mut m = check(1, 0, Some(50.0));
        m.under_load = true;
        let now = [&m];
        let of = |phase| summarize(&now, None, phase, &Settings::default());
        let (down, up) = (of(Phase::Download), of(Phase::Upload));
        let list = tiles(&Shown {
            now: &now,
            earlier: None,
            speeds: [&down, &up],
            pulses: None,
            span_ms: 0,
            picked: false,
        });
        assert_eq!(
            (list[0].value.as_str(), list[0].note.as_str()),
            (
                "",
                "measured only while the computer was busy, which does not count"
            )
        );
        assert_eq!(list[1].note, "not measured");
    }

    /// Only one direction was measured: the other one would only say that there is no data.
    #[test]
    fn the_direction_with_more_checks_gives_the_reason() {
        let checks: Vec<Measurement> = (0..6)
            .map(|i| {
                let mut m = check(i, i * 3_600_000, None);
                m.upload_mbps = Some(40.0);
                m.isp = Some("Net".into());
                m
            })
            .collect();
        let all: Vec<&Measurement> = checks.iter().collect();
        let of = |phase| summarize(&all, Some(&[]), phase, &Settings::default());
        let (none, six) = (of(Phase::Download), of(Phase::Upload));
        assert_eq!((none.measured, six.measured), (0, 6));
        for speeds in [[&none, &six], [&six, &none]] {
            let tile = slow_tile(speeds);
            assert_eq!(tile.value, "");
            assert!(
                tile.note.starts_with("too little earlier data"),
                "{}",
                tile.note
            );
        }
    }
}
