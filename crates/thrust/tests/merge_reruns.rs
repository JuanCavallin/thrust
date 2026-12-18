//! Per-test reruns in the merge gate: a red whose cargo output names its failing tests reruns
//! only those (nextest when on PATH, else `cargo test -- <ids> --exact`), and the base check runs
//! only them, cached per tip. Output without test ids keeps the whole-verify rerun.

mod common;
mod gitrepo;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::gate::{nextest_on_path, rerun_argv};
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, DrainReport, VerifyFn, drain_with};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};
use thrust_core::digest::RerunTarget;
use thrust_store::rusqlite;

/// Every verify the gate ran: its argv and cwd.
type Calls = Rc<RefCell<Vec<(Vec<String>, PathBuf)>>>;

fn ran(exit: i32, out: &str) -> RunResult {
    RunResult {
        exit,
        output_tail: out.into(),
        timed_out: false,
    }
}

/// A cargo run where `a::bad` in `-p x --lib` failed.
const WHOLE_RED: &str = "\
     Running unittests src/lib.rs (target/debug/deps/x-0a1b)

running 2 tests
test a::ok ... ok
test a::bad ... FAILED

failures:

---- a::bad stdout ----
boom

failures:
    a::bad

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: test failed, to rerun pass `-p x --lib`
";

const ONE_RED: &str = "\
running 1 test
test a::bad ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1 filtered out
";

const ONE_GREEN: &str = "\
running 1 test
test a::bad ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out
";

const NEXTEST_RED: &str = "\
        FAIL [   0.010s] x a::bad
     Summary [   0.020s] 1 test run: 0 passed, 1 failed, 0 skipped
";

const NEXTEST_FLAKY: &str = "\
  TRY 2 PASS [   0.010s] x a::bad
     Summary [   0.020s] 1 test run: 1 passed (1 flaky), 0 skipped
";

fn target() -> RerunTarget {
    RerunTarget {
        selector: vec!["-p".into(), "x".into(), "--lib".into()],
        tests: vec!["a::bad".into()],
    }
}

fn is_targeted(argv: &[String]) -> bool {
    argv.iter()
        .any(|a| a == "a::bad" || a.contains("test(=a::bad)"))
}

fn lock(f: &Fixture) -> MergeLock {
    match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    }
}

fn run(svc: &Service<'_>, f: &Fixture, verify: VerifyFn<'_>) -> DrainReport {
    let l = lock(f);
    drain_with(
        svc,
        &l,
        DrainOptions {
            verify,
            ..DrainOptions::new(true)
        },
    )
    .unwrap()
}

/// A started worktree-mode board on `main` with verify `verify`.
fn vboard(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)], verify: &[&str]) -> String {
    board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        tasks,
        Some(verify),
    )
}

fn done(svc: &Service<'_>, repo: &Repo, b: &str, key: &str, work: impl FnOnce(&Path)) -> String {
    let t = task_by_key(svc, b, key);
    let (_, wt) = svc
        .start_task(&t.id, &format!("s-{key}"), None, &repo.root)
        .unwrap();
    work(&wt.path);
    svc.mark_review(&t.id, &format!("s-{key}"), Some(&info(&wt.path)))
        .unwrap();
    t.id
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

/// A verify that records each call and answers by `f(argv, cwd, nth targeted call)`.
fn recording(
    calls: &Calls,
    mut f: impl FnMut(&[String], &Path, usize) -> RunResult + 'static,
) -> VerifyFn<'static> {
    let calls = calls.clone();
    let mut n = 0;
    Box::new(move |argv, cwd| {
        calls.borrow_mut().push((argv.to_vec(), cwd.to_path_buf()));
        if is_targeted(argv) {
            n += 1;
        }
        f(argv, cwd, n)
    })
}

