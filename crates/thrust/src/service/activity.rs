//! What a headless session is doing, for the board UI: the tail of its tool steps, its token
//! spend and its last words.
//!
//! [`Activity`] watches one session's stream events; the runner loop drains it each tick and
//! hands the [`Delta`] to [`record_activity`], keyed by the session's `run_sessions` id.
//! Wiring is a few lines:
//!
//! ```ignore
//! // Session::new:      activity: Activity::new(Some(worktree_path)),
//! // on each event:     self.activity.observe(&ev, Clock::now());
//! // each runner tick:  if let Some(d) = s.activity.drain() { let _ = service::record_activity(&svc, &s.id, &d); }
//! ```
//!
//! Everything is bounded: [`MAX_STEPS`] steps, [`TEXT_CAP`] chars of text, [`SUMMARY_CAP`] chars
//! per summary, and [`RECENT_MESSAGES`] message ids for usage dedupe.

use std::collections::VecDeque;

use jiff::Timestamp;
use serde_json::Value;
use thrust_store::rusqlite;

use super::{Result, Service};
use crate::clock;
use crate::runner::claude::{Block, StreamEvent, ToolResult, Usage, clip};

/// Steps kept in memory and, per session, in `run_steps`.
pub const MAX_STEPS: usize = 40;
/// Chars kept of the last assistant text.
pub const TEXT_CAP: usize = 400;
/// Chars kept of a step's summary and result.
pub const SUMMARY_CAP: usize = 120;
/// Message ids remembered for usage dedupe; older ones are folded into the settled total.
pub const RECENT_MESSAGES: usize = 64;

/// One tool call of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub at: String,
    pub tool: String,
    pub summary: String,
    /// `exit N`, `error: ...` or the tool's one-line summary; `None` while it runs.
    pub result: Option<String>,
    /// In a [`Delta`]: the step is new (insert it). Otherwise it already exists and only its
    /// result arrived (update it).
    pub fresh: bool,
}

/// What changed since the last [`Activity::drain`].
#[derive(Debug, Clone, PartialEq)]
pub struct Delta {
    /// New steps and steps whose result arrived, oldest first.
    pub steps: Vec<Step>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub text: Option<String>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dirty {
    Clean,
    New,
    Resolved,
}

#[derive(Debug)]
struct Slot {
    tool_use_id: Option<String>,
    step: Step,
    dirty: Dirty,
}

/// The collector for one session.
#[derive(Debug, Default)]
pub struct Activity {
    root: Option<String>,
    slots: VecDeque<Slot>,
    settled: Usage,
    recent: VecDeque<(String, Usage)>,
    /// The `result` line's totals; they replace the summed usage.
    total: Option<Usage>,
    cost: Option<f64>,
    text: Option<String>,
    changed: bool,
}

impl Activity {
    /// `root` is the session's worktree: file paths under it are stored relative to it.
    pub fn new(root: Option<&str>) -> Self {
        Self {
            root: root.map(|r| r.replace('\\', "/").trim_end_matches('/').to_owned()),
            ..Default::default()
        }
    }

    pub fn observe(&mut self, ev: &StreamEvent, now: Timestamp) {
        match ev {
            StreamEvent::Assistant(blocks) => {
                for b in blocks {
                    match b {
                        Block::Text(t) => {
                            let t = t.trim();
                            if !t.is_empty() {
                                self.text = Some(clip(t, TEXT_CAP));
                                self.changed = true;
                            }
                        }
                        Block::ToolUse { id, name, input } => {
                            let summary = self.summarize(name, input);
                            self.push(id.clone(), name, summary, now);
                        }
                        Block::Usage { id, usage } => self.add_usage(id.as_deref(), *usage),
                    }
                }
            }
            StreamEvent::ToolResults(rs) => {
                for r in rs {
                    self.resolve(r);
                }
            }
            StreamEvent::Result {
                cost_usd, usage, ..
            } => {
                if usage.is_some() || cost_usd.is_some() {
                    self.total = *usage;
                    self.cost = *cost_usd;
                    self.changed = true;
                }
            }
            StreamEvent::Init { .. } | StreamEvent::PlanLimit(_) => {}
        }
    }

