// SPDX-License-Identifier: GPL-3.0-or-later

//! The collector loop: one check per hour, one ping per minute in between.

use std::any::Any;
use std::fs::{File, TryLockError};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use scsc_core::pulse::{OutageEvent, OutageFinder};
use scsc_core::{Measurement, Pulse};

use crate::failed;
use crate::measure::Outcome;
use crate::plan::{Limits, Plan};
use crate::report::{self, Terminal};
use crate::schedule::{Action, PulseSchedule, Scheduler, relevant_since};
use crate::store::{Cleanup, Store, StoreError};

/// No ping this shortly before a check, so that its answer is there when the check starts.
const QUIET_BEFORE_CHECK: Duration = Duration::from_secs(5);
/// Time between two tries after a database error.
const RETRY: Duration = Duration::from_secs(60);
/// A locked database must not keep the program from ending.
const DATABASE_PATIENCE: Duration = Duration::from_secs(1);
/// Time a running check gets to end by itself after Ctrl-C.
const GRACE: Duration = Duration::from_millis(1_500);
/// Checks kept in memory while the database cannot be written: two days.
const MAX_UNSTORED: usize = 48;
/// Pulses kept in memory while the database cannot be written: about a week.
const MAX_UNSTORED_PULSES: usize = 10_000;

/// Sends the pings of the watch. Made in the thread that uses it.
pub type Ping = Box<dyn FnMut() -> Pulse>;

pub type Measure = fn(&Plan, &AtomicBool) -> Option<Outcome>;

/// The two parts that need the network. Tests use fakes.
#[derive(Clone, Copy)]
pub struct Engine {
    /// `None` when the flag was set and the check ended early.
    pub measure: Measure,
    pub pulser: fn() -> Ping,
}

/// Set once by SIGINT or SIGTERM; wakes up whoever waits.
#[derive(Default)]
pub struct Stop {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Stop {
    pub fn set(&self) {
        *self.set.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    /// Waits, and returns true as soon as the program should end.
    pub fn wait(&self, time: Duration) -> bool {
        let guard = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = self.changed.wait_timeout_while(guard, time, |set| !*set);
        *waited.unwrap_or_else(PoisonError::into_inner).0
    }
}

/// Held as long as the collector runs. The system frees it even after a crash.
pub struct CollectorLock(#[expect(dead_code, reason = "keeps the lock")] Held);

impl CollectorLock {
    /// `None` when another collector has it.
    pub fn acquire(db: &Path) -> Result<Option<Self>, StoreError> {
        // `scsc status` takes the lock for a moment, so one failure means little.
        Ok(lock(db, ".lock", 5)?.map(Self))
    }
}

/// Held during each check, by `run` and `once`: two at the same time would measure each
/// other.
pub struct CheckLock(#[expect(dead_code, reason = "keeps the lock")] Held);

struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // Closing is not enough: a program that is just being started, such as ping, has a
        // copy of the open file for a moment.
        let _ = self.0.unlock();
    }
}

impl CheckLock {
    /// `None` when another check is running.
    pub fn acquire(db: &Path) -> Result<Option<Self>, StoreError> {
        // The collector takes the lock for a moment to see whether it is free.
        Ok(lock(db, ".check.lock", 5)?.map(Self))
    }

