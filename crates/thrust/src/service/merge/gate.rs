//! Step 5 of the queue (spec §5): the board's verify argv in the task worktree, the same
//! executor as `task verify`. Red is rerun once (green then is flaky), and red twice is checked
//! at the target's tip in a scratch detached worktree to tell owned red from base red. Exit 124,
//! 127 or 128 means the check could not run: an environment failure, held for a person.

use std::collections::HashMap;
use std::path::Path;

use serde_json::json;
use thrust_git::{Git, worktree};

use super::{MergeItem, WORKTREES_DIR, commit_of, git_err, main_worktree};
use crate::proc::{EXIT_SIGNAL, EXIT_SPAWN, EXIT_TIMEOUT, RunResult};
use crate::service::{Result, Service, VERIFY_OUTPUT_TAIL};

/// The session name the merge runner writes evidence and messages as.
pub const RUNNER_SESSION: &str = "thrust-merge";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOutcome {
    /// Verify passed at `sha`; `flaky` when only the rerun did.
    Green { sha: String, flaky: bool },
    /// Red twice here, green at the target: the task's own failure.
    OwnedRed { tail: String },
    /// Red at the target too: nobody can merge until the base is fixed.
    BaseRed,
    /// The check could not run (timeout, missing program, signal).
    Env { exit: i32 },
}

/// What the gate needs from the runner.
pub struct GateCx<'a, 'v> {
    pub svc: &'a Service<'a>,
    pub argv: &'a [String],
    pub worktree: &'a Path,
    /// The repo, for the scratch worktree.
    pub repo: &'a Git,
    /// The target's SHA this gate runs against.
    pub t0: &'a str,
    pub verify: &'a mut (dyn FnMut(&[String], &Path) -> RunResult + 'v),
    /// Base results per target SHA, for this drain.
    pub base_cache: &'a mut HashMap<String, bool>,
}

pub(crate) fn is_env_failure(exit: i32) -> bool {
    matches!(exit, EXIT_TIMEOUT | EXIT_SPAWN | EXIT_SIGNAL)
}

/// The last `n` characters of `s`.
pub(crate) fn tail_chars(s: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    match s.char_indices().rev().nth(n - 1) {
        Some((i, _)) => &s[i..],
        None => s,
    }
}

pub fn run(cx: &mut GateCx<'_, '_>, item: &MergeItem) -> Result<GateOutcome> {
    let wt_git = Git::new(cx.worktree);
    // The SHA that is tested is the SHA that may land.
    let sha = commit_of(&wt_git, "HEAD")?;
    let first = run_one(cx, item, cx.worktree, &sha, 1)?;
    if first.exit == 0 {
        return Ok(GateOutcome::Green { sha, flaky: false });
    }
    if is_env_failure(first.exit) {
        return Ok(GateOutcome::Env { exit: first.exit });
    }
    let second = run_one(cx, item, cx.worktree, &sha, 2)?;
    if second.exit == 0 {
        cx.svc.tx(|tx| {
            Service::write_evidence(
                tx,
                &item.task_id,
                RUNNER_SESSION,
                "merge",
                true,
                &json!({ "flaky": true, "sha": sha, "firstExit": first.exit }),
            )?;
            Ok(())
        })?;
        return Ok(GateOutcome::Green { sha, flaky: true });
    }
    if is_env_failure(second.exit) {
        return Ok(GateOutcome::Env { exit: second.exit });
    }
    let base_green = match cx.base_cache.get(cx.t0) {
        Some(g) => *g,
        None => {
            let exit = run_at_base(cx, item)?;
            if is_env_failure(exit) {
                // A check that cannot run keeps the failure: a person looks.
                return Ok(GateOutcome::Env { exit });
            }
            cx.base_cache.insert(cx.t0.to_owned(), exit == 0);
            exit == 0
        }
    };
    if base_green {
        Ok(GateOutcome::OwnedRed {
            tail: tail_chars(&second.output_tail, VERIFY_OUTPUT_TAIL).to_owned(),
        })
    } else {
        Ok(GateOutcome::BaseRed)
    }
}

/// One verify run, recorded as `verify` evidence on the task.
fn run_one(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    cwd: &Path,
    sha: &str,
    run: u32,
) -> Result<RunResult> {
    let r = (cx.verify)(cx.argv, cwd);
    cx.svc.tx(|tx| {
        Service::write_evidence(
            tx,
            &item.task_id,
            RUNNER_SESSION,
            "verify",
            r.exit == 0,
            &json!({
                "argv": cx.argv,
                "exitCode": r.exit,
                "output": tail_chars(&r.output_tail, VERIFY_OUTPUT_TAIL),
                "gate": true,
                "sha": sha,
                "run": run,
            }),
        )?;
        Ok(())
    })?;
    Ok(r)
}

/// Verify at `t0` in a scratch detached worktree, removed afterwards. Returns the exit code.
fn run_at_base(cx: &mut GateCx<'_, '_>, item: &MergeItem) -> Result<i32> {
    let main = main_worktree(cx.repo)?;
    let short: String = cx.t0.chars().take(12).collect();
    let dir = main.join(WORKTREES_DIR).join(format!(".base-{short}"));
    let p = dir.to_string_lossy().into_owned();
    if dir.exists() {
        let _ = worktree::remove(cx.repo, &dir, true);
    }
    let _ = cx.repo.run_admin(&["worktree", "prune"]);
    cx.repo
        .run_admin(&["worktree", "add", "-q", "--detach", "--", &p, cx.t0])
        .map_err(git_err)?;
    let r = run_one(cx, item, &dir, cx.t0, 3);
    let _ = worktree::remove(cx.repo, &dir, true);
    Ok(r?.exit)
}
