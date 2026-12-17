//! `board replay`: a past board's stored events, tasks and durations run through the simulator
//! twice, under the recorded policy and under a variant, for a side-by-side comparison. Read only.
//!
//! Each task becomes one [`TASK_EVENT`] ahead of the stored events: its key, its dependency ids
//! and which of those edges are compile-only. An edge is compile-only when the dependent consumes
//! at least one signature the dependency produces and every such signature needs only to
//! compile (`interfaces.needs`, `compile` when absent).

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::plan::{Needs, PlannedTask};
use thrust_core::sim::replay::{
    BoardEvent, DropEdges, GateMode, RecordedForecast, ReplayPolicy, ReplayReport, TASK_EVENT,
    replay,
};

use super::{BoardError, Code, Result, Service, Task};

/// Both runs of one board.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardReplay {
    pub board_id: String,
    /// The recorded makespan (minutes); `None` when nothing ran.
    pub measured_min: Option<f64>,
    /// The plan-time forecast, when the board recorded one.
    pub forecast: Option<RecordedForecast>,
    pub recorded: Run,
    pub variant: Run,
}

/// One replay: its policy and what it found.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub policy: ReplayPolicy,
    pub report: ReplayReport,
}

/// Parses `--policy`: comma-separated `workers=N`, `fix-limit=N`, `drop=none|compile|all`,
/// `gate=serial|batch|tiered`, or the shorthands `drop-compile`, `drop-all`, `batch`, `tiered`.
pub fn parse_policy(spec: &str) -> Result<ReplayPolicy> {
    let mut p = ReplayPolicy::default();
    let bad = |what: &str| {
        BoardError::new(
            Code::Invalid,
            format!(
                "bad --policy part {what:?}: use workers=N, fix-limit=N, drop=none|compile|all, gate=serial|batch|tiered"
            ),
        )
    };
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        match (k.trim(), v.trim()) {
            ("workers", n) => p.workers = n.parse().map_err(|_| bad(part))?,
            ("fix-limit", n) => p.fix_limit = n.parse().map_err(|_| bad(part))?,
            ("drop", "none") => p.drop_edges = DropEdges::None,
            ("drop", "compile") | ("drop-compile", "") => p.drop_edges = DropEdges::CompileOnly,
            ("drop", "all") | ("drop-all", "") => p.drop_edges = DropEdges::All,
            ("gate", "serial") => p.gate = GateMode::Serial,
            ("gate", "batch") | ("batch", "") => p.gate = GateMode::Batch,
            ("gate", "tiered") | ("tiered", "") => p.gate = GateMode::Tiered,
            _ => return Err(bad(part)),
        }
    }
    Ok(p)
}

/// The dependency ids of `t` whose edge is compile-only.
fn compile_only(t: &Task, tasks: &[Task]) -> Vec<String> {
    let needs: Vec<(String, Needs)> = t
        .plan
        .as_ref()
        .map(PlannedTask::consume_needs)
        .unwrap_or_default();
    if needs.is_empty() {
        return Vec::new();
    }
    t.depends_on
        .iter()
        .filter(|dep| {
            let Some(p) = tasks.iter().find(|x| &x.id == *dep) else {
                return false;
            };
            let produced: BTreeSet<String> = p
                .plan
                .as_ref()
                .map(|p| p.interfaces().1.into_iter().collect())
                .unwrap_or_default();
            let used: Vec<Needs> = needs
                .iter()
                .filter(|(sig, _)| produced.contains(sig))
                .map(|(_, n)| *n)
                .collect();
            !used.is_empty() && used.iter().all(|n| *n == Needs::Compile)
        })
        .cloned()
        .collect()
}

impl Service<'_> {
    /// Replays `board_id` under the recorded policy and under `variant`.
    pub fn replay(&self, board_id: &str, variant: &ReplayPolicy) -> Result<BoardReplay> {
        let view = self.show(board_id)?;
        let stored: Vec<BoardEvent> = self.read(|c| {
            let mut st = c.prepare(
                "SELECT seq, at, type, task_id, data_json FROM events WHERE board_id = ?1
                 ORDER BY seq",
            )?;
            let rows = st.query_map([board_id], |r| {
                Ok(BoardEvent {
                    seq: r.get(0)?,
                    at: r.get(1)?,
                    kind: r.get(2)?,
                    task_id: r.get(3)?,
                    data: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
                })
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })?;
        let mut events: Vec<BoardEvent> = view
            .tasks
            .iter()
            .map(|t| BoardEvent {
                seq: 0,
                at: t.created_at.clone(),
                kind: TASK_EVENT.to_owned(),
                task_id: Some(t.id.clone()),
                data: json!({
                    "key": t.key,
                    "deps": t.depends_on,
                    "compileOnly": compile_only(t, &view.tasks),
                }),
            })
            .collect();
        events.extend(stored);
        let base = ReplayPolicy::default();
        let recorded = replay(&events, &base);
        let other = replay(&events, variant);
        Ok(BoardReplay {
            board_id: view.board.id,
            measured_min: (recorded.recorded_makespan_min > 0.0)
                .then_some(recorded.recorded_makespan_min),
            forecast: recorded.forecast,
            recorded: Run {
                policy: base,
                report: recorded,
            },
            variant: Run {
                policy: variant.clone(),
                report: other,
            },
        })
    }
}
