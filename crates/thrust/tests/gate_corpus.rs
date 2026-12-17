//! Replays the denied commands of a real headless run through the PreToolUse gate
//! (fixtures/gate_corpus.json: sanitized, with an expected verdict each).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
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

fn thrust(env: &Env, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(&env.repo)
        .env("THRUST_BOARD_DB", &env.db)
        .output()
        .unwrap();
    assert!(out.status.success(), "thrust {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl Env {
    /// A repo with `README.md` and `src/a.rs`, a running board of `tasks` (key, scope), and
    /// task `a` claimed by session `w1`.
    fn new(tasks: &[(&str, &[&str])]) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = thrust_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&["init", "-q", "-b", "main"], &repo);
        std::fs::write(repo.join("README.md"), "r\n").unwrap();
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "-A"], &repo);
        git(&["commit", "-q", "-m", "init"], &repo);
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(root.join("other/x.rs"), "fn x() {}\n").unwrap();
        let plan = json!({
            "request": "gate",
            "tasks": tasks.iter().map(|(k, s)| json!({
                "key": k, "title": format!("task {k}"), "acceptance": "ok",
                "writeScope": s, "dependsOnKeys": [], "workflowId": "default",
            })).collect::<Vec<_>>(),
        });
        std::fs::write(root.join("plan.json"), plan.to_string()).unwrap();
        let mut env = Env {
            db: root.join("board.sqlite"),
            root,
            repo,
            _tmp: tmp,
            ids: Vec::new(),
        };
        let plan_path = env.root.join("plan.json").display().to_string();
        let out = thrust(
            &env,
            &[
                "board",
                "create",
                &plan_path,
                "--session",
                "planner",
                "--json",
            ],
        );
        let v: Value = serde_json::from_str(&out).unwrap();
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
        thrust(&env, &["board", "start"]);
        let a = env.id("a");
        thrust(&env, &["task", "claim", &a, "--session", "w1"]);
        env
    }

    fn id(&self, key: &str) -> String {
        self.ids.iter().find(|(k, _)| k == key).unwrap().1.clone()
    }

    /// The headless hook's decision on `command` for session `w1`.
    fn decide(&self, tool: &str, command: &str) -> (String, String) {
        let payload = json!({
            "session_id": "w1", "cwd": self.repo.display().to_string(),
            "hook_event_name": "PreToolUse", "tool_name": tool,
            "tool_input": { "command": command },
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
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(payload.to_string().as_bytes()).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let d = v["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .unwrap_or("none")
            .to_owned();
        // Headless, a deny blocks with exit 2; an allow exits 0.
        let code = out.status.code();
        assert_eq!(
            code,
            Some(if d == "deny" { 2 } else { 0 }),
            "{command}: {text}"
        );
        let reason = v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        (d, reason)
    }
}

#[derive(serde::Deserialize)]
struct Entry {
    tool: String,
    command: String,
    expect: String,
}

/// Every command a headless worker was denied in a real run (placeholders for the worktree,
/// this binary, the task and session, the home and a temp dir) through the real hook.
/// `THRUST_CORPUS_DUMP=<file>` writes each verdict and reason instead of asserting.
#[test]
fn corpus_gets_the_expected_verdicts() {
    let env = Env::new(&[(
        "a",
        &["crates/**", "docs/**", "tests/**", "xtask/**", "plugins/**"],
    )]);
    let entries: Vec<Entry> =
        serde_json::from_str(include_str!("fixtures/gate_corpus.json")).unwrap();
    let own_task = env.id("a");
    let home = env.root.join("home");
    let tmp = env.root.join("tmp");
    let (mut bad, mut dump) = (Vec::new(), Vec::new());
    for e in &entries {
        // Bash gets forward slashes (git-bash), PowerShell native paths.
        let ps = e.tool == "PowerShell";
        let p = |path: &Path| {
            let s = path.display().to_string();
            if ps { s } else { s.replace('\\', "/") }
        };
        let exe = p(Path::new(env!("CARGO_BIN_EXE_thrust")));
        // The test binary sits under a path with spaces: unquoted in bash it needs escaping.
        let exe = if e.command.contains("\"<EXE>\"") || e.command.contains("'<EXE>'") {
            exe
        } else {
            exe.replace(' ', "\\ ")
        };
        let cmd = e
            .command
            .replace("<WT>", &p(&env.repo))
            .replace("<EXE>", &exe)
            .replace("<OWN_TASK>", &own_task)
            .replace("<OWN_SESSION>", "w1")
            .replace("<HOME>", &p(&home))
            .replace("<TMP>", &p(&tmp.join("run.log")))
            .replace("<PROJ>", "proj");
        let (got, reason) = env.decide(&e.tool, &cmd);
        dump.push(json!({"tool": e.tool, "command": e.command, "got": got, "reason": reason}));
        if got != e.expect {
            bad.push(format!(
                "{}: {}: want {} got {got} ({reason})",
                e.tool,
                e.command.chars().take(160).collect::<String>(),
                e.expect
            ));
        }
    }
    if let Ok(out) = std::env::var("THRUST_CORPUS_DUMP") {
        std::fs::write(out, serde_json::to_string_pretty(&dump).unwrap()).unwrap();
        return;
    }
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
