//! One `thrust merge run` per board DB (spec §3, process model): an exclusive advisory lock on
//! `merge.lock` next to the DB. The OS drops it when the process dies, so a crash never leaves a
//! stale lock; recovery state lives in the `merge_items` rows.
//!
//! Who holds the lock is written to `merge.lock.json` beside it: on Windows the locked file
//! itself cannot be read by another process. The holder rewrites it as it makes progress (its
//! heartbeat, [`MergeLock::beat`]), so a holder that stopped making progress shows as stalled
//! ([`inspect`]); a stalled runner the hook trigger started is replaced by the next trigger.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs4::fs_std::FileExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Set (to `1`) on the runner the hook trigger starts: only such a runner is ever killed as
/// stalled. A person's `thrust merge run` and `thrust run`'s merge thread are only reported.
pub const DETACHED_ENV: &str = "THRUST_MERGE_DETACHED";

/// A holder whose last heartbeat is older than this has stalled. The runner beats before and
/// after every verify run, so the longest healthy gap is one verify at its timeout, plus git.
pub const STALL_AFTER: Duration =
    Duration::from_secs(crate::service::DEFAULT_VERIFY_TIMEOUT.as_secs() + 10 * 60);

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
    /// The holder's last sign of progress; `started_at` when it never beat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_at: Option<String>,
    /// Started detached by the hook trigger (see [`DETACHED_ENV`]).
    #[serde(default)]
    pub detached: bool,
}

impl Holder {
    /// When the holder last made progress.
    pub fn last_beat(&self) -> Option<Timestamp> {
        crate::clock::parse_iso(self.beat_at.as_deref().unwrap_or(&self.started_at))
    }
}

/// The held lock; dropping it releases it.
#[derive(Debug)]
pub struct MergeLock {
    file: File,
    holder: PathBuf,
    me: Holder,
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
        let me = Holder {
            pid: std::process::id(),
            started_at: crate::clock::iso(Timestamp::now()),
            beat_at: None,
            detached: std::env::var_os(DETACHED_ENV).is_some_and(|v| v == "1"),
        };
        let lock = MergeLock {
            file,
            holder: holder_path(db),
            me,
        };
        lock.write(&lock.me);
        Ok(Acquire::Got(lock))
    }

    /// Records progress: the holder file gets a fresh `beatAt`.
    pub fn beat(&self) {
        let mut me = self.me.clone();
        me.beat_at = Some(crate::clock::iso(Timestamp::now()));
        self.write(&me);
    }

    /// Best effort: the holder file only names the runner to others.
    fn write(&self, h: &Holder) {
        let _ = std::fs::write(
            &self.holder,
            serde_json::to_string(h).expect("holder serializes"),
        );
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

/// The lock as a trigger or `merge status` sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockState {
    /// Nobody holds it.
    Free,
    /// Held by a holder that made progress lately, or one that never said who it is.
    Alive(Option<Holder>),
    /// Held, but the recorded holder's process is gone: whoever holds it did not record itself.
    Dead(Holder),
    /// Held by a live holder whose last heartbeat is older than [`STALL_AFTER`].
    Stalled { holder: Holder, since: Timestamp },
}

/// The lock's state at `now`. An unreadable lock file counts as held by an unknown holder.
pub fn inspect(db: &Path, now: Timestamp) -> LockState {
    match is_held(db) {
        Ok(false) => return LockState::Free,
        Ok(true) => {}
        Err(_) => return LockState::Alive(read_holder(db)),
    }
    let Some(h) = read_holder(db) else {
        return LockState::Alive(None);
    };
    if !crate::proc::pid_alive(h.pid) {
        return LockState::Dead(h);
    }
    match h.last_beat() {
        Some(since) if now.duration_since(since).as_secs_f64() > STALL_AFTER.as_secs_f64() => {
            LockState::Stalled { holder: h, since }
        }
        _ => LockState::Alive(Some(h)),
    }
}

/// Kills a stalled holder the trigger started, then waits up to `wait` for the OS to release
/// its lock. `true` once the lock is free. Anything but a detached holder is left alone.
pub fn kill_stalled(db: &Path, h: &Holder, wait: Duration) -> bool {
    if !h.detached || h.pid == std::process::id() {
        return false;
    }
    // Only the process the holder file still names, while it still holds the lock.
    if read_holder(db).as_ref() != Some(h) || !is_held(db).unwrap_or(false) {
        return false;
    }
    if !kill_pid(h.pid) {
        return false;
    }
    let deadline = std::time::Instant::now() + wait;
    loop {
        if !is_held(db).unwrap_or(true) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(windows)]
fn kill_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: the handle is checked and closed. The runner's verify trees live in Job Objects
    // that kill them when the runner's handles close.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = TerminateProcess(h, 1);
        CloseHandle(h);
        ok != 0
    }
}

#[cfg(unix)]
fn kill_pid(pid: u32) -> bool {
    // Never 0 or 1: `kill(0)` and `kill(-1)` signal whole groups of our own.
    let Some(pid) = libc::pid_t::try_from(pid).ok().filter(|p| *p > 1) else {
        return false;
    };
    // SAFETY: plain signals. The trigger starts the runner in its own session, so its group is
    // its own; a pid that leads no group makes the first call fail harmlessly.
    unsafe {
        let group = libc::kill(-pid, libc::SIGKILL) == 0;
        let one = libc::kill(pid, libc::SIGKILL) == 0;
        group || one
    }
}
