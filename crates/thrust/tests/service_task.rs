//! Task-level cases of board-lite's `service.test.ts` and `roles.test.ts`: claims, leases,
//! release, review, notes, evidence, retry, the related guard, amend, roles and messages.

mod common;

use std::sync::{Arc, Barrier};

use common::*;
use jiff::SignedDuration;
use serde_json::json;
use thrust_board::service::{
    BoardAction, Code, ModeBoard, ModeState, NewTask, Role, RouteMode, Service, Session,
    SessionRole, WorktreeInfo, allowed_modes, authorize,
};
use thrust_core::edit::EditOp;
use thrust_core::plan::PlannedTask;
use thrust_core::related::RelatedQuery;
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::OpenMode;

fn started(tasks: Vec<PlannedTask>) -> (Fixture, String) {
    let f = setup();
    let id = {
        let svc = f.svc();
        let id = create(&svc, "/r", "B", tasks, None).board.id;
        svc.start(&id).unwrap();
        id
    };
    (f, id)
}

fn task(key: &str, title: &str, acceptance: &str, scope: &str) -> PlannedTask {
    PlannedTask {
        key: key.into(),
        title: title.into(),
        acceptance: acceptance.into(),
        write_scope: vec![scope.into()],
        depends_on_keys: vec![],
        workflow_id: "default".into(),
        criteria: None,
        extra: Default::default(),
    }
}

// ---- claims

#[test]
fn claim_requires_a_running_board_and_an_eligible_task() {
    let f = setup();
    let svc = f.svc();
    let id = create(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[]), planned("b", &["a"])],
        None,
    )
    .board
    .id;
    let e = expect_err(svc.claim(&id, "s1", None, None), Code::Conflict);
    assert_eq!(e.message, "board is draft, not running");
    svc.start(&id).unwrap();
    let b = task_by_key(&svc, &id, "b");
    let e = expect_err(svc.claim(&id, "s1", Some(&b.id), None), Code::Conflict);
    assert_eq!(e.message, "task is pending");
    let got = svc
        .claim(&id, "s1", None, Some("worker-1"))
        .unwrap()
        .unwrap();
    assert_eq!(got.key, "a");
    assert_eq!(got.status, TaskStatus::Running);
    assert_eq!(got.agent_label.as_deref(), Some("worker-1"));
    assert_eq!(
        got.lease_expires_at.as_deref(),
        Some("2026-01-01T00:30:00.000Z")
    );
    assert!(svc.claim(&id, "s2", None, None).unwrap().is_none());
    let e = expect_err(svc.claim(&id, "s2", Some(&got.id), None), Code::Conflict);
    assert_eq!(e.message, "task is held by s1");
    let e = expect_err(svc.claim(&id, "s2", Some("t_nope"), None), Code::NotFound);
    assert_eq!(e.message, "no task t_nope");
    svc.pause(&id).unwrap();
    let e = expect_err(svc.claim(&id, "s2", None, None), Code::Conflict);
    assert_eq!(e.message, "board is paused, not running");
    svc.resume(&id).unwrap();
    assert_eq!(svc.show(&id).unwrap().board.status, BoardStatus::Running);

    let ev = events(&f.store, &id);
    let claimed = ev.iter().find(|e| e.1 == "task.claimed").unwrap();
    assert_eq!(
        claimed.4,
        json!({"agentLabel": "worker-1", "previous": null})
    );
    assert_eq!(claimed.3.as_deref(), Some("s1"));
}

