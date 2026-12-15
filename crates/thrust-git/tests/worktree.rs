use std::fs;
use std::path::Path;

use thrust_git::worktree::{self, WorktreeEntry};
use thrust_git::{Git, GitError};

/// Identity and signing come from `-c` so the tests never depend on the user's git config.
const ID: [&str; 6] = [
    "-c",
    "user.name=thrust-test",
    "-c",
    "user.email=thrust@test.invalid",
    "-c",
    "commit.gpgsign=false",
];

fn git(dir: &Path, args: &[&str]) -> String {
    let mut all: Vec<&str> = ID.to_vec();
    all.extend_from_slice(args);
    Git::new(dir)
        .run(&all)
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
        .text()
}

/// A repo on `main` with two commits.
fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    for (i, msg) in ["one", "two"].iter().enumerate() {
        fs::write(dir.path().join("a.txt"), format!("{i}\n")).unwrap();
        git(dir.path(), &["add", "a.txt"]);
        git(dir.path(), &["commit", "-q", "-m", msg]);
    }
    dir
}

fn same(a: &Path, b: &Path) -> bool {
    fs::canonicalize(a).unwrap() == fs::canonicalize(b).unwrap()
}

fn find<'a>(list: &'a [WorktreeEntry], branch: &str) -> &'a WorktreeEntry {
    list.iter()
        .find(|e| e.branch.as_deref() == Some(branch))
        .unwrap_or_else(|| panic!("no worktree on {branch}: {list:?}"))
}

fn branch_exists(dir: &Path, branch: &str) -> bool {
    let r = format!("refs/heads/{branch}");
    Git::new(dir)
        .run(&["show-ref", "--verify", "--quiet", &r])
        .is_ok()
}

#[test]
fn add_creates_branch_at_base() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    // A space in the path and a branch with slashes, as `thrust/<board>/<key>` has.
    let wt = holder.path().join("my wt");
    let g = Git::new(repo.path());
    worktree::add(&g, &wt, "thrust/b1/k1", "main~1").unwrap();

    assert!(wt.join("a.txt").is_file());
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        git(repo.path(), &["rev-parse", "main~1"])
    );
    assert_eq!(git(&wt, &["branch", "--show-current"]), "thrust/b1/k1");
}

#[test]
fn add_rejects_option_like_input() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let g = Git::new(repo.path());
    let wt = holder.path().join("wt");
    assert!(matches!(
        worktree::add(&g, &wt, "-f", "main"),
        Err(GitError::InvalidRev(_))
    ));
    assert!(matches!(
        worktree::add(&g, &wt, "ok", "--orphan"),
        Err(GitError::InvalidRev(_))
    ));
    assert!(!wt.exists());
}

#[test]
fn add_fails_when_branch_exists() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let g = Git::new(repo.path());
    let r = worktree::add(&g, &holder.path().join("wt"), "main", "main");
    assert!(matches!(r, Err(GitError::Failed { .. })), "got {r:?}");
}

#[test]
fn list_reports_every_worktree() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let wt = holder.path().join("wt");
    let g = Git::new(repo.path());
    worktree::add(&g, &wt, "side", "main").unwrap();
    git(&wt, &["checkout", "-q", "--detach"]);
    let wt2 = holder.path().join("wt2");
    worktree::add(&g, &wt2, "side2", "main~1").unwrap();

    let list = worktree::list(&g).unwrap();
    assert_eq!(list.len(), 3, "{list:?}");
    let main = find(&list, "main");
    assert!(same(&main.path, repo.path()));
    assert_eq!(
        main.head.as_deref(),
        Some(git(repo.path(), &["rev-parse", "main"]).as_str())
    );
    assert_eq!(main.dirty, None, "list() must not run status");
    assert!(!main.bare && !main.locked && !main.prunable);

    let detached = list.iter().find(|e| same(&e.path, &wt)).unwrap();
    assert_eq!(detached.branch, None);
    assert!(detached.head.is_some());

    let side2 = find(&list, "side2");
    assert!(same(&side2.path, &wt2));
    assert_eq!(
        side2.head.as_deref(),
        Some(git(repo.path(), &["rev-parse", "main~1"]).as_str())
    );
}

#[test]
fn list_marks_missing_dir_prunable() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let wt = holder.path().join("wt");
    let g = Git::new(repo.path());
    worktree::add(&g, &wt, "side", "main").unwrap();
    fs::remove_dir_all(&wt).unwrap();
    let list = worktree::list(&g).unwrap();
    assert!(find(&list, "side").prunable);
    assert!(!find(&list, "main").prunable);
}

#[test]
fn list_with_status_and_is_dirty() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let wt = holder.path().join("wt");
    let g = Git::new(repo.path());
    worktree::add(&g, &wt, "side", "main").unwrap();
    assert!(!worktree::is_dirty(&wt).unwrap());

    fs::write(wt.join("new.txt"), "x\n").unwrap();
    assert!(worktree::is_dirty(&wt).unwrap(), "untracked file counts");
    let list = worktree::list_with_status(&g).unwrap();
    assert_eq!(find(&list, "side").dirty, Some(true));
    assert_eq!(find(&list, "main").dirty, Some(false));
}

