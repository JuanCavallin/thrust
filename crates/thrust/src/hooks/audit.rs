//! The audit around a contained call ([`crate::gate::Decision::Contained`]): a snapshot of the
//! worktree before the call, a comparison after it (and once more when the session stops), so a
//! command the gate could not read is judged by what it actually wrote.
//!
//! Contract: the signatures are final; until the audit task fills them in, they record nothing
//! and find nothing.

use std::path::Path;

use serde_json::Value;

use crate::gate::GateCtx;
use crate::service::Service;

/// Before a contained call: records what the worktree holds. `Err` keeps the call from running.
pub(super) fn before(
    svc: &Service<'_>,
    session: &str,
    input: &Value,
    ctx: &GateCtx,
) -> Result<(), String> {
    let _ = (svc, session, input, ctx);
    Ok(())
}

/// After a tool call: what a contained call wrote outside its task's scope, as context for the
/// model, or `None`.
pub(super) fn after(
    svc: &Service<'_>,
    session: &str,
    input: &Value,
) -> Result<Option<String>, String> {
    let _ = (svc, session, input);
    Ok(None)
}

/// When the session stops in `cwd`: why it may not stop yet (an unreviewed write outside the
/// scope), or `None`.
pub(super) fn at_stop(
    svc: &Service<'_>,
    session: &str,
    cwd: &Path,
) -> Result<Option<String>, String> {
    let _ = (svc, session, cwd);
    Ok(None)
}
