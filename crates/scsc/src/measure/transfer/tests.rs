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

fn course(values: &[(u64, u64)], complete: bool) -> Course<'static> {
    Course {
        points: points(values),
        failures: Vec::new(),
        complete,
        running: 0,
        line: Vec::new(),
        counter: None,
        window: None,
    }
}

fn failed<T>(reason: &str) -> Result<T, String> {
    Err(reason.into())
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
    assert!((jitter(&p, Duration::from_millis(100), 1.0).unwrap() - expected).abs() < 1e-6);
    assert_eq!(jitter(&p, Duration::from_millis(150), 1.0), None);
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
    assert_eq!((report.samples, report.jitter_mbps), (Vec::new(), None));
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
    assert_eq!(
        judge(&refused, Phase::Download, TEN_SECONDS),
        Err("HTTP 413".into())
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
    merge_short_end(&mut p, MIN_SLICE);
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
        spares: Vec::new(),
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
            max_request: MAX_REQUEST,
        },
        max_bytes,
        max_ms,
        streams,
    )
}

fn measure(transfer: &Transfer, phase: Phase) -> Result<Report, String> {
    let never = AtomicBool::new(false);
    let system = System::real(&never);
    run(&system, "none", transfer, phase, &Activity::default()).map_err(|f| f.reason)
}

#[test]
fn ten_mebibyte_download_stays_in_the_limit() {
    let server = TestServer::start(Mode::Normal);
    let report = measure(&sized(&server, 10 * MIB, 10_000, 4), Phase::Download).unwrap();
    assert_eq!(report.bytes, 10 * MIB as i64);
    assert_eq!(
        server.sent(),
        10 * MIB,
        "the server sent more than the limit"
    );
    assert!(report.mbps > 0.0 && !report.samples.is_empty());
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
fn time_limit_of_a_slow_server() {
    // At most 20 kB every 10 ms: all of it would take 52 seconds.
    let server = TestServer::start(Mode::Slow(20_000));
    let report = measure(&sized(&server, 100 * MIB, 800, 1), Phase::Download).unwrap();
    assert!((800..20_000).contains(&report.ms), "{} ms", report.ms);
    assert!(0 < report.bytes && report.bytes <= server.sent() as i64);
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
            let result = scope.spawn(|| {
                run(
                    &system,
                    "none",
                    &transfer,
                    Phase::Download,
                    &Activity::default(),
                )
            });
            thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
            result.join().unwrap()
        });
        assert_eq!(result.unwrap_err().reason, "stopped");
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
        "none",
        &transfer,
        Phase::Download,
        &Activity::default(),
    );
    assert_eq!(result, Err(Failed::early("stopped")));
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
fn a_body_that_is_sent_completely_ends_without_an_error() {
    let server = TestServer::start(Mode::Normal);
    let job = Job::new(&upload(&server, MIB, 60_000, 1), 1);
    job.stop.store(true, Ordering::Relaxed);
    let mut moved = 1000;
    let mut body = RandomBody {
        job: &job,
        left: 0,
        moved: &mut moved,
    };
    // The time is up while the answer of the server is on its way.
    assert_eq!(body.read(&mut [0; 600]).unwrap(), 0);
    assert_eq!(moved, 1000);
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
    let secret = "certificate for private.example";
    let io = |kind| ureq::Error::Io(io::Error::new(kind, secret));
    use io::ErrorKind::*;
    for (error, text) in [
        (io(InvalidData), NO_TLS),
        (io(ConnectionRefused), "connection refused"),
        (io(HostUnreachable), "server not reachable"),
        (io(TimedOut), "timed out"),
        (io(ConnectionReset), "connection lost"),
        (ureq::Error::ConnectionFailed, "server not reachable"),
        (ureq::Error::Tls("private"), NO_TLS),
        (ureq::Error::BadUri(secret.into()), "unexpected answer"),
    ] {
        assert_eq!(describe(&error), text);
    }
}

