//! `thrust plan route`: the route (single, board or skeleton), P50/P80 per worker count, the
//! critical path, speedup, reasons and optimizer suggestions (spec 3 and 4).
//!
//! Contract stub: filled by task `plan-cli`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_route(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan route (task plan-cli)"))
    }
}
