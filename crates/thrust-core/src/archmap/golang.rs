//! Go: `import "x"`, `import alias "x"` and `import ( ... )` blocks, and exported (capitalized)
//! top-level `func`, `type`, `const` and `var` names, grouped declarations included. Methods
//! are not exports. Comments and multi-line raw strings are skipped.
//!
//! An import path names a package directory. With the nearest `go.mod` above the file at `D`,
//! the path `M/rest` (module `M` unknown here) resolves to `D/rest` for the longest `rest` that
//! is a directory holding non-test `.go` files; the import then points at those files.
//! Standard-library paths are skipped.

use std::collections::BTreeSet;

use super::extract::{Scan, ancestors, files_in, ident_prefix, join};

/// Top-level standard-library packages (and cgo's `C`).
const STD: &[&str] = &[
    "C",
    "archive",
    "bufio",
    "builtin",
    "bytes",
    "cmp",
    "compress",
    "container",
    "context",
    "crypto",
    "database",
    "debug",
    "embed",
    "encoding",
    "errors",
    "expvar",
    "flag",
    "fmt",
    "go",
    "hash",
    "html",
    "image",
    "index",
    "io",
    "iter",
    "log",
    "maps",
    "math",
    "mime",
    "net",
    "os",
    "path",
    "plugin",
    "reflect",
    "regexp",
    "runtime",
    "slices",
    "sort",
    "strconv",
    "strings",
    "sync",
    "syscall",
    "testing",
    "text",
    "time",
    "unicode",
    "unique",
    "unsafe",
    "weak",
];

/// Most files one package import points at, so a huge package cannot flood the graph.
const MAX_PACKAGE_FILES: usize = 32;

pub(super) fn scan(path: &str, text: &str, all: &BTreeSet<String>) -> Scan {
    let mut scan = Scan::default();
    let mut specs: Vec<String> = Vec::new();
    let mut in_comment = false;
    let mut in_raw = false;
    let mut block: Option<&str> = None;
    for raw_line in text.lines() {
        let line = strip_comments(raw_line, &mut in_comment, &mut in_raw);
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(kind) = block {
            if t.starts_with(')') {
                block = None;
            } else if kind == "import" {
                specs.extend(quoted(t));
            } else if raw_line.starts_with('\t') && !raw_line.starts_with("\t\t") {
                push_exported(ident_prefix(t), &mut scan.exports);
            }
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        let word = ident_prefix(t);
        let rest = t[word.len()..].trim_start();
        match word {
            "import" => {
                if rest.starts_with('(') {
                    block = Some("import");
                    specs.extend(quoted(rest));
                    if rest.contains(')') {
                        block = None;
                    }
                } else {
                    specs.extend(quoted(rest));
                }
            }
            "const" | "var" | "type" => {
                if rest.starts_with('(') {
                    if !rest.contains(')') {
                        block = Some("decl");
                    }
                } else {
                    push_exported(ident_prefix(rest), &mut scan.exports);
                }
            }
            "func" if !rest.starts_with('(') => {
                push_exported(ident_prefix(rest), &mut scan.exports);
            }
            _ => {}
        }
    }
    for spec in specs {
        scan.imports.extend(resolve(path, &spec, all));
    }
    scan
}

fn push_exported(name: &str, out: &mut Vec<String>) {
    if name.chars().next().is_some_and(char::is_uppercase) {
        out.push(name.to_owned());
    }
}

/// The first `"..."` string on the line.
fn quoted(s: &str) -> Option<String> {
    let start = s.find('"')? + 1;
    let len = s[start..].find('"')?;
    Some(s[start..start + len].to_owned())
}

/// The line without `//` and `/* */` comments, tracking block comments and backtick raw
/// strings across lines (a line inside a raw string is dropped).
fn strip_comments(line: &str, in_comment: &mut bool, in_raw: &mut bool) -> String {
    let mut out = String::new();
    let c: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut quote = false;
    while i < c.len() {
        let next = c.get(i + 1).copied();
        if *in_comment {
            if c[i] == '*' && next == Some('/') {
                *in_comment = false;
                i += 1;
            }
            i += 1;
            continue;
        }
        if *in_raw {
            if c[i] == '`' {
                *in_raw = false;
            }
            i += 1;
            continue;
        }
        match c[i] {
            '\\' if quote => {
                out.push(c[i]);
                i += 1;
            }
            '"' => quote = !quote,
            '`' if !quote => {
                *in_raw = true;
                i += 1;
                continue;
            }
            '/' if !quote && next == Some('/') => break,
            '/' if !quote && next == Some('*') => {
                *in_comment = true;
                i += 2;
                continue;
            }
            _ => {}
        }
        if let Some(&ch) = c.get(i) {
            out.push(ch);
        }
        i += 1;
    }
    out
}

fn resolve(path: &str, spec: &str, all: &BTreeSet<String>) -> Vec<String> {
    let segs: Vec<&str> = spec.split('/').filter(|s| !s.is_empty()).collect();
    let Some(first) = segs.first() else {
        return Vec::new();
    };
    if !first.contains('.') && STD.contains(first) {
        return Vec::new();
    }
    let module_dir = ancestors(path)
        .into_iter()
        .rev()
        .find(|d| all.contains(&join(d, "go.mod")))
        .unwrap_or_default();
    for k in 1..segs.len() {
        let dir = join(&module_dir, &segs[k..].join("/"));
        let files: Vec<String> = files_in(all, &dir)
            .into_iter()
            .filter(|f| f.ends_with(".go") && !f.ends_with("_test.go"))
            .take(MAX_PACKAGE_FILES)
            .map(str::to_owned)
            .collect();
        if !files.is_empty() {
            return files;
        }
    }
    Vec::new()
}
