//! `board report`: the automated retrospective of one board, read from the store and nothing
//! else. Per task: a status timeline, work minutes, tokens by kind, startup against work tokens,
//! the estimate's error and the time lost by cause; for the board: their sums, the fix share and
//! the outcome totals, the forecast against the measured wall, idle capacity by cause,
//! counterfactuals from the simulator, cache reads by prompt prefix and by gap, red gate runs by
//! class, integration drift (own-green tasks whose gate went red), scope spillover (work outside
//! the declared write scopes), the shadow verifier's verdicts when it ran, flaky tests and gate
//! rules in force, and with `--compare` a paired comparison with another board.
//! `docs/measurement.md` defines every number and how to compare two runs.
//!
//! Sources: `task.status` and `board.status` events (timelines, pauses, the board's wall time),
//! `run_sessions` and `run_steps` (sessions, tokens, spin-up), `decisions` (person waits),
//! `task_outcomes` (landed or failed, gate attempts) and each task's planned `estimate`;
//! `plan.forecast` events, `runs` (workers), gate `verify` evidence, `test_results`,
//! `gate_rules`, `board.edited` events and `task_proposals` (spillover), `judge_shadow` (the
//! verifier) and, the one file, the gate refusal record beside the DB (spillover).
//!
//! Lost time is counted in task-minutes and each minute goes to one cause: a minute a person was
//! being waited on (an open decision of the task or of the whole board) is a person wait and is
//! subtracted from the cause; of the rest, a minute the board was paused is `paused`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use thrust_core::outcome::{OutcomeRecord, OutcomeTotals, totals};
use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::sim::replay::FORECAST_EVENT;
use thrust_core::sim::rng::Rng;
use thrust_core::sim::{self, CostModel, Estimate, SimTask};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::Conn;

use super::activity::MAX_STEPS;
use super::board::Counts;
use super::{Result, Service, Task};
use crate::clock::{self, Clock};

mod cost;
mod drift;
mod spill;
mod verifier;

pub use drift::{ClassCounts, Drift, DriftTask};
pub use spill::{SpillPath, Spillover, TaskSpill};
pub use verifier::{VerifierRun, VerifierScore, VerifierView};

/// Optional per-session cache columns. The report reads them when `run_sessions` has them and
/// reports cache reads as unknown (`null`) when it does not.
const CACHE_READ_COL: &str = "cache_read_tokens";
const CACHE_CREATION_COL: &str = "cache_creation_tokens";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardReport {
    pub board_id: String,
    pub status: BoardStatus,
    /// Tasks per status now.
    pub counts: Counts,
    pub totals: OutcomeTotals,
    /// Oldest first.
    pub outcomes: Vec<OutcomeRecord>,
    /// When the report was made; open intervals end here.
    pub at: String,
    /// Minutes from the board's first start to its end (done or cancelled), else to `at`;
    /// `None` when it never started.
    pub wall_min: Option<f64>,
    pub tokens: Tokens,
    pub fix: FixShare,
    pub lost: Lost,
    pub estimate: EstimateError,
    /// In board order.
    pub tasks: Vec<TaskReport>,
    /// The plan-time forecast against the measured wall; `None` on boards without a
    /// `plan.forecast` event.
    pub forecast: Option<ForecastCheck>,
    /// Idle worker capacity by why it was idle. Absent without capped runs.
    pub idle: Option<Idle>,
    /// What-ifs from the simulator on the board's real durations; `None` without durations.
    pub counterfactuals: Option<Counterfactuals>,
    pub cache: CacheView,
    pub reds: RedGates,
    /// Tasks green on their own and red at the merge gate.
    pub drift: Drift,
    /// How often work went outside the declared write scopes.
    pub spillover: Spillover,
    /// The shadow verifier's verdicts; absent when it recorded none (it is off by default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier: Option<VerifierView>,
    /// Tests that failed and passed in the same gate: candidates for quarantine.
    pub quarantine: Vec<FlakyTest>,
    /// Gate rules in force for the board's repo.
    pub gate_rules: Vec<GateRule>,
    /// Set by `--compare <board>`.
    pub comparison: Option<Comparison>,
    /// Wasted-turn and red rates by the sessions' peak context size.
    pub context: ContextView,
    /// Derived calibration metrics (retry density and first-pass rate by token bucket).
    pub calibration: CalibrationMetrics,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenBucketRate {
    pub label: String,
    pub tasks: usize,
    pub first_pass: usize,
    pub rate: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationMetrics {
    pub retry_density: Option<f64>,
    pub first_pass_rate: Option<f64>,
    pub first_pass_by_tokens: Vec<TokenBucketRate>,
}

/// Tokens of headless sessions by kind. `input` is the whole prompt side, cache reads and
/// cache writes included; `cache_read` and `cache_creation` are its parts, `None` when the store
/// does not record them.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: Option<u64>,
    pub cache_creation: Option<u64>,
    /// `cache_read / input`.
    pub cache_read_rate: Option<f64>,
    /// Tokens before each measured session's first tool step (its time share of the session).
    pub startup: u64,
    /// The rest of the measured sessions' tokens.
    pub work: u64,
    pub sessions: usize,
    /// Sessions whose startup could be measured: ended, with their first tool step still kept.
    pub startup_sessions: usize,
    /// The sum of the costs the sessions reported.
    pub cost_usd: Option<f64>,
    /// The likely cost of the ended sessions that reported none (see [`cost`]); not in `cost_usd`.
    pub cost_estimated_usd: Option<f64>,
    /// Sessions `cost_estimated_usd` covers.
    pub cost_estimated_sessions: usize,
    /// Ended sessions that used tokens, reported no cost and could not be estimated.
    pub cost_unknown_sessions: usize,
}

/// What fix tasks (`<key>-fix-<n>`, or an outcome with `fixOf`) took of the whole.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FixShare {
    pub fix_tasks: usize,
    /// Share of tokens (input + output); `None` without tokens.
    pub tokens: Option<f64>,
    /// Share of work minutes; `None` without work.
    pub minutes: Option<f64>,
}

/// Task-minutes lost, by cause, after person waits are subtracted.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lost {
    /// Ready (or queued) with its dependencies done, waiting for a worker.
    pub queue: f64,
    pub blocked: f64,
    /// Failed, until retried.
    pub failed: f64,
    /// In review: the merge queue, the gate and its retries.
    pub merge: f64,
    /// Headless sessions that ended without finishing the task (crash, plan limit, timeout).
    pub retry: f64,
    /// Any of the above while the board was paused.
    pub paused: f64,
    /// The sum of the causes.
    pub total: f64,
    /// Subtracted from the causes: minutes an open decision waited on a person.
    pub person_wait: f64,
}

/// Planned estimate (its mode) against the measured work minutes, over done tasks that have both.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimateError {
    pub tasks: usize,
    pub estimate_min: f64,
    pub actual_min: f64,
    /// `actual / estimate`: above 1 the plan was optimistic.
    pub ratio: Option<f64>,
    /// Mean of `|actual - estimate| / estimate`, in percent.
    pub mean_abs_pct: Option<f64>,
}

/// One stretch of a task in one status.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub status: TaskStatus,
    pub at: String,
    /// 0 for done and cancelled, which end the timeline.
    pub min: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskReport {
    pub task_id: String,
    pub key: String,
    pub status: TaskStatus,
    pub fix: bool,
    pub outcome: Option<thrust_core::outcome::Outcome>,
    pub attempts: Option<u32>,
    pub timeline: Vec<Segment>,
    /// Headless session minutes when it had sessions, else minutes running per its events.
    pub work_min: Option<f64>,
    pub estimate_min: Option<f64>,
    /// `(work - estimate) / estimate` in percent, once done.
    pub estimate_error_pct: Option<f64>,
    pub tokens: Tokens,
    pub lost: Lost,
    /// `Some(drifted)` for a task that reached the gate's verify (fix tasks excepted): whether
    /// its own checks were green and its gate went red. See [`Drift`].
    pub drifted: Option<bool>,
    /// The task's scope spillover; `None` for a task that never started. See [`Spillover`].
    pub spillover: Option<TaskSpill>,
    /// The latest shadow verifier run on the task: `pass`, `fail`, `unsure` or `error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
}

impl Service<'_> {
    pub fn report(&self, board_id: &str) -> Result<BoardReport> {
        self.report_at(board_id, Clock::now())
    }

    /// The report of `board_id` with a paired comparison against `other` (see
    /// `docs/measurement.md`): differences are `board_id` minus `other`.
    pub fn report_compare(&self, board_id: &str, other: &str) -> Result<BoardReport> {
        self.report_compare_at(board_id, other, Clock::now())
    }

    pub fn report_compare_at(
        &self,
        board_id: &str,
        other: &str,
        now: jiff::Timestamp,
    ) -> Result<BoardReport> {
        let mut r = self.report_at(board_id, now)?;
        let o = self.report_at(other, now)?;
        r.comparison = Some(compare(&r, &o));
        Ok(r)
    }

    /// The report with open intervals closed at `now`.
    pub fn report_at(&self, board_id: &str, now: jiff::Timestamp) -> Result<BoardReport> {
        self.read(|c| {
            let v = self.view(c, board_id)?;
            let outcomes = super::outcome::list(c, board_id)?;
            let now_ms = now.as_millisecond();
            let events = load_events(c, board_id)?;
            let sessions = load_sessions(c, board_id, now_ms)?;
            let decisions = load_decisions(c, board_id, now_ms)?;
            let runs = load_runs(c, board_id)?;
            let reds = load_reds(c, board_id)?;
            let gates = drift::load(c, board_id)?;
            let spill = spill::load(c, board_id, &v.board.repo_root, self.store().path())?;
            let verdicts = verifier::load(c, board_id)?;
            let flaky = load_flaky(c, board_id)?;
            let rules = load_rules(c, board_id)?;
            Ok(build(
                v.board.id,
                v.board.status,
                v.counts,
                &v.tasks,
                outcomes,
                &Inputs {
                    events,
                    sessions,
                    decisions,
                    runs,
                    reds,
                    gates,
                    spill,
                    verdicts,
                    flaky,
                    rules,
                    fold: cfg!(any(windows, target_os = "macos")),
                    now_ms,
                    at: clock::iso(now),
                },
            ))
        })
    }
}

