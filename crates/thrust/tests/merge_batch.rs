//! Batched merge verification (`merge.batch`): queued items are merged in order onto an
//! integration branch, verified once and landed together; a red is bisected to its culprit,
//! which alone fails. Each case runs a temp repo with real git and a fake verify command.

mod common;
mod gitrepo;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::{DiskGuard, RunResult};
use thrust_board::service::merge::holds::HoldKind;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{
    DrainOptions, DrainReport, EnvVerifyFn, VerifyFn, drain_with,
};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::unattended::holds::diff_identity;
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;
use thrust_git::Git;

/// Every verify the gate ran: its argv and cwd.
type Calls = Rc<RefCell<Vec<(Vec<String>, PathBuf)>>>;

fn ran(exit: i32, out: &str) -> RunResult {
    RunResult {
        exit,
        output_tail: out.into(),
        timed_out: false,
    }
}

/// A verify that is red wherever a file named `RED*` exists in the checkout.
fn red_verify(calls: &Calls) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |argv, cwd| {
        calls.borrow_mut().push((argv.to_vec(), cwd.to_path_buf()));
        let red = std::fs::read_dir(cwd)
            .map(|d| {
                d.flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("RED"))
            })
            .unwrap_or(false);
        if red {
            ran(1, "boom: RED exists")
        } else {
            ran(0, "ok")
        }
    })
}

fn opts<'a>(verify: VerifyFn<'a>, batch: Option<usize>) -> DrainOptions<'a> {
    DrainOptions {
        verify,
        infra_backoff: Duration::ZERO,
        disk: DiskGuard::off(),
        batch,
        ..DrainOptions::new(true)
    }
}

fn run(svc: &Service<'_>, f: &Fixture, o: DrainOptions<'_>) -> DrainReport {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    drain_with(svc, &l, o).unwrap()
}

/// A started worktree-mode board on `main` with verify `check`.
fn wboard(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)]) -> String {
    wboard_with(svc, repo, tasks, &["check"])
}

