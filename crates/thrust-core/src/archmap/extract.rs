//! Per-file facts: language, test detection, lines of code and indentation complexity, plus
//! the path helpers the language scanners share. Each scanner returns a [`Scan`].

use std::collections::BTreeSet;

use super::{FileFacts, Lang, SourceFile, golang, js, python, rust};

/// What a language scanner found.
#[derive(Default)]
pub(super) struct Scan {
    /// Resolved repo paths, in any order and possibly repeated.
    pub imports: Vec<String>,
    /// Public top-level names, possibly repeated.
    pub exports: Vec<String>,
    /// The text itself marks the file as test-only (Rust `#![cfg(test)]`).
    pub test_file: bool,
    /// Per line of `text.lines()`: true when the line is test-only code that counts toward
    /// neither `loc` nor `complexity`. Shorter than the line count means false for the rest.
    pub skip: Vec<bool>,
}

pub(super) fn lang_of(path: &str) -> Lang {
    let name = basename(path);
    let ext = match name.rfind('.') {
        Some(i) if i > 0 => &name[i + 1..],
        _ => return Lang::Other,
    };
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Lang::Rust,
        "ts" | "tsx" | "mts" | "cts" => Lang::TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => Lang::JavaScript,
        "py" | "pyi" => Lang::Python,
        "go" => Lang::Go,
        _ => Lang::Other,
    }
}

pub(super) fn extract(file: &SourceFile<'_>, all: &BTreeSet<String>) -> FileFacts {
    let lang = lang_of(file.path);
    let scan = match lang {
        Lang::Rust => rust::scan(file.path, file.text, all),
        Lang::TypeScript | Lang::JavaScript => js::scan(file.path, file.text, all),
        Lang::Python => python::scan(file.path, file.text, all),
        Lang::Go => golang::scan(file.path, file.text, all),
        Lang::Other => Scan::default(),
    };
    let imports: BTreeSet<String> = scan
        .imports
        .into_iter()
        .filter(|p| p != file.path)
        .collect();
    let mut seen = BTreeSet::new();
    let exports = scan
        .exports
        .into_iter()
        .filter(|e| !e.is_empty() && seen.insert(e.clone()))
        .collect();
    let (loc, complexity) = measure(file.text, &scan.skip);
    FileFacts {
        path: file.path.to_owned(),
        lang,
        imports: imports.into_iter().collect(),
        exports,
        is_test: scan.test_file || is_test_path(file.path),
        loc,
        complexity,
    }
}

/// Directories whose contents are tests or test fixtures.
const TEST_DIRS: [&str; 6] = [
    "tests",
    "test",
    "__tests__",
    "__mocks__",
    "testdata",
    "fixtures",
];

/// A test by path: a test directory anywhere, or a test file name by language convention
/// (`*_test.go`, `*.test.ts`, `*.spec.js`, `test_*.py`, `*_test.py`, `conftest.py`, Rust
/// `tests.rs`, `*_tests.rs`).
pub(super) fn is_test_path(path: &str) -> bool {
    let mut segs: Vec<&str> = path.split('/').collect();
    let name = segs.pop().unwrap_or_default();
    if segs.iter().any(|s| TEST_DIRS.contains(s)) {
        return true;
    }
    match lang_of(path) {
        Lang::Go => name.ends_with("_test.go"),
        Lang::TypeScript | Lang::JavaScript => name.contains(".test.") || name.contains(".spec."),
        Lang::Python => {
            name.starts_with("test_") || name.ends_with("_test.py") || name == "conftest.py"
        }
        Lang::Rust => {
            matches!(name, "tests.rs" | "test.rs")
                || name.ends_with("_tests.rs")
                || name.ends_with("_test.rs")
        }
        Lang::Other => false,
    }
}

/// Non-blank lines and the sum of their indentation levels. The indentation unit is 4 spaces
/// unless most indented lines are not multiples of 4 but are of 2; a tab is one level.
pub(super) fn measure(text: &str, skip: &[bool]) -> (u32, u32) {
    let unit = indent_unit(text);
    let mut loc = 0u32;
    let mut complexity = 0u32;
    for (i, line) in text.lines().enumerate() {
        if skip.get(i).copied().unwrap_or(false) || line.trim().is_empty() {
            continue;
        }
        loc = loc.saturating_add(1);
        let (tabs, spaces) = leading_ws(line);
        let level = tabs + spaces / unit;
        complexity = complexity.saturating_add(u32::try_from(level).unwrap_or(u32::MAX));
    }
    (loc, complexity)
}

fn leading_ws(line: &str) -> (usize, usize) {
    let mut tabs = 0;
    let mut spaces = 0;
    for c in line.chars() {
        match c {
            '\t' => tabs += 1,
            ' ' => spaces += 1,
            _ => break,
        }
    }
    (tabs, spaces)
}

fn indent_unit(text: &str) -> usize {
    let mut indented = 0usize;
    let mut by4 = 0usize;
    let mut by2 = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let (tabs, spaces) = leading_ws(line);
        if tabs > 0 || spaces == 0 {
            continue;
        }
        indented += 1;
        by4 += usize::from(spaces % 4 == 0);
        by2 += usize::from(spaces % 2 == 0);
    }
    // Most lines on a multiple of 4 means 4-space indentation, even with some aligned lines.
    if indented == 0 || by4 * 5 >= indented * 4 || by2 * 5 < indented * 4 {
        4
    } else {
        2
    }
}

/// The last segment of a repo path.
pub(super) fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The directory of a repo path, `""` at the root.
pub(super) fn dirname(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// `dir/rest`, or `rest` when `dir` is the root.
pub(super) fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() {
        rest.to_owned()
    } else if rest.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}/{rest}")
    }
}

/// `rel` (with `.` and `..` segments) applied to `dir`; `None` when it leaves the repo.
pub(super) fn join_norm(dir: &str, rel: &str) -> Option<String> {
    let mut segs: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            s => segs.push(s),
        }
    }
    Some(segs.join("/"))
}

/// The directory prefixes of `path`'s directory, root (`""`) first, the directory itself last.
pub(super) fn ancestors(path: &str) -> Vec<String> {
    let dir = dirname(path);
    let mut out = vec![String::new()];
    if dir.is_empty() {
        return out;
    }
    let mut cur = String::new();
    for seg in dir.split('/') {
        cur = join(&cur, seg);
        out.push(cur.clone());
    }
    out
}

/// Files directly in `dir` (not in its subdirectories), in path order.
pub(super) fn files_in<'a>(all: &'a BTreeSet<String>, dir: &str) -> Vec<&'a str> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    all.range(prefix.clone()..)
        .take_while(|p| p.starts_with(&prefix))
        .filter(|p| !p[prefix.len()..].contains('/'))
        .map(String::as_str)
        .collect()
}

pub(super) fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The identifier at the start of `s` (possibly empty).
pub(super) fn ident_prefix(s: &str) -> &str {
    let end = s
        .char_indices()
        .find(|&(_, c)| !is_ident_char(c))
        .map_or(s.len(), |(i, _)| i);
    &s[..end]
}
