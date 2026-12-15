//! `task verify`: the verify cases of board-lite's `service.test.ts`, the CLI's cwd rules, and
//! a real run through `proc::run_bounded`.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use serde_json::json;
use thrust_board::proc::RunResult;
use thrust_board::service::{Code, Service, VERIFY_OUTPUT_TAIL, WorktreeInfo};
use thrust_core::state::{BoardStatus, TaskStatus};

fn ran(exit: i32, output: &str) -> RunResult {
    RunResult {
        exit,
        output_tail: output.into(),
        timed_out: false,
    }
}

/// A started board with `keys` (and their deps) and a verify command.
fn started(
    tasks: Vec<thrust_core::plan::PlannedTask>,
    verify: Option<&[&str]>,
) -> (Fixture, String) {
    let f = setup();
    let id = {
        let svc = f.svc();
        let id = create(&svc, "/r", "B", tasks, verify).board.id;
        svc.start(&id).unwrap();
        id
    };
    (f, id)
}

fn review(svc: &Service<'_>, board: &str, task: &str, wt: Option<&WorktreeInfo>) {
    svc.claim(board, "s1", Some(task), None).unwrap().unwrap();
    svc.mark_review(task, "s1", wt).unwrap();
}

#[test]
fn exit_0_finishes_the_task_and_unblocks_dependents() {
    let (f, id) = started(
        vec![planned("a", &[]), planned("b", &["a"])],
        Some(&["node", "-e", "0"]),
    );
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    review(&svc, &id, &a.id, None);
    let mut calls: Vec<(Vec<String>, PathBuf)> = Vec::new();
    let out = svc
        .verify_with(&a.id, None, Some(Path::new("/r")), |argv, cwd| {
            calls.push((argv.to_vec(), cwd.to_path_buf()));
            ran(0, "ok")
        })
        .unwrap();
    assert!(out.ok);
    assert_eq!(out.task.status, TaskStatus::Done);
    assert_eq!(out.task.claimed_by, None);
    assert_eq!(out.argv, ["node", "-e", "0"]);
    assert_eq!(out.cwd, PathBuf::from("/r"));
    assert_eq!(
        calls,
        vec![(
            vec!["node".to_string(), "-e".into(), "0".into()],
            PathBuf::from("/r")
        )]
    );
    assert_eq!(task_by_key(&svc, &id, "b").status, TaskStatus::Ready);
    assert_eq!(svc.show(&id).unwrap().counts.get(TaskStatus::Done), 1);

    // Finishing the last task completes the board.
    let b = task_by_key(&svc, &id, "b");
    review(&svc, &id, &b.id, None);
    svc.verify_with(&b.id, None, Some(Path::new("/r")), |_, _| ran(0, ""))
        .unwrap();
    assert_eq!(svc.show(&id).unwrap().board.status, BoardStatus::Done);
}

#[test]
fn exit_1_returns_the_task_to_running_with_failing_evidence() {
    let (f, id) = started(vec![planned("a", &[])], Some(&["false"]));
    let svc = f.svc();
    let t = task_by_key(&svc, &id, "a");
    review(&svc, &id, &t.id, None);
    f.advance(60_000);
    let output = format!("{}TAIL", "x".repeat(5000));
    let out = svc
        .verify_with(&t.id, None, Some(Path::new("/r")), |_, _| ran(1, &output))
        .unwrap();
    assert!(!out.ok);
    assert_eq!(out.task.status, TaskStatus::Running);
    // Handed back to the claimant with a fresh lease.
    assert_eq!(out.task.claimed_by.as_deref(), Some("s1"));
    assert_eq!(
        out.task.lease_expires_at.as_deref(),
        Some("2026-01-01T00:31:00.000Z")
    );
    let ev = svc.list_evidence(&t.id).unwrap();
    assert_eq!(ev.len(), 1);
    assert_eq!((ev[0].kind.as_str(), ev[0].ok), ("verify", false));
    assert_eq!(ev[0].session_id.as_deref(), Some("s1"));
    let stored = ev[0].data["output"].as_str().unwrap();
    assert_eq!(stored.chars().count(), VERIFY_OUTPUT_TAIL);
    assert!(stored.ends_with("TAIL"));
    assert_eq!(ev[0].data["exitCode"], json!(1));
    assert_eq!(ev[0].data["argv"], json!(["false"]));
}

#[test]
fn verify_requires_a_review_task_and_a_board_verify_command() {
    let (f, id) = started(vec![planned("a", &[])], None);
    let svc = f.svc();
    let t = task_by_key(&svc, &id, "a");
    svc.claim(&id, "s1", None, None).unwrap();
    let never = |_: &[String], _: &Path| -> RunResult { panic!("must not run") };
    let e = expect_err(
        svc.verify_with(&t.id, None, Some(Path::new("/r")), never),
        Code::Conflict,
    );
    assert_eq!(
        e.to_string(),
        "CONFLICT: task is running, verify needs review"
    );
    svc.mark_review(&t.id, "s1", None).unwrap();
    let e = expect_err(
        svc.verify_with(&t.id, None, Some(Path::new("/r")), never),
        Code::Invalid,
    );
    assert_eq!(e.message, "board has no verify command");
    let e = expect_err(
        svc.verify_with("t_nope", None, Some(Path::new("/r")), never),
        Code::NotFound,
    );
    assert_eq!(e.message, "no task t_nope");
}

