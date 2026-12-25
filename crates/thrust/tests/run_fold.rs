//! `thrust run` with `merge.foldReady` on and off, over two ready tasks of one scope. Uses the
//! fake `claude` (never the real one).

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::process::{Command, Stdio};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::{OpenMode, Store};

/// The two tasks' statuses after a run, the board's, and what the run printed.
fn run(settings: &str) -> ([TaskStatus; 2], BoardStatus, String) {
    let repo = Repo::new();
    write(&repo.root, ".thrust/settings.json", settings);
    commit_all(&repo.root, "settings");
    let db = repo.dir.path().join("board.sqlite");
    let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let svc = Service::new(&store, repo.id().fold_case);
    let board = gitrepo::board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/shared/**"), ("b", "src/shared/**")],
        Some(&["git", "--version"]),
    );
    let script = repo.dir.path().join("script.txt");
    std::fs::write(&script, "init\ncommit src/shared\ndone\nresult\n").unwrap();
    let gib = 1u64 << 30;
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["run", "--board", &board, "--workers", "1"])
        .args(["--session-mem", "512M"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", &db)
        .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
        .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
        .env("FAKE_CLAUDE_SCRIPT", &script)
        .env("THRUST_TEST_MEM", format!("{},{}", 64 * gib, 64 * gib))
        .env("THRUST_TEST_CPUS", "8")
        .env_remove("THRUST_RUN_RESERVE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let view = svc.show(&board).unwrap();
    let status = |key: &str| view.tasks.iter().find(|t| t.key == key).unwrap().status;
    ([status("a"), status("b")], view.board.status, text)
}

#[test]
fn a_run_folds_a_ready_pair_when_the_repository_asks_for_it() {
    let (tasks, board, text) = run(r#"{"merge": {"foldReady": true}}"#);
    assert_eq!(tasks, [TaskStatus::Done, TaskStatus::Cancelled], "{text}");
    assert_eq!(board, BoardStatus::Done, "{text}");
    assert!(text.contains("b is folded into a"), "{text}");
}

#[test]
fn a_run_leaves_a_ready_pair_alone_by_default() {
    let (tasks, _, text) = run("{}");
    assert!(!tasks.contains(&TaskStatus::Cancelled), "{text}");
    assert!(!text.contains("is folded into"), "{text}");
}
