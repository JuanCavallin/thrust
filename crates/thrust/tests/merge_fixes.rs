//! Related merge failures share a fix (`merge.fixScope`, `merge.groupConflicts`,
//! `merge.waitForFix`). Each case runs a temp repo with real git and a fake verify command.

mod common;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::{DiskGuard, RunResult};
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, DrainReport, drain_with};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite;

const BIG: &str = "src/big.txt";

/// The shared file with some of its lines (from 0) replaced.
fn big(edits: &[(usize, &str)]) -> String {
    (0..40)
        .map(|n| match edits.iter().find(|e| e.0 == n) {
            Some((_, text)) => format!("{text}\n"),
            None => format!("line {n}\n"),
        })
        .collect()
}

/// A repo whose `main` has the shared file, with these `merge` settings.
fn repo_with(settings: &str) -> Repo {
    let repo = Repo::new();
    write(&repo.root, BIG, &big(&[]));
    commit_all(&repo.root, "big");
    git(&repo.root, &["checkout", "-q", "--detach"]);
    write(
        &repo.root,
        ".thrust/settings.json",
        &format!(r#"{{"merge": {{{settings}}}}}"#),
    );
    repo
}

fn wboard(svc: &Service<'_>, repo: &Repo) -> String {
    board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
        Some(&["check"]),
    )
}

/// Red wherever a file named `RED*` exists in the checkout.
fn run(svc: &Service<'_>, f: &Fixture) -> DrainReport {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    let o = DrainOptions {
        verify: Box::new(|_, cwd| {
            let red = std::fs::read_dir(cwd)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("RED"));
            RunResult {
                exit: i32::from(red),
                output_tail: if red { "error: RED exists" } else { "ok" }.into(),
                timed_out: false,
            }
        }),
        infra_backoff: Duration::ZERO,
        disk: DiskGuard::off(),
        ..DrainOptions::new(true)
    };
    drain_with(svc, &l, o).unwrap()
}

fn done(
    svc: &Service<'_>,
    repo: &Repo,
    b: &str,
    key: &str,
    work: impl FnOnce(&Path),
) -> (Task, PathBuf) {
    let t = task_by_key(svc, b, key);
    let session = format!("s-{key}");
    let (_, wt) = svc.start_task(&t.id, &session, None, &repo.root).unwrap();
    work(&wt.path);
    commit_all(&wt.path, key);
    svc.mark_review(&t.id, &session, Some(&info(&wt.path)))
        .unwrap();
    (t, wt.path)
}

fn item(svc: &Service<'_>, task: &Task) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rfind(|i| i.task_id == task.id)
        .unwrap()
}

fn keys(svc: &Service<'_>, b: &str) -> Vec<String> {
    let mut k: Vec<String> = svc
        .show(b)
        .unwrap()
        .tasks
        .into_iter()
        .map(|t| t.key)
        .filter(|k| k.contains("-fix-"))
        .collect();
    k.sort();
    k
}

/// `a` lands edits of lines 5 and 30 and a file of its own; `b` conflicts at line 5 and `c` at
/// `c_line`.
fn three(svc: &Service<'_>, repo: &Repo, b: &str, c_line: usize) -> (Task, Task) {
    done(svc, repo, b, "a", |wt| {
        write(wt, BIG, &big(&[(5, "a five"), (30, "a thirty")]));
        write(wt, "src/a/helper.txt", "a\n");
    });
    let (tb, _) = done(svc, repo, b, "b", |wt| {
        write(wt, BIG, &big(&[(5, "b five")]))
    });
    let (tc, _) = done(svc, repo, b, "c", |wt| {
        write(wt, BIG, &big(&[(c_line, "c text")]));
        write(wt, "src/c/new.txt", "c\n");
    });
    (tb, tc)
}

#[test]
fn without_the_settings_every_conflict_gets_its_own_fix() {
    let repo = repo_with("");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    three(&svc, &repo, &b, 30);
    run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["b-fix-1", "c-fix-1"]);
    assert_eq!(task_by_key(&svc, &b, "b-fix-1").write_scope, ["src/b/**"]);
}

