//! `thrust plan lint|repair|route` through the binary: exit codes, `--json` shapes, the cached
//! architecture map feeding lint, repair with `--write`, routes and history-calibrated estimates.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::rusqlite::{Connection, params};

#[path = "common/machine.rs"]
mod machine;

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = machine::pin_machine(
        Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(cwd)
            .env("THRUST_BOARD_DB", db)
            .env_remove("THRUST_SESSION"),
    )
    .output()
    .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn json_of(cwd: &Path, db: &Path, args: &[&str], want: i32) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = thrust(cwd, db, &a);
    assert_eq!(code, want, "{args:?}: {out}{err}");
    assert_eq!(out.lines().count(), 1, "--json prints one line: {out}");
    serde_json::from_str(&out).unwrap()
}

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

fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    d
}

/// A planned task with a tier (so TIER_MISSING stays out of the pinned output); `extra` fields
/// are merged in.
fn task(key: &str, scope: &[&str], deps: &[&str], extra: Value) -> Value {
    let mut t = json!({
        "key": key, "title": format!("Do {key}"), "acceptance": "works",
        "writeScope": scope, "dependsOnKeys": deps, "workflowId": "default", "tier": "standard",
    });
    if let Value::Object(m) = extra {
        for (k, v) in m {
            t[k] = v;
        }
    }
    t
}