#[test]
fn verify_cwd_missing_conflict() {
    let (f, id) = started(vec![planned("a", &[])], Some(&["x"]));
    let svc = f.svc();
    let t = task_by_key(&svc, &id, "a");
    let gone = f.dir.path().join("gone-worktree");
    let wt = WorktreeInfo {
        worktree: gone.to_string_lossy().into_owned(),
        branch: Some("feat".into()),
        head: Some("abc".into()),
        main: false,
    };
    review(&svc, &id, &t.id, Some(&wt));
    let never = |_: &[String], _: &Path| -> RunResult { panic!("must not run") };
    // Falling back to another checkout would verify old code and pass it.
    let e = expect_err(
        svc.verify_with(&t.id, None, Some(Path::new("/r")), never),
        Code::Conflict,
    );
    assert_eq!(
        e.message,
        format!(
            "the worktree recorded by task done is gone: {}; pass --cwd <dir>",
            wt.worktree
        )
    );
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Review);

    // An explicit --cwd wins; an existing recorded worktree is used over the toplevel.
    let here = f.dir.path().to_path_buf();
    let out = svc.verify_with(&t.id, Some(&here), Some(Path::new("/r")), |_, cwd| {
        assert_eq!(cwd, here.as_path());
        ran(1, "")
    });
    assert!(!out.unwrap().ok);
    svc.mark_review(
        &t.id,
        "s1",
        Some(&WorktreeInfo {
            worktree: here.to_string_lossy().into_owned(),
            branch: None,
            head: None,
            main: false,
        }),
    )
    .unwrap();
    let out = svc
        .verify_with(&t.id, None, Some(Path::new("/r")), |_, cwd| {
            assert_eq!(cwd, here.as_path());
            ran(0, "")
        })
        .unwrap();
    assert!(out.ok);
}

#[test]
fn verify_without_any_cwd_is_invalid() {
    let (f, id) = started(vec![planned("a", &[])], Some(&["x"]));
    let svc = f.svc();
    let t = task_by_key(&svc, &id, "a");
    review(&svc, &id, &t.id, None);
    let e = expect_err(
        svc.verify_with(&t.id, None, None, |_, _| panic!("must not run")),
        Code::Invalid,
    );
    assert_eq!(e.message, "not inside a git repository");
}

#[test]
fn verify_task_changed_during_run_conflict() {
    let (f, id) = started(vec![planned("a", &[])], Some(&["x"]));
    let svc = f.svc();
    let t = task_by_key(&svc, &id, "a");
    review(&svc, &id, &t.id, None);
    // Someone cancels the task while the command runs (outside any transaction).
    let other = f.open_again();
    let e = expect_err(
        svc.verify_with(&t.id, None, Some(Path::new("/r")), |_, _| {
            Service::new(&other, false).cancel_task(&t.id).unwrap();
            ran(0, "ok")
        }),
        Code::Conflict,
    );
    assert_eq!(e.message, "task changed to cancelled during verify");
    // Nothing was recorded for the stale run.
    assert!(svc.list_evidence(&t.id).unwrap().is_empty());
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Cancelled);
}

#[test]
fn verify_runs_the_real_command() {
    let (f, id) = started(
        vec![planned("a", &[]), planned("b", &[])],
        Some(&["git", "--version"]),
    );
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    review(&svc, &id, &a.id, None);
    let out = svc
        .verify(&a.id, None, Some(f.dir.path()), Duration::from_secs(60))
        .unwrap();
    assert!(out.ok, "exit {}", out.exit);
    let ev = svc.list_evidence(&a.id).unwrap();
    assert!(
        ev[0].data["output"]
            .as_str()
            .unwrap()
            .contains("git version")
    );

    // A failing command keeps the task with its claimant.
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE boards SET verify_json = ?1 WHERE id = ?2",
                thrust_store::rusqlite::params![r#"["git","no-such-subcommand"]"#, id],
            )?;
            Ok(())
        })
        .unwrap();
    let b = task_by_key(&svc, &id, "b");
    review(&svc, &id, &b.id, None);
    let out = svc
        .verify(&b.id, None, Some(f.dir.path()), Duration::from_secs(60))
        .unwrap();
    assert!(!out.ok);
    assert_ne!(out.exit, 0);
    assert_eq!(out.task.status, TaskStatus::Running);
}

