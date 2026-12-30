// SPDX-License-Identifier: GPL-3.0-or-later
//! The every-minute watch: one ping each to the own router, the provider and the internet.

use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use scsc_core::{Computer, Pulse, PulseReply};

use super::Awake;
use super::hop;
use super::load::Meter;
use super::netinfo::{self, INTERNET_V4, INTERNET_V6, Route};
use super::ping::Probe;
use super::system::{System, gather};

/// For the TCP connect where pings are blocked.
const PORT: u16 = 443;
/// Together with `TRACE_LIMIT` below two seconds. A hanging `ip` can add one second.
const PING_LIMIT: Duration = Duration::from_millis(1200);
const TRACE_LIMIT: Duration = Duration::from_millis(600);

const LOOKUP_EVERY: Duration = Duration::from_secs(3600);
/// Without a known provider router, for example after an outage, try again sooner.
const LOOKUP_RETRY: Duration = Duration::from_secs(600);
/// Lost pings in a row after which the provider router may have changed.
const SILENT_PULSES: u32 = 5;

/// Remembers the points between the pings. Their addresses are never stored or printed.
pub struct Pulser {
    internet_v4: SocketAddr,
    /// For networks without IPv4. Otherwise the watch would show one long outage there.
    internet_v6: SocketAddr,
    known: Known,
    /// Since the ping before.
    awake: Option<Awake>,
    meter: Meter,
}

/// Valid until the route changes or is gone, or the computer sleeps. After that it can be in
/// another network, also when the route looks the same: many routers have the same address.
#[derive(Default)]
struct Known {
    route: Option<Route>,
    gateway: Option<Point>,
    isp_hop: Option<Point>,
    looked_up: Option<Instant>,
    /// The internet answered a real ping since the last change of the route.
    icmp_works: bool,
}

/// A router that gets pings.
#[derive(Debug, Clone, PartialEq)]
struct Point {
    address: String,
    /// Has answered at least once. Many routers never do, and that is not a loss.
    answered: bool,
    /// Pings without an answer since the last one.
    silent: u32,
}

impl Point {
    fn new(address: String) -> Self {
        Point {
            address,
            answered: false,
            silent: 0,
        }
    }

    fn record(&mut self, time: Option<f64>) -> PulseReply {
        match time {
            Some(ms) => {
                self.answered = true;
                self.silent = 0;
                PulseReply::Ms(ms)
            }
            None => {
                self.silent = self.silent.saturating_add(1);
                if self.answered {
                    PulseReply::Lost
                } else {
                    PulseReply::NotTried
                }
            }
        }
    }
}

impl Default for Pulser {
    fn default() -> Self {
        Self::new()
    }
}

impl Pulser {
    pub fn new() -> Self {
        Pulser {
            internet_v4: (INTERNET_V4, PORT).into(),
            internet_v6: (INTERNET_V6, PORT).into(),
            known: Known::default(),
            awake: None,
            meter: Meter::default(),
        }
    }

    /// Takes at most about two seconds, or three when the `ip` tool hangs.
    pub fn ping(&mut self) -> Pulse {
        let never = AtomicBool::new(false);
        self.ping_on(&System::real(&never))
    }

    fn ping_on(&mut self, system: &System) -> Pulse {
        let at_ms = Timestamp::now().as_millisecond();
        // First, so that the programs started below are not counted.
        let computer = self.meter.read(system);
        let before = self.awake.replace(Awake::start(system));
        if before.is_some_and(|awake| awake.slept(system)) {
            self.known = Known::default();
        }
        let Some(route) = netinfo::default_route(system) else {
            self.known = Known::default();
            return offline(at_ms, computer);
        };
        let target = if route.ipv6_only {
            self.internet_v6
        } else {
            self.internet_v4
        };
        self.known.refresh(system, route, target);
        let (gateway, isp_hop, internet) = self.known.ask_all(system, target);
        Pulse {
            at_ms,
            gateway: record(&mut self.known.gateway, gateway),
            isp_hop: record(&mut self.known.isp_hop, isp_hop),
            internet: self.known.record_internet(internet),
            computer,
        }
    }
}

