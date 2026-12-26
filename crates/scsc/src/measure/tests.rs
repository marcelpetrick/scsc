// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, net::TcpListener};

use super::testserver::{Mode, TestServer};
use super::*;
use crate::plan::{Server, ServerKind};

static NEVER: AtomicBool = AtomicBool::new(false);

fn transfer(name: &str, host: &str, port: u16, kind: ServerKind, max_bytes: u64) -> Transfer {
    let server = Server {
        name: name.into(),
        host: host.into(),
        port,
        kind,
    };
    Transfer {
        server,
        max_duration: Duration::from_secs(8),
        max_bytes,
        streams: 3,
    }
}

fn plan(download: Transfer, upload: Transfer) -> Plan {
    let pause = Duration::from_millis(10);
    Plan {
        download,
        upload,
        upload_first: true,
        pause,
        ping_count: 4,
        lookup_isp: true,
    }
}

fn local_plan(down: &TestServer, up: &TestServer) -> Plan {
    let sized = ServerKind::DownloadSized {
        url: down.url("/down?bytes={bytes}"),
    };
    let upload = ServerKind::Upload { url: up.url("/up") };
    plan(
        transfer("local down", "127.0.0.1", down.port(), sized, 10_485_760),
        transfer("local up", "127.0.0.1", up.port(), upload, 2_000_000),
    )
}