#[test]
fn claim_refuses_a_board_managed_on_a_server() {
    let (f, id) = started(vec![planned("a", &[])]);
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE boards SET remote_json = ?1 WHERE id = ?2",
                thrust_store::rusqlite::params![
                    r#"{"url":"http://srv:9","boardId":"rb1","started":true}"#,
                    id
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let e = expect_err(f.svc().claim(&id, "s1", None, None), Code::Conflict);
    assert_eq!(
        e.to_string(),
        "CONFLICT: board is managed on server http://srv:9"
    );
}

#[test]
fn concurrent_claims_serialize() {
    let (f, id) = started(vec![planned("a", &[])]);
    let path = f.path();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ["sA", "sB"]
        .into_iter()
        .map(|session| {
            let (path, id, barrier) = (path.clone(), id.clone(), barrier.clone());
            std::thread::spawn(move || {
                let store = thrust_store::Store::open(&path, OpenMode::ReadWrite).unwrap();
                let svc = Service::new(&store, false);
                barrier.wait();
                svc.claim(&id, session, None, None)
                    .unwrap()
                    .map(|t| t.claimed_by)
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let winners: Vec<_> = results.iter().flatten().collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    let t = &f.svc().show(&id).unwrap().tasks[0];
    assert_eq!(&t.claimed_by, winners[0]);
    assert!(t.claim_token.is_some());
}

#[test]
fn two_connections_claiming_one_task_by_id_one_gets_conflict() {
    let (f, id) = started(vec![planned("a", &[])]);
    let other = f.open_again();
    let (svc1, svc2) = (f.svc(), Service::new(&other, false));
    let task_id = svc1.show(&id).unwrap().tasks[0].id.clone();
    let r1 = svc1.claim(&id, "sA", Some(&task_id), None);
    let r2 = svc2.claim(&id, "sB", Some(&task_id), None);
    assert!(r1.unwrap().is_some());
    expect_err(r2, Code::Conflict);
    assert_eq!(
        svc2.show(&id).unwrap().tasks[0].claimed_by.as_deref(),
        Some("sA")
    );
}

#[test]
fn an_expired_lease_can_be_taken_over_and_renew_keeps_it() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc().with_lease(SignedDuration::from_millis(1000));
    let t = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    assert_eq!(t.claimed_by.as_deref(), Some("s1"));
    let token = t.claim_token.unwrap();

    f.advance(900);
    assert!(svc.claim(&id, "s2", None, None).unwrap().is_none());
    assert_eq!(svc.renew("s1").unwrap(), 1);
    f.advance(900); // 1,800 in, renewed at 900: expires at 1,900
    assert!(svc.claim(&id, "s2", None, None).unwrap().is_none());

    f.advance(101); // 2,001 > 1,900
    let taken = svc.claim(&id, "s2", None, None).unwrap().unwrap();
    assert_eq!(taken.id, t.id);
    assert_eq!(taken.claimed_by.as_deref(), Some("s2"));
    assert_eq!(taken.status, TaskStatus::Running);
    assert!(taken.claim_token.unwrap() > token);
    let ev = events(&f.store, &id);
    let last = ev.iter().rev().find(|e| e.1 == "task.claimed").unwrap();
    assert_eq!(last.4, json!({"previous": "s1"}));
    // The takeover kept running: no status event between the claims.
    let statuses = ev.iter().filter(|e| e.1 == "task.status").count();
    assert_eq!(statuses, 2, "pending->ready and ready->running only");
    // The old holder can no longer move it.
    let e = expect_err(svc.mark_review(&t.id, "s1", None), Code::Conflict);
    assert_eq!(e.message, "task is not held by this session");
}

#[test]
fn claim_at_t0_plus_1001ms_second_session_takes_over() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc().with_lease(SignedDuration::from_millis(1000));
    svc.claim(&id, "s1", None, None).unwrap();
    f.advance(1001);
    let t = svc.claim(&id, "s2", None, None).unwrap().unwrap();
    assert_eq!(t.claimed_by.as_deref(), Some("s2"));
}

#[test]
fn renew_without_held_tasks_takes_no_write_lock() {
    let (f, _id) = started(vec![planned("a", &[])]);
    let reader = f.open_again();
    // busy_timeout would make a write attempt wait 5 s and then fail as busy.
    f.store
        .write(|_tx| {
            let t0 = std::time::Instant::now();
            assert_eq!(Service::new(&reader, false).renew("nobody").unwrap(), 0);
            assert!(t0.elapsed() < std::time::Duration::from_secs(1));
            Ok(())
        })
        .unwrap();
}

#[test]
fn cross_board_overlap_conflict() {
    let f = setup();
    let svc = f.svc();
    let a = create(&svc, "/r", "A", vec![planned_in("x", &[], "shared")], None)
        .board
        .id;
    svc.start(&a).unwrap();
    f.advance(1000);
    let b = create(
        &svc,
        "/r",
        "B",
        vec![
            planned_in("y", &[], "shared"),
            planned_in("z", &[], "other"),
        ],
        None,
    )
    .board
    .id;
    svc.start(&b).unwrap();
    let held = svc.claim(&a, "s1", None, None).unwrap().unwrap();
    let y = task_by_key(&svc, &b, "y");
    let e = expect_err(svc.claim(&b, "s2", Some(&y.id), None), Code::Conflict);
    assert_eq!(
        e.message,
        format!("scope overlaps running task {} on board {a}", held.id)
    );
    // A non-overlapping task on the same board is fine.
    let z = task_by_key(&svc, &b, "z");
    assert_eq!(
        svc.claim(&b, "s2", Some(&z.id), None).unwrap().unwrap().id,
        z.id
    );
    // A board of another repo never conflicts.
    let o = create(
        &svc,
        "/other",
        "O",
        vec![planned_in("w", &[], "shared")],
        None,
    )
    .board
    .id;
    svc.start(&o).unwrap();
    assert!(svc.claim(&o, "s3", None, None).unwrap().is_some());
}

#[test]
fn cross_board_overlap_casefolds_on_a_case_insensitive_repo() {
    let f = setup();
    let svc = Service::new(&f.store, true);
    let a = create(&svc, "/r", "A", vec![task("x", "X", "x", "SRC/a.ts")], None)
        .board
        .id;
    svc.start(&a).unwrap();
    let b = create(&svc, "/r", "B", vec![task("y", "Y", "y", "src/a.ts")], None)
        .board
        .id;
    svc.start(&b).unwrap();
    svc.claim(&a, "s1", None, None).unwrap().unwrap();
    let y = svc.show(&b).unwrap().tasks[0].id.clone();
    expect_err(svc.claim(&b, "s2", Some(&y), None), Code::Conflict);
    // Case-sensitive repo: they do not overlap.
    let cs = f.svc();
    assert!(cs.claim(&b, "s2", Some(&y), None).unwrap().is_some());
}

#[test]
fn auto_claim_skips_a_conflicting_task() {
    let f = setup();
    let svc = f.svc();
    let a = create(&svc, "/r", "A", vec![planned_in("x", &[], "shared")], None)
        .board
        .id;
    svc.start(&a).unwrap();
    f.advance(1000);
    let b = create(
        &svc,
        "/r",
        "B",
        vec![
            planned_in("y", &[], "shared"),
            planned_in("z", &[], "other"),
        ],
        None,
    )
    .board
    .id;
    svc.start(&b).unwrap();
    svc.claim(&a, "s1", None, None).unwrap();
    assert_eq!(svc.claim(&b, "s2", None, None).unwrap().unwrap().key, "z");
    assert!(svc.claim(&b, "s3", None, None).unwrap().is_none());
}

// ---- release, review, notes, evidence

#[test]
fn release_session_returns_held_tasks_and_release_checks_the_holder() {
    let (f, id) = started(vec![planned("a", &[]), planned("b", &[])]);
    let svc = f.svc();
    let a = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    let b = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    let e = expect_err(svc.release(&a.id, "s2"), Code::Conflict);
    assert_eq!(e.message, "task is not held by this session");
    let r = svc.release(&a.id, "s1").unwrap();
    assert_eq!(r.status, TaskStatus::Ready);
    assert_eq!(r.claimed_by, None);
    assert_eq!(r.claim_token, None);
    assert_eq!(svc.release_session("s1").unwrap(), 1);
    let nb = task_by_key(&svc, &id, &b.key);
    assert_eq!((nb.status, nb.claimed_by), (TaskStatus::Ready, None));
    let types = event_types(&f.store, &id);
    assert!(types.iter().filter(|t| *t == "task.released").count() == 2);
}

#[test]
fn mark_review_needs_the_holder_and_records_where_the_work_lives() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let t = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    expect_err(svc.mark_review(&t.id, "s2", None), Code::Conflict);
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Running);
    let where_ = WorktreeInfo {
        worktree: "/w/Feat".into(),
        branch: Some("feat".into()),
        head: Some("abc".into()),
        main: false,
    };
    let r = svc.mark_review(&t.id, "s1", Some(&where_)).unwrap();
    assert_eq!(r.status, TaskStatus::Review);
    assert_eq!(r.review_worktree.as_deref(), Some("/w/Feat"));
    assert_eq!(r.review_branch.as_deref(), Some("feat"));
    assert_eq!(r.review_head.as_deref(), Some("abc"));
    // Without a location the old one is cleared.
    force_status(&f.store, &t.id, "running");
    let r = svc.mark_review(&t.id, "s1", None).unwrap();
    assert_eq!(
        (r.review_worktree, r.review_branch, r.review_head),
        (None, None, None)
    );
}

/// Shared mode is unchanged: a failed last test run and a location with no git behind it (so no
/// diff to check) still go to review.
#[test]
fn shared_mode_done_ignores_a_failed_test_and_the_diff() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let t = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    svc.record_evidence(&t.id, "s1", "test", false, json!({}))
        .unwrap();
    let nowhere = WorktreeInfo {
        worktree: "/w/none".into(),
        branch: Some("feat".into()),
        head: Some("abc".into()),
        main: false,
    };
    let r = svc.mark_review(&t.id, "s1", Some(&nowhere)).unwrap();
    assert_eq!(r.status, TaskStatus::Review);
}