/// Red for the whole verify; the targeted run red on its first try and green after (one
/// nextest run retries itself, so it is flaky at once).
fn flaky_verify(calls: &Calls) -> VerifyFn<'static> {
    recording(calls, |argv, _, n| {
        if !is_targeted(argv) {
            // A whole run after the targeted one is green.
            return if n == 0 {
                ran(101, WHOLE_RED)
            } else {
                ran(0, "ok")
            };
        }
        if argv.iter().any(|a| a == "nextest") {
            ran(0, NEXTEST_FLAKY)
        } else if n == 1 {
            ran(101, ONE_RED)
        } else {
            ran(0, ONE_GREEN)
        }
    })
}

fn test_outcomes(f: &Fixture, test: &str) -> Vec<String> {
    let c = rusqlite::Connection::open(f.path()).unwrap();
    let mut st = c
        .prepare("SELECT outcome FROM test_results WHERE test_id = ?1 ORDER BY rowid")
        .unwrap();
    st.query_map([test], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn rerun_argv_uses_cargo_test_exact_or_nextest() {
    let t = target();
    assert_eq!(
        rerun_argv(&t, false, false),
        [
            "cargo", "test", "-p", "x", "--lib", "--", "a::bad", "--exact"
        ]
    );
    assert_eq!(
        rerun_argv(&t, true, false),
        [
            "cargo",
            "nextest",
            "run",
            "--no-fail-fast",
            "--retries=1",
            "-p",
            "x",
            "--lib",
            "-E",
            "test(=a::bad)"
        ]
    );
    let base = rerun_argv(&t, true, true);
    assert!(base.contains(&"--no-tests=pass".to_owned()), "{base:?}");
    assert!(!base.iter().any(|a| a.starts_with("--retries")), "{base:?}");
}

#[test]
fn flaky_test_lands_from_targeted_reruns_alone() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(
        &svc,
        &repo,
        &[("a", "src/a/**")],
        &["cargo", "test", "--no-fail-fast"],
    );
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, flaky_verify(&calls));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);

    let calls = calls.borrow();
    let nextest = nextest_on_path();
    let want = rerun_argv(&target(), nextest, false);
    // The whole verify once, then only the failing test: no whole rerun, no base check.
    assert_eq!(calls[0].0, ["cargo", "test", "--no-fail-fast"]);
    assert!(
        calls[1..].iter().all(|(argv, _)| *argv == want),
        "{calls:?}"
    );
    assert_eq!(calls.len(), if nextest { 2 } else { 3 }, "{calls:?}");

    let ev = svc.list_evidence(&a).unwrap();
    let flaky = ev
        .iter()
        .find(|e| e.data["flaky"] == serde_json::json!(true))
        .unwrap_or_else(|| panic!("{ev:?}"));
    assert_eq!(flaky.data["tests"], serde_json::json!(["a::bad"]));
    // The test's results carry the flake: failed, then passed.
    let outcomes = test_outcomes(&f, "a::bad");
    assert!(outcomes.len() >= 2, "{outcomes:?}");
    assert_ne!(outcomes.first(), outcomes.last(), "{outcomes:?}");
}

/// thrust adds `--no-fail-fast` to a `cargo test` verify, so a green targeted rerun needs no
/// whole run after it (as `flaky_test_lands_from_targeted_reruns_alone`).
#[test]
fn a_cargo_test_verify_runs_every_binary_and_needs_no_whole_confirmation() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(
        &svc,
        &repo,
        &[("a", "src/a/**")],
        &["cargo", "test", "--workspace"],
    );
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, flaky_verify(&calls));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    let calls = calls.borrow();
    assert_eq!(
        calls[0].0,
        ["cargo", "test", "--workspace", "--no-fail-fast"],
        "{calls:?}"
    );
    assert!(
        calls[1..].iter().all(|(argv, _)| is_targeted(argv)),
        "no whole verify after the targeted reruns: {calls:?}"
    );
}

