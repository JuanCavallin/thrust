//! The worktree pool: task worktrees leased from persistent slots that keep `target/`, grown on
//! demand, released on landing; a persistent base-check slot; off unless `worktrees.pool`.

mod common;
mod gitrepo;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, VerifyFn, drain_with};
use thrust_board::service::merge::{self, ItemState, pool};
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;
use thrust_git::Git;

/// A repo with `target/` ignored and, when `on`, the pool turned on in `.thrust/settings.json`.
fn pool_repo(on: bool) -> Repo {
    let repo = Repo::new();
    write(&repo.root, ".gitignore", "/target/\n");
    if on {
        write(
            &repo.root,
            ".thrust/settings.json",
            "{\"worktrees\": {\"pool\": true}}\n",
        );
    }
    commit_all(&repo.root, "setup");
    repo
}

fn slot(repo: &Repo, name: &str) -> PathBuf {
    repo.root.join(".thrust/worktrees").join(name)
}

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

fn lease(repo: &Repo, branch: &str) -> PathBuf {
    pool::lease(&Git::new(&repo.root), &repo.root, branch, &repo.sha("main"))
        .unwrap()
        .path
}

/// The branch checked out at `dir`, `None` when detached.
fn branch_at(dir: &Path) -> Option<String> {
    let out = git_raw(dir, &["symbolic-ref", "-q", "--short", "HEAD"]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn branch_exists(repo: &Repo, branch: &str) -> bool {
    git_raw(
        &repo.root,
        &[
            "rev-parse",
            "-q",
            "--verify",
            &format!("refs/heads/{branch}"),
        ],
    )
    .status
    .success()
}

fn ran(exit: i32) -> RunResult {
    RunResult {
        exit,
        output_tail: if exit == 0 { "ok" } else { "boom" }.into(),
        timed_out: false,
    }
}

/// A verify that is red wherever `RED` exists, recording each cwd.
fn verify(calls: &Rc<RefCell<Vec<PathBuf>>>) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd| {
        calls.borrow_mut().push(cwd.to_path_buf());
        ran(if cwd.join("RED").exists() { 1 } else { 0 })
    })
}

fn drain(svc: &Service<'_>, f: &Fixture, o: DrainOptions<'_>) {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    drain_with(svc, &l, o).unwrap();
}

fn wboard(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)]) -> String {
    board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        tasks,
        Some(&["check"]),
    )
}

/// Starts `key`, commits `rel` in its worktree and marks it done; returns (task id, worktree).
fn start_done(svc: &Service<'_>, repo: &Repo, b: &str, key: &str, rel: &str) -> (String, PathBuf) {
    let t = task_by_key(svc, b, key);
    let (_, wt) = svc.start_task(&t.id, key, None, &repo.root).unwrap();
    write(&wt.path, rel, "work\n");
    commit_all(&wt.path, "work");
    svc.mark_review(&t.id, key, Some(&info(&wt.path))).unwrap();
    (t.id, wt.path)
}

#[test]
fn task_start_leases_a_pool_slot() {
    let repo = pool_repo(true);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let a = task_by_key(&svc, &b, "a");
    let (_, wt) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    assert_eq!(name(&wt.path), "pool-1");
    assert!(wt.created);
    assert_eq!(branch_at(&wt.path).as_deref(), Some(wt.branch.as_str()));
    assert!(pool::is_slot(&repo.root, &wt.path));
    // A second start by the holder prints the same slot.
    let (_, again) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    assert_eq!(dunce(&again.path), dunce(&wt.path));
    assert!(!again.created);
}

#[test]
fn a_released_slot_is_reused_with_its_target_kept() {
    let repo = pool_repo(true);
    let git = Git::new(&repo.root);
    let s = lease(&repo, "thrust/x/a");
    write(&s, "target/debug/keep.bin", "warm\n");
    write(&s, "scratch.txt", "untracked\n");
    git_raw(&s, &["clean", "-fdq"]); // the caller releases a clean slot
    pool::release(&git, &repo.root, &s, Some("thrust/x/a")).unwrap();
    assert_eq!(branch_at(&s), None, "detached once released");
    assert!(
        !branch_exists(&repo, "thrust/x/a"),
        "the landed branch is deleted"
    );

    let again = lease(&repo, "thrust/x/b");
    assert_eq!(dunce(&again), dunce(&s));
    assert_eq!(read(&again, "target/debug/keep.bin"), "warm\n");
    assert_eq!(branch_at(&again).as_deref(), Some("thrust/x/b"));
}

#[test]
fn the_pool_grows_when_every_slot_is_held_and_prefers_a_warm_slot() {
    let repo = pool_repo(true);
    let git = Git::new(&repo.root);
    let names: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|k| name(&lease(&repo, &format!("thrust/x/{k}"))))
        .collect();
    assert_eq!(names, ["pool-1", "pool-2", "pool-3"]);
    // Free pool-1 (cold) and pool-3 (warm): the warm one goes first.
    write(&slot(&repo, "pool-3"), "target/x", "warm\n");
    pool::release(&git, &repo.root, &slot(&repo, "pool-1"), None).unwrap();
    pool::release(&git, &repo.root, &slot(&repo, "pool-3"), None).unwrap();
    assert_eq!(name(&lease(&repo, "thrust/x/d")), "pool-3");
    assert_eq!(name(&lease(&repo, "thrust/x/e")), "pool-1");
    assert_eq!(name(&lease(&repo, "thrust/x/f")), "pool-4");
    // Leasing a branch some slot already holds returns that slot.
    assert_eq!(name(&lease(&repo, "thrust/x/b")), "pool-2");
}

