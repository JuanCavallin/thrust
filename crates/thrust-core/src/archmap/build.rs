//! The map from per-file facts: PageRank over the import graph of non-test source files,
//! modules (manifest roots, else top-level source directories), test mapping, contracts,
//! hotspots, couplings and suggested write scopes.

use std::collections::{BTreeMap, BTreeSet};

use crate::coupling::{ChurnStats, Coupling, Hotspot};

use super::extract::{ancestors, basename, dirname, join, lang_of};
use super::{ArchMap, FileFacts, Lang, Manifest, Module, ScopeSuggestion, rank};

/// PageRank damping and iterations on the file graph (spec 2).
pub(super) const DAMPING: f64 = 0.85;
pub(super) const ITERS: u32 = 30;
/// Hotspots and couplings kept in the map.
pub(super) const HOTSPOT_TOP: usize = 15;
pub(super) const COUPLING_TOP: usize = 50;
/// Importing modules (other than its own) that make a file a contract.
pub(super) const CONTRACT_MIN_MODULES: usize = 2;

/// Top-level directories that hold many units: a file two levels below one belongs to the
/// module `<dir>/<child>` (`src/cli`, `internal/db`, `plugins/ui`) when no manifest claims it.
const CONTAINERS: [&str; 17] = [
    "src",
    "lib",
    "pkg",
    "internal",
    "cmd",
    "app",
    "apps",
    "packages",
    "crates",
    "libs",
    "services",
    "modules",
    "components",
    "plugins",
    "extensions",
    "examples",
    "tools",
];

/// Directories whose manifests are fixtures, not packages.
const FIXTURE_DIRS: [&str; 3] = ["fixtures", "testdata", "__fixtures__"];

/// The display name of the module for root-level files.
pub(super) const ROOT_MODULE: &str = "(root)";

pub(super) fn build(
    mut files: Vec<FileFacts>,
    mut manifests: Vec<Manifest>,
    churn: &ChurnStats,
) -> ArchMap {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    manifests.sort_by(|a, b| a.path.cmp(&b.path));
    manifests.dedup_by(|a, b| a.path == b.path);

    let file_rank = rank_files(&files);
    let mut rank: Vec<(String, f64)> = file_rank.iter().map(|(p, r)| (p.clone(), *r)).collect();
    rank.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let layout = Layout::new(&files, &manifests);
    let modules = modules(&files, &manifests, &layout, &file_rank);
    let tests_for = tests_for(&files, &layout);
    let contracts = contracts(&files, &layout);
    let hotspots = hotspots(&files, churn);
    let coupling = top_couplings(&files, churn);
    ArchMap {
        files,
        modules,
        rank,
        tests_for,
        contracts,
        hotspots,
        coupling,
        manifests,
    }
}

/// Files that take part in the rank graph: non-test source files.
fn ranked(f: &FileFacts) -> bool {
    !f.is_test && f.lang != Lang::Other
}

fn rank_files(files: &[FileFacts]) -> BTreeMap<String, f64> {
    let nodes: Vec<&FileFacts> = files.iter().filter(|f| ranked(f)).collect();
    let index: BTreeMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.as_str(), i))
        .collect();
    let mut edges: Vec<(usize, usize)> = nodes
        .iter()
        .enumerate()
        .flat_map(|(u, f)| {
            f.imports
                .iter()
                .filter_map(|imp| index.get(imp.as_str()).map(|&v| (u, v)))
                .collect::<Vec<_>>()
        })
        .collect();
    edges.sort_unstable();
    edges.dedup();
    let scores = rank::pagerank(nodes.len(), &edges, None, DAMPING, ITERS);
    nodes
        .iter()
        .zip(scores)
        .map(|(f, s)| (f.path.clone(), s))
        .collect()
}

/// Which module each file belongs to, by module root.
pub(super) struct Layout {
    roots: BTreeSet<String>,
    of: BTreeMap<String, String>,
}

impl Layout {
    fn new(files: &[FileFacts], manifests: &[Manifest]) -> Layout {
        let manifest_roots = manifest_roots(manifests);
        let mut of = BTreeMap::new();
        for f in files {
            let root = ancestors(&f.path)
                .into_iter()
                .rev()
                .find(|a| manifest_roots.contains_key(a))
                .unwrap_or_else(|| fallback_root(&f.path));
            of.insert(f.path.clone(), root);
        }
        let roots = of.values().cloned().collect();
        Layout { roots, of }
    }

