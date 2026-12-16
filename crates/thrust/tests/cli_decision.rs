//! `decision raise|answer|ls` through the binary (spec 2026-12-15 planner, section 5): a default
//! becomes an ADR note, a flag a `decisions` row and a planner message, a one-way flag a block
//! `--until decision:<id>` that the answer releases; workers never answer.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

fn git(cwd: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn thrust_env(cwd: &Path, db: &Path, args: &[&str], headless: bool) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_ASCII")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS");
    if headless {
        cmd.env("THRUST_HEADLESS", "1");
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    thrust_env(cwd, db, args, false)
}

fn ok(cwd: &Path, db: &Path, args: &[&str]) -> String {
    let (code, out, err) = thrust(cwd, db, args);
    assert_eq!(code, 0, "thrust {args:?}: {err}");
    out
}

fn ok_json(cwd: &Path, db: &Path, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    serde_json::from_str(&ok(cwd, db, &a)).unwrap()
}

fn plan_task(key: &str) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
           "writeScope": [format!("src/{key}.ts")], "dependsOnKeys": [],
           "workflowId": "default"})
}

/// A repo with a running board (tasks a, b, c) created by planner session `p`.
fn board() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let tasks = [plan_task("a"), plan_task("b"), plan_task("c")];
    let plan = json!({"request": "demo", "tasks": tasks});
    std::fs::write(d.path().join("plan.json"), plan.to_string()).unwrap();
    ok(
        d.path(),
        &db,
        &["board", "create", "plan.json", "--session", "p"],
    );
    ok(d.path(), &db, &["board", "start", "--session", "p"]);
    (d, db)
}

/// Task `key` from `board show --json`.
fn task(cwd: &Path, db: &Path, key: &str) -> Value {
    let v = ok_json(cwd, db, &["board", "show"]);
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap()
        .clone()
}

fn id_of(cwd: &Path, db: &Path, key: &str) -> String {
    task(cwd, db, key)["id"].as_str().unwrap().to_owned()
}

fn claim(cwd: &Path, db: &Path, id: &str, session: &str) {
    ok(cwd, db, &["task", "claim", id, "--session", session]);
}

fn decisions(cwd: &Path, db: &Path, status: &str) -> Vec<Value> {
    ok_json(cwd, db, &["decision", "ls", "--status", status])
        .as_array()
        .unwrap()
        .clone()
}

fn inbox(cwd: &Path, db: &Path, session: &str) -> Vec<Value> {
    ok_json(cwd, db, &["msg", "inbox", "--session", session])
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn a_worker_two_way_choice_is_a_default_with_an_adr_note() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    claim(c, db, &a, "w");
    let args = [
        "decision",
        "raise",
        "--task",
        &a,
        "--question",
        "Which <map> type?",
        "--option",
        "btree",
        "--option",
        "hash",
        "--default",
        "btree",
        "--touch",
        "src/a.ts",
        "--session",
        "w",
    ];
    let text = ok(c, db, &args);
    assert!(text.starts_with("default: proceed"), "{text}");
    assert!(text.contains("- choice: btree"), "{text}");
    let r = ok_json(
        c,
        db,
        &[
            "decision",
            "raise",
            "--task",
            &a,
            "--question",
            "Which order?",
            "--option",
            "asc",
            "--option",
            "desc",
            "--session",
            "w",
        ],
    );
    // No default given: the first option.
    assert_eq!(r["outcome"], "default");
    assert_eq!(r["choice"], "asc");
    assert_eq!(r["classified"]["verdict"], "default");

    let t = task(c, db, "a");
    assert_eq!(t["status"], "running");
    let note = t["note"].as_str().unwrap();
    assert!(
        note.contains("ADR (proposed): Which <map> type? -> btree | why: "),
        "{note}"
    );
    assert!(
        note.contains("ADR (proposed): Which order? -> asc"),
        "{note}"
    );
    assert!(decisions(c, db, "all").is_empty());
    assert!(inbox(c, db, "p").is_empty());
}

#[test]
fn a_planner_two_way_flag_is_stored_and_messaged_without_blocking() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let b = id_of(c, db, "b");
    // `q` holds nothing, so it plans: a weight-2 two-way choice with no default scores 1.0.
    let raise = [
        "decision",
        "raise",
        "--task",
        &b,
        "--question",
        "Add a JSON crate?",
        "--option",
        "serde_json",
        "--option",
        "none",
        "--touch",
        "Cargo.toml",
        "--session",
        "q",
    ];
    let mut args = raise.to_vec();
    args.push("--json");
    let r: Value = serde_json::from_str(&ok(c, db, &args)).unwrap();
    assert_eq!(r["outcome"], "flagged");
    assert_eq!(r["blocked"], false);
    assert_eq!(r["classified"]["verdict"], "ask");
    let id = r["decision"]["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("d_"), "{id}");
    assert_eq!(r["decision"]["status"], "open");
    assert_eq!(r["decision"]["oneWay"], false);
    assert_eq!(task(c, db, "b")["status"], "ready");

    let open = decisions(c, db, "open");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["id"], id.as_str());
    assert_eq!(open[0]["options"], json!(["serde_json", "none"]));
    assert!(decisions(c, db, "answered").is_empty());
    // The default `ls` is the open ones; human output keeps the question in the untrusted block.
    let text = ok(c, db, &["decision", "ls"]);
    assert!(
        text.starts_with(&format!("{id}  open  ask  two-way  task {b}")),
        "{text}"
    );
    assert!(text.contains("<untrusted-board-content>\n- question: Add a JSON crate?"));

    let msgs = inbox(c, db, "p");
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert_eq!(msgs[0]["fromSession"], "q");
    let body = msgs[0]["body"].as_str().unwrap();
    assert!(
        body.contains(&format!("Decision {id} on task b (two-way)")),
        "{body}"
    );

    // A headless session never asks: the same choice is a default.
    let mut headless = raise.to_vec();
    headless.push("--json");
    let (code, out, err) = thrust_env(c, db, &headless, true);
    assert_eq!(code, 0, "{err}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r["outcome"], "default");
    assert_eq!(r["choice"], "serde_json");
}

