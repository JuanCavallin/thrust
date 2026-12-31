//! Worktree mode (spec §4): `task start` makes a task worktree from the target's tip, and
//! `task done` on a worktree-mode board enqueues a merge item in the same transaction.

mod common;
mod gitrepo;

use common::*;
use gitrepo::*;
use thrust_board::service::merge::{self, ItemState};
use thrust_board::service::{BoardMode, Code};
use thrust_core::state::TaskStatus;

#[test]
fn done_in_worktree_mode_enqueues() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let (claimed, wt) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();

    // Done outside any worktree is refused and the task stays running (one transaction).
    expect_err(svc.mark_review(&a.id, "s1", None), Code::Conflict);
    // Done on the target branch itself would merge main into main.
    expect_err(
        svc.mark_review(&a.id, "s1", Some(&info(&repo.root))),
        Code::Conflict,
    );
    assert_eq!(
        svc.get_task(&a.id).unwrap().unwrap().status,
        TaskStatus::Running
    );
    assert!(merge::queue::list(&svc, Some(&b)).unwrap().is_empty());

    write(&wt.path, "src/a/new.txt", "work\n");
    let head = commit_all(&wt.path, "work");
    let t = svc.mark_review(&a.id, "s1", Some(&info(&wt.path))).unwrap();
    assert_eq!(t.status, TaskStatus::Review);

    let items = merge::queue::list(&svc, Some(&b)).unwrap();
    assert_eq!(items.len(), 1);
    let it = &items[0];
    assert_eq!(it.state, ItemState::Queued);
    assert_eq!(it.task_id, a.id);
    assert_eq!(it.branch, wt.branch);
    assert_eq!(it.head_sha, head);
    assert_eq!(Some(it.claim_token), claimed.claim_token);
    assert_eq!(it.attempt, 1);
    assert_eq!(it.fix_of, None);
    assert_eq!(merge::queue::next(&svc, None).unwrap().as_ref(), Some(it));
}

/// A worktree-mode `task done` is refused, naming why, when the branch changes nothing against
/// the target; the task stays running and nothing is queued. Uncommitted edits count: the drain
/// commits them.
#[test]
fn done_with_an_empty_diff_is_refused() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let (_, wt) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();

    let e = expect_err(
        svc.mark_review(&a.id, "s1", Some(&info(&wt.path))),
        Code::Conflict,
    );
    assert!(e.to_string().contains("no change against main"), "{e}");
    assert_eq!(
        svc.get_task(&a.id).unwrap().unwrap().status,
        TaskStatus::Running
    );
    assert!(merge::queue::list(&svc, Some(&b)).unwrap().is_empty());

    // A commit that is undone again leaves no change either.
    write(&wt.path, "src/a/new.txt", "work\n");
    commit_all(&wt.path, "work");
    git(&wt.path, &["rm", "-q", "src/a/new.txt"]);
    commit_all(&wt.path, "undo");
    let e = expect_err(
        svc.mark_review(&a.id, "s1", Some(&info(&wt.path))),
        Code::Conflict,
    );
    assert!(e.to_string().contains("no change against main"), "{e}");

    // The target moving on does not count as the branch's change.
    write(&repo.root, "README.md", "moved\n");
    commit_all(&repo.root, "main moves");
    expect_err(
        svc.mark_review(&a.id, "s1", Some(&info(&wt.path))),
        Code::Conflict,
    );

    // Uncommitted work is a change.
    write(&wt.path, "src/a/new.txt", "work\n");
    let t = svc.mark_review(&a.id, "s1", Some(&info(&wt.path))).unwrap();
    assert_eq!(t.status, TaskStatus::Review);
    assert_eq!(merge::queue::list(&svc, Some(&b)).unwrap().len(), 1);
}

/// A worktree-mode `task done` is refused while the session's last recorded test run failed;
/// a later passing run, or another session's failure, does not block it.
#[test]
fn done_after_a_failed_last_test_is_refused() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let (_, wt) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    write(&wt.path, "src/a/new.txt", "work\n");
    commit_all(&wt.path, "work");

    let ev = |session: &str, ok: bool| {
        svc.record_evidence(&a.id, session, "test", ok, serde_json::json!({}))
            .unwrap();
    };
    ev("s1", true);
    ev("s1", false);
    let e = expect_err(
        svc.mark_review(&a.id, "s1", Some(&info(&wt.path))),
        Code::Conflict,
    );
    assert!(e.to_string().contains("last test run failed"), "{e}");
    assert_eq!(
        svc.get_task(&a.id).unwrap().unwrap().status,
        TaskStatus::Running
    );
    assert!(merge::queue::list(&svc, Some(&b)).unwrap().is_empty());

    // Another session's failure is not this session's evidence.
    ev("s1", true);
    ev("other", false);
    let t = svc.mark_review(&a.id, "s1", Some(&info(&wt.path))).unwrap();
    assert_eq!(t.status, TaskStatus::Review);
}