#[test]
fn a_conflict_fix_may_edit_what_the_landed_change_touched() {
    let repo = repo_with(r#""fixScope": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    three(&svc, &repo, &b, 30);
    run(&svc, &f);
    let fix = task_by_key(&svc, &b, "b-fix-1");
    assert_eq!(
        fix.write_scope,
        ["src/b/**", "src/a/helper.txt", "src/big.txt"]
    );
    let note = fix.note.unwrap();
    assert!(
        note.contains("Landed changes to these files:\n- a: "),
        "{note}"
    );
}

#[test]
fn a_second_conflict_joins_the_open_fix_and_lands_with_it() {
    let repo = repo_with(r#""groupConflicts": true, "waitForFix": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    let (tb, tc) = three(&svc, &repo, &b, 30);
    let r = run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["b-fix-1"], "{r:?}");
    let it = item(&svc, &tc);
    assert_eq!(it.state, ItemState::Conflict);
    assert_eq!(
        it.reason.as_deref(),
        Some("merge_conflict → b-fix-1 (joined)")
    );

    let fix = task_by_key(&svc, &b, "b-fix-1");
    assert_eq!(fix.status, TaskStatus::Ready);
    assert_eq!(fix.write_scope, ["src/b/**", "src/c/**"]);
    assert!(
        fix.acceptance.contains("Also, for c: "),
        "{}",
        fix.acceptance
    );
    assert!(
        fix.note
            .as_deref()
            .unwrap()
            .contains("c is merged into this branch too")
    );
    let wt = PathBuf::from(fix.review_worktree.clone().unwrap());
    let text = read(&wt, BIG);
    assert_eq!(text.matches("<<<<<<< ").count(), 2, "{text}");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    assert_eq!(
        fix.review_head.as_deref(),
        Some(git(&wt, &["rev-parse", "HEAD"]).as_str())
    );

    done(&svc, &repo, &b, "b-fix-1", |wt| {
        write(wt, BIG, &big(&[(5, "both five"), (30, "both thirty")]));
    });
    let r = run(&svc, &f);
    for t in [&tb, &tc] {
        let t = svc.get_task(&t.id).unwrap().unwrap();
        assert_eq!(t.status, TaskStatus::Done, "{} {r:?}", t.key);
        assert_eq!(t.reason.as_deref(), Some("landed via b-fix-1"));
    }
    assert_eq!(git(&repo.root, &["show", "main:src/c/new.txt"]), "c");
}

#[test]
fn overlapping_conflicts_wait_once_instead_of_joining() {
    let repo = repo_with(r#""groupConflicts": true, "waitForFix": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    let (_, tc) = three(&svc, &repo, &b, 5);
    run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["b-fix-1"]);
    let it = item(&svc, &tc);
    assert_eq!(it.state, ItemState::Queued);
    assert_eq!(it.reason.as_deref(), Some("waiting for fix b-fix-1"));
    // The fix is as it was: one conflict, ready, clean.
    let fix = task_by_key(&svc, &b, "b-fix-1");
    assert_eq!(fix.status, TaskStatus::Ready);
    let wt = PathBuf::from(fix.review_worktree.clone().unwrap());
    assert_eq!(read(&wt, BIG).matches("<<<<<<< ").count(), 1);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    assert!(
        run(&svc, &f).items.is_empty(),
        "a waiting item is not gated"
    );

    done(&svc, &repo, &b, "b-fix-1", |wt| {
        write(wt, BIG, &big(&[(5, "both five"), (30, "a thirty")]));
    });
    run(&svc, &f);
    run(&svc, &f);
    // It still conflicts with what landed, and does not wait again.
    assert_eq!(keys(&svc, &b), ["b-fix-1", "c-fix-1"]);
}

#[test]
fn an_approved_item_keeps_its_approval_instead_of_waiting() {
    for approval in ["approved", "hold approved"] {
        let repo = repo_with(r#""waitForFix": true"#);
        let f = setup();
        let svc = f.svc();
        let b = wboard(&svc, &repo);
        let (_, tc) = three(&svc, &repo, &b, 5);
        let c = rusqlite::Connection::open(f.path()).unwrap();
        c.execute(
            "UPDATE merge_items SET reason = ?1 WHERE task_id = ?2",
            [approval, &tc.id],
        )
        .unwrap();
        run(&svc, &f);
        assert_eq!(item(&svc, &tc).state, ItemState::Conflict, "{approval}");
        assert_eq!(keys(&svc, &b), ["b-fix-1", "c-fix-1"], "{approval}");
    }
}

#[test]
fn a_claimed_fix_is_not_joined() {
    let repo = repo_with(r#""groupConflicts": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    done(&svc, &repo, &b, "a", |wt| {
        write(wt, BIG, &big(&[(5, "a five"), (30, "a thirty")]));
    });
    done(&svc, &repo, &b, "b", |wt| write(wt, BIG, &big(&[(5, "b")])));
    run(&svc, &f);
    let fix = task_by_key(&svc, &b, "b-fix-1");
    svc.start_task(&fix.id, "s-fix", None, &repo.root).unwrap();
    // c forked before a landed only in effect: it edits the old line 30.
    let (_, wt) = done(&svc, &repo, &b, "c", |wt| {
        git(wt, &["reset", "-q", "--hard", "main~1"]);
        write(wt, BIG, &big(&[(30, "c")]));
    });
    run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["b-fix-1", "c-fix-1"], "{}", wt.display());
}

