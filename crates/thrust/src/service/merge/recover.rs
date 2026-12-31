//! Step 1 of the queue (spec §5): an item left `running` belongs to a runner that died, since
//! the caller holds the merge lock. Its worktree is put back, then the item either landed (its
//! gated SHA is in the target) or goes back to the queue with one more attempt.

use std::path::Path;

use serde::Serialize;
use thrust_git::{Git, worktree};

use super::runner::STAGE_SUBJECT;
use super::{MergeItem, branch_sha, current_branch, mid_rebase, queue};
use crate::service::{Result, Service, must_board, must_task};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovered {
    pub item_id: String,
    pub task_id: String,
    /// The worktree was mid-rebase and the rebase was aborted.
    pub aborted_rebase: bool,
    /// The branch no longer held the item's head (a conflict staging cut short) and was reset.
    pub restored_head: bool,
    /// The gated SHA had already reached the target: recorded as landed.
    pub landed: bool,
}

/// Interruptions of one item before it is held.
pub const MAX_ATTEMPTS: i64 = 3;

pub fn recover_running(svc: &Service<'_>, it: &MergeItem) -> Result<Recovered> {
    let (task, board) = svc.read(|c| {
        let t = must_task(c, &it.task_id)?;
        let b = must_board(c, &it.board_id)?;
        Ok((t, b))
    })?;
    let mut out = Recovered {
        item_id: it.id.clone(),
        task_id: it.task_id.clone(),
        aborted_rebase: false,
        restored_head: false,
        landed: false,
    };
    if let Some(wt) = task
        .review_worktree
        .as_deref()
        .map(Path::new)
        .filter(|p| p.is_dir())
    {
        let git = Git::new(wt);
        if mid_rebase(wt) {
            if git.run(&["rebase", "--abort"]).is_err() {
                // A rebase whose state git cannot abort: drop it; step 2 judges the branch.
                let _ = git.run(&["rebase", "--quit"]);
            }
            out.aborted_rebase = true;
        }
        // Only thrust's own cut-short conflict staging is undone: a clean tree whose HEAD is
        // the staging commit and no longer holds the item's head. A worker's rewrite or edits
        // are never reset; step 2 then marks the item stale.
        if current_branch(wt).as_deref() == Some(it.branch.as_str())
            && !worktree::is_dirty(wt).unwrap_or(true)
        {
            let tip = branch_sha(&git, &it.branch)?;
            let holds_head = match &tip {
                Some(t) => {
                    t == &it.head_sha
                        || worktree::is_ancestor(&git, &it.head_sha, t).unwrap_or(false)
                }
                None => false,
            };
            let staged = git
                .run(&["log", "-1", "--format=%s", "HEAD"])
                .map(|o| o.text().trim().starts_with(STAGE_SUBJECT))
                .unwrap_or(false);
            if !holds_head && staged && git.run(&["reset", "-q", "--hard", &it.head_sha]).is_ok() {
                out.restored_head = true;
            }
        }
    }
    let repo = Git::new(&board.repo_root);
    let landed = match (&it.gate_sha, &board.target_ref) {
        (Some(gate), Some(target)) => match branch_sha(&repo, target)? {
            Some(t) => worktree::is_ancestor(&repo, gate, &t).unwrap_or(false),
            None => false,
        },
        _ => false,
    };
    if landed {
        let after = super::runner::record_landed(svc, it, None)?;
        super::runner::promote_landed(svc, &repo, &after);
        crate::service::landings::after_item(svc, &board.repo_root);
        if let Some(sha) = after.gate_sha.as_deref()
            && !svc.keeps_local(&board.id)
        {
            let home = crate::service::grant::default_dir();
            crate::service::integration::after_landing(svc, &home, &board.repo_root, sha);
        }
        out.landed = true;
    } else if it.attempt >= MAX_ATTEMPTS {
        // Something kills the runner on this item every time: a person looks.
        let why = format!(
            "interrupted {} times; thrust merge approve {} to try again",
            it.attempt, it.task_id
        );
        svc.tx(|tx| {
            queue::hold_in(tx, &it.id, queue::HOLD_MECHANICAL, &why)?;
            Ok(())
        })?;
    } else {
        svc.tx(|tx| {
            queue::requeue(tx, &it.id, Some("recovered: its runner died"), true)?;
            Ok(())
        })?;
    }
    Ok(out)
}
