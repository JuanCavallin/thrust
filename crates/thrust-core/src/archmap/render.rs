//! The map as markdown for a planning agent: modules by rank with their dependencies and key
//! files, contracts with their users and exports, hotspots, co-change couplings, test mapping
//! (and high-rank files without tests) and manifest scripts.
//!
//! Budget: the whole map is rendered with per-section caps; while it is over `budget_chars` the
//! caps are halved (Aider-style trimming to a token budget), and the smallest rendering is cut
//! at the last line boundary that fits. Repo-derived text is made tag-safe by [`clean`].

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::ArchMap;
use super::build::{Layout, ROOT_MODULE, importer_modules};

/// Items per section.
#[derive(Clone, Copy)]
pub(super) struct Caps {
    modules: usize,
    key_files: usize,
    contracts: usize,
    exports: usize,
    hotspots: usize,
    couplings: usize,
    tests: usize,
    untested: usize,
    commands: usize,
}

pub(super) const FULL: Caps = Caps {
    modules: 40,
    key_files: 3,
    contracts: 30,
    exports: 8,
    hotspots: 15,
    couplings: 15,
    tests: 30,
    untested: 10,
    commands: 12,
};

impl Caps {
    pub(super) fn divided(self, div: usize) -> Caps {
        let f = |x: usize| (x / div).max(1);
        Caps {
            modules: f(self.modules),
            key_files: f(self.key_files),
            contracts: f(self.contracts),
            exports: f(self.exports),
            hotspots: f(self.hotspots),
            couplings: f(self.couplings),
            tests: f(self.tests),
            untested: f(self.untested),
            commands: f(self.commands),
        }
    }
}

pub(super) fn render_markdown(map: &ArchMap, budget_chars: usize) -> String {
    let mut last = String::new();
    for div in [1, 2, 4, 8, 16, 64] {
        last = render_with(map, FULL.divided(div));
        if last.chars().count() <= budget_chars {
            return last;
        }
    }
    truncate_lines(&last, budget_chars)
}

/// The longest prefix of whole lines of `text` within `budget` chars.
pub(super) fn truncate_lines(text: &str, budget: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for line in text.split_inclusive('\n') {
        let n = line.chars().count();
        if used + n > budget {
            break;
        }
        out.push_str(line);
        used += n;
    }
    out
}

/// Single-line, tag-safe repo text: whitespace and control runs become one space, `<` becomes
/// `&lt;` and a backtick becomes `'` so it cannot end a code span.
pub(super) fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        match c {
            '<' => out.push_str("&lt;"),
            '`' => out.push('\''),
            c => out.push(c),
        }
    }
    out
}

fn code(s: &str) -> String {
    format!("`{}`", clean(s))
}

fn pct(r: f64) -> String {
    format!("{:.1}%", r * 100.0)
}

/// Up to `cap` items joined with ", ", with "+N" for the rest.
fn list(items: &[String], cap: usize) -> String {
    let mut s = items
        .iter()
        .take(cap)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > cap {
        let _ = write!(s, " +{}", items.len() - cap);
    }
    s
}

