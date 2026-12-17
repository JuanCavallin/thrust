//! Output trimming for PostToolUse and PostToolUseFailure: a long tool output (a test run, a
//! build log) shortened to what the model needs before it enters the context.
//!
//! Contract: the signature is final; until the trimming task fills it in, nothing is trimmed.

use serde_json::Value;

/// The fields to merge into this hook's `hookSpecificOutput` (the shortened output), or `None`
/// to leave the tool's output as it is. `input` is the hook's whole stdin object.
pub(super) fn trimmed(input: &Value) -> Option<Value> {
    let _ = input;
    None
}
