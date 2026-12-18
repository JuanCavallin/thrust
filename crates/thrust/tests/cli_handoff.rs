//! Executor routing at the CLI: plan JSON and `task add`/`task update` set a task's executor
//! without changing its creator, and only a person answers a usage handoff.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn thrust(cwd: &Path, db: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .env_remove("THRUST_PROVIDER");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn ok(cwd: &Path, db: &Path, args: &[&str]) -> Value {
    let o = thrust(cwd, db, args, &[]);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{args:?}: {out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_str(&out).unwrap_or(Value::Null)
}

fn board() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path();
    git(cwd, &["init", "-q", "-b", "main"]);
    git(cwd, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = cwd.join("board.sqlite");
    let plan = json!({"request": "demo", "tasks": [
        {"key": "a", "title": "A", "acceptance": "w", "writeScope": ["src/a.ts"],
         "dependsOnKeys": [], "workflowId": "default"},
        {"key": "b", "title": "B", "acceptance": "w", "writeScope": ["src/b.ts"],
         "dependsOnKeys": [], "workflowId": "default", "executor": "codex"}]});
    std::fs::write(cwd.join("plan.json"), plan.to_string()).unwrap();
    ok(
        cwd,
        &db,
        &["board", "create", "plan.json", "--session", "p"],
    );
    ok(cwd, &db, &["board", "start", "--session", "p"]);
    (d, db)
}

fn task<'a>(v: &'a Value, key: &str) -> &'a Value {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap()
}

#[test]
fn executor_comes_from_plan_flag_and_creator() {
    let (d, db) = board();
    let cwd = d.path();
    let v = ok(cwd, &db, &["board", "show", "--json"]);
    // Claude is the default and is left out of the JSON.
    assert_eq!(task(&v, "a").get("executor"), None);
    assert_eq!(task(&v, "b")["executor"], "codex");
    assert_eq!(task(&v, "b").get("createdBy"), None);

    let add = [
        "task",
        "add",
        "--provider",
        "codex",
        "--title",
        "C",
        "--acceptance",
        "w",
        "--scope",
        "src/c.ts",
        "--key",
        "c",
        "--json",
    ];
    ok(cwd, &db, &add);
    let v = ok(cwd, &db, &["board", "show", "--json"]);
    let c = task(&v, "c");
    assert_eq!(
        (&c["createdBy"], &c["executor"]),
        (&json!("codex"), &json!("codex"))
    );

    let id = c["id"].as_str().unwrap().to_owned();
    ok(
        cwd,
        &db,
        &["task", "update", &id, "--executor", "claude", "--json"],
    );
    let v = ok(cwd, &db, &["board", "show", "--json"]);
    let c = task(&v, "c");
    assert_eq!(c["createdBy"], "codex", "the creator never changes");
    assert_eq!(c.get("executor"), None);

    let bad = thrust(
        cwd,
        &db,
        &["task", "update", &id, "--executor", "gemini"],
        &[],
    );
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("claude or codex"));
}

#[test]
fn only_a_person_answers_a_handoff() {
    let (d, db) = board();
    let cwd = d.path();
    let v = ok(cwd, &db, &["board", "show", "--json"]);
    let board = v["board"]["id"].as_str().unwrap().to_owned();
    let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO usage_pauses (board_id, provider, until_at, reason, decision)
                 VALUES (?1, 'claude', '2999-01-01T00:00:00.000Z', 'usage_limit', 'pending')",
                [&board],
            )?;
            Ok(())
        })
        .unwrap();
    let list = ok(cwd, &db, &["handoff", "list", "--json"]);
    assert_eq!(list[0]["decision"], "pending", "{list}");
    let id = list[0]["id"].to_string();

    let shown = thrust(cwd, &db, &["board", "show"], &[]);
    let text = String::from_utf8_lossy(&shown.stdout);
    assert!(
        text.contains(&format!("thrust handoff answer {id} accept|decline")),
        "{text}"
    );

    // A person's session hears about it at start; a headless worker never does.
    let start = |extra: &[(&str, &str)], codex: bool| {
        use std::io::Write;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
        cmd.args(["hook", "SessionStart"])
            .current_dir(cwd)
            .env("THRUST_BOARD_DB", &db)
            .env_remove("THRUST_HEADLESS")
            .env_remove("THRUST_SESSION")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut payload = json!({"session_id": "s9", "cwd": cwd.display().to_string(),
            "hook_event_name": "SessionStart", "source": "startup"});
        if codex {
            // Codex's SessionStart input: its thread id plus its own common fields.
            payload["session_id"] = json!("019a0000-0000-7000-8000-000000000001");
            payload["transcript_path"] = Value::Null;
            payload["model"] = json!("gpt-5-codex");
            payload["permission_mode"] = json!("default");
        }
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
    };
    for codex in [false, true] {
        let ctx = start(&[], codex);
        let v: Value = serde_json::from_str(&ctx).unwrap_or_else(|e| panic!("{e}: {ctx}"));
        let added = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert!(
            added.contains(&format!("Usage handoff {id} waits for the user"))
                && added.contains("continue its tasks with codex"),
            "codex={codex}: {added}"
        );
    }
    assert!(!start(&[("THRUST_HEADLESS", "1")], false).contains("Usage handoff"));

    // Scripts waiting on the board hear that a person is needed, and for what.
    let wait = |cwd: &Path| {
        let o = thrust(
            cwd,
            &db,
            &["board", "wait", "--json", "--timeout", "0"],
            &[],
        );
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        (o.status.code(), v)
    };
    let (code, w) = wait(cwd);
    assert_eq!(code, Some(3), "{w}");
    assert_eq!(w["handoffs"][0].to_string(), id, "{w}");
    let o = thrust(cwd, &db, &["board", "wait", "--timeout", "0"], &[]);
    assert!(
        String::from_utf8_lossy(&o.stdout)
            .contains(&format!("usage handoff {id} waits for the user")),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );

    let answer = ["handoff", "answer", id.as_str(), "accept"];
    for env in [
        &[("THRUST_SESSION", "w1")][..],
        &[("THRUST_HEADLESS", "1")][..],
    ] {
        let o = thrust(cwd, &db, &answer, env);
        assert!(!o.status.success(), "{env:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("only a user"));
    }
    let mut with_session = answer.to_vec();
    with_session.extend(["--session", "w1"]);
    assert!(!thrust(cwd, &db, &with_session, &[]).status.success());

    let after = ok(cwd, &db, &["handoff", "answer", &id, "accept", "--json"]);
    assert_eq!(after[0]["decision"], "accepted", "{after}");
    assert_eq!(after[0]["decidedBy"], "user", "{after}");
    let listed = thrust(cwd, &db, &["handoff", "list"], &[]);
    assert!(String::from_utf8_lossy(&listed.stdout).contains("accepted (by the user)"));
    let (_, w) = wait(cwd);
    assert!(w.get("handoffs").is_none(), "answered: {w}");
    let again = thrust(cwd, &db, &["handoff", "answer", &id, "decline"], &[]);
    assert!(!again.status.success(), "an answer is final");
}

#[test]
fn codex_plugin_starts_sessions_with_the_board() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/thrust-board-codex/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let commands: Vec<(&str, &str)> = v["hooks"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(event, groups)| {
            groups
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|g| g["hooks"].as_array().unwrap())
                .map(move |h| (event.as_str(), h["command"].as_str().unwrap()))
        })
        .collect();
    for event in ["SessionStart", "PreToolUse", "PostToolUse"] {
        let want = format!("thrust hook {event}");
        assert!(
            commands.contains(&(event, want.as_str())),
            "{event}: {commands:?}"
        );
    }
}