/// `b`'s fix runs in session `s-fix` when `c` conflicts at `c_line`: the fix, its worktree, `c`.
fn running_fix(
    svc: &Service<'_>,
    f: &Fixture,
    repo: &Repo,
    b: &str,
    c_line: usize,
) -> (Task, PathBuf, Task) {
    done(svc, repo, b, "a", |wt| {
        write(wt, BIG, &big(&[(5, "a five"), (30, "a thirty")]));
    });
    done(svc, repo, b, "b", |wt| write(wt, BIG, &big(&[(5, "b")])));
    run(svc, f);
    let fix = task_by_key(svc, b, "b-fix-1");
    let (_, wt) = svc.start_task(&fix.id, "s-fix", None, &repo.root).unwrap();
    let tc = conflicting(svc, repo, b, "c", c_line);
    run(svc, f);
    (task_by_key(svc, b, "b-fix-1"), wt.path, tc)
}

/// `key` edits `line` of the shared file as it was before `a` landed.
fn conflicting(svc: &Service<'_>, repo: &Repo, b: &str, key: &str, line: usize) -> Task {
    done(svc, repo, b, key, |wt| {
        git(wt, &["reset", "-q", "--hard", "main~1"]);
        write(wt, BIG, &big(&[(line, key)]));
        write(wt, &format!("src/{key}/new.txt"), "new\n");
    })
    .0
}

fn refusal<T: std::fmt::Debug>(r: thrust_board::service::Result<T>) -> String {
    r.unwrap_err().to_string()
}

