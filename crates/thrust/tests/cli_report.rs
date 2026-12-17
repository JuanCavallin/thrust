//! `board report`: per-task timelines, tokens by kind, startup against work tokens, the fix
//! share, lost time by cause with person waits subtracted, estimate error and cache-read rate,
//! all from the store. One scripted board (minutes from T0):
//!
//! - board: running at 0, paused 40-45, done at 90; a board-wide decision open 86-88.
//! - `a` (estimate 10): ready 0, running 5, review 25, done 35; session 5-25 done, 1000
//!   tokens, first step at 7.
//! - `b` (estimate 40): ready 0, running 10, blocked 20, ready 60, running 60, review 80, done
//!   90; a decision on it open 20-50; sessions 60-70 (plan limit, no steps) and 70-80 (done, 500
//!   tokens, first step at 72).
//! - `a-fix-1`: ready 0, running 42, done 50; session 42-50 done, 500 tokens, no steps.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::*;
use serde_json::{Value, json};
use thrust_board::service::Service;
use thrust_store::{Store, rusqlite};

fn at(min: i64) -> String {
    let t0: jiff::Timestamp = T0.parse().unwrap();
    let t = jiff::Timestamp::from_millisecond(t0.as_millisecond() + min * 60_000).unwrap();
    thrust_board::clock::iso(t)
}

fn now(min: i64) -> jiff::Timestamp {
    at(min).parse().unwrap()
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

fn status(store: &Store, board: &str, task: &str, min: i64, from: &str, to: &str) {
    let data = json!({"from": from, "to": to});
    event(store, board, min, "task.status", Some(task), data);
}

fn board_status(store: &Store, board: &str, min: i64, from: &str, to: &str) {
    event(
        store,
        board,
        min,
        "board.status",
        None,
        json!({"from": from, "to": to}),
    );
}

struct Sess<'a> {
    id: &'a str,
    task: &'a str,
    from: i64,
    to: i64,
    outcome: &'a str,
    tokens: (i64, i64),
    steps: &'a [i64],
}

fn session(store: &Store, s: &Sess<'_>) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, ended_at,
                   outcome, tokens_in, tokens_out)
                 VALUES (?1, 'r1', ?2, 'w', ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    s.id,
                    s.task,
                    at(s.from),
                    at(s.to),
                    s.outcome,
                    s.tokens.0,
                    s.tokens.1
                ],
            )?;
            for m in s.steps {
                tx.execute(
                    "INSERT INTO run_steps (session_id, at, tool, summary) VALUES (?1, ?2, 'Read', 'f')",
                    rusqlite::params![s.id, at(*m)],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

fn decision(store: &Store, board: &str, id: &str, task: Option<&str>, from: i64, to: i64) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO decisions (id, board_id, task_id, question, options, verdict,
                   one_way, status, created_at, answered_at)
                 VALUES (?1, ?2, ?3, 'q', '[]', 'ask', 0, 'answered', ?4, ?5)",
                rusqlite::params![id, board, task, at(from), at(to)],
            )?;
            Ok(())
        })
        .unwrap();
}

fn landed(store: &Store, board: &str, task: &str, key: &str, attempts: i64, fix_of: Option<&str>) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, fix_of, at)
                 VALUES (?1, ?2, ?3, 'landed', ?4, ?5, ?6)",
                rusqlite::params![task, board, key, attempts, fix_of, at(90)],
            )?;
            Ok(())
        })
        .unwrap();
}

fn estimated(key: &str, mode: f64) -> thrust_core::plan::PlannedTask {
    let mut t = planned(key, &[]);
    t.extra.insert(
        "estimate".into(),
        json!({"low": mode / 2.0, "mode": mode, "high": mode * 2.0}),
    );
    t
}

