use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::{Git, GitError};

/// Where a path sits in git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoId {
    /// Board key: the normalized git common dir, shared by every worktree of the repo.
    pub key: String,
    /// This worktree's toplevel, absolute with native separators: a cwd, never a key.
    pub toplevel: PathBuf,
    /// `core.ignorecase`: compare repo paths case-insensitively.
    pub fold_case: bool,
}

const REPO_KEY_TIMEOUT: Duration = Duration::from_secs(5);

/// One key per repo no matter how it is spelled: `C:\Repo\x`, `c:/repo/x/` and `C:/Repo/./x`
/// all give `c:/repo/x`. Same rules as board-lite's `normalizeRepoPath`: resolve `.` and `..`,
/// `\` to `/`, strip a trailing `/` except at `/` or `X:/`, lowercase on Windows only.
/// `p` must already be absolute; [`repo_key`] makes it so.
pub fn normalize_repo_path(p: &str, windows: bool) -> String {
    let s = if windows {
        p.replace('\\', "/")
    } else {
        p.to_string()
    };
    let (root, rest) = split_root(&s, windows);
    let mut parts: Vec<&str> = Vec::new();
    for c in rest.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    let mut out = root;
    out.push_str(&parts.join("/"));
    if windows { out.to_lowercase() } else { out }
}

/// The root of an absolute path and the remainder: `/`, `X:/`, or `//server/share/` (UNC).
fn split_root(s: &str, windows: bool) -> (String, &str) {
    if windows {
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let rest = s[2..].trim_start_matches('/');
            return (format!("{}/", &s[..2]), rest);
        }
        if let Some(unc) = s.strip_prefix("//") {
            let mut it = unc.splitn(3, '/');
            let server = it.next().unwrap_or("");
            let share = it.next().unwrap_or("");
            let rest = it.next().unwrap_or("");
            return (format!("//{server}/{share}/"), rest);
        }
    }
    match s.strip_prefix('/') {
        Some(rest) => ("/".to_string(), rest),
        None => (String::new(), s),
    }
}

/// A path git printed for `--path-format=absolute`, or [`GitError::TooOld`] when git echoed
/// the option back instead (git < 2.31).
pub(crate) fn absolute_or_too_old(line: &str) -> Result<PathBuf, GitError> {
    let p = Path::new(line);
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Err(GitError::TooOld)
    }
}

/// Failures that mean "no work tree here": outside any repo, or in a bare repo (which
/// board-lite also treats as no repo). Anything else, such as git refusing a repo with
/// dubious ownership or a broken config, is a real error the caller must see.
fn is_not_a_repo(stderr: &str) -> bool {
    stderr.contains("not a git repository") || stderr.contains("must be run in a work tree")
}

/// What the answer for a directory depends on, read without git: the nearest `.git` above it
/// (and, for a linked worktree, where that file points).
type Marker = (PathBuf, Option<Vec<u8>>);

fn marker(cwd: &Path) -> Option<Marker> {
    cwd.ancestors().find_map(|d| {
        let dot = d.join(".git");
        let meta = std::fs::metadata(&dot).ok()?;
        let content = if meta.is_dir() {
            None
        } else {
            Some(std::fs::read(&dot).ok()?)
        };
        Some((dot, content))
    })
}

/// When the repository's config was last written, and its size.
fn config_stamp(common: &Path) -> Option<(std::time::SystemTime, u64)> {
    let m = std::fs::metadata(common.join("config")).ok()?;
    Some((m.modified().ok()?, m.len()))
}

struct Known {
    cwd: PathBuf,
    marker: Marker,
    common: PathBuf,
    config: Option<(std::time::SystemTime, u64)>,
    id: RepoId,
}

