//! Path containment (spec §6, a port of `pathContainment.ts` with the §9 fixes): a write target
//! must resolve, symlinks and junctions included, to a file inside the worktree root, and not
//! under a protected name.

use std::path::{Component, Path, PathBuf};

use thrust_core::scope::{RepoPath, to_repo_path};

/// Why a target was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The target is outside the worktree, protected or spelled to dodge the check.
    Deny(String),
    /// The gate could not resolve it (an IO error): not a verdict on the target.
    Error(String),
}

fn deny<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Deny(why.into()))
}

/// Writable by no worker: agent config, the board's own files and git internals. The memory
/// guard reads the same list.
pub use thrust_core::protected::{PROTECTED_DIRS, PROTECTED_FILES};

/// Spellings no worker needs and that escape simple containment: `~`, device and verbatim
/// prefixes, UNC shares and drive-relative paths (`C:x`).
fn refuse_spelling(raw: &str) -> Result<(), Refusal> {
    if raw.is_empty() {
        return deny("empty path");
    }
    if raw.contains('\0') {
        return deny("path contains a NUL byte");
    }
    if raw.starts_with('~') {
        return deny(format!("{raw}: `~` paths are not allowed"));
    }
    let slashed = raw.replace('\\', "/");
    if slashed.starts_with("//") {
        return deny(format!(
            "{raw}: device, verbatim and UNC paths are not allowed"
        ));
    }
    let b = slashed.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b.get(2) != Some(&b'/') {
        return deny(format!("{raw}: drive-relative paths are not allowed"));
    }
    if cfg!(windows) {
        // Win32 drops a trailing `.` or space from a name (`AGENTS.md.` is `AGENTS.md`) and
        // reads `name:stream` as an alternate data stream of `name`.
        let body = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            &slashed[2..]
        } else {
            &slashed[..]
        };
        if body.contains(':') {
            return deny(format!(
                "{raw}: `:` (a data stream) is not allowed in a path"
            ));
        }
        for seg in body.split('/') {
            if seg != "." && seg != ".." && (seg.ends_with('.') || seg.ends_with(' ')) {
                return deny(format!(
                    "{raw}: a name ending in `.` or a space is not allowed"
                ));
            }
        }
    }
    Ok(())
}

/// Agent config names a test may hold as fixtures under `tests/fixtures/` (any crate): a
/// worker writing them there configures no agent. `.git` and `.thrust` stay protected.
pub const FIXTURE_NAMES: [&str; 5] = [".claude", ".codex", ".agents", "AGENTS.md", "CLAUDE.md"];

/// The protected name in a repo path, if any: a protected directory at any depth, or a
/// protected file name as its last segment. Below a `tests/fixtures/` directory the agent
/// config names ([`FIXTURE_NAMES`]) are fixtures, not protected.
pub fn protected_segment(rel: &str, fold_case: bool) -> Option<String> {
    let fold = fold_case || cfg!(any(windows, target_os = "macos"));
    let segs: Vec<&str> = rel.split('/').collect();
    let fixtures = segs
        .windows(2)
        .position(|w| same(w[0], "tests", fold) && same(w[1], "fixtures", fold))
        .map(|i| i + 2);
    for (i, seg) in segs.iter().enumerate() {
        if PROTECTED_DIRS.iter().any(|d| same(d, seg, fold))
            || (i + 1 == segs.len() && PROTECTED_FILES.iter().any(|f| same(f, seg, fold)))
        {
            let fixture = fixtures.is_some_and(|f| i >= f)
                && FIXTURE_NAMES.iter().any(|n| same(n, seg, fold));
            if !fixture {
                return Some((*seg).to_owned());
            }
        }
    }
    None
}

/// How many names an existing file has: above one, it is hard-linked, and a write through
/// this name changes the file under its other names too.
#[cfg(unix)]
fn link_count(p: &Path) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(p)?.nlink())
}

#[cfg(windows)]
fn link_count(p: &Path) -> std::io::Result<u64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle,
    };
    // No access rights: only the file's metadata is read.
    let f = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(p)?;
    // SAFETY: a zeroed BY_HANDLE_FILE_INFORMATION is a valid value; the handle is open.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(u64::from(info.nNumberOfLinks))
}

#[cfg(not(any(unix, windows)))]
fn link_count(_: &Path) -> std::io::Result<u64> {
    Ok(1)
}

/// `\\?\C:\x` -> `C:\x`, so canonical paths compare with what tools print.
pub fn strip_verbatim(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

/// Lexical `.`/`..` folding of an absolute path.
fn fold_dots(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// The real path of the nearest existing ancestor of `p`, with the missing rest appended.
/// Resolving the ancestor catches a symlink or junction anywhere on the way.
pub fn realpath_nearest(p: &Path) -> std::io::Result<PathBuf> {
    let mut existing = p.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::canonicalize(&existing) {
            Ok(real) => {
                let mut out = strip_verbatim(real);
                for r in rest.iter().rev() {
                    out.push(r);
                }
                return Ok(out);
            }
            Err(e) => {
                if matches!(
                    existing.components().next_back(),
                    Some(Component::ParentDir)
                ) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "`..` after a missing name",
                    ));
                }
                let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
                    return Err(e);
                };
                rest.push(name);
                if !existing.pop() {
                    return Err(e);
                }
            }
        }
    }
}

