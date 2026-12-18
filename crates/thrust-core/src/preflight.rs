//! Preflight: folds a plan's lint results and two plan-level findings into one verdict before
//! the board starts.
//!
//! Only lint codes the [`LintPolicy`] names block, and only at `Error` severity; the default
//! policy blocks nothing. The two preflight findings never block:
//! - `EstimateOverSession`: a task whose estimate mode exceeds the session cap (minutes), one
//!   finding per task in plan order;
//! - `NoFastCheck`: a plan without a fast verify command (`verify` absent or empty).
//!
//! Findings are ordered: lints in the order given, then the estimate findings, then
//! `NoFastCheck`. The verdict is `Block` when any finding blocks, `Warn` when there is any
//! finding, `Pass` otherwise.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::plan::PlanFile;

mod context;
use crate::planlint::{Lint, Severity};
pub use context::{ContextInputs, context_findings};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Warn,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum FindingCode {
    /// A plan lint, by its `SCREAMING_SNAKE_CASE` code.
    Lint(String),
    EstimateOverSession,
    NoFastCheck,
    /// Context findings ([`context_findings`]).
    LongSession,
    FusableChain,
    WaveZeroTooBig,
    HighFanoutHub,
}

impl FindingCode {
    /// The code as a lint policy names it (`OVER_BUDGET`, `LONG_SESSION`).
    pub fn name(&self) -> String {
        match self {
            FindingCode::Lint(n) => n.clone(),
            FindingCode::EstimateOverSession => "ESTIMATE_OVER_SESSION".to_owned(),
            FindingCode::NoFastCheck => "NO_FAST_CHECK".to_owned(),
            FindingCode::LongSession => "LONG_SESSION".to_owned(),
            FindingCode::FusableChain => "FUSABLE_CHAIN".to_owned(),
            FindingCode::WaveZeroTooBig => "WAVE_ZERO_TOO_BIG".to_owned(),
            FindingCode::HighFanoutHub => "HIGH_FANOUT_HUB".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: FindingCode,
    pub blocking: bool,
    pub keys: Vec<String>,
    pub message: String,
}

/// The lint codes (`SCREAMING_SNAKE_CASE`, as lints serialize) that block at `Error` severity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LintPolicy {
    pub block: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Preflight {
    pub verdict: Verdict,
    pub findings: Vec<Finding>,
}

/// The lint code's name as it serializes (`OVER_BUDGET`).
fn lint_code_name(l: &Lint) -> String {
    serde_json::to_value(l.code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub fn preflight(
    plan: &PlanFile,
    lints: &[Lint],
    policy: &LintPolicy,
    session_cap_min: Option<f64>,
) -> Preflight {
    let mut findings: Vec<Finding> = lints
        .iter()
        .map(|l| {
            let name = lint_code_name(l);
            let blocking = l.severity == Severity::Error && policy.block.contains(&name);
            Finding {
                code: FindingCode::Lint(name),
                blocking,
                keys: l.keys.clone(),
                message: l.message.clone(),
            }
        })
        .collect();
    if let Some(cap) = session_cap_min {
        for t in &plan.tasks {
            if let Some(e) = t.estimate().filter(|e| e.mode > cap) {
                findings.push(Finding {
                    code: FindingCode::EstimateOverSession,
                    blocking: false,
                    keys: vec![t.key.clone()],
                    message: format!(
                        "task {} estimates {} min (mode), over the {} min session cap: split it",
                        t.key, e.mode, cap
                    ),
                });
            }
        }
    }
    if plan.verify.as_ref().is_none_or(|v| v.is_empty()) {
        findings.push(Finding {
            code: FindingCode::NoFastCheck,
            blocking: false,
            keys: Vec::new(),
            message: "the plan has no fast check: the merge gate runs only the full verify"
                .to_owned(),
        });
    }
    let verdict = if findings.iter().any(|f| f.blocking) {
        Verdict::Block
    } else if findings.is_empty() {
        Verdict::Pass
    } else {
        Verdict::Warn
    };
    Preflight { verdict, findings }
}
