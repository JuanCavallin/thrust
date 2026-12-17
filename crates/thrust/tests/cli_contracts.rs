//! The schema v10 contracts: the plan's `check` argv on the board, `board report`, `board wait`,
//! `thrust help`, and the outcome the merge runner records when an item lands or fails for good.
//! The schema v11 contracts: `thrust check`, `thrust gate review|rules` and
//! `thrust task scope-request` in usage and dispatched, and doctor and `db check` on schema 11.

mod common;
mod gitrepo;

use std::path::Path;
use std::process::{Command, Output};

use common::*;
use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, drain_with};
use thrust_board::service::merge::{self, ItemState};
use thrust_board::service::{BoardMode, Service};
use thrust_core::outcome::Outcome;
use thrust_store::{OpenMode, Store, rusqlite};

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn json_out(o: &Output) -> Value {
    let text = stdout(o);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}{}", stderr(o)))
}

/// A repo with a two-task `plan.json` (`extra` merged into the plan object).
fn repo_with_plan(extra: Value) -> Repo {
    let repo = Repo::new();
    let mut plan = json!({"request": "demo", "tasks": [
        {"key": "a", "title": "Do A", "acceptance": "w", "writeScope": ["src/a.ts"],
         "dependsOnKeys": [], "workflowId": "default"},
        {"key": "b", "title": "Do B", "acceptance": "w", "writeScope": ["src/b.ts"],
         "dependsOnKeys": [], "workflowId": "default"}]});
    for (k, v) in extra.as_object().unwrap() {
        plan[k] = v.clone();
    }
    write(&repo.root, "plan.json", &plan.to_string());
    repo
}

#[test]
fn help_lists_report_and_wait_without_opening_the_db() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    for args in [&["help", "board"][..], &["board", "report", "--help"]] {
        let o = thrust(d.path(), &db, args);
        assert!(o.status.success(), "{args:?}");
        let text = stdout(&o);
        assert!(text.contains("board report"), "{text}");
        assert!(text.contains("board wait [--timeout 30m]"), "{text}");
    }
    assert!(!db.exists(), "help never creates the DB");
}

#[test]
fn usage_lists_check_gate_review_rules_and_scope_request() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("board.sqlite");
    let o = thrust(d.path(), &db, &["help"]);
    assert!(o.status.success());
    let text = stdout(&o);
    for want in [
        "check test|build|lint [--task <id>] [--filter <text>]",
        "check output <handle> [--failure <n>] [--page <n>]",
        "gate review [--since <dur>]",
        "gate rules [rm <id>]",
        "task scope-request <id> --path <path> --kind mechanical|additive|modifying|breaking --why <t>",
        "task sibling-diff <id> [--path <path>]",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    for (topic, want) in [("check", "check output"), ("gate", "gate rules")] {
        let o = thrust(d.path(), &db, &["help", topic]);
        assert!(stdout(&o).contains(want), "{topic}: {}", stdout(&o));
    }
    assert!(!db.exists(), "help never creates the DB");
}

