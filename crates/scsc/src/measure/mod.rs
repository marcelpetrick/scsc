// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs one check, and the every-minute watch between the checks.

mod hop;
mod isp;
mod load;
mod maths;
mod netinfo;
mod ping;
mod pulser;
mod system;
#[cfg(test)]
mod testserver;
mod transfer;
mod wifi;

use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use jiff::{Timestamp, ZonedDateTime};
use scsc_core::{ConnType, Measurement, Phase, PingPoint, PingSample, Status, ThroughputSample};

use crate::plan::{Plan, Server, Transfer};
use netinfo::Connection;
use ping::{Probe, Reply};
use system::{System, gather};
use transfer::{Activity, Failed, Report};

pub use pulser::Pulser;

/// Everything one check produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub measurement: Measurement,
    pub samples: Vec<ThroughputSample>,
    pub pings: Vec<PingSample>,
}

/// Runs the check. Never fails: problems end up in `status` and `error`.
pub fn run(plan: &Plan) -> Outcome {
    let never = AtomicBool::new(false);
    run_on(plan, &System::real(&never))
}

/// Like `run`, but ends within about two seconds after `stop` was set. Then the result is
/// `None`: an unfinished check says nothing and must not be stored.
pub fn run_until(plan: &Plan, stop: &AtomicBool) -> Option<Outcome> {
    let system = System::real(stop);
    let outcome = run_on(plan, &system);
    (!system.stopped()).then_some(outcome)
}

/// After a stop, each step ends at once and the next ones do nothing.
fn run_on(plan: &Plan, system: &System) -> Outcome {
    let awake = Awake::start(system);
    let blank = blank(system);
    let slept = Measurement {
        // Not `None`: that would claim that there was no connection.
        conn_type: ConnType::Other,
        ..blank.clone()
    };
    let outcome = match netinfo::connection(system) {
        Some(connection) => check(plan, system, &connection, blank),
        None => unmeasured(blank, "offline: no default route"),
    };
    if awake.slept(system) {
        // Speed, loss and times can all be wrong then, and nothing tells which of them. The data
        // was used anyway.
        let used = outcome.measurement;
        let slept = Measurement {
            download_bytes: used.download_bytes,
            upload_bytes: used.upload_bytes,
            ..slept
        };
        return unmeasured(slept, "the computer slept during the check");
    }
    outcome
}

/// Notices whether the computer slept. `Instant` rests during a sleep, but the time since the
/// start of the system goes on. Nobody can set either of them, unlike the clock.
struct Awake {
    begin: Instant,
    /// Seconds. `None` when not known; then no sleep is noticed.
    uptime: Option<f64>,
}

impl Awake {
    /// A shorter sleep looks like one slow answer.
    const SHORTEST_SLEEP: f64 = 1.0;

    /// `begin` comes first here and is asked last in `slept`. So a delay in between counts as
    /// time awake, never as a sleep.
    fn start(system: &System) -> Self {
        let begin = Instant::now();
        let uptime = uptime(system);
        Awake { begin, uptime }
    }

    fn slept(&self, system: &System) -> bool {
        let (Some(before), Some(now)) = (self.uptime, uptime(system)) else {
            return false;
        };
        now - before > self.begin.elapsed().as_secs_f64() + Self::SHORTEST_SLEEP
    }
}

fn uptime(system: &System) -> Option<f64> {
    maths::parse(system.read("proc/uptime")?.split_whitespace().next()?)
}

fn unmeasured(blank: Measurement, reason: &str) -> Outcome {
    let measurement = finish(blank, vec![reason.into()]);
    Outcome {
        measurement,
        samples: Vec::new(),
        pings: Vec::new(),
    }
}

