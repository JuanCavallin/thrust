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
    let lead = format!(
        "Merge gate red on {}: the structure check failed against main at {}; verify did not run.\n\
         Structure check against .thrust/structure.json of the target: 1 violations.",
        item(&svc, &a).branch,
        &repo.sha("main")[..12],
    );
    assert!(note.starts_with(&lead), "{note}");
}

#[test]
fn a_long_report_keeps_its_header_and_first_findings_in_the_fix_note() {
    let repo = repo_with(Some(&BLOCK.replace("800", "10")), &[]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/**")]);
    let path = |i: usize| format!("src/a_rather_long_module_name/part_number_{i:02}.rs");
    done(&svc, &repo, &b, "a", |wt| {
        for i in 0..30 {
            write(wt, &path(i), &code("A", 20));
        }
    });
    drain(&svc, &f, 1);
    let note = task_by_key(&svc, &b, "a-fix-1").note.unwrap();
    assert!(note.chars().count() <= 2000, "{note}");
    assert!(note.starts_with("Merge gate red on "), "{note}");
    assert!(note.contains(": 30 violations."), "{note}");
    assert!(note.contains(&path(0)), "{note}");
    let lines: Vec<&str> = note.lines().skip(2).collect();
    let (more, findings) = lines.split_last().unwrap();
    for l in findings {
        assert!(l.starts_with("- FILE_TOO_LARGE: "), "cut line: {l}");
        assert!(l.ends_with("/**"), "cut line: {l}");
    }
    assert_eq!(*more, format!("and {} more", 30 - findings.len()));
}

/// The chain guard reads the report: a fix that leaves the same file too large ends the chain.
#[test]
fn a_fix_that_fails_the_same_way_gets_no_successor() {
    let repo = repo_with(Some(BLOCK), &[("src/foo.rs", 700)]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/foo.rs")]);
    done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/foo.rs", &code("A", 900));
    });
    drain(&svc, &f, 1);
    let (fix, _) = done(&svc, &repo, &b, "a-fix-1", |wt| {
        write(wt, "src/foo.rs", &code("A", 880));
    });
    drain(&svc, &f, 1);
    let i = item(&svc, &fix);
    assert_eq!(i.state, ItemState::Held, "{i:?}");
    let why = i.reason.unwrap();
    assert!(why.contains("failed the same way as a"), "{why}");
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
    let fix = task_by_key(&svc, &b, "a-fix-1");
    assert_eq!(fix.write_scope, ["src/foo.rs"]);
    let a = task_by_key(&svc, &b, "a").id;
    let note = format!(
        "Merge gate red on {} (twice), green on main at {}.\nFailure tail:\nboom",
        item(&svc, &a).branch,
        &repo.sha("main")[..12],
    );
    assert_eq!(fix.note.as_deref(), Some(note.as_str()));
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
    // They did go through a batch.
    let batched: i64 = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM gate_steps WHERE item_id = ?1 AND step = 'batch'",
                [&item(&svc, &ids[0]).id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(batched, 1);
}

/// Lands one task that writes `lines` lines to `src/foo.rs` under `guide`.
fn land_one(guide: Option<&str>, lines: usize) -> (MergeItem, Vec<bool>, String) {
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
    let detail = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT coalesce(max(detail), '') FROM gate_steps
                 WHERE item_id = ?1 AND step = 'structure'",
                [&i.id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    (i, s, detail)
}

#[test]
fn warn_mode_lands_with_a_note() {
    let (i, steps, _) = land_one(Some(&BLOCK.replace("block", "warn")), 900);
    let note = i.reason.unwrap();
    assert!(
        note.contains("structure [FILE_TOO_LARGE]: src/foo.rs has 900 lines, limit 800"),
        "{note}"
    );
    assert_eq!(steps, [true]);
}

#[test]
fn an_invalid_guide_lands_with_a_note() {
    let (i, steps, detail) = land_one(Some("{"), 900);
    let note = i.reason.unwrap();
    assert!(
        note.contains("structure check skipped: .thrust/structure.json"),
        "{note}"
    );
    assert_eq!(steps, [true]);
    assert!(detail.contains("skipped"), "{detail}");
}

#[test]
fn no_guide_means_no_step_and_no_note() {
    let (i, steps, _) = land_one(None, 900);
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
