// SPDX-License-Identifier: GPL-3.0-or-later
//! Measures download and upload speed over several connections.

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use scsc_core::{Phase, ThroughputSample};
use ureq::{Agent, SendBody};

use super::load;
use super::maths;
use super::system::{System, spawn};
use crate::plan::{MAX_REQUEST, ServerKind, Transfer};

const BUFFER: usize = 64 * 1024;
const CONNECT_LIMIT: Duration = Duration::from_secs(6);
/// Extra time for the streams to report after the end, and for the answers after a refusal.
const GRACE: Duration = Duration::from_secs(1);
const MIN_SLICE: Duration = Duration::from_millis(50);
const MAX_SLICES: u32 = 200;
/// Slices of an upload. Shorter ones show how the network card empties its queue in steps.
const UPLOAD_SLICE: Duration = Duration::from_millis(250);
/// Share of our data in all that the interface sends; the rest are headers.
const PAYLOAD_SHARE: f64 = 0.95;
const MAX_STORED: usize = 60;
/// A transfer that broke off before this time says nothing about the speed.
const MIN_BROKEN: Duration = Duration::from_secs(1);
/// Requests without any data, one after the other, before a stream gives up.
const MAX_STRIKES: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub mbps: f64,
    pub jitter_mbps: Option<f64>,
    /// Received, or handed to the system for sending. After an upload that ran into the time
    /// limit some of it may still wait there, but never more than the interface has sent.
    pub bytes: i64,
    pub ms: i64,
    pub samples: Vec<ThroughputSample>,
}

/// Why a server gave no result.
#[derive(Debug, Clone, PartialEq)]
pub struct Failed {
    pub reason: String,
    /// Bytes that may have gone over the line. They count towards the limit of the check.
    pub used: u64,
}

impl Failed {
    fn early(reason: impl Into<String>) -> Self {
        Failed {
            reason: reason.into(),
            used: 0,
        }
    }
}

/// Tells the loaded ping when data flows.
#[derive(Debug, Default)]
pub struct Activity(AtomicU8);

impl Activity {
    const RUNNING: u8 = 1;
    const OVER: u8 = 2;

    pub fn begin(&self) {
        self.0.store(Self::RUNNING, Ordering::Release);
    }

    pub fn end(&self) {
        self.0.store(Self::OVER, Ordering::Release);
    }

    pub fn is_running(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::RUNNING
    }

    /// Calls `end` when it is dropped, also after a crash. Otherwise the pings would wait forever.
    pub fn guard(&self) -> impl Drop + '_ {
        EndGuard(self)
    }

    /// False when the transfer never started.
    pub fn wait_for_begin(&self, system: &System) -> bool {
        while self.0.load(Ordering::Acquire) == 0 && !system.stopped() {
            thread::sleep(Duration::from_millis(2));
        }
        self.is_running()
    }
}

struct EndGuard<'a>(&'a Activity);

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// Runs one phase with one server. The caller must hold `activity.guard()` for as long.
/// `interface` is the network interface whose counter shows what an upload really sent.
pub fn run(
    system: &System,
    interface: &str,
    transfer: &Transfer,
    phase: Phase,
    activity: &Activity,
) -> Result<Report, Failed> {
    let is_upload = matches!(transfer.server.kind, ServerKind::Upload { .. });
    if is_upload != (phase == Phase::Upload) {
        return Err(Failed::early("the server is of the wrong kind"));
    }
    if transfer.streams == 0 || transfer.max_bytes == 0 {
        return Err(Failed::early("nothing to transfer"));
    }
    if system.stopped() {
        return Err(Failed::early("stopped"));
    }
    let agents = connect_all(system, transfer).map_err(Failed::early)?;
    let job = Arc::new(Job::new(transfer, agents.len()));
    let mut course = Course::new(system, is_upload.then_some(interface));
    let (sender, receiver) = mpsc::channel();
    activity.begin();
    let mut started = true;
    for agent in &agents {
        let (job, sender, agent) = (Arc::clone(&job), sender.clone(), agent.clone());
        started &= spawn(move || {
            let _ = sender.send(stream(&job, &agent));
        });
    }
    drop(sender);
    if started {
        watch(system, &job, &receiver, agents.len(), &mut course);
    }
    activity.end();
    job.stop.store(true, Ordering::Relaxed);
    if !is_upload && course.failures.iter().any(Failure::is_refusal) {
        // The others are often refused as well, and only an answer shows that no data comes.
        collect_rest(&mut course, |limit| system.receive(&receiver, limit));
    }
    close(agents);
    collect_rest(&mut course, |limit| receiver.recv_timeout(limit).ok());
    let failed = |reason: String| Failed {
        reason,
        used: job.used(transfer.max_bytes),
    };
    if system.stopped() {
        return Err(failed("stopped".into()));
    }
    if !started {
        return Err(failed("the computer has no room for more threads".into()));
    }
    judge(&course, phase, transfer.max_duration).map_err(failed)
}