#[test]
fn notes_evidence_and_gap_free_event_seq() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let t = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    svc.note(&t.id, "s1", "halfway").unwrap();
    let ev_id = svc
        .record_evidence(&t.id, "s1", "test", true, json!({"n": 3}))
        .unwrap();
    assert!(ev_id > 0);
    svc.mark_review(&t.id, "s1", None).unwrap();
    svc.release_session("s1").unwrap();
    assert_eq!(
        svc.get_task(&t.id).unwrap().unwrap().note.as_deref(),
        Some("halfway")
    );
    let evidence = svc.list_evidence(&t.id).unwrap();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].kind, "test");
    assert_eq!(evidence[0].data, json!({"n": 3}));
    let seqs: Vec<i64> = events(&f.store, &id).iter().map(|e| e.0).collect();
    assert!(seqs.len() > 5);
    assert_eq!(seqs, (1..=seqs.len() as i64).collect::<Vec<_>>());
}

#[test]
fn record_evidence_refuses_verify_evidence() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let t = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    let e = expect_err(
        svc.record_evidence(&t.id, "s1", "verify", true, json!({})),
        Code::Invalid,
    );
    assert_eq!(e.message, "verify evidence is recorded by verify() only");
}

// ---- retry, cancel, block

#[test]
fn cancel_board_then_retry_is_conflict_and_block_needs_a_reason() {
    let f = setup();
    let svc = f.svc();
    let id = create(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[]), planned("b", &[])],
        None,
    )
    .board
    .id;
    svc.start(&id).unwrap();
    let after = svc.cancel(&id).unwrap();
    assert!(
        after
            .tasks
            .iter()
            .all(|t| t.status == TaskStatus::Cancelled)
    );
    let t = &after.tasks[0];
    let e = expect_err(svc.retry(&t.id), Code::Conflict);
    assert_eq!(e.message, "board is cancelled; nothing can be retried");
    assert_eq!(
        svc.show(&id).unwrap().tasks[0].status,
        TaskStatus::Cancelled
    );
    let other = create(&svc, "/r", "C", vec![planned("a", &[])], None).tasks[0].clone();
    let e = expect_err(svc.block(&other.id, ""), Code::Invalid);
    assert_eq!(e.message, "blocked needs a reason");
    assert_eq!(
        svc.block(&other.id, "waiting").unwrap().reason.as_deref(),
        Some("waiting")
    );
}

#[test]
fn retry_unblocks_ready_when_deps_done_else_pending() {
    let (f, id) = started(vec![planned("a", &[]), planned("b", &["a"])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    svc.block(&a.id, "stuck").unwrap();
    svc.block(&b.id, "stuck").unwrap();
    assert_eq!(svc.retry(&a.id).unwrap().status, TaskStatus::Ready);
    assert_eq!(svc.retry(&b.id).unwrap().status, TaskStatus::Pending);
    // On a paused board even a dependency-free task waits in pending.
    svc.block(&a.id, "again").unwrap();
    svc.pause(&id).unwrap();
    assert_eq!(svc.retry(&a.id).unwrap().status, TaskStatus::Pending);
    let e = expect_err(svc.retry(&a.id), Code::Conflict);
    assert_eq!(e.message, "cannot retry a pending task");
}

// ---- block --until

/// A probe with a fixed world: these programs resolve, nothing else does.
struct FakeProbe {
    programs: Vec<&'static str>,
    now: i64,
}

impl thrust_core::unblock::Probe for FakeProbe {
    fn resolves(&self, p: &str) -> bool {
        self.programs.contains(&p)
    }
    fn available_memory(&self) -> Option<u64> {
        None
    }
    fn file_exists(&self, _: &str) -> bool {
        false
    }
    fn now(&self) -> i64 {
        self.now
    }
    fn decision_answered(&self, _: &str) -> bool {
        false
    }
    fn board_settled(&self, _: &str) -> bool {
        false
    }
}

/// `T0` in Unix seconds.
const T0_SECS: i64 = 1_767_225_600;

fn probe(programs: &[&'static str], now: i64) -> FakeProbe {
    FakeProbe {
        programs: programs.to_vec(),
        now,
    }
}

#[test]
fn block_until_stores_the_normalized_condition() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let a = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    let t = svc
        .block_until(&a.id, "no uv", " needs : uv , after:30m")
        .unwrap();
    assert_eq!(t.status, TaskStatus::Blocked);
    assert_eq!(t.reason.as_deref(), Some("no uv"));
    assert_eq!(t.claimed_by, None);
    assert_eq!(
        svc.unblock_when(&a.id).unwrap().as_deref(),
        Some("needs:uv,after:2026-01-01T00:30:00Z")
    );
    let conds = svc.unblock_conditions(&id).unwrap();
    assert_eq!(conds.len(), 1);
    assert_eq!(conds[&a.id], "needs:uv,after:2026-01-01T00:30:00Z");
}

/// `git` is on PATH, so a worker that waits for it misses something else (the gate refuses it):
/// with the condition stored, the task would be released and blocked again without end.
#[test]
fn a_workers_wait_for_what_is_already_there_is_a_plain_block() {
    let (f, id) = started(vec![
        planned("a", &[]),
        planned("b", &[]),
        planned("c", &[]),
    ]);
    let svc = f.svc();
    let wait = |until: &str, by_worker: bool| {
        let t = svc.claim(&id, "s1", None, None).unwrap().unwrap();
        let t = if by_worker {
            svc.block_by_worker(&t.id, "git is refused", Some(until))
        } else {
            svc.block_until(&t.id, "git is refused", until)
        }
        .unwrap();
        assert_eq!(t.status, TaskStatus::Blocked);
        svc.unblock_when(&t.id).unwrap()
    };
    assert_eq!(wait("needs:git", true), None);
    // Still something to wait for, or a person who said to wait.
    let mixed = wait("needs:git,after:30m", true);
    assert_eq!(
        mixed.as_deref(),
        Some("needs:git,after:2026-01-01T00:30:00Z")
    );
    assert_eq!(wait("needs:git", false).as_deref(), Some("needs:git"));
}

#[test]
fn block_until_refuses_a_bad_condition_and_leaves_the_task() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    for bad in ["", "run:rm -rf /", "file:../x", "needs:a/b"] {
        expect_err(svc.block_until(&a.id, "why", bad), Code::Invalid);
    }
    let e = expect_err(svc.block_until(&a.id, "why", "file:/etc/x"), Code::Invalid);
    assert!(e.message.contains("absolute path"), "{e}");
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Ready);
    assert_eq!(svc.unblock_when(&a.id).unwrap(), None);
    expect_err(svc.block_until(&a.id, "", "needs:uv"), Code::Invalid);
    expect_err(svc.unblock_when("t_nope"), Code::NotFound);
}

