//! Reads the structure guide and judges what one commit changes against another (spec
//! 2026-12-24). Both sides are read from git objects, so nothing is checked out.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use thrust_core::archmap::{self, Lang, Manifest};
use thrust_core::structure::{Change, Finding, Guide, STRUCTURE_FILE, Shape, judge};
use thrust_git::{Git, snapshot::snapshot, validate_rev};

use super::archmap::{BINARY_SNIFF_BYTES, extract_in, git_err, run_git};
use super::{BoardError, Code, Result};

/// A larger source file is only counted by its newlines.
const MAX_READ_BYTES: usize = 4 * 1024 * 1024;

/// The working tree's guide; `None` without the file.
pub fn load(root: &Path) -> std::result::Result<Option<Guide>, String> {
    let text = match std::fs::read_to_string(root.join(STRUCTURE_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{STRUCTURE_FILE}: {e}")),
    };
    Guide::parse(&text)
        .map(Some)
        .map_err(|e| format!("{STRUCTURE_FILE}: {e}"))
}

/// The guide committed at `rev`. The outer error is git's, the inner one an invalid file.
pub fn load_at(git: &Git, rev: &str) -> Result<Option<std::result::Result<Guide, String>>> {
    validate_rev(rev).map_err(git_err)?;
    let listed = run_git(
        git,
        &["ls-tree", "-z", "--full-tree", rev, "--", STRUCTURE_FILE],
    )?;
    if listed.stdout.is_empty() {
        return Ok(None);
    }
    let blob = run_git(
        git,
        &["cat-file", "blob", &format!("{rev}:{STRUCTURE_FILE}")],
    )?;
    Ok(Some(
        Guide::parse(&String::from_utf8_lossy(&blob.stdout))
            .map_err(|e| format!("{STRUCTURE_FILE}: {e}")),
    ))
}

/// The worktree's state as a commit, untracked files included; `HEAD` when it is clean.
pub fn head_with_changes(git: &Git) -> Result<String> {
    match snapshot(git, "WIP: structure check").map_err(git_err)? {
        Some(s) => Ok(s.sha),
        None => Ok(run_git(git, &["rev-parse", "--verify", "HEAD"])?.text()),
    }
}

/// What `head` adds or worsens against `base`.
pub fn check_revs(git: &Git, guide: &Guide, base: &str, head: &str) -> Result<Vec<Finding>> {
    validate_rev(base).map_err(git_err)?;
    validate_rev(head).map_err(git_err)?;
    // `--no-relative`: a `diff.relative` config would hide files outside the cwd.
    let diff = run_git(
        git,
        &[
            "diff",
            "--raw",
            "-z",
            "-M",
            "--no-abbrev",
            "--no-relative",
            base,
            head,
            "--",
        ],
    )?;
    let entries = parse_raw(&diff.stdout)?;
    let heads = shapes(git, head, entries.iter().map(|e| &e.new))?;
    let bases = shapes(git, base, entries.iter().filter_map(|e| e.old.as_ref()))?;
    let changes: Vec<Change<'_>> = entries
        .iter()
        .filter_map(|e| {
            Some(Change {
                head: heads.get(&e.new.path)?,
                base: e.old.as_ref().and_then(|old| bases.get(&old.path)),
            })
        })
        .collect();
    Ok(judge(guide, &changes))
}

/// A regular source file on one side of a change.
struct Blob {
    path: String,
    sha: String,
}

/// `old` is at the old path for a rename, and `None` for a new file or a copy.
struct Entry {
    old: Option<Blob>,
    new: Blob,
}

fn source(mode: &str, sha: &str, path: &str) -> Option<Blob> {
    let regular = mode == "100644" || mode == "100755";
    (regular && archmap::lang_of(path) != Lang::Other).then(|| Blob {
        path: path.to_owned(),
        sha: sha.to_owned(),
    })
}

/// `git diff --raw -z`: `:<mode> <mode> <sha> <sha> <status>`, then one path, or two for a
/// rename or copy. Deletions and files that are not source are left out.
fn parse_raw(raw: &[u8]) -> Result<Vec<Entry>> {
    let bad = || BoardError::new(Code::Unavailable, "unreadable `git diff --raw` output");
    let mut fields = raw
        .split(|b| *b == 0)
        .map(|f| String::from_utf8_lossy(f).into_owned());
    let mut out = Vec::new();
    while let Some(meta) = fields.next().filter(|m| !m.is_empty()) {
        let parts: Vec<&str> = meta.strip_prefix(':').ok_or_else(bad)?.split(' ').collect();
        let &[old_mode, new_mode, old_sha, new_sha, status] = parts.as_slice() else {
            return Err(bad());
        };
        let old_path = fields.next().ok_or_else(bad)?;
        let new_path = if status.starts_with(['R', 'C']) {
            fields.next().ok_or_else(bad)?
        } else {
            old_path.clone()
        };
        let Some(new) = source(new_mode, new_sha, &new_path) else {
            continue;
        };
        let old = if status.starts_with('C') {
            None
        } else {
            source(old_mode, old_sha, &old_path)
        };
        out.push(Entry { old, new });
    }
    Ok(out)
}

/// The text files among `blobs` by path, with imports resolved against the tree of `rev`.
fn shapes<'a>(
    git: &Git,
    rev: &str,
    blobs: impl Iterator<Item = &'a Blob>,
) -> Result<BTreeMap<String, Shape>> {
    let mut texts = Vec::new();
    let mut large = BTreeMap::new();
    for blob in blobs {
        let bytes = run_git(git, &["cat-file", "blob", &blob.sha])?.stdout;
        if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
            continue;
        }
        let text = if bytes.len() > MAX_READ_BYTES {
            let newlines = bytes.iter().filter(|b| **b == b'\n').count();
            large.insert(
                blob.path.clone(),
                u32::try_from(newlines).unwrap_or(u32::MAX),
            );
            String::new()
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        texts.push((blob.path.clone(), text));
    }
    if texts.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (all, manifests) = tree(git, rev)?;
    let facts = extract_in(&texts, all, &manifests);
    Ok(facts
        .into_iter()
        .zip(&texts)
        .map(|(mut facts, (path, text))| {
            if let Some(&loc) = large.get(path) {
                facts.loc = loc;
            }
            let comments = archmap::comments(path, text);
            (path.clone(), Shape { facts, comments })
        })
        .collect())
}

/// Every path of `rev`'s tree, and its Cargo manifests.
fn tree(git: &Git, rev: &str) -> Result<(BTreeSet<String>, Vec<Manifest>)> {
    let listed = run_git(
        git,
        &["ls-tree", "-r", "-z", "--name-only", "--full-tree", rev],
    )?;
    let all: BTreeSet<String> = listed
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    let mut manifests = Vec::new();
    for path in all
        .iter()
        .filter(|p| *p == "Cargo.toml" || p.ends_with("/Cargo.toml"))
    {
        let blob = run_git(git, &["cat-file", "blob", &format!("{rev}:{path}")])?;
        let text = String::from_utf8_lossy(&blob.stdout);
        manifests.extend(archmap::parse_manifest(path, &text));
    }
    Ok((all, manifests))
}
