//! Scope requests (`thrust task scope-request`, the `scope_request` MCP tool) and a sibling's
//! diff (`sibling_diff`): a worker asks to write a path outside its scope, routed by
//! `thrust_core::scoperoute`, and reads what the task that owns a path has changed so far.
//!
//! Contract: the signatures are final; both are stubs until the scope-request task fills them in.

use serde_json::Value;

use super::{BoardError, Code, Result, Service};

fn not_yet(what: &str) -> BoardError {
    BoardError::new(Code::Unavailable, format!("{what} is not implemented yet"))
}

/// Asks for `path` on `task_id`'s behalf: `kind` is `mechanical`, `additive`, `modifying` or
/// `breaking`, and `why` is the worker's reason. Returns where the request went.
pub fn scope_request(
    svc: &Service<'_>,
    task_id: &str,
    path: &str,
    kind: &str,
    why: &str,
) -> Result<Value> {
    let _ = (svc, task_id, path, kind, why);
    Err(not_yet("task scope-request"))
}

/// The diff of the running sibling tasks of `task_id`, limited to `path` when given.
pub fn sibling_diff(svc: &Service<'_>, task_id: &str, path: Option<&str>) -> Result<Value> {
    let _ = (svc, task_id, path);
    Err(not_yet("task sibling-diff"))
}