#[test]
fn release_moves_satisfied_blocks_to_ready_with_an_event() {
    let (f, id) = started(vec![
        planned("a", &[]),
        planned("b", &[]),
        planned("c", &[]),
    ]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    let c = task_by_key(&svc, &id, "c");
    svc.block_until(&a.id, "no uv", "needs:uv").unwrap();
    svc.block_until(&b.id, "later", "after:1h").unwrap();
    svc.block(&c.id, "by hand").unwrap();

    // Nothing holds yet: nothing moves.
    let nothing = probe(&[], T0_SECS);
    let got = svc.release_satisfied_with(&id, &nothing).unwrap();
    assert!(got.is_empty());
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Blocked);

    let got = svc
        .release_satisfied_with(&id, &probe(&["uv"], T0_SECS))
        .unwrap();
    assert_eq!(got, vec![a.id.clone()]);
    let a2 = task_by_key(&svc, &id, "a");
    assert_eq!(a2.status, TaskStatus::Ready);
    assert_eq!(a2.reason, None);
    assert_eq!(svc.unblock_when(&a.id).unwrap(), None);
    let ev = events(&f.store, &id);
    let (_, ty, task, session, data) = ev.last().unwrap();
    assert_eq!(ty, "task.unblocked");
    assert_eq!(task.as_deref(), Some(a.id.as_str()));
    assert_eq!(*session, None);
    assert_eq!(*data, json!({ "until": "needs:uv" }));

    // The duration was fixed at block time; an hour later it holds.
    let got = svc
        .release_satisfied_with(&id, &probe(&[], T0_SECS + 3600))
        .unwrap();
    assert_eq!(got, vec![b.id.clone()]);
    // A plain block never clears on its own.
    assert_eq!(task_by_key(&svc, &id, "c").status, TaskStatus::Blocked);
    assert!(svc.unblock_conditions(&id).unwrap().is_empty());

    // A released task is claimable like any other ready task.
    let claimed = svc.claim(&id, "s1", Some(&a.id), None).unwrap();
    assert_eq!(claimed.unwrap().status, TaskStatus::Running);
}

#[test]
fn release_follows_the_readiness_rule() {
    let (f, id) = started(vec![planned("a", &[]), planned("b", &["a"])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    svc.block_until(&a.id, "x", "needs:uv").unwrap();
    force_status(&f.store, &b.id, "blocked");
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE tasks SET unblock_when = 'needs:uv' WHERE id = ?1",
                [&b.id],
            )?;
            Ok(())
        })
        .unwrap();
    let uv = probe(&["uv"], T0_SECS);
    // b's dependency is not done: it waits in pending.
    svc.release_satisfied_with(&id, &uv).unwrap();
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Ready);
    assert_eq!(task_by_key(&svc, &id, "b").status, TaskStatus::Pending);

    // A paused board releases to pending, like `retry`.
    svc.block_until(&a.id, "x", "needs:uv").unwrap();
    svc.pause(&id).unwrap();
    svc.release_satisfied_with(&id, &uv).unwrap();
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Pending);
}

