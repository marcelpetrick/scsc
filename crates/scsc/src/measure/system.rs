// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything a check needs from the computer: tools, kernel files, waiting. All waiting ends
//! early when the check is stopped. Tests replace the tools and the files.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

const MAX_OUTPUT: u64 = 1_000_000;
/// How often a wait looks at the stop flag.
const TICK: Duration = Duration::from_millis(20);
const LOOKUP_URL: &str = "https://ipinfo.io/json";

/// Starts a thread. False when the computer has no room for one; the plain `thread::spawn`
/// would panic then.
pub fn spawn(work: impl FnOnce() + Send + 'static) -> bool {
    thread::Builder::new().spawn(work).is_ok()
}

/// The result of a scoped thread, or nothing when it could not start or crashed.
pub fn gather<T: Default>(thread: io::Result<ScopedJoinHandle<'_, T>>) -> T {
    thread.ok().and_then(|t| t.join().ok()).unwrap_or_default()
}

type Tool<'a> = Box<dyn Fn(&str, &[&str], Duration) -> Option<String> + Sync + 'a>;

pub struct System<'a> {
    stop: &'a AtomicBool,
    root: PathBuf,
    tool: Tool<'a>,
    /// Service that tells the name of the provider.
    pub lookup_url: String,
}

impl<'a> System<'a> {
    pub fn real(stop: &'a AtomicBool) -> Self {
        System {
            stop,
            root: "/".into(),
            tool: Box::new(move |program, args, limit| output(program, args, limit, stop)),
            lookup_url: LOOKUP_URL.into(),
        }
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Text that a system tool printed, also when it failed.
    pub fn ask(&self, program: &str, args: &[&str], limit: Duration) -> Option<String> {
        if self.stopped() {
            return None;
        }
        (self.tool)(program, args, limit)
    }

    /// Path without the leading slash, for example `proc/stat`.
    pub fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path)).ok()
    }

    pub fn exists(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }

    pub fn list(&self, path: &str) -> Option<Vec<String>> {
        let entries = fs::read_dir(self.root.join(path)).ok()?;
        Some(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
        )
    }

    pub fn sleep(&self, time: Duration) {
        let end = Instant::now() + time;
        while !self.stopped() && Instant::now() < end {
            thread::sleep(TICK.min(end.saturating_duration_since(Instant::now())));
        }
    }

    /// Waits for a message until the limit or a stop.
    pub fn receive<T>(&self, receiver: &Receiver<T>, limit: Duration) -> Option<T> {
        let end = Instant::now() + limit;
        while !self.stopped() {
            let left = end.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(left.min(TICK)) {
                Ok(value) => return Some(value),
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => {}
                Err(_) => return None,
            }
        }
        None
    }
}

#[cfg(test)]
impl<'a> System<'a> {
    /// Files below `root` and invented tools.
    pub fn fake(
        root: &std::path::Path,
        stop: &'a AtomicBool,
        tool: impl Fn(&str, &[&str]) -> Option<String> + Sync + 'a,
    ) -> Self {
        System {
            stop,
            root: root.into(),
            tool: Box::new(move |program, args, _| tool(program, args)),
            lookup_url: "http://127.0.0.1:1/".into(),
        }
    }
}

/// Runs a tool with a hard time limit. The text comes back also when it failed or was stopped
/// at the limit: `ping` reports loss through its exit code and still prints what we need.
fn output(program: &str, args: &[&str], limit: Duration, stop: &AtomicBool) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        // Fixed language, so that the parsers know the words.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (sender, receiver) = mpsc::channel();
    if let Some(pipe) = child.stdout.take() {
        // Without the thread the channel closes, and the result is None.
        spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.take(MAX_OUTPUT).read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
    }
    wait_or_kill(&mut child, limit, stop);
    let bytes = receiver.recv_timeout(Duration::from_millis(500)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn wait_or_kill(child: &mut Child, limit: Duration, stop: &AtomicBool) {
    let end = Instant::now() + limit;
    while Instant::now() < end && !stop.load(Ordering::Relaxed) {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEVER: AtomicBool = AtomicBool::new(false);
    const LONG: Duration = Duration::from_secs(5);

    fn shell(script: &str, limit: Duration) -> Option<String> {
        System::real(&NEVER).ask("sh", &["-c", script], limit)
    }

    #[test]
    fn returns_text_also_when_the_tool_fails() {
        assert_eq!(shell("echo loss; exit 1", LONG).as_deref(), Some("loss\n"));
    }

    #[test]
    fn a_crashed_or_missing_thread_gives_nothing() {
        thread::scope(|scope| {
            let builder = thread::Builder::new;
            assert_eq!(gather(builder().spawn_scoped(scope, || vec![1])), [1]);
            let crash = || -> Vec<u8> { panic!("on purpose") };
            assert_eq!(gather(builder().spawn_scoped(scope, crash)), [0; 0]);
            assert_eq!(
                gather::<Vec<u8>>(Err(io::ErrorKind::WouldBlock.into())),
                [0; 0]
            );
        });
    }

    #[test]
    fn sets_a_fixed_language() {
        assert_eq!(shell("echo $LC_ALL", LONG).as_deref(), Some("C\n"));
    }

    #[test]
    fn ends_a_hanging_tool_and_keeps_its_text() {
        let begin = Instant::now();
        let text = shell("echo a; exec sleep 20", Duration::from_millis(200));
        assert!(begin.elapsed() < LONG);
        assert_eq!(text.as_deref(), Some("a\n"));
    }

    #[test]
    fn endless_or_strange_output_is_harmless() {
        let text = shell("exec cat /dev/zero", Duration::from_secs(1)).unwrap();
        assert_eq!(text.len() as u64, MAX_OUTPUT);
        assert_eq!(shell("printf '\\377'", LONG).as_deref(), Some("\u{fffd}"));
    }

    #[test]
    fn missing_tool_is_none() {
        assert_eq!(
            System::real(&NEVER).ask("scsc-no-such-tool", &[], LONG),
            None
        );
    }

    #[test]
    fn stop_ends_tools_and_waits() {
        let stop = AtomicBool::new(false);
        let system = System::real(&stop);
        let begin = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| system.ask("sleep", &["20"], LONG * 4));
            scope.spawn(|| system.sleep(LONG * 4));
            scope.spawn(|| {
                let (_sender, receiver) = mpsc::channel::<()>();
                assert_eq!(system.receive(&receiver, LONG * 4), None);
            });
            thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::Relaxed);
        });
        assert!(begin.elapsed() < Duration::from_secs(2));
        assert_eq!(
            system.ask("echo", &[], LONG),
            None,
            "nothing new is started"
        );
    }

    #[test]
    fn receive_ends_at_the_limit_or_without_a_sender() {
        let system = System::real(&NEVER);
        let (sender, receiver) = mpsc::channel::<u8>();
        assert_eq!(system.receive(&receiver, Duration::from_millis(50)), None);
        sender.send(4).unwrap();
        assert_eq!(system.receive(&receiver, LONG), Some(4));
        drop(sender);
        assert_eq!(system.receive(&receiver, LONG), None);
    }
}