#[test]
fn check_gate_and_scope_request_dispatch_to_their_commands() {
    let repo = repo_with_plan(json!({}));
    let (cwd, db) = (&repo.root, repo.dir.path().join("board.sqlite"));
    for args in [
        &["board", "create", "plan.json", "--session", "p"][..],
        &["board", "start", "--session", "p"],
    ] {
        assert!(thrust(cwd, &db, args).status.success(), "{args:?}");
    }
    let o = thrust(cwd, &db, &["task", "claim", "--session", "w", "--json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let id = json_out(&o)["id"].as_str().unwrap().to_owned();

    // Usage errors (exit 2) are the commands' own: each one is reached.
    for (args, want) in [
        (
            &["check", "fmt", "--task", &id][..],
            "unknown check kind fmt",
        ),
        (&["check", "output"], "missing check output handle"),
        (
            &["check", "output", "h", "--page", "0"],
            "--page must be a positive integer",
        ),
        (&["gate", "review", "--since", "soon"], "--since soon"),
        (&["gate", "rules", "rm", "x"], "rule id x is not a number"),
        (&["gate", "bogus"], "unknown command: gate bogus"),
        (
            &["task", "scope-request", &id, "--path", "src/c.ts"],
            "--kind",
        ),
        (
            &[
                "task",
                "scope-request",
                &id,
                "--path",
                "a",
                "--kind",
                "big",
                "--why",
                "w",
            ],
            "unknown --kind big",
        ),
    ] {
        let o = thrust(cwd, &db, args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains(want), "{args:?}: {}", stderr(&o));
    }
    // Well-formed calls reach the service (a stub until its task lands): never a usage error.
    for args in [
        &["check", "test", "--session", "w"][..],
        &["check", "output", "h1", "--failure", "1"],
        &["gate", "review", "--since", "7d"],
        &["gate", "rules"],
        &[
            "task",
            "scope-request",
            &id,
            "--path",
            "src/c.ts",
            "--kind",
            "additive",
            "--why",
            "w",
            "--session",
            "w",
        ],
        &["task", "sibling-diff", &id, "--session", "w"],
    ] {
        let o = thrust(cwd, &db, args);
        assert_ne!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(!stderr(&o).contains("unknown command"), "{args:?}");
    }
    // A worker checks and asks only for its own task.
    let other = thrust(cwd, &db, &["board", "show", "--json"]);
    let other = json_out(&other)["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .find(|t| *t != id)
        .unwrap();
    for args in [
        &["check", "test", "--task", &other, "--session", "w"][..],
        &["task", "sibling-diff", &other, "--session", "w"],
    ] {
        let o = thrust(cwd, &db, args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(stderr(&o).contains("own task"), "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn doctor_and_db_check_report_schema_12() {
    let repo = Repo::new();
    let (cwd, db) = (&repo.root, repo.dir.path().join("board.sqlite"));
    let o = thrust(cwd, &db, &["board", "list", "--json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v = json_out(&thrust(cwd, &db, &["db", "check", "--json"]));
    assert_eq!(v["schemaVersion"], thrust_store::SCHEMA_VERSION, "{v}");
    let o = thrust(cwd, &db, &["doctor", "--json"]);
    let v: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(v["db"]["version"], thrust_store::SCHEMA_VERSION, "{v}");
    assert_eq!(
        v["db"]["binaryVersion"],
        thrust_store::SCHEMA_VERSION,
        "{v}"
    );
}

#[test]
fn the_contracts_2_commands_exit_not_implemented() {
    let repo = Repo::new();
    let (cwd, db) = (&repo.root, repo.dir.path().join("board.sqlite"));
    for args in [
        &["plan", "scaffold", "plan.json"][..],
        &["plan", "backtest", "plan.json"],
        &["stats", "export"],
    ] {
        let o = thrust(cwd, &db, args);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", stderr(&o));
        assert!(
            stderr(&o).contains("not implemented"),
            "{args:?}: {}",
            stderr(&o)
        );
    }
}

#[test]
fn board_create_stores_the_plan_check_and_refuses_a_bad_one() {
    let check = json!({"verify": ["cargo", "test"], "check": ["cargo", "check"]});
    let repo = repo_with_plan(check);
    let (cwd, db) = (&repo.root, repo.dir.path().join("board.sqlite"));
    let o = thrust(cwd, &db, &["board", "create", "plan.json", "--json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v = json_out(&o);
    let id = v["board"]["id"].as_str().unwrap().to_owned();
    let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    let svc = Service::new(&store, false);
    let want = vec!["cargo".to_owned(), "check".to_owned()];
    assert_eq!(svc.board_check(&id).unwrap(), Some(want));
    svc.set_board_check(&id, None).unwrap();
    assert_eq!(svc.board_check(&id).unwrap(), None);

    let bad = repo_with_plan(json!({"check": "cargo check"}));
    let o = thrust(&bad.root, &db, &["board", "create", "plan.json"]);
    assert_eq!(o.status.code(), Some(1));
    let err = stderr(&o);
    let want = "\"check\" must be a non-empty argv array";
    assert!(err.contains(want), "{err}");
    // `plan check` refuses it too.
    let o = thrust(&bad.root, &db, &["plan", "check", "plan.json"]);
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn board_report_and_wait_read_the_board() {
    let repo = repo_with_plan(json!({}));
    let (cwd, db) = (&repo.root, repo.dir.path().join("board.sqlite"));
    for args in [
        &["board", "create", "plan.json", "--session", "p"][..],
        &["board", "start", "--session", "p"],
    ] {
        assert!(thrust(cwd, &db, args).status.success(), "{args:?}");
    }
    let o = thrust(cwd, &db, &["board", "report", "--json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let r = json_out(&o);
    assert_eq!(r["status"], "running");
    assert_eq!(r["totals"]["landed"], 0);
    assert_eq!(r["outcomes"], json!([]));
    let o = thrust(cwd, &db, &["board", "report"]);
    assert!(stdout(&o).contains("no outcomes yet"), "{}", stdout(&o));

    // Two ready tasks can still move: the wait times out with exit 4.
    let o = thrust(cwd, &db, &["board", "wait", "--timeout", "1", "--json"]);
    assert_eq!(o.status.code(), Some(4), "{}", stdout(&o));
    let w = json_out(&o);
    assert_eq!(w["settled"], false);
    assert_eq!(w["outcome"], "timeout");
    assert_eq!(w["moving"].as_array().unwrap().len(), 2);
    let o = thrust(cwd, &db, &["board", "wait", "--timeout", "soon"]);
    assert_eq!(o.status.code(), Some(2));

    // A worker may read both.
    let o = thrust(cwd, &db, &["task", "claim", "--session", "w"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let o = thrust(cwd, &db, &["board", "report", "--session", "w"]);
    assert!(o.status.success(), "{}", stderr(&o));

    assert!(thrust(cwd, &db, &["board", "cancel"]).status.success());
    let o = thrust(cwd, &db, &["board", "wait", "--json"]);
    assert_eq!(o.status.code(), Some(0));
    let w = json_out(&o);
    assert_eq!(w["settled"], true);
    assert_eq!(w["status"], "cancelled");
}

/// Drains the queue once with a verify that is red wherever `RED` exists.
fn drain(svc: &Service<'_>, f: &Fixture) {
    let lock = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    let o = DrainOptions {
        verify: Box::new(|_, cwd| RunResult {
            exit: i32::from(cwd.join("RED").exists()),
            output_tail: "boom".into(),
            timed_out: false,
        }),
        ..DrainOptions::new(true)
    };
    drain_with(svc, &lock, o).unwrap();
}

/// Starts `key` as `session`, commits `rel` in its worktree, then `task done` there.
fn done(svc: &Service<'_>, repo: &Repo, b: &str, key: &str, rel: &str) -> String {
    let t = task_by_key(svc, b, key);
    let s = format!("s-{key}");
    let (_, wt) = svc.start_task(&t.id, &s, None, &repo.root).unwrap();
    write(&wt.path, rel, "x\n");
    commit_all(&wt.path, &format!("edit {rel}"));
    let wi = info(&wt.path);
    svc.mark_review(&t.id, &s, Some(&wi)).unwrap();
    t.id
}

const SESSION_SQL: &str = "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at,
       tokens_in, tokens_out, cost_usd)
     VALUES ('rs1', 'r1', ?1, 'w', '2026-01-01T00:00:00.000Z', 100, 20, 0.5)";

#[test]
fn merge_runner_records_landed_and_failed_outcomes() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let tasks = [("a", "src/a/**"), ("b", "src/b/**")];
    let (mode, target) = (BoardMode::Worktree, Some("main"));
    let b = board(&svc, &repo, mode, target, &tasks, Some(&["check"]));
    let a = done(&svc, &repo, &b, "a", "src/a/new.txt");
    // No fix generations, so an owned red cannot get a fix task and fails for good; and the
    // spend of a headless session on `a`, summed into its outcome.
    f.store
        .write(|tx| {
            let limit = format!("ui.fix_limit:{b}");
            let sql = "INSERT INTO meta (key, value) VALUES (?1, '0')";
            tx.execute(sql, [limit])?;
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r1', ?1, 1, '2026-01-01T00:00:00.000Z', 1)",
                [&b],
            )?;
            tx.execute(SESSION_SQL, rusqlite::params![a])?;
            Ok(())
        })
        .unwrap();
    drain(&svc, &f);
    let bt = done(&svc, &repo, &b, "b", "RED");
    drain(&svc, &f);

    let items = merge::queue::list(&svc, None).unwrap();
    let held = items.iter().find(|i| i.task_id == bt).unwrap();
    assert_eq!(held.state, ItemState::Held, "{held:?}");

    let out = svc.outcomes(&b).unwrap();
    assert_eq!(out.len(), 2, "{out:?}");
    let (la, fb) = (&out[0], &out[1]);
    assert_eq!((&la.task_id, la.key.as_str()), (&a, "a"));
    assert_eq!((la.outcome, la.attempts), (Outcome::Landed, 1));
    assert!(la.gate_sha.is_some());
    assert_eq!((la.tokens_in, la.tokens_out), (100, 20));
    assert_eq!(la.cost_usd, Some(0.5));
    assert_eq!(la.started_at.as_deref(), Some(T0));
    assert_eq!((&fb.task_id, fb.outcome), (&bt, Outcome::Failed));
    let why = fb.reason.as_deref().unwrap_or_default();
    assert!(why.contains("fix generations"), "{why}");
    assert_eq!((fb.tokens_in, fb.cost_usd), (0, None));
    assert_eq!(fb.started_at, None);

    let r = svc.report(&b).unwrap();
    assert_eq!((r.totals.landed, r.totals.failed), (1, 1));
    assert_eq!(r.totals.cost_usd, Some(0.5));
}
