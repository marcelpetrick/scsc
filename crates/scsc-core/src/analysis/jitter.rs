// SPDX-License-Identifier: GPL-3.0-or-later
//! Where on the way does the jitter start?

use super::{MIN_CHECKS, Settings, median, percentile};
use crate::{Measurement, Outage, Phase, PulseBucket, PulseStats};

/// Loss above this counts as high, in percent.
pub const HIGH_LOSS_PCT: f64 = 2.0;
/// A farther point must be this many times worse than the nearer one to be a new cause.
const CLEARLY: f64 = 1.5;
/// A nearer point this many times worse than the server only answers pings late: the traffic
/// to the server went through it and was fine.
const ANSWERS_LATE: f64 = 1.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Calm,
    HomeNetwork,
    ProviderLine,
    /// Behind the first router of the provider.
    Beyond,
    /// Not at home; the provider's router gave no usable answer.
    ProviderOrBeyond,
    /// Values are missing or there is no clear step.
    Unknown,
}

impl Origin {
    pub const ALL: [Self; 6] = [
        Self::Calm,
        Self::HomeNetwork,
        Self::ProviderLine,
        Self::ProviderOrBeyond,
        Self::Beyond,
        Self::Unknown,
    ];
}

/// The same value measured at the three points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Path {
    pub gateway: Option<f64>,
    pub isp_hop: Option<f64>,
    pub server: Option<f64>,
}

impl Path {
    pub fn jitter(m: &Measurement) -> Self {
        Self {
            gateway: m.gateway_jitter_ms,
            isp_hop: m.isp_hop_jitter_ms,
            server: m.ping_jitter_ms,
        }
    }

    pub fn loss(m: &Measurement) -> Self {
        Self {
            gateway: m.gateway_loss_pct,
            isp_hop: m.isp_hop_loss_pct,
            server: m.packet_loss_pct,
        }
    }

