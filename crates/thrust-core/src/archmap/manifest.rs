//! Package manifests, line-based (no toml crate): `Cargo.toml`, `package.json` (serde_json),
//! `go.mod` / `go.work` and `pyproject.toml`. `deps` are runtime and build dependencies in order
//! of appearance; dev dependencies and Go `// indirect` requirements are left out.

use super::extract::basename;
use super::{Manifest, ManifestKind};

pub(super) fn parse(path: &str, text: &str) -> Option<Manifest> {
    let kind = match basename(path) {
        "Cargo.toml" => ManifestKind::Cargo,
        "package.json" => ManifestKind::Npm,
        "go.mod" | "go.work" => ManifestKind::GoMod,
        "pyproject.toml" => ManifestKind::Pyproject,
        _ => return None,
    };
    let mut m = Manifest {
        path: path.to_owned(),
        kind,
        name: None,
        members: Vec::new(),
        deps: Vec::new(),
        scripts: Vec::new(),
    };
    match kind {
        ManifestKind::Cargo => cargo(text, &mut m),
        ManifestKind::Npm => npm(text, &mut m),
        ManifestKind::GoMod => gomod(text, &mut m),
        ManifestKind::Pyproject => pyproject(text, &mut m),
    }
    dedup(&mut m.deps);
    dedup(&mut m.members);
    Some(m)
}

fn dedup(v: &mut Vec<String>) {
    let mut seen = std::collections::BTreeSet::new();
    v.retain(|x| !x.is_empty() && seen.insert(x.clone()));
}

/// One `key = value` of a TOML file: its table, key and value text (arrays spanning lines
/// joined into one value).
struct Entry {
    table: String,
    key: String,
    value: String,
}

/// The text before a `#` that is outside quotes.
fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '#') => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Bracket depth of `[`/`{` minus `]`/`}` outside quotes.
fn bracket_balance(s: &str) -> i32 {
    let mut quote: Option<char> = None;
    let mut depth = 0;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth -= 1,
            _ => {}
        }
    }
    depth
}

