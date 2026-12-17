//! The repo's `.thrust/commands.json` in the merge gate: setup once per gate worktree, the
//! related tests for a change outside `fullSuitePaths`, the full verify for one inside.

mod common;
mod gitrepo;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, VerifyFn, drain_with};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};

type Calls = Rc<RefCell<Vec<Vec<String>>>>;

const COMMANDS: &str = r#"{
  "setup": ["fetch"],
  "testRelated": ["unit", "{files}"],
  "fullSuitePaths": ["schema/**"]
}"#;

/// Green unless the argv's first word is in `red`; every argv is recorded.
fn verify(calls: &Calls, red: &'static [&'static str]) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |argv: &[String], _: &Path| {
        calls.borrow_mut().push(argv.to_vec());
        let exit = i32::from(red.contains(&argv[0].as_str()));
        RunResult {
            exit,
            output_tail: format!("ran {}", argv[0]),
            timed_out: false,
        }
    })
}

fn drain(svc: &Service<'_>, f: &Fixture, v: VerifyFn<'_>) {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    drain_with(
        svc,
        &l,
        DrainOptions {
            verify: v,
            ..DrainOptions::new(true)
        },
    )
    .unwrap();
}

/// A repo with commands.json committed, a board with one task `a` over everything, and `a`
/// marked done after `work`.
fn done_task(
    repo: &Repo,
    svc: &Service<'_>,
    work: impl FnOnce(&Path),
) -> (String, std::path::PathBuf) {
    let b = board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "**")],
        Some(&["check"]),
    );
    let t = task_by_key(svc, &b, "a");
    let (_, wt) = svc.start_task(&t.id, "s-a", None, &repo.root).unwrap();
    work(&wt.path);
    svc.mark_review(&t.id, "s-a", Some(&info(&wt.path)))
        .unwrap();
    (t.id, wt.path)
}

fn repo_with_commands() -> Repo {
    let repo = Repo::new();
    write(&repo.root, ".thrust/commands.json", COMMANDS);
    commit_all(&repo.root, "commands");
    repo
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap()
}

fn step_names(f: &Fixture, item_id: &str) -> Vec<String> {
    f.store
        .read(|c| {
            let mut st = c.prepare("SELECT step FROM gate_steps WHERE item_id = ?1 ORDER BY id")?;
            let rows = st
                .query_map([item_id], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(rows)
        })
        .unwrap()
}

fn words(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn change_outside_full_suite_paths_runs_setup_and_related_then_verify() {
    let repo = repo_with_commands();
    let f = setup();
    let svc = f.svc();
    let (a, _) = done_task(&repo, &svc, |wt| {
        write(wt, "src/a/one.rs", "1\n");
        write(wt, "src/b.rs", "2\n");
        commit_all(wt, "edit");
    });
    let calls: Calls = Default::default();
    drain(&svc, &f, verify(&calls, &[]));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(
        *calls.borrow(),
        [
            words(&["fetch"]),
            words(&["unit", "src/a/one.rs", "src/b.rs"]),
            words(&["check"]),
        ]
    );
    assert_eq!(step_names(&f, &it.id), ["setup", "related", "verify"]);
}

#[test]
fn change_touching_cargo_toml_runs_the_full_verify() {
    let repo = repo_with_commands();
    let f = setup();
    let svc = f.svc();
    let (a, _) = done_task(&repo, &svc, |wt| {
        write(wt, "src/a/one.rs", "1\n");
        write(wt, "crates/x/Cargo.toml", "[package]\n");
        commit_all(wt, "edit");
    });
    let calls: Calls = Default::default();
    drain(&svc, &f, verify(&calls, &[]));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(*calls.borrow(), [words(&["fetch"]), words(&["check"])]);
    assert_eq!(step_names(&f, &it.id), ["setup", "verify"]);
}

#[test]
fn red_related_tests_are_the_tasks_own_red() {
    let repo = repo_with_commands();
    let f = setup();
    let svc = f.svc();
    let (a, _) = done_task(&repo, &svc, |wt| {
        write(wt, "src/a/one.rs", "1\n");
        commit_all(wt, "edit");
    });
    let calls: Calls = Default::default();
    drain(&svc, &f, verify(&calls, &["unit"]));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Red);
    // The verify never ran: the related tests already said red.
    assert!(calls.borrow().iter().all(|c| c[0] != "check"), "{calls:?}");
    assert_eq!(step_names(&f, &it.id), ["setup", "related"]);
}

#[test]
fn setup_runs_once_per_gate_worktree() {
    let repo = repo_with_commands();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "**")],
        Some(&["check"]),
    );
    svc.set_merge_approval(&b, "manual").unwrap();
    let t = task_by_key(&svc, &b, "a");
    let (_, wt) = svc.start_task(&t.id, "s-a", None, &repo.root).unwrap();
    write(&wt.path, "schema/x.sql", "1\n");
    commit_all(&wt.path, "edit");
    svc.mark_review(&t.id, "s-a", Some(&info(&wt.path)))
        .unwrap();
    let calls: Calls = Default::default();
    drain(&svc, &f, verify(&calls, &[]));
    assert_eq!(item(&svc, &t.id).state, ItemState::AwaitingApproval);
    assert_eq!(*calls.borrow(), [words(&["fetch"]), words(&["check"])]);

    // A re-gate of the same worktree that misses the verify cache: no second setup.
    f.store
        .write(|tx| {
            tx.execute("DELETE FROM verify_cache", [])?;
            Ok(())
        })
        .unwrap();
    merge::approve(&svc, &t.id).unwrap();
    drain(&svc, &f, verify(&calls, &[]));
    assert_eq!(item(&svc, &t.id).state, ItemState::Landed);
    assert_eq!(
        *calls.borrow(),
        [words(&["fetch"]), words(&["check"]), words(&["check"])]
    );
}