#[test]
fn checked_out_at_finds_main_worktree() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let wt = holder.path().join("wt");
    let g = Git::new(repo.path());
    worktree::add(&g, &wt, "side", "main").unwrap();

    // Asked from a linked worktree, the answer is still the main checkout.
    let from_wt = Git::new(&wt);
    let at = worktree::checked_out_at(&from_wt, "main").unwrap().unwrap();
    assert!(same(&at, repo.path()), "{at:?}");
    let at = worktree::checked_out_at(&g, "refs/heads/main")
        .unwrap()
        .unwrap();
    assert!(same(&at, repo.path()));
    let at = worktree::checked_out_at(&g, "side").unwrap().unwrap();
    assert!(same(&at, &wt));

    git(repo.path(), &["branch", "loose"]);
    assert_eq!(worktree::checked_out_at(&g, "loose").unwrap(), None);
    assert!(matches!(
        worktree::checked_out_at(&g, "-main"),
        Err(GitError::InvalidRev(_))
    ));
}

#[test]
fn is_ancestor_checks_history() {
    let repo = init_repo();
    let g = Git::new(repo.path());
    assert!(worktree::is_ancestor(&g, "main~1", "main").unwrap());
    assert!(worktree::is_ancestor(&g, "main", "main").unwrap());
    assert!(!worktree::is_ancestor(&g, "main", "main~1").unwrap());
    // An unknown rev is an error, not "not an ancestor".
    assert!(matches!(
        worktree::is_ancestor(&g, "nope", "main"),
        Err(GitError::Failed { .. })
    ));
    assert!(matches!(
        worktree::is_ancestor(&g, "--all", "main"),
        Err(GitError::InvalidRev(_))
    ));
}

#[test]
fn remove_deletes_worktree_and_branch() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let g = Git::new(repo.path());

    let wt = holder.path().join("wt");
    worktree::add(&g, &wt, "gone", "main").unwrap();
    fs::write(wt.join("dirty.txt"), "x\n").unwrap();
    worktree::remove(&g, &wt, false).unwrap();
    assert!(!wt.exists());
    assert!(!branch_exists(repo.path(), "gone"));

    let wt2 = holder.path().join("wt2");
    worktree::add(&g, &wt2, "kept", "main").unwrap();
    worktree::remove(&g, &wt2, true).unwrap();
    assert!(!wt2.exists());
    assert!(branch_exists(repo.path(), "kept"));

    assert_eq!(worktree::list(&g).unwrap().len(), 1);
}

#[test]
fn remove_of_missing_dir_prunes() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let g = Git::new(repo.path());
    let wt = holder.path().join("wt");
    worktree::add(&g, &wt, "side", "main").unwrap();
    fs::remove_dir_all(&wt).unwrap();
    worktree::remove(&g, &wt, false).unwrap();
    assert_eq!(worktree::list(&g).unwrap().len(), 1);
    assert!(!branch_exists(repo.path(), "side"));
}

#[cfg(windows)]
#[test]
fn remove_retries_locked_dir() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;

    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let g = Git::new(repo.path());
    let wt = holder.path().join("wt");
    worktree::add(&g, &wt, "side", "main").unwrap();

    // Share mode READ only (no FILE_SHARE_DELETE): nobody can delete the file while it is
    // open, which is what an editor or an indexer holding a file does to `git worktree remove`.
    const FILE_SHARE_READ: u32 = 1;
    let handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(wt.join("a.txt"))
        .unwrap();
    assert!(
        fs::remove_file(wt.join("a.txt")).is_err(),
        "the open handle should block deletion"
    );
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(handle);
    });

    worktree::remove(&g, &wt, false).unwrap();
    releaser.join().unwrap();
    assert!(!wt.exists());
    let list = worktree::list(&g).unwrap();
    assert_eq!(list.len(), 1, "the entry is pruned: {list:?}");
    assert!(!branch_exists(repo.path(), "side"));
}

#[test]
fn remove_refuses_main_worktree() {
    let repo = init_repo();
    let g = Git::new(repo.path());
    let head = git(repo.path(), &["rev-parse", "main"]);
    let r = worktree::remove(&g, repo.path(), false);
    assert!(
        matches!(r, Err(GitError::NotLinkedWorktree(_))),
        "got {r:?}"
    );
    assert!(repo.path().join("a.txt").is_file());
    assert!(repo.path().join(".git").exists());
    assert_eq!(git(repo.path(), &["rev-parse", "main"]), head);
}

#[test]
fn remove_refuses_unknown_dir() {
    let repo = init_repo();
    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("keep.txt"), "x\n").unwrap();
    let g = Git::new(repo.path());
    let r = worktree::remove(&g, other.path(), false);
    assert!(
        matches!(r, Err(GitError::NotLinkedWorktree(_))),
        "got {r:?}"
    );
    assert!(other.path().join("keep.txt").is_file());
}

#[test]
fn remove_refuses_locked_worktree() {
    let repo = init_repo();
    let holder = tempfile::tempdir().unwrap();
    let g = Git::new(repo.path());
    let wt = holder.path().join("wt");
    worktree::add(&g, &wt, "side", "main").unwrap();
    git(
        repo.path(),
        &["worktree", "lock", "--", wt.to_str().unwrap()],
    );
    let r = worktree::remove(&g, &wt, false);
    assert!(matches!(r, Err(GitError::WorktreeLocked(_))), "got {r:?}");
    assert!(wt.join("a.txt").is_file());
    assert!(branch_exists(repo.path(), "side"));
}

#[test]
fn remove_resolves_relative_path_against_repo_cwd() {
    let repo = init_repo();
    let g = Git::new(repo.path());
    let rel = Path::new(".thrust").join("worktrees").join("k1");
    worktree::add(&g, &repo.path().join(&rel), "thrust/b/k1", "main").unwrap();
    // The process cwd is not the repo, so this only works if `rel` is joined to `g.cwd()`.
    worktree::remove(&g, &rel, false).unwrap();
    assert!(!repo.path().join(&rel).exists());
    assert!(!branch_exists(repo.path(), "thrust/b/k1"));
}