#[test]
fn verify_review_cycle_during_run_conflict() {
    let (f, id) = started(vec![planned("a", &[])], Some(&["x"]));
    let svc = f.svc();
    let t = task_by_key(&svc, &id, "a");
    let here = f.dir.path().to_string_lossy().into_owned();
    let at = |head: &str| WorktreeInfo {
        worktree: here.clone(),
        branch: Some("feat".into()),
        head: Some(head.into()),
        main: false,
    };
    review(&svc, &id, &t.id, Some(&at("abc")));
    let other = f.open_again();

    // The claimant resubmits a new HEAD while the old one is being verified.
    let e = expect_err(
        svc.verify_with(&t.id, None, None, |_, _| {
            force_status(&other, &t.id, "running");
            Service::new(&other, false)
                .mark_review(&t.id, "s1", Some(&at("def")))
                .unwrap();
            ran(0, "ok")
        }),
        Code::Conflict,
    );
    assert_eq!(
        e.message,
        "task changed during verify: it was resubmitted; verify again"
    );
    assert!(svc.list_evidence(&t.id).unwrap().is_empty());
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Review);

    // Re-claimed by another session (new claim token) and resubmitted at the same place.
    let e = expect_err(
        svc.verify_with(&t.id, None, None, |_, _| {
            force_status(&other, &t.id, "ready");
            let o = Service::new(&other, false);
            o.claim(&id, "s2", Some(&t.id), None).unwrap().unwrap();
            o.mark_review(&t.id, "s2", Some(&at("def"))).unwrap();
            ran(0, "ok")
        }),
        Code::Conflict,
    );
    assert!(
        e.message.starts_with("task changed during verify"),
        "{}",
        e.message
    );

    // An undisturbed run lands.
    assert!(
        svc.verify_with(&t.id, None, None, |_, _| ran(0, ""))
            .unwrap()
            .ok
    );
}

#[test]
fn shared_verify_green_promotes_memory_red_does_not() {
    use thrust_board::service::{MemoryKind, MemoryStatus, NewMemory};
    let repo = tempfile::tempdir().unwrap();
    let g = |args: &[&str]| {
        let mut all = vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "-c",
            "commit.gpgsign=false",
        ];
        all.extend_from_slice(args);
        let o = std::process::Command::new("git")
            .args(&all)
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?}");
    };
    g(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.path().join("a.rs"), "fn a() {}\n").unwrap();
    g(&["add", "."]);
    g(&["commit", "-q", "-m", "init"]);

    let (f, id) = started(vec![planned("a", &[]), planned("b", &[])], Some(&["check"]));
    let svc = f.svc();
    let propose = |task: &str, title: &str| {
        let m = NewMemory {
            kind: MemoryKind::Fact,
            title: title.into(),
            body: format!("{title} body"),
            paths: vec!["a.rs".into()],
        };
        match svc.memory_propose(task, "s1", &m).unwrap() {
            thrust_board::service::ProposeOutcome::Created { item } => item.id,
            o => panic!("{o:?}"),
        }
    };
    let a = task_by_key(&svc, &id, "a");
    review(&svc, &id, &a.id, None);
    let ma = propose(&a.id, "green note");
    let out = svc
        .verify_with(&a.id, Some(repo.path()), None, |_, _| ran(1, "red"))
        .unwrap();
    assert!(!out.ok);
    assert_eq!(
        svc.memory_get(&ma).unwrap().status,
        MemoryStatus::Quarantined
    );

    // Resubmit and verify green through the real entry point.
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE boards SET verify_json = ?1 WHERE id = ?2",
                thrust_store::rusqlite::params![r#"["git","--version"]"#, id],
            )?;
            Ok(())
        })
        .unwrap();
    svc.mark_review(&a.id, "s1", None).unwrap();
    let out = svc
        .verify(&a.id, Some(repo.path()), None, Duration::from_secs(60))
        .unwrap();
    assert!(out.ok);
    assert_eq!(svc.memory_get(&ma).unwrap().status, MemoryStatus::Active);
}

#[test]
fn verify_green_even_when_promotion_git_fails() {
    use thrust_board::service::{MemoryKind, MemoryStatus, NewMemory, ProposeOutcome};
    let (f, id) = started(vec![planned("a", &[])], Some(&["git", "--version"]));
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    review(&svc, &id, &a.id, None);
    let m = NewMemory {
        kind: MemoryKind::Fact,
        title: "note".into(),
        body: "note body".into(),
        paths: vec!["a.rs".into()],
    };
    let ProposeOutcome::Created { item } = svc.memory_propose(&a.id, "s1", &m).unwrap() else {
        panic!("not created")
    };
    // A cwd that is not a git repo: verify passes, the ls-tree behind promotion fails.
    let plain = tempfile::tempdir().unwrap();
    let out = svc
        .verify(&a.id, Some(plain.path()), None, Duration::from_secs(60))
        .unwrap();
    assert!(out.ok);
    assert_eq!(out.task.status, TaskStatus::Done);
    assert_eq!(
        svc.memory_get(&item.id).unwrap().status,
        MemoryStatus::Quarantined
    );
    let log = std::fs::read_to_string(f.dir.path().join("board-hook.log")).unwrap();
    assert!(log.contains("\tverify\t"), "{log}");
}
