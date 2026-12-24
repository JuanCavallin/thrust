//! The merge gate and the structure guide (`.thrust/structure.json`), in temp repos.

mod common;
mod gitrepo;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, VerifyFn, drain_with};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};

const BLOCK: &str = r#"{"version":1,"mode":"block","limits":{"fileLines":800}}"#;

/// A green verify that counts its calls.
fn green(calls: &Rc<Cell<usize>>) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, _| {
        calls.set(calls.get() + 1);
        RunResult {
            exit: 0,
            output_tail: "ok".into(),
            timed_out: false,
        }
    })
}

fn drain(svc: &Service<'_>, f: &Fixture, batch: usize) -> usize {
    let calls = Rc::new(Cell::new(0));
    let lock = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    let o = DrainOptions {
        verify: green(&calls),
        infra_backoff: Duration::ZERO,
        disk: thrust_board::proc::DiskGuard::off(),
        batch: Some(batch),
        ..DrainOptions::new(true)
    };
    drain_with(svc, &lock, o).unwrap();
    calls.get()
}

/// `lines` distinct lines of code, no comments.
fn code(prefix: &str, lines: usize) -> String {
    (0..lines)
        .map(|i| format!("pub const {prefix}{i}: u32 = {i};\n"))
        .collect()
}

/// A repo with `files` and, when given, the guide on the checked-out `main`.
fn repo_with(guide: Option<&str>, files: &[(&str, usize)]) -> Repo {
    let repo = Repo::new();
    for (path, lines) in files {
        write(&repo.root, path, &code("A", *lines));
    }
    if let Some(g) = guide {
        write(&repo.root, ".thrust/structure.json", g);
    }
    commit_all(&repo.root, "base files");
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

/// Starts `key`, commits what `work` writes in its worktree, then `task done`.
fn done(
    svc: &Service<'_>,
    repo: &Repo,
    b: &str,
    key: &str,
    work: impl FnOnce(&Path),
) -> (String, PathBuf) {
    let t = task_by_key(svc, b, key);
    let (_, wt) = svc.start_task(&t.id, key, None, &repo.root).unwrap();
    work(&wt.path);
    commit_all(&wt.path, key);
    svc.mark_review(&t.id, key, Some(&info(&wt.path))).unwrap();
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

/// The item's `structure` gate steps as `ok` flags.
fn steps(f: &Fixture, item_id: &str) -> Vec<bool> {
    f.store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT ok FROM gate_steps WHERE item_id = ?1 AND step = 'structure' ORDER BY rowid",
            )?;
            let rows = st.query_map([item_id], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<bool>, _>>()?)
        })
        .unwrap()
}

fn assert_red(svc: &Service<'_>, task: &str, fix: &str) {
    let i = item(svc, task);
    assert_eq!(i.state, ItemState::Red, "{i:?}");
    assert_eq!(
        i.reason.as_deref(),
        Some(format!("gate_red → {fix}").as_str())
    );
}

#[test]
fn a_violation_is_an_owned_red_and_verify_does_not_run() {
    let repo = repo_with(Some(BLOCK), &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/foo.rs")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("A", 900));
    });
    assert_eq!(drain(&svc, &f, 1), 0, "verify ran");
    assert_red(&svc, &a, "a-fix-1");
    assert_eq!(steps(&f, &item(&svc, &a).id), [false]);
    let note = task_by_key(&svc, &b, "a-fix-1").note.unwrap();
    for part in ["FILE_TOO_LARGE", "src/foo.rs", "900 lines", "limit 800"] {
        assert!(note.contains(part), "{part} not in {note}");
    }
}

#[test]
fn the_fix_can_create_the_split_files() {
    let repo = repo_with(Some(BLOCK), &[("src/foo.rs", 700), ("lib.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/foo.rs"), ("b", "lib.rs")]);
    done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("A", 900));
    });
    done(&svc, &repo, &b, "b", |wt| {
        write(wt, "lib.rs", &code("A", 900));
    });
    drain(&svc, &f, 1);
    let scope = task_by_key(&svc, &b, "a-fix-1").write_scope;
    assert_eq!(scope, ["src/foo.rs", "src/foo/**"]);
    // A module root splits beside itself, and at the root that stays at the root.
    let scope = task_by_key(&svc, &b, "b-fix-1").write_scope;
    assert_eq!(scope, ["lib.rs", "./*.rs"]);
}

#[test]
fn a_verify_red_keeps_its_scope() {
    let repo = repo_with(Some(BLOCK), &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/foo.rs")]);
    done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("B", 700));
    });
    let lock = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    // Red only in the task's worktree, so the red is the task's own.
    let o = DrainOptions {
        verify: Box::new(|_, cwd| {
            let text = std::fs::read_to_string(cwd.join("src/foo.rs")).unwrap();
            RunResult {
                exit: i32::from(text.contains("const B0")),
                output_tail: "boom".into(),
                timed_out: false,
            }
        }),
        disk: thrust_board::proc::DiskGuard::off(),
        batch: Some(1),
        ..DrainOptions::new(true)
    };
    drain_with(&svc, &lock, o).unwrap();
    let scope = task_by_key(&svc, &b, "a-fix-1").write_scope;
    assert_eq!(scope, ["src/foo.rs"]);
}

