// SPDX-License-Identifier: GPL-3.0-or-later
//! Where on the way does the jitter start?

use super::{MIN_CHECKS, Settings, chi_square_tail, mean, median};
use crate::{Measurement, Outage, Phase, PulseJitter};

/// Loss of a single check above this counts as high, in percent. A check sends 30 to 40 pings,
/// so this takes at least four lost ones: one or two say nothing about the place.
pub const HIGH_LOSS_PCT: f64 = 10.0;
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

/// An origin and its share of all measured checks, in percent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub origin: Origin,
    pub pct: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MainOrigin {
    NotEnoughData,
    MostlyCalm,
    /// More than half of all bad checks, and clearly more than any other origin.
    From(Origin),
    /// Two origins that are too close to name one. The more frequent one comes first.
    Between(Place, Place),
    /// At least half of the bad checks do not show where it starts.
    MostlyUnknown,
    /// Several origins, none with more than half of the bad checks.
    Mixed,
}

/// How many checks have which origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginShares {
    counts: [usize; Origin::ALL.len()],
}

impl OriginShares {
    /// Checks without a value for the whole way say nothing and are left out.
    ///
    /// One slow ping makes the jitter of a whole check high. If that hits single pings by
    /// chance, a nearer point is as often high alone as the server is, and then the checks do
    /// not show the place.
    fn collect(paths: impl Iterator<Item = Path>, limit: f64) -> Self {
        let mut shares = Self::default();
        let (mut only_gateway, mut only_isp) = (0, 0);
        for path in paths {
            let origin = path.origin(limit);
            *shares.slot(origin) += 1;
            let alone = |near: Option<f64>| origin == Origin::Calm && near > Some(limit);
            only_gateway += usize::from(alone(path.gateway));
            only_isp += usize::from(alone(path.isp_hop));
        }
        for (origin, alone) in [
            (Origin::ProviderLine, only_gateway),
            (Origin::ProviderOrBeyond, only_gateway),
            (Origin::Beyond, only_isp),
        ] {
            if alone > 0 && !clear_lead(shares.count(origin), alone) {
                let count = std::mem::take(shares.slot(origin));
                *shares.slot(Origin::Unknown) += count;
            }
        }
        shares
    }

    fn slot(&mut self, origin: Origin) -> &mut usize {
        let at = Origin::ALL.iter().position(|o| *o == origin);
        &mut self.counts[at.unwrap_or_default()]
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
        let bad = self.total() - calm;
        if self.total() < MIN_CHECKS {
            return MainOrigin::NotEnoughData;
        }
        if calm as f64 >= CALM_SHARE * self.total() as f64 {
            return MainOrigin::MostlyCalm;
        }
        if bad < MIN_CHECKS {
            return MainOrigin::NotEnoughData;
        }
        if self.count(Origin::Unknown) * 2 >= bad {
            return MainOrigin::MostlyUnknown;
        }
        let mut places: Vec<(Origin, usize)> = Origin::ALL
            .into_iter()
            .filter(|o| !matches!(o, Origin::Calm | Origin::Unknown))
            .map(|o| (o, self.count(o)))
            .collect();
        places.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let [first, second, third] = [places[0], places[1], places[2]];
        if first.1 * 2 > bad && clear_lead(first.1, second.1) {
            return MainOrigin::From(first.0);
        }
        let place = |(origin, count)| Place {
            origin,
            pct: count as f64 * 100.0 / self.total() as f64,
        };
        // "About equally" needs two that are close to each other and ahead of the rest.
        if second.1 * 3 >= first.1 * 2 && clear_lead(second.1, third.1) {
            return MainOrigin::Between(place(first), place(second));
        }
        // One place leads, but the lead may be chance: that is no mixture.
        if first.1 * 2 > bad {
            return MainOrigin::NotEnoughData;
        }
        MainOrigin::Mixed
    }
}

