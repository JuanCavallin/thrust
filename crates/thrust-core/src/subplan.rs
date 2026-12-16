//! The sub-plan gate (spec 2026-12-15 planner, section 6): what a deferred node's children must
//! satisfy before they become a child board.
//!
//! Contract stubs: the bodies are filled by task `nest-core`.

use serde::Serialize;

use crate::treecaps::TreeLimits;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SubplanCode {
    CriteriaNotConserved,
    ScopeEscapes,
    TooMany,
    UnderSplit,
    OverSplit,
    TooDeep,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SubplanIssue {
    pub code: SubplanCode,
    pub keys: Vec<String>,
    pub message: String,
}

/// Gates on a deferred node's sub-plan: every node criterion id is in some child's `covers`;
/// every child scope lies inside the node's scope (glob containment; add `scope::within` if absent);
/// at most 8 children; under-split (node has >= 8 criteria and one child) and over-split
/// (a child estimate under 0.25 of the node's); a deferred child beyond `max_depth`;
/// `check_plan` problems other than scope conflicts are `Invalid`.
/// Stub: filled by `nest-core`.
pub fn check_subplan(
    node: &crate::plan::PlannedTask,
    children: &[crate::plan::PlannedTask],
    child_depth: u32,
    limits: &TreeLimits,
    fold_case: bool,
) -> Vec<SubplanIssue> {
    let _ = (node, children, child_depth, limits, fold_case);
    Vec::new()
}