/// Epoch milliseconds, `[start, end)`.
type Span = (i64, i64);

struct Event {
    at: i64,
    at_text: String,
    kind: String,
    task_id: Option<String>,
    from: Option<String>,
    to: Option<String>,
    data: Value,
}

struct Session {
    task_id: String,
    span: Span,
    uncapped: bool,
    ended: bool,
    outcome: Option<String>,
    tokens_in: u64,
    tokens_out: u64,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
    cost_usd: Option<f64>,
    /// The estimate for an ended session with no `cost_usd`.
    cost_estimate: Option<f64>,
    first_step: Option<i64>,
    steps: usize,
    /// The hash of the session's prompt prefix, when the store records one.
    prefix: Option<String>,
    /// The session's peak context and assistant turns; `None` when not recorded.
    peak_ctx: Option<u64>,
    turns: Option<u64>,
    /// Wasted tool calls from the session's stored usage; `None` without one.
    wasted: Option<u64>,
}

struct Decision {
    task_id: Option<String>,
    span: Span,
}

struct Inputs {
    events: Vec<Event>,
    sessions: Vec<Session>,
    decisions: Vec<Decision>,
    runs: Vec<RunSpan>,
    reds: Vec<RedRow>,
    gates: drift::DriftInputs,
    spill: spill::SpillInputs,
    verdicts: Vec<verifier::Row>,
    flaky: Vec<FlakyTest>,
    rules: Vec<GateRule>,
    /// Match write scopes case-insensitively.
    fold: bool,
    now_ms: i64,
    /// `now_ms` as stored text.
    at: String,
}

fn ms(s: &str) -> Option<i64> {
    clock::parse_iso(s).map(|t| t.as_millisecond())
}

fn u64_of(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn load_events(c: &Conn, board_id: &str) -> Result<Vec<Event>> {
    let mut st = c.prepare(
        "SELECT at, type, task_id, data_json FROM events
         WHERE board_id = ?1 AND type IN ('task.status', 'board.status', ?2) ORDER BY seq",
    )?;
    let rows = st.query_map([board_id, FORECAST_EVENT], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (at_text, kind, task_id, data) = row?;
        let Some(at) = ms(&at_text) else { continue };
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let field = |k: &str| data.get(k).and_then(Value::as_str).map(str::to_owned);
        let (from, to) = (field("from"), field("to"));
        out.push(Event {
            at,
            from,
            to,
            at_text,
            kind,
            task_id,
            data,
        });
    }
    Ok(out)
}

fn has_column(c: &Conn, table: &str, col: &str) -> Result<bool> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        [table, col],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn has_cache_columns(c: &Conn) -> Result<bool> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('run_sessions') WHERE name IN (?1, ?2)",
        [CACHE_READ_COL, CACHE_CREATION_COL],
        |r| r.get(0),
    )?;
    Ok(n == 2)
}

fn load_sessions(c: &Conn, board_id: &str, now_ms: i64) -> Result<Vec<Session>> {
    let cache = if has_cache_columns(c)? {
        format!("rs.{CACHE_READ_COL}, rs.{CACHE_CREATION_COL}")
    } else {
        "NULL, NULL".to_owned()
    };
    let prefix = if has_column(c, "run_sessions", PREFIX_COL)? {
        format!("rs.{PREFIX_COL}")
    } else {
        "NULL".to_owned()
    };
    let opt = |col: &str| -> Result<String> {
        Ok(if has_column(c, "run_sessions", col)? {
            format!("rs.{col}")
        } else {
            "NULL".to_owned()
        })
    };
    let (peak, turns) = (opt(PEAK_CTX_COL)?, opt(TURNS_COL)?);
    let mut st = c.prepare(&format!(
        "SELECT rs.task_id, rs.started_at, rs.ended_at, rs.outcome, rs.tokens_in, rs.tokens_out,
                rs.cost_usd, {cache}, {prefix},
                (SELECT MIN(s.at) FROM run_steps s WHERE s.session_id = rs.id),
                (SELECT COUNT(*) FROM run_steps s WHERE s.session_id = rs.id),
                {peak}, {turns}, (SELECT m.value FROM meta m WHERE m.key = ?2 || rs.id),
                r.workers = 0, rs.id
         FROM run_sessions rs JOIN runs r ON r.id = rs.run_id
         WHERE r.board_id = ?1 ORDER BY rs.started_at, rs.id"
    ))?;
    let rows = st.query_map([board_id, super::activity::USAGE_KEY], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<f64>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<String>>(10)?,
            r.get::<_, i64>(11)?,
            r.get::<_, Option<i64>>(12)?,
            r.get::<_, Option<i64>>(13)?,
            r.get::<_, Option<String>>(14)?,
            r.get::<_, bool>(15)?,
            r.get::<_, String>(16)?,
        ))
    })?;
    let estimates = cost::estimates(c, board_id)?;
    let mut out = Vec::new();
    for row in rows {
        let (
            task_id,
            start,
            end,
            outcome,
            t_in,
            t_out,
            cost,
            cr,
            cc,
            prefix,
            first,
            steps,
            peak_ctx,
            turns,
            usage,
            uncapped,
            id,
        ) = row?;
        let Some(start) = ms(&start) else { continue };
        let end_ms = end.as_deref().and_then(ms);
        out.push(Session {
            task_id,
            span: (start, end_ms.unwrap_or(now_ms).max(start)),
            uncapped,
            ended: end_ms.is_some(),
            outcome,
            tokens_in: u64_of(t_in),
            tokens_out: u64_of(t_out),
            cache_read: cr.map(u64_of),
            cache_creation: cc.map(u64_of),
            cost_usd: cost,
            cost_estimate: estimates.get(&id).copied(),
            first_step: first.as_deref().and_then(ms),
            steps: usize::try_from(steps).unwrap_or(usize::MAX),
            prefix: prefix.filter(|p| !p.is_empty()),
            peak_ctx: peak_ctx.map(u64_of),
            turns: turns.map(u64_of),
            wasted: usage
                .and_then(|u| serde_json::from_str::<super::activity::SessionUsage>(&u).ok())
                .map(|u| u64::from(u.wasted_turns)),
        });
    }
    Ok(out)
}

fn load_decisions(c: &Conn, board_id: &str, now_ms: i64) -> Result<Vec<Decision>> {
    let mut st =
        c.prepare("SELECT task_id, created_at, answered_at FROM decisions WHERE board_id = ?1")?;
    let rows = st.query_map([board_id], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (task_id, created, answered) = row?;
        let Some(start) = ms(&created) else { continue };
        let end = answered.as_deref().and_then(ms).unwrap_or(now_ms);
        out.push(Decision {
            task_id,
            span: (start, end.max(start)),
        });
    }
    Ok(out)
}

fn minutes(ms: i64) -> f64 {
    ms as f64 / 60_000.0
}