#[test]
fn a_cached_green_does_not_hide_a_violation() {
    let repo = repo_with(None, &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    // The branch holds the guide too, so the rebased tree stays the one cached green.
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("A", 900));
        write(wt, ".thrust/structure.json", BLOCK);
    });
    assert_eq!(drain(&svc, &f, 1), 1);
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    write(&repo.root, ".thrust/structure.json", BLOCK);
    commit_all(&repo.root, "add the guide");
    merge::approve(&svc, &a).unwrap();
    assert_eq!(drain(&svc, &f, 1), 0);
    assert_red(&svc, &a, "a-fix-1");
}

#[test]
fn the_target_version_of_the_guide_judges() {
    let repo = repo_with(Some(BLOCK), &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("A", 900));
        let loose = BLOCK.replace("800", "5000");
        write(wt, ".thrust/structure.json", &loose);
    });
    drain(&svc, &f, 1);
    assert_red(&svc, &a, "a-fix-1");
}

#[test]
fn the_second_task_is_judged_with_the_first_ones_growth() {
    let repo = repo_with(Some(BLOCK), &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/foo.rs"), ("b", "src/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &(code("Top", 60) + &code("A", 700)));
    });
    let (bt, _) = done(&svc, &repo, &b, "b", |wt| {
        write(wt, "src/foo.rs", &(code("A", 700) + &code("End", 60)));
    });
    drain(&svc, &f, 1);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_red(&svc, &bt, "b-fix-1");
}

#[test]
fn a_batch_lands_the_tasks_before_the_violation() {
    let repo = repo_with(Some(BLOCK), &[]);
    let f = setup();
    let svc = f.svc();
    let tasks = [("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")];
    let b = wboard(&svc, &repo, &tasks);
    let ids: Vec<String> = [("a", 10), ("b", 10), ("c", 900)]
        .iter()
        .map(|(key, lines)| {
            done(&svc, &repo, &b, key, |wt| {
                write(wt, &format!("src/{key}/x.rs"), &code("A", *lines));
            })
            .0
        })
        .collect();
    drain(&svc, &f, 3);
    assert_eq!(item(&svc, &ids[0]).state, ItemState::Landed);
    assert_eq!(item(&svc, &ids[1]).state, ItemState::Landed);
    assert_red(&svc, &ids[2], "c-fix-1");
}

/// Lands one task that writes `lines` lines to `src/foo.rs` under `guide`.
fn land_one(guide: Option<&str>, lines: usize) -> (MergeItem, Vec<bool>) {
    let repo = repo_with(guide, &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("A", lines));
    });
    drain(&svc, &f, 1);
    let i = item(&svc, &a);
    assert_eq!(i.state, ItemState::Landed, "{i:?}");
    let s = steps(&f, &i.id);
    (i, s)
}

#[test]
fn warn_mode_lands_with_a_note() {
    let (i, steps) = land_one(Some(&BLOCK.replace("block", "warn")), 900);
    let note = i.reason.unwrap();
    assert!(
        note.contains("structure [FILE_TOO_LARGE]: src/foo.rs has 900 lines, limit 800"),
        "{note}"
    );
    assert_eq!(steps, [true]);
}

#[test]
fn an_invalid_guide_lands_with_a_note() {
    let (i, steps) = land_one(Some("{"), 900);
    let note = i.reason.unwrap();
    assert!(
        note.contains("structure check skipped: .thrust/structure.json"),
        "{note}"
    );
    assert_eq!(steps, [true]);
}

#[test]
fn no_guide_means_no_step_and_no_note() {
    let (i, steps) = land_one(None, 900);
    let note = i.reason.unwrap_or_default();
    assert!(!note.contains("structure"), "{note}");
    assert!(steps.is_empty());
}

/// Past git's rename limit a moved file would read as new, and so as a violation.
#[test]
fn moved_files_are_not_new_past_the_rename_limit() {
    let old: Vec<String> = (0..4).map(|i| format!("src/old{i}.rs")).collect();
    let files: Vec<(&str, usize)> = old.iter().map(|p| (p.as_str(), 200)).collect();
    let repo = repo_with(Some(&BLOCK.replace("800", "100")), &files);
    git(&repo.root, &["config", "diff.renameLimit", "1"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        for i in 0..4 {
            std::fs::remove_file(wt.join(format!("src/old{i}.rs"))).unwrap();
            let edited = code("A", 199) + &format!("pub const NEW{i}: u32 = 0;\n");
            write(wt, &format!("src/new/moved{i}.rs"), &edited);
        }
    });
    drain(&svc, &f, 1);
    let i = item(&svc, &a);
    assert_eq!(i.state, ItemState::Landed, "{i:?}");
}