impl Known {
    fn refresh(&mut self, system: &System, route: Route, internet: SocketAddr) {
        let changed = self.route.as_ref() != Some(&route);
        if changed {
            *self = Known {
                gateway: route.gateway_target().map(Point::new),
                ..Known::default()
            };
        }
        let age = self.looked_up.map(|at| at.elapsed());
        if lookup_due(age, self.isp_hop.as_ref()) {
            let found = hop::find(system, internet.ip(), route.gateway.is_some(), TRACE_LIMIT);
            self.isp_hop = choose_hop(self.isp_hop.take(), found.map(|a| a.to_string()));
            self.looked_up = Some(Instant::now());
        }
        self.route = Some(route);
    }

    fn ask_all(
        &self,
        system: &System,
        internet: SocketAddr,
    ) -> (Option<f64>, Option<f64>, Internet) {
        let ask = |point: &Option<Point>| {
            Probe::Icmp(point.as_ref()?.address.clone()).once(system, PING_LIMIT)
        };
        thread::scope(|scope| {
            let start = thread::Builder::new;
            let gateway = start().spawn_scoped(scope, || ask(&self.gateway));
            let isp_hop = start().spawn_scoped(scope, || ask(&self.isp_hop));
            let tcp = start().spawn_scoped(scope, || {
                let tcp = Probe::Tcp(internet);
                (!self.icmp_works)
                    .then(|| tcp.once(system, PING_LIMIT))
                    .flatten()
            });
            let icmp = Probe::Icmp(internet.ip().to_string()).once(system, PING_LIMIT);
            (
                gather(gateway),
                gather(isp_hop),
                Internet {
                    icmp,
                    tcp: gather(tcp),
                },
            )
        })
    }

    fn record_internet(&mut self, reply: Internet) -> PulseReply {
        self.icmp_works |= reply.icmp.is_some();
        // A TCP time must not hide a lost ping where pings normally work.
        let tcp = reply.tcp.filter(|_| !self.icmp_works);
        reply.icmp.or(tcp).map_or(PulseReply::Lost, PulseReply::Ms)
    }
}

struct Internet {
    icmp: Option<f64>,
    tcp: Option<f64>,
}

fn offline(at_ms: i64, computer: Computer) -> Pulse {
    Pulse {
        at_ms,
        gateway: PulseReply::NotTried,
        isp_hop: PulseReply::NotTried,
        internet: PulseReply::Lost,
        computer,
    }
}

fn record(point: &mut Option<Point>, time: Option<f64>) -> PulseReply {
    point
        .as_mut()
        .map_or(PulseReply::NotTried, |p| p.record(time))
}

/// `age` is the time since the last lookup on this route.
fn lookup_due(age: Option<Duration>, hop: Option<&Point>) -> bool {
    let Some(age) = age else { return true };
    match hop {
        None => age >= LOOKUP_RETRY,
        Some(hop) => age >= LOOKUP_EVERY || (hop.answered && hop.silent >= SILENT_PULSES),
    }
}