#[test]
fn retry_and_other_status_changes_clear_the_condition() {
    let (f, id) = started(vec![planned("a", &[]), planned("b", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    svc.block_until(&a.id, "x", "needs:uv").unwrap();
    assert_eq!(svc.retry(&a.id).unwrap().status, TaskStatus::Ready);
    assert_eq!(svc.unblock_when(&a.id).unwrap(), None);
    // Re-blocked by hand: the old condition does not come back and nothing releases it.
    svc.block(&a.id, "by hand").unwrap();
    assert_eq!(svc.unblock_when(&a.id).unwrap(), None);
    let got = svc
        .release_satisfied_with(&id, &probe(&["uv"], T0_SECS))
        .unwrap();
    assert!(got.is_empty());

    svc.block_until(&b.id, "x", "needs:uv").unwrap();
    svc.cancel_task(&b.id).unwrap();
    assert_eq!(svc.unblock_when(&b.id).unwrap(), None);
    assert!(
        !event_types(&f.store, &id).contains(&"task.unblocked".to_owned()),
        "retry and cancel are not unblock events"
    );
}

#[test]
fn release_satisfied_with_nothing_blocked_is_a_no_op() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let before = events(&f.store, &id).len();
    assert!(svc.release_satisfied(&id).unwrap().is_empty());
    assert_eq!(events(&f.store, &id).len(), before);
}

#[test]
fn retry_on_a_done_board_is_conflict() {
    let (f, id) = started(vec![planned("a", &[]), planned("b", &[])]);
    let svc = f.svc();
    let b = task_by_key(&svc, &id, "b");
    svc.cancel_task(&b.id).unwrap();
    assert_eq!(svc.show(&id).unwrap().board.status, BoardStatus::Running);
    // Cancelling the last open task settles the board to done.
    svc.cancel_task(&task_by_key(&svc, &id, "a").id).unwrap();
    assert_eq!(svc.show(&id).unwrap().board.status, BoardStatus::Done);
    let e = expect_err(svc.retry(&b.id), Code::Conflict);
    assert_eq!(e.message, "board is done; nothing can be retried");
}

#[test]
fn retry_keeps_a_task_pending_while_its_dependency_is_unfinished() {
    let (f, id) = started(vec![planned("a", &[]), planned("b", &["a"])]);
    let svc = f.svc();
    let b = task_by_key(&svc, &id, "b");
    svc.cancel_task(&b.id).unwrap();
    assert_eq!(svc.retry(&b.id).unwrap().status, TaskStatus::Pending);
    let a = svc.claim(&id, "s1", None, None).unwrap().unwrap();
    assert_eq!(a.key, "a");
    assert!(svc.claim(&id, "s2", None, None).unwrap().is_none());
    expect_err(svc.claim(&id, "s2", Some(&b.id), None), Code::Conflict);
    // A dependency-free task retries straight to ready on a running board.
    svc.cancel_task(&a.id).unwrap();
    assert_eq!(svc.retry(&a.id).unwrap().status, TaskStatus::Ready);
}

#[test]
fn an_illegal_transition_prints_bare() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    force_status(&f.store, &a.id, "done");
    let e = expect_err(svc.cancel_task(&a.id), Code::IllegalTransition);
    assert_eq!(
        e.to_string(),
        format!("Task {} cannot go from done to cancelled", a.id)
    );
}

// ---- related, add_task and amend

#[test]
fn related_finds_tasks_and_commit_evidence() {
    let (f, id) = started(vec![
        task(
            "hooks",
            "Webhook retries backoff",
            "webhook deliveries retry with backoff",
            "src/webhooks/**",
        ),
        task(
            "lib",
            "Shared helper library",
            "helpers exist",
            "src/lib/**",
        ),
    ]);
    let svc = f.svc();
    let t1 = task_by_key(&svc, &id, "hooks");
    let t2 = task_by_key(&svc, &id, "lib");
    let c = svc.claim(&id, "s1", Some(&t2.id), None).unwrap().unwrap();
    svc.record_evidence(
        &c.id,
        "s1",
        "commit",
        true,
        json!({"sha": "abc1234", "paths": ["src/lib/retry.ts"]}),
    )
    .unwrap();
    svc.record_evidence(&c.id, "s1", "commit", true, json!({}))
        .unwrap();
    svc.mark_review(&c.id, "s1", None).unwrap();
    let q = |text: Option<&str>, paths: &[&str]| RelatedQuery {
        text: text.map(str::to_owned),
        paths: paths.iter().map(|p| p.to_string()).collect(),
        ..Default::default()
    };
    assert_eq!(
        svc.related(&id, &q(Some("retry webhook deliveries backoff"), &[]))
            .unwrap()[0]
            .task_id,
        t1.id
    );
    let by_path = &svc.related(&id, &q(None, &["src/lib/retry.ts"])).unwrap()[0];
    assert_eq!(by_path.task_id, t2.id);
    assert_eq!(by_path.shas, vec!["abc1234".to_string()]);
}

fn seed() -> (Fixture, String, String) {
    let (f, id) = started(vec![
        task(
            "hooks",
            "Webhook delivery retries with exponential backoff",
            "failed deliveries retry with exponential backoff",
            "src/webhooks/**",
        ),
        task(
            "rate",
            "Add rate limiting",
            "requests are limited",
            "src/auth/**",
        ),
    ]);
    let t1 = task_by_key(&f.svc(), &id, "hooks").id;
    (f, id, t1)
}

fn dup_input() -> NewTask {
    NewTask {
        key: "retry".into(),
        title: "Retry webhook deliveries with backoff".into(),
        acceptance: "deliveries are retried with backoff".into(),
        write_scope: vec!["src/webhooks/**".into()],
        depends_on_keys: vec![],
    }
}

#[test]
fn add_task_refuses_a_strong_duplicate_and_names_the_way_forward() {
    let (f, id, t1) = seed();
    let e = expect_err(
        f.svc().add_task(&id, &dup_input(), Some("s-new"), None),
        Code::Conflict,
    );
    assert!(
        e.message.contains(&format!("task amend {t1}")),
        "{}",
        e.message
    );
    assert!(e.message.contains(&format!("--related {t1}")));
    assert!(
        e.message
            .starts_with(&format!("similar to {t1} (ready, score ")),
        "{}",
        e.message
    );
}

#[test]
fn add_task_guard_names_finished_work_as_already_done() {
    let (f, id, t1) = seed();
    force_status(&f.store, &t1, "review");
    let e = expect_err(
        f.svc().add_task(&id, &dup_input(), None, None),
        Code::Conflict,
    );
    assert!(
        e.message
            .starts_with(&format!("already review as {t1} (score ")),
        "{}",
        e.message
    );
    assert!(e.message.ends_with(&format!(
        "If this is separate work, pass --related {t1} --reason <why> to add it anyway."
    )));
}

#[test]
fn add_task_with_related_records_the_override() {
    let (f, id, t1) = seed();
    let svc = f.svc();
    let t = svc
        .add_task(
            &id,
            &dup_input(),
            Some("s-new"),
            Some((&t1, "separate queue")),
        )
        .unwrap();
    assert_eq!(t.key, "retry");
    let ev = events(&f.store, &id);
    let rel = ev.iter().find(|e| e.1 == "task.related").unwrap();
    assert_eq!(rel.4["relatedTo"], json!(t1));
    assert_eq!(rel.4["reason"], json!("separate queue"));
    assert!(rel.4["score"].as_f64().unwrap() >= 0.7);
    assert_eq!(rel.2.as_deref(), Some(t.id.as_str()));
    assert_eq!(rel.3.as_deref(), Some("s-new"));
}

#[test]
fn add_task_passes_a_weak_match() {
    let (f, id, _) = seed();
    let t = f
        .svc()
        .add_task(
            &id,
            &NewTask {
                key: "logout".into(),
                title: "Fix logout redirect".into(),
                acceptance: "logout lands on the home page".into(),
                write_scope: vec!["src/auth/**".into()],
                depends_on_keys: vec![],
            },
            None,
            None,
        )
        .unwrap();
    assert_eq!(t.key, "logout");
    assert_eq!(t.status, TaskStatus::Ready);
}

#[test]
fn add_task_requires_related_to_name_one_of_the_strong_hits() {
    let (f, id, t1) = seed();
    let svc = f.svc();
    let rate = task_by_key(&svc, &id, "rate");
    let e = expect_err(
        svc.add_task(&id, &dup_input(), Some("s-new"), Some((&rate.id, "x"))),
        Code::Invalid,
    );
    assert_eq!(
        e.message,
        format!(
            "--related {} is not one of the similar tasks ({t1}); name one of them",
            rate.id
        )
    );
}

#[test]
fn add_task_accepts_any_same_board_related_when_nothing_is_strong() {
    let (f, id, _) = seed();
    let svc = f.svc();
    let rate = task_by_key(&svc, &id, "rate");
    let t = svc
        .add_task(
            &id,
            &NewTask {
                key: "zz".into(),
                title: "Unrelated cache work".into(),
                acceptance: "cache".into(),
                write_scope: vec!["src/cache/**".into()],
                depends_on_keys: vec![],
            },
            None,
            Some((&rate.id, "x")),
        )
        .unwrap();
    assert_eq!(t.key, "zz");
    let ev = events(&f.store, &id);
    let rel = ev.iter().find(|e| e.1 == "task.related").unwrap();
    assert_eq!(rel.4["score"], json!(null));
}

#[test]
fn add_task_refuses_a_related_task_from_another_board() {
    let (f, id, _) = seed();
    let svc = f.svc();
    let other = create(
        &svc,
        "/r2",
        "O",
        vec![task("x", "Zebra", "zebra", "z/**")],
        None,
    );
    let foreign = &other.tasks[0];
    let e = expect_err(
        svc.add_task(
            &id,
            &NewTask {
                key: "solo".into(),
                title: "Totally different quartz".into(),
                acceptance: "quartz".into(),
                write_scope: vec!["q/**".into()],
                depends_on_keys: vec![],
            },
            Some("s-new"),
            Some((&foreign.id, "why")),
        ),
        Code::Invalid,
    );
    assert_eq!(
        e.message,
        format!("related task {} is not on this board", foreign.id)
    );
}

#[test]
fn add_task_goes_through_the_edit_rules() {
    let (f, id, _) = seed();
    let svc = f.svc();
    let mut bad = dup_input();
    bad.key = "hooks".into();
    bad.title = "Something else entirely quartz".into();
    bad.acceptance = "quartz".into();
    bad.write_scope = vec!["q/**".into()];
    let e = expect_err(svc.add_task(&id, &bad, None, None), Code::Invalid);
    assert!(
        e.message.contains("duplicate task key hooks"),
        "{}",
        e.message
    );
    // Same as `board edit` with one add op.
    let n = svc.show(&id).unwrap().tasks.len();
    svc.edit(
        &id,
        &[EditOp::Add {
            tasks: vec![planned("p", &[])],
        }],
    )
    .unwrap();
    assert_eq!(svc.show(&id).unwrap().tasks.len(), n + 1);
}

#[test]
fn amend_appends_to_the_note_and_messages_the_claimant() {
    let (f, id, t1) = seed();
    let svc = f.svc();
    svc.claim(&id, "s-worker", Some(&t1), None).unwrap();
    let t = svc.amend(&t1, "s-new", "also cover 429 responses").unwrap();
    assert_eq!(
        t.note.as_deref(),
        Some("[amended by s-new 2026-01-01T00:00:00.000Z] also cover 429 responses")
    );
    let inbox = svc.inbox("s-worker", &id).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(
        inbox[0].body,
        "Task hooks was amended: also cover 429 responses"
    );
    assert_eq!(inbox[0].from_session, "s-new");
    assert!(
        event_types(&f.store, &id)
            .iter()
            .any(|t| t == "task.amended")
    );
    // A second amend appends a line; the claimant amending its own task sends no message.
    f.advance(1000);
    let t = svc.amend(&t1, "s-worker", "and 503").unwrap();
    assert!(
        t.note
            .unwrap()
            .ends_with("\n[amended by s-worker 2026-01-01T00:00:01.000Z] and 503")
    );
    assert_eq!(svc.inbox("s-worker", &id).unwrap().len(), 1);
}

#[test]
fn amend_refuses_done_review_and_cancelled() {
    let (f, _id, t1) = seed();
    let svc = f.svc();
    for status in ["done", "review"] {
        force_status(&f.store, &t1, status);
        let e = expect_err(svc.amend(&t1, "s-new", "more"), Code::Conflict);
        assert_eq!(
            e.message,
            format!("task {t1} is {status}; add a new task with --related {t1} --reason <why>")
        );
    }
    force_status(&f.store, &t1, "ready");
    svc.cancel_task(&t1).unwrap();
    let e = expect_err(svc.amend(&t1, "s-new", "more"), Code::Conflict);
    assert!(e.message.contains("is cancelled"));
}

#[test]
fn amend_caps_note_4000() {
    let (f, _id, t1) = seed();
    let svc = f.svc();
    let e = expect_err(svc.amend(&t1, "s-new", &"x".repeat(4000)), Code::Invalid);
    assert_eq!(e.message, "note would exceed 4000 characters");
    // Exactly 4000 UTF-16 units is allowed; one more is not.
    let prefix = "[amended by s-new 2026-01-01T00:00:00.000Z] ".len();
    let t = svc.amend(&t1, "s-new", &"x".repeat(4000 - prefix)).unwrap();
    assert_eq!(t.note.unwrap().len(), 4000);
    let e = expect_err(svc.amend(&t1, "s-new", "y"), Code::Invalid);
    assert_eq!(e.message, "note would exceed 4000 characters");
}

// ---- messages and sessions

fn session(id: &str) -> Session {
    Session {
        id: id.into(),
        repo_root: "/r".into(),
        cwd: Some("/r".into()),
        transcript_path: None,
        branch: Some("main".into()),
        started_at: T0.into(),
        last_seen_at: T0.into(),
        ended_at: None,
        last_read_msg: 0,
    }
}

#[test]
fn messages_direct_and_broadcast() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    let m1 = svc.send(&id, "s1", None, "hello all").unwrap();
    let m2 = svc.send(&id, "s2", Some("s1"), "just you").unwrap();
    assert_eq!((m1, m2), (1, 2));
    let s1: Vec<String> = svc
        .inbox("s1", &id)
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert_eq!(s1, ["just you"]);
    let s2: Vec<String> = svc
        .inbox("s2", &id)
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert_eq!(s2, ["hello all"]);
    let ev = events(&f.store, &id);
    let sent: Vec<_> = ev.iter().filter(|e| e.1 == "message").collect();
    assert_eq!(sent[1].4, json!({"messageId": 2, "to": "s1"}));
    assert_eq!(sent[0].4, json!({"messageId": 1, "to": null}));
}

