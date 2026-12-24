//! `thrust plan apply --board` carries every changed field of a task that has not started.

mod gitrepo;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::plan::parse_plan_file;
use thrust_store::{OpenMode, Store};

use gitrepo::Repo;

fn db_of(repo: &Repo) -> PathBuf {
    repo.dir.path().join("board.sqlite")
}

fn plan(fields: Value) -> String {
    let mut task = json!({"key": "a", "title": "Task a", "acceptance": "do a",
        "writeScope": ["src/a/**"], "dependsOnKeys": [], "workflowId": "default"});
    for (k, v) in fields.as_object().unwrap() {
        task[k] = v.clone();
    }
    json!({"tasks": [task]}).to_string()
}

/// A started board holding the one task `plan(fields)`.
fn board(repo: &Repo, fields: Value) -> String {
    let mut store = Store::open(&db_of(repo), OpenMode::ReadWrite).unwrap();
    thrust_board::clock::install(&mut store);
    let svc = Service::new(&store, repo.id().fold_case);
    let id = svc
        .create_board(
            &repo.id(),
            &parse_plan_file(&plan(fields)).unwrap(),
            Some("fields"),
            "plan.json",
            BoardMode::Shared,
            None,
            Some("planner"),
        )
        .unwrap()
        .board
        .id;
    svc.start(&id).unwrap();
    id
}

fn replan(repo: &Repo, board: &str, fields: Value) {
    let path = repo.dir.path().join("revised.json");
    std::fs::write(&path, plan(fields)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["plan", "apply", path.to_str().unwrap()])
        .args(["--board", board, "--yes"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db_of(repo))
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .env("THRUST_TEST_MEM", format!("{},{}", 1u64 << 30, 16u64 << 30))
        .env("THRUST_TEST_CPUS", "16")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn task(repo: &Repo, board: &str) -> Task {
    let store = Store::open(&db_of(repo), OpenMode::ReadWrite).unwrap();
    let svc = Service::new(&store, repo.id().fold_case);
    svc.show(board).unwrap().tasks.remove(0)
}

#[test]
fn replan_updates_optional_fields_workflow_and_executor() {
    let repo = Repo::new();
    let id = board(&repo, json!({"effort": "low"}));
    replan(
        &repo,
        &id,
        json!({"effort": "high", "workflowId": "other", "executor": "codex"}),
    );
    let t = task(&repo, &id);
    let p = t.plan.unwrap();
    assert_eq!(p.extra.get("effort"), Some(&json!("high")));
    assert_eq!(p.workflow_id, "other");
    assert_eq!(t.executor.name(), "codex");
}

#[test]
fn replan_clears_a_field_the_revised_plan_dropped() {
    let repo = Repo::new();
    let id = board(&repo, json!({"effort": "low", "executor": "codex"}));
    replan(&repo, &id, json!({}));
    let t = task(&repo, &id);
    assert_eq!(t.plan.unwrap().extra.get("effort"), None);
    assert_eq!(t.executor.name(), "claude");
}
