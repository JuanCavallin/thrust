//! Step 1 of the queue (spec §5): an item left `running` belongs to a runner that died, since
//! the caller holds the merge lock. Its worktree is put back, then the item either landed (its
//! gated SHA is in the target) or goes back to the queue with one more attempt.

use std::path::Path;

use serde::Serialize;
use tide_git::{Git, worktree};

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
                // A rebase whose state git cannot abort: drop it and put the head back below.
                let _ = git.run(&["rebase", "--quit"]);
            }
            out.aborted_rebase = true;
        }
        // Only touch the branch the item is about, checked out where the task left it.
        if current_branch(wt).as_deref() == Some(it.branch.as_str()) {
            let tip = branch_sha(&git, &it.branch)?;
            let holds_head = match &tip {
                Some(t) => {
                    t == &it.head_sha
                        || worktree::is_ancestor(&git, &it.head_sha, t).unwrap_or(false)
                }
                None => false,
            };
            if !holds_head && git.run(&["reset", "-q", "--hard", &it.head_sha]).is_ok() {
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
        super::runner::record_landed(svc, it, None)?;
        out.landed = true;
    } else {
        svc.tx(|tx| {
            queue::requeue(tx, &it.id, Some("recovered: its runner died"), true)?;
            Ok(())
        })?;
    }
    Ok(out)
}
