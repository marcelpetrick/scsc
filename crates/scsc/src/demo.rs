// SPDX-License-Identifier: GPL-3.0-or-later

//! Believable random data to try the dashboard without waiting for weeks.
//!
//! Built-in stories that the dashboard should find:
//! - Evenings are slower, and the jitter then starts at the provider's first router.
//! - Wifi far from the access point: weak signal, many repeated frames, jitter at the
//!   own router already. Wifi close to it is fine, ethernet is clean.
//! - Now and then the ping is high only while uploading.
//! - One download server is about 20 % slower. The upload servers are alike.
//! - A few outages, some of the line and some of the home network.
//! - The provider changes after two thirds of the time.

use std::ops::Range;

use jiff::Timestamp;
use jiff::civil::Weekday;
use jiff::tz::TimeZone;
use scsc_core::{
    Computer, ConnType, Measurement, Phase, PingPoint, PingSample, Pulse, PulseReply, Status,
    ThroughputSample,
};

use crate::failed;
use crate::measure::Outcome;
use crate::plan::{Limits, Plan};
use crate::schedule::HOUR;

pub const DAYS: i64 = 60;
pub const SLOW_SERVER: &str = "vultr-fra";
const MINUTE: i64 = 60_000;
const OUTAGES: usize = 8;

pub struct Demo {
    pub checks: Vec<Outcome>,
    pub pulses: Vec<Pulse>,
}

struct Break {
    time: Range<i64>,
    /// The home network was away, not only the line.
    home: bool,
}

/// `DAYS` of data up to `end_ms`. The same seed gives the same data.
pub fn generate(end_ms: i64, zone: &TimeZone, seed: u64) -> Demo {
    let mut rng = fastrand::Rng::with_seed(seed);
    let last_hour = end_ms.div_euclid(HOUR);
    let hours = last_hour - DAYS * 24..last_hour;
    let breaks = breaks(&mut rng, &hours);
    let mut checks = Vec::new();
    let mut pulses = Vec::new();
    for hour in hours.clone() {
        let started = hour * HOUR + rng.i64(MINUTE..58 * MINUTE);
        // An outage hour is only worth showing if the check fell into it.
        let started = breaks
            .iter()
            .find(|b| b.time.start.div_euclid(HOUR) == hour)
            .map_or(started, |b| b.time.start + 2 * MINUTE);
        let new_provider = (hour - hours.start) * 3 > DAYS * 24 * 2;
        let line = Line::new(&mut rng, started, zone, new_provider);
        let broken = breaks.iter().find(|b| b.time.contains(&started));
        let check = line.check(&mut rng, broken);
        let busy = started - 5_000..check.measurement.finished_at_ms;
        for minute in 0..60 {
            let at_ms = hour * HOUR + minute * MINUTE + rng.i64(3_000..57_000);
            if !busy.contains(&at_ms) {
                let broken = breaks.iter().find(|b| b.time.contains(&at_ms));
                pulses.push(line.pulse(&mut rng, at_ms, broken));
            }
        }
        checks.push(check);
    }
    Demo { checks, pulses }
}

/// Outages of 5 to 25 minutes, spread over the whole time, every third one at home.
fn breaks(rng: &mut fastrand::Rng, hours: &Range<i64>) -> Vec<Break> {
    let part = (hours.end - hours.start) / OUTAGES as i64;
    (0..OUTAGES)
        .map(|i| {
            let hour = hours.start + i as i64 * part + rng.i64(1..part - 1);
            let start = hour * HOUR + rng.i64(2..30) * MINUTE;
            Break {
                time: start..start + rng.i64(5..=25) * MINUTE,
                home: i % 3 == 1,
            }
        })
        .collect()
}

/// State of the connection during one hour.
struct Line {
    started_at_ms: i64,
    utc_offset_min: i32,
    evening: bool,
    new_provider: bool,
    ethernet: bool,
    weak_wifi: bool,
    slow_upload_queue: bool,
    busy_computer: bool,
}

/// Round trip = a fixed part plus a random part with this mean. For such values the
/// mean difference of neighbours, our jitter, is the same number.
struct Delay {
    fixed: f64,
    jitter: f64,
}

impl Delay {
    fn sample(&self, rng: &mut fastrand::Rng) -> f64 {
        self.fixed - self.jitter * (1.0 - rng.f64()).ln()
    }
}

