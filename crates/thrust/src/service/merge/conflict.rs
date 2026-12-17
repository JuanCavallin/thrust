//! Step 4's conflict path (spec §5): the rebase stopped on conflicts and was aborted. The
//! conflict is staged for a fixer on the same branch: reset to the target, squash-merge the old
//! head, and commit the result with its conflict markers as plain content. Any failing step puts
//! the branch back on the old head.
//!
//! Before that commit, what a tool can settle is settled: a conflicted `Cargo.lock` is
//! regenerated from the merged manifest (`cargo generate-lockfile`), and when `mergiraf` is on
//! PATH it solves the other text conflicts. A file counts as resolved only when a tool ran on it
//! and no conflict markers remain; whatever is left goes to the fixer as before.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use thrust_git::Git;

use super::{git_err, run_ident, unmerged_paths};
use crate::proc::{EnvPolicy, RunSpec, resolve_binary, run_bounded};
use crate::service::{BoardError, Code, Result};

/// The longest a regeneration or a solve may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(120);

/// What staging left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Staged {
    /// Paths still in conflict: committed with their markers for a fixer.
    pub remaining: Vec<String>,
    /// Paths a tool resolved.
    pub resolved: Vec<String>,
}

/// Stages the conflict in `worktree`, resolves what tools can, and commits: with `message` when
/// conflicts remain (markers as plain content), with `resolved_message` when none do. On any
/// failure the branch is reset to `old_head` and the error returned. `fail_at` names a step to
/// fail on purpose (tests: `stage_commit`).
pub fn stage(
    worktree: &Path,
    target_sha: &str,
    old_head: &str,
    message: &str,
    resolved_message: &str,
    fail_at: Option<&str>,
) -> Result<Staged> {
    let git = Git::new(worktree);
    let r = (|| -> Result<Staged> {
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
        let staged = resolve(worktree, paths);
        git.run(&["add", "-A"]).map_err(git_err)?;
        if fail_at == Some("stage_commit") {
            return Err(BoardError::new(
                Code::Unavailable,
                "injected failure at stage_commit",
            ));
        }
        let subject = if staged.remaining.is_empty() {
            resolved_message
        } else {
            message
        };
        run_ident(
            &git,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                subject,
            ],
        )
        .map_err(git_err)?;
        Ok(staged)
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

/// Runs the tools over the conflicted `paths` of the squash merge in `worktree`.
fn resolve(worktree: &Path, paths: Vec<String>) -> Staged {
    let mergiraf = std::env::var_os("PATH").and_then(|p| resolve_binary("mergiraf", &p));
    // A lockfile is regenerated from the merged manifests, so none of them may still conflict.
    let manifests_clean = !paths
        .iter()
        .any(|p| p.ends_with("Cargo.toml") && has_markers(&worktree.join(p)));
    let mut out = Staged::default();
    for p in paths {
        let file = worktree.join(&p);
        let name = p.rsplit('/').next().unwrap_or(&p);
        let ran = if name == "Cargo.lock" {
            manifests_clean && regenerate(worktree, &p)
        } else if let Some(m) = &mergiraf {
            run(
                worktree,
                vec![m.clone().into_os_string(), "solve".into(), p.clone().into()],
            )
        } else {
            false
        };
        if ran && file.is_file() && !has_markers(&file) {
            out.resolved.push(p);
        } else {
            out.remaining.push(p);
        }
    }
    out
}

/// Replaces the conflicted lockfile `rel` with one generated from the merged manifest beside it.
/// Offline: a merge never reaches the network.
fn regenerate(worktree: &Path, rel: &str) -> bool {
    let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
    let manifest = if dir.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        format!("{dir}/Cargo.toml")
    };
    if !worktree.join(&manifest).is_file() {
        return false;
    }
    let _ = std::fs::remove_file(worktree.join(rel));
    run(
        worktree,
        [
            "cargo",
            "generate-lockfile",
            "--offline",
            "--manifest-path",
            &manifest,
        ]
        .map(OsString::from)
        .to_vec(),
    )
}

fn run(cwd: &Path, argv: Vec<OsString>) -> bool {
    run_bounded(RunSpec {
        argv,
        cwd: cwd.to_path_buf(),
        env: EnvPolicy::StripBilling,
        stdin: None,
        timeout: TOOL_TIMEOUT,
        output_cap: 4096,
    })
    .exit
        == 0
}

/// Whether the file at `path` still holds a conflict: an opening marker followed by a closing one.
pub fn has_markers(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut open = false;
    for line in text.lines() {
        if line.starts_with("<<<<<<<") {
            open = true;
        } else if open && line.starts_with(">>>>>>>") {
            return true;
        }
    }
    false
}
