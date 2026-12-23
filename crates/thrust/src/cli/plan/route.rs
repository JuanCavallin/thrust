//! `thrust plan route`: the route (single, board or skeleton), P50/P80 per worker count, the
//! critical path, speedup, reasons and optimizer suggestions (spec 3 and 4).
//!
//! The plan must pass `plan check`. Estimates come from the task's `estimate`, else from priors
//! calibrated on this repo's finished tasks; coupling and contracts from the architecture map,
//! built when the cache has none. Reasons carry numbers only and print as they are; the critical
//! path, deferred keys and suggestions name task keys and print inside the untrusted block.

use serde::Serialize;
use thrust_core::optimize::Suggestion;
use thrust_core::sim::{Bottleneck, Forecast, Route};

use crate::cli::*;
use crate::service::calibrate::{
    EstimateSource, MAX_RUNS, MAX_WORKERS, RouteOpts, RouteOut, merge_batch, route_out,
};

impl Cx {
    pub(in crate::cli) fn plan_route(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let mut opts = self.route_opts()?;
        let plan = load_plan(&file)?;
        // A new board approves its merges automatically, so they batch.
        opts.merge_batch = merge_batch(self.repo()?.map(|r| r.toplevel.as_path()));
        let (repo, priors) = self.plan_context(true)?;
        let tuning = self.plan_route_tuning(&plan)?;
        let mut r = route_out(&plan, &repo, &priors, opts, &tuning, self.fold_case())?;
        r.tier_suggestions = self.plan_tier_advice(&plan)?;
        e.ok(&r, || route_text(&r))
    }

    fn route_opts(&self) -> Result<RouteOpts, CliError> {
        let mut o = RouteOpts::default();
        if let Some(s) = self.a.value("workers-max") {
            o.max_workers = s
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=MAX_WORKERS).contains(n))
                .ok_or_else(|| usage(format!("--workers-max must be 1 to {MAX_WORKERS}")))?;
        }
        if let Some(s) = self.a.value("runs") {
            o.runs = s
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=MAX_RUNS).contains(n))
                .ok_or_else(|| usage(format!("--runs must be 1 to {MAX_RUNS}")))?;
        }
        if let Some(s) = self.a.value("seed") {
            o.seed = s
                .trim()
                .parse::<u64>()
                .map_err(|_| usage("--seed must be a non-negative integer"))?;
        }
        Ok(o)
    }
}

fn route_text(r: &RouteOut) -> String {
    let rep = &r.report;
    let mut lines = vec![match &rep.route {
        Route::Single => "route: one session".to_owned(),
        Route::Board { workers } => format!("route: board, {}", workers_word(*workers)),
        Route::Skeleton { workers, deferred } => format!(
            "route: skeleton board, {}, {} deferred",
            workers_word(*workers),
            deferred.len()
        ),
    }];
    lines.push(format!("one session: {}", forecast(&rep.single)));
    for f in &rep.boards {
        lines.push(format!(
            "board, {}: {}, {:.0}% busy{}",
            workers_word(f.workers),
            forecast(f),
            f.utilization * 100.0,
            match f.bottleneck {
                Some(Bottleneck::CriticalPath) => ", limited by the critical path",
                Some(Bottleneck::Workers) => ", limited by workers",
                Some(Bottleneck::MergeGate) => ", limited by the merge gate",
                None => "",
            }
        ));
    }
    lines.push(format!(
        "speedup {:.2}x; critical path {} tasks; max scope coupling {}",
        rep.speedup,
        rep.critical_path.len(),
        r.max_coupling
    ));
    lines.push(match r.merge_batch {
        0 | 1 => "merges: one task per check".to_owned(),
        n => format!("merges: up to {n} tasks per check"),
    });
    let count = |s: EstimateSource| r.estimates.values().filter(|e| e.source == s).count();
    lines.push(format!(
        "estimates: {} from the plan, {} blended with history, {} from history ({} finished tasks), {} default; architecture map: {}",
        count(EstimateSource::Plan),
        count(EstimateSource::Blended),
        count(EstimateSource::History),
        r.priors.samples,
        count(EstimateSource::Default),
        if r.arch_map { "yes" } else { "none" }
    ));
    if !r.tuned.is_empty() {
        // Registry values are numbers (`tuning::accepts`), so they print as they are.
        let set: Vec<String> = r.tuned.iter().map(|(k, v)| format!("{k} = {v}")).collect();
        lines.push(format!("tuning: {}", set.join(", ")));
    }
    lines.push("reasons:".to_owned());
    lines.extend(rep.reasons.iter().map(|s| format!("  {s}")));
    lines.push(match r.suggestions.len() {
        0 => "no optimizer suggestions".to_owned(),
        1 => "1 optimizer suggestion".to_owned(),
        n => format!("{n} optimizer suggestions"),
    });
    let mut items = vec![format!("critical path: {}", rep.critical_path.join(" -> "))];
    if let Route::Skeleton { deferred, .. } = &rep.route {
        items.push(format!("deferred: {}", deferred.join(", ")));
    }
    items.extend(r.suggestions.iter().map(suggestion));
    lines.push(untrusted(&items, output::Cap::ALL));
    lines.join("\n") + &super::lint::tier_text(&r.tier_suggestions)
}

fn workers_word(n: u32) -> String {
    if n == 1 {
        "1 worker".to_owned()
    } else {
        format!("{n} workers")
    }
}

fn forecast(f: &Forecast) -> String {
    format!(
        "P50 {:.0} min, P80 {:.0} min, {:.2}M tokens",
        f.p50,
        f.p80,
        f.tokens as f64 / 1e6
    )
}

/// A serialized enum's string (`criterion` for `SplitBy::Criterion`).
fn word(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn suggestion(s: &Suggestion) -> String {
    match s {
        Suggestion::Merge { a, b, gain_min } => {
            format!("merge {b} into {a}: P50 {gain_min:.1} min sooner")
        }
        Suggestion::Split { key, by, gain_min } => {
            format!("split {key} by {}: P50 {gain_min:.1} min sooner", word(by))
        }
        Suggestion::ToWave0 { key, reason } => format!("move {key} to wave 0: {reason}"),
        Suggestion::Serialize { a, b, coupling } => {
            format!("make {b} depend on {a}: scope coupling {coupling}")
        }
        Suggestion::FusePar { a, b, gain_min } => {
            format!(
                "fuse {a} and {b} into one task: one session less, P50 {gain_min:.1} min sooner"
            )
        }
    }
}
