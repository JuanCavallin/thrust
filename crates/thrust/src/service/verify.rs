//! `task verify`: runs the board's verify argv (from the board row, never from the agent's
//! worktree, spec §9.3) and moves the task from the exit code alone. The agent's own claim of
//! success never counts.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use thrust_core::reeval::Trigger;
use thrust_core::state::TaskStatus;

use super::{
    BoardError, Code, Result, Service, StatusOpts, Task, TaskPatch, err, must_board, must_task,
};
use crate::proc::{EnvPolicy, RunResult, RunSpec, run_bounded};

/// Characters of output kept as evidence.
pub const VERIFY_OUTPUT_TAIL: usize = 2000;
/// Bytes of output kept while the command runs.
pub const VERIFY_OUTPUT_CAP: usize = 64 * 1024;
/// The CLI's default `--timeout`.
pub const DEFAULT_VERIFY_TIMEOUT: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, PartialEq)]
pub struct VerifyOutcome {
    /// Exit 0.
    pub ok: bool,
    /// The task after the move: done, or running with a fresh lease.
    pub task: Task,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub exit: i32,
}

fn tail_chars(s: &str, n: usize) -> &str {
    match s.char_indices().rev().nth(n.saturating_sub(1)) {
        Some((i, _)) if n > 0 => &s[i..],
        _ if n == 0 => "",
        _ => s,
    }
}

impl Service<'_> {
    /// Runs the verify command for a task in review, bounded by `timeout`. The cwd is
    /// `cwd_override`, else the worktree `task done` recorded (CONFLICT if it is gone), else
    /// `toplevel` (the caller's checkout).
    pub fn verify(
        &self,
        task_id: &str,
        cwd_override: Option<&Path>,
        toplevel: Option<&Path>,
        timeout: Duration,
    ) -> Result<VerifyOutcome> {
        let outcome = self.verify_with(task_id, cwd_override, toplevel, |argv, cwd| {
            let mut r = run_bounded(RunSpec {
                argv: argv.iter().map(OsString::from).collect(),
                cwd: cwd.to_path_buf(),
                // Plan-limit first: a verify argv may run `claude`, which an inherited
                // ANTHROPIC_API_KEY would bill to an API account. TS inherited everything.
                env: EnvPolicy::StripBilling,
                stdin: None,
                timeout,
                output_cap: VERIFY_OUTPUT_CAP,
            });
            if r.timed_out {
                r.output_tail
                    .push_str(&format!("\ntimed out after {}ms", timeout.as_millis()));
            }
            r
        })?;
        if outcome.ok
            && let Err(e) = super::promote_at(
                self,
                &thrust_git::Git::new(&outcome.cwd),
                &outcome.task.id,
                "HEAD",
            )
        {
            // Memory never changes the verify result.
            crate::hooks::log_error(self.store().path(), "verify", &e.to_string());
        }
        Ok(outcome)
    }

    /// [`Service::verify`] with the command runner given, so a test can stand in for it.
    pub fn verify_with(
        &self,
        task_id: &str,
        cwd_override: Option<&Path>,
        toplevel: Option<&Path>,
        run: impl FnOnce(&[String], &Path) -> RunResult,
    ) -> Result<VerifyOutcome> {
        // One snapshot: the row checked before the run is the row compared after it.
        let (before, argv) = self.read(|c| {
            let t = super::get_task(c, task_id)?;
            let argv = match &t {
                Some(t) => {
                    let b = must_board(c, &t.board_id)?;
                    // Done there means landed: the merge gate runs verify on the rebased branch.
                    if b.mode == super::BoardMode::Worktree {
                        return err(
                            Code::Conflict,
                            "a worktree-mode task is verified by the merge gate (thrust merge run)",
                        );
                    }
                    b.verify_argv()
                }
                None => None,
            };
            Ok((t, argv))
        })?;
        let recorded = before.as_ref().and_then(|t| t.review_worktree.clone());
        let cwd = match (cwd_override, recorded) {
            (Some(dir), _) => dir.to_path_buf(),
            (None, Some(wt)) => {
                // Falling back to another checkout here would verify old code and pass it.
                if !Path::new(&wt).exists() {
                    return err(
                        Code::Conflict,
                        format!(
                            "the worktree recorded by task done is gone: {wt}; pass --cwd <dir>"
                        ),
                    );
                }
                PathBuf::from(wt)
            }
            (None, None) => toplevel
                .map(Path::to_path_buf)
                .ok_or_else(|| BoardError::new(Code::Invalid, "not inside a git repository"))?,
        };
        let before =
            before.ok_or_else(|| BoardError::new(Code::NotFound, format!("no task {task_id}")))?;
        if before.status != TaskStatus::Review {
            return err(
                Code::Conflict,
                format!("task is {}, verify needs review", before.status),
            );
        }
        let argv =
            argv.ok_or_else(|| BoardError::new(Code::Invalid, "board has no verify command"))?;

        // Outside any transaction: the command can take minutes.
        let result = run(&argv, &cwd);
        let ok = result.exit == 0;

        let task = self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            // Someone may have cancelled or re-routed the task while the command ran.
            if t.status != TaskStatus::Review {
                return err(
                    Code::Conflict,
                    format!("task changed to {} during verify", t.status),
                );
            }
            // Back in review, but not the review that was verified: re-claimed (new token) or
            // resubmitted from another worktree or HEAD. The result is about other code.
            if t.claim_token != before.claim_token
                || t.review_worktree != before.review_worktree
                || t.review_head != before.review_head
            {
                return err(
                    Code::Conflict,
                    "task changed during verify: it was resubmitted; verify again",
                );
            }
            Self::write_evidence(
                tx,
                task_id,
                t.claimed_by.as_deref().unwrap_or(""),
                "verify",
                ok,
                &json!({
                    "argv": argv,
                    "exitCode": result.exit,
                    "output": tail_chars(&result.output_tail, VERIFY_OUTPUT_TAIL),
                }),
            )?;
            if ok {
                let done = Self::set_status(
                    tx,
                    &t,
                    TaskStatus::Done,
                    StatusOpts {
                        clear_claim: true,
                        ..Default::default()
                    },
                )?;
                Self::settle(tx, &t.board_id)?;
                Ok(done)
            } else {
                // Back to the claimant with a fresh lease so they can fix and resubmit.
                let lease = self.lease_from(Self::now(tx)?)?;
                Self::set_status(
                    tx,
                    &t,
                    TaskStatus::Running,
                    StatusOpts {
                        patch: TaskPatch {
                            lease_expires_at: Some(Some(lease)),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
            }
        })?;
        // After the verify's own transaction: re-evaluation never changes its outcome, and an
        // error there is a `reeval.error` event.
        let trigger = if ok {
            Trigger::Landed {
                task: task.id.clone(),
            }
        } else {
            Trigger::Red {
                task: task.id.clone(),
            }
        };
        self.reeval_after(&task.board_id, &trigger);
        Ok(VerifyOutcome {
            ok,
            task,
            argv,
            cwd,
            exit: result.exit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::tail_chars;

    #[test]
    fn tail_chars_counts_chars_not_bytes() {
        assert_eq!(tail_chars("abcdef", 3), "def");
        assert_eq!(tail_chars("ab", 3), "ab");
        assert_eq!(tail_chars("ab", 0), "");
        assert_eq!(tail_chars("xxé€", 2), "é€");
    }
}