impl Line {
    fn new(rng: &mut fastrand::Rng, started: i64, zone: &TimeZone, new_provider: bool) -> Self {
        let local = Timestamp::from_millisecond(started)
            .unwrap_or_default()
            .to_zoned_datetime(zone.clone());
        let weekend = matches!(local.weekday(), Weekday::Saturday | Weekday::Sunday);
        let at_desk = !weekend && (8..17).contains(&local.hour());
        let ethernet = at_desk || rng.f64() < 0.3;
        Self {
            started_at_ms: started,
            utc_offset_min: local.offset().seconds() / 60,
            evening: (19..23).contains(&local.hour()),
            new_provider,
            ethernet,
            weak_wifi: !ethernet && rng.f64() < 0.3,
            slow_upload_queue: rng.f64() < 0.04,
            busy_computer: rng.f64() < 0.05,
        }
    }

    /// Delay of each part of the way: to the router, to the provider, to the server.
    fn delays(&self, rng: &mut fastrand::Rng) -> [Delay; 3] {
        let mut delay = |fixed: Range<f64>, jitter: Range<f64>| Delay {
            fixed: between(rng, fixed),
            jitter: between(rng, jitter),
        };
        let home = if self.ethernet {
            delay(0.3..0.5, 0.03..0.1)
        } else if self.weak_wifi {
            delay(3.0..6.0, 9.0..18.0)
        } else {
            delay(1.2..2.2, 0.4..1.0)
        };
        let provider = if self.evening {
            delay(8.0..12.0, 7.0..14.0)
        } else {
            delay(5.0..7.0, 0.3..0.8)
        };
        [home, provider, delay(3.0..6.0, 0.2..0.5)]
    }

    fn pulse(&self, rng: &mut fastrand::Rng, at_ms: i64, broken: Option<&Break>) -> Pulse {
        let [home, provider, far] = self.delays(rng);
        let gateway = home.sample(rng);
        let spike = if self.evening && rng.f64() < 0.08 {
            between(rng, 40.0..200.0)
        } else {
            0.0
        };
        let isp_hop = gateway + provider.sample(rng) + spike;
        let internet = isp_hop + far.sample(rng);
        // Weak wifi loses a single ping now and then.
        let lost = rng.f64() < if self.weak_wifi { 0.01 } else { 0.001 };
        let reply = |ms, away: bool| match away {
            true => PulseReply::Lost,
            false => PulseReply::Ms(ms),
        };
        Pulse {
            at_ms,
            gateway: reply(gateway, broken.is_some_and(|b| b.home)),
            isp_hop: reply(isp_hop, broken.is_some()),
            internet: reply(internet, broken.is_some() || lost),
            computer: self.computer(at_ms),
        }
    }

    fn check(&self, rng: &mut fastrand::Rng, broken: Option<&Break>) -> Outcome {
        let plan = Plan::random(rng, &Limits::default());
        let mut m = self.environment(rng);
        let pings = self.pings(rng, &mut m, plan.ping_count, broken);
        let mut samples = Vec::new();
        if let Some(b) = broken {
            m.status = Status::Failed;
            m.error = Some("no connection to the internet".into());
            m.finished_at_ms = m.started_at_ms + 20_000;
            if b.home {
                m.isp = None;
                m.asn = None;
                m.country = None;
            }
        } else {
            m.dns_ms = Some(between(rng, 3.0..25.0));
            m.tcp_connect_ms = m.ping_ms.map(|ms| ms + between(rng, 0.5..3.0));
            m.ip_version = Some(if self.new_provider { 6 } else { 4 });
            m.tcp_retrans_pct = Some(match self.weak_wifi {
                true => between(rng, 1.0..4.0),
                false => between(rng, 0.0..0.4),
            });
            self.loaded_pings(rng, &mut m);
            self.download(rng, &mut m, &plan, &mut samples);
            if rng.f64() < 0.015 {
                m.status = Status::Partial;
                m.error = Some("upload: the server closed the connection".into());
            } else {
                self.upload(rng, &mut m, &plan, &mut samples);
            }
            let transfers = m.download_ms.unwrap_or(0) + m.upload_ms.unwrap_or(0);
            m.finished_at_ms = m.started_at_ms + 9_000 + transfers + plan.pause.as_millis() as i64;
        }
        Outcome {
            measurement: m,
            samples,
            pings,
        }
    }

