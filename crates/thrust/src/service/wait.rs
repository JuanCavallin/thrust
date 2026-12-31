//! `board wait`: block until something on a board needs the caller. The contract:
//! [`Service::wait_state`] reads the board's events after a cursor (an event `seq`) once and
//! returns a [`WaitState`]; the CLI polls it until it has an outcome or its timeout passes.
//!
//! An event qualifies when it settles something: a task done (or the board done or cancelled)
//! is [`WaitOutcome::Done`], a task failed is [`WaitOutcome::Failure`], and a task blocked
//! without a machine-checkable `--until`, an open decision or a paused board is
//! [`WaitOutcome::NeedsPerson`]. With no qualifying event, a board on which nothing can move on
//! its own still ends the wait, with the outcome of its state.

use serde::Serialize;
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::rusqlite::{self, OptionalExtension};
use thrust_store::{Conn, EventType};

use super::board::Counts;
use super::merge::{ItemState, queue};
use super::{Result, Service};

/// Statuses that mean a task can still move without a person.
const MOVING: [TaskStatus; 4] = [
    TaskStatus::Ready,
    TaskStatus::Queued,
    TaskStatus::Running,
    TaskStatus::Review,
];

/// The changes one result lists; older ones are counted in `omitted`.
pub const MAX_CHANGES: usize = 100;

/// Why a wait ended. Ordered by urgency: when several events qualify, the most urgent wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitOutcome {
    Done,
    Failure,
    NeedsPerson,
    Timeout,
}

impl WaitOutcome {
    /// `board wait`'s exit code: 0 done, 1 failure, 3 needs a person, 4 timeout (2 is usage).
    pub fn exit_code(self) -> i32 {
        match self {
            WaitOutcome::Done => 0,
            WaitOutcome::Failure => 1,
            WaitOutcome::NeedsPerson => 3,
            WaitOutcome::Timeout => 4,
        }
    }
}

/// One event after the cursor that changed a task, the board or asked a question.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitChange {
    pub seq: i64,
    pub at: String,
    /// The event type (`task.status`, `board.status`, `decision.raised`).
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Written by a session: untrusted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The status the task or board moved to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Set when the event qualifies: it ends the wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<WaitOutcome>,
}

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
    /// The highest event seq read: pass it back to wait for what comes next.
    pub cursor: i64,
    /// Why the wait ends; `None` while it goes on.
    pub outcome: Option<WaitOutcome>,
    /// The newest [`MAX_CHANGES`] changes after the cursor, oldest first.
    pub changes: Vec<WaitChange>,
    /// Changes after the cursor left out of `changes`.
    pub omitted: usize,
    /// Pending usage handoffs (`thrust handoff answer <id>`); they make the outcome
    /// [`WaitOutcome::NeedsPerson`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<i64>,
}

/// What an event means for the wait, given its type, the status it moved to, whether the task
/// now waits on a machine-checkable `--until`, and whether it opened a decision.
fn classify(
    kind: &str,
    to: Option<&str>,
    machine_block: bool,
    decision: bool,
) -> Option<WaitOutcome> {
    match (kind, to) {
        ("task.status", Some("done")) => Some(WaitOutcome::Done),
        ("task.status", Some("failed")) => Some(WaitOutcome::Failure),
        ("task.status", Some("blocked")) if !machine_block => Some(WaitOutcome::NeedsPerson),
        ("board.status", Some("done" | "cancelled")) => Some(WaitOutcome::Done),
        ("board.status", Some("paused")) => Some(WaitOutcome::NeedsPerson),
        ("decision.raised", _) if decision => Some(WaitOutcome::NeedsPerson),
        _ => None,
    }
}

/// The outcome of a board on which nothing moves on its own.
fn settled_outcome(status: BoardStatus, counts: &Counts) -> WaitOutcome {
    match status {
        BoardStatus::Done | BoardStatus::Cancelled => WaitOutcome::Done,
        BoardStatus::Draft | BoardStatus::Paused => WaitOutcome::NeedsPerson,
        BoardStatus::Running => {
            let total: usize = counts.0.iter().sum();
            let finished = counts.get(TaskStatus::Done) + counts.get(TaskStatus::Cancelled);
            if finished == total {
                WaitOutcome::Done
            } else if counts.get(TaskStatus::Failed) > 0 {
                WaitOutcome::Failure
            } else {
                WaitOutcome::NeedsPerson
            }
        }
    }
}

fn unblock_when(c: &Conn, task_id: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT unblock_when FROM tasks WHERE id = ?1",
        [task_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten())
}

/// The board's events after `after` that the wait reports, oldest first.
fn changes_after(c: &Conn, board_id: &str, after: i64) -> Result<Vec<WaitChange>> {
    let sql = format!(
        "SELECT e.seq, e.at, e.type, e.task_id, e.data_json, t.key, t.title
         FROM events e LEFT JOIN tasks t ON t.id = e.task_id
         WHERE e.board_id = ?1 AND e.seq > ?2 AND e.type IN ('{}', '{}', '{}')
         ORDER BY e.seq",
        EventType::TaskStatus,
        EventType::BoardStatus,
        EventType::DecisionRaised,
    );
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params![board_id, after], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (seq, at, kind, task_id, data, key, title) = row?;
        let data: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
        let to = data.get("to").and_then(|v| v.as_str()).map(str::to_owned);
        let machine_block = match (&task_id, to.as_deref()) {
            (Some(id), Some("blocked")) => unblock_when(c, id)?.is_some(),
            _ => false,
        };
        // A decision with an id is open for a person; one without was decided by default.
        let decision = data.get("decisionId").is_some_and(|v| v.is_string());
        let outcome = classify(&kind, to.as_deref(), machine_block, decision);
        out.push(WaitChange {
            seq,
            at,
            kind,
            task_id,
            key,
            title,
            status: to,
            outcome,
        });
    }
    Ok(out)
}

