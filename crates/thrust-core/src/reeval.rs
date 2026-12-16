//! The re-evaluation policy (spec 2026-12-15 planner, section 6): on a trigger, which work to
//! add or amend. It only adds or amends; the envelope keeps it from looping.
//!
//! Contract stubs: the bodies are filled by task `nest-core`.

use serde::Serialize;

use crate::treecaps::Envelope;

/// What happened on the board.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Trigger {
    Landed { task: String },
    Red { task: String },
    Blocked { task: String },
    Stalled { task: String, minutes: u32 },
    ProposalAccepted { task: String },
}

/// One task as the policy sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskSnap {
    pub id: String,
    pub status: crate::state::TaskStatus,
    pub deps: Vec<String>,
    pub deferred: bool,
    pub attempts: u32,
    pub fix_depth: u32,
    pub has_child_board: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub tasks: Vec<TaskSnap>,
    pub generation: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Action {
    Expand { task: String },
    Resplit { task: String, reason: String },
    Degrade { task: String, reason: String },
    Escalate { task: String, reason: String },
}

/// Pure policy, idempotent: the same snapshot and trigger give the same actions, and an action
/// already applied (a deferred task with a child board, a resplit already proposed) is not
/// repeated. Expand: a deferred task whose deps are all done and that has no child board.
/// Resplit (ADaPT): a task Red with attempts >= 2 or Stalled > 90 minutes, fix_depth below the
/// cap. Escalate: fix_depth at the cap. Degrade: generation at the cap (run as one task).
/// Stub: filled by `nest-core`.
pub fn reeval(s: &Snapshot, t: &Trigger, env: &Envelope) -> Vec<Action> {
    let _ = (s, t, env);
    Vec::new()
}
