//! `thrust plan lint [--write]`: the planner lints of spec 4 (exit 1 on any error lint), with the
//! cached architecture map for contracts, hot files and churn when there is one, and the repo's
//! learned needed pairs (`.thrust/learned.json` merged with the misses its boards recorded).
//! `--write` updates `.thrust/learned.json` first, for the person to commit.
//!
//! Lint never builds a map (that is `map arch`'s job) and never creates the DB: without a DB
//! or outside a repository it lints with no map and no history. Lint messages name task keys
//! and signatures from the plan file, so the text form prints them only inside the untrusted
//! block; the counts stay outside.

use thrust_core::planlint::Severity;
use thrust_core::sim::estimate::Priors;

use crate::cli::*;
use thrust_core::router::TierAdvice;

use crate::service::calibrate::{RepoFacts, RouteTuning, lint_out, tier_advice};

impl Cx {
    pub(in crate::cli) fn plan_lint(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let plan = load_plan(&file)?;
        // `--write` first records what the repo learned into `.thrust/learned.json`.
        if self.a.has("write")
            && db_path().exists()
            && let Some(r) = self.repo()?.cloned()
        {
            self.svc()?.refresh_learned(&r)?;
        }
        let (repo, priors) = self.plan_context(false)?;
        let mut r = lint_out(&plan, &repo, &priors);
        r.tier_suggestions = self.plan_tier_advice(&plan)?;
        let code = if r.ok { 0 } else { 1 };
        e.with(
            &r,
            || {
                let map = if r.arch_map { "cached" } else { "none" };
                let tiers = tier_text(&r.tier_suggestions);
                if r.lints.is_empty() {
                    return format!(
                        "plan lint clean: {} tasks (architecture map: {map}){tiers}",
                        plan.tasks.len()
                    );
                }
                let items: Vec<String> = r
                    .lints
                    .iter()
                    .map(|l| {
                        let sev = match l.severity {
                            Severity::Error => "error",
                            Severity::Warn => "warn",
                        };
                        format!("{sev} {}: {}", lint_code(l.code), l.message)
                    })
                    .collect();
                format!(
                    "plan lint: {} errors, {} warnings (architecture map: {map})\n{}{tiers}",
                    r.errors,
                    r.warnings,
                    untrusted(&items, output::Cap::ALL)
                )
            },
            code,
        )
    }

    /// The repo facts and history priors for a plan command. `build` lets a missing map be
    /// built (route); otherwise only the cache is read (lint). Without a repository there is
    /// neither; without a DB there is no cache or history, and lint does not create one.
    pub(in crate::cli) fn plan_context(
        &self,
        build: bool,
    ) -> Result<(RepoFacts, Priors), CliError> {
        let Some(repo) = self.repo()?.cloned() else {
            return Ok((RepoFacts::default(), Priors::default()));
        };
        let structure = crate::service::structure::load(&repo.toplevel).map_err(|msg| {
            // The message quotes keys of the file.
            let msg = if self.a.has("json") {
                msg
            } else {
                untrusted(&[msg], output::Cap::ALL)
            };
            board_err(Code::Invalid, msg)
        })?;
        if !build && !db_path().exists() {
            // No history, but the committed learned pairs and structure guide still count.
            let facts = RepoFacts {
                structure,
                learned: crate::service::learned::load(&repo.toplevel),
                ..RepoFacts::default()
            };
            return Ok((facts, Priors::default()));
        }
        let svc = self.svc()?;
        let map = if build {
            Some(svc.arch_map(&repo.toplevel, false)?)
        } else {
            svc.arch_map_cached(&repo.toplevel)?
        };
        let priors = svc.calibrate_priors(&repo.key)?;
        let mut facts = RepoFacts::from_map(map.as_ref());
        facts.learned = Some(svc.learned_pairs(&repo)?);
        facts.structure = structure;
        crate::service::structure::add_unmapped(&repo.toplevel, &mut facts)?;
        Ok((facts, priors))
    }

    /// The tier router's suggestions for `plan` from this repo's outcomes; none without a
    /// repository or a DB (never created here) or below the router's sample thresholds.
    pub(in crate::cli) fn plan_tier_advice(
        &self,
        plan: &thrust_core::plan::PlanFile,
    ) -> Result<Vec<TierAdvice>, CliError> {
        let Some(repo) = self.repo()?.cloned() else {
            return Ok(Vec::new());
        };
        if !db_path().exists() {
            return Ok(Vec::new());
        }
        let history = self.svc()?.tier_history(&repo.key)?;
        Ok(tier_advice(plan, &history))
    }

    /// The registry's active `route.*` and `cost.*` parameters and the repo's context failure
    /// curve for `plan route`; today's route (no repository, or nothing active or recorded).
    /// The DB is never created: without one only the registry file is read.
    pub(in crate::cli) fn plan_route_tuning(
        &self,
        plan: &thrust_core::plan::PlanFile,
    ) -> Result<RouteTuning, CliError> {
        let Some(repo) = self.repo()?.cloned() else {
            return Ok(RouteTuning::default());
        };
        if !db_path().exists() {
            return Ok(RouteTuning::from_registry(&repo.toplevel));
        }
        Ok(self.svc()?.route_tuning(&repo.toplevel, &repo.key, plan)?)
    }
}

/// The tier suggestions as text lines after a leading newline (task keys inside the untrusted
/// block), or nothing.
pub(in crate::cli) fn tier_text(advice: &[TierAdvice]) -> String {
    if advice.is_empty() {
        return String::new();
    }
    let items: Vec<String> = advice
        .iter()
        .map(|a| {
            let s = &a.suggestion;
            let effort = s
                .effort
                .as_deref()
                .map(|e| format!(" {e}"))
                .unwrap_or_default();
            let model = s
                .model
                .as_deref()
                .map(|m| format!(" on {m}"))
                .unwrap_or_default();
            format!(
                "{}: tier {}{effort}{model} (plan {}), first try {}/{} similar past tasks",
                a.key,
                s.tier,
                a.plan_tier.as_deref().unwrap_or("unset"),
                (s.first_try_rate * s.samples as f64).round() as usize,
                s.samples
            )
        })
        .collect();
    format!(
        "\ntier router: {} suggestions\n{}",
        advice.len(),
        untrusted(&items, output::Cap::ALL)
    )
}

/// `CRITERION_WITHOUT_TEST`, as the JSON spells it.
fn lint_code(c: thrust_core::planlint::LintCode) -> String {
    serde_json::to_value(c)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}
