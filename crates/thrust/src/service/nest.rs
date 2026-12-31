//! Nested boards (spec 2026-12-15 planner, section 6): `board create --parent`, `plan subplan`
//! and the tree caps that bound them.
//!
//! A child board records its parent task and depth; the tree runs board -> parent task -> that
//! task's board. The caps are checked and the child inserted in one write transaction, so two
//! concurrent spawns cannot both pass.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::json;
use thrust_core::plan::PlanFile;
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_core::subplan::{SubplanCode, SubplanIssue, check_subplan};
use thrust_core::treecaps::{BoardNode, CapRefusal, TreeCap, check_child_board};
use thrust_core::unblock::Unblock;
use thrust_git::RepoId;
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::board::{BoardRow, board_title, plan_verify};
use super::settings::tree_limits;
use super::{
    Board, BoardError, BoardView, Code, Result, Service, StatusOpts, Task, TaskPatch, err,
    must_board, must_task,
};

/// The outcome of `plan subplan`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum SubplanOutcome {
    /// The child board was created and the parent blocks `--until board:<child>`.
    Accepted { board: Box<BoardView> },
    /// Refused; one more submission is allowed.
    Rejected { issues: Vec<SubplanIssue> },
    /// Refused a second time: `expansion.degraded`, and the task proceeds as one task.
    Degraded { issues: Vec<SubplanIssue> },
}

/// Where a board sits in its tree: the task it expands (none for a root) and its depth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Nesting {
    pub parent_task_id: Option<String>,
    pub depth: u32,
}

/// Rejected sub-plans a task may submit before its expansion degrades to one task.
const SUBPLAN_RETRIES: u32 = 1;

fn cap_error(r: &CapRefusal) -> BoardError {
    let cap = serde_json::to_value(r.cap)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    BoardError::new(Code::Conflict, format!("tree cap {cap}: {}", r.detail))
}

/// Every board of a repo as a tree node. A parent task that no longer exists leaves a dangling
/// parent id, which `check_child_board` refuses rather than taking the board for a root.
fn repo_nodes(c: &Conn, repo_root: &str) -> Result<Vec<BoardNode>> {
    let mut st = c.prepare_cached(
        "SELECT b.id, b.status, b.parent_task_id, t.board_id
         FROM boards b LEFT JOIN tasks t ON t.id = b.parent_task_id
         WHERE b.repo_root = ?1 ORDER BY b.created_at, b.rowid",
    )?;
    let rows = st.query_map([repo_root], |r| {
        let id: String = r.get(0)?;
        let status: String = r.get(1)?;
        let parent_task: Option<String> = r.get(2)?;
        let parent_board: Option<String> = r.get(3)?;
        Ok((id, status, parent_task, parent_board))
    })?;
    let mut nodes = Vec::new();
    for row in rows {
        let (id, status, parent_task, parent_board) = row?;
        let parent_board = match (parent_task, parent_board) {
            (None, _) => None,
            (Some(_), Some(b)) => Some(b),
            (Some(t), None) => Some(format!("task:{t}")),
        };
        nodes.push(BoardNode {
            id,
            parent_board,
            settled: matches!(status.as_str(), "done" | "cancelled"),
        });
    }
    Ok(nodes)
}

/// Unsettled child boards of a task.
fn open_children(c: &Conn, task_id: &str) -> Result<u32> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM boards
         WHERE parent_task_id = ?1 AND status NOT IN ('done', 'cancelled')",
        [task_id],
        |r| r.get(0),
    )?)
}

/// The root a node walks up to, or `None` for a broken or cyclic ancestry.
fn root_of<'a>(by_id: &BTreeMap<&'a str, &'a BoardNode>, id: &'a str) -> Option<&'a str> {
    let mut cur = *by_id.get(id)?;
    let mut seen = BTreeSet::from([cur.id.as_str()]);
    while let Some(up) = cur.parent_board.as_deref() {
        cur = *by_id.get(up)?;
        if !seen.insert(cur.id.as_str()) {
            return None;
        }
    }
    Some(cur.id.as_str())
}

/// A parent board's stored verify argv, as stored JSON.
fn board_verify(b: &Board) -> Option<String> {
    b.verify
        .as_ref()
        .map(|v| serde_json::to_string(v).expect("JSON serializes"))
}

/// An unattended board keeps all its work on itself: its controller sees no other board.
fn stays_on_one_board(tx: &Tx, board: &Board) -> Result<()> {
    if super::unattended::load(tx, &board.id)?.is_some() {
        return err(
            Code::Conflict,
            "an unattended board has no child boards; propose the parts as tasks on this board \
             (`thrust task propose`)",
        );
    }
    Ok(())
}

