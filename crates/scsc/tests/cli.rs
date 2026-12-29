// SPDX-License-Identifier: GPL-3.0-or-later

//! The program from the outside.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use scsc::collector::now_ms;
use scsc::demo;
use scsc::store::{Db, Store};
use scsc_core::{Pulse, PulseReply};

fn scsc(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scsc"));
    // Never the real database of the user.
    command
        .args(args)
        .env("XDG_DATA_HOME", "/nonexistent-scsc-test");
    command
}

fn output(args: &[&str]) -> Output {
    scsc(args).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// For something that comes soon, also when the computer is very busy.
const PATIENCE: Duration = Duration::from_secs(60);

/// A running program that is always ended.
struct Running(Child);

impl Running {
    /// Starts it and waits for this line on stdout. Also returns what follows it.
    fn start(args: &[&str], until: &str) -> (Self, String, BufReader<ChildStdout>) {
        let mut child = scsc(args).stdout(Stdio::piped()).spawn().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let running = Self(child);
        let mut line = String::new();
        while !line.contains(until) {
            line.clear();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "ended early");
        }
        (running, line.trim_end().to_string(), stdout)
    }

    fn terminate(self, signal: &str) {
        let status = self.end(signal);
        assert!(status.success(), "{status}");
    }

    /// The end comes soon (REQ-017).
    fn end(self, signal: &str) -> ExitStatus {
        self.end_within(signal, Duration::from_secs(3))
    }

    /// Sends the signal and waits for the end.
    fn end_within(mut self, signal: &str, limit: Duration) -> ExitStatus {
        let pid = self.0.id();
        // The pids 0 and 1 are not children.
        assert!(pid > 1);
        assert!(
            Command::new("kill")
                .args([signal, &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        let begin = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(begin.elapsed() < limit, "does not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A database with a check in this hour, so that the collector has nothing to do yet.
fn database_of_this_hour(path: &Path) {
    let mut check = demo::generate(now_ms(), &jiff::tz::TimeZone::UTC, 1)
        .checks
        .remove(0);
    check.measurement.started_at_ms = now_ms();
    let mut store = Store::open(path, Some(u64::MAX)).unwrap();
    store.insert(&check).unwrap();
}

#[test]
fn bad_input_ends_with_an_error() {
    let out = output(&["run", "--max-down-mib", "0"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("--max-down-mib"));

    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "my notes").unwrap();
    for command in ["run", "once", "status"] {
        let out = output(&[command, "--db", notes.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(1), "{command}");
        assert!(
            text(&out.stderr).contains("not an scsc database"),
            "{command}"
        );
    }
    assert_eq!(std::fs::read(&notes).unwrap(), b"my notes");
}

#[test]
fn status_without_data_says_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("none.db");
    let out = output(&["status", "--db", db.to_str().unwrap()]);
    assert!(out.status.success());
    let out = text(&out.stdout);
    assert!(out.contains("No data yet") && out.contains("scsc run --serve"));
    assert!(!db.exists());
}

#[test]
fn default_database_is_in_the_data_directory() {
    let out = output(&["status"]);
    assert!(text(&out.stdout).contains("/nonexistent-scsc-test/scsc/scsc.db"));
}

#[test]
fn status_shows_the_outages_of_the_last_day() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    let mut store = Store::open(&db, Some(u64::MAX)).unwrap();
    let pulse = |minutes_ago: i64, internet| Pulse {
        at_ms: now_ms() - minutes_ago * 60_000,
        gateway: PulseReply::Ms(1.0),
        isp_hop: PulseReply::Lost,
        internet,
        computer: scsc_core::Computer::default(),
    };
    let status = || text(&output(&["status", "--db", db.to_str().unwrap()]).stdout);
    assert!(status().contains("unknown, the every-minute watch did not run"));
    store
        .insert_pulses(&[pulse(5, PulseReply::Ms(9.0))])
        .unwrap();
    assert!(status().contains("hours:\n  none"));
    // The older outage is out of the 24 hours.
    let lost = [3_002, 3_001, 4, 3, 2].map(|m| pulse(m, PulseReply::Lost));
    store.insert_pulses(&lost).unwrap();
    let status = status();
    assert!(status.contains("3 pings lost, the own router answered"));
    assert_eq!(status.matches("pings lost").count(), 1, "{status}");
}

#[test]
fn status_shows_the_totals_also_of_deleted_checks() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    let status = || text(&output(&["status", "--db", db.to_str().unwrap()]).stdout);
    assert!(!status().contains("Since the beginning"), "no database");
    // Every insert deletes what is too much.
    let mut store = Store::open(&db, Some(1)).unwrap();
    assert!(status().contains("\nSince the beginning:\n  nothing yet\n"));
    let mut checks = demo::generate(now_ms(), &jiff::tz::TimeZone::UTC, 1).checks;
    for (check, bytes) in checks
        .iter_mut()
        .zip([700_000_000, 800_000_000, 900_000_000])
    {
        check.measurement.download_bytes = Some(bytes);
        check.measurement.upload_bytes = None;
        store.insert(check).unwrap();
    }
    let status = status();
    assert!(status.contains("Checks:   1\n"), "{status}");
    assert_eq!(status.matches("Since the beginning:\n").count(), 1);
    assert!(status.contains("  Checks      3\n"), "{status}");
    assert!(status.contains("  Download    2.4 GB,"), "{status}");
}

#[test]
fn status_in_a_folder_without_write_permission_shows_all_data() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let rights = |mode| {
        std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode)).unwrap();
    };
    let db = dir.path().join("a.db");
    database_of_this_hour(&db);
    rights(0o500);
    // Nothing is forbidden to root.
    let forbidden = std::fs::File::create(dir.path().join("new")).is_err();
    let out = output(&["status", "--db", db.to_str().unwrap()]);
    rights(0o700);
    if forbidden {
        let (told, reason) = (text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "{told}{reason}");
        assert!(told.contains("Checks:   1\n") && told.contains("Last check:"));
        assert!(told.contains("not known whether the collector is running"));
        assert!(reason.contains("a.db.lock: "), "{reason}");
        // Neither that it runs nor that it is stopped.
        assert!(!told.contains("The collector is"), "{told}");
        assert!(!told.contains("scsc run --serve  ") && told.contains("scsc serve --open"));
    }
}

const READ_ONLY: &str = "SCSC_TEST_READ_ONLY";
const STARTED: &str = "the reader has started";
const IS_READ_ONLY: &str = "the mount is read-only";

/// Not a test by itself: the next test runs it where it may mount, and gives the folder.
#[test]
fn reader_on_a_read_only_mount() {
    let Some(folder) = std::env::var_os(READ_ONLY) else {
        return;
    };
    println!("{STARTED}");
    let folder = Path::new(&folder);
    let mount = |options: &[&str]| {
        let done = Command::new("mount").args(options).arg(folder).status();
        done.is_ok_and(|status| status.success())
    };
    let text_of = |name: &str| folder.join(name).to_str().unwrap().to_string();
    let (db, logged) = (text_of("a.db"), text_of("logged.db"));
    let bound = mount(&["--bind", folder.to_str().unwrap()]) && mount(&["-o", "remount,bind,ro"]);
    let refused = std::fs::File::create(folder.join("new")).err();
    if !bound || refused.map(|e| e.kind()) != Some(ErrorKind::ReadOnlyFilesystem) {
        return;
    }
    println!("{IS_READ_ONLY}");

    let out = output(&["status", "--db", &db]);
    let (told, reason) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{told}{reason}");
    assert!(told.contains("Checks:   1\n") && told.contains("Last check:"));
    assert!(told.contains("not known whether the collector is running"));
    assert!(reason.contains("a.db.lock: "), "{reason}");

    let args = ["serve", "--port", "0", "--db", &db];
    let (running, line, _rest) = Running::start(&args, "Dashboard: ");
    let address = line.strip_prefix("Dashboard: http://").unwrap();
    let mut stream = TcpStream::connect(address.trim_end_matches('/')).unwrap();
    let request = "GET /api/info HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    stream.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert!(reply.contains("\"measurement_count\":1,"), "{reply}");
    running.terminate("-TERM");

    // Nothing can be stored, or checks may be missing: an error that names the file.
    for (task, file) in [("once", &db), ("run", &db), ("status", &logged)] {
        let out = output(&[task, "--db", file]);
        let error = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{task}: {error}");
        let named = error.matches(&format!("{file}: database error: ")).count();
        assert_eq!(named, 1, "{task}: {error}");
    }
}

