//! The runner's regulation tick (docs/autonomy.md): the stall counter over running tasks, which
//! sends [`Trigger::Stalled`] into the re-evaluation loop, and, on a board set to
//! [`Autonomy::Bounded`], the automatic edits of `plan_auto` through the board edit path, each
//! audited as one `board.autoedit` event.
//!
//! Progress is a task event (a note, evidence, a status change, a claim, ...) written by anyone
//! but the re-evaluation loop itself; the counter steps once per [`STALL_STEP_MINUTES`] per
//! running task. Its state lives in `meta`, so a restarted runner keeps counting.
//!
//! With the continuation flag on (`THRUST_CONTINUATION=1`) and a context knee set
//! ([`KNEE_KEY`]), each tick also runs [`Service::restart_tick`] (docs/continuation.md): a live
//! session whose context reached the knee, and a session that stopped without landing its
//! task, get `decide_path`. A restart at the knee is the runner's wind-down message with reason
//! `context_knee`; an escalation messages the planner with the unmet criteria (a
//! recommendation only). Each decision is one `session.restart` event. Without the flag or the
//! knee nothing changes. A session's knee is its model's own (the registry's
//! `restart.knee_tokens.<model>`) when the model was recorded and has one, else the global knee.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thrust_core::continuation::StopCause;
use thrust_core::edit::{EditOp, Update};
use thrust_core::reeval::autonomy::{AutoEdit, AutoLimits, AutoTask, Autonomy, plan_auto};
use thrust_core::reeval::knee::{CtxBin, knee, knee_by_model};
use thrust_core::reeval::path::{Decision, Path, PathFacts, decide_path};
use thrust_core::reeval::stall::{STALL_REPLAN_AT, StallState, stall_step};
use thrust_core::reeval::{STALL_MINUTES, Trigger};
use thrust_core::scope::{Scope, overlaps};
use thrust_core::state::TaskStatus;
use thrust_store::{Conn, EventType, Tx, rusqlite, rusqlite::OptionalExtension};

use super::{REEVAL_SESSION, generation, live};
use crate::clock::{Clock, iso, parse_iso};
use crate::service::{Result, Service, get_task, list_tasks, must_board};

/// Minutes between two stall steps of one task: [`STALL_REPLAN_AT`] steps without progress pass
/// the re-evaluation's resplit threshold ([`STALL_MINUTES`]), so a stall it asks about is one
/// the policy acts on.
pub const STALL_STEP_MINUTES: u32 = STALL_MINUTES / STALL_REPLAN_AT as u32 + 1;

/// The caps on automatic edits: per re-evaluation generation and per board, ever.
pub const AUTO_LIMITS: AutoLimits = AutoLimits {
    max_per_generation: 2,
    max_per_board: 10,
};

fn autonomy_key(board: &str) -> String {
    format!("reeval.autonomy:{board}")
}

fn stall_key(board: &str) -> String {
    format!("regulate.stall:{board}")
}

/// The board's autonomy setting; `Manual` when unset or unreadable.
pub fn get_autonomy(c: &Conn, board: &str) -> rusqlite::Result<Autonomy> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [autonomy_key(board)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|v| serde_json::from_value(Value::String(v)).ok())
        .unwrap_or_default())
}

/// Sets the board's autonomy; `Manual` clears the setting.
pub fn set_autonomy(tx: &Tx, board: &str, mode: Autonomy) -> rusqlite::Result<()> {
    match mode {
        Autonomy::Manual => tx.execute("DELETE FROM meta WHERE key = ?1", [autonomy_key(board)])?,
        // `Full` is the loop's grant, not a board value: its boards run as bounded ones.
        Autonomy::Bounded | Autonomy::Full => tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, 'bounded')",
            [autonomy_key(board)],
        )?,
    };
    Ok(())
}

