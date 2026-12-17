//! Recovery when `thrust run` starts (spec §10.5). Holding the runner lock proves the previous
//! runner of the board is gone, so its open `run_sessions` rows are interrupted sessions.
//!
//! A session still alive is killed first when it is provably that session (Linux: it leads its
//! own process group and its environment holds `THRUST_SESSION=<id>`; see
//! [`kill_orphan_group`]), then waited for. Any other live pid (a reused one, or a session on a
//! system without that proof) is left alone. For each dead one: the worktree's leftovers become a
//! checkpoint ([`checkpoint`]: a WIP commit on `refs/thrust/checkpoints/<key>/<attempt>`, the
//! worktree reset to its parent), the task goes back to ready without counting an attempt, and
//! the session's `interruptions` is set. A task interrupted more than
//! [`MAX_INTERRUPTIONS`] times (since it was last retried) is blocked instead: something about
//! it keeps killing runners.

use std::path::Path;
use std::time::{Duration, Instant};

use thrust_core::handoff::Handoff;
use thrust_core::state::TaskStatus;
use thrust_git::{Git, snapshot};
use thrust_store::rusqlite::{OptionalExtension, params};

use crate::clock::{Clock, iso};
use crate::proc::{kill_orphan_group, pid_alive};
use crate::service::{Service, Task};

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
    /// Something recovery could not do (the checkpoint failed), for the log.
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
            // Nothing may still write to the worktree when it is checkpointed and reset.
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
        let warning = checkpoint(
            svc,
            &task,
            Path::new(&worktree),
            &sid,
            "interrupted (the runner went away)",
            None,
            true,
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
            Ok(last
                .is_some_and(|(s, to)| s.as_deref() == Some(sid) && to.as_deref() == Some("ready")))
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

/// Characters of raw diff a checkpoint's handoff keeps (the prompt keeps far fewer).
const DIFF_KEEP: usize = 64 * 1024;

/// A saved attempt: the WIP commit and the ref that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub attempt: u32,
    pub ref_name: String,
    pub sha: String,
    /// Why the attempt stopped.
    pub reason: String,
    pub handoff: Handoff,
}

/// `refs/thrust/checkpoints/<key>/<attempt>`.
pub fn checkpoint_ref(key: &str, attempt: u32) -> String {
    format!("refs/thrust/checkpoints/{key}/{attempt}")
}

/// Saves what `worktree` holds beyond HEAD (tracked and untracked files, ignored ones excluded)
/// as a WIP commit on [`checkpoint_ref`], records it in `checkpoints` with its handoff (why it
/// stopped, what changed, the worker's `handoff.md` or `last_text` as notes), pushes it when
/// `publish.remote` is set, and, when `reset`, puts the worktree back at HEAD. `Ok(None)` when
/// there is nothing beyond HEAD (or no worktree); an `Err` is for the log: whatever it says,
/// nothing was reset without being saved first.
pub fn checkpoint(
    svc: &Service<'_>,
    task: &Task,
    worktree: &Path,
    session: &str,
    reason: &str,
    last_text: Option<&str>,
    reset: bool,
) -> Result<Option<Checkpoint>, String> {
    if !worktree.is_dir() {
        return Ok(None);
    }
    let fail =
        |e: thrust_git::GitError| format!("could not checkpoint {}: {e}", worktree.display());
    let git = Git::new(worktree);
    let attempt = next_attempt(svc.store(), &task.id)?;
    let ref_name = checkpoint_ref(&task.key, attempt);
    let message = format!("WIP: {} attempt {attempt} ({reason})", task.key);
    let Some(snap) = snapshot::checkpoint(&git, &message, &ref_name).map_err(fail)? else {
        if reset {
            snapshot::reset_to_head(&git).map_err(fail)?;
        }
        return Ok(None);
    };
    // The worker's own handoff file, read before a reset can clean it away.
    let notes = std::fs::read_to_string(
        worktree
            .join(thrust_core::setup::WORKER_DIR)
            .join("handoff.md"),
    )
    .ok()
    .filter(|t| !t.trim().is_empty())
    .or_else(|| last_text.map(str::to_owned));
    let status = svc
        .get_task(&task.id)
        .ok()
        .flatten()
        .map_or_else(|| task.status.to_string(), |t| t.status.to_string());
    let handoff = handoff_of(&git, &snap, status, reason, attempt, &ref_name, notes);
    let note_json = serde_json::to_string(&handoff).map_err(|e| e.to_string())?;
    let now = iso(Clock::now());
    svc.store()
        .write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO checkpoints
                   (task_id, attempt, ref_name, sha, reason, note_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![task.id, attempt, ref_name, snap.sha, reason, note_json, now],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    crate::service::publish::checkpoint(svc, task, &git, &snap.sha, session);
    if reset {
        snapshot::reset_to_head(&git).map_err(fail)?;
    }
    Ok(Some(Checkpoint {
        attempt,
        ref_name,
        sha: snap.sha,
        reason: reason.to_owned(),
        handoff,
    }))
}

/// The next attempt number for `task_id`'s checkpoints, from 1.
fn next_attempt(store: &thrust_store::Store, task_id: &str) -> Result<u32, String> {
    store
        .read(|c| {
            Ok(c.query_row(
                "SELECT COALESCE(MAX(attempt), 0) + 1 FROM checkpoints WHERE task_id = ?1",
                [task_id],
                |r| r.get::<_, u32>(0),
            )?)
        })
        .map_err(|e| e.to_string())
}

/// What the snapshot changed against its parent, as a handoff. Git failures leave a field
/// empty: the commit is saved either way.
fn handoff_of(
    git: &Git,
    snap: &snapshot::Snapshot,
    status: String,
    reason: &str,
    attempt: u32,
    ref_name: &str,
    notes: Option<String>,
) -> Handoff {
    // An unborn branch: everything against the empty tree.
    let base = snap
        .parent
        .as_deref()
        .unwrap_or("4b825dc642cb6eb9a060e54bf8d69288fbee4904");
    let diff = |extra: &[&str]| -> String {
        let mut args = vec!["diff", "--no-ext-diff", "--no-color"];
        args.extend_from_slice(extra);
        args.extend([base, snap.sha.as_str()]);
        git.run(&args).map(|o| o.text()).unwrap_or_default()
    };
    let changed = diff(&["--name-only"])
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    let mut hunks = diff(&[]);
    if hunks.len() > DIFF_KEEP {
        let mut cut = DIFF_KEEP;
        while !hunks.is_char_boundary(cut) {
            cut -= 1;
        }
        hunks.truncate(cut);
    }
    Handoff {
        status,
        stopped_because: reason.to_owned(),
        attempt,
        changed,
        diff_stat: diff(&["--stat"]),
        hunks,
        pointers: vec![format!("{ref_name} ({})", snap.sha)],
        notes,
        ..Handoff::default()
    }
}

/// `task_id`'s latest checkpoint, if any.
pub fn last_checkpoint(
    store: &thrust_store::Store,
    task_id: &str,
) -> Result<Option<Checkpoint>, String> {
    let row: Option<(u32, String, String, String, String)> = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT attempt, ref_name, sha, reason, note_json FROM checkpoints
                  WHERE task_id = ?1 ORDER BY attempt DESC LIMIT 1",
                [task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?)
        })
        .map_err(|e| e.to_string())?;
    Ok(
        row.map(|(attempt, ref_name, sha, reason, note)| Checkpoint {
            attempt,
            ref_name,
            sha,
            reason,
            handoff: serde_json::from_str(&note).unwrap_or_default(),
        }),
    )
}
