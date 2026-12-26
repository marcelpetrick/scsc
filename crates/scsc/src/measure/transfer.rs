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

use super::maths;
use super::system::System;
use crate::plan::{ServerKind, Transfer};

/// Some servers refuse larger requests.
const MAX_REQUEST: u64 = 25_000_000;
const BUFFER: usize = 64 * 1024;
const CONNECT_LIMIT: Duration = Duration::from_secs(6);
/// Extra time for the streams to report after the end.
const GRACE: Duration = Duration::from_secs(1);
const MIN_SLICE: Duration = Duration::from_millis(50);
const MAX_SLICES: u32 = 200;
const MAX_STORED: usize = 60;
/// A transfer that broke off before this time says nothing about the speed.
const MIN_BROKEN: Duration = Duration::from_secs(1);
/// Requests without any data, one after the other, before a stream gives up.
const MAX_STRIKES: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub mbps: f64,
    pub jitter_mbps: Option<f64>,
    pub bytes: i64,
    pub ms: i64,
    pub samples: Vec<ThroughputSample>,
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

    /// False when the transfer never started.
    pub fn wait_for_begin(&self) -> bool {
        while self.0.load(Ordering::Acquire) == 0 {
            thread::sleep(Duration::from_millis(2));
        }
        self.is_running()
    }
}

/// Runs one phase. The caller must call `activity.end()` afterwards, also after an error.
pub fn run(
    system: &System,
    transfer: &Transfer,
    phase: Phase,
    activity: &Activity,
) -> Result<Report, String> {
    let is_upload = matches!(transfer.server.kind, ServerKind::Upload { .. });
    if is_upload != (phase == Phase::Upload) {
        return Err("the server is of the wrong kind".into());
    }
    if transfer.streams == 0 || transfer.max_bytes == 0 {
        return Err("nothing to transfer".into());
    }
    if system.stopped() {
        return Err("stopped".into());
    }
    let agents = connect_all(system, transfer)?;
    let job = Arc::new(Job::new(transfer, agents.len()));
    let (sender, receiver) = mpsc::channel();
    activity.begin();
    for agent in &agents {
        let (job, sender, agent) = (Arc::clone(&job), sender.clone(), agent.clone());
        thread::spawn(move || {
            let _ = sender.send(stream(&job, &agent));
        });
    }
    drop(sender);
    let mut course = watch(system, &job, &receiver, agents.len());
    activity.end();
    job.stop.store(true, Ordering::Relaxed);
    close(agents);
    collect_rest(&receiver, &mut course);
    if system.stopped() {
        return Err("stopped".into());
    }
    judge(&course, phase, transfer.max_duration)
}

/// Wakes every request that still waits for the network.
fn close(agents: Vec<Agent>) {
    agents.into_iter().for_each(Agent::shutdown);
}

/// Lets the streams finish, so that they do not disturb the next phase.
fn collect_rest(done: &Receiver<Option<Failure>>, course: &mut Course) {
    let end = Instant::now() + GRACE;
    while course.running > 0 {
        let Ok(result) = done.recv_timeout(end.saturating_duration_since(Instant::now())) else {
            break;
        };
        course.running -= 1;
        course.failures.extend(result);
    }
}

