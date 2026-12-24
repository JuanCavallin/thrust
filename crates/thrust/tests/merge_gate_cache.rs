//! Gate speed: the verify cache keyed by tree, argv, rust-toolchain.toml and Cargo.lock; each
//! gate step's time and exit code in `gate_steps`; the base check cached per target tip; and the
//! build-slot semaphore that serves gate requests first.

mod common;
mod gitrepo;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use gitrepo::*;
use serde_json::Value;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, DrainReport, VerifyFn, drain_with};
use thrust_board::service::merge::slots::{self, Priority};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};

type Calls = Rc<RefCell<Vec<PathBuf>>>;

fn ran(exit: i32, out: &str) -> RunResult {
    RunResult {
        exit,
        output_tail: out.into(),
        timed_out: false,
    }
}

/// Red wherever `RED` exists in the checkout; every call is recorded.
fn red_file_verify(calls: &Calls) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd| {
        calls.borrow_mut().push(cwd.to_path_buf());
        if cwd.join("RED").exists() {
            ran(1, "boom: RED exists")
        } else {
            ran(0, "ok")
        }
    })
}

fn run(svc: &Service<'_>, f: &Fixture, o: DrainOptions<'_>) -> DrainReport {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    drain_with(svc, &l, o).unwrap()
}

fn opts(verify: VerifyFn<'_>) -> DrainOptions<'_> {
    DrainOptions {
        verify,
        // No waiting between infra retries, and the host's free disk is nobody's business here.
        infra_backoff: Duration::ZERO,
        disk: thrust_board::proc::DiskGuard::off(),
        ..DrainOptions::new(true)
    }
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

/// Starts `key`, lets `work` change its worktree, then `task done` there.
fn done(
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

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

#[derive(Debug)]
struct StepRow {
    step: String,
    ok: bool,
    ms: i64,
    cached: bool,
    detail: Value,
}

fn steps(f: &Fixture, item_id: &str) -> Vec<StepRow> {
    f.store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT step, ok, ms, cached, detail FROM gate_steps
                 WHERE item_id = ?1 ORDER BY id",
            )?;
            let rows = st
                .query_map([item_id], |r| {
                    Ok(StepRow {
                        step: r.get(0)?,
                        ok: r.get(1)?,
                        ms: r.get(2)?,
                        cached: r.get(3)?,
                        detail: serde_json::from_str(&r.get::<_, String>(4)?).unwrap(),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap()
}

/// `(ok, argv_json)` of every `verify_cache` row.
fn cache_rows(f: &Fixture) -> Vec<(bool, String)> {
    f.store
        .read(|c| {
            let mut st = c.prepare("SELECT ok, argv_json FROM verify_cache ORDER BY rowid")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap()
}

#[test]
fn known_green_tree_skips_verify_on_regate() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "edit");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    assert_eq!(calls.borrow().len(), 1);

    merge::approve(&svc, &a).unwrap();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    // The same tree is green from the cache.
    assert_eq!(calls.borrow().len(), 1);
    let s = steps(&f, &it.id);
    assert_eq!(s.len(), 2, "{s:?}");
    let shape = |r: &StepRow| (r.step.clone(), r.ok, r.cached);
    assert_eq!(shape(&s[0]), ("verify".into(), true, false));
    assert_eq!(shape(&s[1]), ("verify".into(), true, true));
    assert_eq!(s[0].detail["exit"], 0);
    let ev = svc.list_evidence(&a).unwrap();
    assert!(
        ev.iter().any(|e| e.data["cached"] == Value::Bool(true)),
        "{ev:?}"
    );
    let rows = cache_rows(&f);
    assert_eq!(rows.len(), 1);
    let key: Value = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(key["argv"], serde_json::json!(["check"]));
}

#[test]
fn changed_ignored_cargo_lock_misses_the_cache() {
    let repo = Repo::new();
    write(&repo.root, ".gitignore", "Cargo.lock\n");
    commit_all(&repo.root, "ignore the lock");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, wt) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "edit");
        write(wt, "Cargo.lock", "v1\n");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    assert_eq!(calls.borrow().len(), 1);
    let first: Value = serde_json::from_str(&cache_rows(&f)[0].1).unwrap();
    assert!(first["cargoLock"].is_string(), "{first}");
    assert!(first["rustToolchain"].is_null(), "{first}");

    // Same tree, another lock file: not the build that was green.
    write(&wt, "Cargo.lock", "v2\n");
    merge::approve(&svc, &a).unwrap();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(cache_rows(&f).len(), 2);
}

/// Commits `NEEDS`, which the check below reads as "data.s must be here", and leaves `data.s`
/// itself ignored; `force` commits it anyway.
fn needs_ignored_file(wt: &Path, force: bool) {
    std::fs::write(wt.join(".gitignore"), "*.s\nbuild/\n").unwrap();
    std::fs::write(wt.join("NEEDS"), "x\n").unwrap();
    std::fs::write(wt.join("data.s"), "x\n").unwrap();
    git(wt, &["add", "."]);
    if force {
        git(wt, &["add", "-f", "data.s"]);
    }
    git(wt, &["commit", "-qm", "needs data.s"]);
}

/// Red where `NEEDS` is without `data.s`, and red without `modules` when `modules` is set.
fn needs_verify(calls: &Calls, modules: bool) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd| {
        calls.borrow_mut().push(cwd.to_path_buf());
        if modules && !cwd.join("modules.s").exists() {
            ran(1, "boom: no modules")
        } else if cwd.join("NEEDS").exists() && !cwd.join("data.s").exists() {
            ran(1, "boom: no data.s")
        } else {
            ran(0, "ok")
        }
    })
}

#[test]
fn a_green_that_needs_an_ignored_file_is_the_tasks_own_red() {
    let f = setup();
    let repo = Repo::new();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", |wt| needs_ignored_file(wt, false));
    let calls = Calls::default();
    run(&svc, &f, opts(needs_verify(&calls, false)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Red, "{it:?}");
    assert_eq!(calls.borrow()[0], wt, "the task's worktree goes first");
    let st = steps(&f, &it.id);
    let clean = st.iter().find(|s| s.step == "verify_clean").unwrap();
    assert!(!clean.ok, "{st:?}");
    let note = task_by_key(&svc, &b, "a-fix-1").note.unwrap_or_default();
    assert!(
        note.contains("data.s") && note.contains("clean checkout"),
        "{note}"
    );
    assert!(
        cache_rows(&f).iter().filter(|(ok, _)| *ok).count() <= 1,
        "only the base may be known green: {:?}",
        cache_rows(&f)
    );
}

#[test]
fn a_clean_checkout_is_only_tried_for_loose_ignored_files() {
    // (loose file committed, only an ignored directory, clean checkouts expected)
    for (force, dir_only) in [(true, false), (false, true)] {
        let f = setup();
        let repo = Repo::new();
        let svc = f.svc();
        let b = wboard(&svc, &repo, &[("a", "**")]);
        let (a, _) = done(&svc, &repo, &b, "a", |wt| {
            if dir_only {
                std::fs::write(wt.join(".gitignore"), "build/\n").unwrap();
                std::fs::create_dir_all(wt.join("build")).unwrap();
                std::fs::write(wt.join("build/out"), "x\n").unwrap();
                git(wt, &["add", "."]);
                git(wt, &["commit", "-qm", "build output"]);
            } else {
                needs_ignored_file(wt, force);
            }
        });
        let calls = Calls::default();
        run(&svc, &f, opts(needs_verify(&calls, false)));
        assert_eq!(item(&svc, &a).state, ItemState::Landed);
        assert_eq!(calls.borrow().len(), 1, "{:?}", calls.borrow());
    }
}

#[test]
fn a_repo_whose_clean_checkout_never_passes_keeps_the_worktrees_green() {
    let f = setup();
    let repo = Repo::new();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        std::fs::write(wt.join(".gitignore"), "*.s\n").unwrap();
        std::fs::write(wt.join("modules.s"), "x\n").unwrap();
        git(wt, &["add", "."]);
        git(wt, &["commit", "-qm", "installed modules"]);
    });
    let calls = Calls::default();
    run(&svc, &f, opts(needs_verify(&calls, true)));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(calls.borrow().len(), 3, "worktree, clean, base");
}

#[test]
fn owned_red_records_each_step_with_time_and_exit() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "RED", "x\n");
        commit_all(wt, "red");
    });
    let o = opts(Box::new(|_, cwd: &Path| {
        std::thread::sleep(Duration::from_millis(30));
        if cwd.join("RED").exists() {
            ran(1, "boom")
        } else {
            ran(0, "ok")
        }
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Red);
    let s = steps(&f, &it.id);
    let names: Vec<&str> = s.iter().map(|r| r.step.as_str()).collect();
    assert_eq!(names, ["verify", "verify_rerun", "base"], "{s:?}");
    let exits: Vec<_> = s.iter().map(|r| r.detail["exit"].as_i64()).collect();
    assert_eq!(exits, [Some(1), Some(1), Some(0)]);
    assert_eq!(
        s.iter().map(|r| r.ok).collect::<Vec<_>>(),
        [false, false, true]
    );
    for r in &s {
        assert!(r.ms >= 30, "{r:?}");
        assert!(!r.cached);
        assert!(r.detail["slot"].is_u64(), "ran in a build slot: {r:?}");
    }
    // Only the green base is kept; a red task tree never is.
    let rows = cache_rows(&f);
    assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [true]);
}

