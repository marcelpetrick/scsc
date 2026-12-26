// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::atomic::AtomicBool;

use super::super::testserver::{Mode, TestServer};
use super::*;
use crate::plan::Server;

const MIB: u64 = 1_048_576;

fn points(values: &[(u64, u64)]) -> Vec<Point> {
    values
        .iter()
        .map(|&(ms, bytes)| Point {
            at: Duration::from_millis(ms),
            bytes,
        })
        .collect()
}

fn course(values: &[(u64, u64)], complete: bool) -> Course {
    Course {
        points: points(values),
        failures: Vec::new(),
        complete,
        running: 0,
    }
}

const TEN_SECONDS: Duration = Duration::from_secs(10);

#[test]
fn warm_up_is_a_second_or_a_quarter() {
    assert_eq!(warm_up(Duration::from_secs(10)), Duration::from_secs(1));
    assert_eq!(
        warm_up(Duration::from_millis(400)),
        Duration::from_millis(100)
    );
}

#[test]
fn rate_leaves_out_the_warm_up() {
    // Slow first second, then 1 MB per second.
    let report = judge(
        &course(
            &[
                (0, 0),
                (1000, 100_000),
                (3000, 2_100_000),
                (5000, 4_100_000),
            ],
            true,
        ),
        Phase::Download,
        TEN_SECONDS,
    )
    .unwrap();
    assert_eq!(report.mbps, 8.0);
    assert_eq!((report.bytes, report.ms), (4_100_000, 5000));
    assert_eq!(report.jitter_mbps, None, "two samples are too few");
}

#[test]
fn rate_works_with_a_single_sample() {
    let report = judge(
        &course(&[(0, 0), (40, 1_000_000)], true),
        Phase::Download,
        TEN_SECONDS,
    )
    .unwrap();
    assert!((report.mbps - 200.0).abs() < 1e-6, "{}", report.mbps);
    assert_eq!(report.samples.len(), 1);
}

#[test]
fn jitter_is_the_spread_after_the_warm_up() {
    // After 100 ms of warm-up: 8, 16 and 24 Mbit/s.
    let p = points(&[
        (0, 0),
        (100, 900_000),
        (200, 1_000_000),
        (300, 1_200_000),
        (400, 1_500_000),
    ]);
    let expected = (128.0_f64 / 3.0).sqrt();
    assert!((jitter(&p, Duration::from_millis(100)).unwrap() - expected).abs() < 1e-6);
    assert_eq!(jitter(&p, Duration::from_millis(150)), None);
}

#[test]
fn small_upload_counts_until_the_answer() {
    // All bytes were in the socket buffers after 50 ms, the answer came after 400 ms.
    let c = course(
        &[(0, 0), (50, 1_000_000), (100, 1_000_000), (400, 1_000_000)],
        true,
    );
    let report = judge(&c, Phase::Upload, TEN_SECONDS).unwrap();
    assert!((report.mbps - 20.0).abs() < 1e-6, "{}", report.mbps);
    assert_eq!(report.ms, 400);
    assert!(
        report.samples.iter().all(|s| s.mbps > 0.0),
        "waiting is not a standstill"
    );
}

#[test]
fn stalled_or_refused_is_an_error() {
    let stalled = course(&[(0, 0), (1000, 500), (10_000, 500)], false);
    assert!(judge(&stalled, Phase::Download, TEN_SECONDS).is_err());
    let mut refused = course(&[(0, 0), (1000, 500), (5000, 90_000)], false);
    refused.failures.push(Failure::Refused("HTTP 413".into()));
    assert_eq!(
        judge(&refused, Phase::Upload, TEN_SECONDS),
        Err("HTTP 413".into())
    );
    assert!(
        judge(&refused, Phase::Download, TEN_SECONDS).is_ok(),
        "received data is real"
    );
}

#[test]
fn stores_at_most_sixty_samples_and_loses_no_byte() {
    for slices in [1_u64, 59, 60, 61, 120, 199, 200] {
        let all: Vec<_> = (0..=slices).map(|i| (i * 50, i * i * 1000)).collect();
        let all = points(&all);
        let thin = thin_out(&all, MAX_STORED);
        assert!(thin.len() <= MAX_STORED + 1, "{slices}: {}", thin.len());
        assert_eq!(
            (thin.first(), thin.last()),
            (all.first(), all.last()),
            "{slices}"
        );
        assert!(thin.windows(2).all(|w| w[0].at < w[1].at), "{slices}");
    }
}

#[test]
fn tiny_last_slice_is_merged() {
    let mut p = points(&[(0, 0), (50, 10), (100, 20), (101, 90)]);
    merge_short_end(&mut p);
    assert_eq!(p, points(&[(0, 0), (50, 10), (101, 90)]));
}

fn transfer(kind: ServerKind, max_bytes: u64, max_ms: u64, streams: usize) -> Transfer {
    let server = Server {
        name: "test".into(),
        host: "127.0.0.1".into(),
        port: 80,
        kind,
    };
    Transfer {
        server,
        max_duration: Duration::from_millis(max_ms),
        max_bytes,
        streams,
    }
}

