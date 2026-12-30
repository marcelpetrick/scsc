// SPDX-License-Identifier: GPL-3.0-or-later

//! The SQLite file.

use std::fmt;
use std::io::ErrorKind;
use std::ops::Deref;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{FromSql, Value, ValueRef};
use rusqlite::{Connection, ErrorCode, OpenFlags, Row, TransactionBehavior, ffi, params};
use scsc_core::pulse::{MAX_GAP_MS, PulseSummary};
use scsc_core::{
    ApiPulses, ApiSamples, Computer, Measurement, Phase, PingPoint, PingSample, Pulse, PulseReply,
    ThroughputSample, Totals,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::measure::Outcome;

/// Marks a file as ours ("SCSC"), so that another program's database is never touched.
const APPLICATION_ID: i64 = 0x5343_5343;
/// How long to wait for another program that uses the file.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// So many pulses are stored between two looks at the size of the file.
const PULSES_PER_SIZE_CHECK: usize = 60;
/// Size limit of a database for which nobody has chosen one.
pub const DEFAULT_MAX_BYTES: u64 = 100_000_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

/// Entry N brings a file from version N to N + 1. Only ever append here.
const MIGRATIONS: &[&str] = &[SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4];
/// The first version with the table `settings`.
const WITH_SETTINGS: i64 = 2;
/// The settings that hold what the deleted checks and pings had added to the totals.
const GONE: [&str; 6] = [
    "gone_checks",
    "gone_download_bytes",
    "gone_upload_bytes",
    "gone_pings_sent",
    "gone_pings_lost",
    "gone_watched_minutes",
];
const GONE_SINCE: &str = "gone_since_ms";
/// The first version that knows how busy the computer was in each minute.
const WITH_COMPUTER: i64 = 4;

/// How busy the computer was, in each check and with each ping of the watch. There, shares are
/// whole tenths of a percent, because small whole numbers need the least space.
const SCHEMA_V4: &str = "
ALTER TABLE measurements ADD COLUMN swap_used_mb INTEGER;
ALTER TABLE measurements ADD COLUMN tasks_waiting INTEGER;
ALTER TABLE measurements ADD COLUMN tasks_blocked INTEGER;
ALTER TABLE measurements ADD COLUMN cpu_wait_pct REAL;
ALTER TABLE measurements ADD COLUMN mem_wait_pct REAL;
ALTER TABLE pulses ADD COLUMN cpu_tenths INTEGER;
ALTER TABLE pulses ADD COLUMN mem_used_tenths INTEGER;
ALTER TABLE pulses ADD COLUMN swap_used_mb INTEGER;
ALTER TABLE pulses ADD COLUMN tasks_waiting INTEGER;
ALTER TABLE pulses ADD COLUMN tasks_blocked INTEGER;
ALTER TABLE pulses ADD COLUMN cpu_wait_tenths INTEGER;
ALTER TABLE pulses ADD COLUMN mem_wait_tenths INTEGER;
";

/// The ping to the router under load, apart for each direction. Before, both directions shared
/// one median. It stays only where a single direction was measured; else nobody can tell what
/// it stands for.
const SCHEMA_V3: &str = "
ALTER TABLE measurements ADD COLUMN gateway_loaded_ping_up_ms REAL;
UPDATE measurements SET
    gateway_loaded_ping_up_ms = CASE WHEN download_mbps IS NULL THEN gateway_loaded_ping_ms END,
    gateway_loaded_ping_ms = CASE WHEN upload_mbps IS NULL THEN gateway_loaded_ping_ms END
WHERE gateway_loaded_ping_ms IS NOT NULL;
";

const SCHEMA_V2: &str =
    "CREATE TABLE settings (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;";

const SCHEMA_V1: &str = "
CREATE TABLE measurements (
    id INTEGER PRIMARY KEY,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER NOT NULL,
    utc_offset_min INTEGER NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    hostname TEXT NOT NULL,
    os TEXT NOT NULL,
    conn_type TEXT NOT NULL,
    interface TEXT,
    ssid TEXT,
    wifi_signal_dbm REAL,
    wifi_freq_mhz INTEGER,
    wifi_width_mhz INTEGER,
    wifi_ap TEXT,
    wifi_roamed INTEGER,
    wifi_power_save INTEGER,
    wifi_retry_pct REAL,
    wifi_channel_busy_pct REAL,
    link_speed_mbps REAL,
    vpn_active INTEGER NOT NULL,
    isp TEXT,
    asn INTEGER,
    country TEXT,
    ping_target TEXT,
    ping_ms REAL,
    ping_min_ms REAL,
    ping_max_ms REAL,
    ping_jitter_ms REAL,
    packet_loss_pct REAL,
    loaded_ping_ms REAL,
    loaded_ping_up_ms REAL,
    gateway_ping_ms REAL,
    gateway_jitter_ms REAL,
    gateway_loss_pct REAL,
    gateway_loaded_ping_ms REAL,
    isp_hop_ping_ms REAL,
    isp_hop_jitter_ms REAL,
    isp_hop_loss_pct REAL,
    dns_ms REAL,
    tcp_connect_ms REAL,
    ip_version INTEGER,
    tcp_retrans_pct REAL,
    interface_errors INTEGER,
    download_mbps REAL,
    download_jitter_mbps REAL,
    download_bytes INTEGER,
    download_ms INTEGER,
    download_server TEXT,
    upload_mbps REAL,
    upload_jitter_mbps REAL,
    upload_bytes INTEGER,
    upload_ms INTEGER,
    upload_server TEXT,
    cpu_pct REAL,
    load1 REAL,
    cpu_count INTEGER,
    mem_used_pct REAL,
    background_rx_mbps REAL,
    background_tx_mbps REAL,
    on_battery INTEGER,
    under_load INTEGER NOT NULL,
    load_reason TEXT
);
CREATE INDEX measurements_started ON measurements (started_at_ms);
-- phase: 0 = download, 1 = upload
CREATE TABLE samples (
    measurement_id INTEGER NOT NULL REFERENCES measurements (id) ON DELETE CASCADE,
    phase INTEGER NOT NULL CHECK (phase IN (0, 1)),
    t_ms INTEGER NOT NULL,
    mbps REAL NOT NULL,
    PRIMARY KEY (measurement_id, phase, t_ms)
) WITHOUT ROWID;
-- point: 0 = gateway, 1 = first router of the provider, 2 = server; rtt_ms NULL = no reply
CREATE TABLE ping_samples (
    measurement_id INTEGER NOT NULL REFERENCES measurements (id) ON DELETE CASCADE,
    point INTEGER NOT NULL CHECK (point IN (0, 1, 2)),
    t_ms INTEGER NOT NULL,
    rtt_ms REAL,
    PRIMARY KEY (measurement_id, point, t_ms)
) WITHOUT ROWID;
-- Checks that have begun but are not stored yet
CREATE TABLE started (at_ms INTEGER PRIMARY KEY);
-- Round trips in microseconds; -1 = lost, NULL = not tried
CREATE TABLE pulses (
    at_ms INTEGER PRIMARY KEY,
    gateway INTEGER,
    isp_hop INTEGER,
    internet INTEGER
);
";

#[derive(Debug)]
pub enum StoreError {
    Sqlite {
        /// Where it is known.
        path: Option<PathBuf>,
        error: rusqlite::Error,
    },
    Io(PathBuf, std::io::Error),
    NotOurs(PathBuf),
    Damaged {
        /// Where it is known.
        path: Option<PathBuf>,
        detail: String,
        /// Nothing was written before the damage was found.
        untouched: bool,
    },
    /// The file was read as one that nobody changes, but perhaps somebody did.
    InUse {
        path: PathBuf,
        detail: String,
    },
    NewerVersion {
        path: PathBuf,
        found: i64,
    },
    /// The file still has its old format and all its data.
    NotUpdated(Box<StoreError>),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite { path: None, error } => write!(f, "database error: {error}"),
            Self::Sqlite {
                path: Some(path),
                error,
            } => {
                let (path, error) = (path.display().to_string(), error.to_string());
                // The library names a file that it cannot open, too.
                let short = error.strip_suffix(&format!(": {path}"));
                write!(f, "{path}: database error: {}", short.unwrap_or(&error))
            }
            Self::Io(path, e) => write!(f, "{}: {e}", path.display()),
            Self::NotOurs(path) => write!(
                f,
                "{} is not an scsc database; it was left as it is. Choose another file with --db, \
                 or, if it should be one and is damaged, {}",
                path.display(),
                start_again(Some(path))
            ),
            Self::Damaged {
                path,
                detail,
                untouched,
            } => write!(
                f,
                "the database is damaged ({detail}){}. To go on, {}",
                if *untouched {
                    "; it was left as it is"
                } else {
                    ""
                },
                start_again(path.as_deref())
            ),
            Self::InUse { path, detail } => write!(
                f,
                "{} could not be read ({detail}). It may be in use by another program; try again. If that does not help, use another copy of the file",
                path.display()
            ),
            Self::NewerVersion { path, found } => write!(
                f,
                "{} was written by a newer scsc (format {found}, this program knows up to {}); please update scsc",
                path.display(),
                MIGRATIONS.len()
            ),
            Self::NotUpdated(e) => write!(
                f,
                "{e}; the update of the database to its new format failed, and the file was left as it is"
            ),
        }
    }
}

impl StoreError {
    /// Names the file of the database.
    fn of(self, path: &Path) -> Self {
        match self {
            Self::Sqlite { error, .. } => Self::Sqlite {
                path: Some(path.into()),
                error,
            },
            Self::Damaged {
                detail, untouched, ..
            } => Self::Damaged {
                path: Some(path.into()),
                detail,
                untouched,
            },
            e => e,
        }
    }

    /// The same error when something was written before it.
    fn after_writing(self) -> Self {
        match self {
            Self::Damaged { path, detail, .. } => Self::Damaged {
                path,
                detail,
                untouched: false,
            },
            e => e,
        }
    }

    /// The same error when the file was read as one that nobody changes. A change meanwhile looks
    /// like damage, so nothing can be said about the file itself.
    fn while_unchanging(self, path: &Path) -> Self {
        let detail = match self {
            Self::Sqlite { error, .. } => error.to_string(),
            Self::Damaged { .. } => "its parts do not fit together".into(),
            e => return e,
        };
        Self::InUse {
            path: path.into(),
            detail,
        }
    }
}

/// The way out of a file that cannot be used.
fn start_again(path: Option<&Path>) -> String {
    let path = path.map_or("the file".into(), |p| p.display().to_string());
    format!("move {path} (and its -wal file, if there is one) to another place, then start again")
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Damaged {
                path: None,
                detail: e.to_string(),
                untouched: true,
            },
            _ => Self::Sqlite {
                path: None,
                error: e,
            },
        }
    }
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub size_bytes: u64,
    pub count: u64,
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    pub max_bytes: u64,
}

/// Read access.
pub struct Db {
    conn: Connection,
    path: PathBuf,
    version: i64,
    /// Opened as a file that nobody changes, so SQLite does not see when somebody does.
    unchanging: bool,
}

