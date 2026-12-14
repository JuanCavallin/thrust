//! tide-git: a hardened `git` subprocess wrapper and the board's repo key.
//!
//! Every call goes through [`Git::run`], which never runs repo hooks, never prompts, never
//! opens a console window and never waits forever. [`repo_key`] maps any spelling of a path
//! inside a repo (any worktree, any case on Windows) to one board key.

mod cmd;
mod repo;
pub mod worktree;

pub use cmd::{Git, Output, cleanup};
pub use repo::{RepoId, normalize_repo_path, repo_key};

use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// `git` could not be started (not installed, or `cwd` does not exist).
    #[error("could not run git: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("git {args} timed out after {after:?}")]
    Timeout { args: String, after: Duration },
    /// Non-zero exit. `code` is `None` when git was killed by a signal.
    #[error("git {args} failed ({code:?}): {stderr}")]
    Failed {
        args: String,
        code: Option<i32>,
        stderr: String,
    },
    /// `--path-format=absolute` is not understood (git < 2.31).
    #[error("git is too old: tide needs git 2.31 or newer")]
    TooOld,
    #[error("invalid revision {0:?}")]
    InvalidRev(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Rejects a revision a caller got from untrusted input before it reaches argv: a leading
/// `-` would be parsed as an option, and whitespace or NUL never belong in a ref name.
pub fn validate_rev(s: &str) -> Result<(), GitError> {
    let bad =
        s.is_empty() || s.starts_with('-') || s.chars().any(|c| c == '\0' || c.is_whitespace());
    if bad {
        return Err(GitError::InvalidRev(s.to_string()));
    }
    Ok(())
}