fn check(plan: &Plan, system: &System, connection: &Connection, mut m: Measurement) -> Outcome {
    let has_wifi = netinfo::is_wifi(system, &connection.lower);
    let wifi_before = has_wifi.then(|| wifi::snapshot(system, &connection.lower));
    let trouble_before = load::trouble(system, &connection.lower);
    let channel_before = has_wifi
        .then(|| wifi::channel_use(system, &connection.lower))
        .flatten();
    fill_connection(&mut m, system, connection, wifi_before.as_ref());
    fill_load(&mut m, &load::observe(system, &connection.lower));
    if plan.lookup_isp {
        let provider = isp::lookup(system);
        (m.isp, m.asn, m.country) = (provider.isp, provider.asn, provider.country);
    }

    let mut errors = Vec::new();
    let mut idle = idle_test(plan, system, connection, &mut m, &mut errors);
    // Before the transfers, because our own traffic would count as a busy channel.
    let channel_after = has_wifi
        .then(|| wifi::channel_use(system, &connection.lower))
        .flatten();
    m.wifi_channel_busy_pct = wifi::share_pct(channel_before, channel_after);

    let samples = transfers(plan, system, &connection.lower, &idle, &mut m, &mut errors);
    if m.ping_ms.is_none() && !no_speed(&m) {
        // The line works, so the silence is the choice of the server and not a loss.
        m.packet_loss_pct = None;
        idle.samples.retain(|s| s.point != PingPoint::Server);
    }

    if let Some(before) = wifi_before {
        let after = wifi::snapshot(system, &connection.lower);
        m.wifi_roamed = wifi::roamed(&before.link, &after.link);
        m.wifi_retry_pct = wifi::retry_pct(&before, &after);
    }
    let trouble_after = load::trouble(system, &connection.lower);
    m.tcp_retrans_pct = load::tcp_retrans_pct(&trouble_before, &trouble_after);
    m.interface_errors = load::interface_errors(&trouble_before, &trouble_after);
    Outcome {
        measurement: finish(m, errors),
        samples,
        pings: idle.samples,
    }
}

fn no_speed(m: &Measurement) -> bool {
    m.download_mbps.is_none() && m.upload_mbps.is_none()
}

fn fill_connection(
    m: &mut Measurement,
    system: &System,
    connection: &Connection,
    wifi: Option<&wifi::Snapshot>,
) {
    m.conn_type = connection.conn_type;
    m.interface = Some(connection.interface.clone());
    m.vpn_active = connection.vpn_active;
    m.on_battery = load::on_battery(system);
    if let Some(wifi::Snapshot { link, .. }) = wifi {
        m.ssid = link.ssid.clone();
        m.wifi_signal_dbm = link.signal_dbm;
        m.wifi_freq_mhz = link.freq_mhz;
        m.wifi_ap = link.access_point();
        m.link_speed_mbps = link.rate_mbps;
        m.wifi_width_mhz = wifi::width_mhz(system, &connection.lower);
        m.wifi_power_save = wifi::power_save(system, &connection.lower);
    } else if connection.conn_type == ConnType::Ethernet {
        m.link_speed_mbps = netinfo::cable_speed(system, &connection.interface);
    }
}

fn fill_load(m: &mut Measurement, load: &load::Load) {
    let reasons = load::reasons(load);
    m.cpu_pct = load.computer.cpu_pct;
    m.load1 = load.load1;
    m.cpu_count = load.cpu_count;
    m.mem_used_pct = load.computer.mem_used_pct;
    m.swap_used_mb = load.computer.swap_used_mb;
    m.tasks_waiting = load.computer.tasks_waiting;
    m.tasks_blocked = load.computer.tasks_blocked;
    m.cpu_wait_pct = load.computer.cpu_wait_pct;
    m.mem_wait_pct = load.computer.mem_wait_pct;
    m.background_rx_mbps = load.rx_mbps;
    m.background_tx_mbps = load.tx_mbps;
    m.under_load = !reasons.is_empty();
    m.load_reason = join(reasons);
}

/// Results of the idle test that later steps need.
struct Idle {
    samples: Vec<PingSample>,
    /// How to ping under load. Only for points that answered.
    server: Option<Probe>,
    gateway: Option<Probe>,
}

/// The idle test of one server.
struct Far {
    setup: ping::Setup,
    replies: Vec<Reply>,
    /// `None` when it answered nothing.
    probe: Option<Probe>,
}

fn ping_server(system: &System, setup: ping::Setup, count: usize, start: Instant) -> Far {
    let icmp = setup.address.map_or(Vec::new(), |a| {
        ping::icmp_series(system, &a.ip().to_string(), count, start)
    });
    let (replies, probe) = with_tcp_fallback(system, icmp, setup.address, count, start);
    Far {
        setup,
        replies,
        probe,
    }
}

