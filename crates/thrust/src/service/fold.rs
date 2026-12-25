//! `merge.foldReady`: before the runner starts a session, two ready tasks that would edit mostly the
//! same files become one ([`thrust_core::fold`]). The task folded in ends as cancelled, naming
//! the one that does its work, and the tasks that waited for it wait for that one.

use serde_json::json;
use thrust_core::edit::{EditOp, Update};
use thrust_core::fold::{Fold, PER_BOARD, pick};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_git::Git;
use thrust_store::EventType;

use super::{
    Board, Code, Result, Service, StatusOpts, Task, err, list_tasks, must_board, must_task,
};

const REASON: &str = "folded into ";

/// One fold, by task key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folded {
    pub into: String,
    pub folded: String,
}

impl Service<'_> {
    /// Whether the repository of `board` folds ready tasks.
    pub fn folds_ready(board: &Board) -> bool {
        super::merge::runner::fixes::settings(&Git::new(&board.repo_root)).fold_ready
    }

    /// Folds one pair of ready tasks of a running board, if there is one.
    pub fn fold_ready(&self, board_id: &str) -> Result<Option<Folded>> {
        self.tx(|tx| {
            if must_board(tx, board_id)?.status != BoardStatus::Running {
                return Ok(None);
            }
            let tasks = list_tasks(tx, board_id)?;
            let into: Vec<&str> = tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Cancelled)
                .filter_map(|t| t.reason.as_deref()?.strip_prefix(REASON))
                .collect();
            if into.len() >= PER_BOARD {
                return Ok(None);
            }
            let views: Vec<_> = tasks.iter().map(Task::view).collect();
            let found = pick(&views, self.fold_case, |v| {
                tasks
                    .iter()
                    .any(|t| t.id == v.id && untouched(t) && !into.contains(&t.key.as_str()))
            });
            let Some(Fold { into, folded, plan }) = found else {
                return Ok(None);
            };
            let (into, folded) = (must_task(tx, &into)?, must_task(tx, &folded)?);
            let mut ops = vec![
                EditOp::Scope {
                    task_id: into.id.clone(),
                    write_scope: plan.write_scope,
                },
                EditOp::Update(Update {
                    task_id: into.id.clone(),
                    title: Some(plan.title),
                    acceptance: Some(plan.acceptance),
                    depends_on: Some(plan.depends_on_keys),
                    criteria: Some(plan.criteria),
                    extra: Some(plan.extra),
                    ..Default::default()
                }),
            ];
            for t in tasks.iter().filter(|t| t.depends_on.contains(&folded.id)) {
                let mut deps: Vec<String> = Vec::new();
                for d in &t.depends_on {
                    let d = if *d == folded.id { &into.id } else { d };
                    if !deps.contains(d) {
                        deps.push(d.clone());
                    }
                }
                ops.push(EditOp::Update(Update {
                    task_id: t.id.clone(),
                    depends_on: Some(deps),
                    ..Default::default()
                }));
            }
            self.edit(board_id, &ops)?;
            let reason = format!("{REASON}{}", into.key);
            Self::set_status(
                tx,
                &must_task(tx, &folded.id)?,
                TaskStatus::Cancelled,
                StatusOpts {
                    reason: Some(&reason),
                    ..Default::default()
                },
            )?;
            for (t, text) in [
                (&folded, format!("{reason}: both would edit the same files")),
                (&into, format!("took in the work of {}", folded.key)),
            ] {
                let data = json!({ "text": text });
                Self::event(tx, board_id, EventType::TaskNote, data, Some(&t.id), None)?;
            }
            if must_task(tx, &into.id)?.status != TaskStatus::Ready {
                return err(Code::Conflict, format!("{} is no longer ready", into.key));
            }
            Ok(Some(Folded {
                into: into.key,
                folded: folded.key,
            }))
        })
    }
}

/// Nobody has worked on it, and it is not one the runner made for a certain change.
fn untouched(t: &Task) -> bool {
    t.claimed_by.is_none()
        && t.review_branch.is_none()
        && t.review_worktree.is_none()
        && t.note.is_none()
        && !t.key.contains("-fix-")
        && !t.key.starts_with("checkup-")
}
