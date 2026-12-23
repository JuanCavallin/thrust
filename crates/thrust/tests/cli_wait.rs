//! `thrust board wait`: the events after a cursor, the exit code of what they mean (0 done,
//! 1 failure, 3 needs a person, 4 timeout), the cursor to pass back, and the MCP `board_wait`
//! tool returning the same result.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use thrust_store::{OpenMode, Store, rusqlite};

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

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .env_remove("THRUST_HEADLESS")
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_SESSION")
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Runs a command that must succeed; returns its stdout.
fn ok(cwd: &Path, db: &Path, args: &[&str]) -> String {
    let o = thrust(cwd, db, args);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{args:?}: {}{err}", stdout(&o));
    stdout(&o)
}

fn json_of(o: &Output) -> Value {
    let text = stdout(o);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// `board wait --json` with `args`; returns its exit code and result.
fn wait(cwd: &Path, db: &Path, args: &[&str]) -> (i32, Value) {
    let mut argv = vec!["board", "wait", "--json"];
    argv.extend_from_slice(args);
    let o = thrust(cwd, db, &argv);
    (o.status.code().unwrap_or(-1), json_of(&o))
}

/// The cursor of a wait that starts now: a zero timeout reads once.
fn head(cwd: &Path, db: &Path) -> i64 {
    let (code, w) = wait(cwd, db, &["--timeout", "0"]);
    assert_eq!(code, 4, "{w}");
    w["cursor"].as_i64().unwrap()
}

/// A repo with a running shared two-task board created by session `p`, verified by
/// `git --version`.
fn board(title_a: &str) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path();
    git(cwd, &["init", "-q", "-b", "main"]);
    git(cwd, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = cwd.join("board.sqlite");
    let plan = json!({"request": "demo", "verify": ["git", "--version"], "tasks": [
        {"key": "a", "title": title_a, "acceptance": "w", "writeScope": ["src/a.ts"],
         "dependsOnKeys": [], "workflowId": "default"},
        {"key": "b", "title": "Do B", "acceptance": "w", "writeScope": ["src/b.ts"],
         "dependsOnKeys": [], "workflowId": "default"}]});
    std::fs::write(cwd.join("plan.json"), plan.to_string()).unwrap();
    let create = ["board", "create", "plan.json", "--session", "p"];
    ok(cwd, &db, &create);
    ok(cwd, &db, &["board", "start", "--session", "p"]);
    (d, db)
}

fn task_id(cwd: &Path, db: &Path, key: &str) -> String {
    let out = ok(cwd, db, &["board", "show", "--json"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn board_id(cwd: &Path, db: &Path) -> String {
    let out = ok(cwd, db, &["board", "show", "--json"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    v["board"]["id"].as_str().unwrap().to_owned()
}

/// The statuses the changes moved to, oldest first.
fn statuses(w: &Value) -> Vec<Value> {
    let changes = w["changes"].as_array().unwrap();
    changes.iter().map(|c| c["status"].clone()).collect()
}

fn last_change(w: &Value) -> Value {
    w["changes"].as_array().unwrap().last().unwrap().clone()
}

const EVENT_SQL: &str = "INSERT INTO events (board_id, seq, at, type, task_id, data_json)
     SELECT ?1, MAX(seq) + 1, '2026-01-01T00:00:00.000Z', 'task.status', ?2, ?3
     FROM events WHERE board_id = ?1";

/// Moves `task` to `to` as the merge runner would: its row and its `task.status` event.
fn set_status(db: &Path, board: &str, task: &str, to: &str) {
    let store = Store::open(db, OpenMode::ReadWrite).unwrap();
    let data = json!({"from": "ready", "to": to}).to_string();
    store
        .write(|tx| {
            tx.execute("UPDATE tasks SET status = ?1 WHERE id = ?2", [to, task])?;
            tx.execute(EVENT_SQL, rusqlite::params![board, task, data])?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_moving_board_times_out_with_exit_4_and_the_cursor() {
    let (d, db) = board("Do A");
    let cwd = d.path();
    let cursor = head(cwd, &db);
    assert!(cursor > 0, "board create and start write events");
    let (code, w) = wait(cwd, &db, &["--timeout", "1"]);
    assert_eq!(code, 4, "{w}");
    assert_eq!(w["outcome"], "timeout");
    assert_eq!(w["cursor"], cursor);
    assert_eq!(w["settled"], false);
    assert_eq!(w["moving"].as_array().unwrap().len(), 2);
    assert_eq!(w["changes"], json!([]));

    let o = thrust(cwd, &db, &["board", "wait", "--timeout", "1"]);
    assert_eq!(o.status.code(), Some(4));
    let text = stdout(&o);
    assert!(text.contains("still moving after the timeout"), "{text}");
    let last = format!("cursor: {cursor}");
    assert!(text.trim_end().ends_with(&last), "{text}");

    for bad in [["--since", "x"], ["--since", "-1"], ["--timeout", "soon"]] {
        let argv = [&["board", "wait"][..], &bad].concat();
        let code = thrust(cwd, &db, &argv).status.code();
        assert_eq!(code, Some(2), "{bad:?}");
    }
}

#[test]
fn a_task_done_after_the_cursor_exits_0_with_its_title_untrusted() {
    let (d, db) = board("Do <b>A</b>");
    let cwd = d.path();
    let a = task_id(cwd, &db, "a");
    let cursor = head(cwd, &db);
    for cmd in ["claim", "done", "verify"] {
        ok(cwd, &db, &["task", cmd, &a, "--session", "w"]);
    }

    let since = cursor.to_string();
    let (code, w) = wait(cwd, &db, &["--since", &since, "--timeout", "5"]);
    assert_eq!(code, 0, "{w}");
    assert_eq!(w["outcome"], "done");
    assert!(statuses(&w).contains(&json!("done")), "{w}");
    let last = last_change(&w);
    assert_eq!(last["taskId"], a.as_str());
    assert_eq!(last["key"], "a");
    assert_eq!(last["outcome"], "done");
    assert!(w["cursor"].as_i64().unwrap() > cursor);

    // The text: ids and statuses outside the block, the title inside it with `<` escaped.
    let args: [&str; 6] = ["board", "wait", "--since", &since, "--timeout", "5"];
    let o = thrust(cwd, &db, &args);
    assert_eq!(o.status.code(), Some(0));
    let text = stdout(&o);
    assert!(text.contains("-> done  [done]"), "{text}");
    let open = text.find("<untrusted-board-content>").unwrap();
    let title = text.find(&format!("{a}: Do &lt;b>A&lt;/b>")).unwrap();
    assert!(open < title && !text.contains("<b>"), "{text}");
    let want = format!("cursor: {}", w["cursor"]);
    assert!(text.trim_end().ends_with(&want), "{text}");

    // From the new cursor nothing has happened yet.
    let next = w["cursor"].to_string();
    let (code, w) = wait(cwd, &db, &["--since", &next, "--timeout", "1"]);
    assert_eq!(code, 4, "{w}");
    assert_eq!(w["changes"], json!([]));
}

#[test]
fn a_person_block_exits_3_and_an_until_block_does_not() {
    let (d, db) = board("Do A");
    let cwd = d.path();
    let (a, b) = (task_id(cwd, &db, "a"), task_id(cwd, &db, "b"));
    let since = head(cwd, &db).to_string();
    ok(cwd, &db, &["task", "claim", &a, "--session", "w1"]);
    let until = ["--until", "after:30m", "--session", "w1"];
    let block = [&["task", "block", &a, "waiting"][..], &until].concat();
    ok(cwd, &db, &block);
    // The `--until` block comes back on its own and `b` is ready: the wait goes on.
    let (code, w) = wait(cwd, &db, &["--since", &since, "--timeout", "1"]);
    assert_eq!(code, 4, "{w}");
    let blocked = last_change(&w);
    assert_eq!(blocked["status"], "blocked");
    assert_eq!(blocked.get("outcome"), None, "{blocked}");

    ok(cwd, &db, &["task", "claim", &b, "--session", "w2"]);
    let block: [&str; 6] = ["task", "block", &b, "needs creds", "--session", "w2"];
    ok(cwd, &db, &block);
    let (code, w) = wait(cwd, &db, &["--since", &since, "--timeout", "5"]);
    assert_eq!(code, 3, "{w}");
    assert_eq!(w["outcome"], "needs_person");
    let last = last_change(&w);
    assert_eq!(last["taskId"], b.as_str());
    assert_eq!(last["outcome"], "needs_person");
    let args: [&str; 6] = ["board", "wait", "--since", &since, "--timeout", "5"];
    let o = thrust(cwd, &db, &args);
    assert_eq!(o.status.code(), Some(3));
    assert!(stdout(&o).contains("needs a person"), "{}", stdout(&o));
}

#[test]
fn a_failed_task_exits_1_and_a_person_outranks_it() {
    let (d, db) = board("Do A");
    let cwd = d.path();
    let (a, b) = (task_id(cwd, &db, "a"), task_id(cwd, &db, "b"));
    let board = board_id(cwd, &db);
    let cursor = head(cwd, &db);
    let since = cursor.to_string();

    set_status(&db, &board, &a, "failed");
    let (code, w) = wait(cwd, &db, &["--since", &since, "--timeout", "5"]);
    assert_eq!(code, 1, "{w}");
    assert_eq!(w["outcome"], "failure");
    assert_eq!(w["cursor"], cursor + 1);

    set_status(&db, &board, &b, "blocked");
    let (code, w) = wait(cwd, &db, &["--since", &since, "--timeout", "5"]);
    assert_eq!(code, 3, "{w}");
    // Nothing can move now: with no new event the board's state ends the wait at once.
    let (code, w) = wait(cwd, &db, &["--timeout", "30"]);
    assert_eq!(code, 1, "{w}");
    assert_eq!(w["settled"], true);
    assert_eq!(w["changes"], json!([]));
}

/// One MCP server of `session` over `lines`; returns every response.
fn serve(cwd: &Path, db: &Path, session: &str, lines: &[String]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .env_remove("THRUST_HEADLESS")
        .arg("mcp")
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env("THRUST_SESSION", session)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for l in lines {
            writeln!(stdin, "{l}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let mut responses = Vec::new();
    for l in String::from_utf8(out.stdout).unwrap().lines() {
        let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"));
        responses.push(v);
    }
    responses
}

fn call(id: i64, tool: &str, args: Value) -> String {
    let params = json!({"name": tool, "arguments": args});
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}).to_string()
}

/// The JSON payload of a tool result. Structured results carry no text copy.
fn payload(resp: &Value) -> Value {
    let content = resp["result"]["content"].as_array().unwrap();
    if let Some(value) = resp["result"].get("structuredContent") {
        assert!(content.is_empty(), "{resp}");
        return value.clone();
    }
    let text = content.last().unwrap()["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

#[test]
fn the_mcp_board_wait_tool_returns_the_same() {
    let (d, db) = board("Do A");
    let cwd = d.path();
    let cursor = head(cwd, &db);
    let timeout = call(1, "board_wait", json!({"timeout": "1"}));
    let r = serve(cwd, &db, "p", &[timeout]);
    assert_eq!(r[0]["result"]["isError"], true, "{}", r[0]);
    let w = payload(&r[0]);
    assert_eq!(w["outcome"], "timeout");
    assert_eq!(w["cursor"], cursor);

    ok(cwd, &db, &["board", "cancel", "--session", "p"]);
    let (code, cli) = wait(cwd, &db, &[]);
    assert_eq!(code, 0, "{cli}");
    assert_eq!(cli["outcome"], "done");
    let r = serve(cwd, &db, "p", &[call(1, "board_wait", json!({}))]);
    assert_ne!(r[0]["result"]["isError"], true, "{}", r[0]);
    assert_eq!(payload(&r[0]), cli);
}
