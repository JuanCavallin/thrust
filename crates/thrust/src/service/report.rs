//! `board report`: the automated retrospective of one board, read from the store and nothing
//! else. Per task: a status timeline, work minutes, tokens by kind, startup against work tokens,
//! the estimate's error and the time lost by cause; for the board: their sums, the fix share and
//! the outcome totals. `docs/measurement.md` defines every number and how to compare two runs.
//!
//! Sources: `task.status` and `board.status` events (timelines, pauses, the board's wall time),
//! `run_sessions` and `run_steps` (sessions, tokens, spin-up), `decisions` (person waits),
//! `task_outcomes` (landed or failed, gate attempts) and each task's planned `estimate`.
//!
//! Lost time is counted in task-minutes and each minute goes to one cause: a minute a person was
//! being waited on (an open decision of the task or of the whole board) is a person wait and is
//! subtracted from the cause; of the rest, a minute the board was paused is `paused`.

use serde::Serialize;
use serde_json::Value;
use thrust_core::outcome::{OutcomeRecord, OutcomeTotals, totals};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::Conn;

use super::activity::MAX_STEPS;
use super::board::Counts;
use super::{Result, Service, Task};
use crate::clock::{self, Clock};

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
    pub cost_usd: Option<f64>,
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
}

impl Service<'_> {
    pub fn report(&self, board_id: &str) -> Result<BoardReport> {
        self.report_at(board_id, Clock::now())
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
}

struct Session {
    task_id: String,
    span: Span,
    ended: bool,
    outcome: Option<String>,
    tokens_in: u64,
    tokens_out: u64,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
    cost_usd: Option<f64>,
    first_step: Option<i64>,
    steps: usize,
}

struct Decision {
    task_id: Option<String>,
    span: Span,
}

struct Inputs {
    events: Vec<Event>,
    sessions: Vec<Session>,
    decisions: Vec<Decision>,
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
         WHERE board_id = ?1 AND type IN ('task.status', 'board.status') ORDER BY seq",
    )?;
    let rows = st.query_map([board_id], |r| {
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
        out.push(Event {
            at,
            from: field("from"),
            to: field("to"),
            at_text,
            kind,
            task_id,
        });
    }
    Ok(out)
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
    let mut st = c.prepare(&format!(
        "SELECT rs.task_id, rs.started_at, rs.ended_at, rs.outcome, rs.tokens_in, rs.tokens_out,
                rs.cost_usd, {cache},
                (SELECT MIN(s.at) FROM run_steps s WHERE s.session_id = rs.id),
                (SELECT COUNT(*) FROM run_steps s WHERE s.session_id = rs.id)
         FROM run_sessions rs JOIN runs r ON r.id = rs.run_id
         WHERE r.board_id = ?1 ORDER BY rs.started_at, rs.id"
    ))?;
    let rows = st.query_map([board_id], |r| {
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
            r.get::<_, i64>(10)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (task_id, start, end, outcome, t_in, t_out, cost, cr, cc, first, steps) = row?;
        let Some(start) = ms(&start) else { continue };
        let end_ms = end.as_deref().and_then(ms);
        out.push(Session {
            task_id,
            span: (start, end_ms.unwrap_or(now_ms).max(start)),
            ended: end_ms.is_some(),
            outcome,
            tokens_in: u64_of(t_in),
            tokens_out: u64_of(t_out),
            cache_read: cr.map(u64_of),
            cache_creation: cc.map(u64_of),
            cost_usd: cost,
            first_step: first.as_deref().and_then(ms),
            steps: usize::try_from(steps).unwrap_or(usize::MAX),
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

    BoardReport {
        board_id,
        status,
        counts,
        totals: totals(&outcomes),
        outcomes,
        at: inp.at.clone(),
        wall_min,
        tokens: tokens_of(inp.sessions.iter()),
        fix,
        lost: board_lost.finish(),
        estimate: est,
        tasks: reports,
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
            first_step: first,
            steps,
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
}
