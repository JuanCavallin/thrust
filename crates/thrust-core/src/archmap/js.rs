//! TypeScript and JavaScript: a small tokenizer (comments, strings, templates and regex
//! literals skipped) and token patterns for `import ... from '...'`, `import '...'`,
//! `import('...')`, `require('...')`, `export ... from '...'` and exported declarations.
//!
//! Relative specifiers resolve with extension and `index` lookup (`./a` finds `a.ts`,
//! `a/index.tsx`; `./a.js` also finds `a.ts`); `@/x` and `~/x` map to the package's `src`.
//! Bare package specifiers are left to the manifests.

use std::collections::BTreeSet;

use super::extract::{Scan, dirname, join, join_norm};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Punct(char),
}

fn is_js_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// After these tokens a `/` starts a regex literal, not a division.
fn regex_allowed(prev: Option<&Tok>) -> bool {
    match prev {
        None => true,
        Some(Tok::Punct(c)) => !matches!(c, ')' | ']' | '}'),
        Some(Tok::Ident(w)) => matches!(
            w.as_str(),
            "return"
                | "typeof"
                | "case"
                | "do"
                | "else"
                | "in"
                | "of"
                | "new"
                | "delete"
                | "void"
                | "throw"
                | "yield"
                | "await"
                | "instanceof"
        ),
        Some(Tok::Str(_)) => false,
    }
}

