//! The outcome ledger: a landed task's outcome carries its fingerprint and what its sessions
//! (first-turn cache, output by kind, compactions), steps, evidence, proposals, events and merge
//! items add up to; `activity::load` returns a task's sessions with their usage.

mod common;
mod gitrepo;

use common::*;
use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::proc::RunResult;
use thrust_board::runner::claude::parse_line;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, drain_with};
use thrust_board::service::outcome::fingerprint;
use thrust_board::service::{Activity, BoardMode, Service, record_activity};
use thrust_core::outcome::Outcome;
use thrust_store::rusqlite;

/// Drains the queue once with a verify that always passes.
fn drain(svc: &Service<'_>, f: &Fixture) {
    let lock = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    let o = DrainOptions {
        verify: Box::new(|_, _| RunResult {
            exit: 0,
            output_tail: String::new(),
            timed_out: false,
        }),
        ..DrainOptions::new(true)
    };
    drain_with(svc, &lock, o).unwrap();
}

/// One assistant line of message `id`: `out` output tokens and `write` cache written.
fn assistant(id: &str, out: u64, write: u64, content: Value) -> String {
    let mut usage = json!({"input_tokens": 3, "cache_read_input_tokens": 5});
    usage["output_tokens"] = out.into();
    usage["cache_creation_input_tokens"] = write.into();
    let message = json!({"id": id, "usage": usage, "content": content});
    let line = json!({"type": "assistant", "message": message});
    line.to_string()
}

/// A Read of the same unchanged file: the second one in a session is a wasted turn.
fn reads(id: &str) -> Value {
    let input = json!({"file_path": "src/a/other.rs"});
    json!([{"type": "tool_use", "id": id, "name": "Read", "input": input}])
}