#[test]
fn inbox_cursor_never_moves_back() {
    let (f, id) = started(vec![planned("a", &[])]);
    let svc = f.svc();
    svc.upsert_session(&session("s1")).unwrap();
    for i in 0..3 {
        svc.send(&id, "s2", Some("s1"), &format!("m{i}")).unwrap();
    }
    assert_eq!(svc.inbox("s1", &id).unwrap().len(), 3);
    svc.mark_read("s1", 3).unwrap();
    assert!(svc.inbox("s1", &id).unwrap().is_empty());
    svc.mark_read("s1", 1).unwrap();
    assert_eq!(svc.get_session("s1").unwrap().unwrap().last_read_msg, 3);
    assert!(svc.inbox("s1", &id).unwrap().is_empty());
    // A refresh of the session row keeps the cursor and the start time.
    let mut again = session("s1");
    again.started_at = "2027-01-01T00:00:00.000Z".into();
    again.last_seen_at = "2026-02-01T00:00:00.000Z".into();
    svc.upsert_session(&again).unwrap();
    let s = svc.get_session("s1").unwrap().unwrap();
    assert_eq!((s.last_read_msg, s.started_at.as_str()), (3, T0));
    assert_eq!(s.last_seen_at, "2026-02-01T00:00:00.000Z");
    svc.end_session("s1").unwrap();
    assert_eq!(
        svc.get_session("s1").unwrap().unwrap().ended_at.as_deref(),
        Some(T0)
    );
}