/// Wakes every request that still waits for the network.
fn close(agents: Vec<Agent>) {
    agents.into_iter().for_each(Agent::shutdown);
}

/// Lets the streams finish, so that they do not disturb the next phase. `next` waits for the
/// result of one stream.
fn collect_rest(course: &mut Course, next: impl Fn(Duration) -> Option<Option<Failure>>) {
    let end = Instant::now() + GRACE;
    while course.running > 0 {
        let Some(result) = next(end.saturating_duration_since(Instant::now())) else {
            break;
        };
        course.running -= 1;
        course.failures.extend(result);
    }
}

/// Opens one connection per stream before the clock starts. A HEAD request does that, and the
/// connection stays open for the first real request. Its HTTP status does not matter. A server
/// that turns away one of the connections would only look slow with the others.
fn connect_all(system: &System, transfer: &Transfer) -> Result<Vec<Agent>, String> {
    let url = match &transfer.server.kind {
        ServerKind::DownloadSized { url } => url.replace("{bytes}", "0"),
        ServerKind::DownloadRange { url, .. } | ServerKind::Upload { url, .. } => url.clone(),
    };
    let (sender, receiver) = mpsc::channel();
    let mut refused = None;
    let mut waiting: Vec<Option<Agent>> = Vec::new();
    for number in 0..transfer.streams {
        let agent = super::http_agent(CONNECT_LIMIT);
        let (worker, sender, url) = (agent.clone(), sender.clone(), url.clone());
        waiting.push(Some(agent));
        spawn(move || {
            let error = worker.head(&url).call().err().filter(is_unreachable);
            let _ = sender.send((number, error.map(Failure::from)));
        });
    }
    let end = Instant::now() + CONNECT_LIMIT + GRACE;
    let mut agents = Vec::new();
    let mut error = None;
    for _ in 0..transfer.streams {
        let left = end.saturating_duration_since(Instant::now());
        let Some((number, failed)) = system.receive(&receiver, left) else {
            break;
        };
        match failed {
            None => agents.extend(waiting[number].take()),
            Some(Failure::Refused(text)) => {
                refused = Some(text);
                break;
            }
            Some(failure) => error = Some(failure.text().to_string()),
        }
    }
    close(waiting.into_iter().flatten().collect());
    if system.stopped() {
        close(agents);
        return Err("stopped".into());
    }
    if let Some(text) = refused {
        close(agents);
        return Err(text);
    }
    if agents.is_empty() {
        return Err(error.unwrap_or_else(|| "timed out".into()));
    }
    Ok(agents)
}

fn is_unreachable(error: &ureq::Error) -> bool {
    use io::ErrorKind::{ConnectionRefused, HostUnreachable, NetworkUnreachable};
    match error {
        ureq::Error::HostNotFound | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed => true,
        ureq::Error::Io(e) => matches!(
            e.kind(),
            ConnectionRefused | HostUnreachable | NetworkUnreachable
        ),
        _ => false,
    }
}