impl Db {
    /// Opens the file read-only. `None` when there is no database yet.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>> {
        if !exists(path)? {
            return Ok(None);
        }
        let (conn, version, unchanging) = connect_to_read(path).map_err(|e| e.of(path))?;
        // Reading copes with what older versions lack.
        Ok((version > 0).then(|| Self {
            conn,
            path: path.into(),
            version,
            unchanging,
        }))
    }

    /// Errors of this work name the file.
    fn named<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        work().map_err(|e| match self.unchanging {
            true => e.while_unchanging(&self.path),
            false => e.of(&self.path),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The largest size this database may have.
    pub fn limit(&self) -> Result<u64> {
        self.named(|| {
            let stored = self.setting("max_bytes")?;
            Ok(stored.map_or(DEFAULT_MAX_BYTES, i64::unsigned_abs))
        })
    }

    /// `None` when nobody has stored it.
    fn setting(&self, name: &str) -> Result<Option<i64>> {
        if self.version < WITH_SETTINGS {
            return Ok(None);
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT value FROM settings WHERE name = ?1")?;
        let stored = stmt.query_map([name], |r| r.get(0))?.next();
        Ok(stored.transpose()?)
    }

    /// Checks that started in the given range, both ends included, oldest first.
    pub fn range(&self, from_ms: Option<i64>, to_ms: Option<i64>) -> Result<Vec<Measurement>> {
        self.named(|| {
            let mut stmt = self.conn.prepare_cached(
                "SELECT * FROM measurements WHERE started_at_ms BETWEEN ?1 AND ?2
                 ORDER BY started_at_ms, id",
            )?;
            let bounds = [from_ms.unwrap_or(i64::MIN), to_ms.unwrap_or(i64::MAX)];
            let rows = stmt.query_map(bounds, read_measurement)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// `None` when there is no check with this id.
    pub fn samples(&self, id: i64) -> Result<Option<ApiSamples>> {
        self.named(|| {
            let known: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM measurements WHERE id = ?1)",
                [id],
                |r| r.get(0),
            )?;
            if !known {
                return Ok(None);
            }
            let mut stmt = self.conn.prepare_cached(
                "SELECT phase, t_ms, mbps FROM samples WHERE measurement_id = ?1 ORDER BY phase, t_ms",
            )?;
            let samples = stmt.query_map([id], |r| {
                Ok(ThroughputSample {
                    phase: match r.get(0)? {
                        0 => Phase::Download,
                        _ => Phase::Upload,
                    },
                    t_ms: r.get(1)?,
                    mbps: r.get(2)?,
                })
            })?;
            let samples = samples.collect::<rusqlite::Result<_>>()?;
            let mut stmt = self.conn.prepare_cached(
                "SELECT point, t_ms, rtt_ms FROM ping_samples WHERE measurement_id = ?1
                 ORDER BY point, t_ms",
            )?;
            let pings = stmt.query_map([id], |r| {
                Ok(PingSample {
                    point: match r.get(0)? {
                        0 => PingPoint::Gateway,
                        1 => PingPoint::IspHop,
                        _ => PingPoint::Server,
                    },
                    t_ms: r.get(1)?,
                    rtt_ms: r.get(2)?,
                })
            })?;
            let pings = pings.collect::<rusqlite::Result<_>>()?;
            Ok(Some(ApiSamples { samples, pings }))
        })
    }

    /// Buckets and outages of the every-minute watch. Both ends are included.
    pub fn pulses(&self, from_ms: Option<i64>, to_ms: Option<i64>) -> Result<ApiPulses> {
        self.named(|| {
            let bounds = [from_ms.unwrap_or(i64::MIN), to_ms.unwrap_or(i64::MAX)];
            // Two queries, because only a lone MIN or MAX is answered from the key directly.
            let edge = |function: &str| -> rusqlite::Result<Option<i64>> {
                let sql =
                    format!("SELECT {function}(at_ms) FROM pulses WHERE at_ms BETWEEN ?1 AND ?2");
                self.conn.query_row(&sql, bounds, |r| r.get(0))
            };
            let (Some(first), Some(last)) = (edge("MIN")?, edge("MAX")?) else {
                return Ok(no_pulses());
            };
            let before = self.lost_before(first)?;
            // An outage can be longer than the time around the range in which the router is
            // looked for, so look around its start.
            let start = before.last().map_or(first, |pulse| pulse.at_ms);
            let mut summary = PulseSummary::new(first, last, self.gateway_answers(start, last)?);
            for pulse in before.iter().rev() {
                summary.push_outside(pulse);
            }
            self.each_pulse("BETWEEN ?1 AND ?2 ORDER BY at_ms", [first, last], |pulse| {
                summary.push(&pulse);
                true
            })?;
            if summary.ends_lost() {
                self.each_pulse(
                    "> ?1 AND at_ms <= ?2 ORDER BY at_ms",
                    [last, i64::MAX],
                    |pulse| summary.push_outside(&pulse),
                )?;
            }
            Ok(summary.finish())
        })
    }

    /// The pulses right before this one, newest first, as long as they can belong to the
    /// same outage.
    fn lost_before(&self, first_ms: i64) -> Result<Vec<Pulse>> {
        let mut found = Vec::new();
        let mut next_ms = first_ms;
        let range = "< ?1 AND at_ms >= ?2 ORDER BY at_ms DESC";
        self.each_pulse(range, [first_ms, i64::MIN], |pulse| {
            let near = next_ms - pulse.at_ms <= MAX_GAP_MS;
            let lost = pulse.internet == PulseReply::Lost;
            if lost {
                next_ms = pulse.at_ms;
            }
            let goes_on = near && (lost || pulse.internet == PulseReply::NotTried);
            if goes_on {
                found.push(pulse);
            }
            goes_on
        })?;
        Ok(found)
    }

    /// Reads the pulses one by one until `take` returns false.
    fn each_pulse(
        &self,
        at_ms: &str,
        bounds: [i64; 2],
        mut take: impl FnMut(Pulse) -> bool,
    ) -> Result<()> {
        let known = self.version >= WITH_COMPUTER;
        let computer = if known { COMPUTER_COLUMNS } else { "" };
        let sql = format!(
            "SELECT at_ms, gateway, isp_hop, internet{computer} FROM pulses WHERE at_ms {at_ms}"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(bounds)?;
        while let Some(r) = rows.next()? {
            let pulse = Pulse {
                at_ms: r.get(0)?,
                gateway: reply(r.get(1)?),
                isp_hop: reply(r.get(2)?),
                internet: reply(r.get(3)?),
                computer: match known {
                    true => read_computer(r)?,
                    false => Computer::default(),
                },
            };
            if !take(pulse) {
                break;
            }
        }
        Ok(())
    }

    /// Whether the router answered any ping in this time or up to a day around it.
    pub fn gateway_answers(&self, from_ms: i64, to_ms: i64) -> Result<bool> {
        self.named(|| {
            Ok(self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM pulses WHERE at_ms BETWEEN ?1 AND ?2 AND gateway >= 0)",
                [from_ms.saturating_sub(DAY_MS), to_ms.saturating_add(DAY_MS)],
                |r| r.get(0),
            )?)
        })
    }

    /// Checks that began but were never stored, oldest first.
    pub fn interrupted(&self) -> Result<Vec<i64>> {
        self.named(|| {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT at_ms FROM started ORDER BY at_ms")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Start times of all checks, also of unfinished ones, from `from_ms` on, oldest first.
    pub fn starts_since(&self, from_ms: i64) -> Result<Vec<i64>> {
        self.named(|| {
            let mut stmt = self.conn.prepare_cached(
                "SELECT started_at_ms FROM measurements WHERE started_at_ms >= ?1
                 UNION SELECT at_ms FROM started WHERE at_ms >= ?1 ORDER BY 1",
            )?;
            let rows = stmt.query_map([from_ms], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn info(&self) -> Result<Info> {
        self.named(|| {
            let (count, first_ms, last_ms) = self.conn.query_row(
                "SELECT COUNT(*), MIN(started_at_ms), MAX(started_at_ms) FROM measurements",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)),
            )?;
            Ok(Info {
                size_bytes: self.size()?,
                count: count.unsigned_abs(),
                first_ms,
                last_ms,
                max_bytes: self.limit()?,
            })
        })
    }

    /// What was done since the beginning: the deleted part and the stored one.
    pub fn totals(&self) -> Result<Totals> {
        self.named(|| {
            // One view of the file: a clean-up between two queries would count its checks twice
            // or not at all.
            let _view = self.conn.unchecked_transaction()?;
            let mut gone = [0; GONE.len()];
            for (number, name) in gone.iter_mut().zip(GONE) {
                *number = self.setting(name)?.map_or(0, i64::unsigned_abs);
            }
            let [
                checks,
                download_bytes,
                upload_bytes,
                pings_sent,
                pings_lost,
                watched_minutes,
            ] = gone;
            let gone = Totals {
                checks,
                download_bytes,
                upload_bytes,
                pings_sent,
                pings_lost,
                watched_minutes,
                since_ms: self.setting(GONE_SINCE)?,
            };
            Ok(gone + sum_checks(&self.conn, ALL)? + sum_pulses(&self.conn, ALL)?)
        })
    }

    /// The newest check.
    pub fn last(&self) -> Result<Option<Measurement>> {
        self.named(|| {
            let mut stmt = self.conn.prepare_cached(
                "SELECT * FROM measurements ORDER BY started_at_ms DESC, id DESC LIMIT 1",
            )?;
            let mut rows = stmt.query_map([], read_measurement)?;
            Ok(rows.next().transpose()?)
        })
    }

    /// Main file plus write-ahead log, which lies beside the real file, not beside a link.
    fn size(&self) -> Result<u64> {
        let real = self.path.canonicalize();
        let main = real.and_then(|real| Ok((std::fs::metadata(&real)?.len(), real)));
        let (main, real) = main.map_err(|e| StoreError::Io(self.path.clone(), e))?;
        // The log does not exist while nobody writes.
        Ok(main + std::fs::metadata(beside(&real, "-wal")).map_or(0, |m| m.len()))
    }

    fn pragma(&self, name: &str) -> Result<u64> {
        let n: i64 = self.conn.pragma_query_value(None, name, |r| r.get(0))?;
        Ok(n.unsigned_abs())
    }
}

/// What the size limit did after an insert.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleanup {
    /// Deleted checks.
    pub deleted: usize,
    pub deleted_pulses: usize,
    /// The new data is stored, but the clean-up had a problem.
    pub warning: Option<String>,
}

/// Read and write access.
pub struct Store {
    db: Db,
    pulses_since_size_check: usize,
    /// The copy of the file from before its format was updated just now.
    pub old_copy: Option<PathBuf>,
    /// Replaced in tests to simulate a full disk.
    compact: fn(&Connection) -> rusqlite::Result<()>,
}

impl Deref for Store {
    type Target = Db;
    fn deref(&self) -> &Db {
        &self.db
    }
}

impl Store {
    /// True when opening this file would change its format.
    pub fn is_older(path: &Path) -> Result<bool> {
        if !exists(path)? {
            return Ok(false);
        }
        let version = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|conn| schema_version(&conn, path))
            .map_err(|e| e.of(path))?;
        Ok((1..MIGRATIONS.len() as i64).contains(&version))
    }

    /// Opens the database, creates it if there is none, or updates its format. A given
    /// size limit is stored in it; without one, the stored limit stays.
    pub fn open(path: &Path, max_bytes: Option<u64>) -> Result<Self> {
        Self::open_checked(path, max_bytes).map_err(|e| match e.of(path) {
            // The other errors say it themselves. Look again: the update may be done already.
            e @ (StoreError::Sqlite { .. } | StoreError::Io(..))
                if Self::is_older(path).unwrap_or(false) =>
            {
                StoreError::NotUpdated(Box::new(e))
            }
            e => e,
        })
    }

    /// An error when a newer program has changed the format since this one opened the file. To
    /// be asked under the lock, before anything is written.
    pub fn still_fits(&self) -> Result<()> {
        self.named(|| schema_version(&self.conn, &self.path).map(|_| ()))
    }

    fn open_checked(path: &Path, max_bytes: Option<u64>) -> Result<Self> {
        if exists(path)? {
            // Look first without write access: a foreign file must stay untouched.
            let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            schema_version(&conn, path)?;
            let detail: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
            if detail != "ok" {
                return Err(StoreError::Damaged {
                    path: None,
                    detail,
                    untouched: true,
                });
            }
        } else if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| StoreError::Io(dir.into(), e))?;
        }
        let mut conn = connect(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // A stored check survives even a power cut.
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let old_copy = migrate(&mut conn, path, copy_database)?;
        let store = Self {
            db: Db {
                conn,
                path: path.into(),
                version: MIGRATIONS.len() as i64,
                unchanging: false,
            },
            pulses_since_size_check: 0,
            old_copy,
            compact: |conn| conn.execute_batch("VACUUM"),
        };
        if let Some(max_bytes) = max_bytes {
            // The update may be done already.
            store
                .set_limit(max_bytes)
                .map_err(StoreError::after_writing)?;
        }
        Ok(store)
    }

    /// The largest size this database may have, from now on and for every program.
    pub fn set_limit(&self, max_bytes: u64) -> Result<()> {
        self.named(|| {
            let max_bytes = i64::try_from(max_bytes).unwrap_or(i64::MAX);
            let sql = "INSERT OR REPLACE INTO settings (name, value) VALUES ('max_bytes', ?1)";
            self.conn.execute(sql, [max_bytes])?;
            Ok(())
        })
    }

    /// Stores one check, then keeps the file below the size limit.
    pub fn insert(&mut self, outcome: &Outcome) -> Result<Cleanup> {
        self.insert_all(std::slice::from_ref(outcome))
    }

    /// Writes down that a check begins, so that a crash during the check leaves a trace.
    pub fn begin_check(&mut self, at_ms: i64) -> Result<()> {
        let sql = "INSERT OR IGNORE INTO started (at_ms) VALUES (?1)";
        self.named(|| Ok(self.conn.execute(sql, [at_ms]).map(|_| ())?))
    }

    /// Stores the check that began at this time.
    pub fn finish_check(&mut self, began_ms: i64, outcome: &Outcome) -> Result<Cleanup> {
        self.insert_and_finish(std::slice::from_ref(outcome), Some(began_ms))
    }

    /// Wait only this long for other programs.
    pub fn set_patience(&self, time: Duration) -> Result<()> {
        self.named(|| Ok(self.conn.busy_timeout(time)?))
    }

    /// Stores all checks in one transaction, or none.
    pub fn insert_all(&mut self, outcomes: &[Outcome]) -> Result<Cleanup> {
        self.insert_and_finish(outcomes, None)
    }

    fn insert_and_finish(&mut self, outcomes: &[Outcome], began: Option<i64>) -> Result<Cleanup> {
        self.write_checks(outcomes, began)
            .map_err(|e| e.of(&self.path))?;
        Ok(self.clean_up())
    }

    fn write_checks(&mut self, outcomes: &[Outcome], began: Option<i64>) -> Result<()> {
        let tx = self
            .db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for outcome in outcomes {
            insert_one(&tx, outcome)?;
        }
        tx.execute("DELETE FROM started WHERE at_ms = ?1", [began])?;
        Ok(tx.commit()?)
    }

    /// Stores pulses. Looks at the size limit only from time to time.
    pub fn insert_pulses(&mut self, pulses: &[Pulse]) -> Result<Cleanup> {
        self.write_pulses(pulses).map_err(|e| e.of(&self.path))?;
        self.pulses_since_size_check += pulses.len();
        if self.pulses_since_size_check < PULSES_PER_SIZE_CHECK {
            return Ok(Cleanup::default());
        }
        Ok(self.clean_up())
    }

    fn write_pulses(&mut self, pulses: &[Pulse]) -> Result<()> {
        let tx = self
            .db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(&format!(
                "INSERT OR REPLACE INTO pulses (at_ms, gateway, isp_hop, internet{COMPUTER_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
            ))?;
            for p in pulses {
                stmt.execute(params![
                    p.at_ms,
                    micros(p.gateway),
                    micros(p.isp_hop),
                    micros(p.internet),
                    tenths(p.computer.cpu_pct),
                    tenths(p.computer.mem_used_pct),
                    p.computer.swap_used_mb,
                    p.computer.tasks_waiting,
                    p.computer.tasks_blocked,
                    tenths(p.computer.cpu_wait_pct),
                    tenths(p.computer.mem_wait_pct),
                ])?;
            }
        }
        Ok(tx.commit()?)
    }

    /// The new data is safe already, so a problem here is only worth a warning.
    fn clean_up(&mut self) -> Cleanup {
        self.pulses_since_size_check = 0;
        let mut cleanup = Cleanup::default();
        if let Err(e) = self.enforce_limit(&mut cleanup) {
            let e = e.of(&self.path).after_writing();
            cleanup.warning = Some(format!("could not reduce the database size: {e}"));
        }
        cleanup
    }

    /// Deletes at most one tenth. If that is not enough, the next insert goes on.
    fn enforce_limit(&mut self, cleanup: &mut Cleanup) -> Result<()> {
        // Read it each time: another process may have changed it.
        let max_bytes = self.limit()?;
        // With the log only partly in the main file, the size would say nothing.
        if !self.checkpoint()? {
            return Ok(());
        }
        let size = self.size()?;
        if size < max_bytes {
            return Ok(());
        }
        // Free space is left when an earlier compaction failed. Then try only that again.
        let free = self.pragma("freelist_count")? * self.pragma("page_size")?;
        if size.saturating_sub(free) >= max_bytes {
            self.delete_oldest(cleanup)?;
        }
        if self.pragma("freelist_count")? > 0 {
            (self.compact)(&self.conn)?;
            self.checkpoint()?;
        }
        Ok(())
    }

    /// Makes compacting fail.
    #[cfg(test)]
    pub fn break_compaction(&mut self) {
        self.compact = |_| Err(rusqlite::Error::InvalidQuery);
    }

    /// Makes every insert fail, like a full disk.
    #[cfg(test)]
    pub fn break_inserts(&self, on: bool) {
        let sql = if on {
            "CREATE TEMP TRIGGER broken BEFORE INSERT ON main.measurements
                BEGIN SELECT RAISE(ABORT, 'broken'); END;
             CREATE TEMP TRIGGER broken_start BEFORE INSERT ON main.started
                BEGIN SELECT RAISE(ABORT, 'broken'); END;
             CREATE TEMP TRIGGER broken_too BEFORE INSERT ON main.pulses
                BEGIN SELECT RAISE(ABORT, 'broken'); END;"
        } else {
            "DROP TRIGGER broken; DROP TRIGGER broken_start; DROP TRIGGER broken_too;"
        };
        self.conn.execute_batch(sql).unwrap();
    }

    /// Moves the write-ahead log into the main file. False when a reader was in the way.
    fn checkpoint(&self) -> Result<bool> {
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        Ok(busy == 0)
    }

    /// Deletes the oldest tenth of the checks, rounded up, and the pulses from before the
    /// rest. The newest check always stays; without others, the oldest pulses go. What they
    /// had added to the totals is kept.
    fn delete_oldest(&mut self, cleanup: &mut Cleanup) -> Result<()> {
        let tx = self
            .db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = "id IN (
            SELECT id FROM measurements ORDER BY started_at_ms, id
            LIMIT (SELECT MAX(MIN((COUNT(*) + 9) / 10, COUNT(*) - 1), 0) FROM measurements))";
        keep_totals(&tx, &sum_checks(&tx, old)?)?;
        let checks = tx.execute(&format!("DELETE FROM measurements WHERE {old}"), [])?;
        // Only now, because the first condition is about the checks that are left.
        let old = if checks > 0 {
            "at_ms < (SELECT MIN(started_at_ms) FROM measurements)"
        } else {
            "at_ms IN (
                SELECT at_ms FROM pulses ORDER BY at_ms
                LIMIT (SELECT (COUNT(*) + 9) / 10 FROM pulses))"
        };
        keep_totals(&tx, &sum_pulses(&tx, old)?)?;
        let pulses = tx.execute(&format!("DELETE FROM pulses WHERE {old}"), [])?;
        tx.commit()?;
        cleanup.deleted += checks;
        cleanup.deleted_pulses += pulses;
        Ok(())
    }
}

/// Adds this to what the deleted checks and pings had done.
fn keep_totals(conn: &Connection, t: &Totals) -> Result<()> {
    let numbers = [
        t.checks,
        t.download_bytes,
        t.upload_bytes,
        t.pings_sent,
        t.pings_lost,
        t.watched_minutes,
    ];
    let mut stmt = conn.prepare_cached(
        "INSERT INTO settings (name, value) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET value = value + excluded.value",
    )?;
    for (name, number) in GONE.into_iter().zip(numbers) {
        stmt.execute(params![name, number.cast_signed()])?;
    }
    // Without a row there is no time.
    conn.execute(
        "INSERT INTO settings (name, value) SELECT ?1, ?2 WHERE ?2 IS NOT NULL
         ON CONFLICT (name) DO UPDATE SET value = MIN(value, excluded.value)",
        params![GONE_SINCE, t.since_ms],
    )?;
    Ok(())
}

/// A condition that every row fits.
const ALL: &str = "TRUE";

/// What the checks did that fit this condition.
fn sum_checks(conn: &Connection, which: &str) -> Result<Totals> {
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(download_bytes), 0), COALESCE(SUM(upload_bytes), 0),
                MIN(started_at_ms)
         FROM measurements WHERE {which}"
    );
    let checks = conn.query_row(&sql, [], |r| {
        Ok(Totals {
            checks: count(r, 0)?,
            download_bytes: count(r, 1)?,
            upload_bytes: count(r, 2)?,
            since_ms: r.get(3)?,
            ..Totals::default()
        })
    })?;
    let sql = format!(
        "SELECT COUNT(*), COUNT(*) - COUNT(rtt_ms) FROM ping_samples
         WHERE measurement_id IN (SELECT id FROM measurements WHERE {which})"
    );
    let pings = conn.query_row(&sql, [], |r| {
        Ok(Totals {
            pings_sent: count(r, 0)?,
            pings_lost: count(r, 1)?,
            ..Totals::default()
        })
    })?;
    Ok(checks + pings)
}