fn sized(server: &TestServer, max_bytes: u64, max_ms: u64, streams: usize) -> Transfer {
    let url = server.url("/down?bytes={bytes}");
    transfer(
        ServerKind::DownloadSized { url },
        max_bytes,
        max_ms,
        streams,
    )
}

fn upload(server: &TestServer, max_bytes: u64, max_ms: u64, streams: usize) -> Transfer {
    transfer(
        ServerKind::Upload {
            url: server.url("/up"),
        },
        max_bytes,
        max_ms,
        streams,
    )
}

fn measure(transfer: &Transfer, phase: Phase) -> Result<Report, String> {
    let never = AtomicBool::new(false);
    run(&System::real(&never), transfer, phase, &Activity::default())
}

#[test]
fn ten_mebibyte_download_in_under_a_second() {
    let server = TestServer::start(Mode::Normal);
    let report = measure(&sized(&server, 10 * MIB, 10_000, 4), Phase::Download).unwrap();
    assert_eq!(report.bytes, 10 * MIB as i64);
    assert_eq!(
        server.sent(),
        10 * MIB,
        "the server sent more than the limit"
    );
    assert!(report.ms < 1000, "{} ms", report.ms);
    assert!(report.mbps > 80.0, "{}", report.mbps);
    assert!(!report.samples.is_empty());
}

#[test]
fn ten_mebibyte_upload_waits_for_the_answer() {
    let server = TestServer::start(Mode::LateAnswer(Duration::from_millis(300)));
    let report = measure(&upload(&server, 10 * MIB, 10_000, 3), Phase::Upload).unwrap();
    assert_eq!(report.bytes, 10 * MIB as i64);
    assert_eq!(server.received(), 10 * MIB);
    assert!(report.ms >= 300, "{} ms", report.ms);
    // Without the wait it would be far more than 10 MiB in 300 ms.
    assert!(
        report.mbps <= 10.0 * MIB as f64 * 8.0 / 1e6 / 0.3,
        "{}",
        report.mbps
    );
}

#[test]
fn range_requests_stay_inside_the_file() {
    let server = TestServer::start(Mode::Normal);
    let kind = ServerKind::DownloadRange {
        url: server.url("/file"),
        file_bytes: 300_000,
    };
    let report = measure(&transfer(kind, 1_000_000, 5000, 2), Phase::Download).unwrap();
    assert_eq!(report.bytes, 1_000_000);
    let requests = server.requests();
    let ranges: Vec<(u64, u64)> = requests
        .iter()
        .filter_map(|r| r.lines().find_map(|l| l.strip_prefix("range: bytes=")))
        .map(|r| {
            r.split_once('-')
                .map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))
                .unwrap()
        })
        .collect();
    assert!(ranges.len() >= 4);
    assert!(
        ranges.iter().all(|(a, b)| a <= b && *b < 300_000),
        "{ranges:?}"
    );
}

#[test]
fn headers_do_not_identify_the_program() {
    let server = TestServer::start(Mode::Normal);
    measure(&sized(&server, 100_000, 5000, 1), Phase::Download).unwrap();
    for request in server.requests() {
        assert!(request.contains("user-agent: mozilla/5.0\r\n"), "{request}");
        assert!(
            request.contains("accept-encoding: identity\r\n"),
            "{request}"
        );
        assert!(
            !request.contains("scsc") && !request.contains("ureq"),
            "{request}"
        );
    }
}

#[test]
fn time_to_connect_is_not_counted() {
    let server = TestServer::start(Mode::SlowHead(Duration::from_millis(500)));
    let report = measure(&sized(&server, 500_000, 5000, 1), Phase::Download).unwrap();
    assert!(report.ms < 400, "{} ms", report.ms);
}

#[test]
fn http_error_is_not_a_speed() {
    let server = TestServer::start(Mode::Status(500));
    assert_eq!(
        measure(&sized(&server, MIB, 3000, 2), Phase::Download),
        Err("HTTP 500".into())
    );
    assert_eq!(
        measure(&upload(&server, MIB, 3000, 2), Phase::Upload),
        Err("HTTP 500".into())
    );
}

#[test]
fn upload_that_the_server_cuts_off_is_not_a_speed() {
    let server = TestServer::start(Mode::CutUpload);
    let begin = Instant::now();
    assert!(measure(&upload(&server, 100 * MIB, 3000, 2), Phase::Upload).is_err());
    assert!(begin.elapsed() < Duration::from_secs(2), "gives up early");
}

#[test]
fn hanging_server_ends_in_time() {
    let server = TestServer::start(Mode::Hang);
    for (transfer, phase) in [
        (sized(&server, MIB, 1500, 2), Phase::Download),
        (upload(&server, 100 * MIB, 1500, 2), Phase::Upload),
    ] {
        let begin = Instant::now();
        assert!(measure(&transfer, phase).is_err(), "{phase:?}");
        assert!(
            begin.elapsed() < Duration::from_secs(4),
            "{phase:?}: {:?}",
            begin.elapsed()
        );
    }
}

