//! `thrust plan repair`: mechanical fixes (spec 4), then the repaired plan's `check_plan` result;
//! `--write` rewrites the file.
//!
//! Contract stub: filled by task `plan-cli`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_repair(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan repair (task plan-cli)"))
    }
}
