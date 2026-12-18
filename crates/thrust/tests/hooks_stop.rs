//! Headless worker hooks as Claude Code runs them: the Stop-hook board check, rustfmt after an
//! edit, and the subagent report cap. Interactive sessions see none of it.

mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use gitrepo::{Repo, board, read, write};
use serde_json::{Value, json};
use thrust_board::service::{BoardMode, Service};
use thrust_store::{OpenMode, Store};

fn hook(event: &str, stdin: &Value, db: &Path, cwd: &Path, headless: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(["hook", event])
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if headless {
        cmd.env("THRUST_HEADLESS", "1");
    }
    let mut child = cmd.spawn().expect("spawn thrust");
    {
        use std::io::Write;
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.to_string().as_bytes());
    }
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{event}: {o:?}");
    o
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

/// A board in `mode` with one task `a`, held by session `s1`; `cwd` is where `s1` works
/// (its task worktree on a worktree board, else the repo).
struct Fx {
    repo: Repo,
    db: PathBuf,
    cwd: PathBuf,
}

impl Fx {
    fn new(mode: BoardMode, check: Option<&[&str]>) -> Fx {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let target = (mode == BoardMode::Worktree).then_some("main");
        let b = board(&svc, &repo, mode, target, &[("a", "src/**")], None);
        if let Some(c) = check {
            let argv: Vec<String> = c.iter().map(|s| (*s).to_owned()).collect();
            svc.set_board_check(&b, Some(&argv)).unwrap();
        }
        let t = svc.claim(&b, "s1", None, None).unwrap().expect("claimed");
        let cwd = match mode {
            BoardMode::Worktree => {
                svc.start_task(&t.id, "s1", None, &repo.root)
                    .unwrap()
                    .1
                    .path
            }
            BoardMode::Shared => repo.root.clone(),
        };
        Fx { repo, db, cwd }
    }

    fn stop(&self, headless: bool) -> String {
        let input = json!({
            "session_id": "s1", "cwd": self.cwd.display().to_string(),
            "hook_event_name": "Stop", "stop_hook_active": false,
        });
        stdout(&hook("Stop", &input, &self.db, &self.cwd, headless))
    }

    /// `observed` events of the stop check with `action`.
    fn observed(&self, action: &str) -> i64 {
        let store = Store::open(&self.db, OpenMode::ReadOnly).unwrap();
        store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM events WHERE type = 'observed'
                       AND json_extract(data_json, '$.action') = ?1",
                    [action],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.repo.dir.path().join("board-hook.log")).unwrap_or_default()
    }
}

const FAILING: &[&str] = &["git", "checkout", "no-such-branch-xyz"];

