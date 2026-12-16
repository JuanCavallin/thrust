//! `thrust plan lint`: the planner lints of spec 4 (exit 1 on any error lint), with the cached
//! architecture map for contracts, hot files and churn when there is one.
//!
//! Contract stub: filled by task `plan-cli`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_lint(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan lint (task plan-cli)"))
    }
}
