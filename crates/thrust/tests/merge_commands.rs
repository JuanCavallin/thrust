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

/// Always green; every argv is recorded.
fn verify(calls: &Calls) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |argv: &[String], _: &Path| {
        calls.borrow_mut().push(argv.to_vec());
        RunResult {
            exit: 0,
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
    drain(&svc, &f, verify(&calls));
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
    drain(&svc, &f, verify(&calls));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(*calls.borrow(), [words(&["fetch"]), words(&["check"])]);
    assert_eq!(step_names(&f, &it.id), ["setup", "verify"]);
}

/// A cargo run where `a::bad` in `-p x --lib` failed.
const RELATED_RED: &str = "\
     Running unittests src/lib.rs (target/debug/deps/x-0a1b)

running 1 test
test a::bad ... FAILED

failures:
    a::bad

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: test failed, to rerun pass `-p x --lib`
";

/// What a rerun of `a::bad` alone says.
#[derive(Clone, Copy)]
enum Rerun {
    Green,
    Red,
    /// The test is not there.
    Absent,
}

impl Rerun {
    /// Libtest's output, which `cargo nextest` reruns are read from as well.
    fn result(self) -> RunResult {
        let (exit, out) = match self {
            Rerun::Green => (
                0,
                "running 1 test\ntest a::bad ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n",
            ),
            Rerun::Red => (
                101,
                "running 1 test\ntest a::bad ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n",
            ),
            Rerun::Absent => (
                0,
                "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out\n",
            ),
        };
        RunResult {
            exit,
            output_tail: out.to_owned(),
            timed_out: false,
        }
    }
}

/// The gate of one task whose related step fails with `related`; its failing test rerun says
/// `task` in the task's worktree and `base` at the target. Everything else is green.
struct RedRelated {
    state: ItemState,
    calls: Vec<Vec<String>>,
    steps: Vec<String>,
    /// Whether a `merge` evidence of the task says `flaky: true`.
    flaky: bool,
    fix_task: bool,
}

impl RedRelated {
    fn verify_ran(&self) -> bool {
        self.calls.iter().any(|c| c[0] == "check")
    }
}

fn red_related(related: &'static str, task: Rerun, base: Rerun) -> RedRelated {
    let repo = repo_with_commands();
    let f = setup();
    let svc = f.svc();
    let (a, _) = done_task(&repo, &svc, |wt| {
        write(wt, "src/a/one.rs", "1\n");
        commit_all(wt, "edit");
    });
    let calls: Calls = Default::default();
    let seen = calls.clone();
    let v: VerifyFn<'static> = Box::new(move |argv: &[String], cwd: &Path| {
        seen.borrow_mut().push(argv.to_vec());
        match argv[0].as_str() {
            "unit" => RunResult {
                exit: 101,
                output_tail: related.to_owned(),
                timed_out: false,
            },
            "cargo" if cwd.to_string_lossy().contains(".base-") => base.result(),
            "cargo" => task.result(),
            _ => RunResult {
                exit: 0,
                output_tail: "ok".into(),
                timed_out: false,
            },
        }
    });
    drain(&svc, &f, v);
    let it = item(&svc, &a);
    let flaky = svc
        .list_evidence(&a)
        .unwrap()
        .iter()
        .any(|e| e.data["flaky"] == serde_json::json!(true));
    let fix_task = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS (SELECT 1 FROM tasks WHERE key LIKE '%-fix-%')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let calls = calls.borrow().clone();
    RedRelated {
        state: it.state,
        calls,
        steps: step_names(&f, &it.id),
        flaky,
        fix_task,
    }
}

#[test]
fn related_flake_runs_the_full_verify() {
    let r = red_related(RELATED_RED, Rerun::Green, Rerun::Green);
    assert_eq!(r.state, ItemState::Landed);
    assert!(r.flaky);
    assert!(!r.fix_task);
    assert_eq!(r.steps, ["setup", "related", "verify_rerun", "verify"]);
}

#[test]
fn related_red_at_the_target_is_base_red() {
    let r = red_related(RELATED_RED, Rerun::Red, Rerun::Red);
    assert_eq!(r.state, ItemState::Held);
    assert!(!r.fix_task);
    assert!(!r.verify_ran(), "{:?}", r.calls);
}

#[test]
fn related_build_error_leaves_it_to_the_verify() {
    let r = red_related(
        "src/a.rs:3:5: error[E0308]: mismatched types\n",
        Rerun::Red,
        Rerun::Green,
    );
    assert_eq!(r.state, ItemState::Landed);
    assert!(!r.flaky);
    assert!(!r.fix_task);
    assert_eq!(r.steps, ["setup", "related", "verify"]);
}

#[test]
fn related_red_absent_at_the_target_leaves_it_to_the_verify() {
    let r = red_related(RELATED_RED, Rerun::Red, Rerun::Absent);
    assert_eq!(r.state, ItemState::Landed);
    assert!(!r.fix_task);
    assert!(r.verify_ran(), "{:?}", r.calls);
}

#[test]
fn related_owned_red_skips_the_full_verify() {
    let r = red_related(RELATED_RED, Rerun::Red, Rerun::Green);
    assert_eq!(r.state, ItemState::Red);
    assert!(r.fix_task);
    assert!(!r.flaky);
    assert!(!r.verify_ran(), "{:?}", r.calls);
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
    drain(&svc, &f, verify(&calls));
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
    drain(&svc, &f, verify(&calls));
    assert_eq!(item(&svc, &t.id).state, ItemState::Landed);
    assert_eq!(
        *calls.borrow(),
        [words(&["fetch"]), words(&["check"]), words(&["check"])]
    );
}
