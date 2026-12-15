//! `thrust ui`: the Claude Code pane's snapshot and decision actions, through the binary.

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

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_ASCII")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn ok(cwd: &Path, db: &Path, args: &[&str]) -> String {
    let (code, out, err) = thrust(cwd, db, args);
    assert_eq!(code, 0, "thrust {args:?}: {err}");
    out
}

/// Runs a command that must be refused, and returns its stderr.
fn refused(cwd: &Path, db: &Path, args: &[&str]) -> String {
    let (code, out, err) = thrust(cwd, db, args);
    assert_ne!(code, 0, "thrust {args:?} succeeded: {out}");
    err
}

fn plan_task(key: &str, deps: &[&str]) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
           "writeScope": [format!("src/{key}.ts")], "dependsOnKeys": deps,
           "workflowId": "default"})
}

/// A repo with a running board (a, then b after a) created by planner session `p`.
fn board() -> (tempfile::TempDir, PathBuf, String) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let plan = json!({"request": "demo", "tasks": [plan_task("a", &[]), plan_task("b", &["a"])]});
    std::fs::write(d.path().join("plan.json"), plan.to_string()).unwrap();
    ok(
        d.path(),
        &db,
        &["board", "create", "plan.json", "--session", "p"],
    );
    ok(d.path(), &db, &["board", "start", "--session", "p"]);
    let snap = snapshot(d.path(), &db, "p");
    let id = snap["board"].as_str().unwrap().to_owned();
    (d, db, id)
}

fn snapshot(cwd: &Path, db: &Path, session: &str) -> Value {
    serde_json::from_str(&ok(cwd, db, &["ui", "snapshot", "--session", session])).unwrap()
}

/// The snapshot row of task `key`.
fn row(snap: &Value, key: &str) -> Value {
    let id = snap["layers"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|l| l.as_array().unwrap())
        .find(|t| t["key"] == key)
        .unwrap()["id"]
        .clone();
    snap["ui"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
        .clone()
}

#[test]
fn snapshot_without_a_db_is_empty_and_creates_nothing() {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    let db = d.path().join("none.sqlite");
    let out = ok(d.path(), &db, &["ui", "snapshot", "--session", "s"]);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"v":1,"board":null})
    );
    assert!(!db.exists(), "a snapshot created the DB");
}

#[test]
fn snapshot_extends_map_v1_with_rows_role_and_board_counts() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    ok(c, db, &["task", "claim", "--session", "w", "--agent", "w2"]);

    let snap = snapshot(c, db, "p");
    // Everything a map v1 reader expects is still there.
    assert_eq!(snap["v"], 1);
    assert_eq!(snap["counts"]["total"], 2);
    assert_eq!(snap["critical"], json!(["a", "b"]));
    let ui = &snap["ui"];
    assert_eq!(ui["version"], 1);
    assert_eq!(ui["role"], "planner");
    assert_eq!(ui["state"], "running");
    assert_eq!(ui["rows"].as_array().unwrap().len(), 2);
    assert_eq!(
        ui["boards"],
        json!([{"id": bid, "title": ui["title"], "state": "running",
                "counts": {"total": 2, "done": 0, "running": 1, "attention": 0}}])
    );
    let a = row(&snap, "a");
    assert_eq!(a["owner"], "w");
    assert_eq!(a["label"], "w2");
    assert_eq!(a["headless"], false);
    assert!(a["start"].is_string(), "{a}");
    assert!(a["rev"].as_str().unwrap().contains(":running:"), "{a}");
    assert_eq!(a["scope"], json!(["src/a.ts"]));
    assert_eq!(snapshot(c, db, "w")["ui"]["role"], "worker");
}