fn write_plan(dir: &Path, name: &str, tasks: Vec<Value>) -> String {
    let path = dir.join(name);
    std::fs::write(
        &path,
        json!({"request": "demo", "tasks": tasks}).to_string(),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

fn codes(v: &Value) -> Vec<String> {
    v["lints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["code"].as_str().unwrap().to_owned())
        .collect()
}

fn est(mode: f64) -> Value {
    json!({"estimate": {"low": mode * 0.8, "mode": mode, "high": mode * 1.5}})
}

#[test]
fn lint_exits_1_on_errors_wraps_keys_and_creates_no_db() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("db").join("board.sqlite");
    let bad = write_plan(
        d.path(),
        "bad.json",
        vec![task(
            "a<b",
            &["src/a.rs"],
            &[],
            json!({"criteria": [{"id": "c1", "text": "it works", "test": null}]}),
        )],
    );
    let v = json_of(d.path(), &db, &["plan", "lint", &bad], 1);
    assert_eq!(v["ok"], false);
    assert_eq!(
        (v["errors"].clone(), v["arch_map"].clone()),
        (json!(1), json!(false))
    );
    assert_eq!(codes(&v), ["CRITERION_WITHOUT_TEST"]);
    assert_eq!(v["lints"][0]["severity"], "error");
    assert_eq!(v["lints"][0]["keys"], json!(["a<b"]));

    let (code, out, _) = thrust(d.path(), &db, &["plan", "lint", &bad]);
    assert_eq!(code, 1);
    assert!(
        out.starts_with("plan lint: 1 errors, 0 warnings (architecture map: none)\n"),
        "{out}"
    );
    assert!(out.contains("<untrusted-board-content>\n- error CRITERION_WITHOUT_TEST: "));
    assert!(out.contains("a&lt;b") && !out.contains("a<b"), "{out}");

    let good = write_plan(
        d.path(),
        "good.json",
        vec![task(
            "a",
            &["src/a.rs"],
            &[],
            json!({"criteria": [{"id": "c1", "text": "it works", "test": "cargo test"}]}),
        )],
    );
    let (code, out, err) = thrust(d.path(), &db, &["plan", "lint", &good]);
    assert_eq!(
        (code, out.as_str()),
        (0, "plan lint clean: 1 tasks (architecture map: none)\n"),
        "{err}"
    );
    assert!(!db.exists(), "plan lint never creates the DB");

    let (code, _, err) = thrust(d.path(), &db, &["plan", "lint"]);
    assert_eq!(code, 2, "{err}");
}

#[test]
fn lint_reads_the_cached_arch_map_for_contracts_exports_and_coupling() {
    let d = repo();
    let r = d.path();
    std::fs::create_dir_all(r.join("src")).unwrap();
    std::fs::write(r.join("src/api.rs"), "pub struct Store;\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "api"]);
    let db = r.join("board.sqlite");
    let plan = write_plan(
        r,
        "plan.json",
        vec![
            task("setup", &["build.rs"], &[], json!({})),
            task("api", &["src/api.rs"], &["setup"], json!({})),
            task(
                "user",
                &["lib/user.rs"],
                &[],
                json!({"interfaces": {"consumes": ["pub struct Store"]}}),
            ),
            task("x", &["src/x.rs"], &["api"], json!({})),
            task("y", &["src/y.rs"], &["api"], json!({})),
        ],
    );

    // No map cached yet: nothing knows src/api.rs, and Store has no producer.
    let v = json_of(r, &db, &["plan", "lint", &plan], 1);
    assert_eq!(v["arch_map"], false);
    let c = codes(&v);
    assert!(c.contains(&"INTERFACE_MISMATCH".to_owned()), "{c:?}");
    assert!(!c.contains(&"CONTRACTS_NOT_FIRST".to_owned()), "{c:?}");

    // Cache a map, then make its contract and coupling known.
    let (code, _, err) = thrust(r, &db, &["map", "arch", "--json"]);
    assert_eq!(code, 0, "{err}");
    let conn = Connection::open(&db).unwrap();
    let json: String = conn
        .query_row("SELECT json FROM arch_cache", [], |row| row.get(0))
        .unwrap();
    let mut m: Value = serde_json::from_str(&json).unwrap();
    let files = m["files"].as_array().unwrap();
    let api = files.iter().find(|f| f["path"] == "src/api.rs").unwrap();
    assert_eq!(api["exports"], json!(["Store"]));
    m["contracts"] = json!(["src/api.rs"]);
    m["coupling"] = json!([{"a": "src/x.rs", "b": "src/y.rs", "shared": 3, "degree": 80}]);
    conn.execute("UPDATE arch_cache SET json = ?1", params![m.to_string()])
        .unwrap();
    drop(conn);

    let v = json_of(r, &db, &["plan", "lint", &plan], 1);
    assert_eq!(v["arch_map"], true);
    let c = codes(&v);
    assert!(
        !c.contains(&"INTERFACE_MISMATCH".to_owned()),
        "Store is exported by the contract: {c:?}"
    );
    let lints = v["lints"].as_array().unwrap();
    let cnf = lints
        .iter()
        .find(|l| l["code"] == "CONTRACTS_NOT_FIRST")
        .expect("api is not in wave 0");
    assert_eq!(cnf["keys"][0], "api");
    let coupled = lints
        .iter()
        .find(|l| l["code"] == "COUPLED_SCOPES")
        .expect("x and y change together");
    assert_eq!(coupled["keys"], json!(["x", "y"]));
    assert_eq!(coupled["severity"], "warn");

    let (_, out, _) = thrust(r, &db, &["plan", "lint", &plan]);
    assert!(out.contains("(architecture map: cached)"), "{out}");
}

#[test]
fn repair_fixes_a_broken_plan_and_write_rewrites_it() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let plan = write_plan(
        d.path(),
        "plan.json",
        vec![
            task("Api Task", &["src\\api.rs"], &["ghost"], json!({})),
            task("web", &["./web//index.ts"], &["Api Task"], json!({})),
            task("web", &["docs/x.md"], &["web"], json!({})),
        ],
    );
    let (code, _, _) = thrust(d.path(), &db, &["plan", "check", &plan]);
    assert_eq!(code, 1, "the plan starts broken");

    let before = std::fs::read_to_string(&plan).unwrap();
    let v = json_of(d.path(), &db, &["plan", "repair", &plan], 0);
    assert_eq!(v["check"]["ok"], true);
    assert_eq!(v["written"], false);
    assert!(!v["fixes"].as_array().unwrap().is_empty());
    let keys: Vec<&str> = v["plan"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0], "api-task");
    assert_eq!(v["plan"]["tasks"][0]["writeScope"], json!(["src/api.rs"]));
    assert_eq!(v["plan"]["tasks"][0]["dependsOnKeys"], json!([]));
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap(),
        before,
        "no --write"
    );

    let (code, out, err) = thrust(d.path(), &db, &["plan", "repair", &plan, "--write"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("plan repair: "), "{out}");
    assert!(out.contains("\nrepaired plan ok: 3 tasks in "), "{out}");
    assert!(out.contains("\nwrote "), "{out}");
    assert!(out.contains("<untrusted-board-content>\n- fix "), "{out}");
    let written = std::fs::read_to_string(&plan).unwrap();
    assert!(!written.contains('\r') && written.ends_with("}\n"));

    let (code, out, err) = thrust(d.path(), &db, &["plan", "check", &plan]);
    assert_eq!(code, 0, "repaired file passes plan check: {out}{err}");
    let (code, out, _) = thrust(d.path(), &db, &["plan", "repair", &plan, "--write"]);
    assert_eq!(code, 0);
    assert_eq!(
        out, "plan repair: nothing to fix\nrepaired plan ok: 3 tasks in 3 waves\n",
        "repair is idempotent and does not rewrite"
    );
    assert_eq!(std::fs::read_to_string(&plan).unwrap(), written);
    assert!(!db.exists());
}

#[test]
fn repair_exits_1_when_the_repaired_plan_still_fails() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let plan = write_plan(
        d.path(),
        "plan.json",
        vec![
            task("a", &["src/a.rs"], &["b"], json!({})),
            task("b", &["src/b.rs"], &["a"], json!({})),
        ],
    );
    let v = json_of(d.path(), &db, &["plan", "repair", &plan], 1);
    assert_eq!(v["check"]["ok"], false);
    assert_eq!(v["check"]["problems"][0]["code"], "CYCLE");
    let (code, out, _) = thrust(d.path(), &db, &["plan", "repair", &plan]);
    assert_eq!(code, 1);
    assert!(out.contains("repaired plan invalid: 1 problems"), "{out}");
}

