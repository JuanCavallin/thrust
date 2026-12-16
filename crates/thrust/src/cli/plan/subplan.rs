//! `thrust plan subplan`: the holder of a deferred task submits its children; the sub-plan gate
//! decides, and a pass creates the child board and blocks the parent until it settles (spec 6).
//!
//! Contract stub: filled by task `nesting`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_subplan(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan subplan (task nesting)"))
    }
}
