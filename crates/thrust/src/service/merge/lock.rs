//! One `thrust merge run` per board DB (spec §3, process model): an exclusive advisory lock on
//! `merge.lock` next to the DB. The OS drops it when the process dies, so a crash never leaves a
//! stale lock; recovery state lives in the `merge_items` rows.
//!
//! Who holds the lock is written to `merge.lock.json` beside it: on Windows the locked file
//! itself cannot be read by another process.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};

/// The lock file of the DB at `db`.
pub fn lock_path(db: &Path) -> PathBuf {
    db.parent()
        .unwrap_or_else(|| Path::new("."))
        .join("merge.lock")
}

/// Where the holder writes its pid.
pub fn holder_path(db: &Path) -> PathBuf {
    lock_path(db).with_extension("lock.json")
}

/// The process that holds the lock, as it recorded itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Holder {
    pub pid: u32,
    pub started_at: String,
}

/// The held lock; dropping it releases it.
#[derive(Debug)]
pub struct MergeLock {
    file: File,
    holder: PathBuf,
}

#[derive(Debug)]
pub enum Acquire {
    Got(MergeLock),
    /// Someone else runs the queue; who, when they said so.
    Held(Option<Holder>),
}

fn open(db: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(db))
}

impl MergeLock {
    /// Takes the lock without waiting.
    pub fn acquire(db: &Path) -> io::Result<Acquire> {
        let file = open(db)?;
        if !file.try_lock_exclusive()? {
            return Ok(Acquire::Held(read_holder(db)));
        }
        let holder = holder_path(db);
        let me = Holder {
            pid: std::process::id(),
            started_at: crate::clock::iso(jiff::Timestamp::now()),
        };
        // Best effort: the holder file only names the runner to a second one.
        let _ = std::fs::write(
            &holder,
            serde_json::to_string(&me).expect("holder serializes"),
        );
        Ok(Acquire::Got(MergeLock { file, holder }))
    }
}

impl Drop for MergeLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.holder);
        let _ = FileExt::unlock(&self.file);
    }
}

/// The recorded holder, if the file is there and readable.
pub fn read_holder(db: &Path) -> Option<Holder> {
    let text = std::fs::read_to_string(holder_path(db)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Whether a process holds the lock right now. A free lock is taken and released at once; a
/// missing lock file is free and is not created.
pub fn is_held(db: &Path) -> io::Result<bool> {
    if !lock_path(db).exists() {
        return Ok(false);
    }
    let file = open(db)?;
    if file.try_lock_exclusive()? {
        let _ = FileExt::unlock(&file);
        return Ok(false);
    }
    Ok(true)
}
