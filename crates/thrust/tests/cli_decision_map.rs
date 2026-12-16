//! `decision raise` with the architecture map and the board's estimates, and `decision answer`
//! validating the choice (spec 2026-12-15 planner, section 5): a touch on a contract file of the
//! cached map weighs 3 (one-way), the blocked share is the raised task's criticality, and an
//! answer outside the options needs `other: <choice>`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::rusqlite::Connection;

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
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn ok_json(cwd: &Path, db: &Path, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = thrust(cwd, db, &a);
    assert_eq!(code, 0, "thrust {a:?}: {err}");
    serde_json::from_str(&out).unwrap()
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A repo whose one commit holds `src/types.ts` (a contract by name for the map, an internal
/// file by path shape) and a running board of `tasks` created by planner session `p`.
fn board(tasks: &[Value]) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    git(r, &["init", "-q", "-b", "main"]);
    write(r, "src/types.ts", "export type Id = string;\n");
    write(r, "src/a.ts", "export const a = 1;\n");
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "init"]);
    let db = r.join("board.sqlite");
    let plan = json!({"request": "demo", "tasks": tasks});
    std::fs::write(r.join("plan.json"), plan.to_string()).unwrap();
    ok_json(r, &db, &["board", "create", "plan.json", "--session", "p"]);
    ok_json(r, &db, &["board", "start", "--session", "p"]);
    (d, db)
}

fn plan_task(key: &str, estimate: Option<Value>) -> Value {
    let mut t = json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
                       "writeScope": [format!("src/{key}.ts")], "dependsOnKeys": [],
                       "workflowId": "default"});
    if let Some(e) = estimate {
        t["estimate"] = e;
    }
    t
}

fn task(cwd: &Path, db: &Path, key: &str) -> Value {
    ok_json(cwd, db, &["board", "show"])["tasks"]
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
    ok_json(cwd, db, &["task", "claim", id, "--session", session]);
}

fn cache_rows(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM arch_cache", [], |r| r.get(0))
        .unwrap()
}

/// `decision raise` on `task_id` touching `touch`, two options and no default, as `session`.
fn raise(cwd: &Path, db: &Path, task_id: &str, touch: &str, session: &str) -> Value {
    ok_json(
        cwd,
        db,
        &[
            "decision",
            "raise",
            "--task",
            task_id,
            "--question",
            "Rename the id type?",
            "--option",
            "rename",
            "--option",
            "keep",
            "--touch",
            touch,
            "--session",
            session,
        ],
    )
}

#[test]
fn a_contract_file_of_the_cached_map_flags_where_the_same_path_without_it_defaults() {
    let (d, db) = board(&[plan_task("a", None), plan_task("b", None)]);
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    let b = id_of(c, db, "b");
    claim(c, db, &a, "w");
    claim(c, db, &b, "w2");

    // No map cached: the path shape is internal, so the worker proceeds, and raise built none.
    let r = raise(c, db, &a, "src/types.ts", "w");
    assert_eq!(r["outcome"], "default", "{r}");
    assert_eq!(r["classified"]["touch"], "internal");
    assert_eq!(cache_rows(db), 0, "decision raise never builds a map");

    let map = ok_json(c, db, &["map", "arch"]);
    assert_eq!(map["contracts"], json!(["src/types.ts"]), "{map}");
    assert_eq!(cache_rows(db), 1);

    // A dirty tree has no cached map either: still the path shape.
    write(c, "src/a.ts", "export const a = 2;\n");
    let r = raise(c, db, &b, "src/types.ts", "w2");
    assert_eq!(r["outcome"], "default", "{r}");
    assert_eq!(cache_rows(db), 1, "nor does a dirty tree make it build one");
    git(c, &["checkout", "--", "src/a.ts"]);

    // With the map: a contract touch, one-way, flagged and the task waits.
    let r = raise(c, db, &a, "./src\\types.ts", "w");
    assert_eq!(r["outcome"], "flagged", "{r}");
    assert_eq!(r["classified"]["touch"], "contract");
    assert_eq!(r["classified"]["verdict"], "flag");
    assert_eq!(r["blocked"], true);
    let id = r["decision"]["id"].as_str().unwrap();
    let t = task(c, db, "a");
    assert_eq!(t["status"], "blocked");
    assert!(
        t["reason"].as_str().unwrap().contains(id),
        "{}",
        t["reason"]
    );
}

#[test]
fn an_unlisted_answer_is_refused_unless_marked_other() {
    let (d, db) = board(&[plan_task("a", None)]);
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    // A planner's weight-2 two-way choice with no default scores 1.0: asked and stored.
    let r = raise(c, db, &a, "Cargo.toml", "q");
    assert_eq!(r["outcome"], "flagged", "{r}");
    let id = r["decision"]["id"].as_str().unwrap().to_owned();

    let (code, _, err) = thrust(
        c,
        db,
        &["decision", "answer", &id, "vendor", "it", "--session", "p"],
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("not one of decision"), "{err}");
    assert!(err.contains("other: <choice>"), "{err}");
    let open = ok_json(c, db, &["decision", "ls", "--status", "open"]);
    assert_eq!(open.as_array().unwrap().len(), 1, "nothing was recorded");

    let v = ok_json(
        c,
        db,
        &[
            "decision",
            "answer",
            &id,
            "other:",
            "vendor",
            "it",
            "--session",
            "p",
        ],
    );
    assert_eq!(v["status"], "answered");
    assert_eq!(v["answer"], "other: vendor it");
    let note = task(c, db, "a")["note"].as_str().unwrap().to_owned();
    assert!(
        note.contains("ADR (accepted): Rename the id type? -> other: vendor it"),
        "{note}"
    );
}

#[test]
fn a_listed_answer_keeps_its_listed_spelling() {
    let (d, db) = board(&[plan_task("a", None)]);
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    let r = raise(c, db, &a, "Cargo.toml", "q");
    let id = r["decision"]["id"].as_str().unwrap().to_owned();
    let v = ok_json(
        c,
        db,
        &["decision", "answer", &id, "KEEP", "--session", "p"],
    );
    assert_eq!(v["answer"], "keep");
}

#[test]
fn a_critical_task_lowers_the_planner_score_when_the_board_has_estimates() {
    let long = json!({"low": 100, "mode": 110, "high": 120});
    let short = json!({"low": 1, "mode": 2, "high": 3});
    let (d, db) = board(&[plan_task("a", Some(long)), plan_task("b", Some(short))]);
    let (c, db) = (d.path(), db.as_path());
    let a = id_of(c, db, "a");
    let b = id_of(c, db, "b");

    // `a` lies on the longest chain in every run: share 1.0, score 1.0 / 1.5, the default stands.
    let r = raise(c, db, &a, "Cargo.toml", "q");
    assert_eq!(r["outcome"], "default", "{r}");
    let reason = r["classified"]["reason"].as_str().unwrap();
    assert!(reason.contains("blocked share 1.00"), "{reason}");

    // `b` never does: share 0, score 2.0, the planner asks.
    let r = raise(c, db, &b, "Cargo.toml", "q");
    assert_eq!(r["outcome"], "flagged", "{r}");
    assert_eq!(r["classified"]["verdict"], "ask");
    let reason = r["classified"]["reason"].as_str().unwrap();
    assert!(reason.contains("blocked share 0.00"), "{reason}");
}
