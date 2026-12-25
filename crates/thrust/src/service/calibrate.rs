//! Estimate priors from this repo's history (spec 2026-12-15 planner, section 4): task
//! claim-to-done minutes from events and `run_sessions` durations, fed to
//! `thrust_core::sim::estimate::calibrate`.
//!
//! Also the plan analysis `plan lint`, `plan repair` and `plan route` share with the MCP tools,
//! and their `--json` shapes: ONE estimate map per plan (the task's `estimate`, else
//! `sim::estimate` with the calibrated priors) feeds lint, route and the optimizer alike, and the
//! repo facts (contracts, hot files, co-change pairs) come from an architecture map.
//!
//! A history sample is one done task of the repo: the summed durations of its finished
//! `run_sessions` when it has any (headless agent time, retries included), else the minutes it
//! spent running per its events (from a claim or a move to `running` until its next status
//! change, summed over retries). The task's criterion count keys the sample.
//!
//! The session spin-up the cost model charges per task (the route's startup floor, the
//! optimizer's merge savings, lint's smallest task) comes from the done tasks that ran in exactly
//! one finished headless session: the time to the session's first tool step and its tokens'
//! spin-up share (`Priors::with_spinup`). The merge gate (how long one merge holds the queue)
//! comes the same way from the repo's last [`RECENT_MERGES`] gated merges (`Priors::with_merge_gate`): the gate grows
//! with the repo, and a merge done by hand ran no gate. Once the repo
//! has `MIN_BLEND_SAMPLES` history samples a planner's own estimate is blended toward the
//! calibrated prior, and lint compares the two.
//!
//! `plan route` also reads the tuning registry's `route.*` and `cost.*` parameters and, from the
//! repo's recorded context bins, a context failure curve ([`RouteTuning`], docs/tuning.md,
//! docs/continuation.md). With neither the route is what it always was.

pub mod tuning;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use thrust_core::archmap::{self, ArchMap};
use thrust_core::coupling::{ChurnStats, scope_coupling};
use thrust_core::optimize::{self, Suggestion};
use thrust_core::plan::{PlanFile, PlanReport, PlannedTask, check_plan, check_scope};
use thrust_core::planlint::{self, Lint, LintContext, Severity};
use thrust_core::reeval::knee::CtxBin;
use thrust_core::repair::{self, Fix};
use thrust_core::router::{self, PastTask, Shape, TierAdvice};
use thrust_core::setup::DEFAULT_MERGE_BATCH;
use thrust_core::sim::estimate::{self, Priors, SessionSample, TaskFacts};
use thrust_core::sim::rot::RotCurve;
use thrust_core::sim::{self, Estimate, Route, RouteInput, RouteReport, RouteRot, SimTask};
use thrust_git::Git;
use thrust_store::rusqlite;

pub use self::tuning::RouteTuning;
use super::activity::CTX_BINS_KEY;
use super::merge::main_worktree;
use super::merge::runner::{configured_batch, merged::MERGED_NOTE};
use super::{BoardError, Code, Result, Service};
use crate::clock;

/// `plan route`'s worker counts when `--workers-max` is not given (spec 4): at most this many,
/// and no more than the runner's memory admission allows on this machine.
pub const DEFAULT_MAX_WORKERS: u32 = 4;
/// `RouteOpts::max_workers` when `--workers-max` was not given: `route_out` asks the admission.
pub const WORKERS_FROM_ADMISSION: u32 = 0;
/// The highest `--workers-max` accepted.
pub const MAX_WORKERS: u32 = 32;
/// Monte Carlo runs when `--runs` is not given.
pub const DEFAULT_RUNS: u32 = 1000;
/// The highest `--runs` accepted.
pub const MAX_RUNS: u32 = 100_000;
/// The seed when `--seed` is not given: the optimizer's, so a route is reproducible.
pub const DEFAULT_SEED: u64 = optimize::SEED;

/// How many of the repo's latest gated merges the merge gate's minutes come from.
const RECENT_MERGES: usize = 10;

