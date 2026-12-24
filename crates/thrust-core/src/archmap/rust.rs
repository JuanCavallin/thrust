//! Rust: `use` trees, `mod x;`, inline `crate::`/`super::` paths and module-level `pub` items.
//! Comments, string and char literals are blanked first; `#[cfg(test)]` items are skipped and
//! do not count toward size.
//!
//! Paths resolve against the crate's source root: the directory of the last `src` segment, or
//! the file's own directory for crate roots outside `src` (`tests/x.rs`, `build.rs`) and for
//! binaries in `src/bin`. Other workspace crates resolve by name to `<dir>/src/lib.rs` under a
//! few conventional parents.

use std::collections::BTreeSet;

use super::extract::{Scan, dirname, ident_prefix, is_ident_char, join};

pub(super) fn scan(path: &str, text: &str, all: &BTreeSet<String>) -> Scan {
    let lines = code_lines(text);
    let ctx = Ctx::new(path, all);
    let mut scan = Scan {
        skip: vec![false; lines.len()],
        ..Scan::default()
    };
    let mut depth: i64 = 0;
    // Inline `mod name {`: the name and the depth of its contents.
    let mut inline: Vec<(String, i64)> = Vec::new();
    let mut skip_until: Option<i64> = None;
    let mut pending_test = false;
    let mut test_header = false;
    let mut use_buf: Option<String> = None;
    let mut use_exported = false;
    let mut seen_item = false;

    for (i, code) in lines.iter().enumerate() {
        let before = depth;
        while inline.last().is_some_and(|(_, d)| *d > before) {
            inline.pop();
        }
        for c in code.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if let Some(d) = skip_until {
            scan.skip[i] = true;
            if depth <= d {
                skip_until = None;
            }
            continue;
        }
        if test_header {
            // A `#[cfg(test)]` item whose `{` or `;` is on a later line.
            scan.skip[i] = true;
            if depth > before {
                skip_until = Some(before);
                test_header = false;
            } else if code.contains(';') || code.contains('}') {
                test_header = false;
            }
            continue;
        }
        let cur: Vec<String> = ctx
            .module
            .iter()
            .cloned()
            .chain(inline.iter().map(|(n, _)| n.clone()))
            .collect();
        if let Some(buf) = use_buf.as_mut() {
            buf.push(' ');
            buf.push_str(code.trim());
            if buf.contains(';') {
                let buf = use_buf.take().unwrap_or_default();
                for segs in expand_use(&buf) {
                    if use_exported && !buf.contains('*') {
                        scan.exports.extend(segs.last().cloned());
                    }
                    scan.imports.extend(ctx.resolve(&segs, &cur));
                }
            }
            continue;
        }

        let (attrs, rest) = split_attrs(code.trim());
        for attr in &attrs {
            if is_cfg_test(attr) {
                if attr.starts_with("#!") && !seen_item {
                    scan.test_file = true;
                } else {
                    pending_test = true;
                }
            }
        }
        if rest.is_empty() {
            if pending_test {
                scan.skip[i] = true;
            }
            continue;
        }
        seen_item = true;
        if pending_test {
            pending_test = false;
            scan.skip[i] = true;
            if depth > before {
                skip_until = Some(before);
            } else if !rest.contains(';') && !rest.contains('}') {
                test_header = true;
            }
            continue;
        }

        let (plain_pub, item) = strip_vis(rest);
        let module_scope = inline.last().map_or(0, |(_, d)| *d);
        if let Some(tree) = item.strip_prefix("use ") {
            if tree.contains(';') {
                for segs in expand_use(tree) {
                    if plain_pub && before == module_scope && !tree.contains('*') {
                        scan.exports.extend(segs.last().cloned());
                    }
                    scan.imports.extend(ctx.resolve(&segs, &cur));
                }
            } else {
                use_buf = Some(tree.to_owned());
                use_exported = plain_pub && before == module_scope;
            }
            continue;
        }
        if let Some(after) = item.strip_prefix("mod ") {
            let name = ident_prefix(after.trim_start());
            let tail = after.trim_start()[name.len()..].trim_start();
            if !name.is_empty() {
                if tail.starts_with(';') {
                    let mut segs = cur.clone();
                    segs.push(name.to_owned());
                    if let Some(p) = ctx.module_file(&ctx.root, &segs) {
                        scan.imports.push(p);
                    }
                } else if depth > before {
                    inline.push((name.to_owned(), before + 1));
                }
            }
        } else if plain_pub
            && before == module_scope
            && let Some(name) = item_name(item)
        {
            scan.exports.push(name.to_owned());
        }
        for segs in inline_paths(rest) {
            scan.imports.extend(ctx.resolve(&segs, &cur));
        }
    }
    scan
}

