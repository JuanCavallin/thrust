//! Runs a step at another commit than the one a gate checks.

use super::*;

/// `f` run at `t0`: in the pool's persistent base slot when the pool is on and the slot is free,
/// else in a scratch detached worktree, removed afterwards. Returns its result and where it ran.
pub(super) fn at_base<T>(
    cx: &mut GateCx<'_, '_>,
    f: impl FnOnce(&mut GateCx<'_, '_>, &Path) -> Result<T>,
) -> Result<(T, PathBuf)> {
    let (repo, t0) = (cx.repo, cx.t0);
    at_commit(repo, t0, Slot::Base, |dir| f(cx, dir))
}

/// Which persistent pool slot a run at a commit prefers.
#[derive(Clone, Copy)]
pub(crate) enum Slot {
    /// The base check's.
    Base,
    /// A batch's integration branch.
    Batch,
    /// A checkup's look at the target ([`super::checkup`]): never a pool slot, which the
    /// gate may want meanwhile.
    Checkup,
    /// The checks of request goals: always the pool's checkout for them, so a build stays warm.
    Goals,
}

/// `f` run in a detached worktree at `rev`: the pool's persistent slot when the pool is on and
/// the slot is free, else a scratch worktree under `.thrust/worktrees`, removed afterwards.
/// Returns its result and where it ran. A slot keeps its build output, so the next run starts
/// warm; a scratch worktree builds from nothing.
pub(crate) fn at_commit<T>(
    repo: &Git,
    rev: &str,
    slot: Slot,
    f: impl FnOnce(&Path) -> Result<T>,
) -> Result<(T, PathBuf)> {
    let main = main_worktree(repo)?;
    if matches!(slot, Slot::Goals) || pool::enabled(&main) {
        let held = match slot {
            Slot::Base => pool::base_slot(repo, &main, rev),
            Slot::Batch => pool::batch_slot(repo, &main, rev),
            Slot::Goals => pool::goals_slot(repo, &main, rev),
            Slot::Checkup => None,
        };
        if let Some(slot) = held {
            let r = f(&slot.path);
            return Ok((r?, slot.path.clone()));
        }
    }
    let short: String = rev.chars().take(12).collect();
    let prefix = match slot {
        Slot::Base => ".base-",
        Slot::Batch => ".batch-",
        Slot::Checkup => ".checkup-",
        Slot::Goals => ".goals-",
    };
    let dir = main.join(WORKTREES_DIR).join(format!("{prefix}{short}"));
    let p = dir.to_string_lossy().into_owned();
    if dir.exists() {
        let _ = worktree::remove(repo, &dir, true);
    }
    let _ = repo.run_admin(&["worktree", "prune"]);
    repo.run_admin(&["worktree", "add", "-q", "--detach", "--", &p, rev])
        .map_err(git_err)?;
    let r = f(&dir);
    let _ = worktree::remove(repo, &dir, true);
    Ok((r?, dir))
}