/// A headless session `id` on `task_id`, recorded through the activity collector: a thinking
/// line and an Edit the gate denied, a compaction, then a final message.
fn session(f: &Fixture, svc: &Service<'_>, id: &str, task_id: &str, cache_write: u64) {
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO run_sessions
                   (id, run_id, task_id, worktree, started_at, interruptions)
                 VALUES (?1, 'r1', ?2, 'w', ?3, 1)",
                rusqlite::params![id, task_id, T0],
            )?;
            Ok(())
        })
        .unwrap();
    let thinking = json!([{"type": "thinking", "thinking": "plan"}]);
    let input = json!({"file_path": "src/a/x.rs", "new_string": "y".repeat(60)});
    let edit = json!([{"type": "tool_use", "id": "u1", "name": "Edit", "input": input}]);
    let mut denied = json!({"type": "tool_result", "tool_use_id": "u1", "is_error": true});
    denied["content"] = "denied by gate".into();
    let fed = json!({"type": "user", "message": {"content": [denied]}});
    let said = json!([{"type": "text", "text": "done, all green"}]);
    let lines = [
        assistant("m1", 50, cache_write, thinking),
        assistant("m1", 50, cache_write, edit),
        fed.to_string(),
        String::from(r#"{"type":"system","subtype":"compact_boundary"}"#),
        assistant("m3", 0, 0, reads("r1")),
        assistant("m4", 0, 0, reads("r2")),
        assistant("m2", 4, 0, said),
        String::from(r#"{"type":"result","subtype":"success"}"#),
    ];
    let mut a = Activity::new(None);
    let now = "2026-01-01T00:00:00Z".parse().unwrap();
    for line in lines {
        a.observe_line(&line);
        if let Some(ev) = parse_line(&line) {
            a.observe(&ev, now);
        }
    }
    record_activity(svc, id, &a.drain().unwrap()).unwrap();
}

#[test]
fn a_landed_task_records_its_ledger_once() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let tasks = [("a", "src/a/**"), ("b", "src/b/**")];
    let (mode, target) = (BoardMode::Worktree, Some("main"));
    let b = board(&svc, &repo, mode, target, &tasks, Some(&["check"]));
    let t = task_by_key(&svc, &b, "a");
    let s = "s-a";
    let (_, wt) = svc.start_task(&t.id, s, None, &repo.root).unwrap();
    write(&wt.path, "src/a/new.txt", "x\n");
    commit_all(&wt.path, "edit a");

    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r1', ?1, 1, ?2, 1)",
                rusqlite::params![b, T0],
            )?;
            tx.execute(
                "INSERT INTO task_proposals (id, board_id, op, title, reason, proposed_by,
                   proposed_from_task, created_at)
                 VALUES ('p1', ?1, 'add', 'more', 'needed', 's-a', ?2, ?3)",
                rusqlite::params![b, t.id, T0],
            )?;
            Ok(())
        })
        .unwrap();
    session(&f, &svc, "rs1", &t.id, 700);
    session(&f, &svc, "rs2", &t.id, 300);
    let cmd = json!({"cmd": "cargo test"});
    // A failed run then a passing one: a failed last run would refuse the `task done`.
    svc.record_evidence(&t.id, s, "test", false, cmd.clone())
        .unwrap();
    svc.record_evidence(&t.id, s, "test", true, cmd).unwrap();
    svc.mark_review(&t.id, s, Some(&info(&wt.path))).unwrap();
    drain(&svc, &f);

    // `load` returns the task's sessions with their usage.
    let rows = svc.task_sessions(&t.id).unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r.run_session_id.as_str()).collect();
    assert_eq!(ids, ["rs1", "rs2"]);
    let u = rows[0].usage;
    assert_eq!(u.first_turn_cache_write, 700);
    assert_eq!(u.first_turn_cache_read, 5);
    assert_eq!(u.compactions, 1);
    assert_eq!(u.output.total(), 54);
    assert!(u.output.tool_input > 0 && u.output.thinking > 0, "{u:?}");
    assert_eq!(u.output.final_message, 4, "the last message's text");
    assert_eq!((u.output.text, u.output.other_tools), (0, 0));

    let out = svc.outcome_ledger(&b).unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    let e = &out[0];
    assert_eq!(e.record, svc.outcomes(&b).unwrap()[0]);
    assert_eq!(e.record.outcome, Outcome::Landed);
    assert_eq!(e.record.attempts, 1);
    let l = &e.ledger;
    assert_eq!(l.fingerprint, fingerprint(&["src/a/**".to_owned()]));
    assert_ne!(l.fingerprint, fingerprint(&["src/b/**".to_owned()]));
    assert_eq!((l.sessions, l.interruptions, l.compactions), (2, 2, 2));
    assert_eq!(l.first_turn_cache_write, 1000);
    assert_eq!(l.first_turn_cache_read, 10);
    // The schema v13 columns: four turns a session, the cache split summed over both, the
    // largest context (3 in + 5 read + 700 written) kept.
    assert_eq!(rows[0].peak_ctx_tokens, Some(708));
    assert_eq!(
        (l.cache_read_tokens, l.cache_creation_tokens),
        (Some(40), Some(1000))
    );
    assert_eq!((l.peak_ctx_tokens, l.turns), (Some(708), Some(8)));
    // One re-read per session; the config is the real one.
    assert_eq!((l.wasted_turns, e.record.wasted_turns), (2, 2));
    let c = &l.config;
    assert_eq!(c.thrust_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        c.plan_rules_version,
        thrust_core::outcome::PLAN_RULES_VERSION
    );
    assert_eq!((c.profile_hash.clone(), c.scaffold), (None, false));
    assert_eq!(l.output.total(), 108);
    assert_eq!(l.output.final_message, 8);
    assert_eq!(l.tool_calls.get("Edit"), Some(&2));
    assert_eq!(l.failed_tool_calls, 2);
    let tests = l.evidence["test"];
    assert_eq!((tests.ok, tests.failed), (1, 1));
    assert!(l.evidence.contains_key("merge"), "{:?}", l.evidence);
    assert_eq!((l.task_proposals, l.memory_proposals), (1, 0));
    assert_eq!((l.merge_items, l.fix_tasks), (1, 0));
    let moves = l.events.get("task.status").copied().unwrap_or(0);
    assert!(moves >= 2, "{l:?}");

    // Serialized flat: the record's fields beside its ledger.
    let v = serde_json::to_value(e).unwrap();
    assert_eq!(v["taskId"], t.id.as_str());
    assert_eq!(v["ledger"]["output"]["finalMessage"], 8);
    assert_eq!(v["ledger"]["firstTurnCacheWrite"], 1000);

    // Another drain finds nothing to land and leaves the row and its ledger alone.
    drain(&svc, &f);
    assert_eq!(svc.outcome_ledger(&b).unwrap(), out);
    let n: i64 = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM meta WHERE key LIKE 'outcome.ledger:%'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn an_outcome_without_a_ledger_reads_as_the_default() {
    let f = setup();
    let svc = f.svc();
    let view = create(&svc, "r", "t", vec![planned("a", &[])], None);
    let b = view.board.id;
    let t = task_by_key(&svc, &b, "a");
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO task_outcomes (task_id, board_id, key, outcome, at)
                 VALUES (?1, ?2, 'a', 'failed', ?3)",
                rusqlite::params![t.id, b, T0],
            )?;
            Ok(())
        })
        .unwrap();
    let out = svc.outcome_ledger(&b).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].record.outcome, Outcome::Failed);
    assert_eq!(out[0].ledger, Default::default());
    assert!(svc.task_sessions(&t.id).unwrap().is_empty());
}
