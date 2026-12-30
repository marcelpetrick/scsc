// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::testserver::{Mode, TestServer};
use super::*;
use crate::plan::{MAX_REQUEST, ServerKind};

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
        spares: Vec::new(),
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

fn upload_to(url: String) -> ServerKind {
    ServerKind::Upload {
        url,
        max_request: MAX_REQUEST,
    }
}

fn local_plan(down: &TestServer, up: &TestServer) -> Plan {
    let sized = ServerKind::DownloadSized {
        url: down.url("/down?bytes={bytes}"),
    };
    let upload = upload_to(up.url("/up"));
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
        (
            "proc/stat",
            "cpu 1 1 1 1 1 1 1 1\ncpu0 1\ncpu1 1\nprocs_running 4\nprocs_blocked 1\n",
        ),
        (
            "proc/pressure/cpu",
            "some avg10=3.50 avg60=4.50 avg300=0.00 total=1\n",
        ),
        (
            "proc/pressure/memory",
            "some avg10=1.25 avg60=2.25 avg300=0.00 total=1\n",
        ),
        ("proc/loadavg", "3.50 1.00 1.00 1/1 1\n"),
        (
            "proc/meminfo",
            "MemTotal: 100 kB\nMemAvailable: 60 kB\nSwapTotal: 2000000 kB\nSwapFree: 1000000 kB\n",
        ),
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
    let outcome = up.while_counted(root.path(), "wlan0", || {
        run_on(&local_plan(&down, &up), &system)
    });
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
        (m.tasks_waiting, m.tasks_blocked, m.swap_used_mb),
        (Some(2), Some(1), Some(1024))
    );
    assert_eq!((m.cpu_wait_pct, m.mem_wait_pct), (Some(3.5), Some(1.25)));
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
    assert_eq!(
        (m.gateway_loaded_ping_ms, m.gateway_loaded_ping_up_ms),
        (Some(2.0), Some(2.0))
    );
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
        (Status::Partial, Some("upload: local up: HTTP 503"))
    );
    assert_eq!(
        (m.upload_mbps, m.upload_bytes, m.upload_ms),
        (None, None, None)
    );
    assert!(m.download_mbps.is_some() && m.upload_server.is_none());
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
    let closed = 1;
    let url = format!("http://127.0.0.1:{closed}/");
    let down = transfer(
        "down",
        "127.0.0.1",
        closed,
        ServerKind::DownloadSized { url: url.clone() },
        1000,
    );
    let up = transfer("up", "127.0.0.1", closed, upload_to(url), 1000);
    let mut plan = plan(down, up);
    let m = run_on(&plan, &system).measurement;
    assert_eq!(m.status, Status::Failed);
    assert_eq!(m.packet_loss_pct, Some(100.0));
    let error = m.error.unwrap();
    assert!(
        error.contains("; download: down: connection refused"),
        "{error}"
    );
    assert!(error.starts_with("ping: down: no reply; upload: up: "));
    // A name with a zero byte is refused before any name lookup leaves the computer.
    plan.download.server.host = "no\0host".into();
    let m = run_on(&plan, &system).measurement;
    assert!(
        m.error
            .unwrap()
            .starts_with("ping: down: host name not found")
    );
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