fn same(a: &str, b: &str, fold: bool) -> bool {
    if fold {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// Checks one write target. `root` is the worktree toplevel, `cwd` the session's cwd (a
/// relative `raw` resolves against it); `fold_case` compares names case-insensitively.
/// Returns the repo-relative path.
pub fn check(root: &Path, cwd: &Path, raw: &str, fold_case: bool) -> Result<RepoPath, Refusal> {
    refuse_spelling(raw)?;
    // Claude Code and Git Bash hand Windows paths with either separator.
    let native = if cfg!(windows) {
        raw.replace('/', "\\")
    } else {
        raw.to_owned()
    };
    let p = Path::new(&native);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    // Win32 folds `..` lexically before the file system sees the path. A POSIX kernel walks
    // it: `link/../x` is the parent of the link's target, so the path is resolved unfolded,
    // and a `..` past the last existing directory is refused.
    let abs = if cfg!(windows) {
        fold_dots(&joined)
    } else {
        joined
    };
    let error = |what: String| Refusal::Error(what);
    let real_root =
        realpath_nearest(root).map_err(|e| error(format!("cannot resolve the worktree: {e}")))?;
    let real = match realpath_nearest(&abs) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
            return deny(format!("{raw}: `..` after a name that does not exist"));
        }
        Err(e) => return Err(error(format!("{raw}: cannot resolve: {e}"))),
    };
    let root_parts: Vec<String> = parts(&real_root);
    let parts: Vec<String> = parts(&real);
    let fold = fold_case || cfg!(windows);
    let inside = parts.len() > root_parts.len()
        && root_parts.iter().zip(&parts).all(|(a, b)| same(a, b, fold));
    if !inside {
        return deny(format!("{raw} is outside the worktree {}", root.display()));
    }
    let rel = parts[root_parts.len()..].join("/");
    if let Some(seg) = protected_segment(&rel, fold_case) {
        return deny(format!(
            "{raw} is protected ({seg}): no worker may write it"
        ));
    }
    if real.is_file() {
        match link_count(&real) {
            Ok(n) if n > 1 => {
                return deny(format!(
                    "{raw} is hard-linked ({n} names): a write would change its other names too"
                ));
            }
            Ok(_) => {}
            Err(e) => return Err(error(format!("{raw}: cannot read its links: {e}"))),
        }
    }
    to_repo_path(&rel).map_err(|e| Refusal::Deny(format!("{raw}: {e}")))
}

fn parts(p: &Path) -> Vec<String> {
    p.components()
        .filter(|c| !matches!(c, Component::RootDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One list, two readers: whatever the gate protects, the memory guard refuses to have a
    /// memory (or a cited path) name, and the other way round.
    #[test]
    fn the_memory_guard_and_the_gate_protect_the_same_paths() {
        let guard = |name: &str| thrust_core::memguard::check("Note", &format!("see {name}"), &[]);
        let dirs = PROTECTED_DIRS.iter().map(|d| format!("{d}/x"));
        let files = PROTECTED_FILES.iter().map(|f| (*f).to_owned());
        for p in dirs.chain(files) {
            assert!(protected_segment(&p, false).is_some(), "gate misses {p}");
            assert!(guard(&p).is_err(), "memguard misses {p}");
        }
        for p in ["src/lib.rs", ".gitignore", "docs/CLAUDE.md.bak"] {
            assert_eq!(protected_segment(p, false), None, "{p}");
            assert!(guard(p).is_ok(), "{p}");
        }
        assert_eq!(PROTECTED_DIRS, thrust_core::memguard::PROTECTED_DIRS);
        assert_eq!(PROTECTED_FILES, thrust_core::memguard::PROTECTED_FILES);
    }

    #[test]
    fn agent_config_names_are_fixtures_only_under_tests_fixtures() {
        for p in [
            "tests/fixtures/repo/.claude/settings.json",
            "crates/thrust/tests/fixtures/setup/CLAUDE.md",
            "crates/x/tests/fixtures/a/b/AGENTS.md",
            "tests/fixtures/.codex/config.toml",
        ] {
            assert_eq!(protected_segment(p, false), None, "{p}");
        }
        for (p, seg) in [
            (".claude/settings.json", ".claude"),
            ("CLAUDE.md", "CLAUDE.md"),
            ("crates/thrust/CLAUDE.md", "CLAUDE.md"),
            ("tests/CLAUDE.md", "CLAUDE.md"),
            ("fixtures/tests/CLAUDE.md", "CLAUDE.md"),
            ("tests/fixtures/repo/.git/config", ".git"),
            ("tests/fixtures/.thrust/settings.json", ".thrust"),
            (".claude/tests/fixtures/x", ".claude"),
        ] {
            assert_eq!(protected_segment(p, false).as_deref(), Some(seg), "{p}");
        }
    }
}
