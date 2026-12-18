//! Preflight at `plan apply` and `board start`: the plan's lints (the lint service's, with the
//! repo facts and history priors), the repo's lint policy (`.thrust/lint-policy.json`, absent
//! means empty), the runner's session cap and the context findings, folded into one verdict.
//!
//! A `Block` verdict refuses `plan apply --yes` and `board start` unless `--override` names
//! every blocking code; an override is recorded as a `board.override` event. `plan apply --yes`
//! also records a `plan.forecast` event (`data.p50`, `data.p80` in minutes, the route and its
//! workers) so `board report` and `board replay` can compare it with the measured wall.
//!
//! The context findings read the token calibration's predicted peak context (empty while it is
//! inactive), the optimizer's merge suggestions as fuse candidates and the context cap from
//! `THRUST_PREFLIGHT_CONTEXT_CAP` (tokens; unset means no cap, so no context-size findings).

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;
use serde_json::json;
use thrust_core::optimize::Suggestion;
use thrust_core::plan::PlanFile;
use thrust_core::preflight::{
    ContextInputs, Finding, LintPolicy, Preflight, Verdict, context_findings, preflight,
};
use thrust_core::sim::estimate::Priors;
use thrust_core::sim::{Route, RouteReport};
use thrust_store::EventType;

use super::backtest::{SESSION_CAP_MIN, read_policy};
use super::calibrate::{RepoFacts, lint_out};
use super::{BoardError, Code, Result, Service};

/// The context cap in tokens, while the tuning registry has no such parameter.
pub const CONTEXT_CAP_ENV: &str = "THRUST_PREFLIGHT_CONTEXT_CAP";

/// The preflight of a plan, with the overrides that were given.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightOut {
    #[serde(flatten)]
    pub preflight: Preflight,
    /// The blocking codes, sorted.
    pub blocking: Vec<String>,
    /// The codes `--override` named.
    pub overrides: Vec<String>,
}

impl PreflightOut {
    /// Refuses a `Block` verdict whose blocking codes `--override` does not all name.
    pub fn check(&self, what: &str) -> Result<()> {
        if self.preflight.verdict != Verdict::Block {
            return Ok(());
        }
        let given: BTreeSet<&str> = self.overrides.iter().map(String::as_str).collect();
        let missing: Vec<&str> = self
            .blocking
            .iter()
            .map(String::as_str)
            .filter(|c| !given.contains(c))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(BoardError::new(
            Code::Conflict,
            format!(
                "preflight blocks {what}: {} (the repo's lint policy blocks them); fix the plan or pass --override {}",
                missing.join(", "),
                self.blocking.join(",")
            ),
        ))
    }

    /// Overrides were needed: the verdict blocked and every blocking code was overridden.
    pub fn overridden(&self) -> bool {
        self.preflight.verdict == Verdict::Block && !self.blocking.is_empty()
    }
}