#[test]
fn closed_port_and_wrong_kind() {
    let kind = ServerKind::Upload {
        url: "http://127.0.0.1:1/up".into(),
        max_request: MAX_REQUEST,
    };
    let closed = transfer(kind, MIB, 1000, 1);
    assert_eq!(
        measure(&closed, Phase::Upload),
        failed("connection refused")
    );
    assert_eq!(
        measure(&closed, Phase::Download),
        Err("the server is of the wrong kind".into())
    );
}

/// Takes as long as the limit for the connections.
#[test]
fn a_server_that_never_answers_ends_with_the_time_for_connecting() {
    let server = TestServer::start(Mode::SlowHead(CONNECT_LIMIT * 2));
    let begin = Instant::now();
    let result = measure(&sized(&server, MIB, 1000, 2), Phase::Download);
    assert_eq!(result, failed("timed out"));
    assert!(begin.elapsed() < CONNECT_LIMIT * 3 / 2);
    let requests = server.requests();
    let only_heads = requests.iter().all(|r| r.starts_with("head "));
    assert!(only_heads, "no data without a connection: {requests:?}");
}

#[test]
fn one_refused_stream_is_an_error() {
    // Two of three streams get data, the third one a refusal.
    let server = TestServer::start(Mode::StatusAfter(2, 429));
    let transfer = sized(&server, 9_000_000, 5000, 3);
    assert_eq!(measure(&transfer, Phase::Download), failed("HTTP 429"));
}

#[test]
fn an_answer_without_the_range_is_an_error() {
    let server = TestServer::start(Mode::WholeFile);
    let kind = ServerKind::DownloadRange {
        url: server.url("/file"),
        file_bytes: 5_000_000,
    };
    let result = measure(&transfer(kind, 4_000_000, 3000, 2), Phase::Download);
    assert_eq!(result, failed("the server ignores the wanted range"));
}

#[test]
fn upload_requests_respect_the_server_limit() {
    let server = TestServer::start(Mode::Normal);
    let mut transfer = upload(&server, 10 * MIB, 5000, 2);
    transfer.server.kind = ServerKind::Upload {
        url: server.url("/up"),
        max_request: 2 * MIB,
    };
    assert!(measure(&transfer, Phase::Upload).is_ok());
    let requests = server.requests();
    let sizes: Vec<u64> = requests
        .iter()
        .filter(|r| r.starts_with("post "))
        .filter_map(|r| {
            r.split_once("content-length: ")?
                .1
                .lines()
                .next()?
                .parse()
                .ok()
        })
        .collect();
    assert_eq!(sizes, [2 * MIB; 5]);
}

#[test]
fn the_window_ends_with_the_first_stream() {
    // 200 Mbit/s with all streams, then one slow stream finishes alone.
    let values = [
        (0, 0),
        (500, 12_500_000),
        (1000, 25_000_000),
        (3000, 26_000_000),
    ];
    let mut c = course(&values, true);
    c.window = Some(Duration::from_millis(1000));
    let report = judge(&c, Phase::Download, TEN_SECONDS).unwrap();
    assert!((report.mbps - 200.0).abs() < 1e-6, "{}", report.mbps);
    assert_eq!((report.ms, report.bytes), (3000, 26_000_000));
    assert_eq!(report.samples.last().map(|s| s.t_ms), Some(3000));
}

#[test]
fn the_end_of_the_window_is_no_slice_of_its_own() {
    // The first stream ends 1 ms after a tick, just when 64 KiB arrive: no 524 Mbit/s.
    let mut values: Vec<(u64, u64)> = (0..=10).map(|i| (i * 50, i * 125_000)).collect();
    values.insert(7, (301, 750_000 + 65_536));
    let mut c = course(&values, true);
    c.window = Some(Duration::from_millis(301));
    let report = judge(&c, Phase::Download, TEN_SECONDS).unwrap();
    let rates: Vec<f64> = report.samples.iter().map(|s| s.mbps).collect();
    assert_eq!(rates.len(), 10);
    assert!(rates.iter().all(|r| (r - 20.0).abs() < 1e-6), "{rates:?}");
    assert_eq!((report.ms, report.bytes), (500, 1_250_000));
}

