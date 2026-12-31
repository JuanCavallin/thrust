//! A board whose finished tasks go through the merge gate with a scripted check. Include with
//! `#[path = "common/merges.rs"] mod merges;` beside `common` and `gitrepo`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, DrainReport, VerifyFn, drain_with};
use thrust_board::service::merge::{self, MergeItem};
use thrust_board::service::unattended::upkeep::{Need, needs};
use thrust_board::service::{BoardMode, Service};

use crate::common::{Fixture, task_by_key};
use crate::gitrepo::*;

/// The check: red where a file named `RED` is.
pub fn red_file() -> VerifyFn<'static> {
    Box::new(|_, cwd| {
        let red = cwd.join("RED").exists();
        RunResult {
            exit: if red { 1 } else { 0 },
            output_tail: if red { "RED is here" } else { "ok" }.into(),
            timed_out: false,
        }
    })
}

pub fn drain(svc: &Service<'_>, f: &Fixture) -> DrainReport {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    let o = DrainOptions {
        verify: red_file(),
        ..DrainOptions::new(true)
    };
    drain_with(svc, &l, o).unwrap()
}

pub fn vboard(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)], unattended: bool) -> String {
    let b = board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        tasks,
        Some(&["check"]),
    );
    if unattended {
        svc.start_unattended(&b, "build it").unwrap();
    }
    b
}

pub fn done(
    svc: &Service<'_>,
    repo: &Repo,
    b: &str,
    key: &str,
    work: impl FnOnce(&Path),
) -> (String, PathBuf) {
    let t = task_by_key(svc, b, key);
    let session = format!("s-{key}");
    let (_, wt) = svc.start_task(&t.id, &session, None, &repo.root).unwrap();
    work(&wt.path);
    svc.mark_review(&t.id, &session, Some(&info(&wt.path)))
        .unwrap();
    (t.id, wt.path)
}

pub fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

pub fn need(svc: &Service<'_>, b: &str, task: &str) -> Option<Need> {
    svc.store()
        .read(|c| Ok(needs(c, b).unwrap()))
        .unwrap()
        .into_iter()
        .find(|(i, _)| i.task_id == task)
        .map(|(_, n)| n)
}

/// A target whose own check fails, and a finished task `a` that ran into it.
pub fn red_target(
    svc: &Service<'_>,
    f: &Fixture,
    repo: &Repo,
    unattended: bool,
) -> (String, String) {
    write(&repo.root, "RED", "x\n");
    commit_all(&repo.root, "red");
    let b = vboard(svc, repo, &[("a", "src/a"), ("c", "src/c")], unattended);
    let (a, _) = done(svc, repo, &b, "a", |wt| {
        write(wt, "src/a/x.txt", "x\n");
        commit_all(wt, "a");
    });
    drain(svc, f);
    let it = item(svc, &a);
    assert_eq!(it.hold_kind.as_deref(), Some("base_red"), "{:?}", it.reason);
    (b, a)
}
