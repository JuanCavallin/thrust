//! Normalized events consumed by the shared supervisor and activity ledger.
use super::limits::PlanLimit;
use serde_json::Value;
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// `system/init`: the first line of a session.
    Init {
        session_id: Option<String>,
        model: Option<String>,
        api_key_source: Option<String>,
    },
    /// An assistant message's text and tool calls, in order.
    Assistant(Vec<Block>),
    /// Tool results the CLI fed back (a `user` message).
    ToolResults(Vec<ToolResult>),
    /// A rejected `rate_limit_event`.
    PlanLimit(PlanLimit),
    /// The final `result` line.
    Result {
        session_id: Option<String>,
        num_turns: u64,
        text: String,
        outcome: Outcome,
        /// `total_cost_usd`, when the CLI reports it.
        cost_usd: Option<f64>,
        /// The session's token totals from the `result` line's `usage`.
        usage: Option<Usage>,
    },
}

/// Token counts of one message (or of a whole session, on the `result` line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
}

impl Usage {
    /// Prompt-side tokens: fresh input plus both cache kinds.
    pub fn tokens_in(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_creation)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(String),
    ToolUse {
        id: Option<String>,
        name: String,
        input: Value,
    },
    /// The message's `usage`, last in the assistant's blocks and only when the line has one.
    /// The CLI repeats one message id (and its usage) on each of the message's content lines, so
    /// a sum must keep one usage per `id`.
    Usage {
        id: Option<String>,
        usage: Usage,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub id: Option<String>,
    pub is_error: bool,
    /// From a failed Bash result's leading `Exit code N`; a denial has none.
    pub exit_code: Option<i64>,
    pub error_text: Option<String>,
    /// A successful result's last non-empty output line, at most [`SUMMARY_CAP`] chars.
    pub summary: Option<String>,
}

/// How a `result` line ended the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done,
    PlanLimit(PlanLimit),
    Failed { code: FailCode, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailCode {
    /// `result` subtype `error_max_turns`: the turn cap ran out.
    MaxTurns,
    CliError,
}

impl FailCode {
    pub fn as_str(self) -> &'static str {
        match self {
            FailCode::MaxTurns => "MAX_TURNS",
            FailCode::CliError => "CLI_ERROR",
        }
    }
}
