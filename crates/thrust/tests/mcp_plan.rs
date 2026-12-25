//! The planner's MCP tools over stdio (spec 2026-12-15 planner, section 7): each takes a plan as
//! a JSON value, returns the CLI's `--json` shape and passes the CLI's role rules. Each test pipes
//! a whole session into `thrust mcp`, closes stdin and reads every response line, as `mcp.rs`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[path = "common/machine.rs"]
mod machine;

const OPEN: &str = "<untrusted-board-content>";
const CLOSE: &str = "</untrusted-board-content>";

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
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "thrust {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn thrust_json(cwd: &Path, db: &Path, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    serde_json::from_str(&thrust(cwd, db, &a)).unwrap()
}

/// A repo with one committed source file; the DB lives in it.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(d.path().join("src")).unwrap();
    std::fs::write(d.path().join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git(d.path(), &["add", "."]);
    git(d.path(), &["commit", "-q", "-m", "init"]);
    let db = d.path().join("db").join("board.sqlite");
    (d, db)
}

fn task(key: &str, scope: &str) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "works",
           "writeScope": [scope], "dependsOnKeys": [], "workflowId": "default"})
}

/// A deferred task with criteria c1, c2 and an estimate.
fn deferred(key: &str) -> Value {
    let mut t = task(key, &format!("src/{key}/**"));
    t["criteria"] = json!([
        {"id": "c1", "text": "one", "test": "cargo test one"},
        {"id": "c2", "text": "two", "test": "cargo test two"}
    ]);
    t["expand"] = json!({"mode": "deferred", "reason": "too big to plan now"});
    t["estimate"] = json!({"low": 30, "mode": 60, "high": 90});
    t
}

/// A running shared board made by planner `p` from `tasks`; returns its `board show --json`.
fn board(cwd: &Path, db: &Path, tasks: Vec<Value>) -> Value {
    let plan = json!({"request": "demo", "tasks": tasks});
    std::fs::write(cwd.join("plan.json"), plan.to_string()).unwrap();
    let v = thrust_json(cwd, db, &["board", "create", "plan.json", "--session", "p"]);
    let id = v["board"]["id"].as_str().unwrap().to_owned();
    let start = ["board", "start", "--board", &id, "--session", "p"];
    thrust_json(cwd, db, &start)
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

/// Runs one server over `lines`; returns every response.
fn serve(cwd: &Path, db: &Path, session: Option<&str>, lines: &[String]) -> Vec<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.arg("mcp")
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `plan_route` and `plan_apply` route, and routing reads the host's free memory.
    machine::pin_machine(&mut cmd);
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
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let r: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    assert_eq!(r.len(), lines.len(), "{r:?}");
    r
}

fn call(id: i64, tool: &str, args: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
           "params": {"name": tool, "arguments": args}})
    .to_string()
}

/// One tool call on its own server.
fn tool(cwd: &Path, db: &Path, session: Option<&str>, name: &str, args: Value) -> Value {
    serve(cwd, db, session, &[call(1, name, args)]).remove(0)
}