    /// The state of the computer at one moment. It draws from numbers of its own.
    fn computer(&self, at_ms: i64) -> Computer {
        let rng = &mut fastrand::Rng::with_seed(at_ms.unsigned_abs());
        let busy = self.busy_computer;
        let mut pick = |calm, high| between(rng, if busy { high } else { calm });
        Computer {
            cpu_pct: Some(pick(2.0..35.0, 88.0..99.0)),
            mem_used_pct: Some(pick(35.0..60.0, 80.0..97.0)),
            swap_used_mb: Some(pick(0.0..40.0, 900.0..2_400.0) as u32),
            tasks_waiting: Some(pick(0.0..1.2, 3.0..19.0) as u32),
            tasks_blocked: Some(pick(0.0..1.1, 0.0..5.0) as u32),
            cpu_wait_pct: Some(pick(0.0..3.0, 35.0..80.0)),
            mem_wait_pct: Some(pick(0.0..0.2, 4.0..24.0)),
        }
    }

    /// Everything about the computer and its connection; nothing measured yet.
    fn environment(&self, rng: &mut fastrand::Rng) -> Measurement {
        let wifi = !self.ethernet;
        let weak = self.weak_wifi;
        let only_wifi = |v: f64| wifi.then_some(v);
        let (isp, asn) = match self.new_provider {
            true => ("Example Fibre", 64_501),
            false => ("Sample Cable", 64_500),
        };
        let text = |s: &str| Some(s.to_string());
        let computer = self.computer(self.started_at_ms);
        let cpu = match self.busy_computer {
            true => between(rng, 88.0..99.0),
            false => between(rng, 2.0..35.0),
        };
        Measurement {
            utc_offset_min: self.utc_offset_min,
            status: Status::Ok,
            hostname: "demo-laptop".into(),
            os: "Linux (demo data)".into(),
            conn_type: if wifi {
                ConnType::Wifi
            } else {
                ConnType::Ethernet
            },
            interface: text(if wifi { "wlan0" } else { "eth0" }),
            ssid: if wifi { text("Demo Home") } else { None },
            wifi_signal_dbm: only_wifi(if weak {
                between(rng, -84.0..-76.0).round()
            } else {
                between(rng, -62.0..-48.0).round()
            }),
            wifi_freq_mhz: wifi.then_some(if weak { 2_437 } else { 5_180 }),
            wifi_width_mhz: wifi.then_some(if weak { 20 } else { 80 }),
            wifi_ap: if wifi {
                text(if weak { "3c:07" } else { "3c:01" })
            } else {
                None
            },
            wifi_roamed: wifi.then_some(weak && rng.f64() < 0.1),
            wifi_power_save: wifi.then_some(false),
            wifi_retry_pct: only_wifi(if weak {
                between(rng, 18.0..38.0)
            } else {
                between(rng, 1.0..6.0)
            }),
            wifi_channel_busy_pct: only_wifi(if weak {
                between(rng, 40.0..70.0)
            } else {
                between(rng, 8.0..25.0)
            }),
            link_speed_mbps: Some(match (wifi, weak) {
                (false, _) => 1_000.0,
                (_, true) => 65.0,
                (_, false) => 866.7,
            }),
            isp: text(isp),
            asn: Some(asn),
            country: text("DE"),
            interface_errors: Some(0),
            cpu_pct: Some(cpu),
            load1: Some(cpu / 100.0 * 8.0),
            cpu_count: Some(8),
            mem_used_pct: Some(between(rng, 35.0..75.0)),
            swap_used_mb: computer.swap_used_mb,
            tasks_waiting: computer.tasks_waiting,
            tasks_blocked: computer.tasks_blocked,
            cpu_wait_pct: computer.cpu_wait_pct,
            mem_wait_pct: computer.mem_wait_pct,
            background_rx_mbps: Some(between(rng, 0.0..0.8)),
            background_tx_mbps: Some(between(rng, 0.0..0.2)),
            on_battery: Some(wifi && rng.f64() < 0.5),
            under_load: self.busy_computer,
            load_reason: self
                .busy_computer
                .then(|| format!("processor {cpu:.0} % busy")),
            ..failed::blank(self.started_at_ms)
        }
    }