impl Service<'_> {
    /// Priors from the finished tasks of the repo keyed `repo_key`, the spin-up from its
    /// single-session tasks; empty priors and the cost model's spin-up without history.
    pub fn calibrate_priors(&self, repo_key: &str) -> Result<Priors> {
        Ok(estimate::calibrate(&self.task_history(repo_key)?)
            .with_spinup(&self.single_sessions(repo_key)?)
            .with_merge_gate(&self.merge_minutes(repo_key)?))
    }

    /// Minutes from start to landing of the repo's last [`RECENT_MERGES`] gated merges, latest
    /// first. A merge a person did by hand ([`MERGED_NOTE`]) ran no gate and is left out.
    pub fn merge_minutes(&self, repo_key: &str) -> Result<Vec<f64>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT m.started_at, m.updated_at FROM merge_items m
                 JOIN boards b ON b.id = m.board_id
                 WHERE b.repo_root = ?1 AND m.state = 'landed' AND m.started_at IS NOT NULL
                   AND instr(coalesce(m.reason, ''), ?2) = 0
                 ORDER BY m.started_at DESC, m.id DESC LIMIT ?3",
            )?;
            let limit = i64::try_from(RECENT_MERGES).unwrap_or(i64::MAX);
            let rows = st.query_map(rusqlite::params![repo_key, MERGED_NOTE, limit], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (start, end) = row?;
                out.extend(minutes_between(&start, &end));
            }
            Ok(out)
        })
    }

    /// The finished session of every done task of the repo that ran in exactly one session.
    pub fn single_sessions(&self, repo_key: &str) -> Result<Vec<SessionSample>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT rs.started_at, rs.ended_at, rs.tokens_in + rs.tokens_out,
                        (SELECT MIN(st.at) FROM run_steps st WHERE st.session_id = rs.id)
                 FROM run_sessions rs
                 JOIN runs r ON r.id = rs.run_id JOIN boards b ON b.id = r.board_id
                 JOIN tasks t ON t.id = rs.task_id
                 WHERE b.repo_root = ?1 AND t.status = 'done' AND rs.ended_at IS NOT NULL
                   AND (SELECT COUNT(*) FROM run_sessions o WHERE o.task_id = rs.task_id) = 1
                 ORDER BY rs.id",
            )?;
            let rows = st.query_map(rusqlite::params![repo_key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (start, end, tokens, first_step) = row?;
                let Some(minutes) = minutes_between(&start, &end) else {
                    continue;
                };
                out.push(SessionSample {
                    minutes,
                    startup_min: first_step.and_then(|s| minutes_between(&start, &s)),
                    tokens: u64::try_from(tokens).unwrap_or(0),
                });
            }
            Ok(out)
        })
    }

    /// (facts, minutes) of every done task of the repo with a measurable duration, by task id.
    pub fn task_history(&self, repo_key: &str) -> Result<Vec<(TaskFacts, f64)>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT t.id, t.plan_json, t.write_scope_json FROM tasks t
                 JOIN boards b ON b.id = t.board_id
                 WHERE b.repo_root = ?1 AND t.status = 'done' ORDER BY t.id",
            )?;
            let done: Vec<(String, Option<String>, String)> = st
                .query_map(rusqlite::params![repo_key], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if done.is_empty() {
                return Ok(Vec::new());
            }

            let mut st = c.prepare_cached(
                "SELECT rs.task_id, rs.started_at, rs.ended_at FROM run_sessions rs
                 JOIN runs r ON r.id = rs.run_id JOIN boards b ON b.id = r.board_id
                 WHERE b.repo_root = ?1 AND rs.ended_at IS NOT NULL",
            )?;
            let mut run_minutes: BTreeMap<String, f64> = BTreeMap::new();
            let rows = st.query_map(rusqlite::params![repo_key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (task, start, end) = row?;
                if let Some(m) = minutes_between(&start, &end) {
                    *run_minutes.entry(task).or_default() += m;
                }
            }

            let mut st = c.prepare_cached(
                "SELECT e.task_id, e.type, e.at, e.data_json FROM events e
                 JOIN boards b ON b.id = e.board_id
                 WHERE b.repo_root = ?1 AND e.task_id IS NOT NULL
                   AND e.type IN ('task.claimed', 'task.status')
                 ORDER BY e.board_id, e.seq",
            )?;
            let mut marks: BTreeMap<String, Vec<Mark>> = BTreeMap::new();
            let rows = st.query_map(rusqlite::params![repo_key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                let (task, kind, at, data) = row?;
                let Some(at) = clock::parse_iso(&at) else {
                    continue;
                };
                let ms = at.as_millisecond();
                let running = kind == "task.claimed"
                    || serde_json::from_str::<Value>(&data)
                        .ok()
                        .and_then(|d| d.get("to").and_then(Value::as_str).map(str::to_owned))
                        .is_some_and(|to| to == "running");
                marks.entry(task).or_default().push(if running {
                    Mark::Start(ms)
                } else {
                    Mark::Stop(ms)
                });
            }

            let mut out = Vec::new();
            for (id, plan_json, scope_json) in done {
                let minutes = match run_minutes.get(&id) {
                    Some(m) => Some(*m),
                    None => marks.get(&id).and_then(|m| running_minutes(m)),
                };
                let Some(minutes) = minutes.filter(|m| m.is_finite() && *m > 0.0) else {
                    continue;
                };
                out.push((stored_facts(plan_json.as_deref(), &scope_json), minutes));
            }
            Ok(out)
        })
    }
}

/// Tasks of one [`Shape`] the token calibration needs before it predicts for that shape.
pub const MIN_TOKEN_SAMPLES: usize = 5;

/// What the repo's finished headless tasks of one [`Shape`] spent, as medians.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeCalibration {
    /// [`Shape::key`].
    pub shape: String,
    pub samples: usize,
    /// Tokens in plus out over the task's sessions.
    pub tokens: u64,
    /// The largest context any of the task's sessions reached; `None` when no session
    /// reported one.
    pub peak_ctx: Option<u64>,
    /// Minutes from a session's start to its first tool step.
    pub startup_min: Option<f64>,
    /// The first turn's cache write over the task's sessions (the ledger's spin-up cost).
    pub startup_tokens: Option<u64>,
    /// Measured headless minutes / the plan's estimate mode, over the tasks that had one: the
    /// forecast error of this shape (1 is exact, under 1 an overestimate).
    pub estimate_ratio: Option<f64>,
    pub estimate_samples: usize,
}

/// Token, context and startup calibration per task shape. Shapes under [`MIN_TOKEN_SAMPLES`]
/// are left out, so an unknown shape predicts nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCalibration {
    pub shapes: BTreeMap<String, ShapeCalibration>,
}

impl TokenCalibration {
    fn of(t: &PlannedTask) -> String {
        Shape::of(&t.write_scope, t.criteria.as_ref().map_or(0, Vec::len)).key()
    }

    /// The calibration of a planned task's shape, when it has enough samples.
    pub fn for_task(&self, t: &PlannedTask) -> Option<&ShapeCalibration> {
        self.shapes.get(&Self::of(t))
    }

    /// Predicted tokens per plan key; empty while the calibration is inactive.
    pub fn predicted_tokens(&self, plan: &PlanFile) -> BTreeMap<String, u64> {
        plan.tasks
            .iter()
            .filter_map(|t| Some((t.key.clone(), self.for_task(t)?.tokens)))
            .collect()
    }

