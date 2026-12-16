//! The architecture map service (spec 2026-12-15 planner, section 2): lists and reads the repo's
//! files with git, reads the numstat log, builds the map with `thrust_core::archmap` and caches
//! its JSON in `arch_cache` by repo key and `HEAD^{tree}` (a dirty tree bypasses the cache).
//!
//! Contract stub: filled by task `archmap-service`.

use std::path::Path;

use thrust_core::archmap::ArchMap;

use super::{BoardError, Code, Result, Service};

impl Service<'_> {
    /// The map of the repository at `repo_root`, from the cache unless `refresh`.
    pub fn arch_map(&self, repo_root: &Path, refresh: bool) -> Result<ArchMap> {
        let _ = (repo_root, refresh);
        Err(BoardError::new(
            Code::Unavailable,
            "NOT_IMPLEMENTED: arch_map (task archmap-service)",
        ))
    }
}
