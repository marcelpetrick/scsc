// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use jiff::tz::TimeZone;
use scsc_core::Status;

use crate::collector::{
    CheckLock, Collector, CollectorLock, Engine, Stop, System, guarded, now_ms,
};
use crate::demo;
use crate::plan::{Limits, MAX_CAP_MIB, MIB, Plan};
use crate::report::{self, Terminal};
use crate::server::{DEFAULT_PORT, Dashboard};
use crate::store::{Db, Store};

type Outcome = Result<(), Box<dyn Error>>;

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const DEMO_SEED: u64 = 1;
const RUN_EXIT_CODES: &str = "\
Exit codes:
  0  ended by Ctrl-C, and all results are stored
  1  could not start, or results are lost
  2  wrong options";
const ONCE_EXIT_CODES: &str = "\
Exit codes:
  0  measured, at least in part
  1  no check, nothing measured, or the result could not be stored
  2  wrong options";
const BROWSER_OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else if cfg!(windows) {
    "explorer"
} else {
    "xdg-open"
};

/// Simple continuous speed check: tests the internet connection once an hour and shows
/// the results in a local dashboard.
#[derive(Debug, Parser)]
#[command(version)]
struct Cli {
    /// Database file [default: scsc/scsc.db in the user's data directory]
    #[arg(long, global = true, value_name = "FILE")]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Collect in this terminal until Ctrl-C: one check per hour at a random moment, and
    /// one ping per minute
    #[command(after_help = RUN_EXIT_CODES)]
    Run(RunArgs),
    /// Do one check now and print the result
    #[command(after_help = ONCE_EXIT_CODES)]
    Once {
        /// Only print the result
        #[arg(long, conflicts_with = "max_mb")]
        no_store: bool,
        #[command(flatten)]
        check: CheckArgs,
    },
    /// Show the dashboard on http://127.0.0.1
    Serve {
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Open it in the browser
        #[arg(long)]
        open: bool,
    },
    /// Show what is stored, and the outages of the last 24 hours
    Status,
    /// Write 60 days of made-up data into a new file, to try the dashboard
    Demo { file: PathBuf },
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Also serve the dashboard
    #[arg(long)]
    serve: bool,
    #[arg(long, requires = "serve", default_value_t = DEFAULT_PORT)]
    port: u16,
    /// Do not ping once a minute between the checks
    #[arg(long)]
    no_watch: bool,
    #[command(flatten)]
    check: CheckArgs,
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Most data to download in one check, in MiB
    #[arg(long, value_name = "MIB", default_value_t = 10,
          value_parser = clap::value_parser!(u64).range(1..=MAX_CAP_MIB))]
    max_down_mib: u64,
    /// Most data to upload in one check, in MiB
    #[arg(long, value_name = "MIB", default_value_t = 20,
          value_parser = clap::value_parser!(u64).range(1..=MAX_CAP_MIB))]
    max_up_mib: u64,
    /// Largest size of the database in MB, at first 100. The database remembers it. Over
    /// it, each stored check deletes the oldest 10 %
    #[arg(long, value_name = "MB", value_parser = clap::value_parser!(u64).range(1..=1_000_000))]
    max_mb: Option<u64>,
    /// Do not ask a public service for the name of the provider
    #[arg(long)]
    no_isp_lookup: bool,
}

impl CheckArgs {
    /// Stores the wanted size limit and tells when it will cost data. Only for a command that
    /// nothing can refuse any more: a running collector follows the new limit at once.
    fn apply_limit(&self, store: &Store) -> Outcome {
        let Some(mb) = self.max_mb else {
            return Ok(());
        };
        store.set_limit(mb * 1_000_000)?;
        let info = store.info()?;
        if info.size_bytes >= info.max_bytes {
            print(&format!(
                "The database has {}. Each stored check deletes the oldest 10 % until it fits.\n",
                report::size(&info)
            ));
        }
        Ok(())
    }

    fn limits(&self) -> Limits {
        Limits {
            max_down_bytes: self.max_down_mib * MIB,
            max_up_bytes: self.max_up_mib * MIB,
            lookup_isp: !self.no_isp_lookup,
        }
    }
}