/// Only fixed texts: those of the library can hold names, for example from a certificate.
fn describe(error: &ureq::Error) -> String {
    use io::ErrorKind::{
        ConnectionRefused, HostUnreachable, InvalidData, NetworkUnreachable, TimedOut,
    };
    let text = match error {
        ureq::Error::StatusCode(code) => return format!("HTTP {code}"),
        ureq::Error::Timeout(_) => "timed out",
        ureq::Error::HostNotFound => "host name not found",
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::TlsRequired => NO_TLS,
        ureq::Error::Io(e) => match e.kind() {
            ConnectionRefused => "connection refused",
            HostUnreachable | NetworkUnreachable => "server not reachable",
            TimedOut => "timed out",
            // How TLS problems arrive.
            InvalidData => NO_TLS,
            _ => "connection lost",
        },
        ureq::Error::ConnectionFailed => "server not reachable",
        _ => "unexpected answer",
    };
    text.into()
}

const NO_TLS: &str = "secure connection failed";

/// What all streams of one phase share.
struct Job {
    kind: ServerKind,
    start: Instant,
    max_duration: Duration,
    request_size: u64,
    /// Bytes that no request has taken yet. Keeps the total below the limit.
    unclaimed: AtomicU64,
    /// Bytes that the server refused to move. They were not used, and no other stream may ask
    /// for them again.
    refused: AtomicU64,
    moved: AtomicU64,
    stop: AtomicBool,
    /// A stream was cut off before it was done.
    cut_off: AtomicBool,
}

impl Job {
    fn new(transfer: &Transfer, streams: usize) -> Self {
        // One request per stream if possible: every further one costs a round trip without data.
        let share = transfer.max_bytes.div_ceil(streams.max(1) as u64);
        let largest = match &transfer.server.kind {
            ServerKind::DownloadSized { .. } => MAX_REQUEST,
            ServerKind::DownloadRange { file_bytes, .. } => MAX_REQUEST.min(*file_bytes),
            ServerKind::Upload { max_request, .. } => *max_request,
        };
        Job {
            kind: transfer.server.kind.clone(),
            start: Instant::now(),
            max_duration: transfer.max_duration,
            request_size: share.min(largest),
            unclaimed: AtomicU64::new(transfer.max_bytes),
            refused: AtomicU64::new(0),
            moved: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            cut_off: AtomicBool::new(false),
        }
    }

    fn time_left(&self) -> Duration {
        self.max_duration.saturating_sub(self.start.elapsed())
    }

