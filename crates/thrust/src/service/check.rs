//! `thrust check` and the `run_check` / `check_output` MCP tools: a worker runs one of the repo's
//! commands (`.thrust/commands.json`) in its worktree and reads a digest; the full output stays
//! behind a handle, paged on request.
//!
//! Contract: the signatures are final; both are stubs until the check task fills them in.

use serde_json::Value;

use super::{BoardError, Code, Result, Service};

fn not_yet(what: &str) -> BoardError {
    BoardError::new(Code::Unavailable, format!("{what} is not implemented yet"))
}

/// Runs the `kind` command (`test`, `build` or `lint`) for `task_id`, narrowed by `filter` when
/// given. Returns the digest and the handle of the full output.
pub fn run_check(
    svc: &Service<'_>,
    task_id: &str,
    kind: &str,
    filter: Option<&str>,
) -> Result<Value> {
    let _ = (svc, task_id, kind, filter);
    Err(not_yet("thrust check"))
}

/// The output behind `handle`: one failure (1-based) or one page of it.
pub fn check_output(
    svc: &Service<'_>,
    handle: &str,
    failure: Option<usize>,
    page: Option<usize>,
) -> Result<Value> {
    let _ = (svc, handle, failure, page);
    Err(not_yet("thrust check output"))
}
