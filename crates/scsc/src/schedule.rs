// SPDX-License-Identifier: GPL-3.0-or-later

//! When to run the next check: once per clock hour (UTC), at a random moment.
//!
//! No clock and no sleeping in here, so that tests can simulate weeks.

use std::time::Duration;

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
pub const HOUR: i64 = 60 * MINUTE;
/// Least time between the starts of two checks.
pub const MIN_GAP: i64 = 15 * MINUTE;
/// With less than this left, an hour is given up.
const MIN_WINDOW: i64 = 2 * MINUTE;
/// A check never starts later than this before the end of its hour, so that a small
/// delay cannot move it into the next one. Must not be less than `MAX_LATE`.
const END_MARGIN: i64 = 30 * SECOND;
/// A moment missed by more than this was slept through (suspend, clock change).
const MAX_LATE: i64 = 30 * SECOND;
/// Longest single sleep. Sleeping does not count suspended time, so look at the clock often.
const MAX_SLEEP: i64 = 10 * SECOND;
/// Clocks are often set back a little; only more than this needs a new plan.
const CLOCK_TOLERANCE: i64 = MINUTE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Call `plan` with the checks of the last two hours.
    Plan,
    Sleep(Duration),
    Check,
}

pub struct Scheduler {
    rng: fastrand::Rng,
    due: Option<i64>,
    last_tick: i64,
    /// Also counts when the result could not be stored.
    last_attempt: Option<i64>,
}

impl Scheduler {
    pub fn new(rng: fastrand::Rng) -> Self {
        Self {
            rng,
            due: None,
            last_tick: i64::MIN,
            last_attempt: None,
        }
    }

    pub fn tick(&mut self, now: i64) -> Action {
        let set_back = now < self.last_tick.saturating_sub(CLOCK_TOLERANCE);
        self.last_tick = now;
        match self.due {
            Some(due) if set_back || now - due > MAX_LATE => Action::Plan,
            Some(due) if now < due => Action::Sleep(Duration::from_millis(
                (due - now).min(MAX_SLEEP).unsigned_abs(),
            )),
            Some(_) => Action::Check,
            None => Action::Plan,
        }
    }

    /// Chooses and returns the next moment. `starts`: known checks since `relevant_since(now)`.
    pub fn plan(&mut self, now: i64, starts: &[i64]) -> i64 {
        let mut starts = starts.to_vec();
        starts.extend(self.last_attempt);
        let due = next_due(now, &starts, &mut self.rng);
        self.due = Some(due);
        due
    }

    /// The planned moment if it has passed and its hour has no check, also none by hand. The
    /// next plan replaces it.
    pub fn missed(&self, now: i64, starts: &[i64]) -> Option<i64> {
        let checked = |due: i64| starts.iter().any(|&s| hour_start(s) == hour_start(due));
        self.due
            .filter(|&due| now - due > MAX_LATE && !checked(due))
    }

    /// False when another check, for example `scsc once`, came first.
    pub fn may_check(&self, now: i64, starts: &[i64]) -> bool {
        starts
            .iter()
            .all(|&s| hour_start(s) != hour_start(now) && (s > now || now - s >= MIN_GAP))
    }

    /// Remembers that the check for this moment runs now.
    pub fn started(&mut self, now: i64) {
        self.last_attempt = Some(now);
        self.due = None;
    }
}

/// The moments of the every-minute watch: one in each minute, at a random second.
pub struct PulseSchedule {
    rng: fastrand::Rng,
    due: Option<i64>,
}

impl PulseSchedule {
    /// A moment missed by more than this is dropped, never made up for.
    const MAX_LATE: i64 = 5 * SECOND;

    pub fn new(rng: fastrand::Rng) -> Self {
        Self { rng, due: None }
    }

    /// `None`: ping now. Otherwise the time until the next ping.
    pub fn tick(&mut self, now: i64) -> Option<Duration> {
        let late = self.due.map(|due| now - due);
        // Far too early means that the clock was set back.
        if let Some(early) = late.filter(|l| (-2 * MINUTE..0).contains(l)) {
            return Some(Duration::from_millis(early.unsigned_abs()));
        }
        let next = now - now.rem_euclid(MINUTE) + MINUTE + self.rng.i64(3 * SECOND..57 * SECOND);
        self.due = Some(next);
        if late.is_some_and(|l| (0..=Self::MAX_LATE).contains(&l)) {
            return None;
        }
        Some(Duration::from_millis((next - now).unsigned_abs()))
    }
}