    fn is_over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.time_left().is_zero()
    }

    fn cut_off(&self) -> Option<Failure> {
        self.cut_off.store(true, Ordering::Relaxed);
        None
    }

    fn claim(&self, most: u64) -> Option<u64> {
        let take = |left: u64| (left > 0).then(|| left - left.min(most));
        let left = self
            .unclaimed
            .try_update(Ordering::Relaxed, Ordering::Relaxed, take)
            .ok()?;
        Some(left.min(most))
    }

    fn refuse(&self, bytes: u64) {
        self.refused.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Bytes that may have gone over the line.
    fn used(&self, limit: u64) -> u64 {
        let unused = [&self.unclaimed, &self.refused].map(|n| n.load(Ordering::Relaxed));
        limit.saturating_sub(unused.iter().sum())
    }

    fn give_back(&self, bytes: u64) {
        self.unclaimed.fetch_add(bytes, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Failure {
    /// The server said no.
    Refused(String),
    /// It sends the whole file instead of the wanted part.
    NoRange,
    Broken(String),
}

impl Failure {
    fn text(&self) -> &str {
        match self {
            Failure::Refused(text) | Failure::Broken(text) => text,
            Failure::NoRange => "the server ignores the wanted range",
        }
    }

    fn is_refusal(&self) -> bool {
        !matches!(self, Failure::Broken(_))
    }
}

impl From<ureq::Error> for Failure {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::StatusCode(_) => Failure::Refused(describe(&error)),
            ureq::Error::Io(ref e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                Failure::Refused(describe(&error))
            }
            _ => Failure::Broken(describe(&error)),
        }
    }
}

/// Sends one request after the other until a limit is reached. Without a failure and without
/// `cut_off` it found nothing left to do.
fn stream(job: &Job, agent: &Agent) -> Option<Failure> {
    let is_upload = matches!(job.kind, ServerKind::Upload { .. });
    let mut strikes = 0;
    while !job.is_over() {
        let bytes = job.claim(job.request_size)?;
        let mut moved = 0;
        let result = request(job, agent, bytes, &mut moved);
        let rest = bytes - moved;
        match &result {
            Err(Failure::Refused(_)) => job.refuse(rest),
            // Everything that may have left the computer is in `moved`.
            _ if is_upload => job.give_back(rest),
            // The rest of a download that we break off can already be on its way: it stays counted.
            Err(Failure::NoRange) => {}
            _ if rest > 0 && job.is_over() => {}
            _ => job.give_back(rest),
        }
        let answered = result.is_ok();
        let failure = match result {
            Err(refused) if refused.is_refusal() => return Some(refused),
            Err(_) if job.is_over() => return job.cut_off(),
            Err(broken) => broken,
            Ok(()) => Failure::Broken("the server sent no data".into()),
        };
        // A received byte is real. A sent one proves nothing when the server never answered.
        let useful = moved > 0 && (answered || !is_upload);
        strikes = if useful { 0 } else { strikes + 1 };
        if strikes == MAX_STRIKES {
            return Some(failure);
        }
        if strikes > 0 {
            thread::sleep(Duration::from_millis(100));
        }
    }
    job.cut_off()
}

fn request(job: &Job, agent: &Agent, bytes: u64, moved: &mut u64) -> Result<(), Failure> {
    let limit = Some(job.time_left());
    match &job.kind {
        ServerKind::DownloadSized { url } => {
            let call = agent.get(url.replace("{bytes}", &bytes.to_string()));
            let response = call.config().timeout_global(limit).build().call()?;
            receive(job, response, bytes, moved)
        }
        ServerKind::DownloadRange { url, file_bytes } => {
            let first = fastrand::u64(0..=file_bytes.saturating_sub(bytes));
            let last = first + bytes.saturating_sub(1);
            let call = agent
                .get(url)
                .header("Range", format!("bytes={first}-{last}"));
            let response = call.config().timeout_global(limit).build().call()?;
            if response.status() != ureq::http::StatusCode::PARTIAL_CONTENT {
                return Err(Failure::NoRange);
            }
            receive(job, response, bytes, moved)
        }
        ServerKind::Upload { url, .. } => {
            let mut body = RandomBody {
                job,
                left: bytes,
                moved,
            };
            agent
                .post(url)
                .header("Content-Length", bytes.to_string())
                .header("Content-Type", "application/octet-stream")
                .config()
                .timeout_global(limit)
                .build()
                .send(SendBody::from_reader(&mut body))?;
            Ok(())
        }
    }
}

/// Counts the data and throws it away. Stops at `bytes` even if the server sends more.
fn receive(
    job: &Job,
    mut response: ureq::http::Response<ureq::Body>,
    bytes: u64,
    moved: &mut u64,
) -> Result<(), Failure> {
    let mut reader = response.body_mut().as_reader();
    let mut buffer = vec![0; BUFFER];
    while *moved < bytes && !job.is_over() {
        let most = usize::try_from(bytes - *moved)
            .unwrap_or(BUFFER)
            .min(BUFFER);
        match reader.read(&mut buffer[..most]) {
            Ok(0) => break,
            Ok(count) => {
                *moved += count as u64;
                job.moved.fetch_add(count as u64, Ordering::Relaxed);
            }
            Err(e) => return Err(Failure::from(ureq::Error::from(e))),
        }
    }
    Ok(())
}

/// Random bytes, so that nothing on the way can compress them. Counts what it hands out:
/// that runs ahead of the network by what fits into the socket buffer.
struct RandomBody<'a> {
    job: &'a Job,
    left: u64,
    moved: &'a mut u64,
}

