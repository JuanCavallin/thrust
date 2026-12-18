//! Worktree administration for worktree mode and the merge queue (spec §5).
//!
//! Every `git worktree` call goes through [`Git::run_admin`], so two thrust processes never
//! add, remove or prune worktrees of one repo at the same time. Branch names and revisions
//! pass [`validate_rev`] before they reach argv, and paths come after `--`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::{Git, GitError, validate_rev};

/// Backoff for deleting a worktree directory something still holds open (Windows: an editor,
/// an indexer or an antivirus scan keeps a handle without `FILE_SHARE_DELETE`).
const REMOVE_RETRIES_MS: [u64; 5] = [100, 200, 400, 800, 1600];

/// One entry of `git worktree list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    /// As git reports it, with native separators.
    pub path: PathBuf,
    /// Short branch name (`main`, not `refs/heads/main`); `None` when detached or bare.
    pub branch: Option<String>,
    /// `None` for a bare repo or a worktree on an unborn branch.
    pub head: Option<String>,
    /// Only filled by [`list_with_status`]; [`list`] leaves it `None` to stay cheap.
    pub dirty: Option<bool>,
    pub bare: bool,
    pub locked: bool,
    /// Its directory is gone; `git worktree prune` would drop it.
    pub prunable: bool,
}

/// `git worktree add -b <branch> -- <path> <base>`: a new branch at `base`, checked out at
/// `path`. Fails if the branch already exists or `path` is a non-empty directory.
pub fn add(repo: &Git, path: &Path, branch: &str, base: &str) -> Result<(), GitError> {
    validate_rev(branch)?;
    validate_rev(base)?;
    let p = path_str(path)?;
    repo.run_admin(&["worktree", "add", "-q", "-b", branch, "--", p, base])?;
    Ok(())
}

/// `git worktree add --detach -- <path> <rev>`: a detached checkout of `rev` at `path`, on no
/// branch. Fails if `path` is a non-empty directory.
pub fn add_detached(repo: &Git, path: &Path, rev: &str) -> Result<(), GitError> {
    validate_rev(rev)?;
    let p = path_str(path)?;
    repo.run_admin(&["worktree", "add", "-q", "--detach", "--", p, rev])?;
    Ok(())
}

/// Removes the linked worktree at `path`, even if it is dirty: uncommitted work in it is
/// lost. Unless `keep_branch`, its branch is then force-deleted (`branch -D`), which also
/// drops commits not merged anywhere. A relative `path` is taken against `repo`'s cwd.
///
/// Refuses, before touching anything, a path that is not a linked worktree of this repo
/// ([`GitError::NotLinkedWorktree`], which includes the main worktree) and a locked one
/// ([`GitError::WorktreeLocked`]). When git fails only because a file is in use (Windows: an
/// editor, an indexer or an antivirus scan holds a handle), the directory is deleted directly,
/// retried 5 times with backoff, and the entry is pruned.
pub fn remove(repo: &Git, path: &Path, keep_branch: bool) -> Result<(), GitError> {
    let path = repo.cwd().join(path);
    let entries = list(repo)?;
    // The first entry is the main worktree (or the bare repo), never ours to delete.
    let Some(entry) = entries.iter().skip(1).find(|e| same_path(&e.path, &path)) else {
        return Err(GitError::NotLinkedWorktree(path));
    };
    if entry.locked {
        return Err(GitError::WorktreeLocked(entry.path.clone()));
    }
    if entry.prunable || !entry.path.exists() {
        repo.run_admin(&["worktree", "prune"])?;
    } else {
        let p = path_str(&entry.path)?;
        match repo.run_admin(&["worktree", "remove", "--force", "--", p]) {
            Ok(_) => {}
            Err(GitError::Failed { stderr, .. }) if is_file_in_use(&stderr) => {
                if let Err(source) = remove_dir_with_retries(&entry.path) {
                    // Drop the admin entry if git already took the `.git` file; keep the error.
                    let _ = repo.run_admin(&["worktree", "prune"]);
                    return Err(GitError::RemoveDir {
                        path: entry.path.clone(),
                        source,
                        git_stderr: stderr,
                    });
                }
                repo.run_admin(&["worktree", "prune"])?;
            }
            Err(e) => return Err(e),
        }
    }
    if !keep_branch && let Some(branch) = entry.branch.as_deref() {
        validate_rev(branch)?;
        repo.run(&["branch", "-D", "--", branch])?;
    }
    Ok(())
}