fn wboard_with(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)], verify: &[&str]) -> String {
    board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        tasks,
        Some(verify),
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

/// A task whose branch adds `src/<key>/new.txt` (green) or, when `red`, also a `RED_<key>` file.
fn add(svc: &Service<'_>, repo: &Repo, b: &str, key: &str, red: bool) -> (String, PathBuf) {
    done(svc, repo, b, key, |wt| {
        write(wt, &format!("src/{key}/new.txt"), &format!("{key}\n"));
        if red {
            write(wt, &format!("RED_{key}"), "x\n");
        }
        commit_all(wt, &format!("add {key}"));
    })
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

fn has_file(repo: &Repo, rev: &str, path: &str) -> bool {
    git_raw(&repo.root, &["cat-file", "-e", &format!("{rev}:{path}")])
        .status
        .success()
}

fn is_ancestor(repo: &Repo, a: &str, b: &str) -> bool {
    git_raw(&repo.root, &["merge-base", "--is-ancestor", a, b])
        .status
        .success()
}

fn status(svc: &Service<'_>, task: &str) -> TaskStatus {
    svc.get_task(task).unwrap().unwrap().status
}

/// The subjects of the merge commits on `main`, oldest first.
fn merge_subjects(repo: &Repo) -> Vec<String> {
    git(
        &repo.root,
        &["log", "--merges", "--reverse", "--format=%s", "main"],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

fn verify_steps(f: &Fixture, item_id: &str, step: &str) -> i64 {
    f.store
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM gate_steps WHERE item_id = ?1 AND step = ?2",
                [item_id, step],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

fn is_batch_dir(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.contains(".batch-") || s.contains("pool-batch")
}

#[test]
fn adaptive_merge_uses_finish_order_and_only_promotes_when_it_unlocks_a_task() {
    use thrust_core::plan::PlanFile;

    // Each case has its own repository and board: side by side.
    std::thread::scope(|s| {
        for (mode, finish, batch, aged, landing, changed) in [
            ("shadow", ["b", "d", "a"], 1, false, ["b", "d", "a"], true),
            ("on", ["a", "b", "d"], 1, false, ["a", "b", "d"], false),
            ("on", ["b", "d", "a"], 1, false, ["a", "b", "d"], true),
            ("on", ["b", "d", "a"], 2, false, ["b", "a", "d"], true),
            ("on", ["b", "a", "d"], 1, true, ["b", "a", "d"], false),
        ] {
            s.spawn(move || {
                let repo = Repo::new();
                git(&repo.root, &["checkout", "-q", "--detach"]);
                let f = setup();
                let svc = f.svc();
                let mut child = task_planned("c", "src/c/**");
                child.depends_on_keys.push("a".into());
                let plan = PlanFile {
                    request: None,
                    verify: Some(vec!["check".into()]),
                    workspace: None,
                    requirements: None,
                    constraints: None,
                    decisions: None,
                    tasks: vec![
                        task_planned("a", "src/a/**"),
                        task_planned("b", "src/b/**"),
                        task_planned("d", "src/d/**"),
                        child,
                    ],
                };
                let b = svc
                    .create_board(
                        &repo.id(),
                        &plan,
                        Some("adaptive"),
                        "plan.json",
                        BoardMode::Worktree,
                        Some("main"),
                        Some("planner"),
                    )
                    .unwrap()
                    .board
                    .id;
                svc.start(&b).unwrap();
                f.store
                    .write(|tx| {
                        tx.execute(
                    "INSERT INTO runs(id, board_id, pid, started_at, workers, adaptive_route)
                 VALUES ('live', ?1, ?2, ?3, 2, ?4)",
                    thrust_store::rusqlite::params![b, std::process::id(), tx.now(), mode],
                )?;
                        Ok(())
                    })
                    .unwrap();
                for (i, key) in finish.into_iter().enumerate() {
                    add(&svc, &repo, &b, key, false);
                    if i == 0 && aged {
                        f.advance(11 * 60 * 1000);
                    }
                }
                assert_eq!(task_by_key(&svc, &b, "c").status, TaskStatus::Pending);
                let calls: Calls = Default::default();
                let report = run(&svc, &f, opts(red_verify(&calls), Some(batch)));
                assert_eq!(
                    report
                        .items
                        .iter()
                        .map(|i| i.key.as_str())
                        .collect::<Vec<_>>(),
                    landing
                );
                assert!(
                    report.items.iter().all(|i| i.state == ItemState::Landed),
                    "{report:?}"
                );
                assert_eq!(task_by_key(&svc, &b, "c").status, TaskStatus::Ready);
                let decisions: Vec<_> = events(&f.store, &b)
                    .into_iter()
                    .filter(|(_, kind, _, _, _)| kind == "route.merge")
                    .collect();
                assert_eq!(!decisions.is_empty(), changed, "{mode} {finish:?}");
                if let Some((_, _, _, _, data)) = decisions.first() {
                    assert_eq!(data["applied"], mode == "on");
                }
            });
        }
    });
}

#[test]
fn all_green_batch_is_verified_once_and_each_item_lands_with_its_merge_commit() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
    );
    let (a, wa) = add(&svc, &repo, &b, "a", false);
    let (bt, wb) = add(&svc, &repo, &b, "b", false);
    let (c, wc) = add(&svc, &repo, &b, "c", false);
    let before = repo.sha("refs/heads/main");
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_verify(&calls), None));

    // One verify, in the integration worktree, not in any task's.
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(is_batch_dir(&calls[0].1), "{:?}", calls[0].1);
    assert!(!calls[0].1.exists(), "the integration worktree is removed");

    assert_eq!(r.items.len(), 3, "{r:?}");
    let main = repo.sha("refs/heads/main");
    let mut gates = Vec::new();
    for (task, wt) in [(&a, &wa), (&bt, &wb), (&c, &wc)] {
        let it = item(&svc, task);
        assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);
        assert_eq!(status(&svc, task), TaskStatus::Done);
        let gate = it.gate_sha.clone().expect("a gated commit");
        assert!(is_ancestor(&repo, &gate, &main), "{gate} is on main");
        assert!(is_ancestor(&repo, &it.head_sha, &gate), "its work is in it");
        assert!(!gates.contains(&gate), "each item has its own commit");
        gates.push(gate);
        assert!(
            it.reason.as_deref().unwrap_or("").contains("batch: 3"),
            "{:?}",
            it.reason
        );
        assert_eq!(verify_steps(&f, &it.id, "batch"), 1);
        // Its own event: the task went from review to done.
        let done_events = events(&f.store, &b)
            .into_iter()
            .filter(|(_, ty, tid, _, data)| {
                ty == "task.status"
                    && tid.as_deref() == Some(task.as_str())
                    && data["from"] == "review"
                    && data["to"] == "done"
            })
            .count();
        assert_eq!(done_events, 1, "{task}");
        // Everything on its branch landed, so thrust removes the worktree it made.
        assert!(!wt.exists(), "{} is removed", wt.display());
    }
    assert_eq!(
        *gates.last().unwrap(),
        main,
        "the last item's commit is the tip"
    );
    for k in ["a", "b", "c"] {
        assert!(has_file(&repo, "main", &format!("src/{k}/new.txt")));
    }
    // Each item has a merge commit of its own, in queue order, on top of the old tip.
    assert_eq!(
        merge_subjects(&repo),
        ["thrust: merge a", "thrust: merge b", "thrust: merge c"]
    );
    assert!(is_ancestor(&repo, &before, &main));
}