// ---- roles

fn roles_setup(created_by: Option<&str>) -> (Fixture, String) {
    let f = setup();
    let id = {
        let svc = f.svc();
        let tasks = ["a", "b"]
            .iter()
            .map(|k| task(k, &format!("Do {k}"), "works", &format!("src/{k}.ts")))
            .collect();
        let id = create_by(&svc, "/r", "B", tasks, None, created_by).board.id;
        svc.start(&id).unwrap();
        id
    };
    (f, id)
}

fn worker(own: &[&str]) -> SessionRole {
    SessionRole {
        id: "w".into(),
        role: Role::Worker,
        own_tasks: own.iter().map(|s| s.to_string()).collect(),
    }
}

fn planner() -> SessionRole {
    SessionRole {
        id: "p".into(),
        role: Role::Planner,
        own_tasks: vec![],
    }
}

#[test]
fn a_holder_on_someone_elses_board_is_a_worker() {
    let (f, id) = roles_setup(Some("planner-1"));
    let svc = f.svc();
    let t = svc.claim(&id, "w1", None, None).unwrap().unwrap();
    let r = svc.role_of("w1", Some("/r")).unwrap();
    assert_eq!(
        r,
        SessionRole {
            id: "w1".into(),
            role: Role::Worker,
            own_tasks: vec![t.id.clone()]
        }
    );
    assert_eq!(
        svc.role_of("other", Some("/r")).unwrap().role,
        Role::Planner
    );
    assert_eq!(
        svc.role_of("w1", Some("/elsewhere")).unwrap().role,
        Role::Planner
    );
    assert_eq!(svc.role_of("w1", None).unwrap().role, Role::Worker);
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        json!({"id": "w1", "role": "worker", "ownTasks": [t.id]})
    );

    // A NULL creator never makes anyone a worker.
    let (f, id) = roles_setup(None);
    let svc = f.svc();
    svc.claim(&id, "w1", None, None).unwrap();
    assert_eq!(svc.role_of("w1", Some("/r")).unwrap().role, Role::Planner);

    // The creator holding a task stays a planner.
    let (f, id) = roles_setup(Some("w1"));
    let svc = f.svc();
    svc.claim(&id, "w1", None, None).unwrap();
    assert_eq!(svc.role_of("w1", Some("/r")).unwrap().role, Role::Planner);
}

#[test]
fn worker_may_not_edit_or_replan() {
    for action in [
        BoardAction::TaskAdd,
        BoardAction::TaskUpdate,
        BoardAction::TaskRm,
        BoardAction::BoardEdit,
        BoardAction::BoardReplan,
    ] {
        let e = expect_err(
            authorize(&worker(&["t1"]), action, Some("t1")),
            Code::Forbidden,
        );
        assert_eq!(
            e.message,
            format!(
                "workers may not {}; ask the planner (msg send)",
                action.as_str().replacen('.', " ", 1)
            )
        );
    }
    let e = expect_err(
        authorize(&worker(&[]), BoardAction::BoardReplan, None),
        Code::Forbidden,
    );
    assert_eq!(
        e.to_string(),
        "FORBIDDEN: workers may not board replan; ask the planner (msg send)"
    );
    authorize(&planner(), BoardAction::BoardReplan, None).unwrap();
    authorize(&planner(), BoardAction::TaskUpdate, Some("x")).unwrap();
}

