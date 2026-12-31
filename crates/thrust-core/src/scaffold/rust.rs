//! Rust scaffold code generation: contract items, `todo!` stubs, append-only `mod` lines and
//! ignored placeholder tests from a plan's `interfaces.spec` and criteria. Pure: file contents
//! come from the caller's `read`.
//!
//! The ops never write a whole existing file (an existing file only gets `Append` ops), never
//! touch a `Cargo.toml`, and [`super::ops::apply`] of them twice equals applying them once.
//! Where a module file lives and which file declares it follow [`super::locate`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::locate::declaring_parent;
use super::ops::{last_mod_line, mod_line};
use super::sig::{SigError, SigKind, is_ident, is_keyword, parse_sig};
use super::{FileOp, OpKind, RepoView, Role, ScaffoldError, ScaffoldPlan};
use crate::plan::{InterfaceSpec, PlanFile, SpecKind};

/// The marker every generated stub and placeholder carries.
pub const MARKER: &str = "thrust-scaffold";

/// The attribute line put before generated items in a binary crate.
const BIN_ALLOW: &str = "#[allow(dead_code)] // thrust-scaffold\n";

#[derive(Default)]
struct NewFile {
    role: Option<Role>,
    mods: Vec<String>,
    items: Vec<(Option<String>, String)>,
}

impl NewFile {
    fn push(&mut self, role: Role, owner: Option<String>, text: String) {
        self.role.get_or_insert(role);
        if !self.items.iter().any(|(_, t)| *t == text) {
            self.items.push((owner, text));
        }
    }
}