/// Pings own router, provider and server at the same time. When the server is silent, a spare
/// one is tried: one dead server says nothing about the line.
fn idle_test(
    plan: &Plan,
    system: &System,
    connection: &Connection,
    m: &mut Measurement,
    errors: &mut Vec<String>,
) -> Idle {
    let mut server = &plan.download.server;
    let setup = |server: &Server| ping::setup(system, &server.host, server.port);
    let first = setup(server);

    let gateway = connection
        .gateway
        .map(|a| netinfo::ping_target(a, &connection.lower));
    let isp_hop = first
        .address
        .and_then(|a| {
            hop::find(
                system,
                a.ip(),
                gateway.is_some(),
                Duration::from_millis(1500),
            )
        })
        .map(|ip| ip.to_string());

    let start = Instant::now();
    let icmp = |target: Option<String>| match target {
        Some(target) => ping::icmp_series(system, &target, plan.ping_count, start),
        None => Vec::new(),
    };
    let (near, middle, mut far) = thread::scope(|scope| {
        let near = thread::Builder::new().spawn_scoped(scope, || icmp(gateway.clone()));
        let middle = thread::Builder::new().spawn_scoped(scope, || icmp(isp_hop));
        let far = ping_server(system, first, plan.ping_count, start);
        (gather(near), gather(middle), far)
    });
    if far.probe.is_none() {
        let reason = if far.setup.address.is_some() {
            "no reply"
        } else {
            "host name not found"
        };
        let mut text = format!("ping: {}: {reason}", server.name);
        if let Some(spare) = plan.download.spares.first() {
            let second = ping_server(system, setup(spare), plan.ping_count, start);
            if second.probe.is_some() {
                text += &format!(", used {} instead", spare.name);
                (server, far) = (spare, second);
            }
        }
        errors.push(text);
    }
    fill_server_ping(m, server, &far);
    let (far, server_probe) = (far.replies, far.probe);

    // Many routers ignore pings. That is not a loss.
    let answering = |replies: Vec<Reply>| {
        if ping::answered(&replies) > 0 {
            replies
        } else {
            Vec::new()
        }
    };
    let (near, middle) = (answering(near), answering(middle));
    let stats = ping::stats(&near);
    (m.gateway_ping_ms, m.gateway_jitter_ms, m.gateway_loss_pct) =
        (stats.median, stats.jitter, stats.loss_pct);
    let stats = ping::stats(&middle);
    (m.isp_hop_ping_ms, m.isp_hop_jitter_ms, m.isp_hop_loss_pct) =
        (stats.median, stats.jitter, stats.loss_pct);

    let gateway = gateway.filter(|_| !near.is_empty()).map(Probe::Icmp);
    let points = [
        (PingPoint::Gateway, near),
        (PingPoint::IspHop, middle),
        (PingPoint::Server, far),
    ];
    let samples = points.into_iter().flat_map(|(point, replies)| {
        replies.into_iter().map(move |r| PingSample {
            point,
            t_ms: r.t_ms,
            rtt_ms: r.rtt_ms,
        })
    });
    Idle {
        samples: samples.collect(),
        server: server_probe,
        gateway,
    }
}

/// All these values belong to the server that `ping_target` names. It can be another one than
/// the server of the download.
fn fill_server_ping(m: &mut Measurement, server: &Server, far: &Far) {
    let method = if matches!(far.probe, Some(Probe::Tcp(_))) {
        "tcp"
    } else {
        "icmp"
    };
    m.ping_target = Some(format!("{} ({method})", server.host));
    let setup = &far.setup;
    (m.dns_ms, m.tcp_connect_ms, m.ip_version) =
        (setup.dns_ms, setup.tcp_connect_ms, setup.ip_version);
    let stats = ping::stats(&far.replies);
    (m.ping_ms, m.ping_min_ms, m.ping_max_ms) = (stats.median, stats.min, stats.max);
    (m.ping_jitter_ms, m.packet_loss_pct) = (stats.jitter, stats.loss_pct);
}

/// Some networks block pings to the internet. Then the time of a TCP connect has to do.
fn with_tcp_fallback(
    system: &System,
    icmp: Vec<Reply>,
    address: Option<SocketAddr>,
    count: usize,
    start: Instant,
) -> (Vec<Reply>, Option<Probe>) {
    let Some(address) = address else {
        return (icmp, None);
    };
    if ping::answered(&icmp) > 0 {
        return (icmp, Some(Probe::Icmp(address.ip().to_string())));
    }
    let tcp = ping::tcp_series(system, address, count, start);
    if ping::answered(&tcp) > 0 {
        return (tcp, Some(Probe::Tcp(address)));
    }
    (if icmp.is_empty() { tcp } else { icmp }, None)
}

