//! A worktree's full state (tracked and untracked files, ignored ones excluded) saved as a
//! commit whose parent is HEAD, without moving HEAD or touching the real index.
//!
//! The commit is built through a temporary index: `add -A` and `write-tree` run against a
//! scratch git dir next to the worktree's own (a copy of its index, a `commondir` pointing at
//! the shared repo, HEAD), which is what `GIT_INDEX_FILE` would give without needing an env
//! hook in [`Git`]. Objects land in the shared object store; `commit-tree` and `update-ref` then
//! run on the real repo. The scratch dir is removed when the call returns.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Git, GitError, validate_rev};

/// A saved worktree state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The WIP commit.
    pub sha: String,
    /// Its parent: HEAD when the snapshot was taken (`None` on an unborn branch).
    pub parent: Option<String>,
}

/// Commits the worktree's full state (ignored files excluded) with `message` and HEAD as
/// parent. `None` when nothing differs from HEAD. HEAD, the index and the files are unchanged.
pub fn snapshot(git: &Git, message: &str) -> Result<Option<Snapshot>, GitError> {
    let head = head(git)?;
    let git_dir = abs_path(git, "--git-dir")?;
    let top = PathBuf::from(git.run(&["rev-parse", "--show-toplevel"])?.text());
    let common = git.common_dir()?;
    let scratch = Scratch::new(&git_dir, &common, head.as_deref())?;
    let dir_arg = format!("--git-dir={}", scratch.0.display());
    let tree_arg = format!("--work-tree={}", top.display());
    let index = git_dir.join("index");
    if index.is_file() {
        fs::copy(&index, scratch.0.join("index"))?;
    } else if let Some(h) = &head {
        git.run(&[&dir_arg, &tree_arg, "read-tree", h])?;
    }
    git.run(&[&dir_arg, &tree_arg, "add", "-A"])?;
    let tree = git.run(&[&dir_arg, &tree_arg, "write-tree"])?.text();
    drop(scratch);
    if let Some(h) = &head {
        let base = git.run(&["rev-parse", &format!("{h}^{{tree}}")])?.text();
        if base == tree {
            return Ok(None);
        }
    }
    let mut args: Vec<&str> = ident(git);
    args.extend(["commit-tree", &tree]);
    if let Some(h) = &head {
        args.extend(["-p", h]);
    }
    args.extend(["-m", message]);
    let sha = git.run(&args)?.text();
    Ok(Some(Snapshot { sha, parent: head }))
}

/// [`snapshot`], then points `ref_name` at it. `None` (and no ref) when nothing differs from
/// HEAD.
pub fn checkpoint(git: &Git, message: &str, ref_name: &str) -> Result<Option<Snapshot>, GitError> {
    validate_rev(ref_name)?;
    let Some(s) = snapshot(git, message)? else {
        return Ok(None);
    };
    git.run(&["update-ref", "-m", "thrust checkpoint", ref_name, &s.sha])?;
    Ok(Some(s))
}

/// Puts the worktree back at HEAD: tracked changes reverted, untracked files removed, ignored
/// files (build output) kept.
pub fn reset_to_head(git: &Git) -> Result<(), GitError> {
    git.run(&["reset", "--hard", "-q", "HEAD"])?;
    git.run(&["clean", "-fdq"])?;
    Ok(())
}

/// Puts a checkpoint's work back: what commit `sha` changed against its parent is applied to the
/// worktree (3-way, so HEAD need not be that parent) and left uncommitted and unstaged, the way
/// it was when the checkpoint was taken. Added files come back untracked and deleted ones deleted.
///
/// The worktree must be clean. On a conflict (or any git failure) it is reset to HEAD again and
/// the error is returned, so a failed restore leaves nothing half applied.
pub fn restore(git: &Git, sha: &str) -> Result<(), GitError> {
    validate_rev(sha)?;
    let applied = git
        .run(&["cherry-pick", "--no-commit", sha])
        .and_then(|_| git.run(&["reset", "-q"]));
    if applied.is_err() {
        // Nothing but this call touched the clean worktree, so putting it back is safe.
        let _ = git.run(&["cherry-pick", "--quit"]);
        let _ = reset_to_head(git);
    }
    applied.map(|_| ())
}