#[test]
fn route_sends_a_short_chain_to_one_session() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let plan = write_plan(
        d.path(),
        "plan.json",
        vec![
            task("a", &["src/a.rs"], &[], est(30.0)),
            task("b", &["src/b.rs"], &["a"], est(30.0)),
        ],
    );
    let v = json_of(d.path(), &db, &["plan", "route", &plan], 0);
    assert_eq!(v["route"], json!({"kind": "single"}));
    assert_eq!(v["critical_path"], json!(["a", "b"]));
    assert_eq!(
        v["boards"].as_array().unwrap().len(),
        4,
        "N = 1..=4 by default"
    );
    assert!(v["single"]["p50"].as_f64().unwrap() > 0.0);
    assert!(!v["reasons"].as_array().unwrap().is_empty());
    assert_eq!(v["estimates"]["a"]["source"], "plan");
    assert_eq!(v["estimates"]["a"]["mode"], 30.0);
    assert!(v["suggestions"].is_array());
    assert_eq!(v["max_coupling"], 0);

    // Deterministic for a seed.
    let again = json_of(d.path(), &db, &["plan", "route", &plan], 0);
    assert_eq!(again, v);

    let (code, out, err) = thrust(
        d.path(),
        &db,
        &["plan", "route", &plan, "--workers-max", "2"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("route: one session\none session: P50 "),
        "{out}"
    );
    assert!(out.contains("\nboard, 2 workers: P50 "), "{out}");
    assert!(!out.contains("board, 3 workers"), "{out}");
    assert!(out.contains("\nreasons:\n  "), "{out}");
    assert!(
        out.contains("<untrusted-board-content>\n- critical path: a -> b\n"),
        "{out}"
    );
    assert!(!db.exists(), "outside a repository route touches no DB");

    for bad in [
        vec!["--workers-max", "0"],
        vec!["--runs", "x"],
        vec!["--seed", "-1"],
    ] {
        let mut args = vec!["plan", "route", plan.as_str()];
        args.extend(bad);
        let (code, _, err) = thrust(d.path(), &db, &args);
        assert_eq!(code, 2, "{args:?}: {err}");
    }
}

