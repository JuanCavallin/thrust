//! thrust-store: the board's SQLite file, shared with the Node plugin. Schema v1-v3 are the Node
//! plugin's; v4+ are Rust-only. Every mutation runs in one `BEGIN IMMEDIATE` transaction
//! ([`Store::write`]) that writes the state row and its event together.

mod events;
mod schema;
mod tx;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{ErrorCode, OpenFlags, OptionalExtension};

pub use events::EventType;
pub use rusqlite;
pub use schema::{MIGRATIONS, SCHEMA_VERSION};
pub use tx::Tx;
use tx::TxState;

/// A connection, for reads and plain SQL inside a write.
pub type Conn = rusqlite::Connection;

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Written by a newer binary: nothing is touched, since an older schema could corrupt it.
    #[error("board database is newer than this binary")]
    Newer { file: i64, binary: i64 },
    /// A read-only open of a file that still needs a migration.
    #[error(
        "board database is at schema v{file}, older than this binary (v{binary}); open it read-write to migrate"
    )]
    Outdated { file: i64, binary: i64 },
    /// `NoCreate` or `ReadOnly` and the file does not exist.
    #[error("board database not found: {}", .0.display())]
    NotFound(PathBuf),
    /// Another writer held the lock past `busy_timeout`.
    #[error("board database is busy: another writer held the lock past the timeout")]
    Busy,
    #[error("board database was opened read-only")]
    ReadOnly,
    /// A debug build reached the default database and it would have to create or migrate it:
    /// a newer schema there breaks the installed release binary ("newer than this binary").
    #[error("{}", debug_refusal(.path, .file, .binary))]
    DebugMigrateRefused {
        path: PathBuf,
        file: i64,
        binary: i64,
    },
    #[error("{0}")]
    Invalid(String),
    #[error("sqlite: {0}")]
    Sqlite(rusqlite::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

fn debug_refusal(path: &Path, file: &i64, binary: &i64) -> String {
    let (verb, from) = if *file == 0 {
        ("create", "no board schema yet".to_owned())
    } else {
        ("migrate", format!("at schema v{file}"))
    };
    format!(
        "refusing to {verb} the default board database {} ({from}; this debug build is v{binary}): \
         a dev build must not change the installed thrust's database. Set {DB_ENV} to a scratch \
         path, or {ALLOW_MIGRATE_ENV}=1 to {verb} it anyway",
        path.display()
    )
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy) => StoreError::Busy,
            _ => StoreError::Sqlite(e),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// Creates the file (and its directory) if missing; migrates. A debug build does neither to
    /// the default database ([`StoreError::DebugMigrateRefused`]); see [`ALLOW_MIGRATE_ENV`].
    ReadWrite,
    /// Like `ReadWrite` but a missing file, or one with no board schema (empty, or no
    /// `meta('version')`), is [`StoreError::NotFound`]. Hooks use this:
    /// they never create the DB.
    NoCreate,
    /// Never writes; a file behind this binary's schema is [`StoreError::Outdated`].
    ReadOnly,
}

/// One connection to the board file, used from one thread.
pub struct Store {
    conn: Conn,
    path: PathBuf,
    read_only: bool,
    state: Cell<TxState>,
    clock: Box<dyn Fn() -> String + Send>,
}

const BUSY_TIMEOUT_MS: u32 = 5000;

/// Names the board file explicitly; unset or empty means [`default_db_path`].
pub const DB_ENV: &str = "THRUST_BOARD_DB";

/// `1` lets a debug build create or migrate the default database.
pub const ALLOW_MIGRATE_ENV: &str = "THRUST_ALLOW_MIGRATE";