pub fn main(engine: Engine) -> ExitCode {
    match run(Cli::parse(), engine) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report::warn(&e.to_string());
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli, engine: Engine) -> Outcome {
    // Only on demand: a demo needs no home directory.
    let db = || -> Result<PathBuf, Box<dyn Error>> {
        Ok(match cli.db {
            Some(db) => std::path::absolute(db)?,
            None => default_db(std::env::var_os("XDG_DATA_HOME"), std::env::home_dir())
                .ok_or("no home directory found; choose a file with --db")?,
        })
    };
    match cli.command {
        Task::Run(args) => collect(&db()?, &args, engine),
        Task::Once { no_store, check } => once(&db()?, !no_store, &check, engine),
        Task::Serve { port, open } => serve(db()?, port, open),
        Task::Status => status(&db()?),
        Task::Demo { file } => write_demo(&file, &*stop_on_signal()?),
    }
}

/// `XDG_DATA_HOME` counts only as an absolute path, as its specification says.
fn default_db(xdg_data: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    let data = xdg_data.map(PathBuf::from).filter(|p| p.is_absolute());
    let home = home.filter(|p| p.is_absolute());
    let data = data.or_else(|| home.map(|home| home.join(".local/share")))?;
    Some(data.join("scsc/scsc.db"))
}

/// Opens the database for writing. Nobody who knows only an older format may write to it while
/// the format changes, or after.
fn open_store(db: &Path) -> Result<Store, Box<dyn std::error::Error>> {
    let _alone = match Store::is_older(db)? {
        true => Some((lock_collector(db)?, lock_check(db)?)),
        false => None,
    };
    let store = Store::open(db, None)?;
    if let Some(copy) = &store.old_copy {
        report::warn(&format!(
            "the database has a new format now; a copy of the old one is in {}",
            copy.display()
        ));
    }
    Ok(store)
}

fn lock_collector(db: &Path) -> Result<CollectorLock, Box<dyn std::error::Error>> {
    let lock = CollectorLock::acquire(db)?;
    Ok(lock.ok_or_else(|| format!("another collector is running for {}", db.display()))?)
}

fn lock_check(db: &Path) -> Result<CheckLock, Box<dyn std::error::Error>> {
    Ok(CheckLock::acquire(db)?.ok_or("a check is running; try again in a minute")?)
}

fn collect(db: &Path, args: &RunArgs, engine: Engine) -> Outcome {
    let store = open_store(db)?;
    let _lock = lock_collector(db)?;
    store.still_fits()?;
    let dashboard = match args.serve {
        true => Some(Dashboard::start(db.into(), args.port)?),
        false => None,
    };
    args.check.apply_limit(&store)?;
    let max_bytes = store.limit()?;
    // Not earlier: all of the above may wait for the database, and Ctrl-C must end that too.
    let stop = stop_on_signal()?;
    let limits = args.check.limits();
    print(&format!(
        "SCSC collects into {}\n\
         Limits: {} MB for the database, {} MiB down and {} MiB up per check\n",
        report::path(db),
        max_bytes / 1_000_000,
        args.check.max_down_mib,
        args.check.max_up_mib,
    ));
    if let Some(dashboard) = &dashboard {
        tell_address(dashboard);
    }
    print("Ctrl-C ends the program.\n");
    let watch = !args.no_watch;
    let system = System::new(engine, stop, watch, Terminal::detect());
    let mut collector = Collector::new(system, store, limits, watch, fastrand::Rng::new());
    let checks = collector.run();
    if let Some(dashboard) = dashboard {
        dashboard.stop();
    }
    print(&format!("\nGoodbye. Checks in this run: {checks}\n"));
    Ok(collector.all_stored()?)
}

fn once(db: &Path, keep: bool, args: &CheckArgs, engine: Engine) -> Outcome {
    // Open first: better no check than one whose result is lost.
    let mut store = match keep {
        true => Some(open_store(db)?),
        false => None,
    };
    // Without a database there is no collector either.
    let _lock = match db.exists() {
        true => Some(lock_check(db)?),
        false => None,
    };
    let began = now_ms();
    if let Some(store) = &mut store {
        store.still_fits()?;
        args.apply_limit(store)?;
        store.begin_check(began)?;
    }
    report::warn("checking, this takes up to a minute");
    let plan = Plan::random(&mut fastrand::Rng::new(), &args.limits());
    let Some(outcome) = guarded(engine.measure, &plan, &AtomicBool::new(false)) else {
        return Err("the check ended without a result".into());
    };
    print(&report::summary(&outcome.measurement));
    if let Some(store) = &mut store {
        let cleanup = store.finish_check(began, &outcome)?;
        if let Some(line) = report::cleanup(&cleanup) {
            print(&format!("{line}\n"));
        }
        if let Some(warning) = cleanup.warning {
            report::warn(&warning);
        }
    }
    match outcome.measurement.status {
        Status::Failed => Err("the check failed: nothing was measured".into()),
        Status::Ok | Status::Partial => Ok(()),
    }
}

