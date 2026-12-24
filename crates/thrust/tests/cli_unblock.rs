//! `task block --until` and its release by `board show`, through the binary.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::{OpenMode, Store};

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

/// A repo with a running board (tasks a, b, c) created by session `p`.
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

/// A field of task `key` from `board show --json`.
fn field(cwd: &Path, db: &Path, key: &str, name: &str) -> String {
    let v: Value = serde_json::from_str(&ok(cwd, db, &["board", "show", "--json"])).unwrap();
    let tasks = v["tasks"].as_array().unwrap();
    let t = tasks.iter().find(|t| t["key"] == key).unwrap();
    t[name].as_str().unwrap().to_owned()
}

fn block_task(cwd: &Path, db: &Path, id: &str, reason: &str, until: &str) -> String {
    ok(cwd, db, &["task", "block", id, reason, "--until", until])
}

/// The untrusted block of a text output.
fn block(text: &str) -> &str {
    let start = text.find("<untrusted-board-content>").unwrap();
    let end = text.find("</untrusted-board-content>").unwrap();
    &text[start..end]
}

/// `(task_id, data)` of every `task.unblocked` event.
fn unblocked_events(db: &Path) -> Vec<(String, Value)> {
    let store = Store::open(db, OpenMode::ReadOnly).unwrap();
    store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT task_id, data_json FROM events \
                 WHERE type = 'task.unblocked' ORDER BY seq",
            )?;
            let rows = st.query_map([], |r| {
                let d: String = r.get(1)?;
                Ok((r.get(0)?, serde_json::from_str(&d).unwrap()))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

#[test]
fn missing_program_stays_blocked_and_a_satisfied_file_is_released_by_board_show() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = field(c, db, "a", "id");
    let b = field(c, db, "b", "id");
    let cc = field(c, db, "c", "id");
    let missing = "needs:thrust-no-such-program-4f1c8a";
    let out = block_task(c, db, &a, "no tool", missing);
    assert!(out.starts_with(&format!("{a}  blocked")), "{out}");
    block_task(c, db, &b, "waiting", "file:./flags\\ready.txt");
    block_task(c, db, &cc, "odd", "file:x<y");

    let text = ok(c, db, &["board", "show"]);
    let inside = block(&text);
    assert!(
        inside.contains(&format!("{a}: Do a | blocked (until {missing})")),
        "{text}"
    );
    // Stored normalized, and the `<` of agent-written text escaped.
    assert!(
        inside.contains("blocked (until file:flags/ready.txt)"),
        "{text}"
    );
    assert!(inside.contains("blocked (until file:x&lt;y)"), "{text}");
    assert!(!text.contains("x<y"), "{text}");
    // Outside the block the condition never appears.
    let outside = text.replace(inside, "");
    assert!(!outside.contains("until"), "{text}");
    assert_eq!(field(c, db, "b", "status"), "blocked");
    assert!(unblocked_events(db).is_empty());

    std::fs::create_dir_all(c.join("flags")).unwrap();
    std::fs::write(c.join("flags/ready.txt"), "").unwrap();
    let text = ok(c, db, &["board", "show"]);
    assert!(!text.contains("until file:flags"), "{text}");
    assert!(text.contains(&format!("{b}  ready")), "{text}");
    assert_eq!(field(c, db, "a", "status"), "blocked");
    assert_eq!(field(c, db, "c", "status"), "blocked");
    let want = json!({ "until": "file:flags/ready.txt" });
    assert_eq!(unblocked_events(db), vec![(b.clone(), want)]);

    // Retry clears the condition: it no longer shows.
    ok(c, db, &["task", "retry", &a]);
    let text = ok(c, db, &["board", "show"]);
    assert!(!text.contains(missing), "{text}");
}

#[test]
fn a_bad_condition_is_refused_and_the_task_is_left_alone() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = field(c, db, "a", "id");
    for bad in ["needs:a/b", "file:../x", "run:whoami", ""] {
        let (code, out, err) = thrust(c, db, &["task", "block", &a, "why", "--until", bad]);
        assert_ne!(code, 0, "{bad:?}: {out}");
        assert!(!err.is_empty(), "{bad:?}");
    }
    let (code, _, err) = thrust(c, db, &["task", "block", &a, "why", "--until"]);
    assert_eq!(code, 2, "{err}");
    assert_eq!(field(c, db, "a", "status"), "ready");
}

#[test]
fn a_workers_wait_for_a_file_already_on_the_target_is_released() {
    let (d, db) = board();
    let (c, db) = (d.path(), db.as_path());
    let a = field(c, db, "a", "id");
    ok(c, db, &["task", "claim", &a, "--session", "w"]);
    // The worker's branch may be older than the target that has the file.
    let done = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["task", "block", &a, "needs the plan"])
        .args(["--until", "file:plan.json", "--session", "w"])
        .current_dir(c)
        .env("THRUST_BOARD_DB", db)
        .env("THRUST_HEADLESS", "1")
        .status()
        .unwrap();
    assert!(done.success());
    ok(c, db, &["board", "show"]);
    assert_eq!(field(c, db, "a", "status"), "ready");
}
