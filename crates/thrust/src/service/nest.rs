//! Nested boards (spec 2026-12-15 planner, section 6): `board create --parent`, `plan subplan`
//! and the tree caps that bound them.
//!
//! Contract stubs: filled by task `nesting`.

use serde::Serialize;
use thrust_core::plan::PlanFile;
use thrust_core::subplan::SubplanIssue;
use thrust_core::treecaps::BoardNode;
use thrust_git::RepoId;

use super::{BoardError, BoardView, Code, Result, Service};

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

fn not_implemented(what: &str) -> BoardError {
    BoardError::new(
        Code::Unavailable,
        format!("NOT_IMPLEMENTED: {what} (task nesting)"),
    )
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
        let _ = (repo, plan, title, file_name, parent_task_id, session);
        Err(not_implemented("create_child_board"))
    }

    /// `plan subplan <taskId> <plan>`: the holder of a deferred task submits its children.
    pub fn submit_subplan(
        &self,
        repo: &RepoId,
        session: &str,
        task_id: &str,
        plan: &PlanFile,
    ) -> Result<SubplanOutcome> {
        let _ = (repo, session, task_id, plan);
        Err(not_implemented("submit_subplan"))
    }

    /// The boards of the tree `board_id` belongs to, for `check_child_board`.
    pub fn board_tree(&self, board_id: &str) -> Result<Vec<BoardNode>> {
        let _ = board_id;
        Ok(Vec::new())
    }
}
