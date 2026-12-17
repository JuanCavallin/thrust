//! Replay of a board's recorded events under a different policy. Pure.
//!
//! Contract: the types are final; [`replay`] is a stub until the replay task fills it in.

use serde::{Deserialize, Serialize};

/// One recorded board event: its type name, when, the task it concerns and its data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardEvent {
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub data: serde_json::Value,
}

/// The policy a replay runs the events under.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPolicy {
    /// Worker cap; 0 keeps the recorded one.
    pub workers: u32,
    /// Fix attempts allowed per task.
    pub fix_limit: u32,
}

/// What a replay found.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayReport {
    pub events: usize,
    pub landed: usize,
    pub failed: usize,
    pub makespan_min: f64,
}

/// Replays `events` under `policy`.
pub fn replay(_events: &[BoardEvent], _policy: &ReplayPolicy) -> ReplayReport {
    ReplayReport::default()
}