#[test]
fn a_database_on_a_read_only_mount_can_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    database_of_this_hour(&folder.join("a.db"));
    database_of_this_hour(&folder.join("logged.db"));
    std::fs::write(folder.join("logged.db-wal"), "").unwrap();
    let out = Command::new("unshare")
        .arg("-rm")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "reader_on_a_read_only_mount", "--nocapture"])
        .env(READ_ONLY, &folder)
        .output();
    let (told, reason) = match &out {
        Ok(out) => (text(&out.stdout), text(&out.stderr)),
        Err(e) => (String::new(), e.to_string()),
    };
    if told.contains(IS_READ_ONLY) {
        assert!(out.unwrap().status.success(), "{told}{reason}");
    } else {
        let allowed = Command::new("unshare").args(["-rm", "true"]).status();
        let allowed = allowed.is_ok_and(|status| status.success());
        assert!(!allowed || told.contains(STARTED), "{told}{reason}");
        // Not with `eprintln`: the test program would hide it.
        let line = format!("skipped, no read-only mount is allowed here: {reason}\n");
        std::io::stderr().write_all(line.as_bytes()).unwrap();
    }
}

#[test]
fn demo_writes_a_new_file_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("demo.db");
    let db_text = db.to_str().unwrap();
    assert!(output(&["demo", db_text]).status.success());
    let stored = Db::open_read_only(&db).unwrap().unwrap();
    assert_eq!(stored.info().unwrap().count, 60 * 24);
    assert!(stored.pulses(None, None).unwrap().outages.len() >= 8);
    drop(stored);
    let status = text(&output(&["status", "--db", db_text]).stdout);
    assert!(status.contains("Checks:   1440"));
    assert!(status.contains(" from ") && status.contains(" to "));
    assert!(status.contains("Outages in the last 24 hours:"));

    let before = std::fs::read(&db).unwrap();
    let again = output(&["demo", db_text]);
    assert_eq!(again.status.code(), Some(1));
    assert!(text(&again.stderr).contains("exists already"));
    assert_eq!(std::fs::read(&db).unwrap(), before);

    let nowhere = dir.path().join("no/such/demo.db");
    let out = output(&["demo", nowhere.to_str().unwrap()]);
    assert!(text(&out.stderr).contains("cannot create"));
}