#[test]
fn a_running_fix_is_handed_a_second_conflict_and_both_land() {
    let repo = repo_with(r#""joinRunning": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    let (fix, wt, tc) = running_fix(&svc, &f, &repo, &b, 30);
    assert_eq!(keys(&svc, &b), ["b-fix-1"]);
    let it = item(&svc, &tc);
    assert_eq!(
        it.reason.as_deref(),
        Some("merge_conflict → b-fix-1 (joined)")
    );
    // The worker keeps the task; the runner left its worktree alone.
    assert_eq!(fix.status, TaskStatus::Running);
    assert_eq!(fix.claimed_by.as_deref(), Some("s-fix"));
    assert_eq!(fix.write_scope, ["src/b/**", "src/c/**"]);
    assert!(fix.acceptance.contains("Also, for c: "));
    let command = format!("thrust task join {}", fix.id);
    assert!(fix.note.as_deref().unwrap().contains(&command));
    assert_eq!(read(&wt, BIG).matches("<<<<<<< ").count(), 1);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    let told = svc.inbox("s-fix", &b).unwrap();
    assert!(told.iter().any(|m| m.body.contains(&command)), "{told:?}");

    write(&wt, BIG, &big(&[(5, "both five"), (30, "a thirty")]));
    let join = || merge::join_owed(&svc, &fix.id, "s-fix", Some(&info(&wt)));
    assert!(refusal(join()).contains("commit your work first"));
    commit_all(&wt, "resolve b");
    let e = refusal(svc.mark_review(&fix.id, "s-fix", Some(&info(&wt))));
    assert!(e.contains(&command), "{e}");
    let other = merge::join_owed(&svc, &fix.id, "s-other", Some(&info(&wt)));
    assert!(refusal(other).contains("not held"));
    let main = merge::join_owed(&svc, &fix.id, "s-fix", Some(&info(&repo.root)));
    assert!(refusal(main).contains("own worktree"));

    let j = join().unwrap();
    assert_eq!(j.joined.as_deref(), Some("c"));
    assert_eq!(j.conflicts, [BIG]);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    assert_eq!(read(&wt, BIG).matches("<<<<<<< ").count(), 1);
    assert_eq!(join().unwrap().joined, None, "nothing is owed any more");

    write(&wt, BIG, &big(&[(5, "both five"), (30, "both thirty")]));
    commit_all(&wt, "resolve c");
    svc.mark_review(&fix.id, "s-fix", Some(&info(&wt))).unwrap();
    let r = run(&svc, &f);
    for key in ["b", "c"] {
        let t = task_by_key(&svc, &b, key);
        assert_eq!(t.status, TaskStatus::Done, "{key} {r:?}");
        assert_eq!(t.reason.as_deref(), Some("landed via b-fix-1"));
    }
    assert_eq!(git(&repo.root, &["show", "main:src/c/new.txt"]), "new");
    assert!(git(&repo.root, &["show", "main:src/big.txt"]).contains("both thirty"));
}

#[test]
fn a_running_fix_owes_one_branch_at_a_time() {
    let repo = repo_with(r#""joinRunning": true"#);
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[
            ("a", "src/a/**"),
            ("b", "src/b/**"),
            ("c", "src/c/**"),
            ("d", "src/d/**"),
        ],
        Some(&["check"]),
    );
    let (fix, _, _) = running_fix(&svc, &f, &repo, &b, 30);
    conflicting(&svc, &repo, &b, "d", 30);
    run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["b-fix-1", "d-fix-1"]);
    assert_eq!(
        task_by_key(&svc, &b, "b-fix-1").write_scope,
        fix.write_scope
    );
}

