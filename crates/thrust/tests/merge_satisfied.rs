//! `merge.closeSatisfied`: after a landing, ready tasks whose criterion tests a landing made pass
//! are closed; partly passing ones are noted; nothing runs with the setting off. A real git
//! repo; the test executor stands in, passing a test when its marker file is in the checkout.

mod common;
mod gitrepo;

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::satisfied::{
    MAX_PARALLEL, TEST_BUDGET, after_landing_with, runner_argv,
};
use thrust_board::service::{BoardMode, Service};
use thrust_core::plan::{Criterion, PlanFile, PlannedTask};
use thrust_core::state::TaskStatus;

fn task(key: &str, tests: &[Option<&str>]) -> PlannedTask {
    let mut t = task_planned(key, &format!("src/{key}/**"));
    t.criteria = Some(
        tests
            .iter()
            .enumerate()
            .map(|(i, test)| Criterion {
                id: format!("C{}", i + 1),
                text: format!("criterion {i}"),
                test: test.map(str::to_owned),
                manual: test.is_none().then_some(true),
            })
            .collect(),
    );
    t
}

fn wboard(svc: &Service<'_>, repo: &Repo, tasks: Vec<PlannedTask>) -> String {
    let plan = PlanFile {
        request: None,
        verify: Some(vec!["check".into()]),
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks,
    };
    let id = svc
        .create_board(
            &repo.id(),
            &plan,
            Some("B"),
            "plan.json",
            BoardMode::Worktree,
            Some("main"),
            Some("planner"),
        )
        .unwrap()
        .board
        .id;
    svc.start(&id).unwrap();
    id
}

fn settings(root: &Path, on: bool) {
    write(
        root,
        ".thrust/settings.json",
        &format!("{{\"version\":1,\"merge\":{{\"closeSatisfied\":{on}}}}}\n"),
    );
}

/// The stand-in executor: `cargo test --test <name>` passes when `pass/<name>` is checked out.
struct Exec {
    runs: Mutex<Vec<(Vec<String>, Duration)>>,
    active: AtomicUsize,
    peak: AtomicUsize,
}