#[test]
fn a_check_during_which_the_computer_slept_has_failed() {
    let server = TestServer::start(Mode::Normal);
    let mut plan = local_plan(&server, &server);
    plan.lookup_isp = false;
    // Time since the start of the system before and after the pings, and whether that was sleep.
    for (before, after, slept) in [
        (Some("500.10 9.00"), Some("30500.10 9.00"), true),
        (Some("500.10 9.00"), Some("500.90 9.00"), false),
        (Some("500.10 9.00"), None, false),
        (None, Some("30500.10 9.00"), false),
        (Some("500.10 9.00"), Some("strange"), false),
    ] {
        let root = tempfile::tempdir().unwrap();
        laptop(root.path());
        let uptime = |text: Option<&str>| {
            let path = root.path().join("proc/uptime");
            match text {
                Some(text) => fs::write(path, text).unwrap(),
                None => drop(fs::remove_file(path)),
            }
        };
        uptime(before);
        let calls = AtomicUsize::new(0);
        let system = System::fake(root.path(), &NEVER, |program, args| {
            if program == "ping" {
                uptime(after);
            }
            tools(&calls, program, args)
        });
        let outcome = run_on(&plan, &system);
        let m = outcome.measurement;
        assert_eq!(m.status == Status::Failed, slept, "{before:?} {after:?}");
        if !slept {
            assert!(m.download_mbps.is_some() && m.ping_ms.is_some());
            continue;
        }
        let reason = "the computer slept during the check";
        assert_eq!(m.error.as_deref(), Some(reason));
        assert_eq!(
            (m.hostname.as_str(), m.conn_type),
            ("laptop", ConnType::Other)
        );
        assert!(m.finished_at_ms >= m.started_at_ms);
        // Nothing is known, and nothing is zero.
        assert_eq!((m.ping_ms, m.packet_loss_pct), (None, None));
        assert_eq!((m.download_mbps, m.upload_mbps), (None, None));
        assert!(outcome.samples.is_empty() && outcome.pings.is_empty());
        // The transfers still count for the used data.
        assert!(m.download_bytes.is_some() && m.upload_bytes.is_some());
    }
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
    let up = upload_to(format!("https://{host}/__up"));
    let (down, up) = (
        transfer("down", host, 443, down, 4_000_000),
        transfer("up", host, 443, up, 2_000_000),
    );
    let outcome = run(&plan(down, up));
    println!("{outcome:#?}\n{:?}", Pulser::new().ping());
    assert_eq!(outcome.measurement.status, Status::Ok);
}

fn spare_of(kind: ServerKind, port: u16) -> Vec<Server> {
    let server = |name: &str| Server {
        name: name.into(),
        host: "127.0.0.1".into(),
        port,
        kind: kind.clone(),
    };
    vec![server("spare"), server("never used")]
}

fn cable(root: &Path) {
    laptop(root);
    let route = "Iface\neth0 00000000 0100A8C0 0003 0 0 0 00000000\n";
    fs::write(root.join("proc/net/route"), route).unwrap();
}

#[test]
fn a_spare_server_saves_the_check() {
    let root = tempfile::tempdir().unwrap();
    cable(root.path());
    let system = System::fake(root.path(), &NEVER, |_, _| None);
    let good = TestServer::start(Mode::Normal);
    let bad = TestServer::start(Mode::StatusAfter(1, 429));
    let mut plan = local_plan(&bad, &bad);
    // One server cannot be reached, the other one refuses two of three requests.
    plan.upload.server.kind = upload_to("http://127.0.0.1:1/up".into());
    plan.lookup_isp = false;
    plan.download.max_bytes = 6_000_000;
    let url = good.url("/down?bytes={bytes}");
    plan.download.spares = spare_of(ServerKind::DownloadSized { url }, good.port());
    plan.upload.spares = spare_of(upload_to(good.url("/up")), good.port());
    let m = run_on(&plan, &system).measurement;
    assert_eq!(m.status, Status::Ok);
    assert_eq!(
        m.error.as_deref(),
        Some(
            "upload: local up: connection refused, used spare instead; \
             download: local down: HTTP 429, used spare instead"
        )
    );
    let spare = Some("spare");
    assert_eq!(
        (m.download_server.as_deref(), m.upload_server.as_deref()),
        (spare, spare)
    );
    // The limit holds for both servers together.
    assert!(good.sent() + bad.sent() <= 6_000_000);
    assert!(good.received() + bad.received() <= 2_000_000);
    assert_eq!(m.download_bytes, Some(good.sent() as i64));
}