/// The user's home: `USERPROFILE` then `HOME` on Windows, `HOME` elsewhere, else `.`.
pub fn home_dir() -> PathBuf {
    let keys: &[&str] = if cfg!(windows) {
        &["USERPROFILE", "HOME"]
    } else {
        &["HOME"]
    };
    keys.iter()
        .find_map(|k| std::env::var_os(k).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `~/.thrust/board.sqlite`: the installed binary's database.
pub fn default_db_path() -> PathBuf {
    home_dir().join(".thrust").join("board.sqlite")
}

/// `THRUST_BOARD_DB`, else [`default_db_path`].
pub fn db_path() -> PathBuf {
    match std::env::var_os(DB_ENV).filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => default_db_path(),
    }
}

/// Whether opening `path` must not create or migrate it: a debug build (a worktree's
/// `target/debug/thrust`, a test binary) reaching the default database with no
/// `THRUST_BOARD_DB` and no `THRUST_ALLOW_MIGRATE=1`. Release builds and explicit paths migrate.
fn migrate_guarded(path: &Path) -> bool {
    cfg!(debug_assertions)
        && std::env::var_os(DB_ENV).is_none_or(|p| p.is_empty())
        && std::env::var_os(ALLOW_MIGRATE_ENV).is_none_or(|v| v != "1")
        && path == default_db_path()
}

/// The current time shaped like JS `Date.prototype.toISOString()`, as the Node plugin writes it.
fn iso_now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

impl Store {
    pub fn open(path: &Path, mode: OpenMode) -> Result<Store> {
        let base = OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let guarded = mode != OpenMode::ReadOnly && migrate_guarded(path);
        let refuse = |file: i64| StoreError::DebugMigrateRefused {
            path: path.to_path_buf(),
            file,
            binary: SCHEMA_VERSION,
        };
        let flags = match mode {
            OpenMode::ReadWrite => {
                if guarded && !path.exists() {
                    return Err(refuse(0));
                }
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                base | OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
            }
            OpenMode::NoCreate | OpenMode::ReadOnly => {
                if !path.is_file() {
                    return Err(StoreError::NotFound(path.to_path_buf()));
                }
                base | if mode == OpenMode::ReadOnly {
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                } else {
                    OpenFlags::SQLITE_OPEN_READ_WRITE
                }
            }
        };
        let conn = Conn::open_with_flags(path, flags)?;
        // busy_timeout first so the other pragmas and the migration wait on a competing writer.
        conn.execute_batch(&format!("PRAGMA busy_timeout = {BUSY_TIMEOUT_MS}"))?;
        // An empty or foreign SQLite file is not a board DB, and NoCreate must not make it one.
        // Checked before journal_mode, which would write to the file.
        if mode == OpenMode::NoCreate && read_version(&conn)? == 0 {
            return Err(StoreError::NotFound(path.to_path_buf()));
        }
        // Before journal_mode and the migration, both of which write. A newer file still fails
        // as `Newer` in the migration.
        if guarded {
            let v = read_version(&conn)?;
            if v < SCHEMA_VERSION {
                return Err(refuse(v));
            }
        }
        if mode != OpenMode::ReadOnly {
            // A read-only connection cannot change the journal mode; the writer that made the
            // file already set WAL, which is persistent.
            let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        }
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
        let store = Store {
            conn,
            path: path.to_path_buf(),
            read_only: mode == OpenMode::ReadOnly,
            state: Cell::new(TxState::None),
            clock: Box::new(iso_now),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The schema version stamped in `meta('version')` (0 for an empty file).
    pub fn schema_version(&self) -> Result<i64> {
        read_version(&self.conn)
    }

    /// Overrides the 5000 ms default, e.g. for a caller that would rather fail fast.
    pub fn set_busy_timeout(&self, timeout: Duration) -> Result<()> {
        self.conn.busy_timeout(timeout)?;
        Ok(())
    }

    /// Replaces the clock used for event timestamps (tests and recorded scenarios).
    pub fn set_clock(&mut self, clock: impl Fn() -> String + Send + 'static) {
        self.clock = Box::new(clock);
    }

    /// The store's clock outside a transaction: the value [`Tx::now`] would give.
    pub fn now(&self) -> String {
        (self.clock)()
    }

    fn migrate(&self) -> Result<()> {
        // Every hook opens the store; reading the version outside a transaction keeps an
        // up-to-date file from taking the write lock on each open.
        let current = read_version(&self.conn)?;
        if current == SCHEMA_VERSION {
            return Ok(());
        }
        check_not_newer(current)?;
        if self.read_only {
            return Err(StoreError::Outdated {
                file: current,
                binary: SCHEMA_VERSION,
            });
        }
        if current > 0 {
            self.backup_before_migrate(current)?;
        }
        self.write(|tx| {
            // Re-read under the lock: another process may have migrated since the check above.
            let version = read_version(tx)?;
            check_not_newer(version)?;
            for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
                tx.execute_batch(sql)?;
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES ('version', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    [(i + 1).to_string()],
                )?;
            }
            Ok(())
        })
    }

    /// Copies the file to [`backup_path`] before it is upgraded from `version`. An upgrade
    /// cannot be undone (from v4 on, the Node plugin refuses the file), so the copy is the way
    /// back. `VACUUM INTO` takes a consistent snapshot even while other processes have the file
    /// open in WAL mode. An existing copy is kept: the first one is the oldest state. If the
    /// copy fails, the migration does not run.
    ///
    /// The snapshot is taken outside the write lock (VACUUM cannot run in a transaction), so
    /// another process may migrate first: the snapshot goes to a temp name and only becomes the
    /// backup if it still holds `version`.
    fn backup_before_migrate(&self, version: i64) -> Result<()> {
        let dest = backup_path(&self.path, version);
        if dest.exists() {
            return Ok(());
        }
        let fail = |e: &dyn std::fmt::Display| {
            StoreError::Invalid(format!(
                "not upgrading the board database from v{version}: backup to {} failed: {e}",
                dest.display()
            ))
        };
        let mut tmp_name = dest.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(format!(".tmp-{}", std::process::id()));
        let tmp = dest.with_file_name(tmp_name);
        let tmp_str = tmp.to_str().ok_or_else(|| fail(&"the path is not UTF-8"))?;
        let _ = std::fs::remove_file(&tmp);
        let snap = self
            .conn
            .execute("VACUUM INTO ?1", [tmp_str])
            .map_err(|e| fail(&e))
            .and_then(|_| {
                let c = Conn::open_with_flags(&tmp, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|e| fail(&e))?;
                read_version(&c)
            });
        let result = match snap {
            // Someone else migrated between our check and the snapshot: their process took
            // (or will take) the backup of the old version.
            Ok(v) if v != version => Ok(()),
            Ok(_) if dest.exists() => Ok(()),
            Ok(_) => std::fs::rename(&tmp, &dest).map_err(|e| fail(&e)),
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_file(&tmp);
        result
    }
}

/// Where the copy of `db` taken before upgrading it from schema `version` goes:
/// `board.sqlite` → `board.sqlite.v3.bak`.
pub fn backup_path(db: &Path, version: i64) -> PathBuf {
    let mut name = db.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".v{version}.bak"));
    db.with_file_name(name)
}

fn check_not_newer(file: i64) -> Result<()> {
    if file > SCHEMA_VERSION {
        return Err(StoreError::Newer {
            file,
            binary: SCHEMA_VERSION,
        });
    }
    Ok(())
}

fn read_version(conn: &Conn) -> Result<i64> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(0);
    }
    let v: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
            r.get(0)
        })
        .optional()?;
    match v {
        None => Ok(0),
        Some(v) => match v.parse::<i64>() {
            Ok(n) if n >= 0 => Ok(n),
            _ => Err(StoreError::Invalid(format!(
                "meta version is not a non-negative integer: {v}"
            ))),
        },
    }
}
