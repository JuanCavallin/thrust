//! Reads the structure guide and judges what one commit changes against another (spec
//! 2026-12-24). Both sides are read from git objects, so nothing is checked out.

pub mod prompt;

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use thrust_core::archmap::{self, Lang, Manifest};
use thrust_core::structure::{
    Change, Finding, Guide, Level, Rule, STRUCTURE_FILE, Shape, judge, sibling_glob, survey,
};
use thrust_git::{Git, GitError, snapshot::snapshot, validate_rev};

use super::archmap::{BINARY_SNIFF_BYTES, MAX_FILE_BYTES, build_map, extract_in, git_err, run_git};
use super::calibrate::RepoFacts;
use super::{BoardError, Code, Result};

/// A larger source file is only counted by its newlines.
const MAX_READ_BYTES: usize = 4 * 1024 * 1024;

/// The working tree's guide; `None` without the file.
pub fn load(root: &Path) -> std::result::Result<Option<Guide>, String> {
    match std::fs::read(root.join(STRUCTURE_FILE)) {
        Ok(bytes) => parse(&bytes).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{STRUCTURE_FILE}: {e}")),
    }
}

/// The guide in `bytes`, the same for a working tree and a commit.
fn parse(bytes: &[u8]) -> std::result::Result<Guide, String> {
    std::str::from_utf8(bytes)
        .map_err(|e| format!("not UTF-8: {e}"))
        .and_then(Guide::parse)
        .map_err(|e| format!("{STRUCTURE_FILE}: {e}"))
}

/// What the structure lint needs beyond the map: every tracked path, and the line counts of the
/// source files too large for the map. Nothing without both a guide and a map.
pub fn add_unmapped(root: &Path, facts: &mut RepoFacts) -> Result<()> {
    if facts.structure.is_none() || !facts.map {
        return Ok(());
    }
    let listed = run_git(&Git::new(root), &["ls-files", "-z"])?;
    let tracked: BTreeSet<String> = listed
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    for path in &tracked {
        let file = root.join(path);
        // As the map reads: a link is not followed.
        let over =
            std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() > MAX_FILE_BYTES);
        if !over {
            continue;
        }
        // Lang and test-ness go by the path alone.
        let named = [(path.clone(), String::new())];
        let source = extract_in(&named, BTreeSet::new(), &[])
            .iter()
            .any(|f| !f.is_test && f.lang != Lang::Other);
        if !source {
            continue;
        }
        let bytes = std::fs::read(&file)
            .map_err(|e| BoardError::new(Code::Unavailable, format!("{path}: {e}")))?;
        if !is_binary(&bytes) {
            facts.locs.insert(path.clone(), newlines(&bytes));
        }
    }
    facts.tracked = Some(tracked);
    Ok(())
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}

