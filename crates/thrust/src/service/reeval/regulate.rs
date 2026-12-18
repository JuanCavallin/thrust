//! The runner's regulation tick (docs/autonomy.md): the stall counter over running tasks, which
//! sends [`Trigger::Stalled`] into the re-evaluation loop, and, on a board set to
//! [`Autonomy::Bounded`], the automatic edits of `plan_auto` through the board edit path, each
//! audited as one `board.autoedit` event.
//!
//! Progress is a task event (a note, evidence, a status change, a claim, ...) written by anyone
//! but the re-evaluation loop itself; the counter steps once per [`STALL_STEP_MINUTES`] per
//! running task. Its state lives in `meta`, so a restarted runner keeps counting.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thrust_core::edit::{EditOp, Update};
use thrust_core::reeval::autonomy::{AutoEdit, AutoLimits, AutoTask, Autonomy, plan_auto};
use thrust_core::reeval::stall::{STALL_REPLAN_AT, StallState, stall_step};
use thrust_core::reeval::{STALL_MINUTES, Trigger};
use thrust_core::scope::{Scope, overlaps};
use thrust_core::state::TaskStatus;
use thrust_store::{Conn, EventType, Tx, rusqlite, rusqlite::OptionalExtension};

use super::{REEVAL_SESSION, generation, live};
use crate::clock::{Clock, iso, parse_iso};
use crate::service::{Result, Service, list_tasks, must_board};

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
        Autonomy::Bounded => tx.execute(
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
}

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
        self.regulate_tick_at(board_id, Clock::now())
    }

    /// [`Service::regulate_tick`] at a given time (tests move it forward).
    pub fn regulate_tick_at(&self, board_id: &str, now: Timestamp) -> Result<RegulateReport> {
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
            let Some(t) = self.get_task(task)? else {
                continue;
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
            self.tx(|tx| {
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
                )
            })?;
            report.edits.push(e);
        }
        Ok(report)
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
