//! `thrust decision raise|answer|ls` (spec 2026-12-15 planner, section 5): open choices classified
//! by code as ask, flag or default; workers never block on a two-way door.
//!
//! Contract stubs: filled by task `decisions`.

use crate::cli::*;

impl Cx {
    /// `decision raise --task <id> --question <q> --option <a>...`.
    pub(super) fn decision_raise(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: decision raise (task decisions)"))
    }

    /// `decision answer <id> <choice> [--why <t>]` (planner only).
    pub(super) fn decision_answer(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: decision answer (task decisions)"))
    }

    /// `decision ls [--board <id>] [--status open|answered|all]`.
    pub(super) fn decision_ls(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: decision ls (task decisions)"))
    }
}
