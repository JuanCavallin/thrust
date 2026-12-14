use std::path::{Path, PathBuf};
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

/// The board key for `cwd`, or `None` outside a repository (or in a bare one).
pub fn repo_key(cwd: &Path) -> Result<Option<RepoId>, GitError> {
    let git = Git::new(cwd).with_timeout(REPO_KEY_TIMEOUT);
    // One spawn for both paths: hooks pay for every process start.
    let out = match git.run(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
        "--show-toplevel",
    ]) {
        Ok(out) => out,
        Err(GitError::Failed { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim);
    let (Some(common), Some(top)) = (lines.next(), lines.next()) else {
        return Ok(None);
    };
    // Git < 2.31 does not know `--path-format` and echoes it back as the first line.
    if !Path::new(common).is_absolute() || !Path::new(top).is_absolute() {
        return Err(GitError::TooOld);
    }
    let fold_case = match git.run(&["config", "--type=bool", "--get", "core.ignorecase"]) {
        Ok(o) => o.text() == "true",
        // Exit 1: unset, which means case-sensitive.
        Err(GitError::Failed { code: Some(1), .. }) => false,
        Err(e) => return Err(e),
    };
    let common = std::path::absolute(common)?;
    Ok(Some(RepoId {
        key: normalize_repo_path(&common.to_string_lossy(), cfg!(windows)),
        toplevel: std::path::absolute(top)?,
        fold_case,
    }))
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
