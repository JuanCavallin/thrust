//! `thrust map arch`: the cached architecture map of the repo (spec 2); `--write` writes
//! `.thrust/architecture.md`.
//!
//! `--json` prints the map without its per-file facts (they can run to megabytes; the cache
//! holds them) plus the scopes, the markdown and what was written. The text form prints the
//! markdown inside the untrusted block: it is made of repo text. The written file holds the
//! markdown as rendered (already tag-safe), without the block.

use std::collections::BTreeMap;

use serde::Serialize;
use thrust_core::archmap::{self, Manifest, Module, ScopeSuggestion};
use thrust_core::coupling::{Coupling, Hotspot};

use crate::cli::*;

/// Characters of markdown when `--budget` is not given (the planning brief's default).
pub const DEFAULT_BUDGET: usize = 12_000;
/// Where `--write` puts the markdown, relative to the worktree's top level.
pub const ARCH_FILE: &str = ".thrust/architecture.md";
/// Top-ranked files in the JSON.
const RANK_TOP: usize = 50;

#[derive(Serialize)]
struct ArchOut<'a> {
    v: u32,
    tree: Option<&'a str>,
    cached: bool,
    dirty: bool,
    file_count: usize,
    modules: &'a [Module],
    rank: &'a [(String, f64)],
    tests_for: &'a BTreeMap<String, Vec<String>>,
    contracts: &'a [String],
    hotspots: &'a [Hotspot],
    coupling: &'a [Coupling],
    manifests: &'a [Manifest],
    scopes: Vec<ScopeSuggestion>,
    markdown: &'a str,
    written: Option<&'a str>,
}

impl Cx {
    pub(super) fn map_arch(&self, e: &Emit) -> Out {
        let budget = match self.a.value("budget") {
            None => DEFAULT_BUDGET,
            Some(s) => s
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("--budget must be a positive number of characters"))?,
        };
        let root = self.need_repo()?.toplevel.clone();
        let out = self.svc()?.arch_map_outcome(&root, self.a.has("refresh"))?;
        let map = &out.map;
        let markdown = archmap::render_markdown(map, budget);
        let written = if self.a.has("write") {
            let path = root.join(ARCH_FILE);
            let io = |e: std::io::Error| {
                board_err(
                    Code::Unavailable,
                    format!("cannot write {}: {}", path.display(), io_text(&e)),
                )
            };
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(io)?;
            }
            std::fs::write(&path, &markdown).map_err(io)?;
            Some(ARCH_FILE)
        } else {
            None
        };
        let value = ArchOut {
            v: 1,
            tree: out.tree.as_deref(),
            cached: out.cached,
            dirty: out.dirty,
            file_count: map.files.len(),
            modules: &map.modules,
            rank: &map.rank[..map.rank.len().min(RANK_TOP)],
            tests_for: &map.tests_for,
            contracts: &map.contracts,
            hotspots: &map.hotspots,
            coupling: &map.coupling,
            manifests: &map.manifests,
            scopes: archmap::suggest_scopes(map),
            markdown: &markdown,
            written,
        };
        e.ok(&value, || {
            let source = match (&out.tree, out.cached, out.dirty) {
                (_, true, _) => "cached".to_owned(),
                (None, ..) => "built, no commits yet".to_owned(),
                (Some(_), _, true) => "built, uncommitted changes (not cached)".to_owned(),
                (Some(_), ..) => "built".to_owned(),
            };
            let tree = out
                .tree
                .as_deref()
                .map(|t| format!(" at tree {}", &t[..t.len().min(12)]))
                .unwrap_or_default();
            let mut lines = vec![format!(
                "architecture map{tree}: {} files, {} modules, {} contracts ({source})",
                map.files.len(),
                map.modules.len(),
                map.contracts.len()
            )];
            if let Some(w) = written {
                lines.push(format!("wrote {w}"));
            }
            lines.push(output::INTRO.to_owned());
            lines.push("<untrusted-board-content>".to_owned());
            // render_markdown escapes repo text already; escaping again keeps the block closed
            // whatever it does.
            lines.extend(markdown.lines().map(|l| l.replace('<', "&lt;")));
            lines.push("</untrusted-board-content>".to_owned());
            lines.join("\n")
        })
    }
}