#[test]
fn an_owed_branch_outlives_the_worker_and_a_stopped_join() {
    let repo = repo_with(r#""joinRunning": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    let (fix, wt, _) = running_fix(&svc, &f, &repo, &b, 5);
    let meta = |sql: &str| {
        rusqlite::Connection::open(f.path())
            .unwrap()
            .query_row(sql, [], |r| r.get::<_, String>(0))
            .unwrap()
    };
    let owed = meta("SELECT value FROM meta WHERE key LIKE 'fix.owed:%'");
    svc.release(&fix.id, "s-fix").unwrap();
    let (_, again) = svc.start_task(&fix.id, "s-2", None, &repo.root).unwrap();
    assert_eq!(again.path, wt);
    let join = || merge::join_owed(&svc, &fix.id, "s-2", Some(&info(&wt)));

    // Both branches conflict at the same line: the first conflict must be resolved first.
    let head = git(&wt, &["rev-parse", "HEAD"]);
    assert!(refusal(join()).contains("still has conflict markers"));
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    write(&wt, BIG, &big(&[(5, "both five"), (30, "a thirty")]));
    commit_all(&wt, "resolve b");
    assert_eq!(join().unwrap().conflicts, [BIG]);

    // It died between the commit and the record: the next run only records it.
    let head = git(&wt, &["rev-parse", "HEAD"]);
    rusqlite::Connection::open(f.path())
        .unwrap()
        .execute(
            "INSERT INTO meta(key, value) VALUES('fix.owed:' || ?1, ?2)",
            [&fix.id, &owed],
        )
        .unwrap();
    assert_eq!(join().unwrap().joined.as_deref(), Some("c"));
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(join().unwrap().joined, None);
}

#[test]
fn a_file_the_other_branch_deleted_is_left_for_the_worker_to_decide() {
    let repo = repo_with(r#""joinRunning": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    done(&svc, &repo, &b, "a", |wt| {
        write(wt, BIG, &big(&[(5, "a five")]));
    });
    done(&svc, &repo, &b, "b", |wt| write(wt, BIG, &big(&[(5, "b")])));
    run(&svc, &f);
    let fix = task_by_key(&svc, &b, "b-fix-1");
    let (_, wt) = svc.start_task(&fix.id, "s-fix", None, &repo.root).unwrap();
    done(&svc, &repo, &b, "c", |wt| {
        git(wt, &["reset", "-q", "--hard", "main~1"]);
        std::fs::remove_file(wt.join(BIG)).unwrap();
    });
    run(&svc, &f);
    write(&wt.path, BIG, &big(&[(5, "both five")]));
    commit_all(&wt.path, "resolve b");
    let j = merge::join_owed(&svc, &fix.id, "s-fix", Some(&info(&wt.path))).unwrap();
    assert_eq!(j.undecided, [BIG]);
    assert!(j.conflicts.is_empty());
    assert!(read(&wt.path, BIG).contains("both five"));
}

