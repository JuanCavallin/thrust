//! Finds the git worktree of a folder without starting git.

use super::*;

/// Where `cwd` sits in git, read from the files git would read, without spawning it: the
/// nearest `.git` (a directory, or a file naming the worktree's gitdir), its common dir and
/// `core.ignorecase`. `None` when there is no `.git` above, or when git's discovery could
/// differ (`GIT_DIR` / `GIT_WORK_TREE` / `GIT_COMMON_DIR` set): the caller then asks git.
pub fn discover(cwd: &Path) -> Option<(Worktree, bool)> {
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
    {
        return None;
    }
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        let dot = d.join(".git");
        if dot.is_dir() {
            return finish(d, &dot);
        }
        if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let gitdir = text.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = d.join(gitdir);
            let common = match std::fs::read_to_string(gitdir.join("commondir")) {
                Ok(c) => gitdir.join(c.trim()),
                Err(_) => gitdir,
            };
            return finish(d, &common);
        }
        dir = d.parent();
    }
    None
}

pub(super) fn finish(top: &Path, common: &Path) -> Option<(Worktree, bool)> {
    let common = contain::strip_verbatim(std::fs::canonicalize(common).ok()?);
    let toplevel = contain::strip_verbatim(std::fs::canonicalize(top).ok()?);
    let config = std::fs::read_to_string(common.join("config")).unwrap_or_default();
    Some((
        Worktree {
            toplevel,
            key: thrust_git::normalize_repo_path(&common.to_string_lossy(), cfg!(windows)),
        },
        ignorecase(&config),
    ))
}

/// `core.ignorecase` from a git config file: the last value in a `[core]` section wins.
pub(super) fn ignorecase(config: &str) -> bool {
    let mut in_core = false;
    let mut value = false;
    for line in config.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_core = l
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core {
            continue;
        }
        if let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case("ignorecase")
        {
            let v = v.split(['#', ';']).next().unwrap_or("").trim();
            value = matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
        } else if l.eq_ignore_ascii_case("ignorecase") {
            value = true;
        }
    }
    value
}