#[test]
fn the_first_stream_that_is_done_ends_the_window() {
    let server = TestServer::start(Mode::Normal);
    let job = Job::new(&sized(&server, MIB, 60_000, 2), 2);
    let never = AtomicBool::new(false);
    let system = System::real(&never);
    let mut course = Course::new(&system, None);
    let (sender, receiver) = mpsc::channel();
    sender.send(None).unwrap();
    thread::scope(|scope| {
        scope.spawn(move || {
            thread::sleep(Duration::from_millis(200));
            sender.send(None).unwrap();
        });
        watch(&system, &job, &receiver, 2, &mut course);
    });
    let window = course.window.unwrap();
    assert!(course.points.iter().any(|p| p.at == window));
    assert!(window < course.points.last().unwrap().at);
}

/// Two streams that end without a failure after they have asked for all bytes.
fn course_of_two_streams(end: impl Fn(&Job)) -> Course<'static> {
    let server = TestServer::start(Mode::Normal);
    let job = Job::new(&sized(&server, MIB, 60_000, 2), 2);
    let never = AtomicBool::new(false);
    let system = System::real(&never);
    let mut course = Course::new(&system, None);
    let (sender, receiver) = mpsc::channel();
    while job.claim(MIB).is_some() {}
    end(&job);
    sender.send(None).unwrap();
    sender.send(None).unwrap();
    watch(&system, &job, &receiver, 2, &mut course);
    assert_eq!((course.running, course.failures.len()), (0, 0));
    course
}

#[test]
fn a_stream_that_was_cut_off_leaves_the_transfer_incomplete() {
    assert!(course_of_two_streams(|_| {}).complete);
    let cut_off = |job: &Job| assert_eq!(job.cut_off(), None);
    assert!(!course_of_two_streams(cut_off).complete);
}

#[test]
fn streams_that_end_with_the_transfer_do_not_end_the_window() {
    assert!(course_of_two_streams(|_| {}).window.is_some());
    // All of them filled the line until the end.
    let over = |job: &Job| job.stop.store(true, Ordering::Relaxed);
    assert_eq!(course_of_two_streams(over).window, None);
}

fn upload_over_a_line(server: &TestServer, transfer: &Transfer) -> Report {
    let root = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let system = System::fake(root.path(), &never, |_, _| None);
    server.while_counted(root.path(), "eth0", || {
        run(
            &system,
            "eth0",
            transfer,
            Phase::Upload,
            &Activity::default(),
        )
        .unwrap()
    })
}

/// The course of an upload over a line that sends `rate(ms)` bytes in each millisecond, with
/// 5 % more for headers. The interface also sends the pings, 200 bytes every 100 ms.
fn upload_course(
    bytes: u64,
    end_ms: u64,
    complete: bool,
    rate: impl Fn(u64) -> u64,
) -> Course<'static> {
    // The ticks come a little late, as on a real computer.
    let late = [0, 3, 1, 12, 0, 7];
    let ticks = (0..).map(|i| i * 50 + late[i as usize % late.len()]);
    let mut times: Vec<u64> = ticks.take_while(|t| *t < end_ms).collect();
    times.push(end_ms);
    let sent = |ms| (0..ms).map(&rate).sum::<u64>().min(bytes);
    let line = |ms| (ms, sent(ms) * 105 / 100 + ms / 100 * 200);
    // Our own count runs ahead by the socket buffers.
    let count = |ms| (ms, (sent(ms) + 3_000_000 * ms.min(1)).min(bytes));
    let mut course = course(
        &times.iter().map(|t| count(*t)).collect::<Vec<_>>(),
        complete,
    );
    course.line = points(&times.iter().map(|t| line(*t)).collect::<Vec<_>>());
    course.window = complete.then_some(Duration::from_millis(end_ms));
    course
}

#[test]
fn waiting_for_the_answer_is_no_upload_jitter() {
    // 40 Mbit/s for two seconds, then the answer.
    for answer in [2001, 2020, 2100, 2250, 2600] {
        let c = upload_course(10_000_000, answer, true, |_| 5000);
        let report = judge(&c, Phase::Upload, TEN_SECONDS).unwrap();
        let jitter = report.jitter_mbps.unwrap();
        assert!(jitter < 0.5, "{answer}: {jitter}");
        // The speed stays the safe lower limit: all bytes up to the answer.
        let safe = 80_000.0 / answer as f64;
        assert!((report.mbps - safe).abs() < 0.1, "{}", report.mbps);
        assert_eq!(report.bytes, 10_000_000);
    }
}

