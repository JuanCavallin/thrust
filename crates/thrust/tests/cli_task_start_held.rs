//! A dispatched worker is pre-bound to its task (it already holds it) before it runs
//! `task start`. That start must still make and record the task's worktree: the gate reads
//! `review_worktree` to know where the worker works.

mod common;
mod gitrepo;

use common::*;
use gitrepo::*;
use std::process::Output;
use thrust_board::service::BoardMode;
use thrust_core::state::TaskStatus;

fn thrust(repo: &Repo, db: &std::path::Path, args: &[&str]) -> Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

#[test]
fn a_holder_may_task_start_its_own_task() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let db = f.path();
    // The board's creator is "planner", so "w1" holding a task makes it a worker.
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**"), ("b", "src/b/**")],
        None,
    );
    let a = task_by_key(&svc, &b, "a");
    let other = task_by_key(&svc, &b, "b");

    let claim = thrust(&repo, &db, &["task", "claim", &a.id, "--session", "w1"]);
    assert!(claim.status.success(), "{claim:?}");
    assert_eq!(svc.get_task(&a.id).unwrap().unwrap().review_worktree, None);

    let start = thrust(&repo, &db, &["task", "start", &a.id, "--session", "w1"]);
    assert!(start.status.success(), "{start:?}");
    let t = svc.get_task(&a.id).unwrap().unwrap();
    assert_eq!(t.status, TaskStatus::Running);
    assert_eq!(t.claimed_by.as_deref(), Some("w1"));
    let recorded = t.review_worktree.expect("task start records the worktree");
    let wt = dunce(std::path::Path::new(&recorded));
    assert_eq!(wt, repo.root.join(".thrust").join("worktrees").join("a"));
    assert!(wt.is_dir(), "{}", wt.display());
    let text = String::from_utf8_lossy(&start.stdout);
    assert!(text.contains("worktree: "), "{text}");
    assert!(text.contains(&recorded), "{text}");

    // Starting or claiming another task while holding one is still refused.
    for verb in ["start", "claim"] {
        let out = thrust(&repo, &db, &["task", verb, &other.id, "--session", "w1"]);
        assert!(!out.status.success(), "{verb}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("only act on their own task"), "{verb}: {err}");
    }
    assert_eq!(
        svc.get_task(&other.id).unwrap().unwrap().status,
        TaskStatus::Ready
    );
}