#[test]
fn demo_that_fails_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("demo.db");
    // A directory in the place of the write-ahead log: the file cannot be used.
    let obstacle = dir.path().join("demo.db-wal");
    std::fs::create_dir(&obstacle).unwrap();
    let failed = output(&["demo", db.to_str().unwrap()]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(text(&failed.stderr).contains("database error"));
    assert!(!db.exists());
    std::fs::remove_dir(&obstacle).unwrap();
    assert!(output(&["demo", db.to_str().unwrap()]).status.success());
}

#[test]
fn demo_that_is_stopped_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("demo.db");
    let child = scsc(&["demo", db.to_str().unwrap()])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let running = Running(child);
    let begin = Instant::now();
    while !db.exists() {
        assert!(begin.elapsed() < PATIENCE, "no file");
        std::thread::sleep(Duration::from_millis(1));
    }
    let status = running.end_within("-INT", PATIENCE);
    assert_eq!(status.code(), Some(1), "{status}");
    let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn paths_do_not_control_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("my\x1b[2J.db");
    let db = db.to_str().unwrap();
    for command in [
        &["status", "--db", db][..],
        &["demo", db],
        &["status", "--db", db],
    ] {
        let out = text(&output(command).stdout);
        assert!(
            out.contains("my [2J.db") && !out.contains('\x1b'),
            "{out:?}"
        );
    }
}