#[test]
fn early_end_starts_another_request() {
    let server = TestServer::start(Mode::EarlyEnd(100_000));
    let report = measure(&sized(&server, 1_000_000, 5000, 1), Phase::Download).unwrap();
    assert_eq!(report.bytes, 1_000_000);
    assert!(server.requests().len() >= 10);
}

#[test]
fn time_limit_and_rate_of_a_slow_server() {
    // 20 kB every 10 ms: at most 16 Mbit/s.
    let server = TestServer::start(Mode::Slow(20_000));
    let report = measure(&sized(&server, 100 * MIB, 800, 1), Phase::Download).unwrap();
    assert!((800..1500).contains(&report.ms), "{} ms", report.ms);
    assert!((2.0..=17.5).contains(&report.mbps), "{}", report.mbps);
    assert!(report.jitter_mbps.is_some());
}

#[test]
fn stop_ends_a_running_transfer_and_all_its_threads() {
    let server = TestServer::start(Mode::Hang);
    let slow = TestServer::start(Mode::SlowHead(Duration::from_secs(5)));
    for transfer in [sized(&server, MIB, 20_000, 2), sized(&slow, MIB, 20_000, 2)] {
        let stop = AtomicBool::new(false);
        let system = System::real(&stop);
        let begin = Instant::now();
        let result = thread::scope(|scope| {
            let result =
                scope.spawn(|| run(&system, &transfer, Phase::Download, &Activity::default()));
            thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
            result.join().unwrap()
        });
        assert_eq!(result, Err("stopped".into()));
        assert!(
            begin.elapsed() < Duration::from_secs(1),
            "{:?}",
            begin.elapsed()
        );
    }
}

#[test]
fn nothing_is_sent_after_a_stop() {
    let server = TestServer::start(Mode::Normal);
    let stop = AtomicBool::new(true);
    let transfer = sized(&server, MIB, 1000, 2);
    let result = run(
        &System::real(&stop),
        &transfer,
        Phase::Download,
        &Activity::default(),
    );
    assert_eq!(result, Err("stopped".into()));
    thread::sleep(Duration::from_millis(100));
    assert!(server.requests().is_empty());
}

#[test]
fn upload_into_buffers_only_is_not_a_speed() {
    let values = [
        (0, 0),
        (1000, 900_000),
        (2000, 4_000_000),
        (10_000, 4_000_000),
    ];
    assert!(judge(&course(&values, false), Phase::Upload, TEN_SECONDS).is_err());
    assert!(
        judge(&course(&values, false), Phase::Download, TEN_SECONDS).is_ok(),
        "a real gap"
    );
}

#[test]
fn bytes_between_and_beyond_the_points() {
    let p = points(&[(0, 0), (100, 1000), (200, 3000)]);
    assert_eq!(bytes_at(&p, Duration::from_millis(150)), 2000.0);
    assert_eq!(bytes_at(&p, Duration::from_millis(900)), 3000.0);
    assert_eq!(bytes_at(&points(&[(0, 0), (0, 7)]), Duration::ZERO), 0.0);
    assert_eq!(rate_after(&[], Duration::ZERO), None);
}

#[test]
fn upload_body_ends_when_the_time_is_up() {
    let server = TestServer::start(Mode::Normal);
    let job = Job::new(&upload(&server, MIB, 60_000, 1), 1);
    let mut moved = 0;
    let mut body = RandomBody {
        job: &job,
        left: 1000,
        moved: &mut moved,
    };
    let mut buffer = [0; 600];
    assert_eq!(body.read(&mut buffer).unwrap(), 600);
    assert!(buffer.iter().any(|b| *b != buffer[0]), "random bytes");
    job.stop.store(true, Ordering::Relaxed);
    assert!(body.read(&mut buffer).is_err());
    assert_eq!((moved, job.moved.load(Ordering::Relaxed)), (600, 600));
    assert_eq!(stream(&job, &super::super::http_agent(CONNECT_LIMIT)), None);
}

#[test]
fn nothing_planned_and_empty_answers() {
    let server = TestServer::start(Mode::Text(""));
    assert!(measure(&sized(&server, 0, 1000, 1), Phase::Download).is_err());
    assert!(measure(&sized(&server, MIB, 1000, 0), Phase::Download).is_err());
    let empty = measure(&sized(&server, MIB, 5000, 1), Phase::Download);
    assert_eq!(empty, Err("the server sent no data".into()));
}

#[test]
fn readable_errors() {
    assert_eq!(describe(&ureq::Error::HostNotFound), "host name not found");
    assert_eq!(
        describe(&ureq::Error::Timeout(ureq::Timeout::Global)),
        "timed out"
    );
    assert!(!is_unreachable(&ureq::Error::StatusCode(500)));
}

#[test]
fn closed_port_and_wrong_kind() {
    let address = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let kind = ServerKind::Upload {
        url: format!("http://{address}/up"),
    };
    let closed = transfer(kind, MIB, 1000, 1);
    assert!(measure(&closed, Phase::Upload).is_err());
    assert_eq!(
        measure(&closed, Phase::Download),
        Err("the server is of the wrong kind".into())
    );
}