/// Files of an invented laptop on wifi.
fn laptop(root: &Path) {
    let files = [
        ("etc/os-release", "PRETTY_NAME=\"Test Linux\"\n"),
        ("proc/sys/kernel/hostname", "laptop\n"),
        ("proc/sys/kernel/osrelease", "7.0\n"),
        ("proc/stat", "cpu 1 1 1 1 1 1 1 1\ncpu0 1\ncpu1 1\n"),
        ("proc/loadavg", "3.50 1.00 1.00 1/1 1\n"),
        ("proc/meminfo", "MemTotal: 100 kB\nMemAvailable: 60 kB\n"),
        ("proc/net/snmp", "Tcp: OutSegs RetransSegs\nTcp: 100 1\n"),
        ("sys/class/power_supply/AC/type", "Mains\n"),
        ("sys/class/power_supply/AC/online", "0\n"),
        ("sys/class/net/wlan0/type", "1\n"),
        ("sys/class/net/wlan0/uevent", "DEVTYPE=wlan\n"),
        ("sys/class/net/wlan0/wireless/x", ""),
        ("sys/class/net/wlan0/statistics/rx_bytes", "5\n"),
        ("sys/class/net/wlan0/statistics/tx_bytes", "5\n"),
        ("sys/class/net/wlan0/statistics/rx_errors", "1\n"),
        ("sys/class/net/wlan0/statistics/tx_errors", "2\n"),
        ("sys/class/net/wlan0/statistics/rx_dropped", "3\n"),
        ("sys/class/net/wlan0/statistics/tx_dropped", "4\n"),
        ("sys/class/net/eth0/type", "1\n"),
        ("sys/class/net/eth0/speed", "1000\n"),
        ("sys/class/net/eth0/device/x", ""),
    ];
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

const ROUTER: &str = "192.168.0.1";
const PROVIDER: &str = "203.0.113.9";

/// Tools of the laptop. Wifi counters grow with every call.
fn tools(calls: &AtomicUsize, program: &str, args: &[&str]) -> Option<String> {
    let call = calls.fetch_add(1, Ordering::Relaxed);
    let text = match (program, args) {
        ("ip", _) => format!(r#"[{{"dst":"default","gateway":"{ROUTER}","dev":"wlan0"}}]"#),
        ("iw", [_, _, "link"]) => "Connected to 02:00:5e:00:a1:b2 (on wlan0)\n\tfreq: 5180.0\n\
            \tsignal: -61 dBm\n\ttx bitrate: 866.7 MBit/s\n"
            .into(),
        ("nmcli", _) => "yes:Home\n".into(),
        ("iw", [_, _, "info"]) => "\tchannel 36 (5180 MHz), width: 80 MHz\n".into(),
        ("iw", [_, _, "get", _]) => "Power save: on\n".into(),
        ("iw", [_, _, "station", _]) => {
            format!("tx packets: {}\ntx retries: {}\n", call * 10, call)
        }
        ("iw", [_, _, "survey", _]) => format!(
            "Survey data from wlan0\nfrequency: 5180 MHz [in use]\n\
            channel active time: {} ms\nchannel busy time: {call} ms\n",
            call * 4
        ),
        ("ping", [_, _, _, "-t", ..]) => {
            format!("From {PROVIDER} icmp_seq=1 Time to live exceeded\n")
        }
        ("ping", [.., ROUTER]) => replies("2"),
        ("ping", [.., PROVIDER]) => "4 packets transmitted, 0 received, 100% packet loss\n".into(),
        ("ping", _) => replies("20"),
        _ => return None,
    };
    Some(text)
}

fn replies(time: &str) -> String {
    let line = |n: u32| format!("64 bytes from x: icmp_seq={n} ttl=60 time={time} ms\n");
    format!(
        "{}{}4 packets transmitted, 2 received, 50% packet loss, time 1ms\n",
        line(1),
        line(2)
    )
}

#[test]
fn whole_check_of_a_laptop() {
    let root = tempfile::tempdir().unwrap();
    laptop(root.path());
    let calls = AtomicUsize::new(1);
    let provider = TestServer::start(Mode::Text(
        r#"{"ip":"198.51.100.7","city":"Bonn","country":"DE","org":"AS3209 Vodafone GmbH"}"#,
    ));
    let mut system = System::fake(root.path(), &NEVER, |p, a| tools(&calls, p, a));
    system.lookup_url = provider.url("/json");
    // Slow enough that pings fall into the transfers.
    let (down, up) = (
        TestServer::start(Mode::Slow(150_000)),
        TestServer::start(Mode::LateAnswer(Duration::from_millis(400))),
    );
    let outcome = run_on(&local_plan(&down, &up), &system);
    let m = &outcome.measurement;

    assert_eq!((m.status, m.error.as_deref()), (Status::Ok, None));
    assert_eq!(
        (m.hostname.as_str(), m.os.as_str()),
        ("laptop", "Test Linux (7.0)")
    );
    assert_eq!(
        (m.conn_type, m.interface.as_deref()),
        (ConnType::Wifi, Some("wlan0"))
    );
    assert_eq!(
        (m.ssid.as_deref(), m.wifi_ap.as_deref()),
        (Some("Home"), Some("a1:b2"))
    );
    assert_eq!(
        (m.wifi_signal_dbm, m.link_speed_mbps),
        (Some(-61.0), Some(866.7))
    );
    assert_eq!((m.wifi_freq_mhz, m.wifi_width_mhz), (Some(5180), Some(80)));
    assert_eq!(
        (m.wifi_power_save, m.wifi_roamed),
        (Some(true), Some(false))
    );
    assert_eq!(
        (m.wifi_retry_pct, m.wifi_channel_busy_pct),
        (Some(10.0), Some(25.0))
    );
    assert_eq!(
        (m.isp.as_deref(), m.asn, m.country.as_deref()),
        (Some("Vodafone GmbH"), Some(3209), Some("DE"))
    );
    assert_eq!(
        (m.load1, m.cpu_count, m.mem_used_pct),
        (Some(3.5), Some(2), Some(40.0))
    );
    assert_eq!(
        (m.under_load, m.load_reason.as_deref()),
        (true, Some("load 3.5 on 2 CPUs"))
    );
    assert_eq!(
        (m.on_battery, m.interface_errors, m.tcp_retrans_pct),
        (Some(true), Some(0), None)
    );

    assert_eq!(m.ping_target.as_deref(), Some("127.0.0.1 (icmp)"));
    assert_eq!((m.ping_ms, m.packet_loss_pct), (Some(20.0), Some(50.0)));
    assert_eq!(
        (m.gateway_ping_ms, m.gateway_loss_pct),
        (Some(2.0), Some(50.0))
    );
    assert_eq!(
        (m.isp_hop_ping_ms, m.isp_hop_loss_pct),
        (None, None),
        "silent is not lost"
    );
    assert_eq!(
        (m.loaded_ping_ms, m.loaded_ping_up_ms),
        (Some(20.0), Some(20.0))
    );
    assert_eq!(m.gateway_loaded_ping_ms, Some(2.0));
    assert_eq!((m.dns_ms, m.ip_version), (None, Some(4)));

    assert_eq!(
        (m.download_bytes, m.upload_bytes),
        (Some(10_485_760), Some(2_000_000))
    );
    assert_eq!(m.download_server.as_deref(), Some("local down"));
    assert_eq!(
        outcome.samples.first().map(|s| s.phase),
        Some(Phase::Upload)
    );
    let points: Vec<_> = outcome.pings.iter().map(|p| p.point).collect();
    assert_eq!(
        points,
        [[PingPoint::Gateway; 4], [PingPoint::Server; 4]].concat()
    );

    let shown = format!("{outcome:?}");
    for private in ["198.51.100.7", "Bonn", PROVIDER, ROUTER, "02:00:5e"] {
        assert!(!shown.contains(private), "{private}");
    }
}

/// A cable connection without any tool: no pings, only TCP.
#[test]
fn one_broken_server_gives_a_partial_result() {
    let root = tempfile::tempdir().unwrap();
    laptop(root.path());
    let route = "Iface\neth0 00000000 0100A8C0 0003 0 0 0 00000000\n";
    fs::write(root.path().join("proc/net/route"), route).unwrap();
    let system = System::fake(root.path(), &NEVER, |_, _| None);
    let (good, bad) = (
        TestServer::start(Mode::Normal),
        TestServer::start(Mode::Status(503)),
    );
    let m = run_on(&local_plan(&good, &bad), &system).measurement;
    assert_eq!(
        (m.status, m.error.as_deref()),
        (Status::Partial, Some("upload: HTTP 503"))
    );
    assert_eq!(
        (m.upload_mbps, m.upload_bytes, m.upload_ms),
        (None, None, None)
    );
    assert!(m.download_mbps.is_some());
    assert_eq!(
        (m.conn_type, m.link_speed_mbps),
        (ConnType::Ethernet, Some(1000.0))
    );
    assert_eq!(m.ping_target.as_deref(), Some("127.0.0.1 (tcp)"));
    assert!(m.ping_ms.is_some());
    assert_eq!((m.isp, m.gateway_loss_pct), (None, None));
}

#[test]
fn unreachable_servers_give_a_failed_result() {
    let root = tempfile::tempdir().unwrap();
    laptop(root.path());
    let calls = AtomicUsize::new(0);
    let system = System::fake(root.path(), &NEVER, |p, a| {
        tools(&calls, p, a).filter(|_| p != "ping")
    });
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{closed}/");
    let down = transfer(
        "down",
        "127.0.0.1",
        closed,
        ServerKind::DownloadSized { url: url.clone() },
        1000,
    );
    let up = transfer("up", "127.0.0.1", closed, ServerKind::Upload { url }, 1000);
    let mut plan = plan(down, up);
    let m = run_on(&plan, &system).measurement;
    assert_eq!(m.status, Status::Failed);
    assert_eq!(m.packet_loss_pct, Some(100.0));
    let error = m.error.unwrap();
    assert!(
        error.starts_with("ping: no reply; upload: ") && error.contains("; download: "),
        "{error}"
    );
    // A name with a zero byte is refused before any name lookup leaves the computer.
    plan.download.server.host = "no\0host".into();
    let m = run_on(&plan, &system).measurement;
    assert!(m.error.unwrap().starts_with("ping: host name not found"));
    assert_eq!((m.dns_ms, m.packet_loss_pct), (None, None));
}

#[test]
fn offline_is_failed_with_a_reason() {
    let system = System::fake(Path::new("/none"), &NEVER, |_, _| None);
    let server = TestServer::start(Mode::Normal);
    let outcome = run_on(&local_plan(&server, &server), &system);
    let m = outcome.measurement;
    assert_eq!((m.status, m.conn_type), (Status::Failed, ConnType::None));
    assert_eq!(m.error.as_deref(), Some("offline: no default route"));
    assert_eq!((m.hostname.as_str(), m.os.as_str()), ("unknown", "Linux"));
    assert!(outcome.samples.is_empty() && outcome.pings.is_empty());
    assert!(server.requests().is_empty());
}

/// Uses the real tools of this computer, but the stop comes before any traffic.
#[test]
fn stopped_check_gives_nothing() {
    let server = TestServer::start(Mode::Normal);
    let stop = AtomicBool::new(false);
    let begin = Instant::now();
    let outcome = thread::scope(|scope| {
        let mut plan = local_plan(&server, &server);
        // This test uses the real lookup address and must never reach it.
        plan.lookup_isp = false;
        let stop = &stop;
        let check = scope.spawn(move || run_until(&plan, stop));
        stop.store(true, Ordering::Relaxed);
        check.join().unwrap()
    });
    assert_eq!(outcome, None);
    assert!(begin.elapsed() < Duration::from_secs(2));
    assert!(server.requests().is_empty());
}

/// Small real check. Run it by hand: `cargo test -p scsc real_check -- --ignored --nocapture`.
#[test]
#[ignore = "needs the internet"]
fn real_check() {
    let host = "speed.cloudflare.com";
    let down = ServerKind::DownloadSized {
        url: format!("https://{host}/__down?bytes={{bytes}}"),
    };
    let up = ServerKind::Upload {
        url: format!("https://{host}/__up"),
    };
    let (down, up) = (
        transfer("down", host, 443, down, 4_000_000),
        transfer("up", host, 443, up, 2_000_000),
    );
    let outcome = run(&plan(down, up));
    println!("{outcome:#?}\n{:?}", Pulser::new().ping());
    assert_eq!(outcome.measurement.status, Status::Ok);
}