pub(super) fn render_with(map: &ArchMap, caps: Caps) -> String {
    let layout = Layout::of_map(map);
    let rank: BTreeMap<&str, f64> = map.rank.iter().map(|(p, r)| (p.as_str(), *r)).collect();
    let names: BTreeMap<&str, &str> = map
        .modules
        .iter()
        .map(|m| (m.root.as_str(), m.name.as_str()))
        .collect();
    let module_name = |path: &str| -> String {
        layout
            .module_of(path)
            .and_then(|r| names.get(r))
            .map_or_else(|| ROOT_MODULE.to_owned(), |n| clean(n))
    };
    let tests = map.files.iter().filter(|f| f.is_test).count();
    let mut out = String::new();

    out.push_str("# Architecture map\n\n");
    let _ = writeln!(
        out,
        "{} files ({} source, {} test) in {} modules. Rank is each file's PageRank share of \
         the import graph; a module's rank sums its files.",
        map.files.len(),
        map.rank.len(),
        tests,
        map.modules.len()
    );

    if !map.modules.is_empty() {
        out.push_str("\n## Modules by rank\n\n");
        for m in map.modules.iter().take(caps.modules) {
            let root = if m.root.is_empty() {
                "./".to_owned()
            } else {
                format!("{}/", m.root)
            };
            let _ = write!(
                out,
                "- **{}** {} {}, {} files",
                clean(&m.name),
                code(&root),
                pct(m.rank),
                m.files
            );
            if !m.depends_on.is_empty() {
                let deps: Vec<String> = m.depends_on.iter().map(|d| clean(d)).collect();
                let _ = write!(out, "; depends on: {}", list(&deps, 8));
            }
            out.push('\n');
            let key: Vec<String> = map
                .rank
                .iter()
                .filter(|(p, _)| layout.module_of(p) == Some(m.root.as_str()))
                .take(caps.key_files)
                .map(|(p, r)| format!("{} {}", code(p), pct(*r)))
                .collect();
            if !key.is_empty() {
                let _ = writeln!(out, "  key files: {}", key.join(", "));
            }
        }
        if map.modules.len() > caps.modules {
            let _ = writeln!(
                out,
                "- +{} smaller modules",
                map.modules.len() - caps.modules
            );
        }
    }

    if !map.contracts.is_empty() {
        out.push_str("\n## Contracts\n\n");
        out.push_str(
            "Interfaces other modules build on (imported from 2+ other modules, or schema/API \
             files). Settle changes to them before dependent work.\n",
        );
        let importers = importer_modules(&map.files, &layout);
        let facts: BTreeMap<&str, &super::FileFacts> =
            map.files.iter().map(|f| (f.path.as_str(), f)).collect();
        let mut contracts: Vec<&String> = map.contracts.iter().collect();
        contracts.sort_by(|a, b| {
            let ra = rank.get(a.as_str()).copied().unwrap_or(0.0);
            let rb = rank.get(b.as_str()).copied().unwrap_or(0.0);
            rb.total_cmp(&ra).then_with(|| a.cmp(b))
        });
        for c in contracts.iter().take(caps.contracts) {
            let _ = write!(out, "- {} ({})", code(c), module_name(c));
            if let Some(users) = importers.get(c.as_str()) {
                let users: Vec<String> = users
                    .iter()
                    .map(|r| names.get(r).map_or_else(|| clean(r), |n| clean(n)))
                    .collect();
                let _ = write!(out, " used by {}", list(&users, 6));
            }
            if let Some(f) = facts.get(c.as_str()).filter(|f| !f.exports.is_empty()) {
                let exports: Vec<String> = f.exports.iter().map(|e| clean(e)).collect();
                let _ = write!(out, "; exports: {}", list(&exports, caps.exports));
            }
            out.push('\n');
        }
        if contracts.len() > caps.contracts {
            let _ = writeln!(out, "- +{} more", contracts.len() - caps.contracts);
        }
    }

    if !map.hotspots.is_empty() {
        out.push_str("\n## Hotspots\n\n");
        out.push_str("Often changed and complex (revisions x indentation complexity).\n");
        for h in map.hotspots.iter().take(caps.hotspots) {
            let _ = writeln!(
                out,
                "- {}: {} revisions x complexity {}",
                code(&h.path),
                h.revisions,
                h.complexity
            );
        }
    }

    if !map.coupling.is_empty() {
        out.push_str("\n## Co-change coupling\n\n");
        out.push_str("Files that change together; keep each pair in one task.\n");
        for c in map.coupling.iter().take(caps.couplings) {
            let _ = writeln!(
                out,
                "- {} <-> {}: {} shared commits, degree {}%",
                code(&c.a),
                code(&c.b),
                c.shared,
                c.degree
            );
        }
    }

    let mut tested: Vec<(&String, &Vec<String>)> = map.tests_for.iter().collect();
    tested.sort_by(|a, b| {
        let ra = rank.get(a.0.as_str()).copied().unwrap_or(0.0);
        let rb = rank.get(b.0.as_str()).copied().unwrap_or(0.0);
        rb.total_cmp(&ra).then_with(|| a.0.cmp(b.0))
    });
    let untested: Vec<String> = map
        .rank
        .iter()
        .filter(|(p, _)| !map.tests_for.contains_key(p))
        .take(caps.untested)
        .map(|(p, _)| code(p))
        .collect();
    if !tested.is_empty() || !untested.is_empty() {
        out.push_str("\n## Tests\n\n");
        for (src, tests) in tested.iter().take(caps.tests) {
            let tests: Vec<String> = tests.iter().map(|t| code(t)).collect();
            let _ = writeln!(out, "- {} <- {}", code(src), list(&tests, 4));
        }
        if tested.len() > caps.tests {
            let _ = writeln!(out, "- +{} more tested files", tested.len() - caps.tests);
        }
        if !untested.is_empty() {
            let _ = writeln!(
                out,
                "No test file found for: {} (inline test modules are not counted)",
                untested.join(", ")
            );
        }
    }

    let commands: Vec<String> = map
        .manifests
        .iter()
        .filter(|m| !m.scripts.is_empty())
        .take(caps.commands)
        .map(|m| {
            let scripts: Vec<String> = m
                .scripts
                .iter()
                .map(|(k, v)| format!("{} {}", clean(k), code(v)))
                .collect();
            format!("- {}: {}", code(&m.path), list(&scripts, 6))
        })
        .collect();
    if !commands.is_empty() {
        out.push_str("\n## Scripts\n\n");
        for c in commands {
            out.push_str(&c);
            out.push('\n');
        }
    }
    out
}