#[test]
fn a_batch_of_one_is_todays_gate() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, wa) = add(&svc, &repo, &b, "a", false);
    let (bt, wb) = add(&svc, &repo, &b, "b", false);
    let calls: Calls = Default::default();
    // The cwd of each verify is its task's own worktree, which is gone once it lands.
    run(&svc, &f, opts(red_verify(&calls), Some(1)));
    let calls = calls.borrow();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].1.file_name(), wa.file_name());
    assert_eq!(calls[1].1.file_name(), wb.file_name());
    for t in [&a, &bt] {
        assert_eq!(item(&svc, t).state, ItemState::Landed);
    }
    assert!(merge_subjects(&repo).is_empty(), "items land as rebased");
}

#[test]
fn merge_batch_in_the_settings_file_sets_the_size() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    write(
        &repo.root,
        ".thrust/settings.json",
        r#"{"merge": {"batch": 2}}"#,
    );
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
    );
    for k in ["a", "b", "c"] {
        add(&svc, &repo, &b, k, false);
    }
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    let calls = calls.borrow();
    // a and b together, then c alone.
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(is_batch_dir(&calls[0].1));
    assert!(!is_batch_dir(&calls[1].1));
    assert_eq!(
        merge_subjects(&repo),
        ["thrust: merge a", "thrust: merge b"]
    );

    // 1 turns it off.
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    write(
        &repo.root,
        ".thrust/settings.json",
        r#"{"merge": {"batch": 1}}"#,
    );
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    for k in ["a", "b"] {
        add(&svc, &repo, &b, k, false);
    }
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    assert_eq!(calls.borrow().len(), 2);
    assert!(merge_subjects(&repo).is_empty());
}

