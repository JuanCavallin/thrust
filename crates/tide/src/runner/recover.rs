//! Recovery when `tide run` starts (spec §10.5). Holding the runner lock proves the previous
//! runner of the board is gone, so its open `run_sessions` rows are interrupted sessions.
//!
//! For each one whose pid is dead: the worktree's leftovers are stashed
//! (`git stash push -u -m tide-interrupted-<key>`), the task goes back to ready without
//! counting an attempt, and the session's `interruptions` is set. A task interrupted more than
//! [`MAX_INTERRUPTIONS`] times is blocked instead: something about it keeps killing runners.

use std::path::Path;

use tide_core::state::TaskStatus;
use tide_git::Git;
use tide_store::rusqlite::{OptionalExtension, params};

use crate::clock::{Clock, iso};
use crate::proc::pid_alive;
use crate::service::Service;

/// Interruptions a task may have; the next one blocks it.
pub const MAX_INTERRUPTIONS: i64 = 3;

/// What recovery did with one open session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    pub session_id: String,
    pub task_id: String,
    pub action: RecoverAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoverAction {
    /// Back to ready; `interruptions` so far, this one included.
    Requeued { interruptions: i64 },
    /// Blocked after too many interruptions.
    Blocked { interruptions: i64 },
    /// The task had moved on (review, done, someone else's); only the row was closed.
    Closed,
    /// The pid is still alive (a session the dead runner left behind, or a reused pid); left
    /// alone.
    StillAlive { pid: u32 },
}

/// Recovers the open sessions of `board_id`'s earlier runs and closes those runs.
pub fn on_start(svc: &Service<'_>, board_id: &str) -> Result<Vec<Recovered>, String> {
    let store = svc.store();
    let open: Vec<(String, String, Option<i64>, String)> = store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT s.id, s.task_id, s.pid, s.worktree FROM run_sessions s
                   JOIN runs r ON r.id = s.run_id
                  WHERE r.board_id = ?1 AND s.ended_at IS NULL ORDER BY s.started_at, s.id",
            )?;
            let rows = st
                .query_map([board_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (sid, task_id, pid, worktree) in open {
        let pid = pid.and_then(|p| u32::try_from(p).ok());
        if let Some(p) = pid.filter(|&p| p != 0 && p != std::process::id() && pid_alive(p)) {
            out.push(Recovered {
                session_id: sid,
                task_id,
                action: RecoverAction::StillAlive { pid: p },
            });
            continue;
        }
        let task = svc.get_task(&task_id).map_err(|e| e.to_string())?;
        let held = task.as_ref().is_some_and(|t| {
            t.status == TaskStatus::Running && t.claimed_by.as_deref() == Some(&sid)
        });
        let now = iso(Clock::now());
        if !held {
            close_session(store, &sid, &now, "interrupted", 0)?;
            out.push(Recovered {
                session_id: sid,
                task_id,
                action: RecoverAction::Closed,
            });
            continue;
        }
        let task = task.expect("held implies a task");
        stash_reset(
            Path::new(&worktree),
            &format!("tide-interrupted-{}", task.key),
        );
        close_session(store, &sid, &now, "interrupted", 1)?;
        let total = interruptions(store, &task_id)?;
        let action = if total > MAX_INTERRUPTIONS {
            svc.block(&task_id, &format!("interrupted {total} times"))
                .map_err(|e| e.to_string())?;
            RecoverAction::Blocked {
                interruptions: total,
            }
        } else {
            svc.release(&task_id, &sid).map_err(|e| e.to_string())?;
            RecoverAction::Requeued {
                interruptions: total,
            }
        };
        out.push(Recovered {
            session_id: sid,
            task_id,
            action,
        });
    }
    let now = iso(Clock::now());
    store
        .write(|tx| {
            tx.execute(
                "UPDATE runs SET ended_at = ?2 WHERE board_id = ?1 AND ended_at IS NULL",
                params![board_id, now],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn close_session(
    store: &tide_store::Store,
    sid: &str,
    now: &str,
    outcome: &str,
    interruptions: i64,
) -> Result<(), String> {
    store
        .write(|tx| {
            tx.execute(
                "UPDATE run_sessions SET ended_at = ?2, outcome = ?3,
                        interruptions = interruptions + ?4 WHERE id = ?1",
                params![sid, now, outcome, interruptions],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())
}

/// Interruptions recorded for `task_id` over all its sessions.
pub fn interruptions(store: &tide_store::Store, task_id: &str) -> Result<i64, String> {
    sum(store, "interruptions", task_id)
}

/// Plan-limit requeues recorded for `task_id` over all its sessions.
pub fn plan_limit_requeues(store: &tide_store::Store, task_id: &str) -> Result<i64, String> {
    sum(store, "plan_limit_requeues", task_id)
}

fn sum(store: &tide_store::Store, col: &str, task_id: &str) -> Result<i64, String> {
    store
        .read(|c| {
            Ok(c.query_row(
                &format!("SELECT SUM({col}) FROM run_sessions WHERE task_id = ?1"),
                [task_id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .unwrap_or(0))
        })
        .map_err(|e| e.to_string())
}

/// Stashes everything in `worktree` (untracked files too) under `message`, leaving it clean at
/// HEAD. Best effort: a missing worktree or nothing to stash is fine.
pub fn stash_reset(worktree: &Path, message: &str) {
    if !worktree.is_dir() {
        return;
    }
    let git = Git::new(worktree);
    let _ = git.run(&["stash", "push", "-u", "-m", message]);
}
