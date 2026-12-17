//! Observations for a worker's prompt: what the board learned about a task's earlier attempts
//! (gate runs, failing tests, checkpoints) as one bounded block.
//!
//! Contract: the signature is final; until the observations task fills it in, the block is
//! empty.

use super::{Result, Service};

/// The observations block for `task_id`, at most `cap` characters; `""` when there is nothing.
pub fn block(svc: &Service<'_>, task_id: &str, cap: usize) -> Result<String> {
    let _ = (svc, task_id, cap);
    Ok(String::new())
}
