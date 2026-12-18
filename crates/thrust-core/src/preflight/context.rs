//! Context findings: how a plan's tasks will sit in a worker's context window. Pure; advisory
//! unless the lint policy names the finding's code (`LONG_SESSION`, `FUSABLE_CHAIN`,
//! `WAVE_ZERO_TOO_BIG`, `HIGH_FANOUT_HUB`).
//!
//! - `LongSession`: a task whose predicted peak context exceeds the context cap; split it at
//!   criterion boundaries. No cap, or no prediction for the task, means no finding.
//! - `FusableChain`: two tasks of one dependency chain (one depends directly on the other, or
//!   the optimizer proposed merging them) with overlapping scopes whose predicted contexts
//!   together stay under the cap. Fusing keeps one warm context and saves a session's prefix
//!   cache write, and by construction never creates a `LongSession`.
//! - `WaveZeroTooBig`: a task with no dependencies and more than [`WAVE_ZERO_MAX_SCOPE`] scope
//!   entries or [`WAVE_ZERO_MAX_CRITERIA`] criteria: everything waits on wave 0.
//! - `HighFanoutHub`: a task with [`HUB_MIN_DEPENDENTS`] or more dependents; pin its scope
//!   completely and keep its estimate within the session cap, since every dependent waits.
//!
//! Findings come in that order, each kind in plan order; a key's first task stands for it.

use std::collections::{BTreeMap, BTreeSet};

use super::{Finding, FindingCode, LintPolicy};
use crate::plan::{PlanFile, PlannedTask};
use crate::scope::{Scope, overlaps};

/// More scope entries than this on a wave-0 task is a finding.
pub const WAVE_ZERO_MAX_SCOPE: usize = 8;
/// More criteria than this on a wave-0 task is a finding.
pub const WAVE_ZERO_MAX_CRITERIA: usize = 6;
/// Dependents that make a task a hub.
pub const HUB_MIN_DEPENDENTS: usize = 5;

/// What the context findings read besides the plan.
#[derive(Clone, Copy, Debug)]
pub struct ContextInputs<'a> {
    /// Predicted peak context tokens per task key (the calibration's; empty while inactive).
    pub predicted_ctx: &'a BTreeMap<String, u64>,
    /// Task key pairs (a, b) the optimizer suggests merging (b into a).
    pub fuse_candidates: &'a [(String, String)],
    /// The context cap in tokens; `None` while the parameter is inactive.
    pub context_cap_tokens: Option<u64>,
    /// Codes it names block.
    pub policy: &'a LintPolicy,
}

fn criteria(t: &PlannedTask) -> usize {
    t.criteria.as_ref().map_or(0, Vec::len)
}

fn scopes_overlap(a: &PlannedTask, b: &PlannedTask) -> bool {
    match (
        Scope::parse(&a.write_scope, false),
        Scope::parse(&b.write_scope, false),
    ) {
        (Ok(x), Ok(y)) => overlaps(&x, &y),
        // An unparsable scope (plan check reports it): compare the entries as written.
        _ => a.write_scope.iter().any(|p| b.write_scope.contains(p)),
    }
}

pub fn context_findings(plan: &PlanFile, inputs: &ContextInputs<'_>) -> Vec<Finding> {
    let mut first: BTreeMap<&str, &PlannedTask> = BTreeMap::new();
    let mut order: Vec<&PlannedTask> = Vec::new();
    for t in &plan.tasks {
        if !first.contains_key(t.key.as_str()) {
            first.insert(t.key.as_str(), t);
            order.push(t);
        }
    }
    let finding = |code: FindingCode, keys: Vec<String>, message: String| Finding {
        blocking: inputs.policy.block.contains(&code.name()),
        code,
        keys,
        message,
    };
    let mut out = Vec::new();
    let cap = inputs.context_cap_tokens;
    let ctx = |k: &str| inputs.predicted_ctx.get(k).copied();

    if let Some(cap) = cap {
        for t in &order {
            if let Some(c) = ctx(&t.key).filter(|c| *c > cap) {
                let n = criteria(t);
                let how = if n > 1 {
                    format!("split it at criterion boundaries ({n} criteria)")
                } else {
                    "split it".to_owned()
                };
                out.push(finding(
                    FindingCode::LongSession,
                    vec![t.key.clone()],
                    format!(
                        "task {} is predicted to peak at {c} context tokens, over the {cap} cap: {how}",
                        t.key
                    ),
                ));
            }
        }

        let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
        for t in &order {
            for d in &t.depends_on_keys {
                if first.contains_key(d.as_str()) {
                    pairs.insert((d.clone(), t.key.clone()));
                }
            }
        }
        pairs.extend(inputs.fuse_candidates.iter().cloned());
        let pos: BTreeMap<&str, usize> = order
            .iter()
            .enumerate()
            .map(|(i, t)| (t.key.as_str(), i))
            .collect();
        let mut pairs: Vec<(String, String)> = pairs
            .into_iter()
            .filter(|(a, b)| a != b && pos.contains_key(a.as_str()) && pos.contains_key(b.as_str()))
            .collect();
        pairs.sort_by_key(|(a, b)| (pos[a.as_str()], pos[b.as_str()]));
        for (a, b) in pairs {
            let (Some(ca), Some(cb)) = (ctx(&a), ctx(&b)) else {
                continue;
            };
            let sum = ca.saturating_add(cb);
            if sum >= cap || !scopes_overlap(first[a.as_str()], first[b.as_str()]) {
                continue;
            }
            out.push(finding(
                FindingCode::FusableChain,
                vec![a.clone(), b.clone()],
                format!(
                    "tasks {a} and {b} share scope and together peak at about {sum} context tokens, under the {cap} cap: fusing them keeps one warm context and saves a session's cache write"
                ),
            ));
        }
    }

    for t in order.iter().filter(|t| t.depends_on_keys.is_empty()) {
        let (s, c) = (t.write_scope.len(), criteria(t));
        if s > WAVE_ZERO_MAX_SCOPE || c > WAVE_ZERO_MAX_CRITERIA {
            out.push(finding(
                FindingCode::WaveZeroTooBig,
                vec![t.key.clone()],
                format!(
                    "wave-0 task {} has {s} scope entries and {c} criteria (at most {WAVE_ZERO_MAX_SCOPE} and {WAVE_ZERO_MAX_CRITERIA}): everything after it waits, split it",
                    t.key
                ),
            ));
        }
    }

    for t in &order {
        let dependents = order
            .iter()
            .filter(|o| o.depends_on_keys.iter().any(|d| d == &t.key))
            .count();
        if dependents >= HUB_MIN_DEPENDENTS {
            out.push(finding(
                FindingCode::HighFanoutHub,
                vec![t.key.clone()],
                format!(
                    "task {} has {dependents} dependents: pin its scope completely and keep its estimate within the session cap",
                    t.key
                ),
            ));
        }
    }
    out
}