    /// Predicted peak context per plan key; empty while the calibration is inactive.
    pub fn predicted_ctx(&self, plan: &PlanFile) -> BTreeMap<String, u64> {
        plan.tasks
            .iter()
            .filter_map(|t| Some((t.key.clone(), self.for_task(t)?.peak_ctx?)))
            .collect()
    }
}

/// One finished headless task as the token calibration reads it.
struct SpendRow {
    shape: String,
    tokens: u64,
    peak_ctx: Option<u64>,
    startup_min: Option<f64>,
    startup_tokens: Option<u64>,
    minutes: Option<f64>,
    estimate_mode: Option<f64>,
}

fn median_f(mut v: Vec<f64>) -> Option<f64> {
    v.retain(|x| x.is_finite());
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    })
}

fn median_u(v: Vec<u64>) -> Option<u64> {
    median_f(v.into_iter().map(|x| x as f64).collect()).map(|m| m.round() as u64)
}

fn calibrate_tokens(rows: Vec<SpendRow>) -> TokenCalibration {
    let mut by: BTreeMap<String, Vec<SpendRow>> = BTreeMap::new();
    for r in rows {
        by.entry(r.shape.clone()).or_default().push(r);
    }
    let mut shapes = BTreeMap::new();
    for (shape, rows) in by {
        if rows.len() < MIN_TOKEN_SAMPLES {
            continue;
        }
        let ratios: Vec<f64> = rows
            .iter()
            .filter_map(|r| Some(r.minutes? / r.estimate_mode.filter(|m| *m > 0.0)?))
            .collect();
        let c = ShapeCalibration {
            shape: shape.clone(),
            samples: rows.len(),
            tokens: median_u(rows.iter().map(|r| r.tokens).collect()).unwrap_or(0),
            peak_ctx: median_u(rows.iter().filter_map(|r| r.peak_ctx).collect()),
            startup_min: median_f(rows.iter().filter_map(|r| r.startup_min).collect()),
            startup_tokens: median_u(rows.iter().filter_map(|r| r.startup_tokens).collect()),
            estimate_samples: ratios.len(),
            estimate_ratio: median_f(ratios),
        };
        shapes.insert(shape, c);
    }
    TokenCalibration { shapes }
}

impl Service<'_> {
    /// The repo's finished non-fix tasks with an outcome, as the tier router reads them: shape,
    /// planned tier and effort, the model of the task's last session that recorded one, and
    /// whether they landed on the first gate attempt with no fix task.
    pub fn tier_history(&self, repo_key: &str) -> Result<Vec<PastTask>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT t.plan_json, t.write_scope_json,
                        o.outcome = 'landed' AND o.attempts <= 1 AND NOT EXISTS (
                          SELECT 1 FROM merge_items m WHERE m.fix_of = t.id AND m.task_id <> t.id),
                        (SELECT v.value FROM run_sessions rs JOIN meta v ON v.key = ?2 || rs.id
                          WHERE rs.task_id = t.id
                          ORDER BY rs.started_at DESC, rs.rowid DESC LIMIT 1)
                 FROM task_outcomes o JOIN tasks t ON t.id = o.task_id
                 JOIN boards b ON b.id = o.board_id
                 WHERE b.repo_root = ?1 AND o.fix_of IS NULL ORDER BY o.at, o.rowid",
            )?;
            let rows = st.query_map(
                rusqlite::params![repo_key, super::activity::MODEL_KEY],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )?;
            let mut out = Vec::new();
            for row in rows {
                let (plan_json, scope_json, first_try, model) = row?;
                let plan: Option<Value> = plan_json.and_then(|p| serde_json::from_str(&p).ok());
                let s = |k: &str| {
                    plan.as_ref()
                        .and_then(|p| p.get(k))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                };
                out.push(PastTask {
                    shape: stored_shape(plan.as_ref(), &scope_json),
                    tier: s("tier"),
                    effort: s("effort"),
                    model,
                    first_try,
                });
            }
            Ok(out)
        })
    }

    /// Token, context and startup calibration from the repo's done tasks that ran headless.
    pub fn token_calibration(&self, repo_key: &str) -> Result<TokenCalibration> {
        let rows = self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT t.plan_json, t.write_scope_json,
                        SUM(rs.tokens_in + rs.tokens_out), MAX(rs.peak_ctx_tokens),
                        SUM((julianday(rs.ended_at) - julianday(rs.started_at)) * 1440.0),
                        (SELECT (julianday(MIN(st.at)) - julianday(f.started_at)) * 1440.0
                           FROM run_sessions f JOIN run_steps st ON st.session_id = f.id
                           WHERE f.task_id = t.id
                             AND f.started_at = (SELECT MIN(started_at) FROM run_sessions
                                                 WHERE task_id = t.id)),
                        (SELECT value FROM meta WHERE key = ?2 || t.id)
                 FROM tasks t JOIN boards b ON b.id = t.board_id
                 JOIN run_sessions rs ON rs.task_id = t.id
                 WHERE b.repo_root = ?1 AND t.status = 'done' AND rs.ended_at IS NOT NULL
                 GROUP BY t.id ORDER BY t.id",
            )?;
            let rows = st.query_map(
                rusqlite::params![repo_key, super::outcome::LEDGER_KEY],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<f64>>(4)?,
                        r.get::<_, Option<f64>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                },
            )?;
            let mut out = Vec::new();
            for row in rows {
                let (plan_json, scope_json, tokens, peak, minutes, startup, ledger) = row?;
                let plan: Option<Value> = plan_json.and_then(|p| serde_json::from_str(&p).ok());
                let estimate_mode = plan
                    .as_ref()
                    .and_then(|p| p.pointer("/estimate/mode"))
                    .and_then(Value::as_f64);
                let startup_tokens = ledger
                    .and_then(|l| serde_json::from_str::<Value>(&l).ok())
                    .and_then(|l| l.get("firstTurnCacheWrite").and_then(Value::as_u64))
                    .filter(|n| *n > 0);
                out.push(SpendRow {
                    shape: stored_shape(plan.as_ref(), &scope_json).key(),
                    tokens: u64::try_from(tokens.unwrap_or(0)).unwrap_or(0),
                    peak_ctx: peak.and_then(|p| u64::try_from(p).ok()),
                    startup_min: startup.filter(|m| *m >= 0.0),
                    startup_tokens,
                    minutes: minutes.filter(|m| *m > 0.0),
                    estimate_mode,
                });
            }
            Ok(out)
        })?;
        Ok(calibrate_tokens(rows))
    }

    /// The context failure curve of the repo's recorded sessions (their `activity.ctxbins`):
    /// `None` until 30 sessions give a knee and a positive slope past it.
    pub fn rot_curve(&self, repo_key: &str) -> Result<Option<RotCurve>> {
        let sessions: Vec<Vec<CtxBin>> = self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT m.value FROM run_sessions rs
                 JOIN runs r ON r.id = rs.run_id JOIN boards b ON b.id = r.board_id
                 JOIN meta m ON m.key = ?2 || rs.id
                 WHERE b.repo_root = ?1 ORDER BY rs.id",
            )?;
            let rows = st.query_map(rusqlite::params![repo_key, CTX_BINS_KEY], |r| {
                r.get::<_, String>(0)
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.extend(serde_json::from_str(&row?).ok());
            }
            Ok(out)
        })?;
        Ok(RotCurve::fit(&sessions))
    }

    /// What `plan route` takes from the registry at `root` and the repo's history: the active
    /// `route.*` and `cost.*` parameters, and (once the sessions give a curve) the curve with
    /// each task's predicted peak context from the token calibration.
    pub fn route_tuning(
        &self,
        root: &std::path::Path,
        repo_key: &str,
        plan: &PlanFile,
    ) -> Result<RouteTuning> {
        let mut t = RouteTuning::from_registry(root);
        t.rot = self.rot_curve(repo_key)?;
        if t.rot.is_some() {
            t.ctx_tokens = self.token_calibration(repo_key)?.predicted_ctx(plan);
        }
        Ok(t)
    }
}