/// Parses a `--autonomy` value.
pub fn parse_autonomy(s: &str) -> std::result::Result<Autonomy, String> {
    match s.trim() {
        "manual" => Ok(Autonomy::Manual),
        "bounded" => Ok(Autonomy::Bounded),
        other => Err(format!("--autonomy takes manual or bounded, not {other:?}")),
    }
}

/// One running task's stall counter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    score: i32,
    asked: bool,
    /// The newest event seq on the task the counter has seen.
    seq: i64,
    /// When progress was last seen (or tracking began).
    since: String,
    /// When the counter last stepped.
    stepped: String,
}

/// What one tick did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegulateReport {
    pub autonomy: Autonomy,
    pub stalled: Vec<Trigger>,
    pub edits: Vec<AutoEdit>,
    /// Continuation decisions this tick made ([`Service::restart_tick`]).
    pub restarts: Vec<Restart>,
}

/// The `meta` key of the context knee, in tokens (unset: no knee, no knee restarts).
pub const KNEE_KEY: &str = "restart.knee_tokens";

/// The context knee in force, if one is set.
pub fn knee_tokens(c: &Conn) -> rusqlite::Result<Option<u64>> {
    let raw: Option<String> = c
        .query_row("SELECT value FROM meta WHERE key = ?1", [KNEE_KEY], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw.and_then(|v| v.trim().parse().ok()))
}

/// Sets the context knee; `None` clears it.
pub fn set_knee_tokens(tx: &Tx, tokens: Option<u64>) -> rusqlite::Result<()> {
    match tokens {
        None => tx.execute("DELETE FROM meta WHERE key = ?1", [KNEE_KEY])?,
        Some(t) => tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            rusqlite::params![KNEE_KEY, t.to_string()],
        )?,
    };
    Ok(())
}

/// The knee measured from every recorded session's context bins (`reeval::knee`); `None`
/// under 30 sessions.
pub fn measured_knee(c: &Conn) -> Result<Option<u64>> {
    let mut st = c.prepare("SELECT value FROM meta WHERE key LIKE ?1 || '%'")?;
    let sessions: Vec<Vec<CtxBin>> = st
        .query_map([crate::service::activity::CTX_BINS_KEY], |r| {
            r.get::<_, String>(0)
        })?
        .filter_map(|v| serde_json::from_str(&v.ok()?).ok())
        .collect();
    Ok(knee(&sessions))
}

/// The knee of each model measured from the context bins of the sessions that recorded it
/// ([`MODEL_KEY`](crate::service::activity::MODEL_KEY)): a model needs 30 sessions of its own and
/// a knee among them (`reeval::knee::knee_by_model`). A session with no recorded model counts
/// only in [`measured_knee`], so an empty map means every model uses the global knee.
pub fn measured_knee_by_model(c: &Conn) -> Result<BTreeMap<String, u64>> {
    use crate::service::activity::{CTX_BINS_KEY, MODEL_KEY};
    let mut st = c.prepare(
        "SELECT b.value, m.value FROM meta b
           JOIN meta m ON m.key = ?2 || substr(b.key, length(?1) + 1)
          WHERE b.key LIKE ?1 || '%'",
    )?;
    let sessions: Vec<(Option<String>, Vec<CtxBin>)> = st
        .query_map([CTX_BINS_KEY, MODEL_KEY], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .filter_map(|row| {
            let (bins, model) = row.ok()?;
            Some((Some(model), serde_json::from_str(&bins).ok()?))
        })
        .collect();
    Ok(knee_by_model(&sessions))
}

/// The knee for a session on `model`: the model's own, else the global one.
fn knee_for(
    model: Option<&str>,
    by_model: &BTreeMap<String, u64>,
    global: Option<u64>,
) -> Option<u64> {
    model.and_then(|m| by_model.get(m).copied()).or(global)
}

/// One continuation decision of a tick.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restart {
    pub task: String,
    pub session: String,
    /// `knee`: a live session reached the knee; `stop`: a session ended without landing.
    pub source: &'static str,
    pub decision: Decision,
    pub context_tokens: Option<u64>,
    /// A live session was asked to wind down for a restart in place.
    pub wound_down: bool,
}

