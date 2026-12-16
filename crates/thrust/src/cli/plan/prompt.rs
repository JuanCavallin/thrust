//! `thrust plan prompt`: the planning brief an agent fills in (spec 7): format rules, required
//! sections, triage, the architecture map, board state, related tasks, memory and intake
//! questions.
//!
//! Contract stub: filled by task `prompt-apply`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn plan_prompt(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: plan prompt (task prompt-apply)"))
    }
}