#[test]
fn base_red_is_cached_per_target_tip_across_drains() {
    let repo = Repo::new();
    write(&repo.root, "RED", "base is red\n");
    commit_all(&repo.root, "red base");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/new.txt", "new\n");
        commit_all(wt, "edit");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Held);
    // Twice in the worktree, once at the base.
    assert_eq!(calls.borrow().len(), 3);

    // A person approves at the same tip: a new drain, and the base is not checked again.
    merge::approve(&svc, &a).unwrap();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held, "{r:?}");
    assert!(!r.paused.is_empty(), "{r:?}");
    let calls = calls.borrow();
    assert_eq!(calls.len(), 5);
    assert!(
        calls[3..]
            .iter()
            .all(|c| !c.to_string_lossy().contains(".base-")),
        "{calls:?}"
    );
    let s = steps(&f, &it.id);
    let last = s.last().unwrap();
    assert_eq!(last.step, "base");
    assert!(!last.ok && last.cached, "{last:?}");
    assert!(last.detail["exit"].is_null(), "{last:?}");
}

/// A build failure at the base that reads as infrastructure is no verdict on the base.
const LNK1104: &str = "  = note: LINK : fatal error LNK1104: cannot open file 'C:\\x\\target\\debug\\deps\\merge-93bda04de53d91d2.exe'\r
error: could not compile `thrust-board` (test \"merge\") due to 1 previous error
";

#[test]
fn infra_red_at_the_base_is_not_cached() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "RED", "x\n");
        commit_all(wt, "red");
    });
    let verdict = |cwd: &Path| {
        if cwd.join("RED").exists() {
            ran(1, "boom")
        } else {
            ran(101, LNK1104)
        }
    };
    let mut o = opts(Box::new(move |_, cwd| verdict(cwd)));
    o.verify_env = Box::new(move |_, cwd, _, _| verdict(cwd));
    run(&svc, &f, o);
    let s = steps(&f, &item(&svc, &a).id);
    assert!(
        s.iter()
            .any(|r| r.step == "base" && !r.ok && !r.cached && r.detail["exit"] == 101),
        "the base check ran red: {s:?}"
    );
    assert!(
        cache_rows(&f).iter().all(|r| r.0),
        "no red kept: {:?}",
        cache_rows(&f)
    );
}

