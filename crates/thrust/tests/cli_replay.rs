//! `board replay`: a recorded fixture board replayed in sim under its own policy and under a
//! variant. The board (minutes from T0):
//!
//! - `a` produces `fn a()`: running 0, review 10, done 12.
//! - `b` produces `fn b()`: running 0, review 20, done 22.
//! - `c` after `a` and `b`, needs `fn a()` to behave and `fn b()` only to compile: running 23
//!   (a minute of dispatch), review 31, done 33.
//! - `d` independent: running 1, review 6, done 8.
//!
//! Recorded makespan 33 minutes on three workers; dropping the compile-only edge `b -> c` lets
//! `c` start once `a` has merged.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::*;
use serde_json::{Value, json};
use thrust_core::plan::PlannedTask;
use thrust_store::{Store, rusqlite};

fn at(min: i64) -> String {
    let t0: jiff::Timestamp = T0.parse().unwrap();
    let t = jiff::Timestamp::from_millisecond(t0.as_millisecond() + min * 60_000).unwrap();
    thrust_board::clock::iso(t)
}

fn event(store: &Store, board: &str, min: i64, kind: &str, task: Option<&str>, data: Value) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO events (board_id, seq, at, type, task_id, session_id, data_json)
                 VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE board_id = ?1),
                         ?2, ?3, ?4, NULL, ?5)",
                rusqlite::params![board, at(min), kind, task, data.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
}

fn ran(store: &Store, board: &str, task: &str, run: i64, review: i64, done: i64) {
    for (min, from, to) in [
        (run, "ready", "running"),
        (review, "running", "review"),
        (done, "review", "done"),
    ] {
        let data = json!({"from": from, "to": to});
        event(store, board, min, "task.status", Some(task), data);
    }
}

fn with_interfaces(mut t: PlannedTask, i: Value) -> PlannedTask {
    t.extra.insert("interfaces".into(), i);
    t
}

/// The scripted board; returns its id.
fn scripted(f: &Fixture) -> String {
    let a = with_interfaces(planned("a", &[]), json!({"produces": ["fn a()"]}));
    let b = with_interfaces(planned("b", &[]), json!({"produces": ["fn b()"]}));
    let c = with_interfaces(
        planned("c", &["a", "b"]),
        json!({
            "consumes": ["fn a()", "fn b()"],
            "needs": {"fn a()": "behavior", "fn b()": "compile"},
        }),
    );
    let d = planned("d", &[]);
    let view = create(&f.svc(), "repo", "replayed", vec![a, b, c, d], None);
    let board = view.board.id.clone();
    let id = |k: &str| task_by_key(&f.svc(), &board, k).id;
    ran(&f.store, &board, &id("a"), 0, 10, 12);
    ran(&f.store, &board, &id("b"), 0, 20, 22);
    ran(&f.store, &board, &id("c"), 23, 31, 33);
    ran(&f.store, &board, &id("d"), 1, 6, 8);
    board
}

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

fn json_of(o: &Output) -> Value {
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"))
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

#[test]
fn recorded_policy_reproduces_the_recorded_makespan() {
    let f = setup();
    let board = scripted(&f);
    let o = thrust(
        f.dir.path(),
        &f.path(),
        &["board", "replay", &board, "--json"],
    );
    let v = json_of(&o);
    let measured = num(&v["measuredMin"]);
    assert_eq!(measured, 33.0, "{v}");
    let rec = &v["recorded"]["report"];
    assert_eq!(num(&rec["recordedMakespanMin"]), 33.0, "{v}");
    assert_eq!(rec["recordedWorkers"], 3, "{v}");
    assert_eq!(rec["workers"], 3, "{v}");
    assert_eq!(rec["landed"], 4, "{v}");
    let replayed = num(&rec["makespanMin"]);
    assert!(
        (replayed - measured).abs() <= measured * 0.10,
        "replayed {replayed} vs recorded {measured}: {v}"
    );
    assert_eq!(rec["criticalPath"], json!(["b", "c"]), "{v}");
    for k in ["criticalPathMin", "queueWaitMin", "idleWorkerMin"] {
        assert!(num(&rec[k]) >= 0.0, "{k}: {v}");
    }
    assert!(v["forecast"].is_null(), "{v}");
}

#[test]
fn dropping_compile_only_edges_reports_both_runs() {
    let f = setup();
    let board = scripted(&f);
    let args = [
        "board",
        "replay",
        &board,
        "--policy",
        "drop=compile",
        "--json",
    ];
    let v = json_of(&thrust(f.dir.path(), &f.path(), &args));
    let (rec, var) = (&v["recorded"]["report"], &v["variant"]["report"]);
    assert_eq!(v["recorded"]["policy"]["dropEdges"], "none", "{v}");
    assert_eq!(v["variant"]["policy"]["dropEdges"], "compileOnly", "{v}");
    assert_eq!(rec["droppedEdges"], 0, "{v}");
    assert_eq!(var["droppedEdges"], 1, "{v}");
    assert_eq!(rec["edges"], 2, "{v}");
    assert_eq!(var["edges"], 1, "{v}");
    assert!(
        num(&var["makespanMin"]) < num(&rec["makespanMin"]),
        "the variant should finish sooner: {v}"
    );
    assert!(
        num(&var["criticalPathMin"]) < num(&rec["criticalPathMin"]),
        "{v}"
    );

    // Text: both columns, keys only inside the untrusted block.
    let args = ["board", "replay", &board, "--policy", "drop=compile"];
    let o = thrust(f.dir.path(), &f.path(), &args);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{text}");
    for want in [
        "recorded",
        "variant",
        "makespan min",
        "critical path min",
        "queue wait min",
        "idle worker min",
        "dropped edges compile-only",
        "<untrusted-board-content>",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    // No plan.forecast event on this board: the forecast line is absent.
    assert!(!text.contains("plan forecast"), "{text}");
}

#[test]
fn variant_policies_parse_and_bad_ones_fail() {
    let f = setup();
    let board = scripted(&f);
    let args = [
        "board",
        "replay",
        &board,
        "--policy",
        "workers=1,gate=batch",
        "--json",
    ];
    let v = json_of(&thrust(f.dir.path(), &f.path(), &args));
    let var = &v["variant"]["report"];
    assert_eq!(var["workers"], 1, "{v}");
    assert_eq!(v["variant"]["policy"]["gate"], "batch", "{v}");
    assert!(num(&var["readyWaitMin"]) > 0.0, "{v}");

    let o = thrust(
        f.dir.path(),
        &f.path(),
        &["board", "replay", &board, "--policy", "gate=wat"],
    );
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--policy"));

    // A forecast recorded at plan time shows next to the measured makespan.
    event(
        &f.store,
        &board,
        0,
        "plan.forecast",
        None,
        json!({"p50": 40.0, "p80": 52.5}),
    );
    let o = thrust(
        f.dir.path(),
        &f.path(),
        &["board", "replay", &board, "--json"],
    );
    let v = json_of(&o);
    assert_eq!(
        v["forecast"],
        json!({"p50Min": 40.0, "p80Min": 52.5}),
        "{v}"
    );
    let o = thrust(f.dir.path(), &f.path(), &["board", "replay", &board]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(
        text.contains("plan forecast: P50 40.0 min, P80 52.5 min"),
        "{text}"
    );
    assert!(text.contains("measured makespan: 33.0 min"), "{text}");
}
