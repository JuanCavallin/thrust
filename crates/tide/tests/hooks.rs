//! `tide hook <Event>` as Claude Code runs it: a process with JSON on stdin.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn hook(event: &str, stdin: &str, db: &Path, cwd: &Path, extra: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tide"));
    cmd.args(["hook", event])
        .current_dir(cwd)
        .env("TIDE_BOARD_DB", db)
        .env_remove("TIDE_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn tide");
    {
        use std::io::Write;
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    }
    child.wait_with_output().unwrap()
}

fn git_repo(dir: &Path) {
    let ok = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

#[test]
fn hook_bad_stdin_silent_exit0() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    // Make the DB exist so the failure is the input's, then feed garbage to every event.
    let ok = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["board", "list", "--all"])
        .env("TIDE_BOARD_DB", &db)
        .output()
        .unwrap();
    assert!(ok.status.success());
    for (event, input) in [
        ("SessionStart", "not json"),
        ("UserPromptSubmit", "[1,2]"),
        ("PreToolUse", "{\"cwd\":1}"),
        ("Stop", ""),
        ("NoSuchEvent", "{}"),
    ] {
        let o = hook(event, input, &db, tmp.path(), &[]);
        assert_eq!(o.status.code(), Some(0), "{event}");
        assert!(o.stdout.is_empty(), "{event}: {:?}", o.stdout);
    }
    let log = std::fs::read_to_string(tmp.path().join("board-hook.log")).unwrap();
    assert_eq!(log.lines().count(), 5, "{log}");
    let first: Vec<&str> = log.lines().next().unwrap().split('\t').collect();
    assert_eq!(first.len(), 3);
    assert!(first[0].ends_with('Z') && first[1] == "SessionStart");
    assert!(log.contains("unknown hook event NoSuchEvent"));
}

#[test]
fn hook_no_db_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("home").join(".tide").join("board.sqlite");
    let cwd = repo.display().to_string();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Stop",
        "SessionEnd",
    ] {
        let input = serde_json::json!({
            "session_id": "s1", "cwd": cwd, "prompt": "/board",
            "tool_name": "Bash", "tool_input": {"command": "git commit -m x"},
        });
        let o = hook(event, &input.to_string(), &db, &repo, &[]);
        assert_eq!(o.status.code(), Some(0), "{event}");
        assert!(o.stdout.is_empty(), "{event}");
    }
    assert!(!db.exists());
    assert!(!db.parent().unwrap().exists(), "nothing under ~/.tide");
}

#[test]
fn hook_panic_exits_zero_and_logs() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    let o = hook("Stop", "{}", &db, tmp.path(), &[("TIDE_TEST_PANIC", "1")]);
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty());
    let log = std::fs::read_to_string(tmp.path().join("board-hook.log")).unwrap();
    assert!(log.contains("\tStop\tpanic: "), "{log}");
    // Headless PreToolUse fails closed: a deny, never a silent pass.
    let o = hook(
        "PreToolUse",
        "{}",
        &db,
        tmp.path(),
        &[("TIDE_TEST_PANIC", "1"), ("TIDE_HEADLESS", "1")],
    );
    assert_eq!(o.status.code(), Some(2));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("\"permissionDecision\":\"deny\""), "{out}");
}