/// The router's shape of a stored task.
fn stored_shape(plan: Option<&Value>, scope_json: &str) -> Shape {
    let criteria = plan
        .and_then(|p| p.get("criteria"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let scope: Vec<String> = serde_json::from_str(scope_json).unwrap_or_default();
    Shape::of(&scope, criteria)
}

/// The router's suggestion for each plan task (first task per key) that has one and whose
/// suggestion differs from the plan's tier or effort. Empty while the router is inactive.
pub fn tier_advice(plan: &PlanFile, history: &[PastTask]) -> Vec<TierAdvice> {
    if history.len() < router::MIN_SIMILAR {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for t in &plan.tasks {
        if !seen.insert(t.key.as_str()) {
            continue;
        }
        let shape = Shape::of(&t.write_scope, t.criteria.as_ref().map_or(0, Vec::len));
        let Some(suggestion) = router::suggest(&shape, history) else {
            continue;
        };
        let s = |k: &str| t.extra.get(k).and_then(Value::as_str).map(str::to_owned);
        let a = TierAdvice {
            key: t.key.clone(),
            plan_tier: s("tier"),
            plan_effort: s("effort"),
            suggestion,
        };
        if a.changes_plan() {
            out.push(a);
        }
    }
    out
}

/// A task event that starts or stops its running time, in epoch milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Start(i64),
    Stop(i64),
}

/// Minutes spent running: each start (the first of a run of starts) to the next stop, summed.
/// `None` when no interval closes.
fn running_minutes(marks: &[Mark]) -> Option<f64> {
    let mut open: Option<i64> = None;
    let mut total: Option<f64> = None;
    for m in marks {
        match (*m, open) {
            (Mark::Start(t), None) => open = Some(t),
            (Mark::Start(_), Some(_)) => {}
            (Mark::Stop(t), Some(s)) => {
                if t > s {
                    *total.get_or_insert(0.0) += (t - s) as f64 / 60_000.0;
                }
                open = None;
            }
            (Mark::Stop(_), None) => {}
        }
    }
    total
}

fn minutes_between(start: &str, end: &str) -> Option<f64> {
    let (s, e) = (clock::parse_iso(start)?, clock::parse_iso(end)?);
    let ms = e.as_millisecond() - s.as_millisecond();
    (ms > 0).then(|| ms as f64 / 60_000.0)
}

/// Facts of a stored task: its plan's criteria (none for a task added without a plan) and
/// scope.
fn stored_facts(plan_json: Option<&str>, scope_json: &str) -> TaskFacts {
    let plan: Option<Value> = plan_json.and_then(|p| serde_json::from_str(p).ok());
    let criteria = plan
        .as_ref()
        .and_then(|p| p.get("criteria"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let scope: Vec<String> = serde_json::from_str(scope_json).unwrap_or_default();
    facts(criteria, &scope)
}

fn facts(criteria: usize, scope: &[String]) -> TaskFacts {
    TaskFacts {
        criteria: u32::try_from(criteria).unwrap_or(u32::MAX),
        scope_files: u32::try_from(scope.len()).unwrap_or(u32::MAX),
        lang: scope
            .first()
            .map_or(archmap::Lang::Other, |p| archmap::lang_of(p)),
    }
}

/// A planned task's facts for `sim::estimate`.
pub fn task_facts(t: &PlannedTask) -> TaskFacts {
    facts(t.criteria.as_ref().map_or(0, Vec::len), &t.write_scope)
}

/// Where a task's estimate came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EstimateSource {
    /// The task's own `estimate`.
    Plan,
    /// The task's own `estimate` moved toward the history prior (`Priors::blend_weight`).
    Blended,
    /// `sim::estimate` with priors from this repo's finished tasks.
    History,
    /// `sim::estimate` without history: minutes per criterion.
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct TaskEstimate {
    #[serde(flatten)]
    pub est: Estimate,
    pub source: EstimateSource,
}

/// The one estimate map of a plan: each key's first task's `estimate` (blended toward
/// `sim::estimate` of its facts once the priors have enough samples), else `sim::estimate` of its
/// facts with `priors`.
pub fn plan_estimates(plan: &PlanFile, priors: &Priors) -> BTreeMap<String, TaskEstimate> {
    let mut out = BTreeMap::new();
    for t in &plan.tasks {
        if out.contains_key(&t.key) {
            continue;
        }
        out.insert(t.key.clone(), task_estimate(t, priors));
    }
    out
}

/// Same forecast for the live board as for a planned task.
pub fn task_estimate(t: &PlannedTask, priors: &Priors) -> TaskEstimate {
    let fallback = if priors.samples > 0 {
        EstimateSource::History
    } else {
        EstimateSource::Default
    };
    let w = priors.blend_weight();
    match t.estimate() {
        Some(est) if w > 0.0 => TaskEstimate {
            est: estimate::blend(&est, &estimate::estimate(&task_facts(t), priors), w),
            source: EstimateSource::Blended,
        },
        Some(est) => TaskEstimate {
            est,
            source: EstimateSource::Plan,
        },
        None => TaskEstimate {
            est: estimate::estimate(&task_facts(t), priors),
            source: fallback,
        },
    }
}

/// The history prior of each key's first task, once the priors have enough samples to blend
/// (else `None`): what `plan lint` compares a planner's estimate with.
fn calibrated_priors(plan: &PlanFile, priors: &Priors) -> Option<BTreeMap<String, Estimate>> {
    if priors.blend_weight() <= 0.0 {
        return None;
    }
    let mut out = BTreeMap::new();
    for t in &plan.tasks {
        out.entry(t.key.clone())
            .or_insert_with(|| estimate::estimate(&task_facts(t), priors));
    }
    Some(out)
}

fn bare(est: &BTreeMap<String, TaskEstimate>) -> BTreeMap<String, Estimate> {
    est.iter().map(|(k, e)| (k.clone(), e.est)).collect()
}

/// What the plan commands know about the repo, from its architecture map.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepoFacts {
    /// A map was available.
    pub map: bool,
    /// Contract files and the names they export (`LintContext::contracts`).
    pub contracts: Vec<String>,
    /// Contract files only (the optimizer's `contracts`).
    pub contract_files: Vec<String>,
    /// The map's hotspots.
    pub hot_files: Vec<String>,
    /// The map's co-change pairs (the map keeps pairs, not per-file revisions).
    pub churn: ChurnStats,
    /// Every file the map lists, sorted (`LintContext::files`: what is not there is new).
    pub files: Vec<String>,
    /// The map's source -> test links (`LintContext::tests_for`).
    pub tests_for: BTreeMap<String, Vec<String>>,
    /// The repo's learned needed pairs (`LintContext::learned`).
    pub learned: Option<thrust_core::learned::Learned>,
    /// The repo's structure guide (`LintContext::structure`).
    pub structure: Option<thrust_core::structure::Guide>,
    /// Non-blank lines of the map's non-test files, and the newlines of the files too large for
    /// the map (`LintContext::locs`).
    pub locs: BTreeMap<String, u32>,
    /// Every tracked path, filled beside a structure guide (`LintContext::tracked`).
    pub tracked: Option<BTreeSet<String>>,
}

impl RepoFacts {
    pub fn from_map(map: Option<&ArchMap>) -> RepoFacts {
        let Some(m) = map else {
            return RepoFacts::default();
        };
        let mut contract_files = m.contracts.clone();
        contract_files.sort();
        contract_files.dedup();
        let files: BTreeSet<&str> = contract_files.iter().map(String::as_str).collect();
        let mut contracts = contract_files.clone();
        for f in m.files.iter().filter(|f| files.contains(f.path.as_str())) {
            contracts.extend(
                f.exports
                    .iter()
                    .filter(|x| {
                        !x.is_empty()
                            && x.chars()
                                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
                    })
                    .cloned(),
            );
        }
        contracts.sort();
        contracts.dedup();
        RepoFacts {
            map: true,
            contracts,
            contract_files,
            hot_files: m.hotspots.iter().map(|h| h.path.clone()).collect(),
            churn: ChurnStats {
                pairs: m.coupling.clone(),
                ..ChurnStats::default()
            },
            files: {
                let mut f: Vec<String> = m.files.iter().map(|f| f.path.clone()).collect();
                f.sort();
                f.dedup();
                f
            },
            tests_for: m.tests_for.clone(),
            learned: None,
            structure: None,
            tracked: None,
            locs: m
                .files
                .iter()
                .filter(|f| !f.is_test)
                .map(|f| (f.path.clone(), f.loc))
                .collect(),
        }
    }
}

/// `plan lint --json`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LintOut {
    /// No error lints.
    pub ok: bool,
    pub errors: usize,
    pub warnings: usize,
    /// A cached architecture map informed contracts, hot files and coupling.
    pub arch_map: bool,
    pub lints: Vec<Lint>,
    /// The tier router's suggestions that differ from the plan (absent while it is inactive).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tier_suggestions: Vec<TierAdvice>,
}

pub fn lint_out(plan: &PlanFile, repo: &RepoFacts, priors: &Priors) -> LintOut {
    let est = bare(&plan_estimates(plan, priors));
    let calibrated = calibrated_priors(plan, priors);
    let ctx = LintContext {
        check_fake_edges: true,
        contracts: &repo.contracts,
        hot_files: &repo.hot_files,
        churn: repo.map.then_some(&repo.churn),
        estimates: Some(&est),
        priors: calibrated.as_ref(),
        spinup_min: priors.spinup_min,
        max_tasks: 0,
        files: repo.map.then_some(&repo.files[..]),
        tests_for: repo.map.then_some(&repo.tests_for),
        learned: repo.learned.as_ref(),
        structure: repo.structure.as_ref(),
        locs: repo.map.then_some(&repo.locs),
        tracked: repo.tracked.as_ref(),
    };
    let lints = planlint::lint_plan(plan, &ctx);
    let errors = lints
        .iter()
        .filter(|l| l.severity == Severity::Error)
        .count();
    LintOut {
        ok: errors == 0,
        errors,
        warnings: lints.len() - errors,
        arch_map: repo.map,
        lints,
        tier_suggestions: Vec::new(),
    }
}

/// `plan repair --json`: the fixes, the repaired plan's check and the repaired plan.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RepairOut {
    pub fixes: Vec<Fix>,
    pub check: PlanReport,
    /// The file was rewritten (`--write` with at least one fix).
    pub written: bool,
    pub plan: PlanFile,
}

pub fn repair_out(mut plan: PlanFile, fold_case: bool, allow_overlap: bool) -> RepairOut {
    let fixes = repair::repair_with(&mut plan, fold_case, allow_overlap);
    let check = check_plan(&plan.tasks, fold_case);
    RepairOut {
        fixes,
        check,
        written: false,
        plan,
    }
}

/// `plan route` options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteOpts {
    /// The `--workers-max` cap; [`WORKERS_FROM_ADMISSION`] (the default) means "not given".
    pub max_workers: u32,
    pub runs: u32,
    pub seed: u64,
    /// The most tasks one merge gate lands together ([`merge_batch`]); 0 and 1 both mean serial.
    pub merge_batch: usize,
}

