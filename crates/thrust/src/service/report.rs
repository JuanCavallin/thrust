//! `board report`: what became of a board's tasks, from `task_outcomes`. The contract: a
//! [`BoardReport`] per board; the first version lists the outcome records and their totals.

use serde::Serialize;
use thrust_core::outcome::{OutcomeRecord, OutcomeTotals, totals};
use thrust_core::state::BoardStatus;

use super::board::Counts;
use super::{Result, Service};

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
}

impl Service<'_> {
    pub fn report(&self, board_id: &str) -> Result<BoardReport> {
        self.read(|c| {
            let v = self.view(c, board_id)?;
            let outcomes = super::outcome::list(c, board_id)?;
            Ok(BoardReport {
                board_id: v.board.id,
                status: v.board.status,
                counts: v.counts,
                totals: totals(&outcomes),
                outcomes,
            })
        })
    }
}