    /// The layout a built map implies: each file in the deepest module root above it.
    pub(super) fn of_map(map: &ArchMap) -> Layout {
        let roots: BTreeSet<String> = map.modules.iter().map(|m| m.root.clone()).collect();
        let of = map
            .files
            .iter()
            .filter_map(|f| Some((f.path.clone(), deepest_root(&roots, &f.path)?)))
            .collect();
        Layout { roots, of }
    }

    pub(super) fn module_of(&self, path: &str) -> Option<&str> {
        self.of.get(path).map(String::as_str)
    }
}

fn deepest_root(roots: &BTreeSet<String>, path: &str) -> Option<String> {
    ancestors(path)
        .into_iter()
        .rev()
        .find(|a| roots.contains(a))
}

/// Package manifests (not workspace roots, not at the repo root, not fixtures) by directory.
/// Of two manifests in one directory the first named one wins.
fn manifest_roots(manifests: &[Manifest]) -> BTreeMap<String, &Manifest> {
    let mut out: BTreeMap<String, &Manifest> = BTreeMap::new();
    for m in manifests {
        let dir = dirname(&m.path);
        if dir.is_empty()
            || !m.members.is_empty()
            || dir.split('/').any(|s| FIXTURE_DIRS.contains(&s))
        {
            continue;
        }
        let keep = out.get(dir).is_some_and(|old| old.name.is_some());
        if !keep {
            out.insert(dir.to_owned(), m);
        }
    }
    out
}

/// The module of a file no package manifest claims: `""` at the root, `<container>/<child>`
/// for files deeper under a container directory, else the top-level directory.
fn fallback_root(path: &str) -> String {
    let segs: Vec<&str> = path.split('/').collect();
    match segs.len() {
        0 | 1 => String::new(),
        2 => segs[0].to_owned(),
        _ if CONTAINERS.contains(&segs[0]) => format!("{}/{}", segs[0], segs[1]),
        _ => segs[0].to_owned(),
    }
}

/// Lowercase with `_` as `-`, so `thrust_core` names package `thrust-core`.
fn norm_name(s: &str) -> String {
    s.to_lowercase().replace('_', "-")
}

fn modules(
    files: &[FileFacts],
    manifests: &[Manifest],
    layout: &Layout,
    file_rank: &BTreeMap<String, f64>,
) -> Vec<Module> {
    let by_root = manifest_roots(manifests);
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut used = BTreeSet::new();
    for root in &layout.roots {
        let preferred = match by_root.get(root).and_then(|m| m.name.clone()) {
            Some(n) if !n.trim().is_empty() => n,
            _ if root.is_empty() => ROOT_MODULE.to_owned(),
            _ => root.clone(),
        };
        let name = if used.contains(&preferred) {
            root.clone()
        } else {
            preferred
        };
        used.insert(name.clone());
        names.insert(root.clone(), name);
    }

    let mut count: BTreeMap<&str, u32> = BTreeMap::new();
    let mut score: BTreeMap<&str, f64> = BTreeMap::new();
    let mut deps: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for f in files {
        let Some(m) = layout.module_of(&f.path) else {
            continue;
        };
        *count.entry(m).or_default() += 1;
        *score.entry(m).or_default() += file_rank.get(&f.path).copied().unwrap_or(0.0);
        if f.is_test {
            continue;
        }
        for imp in &f.imports {
            if let Some(t) = layout.module_of(imp)
                && t != m
            {
                deps.entry(m).or_default().insert(names[t].clone());
            }
        }
    }
    // Manifest dependencies on other packages of the repo.
    let by_pkg: BTreeMap<String, &str> = by_root
        .iter()
        .filter(|(root, _)| layout.roots.contains(*root))
        .filter_map(|(root, m)| Some((norm_name(m.name.as_deref()?), root.as_str())))
        .collect();
    for (root, m) in &by_root {
        if !layout.roots.contains(root) {
            continue;
        }
        for d in &m.deps {
            if let Some(&t) = by_pkg.get(&norm_name(d))
                && t != root
            {
                deps.entry(root.as_str())
                    .or_default()
                    .insert(names[t].clone());
            }
        }
    }

    let mut out: Vec<Module> = layout
        .roots
        .iter()
        .map(|root| Module {
            root: root.clone(),
            name: names[root].clone(),
            files: count.get(root.as_str()).copied().unwrap_or(0),
            depends_on: deps
                .get(root.as_str())
                .map(|d| d.iter().cloned().collect())
                .unwrap_or_default(),
            rank: score.get(root.as_str()).copied().unwrap_or(0.0),
        })
        .collect();
    out.sort_by(|a, b| {
        b.rank
            .total_cmp(&a.rank)
            .then_with(|| b.files.cmp(&a.files))
            .then_with(|| a.root.cmp(&b.root))
    });
    out
}