impl Read for RandomBody<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.left > 0 && self.job.is_over() {
            return Err(io::Error::other("time is up"));
        }
        let count = buffer
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        fastrand::fill(&mut buffer[..count]);
        self.left -= count as u64;
        *self.moved += count as u64;
        self.job.moved.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

/// Bytes moved in total at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    at: Duration,
    bytes: u64,
}

struct Course<'a> {
    /// Starts at zero, ends when the phase ended.
    points: Vec<Point>,
    /// What the network interface sent since the start, all programs and headers included.
    /// Empty when the interface does not tell.
    line: Vec<Point>,
    /// Interface and its counter at the start.
    counter: Option<(&'a str, u64)>,
    /// When the first stream found nothing left to do. From then on the others may no longer
    /// fill the line.
    window: Option<Duration>,
    failures: Vec<Failure>,
    /// All bytes were moved and, for an upload, answered.
    complete: bool,
    /// Streams that had not ended yet.
    running: usize,
}

const ZERO: Point = Point {
    at: Duration::ZERO,
    bytes: 0,
};

impl<'a> Course<'a> {
    fn new(system: &System, interface: Option<&'a str>) -> Self {
        let counter = interface.and_then(|i| Some((i, load::statistic(system, i, "tx_bytes")?)));
        Course {
            points: vec![ZERO],
            line: counter.map(|_| ZERO).into_iter().collect(),
            counter,
            window: None,
            failures: Vec::new(),
            complete: false,
            running: 0,
        }
    }

    /// Notes the progress and returns the time.
    fn record(&mut self, system: &System, job: &Job) -> Duration {
        let at = job.start.elapsed();
        let bytes = job.moved.load(Ordering::Relaxed);
        self.points.push(Point { at, bytes });
        if let Some((interface, start)) = self.counter {
            let sent = load::statistic(system, interface, "tx_bytes");
            let last = self.line.last().map_or(0, |p| p.bytes);
            match sent.and_then(|s| s.checked_sub(start)) {
                Some(bytes) if bytes >= last => self.line.push(Point { at, bytes }),
                // The counter started again, for example because the interface was replaced.
                _ => (self.counter, self.line) = (None, Vec::new()),
            }
        }
        at
    }
}