    /// The idle test: all three points at the same time, and the numbers made from it.
    fn pings(
        &self,
        rng: &mut fastrand::Rng,
        m: &mut Measurement,
        count: usize,
        broken: Option<&Break>,
    ) -> Vec<PingSample> {
        let [home, provider, far] = self.delays(rng);
        let loss = if self.weak_wifi { 0.02 } else { 0.0005 };
        let mut points = [const { Vec::new() }; 3];
        for _ in 0..count {
            let gateway = home.sample(rng);
            let isp_hop = gateway + provider.sample(rng);
            let times = [gateway, isp_hop, isp_hop + far.sample(rng)];
            for (i, (point, ms)) in points.iter_mut().zip(times).enumerate() {
                let away = broken.is_some_and(|b| b.home || i > 0);
                point.push((!away && rng.f64() >= loss).then_some(ms));
            }
        }
        m.ping_target = Some("demo server".into());
        let [gateway, isp_hop, server] = points.each_ref().map(|p| Numbers::of(p));
        (m.gateway_ping_ms, m.gateway_jitter_ms) = (gateway.median, gateway.jitter);
        (m.isp_hop_ping_ms, m.isp_hop_jitter_ms) = (isp_hop.median, isp_hop.jitter);
        (m.ping_ms, m.ping_jitter_ms) = (server.median, server.jitter);
        (m.ping_min_ms, m.ping_max_ms) = (server.min, server.max);
        m.gateway_loss_pct = Some(gateway.loss_pct);
        m.isp_hop_loss_pct = Some(isp_hop.loss_pct);
        m.packet_loss_pct = Some(server.loss_pct);
        [PingPoint::Gateway, PingPoint::IspHop, PingPoint::Server]
            .into_iter()
            .zip(points)
            .flat_map(|(point, times)| {
                (0..)
                    .step_by(200)
                    .zip(times)
                    .map(move |(t_ms, rtt_ms)| PingSample {
                        point,
                        t_ms,
                        rtt_ms,
                    })
            })
            .collect()
    }

    fn loaded_pings(&self, rng: &mut fastrand::Rng, m: &mut Measurement) {
        let plus = |ms: Option<f64>, more: f64| ms.map(|ms| ms + more);
        m.gateway_loaded_ping_ms = plus(m.gateway_ping_ms, between(rng, 0.2..3.0));
        m.gateway_loaded_ping_up_ms = plus(m.gateway_ping_ms, between(rng, 0.2..3.0));
        m.loaded_ping_ms = plus(m.ping_ms, between(rng, 4.0..18.0));
        let queue = match self.slow_upload_queue {
            true => 180.0..350.0,
            false => 5.0..20.0,
        };
        m.loaded_ping_up_ms = plus(m.ping_ms, between(rng, queue));
    }

    fn download(
        &self,
        rng: &mut fastrand::Rng,
        m: &mut Measurement,
        plan: &Plan,
        samples: &mut Vec<ThroughputSample>,
    ) {
        let mut speed = if self.new_provider { 230.0 } else { 95.0 } * self.quality();
        if self.weak_wifi {
            speed = speed.min(48.0);
        }
        let server = &plan.download.server.name;
        if server == SLOW_SERVER {
            speed *= 0.8;
        }
        let t = Transferred::new(
            rng,
            Phase::Download,
            speed,
            plan.download.max_bytes,
            samples,
        );
        m.download_mbps = Some(t.mbps);
        m.download_jitter_mbps = Some(t.jitter);
        m.download_bytes = Some(t.bytes);
        m.download_ms = Some(t.ms);
        m.download_server = Some(server.clone());
    }

    fn upload(
        &self,
        rng: &mut fastrand::Rng,
        m: &mut Measurement,
        plan: &Plan,
        samples: &mut Vec<ThroughputSample>,
    ) {
        let speed = if self.new_provider { 48.0 } else { 38.0 };
        let speed = speed * self.quality().sqrt() * if self.weak_wifi { 0.6 } else { 1.0 };
        let t = Transferred::new(rng, Phase::Upload, speed, plan.upload.max_bytes, samples);
        m.upload_mbps = Some(t.mbps);
        m.upload_jitter_mbps = Some(t.jitter);
        m.upload_bytes = Some(t.bytes);
        m.upload_ms = Some(t.ms);
        m.upload_server = Some(plan.upload.server.name.clone());
    }

