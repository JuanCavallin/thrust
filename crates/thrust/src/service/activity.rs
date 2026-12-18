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
//!
//! For the outcome ledger it also keeps a [`SessionUsage`]: the first turn's cache write and
//! read, output tokens by kind and context compactions. The stream reports output per message,
//! not per block, so the split by kind is an estimate: a message's output is shared among its
//! visible blocks by their size (chars / 4), and output its visible blocks do not explain goes
//! to thinking when the message had a block the parser drops (a `thinking` line). The parser
//! also drops `system/compact_boundary` lines, so compactions are counted only from raw lines
//! passed to [`Activity::observe_line`]. [`record_activity`] stores the usage in `meta` under
//! [`USAGE_KEY`]`<run session id>`; [`load`] reads a task's sessions back.
//!
//! It also keeps each turn's context size (input plus cache read plus cache creation of that
//! message's usage) as a [`ContextSeries`]; [`record_activity`] writes the session's cache split,
//! peak context, turns and a series downsampled to [`SERIES_POINTS`] points ([`downsample`]
//! keeps the first, the last and the maximum) to `run_sessions` (schema v13). A session whose
//! stream has no usage leaves those columns NULL: unknown, not zero.
//!
//! The model the CLI reports in its `system/init` line is kept as well, and [`record_activity`]
//! stores it in `meta` under [`MODEL_KEY`]`<run session id>` beside the session's context bins,
//! so the knee can be measured per model (docs/continuation.md). A stream with no init, or a
//! model that is not a model id, leaves no row: unknown.

use std::collections::{HashMap, HashSet, VecDeque};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thrust_store::{Conn, rusqlite};

use super::{Result, Service};
use crate::clock;
use crate::runner::{
    claude::clip,
    events::{Block, StreamEvent, ToolResult, Usage},
};
use thrust_core::reeval::knee::{CtxBin, add_turn};

/// Steps kept in memory and, per session, in `run_steps`.
pub const MAX_STEPS: usize = 40;
/// Chars kept of the last assistant text.
pub const TEXT_CAP: usize = 400;
/// Chars kept of a step's summary and result.
pub const SUMMARY_CAP: usize = 120;
/// Message ids remembered for usage dedupe; older ones are folded into the settled total.
pub const RECENT_MESSAGES: usize = 64;
/// The `meta` key prefix of a run session's [`SessionUsage`] JSON.
pub const USAGE_KEY: &str = "activity.usage:";
/// The `meta` key prefix of a run session's turns and wasted turns per context bin (JSON
/// `[CtxBin]`), what the context knee is measured from.
pub const CTX_BINS_KEY: &str = "activity.ctxbins:";
/// The `meta` key prefix of the model a run session ran on (the id its `system/init` line
/// reported), as plain text. Absent when the stream named none.
pub const MODEL_KEY: &str = "activity.model:";
/// Points of the context series stored per session.
pub const SERIES_POINTS: usize = 64;
/// Points of the context series kept in memory; past it the series is halved.
const SERIES_KEEP: usize = 4096;
/// Tools whose input is content the agent wrote: their output counts as `toolInput`.
const WRITE_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// A session's output tokens by kind (an estimate, see the module docs). The kinds sum to the
/// summed per-message output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutputByKind {
    /// Text of messages other than the final one.
    pub text: u64,
    /// Thinking, and output no visible block explains.
    pub thinking: u64,
    /// Input of file-writing tool calls (Edit, Write, MultiEdit, NotebookEdit).
    pub tool_input: u64,
    /// Input of every other tool call.
    pub other_tools: u64,
    /// Text of the last message before the `result` line.
    pub final_message: u64,
}