/// Records the progress until all streams are done, one is refused or the time is up.
fn watch(
    system: &System,
    job: &Job,
    done: &Receiver<Option<Failure>>,
    streams: usize,
    course: &mut Course,
) {
    let slice = MIN_SLICE.max(job.max_duration / MAX_SLICES);
    course.running = streams;
    let mut next = slice;
    while course.running > 0 && !job.time_left().is_zero() && !system.stopped() {
        let wait = next
            .min(job.max_duration)
            .saturating_sub(job.start.elapsed());
        match done.recv_timeout(wait) {
            Ok(result) => {
                course.running -= 1;
                if result.is_none() && course.window.is_none() && !job.is_over() {
                    course.window = Some(course.record(system, job));
                }
                course.failures.extend(result);
                if course.failures.iter().any(Failure::is_refusal) {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let at = course.record(system, job);
                while next <= at {
                    next += slice;
                }
            }
            // Only possible when a stream crashed.
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    course.record(system, job);
    course.complete = course.running == 0
        && course.failures.is_empty()
        && !job.cut_off.load(Ordering::Relaxed)
        && job.unclaimed.load(Ordering::Relaxed) == 0;
}

/// Speed values of one phase.
struct Speed {
    mbps: Option<f64>,
    jitter_mbps: Option<f64>,
    bytes: u64,
    slices: Vec<Point>,
    /// Turns the counted bytes of the slices into bytes of our data.
    scale: f64,
}

fn judge(course: &Course, phase: Phase, max_duration: Duration) -> Result<Report, String> {
    let reason = |default: &str| {
        course
            .failures
            .first()
            .map_or(default, Failure::text)
            .to_string()
    };
    let end = *course.points.last().ok_or("no data")?;
    // With one refused stream the others would only show a slow line.
    let refused = course.failures.iter().any(Failure::is_refusal);
    // An upload counts before the server has answered, so a failure makes the count worthless.
    let unproven = phase == Phase::Upload && (!course.failures.is_empty() || is_stuck(course));
    let broken_off = !course.complete && end.at < max_duration && end.at < MIN_BROKEN;
    if refused || unproven || broken_off {
        return Err(reason("the server stopped answering"));
    }
    let speed = match phase {
        Phase::Download => download_speed(course, end),
        Phase::Upload => upload_speed(course, end),
    };
    let samples = samples(&thin_out(&speed.slices, MAX_STORED), phase, speed.scale);
    Ok(Report {
        mbps: speed
            .mbps
            .ok_or_else(|| reason("no data after the warm-up"))?,
        jitter_mbps: speed.jitter_mbps,
        bytes: i64::try_from(speed.bytes).unwrap_or(i64::MAX),
        ms: end.at.as_millis() as i64,
        samples,
    })
}

fn download_speed(course: &Course, end: Point) -> Speed {
    let window = course.window.unwrap_or(end.at);
    let mut full = until(&course.points, window);
    let mbps =
        rate_after(&full, warm_up(window)).or_else(|| rate_after(&course.points, warm_up(end.at)));
    merge_short_end(&mut full, MIN_SLICE);
    // The end of the window falls between two ticks. A slice up to there would be tiny.
    let is_tick = |p: &&Point| Some(p.at) != course.window || p.at == end.at;
    let mut slices: Vec<Point> = course.points.iter().filter(is_tick).copied().collect();
    merge_short_end(&mut slices, MIN_SLICE);
    Speed {
        mbps,
        jitter_mbps: jitter(&full, warm_up(window), 1.0),
        bytes: end.bytes,
        slices,
        scale: 1.0,
    }
}

/// Our own count runs ahead: it grows in lumps when the socket buffer takes data. What the
/// interface sent shows the real course.
fn upload_speed(course: &Course, end: Point) -> Speed {
    let sent = course.line.last().map_or(0, |p| p.bytes);
    // Up to the answers of the server the time is exact. A safe lower limit.
    let whole = rate_after(&course.points, Duration::ZERO).filter(|_| course.complete);
    let believable = sent > 0 && (!course.complete || sent >= end.bytes / 10 * 9);
    if !believable {
        let counted = rate_after(&course.points, warm_up(end.at));
        return Speed {
            mbps: larger(counted, whole),
            jitter_mbps: None,
            bytes: end.bytes,
            slices: Vec::new(),
            scale: 1.0,
        };
    }
    let scale = if course.complete {
        (end.bytes as f64 / sent as f64).min(1.0)
    } else {
        PAYLOAD_SHARE
    };
    let window = course.window.unwrap_or(end.at);
    let full = until(&course.line, window);
    let on_line = rate_after(&full, warm_up(window)).map(|r| r * scale);
    let busy = if course.complete {
        until_sent(&full)
    } else {
        &full
    };
    Speed {
        mbps: larger(on_line, whole),
        jitter_mbps: jitter(&coarse(busy, warm_up(window)), Duration::ZERO, scale),
        bytes: if course.complete {
            end.bytes
        } else {
            end.bytes.min(sent)
        },
        slices: coarse(&course.line, Duration::ZERO),
        scale,
    }
}

fn larger(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    a.into_iter().chain(b).max_by(f64::total_cmp)
}

fn until(points: &[Point], end: Duration) -> Vec<Point> {
    points.iter().copied().take_while(|p| p.at <= end).collect()
}

/// The points before the last hundredth. After it the line only waits for the answer, but pings
/// and other programs still move its counter a little.
fn until_sent(line: &[Point]) -> &[Point] {
    let all = line.last().map_or(0, |p| p.bytes);
    &line[..line.partition_point(|p| p.bytes < all - all / 100)]
}

/// The points from a moment on, about `UPLOAD_SLICE` apart.
fn coarse(points: &[Point], from: Duration) -> Vec<Point> {
    let mut kept: Vec<Point> = Vec::new();
    for point in points.iter().filter(|p| p.at >= from) {
        // The points come a little irregularly.
        let due = |last: &Point| point.at - last.at + MIN_SLICE / 5 >= UPLOAD_SLICE;
        if kept.last().is_none_or(due) {
            kept.push(*point);
        }
    }
    if let (Some(last), Some(end)) = (kept.last(), points.last())
        && last.at < end.at
    {
        kept.push(*end);
        merge_short_end(&mut kept, UPLOAD_SLICE);
    }
    kept
}

/// Hardly anything moved in the last quarter and no answer came: the bytes only filled the
/// socket buffers.
fn is_stuck(course: &Course) -> bool {
    let on_line = course.line.last().is_some_and(|p| p.bytes > 0);
    let points = if on_line {
        &course.line
    } else {
        &course.points
    };
    let Some(end) = points.last().filter(|_| !course.complete) else {
        return false;
    };
    let whole = rate_after(points, Duration::ZERO).unwrap_or(0.0);
    rate_after(points, end.at * 3 / 4).is_none_or(|rate| rate < whole / 10.0)
}

/// The time in which TCP is still speeding up.
fn warm_up(total: Duration) -> Duration {
    (total / 4).min(Duration::from_secs(1))
}

/// Rate from a moment to the end. `None` when nothing moved.
fn rate_after(points: &[Point], from: Duration) -> Option<f64> {
    let end = points.last()?;
    let bytes = end.bytes as f64 - bytes_at(points, from);
    let seconds = end.at.checked_sub(from)?.as_secs_f64();
    (bytes > 0.0 && seconds > 0.0).then_some(bytes * 8.0 / 1e6 / seconds)
}

/// Bytes moved up to a moment, on a straight line between the two nearest points.
fn bytes_at(points: &[Point], at: Duration) -> f64 {
    let Some(pair) = points.windows(2).find(|w| w[1].at >= at) else {
        return points.last().map_or(0.0, |p| p.bytes as f64);
    };
    let span = (pair[1].at - pair[0].at).as_secs_f64();
    let part = if span > 0.0 {
        (at.saturating_sub(pair[0].at)).as_secs_f64() / span
    } else {
        0.0
    };
    pair[0].bytes as f64 + (pair[1].bytes - pair[0].bytes) as f64 * part
}

fn slice_rate(pair: &[Point]) -> f64 {
    maths::mbps(pair[1].bytes - pair[0].bytes, pair[1].at - pair[0].at)
}

fn jitter(points: &[Point], warm_up: Duration, scale: f64) -> Option<f64> {
    let rates: Vec<f64> = points
        .windows(2)
        .filter(|w| w[0].at >= warm_up)
        .map(|w| slice_rate(w) * scale)
        .collect();
    maths::standard_deviation(&rates)
}

/// The last slice can be tiny, and its rate would be noise.
fn merge_short_end(points: &mut Vec<Point>, slice: Duration) {
    if let [.., _, b, c] = points[..]
        && c.at - b.at < slice / 2
    {
        points.remove(points.len() - 2);
    }
}

/// Joins neighbours until at most `most` slices are left.
fn thin_out(points: &[Point], most: usize) -> Vec<Point> {
    let slices = points.len().saturating_sub(1);
    let step = slices.div_ceil(most).max(1);
    let mut kept: Vec<Point> = points.iter().copied().step_by(step).collect();
    if !slices.is_multiple_of(step) {
        kept.extend(points.last());
    }
    kept
}

fn samples(points: &[Point], phase: Phase, scale: f64) -> Vec<ThroughputSample> {
    points
        .windows(2)
        .map(|w| ThroughputSample {
            phase,
            t_ms: w[1].at.as_millis() as i64,
            mbps: slice_rate(w) * scale,
        })
        .collect()
}

#[cfg(test)]
mod tests;
