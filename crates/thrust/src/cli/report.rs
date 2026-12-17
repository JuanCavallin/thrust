//! `thrust board report [--board <id>] [--json]`: the board's retrospective (see
//! `docs/measurement.md`). Numbers and generated ids print plainly; task keys and outcome reasons
//! are planner and process text, so they go in the untrusted block.

use crate::cli::*;
use crate::service::BoardReport;
use crate::service::report::{Lost, Segment, Tokens};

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
    let block = untrusted(&items, Cap::ALL);
    if !block.is_empty() {
        lines.push(block);
    }
    lines.join("\n")
}

impl Cx {
    pub(super) fn board_report(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let r = svc.report(&id)?;
        e.ok(&r, || report_text(&r))
    }
}