/// Where a file sits in its crate.
struct Ctx<'a> {
    all: &'a BTreeSet<String>,
    /// The crate's source root directory.
    root: String,
    /// The crate root file (`lib.rs`, `main.rs` or the file itself).
    root_file: String,
    /// The file's module path below the root.
    module: Vec<String>,
}

impl<'a> Ctx<'a> {
    fn new(path: &str, all: &'a BTreeSet<String>) -> Ctx<'a> {
        let src = match path.rfind("/src/") {
            Some(i) => Some((&path[..i + 4], &path[i + 5..])),
            None => path.strip_prefix("src/").map(|rel| ("src", rel)),
        };
        // A crate root outside `src`, or a binary in `src/bin`: modules sit beside the file.
        let (root, rel) = match src {
            Some((root, rel)) if !rel.starts_with("bin/") => (root, rel),
            _ => {
                return Ctx {
                    all,
                    root: dirname(path).to_owned(),
                    root_file: path.to_owned(),
                    module: Vec::new(),
                };
            }
        };
        let stem = rel.strip_suffix(".rs").unwrap_or(rel);
        let mut module: Vec<String> = stem.split('/').map(str::to_owned).collect();
        if module.last().is_some_and(|m| m == "mod") || matches!(stem, "lib" | "main") {
            module.pop();
        }
        let root_file = ["lib.rs", "main.rs"]
            .iter()
            .map(|f| join(root, f))
            .find(|f| all.contains(f))
            .unwrap_or_else(|| path.to_owned());
        Ctx {
            all,
            root: root.to_owned(),
            root_file,
            module,
        }
    }

    /// `root/a/b.rs` or `root/a/b/mod.rs` for module path `[a, b]`.
    fn module_file(&self, root: &str, segs: &[String]) -> Option<String> {
        if segs.is_empty() {
            return None;
        }
        let base = join(root, &segs.join("/"));
        [format!("{base}.rs"), format!("{base}/mod.rs")]
            .into_iter()
            .find(|p| self.all.contains(p))
    }

    /// The deepest module file along `segs` below `root`, else the crate root file.
    fn resolve_in(&self, root: &str, root_file: &str, segs: &[String]) -> Option<String> {
        for k in (1..=segs.len()).rev() {
            if let Some(p) = self.module_file(root, &segs[..k]) {
                return Some(p);
            }
        }
        self.all.contains(root_file).then(|| root_file.to_owned())
    }

    /// A `use` path or inline path as seen from module `cur`.
    fn resolve(&self, segs: &[String], cur: &[String]) -> Option<String> {
        let first = segs.first()?.as_str();
        match first {
            "crate" => self.resolve_in(&self.root, &self.root_file, &segs[1..]),
            "self" => {
                let path: Vec<String> = cur.iter().chain(&segs[1..]).cloned().collect();
                self.resolve_in(&self.root, &self.root_file, &path)
            }
            "super" => {
                let mut base = cur.to_vec();
                let mut i = 0;
                while segs.get(i).is_some_and(|s| s == "super") {
                    base.pop()?;
                    i += 1;
                }
                base.extend(segs[i..].iter().cloned());
                self.resolve_in(&self.root, &self.root_file, &base)
            }
            "std" | "core" | "alloc" | "proc_macro" | "test" => None,
            _ => {
                let mut local = cur.to_vec();
                local.push(first.to_owned());
                if self.module_file(&self.root, &local).is_some() {
                    let path: Vec<String> = cur.iter().chain(segs).cloned().collect();
                    return self.resolve_in(&self.root, &self.root_file, &path);
                }
                let lib_root = self.crate_root(first)?;
                let lib = join(&lib_root, "lib.rs");
                self.resolve_in(&lib_root, &lib, &segs[1..])
            }
        }
    }

    /// The `src` directory of a workspace crate named `name` (`_` or `-`), if one is found
    /// under the repo root or a conventional parent.
    fn crate_root(&self, name: &str) -> Option<String> {
        let dashed = name.replace('_', "-");
        let names = if dashed == name {
            vec![name.to_owned()]
        } else {
            vec![dashed, name.to_owned()]
        };
        for parent in [
            "crates",
            "",
            "lib",
            "libs",
            "packages",
            "components",
            "modules",
        ] {
            for n in &names {
                let src = join(&join(parent, n), "src");
                if self.all.contains(&join(&src, "lib.rs")) {
                    return Some(src);
                }
            }
        }
        None
    }
}

/// `text` line by line with comments removed and string and char literal contents blanked
/// (`"..."` becomes `""`, `'x'` becomes `' '`), so braces and keywords inside them are not
/// seen. Block comments nest; strings and raw strings may span lines.
pub(super) fn code_lines(text: &str) -> Vec<String> {
    lex_lines(text).into_iter().map(|(code, _)| code).collect()
}

/// Per line: its code as in [`code_lines`], and whether it holds only a `//` comment.
pub(super) fn lex_lines(text: &str) -> Vec<(String, bool)> {
    #[derive(Clone, Copy)]
    enum St {
        Code,
        Block(u32),
        Str,
        Raw(usize),
    }
    let mut st = St::Code;
    let mut out = Vec::new();
    for line in text.lines() {
        let comment = matches!(st, St::Code) && line.trim_start().starts_with("//");
        let c: Vec<char> = line.chars().collect();
        let mut s = String::new();
        let mut i = 0;
        while i < c.len() {
            let next = c.get(i + 1).copied();
            match st {
                St::Block(d) => {
                    if c[i] == '*' && next == Some('/') {
                        st = if d <= 1 { St::Code } else { St::Block(d - 1) };
                        i += 2;
                    } else if c[i] == '/' && next == Some('*') {
                        st = St::Block(d + 1);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                St::Str => {
                    if c[i] == '\\' {
                        i += 2;
                    } else {
                        if c[i] == '"' {
                            s.push('"');
                            st = St::Code;
                        }
                        i += 1;
                    }
                }
                St::Raw(h) => {
                    if c[i] == '"'
                        && c.len() >= i + 1 + h
                        && c[i + 1..i + 1 + h].iter().all(|&x| x == '#')
                    {
                        s.push('"');
                        st = St::Code;
                        i += 1 + h;
                    } else {
                        i += 1;
                    }
                }
                St::Code => {
                    let ch = c[i];
                    let prev_ident = i > 0 && is_ident_char(c[i - 1]);
                    if ch == '/' && next == Some('/') {
                        break;
                    }
                    if ch == '/' && next == Some('*') {
                        st = St::Block(1);
                        i += 2;
                        continue;
                    }
                    if ch == '"' {
                        s.push('"');
                        st = St::Str;
                        i += 1;
                        continue;
                    }
                    if !prev_ident && (ch == 'r' || (ch == 'b' && next == Some('r'))) {
                        let mut j = if ch == 'b' { i + 2 } else { i + 1 };
                        let mut hashes = 0;
                        while c.get(j) == Some(&'#') {
                            hashes += 1;
                            j += 1;
                        }
                        if c.get(j) == Some(&'"') {
                            s.push('"');
                            st = St::Raw(hashes);
                            i = j + 1;
                            continue;
                        }
                    }
                    if ch == '\'' {
                        if next == Some('\\') {
                            if let Some(end) = (i + 3..c.len().min(i + 14)).find(|&k| c[k] == '\'')
                            {
                                s.push_str("' '");
                                i = end + 1;
                                continue;
                            }
                        } else if c.get(i + 2) == Some(&'\'') {
                            s.push_str("' '");
                            i += 3;
                            continue;
                        }
                    }
                    s.push(ch);
                    i += 1;
                }
            }
        }
        out.push((s, comment));
    }
    out
}

/// Leading `#[...]` / `#![...]` attributes and the rest of the line.
fn split_attrs(line: &str) -> (Vec<&str>, &str) {
    let mut attrs = Vec::new();
    let mut rest = line;
    while rest.starts_with("#[") || rest.starts_with("#![") {
        let mut depth = 0i32;
        let mut end = rest.len();
        for (i, c) in rest.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        attrs.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    (attrs, rest)
}

/// `#[cfg(test)]`, `#[cfg(all(test, ...))]`, not `#[cfg(not(test))]`.
fn is_cfg_test(attr: &str) -> bool {
    let a: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    let inner = a.trim_start_matches("#!").trim_start_matches('#');
    if !inner.starts_with("[cfg(") || a.contains("not(test") {
        return false;
    }
    a.match_indices("test").any(|(i, _)| {
        let before = a[..i].chars().next_back().is_some_and(is_ident_char);
        let after = a[i + 4..].chars().next().is_some_and(is_ident_char);
        !before && !after
    })
}

/// The item after its visibility, and whether that visibility is a plain `pub`.
fn strip_vis(s: &str) -> (bool, &str) {
    let Some(rest) = s.strip_prefix("pub") else {
        return (false, s);
    };
    if rest.starts_with(char::is_whitespace) {
        return (true, rest.trim_start());
    }
    if let Some(r) = rest.strip_prefix('(')
        && let Some(end) = r.find(')')
    {
        return (false, r[end + 1..].trim_start());
    }
    (false, s)
}

/// The name an item declares: `fn`, `struct`, `enum`, `trait`, `type`, `const`, `static` or
/// `union`, after qualifiers such as `async`, `unsafe`, `const fn` and `extern ""`.
fn item_name(item: &str) -> Option<&str> {
    let mut rest = item;
    loop {
        let word = ident_prefix(rest);
        let after = rest[word.len()..].trim_start();
        match word {
            "async" | "unsafe" | "default" | "auto" => rest = after,
            "extern" => rest = after.trim_start_matches("\"\"").trim_start(),
            "const" if ident_prefix(after) == "fn" || ident_prefix(after) == "unsafe" => {
                rest = after;
            }
            "static" if ident_prefix(after) == "mut" => {
                let name = ident_prefix(after[3..].trim_start());
                return (!name.is_empty()).then_some(name);
            }
            "fn" | "struct" | "enum" | "trait" | "type" | "const" | "static" | "union" => {
                let name = ident_prefix(after);
                return (!name.is_empty() && name != "_").then_some(name);
            }
            _ => return None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Path,
    Open,
    Close,
    Comma,
    Star,
    End,
}

fn use_tokens(s: &str) -> Vec<Tok> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            ':' if c.get(i + 1) == Some(&':') => {
                out.push(Tok::Path);
                i += 2;
            }
            '{' => {
                out.push(Tok::Open);
                i += 1;
            }
            '}' => {
                out.push(Tok::Close);
                i += 1;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            ';' => break,
            ch if is_ident_char(ch) || ch == '#' => {
                let start = i;
                while i < c.len() && (is_ident_char(c[i]) || c[i] == '#') {
                    i += 1;
                }
                let word: String = c[start..i].iter().collect();
                out.push(Tok::Ident(word.trim_start_matches("r#").to_owned()));
            }
            _ => i += 1,
        }
    }
    out.push(Tok::End);
    out
}

/// Every path a `use` tree names: `a::{b::C, d as e, self}` gives `a::b::C`, `a::d` and `a`.
/// Glob imports name their module.
pub(super) fn expand_use(tree: &str) -> Vec<Vec<String>> {
    let toks = use_tokens(tree);
    let mut out = Vec::new();
    let mut i = 0;
    use_tree(&toks, &mut i, Vec::new(), &mut out, 0);
    for p in &mut out {
        if p.len() > 1 && p.last().is_some_and(|s| s == "self") {
            p.pop();
        }
    }
    out.retain(|p| !p.is_empty());
    out
}

fn use_tree(
    toks: &[Tok],
    i: &mut usize,
    mut path: Vec<String>,
    out: &mut Vec<Vec<String>>,
    nest: u32,
) {
    if nest > 32 {
        return;
    }
    loop {
        match toks.get(*i).unwrap_or(&Tok::End) {
            Tok::Ident(x) => {
                path.push(x.clone());
                *i += 1;
                if toks.get(*i) == Some(&Tok::Path) {
                    *i += 1;
                    continue;
                }
                if toks.get(*i) == Some(&Tok::Ident("as".to_owned())) {
                    *i += 2;
                }
                out.push(path);
                return;
            }
            Tok::Path => *i += 1,
            Tok::Star => {
                *i += 1;
                out.push(path);
                return;
            }
            Tok::Open => {
                *i += 1;
                loop {
                    match toks.get(*i).unwrap_or(&Tok::End) {
                        Tok::Close => {
                            *i += 1;
                            return;
                        }
                        Tok::End => return,
                        Tok::Comma => *i += 1,
                        _ => {
                            let at = *i;
                            use_tree(toks, i, path.clone(), out, nest + 1);
                            if *i == at {
                                *i += 1;
                            }
                        }
                    }
                }
            }
            Tok::Close | Tok::Comma | Tok::End => return,
        }
    }
}

/// `crate::a::b` and `super::x` paths written inline in code (not `$crate::`).
fn inline_paths(line: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for key in ["crate::", "super::"] {
        for (i, _) in line.match_indices(key) {
            let prev = line[..i].chars().next_back();
            if prev.is_some_and(|c| is_ident_char(c) || c == '$' || c == ':') {
                continue;
            }
            let rest = &line[i..];
            let end = rest
                .char_indices()
                .find(|&(_, c)| !(is_ident_char(c) || c == ':'))
                .map_or(rest.len(), |(j, _)| j);
            let segs: Vec<String> = rest[..end]
                .split("::")
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            out.push(segs);
        }
    }
    out
}
