//! Where a new interface's file belongs in the repo. Pure.
//!
//! Contract: the module exists so the locate task adds to it without touching `mod.rs`.
//! Crate-root and module-file rules follow `archmap::rust`: the source root is the directory of
//! the last `src` segment, `lib.rs`/`main.rs` there are the roots, and a module lives in
//! `<dir>.rs` or `<dir>/mod.rs`.

use std::collections::BTreeSet;

use crate::archmap::FileFacts;

/// The source root of `path` and the path below it, for ordinary module files.
fn split_src(path: &str) -> Option<(&str, &str)> {
    let (root, rel) = match path.rfind("/src/") {
        Some(i) => (&path[..i + 4], &path[i + 5..]),
        None => ("src", path.strip_prefix("src/")?),
    };
    (!rel.starts_with("bin/")).then_some((root, rel))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The file that must declare `new_file` as a module: the parent `mod.rs` or `<dir>.rs` when
/// one exists, else the crate's `lib.rs` or `main.rs`.
pub fn declaring_parent(files: &[String], new_file: &str) -> Option<String> {
    let (root, rel) = split_src(new_file)?;
    let stem = rel.strip_suffix(".rs")?;
    if matches!(stem, "lib" | "main") {
        return None;
    }
    let mut segs: Vec<&str> = stem.split('/').collect();
    if segs.last() == Some(&"mod") {
        segs.pop();
    }
    // The parent module path: drop the module itself.
    segs.pop()?;
    let has = |p: &str| files.iter().any(|f| f == p);
    while !segs.is_empty() {
        let base = join(root, &segs.join("/"));
        for cand in [format!("{base}/mod.rs"), format!("{base}.rs")] {
            if has(&cand) {
                return Some(cand);
            }
        }
        // A missing intermediate module is declared by its own parent.
        segs.pop();
    }
    ["lib.rs", "main.rs"]
        .iter()
        .map(|f| join(root, f))
        .find(|p| has(p))
        .or_else(|| Some(join(root, "lib.rs")))
}

/// The `created` files no `mod` chain from a crate root reaches.
pub fn unreachable_files(files: &[FileFacts], created: &[String]) -> Vec<String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&str> = Vec::new();
    for f in files {
        if is_root(&f.path) && seen.insert(&f.path) {
            stack.push(&f.path);
        }
    }
    while let Some(p) = stack.pop() {
        let Some(f) = files.iter().find(|f| f.path == p) else {
            continue;
        };
        for i in &f.imports {
            if seen.insert(i) {
                stack.push(i);
            }
        }
    }
    created
        .iter()
        .filter(|c| c.ends_with(".rs") && !seen.contains(c.as_str()))
        .cloned()
        .collect()
}

/// A crate root: `lib.rs`/`main.rs` in `src`, or a file that is its own root.
fn is_root(path: &str) -> bool {
    match split_src(path) {
        Some((_, rel)) => matches!(rel, "lib.rs" | "main.rs"),
        None => path.ends_with(".rs"),
    }
}