#[test]
fn concurrent_leases_never_share_a_slot() {
    let repo = pool_repo(true);
    let root = repo.root.clone();
    let base = repo.sha("main");
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let (root, base) = (root.clone(), base.clone());
            std::thread::spawn(move || {
                pool::lease(&Git::new(&root), &root, &format!("thrust/x/t{i}"), &base)
                    .unwrap()
                    .path
            })
        })
        .collect();
    let mut got: Vec<String> = handles
        .into_iter()
        .map(|h| name(&h.join().unwrap()))
        .collect();
    got.sort();
    assert_eq!(got, ["pool-1", "pool-2", "pool-3", "pool-4"]);
}

#[test]
fn landing_releases_the_slot_for_the_next_task() {
    let repo = pool_repo(true);
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, wt) = start_done(&svc, &repo, &b, "a", "src/a/new.txt");
    write(&wt, "target/keep.bin", "warm\n");
    let branch = svc.get_task(&a).unwrap().unwrap().review_branch.unwrap();
    let calls = Rc::new(RefCell::new(Vec::new()));
    drain(
        &svc,
        &f,
        DrainOptions {
            verify: verify(&calls),
            ..DrainOptions::new(true)
        },
    );
    assert_eq!(
        merge::queue::list(&svc, None).unwrap()[0].state,
        ItemState::Landed
    );
    assert_eq!(svc.get_task(&a).unwrap().unwrap().status, TaskStatus::Done);
    assert!(wt.is_dir(), "a pool slot is never removed");
    assert_eq!(branch_at(&wt), None);
    assert!(!branch_exists(&repo, &branch));

    let bt = task_by_key(&svc, &b, "b");
    let (_, next) = svc.start_task(&bt.id, "s2", None, &repo.root).unwrap();
    assert_eq!(dunce(&next.path), dunce(&wt));
    assert_eq!(read(&next.path, "target/keep.bin"), "warm\n");
}

#[test]
fn a_dirty_slot_is_kept_on_its_branch_at_landing() {
    let repo = pool_repo(true);
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = start_done(&svc, &repo, &b, "a", "src/a/new.txt");
    let branch = svc.get_task(&a).unwrap().unwrap().review_branch.unwrap();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let wt2 = wt.clone();
    drain(
        &svc,
        &f,
        DrainOptions {
            verify: verify(&calls),
            // Edits made after the gate stay uncommitted in the slot.
            after_gate: Some(Box::new(move |_, _| {
                write(&wt2, "src/a/late.txt", "late\n")
            })),
            ..DrainOptions::new(true)
        },
    );
    assert_eq!(
        merge::queue::list(&svc, None).unwrap()[0].state,
        ItemState::Landed
    );
    assert_eq!(branch_at(&wt).as_deref(), Some(branch.as_str()));
    assert_eq!(read(&wt, "src/a/late.txt"), "late\n");
    // Not free: the next lease grows the pool.
    assert_eq!(name(&lease(&repo, "thrust/x/other")), "pool-2");
}

#[test]
fn the_base_slot_is_reused_and_reset() {
    let repo = pool_repo(true);
    let git = Git::new(&repo.root);
    let first = repo.sha("main");
    let s = pool::base_slot(&git, &repo.root, &first).expect("the base slot");
    assert_eq!(name(&s.path), "pool-base");
    assert!(pool::is_slot(&repo.root, &s.path));
    assert!(
        pool::base_slot(&git, &repo.root, &first).is_none(),
        "busy while held"
    );
    write(&s.path, "target/warm.bin", "warm\n");
    write(&s.path, "README.md", "edited\n");
    write(&s.path, "stray.txt", "untracked\n");
    let path = s.path.clone();
    drop(s);

    write(&repo.root, "src/a/more.txt", "more\n");
    let second = commit_all(&repo.root, "more");
    let s = pool::base_slot(&git, &repo.root, &second).expect("the base slot again");
    assert_eq!(dunce(&s.path), dunce(&path));
    assert_eq!(git_raw_head(&s.path), second);
    assert_eq!(read(&s.path, "README.md"), "hello\n");
    assert!(!s.path.join("stray.txt").exists());
    assert_eq!(read(&s.path, "target/warm.bin"), "warm\n");
}

fn git_raw_head(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn the_gate_base_check_runs_in_the_base_slot() {
    let repo = pool_repo(true);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    start_done(&svc, &repo, &b, "a", "RED");
    let calls = Rc::new(RefCell::new(Vec::new()));
    drain(
        &svc,
        &f,
        DrainOptions {
            verify: verify(&calls),
            ..DrainOptions::new(true)
        },
    );
    let calls = calls.borrow();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(name(&calls[2]), "pool-base");
    assert!(calls[2].is_dir(), "the base slot is kept");
}

#[test]
fn without_the_setting_tasks_get_their_own_worktree() {
    let repo = pool_repo(false);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let a = task_by_key(&svc, &b, "a");
    let (_, wt) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    assert_eq!(dunce(&wt.path), task_folder(&repo.root, &b, "a"));
    assert!(!pool::is_slot(&repo.root, &wt.path));
    assert!(!pool::enabled(&repo.root));
}