/// The same for the every-minute watch, which stores one row a minute.
fn sum_pulses(conn: &Connection, which: &str) -> Result<Totals> {
    let sql = format!(
        "SELECT COUNT(*), COUNT(gateway) + COUNT(isp_hop) + COUNT(internet),
                COUNT(*) FILTER (WHERE gateway < 0) + COUNT(*) FILTER (WHERE isp_hop < 0)
                    + COUNT(*) FILTER (WHERE internet < 0),
                MIN(at_ms)
         FROM pulses WHERE {which}"
    );
    Ok(conn.query_row(&sql, [], |r| {
        Ok(Totals {
            watched_minutes: count(r, 0)?,
            pings_sent: count(r, 1)?,
            pings_lost: count(r, 2)?,
            since_ms: r.get(3)?,
            ..Totals::default()
        })
    })?)
}

fn count(r: &Row<'_>, column: usize) -> rusqlite::Result<u64> {
    Ok(r.get::<_, i64>(column)?.unsigned_abs())
}

/// The answer when the watch has stored nothing in the wanted time.
pub fn no_pulses() -> ApiPulses {
    PulseSummary::new(0, 0, false).finish()
}

fn micros(reply: PulseReply) -> Option<i64> {
    match reply {
        PulseReply::Ms(ms) if ms.is_finite() => Some((ms * 1_000.0).round().max(0.0) as i64),
        PulseReply::Lost => Some(-1),
        _ => None,
    }
}

fn reply(micros: Option<i64>) -> PulseReply {
    match micros {
        None => PulseReply::NotTried,
        Some(us) if us < 0 => PulseReply::Lost,
        Some(us) => PulseReply::Ms(us as f64 / 1_000.0),
    }
}

/// In the order of `read_computer`, behind the four columns of the pings.
const COMPUTER_COLUMNS: &str = ", cpu_tenths, mem_used_tenths, swap_used_mb, tasks_waiting, \
                                tasks_blocked, cpu_wait_tenths, mem_wait_tenths";

fn tenths(share: Option<f64>) -> Option<i64> {
    share
        .filter(|v| v.is_finite())
        .map(|v| (v * 10.0).round() as i64)
}

fn read_computer(r: &Row<'_>) -> rusqlite::Result<Computer> {
    let share = |i| -> rusqlite::Result<_> {
        Ok(r.get::<_, Option<i64>>(i)?
            .map(|tenths| tenths as f64 / 10.0))
    };
    Ok(Computer {
        cpu_pct: share(4)?,
        mem_used_pct: share(5)?,
        swap_used_mb: r.get(6)?,
        tasks_waiting: r.get(7)?,
        tasks_blocked: r.get(8)?,
        cpu_wait_pct: share(9)?,
        mem_wait_pct: share(10)?,
    })
}

/// An error when nobody can tell, for example in a folder that the user may not enter: a file
/// that cannot be reached is not a missing one.
fn exists(path: &Path) -> Result<bool> {
    match path.try_exists() {
        // Nothing can lie below a file.
        Err(e) if e.kind() == ErrorKind::NotADirectory => Ok(false),
        found => found.map_err(|e| StoreError::Io(path.into(), e)),
    }
}

fn connect(path: &Path, flags: OpenFlags) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

/// Opens the file read-only. Also returns its format version, and whether it is read as a file
/// that nobody changes.
fn connect_to_read(path: &Path) -> Result<(Connection, i64, bool)> {
    let opened = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|conn| schema_version(&conn, path).map(|version| (conn, version, false)));
    match opened {
        // SQLite reads it when told that nobody changes it meanwhile.
        Err(StoreError::Sqlite { error, .. })
            if is_whole(&error, log_exists(path), || write_refusal(path)) =>
        {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
            let (conn, head) = connect(&unchanging(path), flags)
                .and_then(|conn| {
                    read_head(&conn)
                        .map(|head| (conn, head))
                        .map_err(Into::into)
                })
                .map_err(|e| e.while_unchanging(path))?;
            Ok((conn, format_of(head, path)?, true))
        }
        opened => opened,
    }
}

/// True when the file holds everything although SQLite cannot read it: there is no write-ahead
/// log, and the folder or the mount does not allow a new one. About a folder SQLite says exactly
/// that, about a mount only that it cannot open something. `refusal` tries to open the file for
/// writing, and is asked last: closing a file that this program has open elsewhere would free the
/// locks on it.
fn is_whole(
    error: &rusqlite::Error,
    log_exists: bool,
    refusal: impl FnOnce() -> Option<ErrorKind>,
) -> bool {
    error.sqlite_extended_error_code() == Some(ffi::SQLITE_READONLY_DIRECTORY)
        || error.sqlite_error_code() == Some(ErrorCode::CannotOpen)
            && !log_exists
            && refusal() == Some(ErrorKind::ReadOnlyFilesystem)
}

/// Also true for an empty log, which a collector may hold through another mount, and when it
/// cannot be seen. The log lies beside the real file, not beside a link.
fn log_exists(path: &Path) -> bool {
    path.canonicalize()
        .and_then(|real| beside(&real, "-wal").try_exists())
        .unwrap_or(true)
}

/// Why the file cannot be opened for writing; `None` when it can. Nothing is written.
fn write_refusal(path: &Path) -> Option<ErrorKind> {
    let opened = std::fs::File::options().append(true).open(path);
    opened.err().map(|e| e.kind())
}

/// The address of a file that nobody changes. Every byte is written as a number, because some
/// signs have a meaning there, and because the name need not be UTF-8.
fn unchanging(path: &Path) -> PathBuf {
    let bytes = path.as_os_str().as_bytes().iter();
    let name: Vec<String> = bytes.map(|b| format!("%{b:02x}")).collect();
    format!("file:{}?immutable=1", name.concat()).into()
}

/// The format version; 0 for a file without content. An error if the file is not ours.
fn schema_version(conn: &Connection, path: &Path) -> Result<i64> {
    let head = read_head(conn).map_err(|e| match e.sqlite_error_code() {
        Some(ErrorCode::NotADatabase) => StoreError::NotOurs(path.into()),
        _ => e.into(),
    })?;
    format_of(head, path)
}

/// What tells whose file this is, and its format.
struct Head {
    tables: i64,
    application: i64,
    version: i64,
}

fn read_head(conn: &Connection) -> rusqlite::Result<Head> {
    let read = |sql: &str| conn.query_row(sql, [], |r| r.get(0));
    Ok(Head {
        tables: read("SELECT COUNT(*) FROM sqlite_schema")?,
        application: read("PRAGMA application_id")?,
        version: read("PRAGMA user_version")?,
    })
}

fn format_of(head: Head, path: &Path) -> Result<i64> {
    match (head.application, head.version) {
        (0, 0) if head.tables == 0 => Ok(0),
        (APPLICATION_ID, v) if v > MIGRATIONS.len() as i64 => Err(StoreError::NewerVersion {
            path: path.into(),
            found: v,
        }),
        (APPLICATION_ID, v) if v > 0 => Ok(v),
        _ => Err(StoreError::NotOurs(path.into())),
    }
}

/// Brings the file to the current format. The data of an older one is copied before, and the
/// name of that copy comes back. Without a copy the file stays as it is.
fn migrate(
    conn: &mut Connection,
    path: &Path,
    copy_to: fn(&Path, &Path) -> Result<()>,
) -> Result<Option<PathBuf>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Read inside the transaction: another process may have been faster.
    let version = schema_version(&tx, path)?;
    let steps = usize::try_from(version)
        .ok()
        .and_then(|v| MIGRATIONS.get(v..))
        .unwrap_or_default();
    if steps.is_empty() {
        return Ok(None);
    }
    if version == 0 {
        return update(tx, steps).map(|()| None);
    }
    // Nobody else can write now, so the copy holds everything.
    let now = jiff::Timestamp::now().as_millisecond();
    let copy = beside(path, &format!(".format-{version}.{now}.bak"));
    copy_to(path, &copy)?;
    if let Err(e) = update(tx, steps) {
        // Nothing has changed, so the copy is of no use, and each new try would leave one more.
        if schema_version(conn, path).is_ok_and(|v| v == version) {
            let _ = std::fs::remove_file(&copy);
        }
        return Err(e);
    }
    Ok(Some(copy))
}