    /// The same without waiting.
    pub fn try_acquire(db: &Path) -> Result<Option<Self>, StoreError> {
        Ok(lock(db, ".check.lock", 1)?.map(Self))
    }
}

fn check_runs(db: &Path) -> bool {
    matches!(CheckLock::try_acquire(db), Ok(None))
}

/// An error names the lock file.
fn lock(db: &Path, ending: &str, tries: u32) -> Result<Option<Held>, StoreError> {
    // One database can have several names, for example through a link.
    let path = db.canonicalize();
    let mut path = path
        .map_err(|e| StoreError::Io(db.into(), e))?
        .into_os_string();
    path.push(ending);
    lock_file(Path::new(&path), tries).map_err(|e| StoreError::Io(path.into(), e))
}

fn lock_file(path: &Path, tries: u32) -> io::Result<Option<Held>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    for left in (0..tries).rev() {
        match file.try_lock() {
            Ok(()) => return Ok(Some(Held(file))),
            Err(TryLockError::WouldBlock) if left > 0 => thread::sleep(Duration::from_millis(50)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// The world around the loop. Tests replace it to simulate weeks.
pub trait Host {
    fn now_ms(&self) -> i64;
    /// True when the program should end.
    fn wait(&mut self, time: Duration) -> bool;
    /// `None` when the program should end.
    fn check(&mut self, plan: &Plan) -> Option<Outcome>;
    /// Starts one ping of the watch and does not wait for it.
    fn start_pulse(&mut self);
    fn finished_pulses(&mut self) -> Vec<Pulse>;
    /// Tells about a finished check.
    fn result(&mut self, m: &Measurement);
    fn log(&mut self, line: &str);
    fn warn(&mut self, line: &str);
}

pub struct Collector<H> {
    host: H,
    store: Store,
    scheduler: Scheduler,
    watch: Option<PulseSchedule>,
    outages: OutageFinder,
    limits: Limits,
    rng: fastrand::Rng,
    /// Results that wait for the database, with the time under which they began.
    unstored: Vec<(i64, Outcome)>,
    unstored_pulses: Vec<Pulse>,
    retry_at: i64,
    /// The last database problem, so that it is told once and not every minute.
    trouble: Option<String>,
    announced: bool,
    /// Another check holds the lock, and that has been told.
    waits_for_other: bool,
    /// Start marks of checks that this run made or has taken care of already.
    known_marks: Vec<i64>,
    checks: usize,
    /// Results that memory had no room for.
    lost_checks: usize,
    lost_pulses: usize,
}

impl<H: Host> Collector<H> {
    pub fn new(host: H, store: Store, limits: Limits, watch: bool, mut rng: fastrand::Rng) -> Self {
        let now = host.now_ms();
        // From here on Ctrl-C must not wait long. It fails only for a time that is too long.
        let _ = store.set_patience(DATABASE_PATIENCE);
        let gateway_answers = store.gateway_answers(now, now).unwrap_or(false);
        Self {
            host,
            store,
            scheduler: Scheduler::new(rng.fork()),
            watch: watch.then(|| PulseSchedule::new(rng.fork())),
            outages: OutageFinder::new(gateway_answers),
            limits,
            rng,
            unstored: Vec::new(),
            unstored_pulses: Vec::new(),
            retry_at: i64::MIN,
            trouble: None,
            announced: false,
            waits_for_other: false,
            known_marks: Vec::new(),
            checks: 0,
            lost_checks: 0,
            lost_pulses: 0,
        }
    }

    /// Runs until the host says stop. Returns the number of checks. Call it only while
    /// holding the `CollectorLock`.
    pub fn run(&mut self) -> usize {
        while !self.step() {}
        self.receive_pulses();
        self.retry_at = i64::MIN;
        self.store_waiting();
        self.checks
    }

    /// An error when results are lost with the end of the program.
    pub fn all_stored(&self) -> Result<(), String> {
        let checks = self.lost_checks + self.unstored.len();
        let pings = self.lost_pulses + self.unstored_pulses.len();
        match checks + pings {
            0 => Ok(()),
            _ => Err(format!(
                "{checks} check(s) and {pings} ping(s) could not be stored"
            )),
        }
    }

    /// Tells once when another check is running. When none is, looks for interrupted ones.
    fn look_for_other_checks(&mut self) {
        // Held while the marks are read, so that no other check can begin in between.
        let lock = CheckLock::try_acquire(self.store.path());
        if matches!(lock, Ok(None)) {
            if !std::mem::replace(&mut self.waits_for_other, true) {
                self.host.log(
                    "Another check is running (scsc once). No checks and no pings until it ends.",
                );
            }
            return;
        }
        self.waits_for_other = false;
        self.recover();
    }

    /// Checks that were cut off by a crash or by the end of their program are failed checks,
    /// not missing ones. Call it only while no other check is running.
    fn recover(&mut self) {
        // No message about an error: planning the next check reads the same table and tells it.
        let interrupted = self.store.interrupted().unwrap_or_default();
        for began in interrupted {
            if self.known_marks.contains(&began) {
                continue;
            }
            self.known_marks.push(began);
            let time = report::local_time(began);
            self.host.log(&format!(
                "The check of {time} was interrupted; it counts as failed."
            ));
            let outcome = failed::outcome(began, began, "interrupted".into());
            self.unstored.push((began, outcome));
        }
    }

    /// True when the program should end.
    fn step(&mut self) -> bool {
        self.receive_pulses();
        self.look_for_other_checks();
        self.store_waiting();
        let now = self.host.now_ms();
        let action = self.scheduler.tick(now);
        if let Action::Sleep(until_check) = action {
            let time = self.watch(now, until_check);
            return self.host.wait(time);
        }
        let _lock = if action == Action::Check {
            let lock = CheckLock::acquire(self.store.path());
            match self.note_database("lock the check", lock) {
                // Then this moment has passed, and the next step plans again.
                Some(None) => return self.host.wait(RETRY),
                // Without a lock file, measuring is still better than not measuring.
                lock => lock.flatten(),
            }
        } else {
            None
        };
        let starts = self.store.starts_since(relevant_since(now));
        let Some(starts) = self.note_database("plan the next check", starts) else {
            return self.host.wait(RETRY);
        };
        if action == Action::Check && self.scheduler.may_check(now, &starts) {
            return self.check(now);
        }
        let missed = self.scheduler.missed(now, &starts);
        let time = report::local_time(self.scheduler.plan(now, &starts));
        if !std::mem::replace(&mut self.announced, true) {
            self.host
                .log(&format!("Next check: {time}, then once in every hour"));
        } else if let Some(missed) = missed {
            // Else nothing explains an hour without a check.
            self.host.log(&format!(
                "The check planned for {} did not run, for example because the computer slept. \
                 Next check: {time}",
                report::local_time(missed)
            ));
        }
        self.host.wait(Duration::ZERO)
    }

    /// Pings if it is time to. Returns how long the loop may sleep.
    fn watch(&mut self, now: i64, until_check: Duration) -> Duration {
        let Some(watch) = &mut self.watch else {
            return until_check;
        };
        match watch.tick(now) {
            Some(until_pulse) => until_pulse.min(until_check),
            None => {
                if until_check >= QUIET_BEFORE_CHECK && !check_runs(self.store.path()) {
                    self.host.start_pulse();
                }
                // Come back soon for the answer.
                until_check.min(Duration::from_secs(2))
            }
        }
    }

    fn check(&mut self, now: i64) -> bool {
        self.scheduler.started(now);
        self.known_marks.push(now);
        let begun = self.store.begin_check(now);
        self.note_database("write down the start of the check", begun);
        let plan = Plan::random(&mut self.rng, &self.limits);
        let Some(outcome) = self.host.check(&plan) else {
            self.host
                .log("The running check was cut off. The next start stores it as failed.");
            return true;
        };
        self.checks += 1;
        self.host.result(&outcome.measurement);
        self.unstored.push((now, outcome));
        if self.unstored.len() > MAX_UNSTORED {
            self.unstored.remove(0);
            self.lost_checks += 1;
            self.host
                .warn("the oldest check that waited for the database is lost");
        }
        self.retry_at = i64::MIN;
        false
    }

    fn receive_pulses(&mut self) {
        for pulse in self.host.finished_pulses() {
            if let Some(event) = self.outages.push(&pulse) {
                self.host.log(&outage_line(&event));
            }
            self.unstored_pulses.push(pulse);
        }
        let too_many = self
            .unstored_pulses
            .len()
            .saturating_sub(MAX_UNSTORED_PULSES);
        self.unstored_pulses.drain(..too_many);
        self.lost_pulses += too_many;
    }

    /// Whatever cannot be stored stays in memory for the next try.
    fn store_waiting(&mut self) {
        let now = self.host.now_ms();
        let wait = RETRY.as_millis() as i64;
        // The second part: the clock was set back.
        if now < self.retry_at && self.retry_at - now <= wait {
            return;
        }
        while let Some((began, outcome)) = self.unstored.first() {
            let stored = self.store.finish_check(*began, outcome);
            if !self.note_stored("store a check", stored) {
                self.retry_at = now + wait;
                return;
            }
            self.unstored.remove(0);
        }
        if !self.unstored_pulses.is_empty() {
            let stored = self.store.insert_pulses(&self.unstored_pulses);
            if self.note_stored("store the every-minute pings", stored) {
                self.unstored_pulses.clear();
            } else {
                self.retry_at = now + wait;
            }
        }
    }

    fn note_stored(&mut self, task: &str, result: Result<Cleanup, StoreError>) -> bool {
        let Some(cleanup) = self.note_database(task, result) else {
            return false;
        };
        if let Some(line) = report::cleanup(&cleanup) {
            self.host.log(&line);
        }
        if let Some(warning) = &cleanup.warning {
            self.host.warn(warning);
        }
        true
    }

    fn note_database<T>(&mut self, task: &str, result: Result<T, StoreError>) -> Option<T> {
        match result {
            Ok(value) => {
                if self.trouble.as_ref().is_some_and(|t| t.starts_with(task)) {
                    self.trouble = None;
                    self.host.log("The database works again.");
                }
                Some(value)
            }
            Err(e) => {
                let trouble = format!("{task}: {e}");
                if self.trouble.as_ref() != Some(&trouble) {
                    self.host
                        .warn(&format!("could not {trouble}. Will try again."));
                    self.trouble = Some(trouble);
                }
                None
            }
        }
    }
}

fn outage_line(event: &OutageEvent) -> String {
    match event {
        OutageEvent::Started { first_lost_ms } => format!(
            "Outage: no answer from the internet since {}",
            report::local_time(*first_lost_ms)
        ),
        OutageEvent::Ended(outage) => format!("Outage over: {}", report::outage(outage)),
    }
}

/// The real clock, network and output.
pub struct System {
    stop: Arc<Stop>,
    measure: Measure,
    pulses: Option<PulseWorker>,
    terminal: Terminal,
}

impl System {
    pub fn new(engine: Engine, stop: Arc<Stop>, watch: bool, terminal: Terminal) -> Self {
        Self {
            stop,
            measure: engine.measure,
            pulses: watch.then(|| PulseWorker::start(engine.pulser)),
            terminal,
        }
    }

    /// Runs the check in this new thread.
    fn check_in(&mut self, thread: thread::Builder, plan: &Plan) -> Option<Outcome> {
        let (measure, plan) = (self.measure, plan.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        // In its own thread, so that the program can end even if the check hangs.
        let worker = match thread.spawn(move || guarded(measure, &plan, &flag)) {
            Ok(worker) => worker,
            // No room for a thread now. The next check may have it.
            Err(e) => {
                let reason = format!("the check could not start: {e}");
                return Some(failed::outcome(now_ms(), now_ms(), reason));
            }
        };
        while !worker.is_finished() {
            if self.stop.wait(Duration::from_millis(50)) {
                cancel.store(true, Ordering::Relaxed);
                let end = Instant::now() + GRACE;
                while !worker.is_finished() && Instant::now() < end {
                    thread::sleep(Duration::from_millis(10));
                }
                break;
            }
        }
        if !worker.is_finished() {
            return None;
        }
        worker.join().ok().flatten()
    }
}

/// Runs a check. A panic in it becomes a failed check.
pub fn guarded(measure: Measure, plan: &Plan, cancel: &AtomicBool) -> Option<Outcome> {
    let started = now_ms();
    catch_unwind(AssertUnwindSafe(|| measure(plan, cancel))).unwrap_or_else(|panic| {
        let reason = format!("the check crashed: {}", panic_text(&*panic));
        Some(failed::outcome(started, now_ms(), reason))
    })
}

fn panic_text(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("unknown reason")
}

impl Host for System {
    fn now_ms(&self) -> i64 {
        now_ms()
    }

    fn wait(&mut self, time: Duration) -> bool {
        self.stop.wait(time)
    }

    fn check(&mut self, plan: &Plan) -> Option<Outcome> {
        self.check_in(thread::Builder::new(), plan)
    }

    fn start_pulse(&mut self) {
        if let Some(worker) = &self.pulses {
            // Full: the last ping is still under way. Then this minute has none.
            let _ = worker.orders.try_send(());
        }
    }

    fn finished_pulses(&mut self) -> Vec<Pulse> {
        self.pulses
            .iter()
            .flat_map(|worker| worker.results.try_iter())
            .collect()
    }

    fn result(&mut self, m: &Measurement) {
        self.terminal.print(&self.terminal.check_line(m));
    }

    fn log(&mut self, line: &str) {
        self.terminal.print(line);
    }

    fn warn(&mut self, line: &str) {
        self.terminal.warn(line);
    }
}

/// A thread of its own, because a lost ping takes seconds to find out.
struct PulseWorker {
    orders: SyncSender<()>,
    results: Receiver<Pulse>,
}

impl PulseWorker {
    fn start(pulser: fn() -> Ping) -> Self {
        let (orders, inbox) = sync_channel(0);
        let (outbox, results) = channel();
        thread::spawn(move || {
            let mut ping = pulser();
            while inbox.recv().is_ok() {
                match catch_unwind(AssertUnwindSafe(&mut ping)) {
                    // Nobody listens any more once the program ends.
                    Ok(pulse) => drop(outbox.send(pulse)),
                    // Its state may be broken: start over.
                    Err(_) => ping = pulser(),
                }
            }
        });
        Self { orders, results }
    }
}

pub fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{HOUR, MIN_GAP};
    use crate::store::Db;
    use crate::testutil::{full, pulser};
    use scsc_core::PulseReply;

    const T0: i64 = 500_000 * HOUR;
    const CHECK_MS: i64 = 45_000;

    #[derive(Default)]
    struct Fake {
        now: i64,
        end: i64,
        /// Internet is away in this time.
        outage: std::ops::Range<i64>,
        checks: Vec<i64>,
        pulses: Vec<i64>,
        answers: Vec<Pulse>,
        logs: Vec<String>,
        warnings: Vec<String>,
        stop_in_check: bool,
        /// Called in each wait, for example to disturb the database.
        disturb: Option<Box<dyn FnMut(i64)>>,
    }

    impl Host for Fake {
        fn now_ms(&self) -> i64 {
            self.now
        }
        fn wait(&mut self, time: Duration) -> bool {
            self.now += time.as_millis() as i64;
            if let Some(disturb) = &mut self.disturb {
                disturb(self.now);
            }
            self.now >= self.end
        }
        fn check(&mut self, _plan: &Plan) -> Option<Outcome> {
            let start = self.now;
            self.checks.push(start);
            self.now += CHECK_MS;
            (!self.stop_in_check).then(|| full(start))
        }
        fn result(&mut self, m: &Measurement) {
            self.logs.push(format!("check {}", m.started_at_ms));
        }
        fn start_pulse(&mut self) {
            self.pulses.push(self.now);
            let internet = if self.outage.contains(&self.now) {
                PulseReply::Lost
            } else {
                PulseReply::Ms(12.0)
            };
            self.answers.push(Pulse {
                at_ms: self.now,
                gateway: PulseReply::Ms(1.0),
                isp_hop: PulseReply::Ms(5.0),
                internet,
                computer: scsc_core::Computer::default(),
            });
        }
        fn finished_pulses(&mut self) -> Vec<Pulse> {
            std::mem::take(&mut self.answers)
        }
        fn log(&mut self, line: &str) {
            self.logs.push(line.into());
        }
        fn warn(&mut self, line: &str) {
            self.warnings.push(line.into());
        }
    }

    fn collector(dir: &Path, host: Fake, watch: bool) -> Collector<Fake> {
        let store = Store::open(&dir.join("t.db"), None).unwrap();
        let rng = fastrand::Rng::with_seed(11);
        Collector::new(host, store, Limits::default(), watch, rng)
    }

    fn fake(hours: i64) -> Fake {
        Fake {
            now: T0,
            end: T0 + hours * HOUR,
            ..Fake::default()
        }
    }

    #[test]
    fn two_weeks_give_one_stored_check_per_hour() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(14 * 24), false);
        c.run();
        let starts = c.store.starts_since(0).unwrap();
        assert_eq!(starts, c.host.checks);
        let hours: Vec<i64> = starts.iter().map(|s| (s - T0) / HOUR).collect();
        assert_eq!(hours, (0..14 * 24).collect::<Vec<_>>());
        assert!(starts.windows(2).all(|w| w[1] - w[0] >= MIN_GAP));
        // One line per check, and the time of the first one.
        assert_eq!(c.host.logs.len(), starts.len() + 1);
        let first = report::local_time(starts[0]);
        assert!(c.host.logs[0].contains(&format!("Next check: {first}")));
        assert!(c.host.pulses.is_empty() && c.host.warnings.is_empty());
    }

    #[test]
    fn watch_rests_during_checks_and_does_not_delay_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(48), true);
        c.run();
        assert_eq!(c.host.checks.len(), 48);
        // Same seed without the watch: exactly the same moments.
        let other = tempfile::tempdir().unwrap();
        let mut without = collector(other.path(), fake(48), false);
        without.run();
        assert_eq!(without.host.checks, c.host.checks);

        let pulses = &c.host.pulses;
        for check in &c.host.checks {
            let quiet = check - 4_999..check + CHECK_MS;
            assert!(pulses.iter().all(|p| !quiet.contains(p)));
        }
        let mut minutes: Vec<i64> = pulses.iter().map(|p| p / 60_000).collect();
        minutes.dedup();
        assert_eq!(minutes.len(), pulses.len());
        // A check costs the watch two minutes at most.
        assert!(pulses.len() >= 48 * 57, "{}", pulses.len());
        let stored: u32 = {
            let all = c.store.pulses(None, None).unwrap();
            all.buckets.iter().map(|b| b.internet.sent).sum()
        };
        assert_eq!(stored as usize, pulses.len());
    }