    /// The changes since the last drain, or `None` when there are none.
    pub fn drain(&mut self) -> Option<Delta> {
        if !self.changed {
            return None;
        }
        self.changed = false;
        let mut steps = Vec::new();
        for s in &mut self.slots {
            match s.dirty {
                Dirty::Clean => continue,
                Dirty::New => s.step.fresh = true,
                Dirty::Resolved => s.step.fresh = false,
            }
            steps.push(s.step.clone());
            s.dirty = Dirty::Clean;
        }
        let u = self.usage();
        Some(Delta {
            steps,
            tokens_in: u.tokens_in(),
            tokens_out: u.output,
            text: self.text.clone(),
            cost_usd: self.cost,
        })
    }

    /// The summed usage, or the final totals once the `result` line came.
    pub fn usage(&self) -> Usage {
        if let Some(t) = self.total {
            return t;
        }
        let mut u = self.settled;
        for (_, m) in &self.recent {
            add(&mut u, m);
        }
        u
    }

    fn add_usage(&mut self, id: Option<&str>, usage: Usage) {
        self.changed = true;
        // Stream-json repeats a message's id and usage on each of its lines: keep the last.
        if let Some(id) = id {
            if let Some(slot) = self.recent.iter_mut().find(|(i, _)| i == id) {
                slot.1 = usage;
                return;
            }
            self.recent.push_back((id.to_owned(), usage));
        } else {
            // No id to dedupe on: count it once, now.
            add(&mut self.settled, &usage);
        }
        while self.recent.len() > RECENT_MESSAGES {
            if let Some((_, old)) = self.recent.pop_front() {
                add(&mut self.settled, &old);
            }
        }
    }

    fn push(&mut self, id: Option<String>, tool: &str, summary: String, now: Timestamp) {
        if self.slots.len() >= MAX_STEPS {
            self.slots.pop_front();
        }
        self.slots.push_back(Slot {
            tool_use_id: id,
            step: Step {
                at: clock::iso(now),
                tool: clip(tool, SUMMARY_CAP),
                summary,
                result: None,
                fresh: true,
            },
            dirty: Dirty::New,
        });
        self.changed = true;
    }

    fn resolve(&mut self, r: &ToolResult) {
        let Some(id) = r.id.as_deref() else { return };
        let Some(slot) = self
            .slots
            .iter_mut()
            .rev()
            .find(|s| s.tool_use_id.as_deref() == Some(id))
        else {
            return;
        };
        let result = if r.is_error {
            match (r.exit_code, r.error_text.as_deref()) {
                (Some(n), _) => Some(format!("exit {n}")),
                (None, Some(t)) => {
                    let line = t.lines().map(str::trim).find(|l| !l.is_empty());
                    Some(format!(
                        "error: {}",
                        clip(line.unwrap_or_default(), SUMMARY_CAP)
                    ))
                }
                (None, None) => Some("error".to_owned()),
            }
        } else {
            r.summary.clone()
        };
        if result.is_some() && slot.step.result != result {
            slot.step.result = result;
            if slot.dirty == Dirty::Clean {
                slot.dirty = Dirty::Resolved;
            }
            self.changed = true;
        }
    }

