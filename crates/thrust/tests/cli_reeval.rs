//! The re-evaluation loop (spec 2026-12-15 planner, section 6): `plan reeval` through the binary,
//! and the hooks after `task verify` and after a merge lands, in-process.

mod common;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, drain_with};
use thrust_board::service::merge::{self, ItemState};
use thrust_board::service::reeval::REEVAL_SESSION;
use thrust_board::service::{BoardMode, ProposalStatus, Service};
use thrust_core::plan::{PlanFile, PlannedTask};
use thrust_core::reeval::Trigger;
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite;

fn ran(exit: i32) -> RunResult {
    RunResult {
        exit,
        output_tail: if exit == 0 { "ok" } else { "boom" }.into(),
        timed_out: false,
    }
}

fn deferred(mut t: PlannedTask) -> PlannedTask {
    t.extra.insert(
        "expand".into(),
        json!({"mode": "deferred", "reason": "too big to plan now"}),
    );
    t
}

fn set_generation(svc: &Service<'_>, board: &str, generation: i64) {
    svc.store()
        .write(|tx| {
            tx.execute(
                "UPDATE boards SET reeval_generation = ?1 WHERE id = ?2",
                rusqlite::params![generation, board],
            )?;
            Ok(())
        })
        .unwrap();
}

fn generation(svc: &Service<'_>, board: &str) -> i64 {
    svc.store()
        .read(|c| {
            Ok(c.query_row(
                "SELECT reeval_generation FROM boards WHERE id = ?1",
                [board],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

/// The data of every event of `kind` on the board.
fn events_of(svc: &Service<'_>, board: &str, kind: &str) -> Vec<Value> {
    events(svc.store(), board)
        .into_iter()
        .filter(|e| e.1 == kind)
        .map(|e| e.4)
        .collect()
}

/// Runs the board's verify for `task` (claimed by `s1`) with a stand-in exit code.
fn verify(svc: &Service<'_>, task: &str, exit: i32) -> TaskStatus {
    svc.mark_review(task, "s1", None).unwrap();
    svc.verify_with(task, None, Some(Path::new("/r")), |_, _| ran(exit))
        .unwrap()
        .task
        .status
}

fn planner_inbox(svc: &Service<'_>, board: &str) -> Vec<String> {
    svc.inbox("planner", board)
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect()
}

#[test]
fn deferred_task_expands_once_after_its_dep_verifies() {
    let f = setup();
    let svc = f.svc();
    let b = create_by(
        &svc,
        "/r",
        "B",
        vec![
            planned("a", &[]),
            planned("c", &[]),
            deferred(planned("big", &["a"])),
        ],
        Some(&["check"]),
        Some("planner"),
    )
    .board
    .id;
    svc.start(&b).unwrap();
    let a = task_by_key(&svc, &b, "a").id;
    let c = task_by_key(&svc, &b, "c").id;
    let big = task_by_key(&svc, &b, "big").id;

    // Before its dep is done nothing expands.
    let dry = svc.reeval_board(&b, None, false, None).unwrap();
    assert!(dry.actions.is_empty(), "{dry:?}");

    svc.claim(&b, "s1", Some(&a), None).unwrap().unwrap();
    assert_eq!(verify(&svc, &a, 0), TaskStatus::Done);
    let applied = events_of(&svc, &b, "reeval.applied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(applied[0]["action"], json!({"kind": "expand", "task": big}));
    assert_eq!(applied[0]["trigger"], json!({"kind": "landed", "task": a}));
    let note = svc
        .get_task(&big)
        .unwrap()
        .unwrap()
        .note
        .unwrap_or_default();
    assert!(note.contains("sub-plan first"), "{note}");
    assert_eq!(generation(&svc, &b), 1);

    // Idempotent: another landing, a dry run and an explicit apply repeat nothing.
    svc.claim(&b, "s1", Some(&c), None).unwrap().unwrap();
    assert_eq!(verify(&svc, &c, 0), TaskStatus::Done);
    let trig = Trigger::Landed { task: c.clone() };
    assert!(
        svc.reeval_board(&b, Some(&trig), false, None)
            .unwrap()
            .actions
            .is_empty()
    );
    let again = svc
        .reeval_board(&b, Some(&trig), true, Some("planner"))
        .unwrap();
    assert!(again.actions.is_empty() && again.applied, "{again:?}");
    assert_eq!(events_of(&svc, &b, "reeval.applied").len(), 1);
    assert_eq!(generation(&svc, &b), 1, "an empty run uses no generation");
}

#[test]
fn two_reds_file_one_resplit_proposal_and_an_escalation_is_not_repeated() {
    let f = setup();
    let svc = f.svc();
    let b = create_by(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[])],
        Some(&["check"]),
        Some("planner"),
    )
    .board
    .id;
    svc.start(&b).unwrap();
    let a = task_by_key(&svc, &b, "a").id;
    svc.claim(&b, "s1", Some(&a), None).unwrap().unwrap();

    let resplits = |svc: &Service<'_>| -> Vec<String> {
        svc.proposals(&b, Some(ProposalStatus::Proposed))
            .unwrap()
            .into_iter()
            .filter(|p| p.task_id.as_deref() == Some(a.as_str()))
            .map(|p| {
                assert_eq!(p.proposed_by, REEVAL_SESSION);
                p.reason
            })
            .collect()
    };
    assert_eq!(verify(&svc, &a, 1), TaskStatus::Running);
    assert!(resplits(&svc).is_empty(), "one red is not enough");
    assert_eq!(verify(&svc, &a, 1), TaskStatus::Running);
    let open = resplits(&svc);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(
        open[0].starts_with("resplit: red after 2 attempts"),
        "{open:?}"
    );
    // A third red while the proposal is open files nothing new.
    assert_eq!(verify(&svc, &a, 1), TaskStatus::Running);
    assert_eq!(resplits(&svc).len(), 1);
    assert_eq!(events_of(&svc, &b, "reeval.applied").len(), 1);

    // At the generation cap a red escalates to the planner, once per task and trigger.
    set_generation(&svc, &b, 5);
    assert_eq!(verify(&svc, &a, 1), TaskStatus::Running);
    assert_eq!(verify(&svc, &a, 1), TaskStatus::Running);
    let escalations: Vec<String> = planner_inbox(&svc, &b)
        .into_iter()
        .filter(|m| m.contains("re-evaluation escalates"))
        .collect();
    assert_eq!(escalations.len(), 1, "{escalations:?}");
    assert!(escalations[0].contains("at the cap"), "{escalations:?}");
    assert_eq!(resplits(&svc).len(), 1);
    assert!(events_of(&svc, &b, "reeval.error").is_empty());
}

#[test]
fn reeval_error_is_an_event_and_never_fails_verify() {
    let f = setup();
    let svc = f.svc();
    let b = create_by(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[])],
        Some(&["check"]),
        Some("planner"),
    )
    .board
    .id;
    svc.start(&b).unwrap();
    let a = task_by_key(&svc, &b, "a").id;
    // A generation that does not read back: the snapshot fails.
    set_generation(&svc, &b, -1);
    assert!(svc.reeval_snapshot(&b).is_err());
    assert!(
        svc.reeval_after(&b, &Trigger::Red { task: a.clone() })
            .is_empty()
    );
    svc.claim(&b, "s1", Some(&a), None).unwrap().unwrap();
    assert_eq!(verify(&svc, &a, 0), TaskStatus::Done);
    let errors = events_of(&svc, &b, "reeval.error");
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0]["trigger"]["kind"], json!("red"));
    assert_eq!(errors[1]["trigger"], json!({"kind": "landed", "task": a}));
    assert!(errors[1]["error"].as_str().is_some_and(|e| !e.is_empty()));
}