#[test]
fn an_update_of_the_database_is_told_with_a_clean_path() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("my\x1b[2J.db");
    database_of_this_hour(&db);
    // Back to format 3, which lacks these columns.
    let old = rusqlite::Connection::open(&db).unwrap();
    let both = ["swap_used_mb", "tasks_waiting", "tasks_blocked"];
    let shares = [
        "cpu_tenths",
        "mem_used_tenths",
        "cpu_wait_tenths",
        "mem_wait_tenths",
    ];
    let new = [
        (
            "measurements",
            [&both[..], &["cpu_wait_pct", "mem_wait_pct"]].concat(),
        ),
        ("pulses", [&both[..], &shares].concat()),
    ];
    for (table, columns) in new {
        for column in columns {
            let sql = format!("ALTER TABLE {table} DROP COLUMN {column}");
            old.execute_batch(&sql).unwrap();
        }
    }
    old.execute_batch("PRAGMA user_version = 3").unwrap();
    drop(old);
    let mut child = scsc(&["run", "--no-watch", "--db", db.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut stderr = child.stderr.take().unwrap();
    let running = Running(child);
    let mut line = String::new();
    while !line.contains("Next check: ") {
        assert!(stdout.read_line(&mut line).unwrap() > 0, "ended early");
    }
    running.terminate("-INT");
    let mut told = String::new();
    stderr.read_to_string(&mut told).unwrap();
    assert!(
        line.contains("my [2J.db") && !line.contains('\x1b'),
        "{line:?}"
    );
    assert!(
        told.contains("my [2J.db.format-3.") && !told.contains('\x1b'),
        "{told:?}"
    );
}

#[test]
fn errors_do_not_control_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("my\x1b[2J\nnotes.txt");
    std::fs::write(&notes, "my notes").unwrap();
    let out = output(&["run", "--db", notes.to_str().unwrap()]);
    let error = text(&out.stderr);
    assert!(error.contains("my [2J notes.txt is not"), "{error:?}");
}

#[test]
fn errors_of_the_database_and_its_lock_have_a_clean_path() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("my\x1b[2J.db");
    // Folders cannot be used as files, not even by root.
    std::fs::create_dir(&db).unwrap();
    let out = output(&["once", "--db", db.to_str().unwrap()]);
    let error = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(error.contains("database error"), "{error:?}");
    assert_eq!(error.matches("my [2J.db").count(), 1, "{error:?}");
    std::fs::remove_dir(&db).unwrap();

    database_of_this_hour(&db);
    std::fs::create_dir(dir.path().join("my\x1b[2J.db.lock")).unwrap();
    let out = output(&["status", "--db", db.to_str().unwrap()]);
    let (told, error) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{error:?}");
    assert!(told.contains("not known whether the collector is running"));
    assert_eq!(error.matches("my [2J.db.lock: ").count(), 1, "{error:?}");
    assert!(!told.contains('\x1b') && !error.contains('\x1b'));
}