impl OutputByKind {
    pub fn total(&self) -> u64 {
        [
            self.text,
            self.thinking,
            self.tool_input,
            self.other_tools,
            self.final_message,
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }

    pub fn add(&mut self, o: &OutputByKind) {
        self.text = self.text.saturating_add(o.text);
        self.thinking = self.thinking.saturating_add(o.thinking);
        self.tool_input = self.tool_input.saturating_add(o.tool_input);
        self.other_tools = self.other_tools.saturating_add(o.other_tools);
        self.final_message = self.final_message.saturating_add(o.final_message);
    }
}

/// What the outcome ledger keeps of one session beyond its token totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionUsage {
    /// `cache_creation_input_tokens` of the session's first message.
    pub first_turn_cache_write: u64,
    /// `cache_read_input_tokens` of the session's first message.
    pub first_turn_cache_read: u64,
    pub output: OutputByKind,
    /// `system/compact_boundary` lines seen.
    pub compactions: u32,
    /// Wasted tool calls: re-reads of unchanged files, identical failing reruns and calls after
    /// the last green test.
    pub wasted_turns: u32,
}

/// Entries kept in each of the wasted-turn trackers.
const TRACK_CAP: usize = 1024;

/// Whether a shell command looks like a test run.
fn is_test_cmd(cmd: &str) -> bool {
    cmd.to_ascii_lowercase().contains("test")
}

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
    pub usage: SessionUsage,
    /// `None` until a message with usage arrived.
    pub context: Option<ContextSeries>,
    /// The model the session's `system/init` line named; `None` before it or without one.
    pub model: Option<String>,
}

/// A session's context over its turns, as `run_sessions` stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextSeries {
    /// The session's cache reads and writes (the `result` totals once they came).
    pub cache_read: u64,
    pub cache_creation: u64,
    /// The largest context of a turn.
    pub peak: u64,
    /// Messages with usage: the model's turns.
    pub turns: u32,
    /// Each turn's context, at most [`SERIES_POINTS`] points ([`downsample`]).
    pub series: Vec<u64>,
    /// Turns and wasted turns per context bin (`reeval::knee`).
    pub bins: Vec<CtxBin>,
}

/// `points` cut to at most `max` points: evenly spaced ones, always the first, the last and
/// (the first) maximum, in order. `max` below 3 counts as 3.
pub fn downsample(points: &[u64], max: usize) -> Vec<u64> {
    let max = max.max(3);
    if points.len() <= max {
        return points.to_vec();
    }
    let last = points.len() - 1;
    let slots = max - 1;
    let mut idx: Vec<usize> = (0..slots)
        .map(|k| (k * last + (slots - 1) / 2) / (slots - 1))
        .collect();
    idx.dedup();
    let top = points
        .iter()
        .enumerate()
        .fold(0, |best, (i, &p)| if p > points[best] { i } else { best });
    if !idx.contains(&top) {
        idx.push(top);
        idx.sort_unstable();
    }
    idx.into_iter().map(|i| points[i]).collect()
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

/// Estimated output tokens of a message's visible blocks, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Shape {
    text: u64,
    tool_input: u64,
    other_tools: u64,
    /// A line of the message had usage but no block the parser keeps (thinking).
    hidden: bool,
}

impl Shape {
    fn merge(&mut self, o: Shape) {
        self.text = self.text.saturating_add(o.text);
        self.tool_input = self.tool_input.saturating_add(o.tool_input);
        self.other_tools = self.other_tools.saturating_add(o.other_tools);
        self.hidden |= o.hidden;
    }
}

/// One assistant message: the last usage of its id and the blocks seen on its lines.
#[derive(Debug)]
struct Msg {
    id: Option<String>,
    usage: Usage,
    shape: Shape,
    /// The last message when the `result` line came: its text is the final message.
    last: bool,
}

