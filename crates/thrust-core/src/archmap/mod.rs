//! The architecture map (spec 2026-12-15 planner, section 2): per-file facts from line scanning,
//! manifests, PageRank over the import graph, modules, contracts, hotspots and coupling, rendered
//! as markdown for the planning brief. Pure: the service lists and reads the files.
//!
//! Layout: `extract` (shared scanning helpers) with one scanner per language (`rust`, `js`,
//! `python`, `golang`), `manifest`, `rank` (PageRank), `build` (modules, tests, contracts,
//! hotspots, scopes) and `render` (markdown under a budget).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

mod build;
mod comments;
mod extract;
mod golang;
mod js;
pub mod likely;
mod manifest;
mod python;
pub mod quality;
pub mod rank;
mod render;
mod rust;
#[cfg(test)]
mod tests;

pub use comments::{CommentRun, Comments, comments};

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

/// The language of a repo path, by extension (`.d.ts` is TypeScript, `.pyi` Python).
pub fn lang_of(path: &str) -> Lang {
    extract::lang_of(path)
}

/// Whether a repo path is a test by its name or directory.
pub(crate) fn is_test_path(path: &str) -> bool {
    extract::is_test_path(path)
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

/// `imports` are repo paths resolved against `all_paths` (unresolvable imports dropped), sorted
/// and without the file itself. `exports` are the public top-level names in order of first
/// appearance. `loc` counts non-blank lines and `complexity` sums their indentation levels
/// (Tornhill); Rust `#[cfg(test)]` items count toward neither.
pub fn extract(file: &SourceFile<'_>, all_paths: &BTreeSet<String>) -> FileFacts {
    extract::extract(file, all_paths)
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

/// Line-based, no toml crate; `None` for a file that is not a known manifest (`Cargo.toml`,
/// `package.json`, `go.mod`, `go.work`, `pyproject.toml`). `deps` are runtime and build
/// dependencies (not dev); a manifest that does not parse yields its kind with empty fields.
pub fn parse_manifest(path: &str, text: &str) -> Option<Manifest> {
    manifest::parse(path, text)
}

/// PageRank over `n` nodes and directed `edges`, optionally personalized (teleport and dangling
/// mass follow `personalize`, normalized; uniform when absent or unusable). Self-loops and
/// out-of-range edges are ignored. The result sums to 1 for `n > 0`.
pub fn pagerank(
    n: usize,
    edges: &[(usize, usize)],
    personalize: Option<&[f64]>,
    damping: f64,
    iters: u32,
) -> Vec<f64> {
    rank::pagerank(n, edges, personalize, damping, iters)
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
pub fn build(
    files: Vec<FileFacts>,
    manifests: Vec<Manifest>,
    churn: &crate::coupling::ChurnStats,
) -> ArchMap {
    build::build(files, manifests, churn)
}

/// Modules by rank, contracts, hotspots, top couplings and test mapping, truncated to
/// `budget_chars` at a line boundary. Repo-derived text is made tag-safe (`<` as `&lt;`, no
/// control characters); the caller wraps the whole map as untrusted content.
pub fn render_markdown(map: &ArchMap, budget_chars: usize) -> String {
    render::render_markdown(map, budget_chars)
}

/// Write-scope globs for one module.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScopeSuggestion {
    pub module: String,
    pub globs: Vec<String>,
}

/// One glob set per module, in module order. The globs cover exactly the module's files:
/// a module with other modules nested under it gets its own directories, not `root/**`.
pub fn suggest_scopes(map: &ArchMap) -> Vec<ScopeSuggestion> {
    build::suggest_scopes(map)
}
