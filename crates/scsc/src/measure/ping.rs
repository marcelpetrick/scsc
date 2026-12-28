// SPDX-License-Identifier: GPL-3.0-or-later
//! Round-trip times with the system `ping`, or with TCP connects where pings are blocked.

use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::maths;
use super::system::{System, spawn};
use super::transfer::Activity;

const INTERVAL: Duration = Duration::from_millis(200);
const REPLY_LIMIT: Duration = Duration::from_secs(2);
const DNS_LIMIT: Duration = Duration::from_secs(5);
/// Give up on TCP after this many failures from the start.
const HOPELESS: usize = 3;

/// One ping of a series. `rtt_ms` is `None` when no reply came.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub t_ms: i64,
    pub rtt_ms: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub median: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub jitter: Option<f64>,
    pub loss_pct: Option<f64>,
}

/// A way to reach a point that is known to answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Probe {
    Icmp(String),
    Tcp(SocketAddr),
}

impl Probe {
    pub fn once(&self, system: &System, limit: Duration) -> Option<f64> {
        match self {
            Probe::Icmp(target) => {
                let text = system.ask("ping", &["-n", "-c", "1", "-W", "2", target], limit)?;
                parse(&text, 1).replies.first().map(|r| r.1)
            }
            Probe::Tcp(address) => connect_ms(*address, limit),
        }
    }
}

/// A series to one point, with all lost pings in it.
pub fn icmp_series(system: &System, target: &str, count: usize, start: Instant) -> Vec<Reply> {
    let offset = start.elapsed();
    let limit = INTERVAL
        .saturating_mul(u32::try_from(count).unwrap_or(u32::MAX))
        .saturating_add(REPLY_LIMIT * 2);
    let args = [
        "-n",
        "-c",
        &count.to_string(),
        "-i",
        "0.2",
        "-W",
        "2",
        target,
    ];
    system
        .ask("ping", &args, limit)
        .map(|text| series(&parse(&text, count), offset))
        .unwrap_or_default()
}

pub fn tcp_series(
    system: &System,
    address: SocketAddr,
    count: usize,
    start: Instant,
) -> Vec<Reply> {
    let mut replies: Vec<Reply> = Vec::new();
    while replies.len() < count && !system.stopped() {
        let begin = Instant::now();
        let t_ms = start.elapsed().as_millis() as i64;
        replies.push(Reply {
            t_ms,
            rtt_ms: connect_ms(address, REPLY_LIMIT),
        });
        if replies.len() >= HOPELESS && answered(&replies) == 0 {
            break;
        }
        system.sleep(INTERVAL.saturating_sub(begin.elapsed()));
    }
    replies
}

pub fn answered(replies: &[Reply]) -> usize {
    replies.iter().filter(|r| r.rtt_ms.is_some()).count()
}

/// Replies that arrived completely while the transfer was running.
pub fn while_active(system: &System, activity: &Activity, probe: &Probe) -> Vec<f64> {
    const PAUSE: Duration = Duration::from_millis(100);
    let mut times = Vec::new();
    if !activity.wait_for_begin(system) {
        return times;
    }
    // The first moments still show an idle line.
    system.sleep(PAUSE / 2);
    while activity.is_running() && !system.stopped() {
        let time = probe.once(system, REPLY_LIMIT);
        if activity.is_running() {
            times.extend(time);
            system.sleep(PAUSE);
        }
    }
    times
}

