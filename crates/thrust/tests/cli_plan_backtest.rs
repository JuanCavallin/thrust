//! `thrust plan backtest`: every lint replayed over stored board plans and scored against the
//! tasks' outcomes; `--write-policy` alone writes the lint policy.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::*;
use serde_json::{Value, json};
use thrust_core::plan::PlannedTask;
use thrust_store::rusqlite;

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

fn rule<'a>(v: &'a Value, code: &str) -> &'a Value {
    v["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == code)
        .unwrap_or_else(|| panic!("no rule {code}: {v}"))
}

/// A board of 12 tasks without criteria: `t0`..`t9` have no tier and went red (`t9` also had
/// its scope widened), `ok0` and `ok1` have a tier and landed first try. Returns the board id.
fn seeded(f: &Fixture, repo_key: &str) -> String {
    let mut tasks: Vec<PlannedTask> = (0..10).map(|i| planned(&format!("t{i}"), &[])).collect();
    for k in ["ok0", "ok1"] {
        let mut t = planned(k, &[]);
        t.extra.insert("tier".into(), json!("cheap"));
        tasks.push(t);
    }
    let board = create(&f.svc(), repo_key, "past", tasks, None).board.id;
    let view = f.svc().show(&board).unwrap();
    f.store
        .write(|tx| {
            for t in &view.tasks {
                let red = t.key.starts_with('t');
                tx.execute(
                    "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, at)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                    rusqlite::params![
                        t.id,
                        board,
                        t.key,
                        if red { "failed" } else { "landed" },
                        T0
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO events (board_id, seq, at, type, task_id, session_id, data_json)
                 VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE board_id = ?1),
                         ?2, 'board.edited', NULL, NULL, ?3)",
                rusqlite::params![
                    board,
                    T0,
                    json!({"added": [], "removed": [], "updated": ["t9"],
                           "widened": [{"task": "t9", "added": ["src/x/**"]}]})
                    .to_string()
                ],
            )?;
            Ok(())
        })
        .unwrap();
    board
}

#[test]
fn backtest_scores_each_rule_and_never_changes_severity() {
    let f = setup();
    let board = seeded(&f, "repo");
    let o = thrust(f.dir.path(), &f.path(), &["plan", "backtest", "--json"]);
    let v = json_of(&o);
    assert_eq!(v["tasks"], 12, "{v}");
    assert_eq!(v["badTasks"], 10, "{v}");
    assert_eq!(v["threshold"], 0.8);
    // The input set is frozen: board id and the last event read.
    assert_eq!(v["input"][0]["boardId"], board.as_str());
    assert!(v["input"][0]["throughSeq"].as_i64().unwrap() >= 1, "{v}");

    let tier = rule(&v, "TIER_MISSING");
    assert_eq!(
        (tier["flagged"].as_u64(), tier["bad"].as_u64()),
        (Some(10), Some(10))
    );
    assert_eq!(tier["precision"], 1.0);
    assert_eq!(tier["recall"], 1.0);
    assert_eq!(tier["redGates"], 10);
    assert_eq!(tier["scopeMisses"], 1);
    assert_eq!(tier["clears"], true, "{tier}");
    // No criteria anywhere: 12 flagged, 10 bad.
    let crit = rule(&v, "NO_CRITERIA");
    assert_eq!(crit["flagged"], 12);
    assert_eq!(crit["precision"], 0.833);
    // A plan-level preflight finding flags every task of the plan.
    let fast = rule(&v, "NO_FAST_CHECK");
    assert_eq!(
        (fast["lint"].as_bool(), fast["flagged"].as_u64()),
        (Some(false), Some(12))
    );
    assert_eq!(fast["clears"], true);
    // Only lints can be blocked.
    let q: Vec<&str> = v["qualifying"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert!(
        q.contains(&"TIER_MISSING") && q.contains(&"NO_CRITERIA"),
        "{q:?}"
    );
    assert!(!q.contains(&"NO_FAST_CHECK"));
    assert_eq!(v["policyWritten"], Value::Null);

    // The whole plan's score: one board is too few to judge.
    assert_eq!(v["plans"]["boards"], 1);
    assert_eq!(v["plans"]["proxyValid"], false);
    assert!(v["plans"]["reason"].as_str().unwrap().contains("under 20"));

    // A stricter threshold: 0.833 no longer clears.
    let v = json_of(&thrust(
        f.dir.path(),
        &f.path(),
        &["plan", "backtest", "--threshold", "0.9", "--json"],
    ));
    assert_eq!(rule(&v, "NO_CRITERIA")["clears"], false);
    assert_eq!(v["qualifying"], json!(["TIER_MISSING"]));

    let o = thrust(f.dir.path(), &f.path(), &["plan", "backtest"]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{text}");
    assert!(text.contains("TIER_MISSING: n=10"), "{text}");
    assert!(text.contains("proxy_valid=false"), "{text}");
    assert!(text.contains("severities unchanged"), "{text}");
    assert!(!f.dir.path().join(".thrust/lint-policy.json").exists());

    let o = thrust(
        f.dir.path(),
        &f.path(),
        &["plan", "backtest", "--threshold", "2"],
    );
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn write_policy_writes_only_the_qualifying_lints() {
    let f = setup();
    let repo = f.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(ok.success());
    let key = thrust_git::repo_key(&repo).unwrap().unwrap().key;
    seeded(&f, &key);
    // A board of another repo is not this repo's input.
    seeded(&f, "elsewhere");

    let v = json_of(&thrust(
        &repo,
        &f.path(),
        &[
            "plan",
            "backtest",
            "--threshold",
            "0.9",
            "--write-policy",
            "--json",
        ],
    ));
    assert_eq!(v["input"].as_array().unwrap().len(), 1, "{v}");
    let written: Value = serde_json::from_str(
        &std::fs::read_to_string(repo.join(".thrust/lint-policy.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(written, json!({"block": ["TIER_MISSING"]}));
    assert!(
        v["policyWritten"]
            .as_str()
            .unwrap()
            .ends_with("lint-policy.json")
    );
}