/// HEAD's sha, `None` on an unborn branch.
fn head(git: &Git) -> Result<Option<String>, GitError> {
    match git.run(&["rev-parse", "--verify", "-q", "HEAD"]) {
        Ok(o) => Ok(Some(o.text())),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

fn abs_path(git: &Git, what: &str) -> Result<PathBuf, GitError> {
    let out = git
        .run(&["rev-parse", "--path-format=absolute", what])?
        .text();
    crate::repo::absolute_or_too_old(out.trim())
}

/// `-c user.name=thrust -c user.email=thrust@localhost` when the repo has no identity, so a
/// checkpoint never fails on a machine without one.
fn ident(git: &Git) -> Vec<&'static str> {
    match git.run(&["config", "--get", "user.email"]) {
        Ok(_) => Vec::new(),
        Err(_) => vec![
            "-c",
            "user.name=thrust",
            "-c",
            "user.email=thrust@localhost",
        ],
    }
}

/// The scratch git dir: removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(git_dir: &Path, common: &Path, head: Option<&str>) -> Result<Scratch, GitError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        for i in 0..100u32 {
            let dir = git_dir.join(format!(
                "thrust-snapshot-{}-{nanos:x}-{i}",
                std::process::id()
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let s = Scratch(dir);
                    fs::write(s.0.join("commondir"), common.to_string_lossy().as_bytes())?;
                    let head = match head {
                        Some(h) => format!("{h}\n"),
                        None => "ref: refs/heads/thrust-snapshot-unborn\n".to_owned(),
                    };
                    fs::write(s.0.join("HEAD"), head)?;
                    return Ok(s);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(GitError::Io(std::io::Error::other(
            "no free name for the snapshot scratch dir",
        )))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, Git) {
        let d = tempfile::tempdir().unwrap();
        let git = Git::new(d.path());
        git.run(&["init", "-q", "-b", "main"]).unwrap();
        git.run(&["config", "user.email", "t@t"]).unwrap();
        git.run(&["config", "user.name", "t"]).unwrap();
        fs::write(d.path().join(".gitignore"), "ignored/\n").unwrap();
        fs::write(d.path().join("a.txt"), "a\n").unwrap();
        git.run(&["add", "-A"]).unwrap();
        git.run(&["commit", "-qm", "init"]).unwrap();
        (d, git)
    }

    fn show(git: &Git, rev: &str) -> Option<String> {
        git.run(&["show", rev]).ok().map(|o| o.text())
    }

    #[test]
    fn snapshot_keeps_head_and_index_and_takes_untracked_files() {
        let (d, git) = repo();
        let head = git.run(&["rev-parse", "HEAD"]).unwrap().text();
        fs::write(d.path().join("a.txt"), "changed\n").unwrap();
        fs::write(d.path().join("staged.txt"), "s\n").unwrap();
        git.run(&["add", "staged.txt"]).unwrap();
        fs::create_dir_all(d.path().join("new/dir")).unwrap();
        fs::write(d.path().join("new/dir/u.txt"), "u\n").unwrap();
        fs::create_dir_all(d.path().join("ignored")).unwrap();
        fs::write(d.path().join("ignored/x"), "x\n").unwrap();
        let status = git.run(&["status", "--porcelain"]).unwrap().text();
        let index = fs::read(d.path().join(".git/index")).unwrap();

        let s = snapshot(&git, "WIP: test").unwrap().expect("a change");
        assert_eq!(s.parent.as_deref(), Some(head.as_str()));
        assert_eq!(git.run(&["rev-parse", "HEAD"]).unwrap().text(), head);
        assert_eq!(fs::read(d.path().join(".git/index")).unwrap(), index);
        assert_eq!(git.run(&["status", "--porcelain"]).unwrap().text(), status);
        assert_eq!(
            show(&git, &format!("{}:a.txt", s.sha)).as_deref(),
            Some("changed")
        );
        assert!(show(&git, &format!("{}:staged.txt", s.sha)).is_some());
        assert!(show(&git, &format!("{}:new/dir/u.txt", s.sha)).is_some());
        assert!(show(&git, &format!("{}:ignored/x", s.sha)).is_none());
        let parent = git.run(&["rev-parse", &format!("{}^", s.sha)]).unwrap();
        assert_eq!(parent.text(), head);
        let msg = git.run(&["log", "-1", "--format=%s", &s.sha]).unwrap();
        assert_eq!(msg.text(), "WIP: test");
        let left: Vec<_> = fs::read_dir(d.path().join(".git"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("thrust-snapshot")
            })
            .collect();
        assert!(left.is_empty(), "scratch dir removed");
    }

    #[test]
    fn a_clean_worktree_has_nothing_to_snapshot() {
        let (d, git) = repo();
        fs::create_dir_all(d.path().join("ignored")).unwrap();
        fs::write(d.path().join("ignored/x"), "x\n").unwrap();
        assert_eq!(snapshot(&git, "WIP").unwrap(), None);
        assert_eq!(
            checkpoint(&git, "WIP", "refs/thrust/checkpoints/a/1").unwrap(),
            None
        );
        assert!(
            git.run(&["rev-parse", "--verify", "-q", "refs/thrust/checkpoints/a/1"])
                .is_err()
        );
    }

    #[test]
    fn checkpoint_sets_the_ref_and_reset_cleans_the_worktree() {
        let (d, git) = repo();
        fs::write(d.path().join("a.txt"), "changed\n").unwrap();
        fs::write(d.path().join("u.txt"), "u\n").unwrap();
        fs::create_dir_all(d.path().join("ignored")).unwrap();
        fs::write(d.path().join("ignored/x"), "x\n").unwrap();
        let s = checkpoint(&git, "WIP: a", "refs/thrust/checkpoints/a/1")
            .unwrap()
            .unwrap();
        let at = git
            .run(&["rev-parse", "refs/thrust/checkpoints/a/1"])
            .unwrap();
        assert_eq!(at.text(), s.sha);
        reset_to_head(&git).unwrap();
        assert_eq!(git.run(&["status", "--porcelain"]).unwrap().text(), "");
        assert_eq!(fs::read_to_string(d.path().join("a.txt")).unwrap(), "a\n");
        assert!(!d.path().join("u.txt").exists());
        assert!(d.path().join("ignored/x").exists(), "ignored files stay");
    }

    #[test]
    fn a_linked_worktree_snapshots_into_the_shared_repo() {
        let (d, git) = repo();
        let wt = d.path().join("wt");
        git.run(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "task",
            &wt.display().to_string(),
        ])
        .unwrap();
        let wgit = Git::new(&wt);
        fs::write(wt.join("w.txt"), "w\n").unwrap();
        let s = checkpoint(&wgit, "WIP: w", "refs/thrust/checkpoints/w/1")
            .unwrap()
            .unwrap();
        // Refs and objects are shared: the main worktree sees the checkpoint.
        assert!(show(&git, "refs/thrust/checkpoints/w/1:w.txt").is_some());
        assert_eq!(
            wgit.run(&["status", "--porcelain"]).unwrap().text(),
            "?? w.txt"
        );
        assert_eq!(
            s.parent,
            Some(git.run(&["rev-parse", "task"]).unwrap().text())
        );
    }

    #[test]
    fn an_unborn_branch_snapshots_without_a_parent() {
        let d = tempfile::tempdir().unwrap();
        let git = Git::new(d.path());
        git.run(&["init", "-q"]).unwrap();
        fs::write(d.path().join("f"), "f\n").unwrap();
        let s = snapshot(&git, "WIP").unwrap().unwrap();
        assert_eq!(s.parent, None);
        assert!(show(&git, &format!("{}:f", s.sha)).is_some());
    }

    #[test]
    fn restore_brings_the_work_back_uncommitted_after_a_reset() {
        let (d, git) = repo();
        fs::write(d.path().join("a.txt"), "changed\n").unwrap();
        fs::write(d.path().join("u.txt"), "u\n").unwrap();
        let s = checkpoint(&git, "WIP: a", "refs/thrust/checkpoints/a/1")
            .unwrap()
            .unwrap();
        reset_to_head(&git).unwrap();
        assert_eq!(git.run(&["status", "--porcelain"]).unwrap().text(), "");

        restore(&git, &s.sha).unwrap();
        assert_eq!(
            fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "changed\n"
        );
        assert_eq!(fs::read_to_string(d.path().join("u.txt")).unwrap(), "u\n");
        // Uncommitted and unstaged, as it was when it was saved; HEAD has not moved.
        assert_eq!(
            git.run(&["status", "--porcelain"]).unwrap().text(),
            " M a.txt\n?? u.txt"
        );
        assert_eq!(
            git.run(&["rev-parse", "HEAD"]).unwrap().text(),
            s.parent.unwrap()
        );
    }

    #[test]
    fn restore_keeps_a_deletion_and_applies_onto_a_moved_head() {
        let (d, git) = repo();
        fs::write(d.path().join("b.txt"), "b\n").unwrap();
        git.run(&["add", "-A"]).unwrap();
        git.run(&["commit", "-qm", "b"]).unwrap();
        fs::remove_file(d.path().join("b.txt")).unwrap();
        fs::write(d.path().join("w.txt"), "w\n").unwrap();
        let s = checkpoint(&git, "WIP: a", "refs/thrust/checkpoints/a/1")
            .unwrap()
            .unwrap();
        reset_to_head(&git).unwrap();
        // The base moved on since the checkpoint: another file changed.
        fs::write(d.path().join("a.txt"), "moved\n").unwrap();
        git.run(&["commit", "-qam", "moved"]).unwrap();

        restore(&git, &s.sha).unwrap();
        assert!(!d.path().join("b.txt").exists(), "the deletion is restored");
        assert_eq!(fs::read_to_string(d.path().join("w.txt")).unwrap(), "w\n");
        assert_eq!(
            fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "moved\n"
        );
    }

    #[test]
    fn a_conflicting_restore_leaves_the_worktree_clean() {
        let (d, git) = repo();
        fs::write(d.path().join("a.txt"), "mine\n").unwrap();
        let s = checkpoint(&git, "WIP: a", "refs/thrust/checkpoints/a/1")
            .unwrap()
            .unwrap();
        reset_to_head(&git).unwrap();
        fs::write(d.path().join("a.txt"), "theirs\n").unwrap();
        git.run(&["commit", "-qam", "theirs"]).unwrap();

        assert!(restore(&git, &s.sha).is_err());
        assert_eq!(git.run(&["status", "--porcelain"]).unwrap().text(), "");
        assert_eq!(
            fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "theirs\n"
        );
    }
}