/// The `session.restart` events' source of a knee crossing.
pub const SOURCE_KNEE: &str = "knee";
/// The `session.restart` events' source of a stop.
pub const SOURCE_STOP: &str = "stop";

/// `(criteria, unmet criterion ids)` of a task: a criterion is met once a passing `test`
/// evidence ran exactly its test; one without a test is unmet (nothing shows it).
fn unmet_criteria(c: &Conn, task: &crate::service::Task) -> Result<(u32, Vec<String>)> {
    let Some(criteria) = task.plan.as_ref().and_then(|p| p.criteria.as_ref()) else {
        return Ok((0, Vec::new()));
    };
    let mut st = c.prepare_cached(
        "SELECT DISTINCT json_extract(data_json, '$.cmd') FROM evidence
          WHERE task_id = ?1 AND kind = 'test' AND ok <> 0",
    )?;
    let passed: Vec<String> = st
        .query_map([&task.id], |r| r.get::<_, Option<String>>(0))?
        .filter_map(|r| r.ok().flatten())
        .map(|s| s.trim().to_owned())
        .collect();
    let unmet = criteria
        .iter()
        .filter(|cr| {
            cr.test
                .as_deref()
                .is_none_or(|t| !passed.iter().any(|p| p == t.trim()))
        })
        .map(|cr| cr.id.clone())
        .collect();
    Ok((u32::try_from(criteria.len()).unwrap_or(u32::MAX), unmet))
}

/// Restarts in place `task_id` already had (its `session.restart` events with a restart path).
fn restarts_of(c: &Conn, board: &str, task_id: &str) -> Result<u32> {
    let n: i64 = c.query_row(
        "SELECT count(*) FROM events WHERE board_id = ?1 AND task_id = ?2 AND type = ?3
           AND json_extract(data_json, '$.path.kind') = 'restart'",
        rusqlite::params![board, task_id, EventType::SessionRestart.as_str()],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(n.max(0)).unwrap_or(u32::MAX))
}

/// A session's context now: its series' last point, else its peak.
fn context_now(series: Option<&str>, peak: Option<i64>) -> Option<u64> {
    series
        .and_then(|j| serde_json::from_str::<Vec<u64>>(j).ok())
        .and_then(|v| v.last().copied())
        .or_else(|| peak.and_then(|p| u64::try_from(p).ok()))
}

/// A session the restart tick looks at: id, task, worktree, context now, ended, its model.
type Candidate = (String, String, String, Option<u64>, bool, Option<String>);