impl Exec {
    fn new() -> Exec {
        Exec {
            runs: Mutex::new(Vec::new()),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    fn run(&self, argv: &[String], cwd: &Path, budget: Duration) -> RunResult {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(30));
        self.runs.lock().unwrap().push((argv.to_vec(), budget));
        let name = argv.last().unwrap();
        let ok = cwd.join("pass").join(name).is_file();
        self.active.fetch_sub(1, Ordering::SeqCst);
        RunResult {
            exit: if ok { 0 } else { 1 },
            output_tail: String::new(),
            timed_out: false,
        }
    }

    fn count(&self) -> usize {
        self.runs.lock().unwrap().len()
    }
}

/// A repo whose main holds `pass/base`, then a landing that adds `pass/a` and `pass/b`.
fn landed_repo() -> (Repo, String, String) {
    let repo = Repo::new();
    write(&repo.root, "pass/base", "x\n");
    let old = commit_all(&repo.root, "base");
    write(&repo.root, "pass/a", "x\n");
    write(&repo.root, "pass/b", "x\n");
    let new = commit_all(&repo.root, "landing");
    git(&repo.root, &["checkout", "-q", "--detach"]);
    (repo, old, new)
}

fn cargo_test(name: &str) -> String {
    format!("cargo test -p demo --test {name}")
}

#[test]
fn known_runner_argv_only() {
    assert!(runner_argv("cargo test -p thrust-board --test merge_satisfied").is_some());
    assert!(runner_argv("tests/x.test.ts").is_none());
    assert!(runner_argv("cargo test > out.txt").is_none());
    assert!(runner_argv("rm -rf src").is_none());
}

#[test]
fn closes_a_task_the_landing_satisfied() {
    let f = setup();
    let svc = f.svc();
    let (repo, old, new) = landed_repo();
    settings(&repo.root, true);
    let (a, b, c, base) = (
        cargo_test("a"),
        cargo_test("b"),
        cargo_test("c"),
        cargo_test("base"),
    );
    let bid = wboard(
        &svc,
        &repo,
        vec![
            task("sat", &[Some(&a), Some(&b)]),
            task("part", &[Some(&a), Some(&c)]),
            task("already", &[Some(&base)]),
            task("manual", &[Some(&a), None]),
            task("later", &[Some(&a)]),
            task("d1", &[Some(&cargo_test("d1"))]),
            task("d2", &[Some(&cargo_test("d2"))]),
        ],
    );
    // A claimed task is not touched.
    let later = task_by_key(&svc, &bid, "later");
    svc.claim(&bid, "w1", Some(&later.id), None)
        .unwrap()
        .unwrap();
    let board = svc.get_board(&bid).unwrap().unwrap();
    let exec = Exec::new();
    let run = |a: &[String], cwd: &Path, d: Duration| exec.run(a, cwd, d);
    let rep = after_landing_with(&svc, &board, &old, &new, &run);

    assert_eq!(rep.closed, vec!["sat".to_owned()]);
    assert_eq!(rep.noted, vec!["part".to_owned()]);
    let sat = task_by_key(&svc, &bid, "sat");
    assert_eq!(sat.status, TaskStatus::Done);
    assert!(sat.claimed_by.is_none());
    assert!(
        sat.note
            .as_deref()
            .unwrap_or("")
            .contains("closed by the merge runner"),
        "{:?}",
        sat.note
    );
    // Closed with no session.
    let evs = events(&f.store, &bid);
    let closing: Vec<_> = evs
        .iter()
        .filter(|e| e.2.as_deref() == Some(sat.id.as_str()) && e.1.contains("status"))
        .filter(|e| e.4["to"] == "done")
        .collect();
    assert_eq!(closing.len(), 1);
    assert_eq!(closing[0].3, None);

    let part = task_by_key(&svc, &bid, "part");
    assert_eq!(part.status, TaskStatus::Ready);
    let note = part.note.unwrap_or_default();
    assert!(note.contains("1 of 2"), "{note}");
    assert!(note.contains("--test c"), "{note}");

    // Green before the landing too: no change, no note.
    let already = task_by_key(&svc, &bid, "already");
    assert_eq!(already.status, TaskStatus::Ready);
    assert!(already.note.is_none());
    // A manual criterion cannot be run: untouched.
    let manual = task_by_key(&svc, &bid, "manual");
    assert_eq!(manual.status, TaskStatus::Ready);
    assert!(manual.note.is_none());
    assert_ne!(task_by_key(&svc, &bid, "later").status, TaskStatus::Done);

    let runs = exec.runs.lock().unwrap().clone();
    assert!(runs.iter().all(|(_, d)| *d == TEST_BUDGET));
    assert_eq!(TEST_BUDGET, Duration::from_secs(120));
    // New tip: a, b, c, base, d1, d2; old tip: a, b, base for the fully passing ones.
    assert_eq!(runs.len(), 9, "{runs:?}");
    assert_eq!(rep.runs, 9);
    let peak = exec.peak.load(Ordering::SeqCst);
    assert!(peak <= MAX_PARALLEL && MAX_PARALLEL == 3, "peak {peak}");
    // No scratch worktree is left behind.
    let wts = git(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(!wts.contains(".satisfied-"), "{wts}");
}

#[test]
fn off_runs_nothing() {
    let f = setup();
    let svc = f.svc();
    let (repo, old, new) = landed_repo();
    let a = cargo_test("a");
    let bid = wboard(&svc, &repo, vec![task("sat", &[Some(&a)])]);
    let board = svc.get_board(&bid).unwrap().unwrap();
    let exec = Exec::new();
    let run = |a: &[String], cwd: &Path, d: Duration| exec.run(a, cwd, d);

    // No settings file: off by default.
    let rep = after_landing_with(&svc, &board, &old, &new, &run);
    assert_eq!(rep, Default::default());
    // Explicitly off.
    settings(&repo.root, false);
    let rep = after_landing_with(&svc, &board, &old, &new, &run);
    assert_eq!(rep, Default::default());
    assert_eq!(exec.count(), 0);
    let t = task_by_key(&svc, &bid, "sat");
    assert_eq!(t.status, TaskStatus::Ready);
    assert!(t.note.is_none());

    // On, it closes.
    settings(&repo.root, true);
    let rep = after_landing_with(&svc, &board, &old, &new, &run);
    assert_eq!(rep.closed, vec!["sat".to_owned()]);
}

#[test]
fn only_some_passing_gets_a_note() {
    let f = setup();
    let svc = f.svc();
    let (repo, old, new) = landed_repo();
    settings(&repo.root, true);
    let (a, c) = (cargo_test("a"), cargo_test("c"));
    let bid = wboard(&svc, &repo, vec![task("part", &[Some(&a), Some(&c)])]);
    let board = svc.get_board(&bid).unwrap().unwrap();
    let exec = Exec::new();
    let run = |a: &[String], cwd: &Path, d: Duration| exec.run(a, cwd, d);
    let rep = after_landing_with(&svc, &board, &old, &new, &run);
    assert!(rep.closed.is_empty());
    assert_eq!(rep.noted, vec!["part".to_owned()]);
    // Only the new tip ran: nothing passed fully, so the old tip had nothing to judge.
    assert_eq!(exec.count(), 2);
    let t = task_by_key(&svc, &bid, "part");
    assert_eq!(t.status, TaskStatus::Ready);
    assert!(t.note.unwrap_or_default().contains("partly satisfied"));
}
