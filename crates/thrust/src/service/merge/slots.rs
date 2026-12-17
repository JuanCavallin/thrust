//! Build slots: a lock-file semaphore that caps how many verifies run at once on this machine,
//! whichever process runs them. Slot `i` is an exclusive advisory lock on `slot-<i>.lock` in
//! `build-slots/` next to the DB, so the OS drops it when its holder dies and a crash never
//! leaks a slot.
//!
//! Gate requests are served first: a gate waiting for a slot holds a shared lock on `gate.wait`,
//! and any other request takes no slot while that file is locked. A request that cannot get a
//! slot within its wait gets `None` and decides for itself (the gate runs anyway: the cap is
//! there to save memory, never to stop merges).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs4::fs_std::FileExt;

/// How many verifies may run at once; [`DEFAULT_SLOTS`] when unset or not a positive number.
pub const SLOTS_ENV: &str = "THRUST_BUILD_SLOTS";
pub const DEFAULT_SLOTS: usize = 2;
/// The most slots [`SLOTS_ENV`] can ask for.
pub const MAX_SLOTS: usize = 64;
/// The file a waiting gate holds shared.
const GATE_WAIT: &str = "gate.wait";
const POLL: Duration = Duration::from_millis(100);

/// Who asks for a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// The merge gate: served before anything else.
    Gate,
    /// Anything else (`task verify`): waits while a gate does.
    Other,
}

/// The slot directory of the DB at `db`.
pub fn dir(db: &Path) -> PathBuf {
    db.parent()
        .unwrap_or_else(|| Path::new("."))
        .join("build-slots")
}

/// The slot count from [`SLOTS_ENV`].
pub fn count() -> usize {
    parse_count(std::env::var(SLOTS_ENV).ok().as_deref())
}

/// `value` as a slot count: a positive number up to [`MAX_SLOTS`], else [`DEFAULT_SLOTS`].
pub fn parse_count(value: Option<&str>) -> usize {
    value
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1)
        .map_or(DEFAULT_SLOTS, |n| n.min(MAX_SLOTS))
}

/// A held slot; dropping it frees the slot.
#[derive(Debug)]
pub struct Slot {
    file: File,
    index: usize,
}

impl Slot {
    /// Which of the slots this is (0-based).
    pub fn index(&self) -> usize {
        self.index
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// Whether a gate is waiting for a slot in `dir` right now.
pub fn gate_waiting(dir: &Path) -> io::Result<bool> {
    let path = dir.join(GATE_WAIT);
    if !path.exists() {
        return Ok(false);
    }
    let f = open(&path)?;
    if FileExt::try_lock_exclusive(&f)? {
        let _ = FileExt::unlock(&f);
        return Ok(false);
    }
    Ok(true)
}

/// One attempt at a slot of `n` in `dir`: `None` when all are held or, for
/// [`Priority::Other`], while a gate waits.
pub fn try_acquire(dir: &Path, n: usize, prio: Priority) -> io::Result<Option<Slot>> {
    std::fs::create_dir_all(dir)?;
    if prio == Priority::Other && gate_waiting(dir)? {
        return Ok(None);
    }
    for index in 0..n.clamp(1, MAX_SLOTS) {
        let file = open(&dir.join(format!("slot-{index}.lock")))?;
        if FileExt::try_lock_exclusive(&file)? {
            return Ok(Some(Slot { file, index }));
        }
    }
    Ok(None)
}

/// Waits up to `wait` for a slot of `n` in `dir`; `None` when none came free in time. A gate
/// marks itself waiting meanwhile, so other requests leave the next free slot to it.
pub fn acquire(dir: &Path, n: usize, prio: Priority, wait: Duration) -> io::Result<Option<Slot>> {
    std::fs::create_dir_all(dir)?;
    // Held (shared, so gates do not exclude each other) until this function returns.
    let _marker = match prio {
        Priority::Gate => {
            let f = open(&dir.join(GATE_WAIT))?;
            FileExt::lock_shared(&f)?;
            Some(Unlock(f))
        }
        Priority::Other => None,
    };
    let deadline = Instant::now() + wait;
    loop {
        if let Some(s) = try_acquire(dir, n, prio)? {
            return Ok(Some(s));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep(POLL.min(deadline - now));
    }
}

/// Unlocks its file when dropped.
struct Unlock(File);

impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}
