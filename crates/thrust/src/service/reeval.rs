//! The re-evaluation loop's service half (spec 2026-12-15 planner, section 6): builds the
//! snapshot, runs `thrust_core::reeval::reeval` and, with apply semantics, records and applies
//! the actions. The merge runner (after a landing) and `task verify` call
//! [`Service::reeval_after`]; its errors become events and never fail them.
//!
//! Contract stubs: filled by task `reeval-service`.

use serde::Serialize;
use thrust_core::reeval::{Action, Snapshot, Trigger};

use super::{BoardError, Code, Result, Service};

/// What `plan reeval` prints.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReevalReport {
    pub board_id: String,
    pub generation: u32,
    pub trigger: Option<Trigger>,
    pub actions: Vec<Action>,
    pub applied: bool,
}

impl Service<'_> {
    /// The policy's view of a board.
    pub fn reeval_snapshot(&self, board_id: &str) -> Result<Snapshot> {
        let _ = board_id;
        Err(BoardError::new(
            Code::Unavailable,
            "NOT_IMPLEMENTED: reeval_snapshot (task reeval-service)",
        ))
    }

    /// `plan reeval`: the actions for `trigger`; with `apply` (the planner, `session`) each is
    /// recorded as an event and applied, and the board's generation goes up by one.
    pub fn reeval_board(
        &self,
        board_id: &str,
        trigger: Option<&Trigger>,
        apply: bool,
        session: Option<&str>,
    ) -> Result<ReevalReport> {
        let _ = (board_id, trigger, apply, session);
        Err(BoardError::new(
            Code::Unavailable,
            "NOT_IMPLEMENTED: reeval_board (task reeval-service)",
        ))
    }

    /// Re-evaluates after a merge or verify with apply semantics. Never fails: an error is
    /// recorded as a `reeval.error` event and no actions are returned.
    pub fn reeval_after(&self, board_id: &str, trigger: &Trigger) -> Vec<Action> {
        let _ = (board_id, trigger);
        Vec::new()
    }
}