#[test]
fn quality_warnings_report_batch_sibling_clones_and_manual_api_findings() {
    let repo = Repo::new();
    write(
        &repo.root,
        ".thrust/settings.json",
        r#"{"merge":{"qualityWarnings":true}}"#,
    );
    commit_all(&repo.root, "enable advisory checks");
    let f = setup();
    let svc = f.svc();
    let board = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let source = "fn identical(n: u32) -> u32 {\n\
        let x = n.wrapping_add(123);\n\
        let y = x.wrapping_mul(89);\n\
        let z = y.rotate_left(17);\n\
        z ^ x.saturating_sub(44)\n\
        }\n";
    let add_copy = |key| {
        done(&svc, &repo, &board, key, |wt| {
            write(wt, &format!("src/{key}/helper.rs"), source);
            commit_all(wt, "add Rust helper");
        })
        .0
    };
    let a = add_copy("a");
    let b = add_copy("b");
    run(&svc, &f, opts(red_verify(&Calls::default()), Some(2)));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    let batch = item(&svc, &b);
    assert_eq!(batch.state, ItemState::Landed);
    let note = batch.reason.unwrap();
    assert!(note.contains("quality [new-rust-clone]"), "{note}");
    assert!(
        note.contains("src/a/helper.rs") && note.contains("src/b/helper.rs"),
        "{note}"
    );

    let path = "crates/thrust/src/service/check.rs";
    let board = wboard(&svc, &repo, &[("check", path)]);
    svc.set_merge_approval(&board, "manual").unwrap();
    let (task, _) = done(&svc, &repo, &board, "check", |wt| {
        write(
            wt,
            path,
            "use std::process::Command as Raw;\nfn check() { Raw::new(\"tool\"); }\n",
        );
        commit_all(wt, "add check");
    });
    run(&svc, &f, opts(red_verify(&Calls::default()), Some(1)));
    let pending = item(&svc, &task);
    assert_eq!(pending.state, ItemState::AwaitingApproval);
    assert!(
        pending
            .reason
            .unwrap()
            .contains("quality [canonical-process]")
    );
    merge::approve(&svc, &task).unwrap();
    run(&svc, &f, opts(red_verify(&Calls::default()), Some(1)));
    assert_eq!(item(&svc, &task).state, ItemState::Landed);
}

#[test]
fn one_red_item_is_bisected_and_only_it_fails() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
    );
    let (a, _) = add(&svc, &repo, &b, "a", false);
    let (bt, _) = add(&svc, &repo, &b, "b", true);
    let (c, _) = add(&svc, &repo, &b, "c", false);
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_verify(&calls), None));

    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
    assert_eq!(item(&svc, &c).state, ItemState::Landed, "{r:?}");
    let red = item(&svc, &bt);
    assert_eq!(red.state, ItemState::Red, "{:?}", red.reason);
    assert_eq!(red.reason.as_deref(), Some("gate_red → b-fix-1"));
    assert_eq!(status(&svc, &bt), TaskStatus::Failed);
    task_by_key(&svc, &b, "b-fix-1");
    assert!(has_file(&repo, "main", "src/a/new.txt"));
    assert!(has_file(&repo, "main", "src/c/new.txt"));
    assert!(!has_file(&repo, "main", "src/b/new.txt"));
    assert!(!has_file(&repo, "main", "RED_b"));
    // a landed as the batch's first prefix; c landed alone after the culprit was failed.
    assert_eq!(merge_subjects(&repo), ["thrust: merge a"]);
    assert!(
        item(&svc, &a)
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("batch: 1"),
        "{:?}",
        item(&svc, &a).reason
    );
    // The batch was verified before any item was.
    assert!(is_batch_dir(&calls.borrow()[0].1));
}

#[test]
fn two_red_items_both_fail_and_the_green_ones_land() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[
            ("a", "src/a/**"),
            ("b", "src/b/**"),
            ("c", "src/c/**"),
            ("d", "src/d/**"),
        ],
    );
    let (a, _) = add(&svc, &repo, &b, "a", false);
    let (bt, _) = add(&svc, &repo, &b, "b", true);
    let (c, _) = add(&svc, &repo, &b, "c", false);
    let (d, _) = add(&svc, &repo, &b, "d", true);
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_verify(&calls), None));

    for (t, key) in [(&a, "a"), (&c, "c")] {
        assert_eq!(item(&svc, t).state, ItemState::Landed, "{key}: {r:?}");
        assert_eq!(status(&svc, t), TaskStatus::Done);
        assert!(has_file(&repo, "main", &format!("src/{key}/new.txt")));
    }
    for (t, key) in [(&bt, "b"), (&d, "d")] {
        let it = item(&svc, t);
        assert_eq!(it.state, ItemState::Red, "{key}: {:?}", it.reason);
        assert_eq!(status(&svc, t), TaskStatus::Failed);
        task_by_key(&svc, &b, &format!("{key}-fix-1"));
        assert!(!has_file(&repo, "main", &format!("RED_{key}")));
    }
    assert!(!has_file(&repo, "main", "src/b/new.txt"));
    assert!(!has_file(&repo, "main", "src/d/new.txt"));
}

