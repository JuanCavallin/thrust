//! A worker's handoff: what the next attempt (or a person) needs when a session stops before its
//! task is done, rendered as a bounded text block. Pure.
//!
//! Contract: the type is final; [`render`] is a stub until the handoff task fills it in.

use serde::{Deserialize, Serialize};

/// What a stopped attempt leaves behind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Handoff {
    /// The task's status when the session stopped.
    pub status: String,
    /// Why it stopped (turn cap, timeout, a block, the session's own words).
    pub stopped_because: String,
    /// The attempt this handoff closes, from 1.
    pub attempt: u32,
    /// Repo paths changed in the worktree.
    pub changed: Vec<String>,
    /// `git diff --stat` of the change.
    pub diff_stat: String,
    /// The most telling hunks of the diff.
    pub hunks: String,
    /// Commands run and their exit codes, in order.
    pub commands: Vec<(String, i32)>,
    /// The last test tally (`12 passed, 1 failed`), when tests ran.
    pub tally: Option<String>,
    /// Failing test ids.
    pub failing: Vec<String>,
    /// Choices made that the next attempt should keep.
    pub decisions: Vec<String>,
    /// Questions left open.
    pub open: Vec<String>,
    /// Where to look first (`path:line`).
    pub pointers: Vec<String>,
    /// Free text from the session.
    pub notes: Option<String>,
}

/// The handoff as text of at most `max_chars` characters.
pub fn render(h: &Handoff, max_chars: usize) -> Result<String, String> {
    let _ = (h, max_chars);
    Err("handoff::render is not implemented yet".to_owned())
}