fn is_error(resp: &Value) -> bool {
    resp["result"]["isError"].as_bool().unwrap()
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

/// Every text item of a result, joined.
fn text(resp: &Value) -> String {
    if let Some(error) = resp["result"].pointer("/structuredContent/error") {
        assert_eq!(resp["result"]["content"], json!([]));
        return format!(
            "{}: {}\n{}",
            error["code"].as_str().unwrap(),
            error["message"].as_str().unwrap(),
            error["details"]
        );
    }
    resp["result"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A guarded string without its untrusted markers.
fn plain(v: &Value) -> String {
    let s = v.as_str().unwrap_or_else(|| panic!("not a string: {v}"));
    s.strip_prefix(OPEN)
        .and_then(|s| s.strip_suffix(CLOSE))
        .unwrap_or(s)
        .to_owned()
}

#[test]
fn map_arch_and_plan_prompt_run_without_a_session() {
    let (d, db) = repo();
    let r = serve(
        d.path(),
        &db,
        None,
        &[
            call(1, "map_arch", json!({"budget": 2000})),
            call(
                2,
                "plan_prompt",
                json!({"request": "add a <cache>", "noIntake": true}),
            ),
            call(3, "map_arch", json!({"budget": "x"})),
        ],
    );
    assert!(!is_error(&r[0]), "{}", r[0]);
    let map = payload(&r[0]);
    assert!(map["modules"].is_array(), "{map}");
    assert!(plain(&map["markdown"]).contains("src/lib.rs"), "{map}");

    assert!(!is_error(&r[1]), "{}", r[1]);
    let brief = payload(&r[1]);
    // The request is another session's text: wrapped, with `<` escaped.
    assert_eq!(
        brief["request"],
        format!("{OPEN}add a &lt;cache>{CLOSE}"),
        "{brief}"
    );
    assert!(brief["rules"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(brief["intake"].is_null());

    assert!(is_error(&r[2]));
    assert!(text(&r[2]).starts_with("INVALID"), "{}", r[2]);
}

#[test]
fn lint_repair_and_route_take_the_plan_as_json() {
    let (d, db) = repo();
    let mut bad = task("a", "src/a.rs");
    bad["criteria"] = json!([{"id": "c1", "text": "it works", "test": null}]);
    let broken = json!({"request": "demo", "title": "Demo", "check": ["git", "--version"], "tasks": [
        {"key": "Api Task", "title": "Api", "acceptance": "w", "writeScope": ["src\\api.rs"],
         "dependsOnKeys": ["ghost"], "workflowId": "default"},
        {"key": "web", "title": "Web", "acceptance": "w", "writeScope": ["./web//index.ts"],
         "dependsOnKeys": ["Api Task"], "workflowId": "default"}]});
    let r = serve(
        d.path(),
        &db,
        None,
        &[
            call(1, "plan_lint", json!({"plan": [bad]})),
            call(2, "plan_lint", json!({"plan": [task("a", "src/a.rs")]})),
            call(3, "plan_repair", json!({"plan": broken})),
            call(4, "plan_lint", json!({"plan": {"tasks": "nope"}})),
            call(
                5,
                "plan_lint",
                json!({"plan": {"tasks": [{"key": "broken"}]}}),
            ),
        ],
    );
    // Lint: an error lint is an error result, in the CLI's shape.
    assert!(is_error(&r[0]));
    let v = payload(&r[0]);
    assert_eq!(v["ok"], false);
    assert_eq!(v["errors"], 1);
    assert_eq!(v["lints"][0]["code"], "CRITERION_WITHOUT_TEST");
    assert!(!is_error(&r[1]), "{}", r[1]);
    assert_eq!(payload(&r[1])["ok"], true);
    assert!(!db.exists(), "plan lint and repair never create the DB");

    // Repair: the repaired plan comes back unwrapped, ready for the next tool; the fixes are
    // guarded.
    assert!(!is_error(&r[2]), "{}", r[2]);
    let v = payload(&r[2]);
    assert_eq!(v["check"]["ok"], true);
    assert_eq!(v["written"], false);
    let fixes = v["fixes"].as_array().unwrap();
    assert!(!fixes.is_empty());
    assert!(fixes[0]["what"].as_str().unwrap().starts_with(OPEN));
    assert_eq!(v["plan"]["tasks"][0]["key"], "api-task");
    assert_eq!(v["plan"]["tasks"][0]["writeScope"], json!(["src/api.rs"]));
    assert_eq!(v["plan"]["tasks"][1]["dependsOnKeys"], json!(["api-task"]));
    let repaired = v["plan"].clone();
    assert_eq!(repaired["title"], "Demo");
    assert_eq!(repaired["check"], json!(["git", "--version"]));

    // A plan the parser refuses names `plan`, inside the untrusted block.
    assert!(is_error(&r[3]));
    let t = text(&r[3]);
    assert!(t.starts_with("INVALID: the board refused this call"), "{t}");
    assert!(t.contains(OPEN), "{t}");
    assert_eq!(payload(&r[3])["error"]["path"], "plan.tasks");
    assert_eq!(payload(&r[4])["error"]["path"], "plan.tasks.0.title");
    assert_eq!(plain(&payload(&r[4])["error"]["taskKey"]), "broken");

    // Route refuses the broken plan with its problems, as the CLI does.
    let route = tool(d.path(), &db, None, "plan_route", json!({"plan": broken}));
    assert!(is_error(&route));
    assert!(text(&route).contains("run plan repair"), "{route}");

    let r = serve(
        d.path(),
        &db,
        None,
        &[
            call(
                1,
                "plan_route",
                json!({"plan": repaired, "runs": 200, "seed": 7, "workersMax": 2}),
            ),
            call(2, "plan_route", json!({"plan": repaired, "workersMax": 0})),
            call(3, "plan_route", json!({"plan": repaired, "extra": 1})),
        ],
    );
    assert!(!is_error(&r[0]), "{}", r[0]);
    let v = payload(&r[0]);
    assert!(v["route"].is_object() || v["route"].is_string(), "{v}");
    assert!(v["boards"].as_array().unwrap().len() <= 2, "{v}");
    assert!(v["estimates"].is_object(), "{v}");
    assert_eq!(v["arch_map"], true, "route builds the map: {v}");
    assert!(is_error(&r[1]));
    assert!(text(&r[1]).contains("workersMax must be 1 to"), "{}", r[1]);
    assert!(is_error(&r[2]));
    assert!(text(&r[2]).contains("unknown argument extra"), "{}", r[2]);
}

#[test]
fn plan_repair_follows_the_role_gate() {
    let (d, db) = repo();
    let b = board(d.path(), &db, vec![task("a", "src/a/**")]);
    let a = task_id(&b, "a");
    thrust(d.path(), &db, &["task", "claim", &a, "--session", "w"]);
    let plan = json!([task("x", "src/x.rs")]);
    let r = serve(
        d.path(),
        &db,
        Some("w"),
        &[
            call(1, "plan_repair", json!({"plan": plan})),
            call(2, "plan_lint", json!({"plan": plan})),
        ],
    );
    // `plan repair` is not a worker command in the CLI's gate; `plan lint` is.
    assert!(is_error(&r[0]));
    assert!(text(&r[0]).starts_with("FORBIDDEN"), "{}", r[0]);
    assert!(!is_error(&r[1]), "{}", r[1]);
    // The planner may repair.
    let args = json!({"plan": plan});
    let r = tool(d.path(), &db, Some("p"), "plan_repair", args);
    assert!(!is_error(&r), "{r}");
}

#[test]
fn plan_apply_lists_the_commands_then_runs_them_with_yes() {
    let (d, db) = repo();
    let plan = json!({"request": "demo", "tasks": [task("a", "src/a/**"), task("b", "src/b/**")]});
    let args = json!({"plan": plan});
    let r = tool(d.path(), &db, Some("p"), "plan_apply", args);
    assert!(!is_error(&r), "{r}");
    let v = payload(&r);
    assert_eq!(plain(&v["target"]), "new");
    assert_eq!(v["applied"], false);
    let file = PathBuf::from(plain(&v["file"]));
    let plans = db.parent().unwrap().join("plans");
    assert!(file.starts_with(&plans), "{}", file.display());
    assert!(!file.exists(), "removed once the command finished");
    let argv = &v["argv"][0];
    assert_eq!(plain(&argv[0]), "board");
    assert_eq!(plain(&argv[1]), "create");
    assert!(v["commands"].as_array().unwrap().len() == 1, "{v}");

    let r = tool(
        d.path(),
        &db,
        Some("p"),
        "plan_apply",
        json!({"plan": plan, "yes": true}),
    );
    assert!(!is_error(&r), "{r}");
    let v = payload(&r);
    assert_eq!(v["applied"], true);
    assert_eq!(v["results"].as_array().unwrap().len(), 1);
    let shown = thrust_json(d.path(), &db, &["board", "show"]);
    assert!(!shown["tasks"].as_array().unwrap().is_empty(), "{shown}");

    // A refused plan writes nothing.
    let before = std::fs::read_dir(&plans).unwrap().count();
    let args = json!({"plan": {"x": 1}});
    let r = tool(d.path(), &db, Some("p"), "plan_apply", args);
    assert!(is_error(&r));
    assert_eq!(std::fs::read_dir(&plans).unwrap().count(), before);
}

#[test]
fn plan_apply_cleans_up_its_files() {
    let (d, db) = repo();
    let plans = db.parent().unwrap().join("plans");
    let left = || -> Vec<PathBuf> {
        std::fs::read_dir(&plans)
            .map(|r| r.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    };
    let b = board(d.path(), &db, vec![task("a", "src/a/**")]);
    let id = b["board"]["id"].as_str().unwrap().to_owned();
    let add = json!({"request": "more", "tasks": [task("c", "src/c/**")]});

    // A preview: `plan apply` writes the add op next to the plan; both are gone afterwards.
    let r = tool(
        d.path(),
        &db,
        Some("p"),
        "plan_apply",
        json!({"plan": add, "board": id}),
    );
    assert!(!is_error(&r), "{r}");
    let v = payload(&r);
    assert_eq!(plain(&v["target"]), "add");
    let file = PathBuf::from(plain(&v["file"]));
    assert!(file.to_string_lossy().ends_with(".apply.json"), "{v}");
    assert!(file.starts_with(&plans), "{}", file.display());
    assert!(!file.exists());
    assert_eq!(left(), Vec::<PathBuf>::new());

    // Applied: the same, and the task is on the board.
    let r = tool(
        d.path(),
        &db,
        Some("p"),
        "plan_apply",
        json!({"plan": add, "board": id, "yes": true}),
    );
    assert!(!is_error(&r), "{r}");
    assert_eq!(payload(&r)["applied"], true);
    assert_eq!(left(), Vec::<PathBuf>::new());
    let shown = thrust_json(d.path(), &db, &["board", "show", "--board", &id]);
    assert_eq!(shown["tasks"].as_array().unwrap().len(), 2, "{shown}");

    // A command that fails after the plan was written removes it too.
    let r = tool(
        d.path(),
        &db,
        Some("p"),
        "plan_apply",
        json!({"plan": add, "board": "b_nope", "yes": true}),
    );
    assert!(is_error(&r), "{r}");
    assert_eq!(left(), Vec::<PathBuf>::new());
}

#[test]
fn decision_raise_list_args_pass_each_item() {
    let (d, db) = repo();
    let b = board(d.path(), &db, vec![task("a", "src/a/**")]);
    let a = task_id(&b, "a");
    // An option may hold a comma: it is one flag value, not a list to split.
    let raise = json!({"task": a, "question": "Where do sessions live?",
                       "options": ["sqlite", "files, one per session"],
                       "touches": ["src/a/store.rs", "Cargo.toml"]});
    let r = tool(d.path(), &db, Some("p"), "decision_raise", raise);
    assert!(!is_error(&r), "{r}");
    let v = payload(&r);
    let options: Vec<String> = v["decision"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(plain)
        .collect();
    assert_eq!(options, ["sqlite", "files, one per session"], "{v}");

    let all = thrust_json(d.path(), &db, &["decision", "ls", "--status", "all"]);
    let recorded = &all.as_array().unwrap()[0]["options"];
    assert_eq!(
        recorded,
        &json!(["sqlite", "files, one per session"]),
        "{all}"
    );
}

#[test]
fn reeval_and_decisions_follow_the_cli_role_rules() {
    let (d, db) = repo();
    let b = board(
        d.path(),
        &db,
        vec![task("a", "src/a/**"), task("b", "src/b/**")],
    );
    let (a, bt) = (task_id(&b, "a"), task_id(&b, "b"));
    thrust(d.path(), &db, &["task", "claim", &a, "--session", "w"]);
    let raise = json!({"task": bt, "question": "Add a JSON crate?",
                       "options": ["serde_json", "none"], "touches": ["Cargo.toml"]});
    let r = serve(
        d.path(),
        &db,
        None,
        &[
            call(1, "plan_reeval", json!({})),
            call(2, "plan_reeval", json!({"apply": true})),
            call(3, "decision_raise", raise.clone()),
            call(4, "decision_ls", json!({})),
        ],
    );
    assert!(!is_error(&r[0]), "{}", r[0]);
    let v = payload(&r[0]);
    assert!(v["generation"].is_number(), "{v}");
    assert_eq!(v["applied"], false);
    for i in [1, 2] {
        assert!(is_error(&r[i]));
        assert!(text(&r[i]).contains("no session"), "{}", r[i]);
    }
    assert_eq!(payload(&r[3]), json!([]));

    // The planner raises: a two-way choice with no default is flagged.
    let r = tool(d.path(), &db, Some("p"), "decision_raise", raise);
    assert!(!is_error(&r), "{r}");
    let v = payload(&r);
    assert_eq!(plain(&v["outcome"]), "flagged");
    let id = v["decision"]["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("d_"), "{id}");

    // A worker never answers; the planner does.
    let answer = json!({"id": id, "choice": "none", "why": "no new crates"});
    let r = tool(d.path(), &db, Some("w"), "decision_answer", answer.clone());
    assert!(is_error(&r));
    assert!(text(&r).starts_with("FORBIDDEN"), "{r}");
    let r = serve(
        d.path(),
        &db,
        Some("p"),
        &[
            call(1, "decision_answer", answer),
            call(2, "decision_ls", json!({"status": "all"})),
            call(3, "plan_reeval", json!({"apply": true})),
        ],
    );
    assert!(!is_error(&r[0]), "{}", r[0]);
    let v = payload(&r[0]);
    assert_eq!(v["status"], "answered");
    assert_eq!(plain(&v["answer"]), "none");
    let all = payload(&r[1]);
    assert_eq!(all.as_array().unwrap().len(), 1);
    assert!(!is_error(&r[2]), "{}", r[2]);
    assert_eq!(payload(&r[2])["applied"], true);
    // A worker may not apply a re-evaluation.
    let args = json!({"apply": true});
    let r = tool(d.path(), &db, Some("w"), "plan_reeval", args);
    assert!(is_error(&r));
    assert!(text(&r).starts_with("FORBIDDEN"), "{r}");
}

#[test]
fn plan_subplan_accepts_rejects_and_names_the_nesting() {
    let (d, db) = repo();
    let b = board(d.path(), &db, vec![deferred("big"), deferred("huge")]);
    let (big, huge) = (task_id(&b, "big"), task_id(&b, "huge"));
    thrust(d.path(), &db, &["task", "claim", &big, "--session", "w"]);
    thrust(d.path(), &db, &["task", "claim", &huge, "--session", "w2"]);
    let mut one = task("one", "src/big/one/**");
    one["covers"] = json!(["c1"]);
    let mut two = task("two", "src/big/two/**");
    two["covers"] = json!(["c2"]);
    let children = json!([one, two]);

    let r = tool(
        d.path(),
        &db,
        None,
        "plan_subplan",
        json!({"taskId": big, "plan": children}),
    );
    assert!(is_error(&r));
    assert!(text(&r).contains("no session"), "{r}");
    // Only the holder submits.
    let r = tool(
        d.path(),
        &db,
        Some("w2"),
        "plan_subplan",
        json!({"taskId": big, "plan": children}),
    );
    assert!(is_error(&r));
    assert!(text(&r).starts_with("FORBIDDEN"), "{r}");

    let r = tool(
        d.path(),
        &db,
        Some("w"),
        "plan_subplan",
        json!({"taskId": big, "plan": children}),
    );
    assert!(!is_error(&r), "{r}");
    let v = payload(&r);
    assert_eq!(plain(&v["outcome"]), "accepted");
    assert_eq!(v["taskId"], big);
    let cb = &v["board"]["board"];
    assert!(cb["id"].as_str().unwrap().starts_with("b_"), "{cb}");
    assert_eq!(plain(&cb["parentTaskId"]), big);
    assert_eq!(cb["depth"], 1);
    assert_eq!(v["board"]["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(v["issues"], json!([]));

    // `two` writes outside src/huge/ and c2 is not covered: rejected, an error result.
    let mut stray = task("two", "src/elsewhere/**");
    stray["covers"] = json!([]);
    let mut first = task("one", "src/huge/one/**");
    first["covers"] = json!(["c1"]);
    let r = tool(
        d.path(),
        &db,
        Some("w2"),
        "plan_subplan",
        json!({"taskId": huge, "plan": [first, stray]}),
    );
    assert!(is_error(&r));
    let v = payload(&r);
    assert_eq!(plain(&v["outcome"]), "rejected");
    assert!(v.get("board").is_none());
    let codes: Vec<String> = v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| plain(&i["code"]))
        .collect();
    assert_eq!(codes, ["CRITERIA_NOT_CONSERVED", "SCOPE_ESCAPES"]);
}

#[test]
fn an_invalid_structure_file_fails_the_plan_lint_tool() {
    let (d, db) = repo();
    std::fs::create_dir_all(d.path().join(".thrust")).unwrap();
    std::fs::write(
        d.path().join(".thrust/structure.json"),
        r#"{"version":1,"limits":{"fileLines":0}}"#,
    )
    .unwrap();
    let args = json!({"plan": [task("a", "src/lib.rs")]});
    let r = tool(d.path(), &db, None, "plan_lint", args);
    assert!(is_error(&r), "{r}");
    assert!(text(&r).contains("limits.fileLines"), "{r}");
    assert!(!db.exists(), "plan lint never creates the DB");
}

#[test]
fn the_plan_lint_tool_reads_the_structure_guide_against_the_map() {
    let (d, db) = repo();
    let huge = "pub fn a() {}\n".repeat(20_000);
    std::fs::create_dir_all(d.path().join("tools")).unwrap();
    std::fs::write(d.path().join("tools/big.rs"), huge).unwrap();
    git(d.path(), &["add", "tools"]);
    git(d.path(), &["commit", "-q", "-m", "big"]);
    std::fs::create_dir_all(d.path().join(".thrust")).unwrap();
    std::fs::write(
        d.path().join(".thrust/structure.json"),
        r#"{"version":1,"mode":"block","limits":{"fileLines":10},"areas":[{"path":"src/**"}]}"#,
    )
    .unwrap();
    thrust(d.path(), &db, &["map", "arch", "--json"]);
    let mut t = task("a", "tools/big.rs");
    t["writeScope"] = json!(["tools/big.rs", "tools/new.rs"]);
    let r = tool(d.path(), &db, None, "plan_lint", json!({"plan": [t]}));
    let v = payload(&r);
    let of = |code: &str| {
        let lints = v["lints"].as_array().unwrap().iter();
        lints
            .filter(|l| l["code"] == code)
            .map(|l| l["message"].to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(of("FILE_TOO_LARGE").len(), 1, "{r}");
    let misplaced = of("MISPLACED_FILE");
    assert_eq!(misplaced.len(), 1, "{r}");
    assert!(misplaced[0].contains("tools/new.rs"), "{r}");
}