#[test]
fn an_all_red_batch_fails_every_item_and_lands_none() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = add(&svc, &repo, &b, "a", true);
    let (bt, _) = add(&svc, &repo, &b, "b", true);
    let before = repo.sha("refs/heads/main");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    assert_eq!(item(&svc, &a).state, ItemState::Red);
    assert_eq!(item(&svc, &bt).state, ItemState::Red);
    assert_eq!(repo.sha("refs/heads/main"), before);
}

#[test]
fn an_item_that_conflicts_with_the_batch_takes_the_gate_alone() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
    );
    // a and b rewrite the same line of src/a/a.txt, b outside its scope's reach: the merge of b
    // onto a conflicts.
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/a.txt", "a1\nfrom a\na3\n");
        commit_all(wt, "a");
    });
    let (bt, _) = done(&svc, &repo, &b, "b", |wt| {
        write(wt, "src/a/a.txt", "a1\nfrom b\na3\n");
        commit_all(wt, "b");
    });
    let (c, _) = add(&svc, &repo, &b, "c", false);
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_verify(&calls), None));

    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
    assert_eq!(item(&svc, &c).state, ItemState::Landed, "{r:?}");
    // b is rebased onto the new target alone and conflicts there: a fix task, as ever.
    let it = item(&svc, &bt);
    assert_eq!(it.state, ItemState::Conflict, "{:?}", it.reason);
    task_by_key(&svc, &b, "b-fix-1");
    // a and c were verified together: one batch verify, nothing else ran.
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(is_batch_dir(&calls[0].1));
    assert_eq!(
        merge_subjects(&repo),
        ["thrust: merge a", "thrust: merge c"]
    );
}

#[test]
fn holds_apply_to_each_item_before_it_joins_a_batch() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("w", "src/w/**"), ("c", "src/c/**")],
    );
    let (a, _) = add(&svc, &repo, &b, "a", false);
    // A work-in-progress commit added after `task done` is held, as when it is gated alone.
    let (w, ww) = add(&svc, &repo, &b, "w", false);
    write(&ww, "src/w/more.txt", "more\n");
    commit_all(&ww, "wip: half done");
    let (c, _) = add(&svc, &repo, &b, "c", false);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    let held = item(&svc, &w);
    assert_eq!(held.state, ItemState::Held, "{:?}", held.reason);
    assert!(held.reason.as_deref().unwrap_or("").starts_with("hold: "));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(item(&svc, &c).state, ItemState::Landed);
    assert!(!has_file(&repo, "main", "src/w/new.txt"));
    assert_eq!(calls.borrow().len(), 1, "a and c were verified together");
    assert_eq!(
        merge_subjects(&repo),
        ["thrust: merge a", "thrust: merge c"]
    );
}

type EnvCalls = Rc<RefCell<Vec<PathBuf>>>;

fn env_ok(calls: &EnvCalls) -> EnvVerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd, _, _| {
        calls.borrow_mut().push(cwd.to_path_buf());
        ran(0, "ok")
    })
}

/// A linker failure on a loaded machine (real gate output).
const LNK1108: &str = "  = note: C:\\Users\\u\\repo\\.thrust\\worktrees\\.target-m9fa5972f20e\\debug\\build\\anyhow\\9f059d796ade87c0\\out\\build_script_build.exe : fatal error LNK1108: cannot write file at 0x30000
error: could not compile `anyhow` (build script) due to 1 previous error
";