#[test]
fn questions_are_kept_apart_from_the_message_inbox_and_answered_once() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    ok(c, db, &["task", "claim", "--session", "w"]);
    let ask = [
        "ui",
        "ask",
        "--board",
        &bid,
        "--session",
        "w",
        "--body",
        "Keep old tokens?",
    ];
    ok(c, db, &ask);
    ok(c, db, &ask); // the same question again is still one question
    let qs = snapshot(c, db, "p")["ui"]["questions"].clone();
    assert_eq!(qs.as_array().unwrap().len(), 1, "{qs}");
    assert_eq!(qs[0]["from"], "w");
    let qid = qs[0]["id"].as_str().unwrap().to_owned();

    // Agents reading their messages never clear a question waiting for the person.
    ok(c, db, &["msg", "inbox", "--session", "p"]);
    ok(c, db, &["msg", "inbox", "--session", "w"]);
    assert_eq!(
        snapshot(c, db, "p")["ui"]["questions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Only the planner answers; an empty reply is refused.
    let answer = |session: &str, body: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "answer",
                "--board",
                &bid,
                "--session",
                session,
                "--key",
                &qid,
                "--body",
                body,
            ],
        )
    };
    assert_ne!(answer("w", "yes").0, 0);
    assert_ne!(answer("p", "").0, 0);
    assert_eq!(answer("p", "Yes, for one release").0, 0, "planner answer");
    assert!(
        snapshot(c, db, "p")["ui"]["questions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let inbox = ok(c, db, &["msg", "inbox", "--session", "w"]);
    assert!(inbox.contains("Yes, for one release"), "{inbox}");
    // Answering a closed question again is a conflict, not a second message.
    assert!(answer("p", "again").2.contains("Board changed"));
}

#[test]
fn retry_needs_the_revision_the_person_saw() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = row(&snapshot(c, db, "p"), "a")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(
        c,
        db,
        &["task", "block", &a, "waiting on infra", "--session", "p"],
    );
    let seen = row(&snapshot(c, db, "p"), "a")["rev"]
        .as_str()
        .unwrap()
        .to_owned();
    let retry = |session: &str, rev: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "retry",
                "--board",
                &bid,
                "--session",
                session,
                "--key",
                &a,
                "--rev",
                rev,
            ],
        )
    };
    assert!(retry("p", "0:stale").2.contains("Board changed"));
    assert_eq!(retry("p", &seen).0, 0);
    let rev = row(&snapshot(c, db, "p"), "a")["rev"].clone();
    assert!(rev.as_str().unwrap().contains(":ready:"), "{rev}");
    // The same click arriving twice finds a newer revision and does nothing.
    assert!(retry("p", &seen).2.contains("Board changed"));
}

#[test]
fn approve_refuses_a_task_with_no_merge_waiting() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = row(&snapshot(c, db, "p"), "a");
    let err = refused(
        c,
        db,
        &[
            "ui",
            "approve",
            "--board",
            &bid,
            "--session",
            "p",
            "--key",
            a["id"].as_str().unwrap(),
            "--rev",
            a["rev"].as_str().unwrap(),
        ],
    );
    assert!(err.contains("Board changed"), "{err}");
}

#[test]
fn proposals_are_dismissed_with_a_reason_and_only_once() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let p: Value = serde_json::from_str(&ok(
        c,
        db,
        &[
            "task",
            "propose",
            "--title",
            "Add x",
            "--acceptance",
            "ok",
            "--scope",
            "src/x.ts",
            "--reason",
            "found while working",
            "--session",
            "p",
            "--json",
        ],
    ))
    .unwrap();
    let pid = p["id"].as_str().unwrap();
    assert_eq!(
        snapshot(c, db, "p")["ui"]["proposals"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let dismiss = |body: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "dismiss",
                "--board",
                &bid,
                "--session",
                "p",
                "--key",
                pid,
                "--body",
                body,
            ],
        )
    };
    assert_ne!(dismiss("").0, 0, "dismissed without a reason");
    assert_eq!(dismiss("not now").0, 0);
    assert!(
        snapshot(c, db, "p")["ui"]["proposals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(dismiss("not now").2.contains("Board changed"));
}

#[test]
fn actions_refuse_another_board_and_unknown_commands() {
    let (d, db, _) = board();
    let (c, db) = (d.path(), db.as_path());
    let err = refused(
        c,
        db,
        &[
            "ui",
            "ask",
            "--board",
            "b_nope",
            "--session",
            "w",
            "--body",
            "hi",
        ],
    );
    assert!(err.contains("Board changed"), "{err}");
    let bid = snapshot(c, db, "p")["board"].as_str().unwrap().to_owned();
    refused(c, db, &["ui", "explode", "--board", &bid, "--session", "p"]);
    refused(
        c,
        db,
        &["ui", "ask", "--session", "p", "--body", "no board"],
    );
}
