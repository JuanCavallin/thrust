//! Learned needed pairs: scope misses (a widened scope, a follow-up task, a gate refusal) and
//! git co-change pairs go into `.thrust/learned.json` with `plan lint --write`, sorted and
//! stable, and `plan lint` suggests the needed path (`LEARNED_PAIR`, a warning) for a scope that
//! has the one and lacks the other.

mod gitrepo;

use std::path::PathBuf;
use std::process::Command;

use gitrepo::{Repo, commit_all, write};
use serde_json::{Value, json};

fn db_of(repo: &Repo) -> PathBuf {
    repo.dir.path().join("board.sqlite")
}

fn run(repo: &Repo, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db_of(repo))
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

fn json_of(repo: &Repo, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = run(repo, &a);
    assert!(code == 0 || code == 1, "thrust {a:?}: {out}{err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}{err}"))
}

fn task(key: &str, scope: &[&str]) -> Value {
    json!({"key": key, "title": format!("Task {key}"), "acceptance": format!("do {key}"),
        "writeScope": scope, "dependsOnKeys": [], "workflowId": "default",
        "criteria": [{"id": "c1", "text": "works", "test": "cargo test"}]})
}

fn plan_file(repo: &Repo, name: &str, tasks: Vec<Value>) -> String {
    let path = repo.dir.path().join(name);
    std::fs::write(&path, json!({"request": "r", "tasks": tasks}).to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

fn learned_pairs(v: &Value) -> Vec<(String, String)> {
    v["lints"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["code"] == "LEARNED_PAIR")
        .map(|l| {
            (
                l["keys"][0].as_str().unwrap().to_owned(),
                l["message"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn scope_misses_are_learned_and_suggested_by_lint() {
    let repo = Repo::new();
    let board_plan = plan_file(
        &repo,
        "board.json",
        vec![task("a", &["src/a/a.txt"]), task("b", &["src/b/**"])],
    );
    let b = json_of(
        &repo,
        &["board", "create", &board_plan, "--session", "planner"],
    );
    let board = b["board"]["id"].as_str().unwrap().to_owned();
    let id = |key: &str| {
        b["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["key"] == key)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    json_of(&repo, &["board", "start", "--board", &board]);
    // 1. A running task's widened scope: it needed src/lib.rs.
    json_of(&repo, &["task", "claim", &id("a"), "--session", "v"]);
    json_of(
        &repo,
        &[
            "task",
            "update",
            &id("a"),
            "--scope",
            "src/a/a.txt,src/lib.rs",
        ],
    );
    // 2. A follow-up task proposed from task b: it needed docs/b.md.
    json_of(&repo, &["task", "claim", &id("b"), "--session", "w"]);
    json_of(
        &repo,
        &[
            "task",
            "propose",
            "--title",
            "Doc b",
            "--acceptance",
            "doc b",
            "--scope",
            "docs/b.md",
            "--reason",
            "b needs docs",
            "--session",
            "w",
        ],
    );
    // 3. A gate refusal of an edit outside task b's scope.
    let refusal = json!({
        "at": "2026-12-17T00:00:00Z", "session": "w", "kind": "denied", "headless": true,
        "tool": "Write", "input": repo.root.join("Cargo.toml").to_string_lossy(),
        "reason": format!("thrust gate: Cargo.toml is outside the writeScope of task {} (src/b/**). To change it", id("b")),
        "tasks": ["b"]
    });
    std::fs::write(
        repo.dir.path().join("gate-refusals.jsonl"),
        format!("{refusal}\n"),
    )
    .unwrap();

    // `plan lint --write` records them, sorted, and a second run changes nothing.
    let next = plan_file(
        &repo,
        "next.json",
        vec![task("x", &["src/a/a.txt"]), task("y", &["src/b/**"])],
    );
    let v = json_of(&repo, &["plan", "lint", &next, "--write"]);
    let file = repo.root.join(".thrust/learned.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let l: Value = serde_json::from_str(&text).unwrap();
    let pairs: Vec<(String, String, String)> = l["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["when"].as_str().unwrap().to_owned(),
                p["needed"].as_str().unwrap().to_owned(),
                p["source"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    for want in [
        ("src/a/a.txt", "src/lib.rs"),
        ("src/b/**", "docs/b.md"),
        ("src/b/**", "Cargo.toml"),
    ] {
        assert!(
            pairs.contains(&(want.0.into(), want.1.into(), "scopeMiss".into())),
            "{want:?} missing: {text}"
        );
    }
    let mut sorted = pairs.clone();
    sorted.sort();
    assert_eq!(pairs, sorted, "{text}");
    json_of(&repo, &["plan", "lint", &next, "--write"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

    // The lint suggests each needed path to the task whose scope has the other.
    let hits = learned_pairs(&v);
    assert!(
        hits.iter()
            .any(|(k, m)| k == "x" && m.contains("but not src/lib.rs")),
        "{v}"
    );
    assert!(
        hits.iter()
            .any(|(k, m)| k == "y" && m.contains("but not docs/b.md")),
        "{v}"
    );
    for (_, m) in &hits {
        assert!(!m.is_empty());
    }
    // A scope that already has the needed path gets nothing.
    let has = plan_file(
        &repo,
        "has.json",
        vec![task("x", &["src/a/a.txt", "src/lib.rs"])],
    );
    let v = json_of(&repo, &["plan", "lint", &has]);
    assert!(learned_pairs(&v).is_empty(), "{v}");
}

#[test]
fn co_change_pairs_come_from_the_map() {
    let repo = Repo::new();
    for i in 0..3 {
        write(&repo.root, "src/p.rs", &format!("// {i}\n"));
        write(&repo.root, "src/q.rs", &format!("// {i}\n"));
        commit_all(&repo.root, &format!("p and q {i}"));
    }
    let (code, out, err) = run(&repo, &["map", "arch", "--write"]);
    assert_eq!(code, 0, "{out}{err}");
    let plan = plan_file(&repo, "p.json", vec![task("p", &["src/p.rs"])]);
    let v = json_of(&repo, &["plan", "lint", &plan, "--write"]);
    let hits = learned_pairs(&v);
    assert!(
        hits.iter().any(|(k, m)| k == "p"
            && m.contains("but not src/q.rs")
            && m.contains("changes together")),
        "{v}"
    );
    let text = std::fs::read_to_string(repo.root.join(".thrust/learned.json")).unwrap();
    assert!(text.contains("\"coChange\""), "{text}");
}
