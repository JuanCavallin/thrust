//! `thrust plan route` caps its worker count at what the runner's memory admission allows on this
//! machine unless `--workers-max` is given. Memory is faked with `THRUST_TEST_MEM` (debug builds
//! of the binary, which `cargo test` runs) so the tests do not depend on the host.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

const GIB: u64 = 1 << 30;

fn route(dir: &Path, mem_gib: u64, extra: &[&str], json_out: bool) -> (i32, String) {
    let db = dir.join("board.sqlite");
    let plan = dir.join("plan.json");
    let task = |key: &str, deps: Vec<&str>| {
        json!({
            "key": key, "title": format!("Do {key}"), "acceptance": "works",
            "writeScope": [format!("src/{key}.rs")], "dependsOnKeys": deps,
            "workflowId": "default",
            "estimate": {"low": 24.0, "mode": 30.0, "high": 45.0},
        })
    };
    let tasks: Vec<Value> = ["a", "b", "c", "d"]
        .iter()
        .map(|k| task(k, vec![]))
        .collect();
    std::fs::write(
        &plan,
        json!({"request": "demo", "tasks": tasks}).to_string(),
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(["plan", "route"])
        .arg(&plan)
        .args(extra)
        .current_dir(dir)
        .env("THRUST_BOARD_DB", &db)
        .env("THRUST_TEST_MEM", format!("{},{}", mem_gib * GIB, 16 * GIB))
        .env("THRUST_TEST_CPUS", "16")
        .env_remove("THRUST_RUN_RESERVE")
        .env_remove("THRUST_SESSION");
    if json_out {
        cmd.arg("--json");
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
    )
}

fn json_route(dir: &Path, mem_gib: u64, extra: &[&str]) -> Value {
    let (code, out) = route(dir, mem_gib, extra, true);
    assert_eq!(code, 0, "{out}");
    serde_json::from_str(&out).unwrap()
}

#[test]
fn default_cap_follows_memory_admission() {
    let d = tempfile::tempdir().unwrap();
    // 4 GiB free, 2 GiB reserve, 1 GiB per session: two sessions fit above the floor.
    let v = json_route(d.path(), 4, &[]);
    assert_eq!(v["workers_cap"], 2);
    assert_eq!(v["workers_cap_source"], "admission");
    assert_eq!(v["boards"].as_array().unwrap().len(), 2);

    // Plenty of memory: the old default of 4.
    let v = json_route(d.path(), 12, &[]);
    assert_eq!(v["workers_cap"], 4);
    assert_eq!(v["workers_cap_source"], "admission");
    assert_eq!(v["boards"].as_array().unwrap().len(), 4);

    // Below the floor the first session is still allowed.
    let v = json_route(d.path(), 1, &[]);
    assert_eq!(v["workers_cap"], 1);
}

#[test]
fn explicit_workers_max_wins() {
    let d = tempfile::tempdir().unwrap();
    let v = json_route(d.path(), 4, &["--workers-max", "4"]);
    assert_eq!(v["workers_cap"], 4);
    assert_eq!(v["workers_cap_source"], "flag");
    assert_eq!(v["boards"].as_array().unwrap().len(), 4);
}

#[test]
fn text_output_names_the_cap_and_its_source() {
    let d = tempfile::tempdir().unwrap();
    let (code, out) = route(d.path(), 4, &[], false);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("workers capped at 2 by this machine's memory admission"),
        "{out}"
    );
    assert!(!out.contains("board, 3 workers"), "{out}");
    let (code, out) = route(d.path(), 4, &["--workers-max", "3"], false);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("workers capped at 3 by --workers-max"),
        "{out}"
    );
}