#[test]
fn an_infra_red_is_retried_clean_never_bisected() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = add(&svc, &repo, &b, "a", false);
    let (bt, _) = add(&svc, &repo, &b, "b", false);
    let calls: Calls = Default::default();
    let env_calls: EnvCalls = Default::default();
    let c2 = calls.clone();
    let verify: VerifyFn<'static> = Box::new(move |argv, cwd| {
        c2.borrow_mut().push((argv.to_vec(), cwd.to_path_buf()));
        // Infra in the integration worktree and, so the red reads as owned, at the base too.
        ran(1, LNK1108)
    });
    let o = DrainOptions {
        verify_env: env_ok(&env_calls),
        ..opts(verify, None)
    };
    let r = run(&svc, &f, o);
    for t in [&a, &bt] {
        let it = item(&svc, t);
        assert_eq!(it.state, ItemState::Landed, "{:?} {r:?}", it.reason);
        assert!(
            it.reason.as_deref().unwrap_or("").contains("infra: green"),
            "{:?}",
            it.reason
        );
    }
    // The failed attempt ran in the integration worktree, the clean retry in the same one, once;
    // no prefix of the batch was probed and no fix task was made.
    assert!(is_batch_dir(&calls.borrow()[0].1));
    let env_calls = env_calls.borrow();
    assert_eq!(env_calls.len(), 1, "{env_calls:?}");
    assert!(is_batch_dir(&env_calls[0]));
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| !t.key.contains("-fix-"))
    );
}

#[test]
fn infra_on_every_try_holds_one_item_per_batch_and_never_fails_the_task() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
    );
    let ids: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|k| add(&svc, &repo, &b, k, false).0)
        .collect();
    let before = repo.sha("refs/heads/main");
    let o = DrainOptions {
        verify_env: Box::new(|_, _, _, _| ran(1, LNK1108)),
        ..opts(Box::new(|_, _| ran(1, LNK1108)), None)
    };
    run(&svc, &f, o);
    for t in &ids {
        let it = item(&svc, t);
        assert_eq!(it.state, ItemState::Held, "{:?}", it.reason);
        assert!(
            it.reason.as_deref().unwrap_or("").starts_with("infra:"),
            "{:?}",
            it.reason
        );
        assert_ne!(status(&svc, t), TaskStatus::Failed);
    }
    assert_eq!(repo.sha("refs/heads/main"), before);
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| !t.key.contains("-fix-"))
    );
}

#[test]
fn a_red_base_pauses_the_board_and_holds_the_first_item() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = add(&svc, &repo, &b, "a", true);
    let (bt, _) = add(&svc, &repo, &b, "b", false);
    // Red everywhere: the target is red too.
    let calls: Calls = Default::default();
    let c2 = calls.clone();
    let r = run(
        &svc,
        &f,
        opts(
            Box::new(move |argv, cwd| {
                c2.borrow_mut().push((argv.to_vec(), cwd.to_path_buf()));
                ran(1, "boom")
            }),
            None,
        ),
    );
    let first = item(&svc, &a);
    assert_eq!(first.state, ItemState::Held, "{:?} {r:?}", first.reason);
    assert!(first.reason.as_deref().unwrap_or("").contains("base red"));
    assert_eq!(item(&svc, &bt).state, ItemState::Queued);
    assert_eq!(r.paused.len(), 1, "{r:?}");
}

#[test]
fn the_target_moving_during_the_batch_gates_each_item_alone() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = add(&svc, &repo, &b, "a", false);
    let (bt, _) = add(&svc, &repo, &b, "b", false);
    let calls: Calls = Default::default();
    let moved = Rc::new(Cell::new(false));
    let (m2, root) = (moved.clone(), repo.root.clone());
    let mut o = opts(red_verify(&calls), None);
    // Someone else lands a commit on the target while the batch is verified.
    o.after_gate = Some(Box::new(move |_, _| {
        if !m2.replace(true) {
            let tree = git(&root, &["rev-parse", "main^{tree}"]);
            let c = git(
                &root,
                &["commit-tree", &tree, "-p", "main", "-m", "elsewhere"],
            );
            git(&root, &["update-ref", "refs/heads/main", &c]);
        }
    }));
    run(&svc, &f, o);
    for t in [&a, &bt] {
        assert_eq!(
            item(&svc, t).state,
            ItemState::Landed,
            "{:?}",
            item(&svc, t).reason
        );
    }
    let calls = calls.borrow();
    // The batch verify, then a alone on the moved target. b alone is the batch's tree again (the
    // target only gained an empty commit), so the verify cache answers its gate.
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(is_batch_dir(&calls[0].1));
    assert!(!is_batch_dir(&calls[1].1));
    let cached: i64 = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT coalesce(sum(cached), 0) FROM gate_steps
                 WHERE item_id = ?1 AND step = 'verify'",
                [item(&svc, &bt).id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(cached, 1, "b's own gate was answered from the cache");
    assert!(
        merge_subjects(&repo).is_empty(),
        "alone, items land rebased"
    );
}