/// The newest event seq per task on the board, leaving out the loop's own events.
fn progress_marks(c: &Conn, board: &str) -> Result<BTreeMap<String, i64>> {
    let mut st = c.prepare_cached(
        "SELECT task_id, MAX(seq) FROM events
         WHERE board_id = ?1 AND task_id IS NOT NULL AND COALESCE(session_id, '') <> ?2
         GROUP BY task_id",
    )?;
    let rows = st.query_map(rusqlite::params![board, REEVAL_SESSION], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_tracks(c: &Conn, board: &str) -> Result<BTreeMap<String, Track>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [stall_key(board)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn write_tracks(tx: &Tx, board: &str, tracks: &BTreeMap<String, Track>) -> Result<()> {
    if tracks.is_empty() {
        tx.execute("DELETE FROM meta WHERE key = ?1", [stall_key(board)])?;
    } else {
        let v = serde_json::to_string(tracks).unwrap_or_else(|_| "{}".into());
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            rusqlite::params![stall_key(board), v],
        )?;
    }
    Ok(())
}

fn minutes_between(from: &str, to: Timestamp) -> u32 {
    parse_iso(from)
        .map(|f| (to.duration_since(f).as_secs().max(0) / 60) as u32)
        .unwrap_or(0)
}

/// Steps the counters of the running tasks; returns the triggers to send. A task that is no
/// longer running loses its counter.
fn step_stalls(
    tracks: &mut BTreeMap<String, Track>,
    running: &[&str],
    marks: &BTreeMap<String, i64>,
    now: Timestamp,
) -> Vec<Trigger> {
    tracks.retain(|id, _| running.contains(&id.as_str()));
    let at = iso(now);
    let mut out = Vec::new();
    for id in running {
        let seq = marks.get(*id).copied().unwrap_or(0);
        let Some(t) = tracks.get_mut(*id) else {
            tracks.insert(
                (*id).to_owned(),
                Track {
                    seq,
                    since: at.clone(),
                    stepped: at.clone(),
                    ..Default::default()
                },
            );
            continue;
        };
        if minutes_between(&t.stepped, now) < STALL_STEP_MINUTES {
            continue;
        }
        let progressed = seq > t.seq;
        let (s, ask) = stall_step(
            StallState {
                score: t.score,
                asked: t.asked,
            },
            progressed,
        );
        t.score = s.score;
        t.asked = s.asked;
        t.seq = seq;
        t.stepped = at.clone();
        if progressed {
            t.since = at.clone();
        }
        if ask {
            out.push(Trigger::Stalled {
                task: (*id).to_owned(),
                minutes: minutes_between(&t.since, now),
            });
        }
    }
    out
}

/// The board's tasks as `plan_auto` sees them and its pairs of live tasks whose write scopes
/// overlap. Only pending and ready tasks can gain a dependency through the edit path, so a
/// queued task is passed as running (live, not editable).
fn auto_view(tasks: &[crate::service::Task], fold: bool) -> (Vec<AutoTask>, Vec<(String, String)>) {
    let view: Vec<AutoTask> = tasks
        .iter()
        .map(|t| AutoTask {
            id: t.id.clone(),
            status: match t.status {
                TaskStatus::Queued => TaskStatus::Running,
                s => s,
            },
            deps: t.depends_on.clone(),
            scope: t.write_scope.clone(),
        })
        .collect();
    let live: Vec<(&str, Scope)> = tasks
        .iter()
        .filter(|t| {
            !matches!(
                t.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
            ) && !t.write_scope.is_empty()
        })
        .filter_map(|t| Some((t.id.as_str(), Scope::parse(&t.write_scope, fold).ok()?)))
        .collect();
    let mut conflicts = Vec::new();
    for (i, (a, sa)) in live.iter().enumerate() {
        for (b, sb) in &live[i + 1..] {
            if overlaps(sa, sb) {
                conflicts.push(((*a).to_owned(), (*b).to_owned()));
            }
        }
    }
    (view, conflicts)
}

/// `(this generation's automatic edits, the board's)`.
fn autoedit_counts(c: &Conn, board: &str, generation: u32) -> Result<(u32, u32)> {
    let mut st = c.prepare_cached(
        "SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2 ORDER BY seq",
    )?;
    let rows = st.query_map(
        rusqlite::params![board, EventType::BoardAutoedit.as_str()],
        |r| r.get::<_, String>(0),
    )?;
    let (mut this, mut all) = (0, 0);
    for row in rows {
        all += 1;
        let g = serde_json::from_str::<Value>(&row?)
            .ok()
            .and_then(|v| v["generation"].as_u64());
        if g == Some(u64::from(generation)) {
            this += 1;
        }
    }
    Ok((this, all))
}

impl Service<'_> {
    /// One regulation tick on a board (the runner calls it from its admission loop). Steps the
    /// stall counters and sends each stall it asks about into [`Service::reeval_after`]; in
    /// Bounded mode it then applies `plan_auto`'s edits through [`Service::edit`], recording a
    /// `board.autoedit` event for each. A settled or server-managed board gets nothing.
    pub fn regulate_tick(&self, board_id: &str) -> Result<RegulateReport> {
        self.regulate_tick_with(
            board_id,
            Clock::now(),
            crate::runner::recover::continuation_enabled(),
        )
    }

    /// [`Service::regulate_tick`] at a given time (tests move it forward), without the
    /// continuation decisions.
    pub fn regulate_tick_at(&self, board_id: &str, now: Timestamp) -> Result<RegulateReport> {
        self.regulate_tick_with(board_id, now, false)
    }

    /// [`Service::regulate_tick`] at a given time, with [`Service::restart_tick`] when
    /// `continuation` is on.
    pub fn regulate_tick_with(
        &self,
        board_id: &str,
        now: Timestamp,
        continuation: bool,
    ) -> Result<RegulateReport> {
        let (autonomy, stalled) = self.tx(|tx| {
            let board = must_board(tx, board_id)?;
            let autonomy = get_autonomy(tx, board_id)?;
            if !live(&board) {
                write_tracks(tx, board_id, &BTreeMap::new())?;
                return Ok((autonomy, None));
            }
            let tasks = list_tasks(tx, board_id)?;
            let running: Vec<&str> = tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Running)
                .map(|t| t.id.as_str())
                .collect();
            let mut tracks = read_tracks(tx, board_id)?;
            let marks = progress_marks(tx, board_id)?;
            let stalled = step_stalls(&mut tracks, &running, &marks, now);
            write_tracks(tx, board_id, &tracks)?;
            Ok((autonomy, Some(stalled)))
        })?;
        let mut report = RegulateReport {
            autonomy,
            ..Default::default()
        };
        let Some(stalled) = stalled else {
            return Ok(report);
        };
        for t in &stalled {
            self.reeval_after(board_id, t);
        }
        report.stalled = stalled;
        report.restarts = self.restart_tick(board_id, continuation)?;
        if autonomy != Autonomy::Bounded {
            return Ok(report);
        }

        let (generation, edits) = self.read(|c| {
            let generation = generation(c, board_id)?;
            let (this, all) = autoedit_counts(c, board_id, generation)?;
            let limits = AutoLimits {
                max_per_generation: AUTO_LIMITS.max_per_generation.saturating_sub(this),
                max_per_board: AUTO_LIMITS.max_per_board,
            };
            let tasks = list_tasks(c, board_id)?;
            let (view, conflicts) = auto_view(&tasks, self.fold_case);
            let edits = plan_auto(autonomy, &limits, all, &view, &conflicts);
            Ok((generation, edits))
        })?;
        for e in edits {
            let AutoEdit::AddEdge { task, after, why } = &e;
            // The edit and its audit event are one transaction: an edit the audit failed to
            // record would otherwise stay behind unaudited (a nested `edit` joins this one).
            let applied = self.tx(|tx| {
                let Some(t) = get_task(tx, task)? else {
                    return Ok(false);
                };
                let mut deps = t.depends_on.clone();
                if !deps.contains(after) {
                    deps.push(after.clone());
                }
                self.edit(
                    board_id,
                    &[EditOp::Update(Update {
                        task_id: task.clone(),
                        depends_on: Some(deps),
                        ..Default::default()
                    })],
                )?;
                Self::event(
                    tx,
                    board_id,
                    EventType::BoardAutoedit,
                    json!({
                        "generation": generation,
                        "autonomy": autonomy,
                        "edit": &e,
                        "why": why,
                        "limits": {
                            "maxPerGeneration": AUTO_LIMITS.max_per_generation,
                            "maxPerBoard": AUTO_LIMITS.max_per_board,
                        },
                    }),
                    Some(task),
                    Some(REEVAL_SESSION),
                )?;
                Ok(true)
            })?;
            if applied {
                report.edits.push(e);
            }
        }
        Ok(report)
    }

    /// The continuation decisions of one tick; nothing unless `continuation` is on and a knee is
    /// set. A live session of the board whose context reached the knee, and the latest session
    /// of a ready task that ended without landing it, each get `decide_path` once (a
    /// `session.restart` event marks it decided). A restart of a live session sends it the
    /// runner's wind-down message; an escalation messages the board's planner with the unmet
    /// criteria. A stopped session's decision is recorded only.
    ///
    /// The knee is the `meta` value for every session; without one, the registry's
    /// `restart.knee_tokens.<model>` of the session's recorded model, else its global
    /// `restart.knee_tokens` (docs/continuation.md). A session with no knee is left alone.
    pub fn restart_tick(&self, board_id: &str, continuation: bool) -> Result<Vec<Restart>> {
        if !continuation {
            return Ok(Vec::new());
        }
        let (global, by_model) = match self.read(|c| Ok(knee_tokens(c)?))? {
            Some(k) => (Some(k), BTreeMap::new()),
            // The registry lives in the repo's main checkout, not under the board's key (the
            // git dir); it counts only once measured.
            None => match self
                .get_board(board_id)?
                .and_then(|b| crate::service::unblock::main_worktree(&b.repo_root))
            {
                Some(root) => (
                    crate::service::calibrate::tuning::effective(&root, "restart.knee_tokens")
                        .and_then(|v| v.as_u64()),
                    crate::service::calibrate::tuning::knees_by_model(&root),
                ),
                None => (None, BTreeMap::new()),
            },
        };
        if global.is_none() && by_model.is_empty() {
            return Ok(Vec::new());
        }
        let candidates: Vec<Candidate> = self.read(|c| {
            let mut st = c.prepare(
                "SELECT s.id, s.task_id, s.worktree, s.ctx_series_json, s.peak_ctx_tokens,
                        s.ended_at IS NOT NULL, (SELECT value FROM meta WHERE key = ?3 || s.id)
                   FROM run_sessions s JOIN runs r ON r.id = s.run_id
                   JOIN tasks t ON t.id = s.task_id
                  WHERE r.board_id = ?1
                    AND NOT EXISTS (SELECT 1 FROM events e WHERE e.board_id = ?1
                          AND e.type = ?2 AND e.session_id = s.id)
                    AND ((s.ended_at IS NULL AND t.status = 'running')
                      OR (s.ended_at IS NOT NULL AND COALESCE(s.outcome, '') <> 'done'
                          AND t.status = 'ready'
                          AND s.rowid = (SELECT s2.rowid FROM run_sessions s2
                                WHERE s2.task_id = s.task_id
                                ORDER BY s2.started_at DESC, s2.rowid DESC LIMIT 1)))
                  ORDER BY s.started_at, s.rowid",
            )?;
            let rows = st
                .query_map(
                    rusqlite::params![
                        board_id,
                        EventType::SessionRestart.as_str(),
                        crate::service::activity::MODEL_KEY
                    ],
                    |r| {
                        let series: Option<String> = r.get(3)?;
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            context_now(series.as_deref(), r.get(4)?),
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        let mut out = Vec::new();
        for (sid, task_id, worktree, ctx, ended, model) in candidates {
            let Some(knee) = knee_for(model.as_deref(), &by_model, global) else {
                continue;
            };
            if !ended && ctx.is_none_or(|c| c < knee) {
                continue;
            }
            let cause = if ended {
                StopCause::Ended
            } else {
                StopCause::WoundDown
            };
            let stop = crate::runner::recover::stop_facts(
                self.store(),
                &task_id,
                &sid,
                cause,
                std::path::Path::new(&worktree),
                Some(knee),
            )
            .map_err(|e| crate::service::BoardError::new(crate::service::Code::Invalid, e))?;
            let Some(task) = self.get_task(&task_id)? else {
                continue;
            };
            let (criteria, unmet, restarts) = self.read(|c| {
                let (n, unmet) = unmet_criteria(c, &task)?;
                Ok((n, unmet, restarts_of(c, board_id, &task_id)?))
            })?;
            let decision = decide_path(&PathFacts {
                stop,
                restarts,
                criteria,
                unmet,
            });
            let source = if ended { SOURCE_STOP } else { SOURCE_KNEE };
            let wound_down = !ended && decision.path == Path::Restart;
            let mut data = json!({
                "source": source,
                "path": &decision.path,
                "reason": decision.reason,
                "contextTokens": ctx,
                "kneeTokens": knee,
                "restarts": restarts,
            });
            if let (Some(m), Some(o)) = (&model, data.as_object_mut()) {
                o.insert("model".into(), json!(m));
            }
            self.tx(|tx| {
                Self::event(
                    tx,
                    board_id,
                    EventType::SessionRestart,
                    data,
                    Some(&task_id),
                    Some(&sid),
                )
            })?;
            if wound_down {
                let why = format!(
                    "this session's context ({} tokens) reached the learned knee ({knee}); \
                     reason {}: the task restarts in place with your handoff",
                    ctx.unwrap_or(0),
                    decision.reason
                );
                self.send(
                    board_id,
                    crate::runner::RUN_SENDER,
                    Some(&sid),
                    &crate::runner::limits::wind_down_message(&why),
                )?;
            }
            if let Path::Escalate { unmet } = &decision.path {
                let planner = self.get_board(board_id)?.and_then(|b| b.created_by_session);
                let body = format!(
                    "task {} ({}) restarted {restarts} times with {} of {criteria} criteria \
                     unmet ({}): consider resplitting or amending it (recommendation only)",
                    task.key,
                    task.id,
                    unmet.len(),
                    unmet.join(", ")
                );
                self.send(board_id, REEVAL_SESSION, planner.as_deref(), &body)?;
            }
            out.push(Restart {
                task: task_id,
                session: sid,
                source,
                decision,
                context_tokens: ctx,
                wound_down,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(min: i64) -> Timestamp {
        "2026-12-17T00:00:00Z".parse::<Timestamp>().unwrap() + jiff::SignedDuration::from_mins(min)
    }

    #[test]
    fn step_is_past_the_resplit_threshold() {
        assert!(STALL_STEP_MINUTES * STALL_REPLAN_AT as u32 > STALL_MINUTES);
    }

    #[test]
    fn stall_asks_once_after_three_quiet_steps() {
        let mut tracks = BTreeMap::new();
        let marks = BTreeMap::from([("a".to_owned(), 5)]);
        let step = i64::from(STALL_STEP_MINUTES);
        assert!(step_stalls(&mut tracks, &["a"], &marks, at(0)).is_empty());
        // Between steps nothing happens.
        assert!(step_stalls(&mut tracks, &["a"], &marks, at(step - 1)).is_empty());
        assert!(step_stalls(&mut tracks, &["a"], &marks, at(step)).is_empty());
        assert!(step_stalls(&mut tracks, &["a"], &marks, at(2 * step)).is_empty());
        let out = step_stalls(&mut tracks, &["a"], &marks, at(3 * step));
        assert_eq!(
            out,
            [Trigger::Stalled {
                task: "a".into(),
                minutes: (3 * step) as u32
            }]
        );
        // Once per stall.
        assert!(step_stalls(&mut tracks, &["a"], &marks, at(4 * step)).is_empty());
        // A task that stops running loses its counter.
        step_stalls(&mut tracks, &[], &marks, at(5 * step));
        assert!(tracks.is_empty());
    }

    #[test]
    fn progress_holds_the_counter_down() {
        let mut tracks = BTreeMap::new();
        let step = i64::from(STALL_STEP_MINUTES);
        for i in 0..10 {
            let marks = BTreeMap::from([("a".to_owned(), i)]);
            assert!(step_stalls(&mut tracks, &["a"], &marks, at(i * step)).is_empty());
        }
        assert_eq!(tracks["a"].score, 0);
    }

    #[test]
    fn autonomy_parses_and_defaults_to_manual() {
        assert_eq!(parse_autonomy("bounded"), Ok(Autonomy::Bounded));
        assert_eq!(parse_autonomy(" manual "), Ok(Autonomy::Manual));
        assert!(parse_autonomy("auto").is_err());
        assert_eq!(Autonomy::default(), Autonomy::Manual);
    }
}