// ---- the merge runner

fn merge_lock(f: &Fixture) -> MergeLock {
    match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    }
}

/// A started worktree-mode board on `main` with verify `["check"]`, made by `planner`.
fn wboard(svc: &Service<'_>, repo: &Repo, tasks: Vec<PlannedTask>) -> String {
    let plan = PlanFile {
        request: None,
        verify: Some(vec!["check".into()]),
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks,
    };
    let id = svc
        .create_board(
            &repo.id(),
            &plan,
            Some("B"),
            "plan.json",
            BoardMode::Worktree,
            Some("main"),
            Some("planner"),
        )
        .unwrap()
        .board
        .id;
    svc.start(&id).unwrap();
    id
}

/// Starts `key`, commits a file in its worktree, `task done`, then drains the queue green.
fn land(svc: &Service<'_>, f: &Fixture, repo: &Repo, b: &str, key: &str) -> String {
    let t = task_by_key(svc, b, key);
    let (_, wt) = svc.start_task(&t.id, "s1", None, &repo.root).unwrap();
    write(&wt.path, &format!("src/{key}/new.txt"), "new\n");
    commit_all(&wt.path, "work");
    svc.mark_review(&t.id, "s1", Some(&info(&wt.path))).unwrap();
    let l = merge_lock(f);
    let o = DrainOptions {
        verify: Box::new(|_, _| ran(0)),
        ..DrainOptions::new(true)
    };
    drain_with(svc, &l, o).unwrap();
    t.id
}

fn item_state(svc: &Service<'_>, task: &str) -> ItemState {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap()
        .state
}

#[test]
fn merge_landing_expands_a_deferred_dependent() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        vec![
            task_planned("a", "src/a/**"),
            deferred(PlannedTask {
                depends_on_keys: vec!["a".into()],
                ..task_planned("big", "src/big/**")
            }),
        ],
    );
    let big = task_by_key(&svc, &b, "big").id;
    let a = land(&svc, &f, &repo, &b, "a");
    assert_eq!(item_state(&svc, &a), ItemState::Landed);
    let applied = events_of(&svc, &b, "reeval.applied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(applied[0]["action"], json!({"kind": "expand", "task": big}));
    assert!(events_of(&svc, &b, "reeval.error").is_empty());
}