/// The collector for one session.
#[derive(Debug, Default)]
pub struct Activity {
    root: Option<String>,
    slots: VecDeque<Slot>,
    settled: Usage,
    settled_output: OutputByKind,
    recent: VecDeque<Msg>,
    /// The session's first message: its id and last usage.
    first: Option<(Option<String>, Usage)>,
    compactions: u32,
    /// The `result` line's totals; they replace the summed usage.
    total: Option<Usage>,
    cost: Option<f64>,
    text: Option<String>,
    changed: bool,
    /// Calls awaiting a result that matters to the wasted-turn count: id -> shell command.
    pending_cmds: HashMap<String, String>,
    /// Files read and not written since.
    read_seen: HashSet<String>,
    /// Shell commands whose last run failed, with nothing written since.
    failed_cmds: HashSet<String>,
    wasted: u32,
    /// A green test run was seen; calls made since it.
    green: bool,
    since_green: u32,
    /// Each turn's context size, and the id of the last turn's message.
    ctx: Vec<u64>,
    ctx_last_id: Option<String>,
    ctx_turns: u32,
    ctx_peak: u64,
    ctx_bins: Vec<CtxBin>,
    /// The model of the session's `system/init` line, when it is a model id.
    model: Option<String>,
}

/// Tokens of `chars` chars of output, at four chars a token.
fn est(chars: usize) -> u64 {
    u64::try_from(chars.div_ceil(4)).unwrap_or(u64::MAX)
}

/// `total` shared among `weights` in proportion; the rounding remainder goes to the heaviest.
fn split(total: u64, weights: [u64; 3]) -> [u64; 3] {
    let sum: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    if sum == 0 {
        return [0; 3];
    }
    let share = |w: u64| u128::from(total) * u128::from(w) / sum;
    let mut out = weights.map(|w| u64::try_from(share(w)).unwrap_or(u64::MAX));
    // Each share is rounded down, so they sum to at most `total`.
    let given: u64 = out.iter().sum();
    if let Some(i) = (0..3).max_by_key(|&i| weights[i]) {
        out[i] += total - given;
    }
    out
}

