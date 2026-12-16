//! Decisions (spec 2026-12-15 planner, section 5): `decision raise` classifies an open choice
//! with the caller's role and records a default as an ADR note, or flags it (a `decisions` row,
//! a planner inbox message and, when one-way, a block `--until decision:<id>`); `decision
//! answer` is the planner's.
//!
//! Contract stubs: filled by task `decisions`.

use serde::Serialize;
use thrust_core::clarify::{Classified, Verdict};

use super::{BoardError, Code, Result, Service};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionStatus {
    Open,
    Answered,
}

/// A `decisions` row.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub id: String,
    pub board_id: String,
    pub task_id: Option<String>,
    pub question: String,
    pub options: Vec<String>,
    pub default_choice: Option<String>,
    pub verdict: Verdict,
    pub one_way: bool,
    pub status: DecisionStatus,
    pub answer: Option<String>,
    pub why: Option<String>,
    pub created_at: String,
    pub answered_at: Option<String>,
}

/// What `decision raise` is given.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewDecision {
    pub task_id: String,
    pub question: String,
    pub options: Vec<String>,
    pub default: Option<String>,
    pub touches: Vec<String>,
    pub reversible: Option<bool>,
}

/// The outcome of `decision raise`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum Raised {
    /// Proceed with `choice`; the ruling is recorded as an `ADR (proposed)` task note.
    Default {
        choice: String,
        classified: Classified,
    },
    /// Stored for the planner; `blocked` when the task now waits on the answer.
    Flagged {
        decision: Box<Decision>,
        classified: Classified,
        blocked: bool,
    },
}

fn not_implemented(what: &str) -> BoardError {
    BoardError::new(
        Code::Unavailable,
        format!("NOT_IMPLEMENTED: {what} (task decisions)"),
    )
}

impl Service<'_> {
    /// Classifies with `session`'s role (worker when it holds the task) and acts on the verdict.
    pub fn decision_raise(&self, session: &str, d: &NewDecision) -> Result<Raised> {
        let _ = (session, d);
        Err(not_implemented("decision_raise"))
    }

    /// Records the planner's answer, notes the task and messages its session.
    pub fn decision_answer(
        &self,
        session: &str,
        id: &str,
        choice: &str,
        why: Option<&str>,
    ) -> Result<Decision> {
        let _ = (session, id, choice, why);
        Err(not_implemented("decision_answer"))
    }

    /// A board's decisions, all of them when `status` is `None`.
    pub fn decisions(
        &self,
        board_id: &str,
        status: Option<DecisionStatus>,
    ) -> Result<Vec<Decision>> {
        let _ = (board_id, status);
        Ok(Vec::new())
    }
}