#[test]
fn done_in_shared_mode_does_not() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Shared,
        None,
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    expect_err(
        svc.start_task(&a.id, "s1", None, &repo.root),
        Code::Conflict,
    );
    svc.claim(&b, "s1", Some(&a.id), None).unwrap().unwrap();
    git(&repo.root, &["switch", "-q", "-c", "feature"]);
    write(&repo.root, "src/a/new.txt", "work\n");
    commit_all(&repo.root, "work");
    let t = svc
        .mark_review(&a.id, "s1", Some(&info(&repo.root)))
        .unwrap();
    assert_eq!(t.status, TaskStatus::Review);
    assert!(merge::queue::list(&svc, None).unwrap().is_empty());
}

#[test]
fn start_creates_worktree_on_target() {
    let repo = Repo::new();
    // The target is not the checked-out branch: the worktree starts from its tip.
    git(&repo.root, &["branch", "integration"]);
    git(&repo.root, &["switch", "-q", "integration"]);
    write(&repo.root, "src/b/b.txt", "on integration\n");
    let tip = commit_all(&repo.root, "integration work");
    git(&repo.root, &["switch", "-q", "main"]);

    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("integration"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let (t, wt) = svc
        .start_task(&a.id, "s1", Some("agent-1"), &repo.root)
        .unwrap();
    assert_eq!(t.status, TaskStatus::Running);
    assert_eq!(t.claimed_by.as_deref(), Some("s1"));
    assert!(wt.created);
    assert_eq!(dunce(&wt.path), task_folder(&repo.root, &b, "a"));
    assert_eq!(wt.branch, format!("thrust/{}/a", merge::board_short(&b)));
    assert_eq!(merge::board_short(&b).len(), 8);
    assert_eq!(git(&wt.path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        git(&wt.path, &["symbolic-ref", "--short", "HEAD"]),
        wt.branch
    );

    // `.thrust/worktrees/` is excluded, so the person's checkout stays clean.
    let exclude = read(&repo.root, ".git/info/exclude");
    assert_eq!(
        exclude
            .lines()
            .filter(|l| *l == "/.thrust/worktrees/")
            .count(),
        1
    );
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), "");

    // Starting again (same holder) gives the same worktree back; a second exclude line is
    // never added. Another session cannot take a held task.
    let (_, again) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    assert!(!again.created);
    assert_eq!(dunce(&again.path), dunce(&wt.path));
    expect_err(
        svc.start_task(&a.id, "s2", None, &repo.root),
        Code::Conflict,
    );

    // Released, then started again: the kept branch is checked out again with its work.
    write(&wt.path, "src/a/wip.txt", "wip\n");
    let wip = commit_all(&wt.path, "wip");
    svc.release(&a.id, "s1").unwrap();
    thrust_git::worktree::remove(&thrust_git::Git::new(&repo.root), &wt.path, true).unwrap();
    let (_, back) = svc.start_task(&a.id, "s3", None, &repo.root).unwrap();
    assert!(back.created);
    assert_eq!(git(&back.path, &["rev-parse", "HEAD"]), wip);
    let exclude = read(&repo.root, ".git/info/exclude");
    assert_eq!(
        exclude
            .lines()
            .filter(|l| *l == "/.thrust/worktrees/")
            .count(),
        1
    );
}

/// Two boards of one repository may use the same task key: an ended board's folder, left behind,
/// does not stop the next board's task from starting.
#[test]
fn two_boards_with_the_same_task_key_both_start() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let start = |session: &str| {
        let b = board(
            &svc,
            &repo,
            BoardMode::Worktree,
            Some("main"),
            &[("a", "src/a/**")],
            None,
        );
        let a = task_by_key(&svc, &b, "a");
        let (_, wt) = svc.start_task(&a.id, session, None, &repo.root).unwrap();
        assert!(wt.created);
        svc.release(&a.id, session).unwrap();
        wt.path
    };
    let (one, two) = (start("s1"), start("s2"));
    assert_ne!(dunce(&one), dunce(&two));
    assert!(one.is_dir() && two.is_dir());
}

/// A task started before the folder carried the board's name keeps its old folder.
#[test]
fn a_recorded_folder_with_the_old_name_is_reused() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let old = repo.root.join(".thrust").join("worktrees").join("a");
    let branch = merge::task_branch(&b, "a");
    let git = thrust_git::Git::new(&repo.root);
    thrust_git::worktree::add(&git, &old, &branch, "main").unwrap();
    let (_, wt) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    assert!(!wt.created);
    assert_eq!(dunce(&wt.path), dunce(&old));
}