/// Older checks have no influence on the plan.
pub fn relevant_since(now: i64) -> i64 {
    hour_start(now) - HOUR
}

fn hour_start(ms: i64) -> i64 {
    ms - ms.rem_euclid(HOUR)
}

fn next_due(now: i64, starts: &[i64], rng: &mut fastrand::Rng) -> i64 {
    let mut hour = hour_start(now);
    loop {
        if !starts.iter().any(|&s| hour_start(s) == hour) {
            let previous = starts.iter().copied().filter(|&s| s < hour).max();
            let free_from = previous.map_or(hour, |p| hour.max(p + MIN_GAP));
            let earliest = now.max(free_from);
            let end = hour + HOUR - END_MARGIN;
            if end - earliest >= MIN_WINDOW {
                return rng.i64(earliest..end);
            }
        }
        hour += HOUR;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Some full hour.
    const T0: i64 = 500_000 * HOUR;

    fn rng(seed: u64) -> fastrand::Rng {
        fastrand::Rng::with_seed(seed)
    }

    /// A computer: wakes up after each sleep, may be suspended, keeps its checks.
    struct Machine {
        scheduler: Scheduler,
        now: i64,
        checks: Vec<i64>,
    }

    impl Machine {
        fn new(seed: u64, now: i64) -> Self {
            let scheduler = Scheduler::new(rng(seed));
            Self {
                scheduler,
                now,
                checks: Vec::new(),
            }
        }

        fn run_until(&mut self, end: i64) {
            while self.now < end {
                match self.scheduler.tick(self.now) {
                    Action::Plan => {
                        self.scheduler.plan(self.now, &self.checks);
                    }
                    Action::Sleep(d) => {
                        assert!(d > Duration::ZERO && d <= Duration::from_secs(10));
                        self.now += d.as_millis() as i64 + 3;
                    }
                    Action::Check => {
                        assert!(self.scheduler.may_check(self.now, &self.checks));
                        self.scheduler.started(self.now);
                        self.checks.push(self.now);
                        self.now += 40 * SECOND;
                    }
                }
            }
        }

        fn hours(&self) -> Vec<i64> {
            self.checks
                .iter()
                .map(|c| (c - T0).div_euclid(HOUR))
                .collect()
        }
    }

    #[test]
    fn weeks_have_one_check_per_hour_at_varied_minutes() {
        for seed in 0..5 {
            let mut m = Machine::new(seed, T0);
            m.run_until(T0 + 21 * 24 * HOUR);
            assert_eq!(m.hours(), (0..21 * 24).collect::<Vec<_>>());
            assert!(m.checks.windows(2).all(|w| w[1] - w[0] >= MIN_GAP));
            let minutes: BTreeSet<i64> = m.checks.iter().map(|c| c % HOUR / MINUTE).collect();
            assert!(minutes.len() >= 55, "{}", minutes.len());
            let seconds: BTreeSet<i64> = m.checks.iter().map(|c| c % MINUTE / SECOND).collect();
            assert!(seconds.len() >= 55, "{}", seconds.len());
        }
    }

    #[test]
    fn restarts_never_cause_a_second_check_in_an_hour() {
        let mut m = Machine::new(1, T0);
        for i in 0..2_000 {
            m.run_until(m.now + 7 * MINUTE);
            m.scheduler = Scheduler::new(rng(i));
        }
        let hours = m.hours();
        let unique: BTreeSet<_> = hours.iter().collect();
        assert_eq!(unique.len(), hours.len());
        assert!(m.checks.windows(2).all(|w| w[1] - w[0] >= MIN_GAP));
        assert!(hours.len() > 100, "{}", hours.len());
    }

    #[test]
    fn suspend_causes_no_burst() {
        for seed in 0..50 {
            let mut m = Machine::new(seed, T0);
            m.run_until(T0 + 5 * HOUR);
            let before = m.checks.len();
            m.now = T0 + 12 * HOUR + 30 * MINUTE;
            let resumed = m.now;
            m.run_until(T0 + 14 * HOUR);
            let hours = m.hours();
            assert_eq!(hours[before..], [12, 13]);
            assert!(m.checks[before] >= resumed);
        }
    }

    #[test]
    fn moment_after_resume_is_chosen_anew() {
        let mut s = Scheduler::new(rng(3));
        s.plan(T0, &[]);
        let due = s.due.unwrap();
        assert_eq!(s.tick(due + MAX_LATE), Action::Check);
        assert_eq!(s.tick(due + MAX_LATE + 1), Action::Plan);
    }

    #[test]
    fn hour_with_too_little_left_is_given_up() {
        for seed in 0..200 {
            let due = next_due(T0 + 58 * MINUTE, &[], &mut rng(seed));
            assert_eq!(hour_start(due), T0 + HOUR);
            let due = next_due(T0 + 57 * MINUTE, &[], &mut rng(seed));
            assert!((T0 + 57 * MINUTE..T0 + HOUR - END_MARGIN).contains(&due));
        }
    }

    #[test]
    fn gap_to_a_late_check_of_the_last_hour_is_kept() {
        let last = T0 - MINUTE;
        for seed in 0..500 {
            assert!(next_due(T0, &[last], &mut rng(seed)) >= last + MIN_GAP);
        }
    }

    #[test]
    fn clock_set_back_replans_and_skips_hours_that_have_a_check() {
        let mut m = Machine::new(9, T0);
        m.run_until(T0 + 6 * HOUR);
        // Three hours back: hours 3 to 5 have their check already.
        m.now = T0 + 3 * HOUR;
        m.run_until(T0 + 8 * HOUR);
        assert_eq!(m.hours(), (0..8).collect::<Vec<_>>());

        // A clock that was a year ahead must not stop the checks for a year.
        let mut m = Machine::new(9, T0 + 9_000 * HOUR);
        m.run_until(T0 + 9_002 * HOUR);
        m.now = T0;
        m.run_until(T0 + 3 * HOUR);
        assert_eq!(m.hours()[2..], [0, 1, 2]);
    }

    #[test]
    fn check_by_hand_replaces_the_planned_one() {
        let s = Scheduler::new(rng(0));
        let now = T0 + 20 * MINUTE;
        assert!(s.may_check(now, &[]));
        assert!(!s.may_check(now, &[T0 + MINUTE]));
        assert!(!s.may_check(T0 + 5 * MINUTE, &[T0 - MINUTE]));
        assert!(s.may_check(now, &[T0 - MINUTE]));
    }

    #[test]
    fn attempt_counts_even_if_nothing_was_stored() {
        let mut s = Scheduler::new(rng(0));
        s.started(T0 + MINUTE);
        assert_eq!(s.tick(T0 + 2 * MINUTE), Action::Plan);
        s.plan(T0 + 2 * MINUTE, &[]);
        assert_eq!(hour_start(s.due.unwrap()), T0 + HOUR);
    }

    #[test]
    fn watch_pings_once_a_minute_at_varied_seconds() {
        let mut watch = PulseSchedule::new(rng(4));
        let mut now = T0;
        let mut pings = Vec::new();
        while now < T0 + 5 * HOUR {
            match watch.tick(now) {
                None => pings.push(now),
                Some(d) => now += d.as_millis() as i64 + 2,
            }
        }
        let minutes: Vec<i64> = pings.iter().map(|p| (p - T0) / MINUTE).collect();
        assert_eq!(minutes, (1..300).collect::<Vec<_>>());
        let seconds: BTreeSet<i64> = pings.iter().map(|p| p % MINUTE / SECOND).collect();
        assert!(seconds.len() > 45, "{}", seconds.len());
    }

    #[test]
    fn watch_makes_up_for_nothing_after_suspend_or_a_clock_change() {
        for later in [8 * HOUR, 30 * SECOND + MINUTE, -3 * HOUR] {
            let mut watch = PulseSchedule::new(rng(5));
            let wait = watch.tick(T0).unwrap();
            let now = T0 + wait.as_millis() as i64 + later;
            let next = watch.tick(now).unwrap();
            assert!(next < Duration::from_secs(120));
            assert!(watch.tick(now).is_some());
        }
    }
}