/// Two decimals, so the JSON stays readable and stable.
fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Sorted, merged, non-empty spans.
fn union(mut v: Vec<Span>) -> Vec<Span> {
    v.retain(|s| s.1 > s.0);
    v.sort_unstable();
    let mut out: Vec<Span> = Vec::with_capacity(v.len());
    for s in v {
        match out.last_mut() {
            Some(last) if s.0 <= last.1 => last.1 = last.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

/// Milliseconds of `s` that `set` (a [`union`]) covers.
fn covered(s: Span, set: &[Span]) -> i64 {
    set.iter()
        .map(|&(a, b)| (s.1.min(b) - s.0.max(a)).max(0))
        .sum()
}

/// The parts of `s` that `set` (a [`union`]) does not cover.
fn uncovered(s: Span, set: &[Span]) -> Vec<Span> {
    let mut out = Vec::new();
    let mut at = s.0;
    for &(a, b) in set {
        if b <= at || a >= s.1 {
            continue;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < s.1 {
        out.push((at, s.1));
    }
    out
}

#[derive(Clone, Copy)]
enum Cause {
    Queue,
    Blocked,
    Failed,
    Merge,
    Retry,
}

impl Lost {
    /// Adds `span` lost to `cause`: its person-wait part to `person_wait`, its paused part to
    /// `paused`, the rest to the cause.
    fn add(&mut self, cause: Cause, span: Span, person: &[Span], paused: &[Span]) {
        let len = (span.1 - span.0).max(0);
        if len == 0 {
            return;
        }
        let waited = covered(span, person);
        let idle: i64 = uncovered(span, person)
            .into_iter()
            .map(|p| covered(p, paused))
            .sum();
        self.person_wait += minutes(waited);
        self.paused += minutes(idle);
        let rest = minutes(len - waited - idle);
        match cause {
            Cause::Queue => self.queue += rest,
            Cause::Blocked => self.blocked += rest,
            Cause::Failed => self.failed += rest,
            Cause::Merge => self.merge += rest,
            Cause::Retry => self.retry += rest,
        }
    }

    fn sum(&mut self, o: &Lost) {
        self.queue += o.queue;
        self.blocked += o.blocked;
        self.failed += o.failed;
        self.merge += o.merge;
        self.retry += o.retry;
        self.paused += o.paused;
        self.person_wait += o.person_wait;
    }

    fn finish(mut self) -> Lost {
        self.total =
            self.queue + self.blocked + self.failed + self.merge + self.retry + self.paused;
        for x in [
            &mut self.queue,
            &mut self.blocked,
            &mut self.failed,
            &mut self.merge,
            &mut self.retry,
            &mut self.paused,
            &mut self.total,
            &mut self.person_wait,
        ] {
            *x = r2(*x);
        }
        self
    }
}

fn cause_of(s: TaskStatus) -> Option<Cause> {
    match s {
        TaskStatus::Ready | TaskStatus::Queued => Some(Cause::Queue),
        TaskStatus::Blocked => Some(Cause::Blocked),
        TaskStatus::Failed => Some(Cause::Failed),
        TaskStatus::Review => Some(Cause::Merge),
        TaskStatus::Pending | TaskStatus::Running | TaskStatus::Done | TaskStatus::Cancelled => {
            None
        }
    }
}

fn terminal(s: TaskStatus) -> bool {
    matches!(s, TaskStatus::Done | TaskStatus::Cancelled)
}

/// A fix task's key: `<root>-fix-<n>`.
fn fix_key(key: &str) -> bool {
    key.rsplit_once("-fix-")
        .is_some_and(|(root, n)| !root.is_empty() && n.parse::<u32>().is_ok())
}

/// The startup tokens of `s`: its tokens times the share of its length before its first tool
/// step. `None` when that is unknown: still running, no step, or steps trimmed to
/// [`MAX_STEPS`] (the first kept step may not be the first one).
fn startup_tokens(s: &Session) -> Option<u64> {
    let first = s.first_step?;
    let len = s.span.1 - s.span.0;
    let lead = first - s.span.0;
    if !s.ended || s.steps >= MAX_STEPS || len <= 0 || lead < 0 || lead > len {
        return None;
    }
    let tokens = s.tokens_in.saturating_add(s.tokens_out);
    Some((tokens as f64 * lead as f64 / len as f64).round() as u64)
}

fn add_opt(to: &mut Option<u64>, v: Option<u64>) {
    if let Some(v) = v {
        *to = Some(to.unwrap_or(0).saturating_add(v));
    }
}

fn tokens_of<'a>(sessions: impl Iterator<Item = &'a Session>) -> Tokens {
    let mut t = Tokens::default();
    let mut all_cache = true;
    for s in sessions {
        t.sessions += 1;
        t.input = t.input.saturating_add(s.tokens_in);
        t.output = t.output.saturating_add(s.tokens_out);
        all_cache &= s.cache_read.is_some();
        add_opt(&mut t.cache_read, s.cache_read);
        add_opt(&mut t.cache_creation, s.cache_creation);
        if let Some(c) = s.cost_usd {
            *t.cost_usd.get_or_insert(0.0) += c;
        } else if let Some(c) = s.cost_estimate {
            *t.cost_estimated_usd.get_or_insert(0.0) += c;
            t.cost_estimated_sessions += 1;
        } else if s.ended && s.tokens_in.saturating_add(s.tokens_out) > 0 {
            t.cost_unknown_sessions += 1;
        }
        if let Some(st) = startup_tokens(s) {
            let total = s.tokens_in.saturating_add(s.tokens_out);
            t.startup_sessions += 1;
            t.startup = t.startup.saturating_add(st);
            t.work = t.work.saturating_add(total.saturating_sub(st));
        }
    }
    if !all_cache {
        // A rate over some sessions' reads and every session's input would be wrong.
        t.cache_read = None;
        t.cache_creation = None;
    }
    t.cache_read_rate = match t.cache_read {
        Some(r) if t.input > 0 => Some(r2(r as f64 / t.input as f64)),
        _ => None,
    };
    t
}

fn build(
    board_id: String,
    status: BoardStatus,
    counts: Counts,
    tasks: &[Task],
    outcomes: Vec<OutcomeRecord>,
    inp: &Inputs,
) -> BoardReport {
    let now = inp.now_ms;

    // The board: first start, end, paused spans.
    let mut started: Option<i64> = None;
    let mut ended: Option<i64> = None;
    let mut paused_from: Option<i64> = None;
    let mut paused: Vec<Span> = Vec::new();
    for e in inp.events.iter().filter(|e| e.kind == "board.status") {
        let to = e.to.as_deref().and_then(BoardStatus::parse);
        if to == Some(BoardStatus::Running) && started.is_none() {
            started = Some(e.at);
        }
        if let Some(p) = paused_from.take() {
            paused.push((p, e.at));
        }
        match to {
            Some(BoardStatus::Paused) => paused_from = Some(e.at),
            Some(BoardStatus::Done | BoardStatus::Cancelled) => ended = Some(e.at),
            _ => ended = None,
        }
    }
    if let Some(p) = paused_from {
        paused.push((p, now));
    }
    let paused = union(paused);
    let wall_min = started.map(|s| r2(minutes(ended.unwrap_or(now).max(s) - s)));

    let board_waits: Vec<Span> = inp
        .decisions
        .iter()
        .filter(|d| d.task_id.is_none())
        .map(|d| d.span)
        .collect();

    let mut reports = Vec::with_capacity(tasks.len());
    let mut board_lost = Lost::default();
    let mut fix = FixShare::default();
    let (mut fix_tokens, mut all_tokens) = (0u64, 0u64);
    let (mut fix_min, mut all_min) = (0.0f64, 0.0f64);
    let mut est = EstimateError::default();
    let mut abs_pct = Vec::new();
    let mut ready_spans: Vec<Span> = Vec::new();

    for t in tasks {
        let outcome = outcomes.iter().find(|o| o.task_id == t.id);
        let is_fix = fix_key(&t.key) || outcome.is_some_and(|o| o.fix_of.is_some());

        // Timeline from the task's status events.
        let evs: Vec<&Event> = inp
            .events
            .iter()
            .filter(|e| e.kind == "task.status" && e.task_id.as_deref() == Some(&t.id))
            .collect();
        let first_status = evs
            .first()
            .and_then(|e| e.from.as_deref())
            .and_then(TaskStatus::parse)
            .unwrap_or(t.status);
        let created = ms(&t.created_at).unwrap_or_else(|| evs.first().map_or(now, |e| e.at));
        let mut marks: Vec<(TaskStatus, i64, String)> =
            vec![(first_status, created, t.created_at.clone())];
        for e in &evs {
            if let Some(to) = e.to.as_deref().and_then(TaskStatus::parse) {
                marks.push((to, e.at, e.at_text.clone()));
            }
        }
        let mut timeline = Vec::with_capacity(marks.len());
        let mut spans: Vec<(TaskStatus, Span)> = Vec::with_capacity(marks.len());
        for (i, (st, at, text)) in marks.iter().enumerate() {
            let end = match marks.get(i + 1) {
                Some(next) => next.1,
                None if terminal(*st) => *at,
                None => now,
            };
            let span = (*at, end.max(*at));
            spans.push((*st, span));
            timeline.push(Segment {
                status: *st,
                at: text.clone(),
                min: r2(minutes(span.1 - span.0)),
            });
        }

        // Sessions, work, tokens.
        let sessions: Vec<&Session> = inp.sessions.iter().filter(|s| s.task_id == t.id).collect();
        let work_ms: i64 = if sessions.is_empty() {
            spans
                .iter()
                .filter(|(s, _)| *s == TaskStatus::Running)
                .map(|(_, sp)| sp.1 - sp.0)
                .sum()
        } else {
            sessions.iter().map(|s| s.span.1 - s.span.0).sum()
        };
        let work_min = (work_ms > 0).then(|| minutes(work_ms));
        let tokens = tokens_of(sessions.iter().copied());

        // Lost time.
        let person = union(
            inp.decisions
                .iter()
                .filter(|d| d.task_id.as_deref() == Some(&t.id))
                .map(|d| d.span)
                .chain(board_waits.iter().copied())
                .collect(),
        );
        ready_spans.extend(
            spans
                .iter()
                .filter(|(s, _)| matches!(s, TaskStatus::Ready | TaskStatus::Queued))
                .map(|(_, sp)| *sp),
        );
        let mut lost = Lost::default();
        for (st, span) in &spans {
            if let Some(c) = cause_of(*st) {
                lost.add(c, *span, &person, &paused);
            }
        }
        for s in &sessions {
            if s.ended && s.outcome.as_deref() != Some("done") {
                lost.add(Cause::Retry, s.span, &person, &paused);
            }
        }
        board_lost.sum(&lost);

        // Fix share and estimate error.
        let tok = tokens.input.saturating_add(tokens.output);
        all_tokens = all_tokens.saturating_add(tok);
        all_min += work_min.unwrap_or(0.0);
        if is_fix {
            fix.fix_tasks += 1;
            fix_tokens = fix_tokens.saturating_add(tok);
            fix_min += work_min.unwrap_or(0.0);
        }
        let estimate_min = t
            .plan
            .as_ref()
            .and_then(|p| p.estimate())
            .map(|e| e.mode)
            .filter(|m| m.is_finite() && *m > 0.0);
        let estimate_error_pct = match (estimate_min, work_min) {
            (Some(e), Some(w)) if t.status == TaskStatus::Done => {
                est.tasks += 1;
                est.estimate_min += e;
                est.actual_min += w;
                let pct = (w - e) / e * 100.0;
                abs_pct.push(pct.abs());
                Some(r2(pct))
            }
            _ => None,
        };

        reports.push(TaskReport {
            task_id: t.id.clone(),
            key: t.key.clone(),
            status: t.status,
            fix: is_fix,
            outcome: outcome.map(|o| o.outcome),
            attempts: outcome.map(|o| o.attempts),
            timeline,
            work_min: work_min.map(r2),
            estimate_min,
            estimate_error_pct,
            tokens,
            lost: lost.finish(),
            drifted: None,
            spillover: None,
            verifier: None,
        });
    }

    fix.tokens = (all_tokens > 0).then(|| r2(fix_tokens as f64 / all_tokens as f64));
    fix.minutes = (all_min > 0.0).then(|| r2(fix_min / all_min));
    if est.tasks > 0 {
        est.ratio = Some(r2(est.actual_min / est.estimate_min));
        est.mean_abs_pct = Some(r2(abs_pct.iter().sum::<f64>() / abs_pct.len() as f64));
        est.estimate_min = r2(est.estimate_min);
        est.actual_min = r2(est.actual_min);
    }

    let board_end = ended.unwrap_or(now);
    let forecast = forecast_check(&inp.events, wall_min);
    let idle = idle_of(inp, board_end, &ready_spans, &paused);
    let tokens = tokens_of(inp.sessions.iter());
    let counterfactuals = counterfactuals(tasks, &reports, inp, &tokens);
    let cache = cache_view(&inp.sessions);
    let reds = red_gates(tasks, &inp.reds, inp.fold);
    let (drift, drifted) = drift::drift(tasks, &inp.gates, inp.fold);
    for (r, d) in reports.iter_mut().zip(drifted) {
        r.drifted = d;
    }
    let started: Vec<bool> = reports
        .iter()
        .map(|r| r.timeline.iter().any(|s| s.status == TaskStatus::Running))
        .collect();
    let (spillover, spilled) = spill::spillover(tasks, &started, &inp.spill, inp.fold);
    for (r, s) in reports.iter_mut().zip(spilled) {
        r.spillover = s;
    }
    let (verifier, verdicts) = verifier::view(tasks, &reports, &inp.verdicts);
    for (r, v) in reports.iter_mut().zip(verdicts) {
        r.verifier = v;
    }
    let context = context_view(&inp.sessions, &inp.reds);
    let out_totals = totals(&outcomes);
    let calibration = calibration_metrics(&outcomes, tasks.len(), &out_totals);

    BoardReport {
        board_id,
        status,
        counts,
        totals: out_totals,
        outcomes,
        at: inp.at.clone(),
        wall_min,
        tokens,
        fix,
        lost: board_lost.finish(),
        estimate: est,
        tasks: reports,
        forecast,
        idle,
        counterfactuals,
        cache,
        reds,
        drift,
        spillover,
        verifier,
        quarantine: inp.flaky.clone(),
        gate_rules: inp.rules.clone(),
        comparison: None,
        context,
        calibration,
    }
}

fn calibration_metrics(
    outcomes: &[OutcomeRecord],
    task_count: usize,
    totals: &OutcomeTotals,
) -> CalibrationMetrics {
    let retries = totals
        .attempts
        .saturating_sub((totals.landed + totals.failed) as u64);
    let retry_density = (task_count > 0).then(|| retries as f64 / task_count as f64);
    let first_pass_total = outcomes
        .iter()
        .filter(|o| o.outcome == thrust_core::outcome::Outcome::Landed && o.attempts == 1)
        .count();
    let first_pass_rate =
        (!outcomes.is_empty()).then(|| first_pass_total as f64 / outcomes.len() as f64);
    let mut b_low = (0usize, 0usize);
    let mut b_mid = (0usize, 0usize);
    let mut b_high = (0usize, 0usize);
    for o in outcomes {
        let fp = usize::from(o.outcome == thrust_core::outcome::Outcome::Landed && o.attempts == 1);
        let slot = if o.tokens_in < 50_000 {
            &mut b_low
        } else if o.tokens_in < 150_000 {
            &mut b_mid
        } else {
            &mut b_high
        };
        slot.0 += 1;
        slot.1 += fp;
    }
    let mk = |label: &str, (n, fp): (usize, usize)| TokenBucketRate {
        label: label.to_owned(),
        tasks: n,
        first_pass: fp,
        rate: (n > 0).then(|| fp as f64 / n as f64),
    };
    CalibrationMetrics {
        retry_density,
        first_pass_rate,
        first_pass_by_tokens: vec![
            mk("<50k", b_low),
            mk("50k-150k", b_mid),
            mk("150k+", b_high),
        ],
    }
}

// --- Forecast, idle capacity, counterfactuals, cache, reds, quarantine, gate rules, comparison.

/// The plan-time forecast (`plan.forecast`, minutes) against the measured wall.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastCheck {
    pub p50_min: f64,
    pub p80_min: f64,
    /// The board's `wallMin`.
    pub measured_min: Option<f64>,
    /// `(measured - p50) / p50` in percent: positive means slower than forecast.
    pub error_pct: Option<f64>,
    pub within_p80: Option<bool>,
}

/// Worker-minutes of runner capacity, and why the idle part was idle.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Idle {
    /// Configured workers of capped runs times their minutes.
    pub capacity_min: f64,
    /// Worker-minutes a headless session ran.
    pub busy_min: f64,
    pub idle_min: f64,
    /// Idle with nothing ready: the dependency graph held the work back.
    pub dag_bound: f64,
    /// Idle while a task was ready: admission (memory, slots, limits) did not start it.
    pub admission_bound: f64,
    /// Idle while the board was paused.
    pub paused: f64,
}

/// The simulator's makespan on the board's real durations, and what-ifs against it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counterfactuals {
    /// Largest configured cap or observed concurrency under an uncapped policy, at least 1.
    pub workers: u32,
    /// The simulated makespan of the board as it ran, minutes.
    pub baseline_min: f64,
    /// Spin-up per session used for the what-ifs (measured when the board has measured ones).
    pub spinup_min: f64,
    pub spinup_tokens: u64,
    pub items: Vec<Counterfactual>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counterfactual {
    /// `fuse`, `split` or `workers`.
    pub kind: String,
    /// The tasks it changes (none for `workers`).
    pub task_ids: Vec<String>,
    /// The worker count it simulates.
    pub workers: u32,
    pub makespan_min: f64,
    /// `makespan - baseline`: negative is faster.
    pub delta_min: f64,
    /// Spin-up tokens saved: positive for fewer sessions, negative for more.
    pub tokens_saved: i64,
}

/// Cache-read rate by prompt prefix and by gap since the previous session.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheView {
    pub by_prefix: Vec<CacheGroup>,
    /// `first`, `under5m` and `over5m`.
    pub by_gap: Vec<CacheGroup>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheGroup {
    /// The prefix hash (`unrecorded` without one) or the gap bucket.
    pub group: String,
    pub sessions: usize,
    /// Sessions with recorded cache reads; `input` and `cacheRead` sum over these.
    pub measured: usize,
    pub input: u64,
    pub cache_read: u64,
    pub rate: Option<f64>,
}

/// Red gate runs by class (see `docs/measurement.md`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedGates {
    pub runs: usize,
    pub semantic: usize,
    pub infra: usize,
    pub format: usize,
    pub outside_scope: usize,
    pub own_test: usize,
    /// A cached red, or one without output.
    pub unknown: usize,
    /// Oldest first.
    pub list: Vec<RedRun>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedRun {
    pub task_id: String,
    pub at: String,
    pub class: RedClass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RedClass {
    Semantic,
    Infra,
    Format,
    OutsideScope,
    OwnTest,
    Unknown,
}

impl RedClass {
    pub fn as_str(self) -> &'static str {
        match self {
            RedClass::Semantic => "semantic",
            RedClass::Infra => "infra",
            RedClass::Format => "format",
            RedClass::OutsideScope => "outside-scope",
            RedClass::OwnTest => "own-test",
            RedClass::Unknown => "unknown",
        }
    }
}

/// A test that failed and passed on the rerun of the same gate.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlakyTest {
    /// Test output text: untrusted.
    pub test_id: String,
    /// The task of its latest flaky gate.
    pub task_id: String,
    /// Gates it flaked in.
    pub gates: usize,
}

/// A learned gate rule in force (not revoked).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateRule {
    /// A command shape: untrusted.
    pub shape: String,
    pub verdict: String,
    pub source: String,
    /// `pinned` when a person set it, else `promoted` (learned from clean runs).
    pub kind: String,
    pub clean_runs: i64,
    pub tasks: i64,
    pub strikes: i64,
}

