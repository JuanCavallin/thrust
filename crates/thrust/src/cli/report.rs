//! `thrust board report`: what landed and failed on the board, from its outcome records.

use crate::cli::*;
use crate::service::BoardReport;

/// The report as text: totals, then one line per outcome; reasons are another process's text
/// (git output, verify tails), so they go in the untrusted block.
fn report_text(r: &BoardReport) -> String {
    let t = &r.totals;
    let mut lines = vec![format!("board {} {}", r.board_id, r.status.as_str())];
    lines.push(format!("{} landed, {} failed", t.landed, t.failed));
    let tries = format!("{} gate attempts, {} retried", t.attempts, t.retried);
    lines.push(tries);
    if t.tokens_in + t.tokens_out > 0 || t.cost_usd.is_some() {
        let cost = match t.cost_usd {
            Some(c) => format!(", ${c:.2}"),
            None => String::new(),
        };
        let (tin, tout) = (t.tokens_in, t.tokens_out);
        lines.push(format!("spend: {tin} tokens in, {tout} out{cost}"));
    }
    if r.outcomes.is_empty() {
        lines.push("no outcomes yet".to_owned());
    }
    for o in &r.outcomes {
        let (id, outcome, n) = (&o.task_id, o.outcome, o.attempts);
        lines.push(format!("{id}  {outcome}  attempts {n}"));
    }
    let items: Vec<String> = r
        .outcomes
        .iter()
        .map(|o| match &o.reason {
            Some(why) => format!("{} ({}): {why}", o.task_id, o.key),
            None => format!("{}: {}", o.task_id, o.key),
        })
        .collect();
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