    /// The nearest point that is high and makes up at least half of what arrives at the end.
    pub fn origin(&self, limit: f64) -> Origin {
        let Some(server) = self.server else {
            return Origin::Unknown;
        };
        if server <= limit {
            return Origin::Calm;
        }
        let usable = |v: &f64| *v <= server * ANSWERS_LATE;
        let explains = |v: f64| v > limit && v >= server / 2.0;
        let clearly = |far: f64, near: f64| far >= near * CLEARLY;
        let gateway = self.gateway.filter(usable);
        if gateway.is_some_and(explains) {
            return Origin::HomeNetwork;
        }
        match (gateway, self.isp_hop.filter(usable)) {
            (Some(near), Some(isp)) if explains(isp) && clearly(isp, near) => Origin::ProviderLine,
            (_, Some(isp)) if !explains(isp) && clearly(server, isp) => Origin::Beyond,
            (Some(near), None) if clearly(server, near) => Origin::ProviderOrBeyond,
            _ => Origin::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainOrigin {
    NotEnoughData,
    MostlyCalm,
    From(Origin),
    /// Several origins, none with half of the bad checks.
    Mixed,
}

/// How many checks have which origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginShares {
    counts: [usize; Origin::ALL.len()],
}

impl OriginShares {
    fn collect(origins: impl Iterator<Item = Origin>) -> Self {
        let mut shares = Self::default();
        for origin in origins {
            for (count, o) in shares.counts.iter_mut().zip(Origin::ALL) {
                *count += usize::from(o == origin);
            }
        }
        shares
    }

    pub fn count(&self, origin: Origin) -> usize {
        self.counts
            .iter()
            .zip(Origin::ALL)
            .filter(|(_, o)| *o == origin)
            .map(|(c, _)| c)
            .sum()
    }

    pub fn total(&self) -> usize {
        self.counts.iter().sum()
    }

    pub fn main(&self) -> MainOrigin {
        const CALM_SHARE: f64 = 0.9;
        let calm = self.count(Origin::Calm);
        let known = self.total() - self.count(Origin::Unknown);
        if known < MIN_CHECKS {
            return MainOrigin::NotEnoughData;
        }
        if calm as f64 >= CALM_SHARE * self.total() as f64 {
            return MainOrigin::MostlyCalm;
        }
        let bad = known - calm;
        if bad < MIN_CHECKS {
            return MainOrigin::NotEnoughData;
        }
        Origin::ALL
            .into_iter()
            .filter(|o| !matches!(o, Origin::Calm | Origin::Unknown))
            .find(|o| self.count(*o) * 2 >= bad)
            .map_or(MainOrigin::Mixed, MainOrigin::From)
    }
}

pub fn jitter_origins(checks: &[&Measurement], set: &Settings) -> OriginShares {
    let limit = set.jitter_limit();
    OriginShares::collect(checks.iter().map(|m| Path::jitter(m).origin(limit)))
}

pub fn loss_origins(checks: &[&Measurement]) -> OriginShares {
    OriginShares::collect(checks.iter().map(|m| Path::loss(m).origin(HIGH_LOSS_PCT)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BloatGrade {
    /// Below 30 ms more.
    Good,
    /// Below 60 ms: may be felt in calls and games.
    Fair,
    /// Below 200 ms.
    Poor,
    Bad,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BloatPlace {
    /// Wifi or own router.
    HomeNetwork,
    Line,
    Unknown,
}

/// How much a full line delays other traffic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bufferbloat {
    /// Median of loaded minus idle ping.
    pub added_ms: f64,
    pub grade: BloatGrade,
    pub place: BloatPlace,
}

/// `None` below `MIN_CHECKS` checks with both pings.
pub fn bufferbloat(checks: &[&Measurement], phase: Phase) -> Option<Bufferbloat> {
    let more = |loaded: Option<f64>, idle: Option<f64>| Some((loaded? - idle?).max(0.0));
    let added: Vec<f64> = checks
        .iter()
        .filter_map(|m| {
            let loaded = match phase {
                Phase::Download => m.loaded_ping_ms,
                Phase::Upload => m.loaded_ping_up_ms,
            };
            more(loaded, m.ping_ms)
        })
        .collect();
    if added.len() < MIN_CHECKS {
        return None;
    }
    let at_home = checks
        .iter()
        .filter_map(|m| more(m.gateway_loaded_ping_ms, m.gateway_ping_ms));
    let added_ms = median(added)?;
    let place = match median(at_home) {
        None => BloatPlace::Unknown,
        Some(home) if home * 2.0 >= added_ms => BloatPlace::HomeNetwork,
        Some(_) => BloatPlace::Line,
    };
    let grade = match added_ms {
        v if v < 30.0 => BloatGrade::Good,
        v if v < 60.0 => BloatGrade::Fair,
        v if v < 200.0 => BloatGrade::Poor,
        _ => BloatGrade::Bad,
    };
    Some(Bufferbloat {
        added_ms,
        grade,
        place,
    })
}

/// The every-minute pings as a second source: each group of at least 20 pings counts like one
/// check. Their jitter is how far the slowest 5 % are above the median. With buckets of more
/// than one ping this is a little too high, but at all three points alike.
pub fn pulse_origins(buckets: &[PulseBucket], set: &Settings) -> OriginShares {
    const PINGS: u32 = 20;
    /// Same scatter gives about 1.5 times the value that the difference of neighbours gives.
    const SCALE: f64 = 1.5;
    let mut origins = Vec::new();
    let mut start = 0;
    let mut sent = 0;
    for (i, bucket) in buckets.iter().enumerate() {
        sent += bucket.internet.sent;
        if sent >= PINGS {
            let group = &buckets[start..=i];
            let path = Path {
                gateway: spikes(group.iter().map(|b| &b.gateway)),
                isp_hop: spikes(group.iter().map(|b| &b.isp_hop)),
                server: spikes(group.iter().map(|b| &b.internet)),
            };
            origins.push(path.origin(set.jitter_limit() * SCALE));
            start = i + 1;
            sent = 0;
        }
    }
    OriginShares::collect(origins.into_iter())
}

fn spikes<'a>(stats: impl Iterator<Item = &'a PulseStats> + Clone) -> Option<f64> {
    let mut high: Vec<f64> = stats.clone().filter_map(|s| s.p95_ms).collect();
    high.sort_unstable_by(f64::total_cmp);
    Some(percentile(&high, 0.95)? - median(stats.filter_map(|s| s.median_ms))?)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutageSummary {
    pub count: usize,
    pub total_ms: i64,
    /// Outages where the own router was gone too.
    pub home: usize,
    /// Outages where the own router still answered.
    pub provider: usize,
}

/// One minute is added, because the true limits lie somewhere in the minute before the first
/// and after the last lost ping.
pub fn outage_length_ms(o: &Outage) -> i64 {
    (o.last_lost_ms - o.first_lost_ms).max(0) + 60_000
}

pub fn outage_summary(outages: &[Outage]) -> OutageSummary {
    OutageSummary {
        count: outages.len(),
        total_ms: outages.iter().map(outage_length_ms).sum(),
        home: outages
            .iter()
            .filter(|o| o.gateway_lost == Some(true))
            .count(),
        provider: outages
            .iter()
            .filter(|o| o.gateway_lost == Some(false))
            .count(),
    }
}