impl Default for RouteOpts {
    fn default() -> Self {
        RouteOpts {
            max_workers: WORKERS_FROM_ADMISSION,
            runs: DEFAULT_RUNS,
            seed: DEFAULT_SEED,
            merge_batch: 1,
        }
    }
}

/// How many tasks one merge gate lands together on an automatic-approval board of the repo at
/// `toplevel`: its main worktree's `merge.batch`, the default outside a repository, and 1 when git
/// cannot list the worktrees (as in the merge queue). A manual-approval board merges one by one.
pub(crate) fn merge_batch(toplevel: Option<&Path>) -> usize {
    match toplevel {
        Some(top) => main_worktree(&Git::new(top)).map_or(1, |m| configured_batch(&m)),
        None => DEFAULT_MERGE_BATCH as usize,
    }
}

/// `plan route --json`: the core route report, then the optimizer's suggestions and the inputs
/// the simulation used.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RouteOut {
    #[serde(flatten)]
    pub report: RouteReport,
    pub suggestions: Vec<Suggestion>,
    /// The highest observed scope coupling between concurrent tasks.
    pub max_coupling: u32,
    pub arch_map: bool,
    pub priors: Priors,
    pub estimates: BTreeMap<String, TaskEstimate>,
    /// The active tuning parameters the route used, by name (absent when none).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tuned: BTreeMap<String, Value>,
    /// The largest worker count the route considered.
    pub workers_cap: u32,
    /// Where `workers_cap` came from.
    pub workers_cap_source: WorkersCapSource,
    /// The most tasks the forecast lands per merge gate (1: a serial queue).
    #[serde(rename = "mergeBatch")]
    pub merge_batch: usize,
    /// The tier router's suggestions that differ from the plan (absent while it is inactive).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tier_suggestions: Vec<TierAdvice>,
}

