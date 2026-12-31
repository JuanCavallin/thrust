//! `thrust board report [--board <id>] [--compare <board>] [--json]`: the board's retrospective
//! (see `docs/measurement.md`). Numbers, hashes and generated ids print plainly; task keys,
//! outcome reasons, test names and gate-rule command shapes are planner and process text, so they
//! go in the untrusted block.

use crate::cli::*;
use crate::service::BoardReport;
use crate::service::report::{
    CacheGroup, Comparison, ContextView, Counterfactuals, Drift, Lost, Segment, Spillover, Tokens,
    VerifierView,
};
use crate::service::unattended::goals::GoalStatus;

fn pct(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

fn tokens_line(t: &Tokens) -> String {
    let mut s = format!("tokens: {} in, {} out", t.input, t.output);
    match (t.cache_read, t.cache_read_rate) {
        (Some(r), Some(rate)) => s.push_str(&format!(", cache read {r} ({})", pct(rate))),
        (Some(r), None) => s.push_str(&format!(", cache read {r}")),
        _ => s.push_str(", cache read not recorded"),
    }
    if let Some(c) = t.cost_usd {
        s.push_str(&format!(", ${c:.2}"));
    }
    if let Some(c) = t.cost_estimated_usd {
        s.push_str(&format!(
            ", plus about ${c:.2} estimated for {} session(s) that reported no cost",
            t.cost_estimated_sessions
        ));
    }
    if t.cost_unknown_sessions > 0 {
        s.push_str(&format!(
            ", cost unknown for {} session(s)",
            t.cost_unknown_sessions
        ));
    }
    s
}

fn startup_line(t: &Tokens) -> String {
    let measured = t.startup + t.work;
    if t.startup_sessions == 0 || measured == 0 {
        return format!(
            "startup vs work: not measured (0 of {} sessions)",
            t.sessions
        );
    }
    let share = pct(t.startup as f64 / measured as f64);
    let (s, n) = (t.startup_sessions, t.sessions);
    format!(
        "startup vs work: {} / {} tokens ({share} startup) over {s} of {n} sessions",
        t.startup, t.work
    )
}

fn lost_line(l: &Lost) -> String {
    format!(
        "lost: {:.1} task-min (queue {:.1}, blocked {:.1}, failed {:.1}, merge {:.1}, retry {:.1}, paused {:.1}); person waits {:.1} min subtracted",
        l.total, l.queue, l.blocked, l.failed, l.merge, l.retry, l.paused, l.person_wait
    )
}

fn timeline(segs: &[Segment]) -> String {
    let parts: Vec<String> = segs
        .iter()
        .map(|s| {
            if s.min > 0.0 {
                format!("{} {:.1}", s.status.as_str(), s.min)
            } else {
                s.status.as_str().to_owned()
            }
        })
        .collect();
    parts.join(" > ")
}

/// The report as text: board lines, then two lines per task, then keys and reasons in the
/// untrusted block.
fn report_text(r: &BoardReport) -> String {
    let t = &r.totals;
    let mut head = format!("board {} {}", r.board_id, r.status.as_str());
    if let Some(w) = r.wall_min {
        head.push_str(&format!("  wall {w:.1} min"));
    }
    let mut lines = vec![head];
    lines.push(format!("{} landed, {} failed", t.landed, t.failed));
    lines.push(format!(
        "{} gate attempts, {} retried",
        t.attempts, t.retried
    ));
    lines.push(tokens_line(&r.tokens));
    lines.push(startup_line(&r.tokens));
    let f = &r.fix;
    let share = |v: Option<f64>| v.map_or_else(|| "-".to_owned(), pct);
    lines.push(format!(
        "fix share: {} fix tasks, {} of tokens, {} of work time",
        f.fix_tasks,
        share(f.tokens),
        share(f.minutes)
    ));
    lines.push(lost_line(&r.lost));
    let e = &r.estimate;
    match (e.ratio, e.mean_abs_pct) {
        (Some(ratio), Some(mape)) => lines.push(format!(
            "estimate error: {} tasks, {:.1} min estimated, {:.1} actual (x{ratio:.2}), mean |error| {mape:.1}%",
            e.tasks, e.estimate_min, e.actual_min
        )),
        _ => lines.push("estimate error: no done task with an estimate".to_owned()),
    }
    if let Some(f) = &r.forecast {
        let mut l = format!(
            "forecast: P50 {:.1} min, P80 {:.1} min",
            f.p50_min, f.p80_min
        );
        if let (Some(m), Some(e)) = (f.measured_min, f.error_pct) {
            let within = if f.within_p80 == Some(true) {
                "within"
            } else {
                "over"
            };
            l.push_str(&format!(
                "; measured {m:.1} min ({e:+.0}% vs P50, {within} P80)"
            ));
        }
        lines.push(l);
    }
    if let Some(i) = &r.idle {
        lines.push(format!(
            "idle capacity: {:.1} of {:.1} worker-min (dag-bound {:.1}, admission-bound {:.1}, paused {:.1})",
            i.idle_min, i.capacity_min, i.dag_bound, i.admission_bound, i.paused
        ));
    }
    if let Some(c) = &r.counterfactuals {
        lines.extend(counterfactual_lines(c));
    }
    lines.extend(cache_lines("cache by prefix", &r.cache.by_prefix));
    lines.extend(cache_lines("cache by gap", &r.cache.by_gap));
    lines.extend(context_lines(&r.context));
    let g = &r.reds;
    lines.push(format!(
        "red gates: {} (semantic {}, infra {}, format {}, outside scope {}, own test {}, unknown {})",
        g.runs, g.semantic, g.infra, g.format, g.outside_scope, g.own_test, g.unknown
    ));
    for red in &g.list {
        lines.push(format!(
            "  {} {} {}",
            red.at,
            red.task_id,
            red.class.as_str()
        ));
    }
    lines.extend(drift_lines(&r.drift));
    lines.push(spillover_line(&r.spillover));
    if let Some(v) = &r.verifier {
        lines.extend(verifier_lines(v));
    }
    lines.push(format!(
        "quarantine: {} flaky tests (names below)",
        r.quarantine.len()
    ));
    lines.push(format!(
        "gate rules: {} in force (shapes below)",
        r.gate_rules.len()
    ));
    if !r.goals.is_empty() {
        let met = r.goals.iter().filter(|g| g.status == GoalStatus::Met);
        lines.push(format!(
            "request goals: {} of {} met (names below)",
            met.count(),
            r.goals.len()
        ));
    }
    if let Some(c) = &r.comparison {
        lines.extend(comparison_lines(c));
    }
    if r.outcomes.is_empty() {
        lines.push("no outcomes yet".to_owned());
    }
    for task in &r.tasks {
        let mut l = format!("{}  {}", task.task_id, task.status.as_str());
        if let Some(o) = task.outcome {
            l.push_str(&format!(" {o}"));
        }
        if let Some(n) = task.attempts {
            l.push_str(&format!("  attempts {n}"));
        }
        if task.fix {
            l.push_str("  fix");
        }
        if let Some(w) = task.work_min {
            l.push_str(&format!("  work {w:.1} min"));
        }
        if let Some(est) = task.estimate_min {
            l.push_str(&format!("  est {est:.1}"));
            if let Some(p) = task.estimate_error_pct {
                l.push_str(&format!(" ({p:+.0}%)"));
            }
        }
        let tk = &task.tokens;
        if tk.input + tk.output > 0 {
            l.push_str(&format!("  tokens {}/{}", tk.input, tk.output));
        }
        if task.lost.total > 0.0 || task.lost.person_wait > 0.0 {
            let (lt, pw) = (task.lost.total, task.lost.person_wait);
            l.push_str(&format!("  lost {lt:.1}  person {pw:.1}"));
        }
        if let Some(s) = task.spillover.as_ref().filter(|s| s.total > 0) {
            l.push_str(&format!("  spill {}", s.total));
        }
        if let Some(v) = &task.verifier {
            l.push_str(&format!("  verifier {v}"));
        }
        lines.push(l);
        lines.push(format!("  {}", timeline(&task.timeline)));
    }
    let mut items: Vec<String> = r
        .tasks
        .iter()
        .map(|t| format!("{}: {}", t.task_id, t.key))
        .collect();
    items.extend(r.outcomes.iter().filter_map(|o| {
        o.reason
            .as_ref()
            .map(|why| format!("{} ({}): {why}", o.task_id, o.key))
    }));
    items.extend(r.spillover.top_paths.iter().map(|p| {
        format!(
            "spillover path {} ({} times, {} tasks)",
            p.path, p.count, p.tasks
        )
    }));
    items.extend(r.tasks.iter().filter_map(|t| {
        let s = t.spillover.as_ref().filter(|s| !s.paths.is_empty())?;
        Some(format!("spillover {}: {}", t.task_id, s.paths.join(", ")))
    }));
    if let Some(v) = &r.verifier {
        items.extend(v.list.iter().filter_map(|run| {
            let what = match (&run.reason, &run.error) {
                (Some(why), _) => why.clone(),
                (None, Some(e)) => e.clone(),
                (None, None) => return None,
            };
            let unmet = if run.unmet.is_empty() {
                String::new()
            } else {
                format!(" (unmet: {})", run.unmet.join(", "))
            };
            Some(format!(
                "verifier {} {}: {what}{unmet}",
                run.task_id, run.verdict
            ))
        }));
    }
    items.extend(
        r.quarantine
            .iter()
            .map(|f| format!("flaky {} ({}, {} gates)", f.test_id, f.task_id, f.gates)),
    );
    items.extend(r.gate_rules.iter().map(|g| {
        format!(
            "rule {} {} ({}, {} clean runs, {} tasks, {} strikes): {}",
            g.kind, g.verdict, g.source, g.clean_runs, g.tasks, g.strikes, g.shape
        )
    }));
    items.extend(r.goals.iter().map(|g| {
        let missing = g.missing.as_deref();
        let what = match (g.status, missing) {
            (GoalStatus::Met, _) => format!("met at {}", g.commit.as_deref().unwrap_or("?")),
            (GoalStatus::Open, None) => "not started".to_owned(),
            (GoalStatus::Open, Some(m)) => format!("not met: {m}"),
            (s, m) => format!("{}: {}", s.as_str(), m.unwrap_or("no note")),
        };
        format!("goal {} {}: {what}", g.id, g.title)
    }));
    let block = untrusted(&items, Cap::ALL);
    if !block.is_empty() {
        lines.push(block);
    }
    lines.join("\n")
}

fn counterfactual_lines(c: &Counterfactuals) -> Vec<String> {
    let mut lines = vec![format!(
        "what-ifs (simulated on real durations, {} workers, baseline {:.1} min):",
        c.workers, c.baseline_min
    )];
    for i in &c.items {
        let what = match i.kind.as_str() {
            "fuse" => format!("fuse {} short tasks", i.task_ids.len()),
            "split" => format!("split {} L/XL critical tasks", i.task_ids.len()),
            _ => format!("{} workers", i.workers),
        };
        let mut l = format!("  {what}: {:.1} min ({:+.1})", i.makespan_min, i.delta_min);
        if i.tokens_saved != 0 {
            l.push_str(&format!(", {:+} spin-up tokens saved", i.tokens_saved));
        }
        if !i.task_ids.is_empty() {
            l.push_str(&format!(" [{}]", i.task_ids.join(", ")));
        }
        lines.push(l);
    }
    lines
}

fn cache_lines(title: &str, groups: &[CacheGroup]) -> Vec<String> {
    let mut lines = vec![format!("{title}:")];
    for g in groups.iter().filter(|g| g.sessions > 0) {
        let rate = g.rate.map_or_else(|| "-".to_owned(), pct);
        lines.push(format!(
            "  {}: {rate} over {} of {} sessions",
            g.group, g.measured, g.sessions
        ));
    }
    if lines.len() == 1 {
        lines[0].push_str(" no sessions");
    }
    lines
}

fn context_lines(v: &ContextView) -> Vec<String> {
    let mut lines = vec![format!(
        "context by size decile: {} sessions with a peak context, {} unknown",
        v.known, v.unknown
    )];
    for d in &v.deciles {
        let wasted = match (d.wasted_turns, d.turns, d.wasted_rate) {
            (Some(w), Some(t), Some(rate)) => format!("wasted {w} of {t} turns ({})", pct(rate)),
            _ => "wasted unknown".to_owned(),
        };
        lines.push(format!(
            "  d{} {}-{} tokens: {} sessions, {wasted}, red {}",
            d.decile,
            d.ctx_min,
            d.ctx_max,
            d.sessions,
            pct(d.red_rate)
        ));
    }
    lines
}

fn drift_lines(d: &Drift) -> Vec<String> {
    let Some(rate) = d.rate else {
        return vec!["integration drift: no task reached the gate's verify".to_owned()];
    };
    let c = &d.by_class;
    let mut lines = vec![format!(
        "integration drift: {} of {} gated tasks ({}): semantic {}, infra {}, format {}, outside scope {}, own test {}, unknown {}; {} green on their own checks, {} red on the target too (not counted)",
        d.drifted,
        d.gated,
        pct(rate),
        c.semantic,
        c.infra,
        c.format,
        c.outside_scope,
        c.own_test,
        c.unknown,
        d.own_green,
        d.base_red
    )];
    for t in &d.list {
        lines.push(format!(
            "  {} {} {} (own check: {})",
            t.at,
            t.task_id,
            t.class.as_str(),
            t.own_check
        ));
    }
    lines
}

fn spillover_line(s: &Spillover) -> String {
    let Some(rate) = s.rate else {
        return "scope spillover: no task started".to_owned();
    };
    let below = if s.top_paths.is_empty() {
        ""
    } else {
        "; top paths below"
    };
    format!(
        "scope spillover: {} events over {} started tasks ({rate:.2} per task, {} affected): {} gate refusals, {} proposals outside scope, {} scope widenings{below}",
        s.total, s.tasks, s.affected, s.refusals, s.proposals, s.widenings
    )
}

/// The verifier's numbers: runs by verdict, then its first verdict of each task against how the
/// gate went. Each run's reason is in the untrusted block.
fn verifier_lines(v: &VerifierView) -> Vec<String> {
    let mut mean = v
        .mean_s
        .map_or_else(String::new, |s| format!(", mean {s:.1} s"));
    if let Some(c) = v.cost_usd {
        mean.push_str(&format!(", ${c:.2}"));
    }
    let below = if v
        .list
        .iter()
        .any(|r| r.reason.is_some() || r.error.is_some())
    {
        "; reasons below"
    } else {
        ""
    };
    let mut lines = vec![format!(
        "verifier (shadow, changes nothing): {} runs: {} pass, {} fail, {} unsure, {} without a verdict{mean}{below}",
        v.runs, v.pass, v.fail, v.unsure, v.errors
    )];
    let s = &v.score;
    if s.decided + s.pending > 0 {
        lines.push(format!(
            "  against the gate, first verdict per task: {} decided: flagged and red {}, flagged and green {}, clear and red {}, clear and green {}; {} not decided yet",
            s.decided, s.flagged_red, s.flagged_green, s.clear_red, s.clear_green, s.pending
        ));
    }
    lines
}

fn comparison_lines(c: &Comparison) -> Vec<String> {
    let mut lines = vec![format!(
        "compared with {}: {} paired tasks (bootstrap 95% CI, {} resamples, seed {})",
        c.other_board_id, c.pairs, c.resamples, c.seed
    )];
    for m in &c.metrics {
        let num = |v: Option<f64>| v.map_or_else(|| "-".to_owned(), |x| format!("{x:+.2}"));
        lines.push(format!(
            "  {}: median diff {} [{}, {}] over {} pairs ({} is better): {}",
            m.metric,
            num(m.median_diff),
            num(m.ci_low),
            num(m.ci_high),
            m.pairs,
            m.better,
            m.verdict
        ));
    }
    lines
}

impl Cx {
    pub(super) fn board_report(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let r = match self.a.nonempty("compare") {
            Some(other) => {
                let other = svc.resolve_board("", Some(other))?.id;
                svc.report_compare(&id, &other)?
            }
            None => svc.report(&id)?,
        };
        e.ok(&r, || report_text(&r))
    }
}