#[test]
fn a_board_that_approves_by_hand_is_not_batched() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, _) = add(&svc, &repo, &b, "a", false);
    let (bt, _) = add(&svc, &repo, &b, "b", false);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    assert_eq!(item(&svc, &bt).state, ItemState::AwaitingApproval);
    let calls = calls.borrow();
    assert_eq!(calls.len(), 2, "each item was verified alone: {calls:?}");
    assert!(calls.iter().all(|(_, cwd)| !is_batch_dir(cwd)));
}

#[test]
fn a_batch_checked_out_target_is_fast_forwarded_in_place() {
    // `main` stays checked out in the repo's own worktree.
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    add(&svc, &repo, &b, "a", false);
    add(&svc, &repo, &b, "b", false);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    assert_eq!(calls.borrow().len(), 1);
    assert!(has_file(&repo, "HEAD", "src/a/new.txt"));
    assert!(has_file(&repo, "HEAD", "src/b/new.txt"));
    assert_eq!(
        read(&repo.root, "src/b/new.txt"),
        "b\n",
        "the checkout moved too"
    );
    assert_eq!(
        merge_subjects(&repo),
        ["thrust: merge a", "thrust: merge b"]
    );
}

#[test]
fn the_pool_batch_slot_is_reused_between_batches() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    write(
        &repo.root,
        ".thrust/settings.json",
        r#"{"worktrees": {"pool": true}}"#,
    );
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[
            ("a", "src/a/**"),
            ("b", "src/b/**"),
            ("c", "src/c/**"),
            ("d", "src/d/**"),
        ],
    );
    add(&svc, &repo, &b, "a", false);
    add(&svc, &repo, &b, "b", false);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    add(&svc, &repo, &b, "c", false);
    add(&svc, &repo, &b, "d", false);
    run(&svc, &f, opts(red_verify(&calls), None));
    let calls = calls.borrow();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let slot = repo.root.join(".thrust/worktrees/pool-batch");
    for (_, cwd) in calls.iter() {
        assert_eq!(dunce(cwd), dunce(&slot), "{cwd:?}");
    }
    assert!(slot.is_dir(), "the slot stays for the next batch");
    assert_eq!(merge_subjects(&repo).len(), 4);
}

#[test]
fn the_board_verify_of_a_cargo_test_runs_every_binary() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard_with(
        &svc,
        &repo,
        &[("a", "src/a/**")],
        &["cargo", "test", "--workspace"],
    );
    add(&svc, &repo, &b, "a", false);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_verify(&calls), None));
    assert_eq!(
        calls.borrow()[0].0,
        ["cargo", "test", "--workspace", "--no-fail-fast"]
    );
}

#[test]
fn a_reviewers_clearance_also_counts_in_a_batch() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    svc.start_unattended(&b, "build it").unwrap();
    let (big, wt) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/big.txt", &"x\n".repeat(5001));
        commit_all(wt, "big");
    });
    let calls: Calls = Default::default();
    let batch = || opts(red_verify(&calls), Some(2));
    run(&svc, &f, batch());
    let it = item(&svc, &big);
    assert_eq!(it.hold_kind.as_deref(), Some("size"), "{:?}", it.reason);

    let change = diff_identity(&Git::new(&wt), "main", "HEAD").unwrap();
    svc.clear_hold(&big, HoldKind::Size, &change, "generated text")
        .unwrap();
    merge::queue::set_state(&svc, &it.id, ItemState::Queued, None).unwrap();
    let (small, _) = add(&svc, &repo, &b, "b", false);
    run(&svc, &f, batch());
    for t in [&big, &small] {
        let it = item(&svc, t);
        assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);
    }
    assert!(calls.borrow().iter().any(|(_, cwd)| is_batch_dir(cwd)));
}