fn serve(db: PathBuf, port: u16, open: bool) -> Outcome {
    let stop = stop_on_signal()?;
    let dashboard = Dashboard::start(db, port)?;
    tell_address(&dashboard);
    if open {
        open_browser(dashboard.url());
    }
    while !stop.wait(Duration::from_secs(3_600)) {}
    dashboard.stop();
    Ok(())
}

fn tell_address(dashboard: &Dashboard) {
    print(&format!("Dashboard: {}\n", dashboard.url()));
}

fn status(db_path: &Path) -> Outcome {
    let path = report::path(db_path);
    let Some(db) = Db::open_read_only(db_path)? else {
        print(&format!(
            "No data yet ({path}).\n\nNext steps:\n{}",
            next_steps(true)
        ));
        return Ok(());
    };
    let info = db.info()?;
    let mut text = format!("Database: {path}\nSize:     {}\n", report::size(&info));
    text += &format!("Checks:   {}\n", info.count);
    if let Some(first) = info.first_ms {
        text += &format!("Since:    {}\n", report::local_time(first));
    }
    if let Some(last) = db.last()? {
        text += &format!("\nLast check:\n{}", report::summary(&last));
    }
    text += "\nSince the beginning:\n";
    text += &report::totals(&db.totals()?);
    text += "\nOutages in the last 24 hours:\n";
    let watch = db.pulses(Some(now_ms() - DAY_MS), None)?;
    if watch.buckets.is_empty() {
        text += "  unknown, the every-minute watch did not run\n";
    } else if watch.outages.is_empty() {
        text += "  none\n";
    }
    for outage in &watch.outages {
        text += &format!("  {}\n", report::outage(outage));
    }
    let running = CollectorLock::acquire(db_path).map(|lock| lock.is_none());
    text += match &running {
        Ok(true) => "\nThe collector is running.\n",
        Ok(false) => "\nThe collector is not running.\n",
        Err(e) => {
            report::warn(&format!("cannot see whether the collector is running: {e}"));
            "\nIt is not known whether the collector is running.\n"
        }
    };
    let steps = next_steps(matches!(running, Ok(false)));
    print(&format!("{text}\nNext steps:\n{steps}"));
    Ok(())
}

/// `stopped` only when it is certain that no collector is running.
fn next_steps(stopped: bool) -> &'static str {
    if stopped {
        "  scsc once              do one check now
  scsc run --serve       collect every hour and serve the dashboard
  scsc serve --open      only show the dashboard\n"
    } else {
        "  scsc serve --open      show the dashboard (not needed with `run --serve`)\n"
    }
}

fn write_demo(file: &Path, stop: &Stop) -> Outcome {
    // Creating it here is the check: nothing can come in between.
    if let Err(e) = fs::File::create_new(file) {
        return Err(match e.kind() {
            ErrorKind::AlreadyExists => format!("{} exists already", file.display()),
            _ => format!("cannot create {}: {e}", file.display()),
        }
        .into());
    }
    let filled = fill_demo(file, stop);
    if filled.is_err() {
        // It is ours and of no use, and the next try needs the name.
        let _ = fs::remove_file(file);
    }
    filled
}

fn fill_demo(file: &Path, stop: &Stop) -> Outcome {
    let go_on = || match stop.wait(Duration::ZERO) {
        true => Err("stopped: no demo data written"),
        false => Ok(()),
    };
    let demo = demo::generate(now_ms(), &TimeZone::system(), DEMO_SEED);
    go_on()?;
    let mut store = Store::open(file, None)?;
    // In parts, so that Ctrl-C need not wait for all of them.
    for part in demo.checks.chunks(100) {
        store.insert_all(part)?;
        go_on()?;
    }
    store.insert_pulses(&demo.pulses)?;
    go_on()?;
    print(&format!(
        "Wrote {} made-up checks. To see them: scsc serve --open --db {}\n",
        demo.checks.len(),
        report::path(file)
    ));
    Ok(())
}

