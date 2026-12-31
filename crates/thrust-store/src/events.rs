//! Event types and the append-only event log.

use std::fmt;
use std::str::FromStr;

use serde_json::Value;

use crate::{Result, StoreError, Tx};

macro_rules! event_types {
    ($($variant:ident => $name:literal,)*) => {
        /// The `events.type` column. Names match the Node plugin's `liteEventTypeSchema`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum EventType {
            $($variant,)*
        }

        impl EventType {
            pub const ALL: &'static [EventType] = &[$(EventType::$variant,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(EventType::$variant => $name,)*
                }
            }
        }

        impl FromStr for EventType {
            type Err = StoreError;
            fn from_str(s: &str) -> Result<Self> {
                match s {
                    $($name => Ok(EventType::$variant),)*
                    _ => Err(StoreError::Invalid(format!("unknown event type: {s}"))),
                }
            }
        }
    };
}

event_types! {
    BoardCreated => "board.created",
    BoardStatus => "board.status",
    BoardEdited => "board.edited",
    TaskStatus => "task.status",
    TaskClaimed => "task.claimed",
    TaskReleased => "task.released",
    TaskNote => "task.note",
    Evidence => "evidence",
    SessionStarted => "session.started",
    SessionEnded => "session.ended",
    AgentStarted => "agent.started",
    AgentStopped => "agent.stopped",
    Message => "message",
    Observed => "observed",
    RemotePushed => "remote.pushed",
    IntentChosen => "intent.chosen",
    MemoryProposed => "memory.proposed",
    MemoryStatus => "memory.status",
    TaskAmended => "task.amended",
    TaskRelated => "task.related",
    RelatedShown => "related.shown",
    ProposalCreated => "proposal.created",
    ProposalAccepted => "proposal.accepted",
    ProposalDismissed => "proposal.dismissed",
    ProposalsShown => "proposals.shown",
    TaskUnblocked => "task.unblocked",
    // The planner (spec 2026-12-15): decisions, sub-plans and the re-evaluation loop.
    DecisionRaised => "decision.raised",
    DecisionAnswered => "decision.answered",
    SubplanRejected => "subplan.rejected",
    ExpansionDegraded => "expansion.degraded",
    ReevalApplied => "reeval.applied",
    ReevalError => "reeval.error",
    // Autonomy and tuning: board edits made without a person, a person overriding one, the
    // plan's forecast, a session restarted in place, and a tuned parameter changing.
    BoardAutoedit => "board.autoedit",
    BoardOverride => "board.override",
    PlanForecast => "plan.forecast",
    RouteAdmission => "route.admission",
    RouteMerge => "route.merge",
    SessionRestart => "session.restart",
    TuneChanged => "tune.changed",
    // The plan scaffold (ADR 0002): landed on the target before start, or failed at a stage.
    ScaffoldLanded => "scaffold.landed",
    ScaffoldFailed => "scaffold.failed",
    // What an unattended board's request asks for.
    GoalAdded => "goal.added",
    GoalStatus => "goal.status",
    // A task the runner of an unattended board could not start.
    TaskStartFailed => "task.start_failed",
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Tx<'_> {
    /// Appends one event and returns its seq: `MAX(seq)+1` for the board. Atomic because a `Tx`
    /// only exists inside `BEGIN IMMEDIATE`, which no other writer can interleave with.
    pub fn append_event(
        &self,
        board_id: &str,
        ev: EventType,
        task_id: Option<&str>,
        session_id: Option<&str>,
        data: Value,
    ) -> Result<i64> {
        let seq: i64 = self.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE board_id = ?1",
            [board_id],
            |r| r.get(0),
        )?;
        self.execute(
            "INSERT INTO events (board_id, seq, at, type, task_id, session_id, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                board_id,
                seq,
                self.now(),
                ev.as_str(),
                task_id,
                session_id,
                data.to_string()
            ],
        )?;
        Ok(seq)
    }

    /// Bumps the global claim counter (`meta.claim_seq`) and returns the new value. Every claim
    /// and takeover takes a fresh token, so a stale holder's token never matches again.
    pub fn next_claim_token(&self) -> Result<i64> {
        let v: String = self.query_row(
            "INSERT INTO meta (key, value) VALUES ('claim_seq', '1')
             ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) + 1 AS TEXT)
             RETURNING value",
            [],
            |r| r.get(0),
        )?;
        v.parse()
            .map_err(|_| StoreError::Invalid(format!("meta claim_seq is not an integer: {v}")))
    }
}