/// `m`'s output by kind. Output its visible blocks do not explain is thinking when the message
/// had a hidden block or no visible size; otherwise the blocks share all of it.
fn attribute(m: &Msg) -> OutputByKind {
    let s = m.shape;
    let out = m.usage.output;
    let weights = [s.text, s.tool_input, s.other_tools];
    let visible = weights.iter().fold(0u64, |a, &w| a.saturating_add(w));
    let shown = if s.hidden || visible == 0 {
        visible.min(out)
    } else {
        out
    };
    let [text, tool_input, other_tools] = split(shown, weights);
    let (text, final_message) = if m.last { (0, text) } else { (text, 0) };
    OutputByKind {
        text,
        thinking: out - shown,
        tool_input,
        other_tools,
        final_message,
    }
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
                // `Usage` comes last, so the line's shape is complete when it arrives.
                let mut shape = Shape::default();
                let mut visible = false;
                for b in blocks {
                    match b {
                        Block::Text(raw) => {
                            visible = true;
                            shape.text = shape.text.saturating_add(est(raw.chars().count()));
                            let t = raw.trim();
                            if !t.is_empty() {
                                self.text = Some(clip(t, TEXT_CAP));
                                self.changed = true;
                            }
                        }
                        Block::ToolUse { id, name, input } => {
                            visible = true;
                            let n = est(match input {
                                Value::String(s) => s.chars().count(),
                                v => v.to_string().chars().count(),
                            });
                            if WRITE_TOOLS.contains(&name.as_str()) {
                                shape.tool_input = shape.tool_input.saturating_add(n);
                            } else {
                                shape.other_tools = shape.other_tools.saturating_add(n);
                            }
                            let summary = self.summarize(name, input);
                            self.track(id.as_deref(), name, input);
                            self.push(id.clone(), name, summary, now);
                        }
                        Block::Usage { id, usage } => {
                            shape.hidden = !visible;
                            self.add_usage(id.as_deref(), *usage, shape);
                        }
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
                }
                // The last message is the final one when it said something and called nothing.
                if let Some(m) = self.recent.back_mut() {
                    let s = m.shape;
                    m.last = s.text > 0 && s.tool_input == 0 && s.other_tools == 0;
                }
                self.changed = true;
            }
            // Not a change of its own: the model is stored with the next drain.
            StreamEvent::Init { model, .. } => {
                let model = model
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| thrust_core::tuning::model_id_ok(m));
                if let Some(m) = model {
                    self.model = Some(m.to_owned());
                }
            }
            StreamEvent::PlanLimit(_) => {}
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
            usage: self.session_usage(),
            context: self.context(),
            model: self.model.clone(),
        })
    }

    /// The context series so far; `None` before any message with usage.
    pub fn context(&self) -> Option<ContextSeries> {
        if self.ctx_turns == 0 {
            return None;
        }
        let u = self.usage();
        Some(ContextSeries {
            cache_read: u.cache_read,
            cache_creation: u.cache_creation,
            peak: self.ctx_peak,
            turns: self.ctx_turns,
            series: downsample(&self.ctx, SERIES_POINTS),
            bins: self.ctx_bins.clone(),
        })
    }

    /// Records one message's context: a repeat of the last message's id (the CLI repeats it on
    /// each content line) updates its point instead of adding a turn.
    fn add_context(&mut self, id: Option<&str>, usage: &Usage) {
        let ctx = usage.tokens_in();
        self.ctx_peak = self.ctx_peak.max(ctx);
        let repeat = id.is_some() && self.ctx_last_id.as_deref() == id;
        match self.ctx.last_mut() {
            Some(p) if repeat => *p = ctx,
            _ => {
                self.ctx.push(ctx);
                add_turn(&mut self.ctx_bins, ctx, 1, 0);
                self.ctx_turns = self.ctx_turns.saturating_add(1);
                self.ctx_last_id = id.map(str::to_owned);
            }
        }
        if self.ctx.len() > SERIES_KEEP {
            self.ctx = downsample(&self.ctx, SERIES_KEEP / 2);
        }
    }

    /// Counts a context compaction from a raw stdout line. The stream parser drops
    /// `system/compact_boundary` lines, so the runner passes each raw line here as well.
    pub fn observe_line(&mut self, line: &str) {
        if !line.contains("compact_boundary") {
            return;
        }
        let line = line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let field = |k: &str| v.get(k).and_then(Value::as_str);
        if field("type") == Some("system") && field("subtype") == Some("compact_boundary") {
            self.compactions = self.compactions.saturating_add(1);
            self.changed = true;
        }
    }

    /// The summed usage, or the final totals once the `result` line came.
    pub fn usage(&self) -> Usage {
        if let Some(t) = self.total {
            return t;
        }
        let mut u = self.settled;
        for m in &self.recent {
            add(&mut u, &m.usage);
        }
        u
    }

    /// First-turn cache, output by kind and compactions so far. Output by kind sums the
    /// per-message usage even after the `result` line's totals replace [`Activity::usage`].
    pub fn session_usage(&self) -> SessionUsage {
        let mut output = self.settled_output;
        for m in &self.recent {
            output.add(&attribute(m));
        }
        let first = self.first.as_ref().map(|(_, u)| *u).unwrap_or_default();
        SessionUsage {
            first_turn_cache_write: first.cache_creation,
            first_turn_cache_read: first.cache_read,
            output,
            compactions: self.compactions,
            wasted_turns: self.wasted_turns(),
        }
    }

    /// Wasted tool calls so far: re-reads of unchanged files, identical failing reruns and the
    /// calls after the last green test.
    pub fn wasted_turns(&self) -> u32 {
        self.wasted
            .saturating_add(if self.green { self.since_green } else { 0 })
    }

    /// Counts a wasted call, in the context bin of the last turn too.
    fn waste(&mut self) {
        self.wasted = self.wasted.saturating_add(1);
        if let Some(&ctx) = self.ctx.last() {
            add_turn(&mut self.ctx_bins, ctx, 0, 1);
        }
    }

    /// Feeds one tool call to the wasted-turn trackers.
    fn track(&mut self, id: Option<&str>, tool: &str, input: &Value) {
        let field = |k: &str| input.get(k).and_then(Value::as_str);
        if self.read_seen.len() >= TRACK_CAP {
            self.read_seen.clear();
        }
        if self.failed_cmds.len() >= TRACK_CAP || self.pending_cmds.len() >= TRACK_CAP {
            self.failed_cmds.clear();
            self.pending_cmds.clear();
        }
        self.since_green = self.since_green.saturating_add(1);
        match tool {
            "Read" => {
                if let Some(p) = field("file_path").map(|p| self.rel(p))
                    && !self.read_seen.insert(p)
                {
                    self.waste();
                }
            }
            t if WRITE_TOOLS.contains(&t) => {
                let p = field("file_path").or_else(|| field("notebook_path"));
                if let Some(p) = p.map(|p| self.rel(p)) {
                    self.read_seen.remove(&p);
                }
                // A change may be what the failing command needed.
                self.failed_cmds.clear();
            }
            "Bash" | "PowerShell" => {
                if let Some(cmd) = field("command").map(|c| c.trim().to_owned()) {
                    if self.failed_cmds.contains(&cmd) {
                        self.waste();
                    }
                    if let Some(id) = id {
                        self.pending_cmds.insert(id.to_owned(), cmd);
                    }
                }
            }
            _ => {}
        }
    }

    /// A shell call's result: a failure arms the rerun check, a passing test run resets the
    /// calls-after-green count.
    fn track_result(&mut self, r: &ToolResult) {
        let Some(cmd) = r.id.as_deref().and_then(|i| self.pending_cmds.remove(i)) else {
            return;
        };
        if r.is_error {
            self.failed_cmds.insert(cmd);
        } else {
            self.failed_cmds.remove(&cmd);
            if is_test_cmd(&cmd) {
                self.green = true;
                self.since_green = 0;
                self.changed = true;
            }
        }
    }

    fn add_usage(&mut self, id: Option<&str>, usage: Usage, shape: Shape) {
        self.changed = true;
        self.add_context(id, &usage);
        match &mut self.first {
            None => self.first = Some((id.map(str::to_owned), usage)),
            Some((Some(first), u)) if Some(first.as_str()) == id => *u = usage,
            Some(_) => {}
        }
        // Stream-json repeats a message's id and usage on each of its lines: keep the last.
        let known = if id.is_some() {
            self.recent.iter_mut().find(|m| m.id.as_deref() == id)
        } else {
            None
        };
        if let Some(m) = known {
            m.usage = usage;
            m.shape.merge(shape);
            return;
        }
        // A line without an id cannot be deduped: it is a message of its own.
        self.recent.push_back(Msg {
            id: id.map(str::to_owned),
            usage,
            shape,
            last: false,
        });
        while self.recent.len() > RECENT_MESSAGES {
            if let Some(old) = self.recent.pop_front() {
                add(&mut self.settled, &old.usage);
                self.settled_output.add(&attribute(&old));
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
        self.track_result(r);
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
    use thrust_core::mask::mask_secrets;
    // A session's words and tool steps can quote what it read: secrets are masked first.
    let text = d.text.as_deref().map(mask_secrets);
    let mask = |s: &Option<String>| s.as_deref().map(|s| mask_secrets(s).into_owned());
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
                text.as_deref(),
            ],
        )?;
        if n == 0 {
            return Ok(());
        }
        if let Some(cx) = &d.context {
            let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
            tx.execute(
                "UPDATE run_sessions SET cache_read_tokens = ?2, cache_creation_tokens = ?3,
                   peak_ctx_tokens = ?4, turns = ?5, ctx_series_json = ?6 WHERE id = ?1",
                rusqlite::params![
                    run_session_id,
                    n(cx.cache_read),
                    n(cx.cache_creation),
                    n(cx.peak),
                    i64::from(cx.turns),
                    serde_json::to_string(&cx.series).unwrap_or_default(),
                ],
            )?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![
                    format!("{CTX_BINS_KEY}{run_session_id}"),
                    serde_json::to_string(&cx.bins).unwrap_or_default()
                ],
            )?;
        }
        if let Some(model) = &d.model {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![format!("{MODEL_KEY}{run_session_id}"), model],
            )?;
        }
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![
                format!("{USAGE_KEY}{run_session_id}"),
                serde_json::to_string(&d.usage).unwrap_or_default()
            ],
        )?;
        for s in &d.steps {
            let summary = mask_secrets(&s.summary);
            let summary = summary.as_ref();
            let result = mask(&s.result);
            if s.fresh {
                tx.execute(
                    "INSERT INTO run_steps (session_id, at, tool, summary, result)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![run_session_id, s.at, s.tool, summary, result],
                )?;
            } else {
                tx.execute(
                    "UPDATE run_steps SET result = ?5 WHERE id = (
                       SELECT id FROM run_steps WHERE session_id = ?1 AND at = ?2 AND tool = ?3
                         AND summary = ?4 ORDER BY id DESC LIMIT 1)",
                    rusqlite::params![run_session_id, s.at, s.tool, summary, result],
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

/// One headless session of a task, as [`load`] reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    pub run_session_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    /// How the session ended (`run_sessions.outcome`), once it has.
    pub outcome: Option<String>,
    pub interruptions: u32,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: Option<f64>,
    /// Default (zeros) for a session that never recorded activity or whose stored usage does
    /// not parse.
    pub usage: SessionUsage,
    /// The schema v13 context columns; `None` when the session's stream had no usage.
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub peak_ctx_tokens: Option<u64>,
    pub turns: Option<u32>,
}

/// `task_id`'s headless sessions with their usage, oldest first.
pub fn load(c: &Conn, task_id: &str) -> Result<Vec<SessionRow>> {
    let mut st = c.prepare(
        "SELECT s.id, s.started_at, s.ended_at, s.outcome, s.interruptions, s.tokens_in,
           s.tokens_out, s.cost_usd, m.value, s.cache_read_tokens, s.cache_creation_tokens,
           s.peak_ctx_tokens, s.turns
         FROM run_sessions s LEFT JOIN meta m ON m.key = ?2 || s.id
         WHERE s.task_id = ?1 ORDER BY s.started_at, s.rowid",
    )?;
    let count = |n: i64| u64::try_from(n).unwrap_or(0);
    let known = |n: Option<i64>| n.map(count);
    let rows = st.query_map(rusqlite::params![task_id, USAGE_KEY], |r| {
        let usage: Option<String> = r.get(8)?;
        Ok(SessionRow {
            run_session_id: r.get(0)?,
            started_at: r.get(1)?,
            ended_at: r.get(2)?,
            outcome: r.get(3)?,
            interruptions: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
            tokens_in: count(r.get(5)?),
            tokens_out: count(r.get(6)?),
            cost_usd: r.get(7)?,
            usage: usage
                .and_then(|u| serde_json::from_str(&u).ok())
                .unwrap_or_default(),
            cache_read_tokens: known(r.get(9)?),
            cache_creation_tokens: known(r.get(10)?),
            peak_ctx_tokens: known(r.get(11)?),
            turns: r
                .get::<_, Option<i64>>(12)?
                .map(|t| u32::try_from(t.max(0)).unwrap_or(u32::MAX)),
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

impl Service<'_> {
    /// `task_id`'s headless sessions with their usage, oldest first.
    pub fn task_sessions(&self, task_id: &str) -> Result<Vec<SessionRow>> {
        self.read(|c| load(c, task_id))
    }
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
        a.observe(&init(json!("claude-x")), now);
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
                usage: SessionUsage::default(),
                context: None,
                model: None,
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

        // The usage went to `meta` and `load` reads it back with the session's totals; the
        // vanished session left no usage behind.
        let rows = svc.task_sessions("t").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].run_session_id, "s");
        assert_eq!(rows[0].tokens_in, ti as u64);
        assert_eq!(rows[0].usage, a.session_usage());
        assert_eq!(rows[0].usage.first_turn_cache_write, 1);
        let gone: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM meta WHERE key LIKE 'activity.usage:%'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(gone, 1);
        assert!(svc.task_sessions("other").unwrap().is_empty());
        // The session's model went to `meta`; the vanished session left none.
        let models: Vec<(String, String)> = db
            .read(|c| {
                let mut st =
                    c.prepare("SELECT key, value FROM meta WHERE key LIKE 'activity.model:%'")?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap();
        assert_eq!(models, [(format!("{MODEL_KEY}s"), "claude-x".to_owned())]);
    }

    fn thinking(id: &str, output: u64) -> StreamEvent {
        let content = json!([{"type": "thinking", "thinking": "hm"}]);
        assistant(id, content, 1, output)
    }

    fn said(id: &str, text: &str, output: u64) -> StreamEvent {
        let content = json!([{"type": "text", "text": text}]);
        assistant(id, content, 1, output)
    }

    /// A message `id` without content, with the given cache read and write.
    fn cached(id: &str, read: u64, write: u64) -> StreamEvent {
        let mut usage = json!({"input_tokens": 1, "output_tokens": 1});
        usage["cache_read_input_tokens"] = read.into();
        usage["cache_creation_input_tokens"] = write.into();
        ev(json!({"type": "assistant", "message": {"id": id, "content": [], "usage": usage}}))
    }

    #[test]
    fn first_turn_cache_is_the_first_messages_last_usage() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        a.observe(&cached("m1", 0, 500), now);
        a.observe(&cached("m1", 7, 900), now);
        a.observe(&cached("m2", 900, 30), now);
        let u = a.drain().unwrap().usage;
        assert_eq!(u.first_turn_cache_write, 900);
        assert_eq!(u.first_turn_cache_read, 7);
        let empty = Activity::new(None).session_usage();
        assert_eq!(empty, SessionUsage::default());
    }

    #[test]
    fn output_is_split_by_kind_and_the_last_text_is_final() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        // m1: a thinking line, then 40 chars of text (10 tokens) on the same message: the
        // output the text does not explain is thinking.
        a.observe(&thinking("m1", 100), now);
        a.observe(&said("m1", &"x".repeat(40), 100), now);
        // m2: an Edit and a Bash call share 60 output tokens by input size.
        let edit = json!({"file_path": "a", "new_string": "y".repeat(200)});
        let bash = json!({"command": "ls"});
        let edit_n = est(edit.to_string().len());
        let bash_n = est(bash.to_string().len());
        a.observe(&assistant("m2", tool("1", "Edit", edit), 1, 60), now);
        a.observe(&assistant("m2", tool("2", "Bash", bash), 1, 60), now);
        // m3: text and no tool call; m4 likewise, then the result line: the final message.
        a.observe(&said("m3", "done", 8), now);
        a.observe(&thinking("m4", 0), now);
        a.observe(&said("m4", "all done", 12), now);
        a.observe(
            &ev(json!({"type": "result", "subtype": "success", "result": "ok"})),
            now,
        );
        let o = a.drain().unwrap().usage.output;
        assert_eq!(o.thinking, 90 + 10, "m1's rest and m4's rest");
        let tool_share = 60 * edit_n / (edit_n + bash_n);
        assert_eq!(o.tool_input + o.other_tools, 60);
        assert!(o.tool_input >= tool_share && o.tool_input > o.other_tools);
        assert_eq!(o.text, 10 + 8);
        assert_eq!(o.final_message, 2);
        assert_eq!(o.total(), 100 + 60 + 8 + 12);
    }

    #[test]
    fn a_session_ending_on_a_tool_call_has_no_final_message() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        a.observe(
            &assistant("m", tool("1", "Write", json!({"file_path": "f"})), 1, 9),
            now,
        );
        a.observe(
            &ev(json!({"type": "result", "subtype": "error_max_turns"})),
            now,
        );
        let o = a.drain().unwrap().usage.output;
        assert_eq!((o.tool_input, o.final_message, o.total()), (9, 0, 9));
    }

    #[test]
    fn folded_messages_keep_their_kinds() {
        let mut a = Activity::new(None);
        let now = t("2026-01-01T00:00:00Z");
        for i in 0..(RECENT_MESSAGES + 10) {
            a.observe(&thinking(&format!("m{i}"), 3), now);
        }
        let o = a.session_usage().output;
        assert_eq!(o.thinking, 3 * (RECENT_MESSAGES as u64 + 10));
        assert_eq!(o.total(), o.thinking);
    }

    #[test]
    fn compactions_count_from_raw_lines_only() {
        let mut a = Activity::new(None);
        let boundary = r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{}}"#;
        a.observe_line(boundary);
        a.observe_line(&format!("\u{feff} {boundary}"));
        a.observe_line(r#"{"type":"assistant","note":"compact_boundary"}"#);
        a.observe_line("compact_boundary but not json");
        a.observe_line(r#"{"type":"system","subtype":"init"}"#);
        let d = a.drain().unwrap();
        assert_eq!(d.usage.compactions, 2);
        assert!(a.drain().is_none());
    }

    #[test]
    fn split_hands_the_remainder_to_the_heaviest() {
        assert_eq!(split(10, [1, 1, 1]), [3, 3, 4]);
        assert_eq!(split(10, [0, 5, 0]), [0, 10, 0]);
        assert_eq!(split(7, [0, 0, 0]), [0, 0, 0]);
        let big = split(u64::MAX, [u64::MAX, 1, 0]);
        assert_eq!(big.iter().sum::<u64>(), u64::MAX);
    }

    #[test]
    fn downsample_keeps_first_last_and_max() {
        let short = [3, 1, 2];
        assert_eq!(downsample(&short, 64), short.to_vec());
        let mut pts: Vec<u64> = (0..1000).collect();
        pts[501] = 5000;
        for max in [3, 4, 64, 999] {
            let d = downsample(&pts, max);
            assert!(d.len() <= max, "{max}: {}", d.len());
            assert_eq!((d[0], *d.last().unwrap()), (0, 999), "{max}");
            assert!(d.contains(&5000), "{max}");
        }
    }

    fn init(model: Value) -> StreamEvent {
        ev(json!({"type": "system", "subtype": "init", "session_id": "s", "model": model}))
    }

    #[test]
    fn the_init_model_rides_the_next_drain_and_must_be_a_model_id() {
        let now = t("2026-01-01T00:00:00Z");
        let mut a = Activity::new(None);
        a.observe(&init(json!("claude-x[1m]")), now);
        assert!(a.drain().is_none(), "an init alone is not a change");
        a.observe(&said("m1", "hi", 1), now);
        assert_eq!(a.drain().unwrap().model.as_deref(), Some("claude-x[1m]"));

        // A model that is not an id (spaces, flags, empty, not text) is unknown, not stored.
        for bad in [json!("two words"), json!("--evil"), json!(""), json!(7)] {
            let mut a = Activity::new(None);
            a.observe(&init(bad.clone()), now);
            a.observe(&said("m1", "hi", 1), now);
            assert_eq!(a.drain().unwrap().model, None, "{bad}");
        }
        let mut a = Activity::new(None);
        a.observe(&said("m1", "hi", 1), now);
        assert_eq!(a.drain().unwrap().model, None, "no init line");
    }

    #[test]
    fn context_series_sums_the_messages_without_a_result() {
        let mut a = Activity::new(None);
        assert_eq!(a.context(), None, "no usage yet");
        let now = t("2026-01-01T00:00:00Z");
        for (id, read, write) in [("m1", 100, 50), ("m1", 100, 50), ("m2", 300, 10)] {
            a.observe(
                &ev(json!({"type": "assistant", "message": {"id": id,
                    "content": [{"type": "text", "text": "x"}],
                    "usage": {"input_tokens": 1, "output_tokens": 1,
                        "cache_read_input_tokens": read,
                        "cache_creation_input_tokens": write}}})),
                now,
            );
        }
        let c = a.context().unwrap();
        assert_eq!((c.cache_read, c.cache_creation), (400, 60));
        assert_eq!((c.peak, c.turns, c.series), (311, 2, vec![151, 311]));
        assert_eq!(c.bins.iter().map(|b| b.turns).sum::<u32>(), 2);
    }
}