/// The board key for `cwd`, or `None` outside a repository (or in a bare one). Asked of git once
/// per directory and process, and again when its `.git` or the repository's config changed.
pub fn repo_key(cwd: &Path) -> Result<Option<RepoId>, GitError> {
    static CACHE: Mutex<Vec<Known>> = Mutex::new(Vec::new());
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    // A relative directory means another place once the process moves.
    let Some(marker) = Some(cwd).filter(|c| c.is_absolute()).and_then(marker) else {
        return Ok(ask_repo_key(cwd)?.map(|(id, _)| id));
    };
    let known = cache()
        .iter()
        .find(|k| k.cwd == cwd && k.marker == marker && k.config == config_stamp(&k.common))
        .map(|k| k.id.clone());
    if known.is_some() {
        return Ok(known);
    }
    let Some((id, common)) = ask_repo_key(cwd)? else {
        return Ok(None);
    };
    let mut c = cache();
    c.retain(|k| k.cwd != cwd);
    c.push(Known {
        cwd: cwd.to_path_buf(),
        marker,
        config: config_stamp(&common),
        common,
        id: id.clone(),
    });
    Ok(Some(id))
}

/// `p` with Windows short names (`RUNNER~1`) spelled out: git prints a repository's path as it was
/// given in the main checkout and in full from a linked worktree. Unchanged when it has none, or
/// does not exist.
pub fn long_path(p: PathBuf) -> PathBuf {
    let short = |s: &str| {
        s.split('~')
            .skip(1)
            .any(|t| t.starts_with(|c: char| c.is_ascii_digit()))
    };
    if !cfg!(windows) || !short(&p.to_string_lossy()) {
        return p;
    }
    let Ok(real) = std::fs::canonicalize(&p) else {
        return p;
    };
    let real = real.to_string_lossy();
    match (real.strip_prefix(r"\\?\UNC\"), real.strip_prefix(r"\\?\")) {
        (Some(share), _) => PathBuf::from(format!(r"\\{share}")),
        (_, Some(rest)) => PathBuf::from(rest),
        _ => p,
    }
}

fn ask_repo_key(cwd: &Path) -> Result<Option<(RepoId, PathBuf)>, GitError> {
    let git = Git::new(cwd).with_timeout(REPO_KEY_TIMEOUT);
    // One spawn for both paths: hooks pay for every process start.
    let out = match git.run(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
        "--show-toplevel",
    ]) {
        Ok(out) => out,
        Err(GitError::Failed { stderr, .. }) if is_not_a_repo(&stderr) => return Ok(None),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim);
    let (Some(common), Some(top)) = (lines.next(), lines.next()) else {
        return Ok(None);
    };
    // Git < 2.31 does not know `--path-format` and echoes it back as the first line.
    let common = absolute_or_too_old(common)?;
    absolute_or_too_old(top)?;
    let fold_case = match git.run(&["config", "--type=bool", "--get", "core.ignorecase"]) {
        Ok(o) => o.text() == "true",
        // Exit 1: unset, which means case-sensitive.
        Err(GitError::Failed { code: Some(1), .. }) => false,
        Err(e) => return Err(e),
    };
    let common = long_path(std::path::absolute(common)?);
    let id = RepoId {
        key: normalize_repo_path(&common.to_string_lossy(), cfg!(windows)),
        toplevel: std::path::absolute(top)?,
        fold_case,
    };
    Ok(Some((id, common)))
}

#[cfg(test)]
mod tests {
    use super::normalize_repo_path as n;

    #[test]
    fn windows_spellings_collapse() {
        assert_eq!(n(r"C:\Repo\X\", true), "c:/repo/x");
        assert_eq!(n("c:/repo/x/", true), "c:/repo/x");
        assert_eq!(n("C:/Repo/./y/../x", true), "c:/repo/x");
        assert_eq!(n(r"C:\", true), "c:/");
        assert_eq!(n("C:", true), "c:/");
        assert_eq!(n(r"\\Server\Share\Repo\", true), "//server/share/repo");
    }

    #[test]
    fn posix_keeps_case_and_root() {
        assert_eq!(n("/Home/u/Repo/", false), "/Home/u/Repo");
        assert_eq!(n("/", false), "/");
        assert_eq!(n("/a/b/../c/.", false), "/a/c");
        assert_eq!(n(r"/a\b", false), r"/a\b");
        assert_eq!(n("/..", false), "/");
    }
}
