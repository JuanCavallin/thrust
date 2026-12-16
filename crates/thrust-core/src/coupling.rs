//! Git co-change coupling and hotspots (spec 2026-12-15 planner, section 2): parsed from
//! `git log --numstat` text the service reads.
//!
//! Contract stubs: the bodies are filled by task `coupling-core`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One commit: path and lines added + deleted.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub files: Vec<(String, u32)>,
}

/// Parses `git log --numstat --no-renames --format=%x1e` output (record separator per commit).
/// Stub: filled by `coupling-core`.
pub fn parse_numstat_log(text: &str) -> Vec<Commit> {
    let _ = text;
    Vec::new()
}

/// Two files that change together.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Coupling {
    pub a: String,
    pub b: String,
    pub shared: u32,
    pub degree: u32,
}

/// Revisions and churn per file, and the coupled pairs.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct ChurnStats {
    pub revisions: BTreeMap<String, u32>,
    pub churn: BTreeMap<String, u32>,
    pub pairs: Vec<Coupling>,
}

/// Commits touching more than `max_files_per_commit` files are skipped (bulk changes); pairs
/// below `min_shared` shared revisions are dropped. degree = shared * 100 / mean(revs a, revs b).
/// Stub: filled by `coupling-core`.
pub fn analyze(commits: &[Commit], min_shared: u32, max_files_per_commit: usize) -> ChurnStats {
    let _ = (commits, min_shared, max_files_per_commit);
    ChurnStats::default()
}

/// A file that changes often and is complex.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hotspot {
    pub path: String,
    pub revisions: u32,
    pub complexity: u32,
    pub score: u64,
}

/// The `top` files by revisions x complexity. Stub: filled by `coupling-core`.
pub fn hotspots(
    stats: &ChurnStats,
    complexity: &BTreeMap<String, u32>,
    top: usize,
) -> Vec<Hotspot> {
    let _ = (stats, complexity, top);
    Vec::new()
}

/// Highest coupling degree between any file matched by scope `a` and any matched by `b`
/// (globs as in `crate::glob`), 0 when none. Stub: filled by `coupling-core`.
pub fn scope_coupling(a: &[String], b: &[String], stats: &ChurnStats) -> u32 {
    let _ = (a, b, stats);
    0
}
