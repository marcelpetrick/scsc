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

use clap::{Args, Parser, Subcommand};
use jiff::tz::TimeZone;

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
    Run(RunArgs),
    /// Do one check now and print the result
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
    /// Opens the database for writing. Tells when the wanted limit will cost data.
    fn open(&self, db: &Path) -> Result<Store, Box<dyn Error>> {
        let store = Store::open(db, self.max_mb.map(|mb| mb * 1_000_000))?;
        let info = store.info()?;
        if self.max_mb.is_some() && info.size_bytes >= info.max_bytes {
            print(&format!(
                "The database has {}. Each stored check deletes the oldest 10 % until it fits.\n",
                report::size(&info)
            ));
        }
        Ok(store)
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
            let _ = writeln!(std::io::stderr(), "scsc: {e}");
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
        Task::Demo { file } => write_demo(&file),
    }
}

/// `XDG_DATA_HOME` counts only as an absolute path, as its specification says.
fn default_db(xdg_data: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    let data = xdg_data.map(PathBuf::from).filter(|p| p.is_absolute());
    let home = home.filter(|p| p.is_absolute());
    let data = data.or_else(|| home.map(|home| home.join(".local/share")))?;
    Some(data.join("scsc/scsc.db"))
}

fn collect(db: &Path, args: &RunArgs, engine: Engine) -> Outcome {
    let stop = stop_on_signal()?;
    let store = args.check.open(db)?;
    let _lock = CollectorLock::acquire(db)?
        .ok_or_else(|| format!("another collector is running for {}", db.display()))?;
    let limits = args.check.limits();
    print(&format!(
        "SCSC collects into {}\n\
         Limits: {} MB for the database, {} MiB down and {} MiB up per check\n",
        db.display(),
        store.limit()? / 1_000_000,
        args.check.max_down_mib,
        args.check.max_up_mib,
    ));
    let dashboard = match args.serve {
        true => Some(start_dashboard(db.into(), args.port)?),
        false => None,
    };
    print("Ctrl-C ends the program.\n");
    let watch = !args.no_watch;
    let system = System::new(engine, stop, watch, Terminal::detect());
    let checks = Collector::new(system, store, limits, watch, fastrand::Rng::new()).run();
    if let Some(dashboard) = dashboard {
        dashboard.stop();
    }
    print(&format!("\nGoodbye. Checks in this run: {checks}\n"));
    Ok(())
}

fn once(db: &Path, keep: bool, args: &CheckArgs, engine: Engine) -> Outcome {
    // Open first: better no check than one whose result is lost.
    let mut store = match keep {
        true => Some(args.open(db)?),
        false => None,
    };
    // Without a database there is no collector either.
    let _lock = match db.exists() {
        true => Some(CheckLock::acquire(db)?.ok_or("a check is running; try again in a minute")?),
        false => None,
    };
    let began = now_ms();
    if let Some(store) = &mut store {
        store.begin_check(began)?;
    }
    note("checking, this takes up to a minute");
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
            note(&warning);
        }
    }
    Ok(())
}

fn serve(db: PathBuf, port: u16, open: bool) -> Outcome {
    let stop = stop_on_signal()?;
    let dashboard = start_dashboard(db, port)?;
    if open {
        open_browser(dashboard.url());
    }
    while !stop.wait(std::time::Duration::from_secs(3_600)) {}
    dashboard.stop();
    Ok(())
}

fn start_dashboard(db: PathBuf, port: u16) -> Result<Dashboard, String> {
    let dashboard = Dashboard::start(db, port)?;
    print(&format!("Dashboard: {}\n", dashboard.url()));
    Ok(dashboard)
}

fn status(db_path: &Path) -> Outcome {
    let path = db_path.display();
    let Some(db) = Db::open_read_only(db_path)? else {
        print(&format!(
            "No data yet ({path}).\n\nNext steps:\n{}",
            next_steps(false)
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
    let running = CollectorLock::acquire(db_path)?.is_none();
    text += match running {
        true => "\nThe collector is running.\n",
        false => "\nThe collector is not running.\n",
    };
    print(&format!("{text}\nNext steps:\n{}", next_steps(running)));
    Ok(())
}

fn next_steps(running: bool) -> &'static str {
    if running {
        "  scsc serve --open      show the dashboard (not needed with `run --serve`)\n"
    } else {
        "  scsc once              do one check now
  scsc run --serve       collect every hour and serve the dashboard
  scsc serve --open      only show the dashboard\n"
    }
}

fn write_demo(file: &Path) -> Outcome {
    // Creating it here is the check: nothing can come in between.
    if let Err(e) = fs::File::create_new(file) {
        return Err(match e.kind() {
            ErrorKind::AlreadyExists => format!("{} exists already", file.display()),
            _ => format!("cannot create {}: {e}", file.display()),
        }
        .into());
    }
    let demo = demo::generate(now_ms(), &TimeZone::system(), DEMO_SEED);
    let mut store = Store::open(file, None)?;
    store.insert_all(&demo.checks)?;
    store.insert_pulses(&demo.pulses)?;
    print(&format!(
        "Wrote {} made-up checks. To see them: scsc serve --open --db {}\n",
        demo.checks.len(),
        file.display()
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
            note(&format!(
                "cannot open the browser ({e}); open {url} yourself"
            ));
        }
    });
}

/// Output to a closed pipe is no reason to crash.
fn print(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "scsc: {text}");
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
    fn size_limit_is_kept_in_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        write_demo(&db).unwrap();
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
}
