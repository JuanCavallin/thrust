//! What a model call of an unattended run is told about the board.

use serde_json::{Value, json};
use thrust_core::state::TaskStatus;
use thrust_store::Conn;
use thrust_store::rusqlite::OptionalExtension;

use super::findings::{self, FindingState};
use super::goals;
use super::stuck::unfinished;
use super::upkeep::{Need, needs, repairs};
use crate::service::merge::queue::fix_for;
use crate::service::unblock::waits_outside;
use crate::service::{Result, Task, list_tasks};

/// How long a finding's patch may be for the planner to read it.
const PATCH: usize = 8 * 1024;

/// Finished tasks and landings the planner is shown.
const RECENT: usize = 60;
/// Characters of a task's note or reason.
const MAX_TEXT: usize = 3000;

/// A task that goes nowhere until the planner answers.
pub(crate) struct StuckTask {
    pub task: Task,
    pub why: String,
}

fn end(s: &str) -> &str {
    crate::service::merge::gate::tail_chars(s, MAX_TEXT)
}

/// The stuck tasks of `board`: blocked or failed ones, and ones whose merge only the planner can
/// send on. A block that waits for a decision, another board, a time or memory is not one: it
/// ends by itself.
pub(crate) fn stuck(c: &Conn, board: &str) -> Result<Vec<StuckTask>> {
    let held = needs(c, board)?;
    let mut out = Vec::new();
    let tasks = list_tasks(c, board)?;
    for t in tasks.clone() {
        let mut why = match t.status {
            TaskStatus::Blocked => {
                let cond: Option<String> = c
                    .query_row(
                        "SELECT unblock_when FROM tasks WHERE id = ?1",
                        [&t.id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                if cond.as_deref().is_some_and(waits_outside) {
                    continue;
                }
                let why = t.reason.as_deref().unwrap_or("blocked, no reason given");
                match cond {
                    Some(c) => format!("{} (waits until: {c})", end(why)),
                    None => end(why).to_owned(),
                }
            }
            // Its fix is the task that goes on, or that is stuck.
            TaskStatus::Failed if fix_for(&tasks, &t).is_some_and(unfinished) => continue,
            TaskStatus::Failed => end(t.reason.as_deref().unwrap_or("failed")).to_owned(),
            TaskStatus::Review => {
                let Some((it, _)) = held
                    .iter()
                    .find(|(it, need)| it.task_id == t.id && *need == Need::Planner)
                else {
                    continue;
                };
                end(it.reason.as_deref().unwrap_or("its merge is held")).to_owned()
            }
            _ => continue,
        };
        if repairs(&tasks, &t).is_some() {
            why.push_str(
                " (this task repairs the target branch, whose own check fails: no other work \
                 merges until it, or what replaces it, has)",
            );
        }
        out.push(StuckTask { task: t, why });
    }
    Ok(out)
}

/// The newest review of a held change of `task`, as text.
fn last_review(c: &Conn, task: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT verdict || ': ' || reason FROM hold_reviews WHERE task_id = ?1
         ORDER BY id DESC LIMIT 1",
        [task],
        |r| r.get(0),
    )
    .optional()?)
}

/// The board as the planner is shown it.
pub(super) fn for_planner(c: &Conn, board: &str) -> Result<Value> {
    let tasks = list_tasks(c, board)?;
    let key = |id: &String| {
        tasks
            .iter()
            .find(|t| t.id == *id)
            .map_or_else(|| id.clone(), |t| t.key.clone())
    };
    let stuck = stuck(c, board)?;
    let mut stuck_rows = Vec::new();
    for s in &stuck {
        stuck_rows.push(json!({
            "task": s.task.key, "status": s.task.status.as_str(), "why": s.why,
            "branch": s.task.review_branch, "acceptance": s.task.acceptance,
            "review": last_review(c, &s.task.id)?.as_deref().map(end),
            "note": s.task.note.as_deref().map(end),
        }));
    }
    let open: Vec<Value> = tasks
        .iter()
        .filter(|t| super::stuck::unfinished(t))
        .map(|t| {
            json!({
                "key": t.key, "title": t.title, "status": t.status.as_str(),
                "write_scope": t.write_scope,
                "depends_on_keys": t.depends_on.iter().map(key).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut done: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .collect();
    done.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let done: Vec<Value> = done
        .iter()
        .take(RECENT)
        .map(|t| json!({ "key": t.key, "title": t.title }))
        .collect();
    let found: Vec<Value> = findings::list(c, board)?
        .iter()
        .filter(|f| f.state == FindingState::Planner)
        .map(|f| {
            json!({
                "id": f.id,
                "why_you": f.reason,
                "blocks_its_reporter": f.blocking,
                "text": findings::describe(f, PATCH),
            })
        })
        .collect();
    Ok(json!({
        "goals": goals::list(c, board)?,
        "stuck_tasks": stuck_rows,
        "findings": found,
        "unfinished_tasks": open,
        "merged_tasks_newest_first": done,
    }))
}

/// The tasks of `board` that merged, newest first, as the goal reviewer is shown them.
pub(super) fn merged(c: &Conn, board: &str) -> Result<Vec<Value>> {
    let mut done: Vec<Task> = list_tasks(c, board)?
        .into_iter()
        .filter(|t| t.status == TaskStatus::Done)
        .collect();
    done.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(done
        .iter()
        .take(RECENT)
        .map(|t| json!({ "key": t.key, "title": t.title, "files": t.write_scope }))
        .collect())
}