#[test]
fn the_same_red_waits_for_the_first_fix() {
    let repo = repo_with(r#""waitForFix": true, "batch": 1"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    let (ta, _) = done(&svc, &repo, &b, "a", |wt| write(wt, "RED_a", "x\n"));
    let (tb, _) = done(&svc, &repo, &b, "b", |wt| write(wt, "RED_b", "x\n"));
    let r = run(&svc, &f);
    assert_eq!(item(&svc, &ta).state, ItemState::Red, "{r:?}");
    assert_eq!(keys(&svc, &b), ["a-fix-1"]);
    assert_eq!(
        item(&svc, &tb).reason.as_deref(),
        Some("waiting for fix a-fix-1")
    );
    done(&svc, &repo, &b, "a-fix-1", |wt| {
        std::fs::remove_file(wt.join("RED_a")).unwrap();
        write(wt, "src/a/fixed.txt", "x\n");
    });
    run(&svc, &f);
    run(&svc, &f);
    assert_eq!(item(&svc, &tb).state, ItemState::Red);
    assert_eq!(keys(&svc, &b), ["a-fix-1", "b-fix-1"]);
}

fn set_tier(f: &Fixture, t: &Task, tier: &str) {
    let c = rusqlite::Connection::open(f.path()).unwrap();
    c.execute(
        "UPDATE tasks SET plan_json = json_set(plan_json, '$.tier', ?2) WHERE id = ?1",
        [&t.id, tier],
    )
    .unwrap();
}

fn tier(svc: &Service<'_>, b: &str, key: &str) -> Option<String> {
    let plan = task_by_key(svc, b, key).plan?;
    Some(plan.extra.get("tier")?.as_str()?.to_owned())
}

#[test]
fn a_red_fix_gets_the_next_tier_and_a_conflict_fix_its_own() {
    let repo = repo_with("");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    for (key, t) in [("a", "cheap"), ("b", "frontier")] {
        set_tier(&f, &task_by_key(&svc, &b, key), t);
    }
    for key in ["a", "b", "c"] {
        done(&svc, &repo, &b, key, |wt| {
            write(wt, &format!("RED_{key}"), "x\n")
        });
    }
    run(&svc, &f);
    assert_eq!(tier(&svc, &b, "a-fix-1").as_deref(), Some("standard"));
    assert_eq!(tier(&svc, &b, "b-fix-1").as_deref(), Some("frontier"));
    assert_eq!(tier(&svc, &b, "c-fix-1"), None);

    let repo = repo_with("");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    set_tier(&f, &task_by_key(&svc, &b, "b"), "cheap");
    for key in ["a", "b"] {
        done(&svc, &repo, &b, key, |wt| write(wt, BIG, &big(&[(5, key)])));
    }
    run(&svc, &f);
    assert_eq!(tier(&svc, &b, "b-fix-1").as_deref(), Some("cheap"));
}

#[test]
fn an_item_stops_waiting_for_a_fix_that_is_stuck() {
    let repo = repo_with(r#""waitForFix": true, "batch": 1"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    done(&svc, &repo, &b, "a", |wt| write(wt, "RED_a", "x\n"));
    done(&svc, &repo, &b, "b", |wt| write(wt, "RED_b", "x\n"));
    run(&svc, &f);
    let fix = task_by_key(&svc, &b, "a-fix-1");
    set_blocked(&f, &fix, "needs a person");
    run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["a-fix-1", "b-fix-1"]);
}

#[test]
fn a_fix_left_half_joined_by_a_dead_runner_is_freed() {
    let repo = repo_with(r#""groupConflicts": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    done(&svc, &repo, &b, "a", |wt| write(wt, BIG, &big(&[(5, "a")])));
    done(&svc, &repo, &b, "b", |wt| write(wt, BIG, &big(&[(5, "b")])));
    run(&svc, &f);
    let fix = task_by_key(&svc, &b, "b-fix-1");
    let wt = PathBuf::from(fix.review_worktree.clone().unwrap());
    set_blocked(&f, &fix, "thrust is merging another conflict into this fix");
    write(&wt, BIG, "half merged\n");
    run(&svc, &f);
    assert_eq!(task_by_key(&svc, &b, "b-fix-1").status, TaskStatus::Ready);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
}

#[test]
fn a_half_joined_fix_that_cannot_be_reset_does_not_stop_the_queue() {
    let repo = repo_with(r#""groupConflicts": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    done(&svc, &repo, &b, "a", |wt| write(wt, BIG, &big(&[(5, "a")])));
    done(&svc, &repo, &b, "b", |wt| write(wt, BIG, &big(&[(5, "b")])));
    run(&svc, &f);
    let fix = task_by_key(&svc, &b, "b-fix-1");
    let wt = PathBuf::from(fix.review_worktree.clone().unwrap());
    set_blocked(&f, &fix, "thrust is merging another conflict into this fix");
    let lock = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"])).join("index.lock");
    std::fs::write(&lock, "").unwrap();
    done(&svc, &repo, &b, "c", |wt| {
        write(wt, "src/c/new.txt", "c\n");
    });
    run(&svc, &f);
    let c = task_by_key(&svc, &b, "c");
    assert_eq!(item(&svc, &c).state, ItemState::Landed);
    let fix = task_by_key(&svc, &b, "b-fix-1");
    assert_eq!(fix.status, TaskStatus::Blocked);
    let why = fix.reason.unwrap();
    assert!(why.contains("could not be reset"), "{why}");
}

#[test]
fn a_file_the_joining_task_deleted_is_not_kept_by_old_markers() {
    let repo = repo_with(r#""groupConflicts": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo);
    done(&svc, &repo, &b, "a", |wt| write(wt, BIG, &big(&[(5, "a")])));
    done(&svc, &repo, &b, "b", |wt| write(wt, BIG, &big(&[(5, "b")])));
    done(&svc, &repo, &b, "c", |wt| {
        std::fs::remove_file(wt.join(BIG)).unwrap();
    });
    run(&svc, &f);
    assert_eq!(keys(&svc, &b), ["b-fix-1", "c-fix-1"]);
}

/// Blocks a task the way a killed process or another session leaves it.
fn set_blocked(f: &Fixture, t: &Task, reason: &str) {
    let c = rusqlite::Connection::open(f.path()).unwrap();
    c.execute(
        "UPDATE tasks SET status = 'blocked', reason = ?1 WHERE id = ?2",
        [reason, &t.id],
    )
    .unwrap();
}
