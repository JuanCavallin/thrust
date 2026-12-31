//! The worktree pool: persistent task worktrees that keep their ignored build output (`target/`)
//! between tasks, so a new task starts on a warm build instead of a fresh checkout.
//!
//! Slots live at `.thrust/worktrees/pool-<n>` (n from 1). A free slot is detached, clean and not
//! mid-rebase; [`lease`] switches one to a task branch, [`release`] detaches it again once the
//! branch lands. When no slot is free the pool grows by one; it never shrinks, and no pool step
//! ever deletes a slot. Leases and releases hold an exclusive lock on `.pool.lock` in the same
//! directory, so two processes never take one slot.
//!
//! The merge gate's base check runs in one more persistent slot, `.thrust/worktrees/pool-base`
//! ([`base_slot`]), reset to the base commit each time; a batch's integration branch is built and
//! verified in another, `.thrust/worktrees/pool-batch` ([`batch_slot`]).
//!
//! On when `worktrees.pool` is true in the main worktree's `.thrust/settings.json` ([`enabled`]).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs4::fs_std::FileExt;
use thrust_core::setup::Settings;
use thrust_git::{Git, validate_rev, worktree};

use super::{
    StartedWorktree, WORKTREES_DIR, WORKTREES_EXCLUDE, branch_sha, ensure_excluded, git_err,
    mid_rebase,
};
use crate::service::{BoardError, Code, Result};

/// The name prefix of a task slot: `pool-1`, `pool-2`, ...
pub const SLOT_PREFIX: &str = "pool-";
/// The base-check slot's directory name.
pub const BASE_SLOT: &str = "pool-base";
/// The batch verification slot's directory name.
pub const BATCH_SLOT: &str = "pool-batch";
/// The directory name of the checkout an unattended run checks its goals and reads the merged
/// code in. It is there with the pool off too: the run makes it and removes it.
pub const GOALS_SLOT: &str = "pool-goals";
/// The lock every lease and release holds.
const POOL_LOCK: &str = ".pool.lock";
/// The lock the base check holds while it uses [`BASE_SLOT`].
const BASE_LOCK: &str = ".pool-base.lock";
/// The lock a batch holds while it uses [`BATCH_SLOT`].
const BATCH_LOCK: &str = ".pool-batch.lock";
/// The lock held while [`GOALS_SLOT`] is in use.
const GOALS_LOCK: &str = ".pool-goals.lock";
/// How long a lease or release waits for [`POOL_LOCK`].
const LOCK_WAIT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(100);

/// Whether the pool is on for the repo whose main worktree is `main`: `worktrees.pool` in its
/// `.thrust/settings.json`. Off when the file, the key or valid JSON is missing.
pub fn enabled(main: &Path) -> bool {
    crate::service::settings::read_text(main)
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .is_some_and(|s| s.worktrees.pool)
}

/// Whether `path` is a pool slot of the repo whose main worktree is `main`: a task slot
/// `.thrust/worktrees/pool-<n>`, or the base, batch or goals slot there. Judged by the path
/// alone (the slot need not exist), so callers such as the runner's per-worker
/// `CARGO_TARGET_DIR` can leave a slot to build in its own persistent `target/`.
pub fn is_slot(main: &Path, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let named = [BASE_SLOT, BATCH_SLOT, GOALS_SLOT].contains(&name) || slot_number(name).is_some();
    named
        && path
            .parent()
            .is_some_and(|p| same_dir(p, &main.join(WORKTREES_DIR)))
}

/// `n` of a task slot named `pool-<n>`.
fn slot_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix(SLOT_PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n >= 1)
}

/// Same directory, resolving symlinks and (on Windows) case where the paths exist.
fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = std::fs::canonicalize(p)
            .or_else(|_| std::path::absolute(p))
            .unwrap_or_else(|_| p.to_path_buf());
        let s = p.to_string_lossy().into_owned();
        let s = s.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(s);
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