pub fn stats(replies: &[Reply]) -> Stats {
    let times: Vec<f64> = replies.iter().filter_map(|r| r.rtt_ms).collect();
    // The first packet wakes the wifi from power saving and is often slow.
    let settled = times.get(1..).filter(|t| !t.is_empty()).unwrap_or(&times);
    let lost = replies.len() - times.len();
    Stats {
        median: maths::median(settled),
        min: times.iter().copied().min_by(f64::total_cmp),
        max: times.iter().copied().max_by(f64::total_cmp),
        jitter: maths::mean_step(settled),
        loss_pct: (!replies.is_empty()).then_some(lost as f64 / replies.len() as f64 * 100.0),
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Parsed {
    sent: usize,
    /// Sequence number, from 1, and round trip in milliseconds.
    replies: Vec<(usize, f64)>,
}

/// `count` is how many pings were asked for. Larger numbers in the text are nonsense and ignored.
fn parse(text: &str, count: usize) -> Parsed {
    let mut parsed = Parsed::default();
    for line in text.lines() {
        if let Some(reply) = parse_reply(line).filter(|r| (1..=count).contains(&r.0)) {
            // A duplicate has the same number and comes later.
            if parsed.replies.iter().all(|r| r.0 != reply.0) {
                parsed.replies.push(reply);
            }
        } else if line.contains("% ") && line.contains(',') {
            let first = line.split_whitespace().next();
            parsed.sent = first.and_then(|n| n.parse().ok()).unwrap_or(parsed.sent);
        }
    }
    // Without the summary (ping was stopped) at least the answered ones were sent.
    let highest = parsed.replies.iter().map(|r| r.0).max().unwrap_or(0);
    parsed.sent = parsed.sent.max(highest).min(count);
    parsed
}

fn parse_reply(line: &str) -> Option<(usize, f64)> {
    let number = |keys: &[&str]| -> Option<f64> {
        let word = line
            .split_whitespace()
            .find_map(|w| keys.iter().find_map(|k| w.strip_prefix(k)))?;
        maths::parse(&word.replace(',', ".")).filter(|v| *v >= 0.0)
    };
    // LC_ALL=C gives "time="; a ping that ignores it may translate the word and the comma.
    let time = number(&["time=", "time<", "Zeit=", "Zeit<"])?;
    Some((number(&["icmp_seq=", "seq="])? as usize, time))
}

fn series(parsed: &Parsed, offset: Duration) -> Vec<Reply> {
    (1..=parsed.sent)
        .map(|number| Reply {
            t_ms: offset.as_millis() as i64 + (number as i64 - 1) * INTERVAL.as_millis() as i64,
            rtt_ms: parsed.replies.iter().find(|r| r.0 == number).map(|r| r.1),
        })
        .collect()
}

fn connect_ms(address: SocketAddr, limit: Duration) -> Option<f64> {
    let begin = Instant::now();
    TcpStream::connect_timeout(&address, limit).ok()?;
    Some(begin.elapsed().as_secs_f64() * 1000.0)
}

/// How long it takes to find and reach a server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Setup {
    pub dns_ms: Option<f64>,
    pub tcp_connect_ms: Option<f64>,
    pub ip_version: Option<u32>,
    /// The address that answered, else the first one.
    pub address: Option<SocketAddr>,
}

pub fn setup(system: &System, host: &str, port: u16) -> Setup {
    let begin = Instant::now();
    let addresses = resolve(system, host, port);
    let needed_dns = host.parse::<std::net::IpAddr>().is_err();
    let mut setup = Setup {
        dns_ms: (needed_dns && !addresses.is_empty())
            .then(|| begin.elapsed().as_secs_f64() * 1000.0),
        address: addresses.first().copied(),
        ..Setup::default()
    };
    let reached = addresses
        .iter()
        .take(4)
        .take_while(|_| !system.stopped())
        .find_map(|a| Some((*a, connect_ms(*a, REPLY_LIMIT)?)));
    if let Some((address, time)) = reached {
        setup.address = Some(address);
        setup.tcp_connect_ms = Some(time);
        setup.ip_version = Some(if address.is_ipv4() { 4 } else { 6 });
    }
    setup
}

/// The system resolver cannot be interrupted, so it runs on a separate thread. That thread
/// ends when the resolver gives up.
fn resolve(system: &System, host: &str, port: u16) -> Vec<SocketAddr> {
    if system.stopped() {
        return Vec::new();
    }
    let (sender, receiver) = mpsc::channel();
    let host = host.to_string();
    spawn(move || {
        let found: Vec<_> = (host.as_str(), port)
            .to_socket_addrs()
            .map(Iterator::collect)
            .unwrap_or_default();
        let _ = sender.send(found);
    });
    system.receive(&receiver, DNS_LIMIT).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    static NEVER: AtomicBool = AtomicBool::new(false);

    const WITH_LOSS: &str = "PING 192.0.2.1 (192.0.2.1) 56(84) bytes of data.
64 bytes from 192.0.2.1: icmp_seq=1 ttl=57 time=48.2 ms
64 bytes from 192.0.2.1: icmp_seq=2 ttl=57 time=10 ms
64 bytes from 192.0.2.1: icmp_seq=2 ttl=57 time=11.0 ms (DUP!)
64 bytes from 192.0.2.1: icmp_seq=4 ttl=57 time=12.0 ms

--- 192.0.2.1 ping statistics ---
5 packets transmitted, 3 received, +1 duplicates, 40% packet loss, time 812ms
rtt min/avg/max/mdev = 10.000/23.400/48.200/17.000 ms
";

    fn times(text: &str) -> Vec<Option<f64>> {
        series(&parse(text, 5), Duration::ZERO)
            .iter()
            .map(|r| r.rtt_ms)
            .collect()
    }

    #[test]
    fn lost_pings_stay_visible() {
        assert_eq!(
            times(WITH_LOSS),
            [Some(48.2), Some(10.0), None, Some(12.0), None]
        );
        let replies = series(&parse(WITH_LOSS, 5), Duration::from_millis(30));
        assert_eq!(replies[3].t_ms, 630);
    }

    #[test]
    fn slow_first_reply_is_not_jitter() {
        let stats = stats(&series(&parse(WITH_LOSS, 5), Duration::ZERO));
        assert_eq!(stats.median, Some(11.0));
        assert_eq!(stats.jitter, Some(2.0));
        assert_eq!((stats.min, stats.max), (Some(10.0), Some(48.2)));
        assert_eq!(stats.loss_pct, Some(40.0));
    }

    #[test]
    fn german_text_and_decimal_comma() {
        let text = "64 Bytes von 192.0.2.1: icmp_seq=1 ttl=57 Zeit=12,3 ms\n\n\
            2 Pakete übertragen, 1 empfangen, 50% Paketverlust, Zeit 201ms\n";
        assert_eq!(times(text), [Some(12.3), None]);
    }

    #[test]
    fn nothing_came_back() {
        let text = "From 192.168.0.1 icmp_seq=1 Destination Host Unreachable\n\
            3 packets transmitted, 0 received, +3 errors, 100% packet loss, time 402ms\n";
        assert_eq!(times(text), [None, None, None]);
        let stats = stats(&series(&parse(text, 5), Duration::ZERO));
        assert_eq!(
            stats,
            Stats {
                loss_pct: Some(100.0),
                ..Stats::default()
            }
        );
        assert_eq!(times(""), []);
    }

    #[test]
    fn nonsense_is_ignored() {
        let text = "x: icmp_seq=99999999999999 time=1 ms\nx: icmp_seq=0 time=1 ms\n\
            x: icmp_seq=1 time=inf ms\nx: icmp_seq=2 time=-3 ms\nx: icmp_seq=nan time=3 ms\n\
            99999999999999 packets transmitted, 0 received, 100% packet loss\n";
        assert_eq!(times(text), [None; 5]);
    }

    #[test]
    fn only_the_summary_tells_how_many_were_sent() {
        assert_eq!(times("4 pings are 80% done\n"), []);
        assert_eq!(times("4 sent, 0 received, 100% lost\n"), [None; 4]);
    }

    #[test]
    fn no_pings_means_no_loss_value() {
        assert_eq!(stats(&[]), Stats::default());
    }

    #[test]
    fn stopped_ping_and_ipv6_scope() {
        let text = "64 bytes from fe80::1%wlan0: icmp_seq=2 ttl=64 time=3.5 ms\n";
        assert_eq!(times(text), [None, Some(3.5)]);
    }

    #[test]
    fn tcp_connect_to_a_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let replies = tcp_series(&System::real(&NEVER), address, 2, Instant::now());
        assert_eq!((replies.len(), answered(&replies)), (2, 2));
        let setup = setup(&System::real(&NEVER), "127.0.0.1", address.port());
        assert_eq!(setup.address, Some(address));
        assert_eq!(setup.ip_version, Some(4));
        assert!(setup.tcp_connect_ms.is_some());
        assert_eq!(setup.dns_ms, None, "an address needs no name lookup");
    }

    #[test]
    fn an_ipv6_server_is_version_6() {
        let Ok(listener) = TcpListener::bind("[::1]:0") else {
            return; // This computer has no IPv6.
        };
        let address = listener.local_addr().unwrap();
        let setup = setup(&System::real(&NEVER), "::1", address.port());
        assert_eq!((setup.address, setup.ip_version), (Some(address), Some(6)));
    }

    #[test]
    fn nothing_is_reached_after_a_stop() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = AtomicBool::new(true);
        let system = System::real(&stop);
        assert_eq!(tcp_series(&system, address, 2, Instant::now()), []);
        assert_eq!(
            setup(&system, "127.0.0.1", address.port()),
            Setup::default()
        );
    }

    #[test]
    fn a_name_has_a_lookup_time() {
        // From the hosts file, so nothing leaves the computer.
        let setup = setup(&System::real(&NEVER), "localhost", 1);
        assert!(setup.dns_ms.is_some() && setup.address.is_some());
        assert_eq!((setup.tcp_connect_ms, setup.ip_version), (None, None));
    }

    #[test]
    fn tcp_gives_up_on_a_closed_port() {
        let address = "127.0.0.1:1".parse().unwrap();
        let replies = tcp_series(&System::real(&NEVER), address, 40, Instant::now());
        assert_eq!((replies.len(), answered(&replies)), (HOPELESS, 0));
    }

    #[test]
    fn no_transfer_means_no_loaded_ping() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let probe = Probe::Tcp(listener.local_addr().unwrap());
        let activity = Activity::default();
        activity.end();
        assert!(while_active(&System::real(&NEVER), &activity, &probe).is_empty());
    }

    /// Pings under load; `at_second` runs while the second ping is on its way.
    fn loaded(stop: &AtomicBool, activity: &Activity, at_second: impl Fn() + Sync) -> Vec<f64> {
        let calls = AtomicUsize::new(0);
        let system = System::fake(Path::new("/none"), stop, |_, _| {
            let call = calls.fetch_add(1, Ordering::Relaxed) + 1;
            match call {
                1 => {}
                2 => at_second(),
                // Ends the pings also when nothing else does.
                _ => activity.end(),
            }
            Some(format!(
                "64 bytes from x: icmp_seq=1 ttl=60 time={call} ms\n"
            ))
        });
        activity.begin();
        while_active(&system, activity, &Probe::Icmp("192.0.2.1".into()))
    }

    #[test]
    fn a_reply_after_the_transfer_is_no_loaded_ping() {
        let activity = Activity::default();
        assert_eq!(loaded(&NEVER, &activity, || activity.end()), [1.0]);
    }

    #[test]
    fn loaded_ping_ends_at_a_stop_while_the_transfer_still_runs() {
        let stop = AtomicBool::new(false);
        let activity = Activity::default();
        let times = loaded(&stop, &activity, || stop.store(true, Ordering::Relaxed));
        assert_eq!(times, [1.0, 2.0]);
        assert!(activity.is_running(), "no third ping");
    }

    #[test]
    fn loaded_ping_stops_with_the_transfer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let probe = Probe::Tcp(listener.local_addr().unwrap());
        let system = System::real(&NEVER);
        let activity = Activity::default();
        activity.begin();
        let found = thread::scope(|scope| {
            let pings = scope.spawn(|| while_active(&system, &activity, &probe));
            thread::sleep(Duration::from_millis(400));
            activity.end();
            pings.join().unwrap()
        });
        assert!((1..=5).contains(&found.len()), "{}", found.len());
    }
}