/// Where `plan route`'s worker cap came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkersCapSource {
    /// The runner's memory admission on this machine.
    Admission,
    /// `--workers-max`.
    Flag,
}

/// The workers `thrust run --workers auto` would admit on an idle machine: the runner's own
/// `decide` over the live memory probe and CPU count, capped at [`DEFAULT_MAX_WORKERS`].
/// Honors `THRUST_RUN_RESERVE`; session memory is the seed (no board is involved). Debug builds
/// honor `THRUST_TEST_MEM` and `THRUST_TEST_CPUS` like the runner.
pub fn admission_workers() -> u32 {
    use crate::runner::Machine;
    use crate::runner::admit::{
        DEFAULT_RESERVE, Decision, Inputs, SESSION_MEM_SEED, Workers, decide, parse_size,
    };
    let machine = Machine::live();
    let reserve = std::env::var(crate::runner::RESERVE_ENV)
        .ok()
        .and_then(|v| parse_size(&v).ok())
        .unwrap_or(DEFAULT_RESERVE);
    let inputs = Inputs {
        mem: (machine.memory)(),
        reserve,
        per_session: SESSION_MEM_SEED,
        cpus: machine.cpus,
        // Plenty of work, so the cap does not depend on the plan.
        ready: usize::MAX / 2,
        active: 0,
        // An idle machine: no other board's sessions, none warming up.
        others: 0,
        warming: 0,
    };
    let max = DEFAULT_MAX_WORKERS as usize;
    let n = match decide(Workers::Auto { max }, &inputs) {
        Decision::Claim(k) => k,
        // With nothing active the first session is always allowed.
        _ => 1,
    };
    n.clamp(1, max) as u32
}