#[test]
fn a_one_way_flag_blocks_the_task_until_the_planner_answers() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    let cc = id_of(c, db, "c");
    claim(c, db, &a, "w");
    claim(c, db, &cc, "w2");
    let text = ok(
        c,
        db,
        &[
            "decision",
            "raise",
            "--task",
            &a,
            "--question",
            "Drop the legacy table?",
            "--option",
            "drop",
            "--option",
            "keep",
            "--default",
            "keep",
            "--touch",
            "Cargo.toml",
            "--reversible",
            "no",
            "--session",
            "w",
        ],
    );
    let id = decisions(c, db, "open")[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        text.starts_with(&format!("flagged {id} (one-way)")),
        "{text}"
    );
    assert!(
        text.contains(&format!("blocked until decision:{id}; stop and wait")),
        "{text}"
    );
    let t = task(c, db, "a");
    assert_eq!(t["status"], "blocked");
    assert!(t["claimedBy"].is_null());
    let shown = ok(c, db, &["board", "show"]);
    assert!(shown.contains(&format!("(until decision:{id})")), "{shown}");

    let msgs = inbox(c, db, "p");
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert_eq!(msgs[0]["toSession"], "p");
    assert!(
        msgs[0]["body"]
            .as_str()
            .unwrap()
            .contains("(one-way, the task waits)")
    );

    // Workers never answer: one holding a task (the role gate), nor the raiser whose block
    // dropped its claim (the service).
    for s in ["w2", "w"] {
        let (code, _, err) = thrust(c, db, &["decision", "answer", &id, "drop", "--session", s]);
        assert_eq!(code, 1, "{s}: {err}");
        assert!(err.contains("FORBIDDEN"), "{s}: {err}");
    }
    assert_eq!(decisions(c, db, "open").len(), 1);

    let v = ok_json(
        c,
        db,
        &[
            "decision",
            "answer",
            &id,
            "drop",
            "--why",
            "nobody reads it",
            "--session",
            "p",
        ],
    );
    assert_eq!(v["status"], "answered");
    assert_eq!(v["answer"], "drop");
    assert_eq!(v["why"], "nobody reads it");
    assert!(v["answeredAt"].is_string());

    // The re-check ran with the answer: the task is ready again, with the ruling noted.
    let t = task(c, db, "a");
    assert_eq!(t["status"], "ready");
    assert!(
        t["note"]
            .as_str()
            .unwrap()
            .contains("ADR (accepted): Drop the legacy table? -> drop | why: nobody reads it")
    );
    assert!(decisions(c, db, "open").is_empty());
    assert_eq!(decisions(c, db, "answered").len(), 1);
    let msgs = inbox(c, db, "w");
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(
        msgs[0]["body"]
            .as_str()
            .unwrap()
            .contains(&format!("Decision {id} on task a was answered")),
    );

    let (code, _, err) = thrust(
        c,
        db,
        &["decision", "answer", &id, "keep", "--session", "p"],
    );
    assert_eq!(code, 1);
    assert!(err.contains("already answered"), "{err}");
}

#[test]
fn raise_checks_its_input_and_the_callers_task() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    let b = id_of(c, db, "b");
    claim(c, db, &a, "w");
    let base = |task: &str, session: &str, extra: &[&str]| {
        let mut v: Vec<String> = [
            "decision",
            "raise",
            "--task",
            task,
            "--question",
            "Q?",
            "--option",
            "x",
            "--session",
            session,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        v.extend(extra.iter().map(|s| s.to_string()));
        v
    };
    let run = |v: Vec<String>| {
        let a: Vec<&str> = v.iter().map(String::as_str).collect();
        thrust(c, db, &a)
    };
    // A worker raises only on its own task.
    let (code, _, err) = run(base(&b, "w", &[]));
    assert_eq!(code, 1);
    assert!(err.contains("FORBIDDEN"), "{err}");
    let (code, _, err) = run(base(&a, "w", &["--default", "y"]));
    assert_eq!(code, 1);
    assert!(err.contains("not one of the options"), "{err}");
    let (code, _, err) = run(base(&a, "w", &["--reversible", "maybe"]));
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = thrust(
        c,
        db,
        &[
            "decision",
            "raise",
            "--task",
            &a,
            "--question",
            "Q?",
            "--session",
            "w",
        ],
    );
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = thrust(c, db, &["decision", "ls", "--status", "closed"]);
    assert_eq!(code, 2, "{err}");
}
