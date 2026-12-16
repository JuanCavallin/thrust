//! `thrust plan lint`: the planner lints of spec 4 (exit 1 on any error lint), with the cached
//! architecture map for contracts, hot files and churn when there is one.
//!
//! Lint never builds a map (that is `map arch`'s job) and never creates the DB: without a DB
//! or outside a repository it lints with no map and no history. Lint messages name task keys
//! and signatures from the plan file, so the text form prints them only inside the untrusted
//! block; the counts stay outside.

use thrust_core::planlint::Severity;
use thrust_core::sim::estimate::Priors;

use crate::cli::*;
use crate::service::calibrate::{RepoFacts, lint_out};

impl Cx {
    pub(in crate::cli) fn plan_lint(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let plan = load_plan(&file)?;
        let (repo, priors) = self.plan_context(false)?;
        let r = lint_out(&plan, &repo, &priors);
        let code = if r.ok { 0 } else { 1 };
        e.with(
            &r,
            || {
                let map = if r.arch_map { "cached" } else { "none" };
                if r.lints.is_empty() {
                    return format!(
                        "plan lint clean: {} tasks (architecture map: {map})",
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
                    "plan lint: {} errors, {} warnings (architecture map: {map})\n{}",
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
        if !build && !db_path().exists() {
            return Ok((RepoFacts::default(), Priors::default()));
        }
        let svc = self.svc()?;
        let map = if build {
            Some(svc.arch_map(&repo.toplevel, false)?)
        } else {
            svc.arch_map_cached(&repo.toplevel)?
        };
        let priors = svc.calibrate_priors(&repo.key)?;
        Ok((RepoFacts::from_map(map.as_ref()), priors))
    }
}

/// `CRITERION_WITHOUT_TEST`, as the JSON spells it.
fn lint_code(c: thrust_core::planlint::LintCode) -> String {
    serde_json::to_value(c)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}
