//! Test output digests: a test runner's output reduced to its tally, the failing tests and a
//! bounded excerpt, for a worker's context and the merge gate's record. Pure.
//!
//! Contract: the type is final; [`digest`] is a stub until the digest task fills it in.

use serde::{Deserialize, Serialize};

/// A test run in brief.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TestDigest {
    pub passed: u32,
    pub failed: u32,
    pub ignored: u32,
    /// Failing test ids, in output order.
    pub failing: Vec<String>,
    /// The excerpt: the tally and each failure's message, within the caller's limit.
    pub text: String,
}

/// The digest of a test runner's `output`, its text at most `max_chars` characters.
pub fn digest(output: &str, max_chars: usize) -> Result<TestDigest, String> {
    let _ = (output, max_chars);
    Err("digest::digest is not implemented yet".to_owned())
}
