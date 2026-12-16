//! The architecture map (spec 2026-12-15 planner, section 2): per-file facts from line scanning,
//! manifests, PageRank over the import graph, modules, contracts, hotspots and coupling, rendered
//! as markdown for the planning brief. Pure: the service lists and reads the files.
//!
//! Contract stubs: the bodies are filled by task `archmap-core`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// A source language the extractor understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Lang {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Other,
}

/// The language of a repo path, by extension. Stub: filled by `archmap-core`.
pub fn lang_of(path: &str) -> Lang {
    let _ = path;
    Lang::Other
}

/// One file to extract facts from.
pub struct SourceFile<'a> {
    pub path: &'a str,
    pub text: &'a str,
}

/// What line scanning found in one file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileFacts {
    pub path: String,
    pub lang: Lang,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
    pub is_test: bool,
    pub loc: u32,
    pub complexity: u32,
}

/// `imports` are repo paths resolved against `all_paths` (unresolvable imports dropped).
/// Stub: filled by `archmap-core`.
pub fn extract(file: &SourceFile<'_>, all_paths: &BTreeSet<String>) -> FileFacts {
    let _ = all_paths;
    FileFacts {
        path: file.path.to_owned(),
        lang: lang_of(file.path),
        imports: Vec::new(),
        exports: Vec::new(),
        is_test: false,
        loc: 0,
        complexity: 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManifestKind {
    Cargo,
    Npm,
    GoMod,
    Pyproject,
}

/// A package manifest: its name, workspace members, dependencies and scripts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub path: String,
    pub kind: ManifestKind,
    pub name: Option<String>,
    pub members: Vec<String>,
    pub deps: Vec<String>,
    pub scripts: Vec<(String, String)>,
}

/// Line-based, no toml crate; `None` for a file that is not a known manifest.
/// Stub: filled by `archmap-core`.
pub fn parse_manifest(path: &str, text: &str) -> Option<Manifest> {
    let _ = (path, text);
    None
}

/// PageRank over `n` nodes and directed `edges`, optionally personalized. Stub: filled by
/// `archmap-core`.
pub fn pagerank(
    n: usize,
    edges: &[(usize, usize)],
    personalize: Option<&[f64]>,
    damping: f64,
    iters: u32,
) -> Vec<f64> {
    let _ = (edges, personalize, damping, iters);
    vec![0.0; n]
}

/// A module (a manifest root or a top-level source directory) and its rank.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Module {
    pub root: String,
    pub name: String,
    pub files: u32,
    pub depends_on: Vec<String>,
    pub rank: f64,
}

/// The whole map; the service caches it as JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArchMap {
    pub files: Vec<FileFacts>,
    pub modules: Vec<Module>,
    pub rank: Vec<(String, f64)>,
    pub tests_for: BTreeMap<String, Vec<String>>,
    pub contracts: Vec<String>,
    pub hotspots: Vec<crate::coupling::Hotspot>,
    pub coupling: Vec<crate::coupling::Coupling>,
    pub manifests: Vec<Manifest>,
}

/// Modules, ranks, test mapping, contracts, hotspots and couplings from the facts.
/// Stub: filled by `archmap-core`.
pub fn build(
    files: Vec<FileFacts>,
    manifests: Vec<Manifest>,
    churn: &crate::coupling::ChurnStats,
) -> ArchMap {
    let _ = churn;
    ArchMap {
        files,
        modules: Vec::new(),
        rank: Vec::new(),
        tests_for: BTreeMap::new(),
        contracts: Vec::new(),
        hotspots: Vec::new(),
        coupling: Vec::new(),
        manifests,
    }
}

/// Modules by rank, contracts, hotspots, top couplings and test mapping, truncated to
/// `budget_chars` at a line boundary. Stub: filled by `archmap-core`.
pub fn render_markdown(map: &ArchMap, budget_chars: usize) -> String {
    let _ = (map, budget_chars);
    String::new()
}

/// Write-scope globs for one module.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScopeSuggestion {
    pub module: String,
    pub globs: Vec<String>,
}

/// One glob set per module. Stub: filled by `archmap-core`.
pub fn suggest_scopes(map: &ArchMap) -> Vec<ScopeSuggestion> {
    let _ = map;
    Vec::new()
}