fn stop_on_signal() -> Result<Arc<Stop>, ctrlc::Error> {
    let stop = Arc::new(Stop::default());
    let handle = stop.clone();
    ctrlc::set_handler(move || handle.set())?;
    Ok(stop)
}

fn open_browser(url: String) {
    let program = BROWSER_OPENER;
    // In a thread, because some openers stay until the browser is closed.
    thread::spawn(move || {
        if let Err(e) = Command::new(program).arg(&url).status() {
            report::warn(&format!(
                "cannot open the browser ({e}); open {url} yourself"
            ));
        }
    });
}

/// Output to a closed pipe is no reason to crash.
fn print(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, full};

    fn parse(line: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(line.split(' '))
    }

    fn engine() -> Engine {
        Engine {
            measure: |plan, _| {
                let mut outcome = full(now_ms());
                outcome.measurement.download_bytes = i64::try_from(plan.download.max_bytes).ok();
                Some(outcome)
            },
            pulser: testutil::pulser,
        }
    }

    #[test]
    fn definition_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn defaults_are_those_of_the_limits() {
        let cli = parse("scsc run").unwrap();
        assert!(matches!(
            cli.command,
            Task::Run(args) if args.check.limits() == Limits::default() && args.check.max_mb.is_none() && !args.no_watch && !args.serve
        ));
    }

    #[test]
    fn options_reach_the_limits() {
        let cli =
            parse("scsc once --max-down-mib 3 --max-up-mib 4 --no-isp-lookup --db x").unwrap();
        let expected = Limits {
            max_down_bytes: 3 * 1_048_576,
            max_up_bytes: 4 * 1_048_576,
            lookup_isp: false,
        };
        assert!(matches!(cli.command, Task::Once { check, .. } if check.limits() == expected));
    }

    #[test]
    fn bad_input_is_refused() {
        for line in [
            "scsc",
            "scsc fly",
            "scsc run --max-mb 0",
            "scsc run --max-mb -5",
            "scsc status --max-mb 5",
            "scsc serve --max-mb 5",
            "scsc once --no-store --max-mb 5",
            "scsc run --max-down-mib 0",
            "scsc run --max-up-mib 1001",
            "scsc run --max-down-mib ten",
            "scsc run --port 9000",
            "scsc serve --port 70000",
            "scsc demo",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
        assert!(parse("scsc run --serve --port 9000").is_ok());
    }

    #[test]
    fn default_database_follows_the_xdg_rules() {
        let home = || Some(PathBuf::from("/home/me"));
        let at = |xdg: &str| default_db(Some(xdg.into()), home()).unwrap();
        assert_eq!(at("/data"), Path::new("/data/scsc/scsc.db"));
        let fallback = Path::new("/home/me/.local/share/scsc/scsc.db");
        assert_eq!(at(""), fallback);
        assert_eq!(at("relative"), fallback);
        assert_eq!(default_db(None, home()).unwrap(), fallback);
        assert_eq!(default_db(None, None), None);
    }

    #[test]
    fn check_without_a_result_is_an_error() {
        let cancelled = Engine {
            measure: |_, _| None,
            ..engine()
        };
        let error = run(parse("scsc once --no-store").unwrap(), cancelled);
        assert!(error.unwrap_err().to_string().contains("without a result"));
    }

    #[test]
    fn once_stores_its_result_unless_told_not_to() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        let line = format!("scsc once --max-down-mib 1 --db {}", db.display());
        run(parse(&format!("{line} --no-store")).unwrap(), engine()).unwrap();
        assert!(!db.exists());
        run(parse(&line).unwrap(), engine()).unwrap();
        let last = Db::open_read_only(&db).unwrap().unwrap().last().unwrap();
        let bytes = last.unwrap().download_bytes.unwrap();
        assert!((786_432..=1_048_576).contains(&bytes));
    }

    #[test]
    fn an_older_database_is_copied_and_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        let old = rusqlite::Connection::open(&db).unwrap();
        old.execute_batch(testutil::RELEASED_FORMATS[0]).unwrap();
        old.execute_batch("PRAGMA application_id = 0x53435343; PRAGMA user_version = 1;")
            .unwrap();
        drop(old);
        let once = || {
            let line = format!("scsc once --db {}", db.display());
            run(parse(&line).unwrap(), engine())
        };
        // An older program that still runs would go on writing the old format.
        for (lock, reason) in [("a.db.lock", "collector"), ("a.db.check.lock", "a check")] {
            let held = fs::File::create(dir.path().join(lock)).unwrap();
            held.lock().unwrap();
            let error = once().unwrap_err().to_string();
            assert!(
                error.contains(reason) && error.contains("is running"),
                "{error}"
            );
            assert!(Store::is_older(&db).unwrap());
        }
        once().unwrap();
        let names = fs::read_dir(dir.path()).unwrap();
        let copies = names
            .filter(|f| f.as_ref().unwrap().path().extension() == Some("bak".as_ref()))
            .count();
        assert_eq!(copies, 1);
        let count = |db: Db| db.info().unwrap().count;
        assert_eq!(Db::open_read_only(&db).unwrap().map(count), Some(1));
    }

    #[test]
    fn size_limit_is_kept_in_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        write_demo(&db, &Stop::default()).unwrap();
        // One check more each time; returns the number of checks after it.
        let once = |options: &str| {
            let line = format!("scsc once --db {}{options}", db.display());
            run(parse(&line).unwrap(), engine()).unwrap();
            let db = Db::open_read_only(&db).unwrap().unwrap();
            db.info().unwrap().count
        };
        assert_eq!(once(""), 1_441);
        // Far above the new limit, but one check deletes one tenth only.
        assert_eq!(once(" --max-mb 1"), 1_442 - 145);
        // Without the option the limit stays as it is.
        assert_eq!(once(""), 1_298 - 130);
        assert_eq!(once(" --max-mb 500"), 1_169);
        assert_eq!(once(""), 1_170);
    }

    #[test]
    fn once_does_not_measure_beside_another_check() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        let line = format!("scsc once --db {}", db.display());
        run(parse(&line).unwrap(), engine()).unwrap();
        let running = fs::File::create(dir.path().join("a.db.check.lock")).unwrap();
        running.lock().unwrap();
        for line in [line.clone(), format!("{line} --no-store")] {
            let error = run(parse(&line).unwrap(), engine()).unwrap_err();
            assert!(error.to_string().contains("is running"), "{error}");
        }
        drop(running);
        run(parse(&line).unwrap(), engine()).unwrap();
        let count = |db: Db| db.info().unwrap().count;
        assert_eq!(Db::open_read_only(&db).unwrap().map(count), Some(2));
    }

    #[test]
    fn refused_command_leaves_the_size_limit_alone() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        drop(Store::open(&db, Some(77_000_000)).unwrap());
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let serve = format!("run --serve --port {}", port.local_addr().unwrap().port());
        for (command, lock, reason) in [
            ("once", "a.db.check.lock", "a check is running"),
            ("run", "a.db.lock", "another collector is running"),
            (&serve, "not-locked", "is in use"),
        ] {
            let held = fs::File::create(dir.path().join(lock)).unwrap();
            held.lock().unwrap();
            let line = format!("scsc {command} --max-mb 1 --db {}", db.display());
            let error = run(parse(&line).unwrap(), engine()).unwrap_err();
            let limit = Db::open_read_only(&db).unwrap().unwrap().limit().unwrap();
            assert_eq!(limit, 77_000_000, "{command}");
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[test]
    fn check_that_measured_nothing_is_stored_and_ends_with_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        let offline = Engine {
            measure: |_, _| Some(testutil::empty(now_ms())),
            ..engine()
        };
        for options in ["", " --no-store"] {
            let line = format!("scsc once --db {}{options}", db.display());
            let error = run(parse(&line).unwrap(), offline).unwrap_err();
            assert!(error.to_string().contains("nothing was measured"));
        }
        let db = Db::open_read_only(&db).unwrap().unwrap();
        assert_eq!(db.last().unwrap().unwrap().status, Status::Failed);
        assert_eq!(db.info().unwrap().count, 1);
        assert!(db.interrupted().unwrap().is_empty());
    }

    #[test]
    fn help_explains_the_exit_codes() {
        for command in ["run", "once"] {
            let help = parse(&format!("scsc {command} --help")).unwrap_err();
            let help = help.to_string();
            assert!(help.contains("Exit codes:\n  0  "), "{help}");
            assert!(help.contains("\n  1  ") && help.contains("\n  2  "));
        }
    }
}