fn toml_entries(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut table = String::new();
    let mut open: Option<Entry> = None;
    for raw in text.lines() {
        let line = strip_toml_comment(raw).trim();
        if let Some(e) = open.as_mut() {
            e.value.push(' ');
            e.value.push_str(line);
            if bracket_balance(&e.value) <= 0 {
                out.extend(open.take());
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            table = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split('.')
                .map(|p| p.trim().trim_matches('"').trim_matches('\''))
                .collect::<Vec<_>>()
                .join(".");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let e = Entry {
            table: table.clone(),
            key: key.trim().trim_matches('"').trim_matches('\'').to_owned(),
            value: value.trim().to_owned(),
        };
        if bracket_balance(&e.value) > 0 {
            open = Some(e);
        } else {
            out.push(e);
        }
    }
    out.extend(open);
    out
}

/// Every quoted string in a TOML value.
fn strings(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<(char, String)> = None;
    for c in value.chars() {
        match cur.as_mut() {
            Some((q, s)) if c == *q => {
                out.push(std::mem::take(s));
                cur = None;
            }
            Some((_, s)) => s.push(c),
            None if c == '"' || c == '\'' => cur = Some((c, String::new())),
            None => {}
        }
    }
    out
}

fn first_string(value: &str) -> Option<String> {
    strings(value).into_iter().next()
}

fn is_cargo_dep_table(table: &str) -> bool {
    matches!(
        table,
        "dependencies" | "build-dependencies" | "workspace.dependencies"
    ) || (table.starts_with("target.")
        && (table.ends_with(".dependencies") || table.ends_with(".build-dependencies")))
}

fn cargo(text: &str, m: &mut Manifest) {
    let mut seen_tables = Vec::new();
    for e in toml_entries(text) {
        if !seen_tables.contains(&e.table) {
            seen_tables.push(e.table.clone());
            // `[dependencies.foo]` declares dependency `foo` as a table.
            for prefix in ["dependencies.", "build-dependencies."] {
                if let Some(dep) = e.table.strip_prefix(prefix) {
                    m.deps.push(dep.to_owned());
                }
            }
        }
        match e.table.as_str() {
            "package" if e.key == "name" => m.name = first_string(&e.value),
            "workspace" if e.key == "members" => m.members.extend(strings(&e.value)),
            t if is_cargo_dep_table(t) => {
                let key = e.key.split('.').next().unwrap_or_default();
                m.deps.push(key.trim().to_owned());
            }
            _ => {}
        }
    }
}

/// The distribution name of a PEP 508 requirement (`requests[socks]>=2; python_version<"4"`).
fn pep508_name(req: &str) -> String {
    req.trim()
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect()
}

fn pyproject(text: &str, m: &mut Manifest) {
    for e in toml_entries(text) {
        match (e.table.as_str(), e.key.as_str()) {
            ("project" | "tool.poetry", "name") => {
                if m.name.is_none() {
                    m.name = first_string(&e.value);
                }
            }
            ("project", "dependencies") => {
                m.deps
                    .extend(strings(&e.value).iter().map(|r| pep508_name(r)));
            }
            ("tool.poetry.dependencies", key) if key != "python" => m.deps.push(key.to_owned()),
            ("project.scripts" | "tool.poetry.scripts", key) => {
                if let Some(target) = first_string(&e.value) {
                    m.scripts.push((key.to_owned(), target));
                }
            }
            ("tool.uv.workspace", "members") => m.members.extend(strings(&e.value)),
            _ => {}
        }
    }
}

fn npm(text: &str, m: &mut Manifest) {
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(text)
    else {
        return;
    };
    let str_list = |v: Option<&serde_json::Value>| -> Vec<String> {
        v.and_then(serde_json::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    m.name = root.get("name").and_then(|v| v.as_str()).map(str::to_owned);
    m.members = match root.get("workspaces") {
        Some(serde_json::Value::Object(w)) => str_list(w.get("packages")),
        other => str_list(other),
    };
    // Keys sorted explicitly: serde_json keeps insertion order when `preserve_order` is on.
    for key in ["dependencies", "peerDependencies", "optionalDependencies"] {
        if let Some(serde_json::Value::Object(deps)) = root.get(key) {
            let mut names: Vec<String> = deps.keys().cloned().collect();
            names.sort();
            m.deps.extend(names);
        }
    }
    if let Some(serde_json::Value::Object(scripts)) = root.get("scripts") {
        for (name, cmd) in scripts {
            if let Some(cmd) = cmd.as_str() {
                m.scripts.push((name.clone(), cmd.to_owned()));
            }
        }
        m.scripts.sort();
    }
}

fn gomod(text: &str, m: &mut Manifest) {
    let mut block: Option<&str> = None;
    for raw in text.lines() {
        let (code, comment) = raw.split_once("//").unwrap_or((raw, ""));
        let line = code.trim();
        if line.is_empty() {
            continue;
        }
        let indirect = comment.trim() == "indirect";
        if let Some(kind) = block {
            if line.starts_with(')') {
                block = None;
                continue;
            }
            directive(kind, line, indirect, m);
            continue;
        }
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        if rest.starts_with('(') {
            block = Some(match word {
                "require" => "require",
                "use" => "use",
                _ => "other",
            });
            continue;
        }
        match word {
            "module" => m.name = Some(rest.trim_matches('"').to_owned()),
            "require" | "use" => directive(word, rest, indirect, m),
            _ => {}
        }
    }
}

fn directive(kind: &str, args: &str, indirect: bool, m: &mut Manifest) {
    let first = args
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches('"');
    match kind {
        "require" if !indirect => m.deps.push(first.to_owned()),
        "use" => {
            let dir = first.trim_start_matches("./").trim_end_matches('/');
            m.members
                .push(if dir.is_empty() { "." } else { dir }.to_owned());
        }
        _ => {}
    }
}
