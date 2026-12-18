//! The regulation tick (docs/autonomy.md): stall triggers into the re-evaluation loop and, on a
//! Bounded board only, automatic edits through the edit path, each audited as `board.autoedit`.

mod common;

use common::*;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use thrust_board::service::Service;
use thrust_board::service::reeval::regulate::{
    AUTO_LIMITS, STALL_STEP_MINUTES, get_autonomy, set_autonomy,
};
use thrust_core::reeval::Trigger;
use thrust_core::reeval::autonomy::{AutoEdit, Autonomy};
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite;

fn at(min: i64) -> Timestamp {
    T0.parse::<Timestamp>().unwrap() + SignedDuration::from_mins(min)
}

fn bounded(svc: &Service<'_>, board: &str) {
    svc.store()
        .write(|tx| {
            set_autonomy(tx, board, Autonomy::Bounded)?;
            Ok(())
        })
        .unwrap();
}

fn events_of(svc: &Service<'_>, board: &str, kind: &str) -> Vec<Value> {
    events(svc.store(), board)
        .into_iter()
        .filter(|e| e.1 == kind)
        .map(|e| e.4)
        .collect()
}

fn bump_generation(svc: &Service<'_>, board: &str) {
    svc.store()
        .write(|tx| {
            tx.execute(
                "UPDATE boards SET reeval_generation = reeval_generation + 1 WHERE id = ?1",
                rusqlite::params![board],
            )?;
            Ok(())
        })
        .unwrap();
}

/// Four tasks that all write `src/shared/**`, none ordered.
fn overlapping(svc: &Service<'_>) -> (String, Vec<String>) {
    let b = create_by(
        svc,
        "/r",
        "B",
        ["a", "b", "c", "d"]
            .iter()
            .map(|k| planned_in(k, &[], "shared"))
            .collect(),
        Some(&["check"]),
        Some("planner"),
    )
    .board
    .id;
    svc.start(&b).unwrap();
    let ids = ["a", "b", "c", "d"]
        .iter()
        .map(|k| task_by_key(svc, &b, k).id)
        .collect();
    (b, ids)
}

#[test]
fn manual_is_the_default_and_edits_nothing() {
    let f = setup();
    let svc = f.svc();
    let (b, ids) = overlapping(&svc);
    assert_eq!(
        svc.store().read(|c| Ok(get_autonomy(c, &b)?)).unwrap(),
        Autonomy::Manual
    );
    let r = svc.regulate_tick_at(&b, at(0)).unwrap();
    assert_eq!(r.autonomy, Autonomy::Manual);
    assert!(r.edits.is_empty(), "{r:?}");
    assert!(events_of(&svc, &b, "board.autoedit").is_empty());
    for id in &ids {
        assert!(svc.get_task(id).unwrap().unwrap().depends_on.is_empty());
    }
}

#[test]
fn bounded_orders_overlapping_tasks_within_the_caps_and_audits_each_edit() {
    let f = setup();
    let svc = f.svc();
    let (b, ids) = overlapping(&svc);
    bounded(&svc, &b);

    let r = svc.regulate_tick_at(&b, at(0)).unwrap();
    assert_eq!(
        r.edits.len() as u32,
        AUTO_LIMITS.max_per_generation,
        "{r:?}"
    );
    let audit = events_of(&svc, &b, "board.autoedit");
    assert_eq!(audit.len(), r.edits.len());
    for (e, ev) in r.edits.iter().zip(&audit) {
        let AutoEdit::AddEdge { task, after, .. } = e;
        assert_eq!(ev["edit"]["task"], json!(task));
        assert_eq!(ev["edit"]["after"], json!(after));
        assert_eq!(ev["generation"], 0);
        assert!(
            ev["why"].as_str().unwrap().contains("src/shared/**"),
            "{ev}"
        );
        let t = svc.get_task(task).unwrap().unwrap();
        assert!(t.depends_on.contains(after), "{t:?}");
        // The edit path puts a task that now waits back to pending.
        assert_eq!(t.status, TaskStatus::Pending);
    }

    // The generation's cap holds until the re-evaluation moves on.
    assert!(svc.regulate_tick_at(&b, at(1)).unwrap().edits.is_empty());
    bump_generation(&svc, &b);
    let more = svc.regulate_tick_at(&b, at(2)).unwrap().edits;
    assert!(!more.is_empty());
    let audit = events_of(&svc, &b, "board.autoedit");
    assert_eq!(audit.len(), 2 + more.len());
    assert!(audit[2..].iter().all(|e| e["generation"] == 1));

    // Ordered pairs get no second edge: tick until nothing is left, the board stays acyclic.
    for g in 0..5 {
        bump_generation(&svc, &b);
        svc.regulate_tick_at(&b, at(3 + g)).unwrap();
    }
    let n = events_of(&svc, &b, "board.autoedit").len();
    assert!(n <= 6, "{n}");
    let deps: usize = ids
        .iter()
        .map(|id| svc.get_task(id).unwrap().unwrap().depends_on.len())
        .sum();
    assert_eq!(deps, n);
}