/// `--override CODE,...` as codes: trimmed, upper-cased, empty entries dropped.
pub fn parse_overrides(values: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = values
        .iter()
        .flat_map(|v| v.split(','))
        .map(|c| c.trim().to_ascii_uppercase())
        .filter(|c| !c.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The context cap from [`CONTEXT_CAP_ENV`]; `None` when unset or not a positive integer.
pub fn context_cap_tokens() -> Option<u64> {
    std::env::var(CONTEXT_CAP_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
}

/// The fuse candidates of the optimizer's suggestions: its merges.
pub fn fuse_candidates(suggestions: &[Suggestion]) -> Vec<(String, String)> {
    suggestions
        .iter()
        .filter_map(|s| match s {
            Suggestion::Merge { a, b, .. } => Some((a.clone(), b.clone())),
            _ => None,
        })
        .collect()
}

/// The `plan.forecast` payload of a route: the chosen route's P50 and P80 in minutes.
pub fn forecast_data(report: &RouteReport) -> serde_json::Value {
    let (route, workers, f) = match &report.route {
        Route::Single => ("single", 1, Some(&report.single)),
        Route::Board { workers } => (
            "board",
            *workers,
            report.boards.iter().find(|f| f.workers == *workers),
        ),
        Route::Skeleton { workers, .. } => (
            "skeleton",
            *workers,
            report.boards.iter().find(|f| f.workers == *workers),
        ),
    };
    let f = f.unwrap_or(&report.single);
    json!({"route": route, "workers": workers, "p50": f.p50, "p80": f.p80})
}

/// What preflight reads besides the plan.
pub struct PreflightInputs<'a> {
    pub facts: &'a RepoFacts,
    pub priors: &'a Priors,
    /// The repo's toplevel, for the lint policy; `None` reads no policy.
    pub root: Option<&'a Path>,
    /// The repo key, for the token calibration; `None` predicts no context.
    pub repo_key: Option<&'a str>,
    pub fuse: &'a [(String, String)],
    pub overrides: Vec<String>,
}

impl Service<'_> {
    /// Runs preflight over `plan`: lints, policy, session cap and context findings.
    pub fn plan_preflight(
        &self,
        plan: &PlanFile,
        inp: PreflightInputs<'_>,
    ) -> Result<PreflightOut> {
        let policy = match inp.root {
            Some(r) => read_policy(r)?,
            None => LintPolicy::default(),
        };
        let lints = lint_out(plan, inp.facts, inp.priors).lints;
        let mut pf = preflight(plan, &lints, &policy, Some(SESSION_CAP_MIN));
        let predicted = match inp.repo_key {
            Some(k) => self.token_calibration(k)?.predicted_ctx(plan),
            None => Default::default(),
        };
        let extra: Vec<Finding> = context_findings(
            plan,
            &ContextInputs {
                predicted_ctx: &predicted,
                fuse_candidates: inp.fuse,
                context_cap_tokens: context_cap_tokens(),
                policy: &policy,
            },
        );
        pf.findings.extend(extra);
        pf.verdict = if pf.findings.iter().any(|f| f.blocking) {
            Verdict::Block
        } else if pf.findings.is_empty() {
            Verdict::Pass
        } else {
            Verdict::Warn
        };
        let blocking: BTreeSet<String> = pf
            .findings
            .iter()
            .filter(|f| f.blocking)
            .map(|f| f.code.name())
            .collect();
        Ok(PreflightOut {
            preflight: pf,
            blocking: blocking.into_iter().collect(),
            overrides: inp.overrides,
        })
    }

    /// Records the overrides of a blocked preflight on `board_id` (`board.override`).
    pub fn record_override(
        &self,
        board_id: &str,
        out: &PreflightOut,
        via: &str,
        session: Option<&str>,
    ) -> Result<()> {
        self.tx(|tx| {
            Self::event(
                tx,
                board_id,
                EventType::BoardOverride,
                json!({"via": via, "codes": out.blocking, "verdict": "block"}),
                None,
                session,
            )?;
            Ok(())
        })
    }

    /// Records the plan's forecast on `board_id` (`plan.forecast`, minutes).
    pub fn record_forecast(&self, board_id: &str, data: serde_json::Value) -> Result<()> {
        self.tx(|tx| {
            Self::event(tx, board_id, EventType::PlanForecast, data, None, None)?;
            Ok(())
        })
    }

    /// `board start` with preflight: a board that is not running yet runs preflight over its
    /// tasks' plans first and refuses a block that `overrides` does not cover; once the board
    /// has started, an override is recorded. A running board just starts.
    pub fn start_checked(
        &self,
        id: &str,
        inp: PreflightInputs<'_>,
        session: Option<&str>,
    ) -> Result<(super::BoardView, Option<PreflightOut>)> {
        let view = self.show(id)?;
        if view.board.status == thrust_core::state::BoardStatus::Running {
            return Ok((self.start(id)?, None));
        }
        let plan = PlanFile {
            request: None,
            verify: view
                .board
                .verify
                .as_ref()
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                }),
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: view.tasks.iter().map(|t| t.plan_or_fallback()).collect(),
        };
        let out = self.plan_preflight(&plan, inp)?;
        out.check("board start")?;
        let started = self.start(id)?;
        if out.overridden() {
            self.record_override(id, &out, "board.start", session)?;
        }
        Ok((started, Some(out)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_parse_and_cover() {
        assert_eq!(
            parse_overrides(&["tier_missing, NO_CRITERIA", "", "TIER_MISSING"]),
            vec!["NO_CRITERIA".to_owned(), "TIER_MISSING".to_owned()]
        );
        let out = PreflightOut {
            preflight: Preflight {
                verdict: Verdict::Block,
                findings: Vec::new(),
            },
            blocking: vec!["A".into(), "B".into()],
            overrides: vec!["A".into()],
        };
        let err = out.check("board start").unwrap_err();
        assert_eq!(err.code, Code::Conflict);
        assert!(err.message.contains("--override A,B"), "{}", err.message);
        let ok = PreflightOut {
            overrides: vec!["A".into(), "B".into()],
            ..out
        };
        assert!(ok.check("board start").is_ok());
        assert!(ok.overridden());
    }
}