/// Six independent tasks of exactly 40 minutes: tasks started together finish together, so they
/// meet at the merge gate.
fn even_tasks() -> Vec<Value> {
    (1..=6)
        .map(|i| {
            let extra = json!({
                "estimate": {"low": 40, "mode": 40, "high": 40},
                "criteria": [{"id": "c1", "text": "works", "test": "cargo test"}],
            });
            task(&format!("t{i}"), &[&format!("src/t{i}.rs")], &[], extra)
        })
        .collect()
}

#[test]
fn route_forecasts_the_configured_merge_batch() {
    let d = repo();
    let r = d.path();
    let db = r.join("board.sqlite");
    let plan = write_plan(r, "plan.json", even_tasks());
    let route = ["plan", "route", plan.as_str()];

    // No settings file: the default batch.
    let four = json_of(r, &db, &route, 0);
    assert_eq!(four["mergeBatch"], 4, "{four}");
    let (_, out, _) = thrust(r, &db, &route);
    assert!(out.contains("\nmerges: up to 4 tasks per check\n"), "{out}");

    std::fs::create_dir_all(r.join(".thrust")).unwrap();
    std::fs::write(
        r.join(".thrust/settings.json"),
        r#"{"merge": {"batch": 1}}"#,
    )
    .unwrap();
    let one = json_of(r, &db, &route, 0);
    assert_eq!(one["mergeBatch"], 1, "{one}");
    let p50 = |v: &Value| v["boards"][3]["p50"].as_f64().unwrap();
    assert!(p50(&four) < p50(&one), "{four}\n{one}");
}

#[test]
fn apply_forecasts_serial_merges_for_manual_approval() {
    let p50 = |approval: &str| {
        let d = repo();
        let r = d.path();
        let plan = write_plan(r, "plan.json", even_tasks());
        let args = [
            "plan",
            "apply",
            &plan,
            "--mode",
            "worktree",
            "--approval",
            approval,
            "--yes",
        ];
        let v = json_of(r, &r.join("board.sqlite"), &args, 0);
        assert_eq!(v["forecast"]["route"], "board", "{v}");
        v["forecast"]["p50"].as_f64().unwrap()
    };
    assert!(p50("auto") < p50("manual"));
}

#[test]
fn route_spreads_independent_work_over_a_board_and_refuses_an_invalid_plan() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let tasks: Vec<Value> = (1..=6)
        .map(|i| task(&format!("t{i}"), &[&format!("src/t{i}.rs")], &[], est(40.0)))
        .collect();
    let plan = write_plan(d.path(), "plan.json", tasks);
    let v = json_of(
        d.path(),
        &db,
        &["plan", "route", &plan, "--runs", "300", "--seed", "7"],
        0,
    );
    assert_eq!(v["route"]["kind"], "board", "{v}");
    assert!(v["route"]["workers"].as_u64().unwrap() >= 2);
    assert!(v["speedup"].as_f64().unwrap() > 1.0);

    let bad = write_plan(
        d.path(),
        "bad.json",
        vec![task("a", &["src/a.rs"], &["nope"], json!({}))],
    );
    let (code, out, err) = thrust(d.path(), &db, &["plan", "route", &bad]);
    assert_eq!(code, 1, "{out}");
    assert!(
        err.starts_with("invalid plan: run plan repair, then plan check\n"),
        "{err}"
    );
    assert!(err.contains("UNKNOWN_DEP"), "{err}");
}

