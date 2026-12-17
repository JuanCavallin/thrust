//! Per-test timings from the merge gate: after each gate step the runner hands its output here,
//! and the tests it can read land in `test_results` (schema v11) for flake and slow-test
//! reports.
//!
//! Contract: the signature is final; until the timings task fills it in, nothing is recorded.

use super::{Result, Service};

/// Records the tests in one gate step's `output` for `merge_item`. Recording is advisory: the
/// gate never fails because of it.
pub fn record_gate_output(
    svc: &Service<'_>,
    merge_item: &str,
    step: &str,
    output: &str,
    duration_ms: u64,
    exit: i32,
) -> Result<()> {
    let _ = (svc, merge_item, step, output, duration_ms, exit);
    Ok(())
}
