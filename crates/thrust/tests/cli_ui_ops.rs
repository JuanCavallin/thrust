//! `thrust ui resolve` (a resolved problem leaves the inbox) and `thrust ui set --workers` (the
//! live worker cap of a running board), through the binary.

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

fn plan_task(key: &str) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
           "writeScope": [format!("src/{key}.ts")], "dependsOnKeys": [],
           "workflowId": "default"})
}

/// A repo with a running board (a and b) created by planner session `p`.
fn board() -> (tempfile::TempDir, PathBuf, String) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let plan = json!({"request": "demo", "tasks": [plan_task("a"), plan_task("b")]});
    std::fs::write(d.path().join("plan.json"), plan.to_string()).unwrap();
    ok(
        d.path(),
        &db,
        &["board", "create", "plan.json", "--session", "p"],
    );
    ok(d.path(), &db, &["board", "start", "--session", "p"]);
    let id = snapshot(d.path(), &db)["board"]
        .as_str()
        .unwrap()
        .to_owned();
    (d, db, id)
}

fn snapshot(cwd: &Path, db: &Path) -> Value {
    serde_json::from_str(&ok(cwd, db, &["ui", "snapshot", "--session", "p"])).unwrap()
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

fn resolve(c: &Path, db: &Path, bid: &str, session: &str, key: &str, rev: Option<&str>) -> i32 {
    let mut a = vec![
        "ui",
        "resolve",
        "--board",
        bid,
        "--session",
        session,
        "--key",
        key,
    ];
    if let Some(r) = rev {
        a.extend_from_slice(&["--rev", r]);
    }
    thrust(c, db, &a).0
}

#[test]
fn resolve_hides_a_task_problem_until_the_task_changes() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = row(&snapshot(c, db), "a")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = row(&snapshot(c, db), "b")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(c, db, &["task", "claim", &b, "--session", "w"]);
    ok(
        c,
        db,
        &["task", "block", &a, "done by hand", "--session", "p"],
    );
    let seen = row(&snapshot(c, db), "a")["rev"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(snapshot(c, db)["ui"]["resolved"], json!([]));

    // Only the planner resolves, and only at the revision the person saw.
    assert_ne!(resolve(c, db, &bid, "w", &a, Some(&seen)), 0);
    assert_ne!(resolve(c, db, &bid, "p", &a, Some("0:stale")), 0);
    assert_ne!(resolve(c, db, &bid, "p", &a, None), 0);
    assert_eq!(resolve(c, db, &bid, "p", &a, Some(&seen)), 0);
    assert_eq!(snapshot(c, db)["ui"]["resolved"], json!([a]));
    // The task itself is untouched: still blocked.
    assert!(seen.contains(":blocked:"));
    assert_eq!(row(&snapshot(c, db), "a")["rev"], json!(seen));

    // Anything new on the task brings the problem back.
    ok(c, db, &["task", "retry", &a, "--session", "p"]);
    ok(
        c,
        db,
        &["task", "block", &a, "blocked again", "--session", "p"],
    );
    assert_eq!(snapshot(c, db)["ui"]["resolved"], json!([]));
}

#[test]
fn resolve_closes_a_question_and_dismisses_a_proposal() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    ok(c, db, &["task", "claim", "--session", "w"]);
    ok(
        c,
        db,
        &[
            "ui",
            "ask",
            "--board",
            &bid,
            "--session",
            "w",
            "--body",
            "Is the flaky test fixed?",
        ],
    );
    let qid = snapshot(c, db)["ui"]["questions"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(resolve(c, db, &bid, "p", &qid, None), 0);
    assert_eq!(snapshot(c, db)["ui"]["questions"], json!([]));
    // A question closed without a reply sends the asker nothing.
    let inbox = ok(c, db, &["msg", "inbox", "--session", "w"]);
    assert!(!inbox.contains("Reply to"), "{inbox}");
    assert_ne!(resolve(c, db, &bid, "p", &qid, None), 0, "already closed");

    ok(
        c,
        db,
        &[
            "task",
            "propose",
            "--title",
            "Extra docs",
            "--acceptance",
            "docs",
            "--scope",
            "docs/x.md",
            "--reason",
            "found it",
            "--session",
            "w",
        ],
    );
    let pid = snapshot(c, db)["ui"]["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(resolve(c, db, &bid, "p", &pid, None), 0);
    let ui = snapshot(c, db)["ui"].clone();
    assert_eq!(ui["proposals"], json!([]), "{ui}");
    let all = ok(
        c,
        db,
        &[
            "task",
            "proposals",
            "--status",
            "dismissed",
            "--session",
            "p",
            "--json",
        ],
    );
    assert!(all.contains("Resolved"), "{all}");
}

#[test]
fn set_workers_round_trips_and_clears() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let set = |session: &str, w: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "set",
                "--board",
                &bid,
                "--session",
                session,
                "--workers",
                w,
            ],
        )
    };
    assert_eq!(snapshot(c, db)["ui"]["workers"], Value::Null);
    ok(c, db, &["task", "claim", "--session", "w"]);
    assert_ne!(set("w", "6").0, 0, "a worker may not set the cap");
    assert_eq!(set("p", "6").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["workers"], "6");
    assert_eq!(set("p", "auto:3").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["workers"], "auto:3");
    assert!(set("p", "0").2.contains("--workers"));
    assert!(set("p", "lots").2.contains("--workers"));
    assert_eq!(snapshot(c, db)["ui"]["workers"], "auto:3");
    assert_eq!(set("p", "run").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["workers"], Value::Null);
}

#[test]
fn set_session_mem_round_trips_and_learns_again() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let set = |v: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "set",
                "--board",
                &bid,
                "--session",
                "p",
                "--session-mem",
                v,
            ],
        )
    };
    assert_eq!(snapshot(c, db)["ui"]["session_mem"], Value::Null);
    assert_eq!(set("1G").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["session_mem"], json!(1u64 << 30));
    assert!(set("lots").2.contains("--session-mem"));
    assert_eq!(set("learn").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["session_mem"], Value::Null);
}

#[test]
fn set_autonomy_round_trips_and_defaults_to_manual() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let set = |v: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "set",
                "--board",
                &bid,
                "--session",
                "p",
                "--autonomy",
                v,
            ],
        )
    };
    assert_eq!(snapshot(c, db)["ui"]["autonomy"], "manual");
    assert_eq!(set("bounded").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["autonomy"], "bounded");
    assert!(set("auto").2.contains("--autonomy"));
    assert_eq!(snapshot(c, db)["ui"]["autonomy"], "bounded");
    assert_eq!(set("manual").0, 0);
    assert_eq!(snapshot(c, db)["ui"]["autonomy"], "manual");
}
