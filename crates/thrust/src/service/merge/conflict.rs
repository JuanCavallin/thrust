//! Step 4's conflict path (spec §5): the rebase stopped on conflicts and was aborted. The
//! conflict is staged for a fixer on the same branch: reset to the target, squash-merge the old
//! head, and commit the result with its conflict markers as plain content. Any failing step puts
//! the branch back on the old head.

use std::path::Path;

use thrust_git::Git;

use super::{git_err, run_ident, unmerged_paths};
use crate::service::{BoardError, Code, Result};

/// Stages the conflict in `worktree` and returns the paths the squash merge left conflicted.
/// On any failure the branch is reset to `old_head` and the error returned. `fail_at` names a
/// step to fail on purpose (tests: `stage_commit`).
pub fn stage(
    worktree: &Path,
    target_sha: &str,
    old_head: &str,
    message: &str,
    fail_at: Option<&str>,
) -> Result<Vec<String>> {
    let git = Git::new(worktree);
    let r = (|| -> Result<Vec<String>> {
        git.run(&["reset", "-q", "--hard", target_sha])
            .map_err(git_err)?;
        // Exit 1 with conflicts is the expected case; anything else without them is a failure.
        let merged = git.run(&["merge", "--squash", "--no-commit", old_head]);
        let paths = unmerged_paths(&git);
        if let Err(e) = merged
            && paths.is_empty()
        {
            return Err(git_err(e));
        }
        git.run(&["add", "-A"]).map_err(git_err)?;
        if fail_at == Some("stage_commit") {
            return Err(BoardError::new(
                Code::Unavailable,
                "injected failure at stage_commit",
            ));
        }
        run_ident(
            &git,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                message,
            ],
        )
        .map_err(git_err)?;
        Ok(paths)
    })();
    if r.is_err() {
        let _ = git.run(&["reset", "-q", "--hard", old_head]);
        if let Ok(o) = git.run(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "SQUASH_MSG",
        ]) {
            let _ = std::fs::remove_file(o.text().trim());
        }
    }
    r
}