/// The scripted board; returns (board id, a, b, fix) ids.
fn scripted(f: &Fixture) -> (String, String, String, String) {
    let svc = f.svc();
    let tasks = vec![
        estimated("a", 10.0),
        estimated("b", 40.0),
        planned("a-fix-1", &[]),
    ];
    let v = create(&svc, "/repo", "report", tasks, None);
    let b = v.board.id.clone();
    let id = |k: &str| task_by_key(&svc, &b, k).id;
    let (a, bt, fx) = (id("a"), id("b"), id("a-fix-1"));
    let s = &f.store;
    s.write(|tx| {
        tx.execute(
            "INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES ('r1', ?1, 1, ?2, 2)",
            rusqlite::params![b, at(0)],
        )?;
        Ok(())
    })
    .unwrap();

    board_status(s, &b, 0, "draft", "running");
    for t in [&a, &bt, &fx] {
        status(s, &b, t, 0, "pending", "ready");
    }
    status(s, &b, &a, 5, "ready", "running");
    status(s, &b, &bt, 10, "ready", "running");
    status(s, &b, &bt, 20, "running", "blocked");
    status(s, &b, &a, 25, "running", "review");
    status(s, &b, &a, 35, "review", "done");
    board_status(s, &b, 40, "running", "paused");
    status(s, &b, &fx, 42, "ready", "running");
    board_status(s, &b, 45, "paused", "running");
    status(s, &b, &fx, 50, "running", "done");
    status(s, &b, &bt, 60, "blocked", "ready");
    status(s, &b, &bt, 60, "ready", "running");
    status(s, &b, &bt, 80, "running", "review");
    status(s, &b, &bt, 90, "review", "done");
    board_status(s, &b, 90, "running", "done");
    for t in [&a, &bt, &fx] {
        force_status(s, t, "done");
    }
    s.write(|tx| {
        tx.execute("UPDATE boards SET status = 'done' WHERE id = ?1", [&b])?;
        Ok(())
    })
    .unwrap();

    let sessions = [
        Sess {
            id: "s1",
            task: &a,
            from: 5,
            to: 25,
            outcome: "done",
            tokens: (900, 100),
            steps: &[7, 9],
        },
        Sess {
            id: "s2",
            task: &bt,
            from: 60,
            to: 70,
            outcome: "PLAN_LIMIT",
            tokens: (100, 0),
            steps: &[],
        },
        Sess {
            id: "s3",
            task: &bt,
            from: 70,
            to: 80,
            outcome: "done",
            tokens: (400, 100),
            steps: &[72],
        },
        Sess {
            id: "s4",
            task: &fx,
            from: 42,
            to: 50,
            outcome: "done",
            tokens: (500, 0),
            steps: &[],
        },
    ];
    for x in &sessions {
        session(s, x);
    }
    decision(s, &b, "d1", Some(&bt), 20, 50);
    decision(s, &b, "d2", None, 86, 88);
    landed(s, &b, &a, "a", 1, None);
    landed(s, &b, &bt, "b", 2, None);
    landed(s, &b, &fx, "a-fix-1", 1, Some(&a));
    (b, a, bt, fx)
}

fn report_json(svc: &Service<'_>, board: &str, min: i64) -> Value {
    serde_json::to_value(svc.report_at(board, now(min)).unwrap()).unwrap()
}

fn by_key<'a>(r: &'a Value, key: &str) -> &'a Value {
    r["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap_or_else(|| panic!("no task {key}: {r}"))
}