fn newlines(bytes: &[u8]) -> u32 {
    let n = bytes.iter().filter(|b| **b == b'\n').count();
    u32::try_from(n).unwrap_or(u32::MAX)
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
    Ok(Some(parse(&blob.stdout)))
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
            // No rename limit: past it a moved file would be judged as new.
            "-l0",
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

/// The report's characters: what is left of `FIX_NOTE_CAP` is for [`red_note`]'s lead-in.
const REPORT_CHARS: usize = 1600;
/// The most notes on a landing.
const MAX_NOTES: usize = 8;

/// An owned red of the merge gate. `report` is repo text: it goes on as a verify output tail
/// does, and is escaped where that is shown.
pub struct Red {
    pub report: String,
    /// The sibling globs of the files too large, so their fix can create the parts.
    pub split: Vec<String>,
}

/// The header and as many whole finding lines as fit in [`REPORT_CHARS`], then how many are left.
/// A fix note keeps the end of a longer text, which would lose the header and the first findings.
fn report(failed: &[Finding]) -> String {
    let mut out = format!(
        "Structure check against {STRUCTURE_FILE} of the target: {} violations. Run \
         `thrust structure check` to verify a fix.\n",
        failed.len()
    );
    if failed.iter().any(|f| f.rule == Rule::MisplacedFile) {
        out.push_str(
            "A MISPLACED_FILE has to move into an area, which may need a wider scope than \
             this task's.\n",
        );
    }
    // Room kept for the "and N more" line.
    let mut used = out.chars().count() + 30;
    for (i, f) in failed.iter().enumerate() {
        let line = format!("- {}: {}\n", f.rule.as_str(), f.message);
        used += line.chars().count();
        if used > REPORT_CHARS {
            out.push_str(&format!("and {} more\n", failed.len() - i));
            break;
        }
        out.push_str(&line);
    }
    out
}

/// The fix note of a structure red: the check ran once against the target, and verify never ran.
pub fn red_note(target: &str, t0: &str, branch: &str, report: &str) -> String {
    let t0 = t0.get(..12).unwrap_or(t0);
    format!(
        "Merge gate red on {branch}: the structure check failed against {target} at {t0}; \
         verify did not run.\n{report}"
    )
}

/// What fails between `base` (the target's tip, whose `guide` judges) and `head`.
pub fn gate(git: &Git, guide: &Guide, base: &str, head: &str) -> Result<Option<Red>> {
    let mut failed = check_revs(git, guide, base, head)?;
    failed.retain(|f| f.level == Level::Fail);
    if failed.is_empty() {
        return Ok(None);
    }
    let split = failed
        .iter()
        .filter(|f| f.rule == Rule::FileTooLarge)
        .filter_map(|f| sibling_glob(&f.path))
        .collect();
    let report = report(&failed);
    Ok(Some(Red { report, split }))
}

/// The warnings for a landing, as repo text: the merge item's reason is escaped where shown.
pub fn merge_notes(git: &Git, base: &str, head: &str) -> Vec<String> {
    let notes = || -> Result<Vec<String>> {
        let guide = match load_at(git, base)? {
            None => return Ok(Vec::new()),
            Some(Err(why)) => return Ok(vec![format!("structure check skipped: {why}")]),
            Some(Ok(guide)) => guide,
        };
        Ok(check_revs(git, &guide, base, head)?
            .iter()
            .filter(|f| f.level == Level::Warn)
            .take(MAX_NOTES)
            .map(|f| format!("structure [{}]: {}", f.rule.as_str(), f.message))
            .collect())
    };
    notes().unwrap_or_else(|e| vec![format!("structure check incomplete: {}", e.message)])
}

/// The commit to compare the working tree with: `merge-base HEAD <base>`, or without `base`
/// the common ancestor nearest to `HEAD` of every main branch there is.
pub fn base_of(git: &Git, base: Option<&str>) -> Result<String> {
    let invalid = |msg: String| BoardError::new(Code::Invalid, msg);
    if resolve(git, "HEAD")?.is_none() {
        return Err(invalid("no commit yet: there is no base".to_owned()));
    }
    let revs = match base {
        Some(rev) => vec![resolve(git, rev)?.ok_or_else(|| {
            invalid(format!(
                "unknown base {rev}: fetch it, or pass another --base"
            ))
        })?],
        None => {
            let mut found = Vec::new();
            for name in MAIN_REFS {
                found.extend(resolve(git, name)?);
            }
            found
        }
    };
    if revs.is_empty() {
        return Err(invalid(
            "no main branch found: pass --base <rev>".to_owned(),
        ));
    }
    let mut args = vec!["merge-base", "HEAD"];
    args.extend(revs.iter().map(String::as_str));
    match git.run(&args) {
        Ok(out) => Ok(out.text().trim().to_owned()),
        Err(GitError::Failed { code: Some(1), .. }) => Err(invalid(
            "HEAD shares no history with the base: fetch the full history \
             (git fetch --unshallow)"
                .to_owned(),
        )),
        Err(e) => Err(git_err(e)),
    }
}

/// Full names, so a tag or a path called `main` is not taken for the branch.
const MAIN_REFS: [&str; 5] = [
    "refs/heads/main",
    "refs/heads/master",
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
];

/// The commit `rev` names, or `None` when it names none.
fn resolve(git: &Git, rev: &str) -> Result<Option<String>> {
    validate_rev(rev).map_err(git_err)?;
    let commit = format!("{rev}^{{commit}}");
    match git.run(&["rev-parse", "--verify", "--quiet", &commit]) {
        Ok(out) => Ok(Some(out.text().trim().to_owned())),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
        Err(e) => Err(git_err(e)),
    }
}

/// Every current violation in the working tree, untracked files included. `git` is at its
/// top level.
pub fn survey_worktree(git: &Git, guide: &Guide) -> Result<Vec<Finding>> {
    let listed = run_git(
        git,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let all: BTreeSet<String> = listed
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    let mut texts = Texts::default();
    let mut manifests = Vec::new();
    for path in &all {
        let manifest = path == "Cargo.toml" || path.ends_with("/Cargo.toml");
        if !manifest && archmap::lang_of(path) == Lang::Other {
            continue;
        }
        let file = git.cwd().join(path);
        // Not `metadata`: a tracked link may point outside the repo. A deleted file is skipped.
        if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let bytes = std::fs::read(&file)
            .map_err(|e| BoardError::new(Code::Unavailable, format!("{path}: {e}")))?;
        if manifest {
            let text = String::from_utf8_lossy(&bytes);
            manifests.extend(archmap::parse_manifest(path, &text));
        } else {
            texts.push(path, &bytes);
        }
    }
    let files: Vec<Shape> = texts.shapes(all, &manifests).into_values().collect();
    let has_head = resolve(git, "HEAD")?.is_some();
    Ok(survey(guide, &files, &build_map(git, has_head)?.coupling))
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
    let mut texts = Texts::default();
    for blob in blobs {
        let bytes = run_git(git, &["cat-file", "blob", &blob.sha])?.stdout;
        texts.push(&blob.path, &bytes);
    }
    if texts.files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (all, manifests) = tree(git, rev)?;
    Ok(texts.shapes(all, &manifests))
}

/// Source files read so far; `large` holds the line counts of those too large to scan.
#[derive(Default)]
struct Texts {
    files: Vec<(String, String)>,
    large: BTreeMap<String, u32>,
}

impl Texts {
    /// Takes a text file; a binary one is left out.
    fn push(&mut self, path: &str, bytes: &[u8]) {
        if is_binary(bytes) {
            return;
        }
        let text = if bytes.len() > MAX_READ_BYTES {
            self.large.insert(path.to_owned(), newlines(bytes));
            String::new()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        };
        self.files.push((path.to_owned(), text));
    }

    /// Facts and comments by path; imports resolve against the paths in `all`.
    fn shapes(self, all: BTreeSet<String>, manifests: &[Manifest]) -> BTreeMap<String, Shape> {
        extract_in(&self.files, all, manifests)
            .into_iter()
            .zip(&self.files)
            .map(|(mut facts, (path, text))| {
                if let Some(&loc) = self.large.get(path) {
                    facts.loc = loc;
                }
                let comments = archmap::comments(path, text);
                (path.clone(), Shape { facts, comments })
            })
            .collect()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_very_long_path_does_not_push_the_report_header_out() {
        let long = Finding {
            rule: Rule::FileTooLarge,
            level: Level::Fail,
            path: "a".repeat(3000),
            line: None,
            actual: 900,
            limit: Some(800),
            base: None,
            message: "a".repeat(3000),
        };
        let out = report(&[long]);
        assert!(out.chars().count() <= REPORT_CHARS, "{out}");
        assert!(out.starts_with("Structure check against "), "{out}");
        assert!(out.ends_with("and 1 more\n"), "{out}");
    }

    #[test]
    fn a_misplaced_file_says_it_has_to_move_and_may_need_a_wider_scope() {
        let finding = |rule| Finding {
            rule,
            level: Level::Fail,
            path: "src/a.rs".to_owned(),
            line: None,
            actual: 1,
            limit: None,
            base: None,
            message: "m".to_owned(),
        };
        let out = report(&[finding(Rule::MisplacedFile)]);
        assert!(out.contains("move into an area"), "{out}");
        assert!(out.contains("wider scope"), "{out}");
        let out = report(&[finding(Rule::FileTooLarge)]);
        assert!(!out.contains("wider scope"), "{out}");
    }
}
