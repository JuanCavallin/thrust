//! What the planner of an unattended board does with a task that cannot go on, and how it
//! answers a decision that would otherwise wait for a person.

use serde_json::json;
use thrust_core::edit::{EditOp, Update};
use thrust_core::state::TaskStatus;
use thrust_store::{EventType, Tx, rusqlite};

use super::goals::MAX_ATTEMPTS;
use super::load;
use super::upkeep::{as_repair, beyond_repair, repairs};
use crate::service::decision::{Decision, must_decision};
use crate::service::merge::queue::fix_for;
use crate::service::merge::{paused_at, task_branch};
use crate::service::{
    Code, Result, Service, StatusOpts, Task, TaskPatch, err, list_tasks, looprun, must_board,
    must_task,
};

/// What becomes of a stuck task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stuck {
    /// It goes on, on its branch, and may also write these paths (none: it is only tried again).
    Widen(Vec<String>),
    /// It goes on, on its branch, once the tasks with these keys are done too.
    After(Vec<String>),
    /// The tasks with these keys take its place: whatever waited for it waits for them.
    Replace(Vec<String>),
    /// It is not needed. Refused while an unfinished task waits for it.
    Drop,
}

impl Stuck {
    fn name(&self) -> &'static str {
        match self {
            Stuck::Widen(_) => "widen",
            Stuck::After(_) => "after",
            Stuck::Replace(_) => "replace",
            Stuck::Drop => "drop",
        }
    }
}

pub(crate) fn unfinished(t: &Task) -> bool {
    !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled)
}

/// Whether `from` waits for `on`, directly or through other tasks.
pub(crate) fn waits_for(tasks: &[Task], from: &str, on: &str) -> bool {
    let (mut todo, mut seen) = (vec![from], Vec::new());
    while let Some(id) = todo.pop() {
        if id == on {
            return true;
        }
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        if let Some(t) = tasks.iter().find(|t| t.id == id) {
            todo.extend(t.depends_on.iter().map(String::as_str));
        }
    }
    false
}

/// The edit that makes `task` wait for exactly `on`.
pub(super) fn waits_on(task: &str, on: Vec<String>) -> EditOp {
    EditOp::Update(Update {
        task_id: task.to_owned(),
        depends_on: Some(on),
        ..Default::default()
    })
}

/// `t` and the failed tasks whose merges it is the last fix of: they end with it.
fn chain(tasks: &[Task], t: &Task) -> Vec<Task> {
    let mut out = vec![t.clone()];
    let mut i = 0;
    while let Some(of) = out.get(i).map(|x| x.id.clone()) {
        for x in tasks {
            let fixed = fix_for(tasks, x).is_some_and(|f| f.id == of);
            if fixed && !out.iter().any(|o| o.id == x.id) {
                out.push(x.clone());
            }
        }
        i += 1;
    }
    out
}

/// Drops the dependencies on `gone` from the `fresh` tasks that `how` names, in `tasks`; the
/// edits that do the same on the board.
fn untie(tasks: &mut [Task], gone: &[Task], how: &Stuck, fresh: &[String]) -> Vec<EditOp> {
    let is_gone = |d: &String| gone.iter().any(|g| g.id == *d);
    let (Stuck::After(keys) | Stuck::Replace(keys)) = how else {
        return Vec::new();
    };
    let mut ops = Vec::new();
    for x in tasks {
        if fresh.contains(&x.key) && keys.contains(&x.key) && x.depends_on.iter().any(is_gone) {
            x.depends_on.retain(|d| !is_gone(d));
            ops.push(waits_on(&x.id, x.depends_on.clone()));
        }
    }
    ops
}

/// The tasks `keys` name, none of them cancelled or waiting for one of `gone`.
fn named<'t>(tasks: &'t [Task], gone: &[Task], keys: &[String]) -> Result<Vec<&'t Task>> {
    if keys.is_empty() {
        return err(Code::Invalid, "name at least one task");
    }
    let mut out: Vec<&Task> = Vec::new();
    for k in keys {
        let Some(x) = tasks.iter().find(|x| x.key == *k || x.id == *k) else {
            return err(Code::NotFound, format!("no task {k} on this board"));
        };
        if x.status == TaskStatus::Cancelled {
            return err(Code::Conflict, format!("task {k} is cancelled"));
        }
        if let Some(t) = gone.iter().find(|t| waits_for(tasks, &x.id, &t.id)) {
            return err(
                Code::Conflict,
                format!("task {k} is, or waits for, task {}", t.key),
            );
        }
        if !out.iter().any(|o| o.id == x.id) {
            out.push(x);
        }
    }
    Ok(out)
}

