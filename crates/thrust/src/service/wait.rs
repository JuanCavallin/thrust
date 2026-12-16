//! `board wait`: block until a board settles. The contract: [`Service::wait_state`] reads one
//! [`WaitState`]; the CLI polls it until `settled` or its timeout.

use serde::Serialize;
use thrust_core::state::{BoardStatus, TaskStatus};

use super::board::Counts;
use super::{Result, Service};

/// Statuses that mean a task can still move without a person.
const MOVING: [TaskStatus; 4] = [
    TaskStatus::Ready,
    TaskStatus::Queued,
    TaskStatus::Running,
    TaskStatus::Review,
];

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitState {
    pub board_id: String,
    pub status: BoardStatus,
    /// The board is not running, or none of its tasks can move on its own.
    pub settled: bool,
    pub counts: Counts,
    /// The tasks still moving, by id.
    pub moving: Vec<String>,
}

impl Service<'_> {
    pub fn wait_state(&self, board_id: &str) -> Result<WaitState> {
        self.read(|c| {
            let v = self.view(c, board_id)?;
            let moving: Vec<String> = v
                .tasks
                .iter()
                .filter(|t| MOVING.contains(&t.status))
                .map(|t| t.id.clone())
                .collect();
            Ok(WaitState {
                board_id: v.board.id,
                status: v.board.status,
                settled: v.board.status != BoardStatus::Running || moving.is_empty(),
                counts: v.counts,
                moving,
            })
        })
    }
}
