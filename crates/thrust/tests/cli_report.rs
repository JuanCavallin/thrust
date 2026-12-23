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

    // Idle capacity: run r1 with 2 workers over 0-90 is 180 worker-min, 48 of them in sessions.
    // Ready work waited for a worker 0-25 and for one of two 25-40 (admission-bound 45); the
    // pause 40-45 idled 7; otherwise nothing was ready (dag-bound 80).
    assert_eq!(
        r["idle"],
        json!({"capacityMin": 180.0, "busyMin": 48.0, "idleMin": 132.0, "dagBound": 80.0,
               "admissionBound": 45.0, "paused": 7.0})
    );
    assert!(r["forecast"].is_null(), "no plan.forecast event");
    // What-ifs: no task is both short and fusable or L/XL, so only worker counts; spin-up is the
    // measured mean of s1 and s3 (2 min, 100 tokens).
    let c = &r["counterfactuals"];
    assert_eq!(c["workers"], 2);
    assert_eq!(
        (c["spinupMin"].clone(), c["spinupTokens"].clone()),
        (json!(2.0), json!(100))
    );
    let items = c["items"].as_array().unwrap();
    let ws: Vec<u64> = items
        .iter()
        .map(|i| i["workers"].as_u64().unwrap())
        .collect();
    assert_eq!(ws, vec![1, 3, 4], "{c}");
    assert!(
        items
            .iter()
            .all(|i| i["kind"] == "workers" && i["tokensSaved"] == 0)
    );
    assert!(
        items[0]["deltaMin"].as_f64().unwrap() > 0.0,
        "one worker is slower: {c}"
    );
    assert!(items[1]["deltaMin"].as_f64().unwrap() <= 0.0, "{c}");
    // No cache reads recorded, no reds, no flakes, no rules.
    let gap = &r["cache"]["byGap"];
    assert_eq!(gap[0]["sessions"], 1, "s1 is the first: {gap}");
    assert!(gap.as_array().unwrap().iter().all(|g| g["rate"].is_null()));
    assert_eq!(r["reds"]["runs"], 0);
    assert_eq!(r["quarantine"], json!([]));
    assert_eq!(r["gateRules"], json!([]));
    assert!(r["comparison"].is_null());
}

fn red(store: &Store, task: &str, run: i64, output: Option<&str>) {
    let mut data = json!({"argv": ["cargo", "test"], "exitCode": 101, "gate": true, "run": run});
    if let Some(o) = output {
        data["output"] = json!(o);
    }
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
                 VALUES (?1, 'runner', 'verify', 0, ?2, ?3)",
                rusqlite::params![task, data.to_string(), at(80)],
            )?;
            Ok(())
        })
        .unwrap();
}

