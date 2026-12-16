//! Mechanical plan repair (spec 2026-12-15 planner, section 4): fixes that need no model call.
//!
//! Contract stubs: the bodies are filled by task `lint-repair-core`.

use serde::Serialize;

/// One fix applied, on a task (`key`) or the whole plan.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fix {
    pub key: Option<String>,
    pub what: String,
}

/// Mechanical fixes only: trim fields; kebab-case keys and rewrite references; drop self and
/// unknown dependencies; dedupe keys with a numeric suffix; normalize scope globs (`\` to `/`,
/// strip `./`, collapse `//`); default `workflowId`; order each SCOPE_CONFLICT pair by adding
/// a dependency from the later task (plan order) to the earlier one when that adds no cycle.
/// Stub: filled by `lint-repair-core`.
pub fn repair(plan: &mut crate::plan::PlanFile, fold_case: bool) -> Vec<Fix> {
    let _ = (plan, fold_case);
    Vec::new()
}