/// Routes a plan that passes `check_plan` (else an invalid-plan error with its problems). A
/// task's conflict probability is its highest scope coupling with a concurrent task / 100.
pub fn route_out(
    plan: &PlanFile,
    repo: &RepoFacts,
    priors: &Priors,
    opts: RouteOpts,
    tuning: &RouteTuning,
    fold_case: bool,
) -> Result<RouteOut> {
    let check = check_plan(&plan.tasks, fold_case);
    if !check.ok {
        return Err(BoardError {
            code: Code::Invalid,
            message: "invalid plan: run plan repair, then plan check".to_owned(),
            problems: check.problems,
        });
    }
    let estimates = plan_estimates(plan, priors);
    let est = bare(&estimates);
    let mut conflict: BTreeMap<&str, u32> = BTreeMap::new();
    let mut max_coupling = 0;
    for (i, j, degree) in concurrent_coupling(&plan.tasks, &repo.churn) {
        max_coupling = max_coupling.max(degree);
        for k in [i, j] {
            let c = conflict.entry(plan.tasks[k].key.as_str()).or_default();
            *c = (*c).max(degree);
        }
    }
    let tasks: Vec<SimTask> = plan
        .tasks
        .iter()
        .map(|t| SimTask {
            key: t.key.clone(),
            deps: t.depends_on_keys.clone(),
            est: est[&t.key],
            conflict_p: f64::from(conflict.get(t.key.as_str()).copied().unwrap_or(0).min(100))
                / 100.0,
        })
        .collect();
    let deferred: Vec<String> = plan
        .tasks
        .iter()
        .filter(|t| t.deferred())
        .map(|t| t.key.clone())
        .collect();
    let mut cost = priors.cost_model();
    tuning.apply_cost(&mut cost);
    let (cap, source) = if opts.max_workers == WORKERS_FROM_ADMISSION {
        (admission_workers(), WorkersCapSource::Admission)
    } else {
        (opts.max_workers, WorkersCapSource::Flag)
    };
    let mut report = sim::route(&RouteInput {
        tasks: &tasks,
        deferred: &deferred,
        max_workers: cap,
        max_coupling,
        cost,
        runs: opts.runs,
        seed: opts.seed,
        thresholds: tuning.thresholds,
        rot: tuning.rot.map(|curve| RouteRot {
            curve,
            ctx_tokens: &tuning.ctx_tokens,
        }),
        merge_batch: opts.merge_batch,
    })
    .map_err(|e| BoardError::new(Code::Invalid, format!("cannot simulate the plan: {e}")))?;
    let workers = match &report.route {
        Route::Single => cap,
        Route::Board { workers } | Route::Skeleton { workers, .. } => *workers,
    };
    report.reasons.push(match source {
        WorkersCapSource::Admission => {
            format!("workers capped at {cap} by this machine's memory admission")
        }
        WorkersCapSource::Flag => format!("workers capped at {cap} by --workers-max"),
    });
    let suggestions = optimize::improve(
        &plan.tasks,
        &est,
        &repo.churn,
        &repo.contract_files,
        workers,
        &cost,
    );
    Ok(RouteOut {
        report,
        suggestions,
        max_coupling,
        arch_map: repo.map,
        priors: priors.clone(),
        estimates,
        tuned: tuning.tuned.clone(),
        workers_cap: cap,
        workers_cap_source: source,
        merge_batch: opts.merge_batch.max(1),
        tier_suggestions: Vec::new(),
    })
}

