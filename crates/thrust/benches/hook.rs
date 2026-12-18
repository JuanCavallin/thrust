//! `cargo bench -p thrust-board --bench hook`: wall time of `thrust hook PreToolUse` as Claude Code
//! runs it (a fresh process, JSON on stdin), on a repo with 5 open boards of 32 tasks each.
//!
//! - `hook_pretooluse_noop`: a session that holds no task edits a file (no opinion).
//! - `hook_pretooluse_gate`: a worker edits a file inside its task's scope (the gate decides).
//!
//! Prints p50/p95/max per case. The budget is p95 <= 30 ms (plan Global Constraints); with
//! `THRUST_BENCH_ENFORCE=1` a case over budget exits 1, which is how CI checks it.
//!
//! The numbers mean nothing next to parallel builds (17 ms idle, 93 ms loaded). When the CPU is
//! over 50% busy or under 2 GiB of memory is available at the start, the bench prints a warning
//! and marks every result line unreliable ([`thrust_board::proc::load`]).
//! No criterion: a std-only harness keeps the dependency list as the spec has it.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BOARDS: usize = 5;
const TASKS: usize = 32;
const RUNS: usize = 200;
const WARMUP: usize = 10;
const BUDGET: Duration = Duration::from_millis(30);

fn thrust(args: &[&str], cwd: &Path, db: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .expect("run thrust");
    assert!(
        out.status.success(),
        "thrust {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git(args: &[&str], cwd: &Path) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "bench")
        .env("GIT_AUTHOR_EMAIL", "bench@example.invalid")
        .env("GIT_COMMITTER_NAME", "bench")
        .env("GIT_COMMITTER_EMAIL", "bench@example.invalid")
        .status()
        .expect("run git")
        .success();
    assert!(ok, "git {args:?}");
}

fn run_hook(input: &str, cwd: &Path, db: &Path) -> Duration {
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["hook", "PreToolUse"])
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn thrust hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let took = start.elapsed();
    assert_eq!(out.status.code(), Some(0));
    took
}

fn pct(sorted: &[Duration], p: f64) -> Duration {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i]
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn main() {
    let load = thrust_board::proc::load::sample(thrust_board::proc::load::WINDOW);
    let unreliable = thrust_board::proc::load::warning(&load);
    if let Some(why) = &unreliable {
        eprintln!("warning: {why}");
    }
    // `cargo bench` passes `--bench`; `cargo test --benches` passes nothing useful. Either way
    // the whole run is short enough to do every time.
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let db = tmp.path().join("board.sqlite");
    git(&["init", "-q", "-b", "main"], &repo);
    std::fs::write(repo.join("README.md"), "bench\n").unwrap();
    git(&["add", "-A"], &repo);
    git(&["commit", "-q", "-m", "init"], &repo);

    for b in 0..BOARDS {
        let tasks: Vec<serde_json::Value> = (0..TASKS)
            .map(|t| {
                serde_json::json!({
                    "key": format!("t{t}"),
                    "title": format!("Task {t} of board {b}"),
                    "acceptance": "works",
                    "writeScope": [format!("b{b}/src/t{t}/**")],
                    "dependsOnKeys": if t % 4 == 0 { vec![] } else { vec![format!("t{}", t - 1)] },
                    "workflowId": "default",
                })
            })
            .collect();
        let plan = serde_json::json!({ "request": format!("board {b}"), "tasks": tasks });
        let file = tmp.path().join(format!("plan{b}.json"));
        std::fs::write(&file, plan.to_string()).unwrap();
        let out = thrust(
            &[
                "board",
                "create",
                &file.display().to_string(),
                "--session",
                "planner",
                "--json",
            ],
            &repo,
            &db,
        );
        let id = serde_json::from_str::<serde_json::Value>(&out).unwrap()["board"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        thrust(&["board", "start", "--board", &id], &repo, &db);
        if b == 0 {
            // The worker holds b0's first task.
            thrust(
                &[
                    "task",
                    "claim",
                    "--board",
                    &id,
                    "--session",
                    "worker",
                    "--json",
                ],
                &repo,
                &db,
            );
        }
    }

    let cwd = repo.display().to_string();
    let input = |session: &str, file: &str| {
        serde_json::json!({
            "session_id": session,
            "transcript_path": "/t.jsonl",
            "cwd": cwd,
            "permission_mode": "default",
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_input": {
                "file_path": repo.join(file).display().to_string(),
                "old_string": "a",
                "new_string": "b",
            },
            "tool_use_id": "toolu_bench",
        })
        .to_string()
    };
    let cases = [
        ("hook_pretooluse_noop", input("planner", "README.md")),
        ("hook_pretooluse_gate", input("worker", "b0/src/t0/a.rs")),
    ];
    // The gate case must really reach a decision: headless, it is an explicit allow.
    let check = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["hook", "PreToolUse"])
        .current_dir(&repo)
        .env("THRUST_BOARD_DB", &db)
        .env("THRUST_HEADLESS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            c.stdin.take().unwrap().write_all(cases[1].1.as_bytes())?;
            c.wait_with_output()
        })
        .unwrap();
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("\"permissionDecision\":\"allow\""),
        "gate case did not reach an allow: {check:?}"
    );
    let enforce = std::env::var("THRUST_BENCH_ENFORCE").is_ok_and(|v| v == "1");
    let mut over = false;
    for (name, payload) in &cases {
        for _ in 0..WARMUP {
            run_hook(payload, &repo, &db);
        }
        let mut times: Vec<Duration> = (0..RUNS).map(|_| run_hook(payload, &repo, &db)).collect();
        times.sort();
        let p95 = pct(&times, 0.95);
        println!(
            "{name}: n={RUNS} p50 {} p95 {} max {} (budget p95 {}){}",
            ms(pct(&times, 0.5)),
            ms(p95),
            ms(*times.last().unwrap()),
            ms(BUDGET),
            if unreliable.is_some() {
                " [UNRELIABLE: loaded machine]"
            } else {
                ""
            }
        );
        over |= p95 > BUDGET;
    }
    if enforce && over {
        eprintln!(
            "hook bench: p95 over budget{}",
            if unreliable.is_some() {
                " (the machine was loaded: rerun on an idle one before trusting this)"
            } else {
                ""
            }
        );
        std::process::exit(1);
    }
}
