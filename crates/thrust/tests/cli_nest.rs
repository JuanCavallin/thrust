//! Child boards and sub-plans through the binary (spec 2026-12-15 planner, section 6):
//! `board create --parent` with the tree caps, the real parent and depth in `board show` and
//! `board context`, and `plan subplan` (accept, reject, degrade).
//!
//! Command lines are written as one string split on whitespace; no argument has a space.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::rusqlite;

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

/// A test repo: its directory and its board DB.
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let db = root.join("board.sqlite");
        Repo {
            _dir: dir,
            root,
            db,
        }
    }

    /// Exit code, stdout and stderr of `thrust <line>`.
    fn run(&self, line: &str) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(line.split_whitespace())
            .current_dir(&self.root)
            .env("THRUST_BOARD_DB", &self.db)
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

    fn ok(&self, line: &str) -> String {
        let (code, out, err) = self.run(line);
        assert_eq!(code, 0, "thrust {line}: {out}{err}");
        out
    }

    fn json(&self, line: &str) -> Value {
        serde_json::from_str(&self.ok(&format!("{line} --json"))).unwrap()
    }

    /// Exit code and parsed JSON stdout, whatever the code.
    fn json_any(&self, line: &str) -> (i32, Value) {
        let (code, out, err) = self.run(&format!("{line} --json"));
        let v = serde_json::from_str(&out).unwrap_or_else(|_| panic!("not JSON: {out}{err}"));
        (code, v)
    }

    /// The stderr of a command that must fail.
    fn fails(&self, line: &str) -> String {
        let (code, out, err) = self.run(line);
        assert_ne!(code, 0, "thrust {line} succeeded: {out}");
        err
    }

    fn write_plan(&self, name: &str, tasks: Vec<Value>, verify: Option<&[&str]>) -> String {
        let mut plan = json!({ "request": name, "tasks": tasks });
        if let Some(v) = verify {
            plan["verify"] = json!(v);
        }
        std::fs::write(self.root.join(name), plan.to_string()).unwrap();
        name.to_owned()
    }

    fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.db).unwrap()
    }

    /// Sets a task running and held by `session` behind the service's back (a worktree board's
    /// `task start` would need a worktree).
    fn force_claim(&self, task: &str, session: &str) {
        self.sql()
            .execute(
                "UPDATE tasks SET status = 'running', claimed_by = ?1 WHERE id = ?2",
                rusqlite::params![session, task],
            )
            .unwrap();
    }

    fn events(&self, task: &str, kind: &str) -> i64 {
        self.sql()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE task_id = ?1 AND type = ?2",
                rusqlite::params![task, kind],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A running shared board made by planner `p` from tasks `keys` (scopes `src/<key>/**`).
    fn root_board(&self, keys: &[&str]) -> Value {
        let tasks = keys
            .iter()
            .map(|k| plan_task(k, &format!("src/{k}/**")))
            .collect();
        let file = self.write_plan("root.json", tasks, None);
        let v = self.json(&format!("board create {file} --session p"));
        self.json(&format!("board start --board {} --session p", id(&v)))
    }
}

fn plan_task(key: &str, scope: &str) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
           "writeScope": [scope], "dependsOnKeys": [], "workflowId": "default"})
}

/// A board view's board id.
fn id(v: &Value) -> String {
    v["board"]["id"].as_str().unwrap().to_owned()
}

