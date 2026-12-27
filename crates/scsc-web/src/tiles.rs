// SPDX-License-Identifier: GPL-3.0-or-later
//! The row of key numbers.

use scsc_core::analysis::*;
use scsc_core::{ApiPulses, Measurement, Phase};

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
}

const KINDS: [Kind; 4] = [
    Kind {
        id: "download",
        label: "Download",
        metric: Metric::Download,
        unit: "Mbit/s",
        more_is_better: true,
    },
    Kind {
        id: "upload",
        label: "Upload",
        metric: Metric::Upload,
        unit: "Mbit/s",
        more_is_better: true,
    },
    Kind {
        id: "ping",
        label: "Ping",
        metric: Metric::Ping,
        unit: "ms",
        more_is_better: false,
    },
    Kind {
        id: "jitter",
        label: "Jitter",
        metric: Metric::Jitter,
        unit: "ms",
        more_is_better: false,
    },
];

fn spread(checks: &[&Measurement], metric: Metric) -> Option<Spread> {
    Spread::of(checks.iter().filter_map(|m| metric.of_idle(m)))
}

/// Median of the chosen time, with the change against the same length of time before. The change
/// is that of the most used connection, or else moving to another place would look like one.
fn median_tile(kind: &Kind, now: &[&Measurement], before: &[&Measurement]) -> Tile {
    let current = spread(now, kind.metric);
    let change = like_with_like(now, before, kind.metric)
        .and_then(|pair| change_pct(pair.now.median, pair.before.median));
    let (note, tone) = match change {
        None if current.is_none() => ("not measured".into(), Tone::Neutral),
        None => (
            "median; too little earlier data on the same connection".into(),
            Tone::Neutral,
        ),
        // Single checks scatter, so small changes mean nothing.
        Some(pct) if pct.abs() < 5.0 => (
            "median; as in the time before on the same connection".into(),
            Tone::Neutral,
        ),
        Some(pct) => {
            let good = (pct > 0.0) == kind.more_is_better;
            let tone = if good { Tone::Good } else { Tone::Bad };
            (
                format!(
                    "median; {} against the time before on the same connection",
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

fn slow_tile(shares: [Share; 2], before: [Share; 2]) -> Tile {
    let text = |s: Share| s.percent().map_or("?".to_string(), |p| format!("{p:.0}"));
    let pair = |s: [Share; 2]| format!("{} / {}", text(s[0]), text(s[1]));
    let known = |s: [Share; 2]| s.iter().any(|s| s.percent().is_some());
    let note = match (known(shares), known(before)) {
        (false, _) => "not enough data".into(),
        (true, false) => "download / upload; too little earlier data".into(),
        (true, true) => format!("download / upload; {} % in the time before", pair(before)),
    };
    let value = if known(shares) {
        pair(shares)
    } else {
        String::new()
    };
    Tile {
        id: "slow",
        label: "Slow checks",
        value,
        unit: "%",
        note,
        tone: Tone::Neutral,
    }
}

fn outage_tile(pulses: Option<&ApiPulses>) -> Tile {
    let tile = |value: String, note: String, tone| Tile {
        id: "outages",
        label: "Outages",
        value,
        unit: "",
        note,
        tone,
    };
    match pulses {
        None => tile(
            String::new(),
            "no answer from the server yet".into(),
            Tone::Neutral,
        ),
        Some(p) if p.buckets.is_empty() && p.outages.is_empty() => tile(
            String::new(),
            "no every-minute pings in this time".into(),
            Tone::Neutral,
        ),
        Some(p) => {
            let sum = outage_summary(&p.outages);
            if sum.count == 0 {
                return tile("0".into(), "of two minutes or more".into(), Tone::Good);
            }
            let note = format!(
                "about {} in total: {}",
                duration(sum.total_ms),
                text::outages(&sum)
            );
            tile(sum.count.to_string(), note, Tone::Bad)
        }
    }
}

pub fn tiles(
    now: &[&Measurement],
    before: &[&Measurement],
    pulses: Option<&ApiPulses>,
    set: &Settings,
) -> Vec<Tile> {
    let share = |checks: &[&Measurement], phase| {
        // Both times against the same reference, or else the change would hide itself.
        share_of_slow(checks, phase, &References::of(now, phase, set), set)
    };
    let both =
        |checks: &[&Measurement]| [share(checks, Phase::Download), share(checks, Phase::Upload)];
    let mut tiles: Vec<Tile> = KINDS.iter().map(|k| median_tile(k, now, before)).collect();
    tiles.push(slow_tile(both(now), both(before)));
    tiles.push(outage_tile(pulses));
    tiles
}