impl Service<'_> {
    /// `board create <plan> --parent <taskId>`: the parent task must be running and held by
    /// `session` (or `session` is the parent board's planner) and `check_child_board` must pass;
    /// the child inherits the parent board's mode and target.
    pub fn create_child_board(
        &self,
        repo: &RepoId,
        plan: &PlanFile,
        title: Option<&str>,
        file_name: &str,
        parent_task_id: &str,
        session: &str,
    ) -> Result<BoardView> {
        self.assert_plan(&plan.tasks)?;
        let title = board_title(plan, title, file_name);
        self.tx(|tx| {
            let parent = must_task(tx, parent_task_id)?;
            let parent_board = must_board(tx, &parent.board_id)?;
            Self::nest_preconditions(repo, &parent, &parent_board)?;
            stays_on_one_board(tx, &parent_board)?;
            let holder = parent.status == TaskStatus::Running
                && parent.claimed_by.as_deref() == Some(session);
            let planner = parent_board.created_by_session.as_deref() == Some(session);
            if !holder && !planner {
                return err(
                    Code::Forbidden,
                    format!(
                        "only the session holding running task {} or the board's planner may \
                         give it a child board",
                        parent.id
                    ),
                );
            }
            if matches!(
                parent.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
            ) {
                return err(
                    Code::Conflict,
                    format!("task {} is {}", parent.id, parent.status),
                );
            }
            let depth = Self::child_depth(tx, &parent, &parent_board).map_err(|r| cap_error(&r))?;
            let id = self.spawn_child(tx, plan, title, &parent, &parent_board, depth)?;
            self.view(tx, &id)
        })
    }

    /// `plan subplan <taskId> <plan>`: the holder of a deferred task submits its children.
    pub fn submit_subplan(
        &self,
        repo: &RepoId,
        session: &str,
        task_id: &str,
        plan: &PlanFile,
    ) -> Result<SubplanOutcome> {
        self.tx(|tx| {
            let task = must_task(tx, task_id)?;
            let board = must_board(tx, &task.board_id)?;
            Self::nest_preconditions(repo, &task, &board)?;
            stays_on_one_board(tx, &board)?;
            if task.status != TaskStatus::Running || task.claimed_by.as_deref() != Some(session) {
                return err(
                    Code::Forbidden,
                    format!(
                        "only the session holding running task {} may submit its sub-plan",
                        task.id
                    ),
                );
            }
            let node = task.plan_or_fallback();
            if !node.deferred() {
                return err(
                    Code::Invalid,
                    format!(
                        "task {} is not deferred (expand.mode \"deferred\"); it runs as one task",
                        task.id
                    ),
                );
            }
            let limits = tree_limits(tx, &board.id)?;
            let depth = match Self::child_depth(tx, &task, &board) {
                Ok(d) => d,
                // No sub-plan can fit under the depth cap: the task runs as one task now.
                Err(r) if r.cap == TreeCap::Depth => {
                    let issues = vec![SubplanIssue {
                        code: SubplanCode::TooDeep,
                        keys: Vec::new(),
                        message: r.detail,
                    }];
                    Self::degrade(tx, &task, session, &issues)?;
                    return Ok(SubplanOutcome::Degraded { issues });
                }
                Err(r) => return Err(cap_error(&r)),
            };
            let issues = check_subplan(&node, &plan.tasks, depth, &limits, self.fold_case);
            if issues.is_empty() {
                // `check_subplan` already refused every plan problem but scope conflicts, which
                // `assert_plan` allows too.
                self.assert_plan(&plan.tasks)?;
                let title = plan.request.clone().unwrap_or_else(|| task.title.clone());
                let child = self.spawn_child(tx, plan, title, &task, &board, depth)?;
                // Normalized the way `task block --until` stores a condition.
                let until = Unblock::parse(&format!("board:{child}"), 0)
                    .map_err(|e| BoardError::new(Code::Invalid, e.to_string()))?
                    .to_string();
                Self::set_status(
                    tx,
                    &task,
                    TaskStatus::Blocked,
                    StatusOpts {
                        reason: Some(&format!("waiting for child board {child}")),
                        session: Some(session),
                        clear_claim: true,
                        patch: TaskPatch {
                            unblock_when: Some(Some(until)),
                            ..Default::default()
                        },
                    },
                )?;
                return Ok(SubplanOutcome::Accepted {
                    board: Box::new(self.view(tx, &child)?),
                });
            }
            let before: u32 = tx.query_row(
                "SELECT COUNT(*) FROM events WHERE board_id = ?1 AND task_id = ?2 AND type = ?3",
                rusqlite::params![board.id, task.id, EventType::SubplanRejected.as_str()],
                |r| r.get(0),
            )?;
            Self::event(
                tx,
                &board.id,
                EventType::SubplanRejected,
                json!({ "attempt": before + 1, "issues": issues }),
                Some(&task.id),
                Some(session),
            )?;
            if before < SUBPLAN_RETRIES {
                return Ok(SubplanOutcome::Rejected { issues });
            }
            Self::degrade(tx, &task, session, &issues)?;
            Ok(SubplanOutcome::Degraded { issues })
        })
    }

    /// The boards of the tree `board_id` belongs to, for `check_child_board`.
    pub fn board_tree(&self, board_id: &str) -> Result<Vec<BoardNode>> {
        self.read(|c| {
            let board = must_board(c, board_id)?;
            let nodes = repo_nodes(c, &board.repo_root)?;
            let by_id: BTreeMap<&str, &BoardNode> =
                nodes.iter().map(|n| (n.id.as_str(), n)).collect();
            let Some(root) = root_of(&by_id, board_id) else {
                // A broken ancestry: the board alone, so the caps refuse it as `Parent`.
                return Ok(nodes.iter().filter(|n| n.id == board_id).cloned().collect());
            };
            Ok(nodes
                .iter()
                .filter(|n| root_of(&by_id, &n.id) == Some(root))
                .cloned()
                .collect())
        })
    }

    /// The parent task and depth stored for a board.
    pub fn nesting(&self, board_id: &str) -> Result<Nesting> {
        self.read(|c| {
            must_board(c, board_id)?;
            let (parent_task_id, depth) = c.query_row(
                "SELECT parent_task_id, depth FROM boards WHERE id = ?1",
                [board_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(Nesting {
                parent_task_id,
                depth,
            })
        })
    }

    // ---- internals

    /// A child board needs a local board of the caller's repository.
    fn nest_preconditions(repo: &RepoId, task: &Task, board: &Board) -> Result<()> {
        if let Some(url) = board.managed_on() {
            return err(Code::Conflict, format!("board is managed on server {url}"));
        }
        if board.repo_root != repo.key {
            return err(
                Code::Invalid,
                format!("task {} is on a board of another repository", task.id),
            );
        }
        Ok(())
    }

    /// The depth of a new child board of `parent`, or the cap it would break.
    fn child_depth(tx: &Tx, parent: &Task, board: &Board) -> std::result::Result<u32, CapRefusal> {
        let fail = |e: BoardError| CapRefusal {
            cap: TreeCap::Parent,
            detail: e.message,
        };
        let nodes = repo_nodes(tx, &board.repo_root).map_err(fail)?;
        let siblings = open_children(tx, &parent.id).map_err(fail)?;
        let limits = tree_limits(tx, &board.id).map_err(|e| fail(e.into()))?;
        check_child_board(&nodes, &board.id, siblings, &limits)
    }

    /// Inserts the child board of `parent` at `depth`, inheriting the parent board's mode,
    /// target, merge approval, planner, fix limit, autonomy, nesting limits and (unless the plan
    /// sets one) verify. It starts at once when the parent board is running. Returns its id.
    fn spawn_child(
        &self,
        tx: &Tx,
        plan: &PlanFile,
        title: String,
        parent: &Task,
        board: &Board,
        depth: u32,
    ) -> Result<String> {
        let row = BoardRow {
            repo_key: &board.repo_root,
            title,
            verify: plan_verify(plan).or_else(|| board_verify(board)),
            session: board.created_by_session.as_deref(),
            mode: board.mode,
            target: board.target_ref.as_deref(),
            merge_approval: &board.merge_approval,
            parent: Some((&parent.id, depth)),
        };
        let id = self.insert_board(tx, plan, &row)?;
        super::settings::copy_defaults(tx, &board.id, &id)?;
        if board.status == BoardStatus::Running {
            Self::set_board_status(tx, &must_board(tx, &id)?, BoardStatus::Running)?;
            Self::settle(tx, &id)?;
        }
        Ok(id)
    }

    /// Records `expansion.degraded` and clears the task's `expand`, so it runs as one task.
    fn degrade(tx: &Tx, task: &Task, session: &str, issues: &[SubplanIssue]) -> Result<()> {
        let mut plan = task.plan_or_fallback();
        plan.extra.remove("expand");
        Self::patch(
            tx,
            &task.id,
            TaskPatch {
                plan: Some(plan),
                ..Default::default()
            },
        )?;
        Self::event(
            tx,
            &task.board_id,
            EventType::ExpansionDegraded,
            json!({ "issues": issues }),
            Some(&task.id),
            Some(session),
        )?;
        Ok(())
    }
}
