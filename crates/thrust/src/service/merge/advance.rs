//! Step 7 of the queue (spec §5): move the target to the gated SHA with compare-and-swap.
//! Checked out in a worktree W: W must be clean and at `t0`, then `merge --ff-only` in W.
//! Checked out nowhere: `update-ref` with the old value, which fails if the ref moved.

use std::path::PathBuf;

use thrust_git::{Git, GitError, worktree};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advanced {
    /// Fast-forwarded in the worktree that has the target checked out.
    FastForwarded(PathBuf),
    UpdatedRef,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvanceError {
    /// The target moved since `t0`: rebase and gate again.
    Moved,
    /// The target is checked out in a worktree with changes: never touched.
    TargetDirty(PathBuf),
    /// The worktree that has the target checked out is not at `t0`.
    TargetMovedInWorktree,
    /// Anything else git refused.
    Git(String),
}

impl std::fmt::Display for AdvanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdvanceError::Moved => f.write_str("the target moved"),
            AdvanceError::TargetDirty(w) => {
                write!(
                    f,
                    "the target is checked out at {} with changes (dirty)",
                    w.display()
                )
            }
            AdvanceError::TargetMovedInWorktree => {
                f.write_str("the target moved in the worktree that has it checked out")
            }
            AdvanceError::Git(e) => write!(f, "git: {e}"),
        }
    }
}

fn gerr(e: GitError) -> AdvanceError {
    AdvanceError::Git(e.to_string())
}

/// Moves `refs/heads/<target>` from `t0` to `gate_sha` (a descendant of `t0`).
pub fn advance(
    repo: &Git,
    target: &str,
    t0: &str,
    gate_sha: &str,
) -> Result<Advanced, AdvanceError> {
    let short = target.strip_prefix("refs/heads/").unwrap_or(target);
    let full = format!("refs/heads/{short}");
    let head_of = |g: &Git| -> Result<String, AdvanceError> {
        Ok(g.run(&["rev-parse", "HEAD"])
            .map_err(gerr)?
            .text()
            .trim()
            .to_owned())
    };
    match worktree::checked_out_at(repo, short).map_err(gerr)? {
        Some(w) => {
            if worktree::is_dirty(&w).map_err(gerr)? {
                return Err(AdvanceError::TargetDirty(w));
            }
            let wg = Git::new(&w);
            if head_of(&wg)? != t0 {
                return Err(AdvanceError::TargetMovedInWorktree);
            }
            if let Err(e) = wg.run(&["merge", "--ff-only", "-q", gate_sha]) {
                // Lost a race with the person: their commit or edit wins.
                if head_of(&wg)? != t0 {
                    return Err(AdvanceError::TargetMovedInWorktree);
                }
                if worktree::is_dirty(&w).map_err(gerr)? {
                    return Err(AdvanceError::TargetDirty(w));
                }
                return Err(gerr(e));
            }
            Ok(Advanced::FastForwarded(w))
        }
        None => match repo.run(&["update-ref", "-m", "thrust: merge", &full, gate_sha, t0]) {
            Ok(_) => Ok(Advanced::UpdatedRef),
            Err(e) => {
                let now = repo
                    .run(&["rev-parse", "--verify", "-q", &full])
                    .map(|o| o.text().trim().to_owned())
                    .unwrap_or_default();
                if now != t0 {
                    Err(AdvanceError::Moved)
                } else {
                    Err(gerr(e))
                }
            }
        },
    }
}