/// Sources and the tests that exercise them: what a test file imports, plus the file its name
/// points at (`x_test.go` -> `x.go`, `x.test.ts` -> `x.ts`, `test_x.py` -> `x.py`, Rust
/// `tests.rs` -> its parent module), looked up beside the test and then, by unique basename,
/// in the test's module.
fn tests_for(files: &[FileFacts], layout: &Layout) -> BTreeMap<String, Vec<String>> {
    let sources: BTreeSet<&str> = files
        .iter()
        .filter(|f| !f.is_test)
        .map(|f| f.path.as_str())
        .collect();
    let mut by_module_name: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for &s in &sources {
        if let Some(m) = layout.module_of(s) {
            by_module_name.entry((m, basename(s))).or_default().push(s);
        }
    }
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for t in files.iter().filter(|f| f.is_test) {
        for imp in &t.imports {
            if sources.contains(imp.as_str()) {
                out.entry(imp.clone()).or_default().insert(t.path.clone());
            }
        }
        let candidates = named_targets(&t.path);
        let beside = candidates.iter().find(|c| sources.contains(c.as_str()));
        let target = beside.cloned().or_else(|| {
            let m = layout.module_of(&t.path)?;
            candidates.iter().find_map(|c| {
                match by_module_name.get(&(m, basename(c))).map(Vec::as_slice) {
                    Some([only]) => Some((*only).to_owned()),
                    _ => None,
                }
            })
        });
        if let Some(src) = target {
            out.entry(src).or_default().insert(t.path.clone());
        }
    }
    out.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

/// The source paths a test file's name points at, most likely first.
fn named_targets(test: &str) -> Vec<String> {
    let dir = dirname(test);
    let name = basename(test);
    let mut out = Vec::new();
    match lang_of(test) {
        Lang::Go => {
            if let Some(stem) = name.strip_suffix("_test.go") {
                out.push(join(dir, &format!("{stem}.go")));
            }
        }
        Lang::TypeScript | Lang::JavaScript => {
            let at = name.find(".test.").or_else(|| name.find(".spec."));
            if let Some(i) = at {
                let stem = &name[..i];
                let ext = &name[i + 6..];
                let dirs: Vec<&str> = match dir.strip_suffix("__tests__") {
                    Some(parent) => vec![dir, parent.trim_end_matches('/')],
                    None => vec![dir],
                };
                for d in dirs {
                    for e in [ext, "ts", "tsx", "js", "jsx", "mjs", "cjs"] {
                        let p = join(d, &format!("{stem}.{e}"));
                        if !out.contains(&p) {
                            out.push(p);
                        }
                    }
                }
            }
        }
        Lang::Python => {
            let stem = name
                .strip_prefix("test_")
                .and_then(|s| s.strip_suffix(".py"))
                .or_else(|| name.strip_suffix("_test.py"));
            if let Some(stem) = stem {
                out.push(join(dir, &format!("{stem}.py")));
            }
        }
        Lang::Rust => {
            if matches!(name, "tests.rs" | "test.rs") {
                out.push(join(dir, "mod.rs"));
                if !dir.is_empty() {
                    out.push(format!("{dir}.rs"));
                }
                out.push(join(dir, "lib.rs"));
            } else if let Some(stem) = name
                .strip_suffix("_tests.rs")
                .or_else(|| name.strip_suffix("_test.rs"))
            {
                out.push(join(dir, &format!("{stem}.rs")));
            }
        }
        Lang::Other => {}
    }
    out
}

/// Contract files by name: schemas and API definitions.
fn contract_by_name(path: &str) -> bool {
    let name = basename(path);
    name == "schema.rs"
        || name == "types.ts"
        || name == "index.d.ts"
        || name.starts_with("openapi.")
        || name.starts_with("swagger.")
        || name.ends_with(".proto")
        || name.ends_with(".graphql")
        || name.ends_with(".thrift")
}

/// Modules other than its own that import each non-test file from non-test code.
pub(super) fn importer_modules<'a>(
    files: &'a [FileFacts],
    layout: &'a Layout,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut out: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let tests: BTreeSet<&str> = files
        .iter()
        .filter(|f| f.is_test)
        .map(|f| f.path.as_str())
        .collect();
    for f in files.iter().filter(|f| !f.is_test) {
        let Some(from) = layout.module_of(&f.path) else {
            continue;
        };
        for imp in &f.imports {
            if tests.contains(imp.as_str()) {
                continue;
            }
            if let Some(to) = layout.module_of(imp)
                && to != from
            {
                out.entry(imp.as_str()).or_default().insert(from);
            }
        }
    }
    out
}

