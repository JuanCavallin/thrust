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
    assert_eq!(a["acceptance"], "w");
    assert!(a["estimate"]["mode"].as_f64().unwrap() > 0.0);
    assert!(a["estimate"]["tokens"].as_f64().unwrap() > 0.0);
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

use thrust_store::rusqlite::{Connection, params};

/// Seeds a run with one session for `task` (an id) and the given steps `(tool, summary, result)`.
fn seed_session(db: &Path, task: &str, steps: &[(&str, &str, Option<&str>)]) {
    let c = Connection::open(db).unwrap();
    let board: String = c
        .query_row("SELECT board_id FROM tasks WHERE id = ?1", [task], |r| {
            r.get(0)
        })
        .unwrap();
    c.execute(
        "INSERT INTO runs (id, board_id, pid, started_at, workers)
         VALUES ('r1', ?1, 1, '2026-01-01T00:00:00Z', 1)",
        [board],
    )
    .unwrap();
    c.execute(
        "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, tokens_in,
           tokens_out, cost_usd, last_text)
         VALUES ('s1', 'r1', ?1, 'wt', '2026-01-01T00:00:00Z', 1200, 300, 0.25, 'Fixing the test')",
        [task],
    )
    .unwrap();
    for (i, (tool, summary, result)) in steps.iter().enumerate() {
        c.execute(
            "INSERT INTO run_steps (session_id, at, tool, summary, result)
             VALUES ('s1', ?1, ?2, ?3, ?4)",
            params![format!("2026-01-01T00:00:0{i}Z"), tool, summary, result],
        )
        .unwrap();
    }
}

fn task_id(snap: &Value, key: &str) -> String {
    row(snap, key)["id"].as_str().unwrap().to_owned()
}

#[test]
fn snapshot_rows_gain_run_and_attempt_and_the_old_fields_stay() {
    let (d, db, _) = board();
    let (c, db) = (d.path(), db.as_path());
    let before = snapshot(c, db, "p");
    let a = row(&before, "a");
    assert_eq!(a["run"], Value::Null);
    assert_eq!(a["attempt"], 0);
    assert_eq!(before["ui"]["fix_limit"], 2);
    assert_eq!(before["ui"]["target"], Value::Null);
    for k in [
        "id", "owner", "label", "agent", "headless", "note", "reason", "evidence", "until",
        "start", "updated", "rev", "merge", "gate", "fix", "branch", "scope",
    ] {
        assert!(a.get(k).is_some(), "row lost {k}");
    }

    let id = task_id(&before, "a");
    seed_session(
        db,
        &id,
        &[
            ("Read", "src/a.ts", Some("ok")),
            ("Bash", "cargo test", Some("23/24 passed")),
        ],
    );
    let after = snapshot(c, db, "p");
    assert_eq!(
        row(&after, "a")["run"],
        json!({"session": "s1", "started": "2026-01-01T00:00:00Z", "ended": null,
               "tokens_in": 1200, "tokens_out": 300, "cost": 0.25, "text": "Fixing the test",
               "step": {"at": "2026-01-01T00:00:01Z", "tool": "Bash", "summary": "cargo test",
                        "result": "23/24 passed"}})
    );
    // Every other field is what it was.
    let (mut x, mut y) = (row(&before, "a"), row(&after, "a"));
    for v in [&mut x, &mut y] {
        v.as_object_mut().unwrap().remove("run");
    }
    assert_eq!(x, y);
    assert_eq!(row(&after, "b")["run"], Value::Null);
}

#[test]
fn activity_lists_steps_oldest_first_and_reads_only() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let id = task_id(&snapshot(c, db, "p"), "a");
    let args = ["ui", "activity", "--board", &bid, "--task", &id];
    let empty: Value = serde_json::from_str(&ok(c, db, &args)).unwrap();
    assert_eq!(empty, json!({"v": 1, "task": id, "run": null, "steps": []}));

    let many: Vec<(&str, String, Option<&str>)> = (0..45)
        .map(|i| ("Read", format!("f{i:02}"), None))
        .collect();
    let steps: Vec<(&str, &str, Option<&str>)> =
        many.iter().map(|(t, s, r)| (*t, s.as_str(), *r)).collect();
    seed_session(db, &id, &steps);
    let v: Value = serde_json::from_str(&ok(c, db, &args)).unwrap();
    let got = v["steps"].as_array().unwrap();
    assert_eq!(got.len(), 40);
    assert_eq!(got[0]["summary"], "f05");
    assert_eq!(got[39]["summary"], "f44");
    assert_eq!(v["run"]["tokens_out"], 300);
    assert_eq!(v["run"]["step"]["summary"], "f44");

    // By key too; another board's or an unknown task is refused.
    let by_key: Value = serde_json::from_str(&ok(
        c,
        db,
        &["ui", "activity", "--board", &bid, "--task", "a"],
    ))
    .unwrap();
    assert_eq!(by_key["steps"].as_array().unwrap().len(), 40);
    assert!(
        refused(c, db, &["ui", "activity", "--board", &bid, "--task", "zzz"]).contains("No such")
    );

    let none = d.path().join("none.sqlite");
    refused(c, &none, &args);
    assert!(!none.exists(), "activity created the DB");
}