/// A paired comparison of this board against another, task by task.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub other_board_id: String,
    /// Tasks with the same key on both boards (fix tasks left out).
    pub pairs: usize,
    pub seed: u64,
    pub resamples: usize,
    pub metrics: Vec<PairedMetric>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedMetric {
    /// `landedFirstTry`, `costPerLanded`, `queueWaitMin`, `integrationDrift` or `scopeSpillover`.
    pub metric: String,
    /// `higher` or `lower`.
    pub better: String,
    pub pairs: usize,
    /// The median of this board's value minus the other's, per pair.
    pub median_diff: Option<f64>,
    pub ci_low: Option<f64>,
    pub ci_high: Option<f64>,
    /// `improved` or `worse` only when the 95% interval excludes zero, else `no difference`;
    /// `too few pairs` under [`MIN_PAIRS`].
    pub verdict: String,
}

/// Optional per-session prompt prefix hash column.
const PREFIX_COL: &str = "prompt_prefix_hash";
/// Per-session peak context and turn columns (store v13); NULL or missing reads as unknown.
const PEAK_CTX_COL: &str = "peak_ctx_tokens";
const TURNS_COL: &str = "turns";
/// The context view's buckets.
const CTX_BUCKETS: usize = 10;
/// A task under this many work minutes is short enough to fuse.
const SHORT_MIN: f64 = 15.0;
/// A task at or over this many work minutes is L/XL.
const LARGE_MIN: f64 = 45.0;
/// The prompt cache's lifetime.
const CACHE_TTL_MS: i64 = 5 * 60_000;
/// Fixed, so a report is reproducible.
pub const BOOTSTRAP_SEED: u64 = 0x7468_7275_7374;
pub const BOOTSTRAP_RESAMPLES: usize = 2000;
/// Fewer pairs than this give no verdict.
pub const MIN_PAIRS: usize = 3;

struct RunSpan {
    start: i64,
    /// `None` while the run is open (or its process died without closing it).
    end: Option<i64>,
    workers: Option<u32>,
}