fn io_err(what: &str, e: io::Error) -> BoardError {
    BoardError::new(Code::Unavailable, format!("worktree pool: {what}: {e}"))
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// An exclusive lock file, unlocked when dropped.
#[derive(Debug)]
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

/// Takes [`POOL_LOCK`] under `dir`, waiting up to [`LOCK_WAIT`].
fn lock_pool(dir: &Path) -> Result<Held> {
    std::fs::create_dir_all(dir).map_err(|e| io_err("cannot create the pool directory", e))?;
    let file =
        open_lock(&dir.join(POOL_LOCK)).map_err(|e| io_err("cannot open the pool lock", e))?;
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        if FileExt::try_lock_exclusive(&file).map_err(|e| io_err("cannot lock the pool", e))? {
            return Ok(Held(file));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(BoardError::new(
                Code::Unavailable,
                format!(
                    "worktree pool: {} stayed locked for {}s",
                    dir.join(POOL_LOCK).display(),
                    LOCK_WAIT.as_secs()
                ),
            ));
        }
        std::thread::sleep(POLL.min(deadline - now));
    }
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str()
        .ok_or_else(|| BoardError::new(Code::Invalid, "the worktree path is not valid UTF-8"))
}

/// A slot that is free to lease: listed, present, detached at a commit, not locked, not
/// mid-rebase and clean.
fn is_free(e: &worktree::WorktreeEntry) -> bool {
    !e.prunable
        && !e.locked
        && e.branch.is_none()
        && e.head.is_some()
        && e.path.is_dir()
        && !mid_rebase(&e.path)
        && matches!(worktree::is_dirty(&e.path), Ok(false))
}

/// Leases a pool slot for `branch` and switches it there: the existing branch, else a new one at
/// `base`. Returns the worktree already holding `branch` (`created` false) when there is one. A
/// failed git step leaves the slot detached and free; no slot is ever deleted.
pub fn lease(git: &Git, main: &Path, branch: &str, base: &str) -> Result<StartedWorktree> {
    validate_rev(branch).map_err(git_err)?;
    validate_rev(base).map_err(git_err)?;
    let dir = main.join(WORKTREES_DIR);
    let _lock = lock_pool(&dir)?;
    let listed = worktree::list(git).map_err(git_err)?;
    // Another process may have checked the branch out while this one waited for the lock.
    if let Some(w) = listed
        .iter()
        .find(|w| !w.prunable && w.branch.as_deref() == Some(branch))
    {
        return Ok(StartedWorktree {
            path: w.path.clone(),
            branch: branch.to_owned(),
            created: false,
        });
    }
    let mut max = 0u32;
    // (no target/, n, path): a warm slot first, then the lowest n.
    let mut free: Vec<(bool, u32, PathBuf)> = Vec::new();
    for e in listed.iter().skip(1) {
        let Some(n) = e
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(slot_number)
            .filter(|_| is_slot(main, &e.path))
        else {
            continue;
        };
        max = max.max(n);
        if is_free(e) {
            free.push((!e.path.join("target").is_dir(), n, e.path.clone()));
        }
    }
    // A directory git no longer lists still holds its name.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for n in rd
            .flatten()
            .filter_map(|d| d.file_name().to_str().and_then(slot_number))
        {
            max = max.max(n);
        }
    }
    free.sort();
    let slot = match free.into_iter().next() {
        Some((_, _, path)) => path,
        None => {
            let path = dir.join(format!("{SLOT_PREFIX}{}", max + 1));
            git.run_admin(&[
                "worktree",
                "add",
                "-q",
                "--detach",
                "--",
                path_str(&path)?,
                base,
            ])
            .map_err(git_err)?;
            path
        }
    };
    let sg = Git::new(&slot);
    sg.run(&["clean", "-fdq"]).map_err(git_err)?;
    if branch_sha(git, branch)?.is_some() {
        sg.run(&["switch", "-q", branch]).map_err(git_err)?;
    } else {
        sg.run(&["switch", "-q", "-C", branch, base])
            .map_err(git_err)?;
    }
    Ok(StartedWorktree {
        path: slot,
        branch: branch.to_owned(),
        created: true,
    })
}

/// Returns the slot at `slot` to the pool: detached at its current commit, untracked files
/// cleaned (ignored ones such as `target/` kept). Then deletes `branch` when given, as removing a
/// landed task's worktree does. The caller checks the slot is clean first.
pub fn release(git: &Git, main: &Path, slot: &Path, branch: Option<&str>) -> Result<()> {
    let _lock = lock_pool(&main.join(WORKTREES_DIR))?;
    let sg = Git::new(slot);
    sg.run(&["switch", "-q", "--detach"]).map_err(git_err)?;
    sg.run(&["clean", "-fdq"]).map_err(git_err)?;
    if let Some(b) = branch {
        validate_rev(b).map_err(git_err)?;
        git.run(&["branch", "-D", "-q", "--", b]).map_err(git_err)?;
    }
    Ok(())
}

