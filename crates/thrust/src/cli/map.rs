//! `thrust map arch`: the cached architecture map of the repo (spec 2); `--write` writes
//! `.thrust/architecture.md`.
//!
//! Contract stub: filled by task `archmap-service`.

use crate::cli::*;

impl Cx {
    pub(super) fn map_arch(&self, e: &Emit) -> Out {
        let _ = e;
        Err(usage("NOT_IMPLEMENTED: map arch (task archmap-service)"))
    }
}
