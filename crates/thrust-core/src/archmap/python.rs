//! Python: `import a.b`, `from a.b import c`, relative `from . import x` / `from ..p import y`
//! and top-level `def` / `class` names. Comments and triple-quoted strings are skipped and
//! bracketed or backslash-continued lines are joined.
//!
//! Absolute modules resolve against the repo root, `src/`, then each ancestor directory of the
//! importing file (shallow first); `from m import n` prefers submodule `m/n.py` over `m`.

use std::collections::BTreeSet;

use super::extract::{Scan, ancestors, dirname, ident_prefix, join};

pub(super) fn scan(path: &str, text: &str, all: &BTreeSet<String>) -> Scan {
    let mut scan = Scan::default();
    for (indent, line) in logical_lines(text) {
        if let Some(rest) = line.strip_prefix("import ") {
            for part in rest.split(',') {
                let module = part.split_whitespace().next().unwrap_or_default();
                scan.imports.extend(resolve(path, module, &[], all));
            }
        } else if let Some(rest) = line.strip_prefix("from ") {
            let Some((module, names)) = rest.split_once(" import ") else {
                continue;
            };
            let names: Vec<&str> = names
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .split(',')
                .filter_map(|n| n.split_whitespace().next())
                .filter(|n| *n != "*")
                .collect();
            scan.imports
                .extend(resolve(path, module.trim(), &names, all));
        } else if indent == 0 {
            let decl = line
                .strip_prefix("def ")
                .or_else(|| line.strip_prefix("async def "))
                .or_else(|| line.strip_prefix("class "));
            if let Some(decl) = decl {
                let name = ident_prefix(decl.trim_start());
                if !name.is_empty() && !name.starts_with('_') {
                    scan.exports.push(name.to_owned());
                }
            }
        }
    }
    scan
}

/// Logical lines (indent of the first physical line, trimmed code) with comments and
/// triple-quoted strings removed and continuations joined.
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut triple: Option<&'static str> = None;
    let mut cur = String::new();
    let mut cur_indent = 0usize;
    let mut depth = 0i32;
    for line in text.lines() {
        let mut code = String::new();
        let mut rest = line;
        if let Some(q) = triple {
            match rest.find(q) {
                Some(i) => {
                    rest = &rest[i + 3..];
                    triple = None;
                }
                None => continue,
            }
        }
        let c: Vec<char> = rest.chars().collect();
        let mut i = 0;
        let mut quote: Option<char> = None;
        while i < c.len() {
            let ch = c[i];
            if let Some(q) = quote {
                if ch == '\\' {
                    i += 1;
                } else if ch == q {
                    quote = None;
                }
                code.push(ch);
                i += 1;
                continue;
            }
            if (ch == '"' || ch == '\'') && c.get(i + 1) == Some(&ch) && c.get(i + 2) == Some(&ch) {
                let q: &'static str = if ch == '"' { "\"\"\"" } else { "'''" };
                let tail: String = c[i + 3..].iter().collect();
                match tail.find(q) {
                    Some(j) => {
                        code.push_str("\"\"");
                        i += 3 + tail[..j].chars().count() + 3;
                        continue;
                    }
                    None => {
                        triple = Some(q);
                        break;
                    }
                }
            }
            match ch {
                '#' => break,
                '"' | '\'' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
            code.push(ch);
            i += 1;
        }
        if cur.is_empty() {
            cur_indent = line.len() - line.trim_start().len();
        } else {
            cur.push(' ');
        }
        let trimmed = code.trim();
        let continued = trimmed.ends_with('\\');
        cur.push_str(trimmed.trim_end_matches('\\'));
        if depth <= 0 && !continued && triple.is_none() {
            depth = 0;
            let logical = std::mem::take(&mut cur);
            if !logical.trim().is_empty() {
                out.push((cur_indent, logical.trim().to_owned()));
            }
        }
    }
    if !cur.trim().is_empty() {
        out.push((cur_indent, cur.trim().to_owned()));
    }
    out
}

/// The repo files `from <module> import <names>` (or `import <module>` when `names` is empty)
/// refers to.
fn resolve(path: &str, module: &str, names: &[&str], all: &BTreeSet<String>) -> Vec<String> {
    let level = module.chars().take_while(|&c| c == '.').count();
    let dotted = &module[level..];
    let parts: Vec<&str> = dotted.split('.').filter(|s| !s.is_empty()).collect();
    if parts.iter().any(|p| ident_prefix(p).len() != p.len()) {
        return Vec::new();
    }
    let roots: Vec<String> = if level > 0 {
        let mut dir: Vec<&str> = dirname(path).split('/').filter(|s| !s.is_empty()).collect();
        for _ in 1..level {
            if dir.pop().is_none() {
                return Vec::new();
            }
        }
        vec![dir.join("/")]
    } else {
        let mut roots = vec![String::new(), "src".to_owned()];
        for a in ancestors(path) {
            if !roots.contains(&a) {
                roots.push(a);
            }
        }
        roots
    };
    for root in roots {
        let found = in_root(&root, &parts, names, level > 0, all);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

fn module_file(base: &str, all: &BTreeSet<String>) -> Option<String> {
    if base.is_empty() {
        return None;
    }
    [
        format!("{base}.py"),
        format!("{base}.pyi"),
        join(base, "__init__.py"),
        join(base, "__init__.pyi"),
    ]
    .into_iter()
    .find(|p| all.contains(p))
}

fn in_root(
    root: &str,
    parts: &[&str],
    names: &[&str],
    relative: bool,
    all: &BTreeSet<String>,
) -> Vec<String> {
    let base = join(root, &parts.join("/"));
    let mut found: Vec<String> = names
        .iter()
        .filter_map(|n| module_file(&join(&base, n), all))
        .collect();
    if !found.is_empty() {
        return found;
    }
    if parts.is_empty() {
        // `from . import x` with no submodule `x`: the package itself.
        if relative {
            found.extend(all.get(&join(root, "__init__.py")).cloned());
        }
        return found;
    }
    for k in (1..=parts.len()).rev() {
        if let Some(p) = module_file(&join(root, &parts[..k].join("/")), all) {
            return vec![p];
        }
        if !relative {
            // An absolute import names the full module; a shorter prefix at the root is only a
            // package when the full one is not found anywhere.
            break;
        }
    }
    found
}