#[test]
fn ctrl_c_works_while_the_database_is_locked() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    database_of_this_hour(&db);
    let other = rusqlite::Connection::open(&db).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let child = scsc(&["run", "--no-watch", "--db", db.to_str().unwrap()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let running = Running(child);
    // Time to get to the lock, for which it waits up to ten seconds.
    std::thread::sleep(Duration::from_millis(500));
    running.end("-INT");
}

#[test]
fn collector_is_alone_and_ends_on_a_signal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    database_of_this_hour(&db);
    let db = db.to_str().unwrap();
    let args = ["run", "--no-watch", "--serve", "--port", "0", "--db", db];
    let (running, line, mut rest) = Running::start(&args, "Dashboard: ");

    let address = line.rsplit_once("http://").unwrap().1.trim_end_matches('/');
    let mut stream = TcpStream::connect(address).unwrap();
    let request = format!("GET /api/info HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("\"measurement_count\":1"), "{answer}");

    let second = output(&["run", "--no-watch", "--db", db]);
    assert_eq!(second.status.code(), Some(1));
    assert!(text(&second.stderr).contains("another collector is running"));
    let status = text(&output(&["status", "--db", db]).stdout);
    assert!(status.contains("The collector is running."));

    running.terminate("-INT");
    let mut end = String::new();
    rest.read_to_string(&mut end).unwrap();
    assert!(end.contains("Next check: "), "{end}");
    assert!(end.ends_with("Goodbye. Checks in this run: 0\n"), "{end}");
    assert!(!end.contains('\x1b'));
    let status = text(&output(&["status", "--db", db]).stdout);
    assert!(status.contains("The collector is not running."));
}

#[test]
fn serve_works_without_a_browser() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("none.db");
    let args = ["serve", "--port", "0", "--db", db.to_str().unwrap()];
    let (running, _, _rest) = Running::start(&args, "Dashboard: http://127.0.0.1:");
    running.terminate("-TERM");
    assert!(!db.exists(), "showing nothing creates nothing");
}

#[test]
fn serve_opens_the_browser_and_ends_on_a_signal() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    // A stand-in for the program that opens the browser.
    let opener = dir.path().join("xdg-open");
    let opened = dir.path().join("opened");
    let script = format!("#!/bin/sh\necho \"$1\" > '{}'\n", opened.display());
    std::fs::write(&opener, script).unwrap();
    std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755)).unwrap();
    let db = dir.path().join("none.db");
    let mut child = scsc(&[
        "serve",
        "--open",
        "--port",
        "0",
        "--db",
        db.to_str().unwrap(),
    ])
    .env("PATH", dir.path())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut line = String::new();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let running = Running(child);
    stdout.read_line(&mut line).unwrap();
    let url = line.trim().strip_prefix("Dashboard: ").unwrap();
    let begin = Instant::now();
    while std::fs::read_to_string(&opened).unwrap_or_default().trim() != url {
        assert!(begin.elapsed() < PATIENCE, "browser not opened");
        std::thread::sleep(Duration::from_millis(10));
    }
    running.terminate("-TERM");
}

#[test]
fn serve_explains_a_busy_port_and_a_missing_browser() {
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port().to_string();
    let out = output(&["serve", "--port", &port, "--db", "/nonexistent/none.db"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("is in use"));

    let mut child = scsc(&[
        "serve",
        "--open",
        "--port",
        "0",
        "--db",
        "/nonexistent/none.db",
    ])
    .env("PATH", "/nonexistent")
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut line = String::new();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let running = Running(child);
    stderr.read_line(&mut line).unwrap();
    assert!(line.contains("cannot open the browser") && line.contains("http://127.0.0.1:"));
    running.terminate("-TERM");
}

#[test]
fn closed_output_is_no_reason_to_stop() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    database_of_this_hour(&db);
    let args = ["run", "--no-watch", "--db", db.to_str().unwrap()];
    let (running, _, stdout) = Running::start(&args, "SCSC collects into");
    // From now on every output fails.
    drop(stdout);
    std::thread::sleep(Duration::from_millis(200));
    running.terminate("-TERM");
}

#[test]
fn lock_is_free_after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    database_of_this_hour(&db);
    // With the watch: it sends nothing before the next minute.
    let args = ["run", "--db", db.to_str().unwrap()];
    let (mut running, ..) = Running::start(&args, "Next check: ");
    running.0.kill().unwrap();
    running.0.wait().unwrap();
    let (running, ..) = Running::start(&args, "Next check: ");
    running.terminate("-INT");
}