/// The source root of `path` (the directory of its last `src` segment) and the path below it.
fn split_src(path: &str) -> Option<(&str, &str)> {
    match path.rfind("/src/") {
        Some(i) => Some((&path[..i + 4], &path[i + 5..])),
        None => Some(("src", path.strip_prefix("src/")?)),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// Whether `at` belongs to a binary crate: under `src/bin`, or a crate with `main.rs` and no
/// `lib.rs`.
fn is_bin(files: &BTreeSet<String>, at: &str) -> bool {
    let Some((root, rel)) = split_src(at) else {
        return false;
    };
    rel.starts_with("bin/")
        || rel == "main.rs"
        || (!files.contains(&join(root, "lib.rs")) && files.contains(&join(root, "main.rs")))
}

fn safe_path(p: &str) -> bool {
    let b = p.as_bytes();
    !(p.is_empty()
        || p.starts_with('/')
        || (b.len() >= 2 && b[1] == b':')
        || p.split('/').any(|s| s == ".." || s.is_empty())
        || p.rsplit('/').next() == Some("Cargo.toml"))
}

fn quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Whether `text` already has an item called `name`.
fn has_item(text: &str, name: &str) -> bool {
    ["fn", "struct", "enum", "trait", "type"].iter().any(|w| {
        let pat = format!("{w} {name}");
        text.match_indices(&pat).any(|(i, _)| {
            let before_ok = i == 0
                || !text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            let after_ok = !text[i + pat.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            before_ok && after_ok
        })
    })
}

/// `sig` (a `pub fn` head) with each non-`self` parameter pattern replaced by `_`.
fn underscore_params(sig: &str, params: &[(String, String)]) -> Option<String> {
    let b = sig.as_bytes();
    // The `fn` keyword at a word boundary.
    let fn_at = (0..b.len().saturating_sub(1)).find(|&i| {
        &b[i..i + 2] == b"fn"
            && (i == 0 || b[i - 1].is_ascii_whitespace())
            && b.get(i + 2).is_some_and(|c| c.is_ascii_whitespace())
    })?;
    let mut i = fn_at + 2;
    while i < b.len() && b[i] != b'(' && b[i] != b'<' {
        i += 1;
    }
    if i < b.len() && b[i] == b'<' {
        let mut depth = 0i32;
        while i < b.len() {
            match b[i] {
                b'<' => depth += 1,
                b'>' if i == 0 || b[i - 1] != b'-' => {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        while i < b.len() && b[i] != b'(' {
            i += 1;
        }
    }
    if i >= b.len() {
        return None;
    }
    let open = i;
    let mut depth = 0i32;
    let mut close = None;
    for (j, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let ps: Vec<String> = params
        .iter()
        .map(|(pat, ty)| {
            if ty.is_empty() {
                pat.clone()
            } else if pat
                .split_whitespace()
                .any(|w| w.trim_start_matches('&') == "self")
            {
                format!("{pat}: {ty}")
            } else {
                format!("_: {ty}")
            }
        })
        .collect();
    Some(format!(
        "{}({}){}",
        &sig[..open],
        ps.join(", "),
        &sig[close + 1..]
    ))
}

fn fields_body(spec: &InterfaceSpec) -> String {
    if spec.fields.is_empty() {
        return " {}".to_owned();
    }
    let mut s = " {\n".to_owned();
    for f in &spec.fields {
        s.push_str(&format!("    pub {}: {},\n", f.name, f.ty));
    }
    s.push('}');
    s
}

/// The item text for `spec` and its owner, or `None` when there is nothing to generate.
fn render(
    spec: &InterfaceSpec,
    bin: bool,
) -> Result<Option<(Option<String>, String)>, ScaffoldError> {
    let allow = if bin { BIN_ALLOW } else { "" };
    let Some(raw) = spec.sig.as_deref() else {
        let text = match spec.kind {
            SpecKind::Type if is_ident(&spec.name) && !is_keyword(&spec.name) => {
                format!("pub struct {}{}", spec.name, fields_body(spec))
            }
            SpecKind::Trait if is_ident(&spec.name) && !is_keyword(&spec.name) => {
                format!("pub trait {} {{}}", spec.name)
            }
            _ => return Ok(None),
        };
        return Ok(Some((None, format!("{allow}{text}\n"))));
    };
    let parsed = parse_sig(raw).map_err(ScaffoldError::Sig)?;
    let mut sig = raw.trim();
    if let Some(s) = sig.strip_suffix(';') {
        sig = s.trim_end();
    }
    let text = match parsed.kind {
        SigKind::Fn => {
            let Some(key) = spec.implementer.as_deref() else {
                return Ok(None);
            };
            let Some(head) = underscore_params(sig, &parsed.params) else {
                return Ok(None);
            };
            return Ok(Some((
                Some(key.to_owned()),
                format!(
                    "{allow}{head} {{\n    todo!(\"{MARKER}:{}\")\n}}\n",
                    quote(key)
                ),
            )));
        }
        SigKind::Struct | SigKind::Enum if parsed.has_body => {
            if !spec.fields.is_empty() {
                return Err(ScaffoldError::Sig(SigError(format!(
                    "`{}`: give `fields` or a body in `sig`, not both",
                    spec.name
                ))));
            }
            // A tuple struct ends in `;`, a braced body does not.
            let end = if sig.ends_with('}') { "" } else { ";" };
            format!("{sig}{end}")
        }
        SigKind::Struct => format!("{sig}{}", fields_body(spec)),
        SigKind::Enum | SigKind::Trait => format!("{sig} {{}}"),
        SigKind::Type => format!("{sig};"),
    };
    Ok(Some((None, format!("{allow}{text}\n"))))
}

/// The `name` of the `[package]` section of a Cargo manifest.
fn package_name(toml: &str) -> Option<String> {
    let mut in_pkg = false;
    for line in toml.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_pkg = t == "[package]";
            continue;
        }
        if !in_pkg {
            continue;
        }
        if let Some(rest) = t.strip_prefix("name") {
            let v = rest.trim_start().strip_prefix('=')?.trim();
            return Some(v.trim_matches('"').trim_matches('\'').to_owned());
        }
    }
    None
}

/// The directory of the package called `krate`.
fn crate_dir(
    repo: &RepoView,
    read: &dyn Fn(&str) -> Option<String>,
    krate: &str,
) -> Option<String> {
    let manifests = repo
        .files
        .iter()
        .filter(|f| *f == "Cargo.toml" || f.ends_with("/Cargo.toml"));
    for m in manifests {
        if read(m).and_then(|t| package_name(&t)).as_deref() == Some(krate) {
            return Some(
                m.trim_end_matches("Cargo.toml")
                    .trim_end_matches('/')
                    .to_owned(),
            );
        }
    }
    let guess = format!("crates/{krate}");
    repo.files
        .contains(&format!("{guess}/Cargo.toml"))
        .then_some(guess)
}

/// `(crate, test file, test name)` of `cargo test -p <crate> --test <file> <name>`.
pub fn parse_test_cmd(cmd: &str) -> Option<(String, String, String)> {
    let mut w = cmd.split_whitespace();
    if w.next()? != "cargo" || w.next()? != "test" {
        return None;
    }
    let (mut krate, mut file, mut name) = (None, None, None);
    while let Some(t) = w.next() {
        match t {
            "-p" | "--package" => krate = w.next().map(str::to_owned),
            "--test" => file = w.next().map(str::to_owned),
            "--" => break,
            "-F" | "--features" | "--target" | "--manifest-path" | "-j" | "--jobs"
            | "--profile" | "--bin" | "--example" | "--bench" | "--target-dir" => {
                w.next();
            }
            _ if t.starts_with("--package=") => krate = Some(t[10..].to_owned()),
            _ if t.starts_with("--test=") => file = Some(t[7..].to_owned()),
            _ if t.starts_with('-') => {}
            _ if name.is_none() => name = Some(t.to_owned()),
            _ => {}
        }
    }
    let (krate, file, name) = (krate?, file?, name?);
    let file_ok = !file.is_empty()
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    (file_ok && is_ident(&name) && !is_keyword(&name)).then_some((krate, file, name))
}

/// The scaffold of `plan` over `repo`, reading existing files through `read`.
pub fn generate(
    plan: &PlanFile,
    repo: &RepoView,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<ScaffoldPlan, ScaffoldError> {
    let existing: BTreeSet<String> = repo.files.iter().map(|f| f.replace('\\', "/")).collect();
    let mut created: BTreeMap<String, NewFile> = BTreeMap::new();
    let mut appends: Vec<FileOp> = Vec::new();
    let mut seen_appends: BTreeSet<(String, String)> = BTreeSet::new();
    let mut push_append = |appends: &mut Vec<FileOp>,
                           path: &str,
                           role: Role,
                           owner: Option<String>,
                           content: String| {
        if seen_appends.insert((path.to_owned(), content.clone())) {
            appends.push(FileOp {
                path: path.to_owned(),
                kind: OpKind::Append,
                role,
                content,
                owner,
            });
        }
    };

    // Contract items and stubs.
    for task in &plan.tasks {
        for spec in task.interface_spec() {
            if !matches!(spec.kind, SpecKind::Fn | SpecKind::Type | SpecKind::Trait) {
                continue;
            }
            let Some(at) = spec.at.as_deref().map(|a| a.replace('\\', "/")) else {
                continue;
            };
            if !safe_path(&at) || !at.ends_with(".rs") {
                continue;
            }
            let Some((owner, text)) = render(&spec, is_bin(&existing, &at))? else {
                continue;
            };
            if existing.contains(&at) {
                let cur = read(&at).unwrap_or_default();
                if has_item(&cur, &spec.name) {
                    continue;
                }
                push_append(&mut appends, &at, Role::Source, owner, format!("\n{text}"));
            } else {
                created
                    .entry(at)
                    .or_default()
                    .push(Role::Source, owner, text);
            }
        }
    }

    // Module lines for new source files.
    let mut queue: VecDeque<String> = created.keys().cloned().collect();
    let mut mod_appends: Vec<FileOp> = Vec::new();
    while let Some(f) = queue.pop_front() {
        let Some((root, rel)) = split_src(&f) else {
            continue;
        };
        let Some(stem) = rel.strip_suffix(".rs") else {
            continue;
        };
        let mut segs: Vec<&str> = stem.split('/').collect();
        if segs.last() == Some(&"mod") {
            segs.pop();
        }
        let Some(name) = segs.pop() else {
            continue;
        };
        if !is_ident(name) || is_keyword(name) || segs.first() == Some(&"bin") {
            continue;
        }
        let all: Vec<String> = existing.iter().chain(created.keys()).cloned().collect();
        let Some(mut parent) = declaring_parent(&all, &f) else {
            continue;
        };
        if !segs.is_empty() {
            let base = join(root, &segs.join("/"));
            let (as_mod, as_file) = (format!("{base}/mod.rs"), format!("{base}.rs"));
            if parent != as_mod && parent != as_file {
                let mod_style = all
                    .iter()
                    .any(|p| p.starts_with(root) && p.ends_with("/mod.rs"));
                parent = if mod_style { as_mod } else { as_file };
            }
        }
        if !existing.contains(&parent) && !created.contains_key(&parent) {
            created.entry(parent.clone()).or_default().role = Some(Role::Module);
            queue.push_back(parent.clone());
        }
        let bin = is_bin(&existing, &f);
        let default_vis = if bin { "" } else { "pub " };
        if let Some(nf) = created.get_mut(&parent) {
            let line = format!("{default_vis}mod {name};\n");
            if !nf.mods.contains(&line) {
                nf.mods.push(line);
            }
        } else {
            let cur = read(&parent).unwrap_or_default();
            let lines: Vec<&str> = cur.lines().collect();
            if lines
                .iter()
                .any(|l| mod_line(l).is_some_and(|(_, n)| n == name))
            {
                continue;
            }
            let vis = last_mod_line(&lines)
                .and_then(|i| mod_line(lines[i]))
                .map_or_else(|| default_vis.to_owned(), |(v, _)| v);
            mod_appends.push(FileOp {
                path: parent,
                kind: OpKind::Append,
                role: Role::Module,
                content: format!("{vis}mod {name};\n"),
                owner: None,
            });
        }
    }
    mod_appends.dedup();

    // Ignored placeholders for criteria tests.
    let mut test_appends: Vec<FileOp> = Vec::new();
    let mut seen_tests: BTreeSet<(String, String)> = BTreeSet::new();
    for task in &plan.tasks {
        for c in task.criteria.iter().flatten() {
            let Some((krate, file, name)) = c.test.as_deref().and_then(parse_test_cmd) else {
                continue;
            };
            let Some(dir) = crate_dir(repo, read, &krate) else {
                continue;
            };
            let path = join(&dir, &format!("tests/{file}.rs"));
            if !safe_path(&path) || !seen_tests.insert((path.clone(), name.clone())) {
                continue;
            }
            let text = format!(
                "#[test]\n#[ignore = \"{MARKER}:{}:{}\"]\nfn {name}() {{}}\n",
                quote(&task.key),
                quote(&c.id)
            );
            if existing.contains(&path) {
                let cur = read(&path).unwrap_or_default();
                if has_item(&cur, &name) {
                    continue;
                }
                push_append(
                    &mut test_appends,
                    &path,
                    Role::Test,
                    Some(task.key.clone()),
                    format!("\n{text}"),
                );
            } else {
                created
                    .entry(path)
                    .or_default()
                    .push(Role::Test, Some(task.key.clone()), text);
            }
        }
    }

    let mut out = ScaffoldPlan::default();
    for (path, nf) in created {
        let role = nf.role.unwrap_or(Role::Source);
        let mut owners: Vec<&Option<String>> = nf.items.iter().map(|(o, _)| o).collect();
        owners.dedup();
        let owner = match owners.as_slice() {
            [o] => (*o).clone(),
            _ => None,
        };
        if role == Role::Source && !nf.items.is_empty() && nf.items.iter().all(|(o, _)| o.is_none())
        {
            out.frozen.push(path.clone());
        }
        let mut content = nf.mods.concat();
        for (_, t) in &nf.items {
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(t);
        }
        out.ops.push(FileOp {
            path,
            kind: OpKind::Create,
            role,
            content,
            owner,
        });
    }
    out.ops.extend(appends);
    out.ops.extend(mod_appends);
    out.ops.extend(test_appends);
    Ok(out)
}
