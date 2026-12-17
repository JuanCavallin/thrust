//! Gate output becomes per-test rows in `test_results` and, for `cargo xtask ci`, separate
//! fmt, clippy and test rows in `gate_steps`.

mod common;

use common::*;
use thrust_board::service::timings::record_gate_output;
use thrust_store::rusqlite;

fn item(f: &Fixture) {
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
                 VALUES ('b', 'r', 't', 'running', 'x', 'x')",
                [],
            )?;
            tx.execute(
                "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha,
                   state, attempt, updated_at)
                 VALUES ('m', 'b', 't1', 1, 'br', 'h', 'running', 2, 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
}

fn rows(f: &Fixture, sql: &str) -> Vec<(String, String, Option<i64>)> {
    f.store
        .read(|c| {
            let mut st = c.prepare(sql)?;
            let r = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(r.collect::<Result<Vec<_>, rusqlite::Error>>()?)
        })
        .unwrap()
}

#[test]
fn nextest_lines_store_outcomes_and_durations() {
    let f = setup();
    item(&f);
    let svc = f.svc();
    let out = "        PASS [   0.012s] core a::fast\n        FAIL [   2.500s] core a::slow\n";
    record_gate_output(&svc, "m", "verify", out, 3000, 100).unwrap();
    let got = rows(
        &f,
        "SELECT test_id, outcome, duration_ms FROM test_results ORDER BY test_id",
    );
    assert_eq!(
        got,
        [
            ("core a::fast".into(), "pass".into(), Some(12)),
            ("core a::slow".into(), "fail".into(), Some(2500)),
        ]
    );
    let (task, attempt): (String, i64) = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT task_id, attempt FROM test_results LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!((task.as_str(), attempt), ("t1", 2));
}

#[test]
fn libtest_lines_have_no_duration() {
    let f = setup();
    item(&f);
    let svc = f.svc();
    record_gate_output(
        &svc,
        "m",
        "verify",
        "test x::y ... ok\ntest x::z ... FAILED\n",
        1,
        101,
    )
    .unwrap();
    let got = rows(
        &f,
        "SELECT test_id, outcome, duration_ms FROM test_results ORDER BY test_id",
    );
    assert_eq!(
        got,
        [
            ("x::y".into(), "pass".into(), None),
            ("x::z".into(), "fail".into(), None),
        ]
    );
}

#[test]
fn xtask_ci_steps_get_their_own_rows() {
    let f = setup();
    item(&f);
    let svc = f.svc();
    let out = "xtask ci: cargo fmt --all --check\nxtask ci: step fmt ok 120ms\n\
               xtask ci: step clippy ok 4500ms\nxtask ci: step test failed 9000ms\n";
    record_gate_output(&svc, "m", "verify", out, 14000, 1).unwrap();
    let got = rows(
        &f,
        "SELECT step, CAST(ok AS TEXT), ms FROM gate_steps ORDER BY id",
    );
    let got: Vec<_> = got
        .into_iter()
        .map(|(s, ok, ms)| (s, ok, ms.unwrap()))
        .collect();
    assert_eq!(
        got,
        [
            ("fmt".to_owned(), "1".to_owned(), 120),
            ("clippy".to_owned(), "1".to_owned(), 4500),
            ("test".to_owned(), "0".to_owned(), 9000),
        ]
    );
}

#[test]
fn unknown_items_and_plain_output_record_nothing() {
    let f = setup();
    item(&f);
    let svc = f.svc();
    record_gate_output(&svc, "nope", "verify", "test a ... ok\n", 1, 0).unwrap();
    record_gate_output(&svc, "m", "verify", "compiling...\n", 1, 0).unwrap();
    assert!(rows(&f, "SELECT test_id, outcome, duration_ms FROM test_results").is_empty());
}