#[test]
fn a_spare_server_is_tried_when_all_six_streams_are_refused() {
    let root = tempfile::tempdir().unwrap();
    cable(root.path());
    let system = System::fake(root.path(), &NEVER, |_, _| None);
    let good = TestServer::start(Mode::Normal);
    let bad = TestServer::start(Mode::LateRefusal(6, Duration::from_millis(150), 429));
    let mut plan = local_plan(&bad, &good);
    plan.lookup_isp = false;
    plan.download.streams = 6;
    let url = good.url("/down?bytes={bytes}");
    plan.download.spares = spare_of(ServerKind::DownloadSized { url }, good.port());
    let m = run_on(&plan, &system).measurement;
    assert_eq!(
        (m.status, m.error.as_deref()),
        (
            Status::Ok,
            Some("download: local down: HTTP 429, used spare instead")
        )
    );
    assert_eq!(m.download_bytes, Some(10_485_760));
}

#[test]
fn spare_servers_have_limits() {
    let server = TestServer::start(Mode::Normal);
    let mut transfer = local_plan(&server, &server).download;
    let kind = transfer.server.kind.clone();
    transfer.spares = spare_of(kind, server.port());
    let calls = AtomicUsize::new(0);
    let fail_with = |used| {
        calls.store(0, Ordering::Relaxed);
        let (result, problem) = with_spare(&transfer, |t| {
            calls.fetch_add(1, Ordering::Relaxed);
            let reason = format!("{} broke", t.max_bytes);
            Err(Failed { reason, used })
        });
        assert!(result.is_none());
        (calls.load(Ordering::Relaxed), problem.unwrap())
    };
    let both = "local down: 10485760 broke, spare: 10000000 broke";
    assert_eq!(fail_with(485_760), (2, both.into()), "one spare, not two");
    let one = "local down: 10485760 broke";
    assert_eq!(
        fail_with(9_000_000),
        (1, one.into()),
        "too little data left"
    );
}

#[test]
fn a_silent_server_is_not_a_loss_of_the_line() {
    let root = tempfile::tempdir().unwrap();
    laptop(root.path());
    let calls = AtomicUsize::new(1);
    // Everything but the test servers answers pings.
    let system = System::fake(root.path(), &NEVER, |p, a| {
        tools(&calls, p, a).filter(|_| p != "ping" || a.last() == Some(&ROUTER))
    });
    let good = TestServer::start(Mode::Normal);
    let mut plan = local_plan(&good, &good);
    plan.lookup_isp = false;
    plan.download.server.port = 1;

    // The transfers show that the line works, but no spare server is there to ping.
    let outcome = run_on(&plan, &system);
    let m = outcome.measurement;
    assert_eq!((m.status, m.packet_loss_pct), (Status::Partial, None));
    assert_eq!(m.error.as_deref(), Some("ping: local down: no reply"));
    assert!(outcome.pings.iter().all(|p| p.point == PingPoint::Gateway));

    plan.download.spares = spare_of(plan.download.server.kind.clone(), good.port());
    plan.download.spares[0].host = "localhost".into();
    let m = run_on(&plan, &system).measurement;
    assert_eq!((m.status, m.packet_loss_pct), (Status::Ok, Some(0.0)));
    assert_eq!(
        m.error.as_deref(),
        Some("ping: local down: no reply, used spare instead")
    );
    // Lookup, connect and ping belong to the same server.
    assert_eq!(m.ping_target.as_deref(), Some("localhost (tcp)"));
    assert!(m.dns_ms.is_some() && m.tcp_connect_ms.is_some());
    assert_eq!(m.gateway_ping_ms, Some(2.0));
}