/// Forecast, red gate classes, flaky tests and gate rules on the scripted board.
fn extras(store: &Store, board: &str, a: &str, b: &str) {
    event(
        store,
        board,
        0,
        "plan.forecast",
        None,
        json!({"p50": 80.0, "p80": 100.0}),
    );
    red(
        store,
        a,
        1,
        Some("thread 't' panicked at src/a/tests/x.rs:3:5:\nboom"),
    );
    red(
        store,
        b,
        1,
        Some("thread 't' panicked at crates/other/tests/y.rs:9:1:\nboom"),
    );
    red(
        store,
        b,
        2,
        Some("error: failed to remove file (os error 32)"),
    );
    red(store, b, 1, Some("Diff in src/b/lib.rs at line 1:"));
    red(store, b, 1, Some("error[E0599]: no method named `x`"));
    red(store, b, 1, None);
    red(store, b, 3, Some("base red: ignored"));
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha,
                   state, updated_at) VALUES ('m1', ?1, ?2, 1, 'br', 'h', 'landed', ?3)",
                rusqlite::params![board, b, at(80)],
            )?;
            for (test, outcome, attempt) in [
                ("<flaky_one>", "fail", 1),
                ("<flaky_one>", "pass", 1),
                ("steady", "fail", 1),
                ("steady", "pass", 2),
            ] {
                tx.execute(
                    "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt,
                       recorded_at) VALUES ('m1', ?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![b, test, outcome, attempt, at(80)],
                )?;
            }
            for (repo, shape, source, revoked) in [
                ("/repo", "cargo test -p <pkg>", "promoted", None),
                ("/repo", "<script> rm", "pinned", None),
                ("/repo", "old", "promoted", Some(at(1))),
                ("/elsewhere", "other repo", "pinned", None),
            ] {
                tx.execute(
                    "INSERT INTO gate_rules (repo_key, shape, verdict, source, clean_runs, tasks,
                       strikes, provenance_json, created_at, revoked_at)
                     VALUES (?1, ?2, 'allow', ?3, 5, 2, 0, '{}', ?4, ?5)",
                    rusqlite::params![repo, shape, source, at(0), revoked],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn report_classifies_reds_and_lists_forecast_flakes_and_rules() {
    let f = setup();
    let (b, a, bt, _) = scripted(&f);
    extras(&f.store, &b, &a, &bt);
    let r = report_json(&f.svc(), &b, 120);

    assert_eq!(
        r["forecast"],
        json!({"p50Min": 80.0, "p80Min": 100.0, "measuredMin": 90.0, "errorPct": 12.5,
               "withinP80": true})
    );
    let reds = &r["reds"];
    assert_eq!(
        (
            reds["runs"].clone(),
            reds["ownTest"].clone(),
            reds["outsideScope"].clone(),
            reds["infra"].clone(),
            reds["format"].clone(),
            reds["semantic"].clone(),
            reds["unknown"].clone()
        ),
        (
            json!(6),
            json!(1),
            json!(1),
            json!(1),
            json!(1),
            json!(1),
            json!(1)
        ),
        "{reds}"
    );
    assert_eq!(reds["list"][0]["taskId"], a);
    assert_eq!(reds["list"][0]["class"], "ownTest");
    assert_eq!(
        r["quarantine"],
        json!([{"testId": "<flaky_one>", "taskId": bt, "gates": 1}]),
        "steady failed and passed in different attempts: not flaky"
    );
    let rules: Vec<(String, String)> = r["gateRules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["shape"].as_str().unwrap().to_owned(),
                g["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        rules,
        vec![
            ("cargo test -p <pkg>".to_owned(), "promoted".to_owned()),
            ("<script> rm".to_owned(), "pinned".to_owned()),
        ],
        "revoked rules and other repos' rules are left out"
    );
}

fn costed_board(f: &Fixture, title: &str, attempts: i64, cost: f64, queue: i64) -> String {
    let svc = f.svc();
    let keys = ["k1", "k2", "k3", "k4"];
    let v = create(
        &svc,
        "/repo",
        title,
        keys.iter().map(|k| planned(k, &[])).collect(),
        None,
    );
    let b = v.board.id.clone();
    let s = &f.store;
    let run = format!("run-{title}");
    s.write(|tx| {
        tx.execute(
            "INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES (?1, ?2, 1, ?3, 4)",
            rusqlite::params![run, b, at(0)],
        )?;
        Ok(())
    })
    .unwrap();
    board_status(s, &b, 0, "draft", "running");
    for (i, k) in keys.iter().enumerate() {
        let t = task_by_key(&svc, &b, k).id;
        let off = i64::try_from(i).unwrap();
        status(s, &b, &t, 0, "pending", "ready");
        status(s, &b, &t, queue + off, "ready", "running");
        status(s, &b, &t, queue + off + 10, "running", "done");
        force_status(s, &t, "done");
        let sid = format!("{title}-{k}");
        s.write(|tx| {
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, ended_at,
                   outcome, tokens_in, tokens_out, cost_usd)
                 VALUES (?1, ?2, ?3, 'w', ?4, ?5, 'done', 100, 10, ?6)",
                rusqlite::params![sid, run, t, at(queue + off), at(queue + off + 10), cost],
            )?;
            Ok(())
        })
        .unwrap();
        landed(s, &b, &t, k, attempts, None);
    }
    board_status(s, &b, 60, "running", "done");
    b
}