/// Opens one connection per stream before the clock starts. A HEAD request does that, and the
/// connection stays open for the first real request. Its HTTP status does not matter.
fn connect_all(system: &System, transfer: &Transfer) -> Result<Vec<Agent>, String> {
    let url = match &transfer.server.kind {
        ServerKind::DownloadSized { url } => url.replace("{bytes}", "0"),
        ServerKind::DownloadRange { url, .. } | ServerKind::Upload { url } => url.clone(),
    };
    let (sender, receiver) = mpsc::channel();
    let mut waiting: Vec<Option<Agent>> = Vec::new();
    for number in 0..transfer.streams {
        let agent = super::http_agent(CONNECT_LIMIT);
        let (worker, sender, url) = (agent.clone(), sender.clone(), url.clone());
        waiting.push(Some(agent));
        thread::spawn(move || {
            let error = worker.head(&url).call().err().filter(is_unreachable);
            let _ = sender.send((number, error.map(|e| describe(&e))));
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
            Some(text) => error = Some(text),
        }
    }
    close(waiting.into_iter().flatten().collect());
    if system.stopped() {
        close(agents);
        return Err("stopped".into());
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

fn describe(error: &ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(code) => format!("HTTP {code}"),
        ureq::Error::Timeout(_) => "timed out".into(),
        ureq::Error::HostNotFound => "host name not found".into(),
        other => other.to_string(),
    }
}

/// What all streams of one phase share.
struct Job {
    kind: ServerKind,
    start: Instant,
    max_duration: Duration,
    request_size: u64,
    /// Bytes that no request has taken yet. Keeps the total below the limit.
    unclaimed: AtomicU64,
    moved: AtomicU64,
    stop: AtomicBool,
}

impl Job {
    fn new(transfer: &Transfer, streams: usize) -> Self {
        // One request per stream if possible: every further one costs a round trip without data.
        let share = transfer.max_bytes.div_ceil(streams.max(1) as u64);
        Job {
            kind: transfer.server.kind.clone(),
            start: Instant::now(),
            max_duration: transfer.max_duration,
            request_size: share.min(MAX_REQUEST),
            unclaimed: AtomicU64::new(transfer.max_bytes),
            moved: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        }
    }

    fn time_left(&self) -> Duration {
        self.max_duration.saturating_sub(self.start.elapsed())
    }

    fn is_over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.time_left().is_zero()
    }

    fn claim(&self, most: u64) -> Option<u64> {
        let take = |left: u64| (left > 0).then(|| left - left.min(most));
        let left = self
            .unclaimed
            .try_update(Ordering::Relaxed, Ordering::Relaxed, take)
            .ok()?;
        Some(left.min(most))
    }

    fn give_back(&self, bytes: u64) {
        self.unclaimed.fetch_add(bytes, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Failure {
    /// The server said no.
    Refused(String),
    Broken(String),
}

impl Failure {
    fn text(&self) -> &str {
        match self {
            Failure::Refused(text) | Failure::Broken(text) => text,
        }
    }
}

impl From<ureq::Error> for Failure {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::StatusCode(_) => Failure::Refused(describe(&error)),
            _ => Failure::Broken(describe(&error)),
        }
    }
}

/// Sends one request after the other until a limit is reached.
fn stream(job: &Job, agent: &Agent) -> Option<Failure> {
    let is_upload = matches!(job.kind, ServerKind::Upload { .. });
    let mut strikes = 0;
    while !job.is_over() {
        let bytes = match &job.kind {
            ServerKind::DownloadRange { file_bytes, .. } => job.request_size.min(*file_bytes),
            _ => job.request_size,
        };
        let bytes = job.claim(bytes)?;
        let mut moved = 0;
        let result = request(job, agent, bytes, &mut moved);
        job.give_back(bytes - moved);
        let answered = result.is_ok();
        let failure = match result {
            Err(refused @ Failure::Refused(_)) => return Some(refused),
            Err(_) if job.is_over() => return None,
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
    None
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
            receive(job, response, bytes, moved)
        }
        ServerKind::Upload { url } => {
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

#[derive(Debug, Clone, PartialEq)]
struct Course {
    /// Starts at zero, ends when the phase ended.
    points: Vec<Point>,
    failures: Vec<Failure>,
    /// All bytes were moved and, for an upload, answered.
    complete: bool,
    /// Streams that had not ended yet.
    running: usize,
}

/// Records the progress until all streams are done or the time is up.
fn watch(system: &System, job: &Job, done: &Receiver<Option<Failure>>, streams: usize) -> Course {
    let slice = MIN_SLICE.max(job.max_duration / MAX_SLICES);
    let now = || Point {
        at: job.start.elapsed(),
        bytes: job.moved.load(Ordering::Relaxed),
    };
    let mut points = vec![Point {
        at: Duration::ZERO,
        bytes: 0,
    }];
    let mut failures = Vec::new();
    let mut running = streams;
    let mut next = slice;
    while running > 0 && !job.time_left().is_zero() && !system.stopped() {
        let wait = next
            .min(job.max_duration)
            .saturating_sub(job.start.elapsed());
        match done.recv_timeout(wait) {
            Ok(result) => {
                running -= 1;
                failures.extend(result);
            }
            Err(RecvTimeoutError::Timeout) => {
                let point = now();
                points.push(point);
                while next <= point.at {
                    next += slice;
                }
            }
            // Only possible when a stream crashed.
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let end = now();
    if points.last().is_some_and(|p| p.at < end.at) {
        points.push(end);
    }
    let complete =
        running == 0 && failures.is_empty() && job.unclaimed.load(Ordering::Relaxed) == 0;
    Course {
        points,
        failures,
        complete,
        running,
    }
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
    // An upload counts before the server has answered, so a failure makes the count worthless.
    let unproven = phase == Phase::Upload && (!course.failures.is_empty() || is_stuck(course));
    let broken_off = !course.complete && end.at < max_duration && end.at < MIN_BROKEN;
    if unproven || broken_off {
        return Err(reason("the server stopped answering"));
    }
    let mut mbps = rate_after(&course.points, warm_up(end.at));
    let mut points = course.points.clone();
    if phase == Phase::Upload && course.complete {
        // The socket buffers took much of a small upload during the warm-up. The time up to
        // the answer of the server is exact, so the rate over everything is a safe lower limit.
        let whole = rate_after(&course.points, Duration::ZERO);
        mbps = whole.map(|w| mbps.map_or(w, |m| m.max(w)));
        cut_wait_for_answer(&mut points);
    }
    let mbps = mbps.ok_or_else(|| reason("no data after the warm-up"))?;
    merge_short_end(&mut points);
    Ok(Report {
        mbps,
        jitter_mbps: jitter(&points, warm_up(end.at)),
        bytes: i64::try_from(end.bytes).unwrap_or(i64::MAX),
        ms: end.at.as_millis() as i64,
        samples: samples(&thin_out(&points, MAX_STORED), phase),
    })
}

/// Nothing was handed out in the last quarter and no answer came: the bytes only filled the
/// socket buffers.
fn is_stuck(course: &Course) -> bool {
    let Some(end) = course.points.last().filter(|_| !course.complete) else {
        return false;
    };
    rate_after(&course.points, end.at * 3 / 4).is_none()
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
    (bytes > 0.0 && seconds > 0.0).then(|| bytes * 8.0 / 1e6 / seconds)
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

fn jitter(points: &[Point], warm_up: Duration) -> Option<f64> {
    let rates: Vec<f64> = points
        .windows(2)
        .filter(|w| w[0].at >= warm_up)
        .map(slice_rate)
        .collect();
    maths::standard_deviation(&rates)
}

/// While the last bytes are in the socket buffers nothing more is counted. That is not a
/// standstill of the line.
fn cut_wait_for_answer(points: &mut Vec<Point>) {
    while matches!(points[..], [.., a, b] if a.bytes == b.bytes) {
        points.pop();
    }
}

/// The last slice can be tiny, and its rate would be noise.
fn merge_short_end(points: &mut Vec<Point>) {
    if let [.., _, b, c] = points[..]
        && c.at - b.at < MIN_SLICE / 2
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

fn samples(points: &[Point], phase: Phase) -> Vec<ThroughputSample> {
    points
        .windows(2)
        .map(|w| ThroughputSample {
            phase,
            t_ms: w[1].at.as_millis() as i64,
            mbps: slice_rate(w),
        })
        .collect()
}

#[cfg(test)]
mod tests;
