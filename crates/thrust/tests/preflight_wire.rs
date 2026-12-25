//! Preflight at `plan apply` and `board start`: the verdict and findings in the preview, a
//! refusal on a block the repo's lint policy asks for unless `--override` names every blocking
//! code (recorded as `board.override`), and the `plan.forecast` event `board report` reads.

mod gitrepo;
#[path = "common/machine.rs"]
mod machine;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::rusqlite::Connection;

use gitrepo::{Repo, write};

const CODE: &str = "CRITERION_WITHOUT_TEST";

fn db_of(repo: &Repo) -> PathBuf {
    repo.dir.path().join("board.sqlite")
}

fn run(repo: &Repo, args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db_of(repo))
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .env_remove("THRUST_PREFLIGHT_CONTEXT_CAP");
    // `plan apply` routes, and routing reads the host's free memory.
    let out = machine::pin_machine(&mut cmd).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn json_of(repo: &Repo, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = run(repo, &a);
    assert_eq!(code, 0, "thrust {a:?}: {out}{err}");
    serde_json::from_str(&out).unwrap()
}

/// A two-task plan outside the repo: `a` has a criterion without a test (an error lint), and
/// `wide` is a wave-0 task over nine files (an advisory context finding).
fn plan_file(repo: &Repo) -> String {
    let wide: Vec<String> = (0..9).map(|i| format!("src/w/{i}.txt")).collect();
    let plan = json!({"request": "r", "tasks": [
        {"key": "a", "title": "Task a", "acceptance": "do a", "writeScope": ["src/a/**"],
         "dependsOnKeys": [], "workflowId": "default", "tier": "cheap",
         "criteria": [{"id": "c1", "text": "a works", "test": " "}]},
        {"key": "wide", "title": "Task wide", "acceptance": "do wide", "writeScope": wide,
         "dependsOnKeys": [], "workflowId": "default", "tier": "cheap",
         "criteria": [{"id": "c1", "text": "wide works", "test": "cargo test"}]}
    ]});
    let path = repo.dir.path().join("plan.json");
    std::fs::write(&path, plan.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

fn block_policy(repo: &Repo) {
    write(
        &repo.root,
        ".thrust/lint-policy.json",
        &json!({"block": [CODE]}).to_string(),
    );
}

fn events(repo: &Repo, board: &str, kind: &str) -> Vec<Value> {
    let c = Connection::open(db_of(repo)).unwrap();
    let mut st = c
        .prepare("SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2 ORDER BY seq")
        .unwrap();
    st.query_map([board, kind], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
        .collect()
}

fn codes(v: &Value) -> Vec<String> {
    v["preflight"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].to_string())
        .collect()
}

#[test]
fn keep_tasks_applies_the_original_graph_as_a_one_worker_board() {
    let repo = Repo::new();
    let file = plan_file(&repo);
    let mut plan: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    plan["tasks"][1]["dependsOnKeys"] = json!(["a"]);
    std::fs::write(&file, plan.to_string()).unwrap();
    let legacy = json_of(&repo, &["plan", "apply", &file]);
    assert_eq!(legacy["route"], "single", "{legacy}");
    let kept = json_of(&repo, &["plan", "apply", &file, "--keep-tasks", "--yes"]);
    assert_eq!(kept["route"], "board", "{kept}");
    assert_eq!(kept["tasks"], json!(["a", "wide"]), "{kept}");
    assert_eq!(kept["forecast"]["workers"], 1, "{kept}");
    assert_eq!(
        kept["results"][0]["tasks"][1]["dependsOn"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{kept}"
    );
}

#[test]
fn apply_without_a_policy_warns_and_records_the_forecast() {
    let repo = Repo::new();
    let plan = plan_file(&repo);
    let v = json_of(&repo, &["plan", "apply", &plan]);
    assert_eq!(v["preflight"]["verdict"], "warn", "{v}");
    assert_eq!(v["preflight"]["blocking"], json!([]));
    let c = codes(&v);
    assert!(c.iter().any(|c| c.contains(CODE)), "{c:?}");
    assert!(c.iter().any(|c| c.contains("WaveZeroTooBig")), "{c:?}");
    assert!(c.iter().any(|c| c.contains("NoFastCheck")), "{c:?}");
    let (_, text, _) = run(&repo, &["plan", "apply", &plan]);
    assert!(text.contains("preflight: warn"), "{text}");
    assert!(text.contains("advice WAVE_ZERO_TOO_BIG"), "{text}");

    let v = json_of(&repo, &["plan", "apply", &plan, "--yes"]);
    assert_eq!(v["applied"], true, "{v}");
    let board = v["results"][0]["board"]["id"].as_str().unwrap().to_owned();
    let f = events(&repo, &board, "plan.forecast");
    assert_eq!(f.len(), 1, "{f:?}");
    let (p50, p80) = (f[0]["p50"].as_f64().unwrap(), f[0]["p80"].as_f64().unwrap());
    assert!(p50 > 0.0 && p80 >= p50, "{f:?}");
    assert_eq!(f[0], v["forecast"]);
    assert!(events(&repo, &board, "board.override").is_empty());

    // board report compares the recorded forecast (minutes) with the measured wall.
    let r = json_of(&repo, &["board", "report", "--board", &board]);
    let got = r["forecast"]["p50Min"].as_f64().unwrap();
    assert!((got - p50).abs() < 0.01, "{} vs {p50}", r["forecast"]);
}

#[test]
fn a_policy_block_refuses_apply_yes_unless_overridden() {
    let repo = Repo::new();
    let plan = plan_file(&repo);
    block_policy(&repo);

    // The preview still runs and shows the block.
    let v = json_of(&repo, &["plan", "apply", &plan]);
    assert_eq!(v["preflight"]["verdict"], "block", "{v}");
    assert_eq!(v["preflight"]["blocking"], json!([CODE]));
    let (code, text, _) = run(&repo, &["plan", "apply", &plan]);
    assert_eq!(code, 0);
    assert!(text.contains(&format!("--override {CODE}")), "{text}");

    let (code, out, err) = run(&repo, &["plan", "apply", &plan, "--yes"]);
    assert_ne!(code, 0, "{out}");
    assert!(err.contains(&format!("--override {CODE}")), "{err}");
    let list = json_of(&repo, &["board", "list"]);
    assert_eq!(list, json!([]), "nothing was created: {list}");

    // A wrong override is not enough.
    let (code, _, err) = run(
        &repo,
        &["plan", "apply", &plan, "--yes", "--override", "NO_CRITERIA"],
    );
    assert_ne!(code, 0);
    assert!(err.contains(CODE), "{err}");

    let v = json_of(
        &repo,
        &[
            "plan",
            "apply",
            &plan,
            "--yes",
            "--override",
            "criterion_without_test",
        ],
    );
    assert_eq!(v["applied"], true, "{v}");
    let board = v["results"][0]["board"]["id"].as_str().unwrap().to_owned();
    let o = events(&repo, &board, "board.override");
    assert_eq!(o.len(), 1, "{o:?}");
    assert_eq!(o[0]["codes"], json!([CODE]));
    assert_eq!(o[0]["via"], "plan.apply");
    assert_eq!(events(&repo, &board, "plan.forecast").len(), 1);
}

#[test]
fn board_start_runs_preflight_first() {
    let repo = Repo::new();
    let plan = plan_file(&repo);
    let v = json_of(&repo, &["board", "create", &plan]);
    let board = v["board"]["id"].as_str().unwrap().to_owned();
    block_policy(&repo);

    let (code, _, err) = run(&repo, &["board", "start", "--board", &board]);
    assert_ne!(code, 0);
    assert!(err.contains("preflight blocks board start"), "{err}");
    let v = json_of(&repo, &["board", "show", "--board", &board]);
    assert_ne!(v["board"]["status"], "running", "{v}");

    let v = json_of(
        &repo,
        &["board", "start", "--board", &board, "--override", CODE],
    );
    assert_eq!(v["board"]["status"], "running", "{v}");
    let o = events(&repo, &board, "board.override");
    assert_eq!(o.len(), 1, "{o:?}");
    assert_eq!(o[0]["via"], "board.start");

    // Without a policy nothing blocks: a second board starts plainly.
    std::fs::remove_file(repo.root.join(".thrust/lint-policy.json")).unwrap();
    let v = json_of(&repo, &["board", "create", &plan]);
    let other = v["board"]["id"].as_str().unwrap().to_owned();
    let v = json_of(&repo, &["board", "start", "--board", &other]);
    assert_eq!(v["board"]["status"], "running");
    assert!(events(&repo, &other, "board.override").is_empty());
}

#[test]
fn board_start_fails_on_an_invalid_structure_file() {
    let repo = Repo::new();
    let plan = plan_file(&repo);
    let v = json_of(&repo, &["board", "create", &plan]);
    let board = v["board"]["id"].as_str().unwrap().to_owned();
    write(
        &repo.root,
        ".thrust/structure.json",
        r#"{"version":1,"limits":{"fileLines":0}}"#,
    );
    let (code, _, err) = run(&repo, &["board", "start", "--board", &board]);
    assert_ne!(code, 0);
    assert!(err.contains("limits.fileLines"), "{err}");
}