/// (i, j, scope coupling) of every pair of concurrent tasks (neither depends on the other,
/// transitively) whose scopes parse, i < j, coupling above 0.
fn concurrent_coupling(tasks: &[PlannedTask], churn: &ChurnStats) -> Vec<(usize, usize, u32)> {
    if churn.pairs.is_empty() {
        return Vec::new();
    }
    let mut first: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, t) in tasks.iter().enumerate() {
        first.entry(t.key.as_str()).or_insert(i);
    }
    let anc: Vec<BTreeSet<usize>> = (0..tasks.len())
        .map(|i| {
            let mut seen = BTreeSet::new();
            let mut stack: Vec<usize> = tasks[i]
                .depends_on_keys
                .iter()
                .filter_map(|d| first.get(d.as_str()).copied())
                .collect();
            while let Some(j) = stack.pop() {
                if seen.insert(j) {
                    stack.extend(
                        tasks[j]
                            .depends_on_keys
                            .iter()
                            .filter_map(|d| first.get(d.as_str()).copied()),
                    );
                }
            }
            seen
        })
        .collect();
    let parses: Vec<bool> = tasks
        .iter()
        .map(|t| check_scope(&t.write_scope, false).is_ok())
        .collect();
    let mut out = Vec::new();
    for i in 0..tasks.len() {
        for j in i + 1..tasks.len() {
            if !parses[i] || !parses[j] || anc[i].contains(&j) || anc[j].contains(&i) {
                continue;
            }
            let degree = scope_coupling(&tasks[i].write_scope, &tasks[j].write_scope, churn);
            if degree > 0 {
                out.push((i, j, degree));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use thrust_core::coupling::Coupling;
    use thrust_core::plan::parse_plan_file;

    #[test]
    fn running_minutes_sums_intervals_and_ignores_stray_marks() {
        let m = 60_000;
        let marks = [
            Mark::Stop(0),
            Mark::Start(0),
            Mark::Start(5 * m),
            Mark::Stop(10 * m),
            Mark::Stop(11 * m),
            Mark::Start(20 * m),
            Mark::Stop(25 * m),
            Mark::Start(30 * m),
        ];
        assert_eq!(running_minutes(&marks), Some(15.0));
        assert_eq!(running_minutes(&[Mark::Start(0)]), None);
        assert_eq!(running_minutes(&[]), None);
    }

    #[test]
    fn stored_facts_read_criteria_and_scope() {
        let f = stored_facts(
            Some(r#"{"key":"a","criteria":[{"id":"c1"},{"id":"c2"}]}"#),
            r#"["src/a.rs","src/b.rs"]"#,
        );
        assert_eq!((f.criteria, f.scope_files), (2, 2));
        assert_eq!(f.lang, archmap::Lang::Rust);
        let f = stored_facts(None, "not json");
        assert_eq!((f.criteria, f.scope_files), (0, 0));
    }

    fn plan(json: &str) -> PlanFile {
        parse_plan_file(json).unwrap()
    }

    #[test]
    fn estimates_prefer_the_plan_then_the_priors() {
        let p = plan(
            r#"[{"key":"a","title":"A","acceptance":"x","writeScope":["a.rs"],"dependsOnKeys":[],"workflowId":"default",
                 "estimate":{"low":1,"mode":2,"high":3}},
                {"key":"b","title":"B","acceptance":"x","writeScope":["b.rs"],"dependsOnKeys":[],"workflowId":"default",
                 "criteria":[{"id":"c1","text":"t","test":"cargo test"}]}]"#,
        );
        let e = plan_estimates(&p, &Priors::default());
        assert_eq!(e["a"].source, EstimateSource::Plan);
        assert_eq!(e["a"].est.mode, 2.0);
        assert_eq!(e["b"].source, EstimateSource::Default);
        assert_eq!(e["b"].est.mode, estimate::DEFAULT_MIN_PER_CRITERION);

        // Thin history: the plan's estimate stands, unblended.
        let thin = Priors {
            median_by_criteria: BTreeMap::from([(1, 42.0)]),
            samples: estimate::MIN_BLEND_SAMPLES - 1,
            ..Priors::default()
        };
        let e = plan_estimates(&p, &thin);
        assert_eq!(e["a"].source, EstimateSource::Plan);
        assert_eq!(e["a"].est.mode, 2.0);
        assert_eq!(e["b"].source, EstimateSource::History);
        assert_eq!(e["b"].est.mode, 42.0);
        assert!(calibrated_priors(&p, &thin).is_none());

        // 10 samples: weight 1/2 toward the prior (a has no criteria: the 1-criterion median).
        let priors = Priors {
            samples: 10,
            ..thin
        };
        let e = plan_estimates(&p, &priors);
        assert_eq!(e["a"].source, EstimateSource::Blended);
        assert_eq!(e["a"].est.mode, 22.0);
        assert_eq!(e["b"].source, EstimateSource::History);
        assert_eq!(e["b"].est.mode, 42.0);
        let cal = calibrated_priors(&p, &priors).unwrap();
        assert_eq!((cal["a"].mode, cal["b"].mode), (42.0, 42.0));

        // Lint judges a by the blend and warns that 2 min is far from 42.
        let out = lint_out(&p, &RepoFacts::default(), &priors);
        let gap: Vec<&Lint> = out
            .lints
            .iter()
            .filter(|l| l.code == planlint::LintCode::EstimateGap)
            .collect();
        assert_eq!(gap.len(), 1, "{:?}", out.lints);
        assert_eq!(gap[0].keys, vec!["a".to_string()]);
    }

    #[test]
    fn route_charges_the_calibrated_spinup() {
        let p = plan(
            r#"[{"key":"a","title":"A","acceptance":"x","writeScope":["a.rs"],"dependsOnKeys":[],"workflowId":"default",
                 "estimate":{"low":10,"mode":10,"high":10}}]"#,
        );
        let opts = RouteOpts {
            max_workers: 1,
            runs: 10,
            ..RouteOpts::default()
        };
        let base = route_out(
            &p,
            &RepoFacts::default(),
            &Priors::default(),
            opts,
            &RouteTuning::default(),
            false,
        )
        .unwrap();
        let slow = Priors {
            spinup_min: 9.0,
            spinup_tokens: 1,
            spinup_samples: 3,
            ..Priors::default()
        };
        let out = route_out(
            &p,
            &RepoFacts::default(),
            &slow,
            opts,
            &RouteTuning::default(),
            false,
        )
        .unwrap();
        // One task, one worker: P50 = spin-up + 10 + merge gate.
        let c = thrust_core::sim::CostModel::default();
        assert_eq!(
            out.report.single.p50 - base.report.single.p50,
            9.0 - c.spinup_min
        );
        assert_eq!(
            base.report.single.tokens - out.report.single.tokens,
            c.spinup_tokens - 1
        );
        assert_eq!(out.priors.spinup_min, 9.0);
    }

    #[test]
    fn coupling_counts_only_concurrent_pairs() {
        let p = plan(
            r#"[{"key":"a","title":"A","acceptance":"x","writeScope":["src/a.rs"],"dependsOnKeys":[],"workflowId":"default"},
                {"key":"b","title":"B","acceptance":"x","writeScope":["src/b.rs"],"dependsOnKeys":[],"workflowId":"default"},
                {"key":"c","title":"C","acceptance":"x","writeScope":["src/c.rs"],"dependsOnKeys":["a"],"workflowId":"default"}]"#,
        );
        let churn = ChurnStats {
            pairs: vec![
                Coupling {
                    a: "src/a.rs".into(),
                    b: "src/b.rs".into(),
                    shared: 3,
                    degree: 70,
                },
                Coupling {
                    a: "src/a.rs".into(),
                    b: "src/c.rs".into(),
                    shared: 3,
                    degree: 90,
                },
            ],
            ..ChurnStats::default()
        };
        assert_eq!(concurrent_coupling(&p.tasks, &churn), vec![(0, 1, 70)]);
        let repo = RepoFacts {
            map: true,
            churn,
            ..RepoFacts::default()
        };
        let out = route_out(
            &p,
            &repo,
            &Priors::default(),
            RouteOpts::default(),
            &RouteTuning::default(),
            false,
        )
        .unwrap();
        assert_eq!(out.max_coupling, 70);
        assert_eq!(out.report.route, Route::Single);
    }
}