/// Download and upload in the planned order, with pings at the same time.
fn transfers(
    plan: &Plan,
    system: &System,
    interface: &str,
    idle: &Idle,
    m: &mut Measurement,
    errors: &mut Vec<String>,
) -> Vec<ThroughputSample> {
    let mut order = [
        (Phase::Download, &plan.download),
        (Phase::Upload, &plan.upload),
    ];
    if plan.upload_first {
        order.reverse();
    }
    let mut samples = Vec::new();
    for (step, (phase, transfer)) in order.into_iter().enumerate() {
        if step > 0 {
            system.sleep(plan.pause);
        }
        let name = match phase {
            Phase::Download => "download",
            Phase::Upload => "upload",
        };
        let attempt = |t: &Transfer| {
            with_pings(system, idle, |activity| {
                transfer::run(system, interface, t, phase, activity)
            })
        };
        let (result, problem) = with_spare(transfer, attempt);
        errors.extend(problem.map(|p| format!("{name}: {p}")));
        if let Some((server, loaded)) = result {
            fill_transfer(m, phase, server, &loaded);
            samples.extend(loaded.report.samples);
        }
    }
    samples
}

struct Loaded {
    report: Report,
    server_times: Vec<f64>,
    gateway_times: Vec<f64>,
}

/// Smallest share of the data limit that is worth another try.
const MIN_REST: u64 = 4;

/// Tries the planned server and, if it fails, one spare server with the data that is left.
/// The text tells what went wrong, also when the spare one worked.
fn with_spare(
    transfer: &Transfer,
    attempt: impl Fn(&Transfer) -> Result<Loaded, Failed>,
) -> (Option<(&Server, Loaded)>, Option<String>) {
    let failed = match attempt(transfer) {
        Ok(loaded) => return (Some((&transfer.server, loaded)), None),
        Err(failed) => failed,
    };
    let problem = format!("{}: {}", transfer.server.name, failed.reason);
    let left = transfer.max_bytes.saturating_sub(failed.used);
    let enough = left >= transfer.max_bytes / MIN_REST;
    let Some(spare) = transfer.spares.first().filter(|_| enough) else {
        return (None, Some(problem));
    };
    let second = Transfer {
        server: spare.clone(),
        spares: Vec::new(),
        max_bytes: left,
        ..transfer.clone()
    };
    match attempt(&second) {
        Ok(loaded) => (
            Some((spare, loaded)),
            Some(format!("{problem}, used {} instead", spare.name)),
        ),
        Err(failed) => (
            None,
            Some(format!("{problem}, {}: {}", spare.name, failed.reason)),
        ),
    }
}

/// Runs a transfer and pings server and router while it moves data.
fn with_pings(
    system: &System,
    idle: &Idle,
    transfer: impl FnOnce(&Activity) -> Result<Report, Failed>,
) -> Result<Loaded, Failed> {
    let activity = Activity::default();
    thread::scope(|scope| {
        let watch = |probe: &Option<Probe>| match probe {
            Some(probe) => ping::while_active(system, &activity, probe),
            None => Vec::new(),
        };
        let server = thread::Builder::new().spawn_scoped(scope, move || watch(&idle.server));
        let gateway = thread::Builder::new().spawn_scoped(scope, move || watch(&idle.gateway));
        let report = {
            let _end = activity.guard();
            transfer(&activity)
        };
        let (server_times, gateway_times) = (gather(server), gather(gateway));
        Ok(Loaded {
            report: report?,
            server_times,
            gateway_times,
        })
    })
}