#[test]
fn report_measures_the_scripted_board() {
    let f = setup();
    let (b, a_id, _, _) = scripted(&f);
    let r = report_json(&f.svc(), &b, 120);

    assert_eq!(r["status"], "done");
    assert_eq!(r["at"], at(120));
    assert_eq!(r["wallMin"], 90.0, "board start to done, not to the report");
    assert_eq!(r["totals"]["landed"], 3);
    assert_eq!(r["totals"]["retried"], 1);

    // Timelines.
    let a = by_key(&r, "a");
    let segs: Vec<(String, f64)> = a["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["status"].as_str().unwrap().to_owned(),
                s["min"].as_f64().unwrap(),
            )
        })
        .collect();
    let want = [
        ("pending", 0.0),
        ("ready", 5.0),
        ("running", 20.0),
        ("review", 10.0),
        ("done", 0.0),
    ];
    let want: Vec<(String, f64)> = want.iter().map(|(s, m)| (s.to_string(), *m)).collect();
    assert_eq!(segs, want);
    assert_eq!(a["timeline"][2]["at"], at(5));
    assert_eq!(
        (a["outcome"].clone(), a["attempts"].clone()),
        (json!("landed"), json!(1))
    );

    // Tokens by kind and startup vs work: s1 spends 2 of 20 min before its first step (100 of
    // 1000 tokens), s3 2 of 10 (100 of 500); s2 and s4 have no step and are not measured.
    let t = &r["tokens"];
    assert_eq!(
        (t["input"].clone(), t["output"].clone()),
        (json!(1900), json!(200))
    );
    assert_eq!(
        (t["startup"].clone(), t["work"].clone()),
        (json!(200), json!(1300))
    );
    assert_eq!(
        (t["sessions"].clone(), t["startupSessions"].clone()),
        (json!(4), json!(2))
    );
    assert!(
        t["cacheRead"].is_null() && t["cacheReadRate"].is_null(),
        "{t}"
    );
    assert_eq!(a["tokens"]["startup"], 100);

    // Fix share: 500 of 2100 tokens, 8 of 48 work minutes.
    assert_eq!(
        r["fix"],
        json!({"fixTasks": 1, "tokens": 0.24, "minutes": 0.17})
    );
    assert_eq!(by_key(&r, "a-fix-1")["fix"], true);
    assert_eq!(a["fix"], false);

    // Lost time. a: queue 5, merge 10. b: queue 10; blocked 40 of which 30 waited on its
    // decision (the pause falls inside it); retry 10 (the plan-limit session); merge 10 of which
    // 2 waited on the board-wide decision. fix: ready 0-42, 2 of it while paused.
    assert_eq!(
        a["lost"],
        json!({"queue": 5.0, "blocked": 0.0, "failed": 0.0, "merge": 10.0, "retry": 0.0,
               "paused": 0.0, "total": 15.0, "personWait": 0.0})
    );
    assert_eq!(
        by_key(&r, "b")["lost"],
        json!({"queue": 10.0, "blocked": 10.0, "failed": 0.0, "merge": 8.0, "retry": 10.0,
               "paused": 0.0, "total": 38.0, "personWait": 32.0})
    );
    assert_eq!(
        by_key(&r, "a-fix-1")["lost"],
        json!({"queue": 40.0, "blocked": 0.0, "failed": 0.0, "merge": 0.0, "retry": 0.0,
               "paused": 2.0, "total": 42.0, "personWait": 0.0})
    );
    assert_eq!(
        r["lost"],
        json!({"queue": 55.0, "blocked": 10.0, "failed": 0.0, "merge": 18.0, "retry": 10.0,
               "paused": 2.0, "total": 95.0, "personWait": 32.0})
    );

    // Estimate error: a took 20 for 10 (+100%), b 20 for 40 (-50%); the fix task has none.
    assert_eq!(
        (a["workMin"].clone(), a["estimateErrorPct"].clone()),
        (json!(20.0), json!(100.0))
    );
    assert_eq!(by_key(&r, "b")["estimateErrorPct"], -50.0);
    assert!(by_key(&r, "a-fix-1")["estimateMin"].is_null());
    assert_eq!(
        r["estimate"],
        json!({"tasks": 2, "estimateMin": 50.0, "actualMin": 40.0, "ratio": 0.8, "meanAbsPct": 75.0})
    );
    assert_eq!(a["taskId"], a_id);
}