    #[test]
    fn only_start_and_end_of_an_outage_are_logged() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = fake(1);
        host.outage = T0 + 5 * 60_000..T0 + 15 * 60_000;
        let mut c = collector(dir.path(), host, true);
        c.run();
        let logs: Vec<_> = c.host.logs.iter().filter(|l| l.contains("utage")).collect();
        assert_eq!(logs.len(), 2, "{logs:?}");
        assert!(logs[0].contains("Outage: no answer"));
        assert!(logs[1].contains("Outage over") && logs[1].contains("router answered"));
    }

    #[test]
    fn interrupted_check_is_stored_as_failed_and_not_repeated() {
        for seed in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let mut host = fake(3);
            host.stop_in_check = true;
            let mut c = collector(dir.path(), host, false);
            c.scheduler = Scheduler::new(fastrand::Rng::with_seed(seed));
            assert_eq!(c.run(), 0);
            let began = c.host.checks[0];
            assert_eq!(c.store.info().unwrap().count, 0);
            assert_eq!(c.store.interrupted().unwrap(), [began]);
            drop(c);

            // Started again a moment later, in the same hour.
            let mut host = fake(3);
            host.now = began + 1_000;
            let mut c = collector(dir.path(), host, false);
            assert_eq!(c.run(), 2);
            let all = c.store.range(None, None).unwrap();
            assert_eq!(all[0].started_at_ms, began);
            assert_eq!(all[0].status, scsc_core::Status::Failed);
            assert_eq!(all[0].error.as_deref(), Some("interrupted"));
            let hours: Vec<i64> = all.iter().map(|m| (m.started_at_ms - T0) / HOUR).collect();
            assert_eq!(hours, [0, 1, 2]);
            assert!(c.store.interrupted().unwrap().is_empty());
            assert!(c.host.logs[0].contains("was interrupted"));
        }
    }

    #[test]
    fn a_missed_moment_is_told_with_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(5), false);
        c.step();
        let missed = c.host.logs[0]
            .strip_prefix("Next check: ")
            .and_then(|l| l.split_once(','))
            .unwrap()
            .0
            .to_string();
        // The computer sleeps until the third hour.
        c.host.now = T0 + 2 * HOUR + 10 * 60_000;
        c.run();
        let hours: Vec<i64> = c.host.checks.iter().map(|s| (s - T0) / HOUR).collect();
        assert_eq!(hours, [2, 3, 4]);
        let next = report::local_time(c.host.checks[0]);
        let told = format!(
            "The check planned for {missed} did not run, for example because the computer slept. \
             Next check: {next}"
        );
        assert_eq!(c.host.logs[1], told);
        // Once, and never for a check that ran.
        assert_eq!(c.host.logs.len(), 2 + 3, "{:?}", c.host.logs);
    }

    // REQ-001
    #[test]
    fn a_moment_that_a_check_by_hand_took_is_not_missed() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(3), false);
        c.step();
        c.store.insert(&full(T0 + 1000)).unwrap();
        // The check by hand held the lock until the planned moment was over.
        c.host.now = T0 + HOUR + 60_000;
        c.run();
        assert!(!c.host.checks.is_empty());
        let logs = &c.host.logs;
        assert!(!logs.iter().any(|l| l.contains("did not run")), "{logs:?}");
    }

    #[test]
    fn check_by_hand_takes_the_place_of_the_hour() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut host = fake(4);
        let mut done = false;
        host.disturb = Some(Box::new(move |now| {
            if !done && now >= T0 + 2 * HOUR {
                done = true;
                let mut store = Store::open(&path, None).unwrap();
                store.insert(&full(now)).unwrap();
            }
        }));
        let mut c = collector(dir.path(), host, false);
        c.run();
        let hours: Vec<i64> = c.host.checks.iter().map(|s| (s - T0) / HOUR).collect();
        assert_eq!(hours, [0, 1, 3]);
        assert_eq!(c.store.info().unwrap().count, 4);
    }

    #[test]
    fn results_wait_in_memory_while_the_database_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(3), true);
        c.store.break_inserts(true);
        c.run();
        assert_eq!(c.store.info().unwrap().count, 0);
        assert_eq!(c.unstored.len(), 3);
        // Told a few times, not once a minute for three hours.
        assert!(
            (2..12).contains(&c.host.warnings.len()),
            "{:?}",
            c.host.warnings
        );
        assert!(c.host.warnings.iter().any(|w| w.contains("Will try again")));
        c.store.break_inserts(false);
        c.host.end += HOUR;
        c.run();
        assert_eq!(c.store.starts_since(0).unwrap(), c.host.checks);
        assert_eq!(c.host.checks.len(), 4);
        assert!(c.unstored.is_empty() && c.unstored_pulses.is_empty());
        assert!(c.host.logs.iter().any(|l| l.contains("works again")));
    }

    #[test]
    fn waiting_check_is_stored_a_minute_later_not_an_hour_later() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(1), false);
        c.store.break_inserts(true);
        while c.unstored.is_empty() {
            c.step();
        }
        c.step();
        c.store.break_inserts(false);
        let repaired = c.host.now;
        while !c.unstored.is_empty() {
            c.step();
        }
        assert!(c.host.now - repaired <= 75_000);
        assert_eq!(c.store.info().unwrap().count, 1);
    }

    #[test]
    fn a_clock_that_is_set_back_does_not_delay_the_next_try() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(1), false);
        c.store.break_inserts(true);
        while c.unstored.is_empty() {
            c.step();
        }
        c.store_waiting();
        c.store.break_inserts(false);
        // Without the change of the clock it is too early.
        c.store_waiting();
        assert_eq!(c.unstored.len(), 1);
        c.host.now -= HOUR;
        c.store_waiting();
        assert!(c.unstored.is_empty());
    }

    #[test]
    fn memory_keeps_the_last_48_checks() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(50), false);
        c.store.break_inserts(true);
        c.run();
        let kept: Vec<i64> = c
            .unstored
            .iter()
            .map(|(_, o)| o.measurement.started_at_ms)
            .collect();
        assert_eq!(kept, c.host.checks[2..]);
        let lost = c
            .host
            .warnings
            .iter()
            .filter(|w| w.contains("is lost"))
            .count();
        assert_eq!(lost, 2);
        // Also those that memory had no room for.
        let error = c.all_stored().unwrap_err();
        assert_eq!(error, "50 check(s) and 0 ping(s) could not be stored");
    }

    #[test]
    fn pings_that_could_not_be_stored_are_an_error_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(1), true);
        c.store.break_inserts(true);
        c.run();
        let error = c.all_stored().unwrap_err();
        let pings = c.host.pulses.len();
        assert_eq!(
            error,
            format!("1 check(s) and {pings} ping(s) could not be stored")
        );
        c.store.break_inserts(false);
        c.run();
        assert_eq!(c.all_stored(), Ok(()));
    }

    #[test]
    fn unreadable_database_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(2), false);
        let other = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
        other
            .execute_batch("ALTER TABLE started RENAME TO away")
            .unwrap();
        let mut waits = 0;
        c.host.disturb = Some(Box::new(move |_| {
            waits += 1;
            if waits == 5 {
                other
                    .execute_batch("ALTER TABLE away RENAME TO started")
                    .unwrap();
            }
        }));
        c.run();
        assert_eq!(c.store.info().unwrap().count, 2);
        assert!(
            c.host
                .warnings
                .iter()
                .any(|w| w.contains("plan the next check"))
        );
    }

    #[test]
    fn failed_clean_up_is_told_and_the_check_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("t.db"), None).unwrap();
        let old: Vec<_> = (0..30).map(full).collect();
        store.insert_all(&old).unwrap();
        drop(store);
        let mut store = Store::open(&dir.path().join("t.db"), Some(1)).unwrap();
        store.break_compaction();
        let rng = fastrand::Rng::with_seed(1);
        let mut c = Collector::new(fake(1), store, Limits::default(), false, rng);
        c.run();
        // The oldest 4 of 31 are gone, the new one is there.
        assert_eq!(c.store.info().unwrap().count, 27);
        assert_eq!(c.store.starts_since(T0).unwrap(), c.host.checks);
        let warnings = &c.host.warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("could not reduce the database size"));
    }

    #[test]
    fn reached_size_limit_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.db"), Some(1)).unwrap();
        let rng = fastrand::Rng::with_seed(1);
        let mut c = Collector::new(fake(2), store, Limits::default(), false, rng);
        c.run();
        let told = |l: &&String| l.contains("deleted the oldest 1 checks");
        assert_eq!(c.host.logs.iter().filter(told).count(), 1);
    }

    fn system(engine: Engine, stop: Arc<Stop>, watch: bool) -> System {
        System::new(engine, stop, watch, Terminal { colour: false })
    }

    fn plan() -> Plan {
        Plan::random(&mut fastrand::Rng::new(), &Limits::default())
    }

    #[test]
    fn without_the_watch_there_are_no_pings() {
        let engine = Engine {
            measure: |_, _| None,
            pulser: || panic!("nobody asked for pings"),
        };
        let mut system = system(engine, Arc::default(), false);
        system.start_pulse();
        assert!(system.finished_pulses().is_empty());
    }

    #[test]
    fn stop_ends_a_check_promptly_even_if_it_hangs() {
        fn polite(_: &Plan, cancel: &AtomicBool) -> Option<Outcome> {
            while !cancel.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(5));
            }
            None
        }
        fn hanging(_: &Plan, _: &AtomicBool) -> Option<Outcome> {
            thread::sleep(Duration::from_secs(20));
            None
        }
        for (measure, limit_ms) in [(polite as fn(&_, &_) -> _, 1_000), (hanging, 3_000)] {
            let stop = Arc::new(Stop::default());
            let engine = Engine { measure, pulser };
            let mut system = system(engine, stop.clone(), false);
            let begin = Instant::now();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                stop.set();
            });
            assert_eq!(system.check(&plan()), None);
            assert!(system.wait(Duration::from_secs(20)));
            assert!(begin.elapsed() < Duration::from_millis(limit_ms));
        }
    }

    #[test]
    fn panic_becomes_a_failed_check_with_the_reason() {
        let engine = |measure| Engine { measure, pulser };
        let cases: [(Measure, &str); 3] = [
            (|_, _| panic!("on purpose"), "the check crashed: on purpose"),
            (
                |p, _| panic!("{} pings", p.ping_count.min(1)),
                "the check crashed: 1 pings",
            ),
            (
                |_, _| std::panic::panic_any(5),
                "the check crashed: unknown reason",
            ),
        ];
        for (measure, reason) in cases {
            let before = now_ms();
            let outcome = system(engine(measure), Arc::default(), false).check(&plan());
            let m = outcome.unwrap().measurement;
            assert_eq!(m.status, scsc_core::Status::Failed);
            assert_eq!(m.error.as_deref(), Some(reason));
            assert!((before..=now_ms()).contains(&m.started_at_ms));
        }
    }

    #[test]
    fn system_runs_checks_and_pings_and_survives_a_panic_of_the_watch() {
        let engine = Engine {
            measure: |_, _| Some(full(5)),
            pulser,
        };
        let mut system = system(engine, Arc::default(), true);
        assert_eq!(system.check(&plan()), Some(full(5)));
        // Output that a test can only watch from outside must at least not fail.
        system.result(&full(5).measurement);
        system.warn("this warning is part of a test");
        let mut pulses = Vec::new();
        for _ in 0..1_000 {
            system.start_pulse();
            thread::sleep(Duration::from_millis(5));
            pulses.extend(system.finished_pulses().iter().map(|p| p.at_ms));
            if pulses.len() >= 3 {
                break;
            }
        }
        assert_eq!(pulses[..3], [1, 2, 1]);
    }

    #[test]
    fn one_collector_per_database() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.db"), dir.path().join("b.db"));
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let first = CollectorLock::acquire(&a).unwrap();
        assert!(first.is_some());
        assert!(CollectorLock::acquire(&a).unwrap().is_none());
        assert!(CollectorLock::acquire(&b).unwrap().is_some());
        drop(first);
        assert!(CollectorLock::acquire(&a).unwrap().is_some());
        assert!(Db::open_read_only(&a).unwrap().is_none());
    }

    #[test]
    fn collector_waits_for_a_check_by_hand() {
        const MINUTE: i64 = 60_000;
        for seed in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let began = T0 - MINUTE;
            let end = T0 + HOUR + 20 * MINUTE;
            let mut host = fake(4);
            let mut c = collector(dir.path(), fake(0), true);
            c.store.begin_check(began).unwrap();
            drop(c);
            let mut running = Some(File::create(dir.path().join("t.db.check.lock")).unwrap());
            running.as_ref().unwrap().lock().unwrap();
            host.disturb = Some(Box::new(move |now| {
                if now >= end && running.is_some() {
                    let mut store = Store::open(&path, None).unwrap();
                    store.finish_check(began, &full(began)).unwrap();
                    running = None;
                }
            }));
            c = collector(dir.path(), host, true);
            c.scheduler = Scheduler::new(fastrand::Rng::with_seed(seed));
            c.run();
            let hours: Vec<i64> = c.host.checks.iter().map(|s| (s - T0) / HOUR).collect();
            assert_eq!(hours, [1, 2, 3]);
            assert!(c.host.checks[0] >= end && c.host.pulses[0] >= end);
            // The mark belonged to a living process.
            let text = c.host.logs.join("\n");
            assert!(!text.contains("interrupted"), "{text}");
            // Said once, not in each of the 80 minutes.
            assert_eq!(text.matches("Another check is running").count(), 1);
            assert_eq!(c.store.info().unwrap().count, 4);
        }
    }

    #[test]
    fn check_by_hand_that_was_cut_off_is_stored_in_the_same_run() {
        for watch in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let mut host = fake(5);
            let mut cut_off = None;
            host.disturb = Some(Box::new(move |now| {
                if cut_off.is_none() && now >= T0 + 2 * HOUR {
                    cut_off = Some(now);
                    // Its lock is free again, as after Ctrl-C.
                    let mut store = Store::open(&path, None).unwrap();
                    store.begin_check(now).unwrap();
                }
            }));
            let mut c = collector(dir.path(), host, watch);
            c.run();
            assert!(c.store.interrupted().unwrap().is_empty());
            let all = c.store.range(None, None).unwrap();
            let reasons: Vec<_> = all.iter().filter_map(|m| m.error.as_deref()).collect();
            let interrupted = reasons.iter().filter(|r| **r == "interrupted").count();
            assert_eq!(interrupted, 1);
            let hours: Vec<i64> = all.iter().map(|m| (m.started_at_ms - T0) / HOUR).collect();
            assert_eq!(hours, [0, 1, 2, 3, 4]);
            let text = c.host.logs.join("\n");
            assert_eq!(text.matches("was interrupted").count(), 1, "{text}");
        }
    }

    #[test]
    fn check_that_waits_for_the_database_is_not_an_interrupted_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = collector(dir.path(), fake(50), false);
        c.store.begin_check(T0 - 1).unwrap();
        // The start of a check can be written down, but not its result.
        let other = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER broken BEFORE INSERT ON measurements
                    BEGIN SELECT RAISE(ABORT, 'broken'); END",
            )
            .unwrap();
        c.run();
        assert_eq!(c.store.interrupted().unwrap().len(), 51);
        assert_eq!(c.unstored.len(), MAX_UNSTORED);
        let text = c.host.logs.join("\n");
        assert_eq!(text.matches("was interrupted").count(), 1, "{text}");
        other.execute_batch("DROP TRIGGER broken").unwrap();
        c.run();
        assert_eq!(c.store.info().unwrap().count, 48);
    }

    #[test]
    fn check_without_a_thread_is_a_failed_check() {
        let engine = Engine {
            measure: |_, _| Some(full(5)),
            pulser,
        };
        // No computer has room for such a stack.
        let thread = thread::Builder::new().stack_size(1 << 60);
        let outcome = system(engine, Arc::default(), false).check_in(thread, &plan());
        let m = outcome.unwrap().measurement;
        assert_eq!(m.status, scsc_core::Status::Failed);
        assert!(m.error.unwrap().starts_with("the check could not start: "));
    }

    #[test]
    fn check_runs_even_without_a_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        // A directory in its place cannot be locked.
        std::fs::create_dir(dir.path().join("t.db.check.lock")).unwrap();
        let mut c = collector(dir.path(), fake(2), false);
        c.run();
        assert_eq!(c.store.info().unwrap().count, 2);
        let told = |w: &&String| w.contains("could not lock the check");
        let told: Vec<_> = c.host.warnings.iter().filter(told).collect();
        assert_eq!(told.len(), 1);
        assert!(told[0].contains("t.db.check.lock: "), "{}", told[0]);
        assert_eq!(told[0].matches("t.db").count(), 1, "{}", told[0]);
    }

    #[test]
    fn errors_of_a_lock_name_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let db = folder.join("t.db");
        let missing = CollectorLock::acquire(&db).err().unwrap().to_string();
        assert!(
            missing.starts_with(&format!("{}: ", db.display())),
            "{missing}"
        );
        std::fs::write(&db, "").unwrap();
        for ending in ["lock", "check.lock"] {
            std::fs::create_dir(folder.join(format!("t.db.{ending}"))).unwrap();
        }
        for (error, ending) in [
            (
                CollectorLock::acquire(&db).err().unwrap().to_string(),
                "lock",
            ),
            (
                CheckLock::acquire(&db).err().unwrap().to_string(),
                "check.lock",
            ),
            (
                CheckLock::try_acquire(&db).err().unwrap().to_string(),
                "check.lock",
            ),
        ] {
            let start = format!("{}.{ending}: ", db.display());
            assert!(error.starts_with(&start), "{error}");
        }
    }

    #[test]
    fn check_lock_is_waited_for_a_moment() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        std::fs::write(&db, "").unwrap();
        let held = CheckLock::try_acquire(&db).unwrap().unwrap();
        assert!(CheckLock::try_acquire(&db).unwrap().is_none());
        assert!(CheckLock::acquire(&db).unwrap().is_none());
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(held);
        });
        assert!(CheckLock::acquire(&db).unwrap().is_some());
        release.join().unwrap();
    }

    #[test]
    fn dropped_lock_is_free_even_if_a_copy_of_the_file_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        std::fs::write(&db, "").unwrap();
        let held = lock(&db, ".check.lock", 1).unwrap().unwrap();
        // What a child process has between its start and its own program.
        let _copy = held.0.try_clone().unwrap();
        drop(held);
        assert!(CheckLock::try_acquire(&db).unwrap().is_some());
    }
}