struct RedRow {
    task_id: String,
    at: String,
    output: Option<String>,
}

fn load_runs(c: &Conn, board_id: &str) -> Result<Vec<RunSpan>> {
    let mut st = c.prepare("SELECT started_at, ended_at, workers FROM runs WHERE board_id = ?1")?;
    let rows = st.query_map([board_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (start, end, workers) = row?;
        let Some(start) = ms(&start) else { continue };
        out.push(RunSpan {
            start,
            end: end.as_deref().and_then(ms),
            // Zero in the integer column represents an uncapped run.
            workers: (workers != 0).then(|| u32::try_from(workers.max(1)).unwrap_or(1)),
        });
    }
    Ok(out)
}

/// The board's red gate verify runs (not the base check of the target), oldest first.
fn load_reds(c: &Conn, board_id: &str) -> Result<Vec<RedRow>> {
    let mut st = c.prepare(
        "SELECT e.task_id, e.data_json, e.at FROM evidence e JOIN tasks t ON t.id = e.task_id
         WHERE t.board_id = ?1 AND e.kind = 'verify' AND e.ok = 0 ORDER BY e.id",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (task_id, data, at) = row?;
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        if data.get("gate").and_then(Value::as_bool) != Some(true)
            || data.get("run").and_then(Value::as_u64) == Some(3)
        {
            continue;
        }
        let output = data
            .get("output")
            .and_then(Value::as_str)
            .filter(|o| !o.trim().is_empty())
            .map(str::to_owned);
        out.push(RedRow {
            task_id,
            at,
            output,
        });
    }
    Ok(out)
}

/// Tests that failed and passed in the same gate (merge item and attempt), newest first.
fn load_flaky(c: &Conn, board_id: &str) -> Result<Vec<FlakyTest>> {
    let mut st = c.prepare(
        "SELECT test_id, COUNT(*), MAX(at),
                (SELECT f.task_id FROM test_results f JOIN merge_items fm ON fm.id = f.merge_item
                 WHERE fm.board_id = ?1 AND f.test_id = g.test_id
                 ORDER BY f.recorded_at DESC LIMIT 1)
         FROM (SELECT t.test_id, MAX(t.recorded_at) AS at FROM test_results t
               JOIN merge_items m ON m.id = t.merge_item
               WHERE m.board_id = ?1
               GROUP BY t.merge_item, t.attempt, t.test_id
               HAVING SUM(t.outcome = 'fail') > 0 AND SUM(t.outcome = 'pass') > 0) g
         GROUP BY test_id ORDER BY MAX(at) DESC, test_id",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok(FlakyTest {
            test_id: r.get(0)?,
            gates: usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
            task_id: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Rules in force for the board's repo: keyed by its root, or by a repo key its tasks' judged
/// calls used.
fn load_rules(c: &Conn, board_id: &str) -> Result<Vec<GateRule>> {
    let mut st = c.prepare(
        "SELECT shape, verdict, source, clean_runs, tasks, strikes FROM gate_rules
         WHERE revoked_at IS NULL
           AND (repo_key = (SELECT repo_root FROM boards WHERE id = ?1)
                OR repo_key IN (SELECT DISTINCT g.repo_key FROM gate_runs g
                                JOIN tasks t ON t.id = g.task_id WHERE t.board_id = ?1))
         ORDER BY created_at, id",
    )?;
    let rows = st.query_map([board_id], |r| {
        let source: String = r.get(2)?;
        Ok(GateRule {
            shape: r.get(0)?,
            verdict: r.get(1)?,
            kind: if crate::gate::rules::is_pinned(&source) {
                "pinned".to_owned()
            } else {
                "promoted".to_owned()
            },
            source,
            clean_runs: r.get(3)?,
            tasks: r.get(4)?,
            strikes: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The last `plan.forecast` event against the measured wall.
fn forecast_check(events: &[Event], wall_min: Option<f64>) -> Option<ForecastCheck> {
    let e = events.iter().rev().find(|e| e.kind == FORECAST_EVENT)?;
    let f = |k: &str| e.data.get(k).and_then(Value::as_f64);
    let (p50, p80) = (f("p50")?, f("p80")?);
    let error_pct = match wall_min {
        Some(w) if p50 > 0.0 => Some(r2((w - p50) / p50 * 100.0)),
        _ => None,
    };
    Some(ForecastCheck {
        p50_min: r2(p50),
        p80_min: r2(p80),
        measured_min: wall_min,
        error_pct,
        within_p80: wall_min.map(|w| w <= p80),
    })
}

/// How many of `spans` cover all of `[a, b)`.
fn active(spans: impl Iterator<Item = Span>, a: i64, b: i64) -> usize {
    spans.filter(|s| s.0 <= a && s.1 >= b).count()
}

/// Idle runner capacity, each idle worker-minute split by what was ready then. A run counts
/// until it ended, or until the board ended (else the report) when it never closed.
fn idle_of(inp: &Inputs, board_end: i64, ready: &[Span], paused: &[Span]) -> Option<Idle> {
    let runs: Vec<(Span, u32)> = inp
        .runs
        .iter()
        .filter_map(|r| {
            let workers = r.workers?;
            let end = r.end.unwrap_or(board_end).min(board_end);
            Some(((r.start, end.max(r.start)), workers))
        })
        .filter(|(s, _)| s.1 > s.0)
        .collect();
    if runs.is_empty() {
        return None;
    }
    let mut points: Vec<i64> = runs.iter().flat_map(|(s, _)| [s.0, s.1]).collect();
    let sessions: Vec<Span> = inp
        .sessions
        .iter()
        .filter(|s| !s.uncapped)
        .map(|s| s.span)
        .collect();
    for s in sessions.iter().chain(ready).chain(paused) {
        points.extend([s.0, s.1]);
    }
    points.sort_unstable();
    points.dedup();
    let mut idle = Idle::default();
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        let cap: u32 = runs
            .iter()
            .filter(|(s, _)| s.0 <= a && s.1 >= b)
            .map(|(_, n)| *n)
            .sum();
        if cap == 0 {
            continue;
        }
        let cap = cap as usize;
        let busy = active(sessions.iter().copied(), a, b).min(cap);
        let free = cap - busy;
        let len = minutes(b - a);
        idle.capacity_min += cap as f64 * len;
        idle.busy_min += busy as f64 * len;
        if free == 0 {
            continue;
        }
        if active(paused.iter().copied(), a, b) > 0 {
            idle.paused += free as f64 * len;
            continue;
        }
        let waiting = active(ready.iter().copied(), a, b).min(free);
        idle.admission_bound += waiting as f64 * len;
        idle.dag_bound += (free - waiting) as f64 * len;
    }
    idle.idle_min = idle.capacity_min - idle.busy_min;
    for x in [
        &mut idle.capacity_min,
        &mut idle.busy_min,
        &mut idle.idle_min,
        &mut idle.dag_bound,
        &mut idle.admission_bound,
        &mut idle.paused,
    ] {
        *x = r2(*x);
    }
    Some(idle)
}

/// The board as the simulator sees it: one task per live task (keyed by id), its measured work
/// minutes (else its estimate's mode, else 0) and its dependencies among live tasks.
fn sim_board(tasks: &[Task], reports: &[TaskReport]) -> (Vec<SimTask>, BTreeMap<String, f64>) {
    let live: BTreeSet<&str> = tasks
        .iter()
        .filter(|t| t.status != TaskStatus::Cancelled)
        .map(|t| t.id.as_str())
        .collect();
    let mut sim = Vec::new();
    let mut dur = BTreeMap::new();
    for (t, r) in tasks.iter().zip(reports) {
        if !live.contains(t.id.as_str()) {
            continue;
        }
        let d = r.work_min.or(r.estimate_min).unwrap_or(0.0);
        sim.push(SimTask {
            key: t.id.clone(),
            deps: t
                .depends_on
                .iter()
                .filter(|d| live.contains(d.as_str()))
                .cloned()
                .collect(),
            est: Estimate {
                low: d,
                mode: d,
                high: d,
            },
            conflict_p: 0.0,
        });
        dur.insert(t.id.clone(), d);
    }
    (sim, dur)
}

/// Short tasks fused: one with a single dependency joins that dependency's task, short tasks
/// without dependencies join each other in pairs. Returns the fused board and the ids fused away.
fn fuse(
    tasks: &[SimTask],
    dur: &BTreeMap<String, f64>,
) -> (Vec<SimTask>, BTreeMap<String, f64>, Vec<String>) {
    let idx: BTreeMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.key.as_str(), i))
        .collect();
    let mut rep: Vec<usize> = (0..tasks.len()).collect();
    fn find(rep: &mut [usize], mut i: usize) -> usize {
        while rep[i] != i {
            rep[i] = rep[rep[i]];
            i = rep[i];
        }
        i
    }
    // Dependencies come before dependents, so a group is complete before anything joins it.
    let order = topo(tasks, &idx);
    let mut pending_root: Option<usize> = None;
    let mut fused = Vec::new();
    for &i in &order {
        let t = &tasks[i];
        if dur.get(&t.key).copied().unwrap_or(0.0) >= SHORT_MIN {
            continue;
        }
        let groups: BTreeSet<usize> = t
            .deps
            .iter()
            .filter_map(|d| idx.get(d.as_str()).copied())
            .map(|d| find(&mut rep, d))
            .collect();
        let into = match groups.len() {
            0 => match pending_root.take() {
                Some(r) => Some(r),
                None => {
                    pending_root = Some(i);
                    None
                }
            },
            1 => groups.first().copied(),
            _ => None,
        };
        if let Some(g) = into {
            rep[i] = g;
            fused.push(t.key.clone());
        }
    }
    let mut out_dur: BTreeMap<String, f64> = BTreeMap::new();
    let mut deps: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (i, t) in tasks.iter().enumerate() {
        let g = find(&mut rep, i);
        *out_dur.entry(tasks[g].key.clone()).or_default() +=
            dur.get(&t.key).copied().unwrap_or(0.0);
        let set = deps.entry(g).or_default();
        for d in &t.deps {
            if let Some(&j) = idx.get(d.as_str()) {
                let h = find(&mut rep, j);
                if h != g {
                    set.insert(h);
                }
            }
        }
    }
    let out = deps
        .into_iter()
        .map(|(g, ds)| {
            let d = out_dur[&tasks[g].key];
            SimTask {
                key: tasks[g].key.clone(),
                deps: ds.into_iter().map(|j| tasks[j].key.clone()).collect(),
                est: Estimate {
                    low: d,
                    mode: d,
                    high: d,
                },
                conflict_p: 0.0,
            }
        })
        .collect();
    (out, out_dur, fused)
}

/// Kahn's order, ties in input order; tasks on a cycle are left out.
fn topo(tasks: &[SimTask], idx: &BTreeMap<&str, usize>) -> Vec<usize> {
    let n = tasks.len();
    let mut indeg = vec![0usize; n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, t) in tasks.iter().enumerate() {
        for d in &t.deps {
            if let Some(&j) = idx.get(d.as_str()) {
                indeg[i] += 1;
                children[j].push(i);
            }
        }
    }
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut out = Vec::with_capacity(n);
    while let Some(i) = ready.pop_first() {
        out.push(i);
        for &c in &children[i] {
            indeg[c] -= 1;
            if indeg[c] == 0 {
                ready.insert(c);
            }
        }
    }
    out
}

/// The L/XL tasks of the critical path split in two parallel halves.
fn split(
    tasks: &[SimTask],
    dur: &BTreeMap<String, f64>,
    critical: &[String],
) -> (Vec<SimTask>, BTreeMap<String, f64>, Vec<String>) {
    let large: BTreeSet<&str> = critical
        .iter()
        .filter(|k| dur.get(*k).copied().unwrap_or(0.0) >= LARGE_MIN)
        .map(String::as_str)
        .collect();
    let halves = |k: &str| [format!("{k}#1"), format!("{k}#2")];
    let mut out = Vec::new();
    let mut out_dur = BTreeMap::new();
    for t in tasks {
        let deps: Vec<String> = t
            .deps
            .iter()
            .flat_map(|d| {
                if large.contains(d.as_str()) {
                    halves(d).to_vec()
                } else {
                    vec![d.clone()]
                }
            })
            .collect();
        let d = dur.get(&t.key).copied().unwrap_or(0.0);
        let parts: Vec<(String, f64)> = if large.contains(t.key.as_str()) {
            halves(&t.key).into_iter().map(|k| (k, d / 2.0)).collect()
        } else {
            vec![(t.key.clone(), d)]
        };
        for (k, d) in parts {
            out_dur.insert(k.clone(), d);
            out.push(SimTask {
                key: k,
                deps: deps.clone(),
                est: Estimate {
                    low: d,
                    mode: d,
                    high: d,
                },
                conflict_p: 0.0,
            });
        }
    }
    let ids = critical
        .iter()
        .filter(|k| large.contains(k.as_str()))
        .cloned()
        .collect();
    (out, out_dur, ids)
}

fn counterfactuals(
    tasks: &[Task],
    reports: &[TaskReport],
    inp: &Inputs,
    tokens: &Tokens,
) -> Option<Counterfactuals> {
    let (sim, dur) = sim_board(tasks, reports);
    if !dur.values().any(|d| *d > 0.0) {
        return None;
    }
    let capped_workers = inp.runs.iter().filter_map(|r| r.workers).max().unwrap_or(1);
    // Use the peak number of observed sessions for runs without a configured cap.
    let mut changes: Vec<_> = inp
        .sessions
        .iter()
        .filter(|s| s.uncapped && s.span.0 < s.span.1)
        .flat_map(|s| [(s.span.0, 1), (s.span.1, -1)])
        .collect();
    changes.sort_unstable(); // End a session before starting one at the same timestamp.
    let mut live = 0;
    let mut peak = 0;
    for (_, change) in changes {
        live += change;
        peak = peak.max(live);
    }
    let workers = capped_workers.max(peak as u32);
    // Spin-up per session: the measured mean (time to first tool step, startup tokens) when the
    // board has measured sessions, else the simulator's defaults.
    let mut cost = CostModel::default();
    let leads: Vec<i64> = inp
        .sessions
        .iter()
        .filter(|s| startup_tokens(s).is_some())
        .filter_map(|s| s.first_step.map(|f| f - s.span.0))
        .collect();
    if !leads.is_empty() {
        cost.spinup_min = minutes(leads.iter().sum::<i64>()) / leads.len() as f64;
    }
    if tokens.startup_sessions > 0 {
        cost.spinup_tokens = tokens.startup / tokens.startup_sessions as u64;
    }
    let makespan = |t: &[SimTask], d: &BTreeMap<String, f64>, w: u32| {
        sim::list_schedule(t, d, w, &cost).ok().map(|s| s.makespan)
    };
    let baseline = makespan(&sim, &dur, workers)?;
    let spin = i64::try_from(cost.spinup_tokens).unwrap_or(i64::MAX);
    let n_of = |v: usize| i64::try_from(v).unwrap_or(i64::MAX);
    let mut items = Vec::new();
    let mut push = |kind: &str, ids: Vec<String>, w: u32, m: f64, saved: i64| {
        items.push(Counterfactual {
            kind: kind.to_owned(),
            task_ids: ids,
            workers: w,
            makespan_min: r2(m),
            delta_min: r2(m - baseline),
            tokens_saved: saved,
        });
    };
    let (ft, fd, fused) = fuse(&sim, &dur);
    if !fused.is_empty()
        && let Some(m) = makespan(&ft, &fd, workers)
    {
        let saved = spin.saturating_mul(n_of(fused.len()));
        push("fuse", fused, workers, m, saved);
    }
    if let Ok((path, _)) = sim::critical_path(&sim, &dur) {
        let (st, sd, ids) = split(&sim, &dur, &path);
        if !ids.is_empty()
            && let Some(m) = makespan(&st, &sd, workers)
        {
            let saved = spin.saturating_mul(n_of(ids.len())).saturating_neg();
            push("split", ids, workers, m, saved);
        }
    }
    for delta in [-2i64, -1, 1, 2] {
        let w = i64::from(workers) + delta;
        if w < 1 {
            continue;
        }
        let w = u32::try_from(w).unwrap_or(workers);
        if let Some(m) = makespan(&sim, &dur, w) {
            push("workers", Vec::new(), w, m, 0);
        }
    }
    Some(Counterfactuals {
        workers,
        baseline_min: r2(baseline),
        spinup_min: r2(cost.spinup_min),
        spinup_tokens: cost.spinup_tokens,
        items,
    })
}

fn group_of(name: String, sessions: &[&Session]) -> CacheGroup {
    let mut g = CacheGroup {
        group: name,
        sessions: sessions.len(),
        measured: 0,
        input: 0,
        cache_read: 0,
        rate: None,
    };
    for s in sessions {
        if let Some(r) = s.cache_read {
            g.measured += 1;
            g.input = g.input.saturating_add(s.tokens_in);
            g.cache_read = g.cache_read.saturating_add(r);
        }
    }
    g.rate = (g.input > 0).then(|| r2(g.cache_read as f64 / g.input as f64));
    g
}

/// Cache reads per prompt prefix hash, and per gap since the latest end of an earlier session
/// with the same prefix (any session when prefixes are not recorded): a session that starts
/// while one is running has gap 0.
fn cache_view(sessions: &[Session]) -> CacheView {
    let mut prefixes: BTreeMap<String, Vec<&Session>> = BTreeMap::new();
    for s in sessions {
        let k = s.prefix.clone().unwrap_or_else(|| "unrecorded".to_owned());
        prefixes.entry(k).or_default().push(s);
    }
    let mut gaps: [Vec<&Session>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (i, s) in sessions.iter().enumerate() {
        // The latest moment an earlier session with this prefix held the cache, up to s's start.
        let last = sessions
            .iter()
            .enumerate()
            .filter(|(j, o)| {
                *j != i
                    && o.prefix == s.prefix
                    && (o.span.0 < s.span.0 || (o.span.0 == s.span.0 && *j < i))
            })
            .map(|(_, o)| {
                if o.ended {
                    o.span.1.min(s.span.0)
                } else {
                    s.span.0
                }
            })
            .max();
        let b = match last {
            None => 0,
            Some(l) if s.span.0 - l < CACHE_TTL_MS => 1,
            Some(_) => 2,
        };
        gaps[b].push(s);
    }
    let [first, under, over] = gaps;
    CacheView {
        by_prefix: prefixes.into_iter().map(|(k, v)| group_of(k, &v)).collect(),
        by_gap: vec![
            group_of("first".to_owned(), &first),
            group_of("under5m".to_owned(), &under),
            group_of("over5m".to_owned(), &over),
        ],
    }
}

const INFRA_MARKS: &[&str] = &[
    "os error",
    "no such file or directory",
    "cannot find the path",
    "cannot find the file",
    "being used by another process",
    "blocking waiting for file lock",
    "access is denied",
    "permission denied",
    "no space left on device",
    "failed to remove file",
    "could not find `cargo.toml`",
    "couldn't read",
    "connection refused",
    "timed out",
];

const FORMAT_MARKS: &[&str] = &[
    "diff in ",
    "rustfmt",
    "cargo fmt",
    "prettier",
    "would reformat",
    "gofmt",
    "black --check",
];

/// Wasted-turn and red rates by context-size decile: the sessions with a recorded peak
/// context (`run_sessions.peak_ctx_tokens`), ranked by it and cut into ten equal-count buckets.
/// Sessions without one are counted as unknown, never as zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextView {
    /// Sessions with a recorded peak context.
    pub known: usize,
    /// Sessions whose peak context is not recorded (NULL).
    pub unknown: usize,
    /// Smallest contexts first; empty buckets (fewer than ten sessions) are left out.
    pub deciles: Vec<ContextDecile>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDecile {
    /// 1 (smallest contexts) to 10.
    pub decile: usize,
    pub sessions: usize,
    /// The bucket's peak-context range, in tokens.
    pub ctx_min: u64,
    pub ctx_max: u64,
    /// Turns and wasted tool calls over the bucket's sessions that record both; `None` when
    /// none does.
    pub turns: Option<u64>,
    pub wasted_turns: Option<u64>,
    /// `wastedTurns / turns`; `None` when unknown or without turns.
    pub wasted_rate: Option<f64>,
    /// The share of the bucket's sessions whose task had a red gate run.
    pub red_rate: f64,
}

fn context_view(sessions: &[Session], reds: &[RedRow]) -> ContextView {
    let red: BTreeSet<&str> = reds.iter().map(|r| r.task_id.as_str()).collect();
    let mut known: Vec<&Session> = sessions.iter().filter(|s| s.peak_ctx.is_some()).collect();
    known.sort_by_key(|s| s.peak_ctx);
    let n = known.len();
    let mut buckets: Vec<Vec<&Session>> = vec![Vec::new(); CTX_BUCKETS];
    for (i, s) in known.iter().enumerate() {
        buckets[i * CTX_BUCKETS / n].push(s);
    }
    let deciles = buckets
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.is_empty())
        .map(|(i, b)| {
            let ctx: Vec<u64> = b.iter().filter_map(|s| s.peak_ctx).collect();
            let both: Vec<(u64, u64)> = b.iter().filter_map(|s| s.turns.zip(s.wasted)).collect();
            let (turns, wasted) = if both.is_empty() {
                (None, None)
            } else {
                (
                    Some(both.iter().map(|(t, _)| t).sum::<u64>()),
                    Some(both.iter().map(|(_, w)| w).sum::<u64>()),
                )
            };
            let reds = b
                .iter()
                .filter(|s| red.contains(s.task_id.as_str()))
                .count();
            ContextDecile {
                decile: i + 1,
                sessions: b.len(),
                ctx_min: ctx.iter().copied().min().unwrap_or(0),
                ctx_max: ctx.iter().copied().max().unwrap_or(0),
                turns,
                wasted_turns: wasted,
                wasted_rate: turns
                    .zip(wasted)
                    .filter(|(t, _)| *t > 0)
                    .map(|(t, w)| r2(w as f64 / t as f64)),
                red_rate: r2(reds as f64 / b.len() as f64),
            }
        })
        .collect();
    ContextView {
        known: n,
        unknown: sessions.len() - n,
        deciles,
    }
}

/// The files of `panicked at <file>:<line>` lines, `/`-separated.
fn panic_files(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|l| l.split_once("panicked at ").map(|(_, r)| r))
        .filter_map(|r| {
            // `<file>:<line>:<col>`; a Windows path may carry a drive colon.
            let r = r.trim().trim_end_matches(':');
            let mut parts = r.rsplitn(3, ':');
            let (_, _, file) = (parts.next()?, parts.next()?, parts.next()?);
            Some(file.replace('\\', "/"))
        })
        .collect()
}

/// One red gate run's class, from its output: infra failures and format checks first, then a
/// failing test inside or outside the task's write scope, else a semantic failure (a compile
/// error, a lint, an assertion without a location).
///
/// Infra is what the merge runner retries instead of making a fix task
/// ([`crate::service::merge::classify`], which knows the linker, disk, memory, `/tmp` and
/// timeout signatures) or any of the loose keywords of [`INFRA_MARKS`], since a stored run no
/// longer has the checkout the runner judged it in.
fn classify(output: Option<&str>, scope: Option<&Scope>) -> RedClass {
    use crate::service::merge::classify::{Verdict, classify as runner_verdict};
    let Some(out) = output else {
        return RedClass::Unknown;
    };
    let lower = out.to_ascii_lowercase();
    if INFRA_MARKS.iter().any(|m| lower.contains(m))
        || matches!(
            runner_verdict(out, std::path::Path::new("")),
            Verdict::Infra(_)
        )
    {
        return RedClass::Infra;
    }
    if FORMAT_MARKS.iter().any(|m| lower.contains(m)) {
        return RedClass::Format;
    }
    let files = panic_files(out);
    if files.is_empty() {
        return RedClass::Semantic;
    }
    let inside = |f: &String| scope.is_some_and(|s| to_repo_path(f).is_ok_and(|p| s.matches(&p)));
    if files.iter().all(inside) {
        RedClass::OwnTest
    } else {
        RedClass::OutsideScope
    }
}

fn red_gates(tasks: &[Task], reds: &[RedRow], fold: bool) -> RedGates {
    let mut g = RedGates::default();
    for r in reds {
        let scope = tasks
            .iter()
            .find(|t| t.id == r.task_id)
            .and_then(|t| Scope::parse(&t.write_scope, fold).ok());
        let class = classify(r.output.as_deref(), scope.as_ref());
        g.runs += 1;
        match class {
            RedClass::Semantic => g.semantic += 1,
            RedClass::Infra => g.infra += 1,
            RedClass::Format => g.format += 1,
            RedClass::OutsideScope => g.outside_scope += 1,
            RedClass::OwnTest => g.own_test += 1,
            RedClass::Unknown => g.unknown += 1,
        }
        g.list.push(RedRun {
            task_id: r.task_id.clone(),
            at: r.at.clone(),
            class,
        });
    }
    g
}

/// The median of a non-empty slice.
fn median(v: &mut [f64]) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// The paired differences' median, its bootstrap 95% interval (percentile method, fixed seed)
/// and the verdict.
fn paired(metric: &str, higher_better: bool, mut diffs: Vec<f64>) -> PairedMetric {
    let pairs = diffs.len();
    let mut m = PairedMetric {
        metric: metric.to_owned(),
        better: if higher_better { "higher" } else { "lower" }.to_owned(),
        pairs,
        median_diff: None,
        ci_low: None,
        ci_high: None,
        verdict: "too few pairs".to_owned(),
    };
    if pairs == 0 {
        return m;
    }
    m.median_diff = Some(r2(median(&mut diffs)));
    if pairs < MIN_PAIRS {
        return m;
    }
    let mut rng = Rng::new(BOOTSTRAP_SEED);
    let n = pairs as u64;
    let mut medians = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut sample = vec![0.0; pairs];
    for _ in 0..BOOTSTRAP_RESAMPLES {
        for x in sample.iter_mut() {
            *x = diffs[usize::try_from(rng.next_u64() % n).unwrap_or(0)];
        }
        medians.push(median(&mut sample));
    }
    medians.sort_unstable_by(f64::total_cmp);
    let q = |p: f64| medians[((BOOTSTRAP_RESAMPLES - 1) as f64 * p).round() as usize];
    let (lo, hi) = (q(0.025), q(0.975));
    m.ci_low = Some(r2(lo));
    m.ci_high = Some(r2(hi));
    let up = lo > 0.0;
    let down = hi < 0.0;
    m.verdict = if (up && higher_better) || (down && !higher_better) {
        "improved"
    } else if up || down {
        "worse"
    } else {
        "no difference"
    }
    .to_owned();
    m
}

/// This board against `other`, task by task (same key, fix tasks left out).
fn compare(this: &BoardReport, other: &BoardReport) -> Comparison {
    let mut first_try = Vec::new();
    let mut cost = Vec::new();
    let mut queue = Vec::new();
    let mut drift = Vec::new();
    let mut spill = Vec::new();
    let mut pairs = 0;
    let landed_first = |t: &TaskReport| {
        f64::from(u8::from(
            t.outcome == Some(thrust_core::outcome::Outcome::Landed) && t.attempts == Some(1),
        ))
    };
    for a in this.tasks.iter().filter(|t| !t.fix) {
        let Some(b) = other.tasks.iter().find(|t| !t.fix && t.key == a.key) else {
            continue;
        };
        pairs += 1;
        queue.push(a.lost.queue - b.lost.queue);
        if let (Some(x), Some(y)) = (a.drifted, b.drifted) {
            drift.push(f64::from(u8::from(x)) - f64::from(u8::from(y)));
        }
        if let (Some(x), Some(y)) = (&a.spillover, &b.spillover) {
            spill.push(x.total as f64 - y.total as f64);
        }
        if a.outcome.is_some() && b.outcome.is_some() {
            first_try.push(landed_first(a) - landed_first(b));
        }
        let landed = |t: &TaskReport| t.outcome == Some(thrust_core::outcome::Outcome::Landed);
        if landed(a)
            && landed(b)
            && let (Some(x), Some(y)) = (a.tokens.cost_usd, b.tokens.cost_usd)
        {
            cost.push(x - y);
        }
    }
    Comparison {
        other_board_id: other.board_id.clone(),
        pairs,
        seed: BOOTSTRAP_SEED,
        resamples: BOOTSTRAP_RESAMPLES,
        metrics: vec![
            paired("landedFirstTry", true, first_try),
            paired("costPerLanded", false, cost),
            paired("queueWaitMin", false, queue),
            paired("integrationDrift", false, drift),
            paired("scopeSpillover", false, spill),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_union_cover_and_uncover() {
        let u = union(vec![(5, 10), (0, 3), (2, 4), (12, 12), (9, 11)]);
        assert_eq!(u, vec![(0, 4), (5, 11)]);
        assert_eq!(covered((3, 6), &u), 2);
        assert_eq!(covered((20, 30), &u), 0);
        assert_eq!(uncovered((0, 20), &u), vec![(4, 5), (11, 20)]);
        assert_eq!(uncovered((1, 3), &u), vec![]);
        assert_eq!(uncovered((4, 5), &u), vec![(4, 5)]);
    }

    #[test]
    fn a_lost_minute_goes_to_one_cause() {
        let m = 60_000;
        let mut l = Lost::default();
        // 10 min blocked; a decision open 0-4, the board paused 2-6: 4 person, 2 paused, 4 blocked.
        l.add(
            Cause::Blocked,
            (0, 10 * m),
            &[(0, 4 * m)],
            &[(2 * m, 6 * m)],
        );
        let l = l.finish();
        assert_eq!((l.blocked, l.paused, l.person_wait), (4.0, 2.0, 4.0));
        assert_eq!(l.total, 6.0);
    }

    #[test]
    fn fix_keys_need_a_root_and_a_number() {
        assert!(fix_key("api-fix-1"));
        assert!(fix_key("a-fix-fix-12"));
        assert!(!fix_key("api-fix-x"));
        assert!(!fix_key("-fix-1"));
        assert!(!fix_key("prefix"));
    }

    fn session(first: Option<i64>, steps: usize, ended: bool) -> Session {
        Session {
            task_id: "t".into(),
            span: (0, 100),
            ended,
            outcome: Some("done".into()),
            tokens_in: 900,
            tokens_out: 100,
            cache_read: None,
            cache_creation: None,
            cost_usd: None,
            cost_estimate: None,
            first_step: first,
            steps,
            prefix: None,
            uncapped: false,
            peak_ctx: None,
            turns: None,
            wasted: None,
        }
    }

    #[test]
    fn startup_is_the_time_share_before_the_first_step_when_known() {
        assert_eq!(startup_tokens(&session(Some(10), 3, true)), Some(100));
        assert_eq!(startup_tokens(&session(None, 0, true)), None);
        assert_eq!(startup_tokens(&session(Some(10), 3, false)), None);
        assert_eq!(startup_tokens(&session(Some(10), MAX_STEPS, true)), None);
        assert_eq!(startup_tokens(&session(Some(200), 3, true)), None);
    }

    #[test]
    fn cache_reads_count_only_when_every_session_has_them() {
        let mut a = session(Some(10), 3, true);
        a.cache_read = Some(450);
        a.cache_creation = Some(50);
        let t = tokens_of([&a].into_iter());
        assert_eq!((t.cache_read, t.cache_read_rate), (Some(450), Some(0.5)));
        assert_eq!((t.startup, t.work, t.startup_sessions), (100, 900, 1));
        let b = session(None, 0, true);
        let t = tokens_of([&a, &b].into_iter());
        assert_eq!((t.cache_read, t.cache_read_rate), (None, None));
        assert_eq!((t.input, t.sessions, t.startup_sessions), (1800, 2, 1));
    }

    fn st(key: &str, deps: &[&str]) -> SimTask {
        SimTask {
            key: key.into(),
            deps: deps.iter().map(|d| d.to_string()).collect(),
            est: Estimate {
                low: 0.0,
                mode: 0.0,
                high: 0.0,
            },
            conflict_p: 0.0,
        }
    }

    fn durs(v: &[(&str, f64)]) -> BTreeMap<String, f64> {
        v.iter().map(|(k, d)| (k.to_string(), *d)).collect()
    }

    #[test]
    fn short_tasks_fuse_into_their_only_dependency_or_pair_up() {
        // r1, r2 short roots pair up; c (short, only dep big) joins big; d (two deps) stays.
        let tasks = [
            st("r1", &[]),
            st("big", &[]),
            st("r2", &[]),
            st("c", &["big"]),
            st("d", &["c", "r2"]),
        ];
        let dur = durs(&[
            ("r1", 5.0),
            ("big", 30.0),
            ("r2", 6.0),
            ("c", 10.0),
            ("d", 4.0),
        ]);
        let (out, od, fused) = fuse(&tasks, &dur);
        assert_eq!(fused, vec!["r2".to_owned(), "c".to_owned()]);
        let keys: Vec<&str> = out.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, vec!["r1", "big", "d"]);
        assert_eq!((od["r1"], od["big"], od["d"]), (11.0, 40.0, 4.0));
        let d = out.iter().find(|t| t.key == "d").unwrap();
        assert_eq!(d.deps, vec!["r1".to_owned(), "big".to_owned()]);
        // The fused board still simulates.
        assert!(sim::list_schedule(&out, &od, 2, &CostModel::default()).is_ok());
    }

    #[test]
    fn large_critical_tasks_split_into_parallel_halves() {
        let tasks = [st("a", &[]), st("b", &["a"]), st("c", &[])];
        let dur = durs(&[("a", 60.0), ("b", 10.0), ("c", 50.0)]);
        let (path, _) = sim::critical_path(&tasks, &dur).unwrap();
        let (out, od, ids) = split(&tasks, &dur, &path);
        assert_eq!(ids, vec!["a".to_owned()], "c is L but not critical");
        assert_eq!((od["a#1"], od["a#2"]), (30.0, 30.0));
        let b = out.iter().find(|t| t.key == "b").unwrap();
        assert_eq!(b.deps, vec!["a#1".to_owned(), "a#2".to_owned()]);
    }

    #[test]
    fn bootstrap_says_improved_only_when_the_interval_excludes_zero() {
        let m = paired("x", false, vec![-1.0, -2.0, -1.5, -1.2, -0.8]);
        assert_eq!(m.verdict, "improved");
        assert!(m.ci_high.unwrap() < 0.0);
        let again = paired("x", false, vec![-1.0, -2.0, -1.5, -1.2, -0.8]);
        assert_eq!(m, again, "a fixed seed gives the same interval");
        assert_eq!(paired("x", true, vec![-1.0, -2.0, -1.5]).verdict, "worse");
        let mixed = paired("x", true, vec![-1.0, 1.0, 0.0, 2.0, -2.0]);
        assert_eq!(mixed.verdict, "no difference");
        assert!(mixed.ci_low.unwrap() <= 0.0 && mixed.ci_high.unwrap() >= 0.0);
        let few = paired("x", true, vec![3.0, 4.0]);
        assert_eq!(
            (few.verdict.as_str(), few.median_diff),
            ("too few pairs", Some(3.5))
        );
        assert_eq!(paired("x", true, vec![]).median_diff, None);
    }

    #[test]
    fn red_runs_are_classified_from_their_output() {
        let scope = Scope::parse(&["crates/a/**"], false).unwrap();
        let s = Some(&scope);
        assert_eq!(classify(None, s), RedClass::Unknown);
        assert_eq!(
            classify(Some("error: failed to remove file x (os error 32)"), s),
            RedClass::Infra
        );
        // The runner's own signatures count too: a linker out of resources, the stale /tmp.
        for out in [
            "LINK : fatal error LNK1318: Unexpected PDB error; LIMIT (12) 'x.pdb'",
            "build_script_build.exe : fatal error LNK1108: cannot write file at 0x30000",
            "bash.exe: warning: could not find /tmp, please create!",
            "error: linking with `link.exe` failed: exit code: 1108",
            "error: linking with `link.exe` failed: exit code: 1140",
            "Blocking waiting for file lock on build directory\ntimed out after 1200000ms",
        ] {
            assert_eq!(classify(Some(out), s), RedClass::Infra, "{out}");
        }
        // A real linker error is the code's own, whatever the exit code.
        assert_eq!(
            classify(
                Some("error: linking with `link.exe` failed: exit code: 1120"),
                s
            ),
            RedClass::Semantic
        );
        // A test panicked, but the stale /tmp warning in its output is what failed it, not the
        // task: infra beats the panic location (outside the scope here).
        let stale = "thread 'shim' panicked at crates\\thrust\\tests\\plugin_shim.rs:277:5:\nstderr: bash.exe: warning: could not find /tmp, please create\n";
        assert_eq!(classify(Some(stale), s), RedClass::Infra);
        assert_eq!(
            classify(Some("Diff in crates/a/src/x.rs at line 3"), s),
            RedClass::Format
        );
        assert_eq!(
            classify(Some("error[E0308]: mismatched types"), s),
            RedClass::Semantic
        );
        let own = "thread 'x' panicked at crates/a/tests/t.rs:12:5:\nassertion failed";
        assert_eq!(classify(Some(own), s), RedClass::OwnTest);
        let other = "thread 'y' panicked at crates\\b\\tests\\t.rs:3:9:\nleft != right";
        assert_eq!(classify(Some(other), s), RedClass::OutsideScope);
        assert_eq!(panic_files(other), vec!["crates/b/tests/t.rs".to_owned()]);
    }

    #[test]
    fn cache_gaps_count_from_the_latest_end_of_an_earlier_session() {
        let m = 60_000;
        let mk = |a: i64, b: i64, read: u64| {
            let mut s = session(None, 0, true);
            s.span = (a * m, b * m);
            s.cache_read = Some(read);
            s
        };
        // First at 0; 12 starts 2 min after 0-10 ended; 30 starts 18 min after; 31 overlaps 30.
        let v = [
            mk(0, 10, 0),
            mk(12, 20, 900),
            mk(38, 50, 90),
            mk(39, 45, 450),
        ];
        let c = cache_view(&v);
        let rates: Vec<(String, usize, Option<f64>)> = c
            .by_gap
            .iter()
            .map(|g| (g.group.clone(), g.sessions, g.rate))
            .collect();
        assert_eq!(
            rates,
            vec![
                ("first".to_owned(), 1, Some(0.0)),
                ("under5m".to_owned(), 2, Some(0.75)),
                ("over5m".to_owned(), 1, Some(0.1)),
            ]
        );
        assert_eq!(c.by_prefix.len(), 1);
        assert_eq!(c.by_prefix[0].group, "unrecorded");
    }
}