impl Service<'_> {
    /// Applies the planner's `how` to the stuck task `task` of an unattended board: one that is
    /// blocked or failed, or whose merge is held. `why` is kept on the task.
    pub fn resolve_stuck(&self, task: &str, how: Stuck, why: &str) -> Result<Task> {
        self.resolve_stuck_for(task, how, why, &[])
    }

    /// [`Service::resolve_stuck`] right after the tasks `fresh` were added for it. Adding a task
    /// makes it wait for every unfinished one whose files it shares, so for the stuck task too;
    /// the ones named in `how` lose that dependency.
    pub(crate) fn resolve_stuck_for(
        &self,
        task: &str,
        how: Stuck,
        why: &str,
        fresh: &[String],
    ) -> Result<Task> {
        let why = why.trim();
        if why.is_empty() {
            return err(Code::Invalid, "a stuck task needs a reason with its answer");
        }
        self.tx(|tx| {
            let t = must_task(tx, task)?;
            let board = must_board(tx, &t.board_id)?;
            let Some(state) = load(tx, &t.board_id)? else {
                return err(
                    Code::Forbidden,
                    "only an unattended board's planner does this",
                );
            };
            if !board.status.is_open() {
                return err(Code::Conflict, format!("board is {}", board.status));
            }
            let held = t.status == TaskStatus::Review
                && super::upkeep::needs(tx, &t.board_id)?
                    .iter()
                    .any(|(it, _)| it.task_id == t.id);
            if !held && !matches!(t.status, TaskStatus::Blocked | TaskStatus::Failed) {
                return err(
                    Code::Conflict,
                    format!("task {} is {}, not stuck", t.key, t.status),
                );
            }
            let by = state.planner_session.as_str();
            let mut tasks = list_tasks(tx, &t.board_id)?;
            if let Some(f) = fix_for(&tasks, &t).filter(|f| unfinished(f)) {
                return err(
                    Code::Conflict,
                    format!("task {} is not stuck: {} fixes it", t.key, f.key),
                );
            }
            let gone = chain(&tasks, &t);
            let untied = untie(&mut tasks, &gone, &how, fresh);
            let line = format!("[planner: {}] {why}", how.name());
            let t = Self::append_note(tx, &t, by, &line)?;
            match &how {
                Stuck::Widen(paths) => {
                    self.go_on(tx, &t, &how, why, by)?;
                    if !paths.is_empty() {
                        let mut scope = t.write_scope.clone();
                        scope.extend(paths.iter().filter(|p| !t.write_scope.contains(p)).cloned());
                        let op = EditOp::Scope {
                            task_id: t.id.clone(),
                            write_scope: scope,
                        };
                        self.edit(&t.board_id, &[op])?;
                    }
                }
                Stuck::After(keys) => {
                    let mut on = t.depends_on.clone();
                    on.extend(named(&tasks, &gone, keys)?.iter().map(|x| x.id.clone()));
                    self.go_on(tx, &t, &how, why, by)?;
                    let mut ops = untied;
                    ops.push(waits_on(&t.id, on));
                    self.edit(&t.board_id, &ops)?;
                }
                Stuck::Replace(keys) => {
                    let by_these = named(&tasks, &gone, keys)?;
                    self.hand_over(tx, &tasks, &gone, &by_these)?;
                    // What replaces a repair, or work that no repair let merge, is the repair.
                    let tip = match repairs(&tasks, &t) {
                        Some(tip) => Some(tip),
                        None if held => beyond_repair(tx, &t.board_id)?,
                        None => None,
                    };
                    for x in tasks.iter().filter(|x| tip.is_some() && unfinished(x)) {
                        if gone.iter().all(|g| g.id != x.id)
                            && by_these.iter().any(|n| waits_for(&tasks, &n.id, &x.id))
                        {
                            let patch = TaskPatch {
                                plan: tip.as_deref().map(|tip| as_repair(x, tip)),
                                ..Default::default()
                            };
                            Self::patch(tx, &x.id, patch)?;
                        }
                    }
                    let branch = t
                        .review_branch
                        .clone()
                        .unwrap_or_else(|| task_branch(&t.board_id, &t.key));
                    for x in by_these {
                        let line = format!("[planner] This replaces task {}: {why} | if that task left work, it is on the branch {branch}: start there", t.key);
                        Self::append_note(tx, x, by, &line)?;
                    }
                    self.give_up(tx, &gone)?;
                    if !untied.is_empty() {
                        self.edit(&t.board_id, &untied)?;
                    }
                }
                Stuck::Drop => {
                    if repairs(&tasks, &t).is_some() && paused_at(tx, &t.board_id)?.is_some() {
                        return err(
                            Code::Conflict,
                            format!(
                                "task {} cannot be dropped: every merge waits until the target \
                                 passes its check; replace it instead",
                                t.key
                            ),
                        );
                    }
                    let is_gone = |d: &String| gone.iter().any(|g| g.id == *d);
                    let waiting: Vec<&str> = tasks
                        .iter()
                        .filter(|x| unfinished(x) && !is_gone(&x.id))
                        .filter(|x| x.depends_on.iter().any(is_gone))
                        .map(|x| x.key.as_str())
                        .collect();
                    if !waiting.is_empty() {
                        return err(
                            Code::Conflict,
                            format!(
                                "task {} cannot be dropped: {} waits for it; replace it instead",
                                t.key,
                                waiting.join(", ")
                            ),
                        );
                    }
                    self.give_up(tx, &gone)?;
                }
            }
            must_task(tx, &t.id)
        })
    }

    /// Makes `t` ready, or pending while something it needs is not done, on its old branch.
    fn go_on(&self, tx: &Tx, t: &Task, how: &Stuck, why: &str, by: &str) -> Result<()> {
        let before: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE task_id = ?1 AND type = ?2
             AND json_extract(data_json, '$.how') IS NOT NULL",
            rusqlite::params![t.id, EventType::TaskUnblocked.as_str()],
            |r| r.get(0),
        )?;
        if before >= i64::from(MAX_ATTEMPTS) {
            return err(
                Code::Conflict,
                format!(
                    "task {} was already continued {MAX_ATTEMPTS} times: replace it with another \
                     approach, or drop it",
                    t.key
                ),
            );
        }
        if t.status == TaskStatus::Review {
            let opts = StatusOpts {
                reason: Some(why),
                clear_claim: true,
                ..Default::default()
            };
            Self::set_status(tx, t, TaskStatus::Blocked, opts)?;
        }
        self.retry(&t.id)?;
        Self::event(
            tx,
            &t.board_id,
            EventType::TaskUnblocked,
            json!({ "how": how.name(), "why": why }),
            Some(&t.id),
            Some(by),
        )?;
        Ok(())
    }

    /// Makes every unfinished task that waits for one of `gone` wait for `to` instead.
    fn hand_over(&self, tx: &Tx, tasks: &[Task], gone: &[Task], to: &[&Task]) -> Result<()> {
        let is_gone = |d: &String| gone.iter().any(|g| g.id == *d);
        for x in tasks {
            let ours = is_gone(&x.id) || to.iter().any(|n| n.id == x.id);
            if !unfinished(x) || ours || !x.depends_on.iter().any(is_gone) {
                continue;
            }
            if let Some(n) = to.iter().find(|n| waits_for(tasks, &n.id, &x.id)) {
                return err(
                    Code::Conflict,
                    format!(
                        "task {} would wait for {}, which waits for it",
                        x.key, n.key
                    ),
                );
            }
            let mut on: Vec<String> = Vec::new();
            for d in &x.depends_on {
                let new = if is_gone(d) {
                    to.iter().map(|n| n.id.clone()).collect()
                } else {
                    vec![d.clone()]
                };
                on.extend(
                    new.into_iter()
                        .filter(|n| !on.contains(n))
                        .collect::<Vec<_>>(),
                );
            }
            let mut plan = x.plan_or_fallback();
            plan.depends_on_keys = on
                .iter()
                .map(|id| {
                    let of = tasks.iter().find(|t| t.id == *id);
                    of.map_or_else(|| id.clone(), |t| t.key.clone())
                })
                .collect();
            let patch = TaskPatch {
                depends_on: Some(on),
                plan: Some(plan),
                ..Default::default()
            };
            Self::patch(tx, &x.id, patch)?;
        }
        Ok(())
    }

    pub(super) fn give_up(&self, tx: &Tx, gone: &[Task]) -> Result<()> {
        for t in gone {
            // A failed task has no way straight to cancelled.
            if t.status == TaskStatus::Failed {
                Self::set_status(tx, t, TaskStatus::Ready, StatusOpts::default())?;
            }
            self.cancel_task(&t.id)?;
        }
        Ok(())
    }

    /// The run's own planner answers decision `id` of an unattended board, with its reason. Only
    /// the runner calls this: `thrust decision answer` still refuses every worker.
    pub fn planner_answers(&self, id: &str, choice: &str, why: &str) -> Result<Decision> {
        let board = self.read(|c| Ok(must_decision(c, id)?.board_id))?;
        let Some(state) = self.unattended(&board)? else {
            return err(Code::Forbidden, "this decision waits for a person");
        };
        if looprun::is_loop_board(self, &board) {
            return err(Code::Forbidden, "a decision of the loop waits for a person");
        }
        if why.trim().is_empty() {
            return err(
                Code::Invalid,
                "the planner answers a decision with its reason",
            );
        }
        self.record_answer(&state.planner_session, id, choice, Some(why), "planner")
    }
}
