//! Learned gate rules (`gate_rules`, schema v11): a command's shape, the key a rule is kept
//! under, and its verdict for a repo.
//!
//! Contract: the signature is final; [`shape`] is a stub until the rules task fills it in.

use std::path::Path;

use thrust_core::scope::Scope;

/// The shape of `argv` for a task with `scope` in the worktree at `root`: the program and its
/// flags with paths and free values abstracted, so one rule covers the same command on other
/// files in scope.
pub fn shape(argv: &[String], scope: &Scope, root: &Path) -> Result<String, String> {
    let _ = (argv, scope, root);
    Err("gate::rules::shape is not implemented yet".to_owned())
}
