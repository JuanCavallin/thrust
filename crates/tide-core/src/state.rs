//! Task and board lifecycles (spec §10). Ported from `board-core/src/stateMachine.ts` and the
//! lite board's `BOARD_TRANSITIONS`.
//!
//! ```text
//! pending -> ready -> queued -> running -> review -> done
//!               \________\_________\________\-> blocked / failed / cancelled
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Pending,
    Ready,
    Queued,
    Running,
    Review,
    Done,
    Blocked,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub const ALL: [TaskStatus; 9] = [
        TaskStatus::Pending,
        TaskStatus::Ready,
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Review,
        TaskStatus::Done,
        TaskStatus::Blocked,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Ready => "ready",
            TaskStatus::Queued => "queued",
            TaskStatus::Running => "running",
            TaskStatus::Review => "review",
            TaskStatus::Done => "done",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<TaskStatus> {
        TaskStatus::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The task transition table, exactly `TASK_TRANSITIONS` in `stateMachine.ts`.
pub fn can_transition(from: TaskStatus, to: TaskStatus) -> bool {
    use TaskStatus::*;
    let allowed: &[TaskStatus] = match from {
        // Awaiting review, "Run ready tasks" or its deps.
        Pending => &[Ready, Blocked, Failed, Cancelled],
        // Back to pending when the plan is edited.
        Ready => &[Queued, Running, Pending, Blocked, Cancelled],
        // Dispatched, waiting for admission.
        Queued => &[Running, Ready, Blocked, Failed, Cancelled],
        // Running -> queued: interrupted and put back without counting an attempt.
        Running => &[Review, Blocked, Failed, Queued, Cancelled],
        // In the merge queue; a conflict or red tests send it back to running.
        Review => &[Done, Running, Blocked, Failed, Cancelled],
        Done => &[],
        // Needs a person; resume re-readies it, a re-gate merges its kept branch.
        Blocked => &[Ready, Pending, Review, Failed, Cancelled],
        // A retry re-readies it; a re-gate merges a failed task's kept branch.
        Failed => &[Ready, Review],
        Cancelled => &[Ready],
    };
    allowed.contains(&to)
}

/// `blocked` and `failed` need a reason; leaving them clears it.
pub fn needs_reason(to: TaskStatus) -> bool {
    matches!(to, TaskStatus::Blocked | TaskStatus::Failed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoardStatus {
    Draft,
    Running,
    Paused,
    Done,
    Cancelled,
}

impl BoardStatus {
    pub const ALL: [BoardStatus; 5] = [
        BoardStatus::Draft,
        BoardStatus::Running,
        BoardStatus::Paused,
        BoardStatus::Done,
        BoardStatus::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BoardStatus::Draft => "draft",
            BoardStatus::Running => "running",
            BoardStatus::Paused => "paused",
            BoardStatus::Done => "done",
            BoardStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<BoardStatus> {
        BoardStatus::ALL.into_iter().find(|b| b.as_str() == s)
    }

    /// Draft, running and paused boards can still be edited and worked.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            BoardStatus::Draft | BoardStatus::Running | BoardStatus::Paused
        )
    }
}

impl std::fmt::Display for BoardStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The lite board's `BOARD_TRANSITIONS`.
pub fn board_can_transition(from: BoardStatus, to: BoardStatus) -> bool {
    use BoardStatus::*;
    let allowed: &[BoardStatus] = match from {
        Draft => &[Running, Cancelled],
        Running => &[Paused, Done, Cancelled],
        Paused => &[Running, Cancelled],
        Done | Cancelled => &[],
    };
    allowed.contains(&to)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Copied from `stateMachine.ts:20-38`.
    const TS_TABLE: [(&str, &[&str]); 9] = [
        ("pending", &["ready", "blocked", "failed", "cancelled"]),
        (
            "ready",
            &["queued", "running", "pending", "blocked", "cancelled"],
        ),
        (
            "queued",
            &["running", "ready", "blocked", "failed", "cancelled"],
        ),
        (
            "running",
            &["review", "blocked", "failed", "queued", "cancelled"],
        ),
        (
            "review",
            &["done", "running", "blocked", "failed", "cancelled"],
        ),
        ("done", &[]),
        (
            "blocked",
            &["ready", "pending", "review", "failed", "cancelled"],
        ),
        ("failed", &["ready", "review"]),
        ("cancelled", &["ready"]),
    ];

    #[test]
    fn transition_table_exhaustive() {
        let mut pairs = 0;
        for from in TaskStatus::ALL {
            let allowed = TS_TABLE
                .iter()
                .find(|(f, _)| *f == from.as_str())
                .unwrap()
                .1;
            for to in TaskStatus::ALL {
                pairs += 1;
                assert_eq!(
                    can_transition(from, to),
                    allowed.contains(&to.as_str()),
                    "{from} -> {to}"
                );
            }
        }
        assert_eq!(pairs, 81);
    }

    #[test]
    fn reasons_and_serde() {
        for s in TaskStatus::ALL {
            assert_eq!(
                needs_reason(s),
                matches!(s, TaskStatus::Blocked | TaskStatus::Failed)
            );
            assert_eq!(serde_json::to_string(&s).unwrap(), format!("\"{s}\""));
            assert_eq!(TaskStatus::parse(s.as_str()), Some(s));
        }
        assert_eq!(
            serde_json::from_str::<TaskStatus>("\"review\"").unwrap(),
            TaskStatus::Review
        );
        assert_eq!(TaskStatus::parse("Ready"), None);
    }

    #[test]
    fn board_table_exhaustive() {
        const TS_BOARD: [(&str, &[&str]); 5] = [
            ("draft", &["running", "cancelled"]),
            ("running", &["paused", "done", "cancelled"]),
            ("paused", &["running", "cancelled"]),
            ("done", &[]),
            ("cancelled", &[]),
        ];
        for from in BoardStatus::ALL {
            let allowed = TS_BOARD
                .iter()
                .find(|(f, _)| *f == from.as_str())
                .unwrap()
                .1;
            for to in BoardStatus::ALL {
                assert_eq!(
                    board_can_transition(from, to),
                    allowed.contains(&to.as_str()),
                    "{from} -> {to}"
                );
            }
            assert_eq!(serde_json::to_string(&from).unwrap(), format!("\"{from}\""));
        }
    }
}
