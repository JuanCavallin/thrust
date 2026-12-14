//! Worktree mode (spec §4) and its merge queue (spec §5): each task works in its own worktree on
//! its own branch, and `task done` enqueues the branch for a test-gated merge into the board's
//! target branch.

pub mod queue;

use std::path::{Path, PathBuf};

use tide_git::{Git, GitError, worktree};

pub use queue::{ItemState, MergeItem};

use super::{BoardError, Code, Result, WorktreeInfo};

/// Where `task start` puts task worktrees, relative to the main worktree.
pub const WORKTREES_DIR: &str = ".tide/worktrees";
/// The `info/exclude` line that keeps task worktrees out of `git status`.
const WORKTREES_EXCLUDE: &str = "/.tide/worktrees/";

pub(crate) fn git_err(e: GitError) -> BoardError {
    BoardError::new(Code::Unavailable, format!("git: {e}"))
}

/// The first 8 characters of a board id's uuid: `b_1234abcd-...` gives `1234abcd`.
pub fn board_short(board_id: &str) -> String {
    board_id
        .strip_prefix("b_")
        .unwrap_or(board_id)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect()
}

/// The branch `task start` creates: `tide/<boardShort>/<key>`.
pub fn task_branch(board_id: &str, key: &str) -> String {
    format!("tide/{}/{key}", board_short(board_id))
}

/// Whether tide made this branch (so tide may delete it once it lands).
pub fn is_tide_branch(branch: &str) -> bool {
    branch.starts_with("tide/")
}

/// The main worktree of the repo `git` runs in (entry 0 of `worktree list`).
pub(crate) fn main_worktree(git: &Git) -> Result<PathBuf> {
    worktree::list(git)
        .map_err(git_err)?
        .into_iter()
        .next()
        .map(|w| w.path)
        .ok_or_else(|| BoardError::new(Code::Unavailable, "git listed no worktrees"))
}

/// `<common-dir>/info/exclude`.
fn exclude_file(git: &Git) -> Result<PathBuf> {
    let common = git
        .run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .map_err(git_err)?
        .text();
    Ok(PathBuf::from(common.trim()).join("info").join("exclude"))
}

/// Appends each of `patterns` missing from `info/exclude`. The file is shared by every worktree
/// of the repo.
pub(crate) fn ensure_excluded(git: &Git, patterns: &[String]) -> Result<()> {
    if patterns.is_empty() {
        return Ok(());
    }
    let file = exclude_file(git)?;
    let io = |e: std::io::Error| {
        BoardError::new(
            Code::Unavailable,
            format!("cannot update {}: {e}", file.display()),
        )
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io(e)),
    };
    let have: Vec<&str> = text.lines().map(str::trim).collect();
    let missing: Vec<&String> = patterns
        .iter()
        .filter(|p| !have.contains(&p.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut out = text.clone();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for p in missing {
        out.push_str(p);
        out.push('\n');
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    std::fs::write(&file, out).map_err(io)
}

/// The SHA a branch points at, or `None` when there is no such branch.
pub(crate) fn branch_sha(git: &Git, branch: &str) -> Result<Option<String>> {
    tide_git::validate_rev(branch).map_err(git_err)?;
    let full = if branch.starts_with("refs/") {
        branch.to_owned()
    } else {
        format!("refs/heads/{branch}")
    };
    match git.run(&["rev-parse", "--verify", "-q", &format!("{full}^{{commit}}")]) {
        Ok(o) => Ok(Some(o.text().trim().to_owned())),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
        Err(e) => Err(git_err(e)),
    }
}

/// The branch checked out at `dir`, or `None` when HEAD is detached.
pub fn current_branch(dir: &Path) -> Option<String> {
    Git::new(dir)
        .run(&["symbolic-ref", "-q", "--short", "HEAD"])
        .ok()
        .map(|o| o.text().trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// What `task done` records for the worktree at `dir` (its toplevel, branch and HEAD).
pub fn worktree_info(dir: &Path) -> Option<WorktreeInfo> {
    let git = Git::new(dir);
    let top = git.run(&["rev-parse", "--show-toplevel"]).ok()?.text();
    let head = git
        .run(&["rev-parse", "HEAD"])
        .ok()
        .map(|o| o.text().trim().to_owned());
    Some(WorktreeInfo {
        worktree: PathBuf::from(top.trim()).display().to_string(),
        branch: current_branch(dir),
        head,
    })
}

/// Where `task start` puts (or found) a task's worktree.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StartedWorktree {
    pub path: PathBuf,
    pub branch: String,
    /// False when an existing worktree was reused (a fix task, or a second start).
    pub created: bool,
}

/// Creates (or reuses) the worktree of `key` on `branch`, from `base` when the branch is new.
pub(crate) fn make_task_worktree(
    git: &Git,
    key: &str,
    branch: &str,
    base: &str,
) -> Result<StartedWorktree> {
    let main = main_worktree(git)?;
    ensure_excluded(git, &[WORKTREES_EXCLUDE.to_owned()])?;
    let path = main.join(WORKTREES_DIR).join(key);
    let listed = worktree::list(git).map_err(git_err)?;
    if let Some(w) = listed
        .iter()
        .find(|w| !w.prunable && w.branch.as_deref() == Some(branch))
    {
        return Ok(StartedWorktree {
            path: w.path.clone(),
            branch: branch.to_owned(),
            created: false,
        });
    }
    if branch_sha(git, branch)?.is_some() {
        // The branch survived an earlier worktree (released task): check it out again.
        let p = path.to_str().ok_or_else(|| {
            BoardError::new(Code::Invalid, "the worktree path is not valid UTF-8")
        })?;
        git.run_admin(&["worktree", "add", "-q", "--", p, branch])
            .map_err(git_err)?;
    } else {
        worktree::add(git, &path, branch, base).map_err(git_err)?;
    }
    Ok(StartedWorktree {
        path,
        branch: branch.to_owned(),
        created: true,
    })
}
