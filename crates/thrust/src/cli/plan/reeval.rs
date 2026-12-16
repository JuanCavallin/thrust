//! `thrust plan reeval`: builds the board snapshot, runs the re-evaluation policy and prints its
//! actions; `--apply` (planner) records and applies them (spec 6).
//!
//! Contract stub: filled by task `reeval-service`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_reeval(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan reeval (task reeval-service)"))
    }
}
