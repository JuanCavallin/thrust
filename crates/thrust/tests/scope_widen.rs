//! A running task's scope can grow, never shrink, and the live session's gate sees it at once.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

struct Env {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    db: PathBuf,
    ids: Vec<(String, String)>,
}

fn git(args: &[&str], cwd: &Path) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

impl Env {
    /// A repo, a running board of `tasks` (key, scope) and task `a` claimed by `w1`.
    fn new(tasks: &[(&str, &[&str])]) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = thrust_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&["init", "-q", "-b", "main"], &repo);
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "-A"], &repo);
        git(&["commit", "-q", "-m", "init"], &repo);
        let plan = json!({
            "request": "widen",
            "tasks": tasks.iter().map(|(k, s)| json!({
                "key": k, "title": format!("task {k}"), "acceptance": "ok",
                "writeScope": s, "dependsOnKeys": [], "workflowId": "default",
            })).collect::<Vec<_>>(),
        });
        std::fs::write(root.join("plan.json"), plan.to_string()).unwrap();
        let mut env = Env {
            db: root.join("board.sqlite"),
            repo,
            _tmp: tmp,
            ids: Vec::new(),
        };
        let plan_path = root.join("plan.json").display().to_string();
        let out = env.thrust(&[
            "board",
            "create",
            &plan_path,
            "--session",
            "planner",
            "--json",
        ]);
        assert!(out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        env.ids = v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["key"].as_str().unwrap().to_owned(),
                    t["id"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert!(env.thrust(&["board", "start"]).status.success());
        let a = env.id("a");
        assert!(
            env.thrust(&["task", "claim", &a, "--session", "w1"])
                .status
                .success()
        );
        env
    }

    fn thrust(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&self.repo)
            .env("THRUST_BOARD_DB", &self.db)
            .output()
            .unwrap()
    }

    fn id(&self, key: &str) -> String {
        self.ids.iter().find(|(k, _)| k == key).unwrap().1.clone()
    }

    /// The headless gate's decision on `w1` editing `rel`.
    fn edit(&self, rel: &str) -> String {
        let payload = json!({
            "session_id": "w1", "cwd": self.repo.display().to_string(),
            "hook_event_name": "PreToolUse", "tool_name": "Edit",
            "tool_input": { "file_path": self.repo.join(rel).display().to_string() },
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(["hook", "PreToolUse"])
            .current_dir(&self.repo)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_HEADLESS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        v["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .unwrap_or("none")
            .to_owned()
    }
}

fn err_text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn widening_a_running_task_reaches_the_live_gate() {
    let env = Env::new(&[("a", &["src/**"]), ("b", &["docs/**"])]);
    let a = env.id("a");
    assert_eq!(env.edit("tests/x.rs"), "deny");
    let o = env.thrust(&["task", "update", &a, "--scope", "src/**,tests/**"]);
    assert!(o.status.success(), "{}", err_text(&o));
    // The same session, with no restart, may now write there.
    assert_eq!(env.edit("tests/x.rs"), "allow");
    assert_eq!(env.edit("src/a.rs"), "allow");
    assert_eq!(env.edit("docs/y.md"), "deny");
}

#[test]
fn narrowing_or_retitling_a_running_task_is_refused() {
    let env = Env::new(&[("a", &["src/**", "lib/**"]), ("b", &["docs/**"])]);
    let a = env.id("a");
    let o = env.thrust(&["task", "update", &a, "--scope", "src/**"]);
    assert!(!o.status.success());
    assert!(err_text(&o).contains("is running"), "{}", err_text(&o));
    let o = env.thrust(&["task", "update", &a, "--title", "other"]);
    assert!(!o.status.success());
    assert!(err_text(&o).contains("is running"), "{}", err_text(&o));
    assert_eq!(env.edit("lib/z.rs"), "allow");
}

#[test]
fn widening_into_another_running_tasks_scope_is_a_conflict_naming_it() {
    let env = Env::new(&[("a", &["src/**"]), ("b", &["docs/**"])]);
    let (a, b) = (env.id("a"), env.id("b"));
    assert!(
        env.thrust(&["task", "claim", &b, "--session", "w2"])
            .status
            .success()
    );
    let o = env.thrust(&["task", "update", &a, "--scope", "src/**,docs/api/**"]);
    assert!(!o.status.success());
    let e = err_text(&o);
    assert!(e.contains("CONFLICT") && e.contains(&b), "{e}");
    assert_eq!(env.edit("docs/api/x.md"), "deny");
}
