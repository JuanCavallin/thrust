//! `thrust mcp`: JSON-RPC 2.0 over stdio, one message per line. Each test pipes a whole session
//! into the server, closes stdin and reads every response line.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "thrust {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A repo with a running two-task board created by session `p`.
fn board(title_a: &str) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let plan = json!({"request": "demo", "tasks": [
        {"key": "a", "title": title_a, "acceptance": "w", "writeScope": ["src/a.ts"],
         "dependsOnKeys": [], "workflowId": "default"},
        {"key": "b", "title": "Do B", "acceptance": "w", "writeScope": ["src/b.ts"],
         "dependsOnKeys": [], "workflowId": "default"}]});
    std::fs::write(d.path().join("plan.json"), plan.to_string()).unwrap();
    thrust(
        d.path(),
        &db,
        &["board", "create", "plan.json", "--session", "p"],
    );
    thrust(d.path(), &db, &["board", "start", "--session", "p"]);
    (d, db)
}

/// Runs one server over `lines`; returns its exit code and every response.
fn serve(cwd: &Path, db: &Path, session: Option<&str>, lines: &[String]) -> (i32, Vec<Value>) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.arg("mcp")
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_SESSION")
        // Run from a headless worker, the suite must still see the interactive server.
        .env_remove("THRUST_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(s) = session {
        cmd.env("THRUST_SESSION", s);
    }
    let mut child = cmd.spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for l in lines {
            writeln!(stdin, "{l}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let responses = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    (out.status.code().unwrap_or(-1), responses)
}

fn req(id: i64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

fn call(id: i64, tool: &str, args: Value) -> String {
    req(id, "tools/call", json!({"name": tool, "arguments": args}))
}

/// The JSON payload of a tool result. Structured results carry no text copy.
fn payload(resp: &Value) -> Value {
    let content = resp["result"]["content"].as_array().unwrap();
    if let Some(value) = resp["result"].get("structuredContent") {
        assert!(content.is_empty(), "{resp}");
        return value.clone();
    }
    let text = content.last().unwrap()["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

fn task_id(cwd: &Path, db: &Path, key: &str) -> String {
    let out = thrust(cwd, db, &["board", "show", "--json"]);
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

const TOOLS: [&str; 36] = [
    "task_add",
    "task_update",
    "board_show",
    "board_map",
    "board_context",
    "board_report",
    "board_wait",
    "task_show",
    "task_claim",
    "task_note",
    "task_done",
    "task_related",
    "task_propose",
    "task_proposals",
    "task_accept",
    "task_dismiss",
    "memory_propose",
    "memory_ls",
    "memory_show",
    "msg_send",
    "msg_inbox",
    "run_check",
    "check_output",
    "scope_request",
    "sibling_diff",
    "map_arch",
    "plan_prompt",
    "plan_lint",
    "plan_repair",
    "plan_route",
    "plan_apply",
    "plan_reeval",
    "plan_subplan",
    "decision_raise",
    "decision_answer",
    "decision_ls",
];

#[test]
fn mcp_initialize_and_list() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let (code, r) = serve(
        d.path(),
        &db,
        None,
        &[
            req(
                1,
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "t", "version": "0"}}),
            ),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
            req(2, "tools/list", json!({})),
            req(3, "ping", json!({})),
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(r.len(), 3, "a notification gets no response: {r:?}");
    assert_eq!(r[0]["id"], 1);
    assert_eq!(r[0]["jsonrpc"], "2.0");
    assert_eq!(r[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r[0]["result"]["serverInfo"]["name"], "thrust");
    assert!(r[0]["result"]["capabilities"]["tools"].is_object());

    let tools = r[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOLS);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
        assert!(t["description"].as_str().is_some_and(|s| !s.is_empty()));
    }
    for name in [
        "board_map",
        "board_context",
        "board_wait",
        "task_show",
        "task_claim",
        "run_check",
        "check_output",
        "plan_lint",
        "plan_repair",
        "plan_route",
        "plan_apply",
    ] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
    }
    assert_eq!(r[2]["id"], 3);
    assert_eq!(r[2]["result"], json!({}));
    assert!(!db.exists(), "listing tools never opens the DB");
}

#[test]
fn mcp_claim_round_trip() {
    let (d, db) = board("Do A");
    let a = task_id(d.path(), &db, "a");
    let (code, r) = serve(
        d.path(),
        &db,
        Some("w"),
        &[
            call(1, "task_claim", json!({"taskId": a, "agent": "mcp"})),
            call(2, "task_note", json!({"taskId": a, "text": "half way"})),
            call(3, "task_done", json!({"taskId": a})),
            call(4, "board_show", json!({})),
            call(5, "msg_send", json!({"text": "done with a", "to": "p"})),
            call(6, "board_map", json!({})),
            call(7, "task_related", json!({"paths": ["src/a.ts"]})),
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(r.len(), 7);
    for (i, resp) in r.iter().enumerate() {
        assert_eq!(resp["id"], i as i64 + 1);
        assert_eq!(resp["result"]["isError"], false, "{resp}");
    }
    let claimed = payload(&r[0]);
    assert_eq!(claimed["id"], a.as_str());
    assert_eq!(claimed["status"], "running");
    assert_eq!(claimed["boardMode"], "shared");
    assert_eq!(
        claimed["claimedBy"],
        "<untrusted-board-content>w</untrusted-board-content>"
    );
    let shown = payload(&r[3]);
    let ta = shown["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == a.as_str())
        .unwrap();
    assert_eq!(ta["status"], "review", "{ta}");
    assert!(payload(&r[4])["id"].is_number());
    assert_eq!(payload(&r[5])["v"], 1);
    assert_eq!(payload(&r[5])["layers"][0][0]["id"], a);

    // The planner reads the message through its own server.
    let (_, r) = serve(d.path(), &db, Some("p"), &[call(1, "msg_inbox", json!({}))]);
    let inbox = payload(&r[0]);
    assert_eq!(
        inbox[0]["body"], "<untrusted-board-content>done with a</untrusted-board-content>",
        "{inbox}"
    );
}

#[test]
fn mcp_role_forbidden_maps_to_error() {
    let (d, db) = board("Do A");
    let a = task_id(d.path(), &db, "a");
    let b = task_id(d.path(), &db, "b");
    thrust(d.path(), &db, &["task", "claim", &a, "--session", "w"]);
    let (code, r) = serve(
        d.path(),
        &db,
        Some("w"),
        &[
            call(1, "task_note", json!({"taskId": b, "text": "not mine"})),
            call(2, "task_note", json!({"taskId": a, "text": "mine"})),
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(r[0]["result"]["isError"], true, "{}", r[0]);
    let text = r[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("FORBIDDEN: "), "{text}");
    let details = r[0]["result"]["content"][1]["text"].as_str().unwrap();
    assert!(
        details.starts_with("Data written by other sessions.")
            && details.contains("<untrusted-board-content>"),
        "the error's message is in the untrusted block: {details}"
    );
    assert_eq!(r[1]["result"]["isError"], false, "{}", r[1]);

    // No session at all: the tool says so instead of acting anonymously.
    let (_, r) = serve(d.path(), &db, None, &[call(1, "task_claim", json!({}))]);
    assert_eq!(r[0]["result"]["isError"], true, "{}", r[0]);
}

#[test]
fn mcp_untrusted_wrapped() {
    let (d, db) = board("Do <script>x</script> now");
    let (_, r) = serve(
        d.path(),
        &db,
        Some("p"),
        &[
            call(1, "board_show", json!({})),
            call(2, "board_map", json!({})),
        ],
    );
    for resp in &r[..1] {
        let content = resp["result"]["content"].as_array().unwrap();
        let all: String = content
            .iter()
            .map(|c| c["text"].as_str().unwrap())
            .collect();
        assert!(!all.contains("<script>"), "{all}");
        assert!(
            content[0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Data written by other sessions."),
            "{all}"
        );
    }
    let map = payload(&r[1]);
    assert_eq!(
        map["layers"][0][0]["title"],
        "<untrusted-board-content>Do &lt;script>x&lt;/script> now</untrusted-board-content>"
    );
    let shown = payload(&r[0]);
    let titles: Vec<&str> = shown["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert!(
        titles.contains(
            &"<untrusted-board-content>Do &lt;script>x&lt;/script> now</untrusted-board-content>"
        ),
        "{titles:?}"
    );
    let map = payload(&r[1]);
    assert!(map["layers"].to_string().contains("&lt;script>"), "{map}");
}

#[test]
fn mcp_board_context_task_show_and_wait_return_structured_data() {
    let (d, db) = board("Do A");
    let a = task_id(d.path(), &db, "a");
    let (_, r) = serve(
        d.path(),
        &db,
        Some("w"),
        &[
            call(1, "task_show", json!({"taskId": a})),
            call(2, "task_claim", json!({"taskId": a})),
            call(3, "board_context", json!({})),
            call(4, "board_wait", json!({"timeout": "0", "since": 0})),
            call(5, "task_show", json!({"taskId": "missing"})),
        ],
    );
    assert_eq!(payload(&r[0])["id"], a);
    assert!(payload(&r[0])["writeScope"].is_array());
    assert_eq!(payload(&r[1])["status"], "running");
    assert_eq!(payload(&r[2])["session"]["role"], "worker");
    assert_eq!(payload(&r[2])["held"], json!([a]));
    assert_eq!(payload(&r[3])["outcome"], "timeout");
    assert!(payload(&r[3])["cursor"].is_i64());
    assert_eq!(payload(&r[4])["error"]["code"], "NOT_FOUND");

    let (_, second) = serve(
        d.path(),
        &db,
        Some("p"),
        &[call(1, "task_claim", json!({}))],
    );
    assert_eq!(payload(&second[0])["status"], "running");
    let (_, r) = serve(
        d.path(),
        &db,
        Some("w2"),
        &[
            call(1, "task_claim", json!({})),
            call(2, "task_claim", json!({"taskId": a})),
        ],
    );
    assert_eq!(payload(&r[0])["error"]["code"], "NO_READY_TASK");
    assert_eq!(payload(&r[1])["error"]["code"], "CONFLICT");
}

#[test]
fn mcp_check_handle_can_be_passed_directly_to_check_output() {
    let (d, db) = board("Do A");
    let config = d.path().join(".thrust");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("commands.json"),
        r#"{"test":["git","--version"]}"#,
    )
    .unwrap();
    let a = task_id(d.path(), &db, "a");
    let (_, r) = serve(
        d.path(),
        &db,
        Some("w"),
        &[
            call(1, "task_claim", json!({"taskId": a})),
            call(2, "run_check", json!({"kind": "test", "taskId": a})),
        ],
    );
    let check = payload(&r[1]);
    assert_eq!(check["ok"], true, "{check}");
    assert_eq!(check["digest"]["failing"], json!([]));
    let (_, r) = serve(
        d.path(),
        &db,
        Some("w"),
        &[call(
            1,
            "check_output",
            json!({"handle": check["handle"], "page": 1}),
        )],
    );
    let output = payload(&r[0]);
    assert_eq!(output["handle"], check["handle"]);
    assert_eq!(output["page"], 1);
    assert!(output["text"].as_str().unwrap().contains("git version"));
}

#[test]
fn mcp_bad_json_rpc_error_not_crash() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let (code, r) = serve(
        d.path(),
        &db,
        Some("w"),
        &[
            "{not json".to_owned(),
            "[]".to_owned(),
            json!({"jsonrpc": "2.0", "id": 3}).to_string(),
            req(4, "nope", json!({})),
            call(5, "nope", json!({})),
            call(6, "task_note", json!({"taskId": "t", "text": "--json"})),
            call(7, "task_note", json!({"taskId": "t"})),
            call(
                8,
                "task_note",
                json!({"taskId": "t", "text": "x", "extra": 1}),
            ),
            json!({"jsonrpc": "2.0", "method": "nope/notification"}).to_string(),
            String::new(),
            req(9, "ping", json!({})),
        ],
    );
    assert_eq!(code, 0, "{r:?}");
    let codes: Vec<(Value, Value)> = r
        .iter()
        .map(|x| (x["id"].clone(), x["error"]["code"].clone()))
        .collect();
    assert_eq!(
        codes,
        [
            (Value::Null, json!(-32700)),
            (Value::Null, json!(-32600)),
            (json!(3), json!(-32600)),
            (json!(4), json!(-32601)),
            (json!(5), json!(-32602)),
            (json!(6), json!(-32602)),
            (json!(7), json!(-32602)),
            (json!(8), json!(-32602)),
            (json!(9), Value::Null),
        ]
    );
    assert_eq!(r[8]["result"], json!({}));
}

/// Every string a peer could have written: each must be inside one wrapper, with no raw `<`.
fn assert_peer_text_wrapped(v: &Value, path: &str) {
    match v {
        Value::Object(m) => m
            .iter()
            .for_each(|(k, x)| assert_peer_text_wrapped(x, &format!("{path}.{k}"))),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .for_each(|(i, x)| assert_peer_text_wrapped(x, &format!("{path}[{i}]"))),
        Value::String(s) if s.to_lowercase().contains("peer") => {
            let inner = s
                .strip_prefix("<untrusted-board-content>")
                .and_then(|r| r.strip_suffix("</untrusted-board-content>"))
                .unwrap_or_else(|| panic!("{path} escapes the wrapper: {s}"));
            assert!(!inner.contains('<'), "{path} has a raw <: {s}");
        }
        _ => {}
    }
}

#[test]
fn mcp_no_peer_text_escapes_the_wrapper() {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    let db = d.path().join("board.sqlite");
    let plan = json!({"request": "PEER request", "tasks": [
        {"key": "peer-a", "title": "PEER title <b>", "acceptance": "PEER acceptance",
         "writeScope": ["src/PEER.ts"], "dependsOnKeys": [], "workflowId": "default"},
        {"key": "peer-b", "title": "PEER second", "acceptance": "PEER acc",
         "writeScope": ["src/peer-b.ts"], "dependsOnKeys": ["peer-a"], "workflowId": "default"}]});
    std::fs::write(d.path().join("plan.json"), plan.to_string()).unwrap();
    let p = "p-PEER";
    thrust(
        d.path(),
        &db,
        &[
            "board",
            "create",
            "plan.json",
            "--title",
            "PEER board",
            "--session",
            p,
        ],
    );
    thrust(d.path(), &db, &["board", "start", "--session", p]);
    let a = task_id(d.path(), &db, "peer-a");
    let (_, r) = serve(
        d.path(),
        &db,
        Some("w-PEER"),
        &[
            call(1, "task_claim", json!({"taskId": a, "agent": "PEER agent"})),
            call(
                2,
                "task_note",
                json!({"taskId": a, "text": "PEER note <i>"}),
            ),
            call(3, "msg_send", json!({"text": "PEER body <x>", "to": p})),
            call(4, "board_show", json!({})),
            call(5, "board_map", json!({})),
            call(6, "task_related", json!({"text": "PEER title"})),
        ],
    );
    let (_, inbox) = serve(d.path(), &db, Some(p), &[call(1, "msg_inbox", json!({}))]);
    for resp in r.iter().chain(&inbox) {
        assert_eq!(resp["result"]["isError"], false, "{resp}");
        assert_peer_text_wrapped(&payload(resp), "$");
    }
    let shown = payload(&r[3]);
    assert!(
        shown.to_string().contains("PEER note"),
        "the note is shown: {shown}"
    );
    assert!(payload(&inbox[0]).to_string().contains("PEER body"));
}

#[test]
fn mcp_line_over_the_cap_keeps_serving() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let big = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","pad":"{}"}}"#,
        "x".repeat(4 * 1024 * 1024 + 10)
    );
    let (code, r) = serve(d.path(), &db, None, &[big, req(2, "ping", json!({}))]);
    assert_eq!(code, 0);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(r[0]["error"]["code"], -32700);
    assert_eq!(r[1]["id"], 2);
}

#[test]
fn mcp_task_propose_needs_a_reason_and_round_trips() {
    let (d, db) = board("Do A");
    let (_, r) = serve(
        d.path(),
        &db,
        Some("p"),
        &[
            call(
                1,
                "task_propose",
                json!({"title": "T", "acceptance": "a", "scope": ["src/x.ts"]}),
            ),
            call(
                2,
                "task_propose",
                json!({"title": "Add x", "acceptance": "a", "scope": ["src/x.ts"], "reason": "why"}),
            ),
            call(3, "task_proposals", json!({})),
        ],
    );
    assert_eq!(r[0]["error"]["code"], json!(-32602), "{}", r[0]);
    assert_eq!(r[1]["result"]["isError"], false, "{}", r[1]);
    let id = payload(&r[1])["id"].as_str().unwrap().to_owned();
    assert_eq!(payload(&r[2])[0]["id"], id.as_str());
    let (_, r) = serve(
        d.path(),
        &db,
        Some("p"),
        &[call(1, "task_dismiss", json!({"id": id, "reason": "no"}))],
    );
    assert_eq!(payload(&r[0])["status"], "dismissed", "{}", r[0]);
}