fn lex(text: &str) -> Vec<Tok> {
    let c: Vec<char> = text.chars().collect();
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && next == Some('/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
        } else if ch == '\'' || ch == '"' {
            let mut s = String::new();
            i += 1;
            while i < c.len() && c[i] != ch && c[i] != '\n' {
                if c[i] == '\\' {
                    i += 1;
                }
                if let Some(&x) = c.get(i) {
                    s.push(x);
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if ch == '`' {
            // Template literal: skipped whole, `${...}` included.
            i += 1;
            let mut depth = 0u32;
            while i < c.len() {
                match c[i] {
                    '\\' => i += 1,
                    '$' if depth == 0 && c.get(i + 1) == Some(&'{') => {
                        depth = 1;
                        i += 1;
                    }
                    '{' if depth > 0 => depth += 1,
                    '}' if depth > 0 => depth -= 1,
                    '`' if depth == 0 => break,
                    _ => {}
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(String::new()));
        } else if ch == '/' && regex_allowed(out.last()) {
            let start = i;
            i += 1;
            let mut class = false;
            let mut closed = false;
            while i < c.len() && c[i] != '\n' {
                match c[i] {
                    '\\' => i += 1,
                    '[' => class = true,
                    ']' => class = false,
                    '/' if !class => {
                        closed = true;
                        break;
                    }
                    _ => {}
                }
                i += 1;
            }
            if closed {
                i += 1;
                out.push(Tok::Str(String::new()));
            } else {
                i = start + 1;
                out.push(Tok::Punct('/'));
            }
        } else if is_js_ident(ch) {
            let start = i;
            while i < c.len() && is_js_ident(c[i]) {
                i += 1;
            }
            out.push(Tok::Ident(c[start..i].iter().collect()));
        } else {
            out.push(Tok::Punct(ch));
            i += 1;
        }
    }
    out
}

pub(super) fn scan(path: &str, text: &str, all: &BTreeSet<String>) -> Scan {
    let toks = lex(text);
    let mut scan = Scan::default();
    let ident = |i: usize, w: &str| matches!(toks.get(i), Some(Tok::Ident(x)) if x == w);
    let punct = |i: usize, p: char| toks.get(i) == Some(&Tok::Punct(p));
    let string = |i: usize| match toks.get(i) {
        Some(Tok::Str(s)) => Some(s.as_str()),
        _ => None,
    };
    let mut specs: Vec<&str> = Vec::new();
    for i in 0..toks.len() {
        let after_dot = i > 0 && punct(i - 1, '.');
        let Some(Tok::Ident(word)) = toks.get(i) else {
            continue;
        };
        match word.as_str() {
            "from" if !after_dot => specs.extend(string(i + 1)),
            "import" | "require" if !after_dot => {
                if word == "import" {
                    specs.extend(string(i + 1));
                }
                if punct(i + 1, '(') {
                    specs.extend(string(i + 2));
                }
            }
            "export" if !after_dot => export_names(&toks, i + 1, &mut scan.exports),
            "exports" => {
                let commonjs = !after_dot || (i >= 2 && ident(i - 2, "module"));
                if commonjs && punct(i + 1, '.') {
                    if let Some(Tok::Ident(name)) = toks.get(i + 2)
                        && punct(i + 3, '=')
                        && !punct(i + 4, '=')
                    {
                        scan.exports.push(name.clone());
                    }
                } else if i >= 2 && after_dot && ident(i - 2, "module") && punct(i + 1, '=') {
                    scan.exports.push("default".to_owned());
                }
            }
            _ => {}
        }
    }
    for spec in specs {
        scan.imports.extend(resolve(path, spec, all));
    }
    scan
}

/// The names an `export` at `toks[i..]` declares.
fn export_names(toks: &[Tok], mut i: usize, out: &mut Vec<String>) {
    let word = |i: usize| match toks.get(i) {
        Some(Tok::Ident(x)) => Some(x.as_str()),
        _ => None,
    };
    match toks.get(i) {
        Some(Tok::Punct('{')) => {
            i += 1;
            while let Some(tok) = toks.get(i) {
                match tok {
                    Tok::Punct('}') => return,
                    Tok::Ident(name) if name != "type" || word(i + 1).is_none() => {
                        if word(i + 1) == Some("as") {
                            if let Some(alias) = word(i + 2) {
                                out.push(alias.to_owned());
                            }
                            i += 3;
                            continue;
                        }
                        out.push(name.clone());
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        Some(Tok::Punct('*')) => {
            if word(i + 1) == Some("as")
                && let Some(ns) = word(i + 2)
            {
                out.push(ns.to_owned());
            }
        }
        Some(Tok::Punct('=')) => out.push("default".to_owned()),
        Some(Tok::Ident(_)) => loop {
            match word(i) {
                Some("default") => {
                    out.push("default".to_owned());
                    return;
                }
                Some("declare" | "async" | "abstract") => i += 1,
                Some("const") if word(i + 1) == Some("enum") => i += 1,
                Some("type") if toks.get(i + 1) == Some(&Tok::Punct('{')) => {
                    return export_names(toks, i + 1, out);
                }
                Some(
                    "function" | "class" | "interface" | "type" | "enum" | "const" | "let" | "var"
                    | "namespace" | "module",
                ) => {
                    i += 1;
                    if toks.get(i) == Some(&Tok::Punct('*')) {
                        i += 1;
                    }
                    if let Some(name) = word(i) {
                        out.push(name.to_owned());
                    }
                    return;
                }
                _ => return,
            }
        },
        _ => {}
    }
}

/// Extensions tried, in order, for an extensionless specifier.
const EXTS: [&str; 9] = ["ts", "tsx", "d.ts", "js", "jsx", "mjs", "cjs", "mts", "cts"];

fn resolve(path: &str, spec: &str, all: &BTreeSet<String>) -> Option<String> {
    let spec = spec.split(['?', '#']).next().unwrap_or(spec);
    let base = if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
        join_norm(dirname(path), spec)?
    } else {
        let rest = spec
            .strip_prefix("@/")
            .or_else(|| spec.strip_prefix("~/"))?;
        join_norm(&package_src(path), rest)?
    };
    if base.is_empty() {
        return None;
    }
    if all.contains(&base) {
        return Some(base);
    }
    for (js, ts) in [("js", "ts"), ("jsx", "tsx"), ("mjs", "mts"), ("cjs", "cts")] {
        if let Some(stem) = base.strip_suffix(js).filter(|s| s.ends_with('.')) {
            let p = format!("{stem}{ts}");
            if all.contains(&p) {
                return Some(p);
            }
        }
    }
    EXTS.iter()
        .map(|e| format!("{base}.{e}"))
        .chain(EXTS.iter().map(|e| join(&base, &format!("index.{e}"))))
        .find(|p| all.contains(p))
}

/// The `src` directory of the package holding `path` (its first `src` segment), else `src`.
fn package_src(path: &str) -> String {
    let mut prefix = String::new();
    for seg in dirname(path).split('/') {
        prefix = join(&prefix, seg);
        if seg == "src" {
            return prefix;
        }
    }
    "src".to_owned()
}