#[test]
fn compare_pairs_tasks_by_key_with_a_bootstrap_interval() {
    let f = setup();
    let old = costed_board(&f, "old", 2, 2.0, 5);
    let new = costed_board(&f, "new", 1, 1.25, 5);
    let r = serde_json::to_value(f.svc().report_compare_at(&new, &old, now(120)).unwrap()).unwrap();
    let c = &r["comparison"];
    assert_eq!(
        (c["otherBoardId"].clone(), c["pairs"].clone()),
        (json!(old), json!(4))
    );
    let m = |name: &str| {
        c["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["metric"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(
        m("landedFirstTry"),
        json!({"metric": "landedFirstTry", "better": "higher", "pairs": 4, "medianDiff": 1.0,
               "ciLow": 1.0, "ciHigh": 1.0, "verdict": "improved"})
    );
    assert_eq!(m("costPerLanded")["medianDiff"], -0.75);
    assert_eq!(m("costPerLanded")["verdict"], "improved");
    assert_eq!(
        (
            m("queueWaitMin")["medianDiff"].clone(),
            m("queueWaitMin")["verdict"].clone()
        ),
        (json!(0.0), json!("no difference")),
        "same queue: the interval is [0, 0]"
    );
}

#[test]
fn a_stopped_session_without_a_cost_is_estimated_from_its_model() {
    let f = setup();
    let b = costed_board(&f, "c", 1, 1.5, 5);
    let sql = |sql: &str| {
        f.store
            .write(|tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
            .unwrap();
    };
    // Four sessions of 100 fresh input and 10 output: 150 weighted tokens for $1.50 each. Then k4
    // is stopped after 100 fresh, 80 written and 1000 read tokens: 300 weighted.
    sql(
        "UPDATE run_sessions SET cache_read_tokens = 0, cache_creation_tokens = 0;
         INSERT INTO meta (key, value) SELECT 'activity.model:' || id, 'm1' FROM run_sessions;
         UPDATE run_sessions SET outcome = 'stepped_down', cost_usd = NULL, tokens_in = 1180,
           tokens_out = 0, cache_read_tokens = 1000, cache_creation_tokens = 80
          WHERE id = 'c-k4'",
    );
    let t = report_json(&f.svc(), &b, 120)["tokens"].clone();
    assert_eq!(t["costUsd"], 4.5, "reported costs only: {t}");
    let est = t["costEstimatedUsd"].as_f64().unwrap();
    assert!((est - 3.0).abs() < 1e-9, "{t}");
    assert_eq!(
        (
            t["costEstimatedSessions"].clone(),
            t["costUnknownSessions"].clone()
        ),
        (json!(1), json!(0))
    );

    // Another model's prices do not apply, and the gap is counted instead of hidden.
    sql("UPDATE meta SET value = 'm2' WHERE key = 'activity.model:c-k4'");
    let t = report_json(&f.svc(), &b, 120)["tokens"].clone();
    assert!(t["costEstimatedUsd"].is_null(), "{t}");
    assert_eq!(t["costUnknownSessions"], 1);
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
        "idle capacity: 132.0 of 180.0 worker-min (dag-bound 80.0, admission-bound 45.0, paused 7.0)",
        "what-ifs (simulated on real durations, 2 workers, baseline 35.0 min):",
        "  1 workers: 57.0 min (+22.0)",
        "cache by gap:\n  first: - over 0 of 1 sessions",
        "red gates: 0 (semantic 0, infra 0, format 0, outside scope 0, own test 0, unknown 0)",
        "quarantine: 0 flaky tests",
        "gate rules: 0 in force",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    // Keys are planner text: only inside the untrusted block.
    let (outside, inside) = text.split_once("<untrusted-board-content>").unwrap();
    assert!(!outside.contains("a-fix-1"), "{outside}");
    assert!(inside.contains(&format!("{a}: a")), "{inside}");
}

#[test]
fn cli_text_wraps_test_names_and_rule_shapes_and_compares() {
    let f = setup();
    let (b, a, bt, _) = scripted(&f);
    extras(&f.store, &b, &a, &bt);
    let old = costed_board(&f, "old", 2, 2.0, 5);
    let new = costed_board(&f, "new", 1, 1.25, 5);
    let cwd = tempfile::tempdir().unwrap();
    let db = f.path();

    let o = thrust(cwd.path(), &db, &["board", "report", "--board", &b]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{text}");
    for want in [
        "forecast: P50 80.0 min, P80 100.0 min; measured 90.0 min (+12% vs P50, within P80)",
        "red gates: 6 (semantic 1, infra 1, format 1, outside scope 1, own test 1, unknown 1)",
        &format!("{} {a} own-test", at(80)),
        "quarantine: 1 flaky tests",
        "gate rules: 2 in force",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    let (outside, inside) = text.split_once("<untrusted-board-content>").unwrap();
    for leak in ["flaky_one", "script", "cargo test -p"] {
        assert!(
            !outside.contains(leak),
            "{leak} outside the block: {outside}"
        );
    }
    assert!(inside.contains("flaky &lt;flaky_one> ("), "{inside}");
    assert!(
        inside.contains(
            "rule pinned allow (pinned, 5 clean runs, 2 tasks, 0 strikes): &lt;script> rm"
        ),
        "{inside}"
    );

    let o = thrust(
        cwd.path(),
        &db,
        &["board", "report", "--board", &new, "--compare", &old],
    );
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    for want in [
        &format!("compared with {old}: 4 paired tasks (bootstrap 95% CI, 2000 resamples, seed"),
        "  landedFirstTry: median diff +1.00 [+1.00, +1.00] over 4 pairs (higher is better): improved",
        "  queueWaitMin: median diff +0.00 [+0.00, +0.00] over 4 pairs (lower is better): no difference",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    let o = thrust(
        cwd.path(),
        &db,
        &[
            "board",
            "report",
            "--board",
            &new,
            "--compare",
            &old,
            "--json",
        ],
    );
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["comparison"]["metrics"][1]["verdict"], "improved");
}

/// The context view: sessions ranked by peak context into deciles, with wasted-turn and red
/// rates; a NULL peak context or turn count is unknown, never zero.
#[test]
fn context_view_buckets_sessions_by_peak_context() {
    let f = setup();
    let svc = f.svc();
    let v = create(
        &svc,
        "/repo",
        "ctx",
        vec![planned("x", &[]), planned("y", &[])],
        None,
    );
    let (b, x, y) = (
        v.board.id.clone(),
        v.tasks[0].id.clone(),
        v.tasks[1].id.clone(),
    );
    let s = &f.store;
    board_status(s, &b, 0, "draft", "running");
    s.write(|tx| {
        tx.execute(
            "INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES ('r1', ?1, 1, ?2, 1)",
            rusqlite::params![b, at(0)],
        )?;
        Ok(())
    })
    .unwrap();
    // (id, task, peak ctx, turns, wasted): s4 records no peak; s3 no turns or usage.
    type Row<'a> = (&'a str, &'a str, Option<i64>, Option<i64>, Option<u32>);
    let rows: [Row<'_>; 4] = [
        ("s1", &x, Some(10_000), Some(10), Some(1)),
        ("s2", &y, Some(90_000), Some(20), Some(5)),
        ("s3", &y, Some(50_000), None, None),
        ("s4", &x, None, Some(7), Some(0)),
    ];
    for (i, (id, task, peak, turns, wasted)) in rows.iter().enumerate() {
        let from = i64::try_from(i).unwrap() * 10;
        session(
            s,
            &Sess {
                id,
                task,
                from,
                to: from + 5,
                outcome: "DONE",
                tokens: (100, 10),
                steps: &[],
            },
        );
        s.write(|tx| {
            tx.execute(
                "UPDATE run_sessions SET peak_ctx_tokens = ?2, turns = ?3 WHERE id = ?1",
                rusqlite::params![id, peak, turns],
            )?;
            if let Some(w) = wasted {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                    rusqlite::params![
                        format!("activity.usage:{id}"),
                        json!({"wastedTurns": w}).to_string()
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    }
    // A red gate run on y.
    red(s, &y, 1, Some("assertion failed"));

    let r = report_json(&svc, &b, 60);
    let c = &r["context"];
    assert_eq!(c["known"], 3, "{c}");
    assert_eq!(c["unknown"], 1, "{c}");
    let d = c["deciles"].as_array().unwrap();
    assert_eq!(d.len(), 3, "{c}");
    // Three sessions fall in deciles 1, 4 and 7, smallest context first.
    assert_eq!(
        d.iter().map(|x| x["decile"].clone()).collect::<Vec<_>>(),
        [json!(1), json!(4), json!(7)]
    );
    assert_eq!(d[0]["ctxMin"], 10_000);
    assert_eq!(d[0]["turns"], 10);
    assert_eq!(d[0]["wastedTurns"], 1);
    assert_eq!(d[0]["wastedRate"], 0.1);
    assert_eq!(d[0]["redRate"], 0.0);
    // No turns or usage recorded: unknown, not zero.
    assert_eq!(d[1]["ctxMax"], 50_000);
    assert!(
        d[1]["turns"].is_null() && d[1]["wastedTurns"].is_null(),
        "{c}"
    );
    assert!(d[1]["wastedRate"].is_null(), "{c}");
    assert_eq!(d[1]["redRate"], 1.0);
    assert_eq!(d[2]["wastedRate"], 0.25);

    let cwd = tempfile::tempdir().unwrap();
    let o = thrust(cwd.path(), &f.path(), &["board", "report", "--board", &b]);
    assert!(o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    for want in [
        "context by size decile: 3 sessions with a peak context, 1 unknown",
        "  d1 10000-10000 tokens: 1 sessions, wasted 1 of 10 turns (10.0%), red 0.0%",
        "  d4 50000-50000 tokens: 1 sessions, wasted unknown, red 100.0%",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
}

/// Evidence of `kind` for `task` at minute `min`.
fn evidence(store: &Store, task: &str, kind: &str, ok: bool, min: i64, data: Value) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
                 VALUES (?1, 's', ?2, ?3, ?4, ?5)",
                rusqlite::params![task, kind, i64::from(ok), data.to_string(), at(min)],
            )?;
            Ok(())
        })
        .unwrap();
}

/// A gate verify run (`run` 1 or 2) on tree `sha`.
fn gate_run(store: &Store, task: &str, min: i64, run: i64, sha: &str, out: Option<&str>) {
    let mut data = json!({"argv": ["cargo", "test"], "gate": true, "run": run, "sha": sha});
    data["exitCode"] = json!(i32::from(out.is_some()));
    if let Some(o) = out {
        data["output"] = json!(o);
    }
    evidence(store, task, "verify", out.is_none(), min, data);
}

/// A Stop-hook check of the task: a block (`stop-check`) or a pass (`stop-check-pass`).
fn stop_check(store: &Store, board: &str, task: &str, min: i64, pass: bool) {
    let action = if pass {
        "stop-check-pass"
    } else {
        "stop-check"
    };
    event(
        store,
        board,
        min,
        "observed",
        Some(task),
        json!({"action": action}),
    );
}

/// Integration drift: a task counts when its last own check before the gate was green and its
/// gate on the joined tree went red; a flaky red, a red on the target too, a task with no green
/// own check and fix tasks do not.
#[test]
fn drift_counts_own_green_tasks_whose_gate_went_red() {
    let f = setup();
    let svc = f.svc();
    let keys = [
        "t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9", "t1-fix-1",
    ];
    let v = create(
        &svc,
        "/repo",
        "drift",
        keys.iter().map(|k| planned(k, &[])).collect(),
        None,
    );
    let b = v.board.id.clone();
    let id = |k: &str| task_by_key(&svc, &b, k).id;
    let s = &f.store;
    let test = |k: &str, ok: bool, min: i64| {
        evidence(s, &id(k), "test", ok, min, json!({"command": "cargo test"}));
    };
    let semantic = "error[E0599]: no method named `x`";

    // t1: green test, red gate (a compile error).
    test("t1", true, 10);
    gate_run(s, &id("t1"), 20, 1, "s1", Some(semantic));
    gate_run(s, &id("t1"), 21, 2, "s1", Some(semantic));
    // t2: the stop check blocked, then passed; red gate of a format check.
    stop_check(s, &b, &id("t2"), 5, false);
    stop_check(s, &b, &id("t2"), 9, true);
    gate_run(
        s,
        &id("t2"),
        20,
        1,
        "s2",
        Some("Diff in src/t2/lib.rs at line 1:"),
    );
    // t3: red first run, green on the rerun of the same tree: flaky.
    test("t3", true, 10);
    gate_run(s, &id("t3"), 20, 1, "s3", Some(semantic));
    gate_run(s, &id("t3"), 21, 2, "s3", None);
    // t4: its last own test failed.
    test("t4", true, 5);
    test("t4", false, 10);
    gate_run(s, &id("t4"), 20, 1, "s4", Some(semantic));
    // t5: green test, red gate, and the base check of the target was red too.
    test("t5", true, 10);
    gate_run(s, &id("t5"), 20, 1, "s5", Some(semantic));
    gate_run(s, &id("t5"), 21, 2, "s5", Some(semantic));
    s.write(|tx| {
        tx.execute(
            "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha,
               state, updated_at) VALUES ('m5', ?1, ?2, 1, 'br', 'h', 'held', ?3)",
            rusqlite::params![b, id("t5"), at(22)],
        )?;
        tx.execute(
            "INSERT INTO gate_steps (item_id, step, ok, ms, cached, at)
             VALUES ('m5', 'base', 0, 1, 0, ?1)",
            [at(22)],
        )?;
        Ok(())
    })
    .unwrap();
    // t6: no own check recorded, green gate.
    gate_run(s, &id("t6"), 20, 1, "s6", None);
    // t7: `task verify` was green; the gate hit an environment failure.
    evidence(s, &id("t7"), "verify", true, 10, json!({"exitCode": 0}));
    gate_run(
        s,
        &id("t7"),
        20,
        1,
        "s7",
        Some("error: failed to remove file (os error 32)"),
    );
    // t8: the stop check passed, but a test failed after it.
    stop_check(s, &b, &id("t8"), 5, true);
    test("t8", false, 10);
    gate_run(s, &id("t8"), 20, 1, "s8", Some(semantic));
    // t9 never reached the gate; a fix task is left out however it went.
    test("t9", true, 10);
    test("t1-fix-1", true, 30);
    gate_run(s, &id("t1-fix-1"), 40, 1, "sf", Some(semantic));

    let r = report_json(&svc, &b, 120);
    let d = &r["drift"];
    assert_eq!(
        (
            d["gated"].clone(),
            d["ownGreen"].clone(),
            d["drifted"].clone(),
            d["baseRed"].clone()
        ),
        (json!(8), json!(5), json!(3), json!(1)),
        "{d}"
    );
    assert_eq!(d["rate"], 0.38, "3 of 8 gated tasks: {d}");
    assert_eq!(
        d["byClass"],
        json!({"semantic": 1, "infra": 1, "format": 1, "outsideScope": 0, "ownTest": 0, "unknown": 0})
    );
    let list: Vec<(String, String, String)> = d["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["key"].as_str().unwrap().to_owned(),
                t["class"].as_str().unwrap().to_owned(),
                t["ownCheck"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let want = |k: &str, c: &str, o: &str| (k.to_owned(), c.to_owned(), o.to_owned());
    assert_eq!(
        list,
        [
            want("t1", "semantic", "test"),
            want("t2", "format", "stop-check"),
            want("t7", "infra", "verify"),
        ]
    );
    assert_eq!(d["list"][0]["at"], at(20));
    // The per-task flag: null before the gate and for fix tasks.
    let flags: Vec<Value> = keys
        .iter()
        .map(|k| by_key(&r, k)["drifted"].clone())
        .collect();
    assert_eq!(
        flags,
        [
            json!(true),
            json!(true),
            json!(false),
            json!(false),
            json!(false),
            json!(false),
            json!(true),
            json!(false),
            Value::Null,
            Value::Null
        ]
    );

    let cwd = tempfile::tempdir().unwrap();
    let o = thrust(cwd.path(), &f.path(), &["board", "report", "--board", &b]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{text}");
    for want in [
        "integration drift: 3 of 8 gated tasks (38.0%): semantic 1, infra 1, format 1, outside scope 0, own test 0, unknown 0; 5 green on their own checks, 1 red on the target too (not counted)".to_owned(),
        format!("  {} {} format (own check: stop-check)", at(20), id("t2")),
    ] {
        assert!(text.contains(&want), "missing {want:?} in:\n{text}");
    }
    let (outside, _) = text.split_once("<untrusted-board-content>").unwrap();
    assert!(!outside.contains("t1-fix-1"), "keys stay in the block");
}

/// `--compare` pairs the drift of tasks gated on both boards (lower is better).
#[test]
fn compare_pairs_integration_drift() {
    let f = setup();
    let svc = f.svc();
    let board = |title: &str, red: bool| {
        let keys = ["k1", "k2", "k3", "k4"];
        let v = create(
            &svc,
            "/repo",
            title,
            keys.iter().map(|k| planned(k, &[])).collect(),
            None,
        );
        for k in keys {
            let t = task_by_key(&svc, &v.board.id, k).id;
            evidence(
                &f.store,
                &t,
                "test",
                true,
                10,
                json!({"command": "cargo test"}),
            );
            let out = red.then_some("error[E0599]: no method named `x`");
            gate_run(&f.store, &t, 20, 1, "s", out);
            gate_run(&f.store, &t, 21, 2, "s", out);
        }
        v.board.id
    };
    let old = board("old", true);
    let new = board("new", false);
    let r = serde_json::to_value(svc.report_compare_at(&new, &old, now(120)).unwrap()).unwrap();
    assert_eq!(r["drift"]["drifted"], 0);
    let m = r["comparison"]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["metric"] == "integrationDrift")
        .unwrap()
        .clone();
    assert_eq!(
        m,
        json!({"metric": "integrationDrift", "better": "lower", "pairs": 4, "medianDiff": -1.0,
               "ciLow": -1.0, "ciHigh": -1.0, "verdict": "improved"})
    );
}

/// A gate refusal of a write outside `task`'s scope, as the PreToolUse gate records it: an edit
/// tool names the file, a shell command carries it in the reason's `--path` hint.
fn refuse(db: &Path, task: &str, tool: &str, file: &str) {
    use thrust_board::hooks::refusals::{Kind, Refusal, record};
    let reason = format!(
        "thrust gate: {file} is outside the writeScope of task {task} (src/x/**). To write it, \
         ask for it: `thrust task scope-request {task} --path {file} --kind mechanical|additive`"
    );
    let input = if tool == "Edit" {
        json!({"file_path": format!("C:/r/.thrust/worktrees/w/{file}")})
    } else {
        json!({"command": format!("echo > {file}")})
    };
    record(
        db,
        &Refusal::new("s1", Kind::Denied, true, tool, &input, &reason, vec![]),
    );
}

/// A proposal row: `op` from `from` about `task`, citing `scope`.
fn proposal(store: &Store, board: &str, n: u32, p: (&str, &str, &str, &[&str], &str)) {
    let (op, task, from, scope, status) = p;
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO task_proposals (id, board_id, op, task_id, write_scope_json, reason,
                   proposed_by, proposed_from_task, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'r', 's', ?6, ?7, ?8)",
                rusqlite::params![
                    format!("p{n}"),
                    board,
                    op,
                    (!task.is_empty()).then_some(task),
                    json!(scope).to_string(),
                    (!from.is_empty()).then_some(from),
                    status,
                    at(1)
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

/// A board of tasks `keys`, each with scope `src/<key>/**`, of which `started` ran.
fn spill_board(
    svc: &Service<'_>,
    f: &Fixture,
    title: &str,
    keys: &[&str],
    started: &[&str],
) -> String {
    let v = create(
        svc,
        "/repo",
        title,
        keys.iter().map(|k| planned(k, &[])).collect(),
        None,
    );
    let b = v.board.id;
    for k in started {
        status(
            &f.store,
            &b,
            &task_by_key(svc, &b, k).id,
            2,
            "ready",
            "running",
        );
    }
    b
}

/// Scope spillover: gate refusals of a write outside the task's scope, proposals citing paths its
/// scope does not cover, and widenings of a running task, per task and for the board.
#[test]
fn spillover_counts_refusals_proposals_and_widenings() {
    let f = setup();
    let svc = f.svc();
    let b = spill_board(&svc, &f, "spill", &["a", "b", "c", "d"], &["a", "b", "d"]);
    let id = |k: &str| task_by_key(&svc, &b, k).id;
    let db = f.path();

    // a: two edits and a shell command refused on one file; b and d: one file each.
    refuse(&db, &id("a"), "Edit", "src/shared.rs");
    refuse(&db, &id("a"), "Edit", "src/shared.rs");
    refuse(&db, &id("a"), "Bash", "src/shared.rs");
    refuse(&db, &id("b"), "Edit", "src/other.rs");
    refuse(&db, &id("d"), "Edit", "src/<weird>.rs");
    // Not counted: a task of no board here, and an undecided call.
    refuse(&db, "t_elsewhere", "Edit", "src/shared.rs");
    {
        use thrust_board::hooks::refusals::{Kind, Refusal, record};
        let why = format!("outside the writeScope of task {}", id("a"));
        let input = json!({"command": "cd x"});
        record(
            &db,
            &Refusal::new("s1", Kind::Unsure, true, "Bash", &input, &why, vec![]),
        );
    }
    // a widened with the same file after it started.
    event(
        &f.store,
        &b,
        5,
        "board.edited",
        None,
        json!({"added": [], "removed": [], "updated": ["a"],
               "widened": [{"task": "a", "added": ["src/shared.rs"]}]}),
    );
    // Proposals: a follow-up from a citing one file outside a's scope and one inside; b widening
    // itself; and three that are not spillover (accepted update, another task's update, all in).
    proposal(
        &f.store,
        &b,
        1,
        (
            "add",
            "",
            &id("a"),
            &["src/shared.rs", "src/a/extra.rs"],
            "proposed",
        ),
    );
    proposal(
        &f.store,
        &b,
        2,
        (
            "update",
            &id("b"),
            &id("b"),
            &["src/b/**", "src/new.rs"],
            "proposed",
        ),
    );
    proposal(
        &f.store,
        &b,
        3,
        (
            "update",
            &id("b"),
            &id("b"),
            &["src/b/**", "src/late.rs"],
            "accepted",
        ),
    );
    proposal(
        &f.store,
        &b,
        4,
        (
            "update",
            &id("d"),
            &id("a"),
            &["src/d/**", "src/z.rs"],
            "proposed",
        ),
    );
    proposal(
        &f.store,
        &b,
        5,
        ("add", "", &id("a"), &["src/a/more.rs"], "proposed"),
    );

    let r = report_json(&svc, &b, 120);
    assert_eq!(
        r["spillover"],
        json!({
            "tasks": 3, "affected": 3, "refusals": 5, "proposals": 2, "widenings": 1,
            "total": 8, "rate": 2.67,
            "topPaths": [
                {"path": "src/shared.rs", "count": 5, "tasks": 1},
                {"path": "src/<weird>.rs", "count": 1, "tasks": 1},
                {"path": "src/new.rs", "count": 1, "tasks": 1},
                {"path": "src/other.rs", "count": 1, "tasks": 1},
            ]
        })
    );
    assert_eq!(
        by_key(&r, "a")["spillover"],
        json!({"refusals": 3, "proposals": 1, "widenings": 1, "total": 5, "paths": ["src/shared.rs"]})
    );
    assert_eq!(
        by_key(&r, "b")["spillover"],
        json!({"refusals": 1, "proposals": 1, "widenings": 0, "total": 2,
               "paths": ["src/new.rs", "src/other.rs"]})
    );
    assert_eq!(by_key(&r, "c")["spillover"], Value::Null, "never started");

    // The text report: counts outside the block, paths inside it with `<` escaped.
    let cwd = tempfile::tempdir().unwrap();
    let o = thrust(cwd.path(), &db, &["board", "report", "--board", &b]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{text}");
    let want = "scope spillover: 8 events over 3 started tasks (2.67 per task, 3 affected): 5 gate refusals, 2 proposals outside scope, 1 scope widenings; top paths below";
    assert!(text.contains(want), "missing {want:?} in:\n{text}");
    let (outside, inside) = text.split_once("<untrusted-board-content>").unwrap();
    assert!(!outside.contains("shared.rs"), "{outside}");
    assert!(
        inside.contains("spillover path src/shared.rs (5 times, 1 tasks)"),
        "{inside}"
    );
    assert!(inside.contains("src/&lt;weird>.rs"), "{inside}");
    assert!(
        inside.contains(&format!("spillover {}: src/shared.rs", id("a"))),
        "{inside}"
    );
}

/// A board with no refusal record, proposal or widening reports zero events, and one that never
/// started reports no rate.
#[test]
fn spillover_is_zero_without_events_and_unrated_before_any_start() {
    let f = setup();
    let svc = f.svc();
    let b = spill_board(&svc, &f, "quiet", &["a", "b"], &["a"]);
    let r = report_json(&svc, &b, 120);
    assert_eq!(
        r["spillover"],
        json!({"tasks": 1, "affected": 0, "refusals": 0, "proposals": 0, "widenings": 0,
               "total": 0, "rate": 0.0, "topPaths": []})
    );
    let idle = spill_board(&svc, &f, "idle", &["a"], &[]);
    let r = report_json(&svc, &idle, 120);
    assert_eq!(r["spillover"]["tasks"], 0);
    assert_eq!(r["spillover"]["rate"], Value::Null);
    let cwd = tempfile::tempdir().unwrap();
    let o = thrust(
        cwd.path(),
        &f.path(),
        &["board", "report", "--board", &idle],
    );
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(text.contains("scope spillover: no task started"), "{text}");
}

/// `--compare` pairs the spillover of tasks that started on both boards (lower is better).
#[test]
fn compare_pairs_scope_spillover() {
    let f = setup();
    let svc = f.svc();
    let keys = ["k1", "k2", "k3", "k4"];
    let old = spill_board(&svc, &f, "old", &keys, &keys);
    let new = spill_board(&svc, &f, "new", &keys, &keys);
    for k in keys {
        let t = task_by_key(&svc, &old, k).id;
        refuse(&f.path(), &t, "Edit", "src/shared.rs");
        refuse(&f.path(), &t, "Edit", "src/shared.rs");
    }
    let r = serde_json::to_value(svc.report_compare_at(&new, &old, now(120)).unwrap()).unwrap();
    assert_eq!(r["spillover"]["total"], 0);
    let m = r["comparison"]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["metric"] == "scopeSpillover")
        .unwrap()
        .clone();
    assert_eq!(
        m,
        json!({"metric": "scopeSpillover", "better": "lower", "pairs": 4, "medianDiff": -2.0,
               "ciLow": -2.0, "ciHigh": -2.0, "verdict": "improved"})
    );
}

/// The shadow verifier's section: runs by verdict, each task's first verdict against how its gate
/// went, reasons in the untrusted block; a board without runs reports as it always did.
#[test]
fn verifier_section_counts_verdicts_against_the_gate() {
    use thrust_board::service::verifier::{Done, Meta, Verdict};

    let f = setup();
    let svc = f.svc();
    let quiet = create(&svc, "/repo", "quiet", vec![planned("a", &[])], None)
        .board
        .id;
    let r = report_json(&svc, &quiet, 120);
    assert!(r.get("verifier").is_none(), "{r}");
    assert!(by_key(&r, "a").get("verifier").is_none(), "{r}");

    let tasks = vec![planned("a", &[]), planned("b", &[]), planned("c", &[])];
    let b = create(&svc, "/repo", "verified", tasks, None).board.id;
    let id = |k: &str| task_by_key(&svc, &b, k).id;
    landed(&f.store, &b, &id("a"), "a", 1, None);
    landed(&f.store, &b, &id("b"), "b", 2, None);
    let run = |key: &str, head: &str, result: Result<(&str, &str, &[&str]), &str>| {
        let done = Done {
            meta: Meta {
                board_id: b.clone(),
                task_id: id(key),
                item_id: "m".into(),
                head: head.into(),
            },
            model: "sonnet".into(),
            result: result
                .map(|(v, why, unmet)| Verdict {
                    verdict: v.into(),
                    reason: why.into(),
                    unmet: unmet.iter().map(|u| (*u).to_owned()).collect(),
                })
                .map_err(str::to_owned),
            ms: 2000,
            diff_bytes: 10,
            cut: false,
            cost_usd: Some(0.25),
        };
        svc.verifier_record(&done).unwrap();
    };
    // Flagged, then landed on the first gate; clear, then needed two; no verdict; and a later
    // verdict of `a` that does not replace its first in the score.
    run("a", "h1", Ok(("fail", "closes <b> early", &["c1"])));
    run("b", "h2", Ok(("pass", "meets all", &[])));
    run("c", "h3", Err("timeout after 300s"));
    run("a", "h4", Ok(("pass", "now fine", &[])));

    let r = report_json(&svc, &b, 120);
    let v = &r["verifier"];
    assert_eq!(
        (
            v["runs"].clone(),
            v["pass"].clone(),
            v["fail"].clone(),
            v["unsure"].clone(),
            v["errors"].clone()
        ),
        (json!(4), json!(2), json!(1), json!(0), json!(1)),
        "{v}"
    );
    assert_eq!(v["meanS"], json!(2.0));
    assert_eq!(v["costUsd"], json!(1.0));
    assert_eq!(
        v["score"],
        json!({"decided": 2, "flaggedRed": 0, "flaggedGreen": 1, "clearRed": 1,
               "clearGreen": 0, "pending": 0})
    );
    assert_eq!(v["list"][0]["verdict"], "fail");
    assert_eq!(v["list"][0]["unmet"], json!(["c1"]));
    assert_eq!(v["list"][2]["verdict"], "error");
    assert_eq!(v["list"][2]["error"], "timeout after 300s");
    // A task shows its latest run.
    assert_eq!(by_key(&r, "a")["verifier"], "pass");
    assert_eq!(by_key(&r, "c")["verifier"], "error");

    let cwd = tempfile::tempdir().unwrap();
    let o = thrust(cwd.path(), &f.path(), &["board", "report", "--board", &b]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        text.contains("verifier (shadow, changes nothing): 4 runs: 2 pass, 1 fail, 0 unsure, 1 without a verdict, mean 2.0 s, $1.00; reasons below"),
        "{text}"
    );
    assert!(
        text.contains("against the gate, first verdict per task: 2 decided: flagged and red 0, flagged and green 1, clear and red 1, clear and green 0; 0 not decided yet"),
        "{text}"
    );
    // The model's words are inside the untrusted block, `<` escaped.
    let block = &text[text
        .find("<untrusted-board-content>")
        .expect("an untrusted block")..];
    assert!(
        block.contains(&format!(
            "verifier {} fail: closes &lt;b> early (unmet: c1)",
            id("a")
        )),
        "{block}"
    );
    assert!(block.contains("timeout after 300s"), "{block}");
    assert!(!text.contains("closes <b>"), "{text}");
    let o = thrust(
        cwd.path(),
        &f.path(),
        &["board", "report", "--board", &quiet],
    );
    assert!(!String::from_utf8_lossy(&o.stdout).contains("verifier"));
}