    /// Part of the full speed that is left.
    fn quality(&self) -> f64 {
        let evening = if self.evening { 0.6 } else { 1.0 };
        let computer = if self.busy_computer { 0.7 } else { 1.0 };
        evening * computer
    }
}

struct Transferred {
    mbps: f64,
    jitter: f64,
    bytes: i64,
    ms: i64,
}

impl Transferred {
    fn new(
        rng: &mut fastrand::Rng,
        phase: Phase,
        speed: f64,
        max_bytes: u64,
        samples: &mut Vec<ThroughputSample>,
    ) -> Self {
        let target = speed * between(rng, 0.92..1.05);
        // One megabit per second is 1000 bit per millisecond.
        let ms = (max_bytes as f64 * 8.0 / (target * 1_000.0)).min(9_000.0) as i64;
        let slice = (ms / 40).max(100);
        let speeds: Vec<f64> = (0..(ms / slice).max(2))
            .map(|_| target * between(rng, 0.88..1.12))
            .collect();
        let mbps = speeds.iter().sum::<f64>() / speeds.len() as f64;
        let spread = speeds.iter().map(|s| (s - mbps).powi(2)).sum::<f64>();
        let times = (1..).map(|i| i * slice);
        samples.extend(times.zip(&speeds).map(|(t_ms, &mbps)| ThroughputSample {
            phase,
            t_ms,
            mbps,
        }));
        Self {
            mbps,
            jitter: (spread / speeds.len() as f64).sqrt(),
            bytes: ((mbps * 1_000.0 / 8.0 * ms as f64) as i64).min(max_bytes as i64),
            ms,
        }
    }
}

struct Numbers {
    median: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
    jitter: Option<f64>,
    loss_pct: f64,
}

impl Numbers {
    fn of(times: &[Option<f64>]) -> Self {
        let answered: Vec<f64> = times.iter().flatten().copied().collect();
        let steps: Vec<f64> = answered.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        let mut sorted = answered.clone();
        sorted.sort_unstable_by(f64::total_cmp);
        let lost = times.len() - answered.len();
        Self {
            median: sorted.get(sorted.len() / 2).copied(),
            min: sorted.first().copied(),
            max: sorted.last().copied(),
            jitter: (!steps.is_empty()).then(|| steps.iter().sum::<f64>() / steps.len() as f64),
            loss_pct: lost as f64 * 100.0 / times.len().max(1) as f64,
        }
    }
}