#[test]
fn route_calibrates_estimates_from_the_repo_history() {
    let d = repo();
    let r = d.path();
    let db = r.join("board.sqlite");
    let one = json!({"criteria": [{"id": "c1", "text": "works", "test": "cargo test"}]});
    let board_plan = write_plan(
        r,
        "board.json",
        vec![
            task("a", &["src/a.rs"], &[], one.clone()),
            task("b", &["src/b.rs"], &[], one.clone()),
            task("c", &["src/c.rs"], &[], one.clone()),
        ],
    );
    let (code, _, err) = thrust(r, &db, &["board", "create", &board_plan]);
    assert_eq!(code, 0, "{err}");

    // a ran 30 minutes per its events; b ran 50 minutes in a headless session (its events say
    // 10, the session wins); c is not done and does not count.
    let conn = Connection::open(&db).unwrap();
    let id = |key: &str| -> (String, String) {
        conn.query_row(
            "SELECT id, board_id FROM tasks WHERE key = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    };
    let (a, board) = id("a");
    let (b, _) = id("b");
    let (c, _) = id("c");
    let mut seq = 10_000;
    let mut event = |task: &str, at: &str, kind: &str, to: &str| {
        seq += 1;
        let data = if kind == "task.status" {
            json!({"from": "x", "to": to}).to_string()
        } else {
            "{}".to_owned()
        };
        conn.execute(
            "INSERT INTO events (board_id, seq, at, type, task_id, session_id, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
            params![board, seq, at, kind, task, data],
        )
        .unwrap();
    };
    event(&a, "2026-01-01T00:00:00.000Z", "task.claimed", "");
    event(&a, "2026-01-01T00:00:00.000Z", "task.status", "running");
    event(&a, "2026-01-01T00:30:00.000Z", "task.status", "review");
    event(&a, "2026-01-01T02:00:00.000Z", "task.status", "done");
    event(&b, "2026-01-01T00:00:00.000Z", "task.status", "running");
    event(&b, "2026-01-01T00:10:00.000Z", "task.status", "review");
    event(&c, "2026-01-01T00:00:00.000Z", "task.status", "running");
    event(&c, "2026-01-01T05:00:00.000Z", "task.status", "review");
    conn.execute(
        "INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES ('r1', ?1, 1, ?2, 1)",
        params![board, "2026-01-01T00:00:00.000Z"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, ended_at, outcome)
         VALUES ('s1', 'r1', ?1, 'w', '2026-01-01T00:00:00.000Z', '2026-01-01T00:50:00.000Z', 'done')",
        params![b],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET status = 'done' WHERE key IN ('a', 'b')",
        [],
    )
    .unwrap();
    drop(conn);

    let plan = write_plan(
        r,
        "next.json",
        vec![
            task("z", &["src/z.rs"], &[], one.clone()),
            task("w", &["src/w.rs"], &["z"], est(12.0)),
        ],
    );
    let v = json_of(r, &db, &["plan", "route", &plan], 0);
    assert_eq!(v["priors"]["samples"], 2, "{}", v["priors"]);
    assert_eq!(v["priors"]["median_by_criteria"], json!({"1": 40.0}));
    assert_eq!(v["estimates"]["z"]["source"], "history");
    assert_eq!(v["estimates"]["z"]["mode"], 40.0);
    assert_eq!(v["estimates"]["w"]["source"], "plan");
    assert_eq!(v["estimates"]["w"]["mode"], 12.0);
    assert_eq!(v["arch_map"], true, "route builds a map in a repository");

    // Lint uses the same estimate map: 4 criteria scale the 1-criterion median to 160 min, over
    // the 120 min task limit (the no-history default would be 4 x 20 = 80).
    let four: Vec<Value> = (1..=4)
        .map(|i| json!({"id": format!("c{i}"), "text": "works", "test": "cargo test"}))
        .collect();
    let big = write_plan(
        r,
        "big.json",
        vec![task(
            "big",
            &["src/big.rs", "src/lib.rs"],
            &[],
            json!({"criteria": four}),
        )],
    );
    let lint = json_of(r, &db, &["plan", "lint", &big], 0);
    let too_large = lint["lints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["code"] == "TOO_LARGE")
        .unwrap_or_else(|| panic!("{lint}"));
    assert!(
        too_large["message"].as_str().unwrap().contains("160"),
        "{lint}"
    );
    // Two samples: the spin-up is still the cost model's constant and nothing is blended.
    assert_eq!(v["priors"]["spinup_min"], 0.5, "{}", v["priors"]);
    assert_eq!(v["priors"]["spinup_tokens"], 20_000);
    assert_eq!(v["priors"]["spinup_samples"], 0);
    assert_eq!(
        v["priors"]["merge_gate_min"], 3.0,
        "no landed merge: the constant"
    );
    assert_eq!(v["priors"]["merge_samples"], 0);
    assert!(!codes(&lint).contains(&"ESTIMATE_GAP".to_owned()), "{lint}");
}

#[test]
fn route_takes_the_spinup_from_single_session_tasks_and_blends_plan_estimates() {
    let d = repo();
    let r = d.path();
    let db = r.join("board.sqlite");
    let one = json!({"criteria": [{"id": "c1", "text": "works", "test": "cargo test"}]});
    let keys = ["a", "b", "c", "d", "e", "f", "g"];
    let board_plan = write_plan(
        r,
        "board.json",
        keys.iter()
            .map(|k| task(k, &[&format!("src/{k}.rs")], &[], one.clone()))
            .collect(),
    );
    let (code, _, err) = thrust(r, &db, &["board", "create", &board_plan]);
    assert_eq!(code, 0, "{err}");

    // a..f each ran in one 40 minute session whose first tool step came after 2 minutes, on
    // 400k tokens; g ran in two 20 minute sessions (a history sample, not a spin-up sample).
    let conn = Connection::open(&db).unwrap();
    let board: String = conn
        .query_row("SELECT board_id FROM tasks LIMIT 1", [], |row| row.get(0))
        .unwrap();
    conn.execute(
        "INSERT INTO runs (id, board_id, pid, started_at, workers) VALUES ('r1', ?1, 1, ?2, 1)",
        params![board, "2026-02-01T00:00:00.000Z"],
    )
    .unwrap();
    let session = |sid: &str, key: &str, hour: usize, len: u32, step: u32, tokens: (i64, i64)| {
        let task: String = conn
            .query_row("SELECT id FROM tasks WHERE key = ?1", params![key], |row| {
                row.get(0)
            })
            .unwrap();
        let at = |min: u32| format!("2026-02-01T{hour:02}:{min:02}:00.000Z");
        conn.execute(
            "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, ended_at, outcome,
                                       tokens_in, tokens_out)
             VALUES (?1, 'r1', ?2, 'w', ?3, ?4, 'done', ?5, ?6)",
            params![sid, task, at(0), at(len), tokens.0, tokens.1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO run_steps (session_id, at, tool, summary) VALUES (?1, ?2, 'Read', 'x')",
            params![sid, at(step)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO run_steps (session_id, at, tool, summary) VALUES (?1, ?2, 'Edit', 'y')",
            params![sid, at(step + 5)],
        )
        .unwrap();
    };
    for (i, k) in keys[..6].iter().enumerate() {
        session(&format!("s{i}"), k, i, 40, 2, (300_000, 100_000));
    }
    session("g1", "g", 7, 20, 10, (900_000, 100_000));
    session("g2", "g", 8, 20, 10, (900_000, 100_000));
    conn.execute("UPDATE tasks SET status = 'done'", [])
        .unwrap();
    // Three merges landed in 20, 30 and 40 seconds; a failed one is not a merge gate sample, nor
    // are the three a person merged by hand, which ran no gate.
    for i in 0..3 {
        conn.execute(
            "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
                                      started_at, updated_at, reason)
             VALUES (?1, ?2, 't', 1, 'b', 'h', 'landed', '2026-02-01T11:00:00.000Z',
                     '2026-02-01T11:00:01.000Z', 'merged by hand; thrust ran no check on it')",
            params![format!("hand{i}"), board],
        )
        .unwrap();
    }
    for (i, (secs, state)) in [
        (20, "landed"),
        (30, "landed"),
        (40, "landed"),
        (900, "failed"),
    ]
    .into_iter()
    .enumerate()
    {
        conn.execute(
            "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
                                      started_at, updated_at)
             VALUES (?1, ?2, 't', 1, 'b', 'h', ?3, '2026-02-01T10:00:00.000Z', ?4)",
            params![
                format!("m{i}"),
                board,
                state,
                format!("2026-02-01T10:{:02}:{:02}.000Z", secs / 60, secs % 60)
            ],
        )
        .unwrap();
    }
    drop(conn);

    let plan = write_plan(
        r,
        "next.json",
        vec![
            // z writes src/lib.rs, the wiring file both new files need (else SCOPE_MISS).
            task("z", &["src/z.rs", "src/lib.rs"], &[], one.clone()),
            task("w", &["src/w.rs"], &["z"], est(12.0)),
        ],
    );
    let v = json_of(r, &db, &["plan", "route", &plan], 0);
    let p = &v["priors"];
    assert_eq!(p["samples"], 7, "{p}");
    assert_eq!(p["median_by_criteria"], json!({"1": 40.0}));
    assert_eq!(p["spinup_samples"], 6, "{p}");
    assert_eq!(p["merge_samples"], 3, "{p}");
    assert_eq!(p["merge_gate_min"], 0.5, "the median gated merge, 30 s");
    assert_eq!(p["spinup_min"], 2.0);
    assert_eq!(
        p["spinup_tokens"], 20_000,
        "400k tokens x 2/40 of the session"
    );
    let floor = v["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|s| s.starts_with("Total work"))
        .unwrap_or_else(|| panic!("{v}"));
    assert!(
        floor.contains("3 x 2.0 min spin-up x 2 tasks = 12 min"),
        "{floor}"
    );

    // 7 samples weigh the prior 7/17 against the planner's 12 min: (10 x 12 + 7 x 40) / 17.
    assert_eq!(v["estimates"]["w"]["source"], "blended");
    let mode = v["estimates"]["w"]["mode"].as_f64().unwrap();
    assert!((mode - 400.0 / 17.0).abs() < 1e-9, "{mode}");
    assert_eq!(v["estimates"]["z"]["source"], "history");
    assert_eq!(v["estimates"]["z"]["mode"], 40.0);

    // Lint warns that the planner's 12 min is over 2x from the history's 40 min.
    let lint = json_of(r, &db, &["plan", "lint", &plan], 0);
    let gap: Vec<&Value> = lint["lints"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["code"] == "ESTIMATE_GAP")
        .collect();
    assert_eq!(gap.len(), 1, "{lint}");
    assert_eq!(gap[0]["keys"], json!(["w"]));
    assert_eq!(gap[0]["severity"], "warn");

    // The gate got slower: ten later merges of 8 minutes push the old ones out of the window. Their
    // ids sort first, so the order must come from the start time.
    let conn = Connection::open(&db).unwrap();
    for i in 0..10 {
        conn.execute(
            "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
                                      started_at, updated_at)
             VALUES (?1, ?2, 't', 1, 'b', 'h', 'landed', ?3, ?4)",
            params![
                format!("a{i}"),
                board,
                format!("2026-02-02T{i:02}:00:00.000Z"),
                format!("2026-02-02T{i:02}:08:00.000Z")
            ],
        )
        .unwrap();
    }
    drop(conn);
    let v = json_of(r, &db, &["plan", "route", &plan], 0);
    assert_eq!(v["priors"]["merge_samples"], 10, "{}", v["priors"]);
    assert_eq!(v["priors"]["merge_gate_min"], 8.0);
}
