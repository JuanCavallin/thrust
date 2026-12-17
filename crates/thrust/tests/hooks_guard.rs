//! Headless hook guards as Claude Code runs them: the stuck note, the escalated deny text, and
//! a bound worker's past attempts at SessionStart. Interactive sessions see none of it.

mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gitrepo::{Repo, board};
use serde_json::{Value, json};
use thrust_board::service::{BoardMode, Service};
use thrust_store::{OpenMode, Store, rusqlite};

const ESCALATED: &str = "these stay denied; propose instead";

/// Runs one hook; its stdout, trimmed. Headless denies exit 2, so the code is not checked.
fn hook(event: &str, stdin: &Value, db: &Path, cwd: &Path, headless: bool) -> String {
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
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

fn context(out: &str) -> String {
    if out.is_empty() {
        return String::new();
    }
    let v: Value = serde_json::from_str(out).unwrap();
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn deny_reason(out: &str) -> String {
    let v: Value = serde_json::from_str(out).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(
        v["hookSpecificOutput"]["permissionDecision"], "deny",
        "{out}"
    );
    v["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A shared board; `s1` holds task `a` (scope `src/**`). `setup` runs before the claim.
struct Fx {
    repo: Repo,
    db: PathBuf,
    board: String,
    store: Store,
}

impl Fx {
    fn new(tasks: &[(&str, &str)], setup: impl FnOnce(&Fx)) -> Fx {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let b = {
            let svc = Service::new(&store, repo.id().fold_case);
            board(&svc, &repo, BoardMode::Shared, None, tasks, None)
        };
        let fx = Fx {
            repo,
            db,
            board: b,
            store,
        };
        setup(&fx);
        let svc = Service::new(&fx.store, fx.repo.id().fold_case);
        let t = svc
            .claim(&fx.board, "s1", None, None)
            .unwrap()
            .expect("claimed");
        assert_eq!(t.key, "a");
        fx
    }

    fn sql(&self, q: &str, params: &[&dyn rusqlite::ToSql]) {
        self.store
            .write(|tx| {
                tx.execute(q, params)?;
                Ok(())
            })
            .unwrap();
    }

    fn cwd(&self) -> String {
        self.repo.root.display().to_string()
    }

    fn run(&self, event: &str, v: Value, headless: bool) -> String {
        hook(event, &v, &self.db, &self.repo.root, headless)
    }

    fn bash_failed(&self, session: &str, cmd: &str, headless: bool) -> String {
        let v = json!({
            "session_id": session, "cwd": self.cwd(), "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash", "tool_input": {"command": cmd}, "error": "exit 1",
        });
        self.run("PostToolUseFailure", v, headless)
    }

    fn post(&self, session: &str, tool: &str, input: Value, headless: bool) -> String {
        let v = json!({
            "session_id": session, "cwd": self.cwd(), "hook_event_name": "PostToolUse",
            "tool_name": tool, "tool_input": input, "tool_response": {},
        });
        self.run("PostToolUse", v, headless)
    }

    fn edit_outside(&self, session: &str, headless: bool) -> String {
        let v = json!({
            "session_id": session, "cwd": self.cwd(), "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_input": {"file_path": self.repo.root.join("docs/x.md").display().to_string(),
                           "old_string": "a", "new_string": "b"},
        });
        self.run("PreToolUse", v, headless)
    }
}

fn plain() -> Fx {
    Fx::new(&[("a", "src/**")], |_| {})
}

#[test]
fn stuck_note_after_the_same_failing_bash_three_times() {
    let fx = plain();
    for i in 1..=2 {
        let out = fx.bash_failed("s1", "cargo test -p x", true);
        assert!(!context(&out).contains("Thrust guard"), "{i}: {out}");
    }
    // Another command does not add to it.
    assert!(!context(&fx.bash_failed("s1", "cargo build", true)).contains("Thrust guard"));
    let note = context(&fx.bash_failed("s1", "cargo test -p x", true));
    assert!(
        note.contains("Thrust guard: the same command has failed 3 times"),
        "{note}"
    );
    assert!(
        note.contains("task block") && note.contains("--until"),
        "{note}"
    );
    assert_eq!(note.lines().count(), 1, "one line: {note}");
    assert!(
        !note.contains("cargo test"),
        "the command is not echoed: {note}"
    );
    // One note: the fourth failure says nothing more.
    assert!(!context(&fx.bash_failed("s1", "cargo test -p x", true)).contains("Thrust guard"));

    // Interactive: unchanged, however often it fails.
    for _ in 0..4 {
        assert!(!fx.bash_failed("s1", "make", false).contains("Thrust guard"));
    }
}

#[test]
fn stuck_note_after_the_same_file_edited_six_times() {
    let fx = plain();
    let file = fx.repo.root.join("src/notes.txt").display().to_string();
    for i in 1..6 {
        let out = fx.post("s1", "Edit", json!({"file_path": file}), true);
        assert!(!out.contains("Thrust guard"), "{i}: {out}");
    }
    let note = context(&fx.post("s1", "Edit", json!({"file_path": file}), true));
    assert!(
        note.contains("edited the same file 6 times") && note.contains("--until"),
        "{note}"
    );
    // Interactive edits get nothing.
    for _ in 0..7 {
        assert_eq!(fx.post("s9", "Edit", json!({"file_path": file}), false), "");
    }
}

#[test]
fn three_denials_in_eight_calls_escalate_the_deny_text() {
    let fx = plain();
    // Interactive denies keep their text.
    for _ in 0..4 {
        assert!(!deny_reason(&fx.edit_outside("s1", false)).contains(ESCALATED));
    }
    for i in 1..=2 {
        let why = deny_reason(&fx.edit_outside("s1", true));
        assert!(!why.contains(ESCALATED), "{i}: {why}");
    }
    let why = deny_reason(&fx.edit_outside("s1", true));
    assert!(why.contains(ESCALATED), "{why}");
    assert!(why.contains("task propose"), "{why}");
    // The guard reads the refusal record and does not write it: one line per denied call.
    let lines = std::fs::read_to_string(fx.repo.dir.path().join("gate-refusals.jsonl"))
        .unwrap()
        .lines()
        .count();
    assert_eq!(lines, 7);
}

#[test]
fn denials_older_than_the_last_eight_calls_do_not_count() {
    let fx = plain();
    deny_reason(&fx.edit_outside("s1", true));
    deny_reason(&fx.edit_outside("s1", true));
    let read = fx.repo.root.join("src/a.rs").display().to_string();
    for _ in 0..6 {
        fx.post("s1", "Read", json!({"file_path": read}), true);
    }
    // Last eight: one denial, six reads, this denial.
    let why = deny_reason(&fx.edit_outside("s1", true));
    assert!(!why.contains(ESCALATED), "{why}");
    // Six reads and two denials.
    let why = deny_reason(&fx.edit_outside("s1", true));
    assert!(!why.contains(ESCALATED), "{why}");
    // Five reads and three denials.
    let why = deny_reason(&fx.edit_outside("s1", true));
    assert!(why.contains(ESCALATED), "{why}");
}

#[test]
fn bound_worker_sees_past_attempts_with_red_reasons() {
    let fx = Fx::new(
        &[
            ("a", "src/**"),
            ("b", "src/**"),
            ("c", "src/**"),
            ("d", "docs/**"),
            ("e", "src/**"),
        ],
        |fx| {
            let set = |key: &str, title: &str, status: &str, note: &str| {
                fx.sql(
                    "UPDATE tasks SET title = ?1, status = ?2, note = ?3, reason = ?3
                     WHERE board_id = ?4 AND key = ?5",
                    &[&title, &status, &note, &fx.board, &key],
                );
            };
            set("a", "Parse the config loader", "ready", "");
            set(
                "b",
                "Parse the config loader with a cache",
                "failed",
                "I am sure it all passes",
            );
            set(
                "c",
                "Config loader parse errors",
                "done",
                "I verified everything works",
            );
            set("d", "Unrelated readme polish", "done", "");
            set("e", "Parse config loader defaults", "ready", "");
            let b_id: String = fx
                .store
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT id FROM tasks WHERE board_id = ?1 AND key = 'b'",
                        [&fx.board],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            fx.sql(
                "INSERT INTO task_outcomes (task_id, board_id, key, outcome, reason, at)
                 VALUES (?1, ?2, 'b', 'failed', ?3, '2026-12-01T00:00:00.000Z')",
                &[
                    &b_id,
                    &fx.board,
                    &"Merge gate red: test config::parse_cache <failed>",
                ],
            );
        },
    );
    let start = |headless: bool| {
        context(&fx.run(
            "SessionStart",
            json!({"session_id": "s1", "cwd": fx.cwd(), "hook_event_name": "SessionStart",
                   "source": "startup"}),
            headless,
        ))
    };
    // Interactive: unchanged, no past attempts.
    assert!(!start(false).contains("Past attempts"));

    let ctx = start(true);
    let (_, block) = ctx
        .split_once("Past attempts at similar work")
        .unwrap_or_else(|| panic!("no past attempts: {ctx}"));
    let body = block
        .split_once("<untrusted-board-content>\n")
        .and_then(|(_, rest)| rest.split_once("\n</untrusted-board-content>"))
        .map(|(body, _)| body)
        .expect("an untrusted block");
    let items: Vec<&str> = body.lines().collect();
    assert!((2..=3).contains(&items.len()), "{body}");
    assert!(
        body.contains("b [failed] Parse the config loader with a cache; red: Merge gate red: test config::parse_cache &lt;failed>"),
        "{body}"
    );
    assert!(
        body.contains("c [done] Config loader parse errors"),
        "{body}"
    );
    // Only done and failed tasks; never the worker's own task or anyone's own account.
    assert!(
        !body.contains("[ready]") && !body.contains("a [running]"),
        "{body}"
    );
    assert!(
        !ctx.contains("I am sure") && !ctx.contains("I verified"),
        "{ctx}"
    );
    assert!(body.chars().count() <= 1600, "{body}");
}

#[test]
fn past_attempts_stay_within_the_related_budget() {
    let long = "config loader ".repeat(200);
    let fx = Fx::new(
        &[
            ("a", "src/**"),
            ("b", "src/**"),
            ("c", "src/**"),
            ("d", "src/**"),
        ],
        |fx| {
            for k in ["b", "c", "d"] {
                fx.sql(
                    "UPDATE tasks SET title = ?1, status = 'done' WHERE board_id = ?2 AND key = ?3",
                    &[&long, &fx.board, &k],
                );
            }
            fx.sql(
                "UPDATE tasks SET title = 'config loader' WHERE board_id = ?1 AND key = 'a'",
                &[&fx.board],
            );
        },
    );
    let ctx = context(&fx.run(
        "SessionStart",
        json!({"session_id": "s1", "cwd": fx.cwd(), "hook_event_name": "SessionStart"}),
        true,
    ));
    let body = ctx
        .split_once("<untrusted-board-content>\n")
        .and_then(|(_, rest)| rest.split_once("\n</untrusted-board-content>"))
        .map(|(body, _)| body)
        .unwrap_or_else(|| panic!("{ctx}"));
    let chars: usize = body
        .lines()
        .map(|l| l.trim_start_matches("- ").chars().count())
        .sum();
    assert!(chars <= 1600, "{chars}");
    assert!(body.lines().count() >= 2, "{body}");
}
