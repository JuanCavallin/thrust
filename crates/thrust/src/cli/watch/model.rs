//! The `thrust ui snapshot` JSON as the terminal board reads it, and the rules it shares with the
//! Claude Code pane (`plugins/thrust-board-ui/hooks/model.ts`): what a status looks like, what
//! waits for the person, and the steps of an automatic recovery.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use super::theme::{ACCENT, BAD, BRAND, DIM, GOOD, Style};

/// Board text is other sessions' text: no control or direction characters reach the terminal.
pub(super) fn clean(v: &mut Value) {
    match v {
        Value::String(s) => {
            if s.chars().any(unsafe_char) {
                *s = s
                    .chars()
                    .map(|c| if unsafe_char(c) { ' ' } else { c })
                    .collect();
            }
        }
        Value::Array(a) => a.iter_mut().for_each(clean),
        Value::Object(o) => o.values_mut().for_each(clean),
        _ => {}
    }
}

fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Snapshot {
    pub board: Option<String>,
    pub counts: Counts,
    pub layers: Vec<Vec<TaskRef>>,
    pub edges: Vec<(String, String)>,
    pub critical: Vec<String>,
    pub ui: Ui,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Counts {
    pub total: u64,
    pub done: u64,
    pub running: u64,
    pub ready: u64,
    pub review: u64,
    pub blocked: u64,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct TaskRef {
    pub id: String,
    pub key: String,
    pub title: String,
    pub status: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Ui {
    pub title: String,
    pub mode: String,
    pub approval: Option<String>,
    pub fix_limit: Option<u32>,
    pub workers: Option<String>,
    pub autonomy: Option<Value>,
    pub target: Option<String>,
    pub managed: bool,
    pub role: Option<String>,
    pub state: String,
    pub paused: Value,
    pub boards: Vec<BoardSummary>,
    pub rows: Vec<Row>,
    pub questions: Vec<Question>,
    pub proposals: Vec<Proposal>,
    pub resolved: Vec<String>,
    pub notices: Vec<String>,
    pub db: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct BoardSummary {
    pub id: String,
    pub title: String,
    pub state: String,
    pub counts: BoardCounts,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct BoardCounts {
    pub total: u64,
    pub done: u64,
    pub running: u64,
    pub attention: u64,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Question {
    pub id: String,
    pub from: String,
    pub body: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Proposal {
    pub id: String,
    pub title: Option<String>,
    pub task_id: Option<String>,
    pub reason: Option<String>,
    pub acceptance: Option<String>,
    pub write_scope: Option<Vec<String>>,
    pub depends_on_keys: Option<Vec<String>>,
    pub possible_duplicate_of: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Run {
    pub session: String,
    pub started: String,
    pub ended: Option<String>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    pub cost: Option<f64>,
    pub text: Option<String>,
    pub step: Option<Step>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Step {
    pub at: String,
    pub tool: String,
    pub summary: String,
    pub result: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Row {
    pub id: String,
    pub rev: String,
    pub owner: Option<String>,
    pub label: Option<String>,
    pub headless: bool,
    pub start: Option<String>,
    pub updated: String,
    pub note: String,
    pub reason: String,
    pub evidence: Option<String>,
    pub until: Option<String>,
    pub merge: Option<String>,
    pub gate: String,
    pub fix: Option<String>,
    pub branch: Option<String>,
    pub scope: Vec<String>,
    pub acceptance: Option<String>,
    pub run: Option<Run>,
    pub attempt: u32,
    pub estimate: Option<Estimate>,
    #[serde(rename = "createdBy")]
    pub created_by: Option<String>,
    pub executor: Option<String>,
    #[serde(rename = "runningWith")]
    pub running_with: Option<String>,
    #[serde(rename = "usagePaused")]
    pub usage_paused: bool,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Estimate {
    pub mode: f64,
    pub tokens: f64,
}

/// One task: the map's reference joined to its row.
#[derive(Clone, Default)]
pub(super) struct Task {
    pub key: String,
    pub title: String,
    pub status: String,
    pub row: Row,
}

impl std::ops::Deref for Task {
    type Target = Row;
    fn deref(&self) -> &Row {
        &self.row
    }
}

/// `ui activity`.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Activity {
    pub run: Option<Run>,
    pub steps: Vec<Step>,
}

/// `ui changes`.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct Changes {
    pub files: Vec<FileChange>,
    pub note: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(super) struct FileChange {
    pub path: String,
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

impl Snapshot {
    /// Tasks in map order.
    pub fn tasks(&self) -> Vec<Task> {
        let mut rows: HashMap<&str, &Row> =
            self.ui.rows.iter().map(|r| (r.id.as_str(), r)).collect();
        self.layers
            .iter()
            .flatten()
            .map(|t| Task {
                key: t.key.clone(),
                title: t.title.clone(),
                status: t.status.clone(),
                row: rows.remove(t.id.as_str()).cloned().unwrap_or_else(|| Row {
                    id: t.id.clone(),
                    ..Row::default()
                }),
            })
            .collect()
    }

    pub fn planner(&self) -> bool {
        !self.ui.managed && self.ui.role.as_deref() == Some("planner")
    }

    pub fn merges_paused(&self) -> bool {
        !matches!(self.ui.paused, Value::Null | Value::Bool(false))
    }
}

/// How a task reads at a glance.
pub(super) struct Look {
    pub glyph: &'static str,
    pub word: &'static str,
    pub style: Style,
}

pub(super) fn look(t: &Task) -> Look {
    let l = |glyph, word, style| Look { glyph, word, style };
    if t.fix.is_some() {
        return l("↻", "Recovering", BRAND);
    }
    if t.until.is_some() {
        return l("◇", "Waiting", BRAND);
    }
    if t.status == "review"
        && let Some(m) = t.merge.as_deref()
    {
        let word = match m {
            "queued" => Some(("◐", "Merge queued", ACCENT)),
            "running" => Some(("◐", "Merging", ACCENT)),
            "awaiting_approval" => Some(("!", "Needs approval", BRAND)),
            "held" => Some(("!", "Merge held", BRAND)),
            "stale" => Some(("◐", "Merge stale", ACCENT)),
            "conflict" => Some(("✗", "Conflict", BAD)),
            "red" => Some(("✗", "Checks failed", BAD)),
            "landed" => Some(("✓", "Landed", GOOD)),
            _ => None,
        };
        if let Some((g, w, s)) = word {
            return l(g, w, s);
        }
    }
    match t.status.as_str() {
        "running" => l("●", "Running", GOOD),
        "review" => l("◐", "Review", BRAND),
        "ready" => l("○", "Ready", ACCENT),
        "queued" => l("○", "Queued", ACCENT),
        "pending" => l("·", "Pending", DIM),
        "done" => l("✓", "Done", GOOD),
        "failed" => l("✗", "Failed", BAD),
        "blocked" => l("⊘", "Blocked", BAD),
        "cancelled" => l("⊘", "Cancelled", DIM),
        _ => l("?", "Unknown", DIM),
    }
}

/// Something that waits for the person.
#[derive(Clone)]
pub(super) struct Issue {
    pub id: String,
    pub rev: String,
    pub kind: &'static str,
    pub what: String,
    pub detail: String,
    pub task: Option<Task>,
    pub verbs: &'static [&'static str],
}

fn joined(parts: &[Option<&str>]) -> String {
    parts
        .iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn issues(m: &Snapshot) -> Vec<Issue> {
    let mut out: Vec<Issue> =
        m.ui.questions
            .iter()
            .map(|q| Issue {
                id: q.id.clone(),
                rev: q.id.clone(),
                kind: "Question",
                what: q.from.clone(),
                detail: q.body.clone(),
                task: None,
                verbs: &["answer", "resolve"],
            })
            .collect();
    out.extend(m.ui.proposals.iter().map(|p| {
        let scope = p.write_scope.as_ref().map(|s| s.join(", "));
        let after = p
            .depends_on_keys
            .as_ref()
            .filter(|k| !k.is_empty())
            .map(|k| format!("After {}", k.join(", ")));
        let dup = p
            .possible_duplicate_of
            .as_ref()
            .map(|d| format!("Possible duplicate of {d}"));
        Issue {
            id: p.id.clone(),
            rev: p.id.clone(),
            kind: "Proposal",
            what: p.title.clone().or(p.task_id.clone()).unwrap_or_default(),
            detail: joined(&[
                p.reason.as_deref(),
                p.acceptance.as_deref(),
                scope.as_deref(),
                after.as_deref(),
                dup.as_deref(),
            ]),
            task: None,
            verbs: &["accept", "dismiss"],
        }
    }));
    let mut base_shown = false;
    for t in m.tasks() {
        if m.ui.resolved.contains(&t.id) {
            continue;
        }
        let merge = t.merge.as_deref().unwrap_or_default();
        let (kind, verbs): (&str, &'static [&'static str]) =
            if t.status == "review" && matches!(merge, "awaiting_approval" | "held" | "stale") {
                if m.merges_paused() && t.gate.starts_with("base red") {
                    if base_shown {
                        continue;
                    }
                    base_shown = true;
                }
                let kind = if merge == "awaiting_approval" {
                    "Merge approval"
                } else {
                    "Merge held"
                };
                (kind, &["approve", "reject", "resolve"])
            } else if matches!(t.status.as_str(), "failed" | "blocked")
                && t.fix.is_none()
                && t.until.is_none()
            {
                let kind = if t.status == "failed" {
                    "Failure"
                } else {
                    "Blocked"
                };
                (kind, &["retry", "resolve"])
            } else {
                continue;
            };
        let why = if t.gate.is_empty() {
            &t.reason
        } else {
            &t.gate
        };
        out.push(Issue {
            id: t.id.clone(),
            rev: t.rev.clone(),
            kind,
            what: t.title.clone(),
            detail: joined(&[Some(why), t.evidence.as_deref(), t.branch.as_deref()]),
            verbs,
            task: Some(t),
        });
    }
    out
}

pub(super) fn verb_name(verb: &str) -> &'static str {
    match verb {
        "approve" => "Approve merge",
        "reject" => "Reject merge",
        "retry" => "Requeue task",
        "accept" => "Accept proposal",
        "dismiss" => "Dismiss proposal",
        "answer" => "Reply & resolve",
        _ => "Mark resolved",
    }
}

/// The five steps of an automatic recovery: name and whether it is done (1), current (0) or
/// ahead (-1).
pub(super) fn recovery_steps(root: &Task, fix: Option<&Task>) -> Vec<(String, i8)> {
    let fixed = fix.is_some_and(|f| matches!(f.status.as_str(), "review" | "done"));
    let merging = matches!(root.merge.as_deref(), Some("queued" | "running"));
    let done = [
        true,
        fix.is_some_and(|f| f.owner.is_some() || f.status != "pending"),
        fixed,
        root.status == "done"
            || root.merge.as_deref() == Some("landed")
            || (fixed && fix.is_some_and(|f| f.status == "done") && !merging),
        root.status == "done",
    ];
    let who = fix.map_or_else(
        || "a worker".to_owned(),
        |f| f.label.clone().unwrap_or_else(|| f.key.clone()),
    );
    let names = [
        "Identified failing test".to_owned(),
        format!("Assigned fix to {who}"),
        format!(
            "Correcting {}",
            fix.map_or("the failure", |f| f.title.as_str())
        ),
        "Reverify".to_owned(),
        "Resume merge".to_owned(),
    ];
    let current = done.iter().position(|d| !d);
    names
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let state = if done[i] {
                1
            } else if Some(i) == current {
                0
            } else {
                -1
            };
            (name, state)
        })
        .collect()
}

pub(super) fn stamp(s: Option<&str>) -> Option<i64> {
    s?.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// `04:07`, `1:02:09`, `—` when unknown.
pub(super) fn elapsed(start: Option<i64>, end: Option<i64>) -> String {
    let (Some(a), Some(b)) = (start, end) else {
        return "—".into();
    };
    if b < a {
        return "—".into();
    }
    let s = b - a;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// How long the task has been worked: its run, else its claim, up to now or its last change.
pub(super) fn wall(t: &Task, now: i64) -> String {
    let start = stamp(
        t.run
            .as_ref()
            .map(|r| r.started.as_str())
            .or(t.start.as_deref()),
    );
    let end = if let Some(e) = t.run.as_ref().and_then(|r| r.ended.as_deref()) {
        stamp(Some(e))
    } else if matches!(t.status.as_str(), "running" | "review") {
        Some(now)
    } else {
        stamp(Some(&t.updated))
    };
    elapsed(start, end)
}

pub(super) fn spend(t: &Task) -> String {
    let Some(r) = &t.run else { return "—".into() };
    if let Some(c) = r.cost {
        return format!("~${c:.2}");
    }
    let tokens = r.tokens_in.unwrap_or(0) + r.tokens_out.unwrap_or(0);
    match tokens {
        0 => "—".into(),
        n if n >= 1000 => format!("~{}k tok", (n + 500) / 1000),
        n => format!("~{n} tok"),
    }
}

pub(super) fn total_spend(tasks: &[Task]) -> f64 {
    tasks.iter().filter_map(|t| t.run.as_ref()?.cost).sum()
}

pub(super) fn forecast(t: &Task) -> String {
    let Some(e) = &t.estimate else {
        return String::new();
    };
    let time = if e.mode < 1.0 {
        format!("{:.0}s", e.mode * 60.0)
    } else {
        format!("{:.0}m", e.mode)
    };
    format!("Plan ~{time} · ~{:.0}k tokens", (e.tokens / 1000.0).ceil())
}
