//! Decisions (spec 2026-12-15 planner, section 5): code, not the model, decides whether an open
//! choice is asked, flagged or defaulted, and which intake questions a request leaves open.
//!
//! Contract stubs: the bodies are filled by task `clarify-core`.

use std::collections::BTreeMap;

use serde::Serialize;

/// What a path is, for weighing a decision that touches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Touch {
    Internal,
    Test,
    Docs,
    DependencyManifest,
    Security,
    PublicApi,
    Contract,
    Schema,
    Migration,
}

/// Stub: filled by `clarify-core`.
pub fn classify_path(path: &str, contracts: &[String]) -> Touch {
    let _ = (path, contracts);
    Touch::Internal
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Ask,
    Flag,
    Default,
}

/// Who raises the decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Asker {
    Planner,
    Worker,
    Headless,
}

pub struct ClarifyCtx<'a> {
    pub asker: Asker,
    pub contracts: &'a [String],
    pub criticality: &'a BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Classified {
    pub verdict: Verdict,
    pub touch: Touch,
    pub one_way: bool,
    pub score: f64,
    pub reason: String,
}

/// The spec 5 score and verdict. Stub: filled by `clarify-core`.
pub fn classify(d: &crate::plan::PlanDecision, ctx: &ClarifyCtx<'_>) -> Classified {
    let _ = (d, ctx);
    Classified {
        verdict: Verdict::Default,
        touch: Touch::Internal,
        one_way: false,
        score: 0.0,
        reason: String::new(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Topic {
    Goal,
    Users,
    Interfaces,
    Data,
    NonGoals,
    Verify,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub default: Option<String>,
    pub topic: Option<Topic>,
}

/// Coverage checklist over the request text and the (possibly empty) plan: which topics the
/// request and plan leave open. Stub: filled by `clarify-core`.
pub fn coverage_gaps(request: &str, plan: Option<&crate::plan::PlanFile>) -> Vec<Topic> {
    let _ = (request, plan);
    Vec::new()
}

/// At most `max` (5) questions: Ask-verdict decisions first (by score), then gaps.
/// Stub: filled by `clarify-core`.
pub fn intake_questions(
    gaps: &[Topic],
    decisions: &[(crate::plan::PlanDecision, Classified)],
    max: usize,
) -> Vec<Question> {
    let _ = (gaps, decisions, max);
    Vec::new()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Depth {
    Fast,
    Full,
}

/// Fast lane: one module touched, no contract touched, estimated total under 60 minutes.
/// Stub: filled by `clarify-core`.
pub fn triage(modules_touched: u32, contracts_touched: u32, est_total_min: f64) -> Depth {
    let _ = (modules_touched, contracts_touched, est_total_min);
    Depth::Full
}