#[test]
fn stop_check_blocks_twice_then_lets_the_stop_through() {
    let fx = Fx::new(BoardMode::Worktree, Some(FAILING));
    // Interactive: the stop is never blocked, and nothing is counted.
    assert_eq!(fx.stop(false), "");
    for attempt in 1..=2 {
        let out = fx.stop(true);
        assert!(out.starts_with(r#"{"decision":"block","reason":"#), "{out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        let reason = v["reason"].as_str().unwrap();
        assert!(
            reason.starts_with(&format!("Thrust stop check {attempt}/2")),
            "{reason}"
        );
        // The check's output is untrusted text: fenced, with `<` escaped.
        let fenced = reason
            .split_once("<untrusted-board-content>\n")
            .and_then(|(_, rest)| rest.split_once("\n</untrusted-board-content>"))
            .map(|(body, _)| body)
            .expect("an untrusted block");
        assert!(fenced.contains("error: pathspec"), "{reason}");
        assert!(fenced.lines().count() <= 8, "{reason}");
    }
    // The third stop goes through without running the check again.
    assert_eq!(fx.stop(true), "");
    assert_eq!(fx.stop(true), "");
    assert_eq!(fx.observed("stop-check"), 2);
    assert_eq!(fx.observed("stop-check-pass"), 0, "a block is not a pass");
}

#[test]
fn stop_check_only_blocks_a_failing_check_on_a_worktree_board() {
    // A passing check, recorded for the report's integration drift.
    let fx = Fx::new(BoardMode::Worktree, Some(&["git", "status"]));
    assert_eq!(fx.stop(true), "");
    assert_eq!(fx.observed("stop-check-pass"), 1);
    assert_eq!(fx.observed("stop-check"), 0);
    // No check argv.
    let fx = Fx::new(BoardMode::Worktree, None);
    assert_eq!(fx.stop(true), "");
    // A shared board is not a worktree worker.
    let fx = Fx::new(BoardMode::Shared, Some(FAILING));
    assert_eq!(fx.stop(true), "");
}

#[test]
fn stop_check_missing_tool_lets_the_stop_through() {
    let fx = Fx::new(BoardMode::Worktree, Some(&["thrust-no-such-check-tool"]));
    assert_eq!(fx.stop(true), "");
    let log = fx.log();
    assert!(
        log.contains("\tStop\tstop check: board check tool missing"),
        "{log}"
    );
}

fn have_clippy() -> bool {
    Command::new("cargo")
        .args(["clippy", "--version"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn a_cargo_check_runs_clippy_on_the_changed_crates() {
    if !have_clippy() {
        eprintln!("skipped: no cargo clippy on PATH");
        return;
    }
    // The board check itself always passes; only clippy -D warnings fails the crate below
    // (clippy::ptr_arg).
    let fx = Fx::new(BoardMode::Worktree, Some(&["cargo", "--version"]));
    // No crate changed yet: the board check itself runs, and passes.
    assert_eq!(fx.stop(true), "");
    write(
        &fx.cwd,
        "Cargo.toml",
        "[package]\nname = \"guardx\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    write(
        &fx.cwd,
        "src/lib.rs",
        "pub fn len(v: &Vec<i32>) -> usize {\n    v.len()\n}\n",
    );
    // Interactive: never checked.
    assert_eq!(fx.stop(false), "");
    let out = fx.stop(true);
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out} log: {}", fx.log()));
    assert_eq!(v["decision"], "block", "{out}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("Thrust stop check 1/2: clippy on the changed crates failed"),
        "{reason}"
    );
    assert!(reason.contains("Vec"), "{reason}");
}

fn have_rustfmt() -> bool {
    Command::new("rustfmt")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn rustfmt_formats_a_headless_workers_edited_rust_file() {
    if !have_rustfmt() {
        eprintln!("skipped: no rustfmt on PATH");
        return;
    }
    let fx = Fx::new(BoardMode::Worktree, None);
    let messy = "mod child;\nfn  main( ){let x=1;}\n";
    let child = "fn  c( ){}\n";
    write(
        &fx.cwd,
        "Cargo.toml",
        "[package]\nname = \"x\"\nedition = \"2021\"\n",
    );
    write(&fx.cwd, "src/main.rs", messy);
    write(&fx.cwd, "src/child.rs", child);
    write(&fx.cwd, "src/notes.txt", messy);
    let edit = |session: &str, tool: &str, rel: &str, headless: bool| {
        let input = json!({
            "session_id": session, "cwd": fx.cwd.display().to_string(),
            "hook_event_name": "PostToolUse", "tool_name": tool,
            "tool_input": {"file_path": fx.cwd.join(rel).display().to_string()},
        });
        stdout(&hook("PostToolUse", &input, &fx.db, &fx.cwd, headless))
    };

    // Interactive, another session's edit, or a file that is not Rust: untouched.
    assert_eq!(edit("s1", "Edit", "src/main.rs", false), "");
    assert_eq!(edit("s2", "Edit", "src/main.rs", true), "");
    assert_eq!(edit("s1", "Write", "src/notes.txt", true), "");
    assert_eq!(read(&fx.cwd, "src/main.rs"), messy);
    assert_eq!(read(&fx.cwd, "src/notes.txt"), messy);

    let out = edit("s1", "Edit", "src/main.rs", true);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("rustfmt reformatted"),
        "{out}"
    );
    assert_eq!(
        read(&fx.cwd, "src/main.rs"),
        "mod child;\nfn main() {\n    let x = 1;\n}\n"
    );
    // Only the edited file: the module it declares is not formatted.
    assert_eq!(read(&fx.cwd, "src/child.rs"), child);
    // Already formatted: nothing to say.
    assert_eq!(edit("s1", "MultiEdit", "src/main.rs", true), "");

    // A parse error leaves the file as it is, and is logged.
    let broken = "fn  main( {\n";
    write(&fx.cwd, "src/main.rs", broken);
    assert_eq!(edit("s1", "Edit", "src/main.rs", true), "");
    assert_eq!(read(&fx.cwd, "src/main.rs"), broken);
    assert!(
        fx.log().contains("\tPostToolUse\trustfmt: "),
        "{}",
        fx.log()
    );
}

#[test]
fn subagent_report_over_the_cap_is_sent_back_once() {
    let fx = Fx::new(BoardMode::Shared, None);
    let stop = |agent: &str, report: &str, active: bool, headless: bool| {
        let input = json!({
            "session_id": "s1", "cwd": fx.cwd.display().to_string(),
            "hook_event_name": "SubagentStop", "agent_id": agent, "agent_type": "general-purpose",
            "stop_hook_active": active, "last_assistant_message": report,
        });
        stdout(&hook("SubagentStop", &input, &fx.db, &fx.cwd, headless))
    };
    let long = "x".repeat(4000);

    // Interactive: never sent back.
    assert_eq!(stop("ag0", &long, false, false), "");
    // A short report passes.
    assert_eq!(stop("ag1", "Status: done", false, true), "");

    let out = stop("ag2", &long, false, true);
    assert!(out.starts_with(r#"{"decision":"block","reason":"#), "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("Your report is 4000 characters"),
        "{reason}"
    );
    assert!(
        reason.ends_with(
            "Status: done | partial | blocked\nChanged: <paths, comma-separated>\n\
             Verified: <commands run and their results>\nOpen: <risks or follow-ups, or none>"
        ),
        "{reason}"
    );
    // Once per subagent, however long the second answer is.
    assert_eq!(stop("ag2", &long, false, true), "");
    assert_eq!(stop("ag2", &long, true, true), "");
    // A stop another hook already continued is not sent back either.
    assert_eq!(stop("ag3", &long, true, true), "");
    // Another subagent gets its own send-back.
    assert!(stop("ag4", &long, false, true).contains("\"decision\":\"block\""));
}

#[test]
fn hooks_json_routes_stop_edit_and_subagent_stop() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/thrust-board/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let hooks = &v["hooks"];
    let entries = |event: &str| -> Vec<Value> { hooks[event].as_array().unwrap().clone() };
    let only = |event: &str| -> Value { entries(event)[0]["hooks"][0].clone() };

    // The 25 s check plus the board work fits the hook's timeout; a blocking answer must be
    // synchronous.
    let stop = only("Stop");
    assert!(stop["timeout"].as_u64().unwrap() >= 30, "{stop}");
    assert!(stop.get("async").is_none(), "{stop}");
    assert!(only("SubagentStop").get("async").is_none());

    let edit = entries("PostToolUse")
        .into_iter()
        .find(|e| e["matcher"] == "Edit|Write|MultiEdit")
        .expect("an Edit|Write|MultiEdit PostToolUse matcher");
    let h = &edit["hooks"][0];
    assert!(h.get("async").is_none(), "rustfmt runs synchronously: {h}");
    assert!(h["timeout"].as_u64().unwrap() > 10, "{h}");
    assert!(
        h["command"].as_str().unwrap().ends_with(" PostToolUse"),
        "{h}"
    );
}