#[test]
fn an_uneven_line_has_upload_jitter() {
    // 20 and 60 Mbit/s in turn.
    let uneven = |ms: u64| {
        if (ms / 500).is_multiple_of(2) {
            2500
        } else {
            7500
        }
    };
    let c = upload_course(20_000_000, 4050, true, uneven);
    let report = judge(&c, Phase::Upload, TEN_SECONDS).unwrap();
    let jitter = report.jitter_mbps.unwrap();
    assert!((15.0..=21.0).contains(&jitter), "{jitter}");
    // Nothing moves in the last second before the time is up. That is no wait for an answer.
    let c = upload_course(100_000_000, 10_000, false, |ms| 5000 * u64::from(ms < 9000));
    let jitter = judge(&c, Phase::Upload, TEN_SECONDS).unwrap().jitter_mbps;
    assert!(jitter.unwrap() > 10.0, "{jitter:?}");
}

#[test]
fn a_steady_line_has_no_upload_jitter() {
    // 40 Mbit/s for two seconds; the answer comes at once.
    let c = upload_course(10_000_000, 2001, true, |_| 5000);
    let report = judge(&c, Phase::Upload, TEN_SECONDS).unwrap();
    assert!((report.mbps - 40.0).abs() < 0.5, "{}", report.mbps);
    let rates: Vec<f64> = report.samples.iter().map(|s| s.mbps).collect();
    assert_eq!(rates.len(), 7);
    assert!(report.jitter_mbps.unwrap() < 0.5);
    assert!(rates.iter().all(|r| (r - 40.0).abs() < 1.0), "{rates:?}");
}

#[test]
fn an_upload_cut_by_time_has_the_rate_of_the_line() {
    // 20 Mbit/s. The socket buffers took 3 MB more.
    let c = upload_course(100_000_000, 1500, false, |_| 2500);
    let report = judge(&c, Phase::Upload, Duration::from_millis(1500)).unwrap();
    assert!((report.mbps - 20.0).abs() < 0.2, "{}", report.mbps);
    assert_eq!(report.bytes, 3_940_500, "what the interface sent");
    assert!(report.jitter_mbps.unwrap() < 0.5);
}

#[test]
fn an_upload_cut_by_time_counts_what_was_sent() {
    let server = TestServer::start(Mode::Steady(2_500_000));
    // An upload that stands still in its last quarter is refused. A busy computer can pause this
    // test for some time, so the quarter must not be short.
    let report = upload_over_a_line(&server, &upload(&server, 100 * MIB, 6000, 1));
    // Much more waits in the socket buffers.
    let on_the_line = server.received() * 105 / 100;
    assert!(
        0 < report.bytes && report.bytes <= on_the_line as i64,
        "{} {on_the_line}",
        report.bytes
    );
    assert!(report.ms >= 6000, "{} ms", report.ms);
}

#[test]
fn a_counter_that_starts_again_is_not_used() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("sys/class/net/eth0/statistics");
    std::fs::create_dir_all(&folder).unwrap();
    let set = |n: &str| std::fs::write(folder.join("tx_bytes"), n).unwrap();
    let never = AtomicBool::new(false);
    let system = System::fake(root.path(), &never, |_, _| None);
    let server = TestServer::start(Mode::Normal);
    let job = Job::new(&upload(&server, MIB, 1000, 1), 1);
    set("500");
    let mut c = Course::new(&system, Some("eth0"));
    set("700");
    c.record(&system, &job);
    assert_eq!(c.line.last().map(|p| p.bytes), Some(200));
    // Still above the start, but below the last reading.
    set("600");
    c.record(&system, &job);
    assert_eq!((c.line.len(), c.points.len()), (0, 3));

    let mut c = Course::new(&system, Some("eth0"));
    set("3");
    c.record(&system, &job);
    assert_eq!((c.line.len(), c.points.len()), (0, 2));
}

