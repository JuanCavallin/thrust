//! The shadow verifier in `board report`: the verdicts a fresh read-only session gave on the
//! board's tasks (`judge_shadow` rows of subject [`SUBJECT`], see `service::verifier`), counted by
//! verdict and set against what the merge gate decided. `docs/eval.md` defines each number.
//!
//! The section exists only when a verdict or a failed run was recorded: a board that ran without
//! the verifier reports exactly what it did before.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use thrust_core::outcome::Outcome;
use thrust_store::Conn;

use super::{Result, Task, TaskReport, r2};
use crate::service::verifier::{ERROR, SUBJECT};

/// One recorded run.
pub(super) struct Row {
    task_id: String,
    at: String,
    judged: String,
    detail: Value,
}

pub(super) fn load(c: &Conn, board_id: &str) -> Result<Vec<Row>> {
    let mut st = c.prepare(
        "SELECT task_id, judged, detail_json, at FROM judge_shadow
         WHERE board_id = ?1 AND subject = ?2 ORDER BY id",
    )?;
    let rows = st.query_map([board_id, SUBJECT], |r| {
        Ok(Row {
            task_id: r.get(0)?,
            judged: r.get(1)?,
            detail: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(Value::Null),
            at: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// What the verifier said on the board, and how it lines up with the gate.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifierView {
    /// Runs recorded: a verdict or an error each.
    pub runs: usize,
    pub pass: usize,
    pub fail: usize,
    pub unsure: usize,
    /// Runs with no verdict: the CLI failed, timed out or answered outside the schema.
    pub errors: usize,
    /// Mean wall time of a run, in seconds.
    pub mean_s: Option<f64>,
    /// What the sessions cost, in USD, over the runs that reported a cost; `None` when none did.
    pub cost_usd: Option<f64>,
    pub score: VerifierScore,
    /// In the order they were recorded.
    pub list: Vec<VerifierRun>,
}

/// Each task's first verdict against how its first gate went, fix tasks left out. A task is `red`
/// when it failed or needed more than one gate attempt, `green` when it landed on the first; a task
/// with no outcome yet is `pending`. `fail` is flagged; `pass` and `unsure` are clear.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifierScore {
    /// Tasks with a verdict and an outcome.
    pub decided: usize,
    pub flagged_red: usize,
    pub flagged_green: usize,
    pub clear_red: usize,
    pub clear_green: usize,
    /// Tasks with a verdict and no outcome yet.
    pub pending: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifierRun {
    pub task_id: String,
    pub at: String,
    /// `pass`, `fail`, `unsure` or `error`.
    pub verdict: String,
    /// The model's one sentence: untrusted text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Criteria ids the model named as unmet: untrusted text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmet: Vec<String>,
    /// Why there is no verdict (an error run).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub model: Option<String>,
    pub ms: Option<u64>,
    /// The diff was longer than the prompt took.
    pub cut: bool,
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The board's verifier view (`None` without a recorded run) and each task's latest verdict.
pub(super) fn view(
    tasks: &[Task],
    reports: &[TaskReport],
    rows: &[Row],
) -> (Option<VerifierView>, Vec<Option<String>>) {
    let latest: Vec<Option<String>> = tasks
        .iter()
        .map(|t| {
            rows.iter()
                .rev()
                .find(|r| r.task_id == t.id)
                .map(|r| r.judged.clone())
        })
        .collect();
    if rows.is_empty() {
        return (None, latest);
    }
    let mut v = VerifierView {
        runs: rows.len(),
        ..VerifierView::default()
    };
    let mut ms = Vec::new();
    let mut costs = Vec::new();
    for r in rows {
        match r.judged.as_str() {
            "pass" => v.pass += 1,
            "fail" => v.fail += 1,
            "unsure" => v.unsure += 1,
            _ => v.errors += 1,
        }
        let run_ms = r.detail.get("ms").and_then(Value::as_u64);
        ms.extend(run_ms);
        costs.extend(r.detail.get("costUsd").and_then(Value::as_f64));
        v.list.push(VerifierRun {
            task_id: r.task_id.clone(),
            at: r.at.clone(),
            verdict: if matches!(r.judged.as_str(), "pass" | "fail" | "unsure") {
                r.judged.clone()
            } else {
                ERROR.to_owned()
            },
            reason: text(&r.detail, "reason"),
            unmet: r
                .detail
                .get("unmet")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            error: text(&r.detail, "error"),
            model: text(&r.detail, "model"),
            ms: run_ms,
            cut: r.detail.get("cut").and_then(Value::as_bool) == Some(true),
        });
    }
    if !costs.is_empty() {
        v.cost_usd = Some(costs.iter().sum());
    }
    if !ms.is_empty() {
        v.mean_s = Some(r2(ms.iter().sum::<u64>() as f64 / ms.len() as f64 / 1000.0));
    }
    // The first run with a verdict of each task, in board order.
    let mut first: BTreeMap<&str, &str> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.judged != ERROR) {
        first.entry(r.task_id.as_str()).or_insert(r.judged.as_str());
    }
    for (t, rep) in tasks.iter().zip(reports).filter(|(_, rep)| !rep.fix) {
        let Some(verdict) = first.get(t.id.as_str()) else {
            continue;
        };
        let Some(outcome) = rep.outcome else {
            v.score.pending += 1;
            continue;
        };
        v.score.decided += 1;
        let green = outcome == Outcome::Landed && rep.attempts == Some(1);
        match (*verdict == "fail", green) {
            (true, false) => v.score.flagged_red += 1,
            (true, true) => v.score.flagged_green += 1,
            (false, false) => v.score.clear_red += 1,
            (false, true) => v.score.clear_green += 1,
        }
    }
    (Some(v), latest)
}