fn fill_transfer(m: &mut Measurement, phase: Phase, server: &Server, loaded: &Loaded) {
    let report = &loaded.report;
    let (mbps, jitter) = (Some(report.mbps), report.jitter_mbps);
    let (bytes, ms) = (Some(report.bytes), Some(report.ms));
    let ping = maths::median(&loaded.server_times);
    let router = maths::median(&loaded.gateway_times);
    let server = Some(server.name.clone());
    match phase {
        Phase::Download => {
            (m.download_mbps, m.download_jitter_mbps, m.download_server) = (mbps, jitter, server);
            (m.download_bytes, m.download_ms, m.loaded_ping_ms) = (bytes, ms, ping);
            m.gateway_loaded_ping_ms = router;
        }
        Phase::Upload => {
            (m.upload_mbps, m.upload_jitter_mbps, m.upload_server) = (mbps, jitter, server);
            (m.upload_bytes, m.upload_ms, m.loaded_ping_up_ms) = (bytes, ms, ping);
            m.gateway_loaded_ping_up_ms = router;
        }
    }
}

fn finish(mut m: Measurement, errors: Vec<String>) -> Measurement {
    let values = [m.ping_ms, m.download_mbps, m.upload_mbps];
    m.status = match values.iter().flatten().count() {
        3 => Status::Ok,
        0 => Status::Failed,
        _ => Status::Partial,
    };
    m.error = join(errors);
    m.finished_at_ms = Timestamp::now().as_millisecond();
    m
}

fn join(texts: Vec<String>) -> Option<String> {
    (!texts.is_empty()).then(|| texts.join("; "))
}

/// Agent with a generic name: nothing in our requests points to this program or its user.
fn http_agent(limit: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("Mozilla/5.0")
        .accept_encoding("identity")
        .timeout_global(Some(limit))
        .build()
        .new_agent()
}

fn os_name(os_release: &str, kernel: &str) -> String {
    let name = os_release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map_or("Linux", |v| v.trim_matches(['"', '\'']));
    match kernel.trim() {
        "" => name.to_string(),
        kernel => format!("{name} ({kernel})"),
    }
}

/// A measurement in which nothing is measured yet.
fn blank(system: &System) -> Measurement {
    let read = |path: &str| system.read(path).unwrap_or_default();
    let hostname = read("proc/sys/kernel/hostname").trim().to_string();
    let now = ZonedDateTime::now();
    let started_at_ms = now.timestamp().as_millisecond();
    Measurement {
        id: 0,
        started_at_ms,
        finished_at_ms: started_at_ms,
        utc_offset_min: now.offset().seconds() / 60,
        status: Status::Failed,
        error: None,
        hostname: if hostname.is_empty() {
            "unknown".into()
        } else {
            hostname
        },
        os: os_name(&read("etc/os-release"), &read("proc/sys/kernel/osrelease")),
        conn_type: ConnType::None,
        vpn_active: false,
        under_load: false,
        interface: None,
        ssid: None,
        wifi_signal_dbm: None,
        wifi_freq_mhz: None,
        wifi_width_mhz: None,
        wifi_ap: None,
        wifi_roamed: None,
        wifi_power_save: None,
        wifi_retry_pct: None,
        wifi_channel_busy_pct: None,
        link_speed_mbps: None,
        isp: None,
        asn: None,
        country: None,
        ping_target: None,
        ping_ms: None,
        ping_min_ms: None,
        ping_max_ms: None,
        ping_jitter_ms: None,
        packet_loss_pct: None,
        loaded_ping_ms: None,
        loaded_ping_up_ms: None,
        gateway_ping_ms: None,
        gateway_jitter_ms: None,
        gateway_loss_pct: None,
        gateway_loaded_ping_ms: None,
        gateway_loaded_ping_up_ms: None,
        isp_hop_ping_ms: None,
        isp_hop_jitter_ms: None,
        isp_hop_loss_pct: None,
        dns_ms: None,
        tcp_connect_ms: None,
        ip_version: None,
        tcp_retrans_pct: None,
        interface_errors: None,
        download_mbps: None,
        download_jitter_mbps: None,
        download_bytes: None,
        download_ms: None,
        download_server: None,
        upload_mbps: None,
        upload_jitter_mbps: None,
        upload_bytes: None,
        upload_ms: None,
        upload_server: None,
        cpu_pct: None,
        load1: None,
        cpu_count: None,
        mem_used_pct: None,
        swap_used_mb: None,
        tasks_waiting: None,
        tasks_blocked: None,
        cpu_wait_pct: None,
        mem_wait_pct: None,
        background_rx_mbps: None,
        background_tx_mbps: None,
        on_battery: None,
        load_reason: None,
    }
}

#[cfg(test)]
mod tests;