/// A base-check or batch slot, held until dropped.
#[derive(Debug)]
pub struct BaseSlot {
    pub path: PathBuf,
    _lock: Held,
}

/// [`BASE_SLOT`] detached at `t0` with untracked files cleaned, for a base check. `None` when
/// another base check holds it or a git step fails: the caller falls back to a scratch worktree.
pub fn base_slot(git: &Git, main: &Path, t0: &str) -> Option<BaseSlot> {
    fixed_slot(git, main, BASE_SLOT, BASE_LOCK, t0)
}

/// [`BATCH_SLOT`] detached at `t0` with untracked files cleaned, for a batch's integration
/// branch. `None` when another batch holds it or a git step fails.
pub fn batch_slot(git: &Git, main: &Path, t0: &str) -> Option<BaseSlot> {
    fixed_slot(git, main, BATCH_SLOT, BATCH_LOCK, t0)
}

/// [`GOALS_SLOT`] detached at `rev` with untracked files cleaned. `None` when it is in use or a
/// git step fails.
pub fn goals_slot(git: &Git, main: &Path, rev: &str) -> Option<BaseSlot> {
    fixed_slot(git, main, GOALS_SLOT, GOALS_LOCK, rev)
}

/// Removes [`GOALS_SLOT`], build output included, unless it is in use.
pub(crate) fn drop_goals_slot(git: &Git, main: &Path) {
    let dir = main.join(WORKTREES_DIR);
    let slot = dir.join(GOALS_SLOT);
    if !slot.exists() {
        return;
    }
    let Ok(file) = open_lock(&dir.join(GOALS_LOCK)) else {
        return;
    };
    if FileExt::try_lock_exclusive(&file).unwrap_or(false) {
        let _lock = Held(file);
        let _ = worktree::remove(git, &slot, true);
    }
}

/// The persistent slot `name` (guarded by the lock file `lock_name`) detached at `rev`.
fn fixed_slot(git: &Git, main: &Path, name: &str, lock_name: &str, rev: &str) -> Option<BaseSlot> {
    validate_rev(rev).ok()?;
    let dir = main.join(WORKTREES_DIR);
    // The lock file must not make the checkout look changed.
    ensure_excluded(git, &[WORKTREES_EXCLUDE.to_owned()]).ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    let file = open_lock(&dir.join(lock_name)).ok()?;
    if !FileExt::try_lock_exclusive(&file).ok()? {
        return None;
    }
    let lock = Held(file);
    let want = dir.join(name);
    let listed = worktree::list(git).ok()?;
    let entry = listed
        .iter()
        .skip(1)
        .find(|e| e.path.file_name() == want.file_name() && is_slot(main, &e.path));
    let path = match entry {
        Some(e) if !e.prunable && e.path.is_dir() => {
            let sg = Git::new(&e.path);
            sg.run(&["checkout", "-f", "-q", "--detach", rev]).ok()?;
            sg.run(&["clean", "-fdq"]).ok()?;
            e.path.clone()
        }
        _ => {
            // An unlisted leftover directory is not ours to reuse or delete.
            if want.exists() {
                return None;
            }
            if entry.is_some() {
                git.run_admin(&["worktree", "prune"]).ok()?;
            }
            git.run_admin(&[
                "worktree",
                "add",
                "-q",
                "--detach",
                "--",
                want.to_str()?,
                rev,
            ])
            .ok()?;
            want
        }
    };
    Some(BaseSlot { path, _lock: lock })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_names() {
        assert_eq!(slot_number("pool-1"), Some(1));
        assert_eq!(slot_number("pool-12"), Some(12));
        assert_eq!(slot_number("pool-0"), None);
        assert_eq!(slot_number("pool-"), None);
        assert_eq!(slot_number("pool-base"), None);
        assert_eq!(slot_number("pool-1a"), None);
        assert_eq!(slot_number("task-a"), None);
    }

    #[test]
    fn is_slot_by_path() {
        let main = Path::new("/repo");
        let wt = main.join(WORKTREES_DIR);
        assert!(is_slot(main, &wt.join("pool-3")));
        assert!(is_slot(main, &wt.join("pool-base")));
        assert!(is_slot(main, &wt.join("pool-batch")));
        assert!(is_slot(main, &wt.join("pool-goals")));
        assert!(!is_slot(main, &wt.join("a")));
        assert!(!is_slot(main, &wt.join(".base-abc")));
        assert!(!is_slot(main, &main.join("pool-3")));
        assert!(!is_slot(Path::new("/other"), &wt.join("pool-3")));
    }
}
