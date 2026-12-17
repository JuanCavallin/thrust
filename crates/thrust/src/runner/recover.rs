//! Recovery when `thrust run` starts (spec §10.5). Holding the runner lock proves the previous
//! runner of the board is gone, so its open `run_sessions` rows are interrupted sessions.
//!
//! A session still alive is killed first when it is provably that session (Linux: it leads its
//! own process group and its environment holds `THRUST_SESSION=<id>`; see
//! [`kill_orphan_group`]), then waited for. Any other live pid (a reused one, or a session on a
//! system without that proof) is left alone. For each dead one: the worktree's leftovers are stashed
//! (`git stash push -u -m thrust-interrupted-<key>`), the task goes back to ready without
//! counting an attempt, and the session's `interruptions` is set. A task interrupted more than
//! [`MAX_INTERRUPTIONS`] times (since it was last retried) is blocked instead: something about
//! it keeps killing runners.

use std::path::Path;
use std::time::{Duration, Instant};

use thrust_core::state::TaskStatus;
use thrust_git::Git;
use thrust_store::rusqlite::{OptionalExtension, params};

use crate::clock::{Clock, iso};
use crate::proc::{kill_orphan_group, pid_alive};
use crate::service::Service;

/// Interruptions a task may have; the next one blocks it.
pub const MAX_INTERRUPTIONS: i64 = 3;
/// How long recovery waits for a killed orphan session to be gone.
const ORPHAN_KILL_WAIT: Duration = Duration::from_secs(5);

/// What recovery did with one open session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    pub session_id: String,
    pub task_id: String,
    pub action: RecoverAction,
    /// Something recovery could not do (the stash failed), for the log.
    pub warning: Option<String>,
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
        let live = pid.filter(|&p| p != 0 && p != std::process::id() && pid_alive(p));
        if let Some(p) = live
            && kill_orphan_group(p, &sid)
        {
            // Nothing may still write to the worktree when it is stash-reset.
            let deadline = Instant::now() + ORPHAN_KILL_WAIT;
            while pid_alive(p) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        } else if let Some(p) = live {
            out.push(Recovered {
                session_id: sid,
                task_id,
                action: RecoverAction::StillAlive { pid: p },
                warning: None,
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
                warning: None,
            });
            continue;
        }
        let task = task.expect("held implies a task");
        let warning = stash_reset(
            Path::new(&worktree),
            &format!("thrust-interrupted-{}", task.key),
        )
        .err();
        // The task first, then the row: a crash in between leaves an open row on a task that
        // moved on, which the next start only closes; the other order would strand the task.
        let total = interruptions(store, &task_id)? + 1;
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
        close_session(store, &sid, &now, "interrupted", 1)?;
        out.push(Recovered {
            session_id: sid,
            task_id,
            action,
            warning,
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
    store: &thrust_store::Store,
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

/// Interruptions recorded for `task_id` over its sessions since it was last retried.
pub fn interruptions(store: &thrust_store::Store, task_id: &str) -> Result<i64, String> {
    sum(store, "interruptions", task_id)
}

/// Plan-limit requeues recorded for `task_id` over its sessions since it was last retried.
pub fn plan_limit_requeues(store: &thrust_store::Store, task_id: &str) -> Result<i64, String> {
    sum(store, "plan_limit_requeues", task_id)
}

/// Sessions of `task_id` since it was last retried that ended with `outcome`.
pub fn outcomes(store: &thrust_store::Store, task_id: &str, outcome: &str) -> Result<i64, String> {
    store
        .read(|c| {
            Ok(c.query_row(
                &format!(
                    "SELECT COUNT(*) FROM run_sessions
                      WHERE task_id = ?1 AND outcome = ?2 AND {SINCE_RETRY}"
                ),
                params![task_id, outcome],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .map_err(|e| e.to_string())
}

/// Whether session `sid` itself put `task_id` back to ready: its last status change is that
/// session's release (a headless session's `SessionEnd` hook releases what it still holds).
pub fn released_by(store: &thrust_store::Store, task_id: &str, sid: &str) -> Result<bool, String> {
    store
        .read(|c| {
            let last: Option<(Option<String>, Option<String>)> = c
                .query_row(
                    "SELECT session_id, json_extract(data_json, '$.to') FROM events
                      WHERE task_id = ?1 AND type = 'task.status' ORDER BY seq DESC LIMIT 1",
                    [task_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(last.is_some_and(|(s, to)| {
                s.as_deref() == Some(sid) && to.as_deref() == Some("ready")
            }))
        })
        .map_err(|e| e.to_string())
}

/// A retry (`task retry`: blocked, failed or cancelled back to ready) is a person's fresh start,
/// so only sessions started since the last one count.
const SINCE_RETRY: &str = "started_at >=
    COALESCE((SELECT MAX(at) FROM events WHERE task_id = ?1
                AND type = 'task.status'
                AND json_extract(data_json, '$.to') = 'ready'
                AND json_extract(data_json, '$.from') IN ('blocked', 'failed', 'cancelled')), '')";

fn sum(store: &thrust_store::Store, col: &str, task_id: &str) -> Result<i64, String> {
    store
        .read(|c| {
            Ok(c.query_row(
                &format!(
                    "SELECT SUM({col}) FROM run_sessions WHERE task_id = ?1 AND {SINCE_RETRY}"
                ),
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
/// HEAD. A missing worktree or nothing to stash is fine; a failing stash is the `Err` to log.
pub fn stash_reset(worktree: &Path, message: &str) -> Result<(), String> {
    if !worktree.is_dir() {
        return Ok(());
    }
    let git = Git::new(worktree);
    git.run(&["stash", "push", "-u", "-m", message])
        .map(|_| ())
        .map_err(|e| format!("could not stash {}: {e}", worktree.display()))
}