#[test]
fn a_silent_spare_server_is_not_named_as_used() {
    let root = tempfile::tempdir().unwrap();
    cable(root.path());
    let system = System::fake(root.path(), &NEVER, |_, _| None);
    let server = TestServer::start(Mode::Normal);
    let mut plan = local_plan(&server, &server);
    let closed = 1;
    plan.download.server.port = closed;
    plan.download.spares = spare_of(plan.download.server.kind.clone(), closed);
    plan.download.spares[0].host = "localhost".into();
    let connection = netinfo::connection(&system).unwrap();
    let (mut m, mut errors) = (blank(&system), Vec::new());
    let idle = idle_test(&plan, &system, &connection, &mut m, &mut errors);
    assert_eq!(errors, ["ping: local down: no reply"]);
    assert_eq!(idle.server, None);
    // The values stay those of the planned server.
    assert_eq!(m.ping_target.as_deref(), Some("127.0.0.1 (icmp)"));
    assert_eq!((m.dns_ms, m.packet_loss_pct), (None, Some(100.0)));
}

#[test]
fn lost_pings_stay_when_tcp_is_silent_too() {
    let system = System::fake(Path::new("/none"), &NEVER, |_, _| None);
    let lost: Vec<Reply> = (0..5)
        .map(|n| Reply {
            t_ms: n * 200,
            rtt_ms: None,
        })
        .collect();
    let closed = Some("127.0.0.1:1".parse().unwrap());
    let fallback = |icmp| with_tcp_fallback(&system, icmp, closed, 5, Instant::now());
    assert_eq!(fallback(lost.clone()), (lost, None));
    // Without the ping tool only the TCP connects show the loss.
    let (tcp, probe) = fallback(Vec::new());
    assert_eq!((ping::stats(&tcp).loss_pct, probe), (Some(100.0), None));
}

#[test]
fn the_speed_of_a_tunnel_is_not_the_speed_of_the_link() {
    let root = tempfile::tempdir().unwrap();
    laptop(root.path());
    // The kernel invents a speed for a tunnel.
    fs::create_dir_all(root.path().join("sys/class/net/tun0")).unwrap();
    fs::write(root.path().join("sys/class/net/tun0/speed"), "10\n").unwrap();
    let system = System::fake(root.path(), &NEVER, |_, _| None);
    let speed = |conn_type, interface: &str| {
        let connection = Connection {
            conn_type,
            interface: interface.into(),
            lower: "eth0".into(),
            gateway: None,
            vpn_active: conn_type == ConnType::Vpn,
        };
        let mut m = blank(&system);
        fill_connection(&mut m, &system, &connection, None);
        assert_eq!(m.interface.as_deref(), Some(interface));
        m.link_speed_mbps
    };
    assert_eq!(speed(ConnType::Vpn, "tun0"), None);
    assert_eq!(speed(ConnType::Ethernet, "eth0"), Some(1000.0));
}

#[test]
fn the_plan_decides_which_transfer_is_first() {
    let system = System::fake(Path::new("/none"), &NEVER, |_, _| None);
    let refusing = TestServer::start(Mode::Status(503));
    let mut plan = local_plan(&refusing, &refusing);
    let idle = Idle {
        samples: Vec::new(),
        server: None,
        gateway: None,
    };
    let mut order = |upload_first| {
        plan.upload_first = upload_first;
        let (mut m, mut errors) = (blank(&system), Vec::new());
        transfers(&plan, &system, "none", &idle, &mut m, &mut errors);
        errors
    };
    let (down, up) = (
        "download: local down: HTTP 503",
        "upload: local up: HTTP 503",
    );
    assert_eq!(order(false), [down, up]);
    assert_eq!(order(true), [up, down]);
}

#[test]
fn a_crash_of_a_transfer_ends_its_pings() {
    let stop = AtomicBool::new(false);
    let system = System::fake(Path::new("/none"), &stop, |_, _| None);
    let probe = Some(Probe::Icmp(ROUTER.into()));
    let idle = Idle {
        samples: Vec::new(),
        server: probe.clone(),
        gateway: probe,
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let crash = || with_pings(&system, &idle, |_| panic!("on purpose")).is_ok();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(crash));
            let _ = sender.send(result.is_err());
        });
        let ended = receiver.recv_timeout(Duration::from_secs(5));
        // Frees pings that still wait, so that the test ends in any case.
        stop.store(true, Ordering::Relaxed);
        assert_eq!(ended, Ok(true));
    });
}