#[test]
fn an_automatic_edit_and_its_audit_event_land_together_or_not_at_all() {
    let f = setup();
    let svc = f.svc();
    let (b, ids) = overlapping(&svc);
    bounded(&svc, &b);
    // The audit write fails: the edit made just before it must not stay behind unaudited.
    svc.store()
        .write(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER audit_down BEFORE INSERT ON events \
                 WHEN NEW.type = 'board.autoedit' \
                 BEGIN SELECT RAISE(ABORT, 'audit down'); END",
            )?;
            Ok(())
        })
        .unwrap();
    let err = svc.regulate_tick_at(&b, at(0)).unwrap_err();
    assert!(err.to_string().contains("audit down"), "{err}");
    for id in &ids {
        assert!(
            svc.get_task(id).unwrap().unwrap().depends_on.is_empty(),
            "an unaudited edge stayed on {id}"
        );
    }
    assert!(events_of(&svc, &b, "board.autoedit").is_empty());
    assert!(events_of(&svc, &b, "board.edited").is_empty());

    // With the audit back, the same tick edits and audits in one go.
    svc.store()
        .write(|tx| {
            tx.execute_batch("DROP TRIGGER audit_down")?;
            Ok(())
        })
        .unwrap();
    let r = svc.regulate_tick_at(&b, at(1)).unwrap();
    assert!(!r.edits.is_empty(), "{r:?}");
    assert_eq!(
        events_of(&svc, &b, "board.autoedit").len(),
        events_of(&svc, &b, "board.edited").len()
    );
}

#[test]
fn a_quiet_running_task_sends_one_stalled_trigger() {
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
    assert_eq!(
        svc.get_task(&a).unwrap().unwrap().status,
        TaskStatus::Running
    );

    let step = i64::from(STALL_STEP_MINUTES);
    let mut stalled = Vec::new();
    for i in 0..=5 {
        stalled.extend(svc.regulate_tick_at(&b, at(i * step)).unwrap().stalled);
    }
    assert_eq!(
        stalled,
        [Trigger::Stalled {
            task: a.clone(),
            minutes: (3 * step) as u32
        }]
    );
    // It went through the re-evaluation loop: past 90 minutes the task is resplit.
    let applied = events_of(&svc, &b, "reeval.applied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(applied[0]["trigger"]["kind"], "stalled");
    assert_eq!(applied[0]["action"]["kind"], "resplit");
    // Manual mode: the stall changes no task.
    assert!(events_of(&svc, &b, "board.autoedit").is_empty());
}

#[test]
fn progress_keeps_a_running_task_from_stalling() {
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
    let step = i64::from(STALL_STEP_MINUTES);
    for i in 0..8 {
        svc.note(&a, "s1", &format!("step {i}")).unwrap();
        assert!(
            svc.regulate_tick_at(&b, at(i * step))
                .unwrap()
                .stalled
                .is_empty()
        );
    }
}