#[test]
fn open_intervals_end_at_the_report_and_cache_reads_count_when_recorded() {
    let f = setup();
    let svc = f.svc();
    let v = create(&svc, "/repo", "open", vec![planned("x", &[])], None);
    let (b, x) = (v.board.id.clone(), v.tasks[0].id.clone());
    let s = &f.store;
    board_status(s, &b, 0, "draft", "running");
    status(s, &b, &x, 0, "pending", "ready");
    status(s, &b, &x, 10, "ready", "blocked");
    force_status(s, &x, "blocked");
    decision(s, &b, "d", Some(&x), 15, 15);
    s.write(|tx| {
        tx.execute(
            "UPDATE decisions SET answered_at = NULL, status = 'open'",
            [],
        )?;
        tx.execute_batch(
            "ALTER TABLE run_sessions ADD COLUMN cache_read_tokens INTEGER;
             ALTER TABLE run_sessions ADD COLUMN cache_creation_tokens INTEGER;",
        )?;
        tx.execute(
            "INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES ('r1', ?1, 1, ?2, 1)",
            rusqlite::params![b, at(0)],
        )?;
        Ok(())
    })
    .unwrap();
    session(
        s,
        &Sess {
            id: "s1",
            task: &x,
            from: 1,
            to: 9,
            outcome: "TIMEOUT",
            tokens: (1000, 50),
            steps: &[],
        },
    );
    s.write(|tx| {
        tx.execute(
            "UPDATE run_sessions SET cache_read_tokens = 800, cache_creation_tokens = 100",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let r = report_json(&svc, &b, 30);
    assert_eq!(r["wallMin"], 30.0, "a running board ends at the report");
    let t = by_key(&r, "x");
    let last = t["timeline"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (last["status"].clone(), last["min"].clone()),
        (json!("blocked"), json!(20.0))
    );
    // Blocked 10-30, the open decision waited 15-30; the crashed session 1-9 is a retry.
    assert_eq!(t["lost"]["blocked"], 5.0);
    assert_eq!(t["lost"]["personWait"], 15.0);
    assert_eq!(t["lost"]["retry"], 8.0);
    assert_eq!(r["tokens"]["cacheRead"], 800);
    assert_eq!(r["tokens"]["cacheCreation"], 100);
    assert_eq!(r["tokens"]["cacheReadRate"], 0.8);
    assert!(r["estimate"]["ratio"].is_null());
    assert!(r["fix"]["tokens"].as_f64() == Some(0.0), "{}", r["fix"]);
}

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

#[test]
fn cli_prints_the_report_as_json_and_text() {
    let f = setup();
    let (b, a, _, _) = scripted(&f);
    let cwd = tempfile::tempdir().unwrap();
    let db = f.path();

    let o = thrust(
        cwd.path(),
        &db,
        &["board", "report", "--board", &b, "--json"],
    );
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let mut got: Value = serde_json::from_str(&text).unwrap();
    // Every interval of the done board is closed, so only `at` depends on the clock.
    let mut want = report_json(&f.svc(), &b, 0);
    got["at"] = Value::Null;
    want["at"] = Value::Null;
    assert_eq!(got, want);

    let o = thrust(cwd.path(), &db, &["board", "report", "--board", &b]);
    assert!(o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    for want in [
        "wall 90.0 min",
        "3 landed, 0 failed",
        "tokens: 1900 in, 200 out, cache read not recorded",
        "startup vs work: 200 / 1300 tokens (13.3% startup) over 2 of 4 sessions",
        "fix share: 1 fix tasks, 24.0% of tokens, 17.0% of work time",
        "lost: 95.0 task-min (queue 55.0, blocked 10.0, failed 0.0, merge 18.0, retry 10.0, paused 2.0); person waits 32.0 min subtracted",
        "estimate error: 2 tasks, 50.0 min estimated, 40.0 actual (x0.80), mean |error| 75.0%",
        &format!("{a}  done landed  attempts 1  work 20.0 min  est 10.0 (+100%)"),
        "  pending > ready 5.0 > running 20.0 > review 10.0 > done",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    // Keys are planner text: only inside the untrusted block.
    let (outside, inside) = text.split_once("<untrusted-board-content>").unwrap();
    assert!(!outside.contains("a-fix-1"), "{outside}");
    assert!(inside.contains(&format!("{a}: a")), "{inside}");
}