/// A task worktree starts from the target's tip as it is now, not from the base an earlier start
/// or an older cached checkout used: a new task, a requeued task whose worktree was kept and one
/// whose worktree was removed all begin at the current tip, while a branch holding work of its own
/// keeps it. The commit the branch forks from the target at is recorded for the merge queue.
#[test]
fn a_started_task_begins_at_the_targets_current_tip() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
        None,
    );
    let (a, bt, c) = (
        task_by_key(&svc, &b, "a"),
        task_by_key(&svc, &b, "b"),
        task_by_key(&svc, &b, "c"),
    );
    let old = repo.sha("main");
    let (_, wa) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    let (_, wc) = svc.start_task(&c.id, "s1", None, &repo.root).unwrap();
    write(&wc.path, "src/c/c.txt", "own work\n");
    let own = commit_all(&wc.path, "own work");
    let recorded = |id: &str| {
        f.store
            .read(|c| Ok(merge::recorded_base(c, id)))
            .unwrap()
            .unwrap()
    };
    assert_eq!(recorded(&a.id).as_deref(), Some(old.as_str()));

    // The target moves on while a and c are running.
    write(&repo.root, "src/z/z.txt", "landed\n");
    let tip = commit_all(&repo.root, "landed elsewhere");
    assert_ne!(tip, old);

    // A task started now begins at the tip, however old a cached checkout may be.
    let (_, wb) = svc.start_task(&bt.id, "s1", None, &repo.root).unwrap();
    assert_eq!(git(&wb.path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(recorded(&bt.id).as_deref(), Some(tip.as_str()));

    // Requeued with its worktree kept: still no work of its own, so it catches up.
    svc.release(&a.id, "s1").unwrap();
    let (_, again) = svc.start_task(&a.id, "s2", None, &repo.root).unwrap();
    assert_eq!(dunce(&again.path), dunce(&wa.path));
    assert_eq!(git(&again.path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(recorded(&a.id).as_deref(), Some(tip.as_str()));

    // Requeued after its worktree was removed (the branch survives): same.
    svc.release(&a.id, "s2").unwrap();
    thrust_git::worktree::remove(&thrust_git::Git::new(&repo.root), &wa.path, true).unwrap();
    git(&repo.root, &["branch", "-f", &wa.branch, &old]);
    let (_, back) = svc.start_task(&a.id, "s3", None, &repo.root).unwrap();
    assert_eq!(git(&back.path, &["rev-parse", "HEAD"]), tip);

    // A branch with work of its own keeps it; its recorded fork point stays where it forked.
    svc.release(&c.id, "s1").unwrap();
    let (_, kept) = svc.start_task(&c.id, "s2", None, &repo.root).unwrap();
    assert_eq!(git(&kept.path, &["rev-parse", "HEAD"]), own);
    assert_eq!(recorded(&c.id).as_deref(), Some(old.as_str()));
}

/// Final review I2: `task done` in the person's main checkout is refused (the drain would commit,
/// rebase and reset there); any linked worktree, thrust's or Claude Code's, still enqueues.
#[test]
fn done_in_main_checkout_is_refused() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    svc.start_task(&a.id, "s1", None, &repo.root).unwrap();

    // The main checkout, on a branch of its own: still the person's checkout.
    git(&repo.root, &["checkout", "-q", "-b", "mine"]);
    write(&repo.root, "src/a/new.txt", "work\n");
    commit_all(&repo.root, "work in main checkout");
    let main = info(&repo.root);
    assert!(main.main, "{main:?}");
    let e = expect_err(svc.mark_review(&a.id, "s1", Some(&main)), Code::Conflict);
    assert!(e.to_string().contains("thrust task start"), "{e}");
    assert_eq!(
        svc.get_task(&a.id).unwrap().unwrap().status,
        TaskStatus::Running
    );
    assert!(merge::queue::list(&svc, Some(&b)).unwrap().is_empty());

    // A linked worktree thrust did not make (Claude Code's isolation: "worktree") passes.
    let cc = repo.dir.path().join("cc");
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "cc",
            &cc.display().to_string(),
            "main",
        ],
    );
    let cc = dunce(&cc);
    write(&cc, "src/a/cc.txt", "cc\n");
    commit_all(&cc, "cc work");
    let linked = info(&cc);
    assert!(!linked.main, "{linked:?}");
    let t = svc.mark_review(&a.id, "s1", Some(&linked)).unwrap();
    assert_eq!(t.status, TaskStatus::Review);
    assert_eq!(merge::queue::list(&svc, Some(&b)).unwrap().len(), 1);
}

/// When git cannot list the worktrees (here: no repository at all) or the path does not
/// resolve, the check counts it as the person's checkout, so `task done` is refused rather than
/// letting the drain run there.
#[test]
fn main_worktree_check_fails_closed() {
    let repo = Repo::new();
    let plain = repo.dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(merge::is_main_worktree(&plain));
    assert!(merge::is_main_worktree(&repo.dir.path().join("missing")));
    assert!(merge::is_main_worktree(&repo.root));
}

/// Final review I2: `task claim` on a worktree-mode board points at `task start`.
#[test]
fn claim_on_worktree_board_hints_task_start() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["task", "claim", &a.id, "--session", "w1"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&format!("thrust task start {}", a.id)),
        "{text}"
    );
}