#[test]
fn merge_still_lands_when_reeval_errors() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        vec![task_planned("a", "src/a/**"), task_planned("b", "src/b/**")],
    );
    set_generation(&svc, &b, -1);
    let a = land(&svc, &f, &repo, &b, "a");
    assert_eq!(item_state(&svc, &a), ItemState::Landed);
    assert_eq!(svc.get_task(&a).unwrap().unwrap().status, TaskStatus::Done);
    assert!(has_main_file(&repo, "src/a/new.txt"));
    let errors = events_of(&svc, &b, "reeval.error");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["trigger"], json!({"kind": "landed", "task": a}));
    // The queue goes on with the next item.
    let bt = land(&svc, &f, &repo, &b, "b");
    assert_eq!(item_state(&svc, &bt), ItemState::Landed);
}

fn has_main_file(repo: &Repo, path: &str) -> bool {
    git_raw(&repo.root, &["cat-file", "-e", &format!("main:{path}")])
        .status
        .success()
}

// ---- the binary

struct Cli {
    repo: Repo,
    db: PathBuf,
}

impl Cli {
    fn new() -> Cli {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        Cli { repo, db }
    }

    fn run(&self, line: &str) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(line.split_whitespace())
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env_remove("THRUST_ASCII")
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }

    fn json(&self, line: &str) -> Value {
        let (code, out, err) = self.run(&format!("{line} --json"));
        assert_eq!(code, 0, "thrust {line}: {out}{err}");
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("not JSON: {out}{err}"))
    }

    fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.db).unwrap()
    }
}

fn task_json(key: &str, deferred: bool) -> Value {
    let mut t = json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
        "writeScope": [format!("src/{key}/**")], "dependsOnKeys": [], "workflowId": "default"});
    if deferred {
        t["expand"] = json!({"mode": "deferred", "reason": "too big to plan now"});
    }
    t
}

fn task_id(view: &Value, key: &str) -> String {
    view["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn cli_generation_cap_only_degrades_and_escalates() {
    let r = Cli::new();
    let plan = json!({"request": "r", "tasks": [task_json("t", false), task_json("big", true)]});
    std::fs::write(r.repo.root.join("plan.json"), plan.to_string()).unwrap();
    let v = r.json("board create plan.json --session p");
    let b = v["board"]["id"].as_str().unwrap().to_owned();
    r.json(&format!("board start --board {b} --session p"));
    let t = task_id(&v, "t");
    let big = task_id(&v, "big");

    // Below the cap the deferred task would expand.
    let dry = r.json(&format!("plan reeval --board {b}"));
    assert_eq!(dry["actions"], json!([{"kind": "expand", "task": big}]));
    assert_eq!(dry["applied"], json!(false));

    // t is red twice; the board is at the generation cap.
    let c = r.sql();
    for _ in 0..2 {
        c.execute(
            "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
             VALUES (?1, 'w', 'verify', 0, '{}', '2026-01-01T00:00:00.000Z')",
            [&t],
        )
        .unwrap();
    }
    c.execute(
        "UPDATE boards SET reeval_generation = 5 WHERE id = ?1",
        [&b],
    )
    .unwrap();

    let line = format!("plan reeval --board {b} --trigger red:{t}");
    let dry = r.json(&line);
    let kinds: Vec<&str> = dry["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["escalate", "degrade"], "{dry}");
    assert_eq!(dry["generation"], json!(5));

    // --apply is the planner's and needs a session.
    let (code, _, err) = r.run(&format!("{line} --apply"));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--session"), "{err}");

    let applied = r.json(&format!("{line} --apply --session p"));
    assert_eq!(applied["applied"], json!(true));
    assert_eq!(applied["actions"], dry["actions"]);
    assert_eq!(applied["generation"], json!(6));
    let plan_json: String = c
        .query_row("SELECT plan_json FROM tasks WHERE id = ?1", [&big], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!plan_json.contains("expand"), "{plan_json}");
    let to_planner: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE to_session = 'p' AND body LIKE '%escalates%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(to_planner, 1);
    let degraded: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM events WHERE task_id = ?1 AND type = 'expansion.degraded'",
            [&big],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(degraded, 1);

    // Applied once: the same trigger again has nothing left to do.
    let again = r.json(&format!("{line} --apply --session p"));
    assert_eq!(again["actions"], json!([]), "{again}");
    assert_eq!(again["generation"], json!(6));

    // Human output and a bad trigger.
    let (code, out, _) = r.run(&format!("plan reeval --board {b}"));
    assert_eq!(code, 0);
    assert!(out.contains("would apply 0 action(s)"), "{out}");
    let (code, _, err) = r.run(&format!("plan reeval --board {b} --trigger nope:{t}"));
    assert_eq!(code, 2, "{err}");
}
