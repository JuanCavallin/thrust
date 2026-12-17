//! The gate's tiers: which commands a worker may run without the gate reading them, because the
//! repo declared them (`.thrust/commands.json`, the board's verify and check argv).
//!
//! Contract: the signature is final; until the tiers task fills it in, nothing is declared, so
//! the gate judges every command as before.

use std::path::Path;

use super::HeldTask;
use crate::service::Service;

/// The declared argv for the held tasks, read for the worktree at `root`. Must stay within the
/// PreToolUse budget: no git, no process.
pub fn declared(svc: &Service<'_>, held: &[HeldTask], root: &Path) -> Vec<Vec<String>> {
    let _ = (svc, held, root);
    Vec::new()
}
