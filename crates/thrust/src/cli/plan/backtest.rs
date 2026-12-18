//! `thrust plan backtest [--threshold P] [--write-policy] [--json]`: the current lints and
//! preflight findings replayed over every stored board plan of the repo (every board outside a
//! repository), each rule scored against what became of the tasks it flagged, and the whole
//! plan's score checked against the board outcomes.
//!
//! It never changes a rule's severity: `--write-policy` alone writes `.thrust/lint-policy.json`
//! with the lint codes that clear the threshold. Without a DB there is nothing to backtest and
//! the DB is not created. Rule codes and board ids are the tool's own words and print as they
//! are.

use crate::cli::*;
use crate::service::backtest::{
    BacktestOut, DEFAULT_THRESHOLD, MIN_PROXY_BOARDS, MIN_RULE_SAMPLES, SESSION_CAP_MIN,
    write_policy,
};

impl Cx {
    pub(in crate::cli) fn plan_backtest(&self, e: &Emit) -> Out {
        let threshold = match self.a.value("threshold") {
            None => DEFAULT_THRESHOLD,
            Some(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|p| (0.0..=1.0).contains(p))
                .ok_or_else(|| usage("--threshold must be a precision from 0 to 1"))?,
        };
        if !db_path().exists() {
            return Err(board_err(
                Code::NotFound,
                "no board database: nothing to backtest",
            ));
        }
        let repo = self.repo()?.cloned();
        let svc = self.svc()?;
        let mut r = svc.backtest(
            repo.as_ref().map(|r| r.key.as_str()),
            threshold,
            Some(SESSION_CAP_MIN),
        )?;
        if self.a.has("write-policy") {
            let repo = self.need_repo()?;
            r.policy_written = Some(write_policy(&repo.toplevel, &r.qualifying)?);
        }
        e.ok(&r, || backtest_text(&r))
    }
}

fn pct(p: Option<f64>) -> String {
    p.map_or("-".to_owned(), |p| format!("{:.0}%", p * 100.0))
}

fn backtest_text(r: &BacktestOut) -> String {
    let mut lines = vec![format!(
        "plan backtest: {} boards, {} tasks, {} with a bad outcome (scope miss, fix task or red gate); error threshold precision {:.2} over {MIN_RULE_SAMPLES}+ flagged tasks",
        r.input.len(),
        r.tasks,
        r.bad_tasks,
        r.threshold
    )];
    for x in &r.rules {
        let verdict = if x.clears {
            "clears: error"
        } else if x.too_few {
            "too few samples to judge: warning"
        } else {
            "warning"
        };
        lines.push(format!(
            "  {}{}: n={} flagged on {} boards, {} bad (scope {}, fix {}, red {}), precision {}, recall {} - {verdict}",
            x.code,
            if x.lint { "" } else { " (preflight)" },
            x.flagged,
            x.boards,
            x.bad,
            x.scope_misses,
            x.fix_tasks,
            x.red_gates,
            pct(x.precision),
            pct(x.recall),
        ));
    }
    if r.rules.is_empty() {
        lines.push("  no rule fired on any stored plan".to_owned());
    }
    let p = &r.plans;
    let rho = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v:.2}"));
    lines.push(format!(
        "plan score vs outcomes over {} boards: rho fix share {}, lost minutes {}, forecast error {}",
        p.boards,
        rho(p.rho_fix_share),
        rho(p.rho_lost),
        rho(p.rho_forecast_error)
    ));
    match &p.reason {
        None => lines.push("proxy_valid=true".to_owned()),
        Some(why) => lines.push(format!(
            "proxy_valid=false: {why} (needs {MIN_PROXY_BOARDS}+ boards and |rho| >= 0.3); tuning the planner against this score is unjustified"
        )),
    }
    lines.push(match (&r.policy_written, r.qualifying.is_empty()) {
        (Some(path), _) => format!(
            "wrote {path}: block {}",
            if r.qualifying.is_empty() {
                "nothing".to_owned()
            } else {
                r.qualifying.join(", ")
            }
        ),
        (None, true) => "no lint clears the threshold; severities unchanged".to_owned(),
        (None, false) => format!(
            "clear the threshold: {} (--write-policy to block them; severities unchanged)",
            r.qualifying.join(", ")
        ),
    });
    let frozen: Vec<String> = r
        .input
        .iter()
        .map(|b| format!("{}@{}", b.board_id, b.through_seq))
        .collect();
    lines.push(format!("input: {}", frozen.join(" ")));
    lines.join("\n")
}