    fn summarize(&self, tool: &str, input: &Value) -> String {
        let field = |k: &str| input.get(k).and_then(Value::as_str);
        let s = match tool {
            "Read" | "Edit" | "Write" | "MultiEdit" => field("file_path").map(|p| self.rel(p)),
            "NotebookEdit" => field("notebook_path").map(|p| self.rel(p)),
            "Bash" | "PowerShell" => field("command").map(str::to_owned),
            "Grep" | "Glob" => field("pattern").map(str::to_owned),
            "Task" | "Agent" => field("description").map(str::to_owned),
            _ => None,
        };
        let s = s
            .or_else(|| match input {
                Value::Object(m) => m.values().find_map(|v| v.as_str().map(str::to_owned)),
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let first = s.lines().map(str::trim).find(|l| !l.is_empty());
        clip(first.unwrap_or_default(), SUMMARY_CAP)
    }

    /// `p` relative to the worktree root when it is under it, with `/` separators.
    fn rel(&self, p: &str) -> String {
        let p = p.replace('\\', "/");
        let Some(root) = self.root.as_deref().filter(|r| !r.is_empty()) else {
            return p;
        };
        let n = root.len();
        let under = p.len() > n + 1
            && p.is_char_boundary(n)
            && p.as_bytes()[n] == b'/'
            && (p[..n] == *root || (cfg!(windows) && p[..n].eq_ignore_ascii_case(root)));
        if under { p[n + 1..].to_owned() } else { p }
    }
}

fn add(to: &mut Usage, u: &Usage) {
    to.input = to.input.saturating_add(u.input);
    to.output = to.output.saturating_add(u.output);
    to.cache_read = to.cache_read.saturating_add(u.cache_read);
    to.cache_creation = to.cache_creation.saturating_add(u.cache_creation);
}

/// Applies one drain to `run_sessions` and `run_steps` in a single transaction, and keeps the
/// newest [`MAX_STEPS`] steps of the session. A session row that is gone is skipped.
pub fn record_activity(svc: &Service<'_>, run_session_id: &str, d: &Delta) -> Result<()> {
    svc.tx(|tx| {
        let n = tx.execute(
            "UPDATE run_sessions SET tokens_in = ?2, tokens_out = ?3,
               cost_usd = coalesce(?4, cost_usd), last_text = coalesce(?5, last_text)
             WHERE id = ?1",
            rusqlite::params![
                run_session_id,
                i64::try_from(d.tokens_in).unwrap_or(i64::MAX),
                i64::try_from(d.tokens_out).unwrap_or(i64::MAX),
                d.cost_usd,
                d.text,
            ],
        )?;
        if n == 0 {
            return Ok(());
        }
        for s in &d.steps {
            if s.fresh {
                tx.execute(
                    "INSERT INTO run_steps (session_id, at, tool, summary, result)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![run_session_id, s.at, s.tool, s.summary, s.result],
                )?;
            } else {
                tx.execute(
                    "UPDATE run_steps SET result = ?5 WHERE id = (
                       SELECT id FROM run_steps WHERE session_id = ?1 AND at = ?2 AND tool = ?3
                         AND summary = ?4 ORDER BY id DESC LIMIT 1)",
                    rusqlite::params![run_session_id, s.at, s.tool, s.summary, s.result],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM run_steps WHERE session_id = ?1 AND id NOT IN
               (SELECT id FROM run_steps WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2)",
            rusqlite::params![run_session_id, MAX_STEPS as i64],
        )?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::claude::parse_line;
    use serde_json::json;

    fn t(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn ev(v: Value) -> StreamEvent {
        parse_line(&v.to_string()).unwrap()
    }

    fn assistant(id: &str, content: Value, input: u64, output: u64) -> StreamEvent {
        ev(
            json!({"type": "assistant", "message": {"id": id, "content": content,
            "usage": {"input_tokens": input, "output_tokens": output,
                      "cache_read_input_tokens": 10, "cache_creation_input_tokens": 1}}}),
        )
    }

    fn tool(id: &str, name: &str, input: Value) -> Value {
        json!([{"type": "tool_use", "id": id, "name": name, "input": input}])
    }

    fn results(v: Value) -> StreamEvent {
        ev(json!({"type": "user", "message": {"content": v}}))
    }

    #[test]
    fn usage_is_deduped_by_message_id_keeping_the_last() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        a.observe(
            &assistant("m1", json!([{"type":"text","text":"a"}]), 5, 1),
            now,
        );
        a.observe(
            &assistant("m1", tool("x", "Read", json!({"file_path": "f"})), 5, 9),
            now,
        );
        a.observe(&assistant("m2", json!([]), 7, 2), now);
        let d = a.drain().unwrap();
        // m1 (last usage) + m2: in = 5+10+1 + 7+10+1, out = 9 + 2.
        assert_eq!((d.tokens_in, d.tokens_out), (34, 11));
        assert_eq!(d.text.as_deref(), Some("a"));
    }

    #[test]
    fn result_totals_replace_the_sum_and_set_the_cost() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        a.observe(&assistant("m1", json!([]), 5, 1), now);
        a.observe(
            &ev(
                json!({"type": "result", "subtype": "success", "result": "ok",
                "total_cost_usd": 0.5, "usage": {"input_tokens": 100, "output_tokens": 20}}),
            ),
            now,
        );
        let d = a.drain().unwrap();
        assert_eq!(
            (d.tokens_in, d.tokens_out, d.cost_usd),
            (100, 20, Some(0.5))
        );
        assert!(a.drain().is_none(), "nothing changed since the drain");
    }

    #[test]
    fn steps_summarize_by_tool_and_results_attach_by_id() {
        let mut a = Activity::new(Some("C:\\w\\wt"));
        let now = t("2026-01-01T00:00:00Z");
        let calls = [
            (
                "1",
                "Edit",
                json!({"file_path": "C:\\w\\wt\\src\\a.rs", "old_string": "x"}),
            ),
            ("2", "Read", json!({"file_path": "/elsewhere/b.rs"})),
            ("3", "Bash", json!({"command": "cargo test\nfoo"})),
            ("4", "Grep", json!({"pattern": "TODO", "path": "."})),
            (
                "5",
                "Task",
                json!({"description": "survey", "prompt": "long"}),
            ),
            ("6", "Weird", json!({"b": 2, "a": "first"})),
        ];
        for (id, name, input) in calls {
            a.observe(
                &assistant(&format!("m{id}"), tool(id, name, input), 1, 1),
                now,
            );
        }
        let d = a.drain().unwrap();
        let sums: Vec<_> = d
            .steps
            .iter()
            .map(|s| (s.tool.as_str(), s.summary.as_str()))
            .collect();
        assert_eq!(
            sums,
            [
                ("Edit", "src/a.rs"),
                ("Read", "/elsewhere/b.rs"),
                ("Bash", "cargo test"),
                ("Grep", "TODO"),
                ("Task", "survey"),
                ("Weird", "first"),
            ]
        );
        assert!(d.steps.iter().all(|s| s.fresh && s.result.is_none()));

        a.observe(
            &results(json!([
                {"type": "tool_result", "tool_use_id": "3", "is_error": true,
                 "content": "Exit code 101\nfailed"},
                {"type": "tool_result", "tool_use_id": "1", "content": "done\n23/24 passed"},
                {"type": "tool_result", "tool_use_id": "2", "is_error": true,
                 "content": "denied by gate"},
                {"type": "tool_result", "tool_use_id": "nope", "content": "x"},
            ])),
            now,
        );
        let d = a.drain().unwrap();
        let got: Vec<_> = d
            .steps
            .iter()
            .map(|s| (s.tool.as_str(), s.result.as_deref().unwrap(), s.fresh))
            .collect();
        assert_eq!(
            got,
            [
                ("Edit", "23/24 passed", false),
                ("Read", "error: denied by gate", false),
                ("Bash", "exit 101", false),
            ]
        );
    }

    #[test]
    fn a_step_and_its_result_in_one_drain_is_one_fresh_step() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        a.observe(
            &assistant("m", tool("1", "Bash", json!({"command": "ls"})), 1, 1),
            now,
        );
        a.observe(
            &results(json!([{"type": "tool_result", "tool_use_id": "1", "content": "ok"}])),
            now,
        );
        let d = a.drain().unwrap();
        assert_eq!(d.steps.len(), 1);
        assert!(d.steps[0].fresh);
        assert_eq!(d.steps[0].result.as_deref(), Some("ok"));
    }

    #[test]
    fn everything_stays_bounded() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        let long = "x".repeat(5000);
        for i in 0..200 {
            let content = json!([
                {"type": "text", "text": long},
                {"type": "tool_use", "id": format!("t{i}"), "name": "Bash", "input": {"command": long}}
            ]);
            a.observe(&assistant(&format!("m{i}"), content, 1, 1), now);
        }
        assert!(a.slots.len() <= MAX_STEPS);
        assert!(a.recent.len() <= RECENT_MESSAGES);
        let d = a.drain().unwrap();
        assert_eq!(d.steps.len(), MAX_STEPS);
        assert!(
            d.steps
                .iter()
                .all(|s| s.summary.chars().count() <= SUMMARY_CAP)
        );
        assert_eq!(d.text.unwrap().chars().count(), TEXT_CAP);
        // Folded-out messages still count: 200 messages of (1+10+1, 1).
        assert_eq!((d.tokens_in, d.tokens_out), (200 * 12, 200));
    }

    #[test]
    fn record_activity_persists_updates_and_trims_to_forty() {
        use thrust_store::{OpenMode, Store};
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(&dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
        crate::clock::install(&mut db);
        db.write(|tx| {
            tx.execute(
                "INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
                 VALUES ('b', 'r', 't', 'running', 'x', 'x')",
                [],
            )?;
            tx.execute("INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES ('r','b',1,'x',1)", [])?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at)
                 VALUES ('s', 'r', 't', '/w', 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let svc = Service::new(&db, false);
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        a.observe(
            &assistant("m", tool("1", "Bash", json!({"command": "ls"})), 3, 4),
            now,
        );
        record_activity(&svc, "s", &a.drain().unwrap()).unwrap();
        a.observe(
            &results(json!([{"type": "tool_result", "tool_use_id": "1", "content": "ok"}])),
            now,
        );
        record_activity(&svc, "s", &a.drain().unwrap()).unwrap();
        let first: Option<String> = db
            .read(|c| Ok(c.query_row("SELECT result FROM run_steps", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(first.as_deref(), Some("ok"));
        for i in 0..60 {
            let at = t("2026-01-01T00:00:01Z");
            a.observe(
                &assistant(
                    &format!("n{i}"),
                    tool(
                        &format!("u{i}"),
                        "Read",
                        json!({"file_path": format!("f{i}")}),
                    ),
                    1,
                    1,
                ),
                at,
            );
            record_activity(&svc, "s", &a.drain().unwrap()).unwrap();
        }
        // A vanished session is skipped, not an error.
        record_activity(
            &svc,
            "gone",
            &Delta {
                steps: vec![],
                tokens_in: 1,
                tokens_out: 1,
                text: None,
                cost_usd: None,
            },
        )
        .unwrap();
        let (n, oldest, ti): (i64, String, i64) = db
            .read(|c| {
                Ok((
                    c.query_row(
                        "SELECT count(*) FROM run_steps WHERE session_id='s'",
                        [],
                        |r| r.get(0),
                    )?,
                    c.query_row(
                        "SELECT summary FROM run_steps ORDER BY id LIMIT 1",
                        [],
                        |r| r.get(0),
                    )?,
                    c.query_row("SELECT tokens_in FROM run_sessions WHERE id='s'", [], |r| {
                        r.get(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!((n, oldest.as_str()), (40, "f20"));
        assert_eq!(ti, (3 + 11) + 60 * 12);
    }
}
