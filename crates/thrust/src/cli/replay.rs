//! `thrust board replay [<boardId>] [--policy <p>] [--json]`: the board's recorded run replayed
//! in sim under the recorded policy and under a variant (default: drop compile-only edges),
//! side by side. Numbers print plainly; task keys are planner text, so the critical paths go in
//! the untrusted block.

use crate::cli::*;
use crate::service::replay::{BoardReplay, parse_policy};
use thrust_core::sim::replay::{DropEdges, GateMode, ReplayPolicy, ReplayReport};

fn policy_text(p: &ReplayPolicy) -> String {
    let workers = if p.workers == 0 {
        "recorded".to_owned()
    } else {
        p.workers.to_string()
    };
    let drop = match p.drop_edges {
        DropEdges::None => "none",
        DropEdges::CompileOnly => "compile-only",
        DropEdges::All => "all",
    };
    let gate = match p.gate {
        GateMode::Serial => "serial",
        GateMode::Batch => "batch",
        GateMode::Tiered => "tiered",
    };
    format!("workers {workers}, dropped edges {drop}, gate {gate}")
}

fn replay_text(r: &BoardReplay) -> String {
    let (a, b) = (&r.recorded.report, &r.variant.report);
    let row = |name: &str, f: &dyn Fn(&ReplayReport) -> String| {
        format!("  {name:<20} {:>12} {:>12}", f(a), f(b))
    };
    let mut lines = vec![format!("replay of board {}", r.board_id)];
    lines.push(match r.measured_min {
        Some(m) => format!("measured makespan: {m:.1} min"),
        None => "measured makespan: nothing ran".to_owned(),
    });
    // Older boards have no plan.forecast event: leave the line out rather than print a gap.
    if let Some(f) = r.forecast {
        lines.push(format!(
            "plan forecast: P50 {:.1} min, P80 {:.1} min",
            f.p50_min, f.p80_min
        ));
    }
    lines.push(format!(
        "recorded policy: {}",
        policy_text(&r.recorded.policy)
    ));
    lines.push(format!(
        "variant policy:  {}",
        policy_text(&r.variant.policy)
    ));
    lines.push(format!("  {:<20} {:>12} {:>12}", "", "recorded", "variant"));
    lines.push(row("workers", &|x| x.workers.to_string()));
    lines.push(row("tasks", &|x| x.tasks.to_string()));
    lines.push(row("edges (dropped)", &|x| {
        format!("{} ({})", x.edges, x.dropped_edges)
    }));
    lines.push(row("makespan min", &|x| format!("{:.1}", x.makespan_min)));
    lines.push(row("critical path min", &|x| {
        format!("{:.1}", x.critical_path_min)
    }));
    lines.push(row("queue wait min", &|x| {
        format!("{:.1}", x.queue_wait_min)
    }));
    lines.push(row("ready wait min", &|x| {
        format!("{:.1}", x.ready_wait_min)
    }));
    lines.push(row("idle worker min", &|x| {
        format!("{:.1}", x.idle_worker_min)
    }));
    let paths = vec![
        format!("recorded critical path: {}", a.critical_path.join(" > ")),
        format!("variant critical path: {}", b.critical_path.join(" > ")),
    ];
    let block = untrusted(&paths, Cap::DEFAULT);
    if !block.is_empty() {
        lines.push(block);
    }
    lines.join("\n")
}

impl Cx {
    pub(super) fn board_replay(&self, e: &Emit) -> Out {
        let variant = match self.a.value("policy") {
            Some(p) => parse_policy(p)?,
            None => ReplayPolicy {
                drop_edges: DropEdges::CompileOnly,
                ..ReplayPolicy::default()
            },
        };
        let svc = self.svc()?;
        let id = match self.a.pos.get(2).filter(|s| !s.is_empty()) {
            Some(id) => svc.resolve_board("", Some(id))?.id,
            None => self.board_id(&svc)?,
        };
        let r = svc.replay(&id, &variant)?;
        e.ok(&r, || replay_text(&r))
    }
}
