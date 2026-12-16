//! `thrust plan apply`: picks add, replan, child board or new board for a plan (spec 7); prints
//! the choice and commands, and runs them with `--yes`.
//!
//! Contract stub: filled by task `prompt-apply`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_apply(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan apply (task prompt-apply)"))
    }
}