/// A worktree-mode board on main with task `a` started by session `w`; returns its worktree.
fn wt_board() -> (tempfile::TempDir, PathBuf, String, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(d.path().join("base.txt"), "one\ntwo\n").unwrap();
    git(d.path(), &["add", "."]);
    git(d.path(), &["commit", "-q", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let plan = json!({"request": "demo", "tasks": [plan_task("a", &[]), plan_task("b", &["a"])]});
    std::fs::write(d.path().join("plan.json"), plan.to_string()).unwrap();
    ok(
        d.path(),
        &db,
        &[
            "board",
            "create",
            "plan.json",
            "--session",
            "p",
            "--mode",
            "worktree",
            "--target",
            "main",
        ],
    );
    ok(d.path(), &db, &["board", "start", "--session", "p"]);
    let snap = snapshot(d.path(), &db, "p");
    let id = snap["board"].as_str().unwrap().to_owned();
    let a = task_id(&snap, "a");
    ok(d.path(), &db, &["task", "start", &a, "--session", "w"]);
    let short = thrust_board::service::merge::board_short(&id);
    let wt = d
        .path()
        .join(".thrust")
        .join("worktrees")
        .join(format!("{short}-a"));
    assert!(wt.is_dir(), "{wt:?}");
    (d, db, id, wt)
}

#[test]
fn changes_counts_committed_uncommitted_and_binary_files() {
    let (d, db, bid, wt) = wt_board();
    let (c, db) = (d.path(), db.as_path());
    let a = task_id(&snapshot(c, db, "p"), "a");
    let args = ["ui", "changes", "--board", &bid, "--task", &a];

    let v: Value = serde_json::from_str(&ok(c, db, &args)).unwrap();
    assert_eq!(v["files"], json!([]));
    assert!(v["note"].is_string(), "{v}");

    std::fs::write(wt.join("new.txt"), "x\ny\nz\n").unwrap();
    git(&wt, &["add", "new.txt"]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    std::fs::write(wt.join("base.txt"), "one\nTWO\nthree\n").unwrap(); // uncommitted
    std::fs::write(wt.join("img.bin"), [0u8, 159, 146, 150, 0]).unwrap();
    git(&wt, &["add", "img.bin"]);
    let v: Value = serde_json::from_str(&ok(c, db, &args)).unwrap();
    assert_eq!(v["v"], 1);
    assert_eq!(v["task"], a);
    assert_eq!(v["base"].as_str().unwrap().len(), 40, "{v}");
    assert_eq!(v["note"], Value::Null);
    let mut files: Vec<Value> = v["files"].as_array().unwrap().clone();
    files.sort_by_key(|f| f["path"].as_str().unwrap().to_owned());
    assert_eq!(
        files,
        [
            json!({"path": "base.txt", "added": 2, "removed": 1}),
            json!({"path": "img.bin", "added": null, "removed": null}),
            json!({"path": "new.txt", "added": 3, "removed": 0}),
        ]
    );
}

#[test]
fn changes_on_a_shared_board_or_a_missing_worktree_is_empty_with_a_note() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = task_id(&snapshot(c, db, "p"), "a");
    let v: Value = serde_json::from_str(&ok(
        c,
        db,
        &["ui", "changes", "--board", &bid, "--task", &a],
    ))
    .unwrap();
    assert_eq!(
        (v["files"].clone(), v["base"].clone()),
        (json!([]), Value::Null)
    );
    assert!(v["note"].as_str().unwrap().contains("Shared"), "{v}");

    let (d, db, bid, wt) = wt_board();
    let (c, db) = (d.path(), db.as_path());
    let b = task_id(&snapshot(c, db, "p"), "b");
    let v: Value = serde_json::from_str(&ok(
        c,
        db,
        &["ui", "changes", "--board", &bid, "--task", &b],
    ))
    .unwrap();
    assert_eq!(v["files"], json!([]));
    assert!(v["note"].as_str().unwrap().contains("No worktree"), "{v}");
    assert!(wt.is_dir());
}

#[test]
fn set_is_the_planners_and_round_trips_approval_and_fix_limit() {
    let (d, db, bid, _wt) = wt_board();
    let (c, db) = (d.path(), db.as_path());
    let set = |session: &str, extra: &[&str]| {
        let mut a = vec!["ui", "set", "--board", &bid, "--session", session];
        a.extend_from_slice(extra);
        thrust(c, db, &a)
    };
    assert_ne!(
        set("w", &["--approval", "manual"]).0,
        0,
        "a worker may not set"
    );
    assert_eq!(snapshot(c, db, "p")["ui"]["approval"], "auto");
    assert_eq!(snapshot(c, db, "p")["ui"]["target"], "main");

    assert_eq!(set("p", &["--approval", "manual", "--fix-limit", "3"]).0, 0);
    let ui = snapshot(c, db, "p")["ui"].clone();
    assert_eq!(
        (ui["approval"].clone(), ui["fix_limit"].clone()),
        (json!("manual"), json!(3))
    );
    assert_eq!(set("p", &["--fix-limit", "0"]).0, 0);
    assert_eq!(snapshot(c, db, "p")["ui"]["fix_limit"], 0);

    assert!(set("p", &["--fix-limit", "4"]).2.contains("0 to 3"));
    assert!(set("p", &["--fix-limit", "x"]).2.contains("0 to 3"));
    assert_ne!(set("p", &["--approval", "sometimes"]).0, 0);
    assert_ne!(set("p", &[]).0, 0, "nothing to set");
    assert_eq!(snapshot(c, db, "p")["ui"]["fix_limit"], 0);

    // Approval is a worktree-board setting.
    let (d2, db2, bid2) = board();
    let (code, _, err) = thrust(
        d2.path(),
        &db2,
        &[
            "ui",
            "set",
            "--board",
            &bid2,
            "--session",
            "p",
            "--approval",
            "manual",
        ],
    );
    assert_ne!(code, 0);
    assert!(err.contains("worktree"), "{err}");
}

#[test]
fn stop_needs_a_chain_and_the_revision_the_person_saw() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    ok(c, db, &["task", "claim", "--session", "w"]); // w is a worker
    let a = task_id(&snapshot(c, db, "p"), "a");
    let rev = |snap: &Value, key: &str| row(snap, key)["rev"].as_str().unwrap().to_owned();
    let stop = |session: &str, key: &str, rev: &str| {
        thrust(
            c,
            db,
            &[
                "ui",
                "stop",
                "--board",
                &bid,
                "--session",
                session,
                "--key",
                key,
                "--rev",
                rev,
            ],
        )
    };
    let snap = snapshot(c, db, "p");
    assert!(
        stop("p", &a, &rev(&snap, "a"))
            .2
            .contains("No active fix chain")
    );
    assert!(stop("p", &a, "0:stale").2.contains("Board changed"));

    // A pending fix task in a's chain: stopping cancels it (only for the planner).
    ok(
        c,
        db,
        &[
            "task",
            "add",
            "--session",
            "p",
            "--key",
            "a-fix-1",
            "--title",
            "Fix a",
            "--acceptance",
            "w",
            "--scope",
            "src/a.ts",
        ],
    );
    let snap = snapshot(c, db, "p");
    assert_eq!(row(&snap, "a")["attempt"], 1);
    assert_eq!(row(&snap, "a-fix-1")["attempt"], 1);
    assert_ne!(stop("w", &a, &rev(&snap, "a")).0, 0);
    let (code, _, err) = stop("p", &a, &rev(&snap, "a"));
    assert_eq!(code, 0, "{err}");
    let snap = snapshot(c, db, "p");
    let fix = task_id(&snap, "a-fix-1");
    let status = ok(c, db, &["board", "show", "--session", "p", "--board", &bid]);
    assert!(status.contains("cancelled"), "{status} {fix}");
    assert!(
        stop("p", &a, &rev(&snap, "a"))
            .2
            .contains("No active fix chain")
    );
}

#[test]
fn session_needs_a_headless_run_with_its_worktree_and_never_creates_the_db() {
    let (d, db, bid) = board();
    let (c, db) = (d.path(), db.as_path());
    let id = task_id(&snapshot(c, db, "p"), "a");
    let args = ["ui", "session", "--board", &bid, "--task", &id];
    assert!(refused(c, db, &args).contains("no headless session"));

    // The run's worktree (`wt`, relative to the repo) is not on disk.
    seed_session(db, &id, &[]);
    assert!(refused(c, db, &args).contains("worktree is gone"));

    // With the worktree back, a missing Claude binary is reported; no window is opened.
    std::fs::create_dir(c.join("wt")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(c)
        .env("THRUST_BOARD_DB", db)
        .env("THRUST_CLAUDE_BIN", "thrust-no-such-claude-xyz")
        .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("thrust-no-such-claude-xyz not found"));

    let none = d.path().join("none.sqlite");
    refused(c, &none, &args);
    assert!(!none.exists(), "session created the DB");
}
