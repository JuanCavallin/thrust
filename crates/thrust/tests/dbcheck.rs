//! `thrust db check` through the binary: a clean board exits 0; a seq gap, a status that disagrees
//! with its last `task.status` event, or a running merge item whose runner is gone exits 1.

use std::path::Path;
use std::process::Command;

use serde_json::Value;
use thrust_store::rusqlite::{Connection, params};

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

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

/// A repo with a started two-task board, and its DB path.
fn board() -> (tempfile::TempDir, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let plan = r#"{"request":"demo","tasks":[
        {"key":"a","title":"Do A","acceptance":"w","writeScope":["src/a.ts"],"dependsOnKeys":[],"workflowId":"default"},
        {"key":"b","title":"Do B","acceptance":"w","writeScope":["src/b.ts"],"dependsOnKeys":["a"],"workflowId":"default"}]}"#;
    std::fs::write(d.path().join("plan.json"), plan).unwrap();
    let (code, _, err) = thrust(d.path(), &db, &["board", "create", "plan.json"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = thrust(d.path(), &db, &["board", "start"]);
    assert_eq!(code, 0, "{err}");
    (d, db)
}

fn check(dir: &Path, db: &Path) -> (i32, Value, String) {
    let (code, out, err) = thrust(dir, db, &["db", "check", "--json"]);
    assert_eq!(out.lines().count(), 1, "--json prints one line: {out}");
    (code, serde_json::from_str(&out).unwrap(), err)
}

fn error_checks(v: &Value) -> Vec<String> {
    v["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["check"].as_str().unwrap().to_owned())
        .collect()
}

fn board_and_task(db: &Path) -> (String, String) {
    let c = Connection::open(db).unwrap();
    c.query_row("SELECT board_id, id FROM tasks WHERE key = 'a'", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .unwrap()
}

fn insert_merge_item(db: &Path, task_id: &str, state: &str, pid: Option<u32>) {
    let c = Connection::open(db).unwrap();
    let board: String = c
        .query_row("SELECT id FROM boards LIMIT 1", [], |r| r.get(0))
        .unwrap();
    c.execute(
        "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
           runner_pid, started_at, updated_at)
         VALUES (?1, ?2, ?3, 1, 'b', 'abc', ?4, ?5, '2026-01-01T00:00:00.000Z',
           '2026-01-01T00:00:00.000Z')",
        params![format!("m_{task_id}"), board, task_id, state, pid],
    )
    .unwrap();
}

/// The pid of a process that has exited.
fn dead_pid() -> u32 {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[test]
fn dbcheck_clean_exit0() {
    let (d, db) = board();
    let (_, task) = board_and_task(&db);
    // A running item whose runner is alive (this test process) is not an error.
    insert_merge_item(&db, &task, "running", Some(std::process::id()));
    let (code, v, err) = check(d.path(), &db);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["schemaVersion"], thrust_store::SCHEMA_VERSION);
    assert_eq!(v["errors"], serde_json::json!([]));

    let (code, out, _) = thrust(d.path(), &db, &["db", "check"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("ok:"), "{out}");
}

#[test]
fn dbcheck_missing_db_exit1_and_not_created() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("none").join("board.sqlite");
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(code, 1);
    assert_eq!(error_checks(&v), ["open"]);
    assert!(!db.exists(), "db check must never create the DB");
}

#[test]
fn dbcheck_seq_gap_exit1() {
    let (d, db) = board();
    let c = Connection::open(&db).unwrap();
    let (board, max): (String, i64) = c
        .query_row(
            "SELECT board_id, MAX(seq) FROM events GROUP BY board_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(max >= 3, "the board has a few events");
    c.execute(
        "DELETE FROM events WHERE board_id = ?1 AND seq = 2",
        [&board],
    )
    .unwrap();
    drop(c);
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["ok"], false);
    assert_eq!(error_checks(&v), ["seq_gap"]);
    assert_eq!(v["errors"][0]["board"], board.as_str());

    let (code, out, _) = thrust(d.path(), &db, &["db", "check"]);
    assert_eq!(code, 1);
    assert!(out.contains("seq_gap"), "{out}");
}

#[test]
fn dbcheck_status_drift_exit1() {
    let (d, db) = board();
    let (_, task) = board_and_task(&db);
    let c = Connection::open(&db).unwrap();
    c.execute("UPDATE tasks SET status = 'done' WHERE id = ?1", [&task])
        .unwrap();
    drop(c);
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(code, 1, "{v}");
    assert_eq!(error_checks(&v), ["status_drift"]);
    assert_eq!(v["errors"][0]["task"], task.as_str());
}

#[test]
fn dbcheck_orphans_exit1() {
    let (d, db) = board();
    let c = Connection::open(&db).unwrap();
    c.execute(
        "INSERT INTO evidence (task_id, kind, ok, data_json, at) VALUES ('t_gone', 'test', 1, '{}', 'x')",
        [],
    )
    .unwrap();
    drop(c);
    insert_merge_item(&db, "t_gone", "queued", None);
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(code, 1, "{v}");
    let mut checks = error_checks(&v);
    checks.sort();
    assert_eq!(checks, ["orphan_evidence", "orphan_merge_item"]);
}

#[test]
fn dbcheck_running_item_dead_pid() {
    let (d, db) = board();
    let (_, task) = board_and_task(&db);
    insert_merge_item(&db, &task, "running", Some(dead_pid()));
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(code, 1, "{v}");
    assert_eq!(error_checks(&v), ["dead_runner"]);
    assert_eq!(v["errors"][0]["item"], format!("m_{task}"));

    // A running item with no pid at all is just as stuck.
    let c = Connection::open(&db).unwrap();
    c.execute("UPDATE merge_items SET runner_pid = NULL", [])
        .unwrap();
    drop(c);
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(
        (code, error_checks(&v)),
        (1, vec!["dead_runner".to_owned()])
    );
}

#[test]
fn dbcheck_usage_error_exit2() {
    let d = tempfile::tempdir().unwrap();
    let (code, _, err) = thrust(d.path(), &d.path().join("x.sqlite"), &["db", "nope"]);
    assert_eq!(code, 2);
    assert!(err.starts_with("unknown command: db nope\n"), "{err}");
}

#[test]
fn dbcheck_newer_schema_reports_it_and_skips_the_rest() {
    let (d, db) = board();
    let c = Connection::open(&db).unwrap();
    c.execute("UPDATE meta SET value = '99' WHERE key = 'version'", [])
        .unwrap();
    // Drift that would be reported on a known schema.
    c.execute("UPDATE tasks SET status = 'done' WHERE key = 'a'", [])
        .unwrap();
    drop(c);
    let (code, v, _) = check(d.path(), &db);
    assert_eq!(code, 1, "{v}");
    assert_eq!(error_checks(&v), ["schema"]);
    assert_eq!(v["schemaVersion"], 99);
}

fn insert_memory(db: &Path, id: &str, status: &str, created_at: &str) {
    let (board, task) = board_and_task(db);
    let c = Connection::open(db).unwrap();
    c.execute(
        "INSERT INTO memory_items (id, repo_root, origin_board_id, origin_task_id, kind, title, \
         body, status, proposed_by, reinforced, created_at, updated_at) \
         VALUES (?1, '/r', ?2, ?3, 'fact', 't', 'b', ?4, 's', 0, ?5, ?5)",
        params![id, board, task, status, created_at],
    )
    .unwrap();
}

#[test]
fn dbcheck_reports_memory_counts_and_old_quarantine_warning() {
    let (d, db) = board();
    let (code, v, err) = check(d.path(), &db);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(
        v["memory"],
        serde_json::json!({"active": 0, "quarantined": 0, "stale": 0, "rejected": 0})
    );
    assert_eq!(v["warnings"], serde_json::json!([]));

    insert_memory(&db, "m_1", "active", "2020-01-01T00:00:00.000Z");
    insert_memory(&db, "m_2", "quarantined", "2020-01-01T00:00:00.000Z");
    insert_memory(&db, "m_3", "quarantined", "2099-01-01T00:00:00.000Z");
    insert_memory(&db, "m_4", "stale", "2020-01-01T00:00:00.000Z");
    insert_memory(&db, "m_5", "rejected", "2020-01-01T00:00:00.000Z");
    let (code, v, err) = check(d.path(), &db);
    assert_eq!(code, 0, "a warning leaves the exit code alone: {v} {err}");
    assert_eq!(
        v["memory"],
        serde_json::json!({"active": 1, "quarantined": 2, "stale": 1, "rejected": 1})
    );
    let warnings = v["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{v}");
    assert_eq!(
        warnings[0]["message"],
        "1 quarantined memory items older than 30 days"
    );

    let (code, out, _) = thrust(d.path(), &db, &["db", "check"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("memory: 1 active, 2 quarantined, 1 stale, 1 rejected"),
        "{out}"
    );
    assert!(
        out.contains("warning [memory_quarantine] 1 quarantined memory items older than 30 days"),
        "{out}"
    );
}
