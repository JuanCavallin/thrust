//! The look at the target branch every few landings (`merge.checkupEvery`): when it is due, what
//! it finds, and where that goes. Real git, a fake model; the Go case needs `go` on PATH.

mod common;
#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::{DiskGuard, RunResult};
use thrust_board::service::judge::Judge;
use thrust_board::service::merge::checkup;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::queue;
use thrust_board::service::merge::runner::{DrainOptions, drain_with};
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::{BoardStatus, TaskStatus};

fn repo_with(settings: &str) -> Repo {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    write(
        &repo.root,
        ".thrust/settings.json",
        &format!(r#"{{"merge": {{{settings}}}}}"#),
    );
    repo
}

fn wboard(svc: &Service<'_>, repo: &Repo, keys: &[&str]) -> String {
    let scopes: Vec<String> = keys.iter().map(|k| format!("{k}/**")).collect();
    let tasks: Vec<(&str, &str)> = keys
        .iter()
        .zip(&scopes)
        .map(|(k, s)| (*k, s.as_str()))
        .collect();
    let mode = BoardMode::Worktree;
    board(svc, repo, mode, Some("main"), &tasks, Some(&["check"]))
}

/// Task `key` writes `files` and lands.
fn land(f: &Fixture, repo: &Repo, b: &str, key: &str, files: &[(&str, &str)]) {
    let svc = f.svc();
    let t = task_by_key(&svc, b, key);
    let session = format!("s-{key}");
    let (_, wt) = svc.start_task(&t.id, &session, None, &repo.root).unwrap();
    for (path, text) in files {
        write(&wt.path, path, text);
    }
    commit_all(&wt.path, key);
    svc.mark_review(&t.id, &session, Some(&info(&wt.path)))
        .unwrap();
    let Acquire::Got(lock) = MergeLock::acquire(&f.path()).unwrap() else {
        panic!("lock held");
    };
    let o = DrainOptions {
        verify: Box::new(|_, _| RunResult {
            exit: 0,
            output_tail: "ok".into(),
            timed_out: false,
        }),
        disk: DiskGuard::off(),
        ..DrainOptions::new(true)
    };
    drain_with(&svc, &lock, o).unwrap();
    assert_eq!(task_by_key(&svc, b, key).status, TaskStatus::Done);
}

fn due(svc: &Service<'_>, repo: &Repo, b: &str, ending: bool) -> Option<checkup::Due> {
    let (board, _) = checkup::place(svc, b).unwrap().expect("a main worktree");
    checkup::due(svc, &board, &repo.root, ending).unwrap()
}

/// Makes the checkup that is due.
fn check(svc: &Service<'_>, repo: &Repo, b: &str, judge: Option<&Judge>) -> Vec<String> {
    let (board, main) = checkup::place(svc, b).unwrap().unwrap();
    let due = due(svc, repo, b, true).expect("due");
    checkup::run(svc, &board, &main, &due, judge, &AtomicBool::new(false)).unwrap()
}

fn checkup_keys(svc: &Service<'_>, b: &str) -> Vec<String> {
    let tasks = svc.show(b).unwrap().tasks;
    tasks
        .into_iter()
        .map(|t| t.key)
        .filter(|k| k.starts_with("checkup-"))
        .collect()
}

/// A Rust function long enough to count as a copy.
fn long(name: &str) -> String {
    let steps: String = (0..12)
        .map(|n| {
            format!("    if input[{n}] > limit {{\n        total += input[{n}] * weight;\n    }}\n")
        })
        .collect();
    format!(
        "pub fn {name}(input: &[u32], limit: u32, weight: u32) -> u32 {{\n    let mut total = 0;\n{steps}    total\n}}\n"
    )
}

#[test]
fn a_checkup_is_due_after_enough_landings_or_at_the_end() {
    let repo = repo_with(r#""checkupEvery": 2"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &["a", "b", "c", "d"]);
    assert_eq!(
        due(&svc, &repo, &b, false),
        None,
        "the first look only notes the target"
    );
    assert_eq!(due(&svc, &repo, &b, true), None, "nothing landed");
    land(&f, &repo, &b, "a", &[("a/x.txt", "a\n")]);
    assert_eq!(due(&svc, &repo, &b, false), None, "one landing of two");
    assert!(
        due(&svc, &repo, &b, true).is_some(),
        "one is enough at the end"
    );
    land(&f, &repo, &b, "b", &[("b/x.txt", "b\n")]);
    let d = due(&svc, &repo, &b, false).expect("two landings");
    assert_eq!(d.to, repo.sha("main"));
    check(&svc, &repo, &b, None);
    assert_eq!(
        due(&svc, &repo, &b, true),
        None,
        "it starts over from there"
    );
    assert!(checkup_keys(&svc, &b).is_empty(), "nothing was found");
}

#[test]
fn without_the_setting_nothing_is_ever_due() {
    let repo = repo_with("");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &["a", "b"]);
    due(&svc, &repo, &b, false);
    land(&f, &repo, &b, "a", &[("a/x.txt", "a\n")]);
    assert_eq!(due(&svc, &repo, &b, true), None);
    assert_eq!(checkup::state(&svc, &b).unwrap(), None);
}

#[test]
fn copied_code_becomes_a_task_on_both_files() {
    let repo = repo_with(r#""checkupEvery": 2"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &["a", "b", "c"]);
    due(&svc, &repo, &b, false);
    land(&f, &repo, &b, "a", &[("a/x.rs", &long("one"))]);
    land(&f, &repo, &b, "b", &[("b/y.rs", &long("two"))]);
    check(&svc, &repo, &b, None);
    assert_eq!(checkup_keys(&svc, &b), ["checkup-1-copies"]);
    let t = task_by_key(&svc, &b, "checkup-1-copies");
    assert_eq!(t.write_scope, ["a/x.rs", "b/y.rs"]);
    assert!(t.acceptance.contains(" repeats "), "{}", t.acceptance);
    // Landing its fix calls for no further checkup.
    land(
        &f,
        &repo,
        &b,
        "checkup-1-copies",
        &[("b/y.rs", "// uses one\n")],
    );
    assert_eq!(due(&svc, &repo, &b, true), None);
}

/// A board whose first checkup filed a copies task, with task `c` still open.
fn with_copies(f: &Fixture, repo: &Repo) -> String {
    let svc = f.svc();
    let b = wboard(&svc, repo, &["a", "b", "c"]);
    due(&svc, repo, &b, false);
    land(f, repo, &b, "a", &[("a/x.rs", &long("one"))]);
    land(f, repo, &b, "b", &[("b/y.rs", &long("two"))]);
    check(&svc, repo, &b, None);
    b
}

#[test]
fn a_wrong_copies_finding_is_closed_with_a_reason_and_no_merge() {
    let repo = repo_with(r#""checkupEvery": 2"#);
    let f = setup();
    let svc = f.svc();
    let b = with_copies(&f, &repo);
    let t = task_by_key(&svc, &b, "checkup-1-copies");
    assert!(t.acceptance.contains("task done"), "{}", t.acceptance);
    let (_, wt) = svc.start_task(&t.id, "s", None, &repo.root).unwrap();
    let done = || svc.mark_review(&t.id, "s", Some(&info(&wt.path)));

    let e = done().unwrap_err().to_string();
    assert!(e.contains("no change against main"), "{e}");
    assert!(e.contains("task note"), "it says how to dismiss: {e}");

    svc.note(&t.id, "someone-else", "looks fine to me").unwrap();
    assert!(done().is_err(), "only the holder's own reason counts");

    svc.note(&t.id, "s", "two tables that only look alike")
        .unwrap();
    let before = repo.sha("main");
    let t = done().unwrap();
    assert_eq!(t.status, TaskStatus::Done);
    assert_eq!(t.claimed_by, None);
    assert!(t.note.unwrap().contains("only look alike"));
    let items = queue::list(&svc, Some(&b)).unwrap();
    assert!(items.iter().all(|i| i.task_id != t.id), "nothing to merge");
    assert_eq!(repo.sha("main"), before);
}

#[test]
fn a_copies_task_with_work_goes_to_the_queue_whatever_its_note_says() {
    let repo = repo_with(r#""checkupEvery": 2"#);
    let f = setup();
    let svc = f.svc();
    let b = with_copies(&f, &repo);
    let t = task_by_key(&svc, &b, "checkup-1-copies");
    let (_, wt) = svc.start_task(&t.id, "s", None, &repo.root).unwrap();
    svc.note(&t.id, "s", "one of the two was real").unwrap();
    write(&wt.path, "b/y.rs", "// uses one\n");
    let t = svc.mark_review(&t.id, "s", Some(&info(&wt.path))).unwrap();
    assert_eq!(t.status, TaskStatus::Review);
    let items = queue::list(&svc, Some(&b)).unwrap();
    assert!(items.iter().any(|i| i.task_id == t.id));
}

#[test]
fn other_tasks_still_need_a_change() {
    let repo = repo_with(r#""checkupEvery": 2"#);
    let f = setup();
    let svc = f.svc();
    let b = with_copies(&f, &repo);
    let t = task_by_key(&svc, &b, "c");
    let (_, wt) = svc.start_task(&t.id, "s", None, &repo.root).unwrap();
    svc.note(&t.id, "s", "not needed").unwrap();
    let e = svc
        .mark_review(&t.id, "s", Some(&info(&wt.path)))
        .unwrap_err()
        .to_string();
    assert!(e.contains("no change against main"), "{e}");
    assert!(!e.contains("task note"), "{e}");
}

#[test]
fn what_a_finished_board_cannot_take_is_kept_for_the_next_plan() {
    let repo = repo_with(r#""checkupEvery": 9"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &["a", "b"]);
    due(&svc, &repo, &b, false);
    land(&f, &repo, &b, "a", &[("a/x.rs", &long("one"))]);
    land(&f, &repo, &b, "b", &[("b/y.rs", &long("two"))]);
    assert_eq!(svc.show(&b).unwrap().board.status, BoardStatus::Done);
    check(&svc, &repo, &b, None);
    assert!(checkup_keys(&svc, &b).is_empty());
    let left = checkup::state(&svc, &b).unwrap().unwrap().left;
    assert_eq!(left.len(), 1, "{left:?}");
}

#[test]
fn a_models_findings_become_a_task_and_only_for_changed_files() {
    let repo = repo_with(r#""checkupEvery": 1, "checkupReview": true"#);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &["a", "b"]);
    due(&svc, &repo, &b, false);
    land(
        &f,
        &repo,
        &b,
        "a",
        &[("a/x.rs", "pub fn half(n: u32) -> u32 {\n    n / 3\n}\n")],
    );
    let dir = f.dir.path();
    let answer = r#"{"type":"result","is_error":false,"total_cost_usd":0.02,"structured_output":{"findings":[{"path":"a/x.rs","line":2,"problem":"half divides by three"},{"path":"other.rs","line":1,"problem":"not in the diff"}]}}"#;
    let script = dir.join("review.script");
    let stdin = dir.join("review.stdin");
    std::fs::write(
        &script,
        format!("stdin {}\nraw {answer}\n", stdin.display()),
    )
    .unwrap();
    let judge = Judge {
        program: fake_claude::fake_claude().to_path_buf(),
        pre_args: Vec::new(),
        env: vec![(
            OsString::from("FAKE_CLAUDE_SCRIPT"),
            script.into_os_string(),
        )],
        timeout: Duration::from_secs(60),
    };
    let log = check(&svc, &repo, &b, Some(&judge));
    let t = task_by_key(&svc, &b, "checkup-1-review");
    assert_eq!(t.write_scope, ["a/x.rs"], "{log:?}");
    assert!(t.acceptance.contains("a/x.rs:2: half divides by three"));
    assert!(!t.acceptance.contains("other.rs"));
    assert!(log.iter().any(|l| l.contains("$0.02")), "{log:?}");
    assert!(std::fs::read_to_string(stdin).unwrap().contains("n / 3"));
}

fn has_go(dir: &Path) -> bool {
    ["go", "gofmt"].iter().all(|t| {
        std::process::Command::new(t)
            .arg("-h")
            .current_dir(dir)
            .output()
            .is_ok()
    })
}

#[test]
fn go_tools_report_changed_files_whatever_the_line_ends() {
    let repo = repo_with(r#""checkupEvery": 9"#);
    if !has_go(&repo.root) {
        eprintln!("skipped: no go on PATH");
        return;
    }
    let f = setup();
    let svc = f.svc();
    git(&repo.root, &["config", "core.autocrlf", "true"]);
    let b = wboard(&svc, &repo, &["a", "b"]);
    due(&svc, &repo, &b, false);
    land(
        &f,
        &repo,
        &b,
        "a",
        &[
            ("a/go.mod", "module example.com/a\n\ngo 1.20\n"),
            (
                "a/fine.go",
                "package a\n\nfunc Fine() int {\n\treturn 1\n}\n",
            ),
            (
                "a/ugly.go",
                "package a\n\nfunc Ugly() int {\n  return 1\n}\n",
            ),
            (
                "a/vet.go",
                "package a\n\nimport \"fmt\"\n\nfunc Vet() {\n\tfmt.Printf(\"%d\\n\", \"x\")\n}\n",
            ),
        ],
    );
    let log = check(&svc, &repo, &b, None);
    let t = task_by_key(&svc, &b, "checkup-1-tools");
    assert_eq!(
        t.write_scope,
        ["a/ugly.go", "a/vet.go"],
        "{log:?} {}",
        t.acceptance
    );
}
