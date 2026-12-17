//! Verify prefetch: while the queue merges one item, the item queued right behind it is verified
//! ahead of time, on a thread, on the tree it will have after both land: the target, then the
//! current item's commits, then its own, as the two per-item rebases will make it. A green result
//! goes into `verify_cache` under that tree's key before the next item's own gate runs, so the
//! gate finds it there. Spec §5 is unchanged: every item is still validated, rebased, gated and
//! landed alone and in order, and the cache only answers for the exact tree it verified. Any
//! difference (the target moved, a leftover commit, a person's edit) is another tree, so the
//! gate misses the cache and verifies as always. A red prefetch is dropped: the item's own gate
//! reruns it, so a failure is still found and attributed per item.
//!
//! Skipped, never an error: for a `cargo` verify (a parallel build wants its own target dir and
//! memory), without a free build slot, when either worktree has uncommitted changes, or when a
//! commit does not apply cleanly.

use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use thrust_git::{Git, worktree};

use super::gate::{CacheKey, remember, worktree_key};
use super::runner::real_verify;
use super::slots::{self, Priority};
use super::{WORKTREES_DIR, main_worktree, run_ident};
use crate::service::{DEFAULT_VERIFY_TIMEOUT, Result, Service};

/// A prefetch running for the queued item `item_id`.
pub struct Pending {
    pub item_id: String,
    handle: JoinHandle<Option<Verified>>,
}

/// What one prefetch verified.
struct Verified {
    key: CacheKey,
    ok: bool,
    ms: u64,
}

/// One queued item as the prefetch needs it: its worktree and its branch.
pub struct Side {
    pub worktree: PathBuf,
    pub branch: String,
}

/// Starts verifying `next`'s tree as it will be once `cur` and then `next` land on `t0`. `None`
/// when the verify is a cargo build (see the module doc) or there is no main worktree.
pub fn start(
    repo: &Git,
    db: &Path,
    argv: &[String],
    t0: &str,
    cur: Side,
    next: Side,
    next_item: &str,
) -> Option<Pending> {
    if argv.first().is_none_or(|p| p == "cargo") {
        return None;
    }
    let main = main_worktree(repo).ok()?;
    let short: String = next_item.chars().take(12).collect();
    let dir = main.join(WORKTREES_DIR).join(format!(".prefetch-{short}"));
    let (repo, slots_dir) = (repo.clone(), slots::dir(db));
    let (argv, t0) = (argv.to_vec(), t0.to_owned());
    let handle = thread::spawn(move || {
        // A free slot now or no prefetch: it never makes a gate or a worker wait.
        let _slot = slots::try_acquire(&slots_dir, slots::count(), Priority::Other)
            .ok()
            .flatten()?;
        let out = verify_ahead(&repo, &dir, &argv, &t0, &[cur, next]);
        let _ = worktree::remove(&repo, &dir, true);
        out
    });
    Some(Pending {
        item_id: next_item.to_owned(),
        handle,
    })
}

/// Waits for `p` and drops its result: the item it was for is not the one merging next.
pub fn abandon(p: Pending) {
    let _ = p.handle.join();
}

/// Waits for `p` and keeps a green result in `verify_cache` for `repo_key`.
pub fn finish(svc: &Service<'_>, repo_key: &str, p: Pending) -> Result<()> {
    if let Ok(Some(v)) = p.handle.join()
        && v.ok
    {
        remember(svc, repo_key, &v.key, true, v.ms)?;
    }
    Ok(())
}

/// The scratch worktree at `t0` with each side's commits on top (`t0..branch`, as a rebase onto
/// `t0` replays them), then the verify there.
fn verify_ahead(
    repo: &Git,
    dir: &Path,
    argv: &[String],
    t0: &str,
    sides: &[Side],
) -> Option<Verified> {
    for s in sides {
        if worktree::is_dirty(&s.worktree).unwrap_or(true) {
            return None;
        }
    }
    if dir.exists() {
        let _ = worktree::remove(repo, dir, true);
    }
    let p = dir.to_str()?;
    repo.run_admin(&["worktree", "add", "-q", "--detach", "--", p, t0])
        .ok()?;
    let sg = Git::new(dir);
    for s in sides {
        let range = format!("{t0}..refs/heads/{}", s.branch);
        if run_ident(&sg, &["cherry-pick", "--no-rerere-autoupdate", &range]).is_err() {
            let _ = sg.run(&["cherry-pick", "--abort"]);
            return None;
        }
    }
    let key = worktree_key(&sg, dir, argv)?;
    let started = Instant::now();
    let r = real_verify(argv, dir, DEFAULT_VERIFY_TIMEOUT);
    Some(Verified {
        key,
        ok: r.exit == 0,
        ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}
