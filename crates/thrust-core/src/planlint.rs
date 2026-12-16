//! Plan lint (spec 2026-12-15 planner, section 4): the planner's rules beyond `plan check`
//! (criteria with tests, contracts first, hot files, coupled scopes, budget, coverage,
//! interfaces, task size).
//!
//! Contract stubs: the bodies are filled by task `lint-repair-core`.

use std::collections::BTreeMap;

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LintCode {
    CriterionWithoutTest,
    NoCriteria,
    ContractsNotFirst,
    HotFile,
    CoupledScopes,
    OverBudget,
    Uncovered,
    Orphan,
    MissingInterfaces,
    InterfaceMismatch,
    TooSmall,
    TooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lint {
    pub code: LintCode,
    pub severity: Severity,
    pub keys: Vec<String>,
    pub message: String,
}

/// What the lint knows about the repo. `max_tasks` 0 (the derived default) means the spec's
/// default of 32.
#[derive(Default)]
pub struct LintContext<'a> {
    pub contracts: &'a [String],
    pub hot_files: &'a [String],
    pub churn: Option<&'a crate::coupling::ChurnStats>,
    pub estimates: Option<&'a BTreeMap<String, crate::sim::Estimate>>,
    pub max_tasks: usize,
}

/// Every lint of spec 4, in plan order. Stub: filled by `lint-repair-core`.
pub fn lint_plan(plan: &crate::plan::PlanFile, ctx: &LintContext<'_>) -> Vec<Lint> {
    let _ = (plan, ctx);
    Vec::new()
}
