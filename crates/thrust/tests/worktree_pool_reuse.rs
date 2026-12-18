//! Worktree pool hardening: a task reuses its recorded worktree only while that slot is still on
//! the task's own branch, cancelling a task returns its clean pool slot (a dirty one is kept and
//! noted), and `thrust setup --write` keeps the `worktrees` and `publish` settings.

mod common;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use gitrepo::*;
use serde_json::Value;
use thrust_board::service::merge::pool;
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;

/// A repo with `target/` ignored and the pool on.
fn pool_repo() -> Repo {
    let repo = Repo::new();
    write(&repo.root, ".gitignore", "/target/\n");
    write(
        &repo.root,
        ".thrust/settings.json",
        "{\"worktrees\": {\"pool\": true}}\n",
    );
    commit_all(&repo.root, "setup");
    repo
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

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

/// The branch checked out at `dir`, `None` when detached.
fn branch_at(dir: &Path) -> Option<String> {
    let out = git_raw(dir, &["symbolic-ref", "-q", "--short", "HEAD"]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[test]
fn a_reopened_task_does_not_take_a_slot_another_task_holds() {
    let repo = pool_repo();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let a = task_by_key(&svc, &b, "a");
    let (_, wa) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    assert_eq!(name(&wa.path), "pool-1");
    write(&wa.path, "src/a/x.txt", "a\n");
    commit_all(&wa.path, "a work");

    // Cancelled clean: the slot is free again and task b leases it.
    let cancelled = svc.cancel_task(&a.id).unwrap();
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    assert_eq!(branch_at(&wa.path), None, "a clean slot is released");
    let bt = task_by_key(&svc, &b, "b");
    let (_, wb) = svc.start_task(&bt.id, "s2", None, &repo.root).unwrap();
    assert_eq!(dunce(&wb.path), dunce(&wa.path));

    // `a` again: its recorded slot now holds `b`, so it leases another slot on its own branch.
    svc.retry(&a.id).unwrap();
    let (t, again) = svc.start_task(&a.id, "s3", None, &repo.root).unwrap();
    assert_eq!(name(&again.path), "pool-2");
    assert_eq!(again.branch, wa.branch);
    assert_eq!(branch_at(&again.path).as_deref(), Some(wa.branch.as_str()));
    assert_eq!(
        read(&again.path, "src/a/x.txt"),
        "a\n",
        "the branch kept its work"
    );
    assert_eq!(
        dunce(Path::new(t.review_worktree.as_deref().unwrap())),
        dunce(&again.path)
    );
    assert_eq!(branch_at(&wb.path).as_deref(), Some(wb.branch.as_str()));
}

#[test]
fn a_detached_recorded_slot_is_not_reused() {
    let repo = pool_repo();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let a = task_by_key(&svc, &b, "a");
    let (_, wa) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    svc.cancel_task(&a.id).unwrap();
    assert_eq!(branch_at(&wa.path), None);
    svc.retry(&a.id).unwrap();
    // The free slot is leased again (switched back to the branch), not handed over detached.
    let (_, again) = svc.start_task(&a.id, "s2", None, &repo.root).unwrap();
    assert_eq!(dunce(&again.path), dunce(&wa.path));
    assert_eq!(branch_at(&again.path).as_deref(), Some(wa.branch.as_str()));
}

#[test]
fn cancel_keeps_a_dirty_slot_and_notes_it() {
    let repo = pool_repo();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let a = task_by_key(&svc, &b, "a");
    let (_, wa) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    write(&wa.path, "src/a/wip.txt", "uncommitted\n");
    let t = svc.cancel_task(&a.id).unwrap();
    assert_eq!(t.status, TaskStatus::Cancelled);
    assert_eq!(branch_at(&wa.path).as_deref(), Some(wa.branch.as_str()));
    assert_eq!(read(&wa.path, "src/a/wip.txt"), "uncommitted\n");
    let note = t.note.unwrap_or_default();
    assert!(note.contains("kept on cancel"), "{note}");
    assert!(pool::is_slot(&repo.root, &wa.path));
}

#[test]
fn cancel_of_a_non_pool_task_touches_no_worktree() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let a = task_by_key(&svc, &b, "a");
    let (_, wa) = svc.start_task(&a.id, "s1", None, &repo.root).unwrap();
    let t = svc.cancel_task(&a.id).unwrap();
    assert_eq!(t.status, TaskStatus::Cancelled);
    assert_eq!(branch_at(&wa.path).as_deref(), Some(wa.branch.as_str()));
    assert!(t.note.unwrap_or_default().is_empty());
}

fn thrust_setup(root: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .arg("setup")
        .args(args)
        .current_dir(root)
        .env("THRUST_BOARD_DB", db)
        .env("THRUST_CLAUDE_BIN", root.join("no-claude-here"))
        .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
        .env_remove("THRUST_ASCII")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn settings(root: &Path) -> Value {
    serde_json::from_str(&read(root, ".thrust/settings.json")).unwrap()
}

#[test]
fn setup_write_keeps_worktrees_and_publish() {
    let repo = Repo::new();
    let root: PathBuf = repo.root.clone();
    let db = repo.dir.path().join("nested/board.sqlite");
    write(
        &root,
        ".thrust/settings.json",
        "{\"mode\": \"shared\", \"worktrees\": {\"pool\": true}, \
         \"publish\": {\"remote\": \"origin\"}}\n",
    );
    // The file was not written by setup: --force replaces it, keeping both keys.
    let (code, out, err) = thrust_setup(&root, &db, &["--write", "--force", "--json"]);
    assert_eq!(code, 0, "{out}\n{err}");
    let s = settings(&root);
    assert_eq!(s["worktrees"]["pool"], true, "{s}");
    assert_eq!(s["publish"]["remote"], "origin", "{s}");
    assert_eq!(s["mode"], "shared", "{s}");

    // A second write over setup's own file keeps them too, with a new answer applied.
    let (code, out, err) = thrust_setup(&root, &db, &["--write", "--mode", "worktree", "--json"]);
    assert_eq!(code, 0, "{out}\n{err}");
    let s = settings(&root);
    assert_eq!(s["worktrees"]["pool"], true, "{s}");
    assert_eq!(s["publish"]["remote"], "origin", "{s}");
    assert_eq!(s["mode"], "worktree", "{s}");
    assert!(!db.exists(), "setup never creates the DB");
}