fn task_id(v: &Value, key: &str) -> String {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap_or_else(|| panic!("no task {key}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn task_of(v: &Value, id: &str) -> Value {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap()
        .clone()
}

#[test]
fn a_nesting_limit_in_the_settings_file_is_enforced() {
    let r = Repo::new();
    std::fs::create_dir_all(r.root.join(".thrust")).unwrap();
    std::fs::write(
        r.root.join(".thrust/settings.json"),
        r#"{"rails":{"maxDepth":1}}"#,
    )
    .unwrap();
    let root = r.root_board(&["a"]);
    let a = task_id(&root, "a");
    r.ok(&format!(
        "task claim {a} --board {} --session w1",
        id(&root)
    ));
    let f1 = r.write_plan("l1.json", vec![plan_task("b", "src/a/b/**")], None);
    let c1 = r.json(&format!("board create {f1} --parent {a} --session w1"));
    let c1_id = id(&c1);
    r.ok(&format!(
        "task block {a} parked --until board:{c1_id} --session w1"
    ));
    let b = task_id(&c1, "b");
    r.ok(&format!("task claim {b} --board {c1_id} --session w2"));
    let f2 = r.write_plan("l2.json", vec![plan_task("c", "src/a/b/c/**")], None);
    let err = r.fails(&format!("board create {f2} --parent {b} --session w2"));
    assert!(err.contains("tree cap depth"), "{err}");
}

#[test]
fn child_boards_nest_to_depth_two_and_refuse_depth_three() {
    let r = Repo::new();
    let root = r.root_board(&["a"]);
    let root_id = id(&root);
    let a = task_id(&root, "a");
    // No depth fields on a root board: its output is the same as before nesting.
    assert!(root["board"].get("depth").is_none());
    assert!(root["board"].get("parentTaskId").is_none());

    // Level 1: the holder of `a` creates a child board.
    r.ok(&format!("task claim {a} --board {root_id} --session w1"));
    let f1 = r.write_plan("l1.json", vec![plan_task("b", "src/a/b/**")], None);
    let c1 = r.json(&format!("board create {f1} --parent {a} --session w1"));
    let c1_id = id(&c1);
    assert_eq!(c1["board"]["parentTaskId"], json!(a));
    assert_eq!(c1["board"]["depth"], json!(1));
    // It starts with its running parent board, and its planner is the parent board's.
    assert_eq!(c1["board"]["status"], "running");
    assert_eq!(c1["board"]["createdBySession"], "p");
    // `board create --parent` leaves the parent running; its scope covers the child's, so the
    // holder parks it before the child's tasks can be claimed.
    r.ok(&format!(
        "task block {a} parked --until board:{c1_id} --session w1"
    ));

    // Level 2.
    let b = task_id(&c1, "b");
    r.ok(&format!("task claim {b} --board {c1_id} --session w2"));
    let f2 = r.write_plan("l2.json", vec![plan_task("c", "src/a/b/c/**")], None);
    let c2 = r.json(&format!("board create {f2} --parent {b} --session w2"));
    let c2_id = id(&c2);
    assert_eq!(c2["board"]["depth"], json!(2));
    r.ok(&format!(
        "task block {b} parked --until board:{c2_id} --session w2"
    ));

    // `board show` and `board context` report the stored parent and depth.
    let shown = r.json(&format!("board show --board {c2_id}"));
    assert_eq!(shown["board"]["parentTaskId"], json!(b));
    assert_eq!(shown["board"]["depth"], json!(2));
    let text = r.ok(&format!("board show --board {c2_id}"));
    let line = format!("child of task {b}, depth 2");
    assert!(text.contains(&line), "{text}");
    let ctx = r.json("board context --session p");
    let entry = |id: &str| {
        ctx["boards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap_or_else(|| panic!("{id} not in context: {ctx}"))
            .clone()
    };
    assert_eq!(entry(&root_id)["depth"], json!(0));
    assert_eq!(entry(&root_id)["parentTaskId"], Value::Null);
    assert_eq!(entry(&c1_id)["parentTaskId"], json!(a));
    assert_eq!(entry(&c2_id)["depth"], json!(2));

    // Level 3 is past the depth cap.
    let c = task_id(&c2, "c");
    r.ok(&format!("task claim {c} --board {c2_id} --session w3"));
    let f3 = r.write_plan("l3.json", vec![plan_task("e", "src/a/b/c/e/**")], None);
    let err = r.fails(&format!("board create {f3} --parent {c} --session w3"));
    assert!(err.contains("CONFLICT"), "{err}");
    assert!(err.contains("tree cap depth"), "{err}");
}

#[test]
fn a_task_gets_one_open_child_board_and_only_its_holder_or_planner_makes_it() {
    let r = Repo::new();
    let root = r.root_board(&["a", "b"]);
    let a = task_id(&root, "a");
    let root_id = id(&root);
    r.ok(&format!("task claim {a} --board {root_id} --session w1"));
    let f = r.write_plan("child.json", vec![plan_task("x", "src/a/x/**")], None);
    let create = |session: &str| format!("board create {f} --parent {a} --session {session}");

    // A session that neither holds `a` nor planned the board is refused.
    let err = r.fails(&create("stranger"));
    assert!(err.contains("FORBIDDEN"), "{err}");
    // --parent inherits mode and target, so they cannot be given.
    let (code, _, err) = r.run(&format!("{} --mode worktree", create("w1")));
    assert_eq!(code, 2, "{err}");

    let first = r.json(&create("w1"));
    // The second open child of the same task is refused, for the planner too.
    let err = r.fails(&create("p"));
    assert!(err.contains("tree cap children"), "{err}");

    // Once the first child settles its slot is free again.
    r.ok(&format!("board cancel --board {} --session p", id(&first)));
    let again = r.json(&create("p"));
    assert_eq!(again["board"]["depth"], json!(1));
}

/// A deferred node with criteria c1, c2 and an estimate of 60 minutes.
fn deferred_task(key: &str) -> Value {
    let mut t = plan_task(key, &format!("src/{key}/**"));
    t["criteria"] = json!([
        {"id": "c1", "text": "one", "test": "cargo test one"},
        {"id": "c2", "text": "two", "test": "cargo test two"}
    ]);
    t["expand"] = json!({"mode": "deferred", "reason": "too big to plan now"});
    t["estimate"] = json!({"low": 30, "mode": 60, "high": 90});
    t
}

fn child(key: &str, scope: &str, covers: &[&str]) -> Value {
    let mut t = plan_task(key, scope);
    t["covers"] = json!(covers);
    t
}

#[test]
fn an_accepted_subplan_creates_an_inheriting_child_and_blocks_the_parent_until_it_settles() {
    let r = Repo::new();
    let tasks = vec![deferred_task("big"), plan_task("small", "src/small/**")];
    let file = r.write_plan("root.json", tasks, Some(&["cargo", "test"]));
    let root = r.json(&format!("board create {file} --mode worktree --session p"));
    let root_id = id(&root);
    r.ok(&format!("board start --board {root_id} --session p"));
    let own = |key: &str, board: &str| -> Option<String> {
        r.sql()
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [format!("{key}:{board}")],
                |row| row.get(0),
            )
            .ok()
    };
    r.ok(&format!(
        "ui set --board {root_id} --autonomy bounded --fix-limit 1 --session p"
    ));
    let big = task_id(&root, "big");
    r.force_claim(&big, "w");

    let children = vec![
        child("one", "src/big/one/**", &["c1"]),
        child("two", "src/big/two/**", &["c2"]),
    ];
    let sub = r.write_plan("sub.json", children, None);
    // Only the holder submits.
    let err = r.fails(&format!("plan subplan {big} {sub} --session other"));
    assert!(err.contains("FORBIDDEN"), "{err}");

    let out = r.json(&format!("plan subplan {big} {sub} --session w"));
    assert_eq!(out["outcome"], "accepted");
    let cb = &out["board"]["board"];
    let child_id = cb["id"].as_str().unwrap().to_owned();
    assert_eq!(cb["parentTaskId"], json!(big));
    assert_eq!(cb["depth"], json!(1));
    assert_eq!(cb["mode"], "worktree");
    assert_eq!(cb["targetRef"], root["board"]["targetRef"]);
    assert_eq!(cb["verify"], json!(["cargo", "test"]));
    assert_eq!(cb["status"], "running");
    for key in ["ui.fix_limit", "reeval.autonomy"] {
        assert!(own(key, &root_id).is_some(), "{key}");
        assert_eq!(own(key, &child_id), own(key, &root_id), "{key}");
    }
    assert_eq!(out["board"]["tasks"].as_array().unwrap().len(), 2);

    // The parent is blocked until the child board settles, with no claim.
    let shown = r.json(&format!("board show --board {root_id}"));
    let t = task_of(&shown, &big);
    assert_eq!(t["status"], "blocked");
    assert_eq!(t["claimedBy"], Value::Null);
    let until: String = r
        .sql()
        .query_row(
            "SELECT unblock_when FROM tasks WHERE id = ?1",
            [&big],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(until, format!("board:{child_id}"));

    // A second sub-plan (a second child board) is refused while this one is open.
    r.force_claim(&big, "w");
    let err = r.fails(&format!("plan subplan {big} {sub} --session w"));
    assert!(err.contains("tree cap children"), "{err}");
    r.ok(&format!(
        "task block {big} waiting --until board:{child_id} --session p"
    ));

    // The child settles: the next `board show` releases the parent.
    r.ok(&format!("board cancel --board {child_id} --session p"));
    let shown = r.json(&format!("board show --board {root_id}"));
    assert_eq!(task_of(&shown, &big)["status"], "ready");
}

#[test]
fn a_rejected_subplan_may_be_retried_once_then_the_task_degrades() {
    let r = Repo::new();
    let file = r.write_plan("root.json", vec![deferred_task("big")], None);
    let root = r.json(&format!("board create {file} --session p"));
    let root_id = id(&root);
    r.ok(&format!("board start --board {root_id} --session p"));
    let big = task_id(&root, "big");
    r.ok(&format!("task claim {big} --board {root_id} --session w"));

    // c2 is not covered and `two` writes outside src/big/.
    let children = vec![
        child("one", "src/big/one/**", &["c1"]),
        child("two", "src/elsewhere/**", &[]),
    ];
    let bad = r.write_plan("bad.json", children, None);
    let submit = format!("plan subplan {big} {bad} --session w");
    let (code, v) = r.json_any(&submit);
    assert_eq!(code, 1);
    assert_eq!(v["outcome"], "rejected");
    let codes: Vec<&str> = v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["CRITERIA_NOT_CONSERVED", "SCOPE_ESCAPES"]);
    assert_eq!(v["issues"][0]["keys"], json!(["c2"]));
    assert_eq!(r.events(&big, "subplan.rejected"), 1);
    // Nothing was created and the task still runs.
    let shown = r.json(&format!("board show --board {root_id}"));
    assert_eq!(task_of(&shown, &big)["status"], "running");
    assert!(task_of(&shown, &big)["plan"]["expand"].is_object());

    // The second rejection degrades: the task proceeds as one task.
    let (code, out, _) = r.run(&submit);
    assert_eq!(code, 0);
    assert!(out.contains("expansion degraded"), "{out}");
    assert!(out.contains("<untrusted-board-content>"), "{out}");
    assert_eq!(r.events(&big, "subplan.rejected"), 2);
    assert_eq!(r.events(&big, "expansion.degraded"), 1);
    let shown = r.json(&format!("board show --board {root_id}"));
    let t = task_of(&shown, &big);
    assert_eq!(t["status"], "running");
    assert_eq!(t["claimedBy"], "w");
    assert!(t["plan"].get("expand").is_none(), "{t}");
    assert_eq!(shown["counts"]["running"], json!(1));

    // No longer deferred: a further sub-plan is refused outright.
    let err = r.fails(&submit);
    assert!(err.contains("INVALID"), "{err}");
    assert!(err.contains("not deferred"), "{err}");
}