/// Whether a task can still move without a person: a moving status, a `--until` block the
/// machine will release, and not a review whose merge waits for an approval or is held.
fn can_move(c: &Conn, t: &super::Task) -> Result<bool> {
    if t.status == TaskStatus::Blocked {
        return Ok(unblock_when(c, &t.id)?.is_some());
    }
    if !MOVING.contains(&t.status) {
        return Ok(false);
    }
    if t.status == TaskStatus::Review {
        let state = queue::latest_for_task(c, &t.id)?.map(|i| i.state);
        let waits = matches!(state, Some(ItemState::Held | ItemState::AwaitingApproval));
        return Ok(!waits);
    }
    Ok(true)
}

impl Service<'_> {
    /// The board's newest event seq (0 when it has none): the cursor of a wait that starts now.
    pub fn wait_head(&self, board_id: &str) -> Result<i64> {
        self.read(|c| {
            super::must_board(c, board_id)?;
            Ok(c.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM events WHERE board_id = ?1",
                [board_id],
                |r| r.get(0),
            )?)
        })
    }

    /// One read of the board for a wait from cursor `after`.
    pub fn wait_state(&self, board_id: &str, after: i64) -> Result<WaitState> {
        self.read(|c| {
            let v = self.view(c, board_id)?;
            let mut moving = Vec::new();
            for t in &v.tasks {
                if can_move(c, t)? {
                    moving.push(t.id.clone());
                }
            }
            let head: i64 = c.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM events WHERE board_id = ?1",
                [board_id],
                |r| r.get(0),
            )?;
            let mut changes = changes_after(c, board_id, after)?;
            // An unattended board with nothing to do is waiting for its planner, not finished.
            let planned = v.board.status == BoardStatus::Running
                && !super::unattended::goals::closes_itself(c, board_id)?;
            let run_open: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE board_id = ?1 AND ended_at IS NULL)",
                [board_id],
                |r| r.get(0),
            )?;
            let settled = v.board.status != BoardStatus::Running
                || (moving.is_empty() && !(planned && run_open));
            let mut outcome = changes.iter().filter_map(|ch| ch.outcome).max();
            if outcome.is_none() && settled {
                outcome = Some(match settled_outcome(v.board.status, &v.counts) {
                    WaitOutcome::Done if planned => WaitOutcome::NeedsPerson,
                    o => o,
                });
            }
            // A usage handoff only the person can answer holds its CLI's tasks until they do.
            let handoffs: Vec<i64> = c
                .prepare(
                    "SELECT id FROM usage_pauses WHERE board_id = ?1 AND decision = 'pending'
                     AND until_at > ?2 ORDER BY id",
                )?
                .query_map(
                    rusqlite::params![board_id, crate::clock::iso(crate::clock::Clock::now())],
                    |r| r.get(0),
                )?
                .collect::<std::result::Result<_, _>>()?;
            if !handoffs.is_empty() {
                outcome = outcome.max(Some(WaitOutcome::NeedsPerson));
            }
            let omitted = changes.len().saturating_sub(MAX_CHANGES);
            changes.drain(..omitted);
            Ok(WaitState {
                board_id: v.board.id,
                status: v.board.status,
                settled,
                counts: v.counts,
                moving,
                cursor: head.max(after),
                outcome,
                changes,
                omitted,
                handoffs,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_urgency() {
        use WaitOutcome::*;
        let all = [Done, Failure, NeedsPerson, Timeout];
        let codes: Vec<i32> = all.iter().map(|o| o.exit_code()).collect();
        assert_eq!(codes, [0, 1, 3, 4]);
        assert!(NeedsPerson > Failure && Failure > Done);
    }

    /// A task moving to `to`, with no `--until` and no decision.
    fn task(to: &str) -> Option<WaitOutcome> {
        classify("task.status", Some(to), false, false)
    }

    fn board(to: &str) -> Option<WaitOutcome> {
        classify("board.status", Some(to), false, false)
    }

    #[test]
    fn qualifying_events() {
        use WaitOutcome::*;
        assert_eq!(task("done"), Some(Done));
        assert_eq!(task("failed"), Some(Failure));
        assert_eq!(task("blocked"), Some(NeedsPerson));
        for to in ["running", "review", "ready", "cancelled"] {
            assert_eq!(task(to), None, "{to}");
        }
        // A `--until` block comes back on its own.
        let c = classify;
        assert_eq!(c("task.status", Some("blocked"), true, false), None);
        assert_eq!(board("done"), Some(Done));
        assert_eq!(board("cancelled"), Some(Done));
        assert_eq!(board("paused"), Some(NeedsPerson));
        assert_eq!(board("running"), None);
        assert_eq!(c("decision.raised", None, false, true), Some(NeedsPerson));
        // Decided by default: nobody is asked.
        assert_eq!(c("decision.raised", None, false, false), None);
    }

    #[test]
    fn a_settled_board_ends_with_its_state() {
        use BoardStatus::{Cancelled, Paused, Running};
        use WaitOutcome::*;
        let mut counts = Counts::default();
        counts.0[5] = 2; // done
        assert_eq!(settled_outcome(Running, &counts), Done);
        counts.0[7] = 1; // failed
        assert_eq!(settled_outcome(Running, &counts), Failure);
        counts.0[6] = 1; // blocked
        assert_eq!(settled_outcome(Running, &counts), Failure);
        counts.0[7] = 0;
        assert_eq!(settled_outcome(Running, &counts), NeedsPerson);
        assert_eq!(settled_outcome(Paused, &counts), NeedsPerson);
        assert_eq!(settled_outcome(Cancelled, &counts), Done);
    }
}