/// Git got as far as deleting files and something held one open. Any other failure (a bad
/// path, a lock, a corrupt repo) must reach the caller, not be bulldozed by `remove_dir_all`.
fn is_file_in_use(stderr: &str) -> bool {
    const ANY_OS: &[&str] = &[
        "failed to delete",
        "Directory not empty",
        "being used by another process",
    ];
    // How Windows reports a handle held open; elsewhere these mean a real permission or path
    // problem that must reach the caller.
    const WINDOWS: &[&str] = &["Permission denied", "Invalid argument"];
    ANY_OS.iter().any(|m| stderr.contains(m))
        || (cfg!(windows) && WINDOWS.iter().any(|m| stderr.contains(m)))
}

/// `git worktree list --porcelain -z`, main worktree first. Never runs `status`.
pub fn list(repo: &Git) -> Result<Vec<WorktreeEntry>, GitError> {
    match repo.run_admin(&["worktree", "list", "--porcelain", "-z"]) {
        Ok(out) => Ok(parse_porcelain(&out.stdout, b'\0')),
        // `-z` is git 2.36+; older git prints the same records one field per line.
        Err(GitError::Failed { stderr, .. }) if stderr.contains("unknown switch") => {
            let out = repo.run_admin(&["worktree", "list", "--porcelain"])?;
            Ok(parse_porcelain(&out.stdout, b'\n'))
        }
        Err(e) => Err(e),
    }
}

/// As [`list`], with `dirty` filled for every worktree whose directory exists (one `git
/// status` per worktree).
pub fn list_with_status(repo: &Git) -> Result<Vec<WorktreeEntry>, GitError> {
    let mut entries = list(repo)?;
    for e in entries.iter_mut().filter(|e| !e.bare && !e.prunable) {
        e.dirty = Some(is_dirty(&e.path)?);
    }
    Ok(entries)
}

/// True when the worktree at `path` has staged, unstaged or untracked (not ignored) changes.
pub fn is_dirty(path: &Path) -> Result<bool, GitError> {
    // `--no-optional-locks`: a status check must not take `index.lock` from a busy session.
    let out = Git::new(path).run(&["--no-optional-locks", "status", "--porcelain", "-z"])?;
    Ok(!out.stdout.is_empty())
}

/// The worktree that has `branch` (`main` or `refs/heads/main`) checked out, if any. A
/// prunable entry (directory gone) does not count: nothing can be merged into it.
pub fn checked_out_at(repo: &Git, branch: &str) -> Result<Option<PathBuf>, GitError> {
    validate_rev(branch)?;
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    Ok(list(repo)?
        .into_iter()
        .find(|e| !e.prunable && e.branch.as_deref() == Some(short))
        .map(|e| e.path))
}

/// `git merge-base --is-ancestor a b`: is `a` reachable from `b` (or equal to it)? An
/// unknown revision is an error, not `false`.
pub fn is_ancestor(repo: &Git, a: &str, b: &str) -> Result<bool, GitError> {
    validate_rev(a)?;
    validate_rev(b)?;
    match repo.run(&["merge-base", "--is-ancestor", a, b]) {
        Ok(_) => Ok(true),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(false),
        Err(e) => Err(e),
    }
}

fn path_str(path: &Path) -> Result<&str, GitError> {
    path.to_str().ok_or_else(|| {
        GitError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path is not UTF-8: {}", path.display()),
        ))
    })
}