fn update(tx: rusqlite::Transaction, steps: &[&str]) -> Result<()> {
    for step in steps {
        tx.execute_batch(step)?;
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    Ok(tx.commit()?)
}

fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

/// Writes the database to a new file, which gets its name only when it is complete.
fn copy_database(from: &Path, to: &Path) -> Result<()> {
    let part = beside(from, ".part");
    let written = write_copy(from, &part)
        .and_then(|()| finish_copy(&part, to).map_err(|e| StoreError::Io(to.into(), e)));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

fn write_copy(from: &Path, part: &Path) -> Result<()> {
    // Left over from a crash.
    let _ = std::fs::remove_file(part);
    // The same people may read it as the database, from the first byte on.
    std::fs::File::create_new(part)
        .and_then(|f| f.set_permissions(std::fs::metadata(from)?.permissions()))
        .map_err(|e| StoreError::Io(part.into(), e))?;
    // The name need not be UTF-8.
    let name = ValueRef::Text(part.as_os_str().as_bytes());
    connect(from, OpenFlags::SQLITE_OPEN_READ_ONLY)?.execute("VACUUM INTO ?1", [name])?;
    Ok(())
}

/// After this, the copy survives a power cut.
fn finish_copy(part: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::File::open(part)?.sync_all()?;
    let place = part.canonicalize()?;
    // Before the copy gets its name: a folder that cannot be opened must not collect copies.
    let folder = std::fs::File::open(place.parent().unwrap_or(&place))?;
    std::fs::rename(part, to)?;
    folder.sync_all()
}

fn insert_one(conn: &Connection, outcome: &Outcome) -> Result<()> {
    let fields = columns(&outcome.measurement);
    let names: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
    let marks = vec!["?"; fields.len()].join(",");
    let sql = format!(
        "INSERT INTO measurements ({}) VALUES ({marks})",
        names.join(",")
    );
    conn.prepare_cached(&sql)?
        .execute(rusqlite::params_from_iter(fields.iter().map(|(_, v)| v)))?;
    let id = conn.last_insert_rowid();
    // Replace: two samples at the same moment must not make the whole check fail.
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO samples (measurement_id, phase, t_ms, mbps) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for s in outcome.samples.iter().filter(|s| s.mbps.is_finite()) {
        let phase = match s.phase {
            Phase::Download => 0,
            Phase::Upload => 1,
        };
        stmt.execute(params![id, phase, s.t_ms, s.mbps])?;
    }
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO ping_samples (measurement_id, point, t_ms, rtt_ms)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let valid = |p: &&PingSample| p.rtt_ms.is_none_or(f64::is_finite);
    for p in outcome.pings.iter().filter(valid) {
        let point = match p.point {
            PingPoint::Gateway => 0,
            PingPoint::IspHop => 1,
            PingPoint::Server => 2,
        };
        stmt.execute(params![id, point, p.t_ms, p.rtt_ms])?;
    }
    Ok(())
}

/// Every column except the id, which the database chooses.
fn columns(m: &Measurement) -> Vec<(&'static str, Value)> {
    // NaN and infinity are not measurements.
    let real = |v: Option<f64>| Value::from(v.filter(|v| v.is_finite()));
    let text = |v: &Option<String>| Value::from(v.clone());
    vec![
        ("started_at_ms", m.started_at_ms.into()),
        ("finished_at_ms", m.finished_at_ms.into()),
        ("utc_offset_min", m.utc_offset_min.into()),
        ("status", enum_text(&m.status)),
        ("error", text(&m.error)),
        ("hostname", m.hostname.clone().into()),
        ("os", m.os.clone().into()),
        ("conn_type", enum_text(&m.conn_type)),
        ("interface", text(&m.interface)),
        ("ssid", text(&m.ssid)),
        ("wifi_signal_dbm", real(m.wifi_signal_dbm)),
        ("wifi_freq_mhz", m.wifi_freq_mhz.into()),
        ("wifi_width_mhz", m.wifi_width_mhz.into()),
        ("wifi_ap", text(&m.wifi_ap)),
        ("wifi_roamed", m.wifi_roamed.into()),
        ("wifi_power_save", m.wifi_power_save.into()),
        ("wifi_retry_pct", real(m.wifi_retry_pct)),
        ("wifi_channel_busy_pct", real(m.wifi_channel_busy_pct)),
        ("link_speed_mbps", real(m.link_speed_mbps)),
        ("vpn_active", m.vpn_active.into()),
        ("isp", text(&m.isp)),
        ("asn", m.asn.into()),
        ("country", text(&m.country)),
        ("ping_target", text(&m.ping_target)),
        ("ping_ms", real(m.ping_ms)),
        ("ping_min_ms", real(m.ping_min_ms)),
        ("ping_max_ms", real(m.ping_max_ms)),
        ("ping_jitter_ms", real(m.ping_jitter_ms)),
        ("packet_loss_pct", real(m.packet_loss_pct)),
        ("loaded_ping_ms", real(m.loaded_ping_ms)),
        ("loaded_ping_up_ms", real(m.loaded_ping_up_ms)),
        ("gateway_ping_ms", real(m.gateway_ping_ms)),
        ("gateway_jitter_ms", real(m.gateway_jitter_ms)),
        ("gateway_loss_pct", real(m.gateway_loss_pct)),
        ("gateway_loaded_ping_ms", real(m.gateway_loaded_ping_ms)),
        (
            "gateway_loaded_ping_up_ms",
            real(m.gateway_loaded_ping_up_ms),
        ),
        ("isp_hop_ping_ms", real(m.isp_hop_ping_ms)),
        ("isp_hop_jitter_ms", real(m.isp_hop_jitter_ms)),
        ("isp_hop_loss_pct", real(m.isp_hop_loss_pct)),
        ("dns_ms", real(m.dns_ms)),
        ("tcp_connect_ms", real(m.tcp_connect_ms)),
        ("ip_version", m.ip_version.into()),
        ("tcp_retrans_pct", real(m.tcp_retrans_pct)),
        ("interface_errors", m.interface_errors.into()),
        ("download_mbps", real(m.download_mbps)),
        ("download_jitter_mbps", real(m.download_jitter_mbps)),
        ("download_bytes", m.download_bytes.into()),
        ("download_ms", m.download_ms.into()),
        ("download_server", text(&m.download_server)),
        ("upload_mbps", real(m.upload_mbps)),
        ("upload_jitter_mbps", real(m.upload_jitter_mbps)),
        ("upload_bytes", m.upload_bytes.into()),
        ("upload_ms", m.upload_ms.into()),
        ("upload_server", text(&m.upload_server)),
        ("cpu_pct", real(m.cpu_pct)),
        ("load1", real(m.load1)),
        ("cpu_count", m.cpu_count.into()),
        ("mem_used_pct", real(m.mem_used_pct)),
        ("swap_used_mb", m.swap_used_mb.into()),
        ("tasks_waiting", m.tasks_waiting.into()),
        ("tasks_blocked", m.tasks_blocked.into()),
        ("cpu_wait_pct", real(m.cpu_wait_pct)),
        ("mem_wait_pct", real(m.mem_wait_pct)),
        ("background_rx_mbps", real(m.background_rx_mbps)),
        ("background_tx_mbps", real(m.background_tx_mbps)),
        ("on_battery", m.on_battery.into()),
        ("under_load", m.under_load.into()),
        ("load_reason", text(&m.load_reason)),
    ]
}

/// A column that a file of an older version, which is only read, does not have.
fn newer<T: FromSql>(r: &Row<'_>, column: &str) -> rusqlite::Result<Option<T>> {
    match r.get(column) {
        Err(rusqlite::Error::InvalidColumnName(_)) => Ok(None),
        value => value,
    }
}

fn read_measurement(r: &Row<'_>) -> rusqlite::Result<Measurement> {
    // A file of an older version that is only read has one value for both directions.
    let (router_down, router_up) = match r.get("gateway_loaded_ping_up_ms") {
        Err(rusqlite::Error::InvalidColumnName(_)) => (None, None),
        up => (r.get("gateway_loaded_ping_ms")?, up?),
    };
    Ok(Measurement {
        id: r.get("id")?,
        started_at_ms: r.get("started_at_ms")?,
        finished_at_ms: r.get("finished_at_ms")?,
        utc_offset_min: r.get("utc_offset_min")?,
        status: read_enum(r, "status")?,
        error: r.get("error")?,
        hostname: r.get("hostname")?,
        os: r.get("os")?,
        conn_type: read_enum(r, "conn_type")?,
        interface: r.get("interface")?,
        ssid: r.get("ssid")?,
        wifi_signal_dbm: r.get("wifi_signal_dbm")?,
        wifi_freq_mhz: r.get("wifi_freq_mhz")?,
        wifi_width_mhz: r.get("wifi_width_mhz")?,
        wifi_ap: r.get("wifi_ap")?,
        wifi_roamed: r.get("wifi_roamed")?,
        wifi_power_save: r.get("wifi_power_save")?,
        wifi_retry_pct: r.get("wifi_retry_pct")?,
        wifi_channel_busy_pct: r.get("wifi_channel_busy_pct")?,
        link_speed_mbps: r.get("link_speed_mbps")?,
        vpn_active: r.get("vpn_active")?,
        isp: r.get("isp")?,
        asn: r.get("asn")?,
        country: r.get("country")?,
        ping_target: r.get("ping_target")?,
        ping_ms: r.get("ping_ms")?,
        ping_min_ms: r.get("ping_min_ms")?,
        ping_max_ms: r.get("ping_max_ms")?,
        ping_jitter_ms: r.get("ping_jitter_ms")?,
        packet_loss_pct: r.get("packet_loss_pct")?,
        loaded_ping_ms: r.get("loaded_ping_ms")?,
        loaded_ping_up_ms: r.get("loaded_ping_up_ms")?,
        gateway_ping_ms: r.get("gateway_ping_ms")?,
        gateway_jitter_ms: r.get("gateway_jitter_ms")?,
        gateway_loss_pct: r.get("gateway_loss_pct")?,
        gateway_loaded_ping_ms: router_down,
        gateway_loaded_ping_up_ms: router_up,
        isp_hop_ping_ms: r.get("isp_hop_ping_ms")?,
        isp_hop_jitter_ms: r.get("isp_hop_jitter_ms")?,
        isp_hop_loss_pct: r.get("isp_hop_loss_pct")?,
        dns_ms: r.get("dns_ms")?,
        tcp_connect_ms: r.get("tcp_connect_ms")?,
        ip_version: r.get("ip_version")?,
        tcp_retrans_pct: r.get("tcp_retrans_pct")?,
        interface_errors: r.get("interface_errors")?,
        download_mbps: r.get("download_mbps")?,
        download_jitter_mbps: r.get("download_jitter_mbps")?,
        download_bytes: r.get("download_bytes")?,
        download_ms: r.get("download_ms")?,
        download_server: r.get("download_server")?,
        upload_mbps: r.get("upload_mbps")?,
        upload_jitter_mbps: r.get("upload_jitter_mbps")?,
        upload_bytes: r.get("upload_bytes")?,
        upload_ms: r.get("upload_ms")?,
        upload_server: r.get("upload_server")?,
        cpu_pct: r.get("cpu_pct")?,
        load1: r.get("load1")?,
        cpu_count: r.get("cpu_count")?,
        mem_used_pct: r.get("mem_used_pct")?,
        swap_used_mb: newer(r, "swap_used_mb")?,
        tasks_waiting: newer(r, "tasks_waiting")?,
        tasks_blocked: newer(r, "tasks_blocked")?,
        cpu_wait_pct: newer(r, "cpu_wait_pct")?,
        mem_wait_pct: newer(r, "mem_wait_pct")?,
        background_rx_mbps: r.get("background_rx_mbps")?,
        background_tx_mbps: r.get("background_tx_mbps")?,
        on_battery: r.get("on_battery")?,
        under_load: r.get("under_load")?,
        load_reason: r.get("load_reason")?,
    })
}

/// The same names as in the JSON of the API.
fn enum_text<T: Serialize>(v: &T) -> Value {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s.into(),
        _ => Value::Null,
    }
}

fn read_enum<T: DeserializeOwned>(r: &Row<'_>, column: &str) -> rusqlite::Result<T> {
    let text: String = r.get(column)?;
    serde_json::from_value(text.into()).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{RELEASED_FORMATS, empty, full};
    use scsc_core::ComputerStats;

    const NO_LIMIT: Option<u64> = Some(u64::MAX);
    const SMALL: Option<u64> = Some(1);

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/scsc.db");
        (dir, path)
    }

    fn rows(store: &Store, table: &str) -> usize {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        let n: i64 = store.conn.query_row(&sql, [], |r| r.get(0)).unwrap();
        n as usize
    }

    fn pulse(at_ms: i64) -> Pulse {
        Pulse {
            at_ms,
            gateway: PulseReply::Ms(1.234),
            isp_hop: PulseReply::NotTried,
            internet: PulseReply::Ms(12.345),
            computer: Computer {
                cpu_pct: Some(1.5),
                mem_used_pct: Some(2.5),
                swap_used_mb: Some(3),
                tasks_waiting: Some(4),
                tasks_blocked: Some(5),
                cpu_wait_pct: Some(6.5),
                mem_wait_pct: Some(7.5),
            },
        }
    }

    #[test]
    fn the_state_of_the_computer_comes_back_with_each_ping() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let unknown = Pulse {
            computer: Computer {
                cpu_pct: Some(f64::NAN),
                ..Computer::default()
            },
            ..pulse(2)
        };
        store.insert_pulses(&[pulse(1), unknown]).unwrap();
        let mut found = Vec::new();
        let all = ">= ?1 AND at_ms <= ?2 ORDER BY at_ms";
        store
            .each_pulse(all, [0, 9], |p| {
                found.push(p.computer);
                true
            })
            .unwrap();
        assert_eq!(found, [pulse(1).computer, Computer::default()]);
    }

    #[test]
    fn a_file_without_the_state_of_the_computer_can_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let conn = released_file(&path, 3);
        insert_old(&conn, 5, Some(1.0), Some(1.0));
        conn.execute_batch("INSERT INTO pulses VALUES (5, 1, 2, 3)")
            .unwrap();
        drop(conn);
        let old = Db::open_read_only(&path).unwrap().unwrap();
        assert_eq!(old.range(None, None).unwrap()[0].tasks_waiting, None);
        let pulses = old.pulses(None, None).unwrap();
        assert_eq!(pulses.buckets[0].internet.sent, 1);
        assert_eq!(pulses.buckets[0].computer, ComputerStats::default());
    }

    #[test]
    fn every_field_comes_back_unchanged() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let (mut a, mut b) = (full(2_000), empty(1_000));
        store.insert(&a).unwrap();
        store.insert(&b).unwrap();
        a.measurement.id = 1;
        b.measurement.id = 2;
        assert_eq!(
            store.range(None, None).unwrap(),
            [b.measurement.clone(), a.measurement.clone()]
        );
        let details = store.samples(1).unwrap().unwrap();
        assert_eq!((details.samples, details.pings), (a.samples, a.pings));
        let details = store.samples(2).unwrap().unwrap();
        assert_eq!((details.samples, details.pings), (vec![], vec![]));
        assert_eq!(store.samples(3).unwrap(), None);
        assert_eq!(store.last().unwrap(), Some(a.measurement));
    }

    #[test]
    fn no_two_fields_are_mixed_up() {
        use std::collections::BTreeSet;
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let mut json = serde_json::to_value(full(1_000).measurement).unwrap();
        let fields = json.as_object().unwrap().clone();
        let (switches, others): (Vec<_>, Vec<_>) =
            fields.iter().partition(|(_, value)| value.is_boolean());
        // The test data itself: every field has a value, and no value is there twice.
        let distinct: BTreeSet<String> = others.iter().map(|(_, v)| v.to_string()).collect();
        assert_eq!(distinct.len(), others.len());
        assert!(!distinct.contains("null"));
        // Yes/no fields cannot all differ, so switch on one at a time.
        for (on, _) in &switches {
            for (name, _) in &switches {
                json[name.as_str()] = (name == on).into();
            }
            let mut outcome = full(1_000);
            outcome.measurement = serde_json::from_value(json.clone()).unwrap();
            store.insert(&outcome).unwrap();
            outcome.measurement.id = store.conn.last_insert_rowid();
            assert_eq!(store.last().unwrap(), Some(outcome.measurement), "{on}");
        }
    }

    #[test]
    fn values_that_are_not_numbers_are_not_stored() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let mut o = full(1);
        o.measurement.ping_ms = Some(f64::NAN);
        o.measurement.upload_mbps = Some(f64::INFINITY);
        o.samples.truncate(2);
        o.samples[0].mbps = f64::NAN;
        o.pings.truncate(2);
        o.pings[0].rtt_ms = Some(f64::NAN);
        store.insert(&o).unwrap();
        let m = store.last().unwrap().unwrap();
        assert_eq!((m.ping_ms, m.upload_mbps), (None, None));
        let details = store.samples(m.id).unwrap().unwrap();
        assert_eq!(details.samples, o.samples[1..]);
        assert_eq!(details.pings, o.pings[1..]);
    }

    #[test]
    fn range_includes_both_ends() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        store
            .insert_all(&[full(10), full(20), full(30), full(40)])
            .unwrap();
        let starts = |from, to| -> Vec<i64> {
            let found = store.range(from, to).unwrap();
            found.iter().map(|m| m.started_at_ms).collect()
        };
        assert_eq!(starts(Some(20), Some(30)), [20, 30]);
        assert_eq!(starts(Some(21), None), [30, 40]);
        assert_eq!(starts(None, Some(9)), [0; 0]);
        assert_eq!(starts(Some(30), Some(20)), [0; 0]);
        assert_eq!(store.starts_since(30).unwrap(), [30, 40]);
        let info = store.info().unwrap();
        assert_eq!(
            (info.count, info.first_ms, info.last_ms),
            (4, Some(10), Some(40))
        );
    }

    #[test]
    fn size_limit_deletes_the_oldest_tenth_and_only_when_reached() {
        const LIMIT: u64 = 300_000;
        let (_dir, path) = temp();
        let mut store = Store::open(&path, Some(LIMIT)).unwrap();
        let mut cleanups = 0;
        for i in 0..400_i64 {
            // Store out of order: the start time decides what is old, not the id.
            let start = i ^ 1;
            let before = store.starts_since(0).unwrap();
            let size_before = store.size().unwrap();
            let cleanup = store.insert(&full(start)).unwrap();
            let after = store.starts_since(0).unwrap();
            assert_eq!(cleanup.warning, None);
            let mut expected = before;
            expected.push(start);
            expected.sort_unstable();
            if cleanup.deleted > 0 {
                cleanups += 1;
                assert_eq!(cleanup.deleted, expected.len().div_ceil(10));
                assert!(size_before + LIMIT / 10 > LIMIT, "{size_before}");
            }
            assert_eq!(after, expected[cleanup.deleted..]);
            assert_eq!(rows(&store, "samples"), after.len() * 80);
            assert_eq!(rows(&store, "ping_samples"), after.len() * 90);
            assert!(store.checkpoint().unwrap());
            assert!(store.size().unwrap() < LIMIT);
        }
        assert!(cleanups > 3, "{cleanups}");
    }

    #[test]
    fn nothing_is_deleted_one_byte_below_the_limit() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let checks: Vec<_> = (0..25).map(full).collect();
        store.insert_all(&checks).unwrap();
        assert!(store.checkpoint().unwrap());
        let size = store.size().unwrap();
        let mut cleanup = Cleanup::default();
        store.set_limit(size + 1).unwrap();
        store.enforce_limit(&mut cleanup).unwrap();
        assert_eq!(cleanup.deleted, 0);
        store.set_limit(size).unwrap();
        store.enforce_limit(&mut cleanup).unwrap();
        assert_eq!(cleanup.deleted, 3);
        assert_eq!(store.starts_since(0).unwrap()[0], 3);
    }

    #[test]
    fn newest_check_survives_a_limit_that_is_too_small() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, SMALL).unwrap();
        for i in 0..5 {
            assert_eq!(store.insert(&full(i)).unwrap().warning, None);
            assert_eq!(store.starts_since(0).unwrap(), [i]);
        }
    }

    #[test]
    fn failed_compaction_deletes_only_once_and_recovers() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let checks: Vec<_> = (0..100).map(full).collect();
        store.insert_all(&checks).unwrap();
        assert!(store.checkpoint().unwrap());
        store.set_limit(store.size().unwrap()).unwrap();
        let works = store.compact;
        store.break_compaction();
        let first = store.insert(&full(100)).unwrap();
        assert_eq!(first.deleted, 11);
        assert!(first.warning.is_some());
        // The file is still large, but mostly free space: no reason to delete more.
        let second = store.insert(&full(101)).unwrap();
        assert_eq!(second.deleted, 0);
        assert!(second.warning.is_some());
        store.compact = works;
        let third = store.insert(&full(102)).unwrap();
        assert_eq!(third, Cleanup::default());
        assert!(store.size().unwrap() < store.limit().unwrap());
        assert_eq!(
            store.starts_since(0).unwrap(),
            (11..=102).collect::<Vec<_>>()
        );
    }

    #[test]
    fn blocked_checkpoint_is_no_reason_to_delete() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        store.insert_all(&[full(1), full(2)]).unwrap();
        let reader = Db::open_read_only(&path).unwrap().unwrap();
        reader
            .conn
            .execute_batch("BEGIN; SELECT * FROM measurements")
            .unwrap();
        store.conn.busy_timeout(Duration::from_millis(10)).unwrap();
        store.set_limit(1).unwrap();
        assert_eq!(store.insert(&full(3)).unwrap().deleted, 0);
        reader.conn.execute_batch("COMMIT").unwrap();
        assert!(store.insert(&full(4)).unwrap().deleted > 0);
    }

    #[test]
    fn readers_work_beside_an_open_write_and_after_it() {
        let (_dir, path) = temp();
        assert!(Db::open_read_only(&path).unwrap().is_none());
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        store.insert(&full(1)).unwrap();
        let tx = store
            .db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        insert_one(&tx, &full(2)).unwrap();
        let reader = Db::open_read_only(&path).unwrap().unwrap();
        assert_eq!(reader.info().unwrap().count, 1);
        tx.commit().unwrap();
        assert_eq!(reader.info().unwrap().count, 2);
        assert!(reader.conn.execute("DELETE FROM measurements", []).is_err());
        drop((store, reader));
        let reader = Db::open_read_only(&path).unwrap().unwrap();
        assert_eq!(reader.info().unwrap().count, 2);
    }

    #[test]
    fn foreign_files_are_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "my notes").unwrap();
        let other = dir.path().join("other.db");
        let conn = Connection::open(&other).unwrap();
        conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1)")
            .unwrap();
        drop(conn);
        for path in [text, other] {
            let before = std::fs::read(&path).unwrap();
            let opened = Store::open(&path, NO_LIMIT);
            assert!(matches!(opened, Err(StoreError::NotOurs(_))), "{path:?}");
            let read = Db::open_read_only(&path);
            assert!(matches!(read, Err(StoreError::NotOurs(_))), "{path:?}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn newer_format_is_refused_and_reopening_keeps_the_data() {
        let (_dir, path) = temp();
        Store::open(&path, NO_LIMIT)
            .unwrap()
            .insert(&full(1))
            .unwrap();
        let store = Store::open(&path, NO_LIMIT).unwrap();
        assert_eq!(store.info().unwrap().count, 1);
        store.still_fits().unwrap();
        store.conn.pragma_update(None, "user_version", 99).unwrap();
        // This program had the file open while a newer one updated it.
        assert!(store.still_fits().is_err());
        drop(store);
        for error in [
            Store::open(&path, NO_LIMIT).err().unwrap(),
            Db::open_read_only(&path).err().unwrap(),
        ] {
            assert!(
                error.to_string().contains("newer scsc (format 99"),
                "{error}"
            );
        }
    }

    #[test]
    fn pulses_come_back_as_buckets_and_outages() {
        const MINUTE: i64 = 60_000;
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        assert_eq!(store.pulses(None, None).unwrap(), no_pulses());
        let mut pulses: Vec<Pulse> = (0..10).map(|i| pulse(i * MINUTE)).collect();
        for p in &mut pulses[5..8] {
            p.gateway = PulseReply::Lost;
            p.internet = PulseReply::Lost;
        }
        store.insert_pulses(&pulses).unwrap();
        let all = store.pulses(None, None).unwrap();
        assert_eq!((all.bucket_ms, all.buckets.len()), (MINUTE, 10));
        assert_eq!(all.buckets[0].gateway.max_ms, Some(1.234));
        assert_eq!(all.buckets[0].internet.median_ms, Some(12.345));
        assert_eq!(all.buckets[0].isp_hop.sent, 0);
        assert_eq!(all.buckets[5].internet.lost, 1);
        assert_eq!(all.outages.len(), 1);
        assert_eq!(micros(PulseReply::Ms(f64::INFINITY)), None, "no number");
        // The router answers outside of the range, so its silence means something.
        let part = store.pulses(Some(5 * MINUTE), Some(6 * MINUTE)).unwrap();
        assert_eq!(part.buckets.len(), 2);
        assert_eq!(part.outages[0].gateway_lost, Some(true));
    }

    #[test]
    fn pulses_before_the_oldest_check_go_with_the_old_checks() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let checks: Vec<_> = (1..=20).map(|i| full(i * 10)).collect();
        store.insert_all(&checks).unwrap();
        let pulses: Vec<_> = (0..200).map(pulse).collect();
        store.insert_pulses(&pulses).unwrap();
        assert_eq!(rows(&store, "pulses"), 200);
        assert!(store.checkpoint().unwrap());
        store.set_limit(store.size().unwrap()).unwrap();
        // One pulse is too few to look at the size, sixty are enough.
        assert_eq!(store.insert_pulses(&pulses[..1]).unwrap().deleted, 0);
        let cleanup = store.insert_pulses(&pulses[..60]).unwrap();
        assert_eq!((cleanup.deleted, cleanup.deleted_pulses), (2, 30));
        let first: i64 = store
            .conn
            .query_row("SELECT MIN(at_ms) FROM pulses", [], |r| r.get(0))
            .unwrap();
        assert_eq!(first, 30);
    }

    #[test]
    fn without_checks_the_oldest_tenth_of_the_pulses_goes() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let pulses: Vec<_> = (0..9_995).map(pulse).collect();
        store.insert_pulses(&pulses).unwrap();
        assert!(store.checkpoint().unwrap());
        store.set_limit(store.size().unwrap()).unwrap();
        let cleanup = store.insert_pulses(&pulses[9_900..]).unwrap();
        assert_eq!((cleanup.deleted, cleanup.deleted_pulses), (0, 1_000));
        let first: i64 = store
            .conn
            .query_row("SELECT MIN(at_ms) FROM pulses", [], |r| r.get(0))
            .unwrap();
        assert_eq!(first, 1_000);
    }

    /// Makes the file just too large and cleans up, without new data.
    fn clean_up_now(store: &mut Store) -> Cleanup {
        assert!(store.checkpoint().unwrap());
        store.set_limit(store.size().unwrap()).unwrap();
        store.clean_up()
    }

    /// No number of a check or a ping is like that of its neighbours.
    fn varied(store: &mut Store, checks: i64, pulses: i64) {
        let checks: Vec<_> = (1..=checks)
            .map(|i| {
                let mut o = if i % 4 == 0 {
                    empty(i * 10)
                } else {
                    full(i * 10)
                };
                o.measurement.download_bytes = (i % 3 != 0).then_some(1_000 + i);
                o.measurement.upload_bytes = (i % 5 != 0).then_some(2_000 + 7 * i);
                o.pings.truncate(90 - i as usize);
                o
            })
            .collect();
        store.insert_all(&checks).unwrap();
        let pulses: Vec<_> = (0..pulses)
            .map(|i| {
                let lost = |every| match i % every {
                    0 => PulseReply::Lost,
                    1 => PulseReply::NotTried,
                    _ => PulseReply::Ms(1.0),
                };
                Pulse {
                    gateway: lost(7),
                    isp_hop: lost(3),
                    internet: lost(5),
                    ..pulse(i)
                }
            })
            .collect();
        store.insert_pulses(&pulses).unwrap();
    }

    #[test]
    fn totals_count_what_is_known() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        assert_eq!(store.totals().unwrap(), Totals::default());
        // The second check measured nothing. One ping to each of the three points got lost.
        store.insert_all(&[full(500), empty(400)]).unwrap();
        let checks = Totals {
            checks: 2,
            download_bytes: 9,
            upload_bytes: 13,
            pings_sent: 90,
            pings_lost: 3,
            watched_minutes: 0,
            since_ms: Some(400),
        };
        assert_eq!(store.totals().unwrap(), checks);
        let silent = Pulse {
            gateway: PulseReply::NotTried,
            internet: PulseReply::Lost,
            ..pulse(300)
        };
        store.insert_pulses(&[pulse(600), silent]).unwrap();
        let all = Totals {
            pings_sent: 93,
            pings_lost: 4,
            watched_minutes: 2,
            since_ms: Some(300),
            ..checks
        };
        assert_eq!(store.totals().unwrap(), all);
    }

    /// These names are in the files of the users: with another one, their totals would be lost.
    #[test]
    fn the_stored_names_of_the_totals_never_change() {
        let (_dir, path) = temp();
        let store = Store::open(&path, NO_LIMIT).unwrap();
        store
            .conn
            .execute_batch(
                "INSERT INTO settings (name, value) VALUES
                    ('gone_checks', 1), ('gone_download_bytes', 2), ('gone_upload_bytes', 3),
                    ('gone_pings_sent', 4), ('gone_pings_lost', 5), ('gone_watched_minutes', 6),
                    ('gone_since_ms', 7)",
            )
            .unwrap();
        let wanted = Totals {
            checks: 1,
            download_bytes: 2,
            upload_bytes: 3,
            pings_sent: 4,
            pings_lost: 5,
            watched_minutes: 6,
            since_ms: Some(7),
        };
        assert_eq!(store.totals().unwrap(), wanted);
    }

    #[test]
    fn totals_stay_the_same_over_many_clean_ups() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        varied(&mut store, 30, 500);
        let before = store.totals().unwrap();
        assert_eq!((before.checks, before.watched_minutes), (30, 500));
        let (mut with_checks, mut only_pulses) = (0, 0);
        for _ in 0..25 {
            let cleanup = clean_up_now(&mut store);
            assert_eq!(cleanup.warning, None);
            match (cleanup.deleted, cleanup.deleted_pulses) {
                (0, 0) => panic!("nothing was deleted"),
                (0, _) => only_pulses += 1,
                _ => with_checks += 1,
            }
            assert_eq!(store.totals().unwrap(), before);
        }
        assert!(with_checks > 5 && only_pulses > 2);
        assert_eq!(store.info().unwrap().count, 1);
        // New data comes on top, and all of it is still there for the next program.
        store.set_limit(u64::MAX).unwrap();
        store.insert(&full(1_000)).unwrap();
        drop(store);
        let after = Db::open_read_only(&path).unwrap().unwrap().totals();
        let new = Totals {
            checks: 31,
            download_bytes: before.download_bytes + 9,
            upload_bytes: before.upload_bytes + 13,
            pings_sent: before.pings_sent + 90,
            pings_lost: before.pings_lost + 3,
            ..before
        };
        assert_eq!(after.unwrap(), new);
    }

    #[test]
    fn totals_stay_the_same_when_only_pings_are_deleted() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        varied(&mut store, 0, 500);
        let before = store.totals().unwrap();
        assert_eq!((before.watched_minutes, before.since_ms), (500, Some(0)));
        for _ in 0..3 {
            let cleanup = clean_up_now(&mut store);
            assert!(cleanup.deleted == 0 && cleanup.deleted_pulses > 0);
            assert_eq!(cleanup.warning, None);
            assert_eq!(store.totals().unwrap(), before);
        }
    }

    #[test]
    fn a_failed_clean_up_changes_no_total() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        varied(&mut store, 30, 500);
        let before = store.totals().unwrap();
        let settings = rows(&store, "settings");
        // The checks are deleted already when this fails.
        let broken = "CREATE TEMP TRIGGER broken BEFORE DELETE ON main.pulses
                      BEGIN SELECT RAISE(ABORT, 'broken'); END";
        store.conn.execute_batch(broken).unwrap();
        for _ in 0..2 {
            let cleanup = clean_up_now(&mut store);
            assert!(cleanup.warning.unwrap().contains("broken"));
            assert_eq!((cleanup.deleted, cleanup.deleted_pulses), (0, 0));
            assert_eq!(rows(&store, "measurements"), 30);
            assert_eq!(rows(&store, "settings"), settings);
            assert_eq!(store.totals().unwrap(), before);
        }
        store.conn.execute_batch("DROP TRIGGER broken").unwrap();
        // Deleted, but the file could not be made smaller.
        store.break_compaction();
        for deleted in [3, 0] {
            assert_eq!(clean_up_now(&mut store).deleted, deleted);
            assert_eq!(store.totals().unwrap(), before);
        }
    }

    #[test]
    fn files_of_every_format_have_totals() {
        let dir = tempfile::tempdir().unwrap();
        for version in 1..=RELEASED_FORMATS.len() {
            let path = dir.path().join(format!("{version}.db"));
            let conn = released_file(&path, version);
            let total = || {
                Db::open_read_only(&path)
                    .unwrap()
                    .unwrap()
                    .totals()
                    .unwrap()
            };
            assert_eq!(total(), Totals::default(), "format {version}");
            insert_old(&conn, 5, Some(1.0), Some(1.0));
            conn.execute_batch(
                "UPDATE measurements SET download_bytes = 70;
                 INSERT INTO ping_samples VALUES (1, 0, 0, 1.5), (1, 2, 0, NULL);
                 INSERT INTO pulses (at_ms, gateway, isp_hop, internet) VALUES (7, -1, NULL, 3)",
            )
            .unwrap();
            drop(conn);
            let wanted = Totals {
                checks: 1,
                download_bytes: 70,
                upload_bytes: 0,
                pings_sent: 4,
                pings_lost: 2,
                watched_minutes: 1,
                since_ms: Some(5),
            };
            assert_eq!(total(), wanted, "format {version}");
            let updated = Store::open(&path, None).unwrap();
            assert_eq!(updated.totals().unwrap(), wanted, "format {version}");
        }
    }

    /// A clean-up between two queries of the same answer would count its checks twice or not
    /// at all.
    #[test]
    fn totals_never_shrink_while_old_checks_are_deleted() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, SMALL).unwrap();
        let reader = Db::open_read_only(&path).unwrap().unwrap();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                for i in 0..150 {
                    store.insert(&full(i)).unwrap();
                }
            });
            let mut last = Totals::default();
            while !writer.is_finished() {
                let now = reader.totals().unwrap();
                assert!(now.checks >= last.checks, "{last:?}, then {now:?}");
                assert_eq!(now.pings_sent, now.checks * 90);
                last = now;
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        assert_eq!(reader.totals().unwrap().checks, 150);
    }

    #[test]
    fn started_check_is_known_until_it_is_stored() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        store.begin_check(1_000).unwrap();
        store.begin_check(5_000).unwrap();
        drop(store);
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        assert_eq!(store.interrupted().unwrap(), [1_000, 5_000]);
        assert_eq!(store.starts_since(0).unwrap(), [1_000, 5_000]);
        store.finish_check(1_000, &full(1_002)).unwrap();
        assert_eq!(store.interrupted().unwrap(), [5_000]);
        assert_eq!(store.starts_since(0).unwrap(), [1_002, 5_000]);
        // Another check, for example by hand, leaves the mark alone.
        store.insert(&full(9_000)).unwrap();
        assert_eq!(store.interrupted().unwrap(), [5_000]);
    }

    #[test]
    fn stored_checks_are_flushed_to_the_disk() {
        let (_dir, path) = temp();
        let store = Store::open(&path, NO_LIMIT).unwrap();
        assert_eq!(store.pragma("synchronous").unwrap(), 2);
        let mode: String = store
            .conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn damaged_database_is_kept_and_the_way_out_is_named() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let checks: Vec<_> = (0..50).map(full).collect();
        store.insert_all(&checks).unwrap();
        assert!(store.checkpoint().unwrap());
        drop(store);
        let mut bytes = std::fs::read(&path).unwrap();
        // Everything but the first page, where the format is written down.
        bytes[4_096..].fill(0x5a);
        std::fs::write(&path, &bytes).unwrap();
        let error = Store::open(&path, NO_LIMIT).err().unwrap().to_string();
        assert!(
            error.contains("is damaged") && error.contains("start again"),
            "{error}"
        );
        assert!(
            error.contains(&format!("move {}", path.display())),
            "{error}"
        );
        let reader = Db::open_read_only(&path).unwrap().unwrap();
        let error = reader.range(None, None).err().unwrap().to_string();
        assert!(
            error.contains("is damaged") && error.contains(&format!("move {}", path.display())),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    const WRITER: &str = "SCSC_TEST_WRITE_TO";

    /// Not a test by itself: the process that the next test kills.
    #[test]
    fn endless_writer() {
        let Some(path) = std::env::var_os(WRITER) else {
            return;
        };
        write_checks(Path::new(&path), i64::MAX);
    }

    fn write_checks(path: &Path, count: i64) {
        // A small limit, so that the kill also hits deleting and compacting.
        let mut store = Store::open(path, Some(300_000)).unwrap();
        let first = store.last().unwrap().map_or(0, |m| m.started_at_ms + 1);
        for i in first..first.saturating_add(count) {
            store.begin_check(i).unwrap();
            store.insert_pulses(&[pulse(i)]).unwrap();
            store.finish_check(i, &full(i)).unwrap();
        }
    }

    #[test]
    fn writer_goes_on_after_the_newest_check() {
        let (dir, _) = temp();
        let path = dir.path().join("a.db");
        write_checks(&path, 2);
        write_checks(&path, 1);
        let db = Db::open_read_only(&path).unwrap().unwrap();
        assert_eq!(db.starts_since(0).unwrap(), [0, 1, 2]);
    }

    #[test]
    fn unusable_paths_and_values_are_clear_errors() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let error = Store::open(&file.join("sub/a.db"), NO_LIMIT).err().unwrap();
        assert!(matches!(error, StoreError::Io(..)));
        assert!(error.to_string().contains("sub: "), "{error}");

        let path = dir.path().join("a.db");
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        store.insert(&full(1)).unwrap();
        store
            .conn
            .execute("UPDATE measurements SET status = 'strange'", [])
            .unwrap();
        let error = store.last().unwrap_err().to_string();
        assert!(error.contains("strange"), "{error}");
    }

    #[test]
    fn kill_at_any_time_leaves_a_whole_database() {
        let (dir, _) = temp();
        let path = dir.path().join("killed.db");
        let mut newest = -1;
        for round in 0..12 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "store::tests::endless_writer", "--nocapture"])
                .env(WRITER, &path)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let begin = std::time::Instant::now();
            // Wait for new data, then a different time in each round.
            while Db::open_read_only(&path)
                .ok()
                .flatten()
                .and_then(|db| db.last().ok().flatten())
                .is_none_or(|m| m.started_at_ms <= newest)
            {
                assert!(begin.elapsed() < Duration::from_secs(20), "nothing written");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(round * 17));
            child.kill().unwrap();
            child.wait().unwrap();

            let store = Store::open(&path, NO_LIMIT).unwrap();
            let check: String = store
                .conn
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(check, "ok");
            assert!(store.interrupted().unwrap().len() <= round as usize + 1);
            let all = store.range(None, None).unwrap();
            for m in &all {
                let details = store.samples(m.id).unwrap().unwrap();
                assert_eq!((details.samples.len(), details.pings.len()), (80, 90));
            }
            assert_eq!(rows(&store, "samples"), all.len() * 80);
            newest = all.last().unwrap().started_at_ms;
        }
    }

    #[test]
    fn outages_at_the_edge_of_the_range_keep_their_true_limits() {
        const MINUTE: i64 = 60_000;
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let pulses: Vec<Pulse> = (0..100)
            .map(|m| {
                let mut p = pulse(m * MINUTE);
                // Outages: 1 to 3, 10 to 30, and 50 to 60 with a gap in the data after it.
                if (1..=3).contains(&m) || (10..=30).contains(&m) || (50..=70).contains(&m) {
                    p.internet = PulseReply::Lost;
                }
                p
            })
            .filter(|p| !(61..=69).contains(&(p.at_ms / MINUTE)))
            .collect();
        store.insert_pulses(&pulses).unwrap();
        let outages = |from: i64, to: i64| -> Vec<(i64, i64, u32)> {
            let found = store
                .pulses(Some(from * MINUTE), Some(to * MINUTE))
                .unwrap();
            assert_eq!(found.buckets[0].start_ms, from * MINUTE);
            assert_eq!(found.buckets.last().unwrap().start_ms, to * MINUTE);
            let limits = |o: &scsc_core::Outage| {
                (
                    o.first_lost_ms / MINUTE,
                    o.last_lost_ms / MINUTE,
                    o.lost_pings,
                )
            };
            found.outages.iter().map(limits).collect()
        };
        assert_eq!(outages(20, 25), [(10, 30, 21)]);
        assert_eq!(outages(30, 40), [(10, 30, 21)]);
        assert_eq!(outages(5, 10), [(10, 30, 21)]);
        assert_eq!(outages(55, 57), [(50, 60, 11)]);
        // Neighbours that do not touch the range are left out.
        assert_eq!(outages(4, 9), []);
        assert_eq!(outages(31, 49), []);
        assert_eq!(outages(0, 60), [(1, 3, 3), (10, 30, 21), (50, 60, 11)]);
    }

    #[test]
    fn a_long_outage_has_the_same_place_for_every_range() {
        const MINUTE: i64 = 60_000;
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        // The router answers for ten minutes, then nothing does for three days.
        let last = 10 + 3 * 1_440;
        let pulses: Vec<Pulse> = (0..=last)
            .map(|m| {
                let mut p = pulse(m * MINUTE);
                if m >= 10 {
                    p.gateway = PulseReply::Lost;
                    p.internet = PulseReply::Lost;
                }
                p
            })
            .collect();
        store.insert_pulses(&pulses).unwrap();
        let all = store.pulses(None, None).unwrap().outages;
        assert_eq!((all.len(), all[0].gateway_lost), (1, Some(true)));
        for minutes in [1_440, 60] {
            let from = Some((last - minutes) * MINUTE);
            assert_eq!(store.pulses(from, None).unwrap().outages, all);
        }
    }

    #[test]
    fn one_insert_deletes_one_tenth_even_far_above_the_limit() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let checks: Vec<_> = (0..99).map(full).collect();
        store.insert_all(&checks).unwrap();
        drop(store);
        let mut store = Store::open(&path, SMALL).unwrap();
        assert_eq!(store.insert(&full(99)).unwrap().deleted, 10);
        assert_eq!(store.insert(&full(100)).unwrap().deleted, 10);
        assert_eq!(store.info().unwrap().count, 81);
        assert!(store.checkpoint().unwrap());
        assert_eq!(store.pragma("freelist_count").unwrap(), 0);
    }

    /// A check as version 2 and older wrote it: one router ping for both directions.
    fn insert_old(conn: &Connection, at_ms: i64, down: Option<f64>, up: Option<f64>) {
        conn.execute(
            "INSERT INTO measurements (started_at_ms, finished_at_ms, utc_offset_min, status,
             hostname, os, conn_type, vpn_active, under_load, gateway_loaded_ping_ms,
             download_mbps, upload_mbps)
             VALUES (?1, ?1, 0, 'ok', 'desk', 'linux', 'wifi', 0, 0, 7.5, ?2, ?3)",
            (at_ms, down, up),
        )
        .unwrap();
    }

    /// A file as a released version left it.
    fn released_file(path: &Path, version: usize) -> Connection {
        let conn = Connection::open(path).unwrap();
        for step in &RELEASED_FORMATS[..version] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "application_id", 0x5343_5343)
            .unwrap();
        conn.pragma_update(None, "user_version", version as i64)
            .unwrap();
        conn
    }

    #[test]
    fn released_formats_are_never_changed_and_become_the_current_one() {
        assert_eq!(MIGRATIONS[..RELEASED_FORMATS.len()], RELEASED_FORMATS);
        let layout = |store: &Store| -> Vec<(String, Option<String>)> {
            let sql = "SELECT name, sql FROM sqlite_schema ORDER BY name";
            let mut stmt = store.conn.prepare(sql).unwrap();
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.map(|r| r.unwrap()).collect()
        };
        let dir = tempfile::tempdir().unwrap();
        let new = Store::open(&dir.path().join("new.db"), None).unwrap();
        for version in 1..=RELEASED_FORMATS.len() {
            let path = dir.path().join(format!("{version}.db"));
            insert_old(&released_file(&path, version), 5, Some(1.0), Some(1.0));
            let store = Store::open(&path, None).unwrap();
            assert_eq!(layout(&store), layout(&new), "format {version}");
            assert_eq!(store.starts_since(0).unwrap(), [5]);
        }
    }

    /// A database of each released version. Append one with every release that has a new format.
    const RELEASED_DATABASES: [&str; 2] = [
        include_str!("../tests/data/v0.1.0.sql"),
        include_str!("../tests/data/v0.2.0.sql"),
    ];

    /// Every stored value: table, column, position and the value as text.
    fn values(conn: &Connection) -> Vec<(String, String, usize, String)> {
        let sql = "SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name";
        let mut stmt = conn.prepare(sql).unwrap();
        let tables = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        let mut all = Vec::new();
        for table in tables.map(|t| t.unwrap()) {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
            let mut rows = stmt.query([]).unwrap();
            let mut position = 0;
            while let Some(row) = rows.next().unwrap() {
                for (i, column) in columns.iter().enumerate() {
                    let value = format!("{:?}", row.get_ref(i).unwrap());
                    all.push((table.clone(), column.clone(), position, value));
                }
                position += 1;
            }
        }
        all
    }

    // A version that converts a value on purpose has to say so here.
    #[test]
    fn databases_of_released_versions_keep_every_value() {
        let dir = tempfile::tempdir().unwrap();
        for (i, sql) in RELEASED_DATABASES.iter().enumerate() {
            let path = dir.path().join(format!("{i}.db"));
            let old = Connection::open(&path).unwrap();
            old.execute_batch(sql).unwrap();
            let before = values(&old);
            drop(old);
            for table in [
                "measurements",
                "ping_samples",
                "pulses",
                "samples",
                "started",
            ] {
                assert!(before.iter().any(|v| v.0 == table), "{table} is empty");
            }
            let store = Store::open(&path, None).unwrap();
            let after: std::collections::HashSet<_> = values(&store.conn).into_iter().collect();
            for value in &before {
                assert!(after.contains(value), "lost: {value:?}");
            }
            assert_eq!(store.range(None, None).unwrap().len(), 3);
            assert_eq!(store.limit().unwrap(), 77_000_000);
        }
    }

    #[test]
    fn a_new_format_leaves_a_copy_of_the_old_file() {
        for version in 1..MIGRATIONS.len() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.db");
            let conn = released_file(&path, version);
            insert_old(&conn, 5, Some(1.0), Some(1.0));
            let before = values(&conn);
            drop(conn);
            let copy = Store::open(&path, None).unwrap().old_copy.clone().unwrap();
            assert_eq!(copy.parent(), path.parent());
            let name = copy.file_name().unwrap().to_str().unwrap();
            assert!(
                name.starts_with(&format!("a.db.format-{version}.")),
                "{name}"
            );
            assert_eq!(values(&Connection::open(&copy).unwrap()), before);
            // The copy is a whole database, and the file is not copied again.
            assert_eq!(
                Db::open_read_only(&copy)
                    .unwrap()
                    .unwrap()
                    .info()
                    .unwrap()
                    .count,
                1
            );
            assert_eq!(Store::open(&path, None).unwrap().old_copy, None);
        }
        let (_dir, path) = temp();
        assert_eq!(
            Store::open(&path, None).unwrap().old_copy,
            None,
            "a new file"
        );
    }

    fn names(folder: &Path) -> Vec<std::ffi::OsString> {
        let files = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<_> = files.map(|f| f.unwrap().file_name()).collect();
        names.retain(|n| !n.to_string_lossy().ends_with("-wal"));
        names.retain(|n| !n.to_string_lossy().ends_with("-shm"));
        names.sort();
        names
    }

    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let (dir, path) = temp();
        drop(Store::open(&path, None).unwrap());
        // The name is taken by a folder, so the finished copy cannot get it.
        std::fs::create_dir_all(dir.path().join("copy").join("full")).unwrap();
        let before = names(dir.path());
        assert!(copy_database(&path, &dir.path().join("copy")).is_err());
        assert_eq!(names(dir.path()), before);
    }

    #[test]
    fn a_damaged_file_is_named_before_an_update() {
        let (_dir, path) = temp();
        drop(Store::open(&path, None).unwrap());
        // The list of the tables, behind the head of the file.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[100..400].fill(0xff);
        std::fs::write(&path, bytes).unwrap();
        let error = Store::is_older(&path).unwrap_err().to_string();
        assert!(error.contains(&path.display().to_string()), "{error}");
    }

    const UNTOUCHED: &str = "left as it is";

    #[test]
    fn a_failed_update_says_that_the_file_is_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let conn = released_file(&path, 1);
        // The second step wants to create this table.
        conn.execute_batch("CREATE TABLE settings (x)").unwrap();
        let before = values(&conn);
        let error = Store::open(&path, None).err().unwrap().to_string();
        assert!(error.contains("settings already exists"), "{error}");
        assert_eq!(error.matches(UNTOUCHED).count(), 1, "{error}");
        assert_eq!(error.matches(path.to_str().unwrap()).count(), 1, "{error}");
        assert_eq!(values(&conn), before);
        assert_eq!(names(dir.path()), ["a.db"]);
    }

    #[test]
    fn a_failed_copy_says_that_the_file_is_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        drop(released_file(&path, 1));
        // A folder has the name of the unfinished copy.
        std::fs::create_dir(beside(&path, ".part")).unwrap();
        let error = Store::open(&path, None).err().unwrap().to_string();
        assert!(error.contains("a.db.part: "), "{error}");
        assert_eq!(error.matches(UNTOUCHED).count(), 1, "{error}");
        assert!(Store::is_older(&path).unwrap());
    }

    #[test]
    fn a_file_without_write_permission_is_not_updated_and_told_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let conn = released_file(&path, 1);
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        drop(conn);
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o400)).unwrap();
        // Nothing is forbidden to root.
        if std::fs::File::options().write(true).open(&path).is_err() {
            let error = told(Store::open(&path, None));
            assert!(error.contains("a.db: database error: "), "{error}");
            assert_eq!(error.matches(UNTOUCHED).count(), 1, "{error}");
            assert_eq!(names(dir.path()), ["a.db"]);
        }
    }

    #[test]
    fn an_error_after_the_update_does_not_say_that_the_file_is_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        released_file(&path, 2)
            .execute_batch(
                "CREATE TRIGGER broken BEFORE INSERT ON settings
                    BEGIN SELECT RAISE(ABORT, 'broken'); END",
            )
            .unwrap();
        // The first try updates the file, the second one finds the new format.
        for _ in 0..2 {
            let error = Store::open(&path, SMALL).err().unwrap().to_string();
            assert!(
                error.contains("broken") && !error.contains(UNTOUCHED),
                "{error}"
            );
            assert!(!Store::is_older(&path).unwrap());
        }
    }

    #[test]
    fn damage_found_after_writing_does_not_say_that_the_file_is_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cleaned.db");
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let checks: Vec<_> = (0..100).map(full).collect();
        store.insert_all(&checks).unwrap();
        store.compact = |_| {
            let damaged = ffi::Error::new(ffi::SQLITE_CORRUPT);
            Err(rusqlite::Error::SqliteFailure(damaged, None))
        };
        let cleanup = clean_up_now(&mut store);
        assert_eq!(cleanup.deleted, 10);

        // An index with a wrong entry for its row: found only when the row is deleted.
        let updated = dir.path().join("updated.db");
        released_file(&updated, 2)
            .execute_batch(
                "CREATE TABLE x (a); CREATE INDEX xi ON x (a + 1); INSERT INTO x VALUES (1);
                 CREATE TRIGGER broken BEFORE INSERT ON settings BEGIN DELETE FROM x WHERE rowid = 1; END;
                 PRAGMA writable_schema = ON;
                 UPDATE sqlite_schema SET sql = 'CREATE INDEX xi ON x (a)' WHERE name = 'xi';",
            )
            .unwrap();
        let error = told(Store::open(&updated, SMALL));
        assert!(!Store::is_older(&updated).unwrap(), "{error}");
        for (path, error) in [(path, cleanup.warning.unwrap()), (updated, error)] {
            assert!(error.contains("is damaged"), "{error}");
            assert!(
                error.contains(&format!("move {}", path.display())),
                "{error}"
            );
            assert!(!error.contains(UNTOUCHED), "{error}");
        }
    }

    #[test]
    fn a_damaged_file_of_an_older_version_is_told_once_to_be_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let conn = released_file(&path, 1);
        for at_ms in 0..200 {
            insert_old(&conn, at_ms, None, None);
        }
        drop(conn);
        let mut bytes = std::fs::read(&path).unwrap();
        // Behind the first pages: the format and the list of the tables stay readable.
        let end = bytes.len() - 4_096;
        bytes[end..].fill(0x5a);
        std::fs::write(&path, bytes).unwrap();
        assert!(Store::is_older(&path).unwrap());
        let error = Store::open(&path, None).err().unwrap().to_string();
        assert!(error.contains("is damaged"), "{error}");
        assert_eq!(error.matches(UNTOUCHED).count(), 1, "{error}");
    }

    #[test]
    fn errors_of_sqlite_name_the_file_once() {
        let (dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        let other = Connection::open(&path).unwrap();
        other.execute_batch("DROP TABLE settings").unwrap();
        // The check is stored, but the size limit cannot be read.
        let warning = store.insert(&full(1)).unwrap().warning.unwrap();
        other
            .execute_batch(
                "DROP TABLE samples; DROP TABLE ping_samples; DROP TABLE measurements;
                 DROP TABLE started; DROP TABLE pulses;",
            )
            .unwrap();
        let folder = dir.path();
        // A link to nowhere: the file cannot be created.
        let link = folder.join("link.db");
        std::os::unix::fs::symlink(folder.join("no/such/a.db"), &link).unwrap();
        let errors = [
            ("clean_up", &path, warning),
            ("limit", &path, told(store.limit())),
            ("range", &path, told(store.range(None, None))),
            ("samples", &path, told(store.samples(1))),
            ("pulses", &path, told(store.pulses(None, None))),
            ("gateway", &path, told(store.gateway_answers(0, 1))),
            ("interrupted", &path, told(store.interrupted())),
            ("starts", &path, told(store.starts_since(0))),
            ("info", &path, told(store.info())),
            ("totals", &path, told(store.totals())),
            ("last", &path, told(store.last())),
            ("set_limit", &path, told(store.set_limit(1))),
            ("begin", &path, told(store.begin_check(1))),
            ("finish", &path, told(store.finish_check(1, &full(1)))),
            ("insert", &path, told(store.insert(&full(1)))),
            (
                "insert_pulses",
                &path,
                told(store.insert_pulses(&[pulse(1)])),
            ),
            // Here the library names the file, too.
            ("create", &link, told(Store::open(&link, None))),
            (
                "read a folder",
                &folder.into(),
                told(Db::open_read_only(folder)),
            ),
            (
                "open a folder",
                &folder.into(),
                told(Store::open(folder, None)),
            ),
        ];
        for (task, path, error) in errors {
            let named = error.matches(path.to_str().unwrap()).count();
            assert_eq!(named, 1, "{task}: {error}");
            assert!(error.contains("database error"), "{task}: {error}");
            assert!(!error.contains(UNTOUCHED), "{task}: {error}");
        }
    }

    fn told<T>(result: Result<T>) -> String {
        result.err().unwrap().to_string()
    }

    #[test]
    fn a_folder_without_write_permission_can_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rights = |mode| {
            std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode)).unwrap();
        };
        // Signs with a meaning in addresses, and a byte that is not UTF-8.
        let name = std::ffi::OsStr::from_bytes(b"100%41 ?a=b#\xe9\x1b.db");
        let path = dir.path().join(name);
        Store::open(&path, NO_LIMIT)
            .unwrap()
            .insert(&full(1))
            .unwrap();
        rights(0o500);
        let count = Db::open_read_only(&path).map(|db| db.unwrap().info().unwrap().count);
        rights(0o700);
        assert_eq!(count.unwrap(), 1);
    }

    #[test]
    fn a_file_that_changes_while_it_is_read_is_not_called_damaged() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rights = |mode| {
            std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode)).unwrap();
        };
        let path = dir.path().join("a.db");
        let checks: Vec<_> = (0..50).map(full).collect();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        store.insert_all(&checks).unwrap();
        store.conn.execute_batch("DROP TABLE settings").unwrap();
        drop(store);
        let whole = std::fs::read(&path).unwrap();
        let change = |from: usize, to: usize| {
            let mut bytes = whole.clone();
            bytes[from..to].fill(0x5a);
            std::fs::write(&path, bytes).unwrap();
        };
        rights(0o500);
        // Nothing is forbidden to root: SQLite reads there in the usual way.
        let forbidden = std::fs::File::create(dir.path().join("new")).is_err();
        let reader = Db::open_read_only(&path).unwrap().unwrap();
        let missing = told(reader.limit());
        // Asks for the limit, too.
        let nested = told(reader.info());
        change(4_096, whole.len());
        let changed = told(reader.range(None, None));
        // The list of the tables, behind the head of the file.
        change(100, 400);
        let unclear = told(Db::open_read_only(&path));
        std::fs::write(&path, &whole).unwrap();
        let again = Db::open_read_only(&path).unwrap().unwrap().last();
        rights(0o700);
        assert!(again.unwrap().is_some());
        if forbidden {
            assert!(missing.contains("no such table: settings"), "{missing}");
            assert_eq!(nested, missing);
            for error in [missing, changed, unclear] {
                assert_eq!(error.matches("a.db").count(), 1, "{error}");
                assert!(error.contains("could not be read"), "{error}");
                assert!(error.contains("may be in use"), "{error}");
                assert!(error.contains("try again"), "{error}");
                for wrong in ["damaged", "malformed", "move ", UNTOUCHED] {
                    assert!(!error.contains(wrong), "{error}");
                }
            }
        }
    }

    #[test]
    fn a_foreign_file_in_a_folder_without_write_permission_is_not_ours() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rights = |mode| {
            std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode)).unwrap();
        };
        let path = dir.path().join("a.db");
        let other = Connection::open(&path).unwrap();
        other.pragma_update(None, "journal_mode", "WAL").unwrap();
        other.execute_batch("CREATE TABLE theirs (x)").unwrap();
        drop(other);
        rights(0o500);
        let error = told(Db::open_read_only(&path));
        rights(0o700);
        assert!(error.contains("is not an scsc database"), "{error}");
    }

    #[test]
    fn only_a_file_that_can_have_no_log_is_whole() {
        let error = |code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
        let whole = |code, log, refusal| is_whole(&error(code), log, || refusal);
        let read_only = Some(ErrorKind::ReadOnlyFilesystem);
        assert!(whole(ffi::SQLITE_CANTOPEN, false, read_only));
        // SQLite may say more exactly what it cannot open.
        assert!(whole(ffi::SQLITE_CANTOPEN_FULLPATH, false, read_only));
        assert!(!whole(ffi::SQLITE_IOERR, false, read_only));
        assert!(whole(ffi::SQLITE_READONLY_DIRECTORY, false, None));
        assert!(!whole(ffi::SQLITE_CANTOPEN, true, read_only));
        let denied = Some(ErrorKind::PermissionDenied);
        assert!(!whole(ffi::SQLITE_CANTOPEN, false, denied));
        assert!(!whole(ffi::SQLITE_CANTOPEN, false, None));
        // A file with a log may be open in this program: hands off.
        let untouched = || unreachable!("opened for writing");
        assert!(!is_whole(&error(ffi::SQLITE_CANTOPEN), true, untouched));
    }

    #[test]
    fn a_log_is_found_beside_the_real_file_even_when_it_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.db");
        let link = dir.path().join("link.db");
        std::fs::write(&real, "data").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        std::fs::write(beside(&link, "-wal"), "of another file").unwrap();
        assert!(!log_exists(&real) && !log_exists(&link));
        std::fs::write(beside(&real, "-wal"), "").unwrap();
        assert!(log_exists(&real) && log_exists(&link));
        assert!(log_exists(&dir.path().join("none.db")), "not known");
    }

    #[test]
    fn the_size_holds_the_log_also_through_a_link() {
        let (dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        // A stored check empties the log, but the mark of its start stays there.
        store.begin_check(1).unwrap();
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let size = store.info().unwrap().size_bytes;
        assert!(size > std::fs::metadata(&path).unwrap().len(), "no log");
        let linked = Db::open_read_only(&link).unwrap().unwrap();
        assert_eq!(linked.info().unwrap().size_bytes, size);
    }

    #[test]
    fn a_file_that_cannot_be_reached_is_not_a_missing_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("closed");
        let path = folder.join("a.db");
        drop(Store::open(&path, NO_LIMIT).unwrap());
        let rights = |mode| {
            std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
        };
        rights(0o000);
        // Nothing is forbidden to root.
        let forbidden = std::fs::metadata(&path).is_err();
        let read = Db::open_read_only(&path).map(|db| db.is_some());
        let older = Store::is_older(&path);
        let opened = Store::open(&path, None).map(|_| true);
        rights(0o700);
        if forbidden {
            for result in [read, older, opened] {
                let error = result.unwrap_err();
                assert!(matches!(error, StoreError::Io(..)), "{error}");
                let start = format!("{}: ", path.display());
                assert!(error.to_string().starts_with(&start), "{error}");
            }
        }
    }

    #[test]
    fn asking_for_write_access_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        assert_eq!(write_refusal(&path), Some(ErrorKind::NotFound));
        assert!(!path.exists());
        std::fs::write(&path, "data").unwrap();
        let changed = || std::fs::metadata(&path).unwrap().modified().unwrap();
        let before = changed();
        assert_eq!(write_refusal(&path), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
        assert_eq!(changed(), before);
        assert_eq!(write_refusal(dir.path()), Some(ErrorKind::IsADirectory));
    }

    #[test]
    fn checks_in_the_log_are_never_left_out() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, path) = temp();
        let mut store = Store::open(&path, NO_LIMIT).unwrap();
        assert!(store.checkpoint().unwrap());
        store.insert(&full(1)).unwrap();
        // As a backup of a running collector has it: the check is only in the log.
        let folder = dir.path().join("backup");
        std::fs::create_dir(&folder).unwrap();
        let copy = folder.join("a.db");
        std::fs::copy(&path, &copy).unwrap();
        std::fs::copy(beside(&path, "-wal"), beside(&copy, "-wal")).unwrap();
        // The log lies beside the file, not beside the link.
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink(&copy, &link).unwrap();
        let rights = |mode| {
            std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
        };
        rights(0o500);
        let count = Db::open_read_only(&link).map(|db| db.unwrap().info().unwrap().count);
        rights(0o700);
        // An error is fine, but not an old state. Root can read it.
        match count {
            Ok(count) => assert_eq!(count, 1),
            Err(e) => assert!(e.to_string().contains("link.db: database error"), "{e}"),
        }
    }

    #[test]
    fn a_failed_update_leaves_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        drop(released_file(&path, 1));
        let mut conn = connect(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let pages: i64 = conn
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        // As if the disk were full.
        conn.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()))
            .unwrap();
        for _ in 0..2 {
            let error = migrate(&mut conn, &path, copy_database).unwrap_err();
            assert!(error.to_string().contains("full"), "{error}");
            assert_eq!(names(dir.path()), ["a.db"]);
        }
        assert!(Store::is_older(&path).unwrap());
    }

    #[test]
    fn a_folder_that_cannot_be_opened_collects_no_copies() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rights = |mode| {
            std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode)).unwrap();
        };
        let path = dir.path().join("a.db");
        drop(released_file(&path, 1));
        rights(0o300);
        // Nothing is forbidden to root.
        let forbidden = std::fs::File::open(dir.path()).is_err();
        let tries = [Store::open(&path, None), Store::open(&path, None)];
        rights(0o700);
        if forbidden {
            assert!(tries.iter().all(|t| t.is_err()));
            drop(tries);
            assert_eq!(names(dir.path()), ["a.db"]);
        }
    }

    #[test]
    fn a_copy_has_the_rights_of_the_file_and_any_name() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // Not UTF-8, as old file systems have it.
        let path = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.db"));
        insert_old(&released_file(&path, 2), 5, Some(1.0), Some(1.0));
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
        std::fs::write(beside(&path, ".part"), "left over from a crash").unwrap();
        let copy = Store::open(&path, None).unwrap().old_copy.clone().unwrap();
        assert_eq!(names(dir.path()).len(), 2, "the file and its copy");
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let count = Db::open_read_only(&copy)
            .unwrap()
            .unwrap()
            .info()
            .unwrap()
            .count;
        assert_eq!(count, 1);
    }

    #[test]
    fn a_format_that_never_existed_is_not_ours() {
        for version in [0, -1] {
            let (_dir, path) = temp();
            let store = Store::open(&path, None).unwrap();
            store
                .conn
                .pragma_update(None, "user_version", version)
                .unwrap();
            drop(store);
            let error = Store::open(&path, None).err().unwrap();
            assert!(matches!(error, StoreError::NotOurs(_)), "{error}");
        }
    }

    #[test]
    fn without_a_copy_the_old_file_stays_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        insert_old(&released_file(&path, 1), 5, Some(1.0), Some(1.0));
        let mut conn = connect(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let blocked = |_: &Path, _: &Path| -> Result<()> {
            Err(StoreError::Io(
                "a.db".into(),
                std::io::ErrorKind::StorageFull.into(),
            ))
        };
        let error = migrate(&mut conn, &path, blocked).unwrap_err();
        assert!(error.to_string().starts_with("a.db: "), "{error}");
        assert_eq!(schema_version(&conn, &path).unwrap(), 1);
    }

    #[test]
    fn a_router_ping_of_both_directions_is_not_taken_for_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let conn = released_file(&path, 2);
        insert_old(&conn, 1, Some(90.0), Some(20.0));
        insert_old(&conn, 2, Some(90.0), None);
        insert_old(&conn, 3, None, Some(20.0));
        drop(conn);
        let router = |checks: Vec<Measurement>| -> Vec<_> {
            let both = |m: &Measurement| (m.gateway_loaded_ping_ms, m.gateway_loaded_ping_up_ms);
            checks.iter().map(both).collect()
        };
        let old = Db::open_read_only(&path).unwrap().unwrap();
        assert_eq!(router(old.range(None, None).unwrap()), [(None, None); 3]);
        assert!(old.last().unwrap().is_some());
        drop(old);
        let store = Store::open(&path, NO_LIMIT).unwrap();
        assert_eq!(
            router(store.range(None, None).unwrap()),
            [(None, None), (Some(7.5), None), (None, Some(7.5))]
        );
    }

    #[test]
    fn database_without_settings_is_readable_and_gets_them_when_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let conn = released_file(&path, 1);
        insert_old(&conn, 5, Some(1.0), Some(1.0));
        drop(conn);
        let old = Db::open_read_only(&path).unwrap().unwrap().info().unwrap();
        assert_eq!((old.count, old.max_bytes), (1, DEFAULT_MAX_BYTES));
        drop(Store::open(&path, Some(123_456_789)).unwrap());
        let store = Store::open(&path, None).unwrap();
        assert_eq!(store.limit().unwrap(), 123_456_789);
        assert_eq!(store.starts_since(0).unwrap(), [5]);
    }

    #[test]
    fn limit_changed_by_another_process_counts_at_once() {
        let (_dir, path) = temp();
        let mut store = Store::open(&path, SMALL).unwrap();
        store.insert(&full(1)).unwrap();
        drop(Store::open(&path, NO_LIMIT).unwrap());
        assert_eq!(store.insert(&full(2)).unwrap().deleted, 0);
    }
}