/// Keeps what is known about a router that was found again. During an outage nothing is found;
/// then the old one stays, so that its pings count as lost.
fn choose_hop(old: Option<Point>, found: Option<String>) -> Option<Point> {
    match (old, found) {
        (Some(old), Some(new)) if old.address != new => Some(Point::new(new)),
        (Some(old), _) => Some(Point { silent: 0, ..old }),
        (None, found) => found.map(Point::new),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn point(answered: bool, silent: u32) -> Point {
        Point {
            address: "192.0.2.1".into(),
            answered,
            silent,
        }
    }

    #[test]
    fn silent_from_the_start_is_not_a_loss() {
        let mut hop = Some(point(false, 0));
        assert_eq!(record(&mut hop, None), PulseReply::NotTried);
        assert_eq!(record(&mut hop, Some(9.5)), PulseReply::Ms(9.5));
        assert_eq!(record(&mut hop, None), PulseReply::Lost);
        assert_eq!(record(&mut None, None), PulseReply::NotTried);
    }

    #[test]
    fn when_to_look_again() {
        let minutes = |n: u64| Some(Duration::from_secs(n * 60));
        assert!(lookup_due(None, Some(&point(true, 0))));
        assert!(!lookup_due(minutes(59), Some(&point(true, 4))));
        assert!(lookup_due(minutes(60), Some(&point(true, 0))));
        assert!(lookup_due(minutes(6), Some(&point(true, 5))));
        assert!(
            !lookup_due(minutes(30), Some(&point(false, 30))),
            "never answers: hourly is enough"
        );
        assert!(!lookup_due(minutes(9), None));
        assert!(lookup_due(minutes(10), None));
    }

    #[test]
    fn hop_survives_a_failed_or_equal_lookup() {
        let old = Some(point(true, 5));
        assert_eq!(choose_hop(old.clone(), None), Some(point(true, 0)));
        assert_eq!(
            choose_hop(old.clone(), Some("192.0.2.1".into())),
            Some(point(true, 0))
        );
        assert_eq!(
            choose_hop(old, Some("192.0.2.2".into())),
            Some(Point::new("192.0.2.2".into()))
        );
        assert_eq!(choose_hop(None, None), None);
    }

    #[test]
    fn tcp_counts_only_while_pings_never_worked() {
        let mut pulser = Known::default();
        let reply = |icmp, tcp| Internet { icmp, tcp };
        assert_eq!(
            pulser.record_internet(reply(None, Some(8.0))),
            PulseReply::Ms(8.0)
        );
        assert_eq!(pulser.record_internet(reply(None, None)), PulseReply::Lost);
        assert_eq!(
            pulser.record_internet(reply(Some(7.0), Some(8.0))),
            PulseReply::Ms(7.0)
        );
        assert_eq!(
            pulser.record_internet(reply(None, Some(8.0))),
            PulseReply::Lost
        );
    }

    #[test]
    fn without_a_route_the_internet_is_lost() {
        let pulse = offline(5, Computer::default());
        assert_eq!(
            (pulse.gateway, pulse.isp_hop),
            (PulseReply::NotTried, PulseReply::NotTried)
        );
        assert_eq!((pulse.at_ms, pulse.internet), (5, PulseReply::Lost));
    }

    #[test]
    fn each_ping_tells_how_busy_the_computer_is() {
        let dir = tempfile::tempdir().unwrap();
        let never = AtomicBool::new(false);
        let path = dir.path().join("proc/stat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "cpu0 1\nprocs_running 5\nprocs_blocked 2\n").unwrap();
        for gateway in [None, Some("192.0.2.1")] {
            let system = System::fake(dir.path(), &never, |program, args| {
                answer((gateway, true, true, true), program, args)
            });
            let mut pulser = Pulser {
                internet_v4: "127.0.0.1:1".parse().unwrap(),
                ..Pulser::new()
            };
            let computer = pulser.ping_on(&system).computer;
            assert_eq!(
                (computer.tasks_waiting, computer.tasks_blocked),
                (Some(4), Some(2)),
                "{gateway:?}"
            );
        }
    }

    /// Answers of the invented tools: route, reply of the router, of the provider, of the internet.
    type Answers = (Option<&'static str>, bool, bool, bool);

    fn answer(answers: Answers, program: &str, args: &[&str]) -> Option<String> {
        let (gateway, router, provider, internet) = answers;
        if program == "ip" {
            let route = |gw| format!(r#"[{{"dst":"default","gateway":"{gw}","dev":"wlan0"}}]"#);
            return gateway.filter(|_| !args.contains(&"-6")).map(route);
        }
        if args.contains(&"-t") {
            return Some("From 203.0.113.9 icmp_seq=1 Time to live exceeded\n".into());
        }
        let (time, alive) = match *args.last()? {
            "127.0.0.1" => (9, internet),
            "203.0.113.9" => (5, provider),
            _ => (1, router),
        };
        alive.then(|| format!("64 bytes from x: icmp_seq=1 ttl=60 time={time} ms\n"))
    }

    #[test]
    fn follows_the_network() {
        use PulseReply::{Lost, Ms, NotTried};
        let answers: Mutex<Answers> = Mutex::new((Some("192.168.0.1"), true, false, true));
        let never = AtomicBool::new(false);
        let system = System::fake(Path::new("/none"), &never, |program, args| {
            answer(*answers.lock().unwrap(), program, args)
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut pulser = Pulser {
            internet_v4: listener.local_addr().unwrap(),
            ..Pulser::default()
        };
        let mut ping = |now: Answers| {
            *answers.lock().unwrap() = now;
            let pulse = pulser.ping_on(&system);
            (pulse.gateway, pulse.isp_hop, pulse.internet)
        };
        let home = Some("192.168.0.1");
        assert_eq!(
            ping((home, true, false, true)),
            (Ms(1.0), NotTried, Ms(9.0))
        );
        assert_eq!(ping((home, true, true, true)), (Ms(1.0), Ms(5.0), Ms(9.0)));
        assert_eq!(ping((home, false, false, false)), (Lost, Lost, Lost));
        assert_eq!(
            ping((None, false, false, false)),
            (NotTried, NotTried, Lost)
        );
        // Another network, which blocks pings but not TCP.
        let (gateway, isp_hop, internet) = ping((Some("10.0.0.1"), false, false, false));
        assert_eq!((gateway, isp_hop), (NotTried, NotTried));
        assert!(matches!(internet, Ms(_)));
    }

    /// At home everything answers. The other network has the same address for its router, and
    /// only TCP works in it.
    #[test]
    fn another_network_with_the_same_router_address_is_not_an_outage() {
        use PulseReply::{Lost, Ms, NotTried};
        let home = (Some("192.168.1.1"), true, true, true);
        let elsewhere = (Some("192.168.1.1"), false, false, false);
        let away = (None, false, false, false);
        // What happens in between: seconds asleep, and whether a ping finds no network.
        for (asleep, unplugged) in [(0, false), (120, false), (0, true)] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("proc")).unwrap();
            let uptime = |seconds: u32| {
                let text = format!("{seconds}.25 99.00\n");
                std::fs::write(dir.path().join("proc/uptime"), text).unwrap();
            };
            uptime(1_000);
            let answers: Mutex<Answers> = Mutex::new(home);
            let never = AtomicBool::new(false);
            let system = System::fake(dir.path(), &never, |program, args| {
                answer(*answers.lock().unwrap(), program, args)
            });
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut pulser = Pulser {
                internet_v4: listener.local_addr().unwrap(),
                ..Pulser::default()
            };
            let mut ping = |now: Answers| {
                *answers.lock().unwrap() = now;
                let pulse = pulser.ping_on(&system);
                (pulse.gateway, pulse.isp_hop, pulse.internet)
            };
            assert_eq!(ping(home), (Ms(1.0), Ms(5.0), Ms(9.0)));
            if unplugged {
                assert_eq!(ping(away), (NotTried, NotTried, Lost));
            }
            uptime(1_000 + asleep);
            let found = ping(elsewhere);
            if asleep == 0 && !unplugged {
                // The same network: now they are silent.
                assert_eq!(found, (Lost, Lost, Lost));
            } else {
                assert_eq!((found.0, found.1), (NotTried, NotTried), "{asleep}");
                assert!(matches!(found.2, Ms(_)), "{asleep}: {found:?}");
            }
        }
    }

    #[test]
    fn a_network_with_only_ipv6_is_not_an_outage() {
        let never = AtomicBool::new(false);
        let system = System::fake(Path::new("/none"), &never, |program, args| {
            if program == "ip" {
                let route = r#"[{"dst":"default","gateway":"fe80::1","dev":"wlan0"}]"#;
                return args.contains(&"-6").then(|| route.into());
            }
            let reached = args.last() == Some(&"::1");
            reached.then(|| "64 bytes from ::1: icmp_seq=1 ttl=60 time=7 ms\n".into())
        });
        // Nothing listens on port 1, and nothing leaves the computer.
        let mut pulser = Pulser {
            internet_v4: "127.0.0.1:1".parse().unwrap(),
            internet_v6: "[::1]:1".parse().unwrap(),
            ..Pulser::default()
        };
        assert_eq!(pulser.ping_on(&system).internet, PulseReply::Ms(7.0));
        let real = Pulser::default();
        assert_eq!(real.internet_v6.to_string(), "[2606:4700:4700::1111]:443");
        assert_eq!(real.internet_v4.to_string(), "1.1.1.1:443");
    }

    #[test]
    fn time_limits_stay_below_two_or_three_seconds() {
        // Every question for the route can hang until its limit, one after the other.
        let questions = AtomicU32::new(0);
        let never = AtomicBool::new(false);
        let system = System::fake(Path::new("/none"), &never, |program, _| {
            questions.fetch_add(u32::from(program == "ip"), Ordering::Relaxed);
            None
        });
        assert_eq!(netinfo::default_route(&system), None);
        let route = netinfo::TOOL_LIMIT * questions.load(Ordering::Relaxed);
        let pings = TRACE_LIMIT + PING_LIMIT;
        assert!(pings < Duration::from_secs(2), "{pings:?}");
        assert!(
            route + pings < Duration::from_secs(3),
            "{route:?} {pings:?}"
        );
    }
}