fn between(rng: &mut fastrand::Rng, range: Range<f64>) -> f64 {
    range.start + rng.f64() * (range.end - range.start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scsc_core::pulse::PulseSummary;

    const END: i64 = 500_000 * HOUR + 1_234_567;

    fn demo() -> Demo {
        generate(END, &TimeZone::UTC, 1)
    }

    /// Mean of a value over the checks that fit.
    fn mean(
        demo: &Demo,
        fits: impl Fn(&Measurement) -> bool,
        value: impl Fn(&Measurement) -> Option<f64>,
    ) -> f64 {
        let all = demo.checks.iter().map(|o| &o.measurement);
        let values: Vec<f64> = all.filter(|m| fits(m)).filter_map(value).collect();
        assert!(values.len() >= 20, "only {} values", values.len());
        values.iter().sum::<f64>() / values.len() as f64
    }

    fn evening(m: &Measurement) -> bool {
        (19..23).contains(&(m.started_at_ms / HOUR % 24))
    }

    #[test]
    fn sixty_days_with_one_check_per_hour_and_the_same_for_the_same_seed() {
        let demo = demo();
        let hours: Vec<i64> = demo
            .checks
            .iter()
            .map(|o| o.measurement.started_at_ms / HOUR)
            .collect();
        assert_eq!(hours, (500_000 - 60 * 24..500_000).collect::<Vec<_>>());
        assert!(demo.pulses.len() > 60 * 24 * 55);
        assert!(demo.pulses.is_sorted_by_key(|p| p.at_ms));
        assert_eq!(generate(END, &TimeZone::UTC, 1).checks, demo.checks);
        assert_ne!(generate(END, &TimeZone::UTC, 2).checks, demo.checks);
        let count = |s| {
            demo.checks
                .iter()
                .filter(|o| o.measurement.status == s)
                .count()
        };
        assert_eq!(count(Status::Failed), OUTAGES);
        assert!(count(Status::Partial) > 5);
        assert!(
            demo.checks
                .iter()
                .filter(|o| o.measurement.under_load)
                .count()
                > 30
        );
        let limits = Limits::default();
        for m in demo.checks.iter().map(|o| &o.measurement) {
            assert!(
                m.download_bytes
                    .is_none_or(|b| b as u64 <= limits.max_down_bytes)
            );
            assert!(
                m.upload_bytes
                    .is_none_or(|b| b as u64 <= limits.max_up_bytes)
            );
        }
    }

    #[test]
    fn causes_can_be_found_in_the_data() {
        let demo = demo();
        let cable = |m: &Measurement| m.conn_type == ConnType::Ethernet;
        let weak = |m: &Measurement| m.wifi_signal_dbm.is_some_and(|s| s < -70.0);
        let good = |m: &Measurement| m.wifi_signal_dbm.is_some_and(|s| s > -70.0);
        // Evening: starts at the provider.
        assert!(mean(&demo, |m| cable(m) && evening(m), |m| m.isp_hop_jitter_ms) > 6.0);
        assert!(mean(&demo, |m| cable(m) && evening(m), |m| m.gateway_jitter_ms) < 0.2);
        // Ethernet during the day: clean everywhere.
        assert!(mean(&demo, |m| cable(m) && !evening(m), |m| m.ping_jitter_ms) < 1.5);
        // Weak wifi: starts at home, with many repeated frames.
        assert!(mean(&demo, weak, |m| m.gateway_jitter_ms) > 7.0);
        assert!(mean(&demo, good, |m| m.gateway_jitter_ms) < 1.5);
        assert!(mean(&demo, weak, |m| m.wifi_retry_pct) > 15.0);
        // A long queue only while uploading.
        let queue = |m: &Measurement| m.loaded_ping_up_ms > Some(170.0);
        assert!(mean(&demo, queue, |m| m.loaded_ping_ms) < 80.0);
    }

    #[test]
    fn one_download_server_is_slower_and_upload_servers_are_alike() {
        let demo = demo();
        let plain =
            |m: &Measurement| m.conn_type == ConnType::Ethernet && !evening(m) && !m.under_load;
        let down = |name: &str| {
            let fits = |m: &Measurement| {
                m.asn == Some(64_500) && plain(m) && m.download_server.as_deref() == Some(name)
            };
            mean(&demo, fits, |m| m.download_mbps)
        };
        let up = |name: &str| {
            let fits = |m: &Measurement| {
                m.asn == Some(64_500) && plain(m) && m.upload_server.as_deref() == Some(name)
            };
            mean(&demo, fits, |m| m.upload_mbps)
        };
        let ratio = |a: f64, b: f64| a / b;
        assert!((0.76..0.84).contains(&ratio(down(SLOW_SERVER), down("cloudflare"))));
        assert!((0.96..1.04).contains(&ratio(down("wtnet"), down("cloudflare"))));
        assert!((0.96..1.04).contains(&ratio(up("wtnet"), up("cloudflare"))));
        assert!((0.96..1.04).contains(&ratio(up("clouvider-fra"), up("cloudflare"))));
    }

    #[test]
    fn watch_sees_both_kinds_of_outages_and_evening_spikes() {
        let demo = demo();
        let (first, last) = (
            demo.pulses[0].at_ms,
            demo.pulses[demo.pulses.len() - 1].at_ms,
        );
        let mut summary = PulseSummary::new(first, last, false);
        demo.pulses.iter().for_each(|p| summary.push(p));
        let outages = summary.finish().outages;
        let long = |home| {
            let fits = |o: &&scsc_core::Outage| o.lost_pings >= 3 && o.gateway_lost == Some(home);
            outages.iter().filter(fits).count()
        };
        assert_eq!((long(true), long(false)), (3, 5));
        let spikes = |evening: bool| {
            let is = |p: &&Pulse| (19..23).contains(&(p.at_ms / HOUR % 24)) == evening;
            let high = |p: &&Pulse| matches!(p.internet, PulseReply::Ms(ms) if ms > 110.0);
            demo.pulses.iter().filter(is).filter(high).count()
        };
        assert!(spikes(true) > 100 && spikes(false) < spikes(true) / 10);
    }
}