/// With a fair coin a lead of two standard deviations is rare.
fn clear_lead(first: usize, second: usize) -> bool {
    let lead = first.saturating_sub(second);
    lead * lead > 4 * (first + second)
}

pub fn jitter_origins(checks: &[&Measurement], set: &Settings) -> OriginShares {
    let limit = set.jitter_limit();
    let paths = checks.iter().map(|m| Path::jitter(m));
    let measured = paths.filter(|p| p.server.is_some());
    OriginShares::collect(measured, limit)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LossPlace {
    NotEnoughData,
    /// Percent of all pings.
    HardlyAny(f64),
    /// Clearly more than half of the lost pings.
    From(Origin),
    Unclear,
}

/// Where most pings get lost, from the pings of all checks together. The checks do not store
/// how many pings they sent, but it is always 30 to 40, so each check has the same weight.
pub fn loss_place(checks: &[&Measurement]) -> LossPlace {
    /// Less does not disturb anybody, in percent.
    const HARDLY: f64 = 1.0;
    let paths: Vec<(Path, f64)> = checks
        .iter()
        .map(|m| Path::loss(m))
        .filter_map(|p| Some((p, p.server?)))
        .collect();
    let all = mean(paths.iter().map(|(_, server)| *server));
    let Some(all) = all.filter(|_| paths.len() >= MIN_CHECKS) else {
        return LossPlace::NotEnoughData;
    };
    if all < HARDLY {
        return LossPlace::HardlyAny(all);
    }
    // One outage loses many pings, but it is one case.
    if paths.iter().filter(|(_, server)| *server > 0.0).count() < MIN_CHECKS {
        return LossPlace::NotEnoughData;
    }
    // A nearer router that loses more pings than the server only answers seldom.
    let usable = |near: fn(&Path) -> Option<f64>| {
        !clearly_positive(
            paths
                .iter()
                .filter_map(|(p, server)| Some(near(p)? - server * ANSWERS_LATE)),
        )
    };
    let (gateway_answers, isp_answers) = (usable(|p| p.gateway), usable(|p| p.isp_hop));
    // More than half: twice the pings lost there are more than all lost ones. A check that
    // does not know the place counts as lost elsewhere.
    let most = |there: &dyn Fn(&Path, f64) -> Option<f64>| {
        clearly_positive(
            paths
                .iter()
                .map(|(p, server)| 2.0 * there(p, *server).unwrap_or(0.0) - server),
        )
    };
    let place = if gateway_answers && most(&|p, _| p.gateway) {
        Origin::HomeNetwork
    } else if gateway_answers && isp_answers && most(&|p, _| Some(p.isp_hop? - p.gateway?)) {
        Origin::ProviderLine
    } else if isp_answers && most(&|p, server| Some(server - p.isp_hop?)) {
        Origin::Beyond
    } else if gateway_answers
        && (!isp_answers || paths.iter().all(|(p, _)| p.isp_hop.is_none()))
        && most(&|p, server| Some(server - p.gateway?))
    {
        Origin::ProviderOrBeyond
    } else {
        return LossPlace::Unclear;
    };
    LossPlace::From(place)
}

/// Whether the values are above zero by more than chance. Each check is one value, so that a
/// single check with many lost pings proves nothing.
fn clearly_positive(values: impl Iterator<Item = f64>) -> bool {
    const CHANCE: f64 = 0.01;
    let (sum, squares) = values.fold((0.0, 0.0), |(sum, squares), v| (sum + v, squares + v * v));
    sum > 0.0 && chi_square_tail(sum * sum / squares, 1) < CHANCE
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
    /// Too few checks have a ping to the own router, or they do not show this delay.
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

fn bloat_grade(added_ms: f64) -> BloatGrade {
    match added_ms {
        v if v < 30.0 => BloatGrade::Good,
        v if v < 60.0 => BloatGrade::Fair,
        v if v < 200.0 => BloatGrade::Poor,
        _ => BloatGrade::Bad,
    }
}

/// `None` below `MIN_CHECKS` checks with both pings. The place needs as many checks that also
/// have both pings to the own router, and compares only those. They must be most of all checks
/// or have the same grade: else they do not show the delay that the grade is about.
pub fn bufferbloat(checks: &[&Measurement], phase: Phase) -> Option<Bufferbloat> {
    let more = |loaded: Option<f64>, idle: Option<f64>| Some((loaded? - idle?).max(0.0));
    let added = |m: &Measurement| {
        let loaded = match phase {
            Phase::Download => m.loaded_ping_ms,
            Phase::Upload => m.loaded_ping_up_ms,
        };
        more(loaded, m.ping_ms)
    };
    let at_home = |m: &Measurement| {
        let loaded = match phase {
            Phase::Download => m.gateway_loaded_ping_ms,
            Phase::Upload => m.gateway_loaded_ping_up_ms,
        };
        more(loaded, m.gateway_ping_ms)
    };
    let all: Vec<f64> = checks.iter().filter_map(|m| added(m)).collect();
    if all.len() < MIN_CHECKS {
        return None;
    }
    let count = all.len();
    let added_ms = median(all)?;
    let grade = bloat_grade(added_ms);
    let (ways, homes): (Vec<f64>, Vec<f64>) = checks
        .iter()
        .filter_map(|m| Some((added(m)?, at_home(m)?)))
        .unzip();
    let place = match (median(ways), median(homes.iter().copied())) {
        (Some(way), Some(home))
            if homes.len() >= MIN_CHECKS
                && (homes.len() * 2 > count || bloat_grade(way) == grade) =>
        {
            if home * 2.0 >= way {
                BloatPlace::HomeNetwork
            } else {
                BloatPlace::Line
            }
        }
        _ => BloatPlace::Unknown,
    };
    Some(Bufferbloat {
        added_ms,
        grade,
        place,
    })
}

/// The every-minute pings as a second source: each watched hour counts like one check.
pub fn pulse_origins(hours: &[PulseJitter], set: &Settings) -> OriginShares {
    let path = |[gateway, isp_hop, server]: &PulseJitter| Path {
        gateway: *gateway,
        isp_hop: *isp_hop,
        server: *server,
    };
    OriginShares::collect(hours.iter().map(path), set.jitter_limit())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{MONDAY, check, refs};

    fn path(gateway: f64, isp_hop: Option<f64>, server: f64) -> Path {
        Path {
            gateway: Some(gateway),
            isp_hop,
            server: Some(server),
        }
    }

    /// The jitter grows a little at each point, so no point stands out.
    #[test]
    fn jitter_without_a_clear_step_has_no_place() {
        assert_eq!(path(8.0, Some(11.0), 20.0).origin(5.0), Origin::Unknown);
        assert_eq!(path(4.5, None, 6.0).origin(5.0), Origin::Unknown);
    }

    /// A few checks where only the own router was slow to answer do not hide the many that
    /// start at the line. As many of them as of the others do.
    #[test]
    fn a_nearer_point_that_is_rarely_high_alone_changes_nothing() {
        let shares = |alone: usize| {
            let line = vec![path(1.0, Some(10.0), 10.0); 30];
            let only_gateway = vec![path(40.0, Some(1.0), 2.0); alone];
            OriginShares::collect(line.into_iter().chain(only_gateway), 5.0)
        };
        assert_eq!(shares(1).count(Origin::ProviderLine), 30);
        assert_eq!(shares(1).count(Origin::Unknown), 0);
        assert_eq!(
            shares(1).main(),
            MainOrigin::From(Origin::ProviderLine),
            "one check of 31"
        );
        assert_eq!(shares(30).count(Origin::ProviderLine), 0);
        assert_eq!(shares(30).count(Origin::Unknown), 30);
    }

    /// Too many bad checks to call it calm, too few to name a place.
    #[test]
    fn a_few_bad_checks_name_no_place() {
        let main = |bad: usize| {
            let calm = vec![path(1.0, Some(1.0), 1.0); 6];
            let line = vec![path(1.0, Some(10.0), 10.0); bad];
            OriginShares::collect(calm.into_iter().chain(line), 5.0).main()
        };
        assert_eq!(main(4), MainOrigin::NotEnoughData);
        assert_eq!(main(5), MainOrigin::From(Origin::ProviderLine));
    }

    // REQ-010
    /// One place has most of the bad checks, but too few to be sure: then it is wrong that
    /// none stands out.
    #[test]
    fn a_leading_place_with_few_checks_is_not_called_a_mixture() {
        let main = |calm: usize, home: usize, line: usize, unknown: usize| {
            let paths = [
                vec![path(1.0, Some(1.0), 1.0); calm],
                vec![path(9.0, Some(10.0), 10.0); home],
                vec![path(1.0, Some(10.0), 10.0); line],
                vec![path(5.0, Some(5.0), 5.5); unknown],
            ];
            OriginShares::collect(paths.concat().into_iter(), 5.0).main()
        };
        assert_eq!(main(19, 4, 0, 1), MainOrigin::NotEnoughData);
        assert_eq!(main(0, 6, 1, 0), MainOrigin::NotEnoughData);
        assert_eq!(main(0, 4, 2, 2), MainOrigin::Mixed, "only half");
    }

    // REQ-010
    /// The delay comes from the mobile network, whose router never answers. The few checks in
    /// the wifi have no delay, so their router says nothing about it.
    #[test]
    fn the_place_of_a_delay_comes_from_checks_that_have_it() {
        let slower = |added: f64, router: Option<f64>| {
            let mut m = check(MONDAY, None);
            (m.ping_ms, m.loaded_ping_ms) = (Some(20.0), Some(20.0 + added));
            m.gateway_ping_ms = router.map(|_| 2.0);
            m.gateway_loaded_ping_ms = router.map(|more| 2.0 + more);
            m
        };
        let of = |checks: &[Measurement]| {
            let b = bufferbloat(&refs(checks), Phase::Download).unwrap();
            (b.added_ms, b.grade, b.place)
        };
        let mut checks = vec![slower(300.0, None); 30];
        checks.extend(vec![slower(4.0, Some(3.0)); 10]);
        assert_eq!(of(&checks), (300.0, BloatGrade::Bad, BloatPlace::Unknown));
        // Most checks know the place; that their median has another grade does not matter.
        let mut checks = vec![slower(28.0, Some(1.0)); 4];
        checks.extend(vec![slower(40.0, Some(1.0)); 2]);
        checks.extend(vec![slower(100.0, None); 4]);
        assert_eq!(of(&checks), (40.0, BloatGrade::Fair, BloatPlace::Line));
    }

    /// The place when every check lost these percentages.
    fn lost(gateway: f64, isp_hop: Option<f64>, server: f64) -> LossPlace {
        let mut m = check(MONDAY, None);
        m.gateway_loss_pct = Some(gateway);
        m.isp_hop_loss_pct = isp_hop;
        m.packet_loss_pct = Some(server);
        loss_place(&refs(&vec![m; 23]))
    }

    /// The own router answers only every second ping, but passes the traffic on.
    #[test]
    fn a_router_that_seldom_answers_loses_no_pings() {
        assert_eq!(
            lost(50.0, Some(0.0), 5.0),
            LossPlace::From(Origin::Beyond),
            "the router of the provider shows the place"
        );
        assert_eq!(lost(50.0, Some(5.0), 5.0), LossPlace::Unclear);
        assert_eq!(lost(50.0, None, 5.0), LossPlace::Unclear);
    }

    /// Half of the pings get lost at home and half behind it: neither is more than half.
    #[test]
    fn loss_in_equal_parts_names_no_place() {
        assert_eq!(lost(5.0, None, 10.0), LossPlace::Unclear);
        assert_eq!(
            lost(1.0, None, 10.0),
            LossPlace::From(Origin::ProviderOrBeyond)
        );
    }
}