// ---- build slots --------------------------------------------------------------------------------

#[test]
fn slot_count_parses_positive_numbers_only() {
    assert_eq!(slots::parse_count(None), slots::DEFAULT_SLOTS);
    assert_eq!(slots::parse_count(Some("0")), slots::DEFAULT_SLOTS);
    assert_eq!(slots::parse_count(Some("x")), slots::DEFAULT_SLOTS);
    assert_eq!(slots::parse_count(Some(" 3 ")), 3);
    assert_eq!(slots::parse_count(Some("100000")), slots::MAX_SLOTS);
}

/// One attempt at a slot of `n` in `d`.
fn take(d: &Path, n: usize, prio: Priority) -> Option<slots::Slot> {
    slots::try_acquire(d, n, prio).unwrap()
}

#[test]
fn slots_cap_concurrent_holders_and_free_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let a = take(d, 2, Priority::Other).unwrap();
    let b = take(d, 2, Priority::Other).unwrap();
    assert_ne!(a.index(), b.index());
    assert!(take(d, 2, Priority::Other).is_none());
    assert!(take(d, 2, Priority::Gate).is_none());
    let t = std::time::Instant::now();
    assert!(
        slots::acquire(d, 2, Priority::Gate, Duration::from_millis(200))
            .unwrap()
            .is_none(),
        "no slot frees up in time"
    );
    assert!(t.elapsed() >= Duration::from_millis(200));
    drop(a);
    assert!(take(d, 2, Priority::Other).is_some());
}

#[test]
fn waiting_gate_is_served_before_other_requests() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().to_path_buf();
    let held = take(&d, 1, Priority::Other).unwrap();
    let order = Arc::new(Mutex::new(Vec::<&str>::new()));

    let gate = {
        let (d, order) = (d.clone(), order.clone());
        std::thread::spawn(move || {
            let s = slots::acquire(&d, 1, Priority::Gate, Duration::from_secs(30))
                .unwrap()
                .expect("the gate gets the slot");
            order.lock().unwrap().push("gate");
            std::thread::sleep(Duration::from_millis(300));
            drop(s);
        })
    };
    // Until the gate is marked waiting, an `Other` could still slip in.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !slots::gate_waiting(&d).unwrap() {
        assert!(std::time::Instant::now() < deadline, "gate never waited");
        std::thread::sleep(Duration::from_millis(10));
    }
    let other = {
        let (d, order) = (d.clone(), order.clone());
        std::thread::spawn(move || {
            let s = slots::acquire(&d, 1, Priority::Other, Duration::from_secs(30))
                .unwrap()
                .expect("the other request gets the slot after the gate");
            order.lock().unwrap().push("other");
            drop(s);
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    // Nobody runs while the slot is held.
    assert!(order.lock().unwrap().is_empty());
    drop(held);
    gate.join().unwrap();
    other.join().unwrap();
    assert_eq!(*order.lock().unwrap(), ["gate", "other"]);
    assert!(!slots::gate_waiting(&d).unwrap());
}

#[test]
fn slots_live_next_to_the_db() {
    let db = Path::new("some").join("dir").join("board.sqlite");
    assert_eq!(
        slots::dir(&db),
        Path::new("some").join("dir").join("build-slots")
    );
}