/// Records are separated by an empty field; each field is `<label>[ <value>]`.
fn parse_porcelain(stdout: &[u8], sep: u8) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut cur: Option<WorktreeEntry> = None;
    for field in stdout.split(|&b| b == sep) {
        let field = String::from_utf8_lossy(field);
        let field = field.trim_end_matches('\r');
        if field.is_empty() {
            entries.extend(cur.take());
            continue;
        }
        let (label, value) = field.split_once(' ').unwrap_or((field, ""));
        if label == "worktree" {
            entries.extend(cur.take());
            cur = Some(WorktreeEntry {
                path: native_path(value),
                branch: None,
                head: None,
                dirty: None,
                bare: false,
                locked: false,
                prunable: false,
            });
            continue;
        }
        let Some(e) = cur.as_mut() else { continue };
        match label {
            "HEAD" => e.head = Some(value.to_string()),
            "branch" => {
                e.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_string(),
                );
            }
            "bare" => e.bare = true,
            "locked" => e.locked = true,
            "prunable" => e.prunable = true,
            _ => {}
        }
    }
    entries.extend(cur);
    // A bare repo with no commits reports `HEAD 0000…`: treat it as no HEAD.
    for e in &mut entries {
        if e.head
            .as_deref()
            .is_some_and(|h| h.bytes().all(|b| b == b'0'))
        {
            e.head = None;
        }
    }
    entries
}

/// Git prints `C:/x/y` on Windows; callers compare and display native paths.
fn native_path(s: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(s.replace('/', "\\"))
    } else {
        PathBuf::from(s)
    }
}

/// Same directory, whether or not it still exists: canonicalize the deepest existing
/// ancestor (git stores real paths, e.g. `/private/var` on macOS) and append the rest.
fn same_path(a: &Path, b: &Path) -> bool {
    let (a, b) = (resolve(a), resolve(b));
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn resolve(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut tail = Vec::new();
    let mut cur = abs.as_path();
    loop {
        if let Ok(real) = fs::canonicalize(cur) {
            return tail.iter().rev().fold(real, |acc: PathBuf, c| acc.join(c));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return abs,
        }
    }
}

fn remove_dir_with_retries(path: &Path) -> io::Result<()> {
    let mut delays = REMOVE_RETRIES_MS.iter();
    loop {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => match delays.next() {
                Some(ms) => thread::sleep(Duration::from_millis(*ms)),
                None => return Err(e),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_in_use_fallback_is_windows_only_for_ambiguous_errors() {
        assert!(is_file_in_use(
            "error: failed to delete 'x': Directory not empty"
        ));
        for m in [
            "fatal: cannot open 'x': Permission denied",
            "fatal: 'x': Invalid argument",
        ] {
            assert_eq!(is_file_in_use(m), cfg!(windows), "{m}");
        }
        assert!(!is_file_in_use("fatal: 'x' is not a working tree"));
    }

    #[test]
    fn parses_z_and_line_output() {
        let z = b"worktree /r\0HEAD 1111\0branch refs/heads/main\0\0\
worktree /w\0HEAD 2222\0detached\0locked why\0prunable gitdir file points to non-existent location\0\0\
worktree /b\0bare\0\0";
        let lines = String::from_utf8_lossy(z).replace('\0', "\n");
        for (bytes, sep) in [(&z[..], b'\0'), (lines.as_bytes(), b'\n')] {
            let es = parse_porcelain(bytes, sep);
            assert_eq!(es.len(), 3, "{es:?}");
            assert_eq!(es[0].branch.as_deref(), Some("main"));
            assert_eq!(es[0].head.as_deref(), Some("1111"));
            assert_eq!(es[1].branch, None);
            assert!(es[1].locked && es[1].prunable);
            assert!(es[2].bare && es[2].head.is_none());
        }
    }
}