#[test]
fn worker_acts_only_on_its_own_task() {
    authorize(&worker(&["t1"]), BoardAction::TaskNote, Some("t1")).unwrap();
    let e = expect_err(
        authorize(&worker(&["t1"]), BoardAction::TaskDone, Some("t2")),
        Code::Forbidden,
    );
    assert_eq!(e.message, "workers may only act on their own task t1");
    let e = expect_err(
        authorize(&worker(&["t1"]), BoardAction::TaskClaim, None),
        Code::Forbidden,
    );
    assert_eq!(e.message, "workers may only act on their own task t1");
    authorize(&worker(&[]), BoardAction::TaskClaim, None).unwrap();
    for a in [
        BoardAction::BoardShow,
        BoardAction::BoardContext,
        BoardAction::BoardIntent,
        BoardAction::PlanCheck,
        BoardAction::MsgSend,
    ] {
        authorize(&worker(&["t1"]), a, None).unwrap();
    }
}

#[test]
fn workers_may_amend_only_their_own_task() {
    expect_err(
        authorize(&worker(&["t1"]), BoardAction::TaskAmend, Some("t2")),
        Code::Forbidden,
    );
    authorize(&worker(&["t1"]), BoardAction::TaskAmend, Some("t1")).unwrap();
    authorize(&planner(), BoardAction::TaskAmend, Some("t2")).unwrap();
}

#[test]
fn workers_may_join_only_their_own_task() {
    expect_err(
        authorize(&worker(&["t1"]), BoardAction::TaskJoin, Some("t2")),
        Code::Forbidden,
    );
    authorize(&worker(&["t1"]), BoardAction::TaskJoin, Some("t1")).unwrap();
}

#[test]
fn worker_memory_roles() {
    authorize(&worker(&["t1"]), BoardAction::MemoryPropose, Some("t1")).unwrap();
    let e = expect_err(
        authorize(&worker(&["t1"]), BoardAction::MemoryPropose, Some("t2")),
        Code::Forbidden,
    );
    assert_eq!(e.message, "workers may only act on their own task t1");
    expect_err(
        authorize(&worker(&["t1"]), BoardAction::MemoryPropose, None),
        Code::Forbidden,
    );
    for a in [BoardAction::MemoryLs, BoardAction::MemoryShow] {
        authorize(&worker(&["t1"]), a, None).unwrap();
    }
    for a in [BoardAction::MemoryReject, BoardAction::MemoryRestore] {
        let e = expect_err(authorize(&worker(&["t1"]), a, Some("m_1")), Code::Forbidden);
        assert!(e.message.starts_with("workers may not memory "), "{e}");
        authorize(&planner(), a, Some("m_1")).unwrap();
    }
}

/// The planner's commands (spec 2026-12-15): lint, route, prompt, sub-plan, raise and the arch
/// map need no task; repair, apply, reeval, answer and ls are the planner's.
#[test]
fn planner_command_roles() {
    for a in [
        BoardAction::MapArch,
        BoardAction::PlanLint,
        BoardAction::PlanRoute,
        BoardAction::PlanPrompt,
        BoardAction::PlanSubplan,
        BoardAction::PlanApply,
        BoardAction::DecisionRaise,
    ] {
        authorize(&worker(&["t1"]), a, None).unwrap();
        authorize(&worker(&["t1"]), a, Some("t2")).unwrap();
    }
    for a in [
        BoardAction::PlanRepair,
        BoardAction::PlanReeval,
        BoardAction::PlanScaffold,
        BoardAction::DecisionAnswer,
        BoardAction::DecisionLs,
    ] {
        let e = expect_err(authorize(&worker(&["t1"]), a, Some("t1")), Code::Forbidden);
        assert!(e.message.starts_with("workers may not "), "{e}");
        authorize(&planner(), a, None).unwrap();
    }
}

#[test]
fn board_actions_round_trip() {
    assert_eq!(BoardAction::ALL.len(), 65);
    for a in BoardAction::ALL {
        assert_eq!(a.as_str().parse::<BoardAction>().unwrap(), *a);
    }
    assert!("board.nope".parse::<BoardAction>().is_err());
}

#[test]
fn allowed_modes_follow_role_and_board_state() {
    let open = ModeState {
        boards: vec![ModeBoard {
            status: BoardStatus::Running,
            ready: 1,
            managed: false,
        }],
        held: 0,
    };
    use RouteMode::*;
    let all = [Show, Add, Update, Rm, Replan, New, Plan, Run, Work];
    let got = allowed_modes(&planner(), &open);
    assert!(all.iter().all(|m| got.contains(m)), "{got:?}");
    assert_eq!(
        allowed_modes(
            &worker(&["t1"]),
            &ModeState {
                held: 1,
                ..open.clone()
            }
        ),
        [Show, Work]
    );
    assert_eq!(
        allowed_modes(
            &planner(),
            &ModeState {
                boards: vec![],
                held: 0
            }
        ),
        [Show, New, Plan]
    );
    let managed = ModeState {
        boards: vec![ModeBoard {
            status: BoardStatus::Running,
            ready: 1,
            managed: true,
        }],
        held: 0,
    };
    assert_eq!(allowed_modes(&worker(&[]), &managed), [Show]);
}

#[test]
fn mode_state_from_views() {
    let (f, id) = roles_setup(Some("p"));
    let svc = f.svc();
    let views = svc.open_boards("/r").unwrap();
    let s = thrust_board::service::mode_state(&views, &[]);
    assert_eq!(
        s.boards,
        vec![ModeBoard {
            status: BoardStatus::Running,
            ready: 2,
            managed: false
        }]
    );
    assert_eq!(s.held, 0);
    let _ = id;
}

#[test]
fn workers_may_propose_but_not_decide() {
    authorize(&worker(&["t1"]), BoardAction::TaskPropose, None).unwrap();
    authorize(&worker(&["t1"]), BoardAction::TaskProposals, None).unwrap();
    for a in [BoardAction::TaskAccept, BoardAction::TaskDismiss] {
        let e = expect_err(authorize(&worker(&["t1"]), a, None), Code::Forbidden);
        assert!(e.message.contains("ask the planner"), "{}", e.message);
        authorize(&planner(), a, None).unwrap();
    }
}