/// A verify that is not a `cargo test` is left as it is: it may stop at the first failing target,
/// so a green targeted rerun is confirmed by one whole run.
#[test]
fn fail_fast_verify_confirms_a_green_rerun_with_one_whole_run() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a/**")], &["cargo", "xtask", "ci"]);
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, flaky_verify(&calls));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    let calls = calls.borrow();
    // The targets after the failing one never ran: the last call is the whole verify.
    assert_eq!(
        calls.last().unwrap().0,
        ["cargo", "xtask", "ci"],
        "{calls:?}"
    );
    assert_eq!(
        calls.len(),
        if nextest_on_path() { 3 } else { 4 },
        "{calls:?}"
    );
}

/// Red wherever `RED` is in the checkout: the whole verify with cargo output, a targeted run
/// with its one failing test.
fn red_file_verify(calls: &Calls) -> VerifyFn<'static> {
    recording(calls, |argv, cwd, _| {
        let nextest = argv.iter().any(|a| a == "nextest");
        let red = cwd.join("RED").exists();
        match (is_targeted(argv), red, nextest) {
            (false, true, _) => ran(101, WHOLE_RED),
            (false, false, _) => ran(0, "ok"),
            (true, true, false) => ran(101, ONE_RED),
            (true, true, true) => ran(100, NEXTEST_RED),
            (true, false, false) => ran(0, ONE_GREEN),
            (true, false, true) => ran(
                0,
                "     Summary [   0.020s] 1 test run: 1 passed, 0 skipped\n",
            ),
        }
    })
}

#[test]
fn owned_red_checks_only_the_failing_tests_at_the_base_cached_per_tip() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("c", "src/c/**")],
        &["cargo", "test"],
    );
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "RED", "x\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, red_file_verify(&calls));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Red);
    assert_eq!(it.reason.as_deref(), Some("gate_red → a-fix-1"));

    let nextest = nextest_on_path();
    let base_argv = rerun_argv(&target(), nextest, true);
    {
        let calls = calls.borrow();
        assert_eq!(calls[0].0, ["cargo", "test", "--no-fail-fast"]);
        let base: Vec<_> = calls
            .iter()
            .filter(|(_, cwd)| cwd.to_string_lossy().contains(".base-"))
            .collect();
        assert_eq!(base.len(), 1, "{calls:?}");
        assert_eq!(base[0].0, base_argv);
        // No whole verify ran a second time.
        let whole = calls.iter().filter(|(a, _)| !is_targeted(a)).count();
        assert_eq!(whole, 1, "{calls:?}");
        // The fix note has the whole run's failure.
        let fix = task_by_key(&svc, &b, "a-fix-1");
        assert!(fix.note.unwrap().contains("a::bad"));
    }

    // Another task failing the same test at the same tip: its base answer is cached.
    let c = done(&svc, &repo, &b, "c", |wt| {
        write(wt, "RED", "y\n");
        commit_all(wt, "c");
    });
    let before = calls.borrow().len();
    run(&svc, &f, red_file_verify(&calls));
    assert_eq!(item(&svc, &c).state, ItemState::Red);
    let calls = calls.borrow();
    assert!(
        calls[before..]
            .iter()
            .all(|(_, cwd)| !cwd.to_string_lossy().contains(".base-")),
        "{calls:?}"
    );
}

/// A task that adds a failing test: the candidate reruns it red, the targeted base run finds no
/// such test and ran nothing. Nothing ran is no green: the whole base check answers instead,
/// and the empty run is neither kept as the base's verdict nor counted as one.
fn missing_at_base(whole_base: RunResult) -> (ItemState, Calls, Vec<String>) {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a/**")], &["cargo", "test"]);
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "RED", "x\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    let none_ran = if nextest_on_path() {
        "     Summary [   0.001s] 0 tests run: 0 passed, 3 skipped\n"
    } else {
        "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out\n"
    };
    let v = recording(&calls, move |argv, cwd, _| {
        let base = cwd.to_string_lossy().contains(".base-");
        match (is_targeted(argv), base) {
            (false, false) => ran(101, WHOLE_RED),
            (true, false) if argv.iter().any(|a| a == "nextest") => ran(100, NEXTEST_RED),
            (true, false) => ran(101, ONE_RED),
            (true, true) => ran(0, none_ran),
            (false, true) => RunResult {
                exit: whole_base.exit,
                output_tail: whole_base.output_tail.clone(),
                timed_out: false,
            },
        }
    });
    run(&svc, &f, v);
    let state = item(&svc, &a).state;
    let steps = {
        let c = rusqlite::Connection::open(f.path()).unwrap();
        let mut st = c
            .prepare("SELECT detail FROM gate_steps WHERE step = 'base' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    (state, calls, steps)
}

#[test]
fn a_failing_test_missing_at_the_base_leaves_the_base_to_the_whole_check() {
    // Base green: the task's own red, found after one targeted and one whole base run.
    let (state, calls, steps) = missing_at_base(ran(0, "ok"));
    assert_eq!(state, ItemState::Red);
    let calls = calls.borrow();
    let at_base: Vec<_> = calls
        .iter()
        .filter(|(_, cwd)| cwd.to_string_lossy().contains(".base-"))
        .map(|(argv, _)| is_targeted(argv))
        .collect();
    assert_eq!(at_base, [true, false], "{calls:?}");
    // The empty targeted run is on record as missing, never as a green verdict.
    assert!(steps[0].contains("\"missing\":true"), "{steps:?}");
    assert_eq!(steps.len(), 2, "{steps:?}");
}

#[test]
fn a_base_red_elsewhere_still_pauses_when_the_failing_test_is_missing_at_the_base() {
    let (state, _, _) = missing_at_base(ran(101, WHOLE_RED));
    assert_eq!(state, ItemState::Held);
}

#[test]
fn red_failing_tests_at_the_base_is_base_red() {
    let repo = Repo::new();
    write(&repo.root, "RED", "base is red\n");
    commit_all(&repo.root, "red base");
    let f = setup();
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a/**")], &["cargo", "test"]);
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    let r = run(&svc, &f, red_file_verify(&calls));
    assert_eq!(item(&svc, &a).state, ItemState::Held);
    assert!(!r.paused.is_empty(), "{r:?}");
    let calls = calls.borrow();
    let whole = calls.iter().filter(|(a, _)| !is_targeted(a)).count();
    assert_eq!(
        whole, 1,
        "only the first run is the whole verify: {calls:?}"
    );
}

#[test]
fn output_without_test_ids_reruns_the_whole_verify() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a/**")], &["cargo", "test"]);
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    let v = recording(&calls, |_, _, _| ran(0, "ok"));
    let mut first = true;
    let mut v = v;
    let wrapped: VerifyFn<'static> = Box::new(move |argv, cwd| {
        let r = v(argv, cwd);
        if std::mem::take(&mut first) {
            ran(101, "src/a.rs:3:5: error[E0308]: mismatched types\n")
        } else {
            r
        }
    });
    run(&svc, &f, wrapped);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    let calls = calls.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, ["cargo", "test", "--no-fail-fast"]);
}

#[test]
fn a_targeted_run_that_shows_no_tests_falls_back_to_the_whole_verify() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a/**")], &["cargo", "test"]);
    let a = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "a");
    });
    let calls: Calls = Default::default();
    let v = recording(&calls, |argv, _, n| {
        if is_targeted(argv) {
            ran(
                101,
                "error: package ID specification `x` did not match any packages",
            )
        } else if n == 0 {
            ran(101, WHOLE_RED)
        } else {
            ran(0, "ok")
        }
    });
    run(&svc, &f, v);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    let calls = calls.borrow();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[2].0, ["cargo", "test", "--no-fail-fast"]);
}