#[test]
fn a_failed_server_reports_the_used_data() {
    let server = TestServer::start(Mode::StatusAfter(2, 429));
    let transfer = sized(&server, 9_000_000, 5000, 3);
    let never = AtomicBool::new(false);
    let system = System::real(&never);
    let result = run(
        &system,
        "none",
        &transfer,
        Phase::Download,
        &Activity::default(),
    );
    let used = result.unwrap_err().used;
    // Also data that was still on its way counts.
    assert!(
        server.sent() <= used && used <= 6_000_000,
        "{} {used}",
        server.sent()
    );
}

fn refused_by(server: &TestServer, stop: &AtomicBool) -> (Failed, Duration) {
    let transfer = sized(server, 9_000_000, 20_000, 6);
    let begin = Instant::now();
    let result = run(
        &System::real(stop),
        "none",
        &transfer,
        Phase::Download,
        &Activity::default(),
    );
    (result.unwrap_err(), begin.elapsed())
}

#[test]
fn a_server_that_refuses_all_streams_uses_no_data() {
    let server = TestServer::start(Mode::LateRefusal(6, Duration::from_millis(150), 429));
    let (failed, _) = refused_by(&server, &AtomicBool::new(false));
    assert_eq!((failed.reason.as_str(), failed.used), ("HTTP 429", 0));
}

#[test]
fn the_wait_for_more_refusals_ends_by_time_or_stop() {
    let late = Duration::from_secs(5);
    let server = TestServer::start(Mode::LateRefusal(6, late, 429));
    let stop = AtomicBool::new(false);
    let (failed, time) = refused_by(&server, &stop);
    // Without an answer the data can be on its way.
    assert_eq!(
        (failed.reason.as_str(), failed.used),
        ("HTTP 429", 7_500_000)
    );
    assert!((GRACE..late).contains(&time), "{time:?}");

    let server = TestServer::start(Mode::LateRefusal(6, late, 429));
    let (failed, time) = thread::scope(|scope| {
        let result = scope.spawn(|| refused_by(&server, &stop));
        thread::sleep(Duration::from_millis(200));
        stop.store(true, Ordering::Relaxed);
        result.join().unwrap()
    });
    assert_eq!(failed.reason, "stopped");
    assert!(time < GRACE, "{time:?}");
}

#[test]
fn an_upload_that_gets_no_answer_uses_only_what_was_sent() {
    let server = TestServer::start(Mode::Hang);
    let limit = 100 * MIB;
    let job = Job::new(&upload(&server, limit, 500, 1), 1);
    // One request for everything, much more than the socket buffers take.
    let job = Job {
        request_size: limit,
        ..job
    };
    assert_eq!(stream(&job, &super::super::http_agent(CONNECT_LIMIT)), None);
    let moved = job.moved.load(Ordering::Relaxed);
    assert!(0 < moved && moved < limit, "{moved}");
    assert_eq!(job.used(limit), moved);
}

#[test]
fn a_refused_request_uses_no_data_also_after_the_end() {
    let server = TestServer::start(Mode::Status(429));
    let job = Job::new(&sized(&server, MIB, 5000, 1), 1);
    let agent = super::super::http_agent(Duration::from_secs(5));
    let refuse = || {
        thread::scope(|scope| {
            let stream = scope.spawn(|| stream(&job, &agent));
            // The request is on its way when the check ends.
            while job.unclaimed.load(Ordering::Relaxed) == MIB && !stream.is_finished() {
                std::hint::spin_loop();
            }
            job.stop.store(true, Ordering::Relaxed);
            stream.join().unwrap()
        })
    };
    assert_eq!(refuse(), Some(Failure::Refused("HTTP 429".into())));
    assert_eq!(job.claim(1), None, "no other stream may ask for it again");
    assert_eq!(job.used(MIB), 0);
}

#[test]
fn pings_do_not_wait_forever() {
    let stop = AtomicBool::new(true);
    assert!(!Activity::default().wait_for_begin(&System::real(&stop)));
    let activity = Activity::default();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _end = activity.guard();
        activity.begin();
        panic!("on purpose");
    }));
    assert!(result.is_err() && !activity.is_running());
}