/// Files imported from at least [`CONTRACT_MIN_MODULES`] other modules, plus schema and API
/// files by name; tests excluded. In path order.
fn contracts(files: &[FileFacts], layout: &Layout) -> Vec<String> {
    let importers = importer_modules(files, layout);
    files
        .iter()
        .filter(|f| !f.is_test)
        .filter(|f| {
            contract_by_name(&f.path)
                || importers
                    .get(f.path.as_str())
                    .is_some_and(|m| m.len() >= CONTRACT_MIN_MODULES)
        })
        .map(|f| f.path.clone())
        .collect()
}

/// Revisions x complexity for non-test source files still in the tree, highest first.
/// The same score as `coupling::hotspots`, kept here so the map does not depend on it.
fn hotspots(files: &[FileFacts], churn: &ChurnStats) -> Vec<Hotspot> {
    let mut out: Vec<Hotspot> = files
        .iter()
        .filter(|f| ranked(f))
        .filter_map(|f| {
            let revisions = churn.revisions.get(&f.path).copied().unwrap_or(0);
            let score = u64::from(revisions) * u64::from(f.complexity);
            (score > 0).then(|| Hotspot {
                path: f.path.clone(),
                revisions,
                complexity: f.complexity,
                score,
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
    out.truncate(HOTSPOT_TOP);
    out
}

/// Co-change pairs whose files both still exist, strongest first.
fn top_couplings(files: &[FileFacts], churn: &ChurnStats) -> Vec<Coupling> {
    let present: BTreeSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let mut out: Vec<Coupling> = churn
        .pairs
        .iter()
        .filter(|c| c.a != c.b && present.contains(c.a.as_str()) && present.contains(c.b.as_str()))
        .cloned()
        .collect();
    out.sort_by(|x, y| {
        y.degree
            .cmp(&x.degree)
            .then_with(|| y.shared.cmp(&x.shared))
            .then_with(|| x.a.cmp(&y.a))
            .then_with(|| x.b.cmp(&y.b))
    });
    out.dedup_by(|x, y| x.a == y.a && x.b == y.b);
    out.truncate(COUPLING_TOP);
    out
}

pub(super) fn suggest_scopes(map: &ArchMap) -> Vec<ScopeSuggestion> {
    let layout = Layout::of_map(map);
    let mut files_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for f in &map.files {
        if let Some(m) = layout.module_of(&f.path) {
            files_of.entry(m).or_default().push(&f.path);
        }
    }
    map.modules
        .iter()
        .map(|m| {
            let files = files_of.get(m.root.as_str()).cloned().unwrap_or_default();
            let mut globs = Vec::new();
            cover(&m.root, &files, &layout.roots, &mut globs);
            if globs.is_empty() && !m.root.is_empty() {
                globs.push(format!("{}/**", m.root));
            }
            ScopeSuggestion {
                module: m.name.clone(),
                globs,
            }
        })
        .collect()
}

/// Globs matching exactly `files` under `dir`, given the other module roots to stay out of.
fn cover(dir: &str, files: &[&str], roots: &BTreeSet<String>, out: &mut Vec<String>) {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    if !dir.is_empty() && !roots.iter().any(|r| r.starts_with(&prefix)) {
        out.push(format!("{dir}/**"));
        return;
    }
    let mut direct = Vec::new();
    let mut subdirs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &f in files {
        let Some(rest) = f.strip_prefix(prefix.as_str()) else {
            continue;
        };
        match rest.split_once('/') {
            Some((seg, _)) => subdirs.entry(seg).or_default().push(f),
            None => direct.push(rest),
        }
    }
    if dir.is_empty() {
        // Slash-less globs match a basename anywhere: anchor root files with `./`.
        out.extend(direct.iter().map(|n| format!("./{n}")));
    } else if !direct.is_empty() {
        out.push(format!("{dir}/*"));
    }
    for (seg, sub) in subdirs {
        cover(&join(dir, seg), &sub, roots, out);
    }
}
